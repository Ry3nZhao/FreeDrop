//! The keyboard's behaviour: composition, keys, gestures, timers, the candidate bar's state.
//!
//! Typing model (Chinese): letters build up a composition shown in the text field; the engine reads
//! it as pinyin and lists candidates. Space takes the first candidate, a tap takes any; a candidate
//! that covers only the first syllables leaves the rest to choose next. Enter types the letters
//! themselves. Right after space took a candidate, delete brings the letters back.
//!
//! Every event returns a [`Frame`]: the edits for the text field, and what to draw.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use freedrop_ime::{Candidate, Decoded, Engine, Lexicon, Rule};

use crate::clip;
use crate::config::{self, ConfigFile, EdgeMargin, State, Tier};
use crate::draw::{self, ClipRow, ClipScene, Palette, Popup, Scene, Shift};
use crate::emoji;
use crate::frame::{self, Action, Bar, Frame, Layout, Node, keycode};
use crate::layout::{self, Choice, Form, HANDLE_DP, Hinge, KeyKind, Page, Plan, PlanInput, Rect};
use crate::strings::Lang;
use crate::touch::{self, TouchModel};
use crate::variants;

/// `EditorInfo` and `InputType` constants the keyboard reads.
mod android {
    pub const TYPE_MASK_CLASS: u32 = 0xf;
    pub const TYPE_CLASS_TEXT: u32 = 1;
    pub const TYPE_CLASS_NUMBER: u32 = 2;
    pub const TYPE_CLASS_PHONE: u32 = 3;
    pub const TYPE_CLASS_DATETIME: u32 = 4;
    pub const TYPE_MASK_VARIATION: u32 = 0xff0;
    pub const TYPE_TEXT_VARIATION_PASSWORD: u32 = 0x80;
    pub const TYPE_TEXT_VARIATION_VISIBLE_PASSWORD: u32 = 0x90;
    pub const TYPE_TEXT_VARIATION_WEB_PASSWORD: u32 = 0xe0;
    pub const TYPE_NUMBER_VARIATION_PASSWORD: u32 = 0x10;
    pub const TYPE_TEXT_FLAG_MULTI_LINE: u32 = 0x20000;
    pub const IME_MASK_ACTION: u32 = 0xff;
    pub const IME_ACTION_NONE: u16 = 1;
    pub const IME_FLAG_NO_PERSONALIZED_LEARNING: u32 = 0x0100_0000;
    pub const IME_FLAG_NO_ENTER_ACTION: u32 = 0x4000_0000;
}

/// Timings, ms.
const LONG_PRESS: i64 = 380;
const REPEAT_START: i64 = 400;
const REPEAT_SLOW: i64 = 70;
const REPEAT_FAST: i64 = 35;
const REPEAT_FAST_AFTER: u32 = 15;
/// Held this many repeats (about 1.8 s), delete takes a word at a time, every `REPEAT_WORD` ms.
const DELETE_WORD_AFTER: u32 = 25;
const REPEAT_WORD: i64 = 120;
const DOUBLE_SPACE: i64 = 450;
const DOUBLE_SHIFT: i64 = 350;
/// Most predictions offered after a word, and how many are looked at to find them.
const PREDICTIONS: usize = 5;
const PREDICT_POOL: usize = 24;
/// A one-character prediction is offered only for a pair the user has typed this often.
const SINGLE_CHAR_TIMES: u32 = 2;

const Q_UNDO: u8 = 1;
const Q_DOUBLE_SPACE: u8 = 2;
const Q_CAPS: u8 = 3;

pub const TOUCH_DOWN: i32 = 0;
pub const TOUCH_MOVE: i32 = 1;
pub const TOUCH_UP: i32 = 2;
pub const TOUCH_CANCEL: i32 = 3;

/// Voice input states reported by the shell (`Keyboard::voice`).
pub const VOICE_LISTENING: i32 = 0;
pub const VOICE_PARTIAL: i32 = 1;
pub const VOICE_FINAL: i32 = 2;
pub const VOICE_END: i32 = 3;

/// The keyboard's window, as the shell reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub width: f32,
    pub height: f32,
    pub density: f32,
    pub font_scale: f32,
    pub inset_left: f32,
    pub inset_right: f32,
    pub inset_bottom: f32,
    pub hinge: Option<Hinge>,
    pub night: bool,
    /// Radius of the screen's bottom corners, px (0: square or unknown).
    pub corner_radius: f32,
}

#[derive(Debug, Clone)]
struct Press {
    c: u8,
    alts: Vec<(u8, f32)>,
}

#[derive(Debug, Clone)]
struct Pointer {
    id: i32,
    x: f32,
    y: f32,
    key: Option<usize>,
    alts: Vec<(u8, f32)>,
    long_fired: bool,
    last_x: f32,
    last_y: f32,
    moved: bool,
    /// Slid from the key first touched to another (no personal offset is learned from it).
    slid: bool,
    /// Pressed a page key: the page it came from. The page changed at touch down; the finger may
    /// slide to a key of the new page and type it on release, then the page goes back.
    page_from: Option<Page>,
    /// Flicked down (large screens): release types the key's flick character.
    flick: bool,
}

#[derive(Debug, Clone)]
enum Pending {
    Undo {
        typed: String,
        presses: Vec<Press>,
    },
    DoubleSpace {
        now: i64,
    },
    Caps,
    Clipboard,
    DeleteWord,
    /// A text replacement: `code` is checked before the cursor, then becomes `phrase`.
    Replace {
        code: String,
        phrase: String,
        space: bool,
    },
    /// Delete right after a replacement: `typed` back to `original`.
    Revert {
        typed: String,
        original: String,
    },
}

const QUERY_CLIPBOARD: u8 = 4;
const Q_DELETE_WORD: u8 = 5;
const Q_REPLACE: u8 = 6;
const Q_REVERT: u8 = 7;
/// Accessibility ids of the clipboard panel's and the menu's rows start here (keys are 1..).
const CLIP_NODE_BASE: u32 = 1000;
const MENU_NODE_BASE: u32 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarMode {
    Idle,
    Candidates,
    Predictions,
    /// The emoji panel covers the keys.
    Emoji,
}

/// A row of the "⋯" menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuItem {
    Form(Choice),
    Settings,
}

#[derive(Default)]
struct Out {
    actions: Vec<Action>,
    query: Option<(u8, Pending, Action)>,
    layout: bool,
    bar: bool,
    redraw: bool,
}

impl Out {
    fn act(&mut self, a: Action) {
        self.actions.push(a);
    }
    fn all(&mut self) {
        self.layout = true;
        self.bar = true;
        self.redraw = true;
    }
}

pub struct Keyboard {
    lang: Lang,
    data_dir: PathBuf,
    config: ConfigFile,
    state: State,
    degraded: bool,

    engine: Option<Engine>,
    loading: bool,
    /// The tier whose layers are open (or being opened).
    tier: Option<Tier>,
    /// A tier whose layers could not be opened: not asked for again until the tier changes
    /// (a broken file would otherwise be retried on every refresh).
    failed: Option<Tier>,

    window: Option<Window>,
    plan: Option<Plan>,
    float_pos: Option<(f32, f32)>,
    touch: TouchModel,
    offsets: HashMap<String, HashMap<String, [f32; 2]>>,

    page: Page,
    chinese: bool,
    /// Password, number and phone fields: no Chinese, no learning.
    plain_only: bool,
    /// A password field: no clipboard panel.
    password: bool,
    learn_here: bool,
    enter_action: u16,

    presses: Vec<Press>,
    committed: String,
    /// (text, reading) of each candidate picked in this composition, for learning.
    pieces: Vec<(String, Vec<u16>)>,
    decoded: Option<Decoded>,
    predictions: Vec<String>,
    last_text: String,
    undo: Option<(String, Vec<Press>)>,
    pending_touch: Option<(usize, f32, f32)>,
    last_space_at: i64,
    last_shift_at: i64,
    shift: Shift,
    letters: Option<[f32; 26]>,

    bar_mode: BarMode,
    expanded: bool,

    pointers: Vec<Pointer>,
    long_at: Option<i64>,
    repeat_at: Option<i64>,
    delete_repeats: u32,
    cursor_mode: bool,
    /// In the trackpad, the cursor moves extend a selection (another finger, or holding still).
    selecting: bool,
    /// The trackpad moved the cursor since it started.
    cursor_moved: bool,
    cursor_acc: (f32, f32),
    drag: Option<(f32, f32)>,
    pressed: Option<usize>,
    preview: Option<(usize, String, bool)>,

    pending: Option<(u8, Pending)>,
    /// Time of the last touch or timer event, uptime ms.
    clock: i64,

    /// Memory only (see `clip`).
    clips: clip::Clips,
    clip_open: bool,
    clip_pressed: Option<clip::Row>,

    /// The "⋯" menu, drawn over the keys like the clipboard panel.
    menu_open: bool,
    menu_pressed: Option<MenuItem>,
    /// A new form waits for the composition to end (keys never move under typing fingers).
    form_held: bool,
    /// Voice input is listening; `voice_shown` while its partial text is the composing text.
    voice: bool,
    voice_shown: bool,
    /// The emoji panel's items while it is open.
    emoji: Vec<String>,
    /// A long press's row of variants, and the pointer holding it.
    popup: Option<Popup>,
    popup_owner: Option<i32>,
    /// The pointer holding shift, and whether a letter was typed meanwhile (then shift ends with
    /// the release).
    shift_held: Option<i32>,
    shift_used: bool,
    /// The symbol page was opened by a tap on the letters page: a space after something typed
    /// there goes back to the letters (an apostrophe at once).
    symbols_return: bool,
    symbols_typed: bool,
    /// English: the letters typed since the last other key (for text replacement).
    en_word: String,
    /// The code whose phrase the bar offers.
    replace_offer: Option<String>,
    /// (typed, original) of the last replacement, undone by an immediate delete.
    revert: Option<(String, String)>,
    /// Fuzzy pinyin pairs the engine was given.
    fuzzy_applied: Option<Vec<String>>,
}

