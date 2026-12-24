//! Two MTA adapters over loopback, with a simulated radio standing in for
//! Bluetooth LE and Wi-Fi Direct: the advert, the GATT exchange with its
//! encrypted group credentials, joining the group, the WebSocket and the
//! ZIP download all run as they would between a phone and a computer.

#![cfg(feature = "mta")]

mod common;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::*;
use freedrop_interop::host::{ChannelHost, HostEvent};
use freedrop_interop::mta::wire::{Advert, PLACEHOLDER_MAC};
use freedrop_interop::mta::{Group, Mta, MtaConfig, Radio, Sighting, StatusFn, WriteFn};
use freedrop_interop::{
    DeviceKind, Error, ExternalPeer, ExternalProtocol, ModuleContext, PeerAuth, Presence,
    ProtocolId, Result, SendOutcome,
};
use tokio::sync::mpsc;

// ---------------------------------------------------------- simulated air

struct Advertiser {
    advert: Advert,
    status: StatusFn,
    writes: mpsc::UnboundedSender<Vec<u8>>,
}

#[derive(Default)]
struct Air {
    advertisers: Mutex<HashMap<String, Advertiser>>,
    scanners: Mutex<HashMap<String, mpsc::UnboundedSender<Sighting>>>,
    groups: Mutex<HashMap<String, String>>,
    /// Every write seen on the air, to check that credentials are hidden.
    overheard: Mutex<Vec<Vec<u8>>>,
}

struct FakeRadio {
    air: Arc<Air>,
    handle: String,
}

struct Lease {
    air: Arc<Air>,
    ssid: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.air.groups.lock().unwrap().remove(&self.ssid);
    }
}

#[async_trait]
impl Radio for FakeRadio {
    async fn advertise(
        &self,
        advert: Option<Advert>,
        status: StatusFn,
        writes: mpsc::UnboundedSender<Vec<u8>>,
    ) -> Result<()> {
        match advert {
            Some(advert) => {
                for (handle, scanner) in self.air.scanners.lock().unwrap().iter() {
                    if *handle != self.handle {
                        let _ = scanner.send(Sighting {
                            handle: self.handle.clone(),
                            advert: advert.clone(),
                        });
                    }
                }
                self.air.advertisers.lock().unwrap().insert(
                    self.handle.clone(),
                    Advertiser {
                        advert,
                        status,
                        writes,
                    },
                );
            }
            None => {
                self.air.advertisers.lock().unwrap().remove(&self.handle);
            }
        }
        Ok(())
    }

    async fn scan(&self, found: Option<mpsc::UnboundedSender<Sighting>>) -> Result<()> {
        match found {
            Some(tx) => {
                for (handle, a) in self.air.advertisers.lock().unwrap().iter() {
                    if *handle != self.handle {
                        let _ = tx.send(Sighting {
                            handle: handle.clone(),
                            advert: a.advert.clone(),
                        });
                    }
                }
                self.air
                    .scanners
                    .lock()
                    .unwrap()
                    .insert(self.handle.clone(), tx);
            }
            None => {
                self.air.scanners.lock().unwrap().remove(&self.handle);
            }
        }
        Ok(())
    }

    async fn exchange(&self, handle: &str, write: WriteFn) -> Result<()> {
        let (status, writes) = {
            let advertisers = self.air.advertisers.lock().unwrap();
            let a = advertisers
                .get(handle)
                .ok_or_else(|| Error::Protocol("nobody answers at that address".into()))?;
            ((a.status)(), a.writes.clone())
        };
        let bytes = write(&status)?;
        self.air.overheard.lock().unwrap().push(bytes.clone());
        writes
            .send(bytes)
            .map_err(|_| Error::Protocol("GATT server gone".into()))
    }

    async fn open_group(&self, _prefer_5ghz: bool) -> Result<Group> {
        let ssid = format!("DIRECT-{}", rand_label());
        let psk = rand_label();
        self.air
            .groups
            .lock()
            .unwrap()
            .insert(ssid.clone(), psk.clone());
        Ok(Group {
            ssid: ssid.clone(),
            psk,
            mac: PLACEHOLDER_MAC.into(),
            owner: IpAddr::V4(Ipv4Addr::LOCALHOST),
            lease: Box::new(Lease {
                air: self.air.clone(),
                ssid,
            }),
        })
    }

