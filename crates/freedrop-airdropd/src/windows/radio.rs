//! AWDL on a taken card: the radio process in a job object, the `awdl0`
//! Wintun interface, and owly-awdl's node between them.

use std::io;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use owly_awdl::driver::{self, Running};
use owly_awdl::{Channel, Config, MacAddr, PeerInfo, Presence, RadioConstraints};
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use super::platform::Paths;
use super::sys::{self, Job, TimerResolution};
use crate::awdl::{self, ChannelNetif, DEFAULT_CHANNEL, Egress, LinkAir};
use crate::service::{Card, Radio};

/// The interface FreeDrop's AirDrop adapter looks for.
pub const INTERFACE: &str = "awdl0";
/// A fixed GUID, so Windows keeps one network profile for it rather than a
/// new "Network 37" each time.
const INTERFACE_GUID: u128 = 0x6b2d_5d2e_9c41_4f0a_8f3e_1a7c_0d2b_4e51;
/// Apple's awdl0 uses 1484; a little under it leaves room for A-MSDU.
const MTU: usize = 1450;
const RADIO_START: Duration = Duration::from_secs(20);
const HOST_QUEUE: usize = 512;

pub struct WindowsRadio {
    running: Option<Running>,
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    exited: Arc<AtomicBool>,
    _job: Job,
    session: Arc<wintun::Session>,
    _adapter: Arc<wintun::Adapter>,
    _timer: TimerResolution,
    index: u32,
    addr: MacAddr,
    failed: watch::Receiver<Option<String>>,
    peers: watch::Receiver<usize>,
}