impl Keyboard {
    /// `config_dir` holds `config.json` (filesDir/ime), `data_dir` everything the keyboard writes
    /// (noBackupFilesDir/ime).
    pub fn new(config_dir: &Path, data_dir: &Path, lang: &str) -> Keyboard {
        let config = ConfigFile::open(config_dir);
        let state = config::load_state(data_dir);
        let offsets = std::fs::read_to_string(data_dir.join(config::TOUCH_FILE))
            .map(|s| touch::decode_offsets(&s))
            .unwrap_or_default();
        let chinese = state.chinese;
        Keyboard {
            lang: Lang::from_tag(lang),
            data_dir: data_dir.to_path_buf(),
            config,
            state,
            degraded: false,
            engine: None,
            loading: false,
            tier: None,
            failed: None,
            window: None,
            plan: None,
            float_pos: None,
            touch: TouchModel::default(),
            offsets,
            page: Page::Letters,
            chinese,
            plain_only: false,
            password: false,
            learn_here: true,
            enter_action: android::IME_ACTION_NONE,
            presses: Vec::new(),
            committed: String::new(),
            pieces: Vec::new(),
            decoded: None,
            predictions: Vec::new(),
            last_text: String::new(),
            undo: None,
            pending_touch: None,
            last_space_at: 0,
            last_shift_at: 0,
            shift: Shift::Off,
            letters: None,
            bar_mode: BarMode::Idle,
            expanded: false,
            pointers: Vec::new(),
            long_at: None,
            repeat_at: None,
            delete_repeats: 0,
            cursor_mode: false,
            selecting: false,
            cursor_moved: false,
            cursor_acc: (0.0, 0.0),
            drag: None,
            pressed: None,
            preview: None,
            pending: None,
            clock: 0,
            clips: clip::Clips::default(),
            clip_open: false,
            clip_pressed: None,
            menu_open: false,
            menu_pressed: None,
            form_held: false,
            voice: false,
            voice_shown: false,
            emoji: Vec::new(),
            popup: None,
            popup_owner: None,
            shift_held: None,
            shift_used: false,
            symbols_return: false,
            symbols_typed: false,
            en_word: String::new(),
            replace_offer: None,
            revert: None,
            fuzzy_applied: None,
        }
    }

    /// A keyboard that types letters directly, without the dictionary or saved data: what is left
    /// after the core failed (docs/IME-BRIDGE.md, section 3).
    pub fn degraded(
        config_dir: &Path,
        data_dir: &Path,
        lang: &str,
        window: Option<Window>,
    ) -> Keyboard {
        let mut k = Keyboard::new(config_dir, data_dir, lang);
        k.degraded = true;
        k.chinese = false;
        k.plain_only = true;
        k.learn_here = false;
        k.touch.personal = false;
        k.window = window;
        k.replan();
        k
    }

    pub fn window_info(&self) -> Option<Window> {
        self.window.clone()
    }

    // ------------------------------------------------------------------ dictionary