    async fn join_group(&self, ssid: &str, psk: &str) -> Result<Group> {
        if self
            .air
            .groups
            .lock()
            .unwrap()
            .get(ssid)
            .map(String::as_str)
            != Some(psk)
        {
            return Err(Error::Protocol(format!("cannot join {ssid}")));
        }
        Ok(Group {
            ssid: ssid.into(),
            psk: psk.into(),
            mac: PLACEHOLDER_MAC.into(),
            owner: IpAddr::V4(Ipv4Addr::LOCALHOST),
            lease: Box::new(()),
        })
    }
}

fn rand_label() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "{:08x}",
        N.fetch_add(1, Ordering::SeqCst).wrapping_mul(2_654_435_761)
    )
}

// ------------------------------------------------------------------ nodes

struct Device {
    module: Mta,
    events: mpsc::UnboundedReceiver<HostEvent>,
    downloads: PathBuf,
    dir: tempfile::TempDir,
    cancel: tokio_util::sync::CancellationToken,
}

async fn device(air: &Arc<Air>, name: &str) -> Device {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("downloads");
    let radio = Arc::new(FakeRadio {
        air: air.clone(),
        handle: format!("AA:BB:CC:00:00:{:02X}", name.len()),
    });
    let module = Mta::new(
        ModuleContext {
            device_name: name.into(),
            device_kind: DeviceKind::Windows,
            state_dir: dir.path().join("state"),
        },
        MtaConfig {
            offer_timeout: Duration::from_secs(10),
            ..MtaConfig::default()
        },
        Some(radio),
    );
    let (host, events) = ChannelHost::new(&downloads);
    let cancel = host.cancel.clone();
    module.start(Arc::new(host)).await.unwrap();
    module
        .set_presence(Presence::Everyone {
            name: name.into(),
            kind: DeviceKind::Windows,
            until: None,
        })
        .await;
    Device {
        module,
        events,
        downloads,
        dir,
        cancel,
    }
}

/// `from` browses until it sees `name`; returns that peer.
async fn find(from: &mut Device, name: &str) -> ExternalPeer {
    from.module.set_browsing(true).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout_at(deadline, from.events.recv())
            .await
            .expect("peer in time")
            .unwrap();
        if let HostEvent::PeerFound(peer) = event
            && peer.name == name
        {
            return peer;
        }
    }
}

