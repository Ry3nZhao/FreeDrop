//! Which Wi-Fi cards AirDrop can use on Windows, and with which radio
//! program (`docs/AIRDROP.md` section 2.1, after nekodrop's compatibility
//! list and its register-proxy INF of 2026-12).

use crate::protocol::Bus;

/// A radio program, `freedrop-radio-<name>.exe` (GPL-2.0, `radios/`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Intel AX200 and later (nekodrop `iwxradio`).
    Iwx,
    /// Intel Wireless-AC 9560 at 8086:A370 (nekodrop `iwmradio`).
    Iwm,
    /// MediaTek MT7920/7921/7922 (nekodrop `mtkradio`).
    Mt792x,
    /// MediaTek MT7902/7925/7927 (nekodrop `mtradio`).
    Mt7925,
    /// Realtek RTL8852/8822/8821 PCIe and USB (devourer).
    Rtl,
    /// Realtek RTL8922AE (nekodrop `rtw89radio`).
    Rtw89,
}

impl Backend {
    pub fn program(self) -> &'static str {
        match self {
            Backend::Iwx => "freedrop-radio-iwx.exe",
            Backend::Iwm => "freedrop-radio-iwm.exe",
            Backend::Mt792x => "freedrop-radio-mt792x.exe",
            Backend::Mt7925 => "freedrop-radio-mt7925.exe",
            Backend::Rtl => "freedrop-radio-rtl.exe",
            Backend::Rtw89 => "freedrop-radio-rtw89.exe",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Backend::Iwx => "iwx",
            Backend::Iwm => "iwm",
            Backend::Mt792x => "mt792x",
            Backend::Mt7925 => "mt7925",
            Backend::Rtl => "rtl",
            Backend::Rtw89 => "rtw89",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// Bidirectional AirDrop recorded on real hardware.
    Tested,
    /// Built in upstream, not yet confirmed.
    Experimental,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub bus: Bus,
    pub vendor: u16,
    pub device: u16,
    pub name: &'static str,
    pub backend: Backend,
    pub support: Support,
}

impl Entry {
    /// The radio's command line (nekodrop's grammar, shared by its radios:
    /// channel, width, then chip flags). It serves `radio_link` on
    /// winawdl's pipe and finds the card through the register proxy or
    /// WinUSB itself.
    pub fn radio_args(&self, channel: u8) -> Vec<String> {
        let width = if channel <= 14 { 20 } else { 80 };
        let mut args = vec![channel.to_string(), "--width".into(), width.to_string()];
        match (self.backend, self.bus) {
            (Backend::Rtl, Bus::Usb) => {
                args.push("--usb".into());
                args.push(format!("{:04x}:{:04x}", self.vendor, self.device));
            }
            (Backend::Mt7925, _) if self.name.contains("MT7925") => args.push("--mt7925".into()),
            (Backend::Mt7925, _) if self.name.contains("MT7927") => args.push("--mt7927".into()),
            _ => {}
        }
        args
    }
}

const fn pci(device: u16, name: &'static str, backend: Backend, support: Support) -> Entry {
    Entry {
        bus: Bus::Pci,
        vendor: 0,
        device,
        name,
        backend,
        support,
    }
}

const fn with_vendor(mut entry: Entry, vendor: u16) -> Entry {
    entry.vendor = vendor;
    entry
}

const INTEL: u16 = 0x8086;
const REALTEK: u16 = 0x10EC;
const MEDIATEK: u16 = 0x14C3;
const QUALCOMM: u16 = 0x17CB;
/// ITTIM, which ships MediaTek MT7922 modules under its own vendor ID.
const ITTIM: u16 = 0x0B48;

use Backend::*;
use Support::*;

pub const CARDS: &[Entry] = &[
    with_vendor(pci(0x2723, "Intel Wi-Fi 6 AX200", Iwx, Tested), INTEL),
    with_vendor(pci(0x2725, "Intel Wi-Fi 6E AX210", Iwx, Tested), INTEL),
    with_vendor(pci(0x43F0, "Intel Wi-Fi 6 AX201", Iwx, Tested), INTEL),
    with_vendor(pci(0xA0F0, "Intel Wi-Fi 6 AX201", Iwx, Tested), INTEL),
    with_vendor(pci(0x02F0, "Intel Wi-Fi 6 AX201", Iwx, Tested), INTEL),
    with_vendor(pci(0x06F0, "Intel Wi-Fi 6 AX201", Iwx, Tested), INTEL),
    with_vendor(pci(0x34F0, "Intel Wi-Fi 6 AX201", Iwx, Tested), INTEL),
    with_vendor(
        pci(0x3DF0, "Intel Wireless-AC 9560", Iwx, Experimental),
        INTEL,
    ),
    with_vendor(pci(0x4DF0, "Intel Wi-Fi 6 AX201", Iwx, Tested), INTEL),
    with_vendor(pci(0x51F0, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(pci(0x51F1, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(pci(0x54F0, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(pci(0x7A70, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(pci(0x7AF0, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(pci(0x7E40, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(pci(0x7F70, "Intel Wi-Fi 6E AX211", Iwx, Tested), INTEL),
    with_vendor(
        pci(0x7740, "Intel Wi-Fi 6E AX203", Iwx, Experimental),
        INTEL,
    ),
    with_vendor(pci(0xE440, "Intel Wi-Fi 7 BE201", Iwx, Experimental), INTEL),
    with_vendor(
        pci(0xA370, "Intel Wireless-AC 9560", Iwm, Experimental),
        INTEL,
    ),
    with_vendor(pci(0x272B, "Intel Wi-Fi 7 BE200", Iwx, Experimental), INTEL),
    with_vendor(pci(0xA840, "Intel Wi-Fi 7 BE201", Iwx, Experimental), INTEL),
    with_vendor(pci(0xC852, "Realtek RTL8852CE", Rtl, Tested), REALTEK),
    with_vendor(pci(0xB852, "Realtek RTL8852BE", Rtl, Tested), REALTEK),
    with_vendor(pci(0xB85B, "Realtek RTL8852BE", Rtl, Tested), REALTEK),
    with_vendor(pci(0xC822, "Realtek RTL8822CE", Rtl, Experimental), REALTEK),
    with_vendor(pci(0xC821, "Realtek RTL8821CE", Rtl, Experimental), REALTEK),
    with_vendor(pci(0x8922, "Realtek RTL8922AE", Rtw89, Tested), REALTEK),
    with_vendor(pci(0x892B, "Realtek RTL8922AE", Rtw89, Tested), REALTEK),
    with_vendor(
        pci(0x0616, "MediaTek MT7922 (RZ616)", Mt792x, Tested),
        MEDIATEK,
    ),
    with_vendor(pci(0x7922, "MediaTek MT7922", Mt792x, Tested), MEDIATEK),
    with_vendor(
        pci(0x7922, "MediaTek MT7922 (ITTIM)", Mt792x, Tested),
        ITTIM,
    ),
    with_vendor(pci(0x7920, "MediaTek MT7920", Mt792x, Tested), MEDIATEK),
    with_vendor(pci(0x7961, "MediaTek MT7921", Mt792x, Tested), MEDIATEK),
    with_vendor(
        pci(0x0608, "MediaTek MT7921 (RZ608)", Mt792x, Tested),
        MEDIATEK,
    ),
    with_vendor(
        pci(0x7902, "MediaTek MT7902", Mt7925, Experimental),
        MEDIATEK,
    ),
    with_vendor(pci(0x7925, "MediaTek MT7925", Mt7925, Tested), MEDIATEK),
    with_vendor(
        pci(0x0717, "MediaTek MT7925 (RZ717)", Mt7925, Tested),
        MEDIATEK,
    ),
    with_vendor(
        pci(0x7927, "MediaTek MT7927", Mt7925, Experimental),
        MEDIATEK,
    ),
    with_vendor(
        pci(0x6639, "MediaTek MT7927", Mt7925, Experimental),
        MEDIATEK,
    ),
    with_vendor(
        pci(0x0738, "MediaTek MT7927 (RZ738)", Mt7925, Experimental),
        MEDIATEK,
    ),
    Entry {
        bus: Bus::Usb,
        vendor: 0x2357,
        device: 0x0150,
        name: "TP-Link Archer TX20U / RTL8832CU (USB)",
        backend: Rtl,
        support: Tested,
    },
    Entry {
        bus: Bus::Usb,
        vendor: 0x0BDA,
        device: 0xC820,
        name: "Realtek RTL8821CU (USB)",
        backend: Rtl,
        support: Experimental,
    },
    Entry {
        bus: Bus::Usb,
        vendor: 0x0BDA,
        device: 0xC811,
        name: "Realtek RTL8811CU (USB)",
        backend: Rtl,
        support: Experimental,
    },
];

/// A device as Windows lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// `PCI\VEN_17CB&DEV_1107&SUBSYS_E0F7105B&REV_01\4&...`
    pub instance_id: String,
    pub hardware_ids: Vec<String>,
}

/// What [`find`] made of the devices present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Card {
        device: Device,
        entry: &'static Entry,
        /// The generic ID the driver is bound by: `PCI\VEN_xxxx&DEV_yyyy`.
        hardware_id: String,
    },
    /// No card AirDrop can use; the reason names what was found.
    None(String),
}

/// Bus, vendor and device of a hardware ID.
pub fn parse_id(id: &str) -> Option<(Bus, u16, u16)> {
    let upper = id.to_ascii_uppercase();
    let hex = |key: &str| -> Option<u16> {
        let start = upper.find(key)? + key.len();
        u16::from_str_radix(upper.get(start..start + 4)?, 16).ok()
    };
    if upper.starts_with("PCI\\") {
        Some((Bus::Pci, hex("VEN_")?, hex("DEV_")?))
    } else if upper.starts_with("USB\\") {
        Some((Bus::Usb, hex("VID_")?, hex("PID_")?))
    } else {
        None
    }
}

/// The first supported card among `devices`, or why there is none.
pub fn find(devices: &[Device]) -> Found {
    let mut qualcomm = None;
    for device in devices {
        let Some((bus, vendor, product)) = device.hardware_ids.iter().find_map(|id| parse_id(id))
        else {
            continue;
        };
        if let Some(entry) = CARDS
            .iter()
            .find(|e| e.bus == bus && e.vendor == vendor && e.device == product)
        {
            // RTL8821CU: only the Wi-Fi function, not its Bluetooth one.
            if bus == Bus::Usb
                && device.instance_id.to_ascii_uppercase().contains("&MI_")
                && !device.instance_id.to_ascii_uppercase().contains("&MI_02")
            {
                continue;
            }
            let hardware_id = match bus {
                Bus::Pci => format!("PCI\\VEN_{vendor:04X}&DEV_{product:04X}"),
                // A composite device's Wi-Fi function is bound on its own.
                Bus::Usb => {
                    let upper = device.instance_id.to_ascii_uppercase();
                    let function = upper
                        .find("&MI_")
                        .and_then(|at| upper.get(at..at + 6))
                        .unwrap_or("");
                    format!("USB\\VID_{vendor:04X}&PID_{product:04X}{function}")
                }
            };
            return Found::Card {
                device: device.clone(),
                entry,
                hardware_id,
            };
        }
        if bus == Bus::Pci && vendor == QUALCOMM {
            qualcomm = Some(product);
        }
    }
    // Shown as they are in FreeDrop's settings: whole sentences, no paths.
    // Why WCN7850 is out: docs/WCN7850-FEASIBILITY.md; the list: docs/AIRDROP.md
    // section 2.1.
    Found::None(match qualcomm {
        Some(0x1107) => "this Wi-Fi card (Qualcomm WCN7850) cannot do AirDrop: its firmware \
                         is not known to run AWDL"
            .into(),
        Some(product) => format!(
            "this Wi-Fi card (Qualcomm 17CB:{product:04X}) cannot do AirDrop: Qualcomm cards \
             cannot run AWDL"
        ),
        None => "no Wi-Fi card that can do AirDrop was found".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(instance: &str, ids: &[&str]) -> Device {
        Device {
            instance_id: instance.into(),
            hardware_ids: ids.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn the_dev_machine_card_is_refused_with_a_reason() {
        let wcn = device(
            r"PCI\VEN_17CB&DEV_1107&SUBSYS_E0F7105B&REV_01\4&1",
            &[
                r"PCI\VEN_17CB&DEV_1107&SUBSYS_E0F7105B&REV_01",
                r"PCI\VEN_17CB&DEV_1107",
            ],
        );
        match find(&[wcn]) {
            Found::None(reason) => assert!(reason.contains("WCN7850")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn supported_cards_are_found() {
        let ax210 = device(
            r"PCI\VEN_8086&DEV_2725&SUBSYS_00248086&REV_1A\4&2",
            &[r"PCI\VEN_8086&DEV_2725&SUBSYS_00248086&REV_1A"],
        );
        let Found::Card {
            entry, hardware_id, ..
        } = find(&[ax210])
        else {
            panic!()
        };
        assert_eq!(entry.backend, Backend::Iwx);
        assert_eq!(hardware_id, r"PCI\VEN_8086&DEV_2725");

        let usb = device(
            r"USB\VID_2357&PID_0150\00e04c000001",
            &[r"USB\VID_2357&PID_0150&REV_0000"],
        );
        let Found::Card { entry, .. } = find(&[usb]) else {
            panic!()
        };
        assert_eq!(entry.bus, Bus::Usb);
    }

    #[test]
    fn only_the_wifi_function_of_a_combo_usb_card() {
        let bt = device(
            r"USB\VID_0BDA&PID_C820&MI_00\6&1",
            &[r"USB\VID_0BDA&PID_C820&MI_00"],
        );
        let wifi = device(
            r"USB\VID_0BDA&PID_C820&MI_02\6&2",
            &[r"USB\VID_0BDA&PID_C820&MI_02"],
        );
        assert!(matches!(find(std::slice::from_ref(&bt)), Found::None(_)));
        let Found::Card {
            device,
            hardware_id,
            ..
        } = find(&[bt, wifi.clone()])
        else {
            panic!()
        };
        assert_eq!(device, wifi);
        assert_eq!(hardware_id, r"USB\VID_0BDA&PID_C820&MI_02");
    }

    #[test]
    fn radio_command_lines() {
        let usb = CARDS.iter().find(|e| e.vendor == 0x2357).unwrap();
        assert_eq!(
            usb.radio_args(149),
            ["149", "--width", "80", "--usb", "2357:0150"]
        );
        let mt7927 = CARDS.iter().find(|e| e.device == 0x6639).unwrap();
        assert_eq!(mt7927.radio_args(6), ["6", "--width", "20", "--mt7927"]);
    }

    /// The register proxy's INF binds exactly the PCIe cards listed here.
    #[test]
    fn the_regproxy_inf_matches_the_catalog() {
        let inf = include_str!("../../../installer/airdrop/driver/regproxy/freedrop_regproxy.inf");
        let mut in_inf: Vec<(u16, u16)> = inf
            .lines()
            .filter(|l| l.contains("= RegProxy,"))
            .filter_map(|l| parse_id(l.split(',').nth(1)?.trim()))
            .map(|(_, v, d)| (v, d))
            .collect();
        let mut in_catalog: Vec<(u16, u16)> = CARDS
            .iter()
            .filter(|e| e.bus == Bus::Pci)
            .map(|e| (e.vendor, e.device))
            .collect();
        in_inf.sort();
        in_catalog.sort();
        assert_eq!(in_inf, in_catalog);

        let usb = include_str!("../../../installer/airdrop/driver/winusb/freedrop_winusb.inf");
        for entry in CARDS.iter().filter(|e| e.bus == Bus::Usb) {
            let id = format!("USB\\VID_{:04X}&PID_{:04X}", entry.vendor, entry.device);
            assert!(usb.contains(&id), "{id}");
        }
    }

    #[test]
    fn catalog_has_no_duplicates() {
        for (i, a) in CARDS.iter().enumerate() {
            for b in &CARDS[i + 1..] {
                assert!(
                    !(a.bus == b.bus && a.vendor == b.vendor && a.device == b.device),
                    "{a:?}"
                );
            }
        }
    }
}