    /// The layer files the chosen tier needs.
    pub fn wanted_layers(&self) -> &'static [&'static str] {
        self.config.config.tier.layers()
    }

    pub fn user_path(&self) -> PathBuf {
        self.data_dir.join(config::USER_FILE)
    }

    /// Whether the learned words are already loaded (then only the layers change).
    pub fn has_engine(&self) -> bool {
        self.engine.is_some()
    }

    /// Installs opened dictionary layers (from the worker thread, under the keyboard's lock). The
    /// learned words are read the first time and kept when the layers change later.
    pub fn install(&mut self, layers: Vec<Lexicon>) -> std::io::Result<()> {
        if layers.is_empty() {
            return Err(std::io::Error::other("no dictionary layers"));
        }
        match &mut self.engine {
            Some(e) => e.set_layers(layers)?,
            None => {
                let user = freedrop_ime::UserDict::load(&self.user_path(), layers[0].syllables());
                self.engine = Some(Engine::from_layers(layers, user));
            }
        }
        self.loading = false;
        self.failed = None;
        self.tier = Some(self.config.config.tier);
        self.apply_learning();
        self.fuzzy_applied = None;
        self.apply_fuzzy();
        Ok(())
    }

    pub fn dictionary_failed(&mut self) {
        self.loading = false;
        self.failed = Some(self.config.config.tier);
    }

    fn want_dictionary(&mut self, out: &mut Out) {
        if self.degraded || self.loading || self.failed == Some(self.config.config.tier) {
            return;
        }
        if self.engine.is_none() || self.tier != Some(self.config.config.tier) {
            self.loading = true;
            out.act(Action::LoadDictionary);
        }
    }

    // ------------------------------------------------------------------ settings

    fn apply_learning(&mut self) {
        let on = self.config.config.learning && self.learn_here && !self.degraded;
        if let Some(e) = &mut self.engine {
            e.set_learning(on);
        }
    }

    fn apply_fuzzy(&mut self) {
        let want = &self.config.config.fuzzy;
        if self.fuzzy_applied.as_ref() == Some(want) {
            return;
        }
        if let Some(e) = &mut self.engine {
            let rules: Vec<Rule> = want.iter().filter_map(|n| Rule::from_name(n)).collect();
            e.set_fuzzy(&rules);
            self.fuzzy_applied = Some(want.clone());
        }
    }

    /// The phrase of a text replacement whose code is `code` (case ignored).
    fn shortcut_for(&self, code: &str) -> Option<String> {
        if code.is_empty() {
            return None;
        }
        self.config
            .config
            .shortcuts
            .iter()
            .find(|s| !s.phrase.is_empty() && s.code.trim().eq_ignore_ascii_case(code))
            .map(|s| s.phrase.clone())
    }

    /// English: offers the phrase of the word being typed, if it is a code.
    fn offer_replacement(&mut self) {
        self.replace_offer = None;
        if self.chinese || self.plain_only {
            return;
        }
        if let Some(p) = self.shortcut_for(&self.en_word) {
            self.predictions = vec![p];
            self.replace_offer = Some(self.en_word.clone());
        }
    }

    /// The offered replacement, while it is still what the bar shows: (code, phrase).
    fn live_offer(&self) -> Option<(String, String)> {
        let code = self.replace_offer.as_ref()?;
        let phrase = self.shortcut_for(code)?;
        (*code == self.en_word && self.predictions == [phrase.clone()])
            .then(|| (code.clone(), phrase))
    }

    fn start_replace(&mut self, out: &mut Out, code: String, phrase: String, space: bool) {
        self.replace_offer = None;
        out.query = Some((
            Q_REPLACE,
            Pending::Replace {
                code: code.clone(),
                phrase,
                space,
            },
            Action::QueryTextBefore {
                id: Q_REPLACE,
                n: utf16_len(&code),
            },
        ));
    }

    fn apply_config(&mut self, out: &mut Out) {
        let c = self.config.config.clone();
        self.apply_fuzzy();
        self.touch.lambda = c.touch_areas.lambda();
        self.touch.personal = c.personal_touch && self.learn_here && !self.degraded;
        self.apply_learning();
        if c.clear_generation != self.state.cleared_generation {
            if let Some(e) = &mut self.engine {
                let _ = e.clear_learned();
            }
            self.touch.offsets.clear();
            self.offsets.clear();
            self.state.cleared_generation = c.clear_generation;
            out.act(Action::Save);
        }
        self.want_dictionary(out);
    }

    fn reload_config(&mut self, out: &mut Out) {
        self.config.reload();
        self.apply_config(out);
    }

    // ------------------------------------------------------------------ layout

    fn base_input(&self) -> Option<PlanInput> {
        let w = self.window.as_ref()?;
        let mut i = PlanInput::new(w.width, w.height, w.density);
        i.hinge = w.hinge;
        Some(i)
    }

    /// The class of posture the "⋯" menu's choice is remembered for.
    fn class(&self) -> &'static str {
        self.base_input().map_or("phone", |i| i.class())
    }

    fn choice(&self) -> Option<Choice> {
        let class = self.class();
        if let Some(c) = self.state.forms.get(class) {
            return Some(*c);
        }
        // Before the menu there was only "floating", per "phone" / "large".
        let legacy = if class == "phone" { "phone" } else { "large" };
        self.state
            .floating
            .get(legacy)
            .copied()
            .filter(|f| *f)
            .map(|_| Choice::Floating)
    }

    fn replan(&mut self) {
        let Some(w) = &self.window else { return };
        let d = w.density;
        let edge = self.config.config.edge_margin;
        let (side, bottom) = if edge == EdgeMargin::None {
            (4.0, 4.0)
        } else {
            let (s, b) = edge.dp(w.corner_radius / d);
            (s.max(layout::SIDE_DP), b.max(layout::BOTTOM_DP))
        };
        // While pinyin is typed the form stays; it changes once the composition ends.
        let keep = if self.composing() {
            self.plan.as_ref().map(|p| p.form)
        } else {
            None
        };
        let input = PlanInput {
            width: w.width,
            height: w.height,
            density: d,
            hinge: w.hinge,
            page: self.page,
            chinese: self.chinese,
            choice: self.choice(),
            split: self.config.config.split,
            keep,
            inset_bottom: w.inset_bottom,
            inset_left: w.inset_left,
            inset_right: w.inset_right,
            margin_side: side * d,
            margin_bottom: bottom * d,
        };
        self.form_held = keep.is_some_and(|f| {
            layout::choose_form(&PlanInput {
                keep: None,
                ..input.clone()
            }) != f
        });
        let plan = layout::plan(&input);
        let old = self.plan.as_ref().map(|p| p.form);
        if old != Some(plan.form) {
            if let Some(f) = old {
                self.offsets.insert(
                    f.name().to_string(),
                    std::mem::take(&mut self.touch.offsets),
                );
            }
            self.touch.offsets = self
                .offsets
                .get(plan.form.name())
                .cloned()
                .unwrap_or_default();
        }
        if plan.form == Form::Floating {
            let pos = self
                .float_pos
                .or_else(|| self.state.floating_pos.get(self.class()).copied())
                .unwrap_or((plan.offset_x, f32::MAX));
            self.float_pos = Some(self.clamp_float(pos, &plan));
        } else {
            self.float_pos = None;
        }
        self.plan = Some(plan);
    }

    fn clamp_float(&self, (x, y): (f32, f32), plan: &Plan) -> (f32, f32) {
        let Some(w) = &self.window else { return (x, y) };
        let max_x = (w.width - plan.width).max(0.0);
        let max_y = (w.height - plan.height - w.inset_bottom).max(0.0);
        (x.clamp(0.0, max_x), y.clamp(0.0, max_y))
    }

    fn layout_section(&self, pal: &Palette) -> Option<Layout> {
        let p = self.plan.as_ref()?;
        let (x, y, full) = match self.float_pos {
            Some((x, y)) if p.form == Form::Floating => (x, y, true),
            _ => (p.offset_x, 0.0, false),
        };
        Some(Layout {
            form: p.form.code(),
            width: p.width,
            height: p.height,
            x,
            y,
            full_window: full,
            touch: [x, y, x + p.width, y + p.height],
            bar_top: 0.0,
            bar_height: p.bar_height,
            bar_spans: p.bar_spans.clone(),
            keys_top: p.bar_height,
            keys_bottom: p.strip_top,
            background: pal.bg,
        })
    }

    // ------------------------------------------------------------------ output

    fn palette(&self) -> Palette {
        Palette::new(self.window.as_ref().is_some_and(|w| w.night))
    }

    fn enter_label(&self) -> Option<&'static str> {
        self.lang.enter_label(self.enter_action)
    }

    fn zones(&self) -> Vec<(usize, f32, f32)> {
        let (Some(p), Some(w)) = (&self.plan, &self.window) else {
            return Vec::new();
        };
        if !self.config.config.show_touch_areas {
            return Vec::new();
        }
        let letters = self.letters_for_touch();
        let step = 2.0 * w.density;
        let mut out = Vec::new();
        let real = p.real_keys();
        for (i, k) in real.iter().enumerate() {
            if !k.is_letter() {
                continue;
            }
            let (mut lo, mut hi) = (f32::NAN, f32::NAN);
            let mut x = k.rect.l - 0.5 * k.rect.w();
            while x < k.rect.r + 0.5 * k.rect.w() {
                let r =
                    self.touch
                        .resolve(x, k.rect.cy(), real, letters.as_ref(), p.gap_x, p.gap_y);
                if r.is_some_and(|r| r.key == i) {
                    if lo.is_nan() {
                        lo = x;
                    }
                    hi = x;
                }
                x += step;
            }
            if !lo.is_nan() {
                out.push((i, lo, hi));
            }
        }
        out
    }

    /// The bar's buttons: the clipboard (left) and "⋯" (right); on the emoji panel, back to the
    /// keys and delete. Large screens add undo, redo and paste right of the clipboard.
    fn tools(&self) -> Vec<u8> {
        if self.bar_mode == BarMode::Emoji {
            return vec![frame::TOOL_KEYBOARD, frame::TOOL_DELETE];
        }
        let mut tools = Vec::new();
        if !self.password && !self.degraded {
            tools.push(frame::TOOL_CLIPBOARD);
        }
        if !self.degraded
            && self
                .plan
                .as_ref()
                .is_some_and(|p| matches!(p.form, Form::Centered | Form::Split))
        {
            tools.extend([frame::TOOL_UNDO, frame::TOOL_REDO, frame::TOOL_PASTE]);
        }
        tools.push(frame::TOOL_MORE);
        tools
    }

    // ------------------------------------------------------------------ clipboard panel

    /// The key area the panel covers.
    fn clip_area(&self) -> Option<Rect> {
        let p = self.plan.as_ref()?;
        let d = self.window.as_ref().map_or(1.0, |w| w.density);
        let (l, r, b) = p
            .real_keys()
            .iter()
            .filter(|k| !k.in_strip())
            .fold((f32::MAX, f32::MIN, f32::MIN), |a, k| {
                (a.0.min(k.rect.l), a.1.max(k.rect.r), a.2.max(k.rect.b))
            });
        (l < r).then(|| Rect::new(l, p.bar_height + 2.0 * d, r, b))
    }

    fn clip_rows(&self) -> Vec<(Rect, clip::Row)> {
        let d = self.window.as_ref().map_or(1.0, |w| w.density);
        self.clip_area()
            .map(|a| clip::rows(a, self.clips.shown().len(), d))
            .unwrap_or_default()
    }

    fn clip_scene(&self) -> Option<ClipScene> {
        let area = self.clip_area()?;
        let w = self.window.as_ref()?;
        let shown = self.clips.shown();
        let l = self.lang;
        let em = 15.0 * w.density * w.font_scale;
        let rows = self
            .clip_rows()
            .into_iter()
            .map(|(rect, row)| {
                let pressed = self.clip_pressed == Some(row);
                match row {
                    clip::Row::Item(i) => {
                        let it = shown[i];
                        let title = if it.sensitive {
                            l.clip_sensitive().to_string()
                        } else {
                            clip::preview(&it.text, (rect.w() - 24.0 * w.density) / em)
                        };
                        let detail = if it.remote {
                            format!("{} · {}", l.clip_remote(), l.ago(self.clock - it.at))
                        } else {
                            l.clip_current().to_string()
                        };
                        ClipRow {
                            rect,
                            title,
                            detail,
                            button: false,
                            pressed,
                            accent: false,
                        }
                    }
                    clip::Row::Clear | clip::Row::Back => ClipRow {
                        rect,
                        title: if row == clip::Row::Clear {
                            l.clip_clear()
                        } else {
                            l.clip_back()
                        }
                        .to_string(),
                        detail: String::new(),
                        button: true,
                        pressed,
                        accent: false,
                    },
                }
            })
            .collect();
        Some(ClipScene {
            area,
            rows,
            empty: shown.is_empty().then(|| l.clip_empty().to_string()),
        })
    }

    fn clip_action(&mut self, out: &mut Out, row: clip::Row) {
        match row {
            clip::Row::Item(i) => {
                if let Some(text) = self.clips.shown().get(i).map(|it| it.text.clone()) {
                    out.act(Action::Commit(text));
                    self.clip_open = false;
                    self.predictions.clear();
                    self.show_idle(out);
                }
            }
            clip::Row::Clear => self.clips.clear(),
            clip::Row::Back => self.clip_open = false,
        }
        out.all();
    }

    // ------------------------------------------------------------------ "⋯" menu

    fn menu_items(&self) -> Vec<MenuItem> {
        let mut v = vec![MenuItem::Form(Choice::Whole)];
        if self.base_input().is_some_and(|i| i.can_split()) {
            v.push(MenuItem::Form(Choice::Split));
        }
        v.push(MenuItem::Form(Choice::Floating));
        if self
            .base_input()
            .is_some_and(|i| layout::one_hand_available(&i))
        {
            v.push(MenuItem::Form(Choice::Left));
            v.push(MenuItem::Form(Choice::Right));
        }
        v.push(MenuItem::Settings);
        v
    }

    fn menu_rows(&self) -> Vec<(Rect, MenuItem)> {
        let Some(area) = self.clip_area() else {
            return Vec::new();
        };
        let d = self.window.as_ref().map_or(1.0, |w| w.density);
        let items = self.menu_items();
        let n = items.len() as f32;
        let gap = 6.0 * d;
        let h = ((area.h() - gap * (n + 1.0)) / n).min(52.0 * d);
        let w = area.w().min(360.0 * d);
        let l = area.cx() - w / 2.0;
        items
            .into_iter()
            .enumerate()
            .map(|(i, it)| {
                let t = area.t + gap + i as f32 * (h + gap);
                (Rect::new(l, t, l + w, t + h), it)
            })
            .collect()
    }

    fn current_choice(&self) -> Choice {
        let one_hand = self.plan.as_ref().and_then(|p| {
            p.keys
                .iter()
                .find(|k| *k.kind() == KeyKind::OneHand)
                .map(|k| k.text() == "left")
        });
        match (self.plan.as_ref().map(|p| p.form), one_hand) {
            (_, Some(true)) => Choice::Left,
            (_, Some(false)) => Choice::Right,
            (Some(Form::Split), _) => Choice::Split,
            (Some(Form::Floating), _) => Choice::Floating,
            _ => Choice::Whole,
        }
    }

    fn menu_scene(&self) -> Option<ClipScene> {
        let area = self.clip_area()?;
        let l = self.lang;
        let now = self.current_choice();
        let rows = self
            .menu_rows()
            .into_iter()
            .map(|(rect, it)| ClipRow {
                rect,
                title: match it {
                    MenuItem::Form(Choice::Whole) => l.menu_whole(),
                    MenuItem::Form(Choice::Split) => l.menu_split(),
                    MenuItem::Form(Choice::Floating) => l.menu_floating(),
                    MenuItem::Form(Choice::Left) => l.menu_left(),
                    MenuItem::Form(Choice::Right) => l.menu_right(),
                    MenuItem::Settings => l.menu_settings(),
                }
                .to_string(),
                detail: String::new(),
                button: true,
                pressed: self.menu_pressed == Some(it),
                accent: it == MenuItem::Form(now),
            })
            .collect();
        Some(ClipScene {
            area,
            rows,
            empty: None,
        })
    }

    fn menu_action(&mut self, out: &mut Out, item: MenuItem) {
        self.menu_open = false;
        match item {
            MenuItem::Settings => out.act(Action::OpenSettings),
            MenuItem::Form(c) => {
                if self.composing() {
                    self.commit_letters(out);
                }
                let class = self.class().to_string();
                self.state.forms.insert(class, c);
                self.float_pos = None;
                self.replan();
                out.act(Action::Save);
            }
        }
        out.all();
    }

    /// FreeDrop put a text from another device on the clipboard (seen by the shell).
    pub fn clip_synced(&mut self, text: &str, time: i64) -> Frame {
        let mut out = Out::default();
        self.clock = time;
        self.clips.synced(text, time);
        if self.clip_open {
            out.layout = true;
        }
        self.finish(out)
    }

    fn bar_section(&self) -> Bar {
        let (mode, items) = match self.bar_mode {
            BarMode::Idle => (frame::BAR_IDLE, Vec::new()),
            BarMode::Predictions => (frame::BAR_PREDICTIONS, self.predictions.clone()),
            BarMode::Emoji => (frame::BAR_EMOJI, self.emoji.clone()),
            BarMode::Candidates => (
                frame::BAR_CANDIDATES,
                self.decoded
                    .as_ref()
                    .map(|d| d.candidates.iter().map(|c| c.text.clone()).collect())
                    .unwrap_or_default(),
            ),
        };
        let corrected = self.bar_mode == BarMode::Candidates
            && self
                .decoded
                .as_ref()
                .and_then(|d| d.candidates.first())
                .is_some_and(|c| c.corrected);
        let expandable = self.bar_mode == BarMode::Candidates && items.len() > 1;
        Bar {
            mode,
            corrected,
            expandable,
            expanded: (self.expanded && expandable) || self.bar_mode == BarMode::Emoji,
            clipboard: self.clip_open,
            menu: self.menu_open,
            items,
            tools: self.tools(),
        }
    }

    fn finish(&mut self, mut out: Out) -> Frame {
        let pal = self.palette();
        let mut f = Frame {
            flags: if self.degraded { frame::F_DEGRADED } else { 0 },
            wake_at: match (self.long_at, self.repeat_at) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => -1,
            },
            ..Default::default()
        };
        if out.layout {
            f.flags |= frame::F_NODES;
            f.layout = self.layout_section(&pal);
        }
        if out.bar {
            f.bar = Some(self.bar_section());
        }
        if (out.redraw || out.layout)
            && let (Some(plan), Some(w)) = (&self.plan, &self.window)
        {
            let scene = Scene {
                plan,
                pal,
                dp: w.density,
                sp: w.density * w.font_scale,
                lang: self.lang,
                chinese: self.chinese,
                shift: self.shift,
                enter_label: self.enter_label(),
                pressed: self.pressed,
                preview: self.preview.clone(),
                cursor_mode: self.cursor_mode,
                expanded: self.expanded || self.bar_mode == BarMode::Emoji,
                voice: self.voice,
                popup: self.popup.clone(),
                zones: self.zones(),
                clip: if self.clip_open {
                    self.clip_scene()
                } else if self.menu_open {
                    self.menu_scene()
                } else {
                    None
                },
            };
            f.palette = pal.to_vec();
            f.ops = draw::draw(&scene);
        }
        if let Some((id, pending, action)) = out.query.take() {
            out.actions.push(action);
            self.pending = Some((id, pending));
        }
        if !self.config.config.haptics {
            out.actions.retain(|a| !matches!(a, Action::Haptic(_)));
        }
        f.actions = out.actions;
        f
    }

    // ------------------------------------------------------------------ events

    pub fn refresh(&mut self) -> Frame {
        let mut out = Out::default();
        self.reload_config(&mut out);
        self.replan();
        if self.composing() {
            self.refresh_composition(&mut out);
        } else if self.bar_mode != BarMode::Emoji {
            self.show_idle(&mut out);
        }
        out.all();
        self.finish(out)
    }

    pub fn window(&mut self, w: Window) -> Frame {
        let mut out = Out::default();
        self.window = Some(w);
        self.replan();
        self.want_dictionary(&mut out);
        out.all();
        self.finish(out)
    }

    pub fn start_input(&mut self, input_type: u32, ime_options: u32, _restarting: bool) -> Frame {
        use android::*;
        let mut out = Out::default();
        let cls = input_type & TYPE_MASK_CLASS;
        let variation = input_type & TYPE_MASK_VARIATION;
        let password = (cls == TYPE_CLASS_TEXT
            && matches!(
                variation,
                TYPE_TEXT_VARIATION_PASSWORD
                    | TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                    | TYPE_TEXT_VARIATION_WEB_PASSWORD
            ))
            || (cls == TYPE_CLASS_NUMBER && variation == TYPE_NUMBER_VARIATION_PASSWORD);
        let numeric = matches!(
            cls,
            TYPE_CLASS_NUMBER | TYPE_CLASS_PHONE | TYPE_CLASS_DATETIME
        );
        let no_learn = ime_options & IME_FLAG_NO_PERSONALIZED_LEARNING != 0;
        self.plain_only = password || numeric || self.degraded;
        self.password = password;
        self.clip_open = false;
        self.clip_pressed = None;
        self.menu_open = false;
        self.menu_pressed = None;
        self.stop_voice(&mut out);
        self.learn_here = !password && !no_learn && !numeric && !self.degraded;
        self.chinese = !self.plain_only && self.state.chinese;
        self.page = if numeric {
            Page::Symbols
        } else {
            Page::Letters
        };
        let multi_line = input_type & TYPE_TEXT_FLAG_MULTI_LINE != 0;
        let action = (ime_options & IME_MASK_ACTION) as u16;
        self.enter_action = if ime_options & IME_FLAG_NO_ENTER_ACTION != 0 || multi_line {
            IME_ACTION_NONE
        } else {
            action
        };
        self.reload_config(&mut out);
        self.reset_composition();
        self.last_text.clear();
        self.predictions.clear();
        self.undo = None;
        self.pending_touch = None;
        self.cancel_touches();
        self.expanded = false;
        self.shift = Shift::Off;
        self.symbols_return = false;
        self.symbols_typed = false;
        self.en_word.clear();
        self.replace_offer = None;
        self.revert = None;
        self.replan();
        self.show_idle(&mut out);
        self.update_auto_cap(&mut out);
        out.all();
        self.finish(out)
    }

    pub fn finish_input(&mut self) -> Frame {
        let mut out = Out::default();
        // An unfinished composition is dropped rather than typed as letters.
        if self.composing() {
            out.act(Action::Composing(String::new()));
        }
        self.reset_composition();
        self.cancel_touches();
        self.store_offsets();
        if self.clip_open || self.menu_open {
            self.clip_open = false;
            self.menu_open = false;
            out.layout = true;
        }
        self.stop_voice(&mut out);
        if self.bar_mode == BarMode::Emoji {
            self.bar_mode = BarMode::Idle;
        }
        out.act(Action::Save);
        out.redraw = true;
        out.bar = true;
        self.finish(out)
    }

    pub fn selection(
        &mut self,
        _old_start: i32,
        _old_end: i32,
        new_start: i32,
        new_end: i32,
        cand_start: i32,
        cand_end: i32,
    ) -> Frame {
        let mut out = Out::default();
        if self.composing() && (cand_start < 0 || new_start != cand_end || new_end != cand_end) {
            // The cursor moved away from the composition (tapped elsewhere): give it up.
            out.act(Action::Composing(String::new()));
            self.reset_composition();
            self.show_idle(&mut out);
            out.bar = true;
            out.redraw = true;
        }
        if !self.composing() {
            self.update_auto_cap(&mut out);
        }
        self.finish(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn touch_event(
        &mut self,
        action: i32,
        id: i32,
        x: f32,
        y: f32,
        raw_x: f32,
        raw_y: f32,
        time: i64,
    ) -> Frame {
        let mut out = Out::default();
        self.clock = time;
        match action {
            TOUCH_DOWN => self.touch_down(&mut out, id, x, y, raw_x, raw_y, time),
            TOUCH_MOVE => self.touch_move(&mut out, id, x, y, raw_x, raw_y),
            _ => self.touch_up(&mut out, id, action == TOUCH_CANCEL),
        }
        self.finish(out)
    }

    pub fn tick(&mut self, time: i64) -> Frame {
        let mut out = Out::default();
        self.clock = time;
        if self.long_at.is_some_and(|t| t <= time) {
            self.long_at = None;
            self.on_long_press(&mut out);
        }
        if self.repeat_at.is_some_and(|t| t <= time) {
            self.delete_repeats += 1;
            let n = self.delete_repeats;
            let word = n > DELETE_WORD_AFTER && !self.composing();
            if word {
                self.delete_word(&mut out);
            } else {
                self.on_delete(&mut out, n);
            }
            if self.config.config.sound {
                out.act(Action::Sound(frame::SOUND_DELETE));
            }
            let step = if word {
                REPEAT_WORD
            } else if n > REPEAT_FAST_AFTER {
                REPEAT_FAST
            } else {
                REPEAT_SLOW
            };
            self.repeat_at = Some(time + step);
        }
        self.finish(out)
    }

    /// A tap on the candidate bar: 0 candidate `index`, 1 expand / collapse, 2 tool `index`.
    pub fn bar(&mut self, kind: i32, index: i32) -> Frame {
        let mut out = Out::default();
        self.pending_touch = None;
        match kind {
            0 => {
                self.undo = None;
                self.on_candidate(&mut out, index.max(0) as usize);
            }
            1 => {
                self.expanded = !self.expanded && self.bar_mode == BarMode::Candidates;
                out.bar = true;
                out.redraw = true;
            }
            _ => self.on_tool(&mut out, index as u8),
        }
        self.finish(out)
    }

    /// The shell's answer to a query action.
    pub fn answer(&mut self, id: i32, text: Option<&str>, flag: bool) -> Frame {
        let mut out = Out::default();
        let Some((pid, pending)) = self.pending.take() else {
            return self.finish(out);
        };
        if pid as i32 != id {
            return self.finish(out);
        }
        match pending {
            Pending::Undo { typed, presses } => {
                if text == Some(typed.as_str()) {
                    out.act(Action::DeleteBefore(utf16_len(&typed)));
                    self.presses = presses;
                    self.predictions.clear();
                    self.refresh_composition(&mut out);
                } else {
                    self.plain_delete(&mut out, 0);
                }
            }
            Pending::DoubleSpace { now } => {
                let t: Vec<char> = text.unwrap_or("").chars().collect();
                if t.len() == 2 && t[1] == ' ' && t[0] != ' ' {
                    out.act(Action::DeleteBefore(1));
                    out.act(Action::Commit(
                        if self.chinese { "。" } else { ". " }.to_string(),
                    ));
                    self.last_space_at = 0;
                    self.update_auto_cap(&mut out);
                } else {
                    out.act(Action::Commit(" ".into()));
                    self.last_space_at = now;
                }
            }
            Pending::Clipboard => {
                self.clips.set_current(text, flag, self.clock);
                out.all();
            }
            Pending::Replace {
                code,
                phrase,
                space,
            } => {
                let sp = if space { " " } else { "" };
                if text.is_some_and(|t| t.eq_ignore_ascii_case(&code)) {
                    out.act(Action::DeleteBefore(utf16_len(&code)));
                    let typed = format!("{phrase}{sp}");
                    out.act(Action::Commit(typed.clone()));
                    self.revert = Some((typed, format!("{code}{sp}")));
                } else if space {
                    out.act(Action::Commit(" ".into()));
                }
                self.en_word.clear();
                self.predictions.clear();
                self.show_idle(&mut out);
                self.update_auto_cap(&mut out);
            }
            Pending::Revert { typed, original } => {
                if text == Some(typed.as_str()) {
                    out.act(Action::DeleteBefore(utf16_len(&typed)));
                    out.act(Action::Commit(original));
                } else {
                    self.plain_delete(&mut out, 0);
                }
            }
            Pending::DeleteWord => match text {
                Some(t) => {
                    let n = word_before(t);
                    if n > 0 {
                        out.act(Action::DeleteBefore(n));
                    }
                }
                None => out.act(Action::Backspace),
            },
            Pending::Caps => {
                if self.shift != Shift::Lock {
                    self.shift = if flag { Shift::Once } else { Shift::Off };
                    out.redraw = true;
                }
            }
        }
        self.finish(out)
    }

    pub fn nodes(&self) -> Vec<Node> {
        let mut out = self.panel_nodes();
        let Some(p) = &self.plan else {
            return out;
        };
        // Under a panel only the function strip is left.
        let covered = self.clip_open || self.menu_open || self.bar_mode == BarMode::Emoji;
        let l = self.lang;
        out.extend(
            p.keys
                .iter()
                .enumerate()
                .filter(|(_, k)| k.ghost.is_none() && (!covered || k.in_strip()))
                .map(|(i, k)| Node {
                    id: i as u32 + 1,
                    rect: [k.rect.l, k.rect.t, k.rect.r, k.rect.b],
                    label: match k.kind() {
                        KeyKind::Letter if self.shift != Shift::Off => k.text().to_uppercase(),
                        KeyKind::Letter | KeyKind::Char => k.text().to_string(),
                        KeyKind::Space => l.space_spoken().into(),
                        KeyKind::Shift => l.shift().into(),
                        KeyKind::Delete => l.delete().into(),
                        KeyKind::Enter => self.enter_label().unwrap_or(l.enter()).into(),
                        KeyKind::Globe => l.globe(self.chinese).into(),
                        KeyKind::Emoji => l.emoji().into(),
                        KeyKind::ImeSwitch => l.ime_switch().into(),
                        KeyKind::Hide => l.hide().into(),
                        KeyKind::Voice => l.voice(self.voice).into(),
                        KeyKind::OneHand => l.one_hand_expand().into(),
                        KeyKind::Page(Page::Symbols) => l.symbols().into(),
                        KeyKind::Page(Page::More) => l.more_symbols().into(),
                        KeyKind::Page(Page::Letters) => l.letters().into(),
                    },
                }),
        );
        out
    }

    /// The rows of the clipboard panel or the menu.
    fn panel_nodes(&self) -> Vec<Node> {
        let (scene, base) = if self.clip_open {
            (self.clip_scene(), CLIP_NODE_BASE)
        } else if self.menu_open {
            (self.menu_scene(), MENU_NODE_BASE)
        } else {
            return Vec::new();
        };
        scene
            .map(|c| {
                c.rows
                    .into_iter()
                    .enumerate()
                    .map(|(i, r)| Node {
                        id: base + i as u32,
                        rect: [r.rect.l, r.rect.t, r.rect.r, r.rect.b],
                        label: if r.button || r.detail.is_empty() {
                            r.title
                        } else {
                            format!("{}，{}", r.title, r.detail)
                        },
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// An accessibility click on a key: the key itself, without touch resolution.
    pub fn node_click(&mut self, id: i32) -> Frame {
        let mut out = Out::default();
        if self.clip_open && id >= CLIP_NODE_BASE as i32 {
            let rows = self.clip_rows();
            if let Some(&(_, row)) = rows.get((id - CLIP_NODE_BASE as i32) as usize) {
                self.clip_action(&mut out, row);
            }
            return self.finish(out);
        }
        if self.menu_open && id >= MENU_NODE_BASE as i32 {
            let rows = self.menu_rows();
            if let Some(&(_, it)) = rows.get((id - MENU_NODE_BASE as i32) as usize) {
                self.menu_action(&mut out, it);
            }
            return self.finish(out);
        }
        let i = (id - 1).max(0) as usize;
        if let Some(k) = self.plan.as_ref().and_then(|p| p.keys.get(i)).cloned() {
            if *k.kind() == KeyKind::Delete {
                self.on_delete(&mut out, 0);
            } else {
                let alts = k.letter().map(|c| vec![(c, 0.0)]).unwrap_or_default();
                self.on_key(&mut out, i, alts, k.rect.cx(), k.rect.cy());
            }
        }
        out.redraw = true;
        self.finish(out)
    }

    /// Writes learned words, state and touch offsets.
    pub fn save(&mut self) -> std::io::Result<()> {
        if self.degraded {
            return Ok(());
        }
        if let Some(e) = &mut self.engine {
            e.save()?;
        }
        config::save_state(&self.data_dir, &self.state)?;
        self.store_offsets();
        config::write_atomic(
            &self.data_dir.join(config::TOUCH_FILE),
            touch::encode_offsets(&self.offsets).as_bytes(),
        )
    }

    fn store_offsets(&mut self) {
        if let Some(p) = &self.plan
            && self.touch.personal
        {
            self.offsets
                .insert(p.form.name().to_string(), self.touch.offsets.clone());
        }
    }

    // ------------------------------------------------------------------ touch

    fn letters_for_touch(&self) -> Option<[f32; 26]> {
        if self.chinese && self.page == Page::Letters && self.shift == Shift::Off {
            self.letters
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn touch_down(
        &mut self,
        out: &mut Out,
        id: i32,
        x: f32,
        y: f32,
        raw_x: f32,
        raw_y: f32,
        time: i64,
    ) {
        let Some(plan) = &self.plan else { return };
        let d = self.window.as_ref().map_or(1.0, |w| w.density);
        if plan.form == Form::Floating && y > plan.height - HANDLE_DP * d {
            self.drag = Some((raw_x, raw_y));
            return;
        }
        let on_strip = y >= plan.strip_top;
        if self.clip_open && !on_strip {
            if self.pointers.is_empty() {
                self.clip_pressed = self
                    .clip_rows()
                    .into_iter()
                    .find(|(r, _)| r.contains(x, y))
                    .map(|(_, row)| row);
                if self.clip_pressed.is_some() {
                    out.act(Action::Haptic(0));
                    out.redraw = true;
                }
            }
            return;
        }
        if self.menu_open && !on_strip {
            if self.pointers.is_empty() {
                self.menu_pressed = self
                    .menu_rows()
                    .into_iter()
                    .find(|(r, _)| r.contains(x, y))
                    .map(|(_, it)| it);
                if self.menu_pressed.is_some() {
                    out.act(Action::Haptic(0));
                    out.redraw = true;
                } else {
                    // A tap beside the menu closes it.
                    self.menu_open = false;
                    out.all();
                }
            }
            return;
        }
        if self.cursor_mode {
            // In the trackpad another finger starts a selection (docs/IME-IOS-PARITY.md, 4).
            if !self.selecting {
                self.selecting = true;
                out.act(Action::Haptic(1));
            }
            self.pointers.push(Pointer {
                id,
                x,
                y,
                key: None,
                alts: Vec::new(),
                long_fired: true,
                last_x: x,
                last_y: y,
                moved: false,
                slid: false,
                page_from: None,
                flick: false,
            });
            out.redraw = true;
            return;
        }
        // Rollover: a new finger completes the key still held by the previous one.
        let held: Vec<Pointer> = self.pointers.clone();
        for other in held {
            let typing = other
                .key
                .and_then(|k| self.plan.as_ref().map(|p| p.keys[k].kind().clone()))
                .is_some_and(|k| matches!(k, KeyKind::Letter | KeyKind::Char));
            if !other.long_fired && typing {
                self.fire(out, &other);
                self.pointers.retain(|p| p.id != other.id);
            }
        }
        let Some(plan) = &self.plan else { return };
        let letters = self.letters_for_touch();
        let real = plan.real_keys();
        // A ghost key's slot types it outright: no touch model, no learning (12.3).
        let mut r = match plan.ghost_at(x, y) {
            Some(g) => Some(touch::Resolved {
                key: g,
                alts: plan.keys[g]
                    .letter()
                    .map(|c| vec![(c, 0.0)])
                    .unwrap_or_default(),
                core: true,
            }),
            None => self
                .touch
                .resolve(x, y, real, letters.as_ref(), plan.gap_x, plan.gap_y),
        };
        if r.is_none() && y >= plan.bar_height {
            // In the edge margins (or under the bottom row): the nearest key along the edge.
            let (l, rr, b) = real.iter().fold((f32::MAX, f32::MIN, f32::MIN), |a, k| {
                (a.0.min(k.rect.l), a.1.max(k.rect.r), a.2.max(k.rect.b))
            });
            let (cx, cy) = (x.clamp(l + 1.0, rr - 1.0), y.min(b - 1.0));
            if (cx, cy) != (x, y) {
                r = self
                    .touch
                    .resolve(cx, cy, real, letters.as_ref(), plan.gap_x, plan.gap_y);
            }
        }
        let mut ptr = Pointer {
            id,
            x,
            y,
            key: r.as_ref().map(|r| r.key),
            alts: r.as_ref().map(|r| r.alts.clone()).unwrap_or_default(),
            long_fired: false,
            last_x: x,
            last_y: y,
            moved: false,
            slid: false,
            page_from: None,
            flick: false,
        };
        self.pressed = ptr.key;
        if let Some(k) = ptr.key {
            let key = plan.keys[k].clone();
            out.act(Action::Haptic(0));
            if self.config.config.sound {
                out.act(Action::Sound(match key.kind() {
                    KeyKind::Delete => frame::SOUND_DELETE,
                    KeyKind::Space => frame::SOUND_SPACE,
                    KeyKind::Enter => frame::SOUND_RETURN,
                    _ => frame::SOUND_STANDARD,
                }));
            }
            match key.kind() {
                KeyKind::Letter | KeyKind::Char => {
                    let t = if key.is_letter() && self.shift != Shift::Off {
                        key.text().to_uppercase()
                    } else {
                        key.text().to_string()
                    };
                    self.preview = Some((k, t, false));
                }
                KeyKind::Delete => {
                    self.delete_repeats = 0;
                    ptr.long_fired = true;
                    self.on_delete(out, 0);
                    self.repeat_at = Some(time + REPEAT_START);
                }
                KeyKind::Shift => {
                    // Shift acts at touch down; held, it capitalises every letter typed meanwhile.
                    ptr.long_fired = true;
                    self.toggle_shift();
                    self.shift_held = Some(id);
                    self.shift_used = false;
                }
                KeyKind::Page(page) => {
                    // The page changes at once (docs/IME-IOS-PARITY.md, section 2).
                    ptr.long_fired = true;
                    ptr.page_from = Some(self.page);
                    ptr.key = None;
                    ptr.alts.clear();
                    self.pressed = None;
                    self.set_page(out, *page);
                    self.pointers.push(ptr);
                    out.redraw = true;
                    return;
                }
                _ => {}
            }
            self.long_at = Some(time + LONG_PRESS);
        }
        self.pointers.push(ptr);
        out.redraw = true;
    }

    fn touch_move(&mut self, out: &mut Out, id: i32, x: f32, y: f32, raw_x: f32, raw_y: f32) {
        if let Some((sx, sy)) = self.drag {
            if let (Some(plan), Some((fx, fy))) = (&self.plan, self.float_pos) {
                let pos = self.clamp_float((fx + raw_x - sx, fy + raw_y - sy), plan);
                self.float_pos = Some(pos);
                out.layout = true;
            }
            self.drag = Some((raw_x, raw_y));
            return;
        }
        if self.popup_owner == Some(id) {
            if let Some(pop) = &mut self.popup {
                let before = pop.sel;
                pop.select(x);
                if pop.sel != before {
                    out.redraw = true;
                }
            }
            return;
        }
        if self.slide(out, id, x, y) {
            return;
        }
        let d = self.window.as_ref().map_or(1.0, |w| w.density);
        let space = |k: Option<usize>, plan: &Option<Plan>| {
            k.and_then(|k| plan.as_ref().map(|p| *p.keys[k].kind() == KeyKind::Space))
                .unwrap_or(false)
        };
        let Some(i) = self.pointers.iter().position(|p| p.id == id) else {
            return;
        };
        let is_space = space(self.pointers[i].key, &self.plan);
        let composing = self.composing();
        let ptr = &mut self.pointers[i];
        if self.cursor_mode && is_space {
            self.cursor_acc.0 += x - ptr.last_x;
            self.cursor_acc.1 += y - ptr.last_y;
            let (step_x, step_y) = (10.0 * d, 26.0 * d);
            let dx = (self.cursor_acc.0 / step_x) as i32;
            let dy = (self.cursor_acc.1 / step_y) as i32;
            if !composing {
                let selecting = self.selecting;
                let press = |code: u16| {
                    if selecting {
                        Action::KeyShift(code)
                    } else {
                        Action::Key(code)
                    }
                };
                let h = if dx > 0 {
                    keycode::DPAD_RIGHT
                } else {
                    keycode::DPAD_LEFT
                };
                for _ in 0..dx.unsigned_abs() {
                    out.act(press(h));
                }
                let v = if dy > 0 {
                    keycode::DPAD_DOWN
                } else {
                    keycode::DPAD_UP
                };
                for _ in 0..dy.unsigned_abs() {
                    out.act(press(v));
                }
                if dx != 0 || dy != 0 {
                    self.cursor_moved = true;
                    self.en_word.clear();
                    // Holding still no longer starts a selection.
                    self.long_at = None;
                }
            }
            self.cursor_acc.0 -= dx as f32 * step_x;
            self.cursor_acc.1 -= dy as f32 * step_y;
        } else if (x - ptr.x).abs() > 12.0 * d || (y - ptr.y).abs() > 12.0 * d {
            ptr.moved = true;
        }
        ptr.last_x = x;
        ptr.last_y = y;
    }

    fn touch_up(&mut self, out: &mut Out, id: i32, cancel: bool) {
        if self.drag.take().is_some() {
            if let Some(pos) = self.float_pos {
                self.state
                    .floating_pos
                    .insert(self.class().to_string(), pos);
                out.act(Action::Save);
            }
            return;
        }
        if self.clip_open && self.pointers.is_empty() {
            if let Some(row) = self.clip_pressed.take() {
                if !cancel {
                    self.clip_action(out, row);
                }
                out.redraw = true;
            }
            return;
        }
        if self.menu_open && self.pointers.is_empty() {
            if let Some(it) = self.menu_pressed.take() {
                if !cancel {
                    self.menu_action(out, it);
                }
                out.redraw = true;
            }
            return;
        }
        self.long_at = None;
        self.repeat_at = None;
        let ptr = self
            .pointers
            .iter()
            .position(|p| p.id == id)
            .map(|i| self.pointers.remove(i));
        if self.popup_owner == Some(id) {
            self.popup_owner = None;
            if let Some(pop) = self.popup.take()
                && !cancel
                && let Some(t) = pop.items.get(pop.sel).cloned()
            {
                self.commit_variant(out, &t);
            }
        }
        if self.shift_held == Some(id) {
            self.shift_held = None;
            if self.shift_used && self.shift != Shift::Lock {
                self.shift = Shift::Off;
            }
        }
        if let Some(p) = &ptr
            && let Some(from) = p.page_from
        {
            match p.key {
                Some(k) if !cancel => {
                    // Slid to a key of the new page: type it, then back to where it started.
                    self.on_key(out, k, p.alts.clone(), p.last_x, p.last_y);
                    self.pending_touch = None;
                    if self.page != from {
                        self.set_page(out, from);
                    }
                }
                _ => {
                    // A tap: the new page stays.
                    self.symbols_return = from == Page::Letters && self.page != Page::Letters;
                }
            }
        }
        if let Some(p) = &ptr
            && p.flick
            && !cancel
            && !p.long_fired
            && let Some(k) = p
                .key
                .and_then(|k| self.plan.as_ref().map(|pl| pl.keys[k].clone()))
            && let Some(fc) = variants::flick(&k, self.chinese)
        {
            self.commit_variant(out, fc);
        } else if let Some(p) = &ptr
            && !cancel
            && !p.long_fired
        {
            self.fire(out, p);
        }
        let was_space = ptr
            .and_then(|p| p.key)
            .and_then(|k| {
                self.plan
                    .as_ref()
                    .map(|pl| *pl.keys[k].kind() == KeyKind::Space)
            })
            .unwrap_or(false);
        if was_space && self.cursor_mode {
            self.cursor_mode = false;
            self.selecting = false;
        }
        if self.pointers.is_empty() || cancel {
            self.cancel_touches();
        }
        out.redraw = true;
    }

    fn cancel_touches(&mut self) {
        self.long_at = None;
        self.repeat_at = None;
        self.pointers.clear();
        self.pressed = None;
        self.preview = None;
        self.cursor_mode = false;
        self.selecting = false;
        self.drag = None;
        self.popup = None;
        self.popup_owner = None;
        self.shift_held = None;
    }

    /// A finger moved on a typing key or after a page key: the key under it now is the one typed
    /// on release, and the preview follows it (docs/IME-IOS-PARITY.md, section 1). True when the
    /// move was handled here.
    fn slide(&mut self, out: &mut Out, id: i32, x: f32, y: f32) -> bool {
        let Some(i) = self.pointers.iter().position(|p| p.id == id) else {
            return false;
        };
        let Some(plan) = &self.plan else { return false };
        let typing = |k: &layout::Key| matches!(k.kind(), KeyKind::Letter | KeyKind::Char);
        let ptr = &self.pointers[i];
        let page_slide = ptr.page_from.is_some();
        if !page_slide {
            if ptr.long_fired || self.cursor_mode {
                return false;
            }
            let Some(k) = ptr.key.map(|k| &plan.keys[k]) else {
                return false;
            };
            if !typing(k) {
                return false;
            }
            // Large screens: flicking a key down types the character above its letter.
            if matches!(plan.form, Form::Centered | Form::Split)
                && let Some(fc) = variants::flick(k, self.chinese)
            {
                let (dx, dy) = (x - ptr.x, y - ptr.y);
                let armed = dy > 0.45 * k.rect.h() && dx.abs() < 0.7 * k.rect.w();
                if armed != ptr.flick {
                    let ki = ptr.key.unwrap_or_default();
                    let own = if k.is_letter() && self.shift != Shift::Off {
                        k.text().to_uppercase()
                    } else {
                        k.text().to_string()
                    };
                    self.preview = Some(if armed {
                        (ki, fc.to_string(), true)
                    } else {
                        (ki, own, false)
                    });
                    self.long_at = (!armed).then_some(self.clock + LONG_PRESS);
                    self.pointers[i].flick = armed;
                    out.redraw = true;
                }
                if armed {
                    return true;
                }
            }
            let ptr = &self.pointers[i];
            let Some(k) = ptr.key.map(|k| &plan.keys[k]) else {
                return false;
            };
            let slot = k.ghost.unwrap_or(k.rect);
            if slot
                .outset(plan.gap_x / 2.0, plan.gap_y / 2.0)
                .contains(x, y)
            {
                return true;
            }
        }
        let letters = self.letters_for_touch();
        let r = match plan.ghost_at(x, y) {
            Some(g) => Some(touch::Resolved {
                key: g,
                alts: plan.keys[g]
                    .letter()
                    .map(|c| vec![(c, 0.0)])
                    .unwrap_or_default(),
                core: true,
            }),
            None => self.touch.resolve(
                x,
                y,
                plan.real_keys(),
                letters.as_ref(),
                plan.gap_x,
                plan.gap_y,
            ),
        }
        .filter(|r| typing(&plan.keys[r.key]));
        let shift = self.shift != Shift::Off;
        let ptr = &mut self.pointers[i];
        ptr.last_x = x;
        ptr.last_y = y;
        match r {
            Some(r) if Some(r.key) != ptr.key => {
                let key = &plan.keys[r.key];
                let t = if key.is_letter() && shift {
                    key.text().to_uppercase()
                } else {
                    key.text().to_string()
                };
                ptr.key = Some(r.key);
                ptr.alts = r.alts;
                ptr.x = x;
                ptr.y = y;
                ptr.slid = true;
                self.pressed = Some(r.key);
                self.preview = Some((r.key, t, false));
                self.long_at = (!page_slide).then_some(self.clock + LONG_PRESS);
                out.redraw = true;
            }
            Some(_) => {}
            None if page_slide && ptr.key.is_some() => {
                ptr.key = None;
                self.pressed = None;
                self.preview = None;
                out.redraw = true;
            }
            // Off every typing key: the key last under the finger stays.
            None => {}
        }
        true
    }

    fn toggle_shift(&mut self) {
        let now = self.now_hint();
        self.shift = match self.shift {
            Shift::Once if now - self.last_shift_at < DOUBLE_SHIFT => Shift::Lock,
            Shift::Off => Shift::Once,
            _ => Shift::Off,
        };
        self.last_shift_at = now;
    }

    fn set_page(&mut self, out: &mut Out, page: Page) {
        self.page = page;
        self.symbols_return = false;
        self.symbols_typed = false;
        self.replan();
        self.show_idle(out);
        out.layout = true;
        if page == Page::Letters && out.query.is_none() {
            self.update_auto_cap(out);
        }
    }

    /// After a character was typed on a symbol page opened by a tap.
    fn typed_on_symbols(&mut self, out: &mut Out, text: &str) {
        if self.page == Page::Letters || !self.symbols_return {
            return;
        }
        if text == "'" {
            self.set_page(out, Page::Letters);
        } else {
            self.symbols_typed = true;
        }
    }

    /// Types a variant chosen from a long press's row.
    fn commit_variant(&mut self, out: &mut Out, text: &str) {
        self.pending_touch = None;
        self.undo = None;
        if self.composing() {
            self.take_first(out);
        }
        self.predictions.clear();
        let t = if self.shift != Shift::Off {
            text.to_uppercase()
        } else {
            text.to_string()
        };
        if t.chars().all(char::is_alphabetic) {
            self.en_word.push_str(&t);
        } else {
            self.en_word.clear();
        }
        out.act(Action::Commit(t));
        if self.shift_held.is_some() {
            self.shift_used = true;
        } else if self.shift == Shift::Once {
            self.shift = Shift::Off;
        }
        self.show_idle(out);
        self.typed_on_symbols(out, text);
        if out.query.is_none() {
            self.update_auto_cap(out);
        }
        out.redraw = true;
    }

    fn fire(&mut self, out: &mut Out, p: &Pointer) {
        let Some(k) = p.key else { return };
        let Some(plan) = &self.plan else { return };
        if *plan.keys[k].kind() == KeyKind::Space && p.moved {
            return;
        }
        self.on_key(out, k, p.alts.clone(), p.x, p.y);
        if p.slid {
            self.pending_touch = None;
        }
    }

    fn on_long_press(&mut self, out: &mut Out) {
        let Some(i) = self.pointers.len().checked_sub(1) else {
            return;
        };
        let Some(k) = self.pointers[i].key else {
            return;
        };
        let Some(key) = self.plan.as_ref().map(|p| p.keys[k].clone()) else {
            return;
        };
        match key.kind() {
            KeyKind::Space if self.cursor_mode => {
                // Held still in the trackpad: start selecting.
                if !self.selecting && !self.cursor_moved {
                    self.selecting = true;
                    out.act(Action::Haptic(1));
                    out.redraw = true;
                }
            }
            KeyKind::Space => {
                self.pointers[i].long_fired = true;
                self.cursor_mode = true;
                self.selecting = false;
                self.cursor_moved = false;
                self.cursor_acc = (0.0, 0.0);
                self.long_at = Some(self.clock + LONG_PRESS);
                out.act(Action::Haptic(1));
                out.redraw = true;
            }
            KeyKind::Globe => {
                self.pointers[i].long_fired = true;
                out.act(Action::ImePicker);
            }
            KeyKind::Letter | KeyKind::Char => {
                let items = variants::variants(&key);
                let (Some(plan), Some(w)) = (&self.plan, &self.window) else {
                    return;
                };
                if items.is_empty() || self.pointers[i].page_from.is_some() {
                    return;
                }
                self.pointers[i].long_fired = true;
                self.popup = Some(Popup::new(k, &key.rect, items, plan.width, w.density));
                self.popup_owner = Some(self.pointers[i].id);
                self.preview = None;
                out.act(Action::Haptic(1));
                out.redraw = true;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ composition

    fn composing(&self) -> bool {
        !self.presses.is_empty() || !self.committed.is_empty()
    }

    fn reset_composition(&mut self) {
        self.presses.clear();
        self.committed.clear();
        self.pieces.clear();
        self.decoded = None;
        self.expanded = false;
    }

    fn letter_string(&self) -> String {
        self.presses.iter().map(|p| p.c as char).collect()
    }

    /// The state of an idle keyboard: predictions if any, otherwise the tools.
    fn show_idle(&mut self, out: &mut Out) {
        if self.composing() {
            return;
        }
        if self.form_held {
            self.form_held = false;
            self.replan();
            out.layout = true;
        }
        self.letters = match &self.engine {
            Some(e) if self.chinese && self.page == Page::Letters => Some(e.next_letters(b"")),
            _ => None,
        };
        self.bar_mode = if self.predictions.is_empty() {
            BarMode::Idle
        } else {
            BarMode::Predictions
        };
        self.expanded = false;
        out.bar = true;
        out.redraw = true;
    }

    fn refresh_composition(&mut self, out: &mut Out) {
        if !self.composing() {
            out.act(Action::Composing(String::new()));
            self.show_idle(out);
            return;
        }
        let letters = self.letter_string();
        let decoded = match &self.engine {
            Some(e) if !letters.is_empty() => {
                let keys: Vec<freedrop_ime::Key> = self
                    .presses
                    .iter()
                    .map(|p| freedrop_ime::Key {
                        alts: p.alts.clone(),
                    })
                    .collect();
                Some(e.decode(&keys))
            }
            _ => None,
        };
        let preedit = decoded
            .as_ref()
            .map(|d| d.preedit.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| letters.clone());
        // A text replacement whose code is these letters comes first.
        let mut decoded = decoded;
        if self.committed.is_empty()
            && let Some(phrase) = self.shortcut_for(&letters.replace('\'', ""))
        {
            decoded
                .get_or_insert_with(Decoded::default)
                .candidates
                .insert(
                    0,
                    Candidate {
                        text: phrase,
                        consumed: self.presses.len(),
                        reading: Vec::new(),
                        cost: 0.0,
                        corrected: false,
                        user: false,
                    },
                );
        }
        out.act(Action::Composing(format!("{}{}", self.committed, preedit)));
        self.letters = self
            .engine
            .as_ref()
            .map(|e| e.next_letters(letters.as_bytes()));
        self.decoded = decoded;
        self.bar_mode = BarMode::Candidates;
        if self.decoded.as_ref().is_none_or(|d| d.candidates.len() < 2) {
            self.expanded = false;
        }
        out.bar = true;
        out.redraw = true;
    }

    fn add_letter(&mut self, out: &mut Out, c: u8, alts: Vec<(u8, f32)>) {
        self.predictions.clear();
        let alts = if alts.is_empty() {
            vec![(c, 0.0)]
        } else {
            alts
        };
        self.presses.push(Press { c, alts });
        self.refresh_composition(out);
    }

    /// Takes candidate `i`; the rest of the letters stay for the next choice.
    fn pick(&mut self, out: &mut Out, i: usize) {
        let Some(cand) = self
            .decoded
            .as_ref()
            .and_then(|d| d.candidates.get(i))
            .cloned()
        else {
            return;
        };
        self.committed.push_str(&cand.text);
        self.pieces.push((cand.text.clone(), cand.reading.clone()));
        let n = cand.consumed.min(self.presses.len());
        self.presses.drain(..n);
        // Letters left are only apostrophes: nothing more to choose.
        if self.presses.iter().all(|p| p.c == b'\'') {
            self.presses.clear();
        }
        self.expanded = false;
        if self.presses.is_empty() {
            self.finish_composition(out, true);
        } else {
            self.refresh_composition(out);
        }
    }

    /// Commits the composition. `predict`: it ended by a pick (a tap, or space taking the first
    /// candidate), the only time predictions follow (12.7).
    fn finish_composition(&mut self, out: &mut Out, predict: bool) {
        let text = std::mem::take(&mut self.committed);
        if !text.is_empty() {
            out.act(Action::Commit(text.clone()));
            let learn = self.learn_here && self.config.config.learning && !self.degraded;
            if let (true, Some(e)) = (learn, &mut self.engine) {
                let pieces: Vec<&(String, Vec<u16>)> =
                    self.pieces.iter().filter(|p| !p.1.is_empty()).collect();
                for (t, r) in &pieces {
                    let reading = e.format_reading(r);
                    e.learn(t, &reading);
                }
                if pieces.len() > 1 {
                    let all: String = pieces.iter().map(|p| p.0.as_str()).collect();
                    let reading: Vec<u16> = pieces.iter().flat_map(|p| p.1.clone()).collect();
                    let reading = e.format_reading(&reading);
                    e.learn(&all, &reading);
                }
                if !self.last_text.is_empty() {
                    e.learn_pair(&self.last_text, &text);
                }
            }
            self.last_text = text.clone();
        }
        self.reset_composition();
        self.predictions = if predict && !text.is_empty() && self.chinese {
            self.predict(&text)
        } else {
            Vec::new()
        };
        self.show_idle(out);
    }

    /// At most [`PREDICTIONS`] words likely to follow `text`; one character only for a pair the
    /// user has typed before, never from the dictionary alone.
    fn predict(&self, text: &str) -> Vec<String> {
        let Some(e) = &self.engine else {
            return Vec::new();
        };
        e.predict_scored(text, PREDICT_POOL)
            .into_iter()
            .filter(|(w, score)| {
                w.chars().count() >= 2
                    || *score >= freedrop_ime::decoder::LEARNED + SINGLE_CHAR_TIMES
            })
            .map(|p| p.0)
            .take(PREDICTIONS)
            .collect()
    }

    /// Ends a composition by taking the first candidate (before punctuation etc.).
    fn take_first(&mut self, out: &mut Out) {
        while !self.presses.is_empty() {
            let before = self.presses.len();
            if self
                .decoded
                .as_ref()
                .is_none_or(|d| d.candidates.is_empty())
            {
                let letters = self.letter_string();
                self.committed.push_str(&letters);
                self.presses.clear();
                break;
            }
            self.pick(out, 0);
            if self.presses.len() == before {
                break;
            }
            if !self.composing() {
                return;
            }
        }
        if self.composing() {
            self.finish_composition(out, true);
        }
    }

    /// Ends a composition typing the letters themselves (enter, language switch).
    fn commit_letters(&mut self, out: &mut Out) {
        let letters = self.letter_string().replace('\'', "");
        self.committed.push_str(&letters);
        self.presses.clear();
        self.pieces.clear();
        self.finish_composition(out, false);
    }

    fn update_auto_cap(&mut self, out: &mut Out) {
        if self.chinese
            || self.page != Page::Letters
            || self.shift == Shift::Lock
            || !self.config.config.auto_cap
            || self.plain_only && !self.degraded
        {
            return;
        }
        out.query = Some((Q_CAPS, Pending::Caps, Action::QueryCaps { id: Q_CAPS }));
    }

    // ------------------------------------------------------------------ keys

    fn on_key(&mut self, out: &mut Out, k: usize, alts: Vec<(u8, f32)>, x: f32, y: f32) {
        let Some(key) = self.plan.as_ref().map(|p| p.keys[k].clone()) else {
            return;
        };
        // A touch counts for personal offsets once the next key is not a delete.
        if let Some((pk, px, py)) = self.pending_touch.take()
            && *key.kind() != KeyKind::Delete
            && let Some(pkey) = self.plan.as_ref().and_then(|p| p.keys.get(pk)).cloned()
        {
            self.touch.learn(&pkey, px, py);
        }
        // Ghost keys teach nothing: they catch touches that crossed the gap (12.3).
        self.pending_touch = (key.is_letter() && key.ghost.is_none()).then_some((k, x, y));
        if *key.kind() != KeyKind::Delete {
            self.undo = None;
            self.revert = None;
        }
        if !matches!(
            key.kind(),
            KeyKind::Letter | KeyKind::Delete | KeyKind::Shift | KeyKind::Space
        ) {
            self.en_word.clear();
        }
        if self.voice && *key.kind() != KeyKind::Voice {
            out.act(Action::VoiceStop);
        }
        out.redraw = true;
        match key.kind() {
            KeyKind::Letter => {
                let c = key.text().as_bytes()[0];
                if self.chinese && self.page == Page::Letters && self.shift == Shift::Off {
                    self.add_letter(out, c, alts);
                } else {
                    if self.composing() {
                        self.take_first(out);
                    }
                    self.predictions.clear();
                    let s = if self.shift != Shift::Off {
                        key.text().to_uppercase()
                    } else {
                        key.text().to_string()
                    };
                    out.act(Action::Commit(s.clone()));
                    if self.shift_held.is_some() {
                        self.shift_used = true;
                    } else if self.shift == Shift::Once {
                        self.shift = Shift::Off;
                    }
                    self.en_word.push_str(&s);
                    self.offer_replacement();
                    self.show_idle(out);
                }
            }
            KeyKind::Char => {
                if self.composing() && key.text() == "'" && !self.presses.is_empty() {
                    self.presses.push(Press {
                        c: b'\'',
                        alts: vec![(b'\'', 0.0)],
                    });
                    self.refresh_composition(out);
                    return;
                }
                if self.composing() {
                    self.take_first(out);
                }
                self.predictions.clear();
                out.act(Action::Commit(key.text().to_string()));
                self.show_idle(out);
                self.typed_on_symbols(out, key.text());
                if out.query.is_none() {
                    self.update_auto_cap(out);
                }
            }
            KeyKind::Space => {
                self.on_space(out);
                if self.page != Page::Letters && self.symbols_return && self.symbols_typed {
                    self.set_page(out, Page::Letters);
                }
            }
            KeyKind::Enter => {
                if self.composing() {
                    self.commit_letters(out);
                    return;
                }
                self.predictions.clear();
                self.show_idle(out);
                if self.enter_action != android::IME_ACTION_NONE && self.enter_label().is_some() {
                    out.act(Action::EditorAction(self.enter_action));
                } else {
                    out.act(Action::Key(keycode::ENTER));
                }
            }
            KeyKind::Shift => self.toggle_shift(),
            KeyKind::Page(p) => {
                let from = self.page;
                self.set_page(out, *p);
                self.symbols_return = from == Page::Letters && *p != Page::Letters;
            }
            KeyKind::Globe => {
                if self.plain_only {
                    return;
                }
                if self.composing() {
                    self.commit_letters(out);
                }
                self.chinese = !self.chinese;
                self.state.chinese = self.chinese;
                self.predictions.clear();
                self.replan();
                self.show_idle(out);
                self.update_auto_cap(out);
                out.layout = true;
            }
            KeyKind::Delete => self.on_delete(out, 0),
            KeyKind::Emoji => {
                if self.composing() {
                    self.take_first(out);
                }
                self.predictions.clear();
                self.emoji = emoji::items(&self.state.recent_emoji);
                self.bar_mode = BarMode::Emoji;
                self.expanded = false;
                self.clip_open = false;
                self.menu_open = false;
                out.all();
            }
            KeyKind::ImeSwitch => out.act(Action::ImePicker),
            KeyKind::Hide => {
                // Pinyin being typed goes in as it stands, then the system closes the keyboard.
                if self.composing() {
                    self.commit_letters(out);
                }
                out.act(Action::Hide);
            }
            KeyKind::OneHand => {
                if self.composing() {
                    self.commit_letters(out);
                }
                let class = self.class().to_string();
                self.state.forms.insert(class, Choice::Whole);
                self.replan();
                out.act(Action::Save);
                out.all();
            }
            KeyKind::Voice => {
                if self.voice {
                    out.act(Action::VoiceStop);
                } else {
                    if self.composing() {
                        self.take_first(out);
                    }
                    self.predictions.clear();
                    self.show_idle(out);
                    out.act(Action::VoiceStart);
                }
            }
        }
    }

    /// Ends voice input if it is on (the field changed or the keyboard closed).
    fn stop_voice(&mut self, out: &mut Out) {
        if self.voice {
            out.act(Action::VoiceStop);
            if self.voice_shown {
                out.act(Action::Composing(String::new()));
            }
            self.voice = false;
            self.voice_shown = false;
            out.redraw = true;
        }
    }

    /// The shell's voice input: [`VOICE_LISTENING`], a [`VOICE_PARTIAL`] or [`VOICE_FINAL`] text
    /// (shown as the composing text, then committed), [`VOICE_END`] (stopped or failed).
    pub fn voice(&mut self, state: i32, text: Option<&str>) -> Frame {
        let mut out = Out::default();
        let text = text.unwrap_or("");
        match state {
            VOICE_LISTENING => self.voice = true,
            VOICE_PARTIAL => {
                if self.voice {
                    out.act(Action::Composing(text.to_string()));
                    self.voice_shown = !text.is_empty();
                }
            }
            VOICE_FINAL => {
                if !text.is_empty() {
                    out.act(Action::Commit(text.to_string()));
                    self.last_text = text.to_string();
                } else if self.voice_shown {
                    out.act(Action::Composing(String::new()));
                }
                self.voice_shown = false;
            }
            _ => {
                if self.voice_shown {
                    out.act(Action::Composing(String::new()));
                }
                self.voice = false;
                self.voice_shown = false;
            }
        }
        out.redraw = true;
        out.bar = true;
        self.finish(out)
    }

    /// Time of the event being handled (for double taps).
    fn now_hint(&self) -> i64 {
        self.clock
    }

    fn on_space(&mut self, out: &mut Out) {
        if self.composing() {
            let before = self.presses.clone();
            let has_first = self
                .decoded
                .as_ref()
                .is_some_and(|d| !d.candidates.is_empty());
            if !has_first {
                let letters = self.letter_string();
                self.committed.push_str(&letters);
                self.presses.clear();
                self.finish_composition(out, false);
            } else {
                let fresh = self.committed.is_empty();
                self.take_first(out);
                if fresh {
                    self.undo = Some((self.last_text.clone(), before));
                }
            }
            return;
        }
        let now = self.now_hint();
        if let Some((code, phrase)) = self.live_offer() {
            self.start_replace(out, code, phrase, true);
            self.last_space_at = now;
            return;
        }
        self.en_word.clear();
        self.predictions.clear();
        self.show_idle(out);
        if self.config.config.double_space && now - self.last_space_at < DOUBLE_SPACE {
            out.query = Some((
                Q_DOUBLE_SPACE,
                Pending::DoubleSpace { now },
                Action::QueryTextBefore {
                    id: Q_DOUBLE_SPACE,
                    n: 2,
                },
            ));
        } else {
            out.act(Action::Commit(" ".into()));
            self.last_space_at = now;
        }
    }

    fn on_delete(&mut self, out: &mut Out, repeat: u32) {
        self.pending_touch = None;
        out.redraw = true;
        if !self.presses.is_empty() {
            self.presses.pop();
            if self.presses.is_empty() && self.committed.is_empty() {
                out.act(Action::Composing(String::new()));
                self.reset_composition();
                self.show_idle(out);
            } else {
                self.refresh_composition(out);
            }
            return;
        }
        if !self.committed.is_empty() {
            self.committed.pop();
            self.pieces.clear();
            self.refresh_composition(out);
            return;
        }
        if let Some((typed, original)) = self.revert.take()
            && repeat == 0
        {
            out.query = Some((
                Q_REVERT,
                Pending::Revert {
                    typed: typed.clone(),
                    original,
                },
                Action::QueryTextBefore {
                    id: Q_REVERT,
                    n: utf16_len(&typed),
                },
            ));
            return;
        }
        if let Some((typed, presses)) = self.undo.take()
            && repeat == 0
            && !typed.is_empty()
        {
            out.query = Some((
                Q_UNDO,
                Pending::Undo {
                    typed: typed.clone(),
                    presses,
                },
                Action::QueryTextBefore {
                    id: Q_UNDO,
                    n: utf16_len(&typed),
                },
            ));
            return;
        }
        self.plain_delete(out, repeat);
    }

    /// Held long, delete takes the word before the cursor (read first, then deleted).
    fn delete_word(&mut self, out: &mut Out) {
        self.pending_touch = None;
        self.undo = None;
        self.revert = None;
        self.en_word.clear();
        self.predictions.clear();
        if self.bar_mode == BarMode::Predictions {
            self.show_idle(out);
        }
        out.query = Some((
            Q_DELETE_WORD,
            Pending::DeleteWord,
            Action::QueryTextBefore {
                id: Q_DELETE_WORD,
                n: 64,
            },
        ));
    }

    fn plain_delete(&mut self, out: &mut Out, repeat: u32) {
        self.undo = None;
        self.revert = None;
        self.predictions.clear();
        out.act(Action::Backspace);
        self.en_word.pop();
        self.offer_replacement();
        self.show_idle(out);
        if repeat == 0 {
            self.update_auto_cap(out);
        }
    }

    fn on_candidate(&mut self, out: &mut Out, index: usize) {
        match self.bar_mode {
            BarMode::Candidates => self.pick(out, index),
            BarMode::Predictions => {
                if let Some((code, phrase)) = self.live_offer() {
                    self.start_replace(out, code, phrase, false);
                    return;
                }
                let Some(w) = self.predictions.get(index).cloned() else {
                    return;
                };
                out.act(Action::Commit(w.clone()));
                let learn = self.learn_here && self.config.config.learning;
                if let (true, Some(e)) = (learn, &mut self.engine)
                    && !self.last_text.is_empty()
                {
                    e.learn_pair(&self.last_text, &w);
                }
                self.predictions = self.predict(&w);
                self.last_text = w;
                self.show_idle(out);
            }
            BarMode::Emoji => {
                let Some(e) = self.emoji.get(index).cloned() else {
                    return;
                };
                out.act(Action::Commit(e.clone()));
                // The panel's order stays while it is open; recent ones move up next time.
                emoji::used(&mut self.state.recent_emoji, &e);
                out.bar = true;
            }
            BarMode::Idle => {}
        }
    }

    fn on_tool(&mut self, out: &mut Out, tool: u8) {
        match tool {
            frame::TOOL_FLOAT | frame::TOOL_DOCK => {
                let class = self.class().to_string();
                let c = if tool == frame::TOOL_FLOAT {
                    Choice::Floating
                } else {
                    Choice::Whole
                };
                self.state.forms.insert(class, c);
                self.float_pos = None;
                self.replan();
                out.all();
                out.act(Action::Save);
            }
            frame::TOOL_MORE => {
                if self.menu_open {
                    self.menu_open = false;
                } else {
                    if self.composing() {
                        self.commit_letters(out);
                    }
                    self.expanded = false;
                    self.clip_open = false;
                    self.menu_open = true;
                }
                self.menu_pressed = None;
                self.cancel_touches();
                out.all();
            }
            frame::TOOL_KEYBOARD => {
                self.bar_mode = BarMode::Idle;
                self.show_idle(out);
                out.all();
            }
            frame::TOOL_DELETE => {
                out.act(Action::Backspace);
                out.act(Action::Haptic(0));
            }
            frame::TOOL_CLIPBOARD => {
                if self.clip_open {
                    self.clip_open = false;
                } else if !self.password && !self.degraded {
                    if self.composing() {
                        self.commit_letters(out);
                    }
                    self.expanded = false;
                    self.menu_open = false;
                    self.clip_open = true;
                    self.clips.expire(self.clock);
                    // Read only now, when the user asked to see it.
                    out.query = Some((
                        QUERY_CLIPBOARD,
                        Pending::Clipboard,
                        Action::QueryClipboard {
                            id: QUERY_CLIPBOARD,
                        },
                    ));
                }
                self.clip_pressed = None;
                self.cancel_touches();
                out.all();
            }
            frame::TOOL_UNDO | frame::TOOL_REDO | frame::TOOL_PASTE => {
                if self.composing() {
                    self.commit_letters(out);
                }
                let kind = match tool {
                    frame::TOOL_UNDO => frame::EDIT_UNDO,
                    frame::TOOL_REDO => frame::EDIT_REDO,
                    _ => frame::EDIT_PASTE,
                };
                out.act(Action::Edit(kind));
                out.act(Action::Haptic(0));
                // What was there before is gone or changed: capitals and predictions start over.
                self.en_word.clear();
                self.revert = None;
                self.predictions.clear();
                self.show_idle(out);
            }
            frame::TOOL_SETTINGS => out.act(Action::OpenSettings),
            frame::TOOL_HIDE => out.act(Action::Hide),
            _ => {}
        }
    }
}

fn utf16_len(s: &str) -> u16 {
    s.encode_utf16().count().min(u16::MAX as usize) as u16
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3134F)
}

/// Parts of an emoji sequence that never stand alone (joiner, variation selector, skin tone, tag).
fn is_emoji_part(c: char) -> bool {
    matches!(c as u32, 0x200D | 0xFE0E | 0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
}

/// How many UTF-16 units a word-wise delete takes from the end of `text`: the spaces before the
/// cursor, then a run of letters and digits, or up to two Chinese characters, or one other
/// character (a whole emoji sequence).
fn word_before(text: &str) -> u16 {
    let c: Vec<char> = text.chars().collect();
    let mut i = c.len();
    while i > 0 && c[i - 1].is_whitespace() {
        i -= 1;
    }
    if i > 0 {
        let last = c[i - 1];
        if is_cjk(last) {
            let stop = i.saturating_sub(2);
            while i > stop && is_cjk(c[i - 1]) {
                i -= 1;
            }
        } else if last.is_alphanumeric() {
            while i > 0 && c[i - 1].is_alphanumeric() && !is_cjk(c[i - 1]) {
                i -= 1;
            }
        } else {
            while i > 0 && is_emoji_part(c[i - 1]) {
                i -= 1;
            }
            i = i.saturating_sub(1);
            while i > 0 && c[i - 1] == '\u{200D}' {
                i -= 1;
                while i > 0 && is_emoji_part(c[i - 1]) {
                    i -= 1;
                }
                i = i.saturating_sub(1);
            }
        }
    }
    c[i..].iter().map(|ch| ch.len_utf16()).sum::<usize>() as u16
}

#[cfg(test)]
mod tests {
    use super::word_before;

    #[test]
    fn words_before_the_cursor() {
        assert_eq!(word_before("hello world  "), 7);
        assert_eq!(word_before("hello"), 5);
        assert_eq!(word_before("我们今天去"), 2);
        assert_eq!(word_before("ok, "), 2);
        assert_eq!(word_before("hi 👍🏽"), 4);
        assert_eq!(word_before("a 👩\u{200D}💻"), 5);
        assert_eq!(word_before(""), 0);
        assert_eq!(word_before("   "), 3);
    }
}