fn sources(dir: &std::path::Path) -> PathBuf {
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("album/sub")).unwrap();
    std::fs::write(src.join("note.txt"), b"hello phone").unwrap();
    std::fs::write(src.join("album/a.jpg"), vec![7u8; 300_000]).unwrap();
    std::fs::write(src.join("album/sub/b.txt"), b"bee").unwrap();
    src
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_and_folders_reach_the_other_side() {
    let air = Arc::new(Air::default());
    let mut phone = device(&air, "OPPO Find X8").await;
    let mut desk = device(&air, "Desk").await;
    let peer = find(&mut phone, "Desk").await;
    assert_eq!(peer.protocol, ProtocolId::Oppo);
    assert_eq!(peer.auth, PeerAuth::None);

    let src = sources(phone.dir.path());
    let ctl_phone = ctl();
    let send = phone.module.send(
        &peer.key,
        offer(vec![
            file(&src.join("note.txt")),
            folder(&src.join("album")),
        ]),
        ctl_phone.clone(),
    );
    let receive = async {
        let request = answer(&mut desk.events, true, &mut Vec::new()).await;
        let received = outcome(&mut desk.events).await;
        (request, received)
    };
    let (sent, (request, received)) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Done);
    assert_eq!(request.protocol, ProtocolId::Oppo);
    assert_eq!(request.auth, PeerAuth::None);
    assert_eq!(request.items[0].file_count, 3);
    assert_eq!(request.items[0].size, 300_000 + 11 + 3);
    received.unwrap();
    // Phones keep file names only.
    assert_eq!(
        std::fs::read(desk.downloads.join("note.txt")).unwrap(),
        b"hello phone"
    );
    assert_eq!(std::fs::read(desk.downloads.join("b.txt")).unwrap(), b"bee");
    assert_eq!(
        std::fs::metadata(desk.downloads.join("a.jpg"))
            .unwrap()
            .len(),
        300_000
    );

    // The group's name and password never crossed the air in clear.
    for written in air.overheard.lock().unwrap().iter() {
        let text = String::from_utf8_lossy(written);
        assert!(!text.contains("DIRECT-"), "{text}");
        assert!(text.contains("\"key\""), "{text}");
    }
    // The group is gone again.
    assert!(air.groups.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_and_decline() {
    let air = Arc::new(Air::default());
    let mut desk = device(&air, "Desk").await;
    let mut phone = device(&air, "Redmi").await;
    let peer = find(&mut desk, "Redmi").await;

    let send = desk.module.send(
        &peer.key,
        offer(vec![freedrop_interop::OutgoingItem::Text(
            "你好 from the desk".into(),
        )]),
        ctl(),
    );
    let receive = async {
        let request = answer(&mut phone.events, true, &mut Vec::new()).await;
        (request, outcome(&mut phone.events).await)
    };
    let (sent, (request, received)) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Done);
    assert_eq!(request.text_preview.as_deref(), Some("你好 from the desk"));
    assert_eq!(
        received.unwrap().texts,
        vec!["你好 from the desk".to_string()]
    );

    let src = sources(desk.dir.path());
    let send = desk
        .module
        .send(&peer.key, offer(vec![file(&src.join("note.txt"))]), ctl());
    let mut seen = Vec::new();
    let decline = answer(&mut phone.events, false, &mut seen);
    let (sent, _) = tokio::join!(send, decline);
    assert_eq!(sent.unwrap(), SendOutcome::Declined);
    assert!(!phone.downloads.join("note.txt").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hidden_devices_cannot_be_reached() {
    let air = Arc::new(Air::default());
    let mut phone = device(&air, "vivo X200").await;
    let mut desk = device(&air, "Desk").await;
    let peer = find(&mut phone, "Desk").await;
    desk.module.set_presence(Presence::Hidden).await;

    let src = sources(phone.dir.path());
    let sent = phone
        .module
        .send(&peer.key, offer(vec![file(&src.join("note.txt"))]), ctl())
        .await;
    assert!(sent.is_err());
    quiet(&mut desk.events).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_cancel_leaves_nothing() {
    let air = Arc::new(Air::default());
    let mut phone = device(&air, "OnePlus 13").await;
    let mut desk = device(&air, "Desk").await;
    let peer = find(&mut phone, "Desk").await;

    let src = phone.dir.path().join("big");
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..4 {
        std::fs::write(src.join(format!("part{i}.bin")), vec![i as u8; 8_000_000]).unwrap();
    }
    let send = phone
        .module
        .send(&peer.key, offer(vec![folder(&src)]), ctl());
    let cancel = desk.cancel.clone();
    let downloads = desk.downloads.clone();
    let receive = async {
        answer(&mut desk.events, true, &mut Vec::new()).await;
        // Cancel as soon as something is on disk.
        for _ in 0..500 {
            if downloads.exists() && std::fs::read_dir(&downloads).unwrap().next().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
        outcome(&mut desk.events).await
    };
    let (sent, received) = tokio::join!(send, receive);
    assert!(received.is_err());
    assert!(!matches!(sent, Ok(SendOutcome::Done)), "{sent:?}");
    let left: Vec<_> = std::fs::read_dir(&desk.downloads)
        .map(|d| d.collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn without_a_radio_it_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let module = Mta::new(
        ModuleContext {
            device_name: "Desk".into(),
            device_kind: DeviceKind::Windows,
            state_dir: dir.path().to_path_buf(),
        },
        MtaConfig::default(),
        None,
    );
    let (host, _events) = ChannelHost::new(dir.path());
    let err = module.start(Arc::new(host)).await.unwrap_err();
    assert!(err.to_string().contains("Wi-Fi Direct"), "{err}");
}
