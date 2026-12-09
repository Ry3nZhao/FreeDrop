//! The keyboard's settings (`config.json`, written by FreeDrop's settings page in the main process
//! and read by the keyboard) and its own state (`state.json`, written by the keyboard only).
//!
//! Both are small JSON files replaced atomically (write to a temporary file, then rename), so a
//! reader never sees half a file. Unknown or missing fields take their defaults, so older and newer
//! versions read each other's files.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::layout::{Choice, SplitMode};

pub const CONFIG_FILE: &str = "config.json";
pub const STATE_FILE: &str = "state.json";
pub const USER_FILE: &str = "user.txt";
pub const TOUCH_FILE: &str = "touch.txt";

/// Dictionary size the user chose (docs/IME-DESIGN.md, section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Lite,
    #[default]
    Standard,
    Full,
}

/// Every layer file there is, in loading order.
pub const LAYERS: [&str; 3] = ["base.lex", "ext.lex", "tencent.lex"];

impl Tier {
    /// The layer files this tier loads, in order.
    pub fn layers(self) -> &'static [&'static str] {
        match self {
            Tier::Lite => &LAYERS[..1],
            Tier::Standard => &LAYERS[..2],
            Tier::Full => &LAYERS[..3],
        }
    }
}

/// How strongly the prediction moves the borders between keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TouchAreas {
    Off,
    #[default]
    Standard,
    Strong,
}

impl TouchAreas {
    pub fn lambda(self) -> f32 {
        match self {
            TouchAreas::Off => 0.0,
            TouchAreas::Standard => 1.0,
            TouchAreas::Strong => 1.6,
        }
    }
}

/// Room between the keys and the left, right and bottom edges of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeMargin {
    /// Standard, or wider on screens with large rounded corners (curved phones have them).
    #[default]
    Auto,
    None,
    Standard,
    Wide,
}

impl EdgeMargin {
    /// (side, bottom) in dp, given the radius of the screen's bottom corners in dp (0: unknown).
    pub fn dp(self, corner_radius_dp: f32) -> (f32, f32) {
        match self {
            EdgeMargin::None => (0.0, 0.0),
            EdgeMargin::Standard => (8.0, 6.0),
            EdgeMargin::Wide => (16.0, 12.0),
            EdgeMargin::Auto if corner_radius_dp >= 40.0 => (14.0, 10.0),
            EdgeMargin::Auto if corner_radius_dp >= 24.0 => (11.0, 8.0),
            EdgeMargin::Auto => (8.0, 6.0),
        }
    }
}

/// A text replacement: typing `code` offers `phrase` (docs/IME-IOS-PARITY.md, section 3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcut {
    pub code: String,
    pub phrase: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub tier: Tier,
    /// Learn word frequencies on this device (never in password or no-learning fields).
    pub learning: bool,
    /// Hand what is copied to FreeDrop's shared clipboard (FreeDrop's own switch still decides).
    pub relay_clipboard: bool,
    pub touch_areas: TouchAreas,
    /// Learn where this user touches each key.
    pub personal_touch: bool,
    /// Draw the effective touch areas (developer aid).
    pub show_touch_areas: bool,
    /// Two spaces type a full stop.
    pub double_space: bool,
    /// Capital letter at the start of an English sentence.
    pub auto_cap: bool,
    pub split: SplitMode,
    pub edge_margin: EdgeMargin,
    /// Key clicks (the system's sound effects; silent and vibrate modes still win).
    pub sound: bool,
    /// Vibrate on key presses (the system's touch feedback setting still applies).
    pub haptics: bool,
    /// Fuzzy pinyin pairs turned on, by name (`"z-zh"`, see `freedrop_ime::Rule`).
    pub fuzzy: Vec<String>,
    /// Text replacements.
    pub shortcuts: Vec<Shortcut>,
    /// Increased by "clear learned data"; the keyboard clears its memory when it sees a new value.
    pub clear_generation: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            tier: Tier::Standard,
            learning: true,
            relay_clipboard: true,
            touch_areas: TouchAreas::Standard,
            personal_touch: true,
            show_touch_areas: false,
            double_space: true,
            auto_cap: true,
            split: SplitMode::Auto,
            edge_margin: EdgeMargin::Auto,
            sound: false,
            haptics: true,
            fuzzy: Vec::new(),
            shortcuts: Vec::new(),
            clear_generation: 0,
        }
    }
}

