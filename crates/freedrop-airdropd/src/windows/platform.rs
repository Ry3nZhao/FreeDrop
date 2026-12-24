//! Taking a card from Windows and giving it back.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::sys;
use crate::catalog::Device;
use crate::protocol::Bus;
use crate::service::{Card, Platform, Radio};

/// The provider name in FreeDrop's own INFs.
pub const PROVIDER: &str = "FreeDrop";

#[derive(Clone, Debug)]
pub struct Paths {
    /// Where the service's executable is: radios, drivers and wintun.dll
    /// sit beside it.
    pub install: PathBuf,
    /// `%ProgramData%\FreeDrop\airdrop`: what to give back, the Wi-Fi
    /// profile backup, the log.
    pub state: PathBuf,
}

impl Paths {
    pub fn detect() -> io::Result<Paths> {
        let exe = std::env::current_exe()?;
        let install = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Ok(Paths {
            install,
            state: data.join("FreeDrop").join("airdrop"),
        })
    }

    pub fn driver_inf(&self, bus: Bus) -> PathBuf {
        match bus {
            Bus::Pci => self.install.join(r"driver\regproxy\freedrop_regproxy.inf"),
            Bus::Usb => self.install.join(r"driver\winusb\freedrop_winusb.inf"),
        }
    }

    pub fn radio(&self, program: &str) -> PathBuf {
        self.install.join("radios").join(program)
    }

    pub fn wintun(&self) -> PathBuf {
        self.install.join("wintun.dll")
    }

    fn taken(&self) -> PathBuf {
        self.state.join("taken.json")
    }

    fn wlan_backup(&self) -> PathBuf {
        self.state.join("wlan")
    }
}

/// What to put back: written before the card is taken, removed once it is
/// back, so a crash or power cut in between can still be undone (also by
/// `restore.ps1`, which reads the same file).
#[derive(Debug, Serialize, Deserialize)]
struct Taken {
    instance_id: String,
    hardware_id: String,
    /// The vendor driver's INF in `C:\Windows\INF` (`oem12.inf`).
    vendor_inf: Option<String>,
    vendor_provider: Option<String>,
}

pub struct WindowsPlatform {
    pub paths: Paths,
}

impl WindowsPlatform {
    fn read_taken(&self) -> Option<Taken> {
        let text = std::fs::read_to_string(self.paths.taken()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn wait_for(&self, card: &Card, ours: bool) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let on_ours = self.bound_to_us(card).unwrap_or(false);
            if on_ours == ours {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    if ours {
                        "the card did not move to FreeDrop's driver"
                    } else {
                        "the card did not move back to its own driver"
                    },
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Saves Windows' Wi-Fi profiles. Exported without `key=clear`: the
    /// keys stay encrypted to this computer, and only SYSTEM can import
    /// them back, which is who restores them.
    fn back_up_wifi(&self) {
        let dir = self.paths.wlan_backup();
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            warn!("Wi-Fi profile backup: {e}");
            return;
        }
        let out = Command::new("netsh")
            .args(["wlan", "export", "profile"])
            .arg(format!("folder={}", dir.display()))
            .output();
        match out {
            Ok(out) if out.status.success() => {}
            Ok(out) => warn!("netsh wlan export failed: {}", out.status),
            Err(e) => warn!("netsh: {e}"),
        }
    }

    /// Puts back profiles Windows lost when the card changed drivers. The
    /// card's Wi-Fi interface takes a few seconds to appear.
    fn restore_wifi(&self) {
        let Ok(entries) = std::fs::read_dir(self.paths.wlan_backup()) else {
            return;
        };
        let files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("xml")))
            .collect();
        let deadline = Instant::now() + Duration::from_secs(30);
        for file in files {
            loop {
                let out = Command::new("netsh")
                    .args(["wlan", "add", "profile"])
                    .arg(format!("filename={}", file.display()))
                    .arg("user=all")
                    .output();
                if matches!(&out, Ok(o) if o.status.success()) || Instant::now() > deadline {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

impl Platform for WindowsPlatform {
    fn devices(&self) -> io::Result<Vec<Device>> {
        sys::devices()
    }

    fn driver_installed(&self, card: &Card) -> bool {
        self.paths.driver_inf(card.entry.bus).is_file()
            && self.paths.radio(card.entry.backend.program()).is_file()
    }

    fn bound_to_us(&self, card: &Card) -> io::Result<bool> {
        let driver = sys::driver(&card.device.instance_id)?;
        Ok(driver.provider.as_deref() == Some(PROVIDER))
    }

    fn take(&self, card: &Card) -> io::Result<()> {
        if self.bound_to_us(card)? {
            return Ok(());
        }
        let inf = self.paths.driver_inf(card.entry.bus);
        if !inf.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the AirDrop component is not installed",
            ));
        }
        let vendor = sys::driver(&card.device.instance_id)?;
        std::fs::create_dir_all(&self.paths.state)?;
        let taken = Taken {
            instance_id: card.device.instance_id.clone(),
            hardware_id: card.hardware_id.clone(),
            vendor_inf: vendor.inf,
            vendor_provider: vendor.provider,
        };
        std::fs::write(
            self.paths.taken(),
            serde_json::to_vec_pretty(&taken).map_err(io::Error::other)?,
        )?;
        self.back_up_wifi();
        info!("binding {} to {}", card.hardware_id, inf.display());
        if sys::bind(&card.hardware_id, &inf.to_string_lossy())? {
            warn!("Windows asks for a restart to finish taking the card");
        }
        self.wait_for(card, true)
    }

    fn give_back(&self, card: &Card) -> io::Result<()> {
        let taken = self.read_taken();
        if !self.bound_to_us(card)? {
            if taken.is_some() {
                self.restore_wifi();
                let _ = std::fs::remove_file(self.paths.taken());
            }
            return Ok(());
        }
        let windir = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let vendor_inf = taken
            .as_ref()
            .and_then(|t| t.vendor_inf.as_ref())
            .map(|inf| windir.join("INF").join(inf))
            .filter(|p| p.is_file());
        let mut result = match vendor_inf {
            Some(inf) => {
                info!("rebinding {} to {}", card.hardware_id, inf.display());
                sys::bind(&card.hardware_id, &inf.to_string_lossy()).map(|_| ())
            }
            None => Err(io::Error::other("no record of the vendor driver")),
        };
        if result.is_ok() {
            result = self.wait_for(card, false);
        }
        if let Err(e) = result {
            // Without the record, or if rebinding failed: remove the device
            // and let Windows install the best-ranked driver, which is the
            // vendor's (ours is ranked below any WHQL-signed one).
            warn!("{e}; reinstalling the device instead");
            sys::reinstall(&card.device.instance_id)?;
            self.wait_for(card, false)?;
        }
        self.restore_wifi();
        let _ = std::fs::remove_file(self.paths.taken());
        Ok(())
    }

    fn start_radio(&self, card: &Card) -> io::Result<Box<dyn Radio>> {
        Ok(Box::new(super::radio::WindowsRadio::start(
            &self.paths,
            card,
        )?))
    }
}
