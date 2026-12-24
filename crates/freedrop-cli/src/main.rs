//! `freedrop` - a command line front end for the FreeDrop core.
//!
//! It exists to exercise the protocol without a graphical shell: every
//! facade operation of `freedrop_core::Node` is reachable either as a
//! one-shot sub-command or from the interactive prompt of `freedrop run`.

mod interactive;
mod util;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use freedrop_core::visibility::VisibilityController;
use freedrop_core::{
    Event, Node, PairingState, Profile, ProfileConfig, TransferState, Visibility, VisibilityState,
    now_unix_ms,
};
use freedrop_net::NetConfig;

use crate::util::{
    describe_visibility, find_device, print_devices, print_transfer_line, wait_for_device,
};

#[derive(Parser)]
#[command(
    name = "freedrop",
    version,
    about = "Send files between nearby devices (FreeDrop command line)"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Clone)]
struct Global {
    /// Directory holding the identity key, settings and pairing state.
    /// Use different directories to run several instances on one machine.
    #[arg(long, global = true, env = "FREEDROP_DATA_DIR", value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// UDP port for incoming connections (0 = pick a free one).
    #[arg(long, global = true, default_value_t = 0, value_name = "PORT")]
    port: u16,
    /// Set the device name shown to others (stored in the data directory).
    #[arg(long, global = true, value_name = "NAME")]
    name: Option<String>,
    /// Set the directory received files are saved to (stored).
    #[arg(long, global = true, value_name = "DIR")]
    download_dir: Option<PathBuf>,
    /// Also announce and look for devices over Bluetooth LE (experimental:
    /// devices seen only this way are asked for their network address over
    /// Bluetooth, which needs a shared network).
    #[arg(long, global = true, env = "FREEDROP_BLE")]
    ble: bool,
    /// Do not look for devices with mDNS (for testing Bluetooth discovery
    /// on a network where mDNS would find them first).
    #[arg(long, global = true, hide = true)]
    no_mdns: bool,
    /// Set up a direct Wi-Fi network with devices seen over Bluetooth that
    /// share no network with this one (experimental; Windows can only host).
    #[arg(long, global = true, env = "FREEDROP_LINK")]
    link: bool,
    /// Also speak another vendor's protocol with devices that have no
    /// FreeDrop (all off by default; repeat or separate with commas).
    #[arg(
        long = "with",
        global = true,
        value_name = "PROTOCOL",
        value_delimiter = ',',
        value_parser = ["localsend", "quickshare", "oppo", "xiaomi"]
    )]
    with: Vec<String>,
    /// More log output on stderr (-v info, -vv debug, -vvv trace).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
}