/// What the keyboard remembers between uses (not a setting).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Chinese (true) or English input when the keyboard last closed.
    pub chinese: bool,
    /// Floating keyboard per posture ("phone", "large"): before version 1.1, read as a fallback
    /// for `forms`.
    pub floating: HashMap<String, bool>,
    /// The form picked in the "⋯" menu per class of posture (`PlanInput::class`).
    pub forms: HashMap<String, Choice>,
    /// Position of the floating keyboard per class of posture, window pixels.
    pub floating_pos: HashMap<String, (f32, f32)>,
    /// Emoji typed lately, most recent first.
    pub recent_emoji: Vec<String>,
    /// The last `clear_generation` acted on.
    pub cleared_generation: u32,
}

impl Default for State {
    fn default() -> Self {
        State {
            chinese: true,
            floating: HashMap::new(),
            forms: HashMap::new(),
            floating_pos: HashMap::new(),
            recent_emoji: Vec::new(),
            cleared_generation: 0,
        }
    }
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes `bytes` to `path` through a temporary file and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The settings file plus when it was last read.
pub struct ConfigFile {
    path: PathBuf,
    seen: Option<SystemTime>,
    pub config: Config,
}

impl ConfigFile {
    /// `dir` is `filesDir/ime`.
    pub fn open(dir: &Path) -> Self {
        let path = dir.join(CONFIG_FILE);
        let seen = modified(&path);
        let config = read_json(&path);
        ConfigFile { path, seen, config }
    }

    /// Reads the file again if it changed since the last read; true when the settings changed.
    pub fn reload(&mut self) -> bool {
        let now = modified(&self.path);
        if now == self.seen {
            return false;
        }
        self.seen = now;
        let config: Config = read_json(&self.path);
        let changed = config != self.config;
        self.config = config;
        changed
    }
}

pub fn load_config(dir: &Path) -> Config {
    read_json(&dir.join(CONFIG_FILE))
}

pub fn save_config(dir: &Path, config: &Config) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(config).map_err(io::Error::other)?;
    write_atomic(&dir.join(CONFIG_FILE), &json)
}

pub fn load_state(data_dir: &Path) -> State {
    read_json(&data_dir.join(STATE_FILE))
}

pub fn save_state(data_dir: &Path, state: &State) -> io::Result<()> {
    let json = serde_json::to_vec(state).map_err(io::Error::other)?;
    write_atomic(&data_dir.join(STATE_FILE), &json)
}

/// "Clear learned data" from the settings page: deletes the learned words and touch offsets and
/// tells a running keyboard (by a new `clear_generation`) to forget what it holds in memory.
pub fn clear_learned(config_dir: &Path, data_dir: &Path) -> io::Result<()> {
    let mut config = load_config(config_dir);
    config.clear_generation = config.clear_generation.wrapping_add(1);
    save_config(config_dir, &config)?;
    for f in [USER_FILE, TOUCH_FILE] {
        match std::fs::remove_file(data_dir.join(f)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fdkb-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn defaults_and_partial_files() {
        let d = temp_dir("cfg");
        assert_eq!(load_config(&d), Config::default());
        std::fs::write(
            d.join(CONFIG_FILE),
            br#"{"tier":"full","learning":false,"future":1}"#,
        )
        .unwrap();
        let c = load_config(&d);
        assert_eq!(c.tier, Tier::Full);
        assert!(!c.learning);
        assert!(c.relay_clipboard);
        assert_eq!(Tier::Full.layers(), &["base.lex", "ext.lex", "tencent.lex"]);
    }

    #[test]
    fn clearing_bumps_the_generation_and_deletes() {
        let d = temp_dir("clear");
        std::fs::write(d.join(USER_FILE), b"w x").unwrap();
        clear_learned(&d, &d).unwrap();
        assert_eq!(load_config(&d).clear_generation, 1);
        assert!(!d.join(USER_FILE).exists());
        clear_learned(&d, &d).unwrap();
        assert_eq!(load_config(&d).clear_generation, 2);
    }

    #[test]
    fn state_round_trips() {
        let d = temp_dir("state");
        let mut s = State {
            chinese: false,
            ..Default::default()
        };
        s.floating_pos.insert("phone".into(), (10.0, 20.0));
        save_state(&d, &s).unwrap();
        assert_eq!(load_state(&d), s);
    }
}