impl WindowsRadio {
    /// Runs inside `spawn_blocking`, on the service's runtime.
    pub fn start(paths: &Paths, card: &Card) -> io::Result<WindowsRadio> {
        let runtime = tokio::runtime::Handle::current();
        let program = paths.radio(card.entry.backend.program());
        if !program.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is not installed", program.display()),
            ));
        }
        let addr = awdl::random_address();

        let wintun = sys::load_wintun(&paths.wintun())?;
        if let Ok(stale) = wintun::Adapter::open(&wintun, INTERFACE) {
            drop(stale);
        }
        let adapter = wintun::Adapter::create(&wintun, INTERFACE, "FreeDrop", Some(INTERFACE_GUID))
            .map_err(io::Error::other)?;
        adapter.set_mtu(MTU).map_err(io::Error::other)?;
        let index = adapter.get_adapter_index().map_err(io::Error::other)?;
        sys::set_link_local(index, addr.link_local())?;
        let session = Arc::new(
            adapter
                .start_session(wintun::MAX_RING_CAPACITY)
                .map_err(io::Error::other)?,
        );

        let pipe = freedrop_radio_link::WINAWDL_PIPE_NAME;
        let job = Job::kill_on_close()?;
        let mut child = Command::new(&program)
            .args(card.entry.radio_args(DEFAULT_CHANNEL))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        job.assign(&child)?;
        info!(
            "started {} for {} (pid {})",
            program.display(),
            card.entry.name,
            child.id()
        );
        let child = Arc::new(Mutex::new(child));
        let exited = Arc::new(AtomicBool::new(false));
        let (child_failed_tx, mut child_failed) = watch::channel(None::<String>);
        {
            let child = child.clone();
            let exited = exited.clone();
            std::thread::spawn(move || {
                loop {
                    let status = child.lock().unwrap_or_else(|e| e.into_inner()).try_wait();
                    match status {
                        Ok(Some(status)) => {
                            exited.store(true, Ordering::SeqCst);
                            let _ = child_failed_tx
                                .send(Some(format!("the radio process exited ({status})")));
                            return;
                        }
                        Ok(None) if child_failed_tx.is_closed() => return,
                        Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                        Err(e) => {
                            let _ = child_failed_tx.send(Some(e.to_string()));
                            return;
                        }
                    }
                }
            });
        }

        // Packets the host sends on awdl0, from Wintun's ring to the node.
        let (host_tx, host_rx) = mpsc::channel(HOST_QUEUE);
        {
            let session = session.clone();
            std::thread::Builder::new()
                .name("awdl0-rx".into())
                .spawn(move || {
                    while let Ok(packet) = session.receive_blocking() {
                        if host_tx.blocking_send(packet.bytes().to_vec()).is_err() {
                            return;
                        }
                    }
                })?;
        }
        let deliver_session = session.clone();
        let deliver = move |data: Vec<u8>| {
            let Ok(len) = u16::try_from(data.len()) else {
                return;
            };
            if let Ok(mut packet) = deliver_session.allocate_send_packet(len) {
                packet.bytes_mut().copy_from_slice(&data);
                deliver_session.send_packet(packet);
            }
        };

        let timer = TimerResolution::fine();
        // The computer's name never goes on the air: the AWDL host name is
        // the (random) address, and the egress filter drops mDNS naming it.
        let computer = std::env::var("COMPUTERNAME").unwrap_or_default();
        let name = crate::service::mac(addr.0).replace(':', "");
        let cfg = Config::new(
            addr,
            &name,
            RadioConstraints {
                channel: Channel(DEFAULT_CHANNEL),
                presence: Presence::Fixed,
            },
        );
        let (peers_tx, peer_list) = watch::channel(Vec::<PeerInfo>::new());
        let radio_pid = child.lock().unwrap_or_else(|e| e.into_inner()).id();
        let running = driver::spawn(
            cfg,
            move || {
                let client = connect(pipe, radio_pid)?;
                let (read, write) = tokio::io::split(client);
                Ok((
                    LinkAir::new(read, write, awdl::setup(DEFAULT_CHANNEL, addr.0)),
                    ChannelNetif::new(
                        host_rx,
                        deliver,
                        Egress {
                            private_labels: vec![computer.to_ascii_lowercase()],
                        },
                    ),
                ))
            },
            peers_tx,
        )
        .inspect_err(|_| {
            let _ = child.lock().map(|mut c| c.kill());
        })?;

        // One failure signal for the service: the node's or the process's.
        let (failed_tx, failed) = watch::channel(None);
        let mut node_failed = running.failed();
        runtime.spawn(async move {
            let reason = tokio::select! {
                _ = node_failed.changed() => node_failed.borrow().clone(),
                _ = child_failed.changed() => child_failed.borrow().clone(),
                _ = failed_tx.closed() => return,
            };
            let _ = failed_tx.send(Some(reason.unwrap_or_else(|| "AWDL stopped".into())));
        });
        let (count_tx, peers) = watch::channel(0usize);
        let mut peer_list = peer_list;
        runtime.spawn(async move {
            while peer_list.changed().await.is_ok() {
                let count = peer_list.borrow().len();
                if count_tx.send(count).is_err() {
                    return;
                }
            }
        });

        Ok(WindowsRadio {
            running: Some(running),
            child,
            stdin,
            exited,
            _job: job,
            session,
            _adapter: adapter,
            _timer: timer,
            index,
            addr,
            failed,
            peers,
        })
    }
}

/// The radio process's pipe, once it is listening. Runs inside the node's
/// runtime, so the pipe is registered with it.
/// Only the pipe our own child serves: the name is fixed (winawdl's), so
/// another process could have taken it first.
fn connect(name: &str, pid: u32) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    // winerror.h
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + RADIO_START;
    loop {
        match ClientOptions::new().open(name) {
            Ok(client) => {
                let server = sys::pipe_server_pid(&client)?;
                if server != pid {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{name} is served by process {server}, not the radio ({pid})"),
                    ));
                }
                return Ok(client);
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("the radio process did not open its pipe: {e}"),
                ));
            }
        }
    }
}

impl Radio for WindowsRadio {
    fn interface_index(&self) -> u32 {
        self.index
    }

    fn address(&self) -> [u8; 6] {
        self.addr.0
    }

    fn failed(&self) -> watch::Receiver<Option<String>> {
        self.failed.clone()
    }

    fn peer_count(&self) -> watch::Receiver<usize> {
        self.peers.clone()
    }

    fn stop(mut self: Box<Self>) {
        if let Some(running) = self.running.take() {
            running.stop();
        }
        // Ask the radio to stop (the Intel and MediaTek radios power the
        // firmware and DMA down on "quit"; the Realtek one stops once its
        // pipe closes), then end it. The register proxy replays its stop
        // sequence when the process's handle closes in any case.
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"quit\n");
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        while !self.exited.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !self.exited.load(Ordering::SeqCst) {
            warn!("the radio process did not exit; ending it");
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = self.session.shutdown();
    }
}