#[derive(Subcommand)]
enum Command {
    /// Show this device's identity.
    Id {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// List devices discovered on the local network.
    Devices {
        /// Seconds to listen before printing.
        #[arg(long, default_value_t = 3)]
        wait: u64,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send files and/or folders to a device.
    Send {
        /// Device ID (or unique prefix) or device name.
        device: String,
        /// Files and folders to send.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Seconds to wait for the device to show up.
        #[arg(long, default_value_t = 15)]
        timeout: u64,
    },
    /// Send a piece of text to a device.
    SendText {
        device: String,
        text: String,
        #[arg(long, default_value_t = 15)]
        timeout: u64,
    },
    /// Stay online: receive transfers and accept commands on stdin.
    #[command(alias = "receive")]
    Run {
        /// What to do with requests from devices that are not paired.
        /// Paired devices are always accepted automatically.
        #[arg(long, value_enum, default_value_t = AcceptPolicy::Ask)]
        accept: AcceptPolicy,
        /// Set the visibility before going online.
        #[arg(long, value_enum)]
        visibility: Option<VisibilityArg>,
        /// Share the clipboard with paired devices: `auto` (system
        /// clipboard), `windows`, `macos`, `x11`, `wayland`, `file:DIR` (a directory
        /// plays the clipboard, for testing) or `off`.
        #[arg(long, default_value = "off", value_name = "BACKEND")]
        clipboard: String,
        /// Largest clipboard content to share, in bytes (stored).
        #[arg(long, value_name = "BYTES")]
        clipboard_max_bytes: Option<u64>,
        /// Seconds copied content stays available to other devices, 1-120
        /// (stored).
        #[arg(long, value_name = "SECONDS")]
        clipboard_ttl: Option<u64>,
    },
    /// Pair with another device ("my devices").
    Pair {
        #[command(subcommand)]
        action: PairAction,
    },
    /// Show or change who can see this device.
    Visibility {
        #[arg(value_enum)]
        mode: Option<VisibilityArg>,
    },
    /// List paired devices.
    MyDevices {
        /// Seconds to listen for them before printing.
        #[arg(long, default_value_t = 3)]
        wait: u64,
    },
    /// Remove a paired device (or this device itself, to leave the group).
    Remove { device: String },
    /// Check Bluetooth LE discovery on this machine: advertise this device
    /// and print every FreeDrop advertisement heard.
    BleProbe {
        /// Seconds to run.
        #[arg(long, default_value_t = 20)]
        seconds: u64,
        /// What to advertise: `everyone` puts the device ID on air, `mine`
        /// a random stand-in for a beacon.
        #[arg(long, value_enum, default_value_t = VisibilityArg::Everyone)]
        r#as: VisibilityArg,
    },
    /// Host a direct Wi-Fi network for a while and print how to join it
    /// (for testing the Wi-Fi Direct backend by hand).
    #[command(hide = true)]
    LinkHost {
        /// Seconds to keep the network up.
        #[arg(long, default_value_t = 120)]
        seconds: u64,
    },
    /// Show or change settings.
    Settings {
        /// New device name.
        #[arg(long)]
        set_name: Option<String>,
        /// New download directory.
        #[arg(long)]
        set_download_dir: Option<PathBuf>,
        /// Clipboard sync switch (stored; the feature itself is not implemented yet).
        #[arg(long, value_enum)]
        clipboard: Option<Switch>,
        /// Still introduce and be introduced to FreeDrop 1.1 and older over
        /// Bluetooth, whose introductions are not encrypted (default on).
        #[arg(long, value_enum)]
        legacy_peers: Option<Switch>,
    },
}

#[derive(Subcommand)]
enum PairAction {
    /// Show a six digit code and wait for the other device to enter it.
    Start,
    /// Enter the code shown on the other device.
    Join { code: String },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum AcceptPolicy {
    /// Ask on the terminal (answer with `y` or `n`).
    Ask,
    /// Accept everything.
    All,
    /// Decline everything from non-paired devices.
    None,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum VisibilityArg {
    Off,
    Mine,
    Everyone,
}

impl From<VisibilityArg> for Visibility {
    fn from(arg: VisibilityArg) -> Self {
        match arg {
            VisibilityArg::Off => Visibility::Off,
            VisibilityArg::Mine => Visibility::Mine,
            VisibilityArg::Everyone => Visibility::Everyone,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.global.verbose);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: cannot start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    let outcome = runtime.block_on(dispatch(cli));
    // Background threads (stdin reader, blocking pool) must not keep the
    // process alive.
    runtime.shutdown_timeout(Duration::from_millis(200));
    match outcome {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn init_logging(verbosity: u8) {
    use tracing_subscriber::EnvFilter;
    let default = match verbosity {
        0 => "warn",
        1 => "warn,freedrop_core=info,freedrop_net=info,freedrop_clipboard=info,freedrop_ble=info",
        2 => {
            "warn,freedrop_core=debug,freedrop_net=debug,freedrop_clipboard=debug,freedrop_ble=debug"
        }
        _ => {
            "debug,freedrop_core=trace,freedrop_net=trace,freedrop_clipboard=trace,freedrop_ble=trace"
        }
    };
    let filter =
        EnvFilter::try_from_env("FREEDROP_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

fn profile_config(global: &Global) -> ProfileConfig {
    ProfileConfig {
        data_dir: global.data_dir.clone(),
        device_name: global.name.clone(),
        download_dir: global.download_dir.clone(),
    }
}

async fn start_node(global: &Global) -> Result<Node> {
    // Other vendors' protocols share one mDNS responder with FreeDrop's own discovery.
    let hub = if global.no_mdns {
        None
    } else {
        Some(freedrop_net::MdnsHub::new().context("cannot start mDNS")?)
    };
    let data_dir = match &global.data_dir {
        Some(dir) => dir.clone(),
        None => freedrop_core::Profile::default_data_dir()?,
    };
    let external = if global.with.is_empty() {
        Vec::new()
    } else {
        freedrop_interop::switch::standard_modules(&data_dir, hub.clone(), |p| {
            global.with.iter().any(|w| w == p.as_str())
        })
        .into_iter()
        .filter(|p| p.enabled())
        .map(|p| p as _)
        .collect()
    };
    freedrop_net::start_node(
        profile_config(global),
        NetConfig {
            port: global.port,
            ble: global.ble,
            mdns: !global.no_mdns,
            mdns_hub: hub,
            external,
            links: if global.link {
                freedrop_link::platform_link().into_iter().collect()
            } else {
                Vec::new()
            },
            ..NetConfig::default()
        },
    )
    .await
    .context("cannot start the node")
}

async fn dispatch(cli: Cli) -> Result<ExitCode> {
    let global = cli.global;
    match cli.command {
        Command::Id { json } => {
            let profile = Profile::open(profile_config(&global))?;
            let id = profile.identity().device_id();
            let settings = profile.settings();
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "id": id,
                        "name": settings.device_name,
                        "kind": freedrop_core::DeviceKind::current(),
                        "data_dir": profile.data_dir(),
                        "download_dir": settings.download_dir,
                    })
                );
            } else {
                println!("id:           {id}");
                println!("name:         {}", settings.device_name);
                println!(
                    "kind:         {}",
                    freedrop_core::DeviceKind::current().as_str()
                );
                println!("data dir:     {}", profile.data_dir().display());
                println!("download dir: {}", settings.download_dir.display());
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Visibility { mode } => {
            let profile = Profile::open(profile_config(&global))?;
            let now = now_unix_ms();
            let mut state = profile.state().clone();
            let mut controller = state
                .visibility
                .map(|stored| VisibilityController::restore(stored, now))
                .unwrap_or_default();
            if let Some(mode) = mode {
                controller.set(mode.into(), now);
            }
            let current: VisibilityState = controller.current(now);
            state.visibility = Some(current);
            profile.save_state(&state)?;
            println!("visibility: {}", describe_visibility(&current));
            Ok(ExitCode::SUCCESS)
        }
        Command::Settings {
            set_name,
            set_download_dir,
            clipboard,
            legacy_peers,
        } => {
            let profile = Profile::open(ProfileConfig {
                device_name: set_name.or(global.name.clone()),
                download_dir: set_download_dir.or(global.download_dir.clone()),
                data_dir: global.data_dir.clone(),
            })?;
            let mut settings = profile.settings().clone();
            if let Some(switch) = clipboard {
                settings.clipboard_sync = matches!(switch, Switch::On);
                profile.save_settings(&settings)?;
            }
            if let Some(switch) = legacy_peers {
                settings.allow_legacy_peers = matches!(switch, Switch::On);
                profile.save_settings(&settings)?;
            }
            println!("device name:    {}", settings.device_name);
            println!("download dir:   {}", settings.download_dir.display());
            println!(
                "clipboard sync: {} (not implemented yet)",
                if settings.clipboard_sync { "on" } else { "off" }
            );
            println!(
                "legacy peers:   {} (FreeDrop 1.1 and older over Bluetooth)",
                if settings.allow_legacy_peers {
                    "allowed"
                } else {
                    "refused"
                }
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::LinkHost { seconds } => link_host(seconds).await,
        Command::BleProbe { seconds, r#as } => {
            let profile = Profile::open(profile_config(&global))?;
            ble_probe(&profile, seconds, r#as).await
        }
        Command::Devices { wait, json } => {
            let node = start_node(&global).await?;
            node.set_browsing(true).await;
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let devices = node.list_devices();
            if json {
                println!("{}", serde_json::to_string_pretty(&devices)?);
            } else {
                print_devices(&devices);
            }
            node.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::MyDevices { wait } => {
            let node = start_node(&global).await?;
            tokio::time::sleep(Duration::from_secs(wait)).await;
            print_devices(&node.list_my_devices());
            node.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Remove { device } => {
            let node = start_node(&global).await?;
            // Give discovery a moment so the removal can be delivered to
            // devices that are online.
            tokio::time::sleep(Duration::from_secs(3)).await;
            let me = node.get_self();
            let target = if device.eq_ignore_ascii_case("self") || device == me.id.to_string() {
                me.id
            } else {
                find_device(&node.list_my_devices(), &device)?
                    .with_context(|| format!("no paired device matches {device:?}"))?
                    .id
            };
            node.remove_device(target).await?;
            println!("removed {target}");
            tokio::time::sleep(Duration::from_secs(2)).await;
            node.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Send {
            device,
            paths,
            timeout,
        } => {
            let node = start_node(&global).await?;
            node.set_browsing(true).await;
            let target = wait_for_device(&node, &device, Duration::from_secs(timeout)).await?;
            let mut events = node.subscribe();
            let id = node.send_files(target.id, paths).await?;
            println!(
                "offered to {} ({}), waiting for an answer...",
                target.name, target.id
            );
            let code = follow_transfer(&node, &mut events, id).await;
            node.shutdown().await;
            Ok(code)
        }
        Command::SendText {
            device,
            text,
            timeout,
        } => {
            let node = start_node(&global).await?;
            node.set_browsing(true).await;
            let target = wait_for_device(&node, &device, Duration::from_secs(timeout)).await?;
            let mut events = node.subscribe();
            let id = node.send_text(target.id, text).await?;
            println!(
                "offered to {} ({}), waiting for an answer...",
                target.name, target.id
            );
            let code = follow_transfer(&node, &mut events, id).await;
            node.shutdown().await;
            Ok(code)
        }
        Command::Pair { action } => {
            let node = start_node(&global).await?;
            let code = match action {
                PairAction::Start => pair_start(&node).await?,
                PairAction::Join { code } => match node.pairing_join(&code).await {
                    Ok(device) => {
                        println!("paired with {} ({})", device.name, device.id);
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("pairing failed: {err}");
                        ExitCode::FAILURE
                    }
                },
            };
            // Let the group sync with other members before going offline.
            tokio::time::sleep(Duration::from_secs(2)).await;
            node.shutdown().await;
            Ok(code)
        }
        Command::Run {
            accept,
            visibility,
            clipboard,
            clipboard_max_bytes,
            clipboard_ttl,
        } => {
            let node = start_node(&global).await?;
            if let Some(mode) = visibility {
                node.set_visibility(mode.into());
            }
            if clipboard_max_bytes.is_some() || clipboard_ttl.is_some() {
                let mut config = node.get_clipboard_config();
                config.max_bytes = clipboard_max_bytes.unwrap_or(config.max_bytes);
                config.ttl_secs = clipboard_ttl.unwrap_or(config.ttl_secs);
                node.set_clipboard_config(config)?;
            }
            start_clipboard(&node, &clipboard)?;
            interactive::run(node, accept).await
        }
    }
}

/// Attach the clipboard backend named on the command line.
fn start_clipboard(node: &Node, spec: &str) -> Result<()> {
    use freedrop_clipboard::{Choice, FileClipboard, system_backend};

    let choice = match spec {
        "off" => return Ok(()),
        "auto" => Choice::Auto,
        "windows" => Choice::Windows,
        "macos" => Choice::MacOs,
        "x11" => Choice::X11,
        "wayland" => Choice::Wayland,
        other => match other.strip_prefix("file:") {
            Some(dir) if !dir.is_empty() => {
                node.clipboard_start(std::sync::Arc::new(FileClipboard::new(dir)?))?;
                return Ok(());
            }
            _ => bail!(
                "unknown clipboard backend {other:?} (auto, windows, macos, x11, wayland, file:DIR, off)"
            ),
        },
    };
    match system_backend(choice) {
        Ok(backend) => node.clipboard_start(backend)?,
        // Not fatal: the node still transfers files. The reason is kept for
        // the status display.
        Err(err) => node.clipboard_mark_unsupported(err.to_string()),
    }
    Ok(())
}

/// Host a pairing until it completes, fails or is interrupted.
async fn pair_start(node: &Node) -> Result<ExitCode> {
    let mut events = node.subscribe();
    let code = node.pairing_start()?;
    println!("pairing code: {code}");
    println!("enter it on the other device within 5 minutes (Ctrl+C to abort)");
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                node.pairing_cancel();
                bail!("aborted");
            }
            event = events.recv() => match event {
                Ok(Event::PairingState(PairingState::Completed { device })) => {
                    println!("paired with {} ({})", device.name, device.id);
                    return Ok(ExitCode::SUCCESS);
                }
                Ok(Event::PairingState(PairingState::Failed { reason })) => {
                    eprintln!("pairing failed: {reason}");
                    return Ok(ExitCode::FAILURE);
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => bail!("the node stopped"),
            }
        }
    }
}

/// Print the progress of one transfer until it ends. The exit code tells
/// scripts what happened: 0 done, 2 declined, 3 cancelled, 1 failed.
async fn follow_transfer(
    node: &Node,
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    id: freedrop_core::TransferId,
) -> ExitCode {
    let mut last_print = std::time::Instant::now() - Duration::from_secs(10);
    let mut code_shown = false;
    loop {
        let transfer = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = node.cancel_transfer(id);
                continue;
            }
            event = events.recv() => match event {
                Ok(Event::TransferUpdated(transfer)) if transfer.id == id => transfer,
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => match node.get_transfer(&id) {
                    Some(transfer) => transfer,
                    None => return ExitCode::FAILURE,
                },
                Err(_) => return ExitCode::FAILURE,
            }
        };
        // Quick Share: the receiver shows the same code; the user compares them.
        if let Some(code) = &transfer.verification_code
            && !code_shown
        {
            println!("verification code {code}: check that the other screen shows the same");
            code_shown = true;
        }
        let is_final = transfer.state.is_final();
        if is_final || last_print.elapsed() >= Duration::from_secs(1) {
            print_transfer_line(&transfer);
            last_print = std::time::Instant::now();
        }
        if is_final {
            return match transfer.state {
                TransferState::Done => ExitCode::SUCCESS,
                TransferState::Declined => ExitCode::from(2),
                TransferState::Cancelled => ExitCode::from(3),
                _ => ExitCode::FAILURE,
            };
        }
    }
}

/// Run Bluetooth LE discovery on its own and report what the radio does.
async fn ble_probe(profile: &Profile, seconds: u64, mode: VisibilityArg) -> Result<ExitCode> {
    use freedrop_ble::advert::Advert;
    use freedrop_ble::{AdvertisingStatus, BleDiscovery};
    use freedrop_core::backend::{AdIdentity, Announcement, Discovery, DiscoveryEvent};

    let identity = match mode {
        VisibilityArg::Everyone => AdIdentity::Public {
            id: profile.identity().device_id(),
            name: profile.settings().device_name.clone(),
            kind: freedrop_core::DeviceKind::current(),
        },
        // Not a real beacon (that takes a device group); it only has to look
        // like one on air.
        VisibilityArg::Mine => AdIdentity::Private {
            beacon: freedrop_core::beacon::Beacon::new(&[0u8; 32], &profile.identity().device_id())
                .to_bytes()
                .to_vec(),
        },
        VisibilityArg::Off => AdIdentity::Anonymous,
    };
    let announcement = Announcement {
        identity,
        pairing: false,
        proto: 1,
        endpoints: vec![],
    };
    let payload = Advert::from_announcement(&announcement)
        .context("this announcement cannot be advertised")?
        .encode();
    let hex: String = payload.iter().map(|byte| format!("{byte:02x}")).collect();
    println!("payload ({} bytes): {hex}", payload.len());

    let ble = BleDiscovery::new()?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    ble.start(tx).await?;
    ble.announce(Some(announcement)).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut last: Option<(AdvertisingStatus, bool)> = None;
    let mut heard = 0usize;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            _ = tick.tick() => {
                let now = (ble.advertising_status(), ble.scanning());
                if last.as_ref() != Some(&now) {
                    println!("advertising: {:?}, scanning: {}", now.0, now.1);
                    last = Some(now);
                }
            }
            event = rx.recv() => match event {
                Some(DiscoveryEvent::Found(sighting)) => {
                    heard += 1;
                    println!(
                        "found {} {:?} pairing={} proto={} at {:?}",
                        sighting.key, sighting.identity, sighting.pairing, sighting.proto,
                        sighting.addrs
                    );
                }
                Some(DiscoveryEvent::Lost(key)) => println!("lost  {key}"),
                None => break,
            },
        }
    }
    let status = ble.advertising_status();
    let scanning = ble.scanning();
    ble.shutdown().await;
    println!("heard {heard} FreeDrop advertisement(s) from other devices");
    Ok(if status == AdvertisingStatus::On && scanning {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

async fn link_host(seconds: u64) -> Result<ExitCode> {
    let Some(link) = freedrop_link::platform_link() else {
        anyhow::bail!("this platform has no Wi-Fi Direct backend the command line can use");
    };
    if !link.can_host() {
        anyhow::bail!("this platform cannot host a Wi-Fi Direct network");
    }
    let hosted = link.host().await.context("cannot host a network")?;
    println!("network:    {}", hosted.ssid);
    println!("passphrase: {}", hosted.passphrase);
    println!("address:    {}/{}", hosted.address, hosted.prefix);
    println!("up for {seconds} s (Ctrl+C stops it earlier)");
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    link.release().await;
    Ok(ExitCode::SUCCESS)
}
