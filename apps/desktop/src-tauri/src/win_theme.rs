//! Windows 11 look: Mica behind the (transparent) webview and the user's accent colour, so the
//! UI can draw itself the way built-in Windows apps do. Windows only; other platforms keep their
//! own styling (the UI only switches to the Fluent theme when `get_platform` says "windows").

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::WebviewWindow;

/// Whether Mica could be applied to the main window (Windows 11). Without it the UI paints an
/// opaque background itself (Windows 10).
static MICA: AtomicBool = AtomicBool::new(false);

pub fn apply_backdrop(window: &WebviewWindow) {
    // `None`: leave light/dark to the window theme, which follows the system.
    match window_vibrancy::apply_mica(window, None) {
        Ok(()) => MICA.store(true, Ordering::Relaxed),
        Err(e) => eprintln!("freedrop: no Mica backdrop ({e}); using an opaque background"),
    }
}

/// The accent palette Windows derives from the user's accent colour, as `#rrggbb`.
/// Built-in apps fill with `dark1` in light mode and `light2` in dark mode.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct AccentPalette {
    pub light3: String,
    pub light2: String,
    pub light1: String,
    pub base: String,
    pub dark1: String,
    pub dark2: String,
    pub dark3: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemTheme {
    pub mica: bool,
    pub accent: Option<AccentPalette>,
}

/// `AccentPalette` is eight RGBA quadruples: light3, light2, light1, base, dark1, dark2, dark3, (unused).
fn parse_palette(bytes: &[u8]) -> Option<AccentPalette> {
    if bytes.len() < 28 {
        return None;
    }
    let c = |i: usize| {
        format!(
            "#{:02x}{:02x}{:02x}",
            bytes[i * 4],
            bytes[i * 4 + 1],
            bytes[i * 4 + 2]
        )
    };
    Some(AccentPalette {
        light3: c(0),
        light2: c(1),
        light1: c(2),
        base: c(3),
        dark1: c(4),
        dark2: c(5),
        dark3: c(6),
    })
}

fn read_accent() -> Option<AccentPalette> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent")
        .ok()?;
    let value = key.get_raw_value("AccentPalette").ok()?;
    parse_palette(&value.bytes)
}

pub fn system_theme() -> SystemTheme {
    SystemTheme {
        mica: MICA.load(Ordering::Relaxed),
        accent: read_accent(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_blue_palette() {
        // The palette Windows ships for its default blue accent.
        let bytes: [u8; 32] = [
            0x99, 0xeb, 0xff, 0, 0x4c, 0xc2, 0xff, 0, 0x00, 0x91, 0xf8, 0, 0x00, 0x78, 0xd4, 0,
            0x00, 0x67, 0xc0, 0, 0x00, 0x3e, 0x92, 0, 0x00, 0x1a, 0x68, 0, 0xf7, 0x63, 0x0c, 0,
        ];
        let p = parse_palette(&bytes).unwrap();
        assert_eq!(p.base, "#0078d4");
        assert_eq!(p.light2, "#4cc2ff");
        assert_eq!(p.dark1, "#0067c0");
        assert_eq!(p.dark3, "#001a68");
        assert!(parse_palette(&bytes[..20]).is_none());
    }
}
