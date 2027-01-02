//! Keyboard geometry: from "how big is the window, is there a hinge, what did the user choose" to a
//! [`Plan`]: a form (standard, split, centred, floating) and the rectangle of every key, in pixels
//! relative to the keyboard view's top left corner. Any change of size, posture or page produces a
//! new plan; drawing and touch resolution only ever read one.

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Rect {
    pub const fn new(l: f32, t: f32, r: f32, b: f32) -> Self {
        Rect { l, t, r, b }
    }
    pub fn w(&self) -> f32 {
        self.r - self.l
    }
    pub fn h(&self) -> f32 {
        self.b - self.t
    }
    pub fn cx(&self) -> f32 {
        (self.l + self.r) / 2.0
    }
    pub fn cy(&self) -> f32 {
        (self.t + self.b) / 2.0
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    /// Grows by `dx` left and right and `dy` up and down (shrinks for negative values).
    pub fn inset(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.l + dx, self.t + dy, self.r - dx, self.b - dy)
    }
    pub fn outset(&self, dx: f32, dy: f32) -> Rect {
        self.inset(-dx, -dy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Letters,
    Symbols,
    More,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyKind {
    Letter,
    Char,
    Shift,
    Delete,
    Space,
    Enter,
    Page(Page),
    /// Chinese / English. Lives in the function strip under the keys.
    Globe,
    /// Opens the emoji panel.
    Emoji,
    /// The system's input method picker (function strip).
    ImeSwitch,
    /// Voice input (function strip).
    Voice,
    /// Hides the keyboard (function strip, left end; docs/IME-DESIGN.md 12.11).
    Hide,
    /// One-handed keyboard: back to full width. Its text is the side the keys are on.
    OneHand,
}

/// What a key is: `text` is what it types (letters and other characters).
#[derive(Debug, Clone, PartialEq)]
pub struct KeySpec {
    pub kind: KeyKind,
    pub text: String,
    /// Relative width in units of a letter key.
    pub weight: f32,
    /// Typed on long press (top row digits).
    pub alt: Option<String>,
}

impl KeySpec {
    fn new(kind: KeyKind, text: &str, weight: f32) -> Self {
        KeySpec {
            kind,
            text: text.to_string(),
            weight,
            alt: None,
        }
    }
    fn letter(c: char) -> Self {
        Self::new(KeyKind::Letter, &c.to_string(), 1.0)
    }
    fn char(s: &str, weight: f32) -> Self {
        Self::new(KeyKind::Char, s, weight)
    }
    fn weighted(&self, weight: f32) -> Self {
        KeySpec {
            weight,
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub spec: KeySpec,
    /// What is drawn, px.
    pub rect: Rect,
    /// A ghost key: a faint copy of a key of the other half, shown in the split keyboard's gap
    /// (docs/IME-DESIGN.md 12.3). Holds the area that types it; touches there skip the touch model.
    pub ghost: Option<Rect>,
}

impl Key {
    pub fn kind(&self) -> &KeyKind {
        &self.spec.kind
    }
    pub fn text(&self) -> &str {
        &self.spec.text
    }
    pub fn is_letter(&self) -> bool {
        self.spec.kind == KeyKind::Letter
    }
    /// A button of the function strip under the keys (drawn without a key face).
    pub fn in_strip(&self) -> bool {
        matches!(
            self.spec.kind,
            KeyKind::Hide | KeyKind::Globe | KeyKind::ImeSwitch | KeyKind::Voice
        )
    }
    /// The letter `a`..`z` of a letter key.
    pub fn letter(&self) -> Option<u8> {
        let b = self.spec.text.as_bytes();
        (self.is_letter() && b.len() == 1 && b[0].is_ascii_lowercase()).then(|| b[0])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Form {
    Standard,
    Split,
    Centered,
    Floating,
}

impl Form {
    pub fn name(self) -> &'static str {
        match self {
            Form::Standard => "standard",
            Form::Split => "split",
            Form::Centered => "centered",
            Form::Floating => "floating",
        }
    }
    pub fn from_name(s: &str) -> Option<Form> {
        [Form::Standard, Form::Split, Form::Centered, Form::Floating]
            .into_iter()
            .find(|f| f.name() == s)
    }
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// A fold or hinge, in pixels of the keyboard's window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hinge {
    pub rect: Rect,
    pub vertical: bool,
    /// Half opened (book or tabletop posture) rather than flat.
    pub half_opened: bool,
    /// Content cannot cross it (a physical gap, or an occluding hinge).
    pub separating: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitMode {
    /// Follow the rules of docs/IME-DESIGN.md 12.3 (split on unfolded foldables).
    #[default]
    Auto,
    On,
    Off,
}

/// What the user picked in the bar's "⋯" menu, remembered per [`PlanInput::class`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    /// One piece: full width on narrow windows, centred on wide ones.
    Whole,
    Split,
    Floating,
    /// One-handed (phones): the keys narrowed toward the left or right edge.
    Left,
    Right,
}

/// Width of the one-handed keyboard's free column, as a share of the usable width, and its
/// bounds in dp.
const ONE_HAND_SHARE: f32 = 0.14;
const ONE_HAND_MIN_DP: f32 = 48.0;
const ONE_HAND_MAX_DP: f32 = 72.0;

/// Whether a one-handed keyboard is offered here (where one piece spans the width).
pub fn one_hand_available(input: &PlanInput) -> bool {
    whole(input) == Form::Standard
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    pub width: f32,
    pub height: f32,
    pub density: f32,
    pub hinge: Option<Hinge>,
    pub page: Page,
    pub chinese: bool,
    /// The user's choice for this class of posture, if any.
    pub choice: Option<Choice>,
    pub split: SplitMode,
    /// Keep this form (pinyin is being typed: keys must not move under the fingers).
    pub keep: Option<Form>,
    /// Bottom inset the keyboard must leave free (gesture bar and the system's IME buttons), px.
    pub inset_bottom: f32,
    /// Left / right insets (cutouts in landscape), px.
    pub inset_left: f32,
    pub inset_right: f32,
    /// Room kept between the keys and the left / right display edges, px. Counted from the edge,
    /// so a larger inset already covers it.
    pub margin_side: f32,
    /// Room between the bottom row and the system's band below it, px.
    pub margin_bottom: f32,
}

impl PlanInput {
    pub fn new(width: f32, height: f32, density: f32) -> Self {
        PlanInput {
            width,
            height,
            density,
            hinge: None,
            page: Page::Letters,
            chinese: true,
            choice: None,
            split: SplitMode::Auto,
            keep: None,
            inset_bottom: 0.0,
            inset_left: 0.0,
            inset_right: 0.0,
            margin_side: SIDE_DP * density,
            margin_bottom: BOTTOM_DP * density,
        }
    }

    fn shortest_dp(&self) -> f32 {
        self.width.min(self.height) / self.density
    }

    /// A horizontal fold, half opened: the device stands on its lower half.
    fn tabletop(&self) -> bool {
        self.hinge.is_some_and(|h| !h.vertical && h.half_opened)
    }

    /// The class of posture a choice in the "⋯" menu is remembered for: "phone", "tabletop",
    /// "unfolded-upright" or "unfolded-sideways".
    pub fn class(&self) -> &'static str {
        if self.tabletop() {
            "tabletop"
        } else if self.shortest_dp() < LARGE_DP {
            "phone"
        } else if self.width > self.height {
            "unfolded-sideways"
        } else {
            "unfolded-upright"
        }
    }

    /// The window is wide enough for two halves of thumb-sized keys and a gap.
    pub fn can_split(&self) -> bool {
        self.width / self.density >= 2.0 * SPLIT_SIDE_DP + 10.0 * SPLIT_MIN_DP + SPLIT_GAP_DP
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub form: Form,
    /// Size of the keyboard view (candidate bar included), px.
    pub width: f32,
    pub height: f32,
    /// Candidate bar height, px. Keys start below it.
    pub bar_height: f32,
    /// Where the keyboard view sits horizontally in the window (centred, floating default).
    pub offset_x: f32,
    /// The keys, then the ghost keys of a split keyboard (see [`Key::ghost`]).
    pub keys: Vec<Key>,
    /// Horizontal ranges of the candidate bar that are usable (it never crosses a separating hinge).
    pub bar_spans: Vec<(f32, f32)>,
    pub key_height: f32,
    /// Horizontal and vertical gaps between keys, px.
    pub gap_x: f32,
    pub gap_y: f32,
    /// Top of the function strip (中/英, input method picker, voice) under the keys. Panels
    /// (clipboard, emoji, menu) cover the keys above it, never the strip.
    pub strip_top: f32,
}

impl Plan {
    /// The keys without the ghost keys (they come last).
    pub fn real_keys(&self) -> &[Key] {
        let n = self
            .keys
            .iter()
            .position(|k| k.ghost.is_some())
            .unwrap_or(self.keys.len());
        &self.keys[..n]
    }

    /// The ghost key whose touch slot holds (`x`, `y`).
    pub fn ghost_at(&self, x: f32, y: f32) -> Option<usize> {
        self.keys
            .iter()
            .position(|k| k.ghost.is_some_and(|s| s.contains(x, y)))
    }
}

const LARGE_DP: f32 = 600.0;
const TABLET_DP: f32 = 800.0;
const FLOATING_WIDTH_DP: f32 = 360.0;
/// Key pitch of the centred keyboard.
const CENTERED_UNIT_DP: f32 = 46.0;
/// Default room between the keys and the side edges, and under the bottom row.
pub const SIDE_DP: f32 = 10.0;
pub const BOTTOM_DP: f32 = 8.0;
/// Split keyboard: side margin, key pitch range, smallest gap between the halves.
const SPLIT_SIDE_DP: f32 = 12.0;
const SPLIT_MIN_DP: f32 = 44.0;
const SPLIT_MAX_DP: f32 = 58.0;
const SPLIT_GAP_DP: f32 = 96.0;
/// Where the split cuts the grid (in key units): the halves are standard QWERTY pulled apart.
const CUT: f32 = 5.5;
/// Ghost keys: size relative to a key.
pub const GHOST_SCALE: f32 = 0.9;
/// Space between the candidate bar and the top row.
const BAR_GAP_DP: f32 = 8.0;
/// The function strip under the keys, and the width of each of its buttons.
pub const STRIP_DP: f32 = 40.0;
const STRIP_BUTTON_DP: f32 = 64.0;
/// Height of the drag handle under the floating keyboard, dp.
pub const HANDLE_DP: f32 = 14.0;

/// The letter grid, ten key units wide (docs/IME-DESIGN.md 12.4). The middle row is indented by
/// half a key; the bottom row is `123 · emoji · space · ， · enter`.
pub fn letter_rows(chinese: bool) -> Vec<Vec<KeySpec>> {
    let digits = b"1234567890";
    let top = "qwertyuiop"
        .chars()
        .enumerate()
        .map(|(i, c)| KeySpec {
            alt: Some((digits[i] as char).to_string()),
            ..KeySpec::letter(c)
        })
        .collect();
    let mid = "asdfghjkl".chars().map(KeySpec::letter).collect();
    let mut low = vec![KeySpec::new(KeyKind::Shift, "", 1.5)];
    low.extend("zxcvbnm".chars().map(KeySpec::letter));
    low.push(KeySpec::new(KeyKind::Delete, "", 1.5));
    let (comma, stop) = if chinese { ("，", "。") } else { (",", ".") };
    let bottom = vec![
        KeySpec::new(KeyKind::Page(Page::Symbols), "", 1.5),
        KeySpec::new(KeyKind::Emoji, "", 1.0),
        KeySpec::new(KeyKind::Space, " ", 5.0),
        KeySpec {
            alt: Some(stop.to_string()),
            ..KeySpec::char(comma, 1.0)
        },
        KeySpec::new(KeyKind::Enter, "", 1.5),
    ];
    vec![top, mid, low, bottom]
}

pub fn symbol_rows(page: Page, chinese: bool) -> Vec<Vec<KeySpec>> {
    let chars = |s: &str, w: f32| -> Vec<KeySpec> {
        s.chars()
            .map(|c| KeySpec::char(&c.to_string(), w))
            .collect()
    };
    let (r1, r2, r3) = match (page, chinese) {
        (Page::Symbols, true) => ("1234567890", "-/：；（）¥@“”", "。，、？！."),
        (Page::Symbols, false) => ("1234567890", "-/:;()$&@\"", ".,?!'"),
        (_, true) => ("【】｛｝#%^*+=", "_\\|～《》€$£·", "…，、？！‘"),
        (_, false) => ("[]{}#%^*+=", "_\\|~<>€£¥•", ".,?!'"),
    };
    let other = if page == Page::Symbols {
        Page::More
    } else {
        Page::Symbols
    };
    let mut low = vec![KeySpec::new(KeyKind::Page(other), "", 1.5)];
    low.extend(chars(r3, 7.0 / r3.chars().count() as f32));
    low.push(KeySpec::new(KeyKind::Delete, "", 1.5));
    let bottom = vec![
        KeySpec::new(KeyKind::Page(Page::Letters), "", 1.5),
        KeySpec::new(KeyKind::Emoji, "", 1.0),
        KeySpec::new(KeyKind::Space, " ", 5.0),
        KeySpec::char(if chinese { "。" } else { "." }, 1.0),
        KeySpec::new(KeyKind::Enter, "", 1.5),
    ];
    vec![chars(r1, 1.0), chars(r2, 1.0), low, bottom]
}

pub fn rows(input: &PlanInput) -> Vec<Vec<KeySpec>> {
    match input.page {
        Page::Letters => letter_rows(input.chinese),
        p => symbol_rows(p, input.chinese),
    }
}

/// One piece: centred on wide windows and in tabletop posture, else full width.
fn whole(input: &PlanInput) -> Form {
    let w_dp = input.width / input.density;
    if input.tabletop() || (input.shortest_dp() >= LARGE_DP && w_dp >= LARGE_DP) {
        Form::Centered
    } else {
        Form::Standard
    }
}

/// The form for this window (docs/IME-DESIGN.md 12.3).
pub fn choose_form(input: &PlanInput) -> Form {
    if let Some(f) = input.keep {
        return match f {
            Form::Split if !input.can_split() => whole(input),
            f => f,
        };
    }
    match input.choice {
        Some(Choice::Floating) => return Form::Floating,
        Some(Choice::Split) if input.can_split() => return Form::Split,
        Some(_) => return whole(input),
        None => {}
    }
    match input.split {
        SplitMode::On if input.can_split() => Form::Split,
        SplitMode::On | SplitMode::Off => whole(input),
        SplitMode::Auto => {
            let s = input.shortest_dp();
            if input.tabletop() || s >= TABLET_DP {
                Form::Centered
            } else if s >= LARGE_DP && input.can_split() {
                Form::Split
            } else {
                Form::Standard
            }
        }
    }
}

/// Vertical metrics in dp: (candidate bar, key height, row pitch) — docs/IME-DESIGN.md 12.5.
fn metrics(form: Form, input: &PlanInput) -> (f32, f32, f32) {
    let landscape = input.width > input.height;
    match form {
        Form::Split if landscape => (46.0, 44.0, 53.0),
        Form::Split => (46.0, 48.0, 58.0),
        // A phone on its side: the same keyboard, lower.
        Form::Standard if landscape && input.height / input.density < 500.0 => (38.0, 36.0, 44.0),
        _ => (44.0, 44.0, 54.0),
    }
}

/// A key placed on the grid: `x0`..`x1` in key units from the row's start.
struct Cell {
    spec: KeySpec,
    x0: f32,
    x1: f32,
}

fn cells(row: &[KeySpec], indent: f32) -> Vec<Cell> {
    let mut x = indent;
    row.iter()
        .map(|spec| {
            let c = Cell {
                spec: spec.clone(),
                x0: x,
                x1: x + spec.weight,
            };
            x = c.x1;
            c
        })
        .collect()
}

/// Where the split cuts a row, in key units: the last key edge at or before [`CUT`], or [`CUT`]
/// itself through the space bar (each half gets a piece of it).
fn cut_of(cells: &[Cell]) -> f32 {
    if cells
        .iter()
        .any(|c| c.spec.kind == KeyKind::Space && c.x0 < CUT && c.x1 > CUT)
    {
        return CUT;
    }
    cells
        .iter()
        .map(|c| c.x1)
        .filter(|&x| x <= CUT + 1e-3)
        .fold(0.0, f32::max)
}

fn face(x0: f32, x1: f32, top: f32, key_h: f32, gap: f32) -> Rect {
    Rect::new(x0 + gap / 2.0, top, x1 - gap / 2.0, top + key_h)
}

pub fn plan(input: &PlanInput) -> Plan {
    let d = input.density;
    let form = choose_form(input);
    let (bar_dp, key_dp, pitch_dp) = metrics(form, input);
    let bar_h = (bar_dp * d).round();
    let mut key_h = key_dp * d;
    let mut pitch = pitch_dp * d;
    let gap = if form == Form::Split { 8.0 } else { 6.0 } * d;
    let rows = rows(input);
    let n = rows.len() as f32;
    let floating = form == Form::Floating;
    // The floating keyboard keeps no bottom margin: its handle is below it.
    let bottom = if floating {
        4.0 * d
    } else {
        input.margin_bottom.round()
    };
    let top_gap = BAR_GAP_DP * d;

    // A horizontal fold in tabletop posture: the keyboard stays below it.
    if let Some(h) = input.hinge
        && !h.vertical
        && (h.half_opened || h.separating)
    {
        let room =
            input.height - h.rect.b - input.inset_bottom - bottom - STRIP_DP * d - bar_h - top_gap;
        let need = (n - 1.0) * pitch + key_h;
        if need > room {
            let s = (room / need).max(30.0 / key_dp);
            key_h *= s;
            pitch *= s;
        }
    }
    let strip_h = STRIP_DP * d;
    let keys_height = top_gap + (n - 1.0) * pitch + key_h + bottom + strip_h;
    let height = if floating {
        bar_h + keys_height.round() + (HANDLE_DP * d).round()
    } else {
        bar_h + keys_height.round() + input.inset_bottom
    };
    let row_top = |i: usize| bar_h + top_gap + i as f32 * pitch;
    let side_l = input.inset_left.max(input.margin_side);
    let side_r = input.inset_right.max(input.margin_side);
    let grid: Vec<Vec<Cell>> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| cells(r, indent_for(i, r)))
        .collect();

    let mut plan = Plan {
        form,
        width: input.width,
        height,
        bar_height: bar_h,
        offset_x: 0.0,
        keys: Vec::new(),
        bar_spans: Vec::new(),
        key_height: key_h,
        gap_x: gap,
        gap_y: pitch - key_h,
        strip_top: (row_top(rows.len() - 1) + key_h + bottom).round(),
    };
    match form {
        Form::Standard | Form::Centered | Form::Floating => {
            let hand = match input.choice {
                Some(Choice::Left) if form == Form::Standard => Some(true),
                Some(Choice::Right) if form == Form::Standard => Some(false),
                _ => None,
            };
            let (width, x0, u) = match form {
                Form::Standard if hand.is_some() => {
                    let avail = input.width - side_l - side_r;
                    let col = (avail * ONE_HAND_SHARE)
                        .clamp(ONE_HAND_MIN_DP * d, ONE_HAND_MAX_DP * d)
                        .round();
                    let u = (avail - col) / 10.0;
                    let x0 = if hand == Some(true) {
                        side_l
                    } else {
                        side_l + col
                    };
                    // The free column holds the button back to full width, level with the
                    // middle row.
                    let (l, r) = if hand == Some(true) {
                        (side_l + 10.0 * u, input.width - side_r)
                    } else {
                        (side_l, side_l + col)
                    };
                    plan.keys.push(Key {
                        spec: KeySpec::new(
                            KeyKind::OneHand,
                            if hand == Some(true) { "left" } else { "right" },
                            1.0,
                        ),
                        rect: face(l, r, row_top(1), key_h, gap),
                        ghost: None,
                    });
                    (input.width, x0, u)
                }
                // Keys avoid side insets only when the keyboard spans the whole width.
                Form::Standard => (input.width, side_l, (input.width - side_l - side_r) / 10.0),
                Form::Centered => {
                    let side = SPLIT_SIDE_DP * d;
                    let u = (CENTERED_UNIT_DP * d).min((input.width - 2.0 * side) / 10.0);
                    ((10.0 * u + 2.0 * side).round(), side, u)
                }
                _ => {
                    let width = input.width.min(FLOATING_WIDTH_DP * d).round();
                    let side = 6.0 * d;
                    (width, side, (width - 2.0 * side) / 10.0)
                }
            };
            plan.width = width;
            if form != Form::Standard {
                plan.offset_x = ((input.width - width) / 2.0).floor();
            }
            for (i, row) in grid.iter().enumerate() {
                for c in row {
                    plan.keys.push(Key {
                        spec: c.spec.clone(),
                        rect: face(x0 + c.x0 * u, x0 + c.x1 * u, row_top(i), key_h, gap),
                        ghost: None,
                    });
                }
            }
            plan.bar_spans = if form == Form::Standard {
                vec![(side_l, input.width - side_r)]
            } else {
                vec![(x0, width - x0)]
            };
        }
        Form::Split => split(input, &grid, &mut plan, side_l, side_r, row_top),
    }
    strip(input, &mut plan);
    plan
}

/// The function strip: 中/英 at the left end, the input method picker in the middle, voice at the
/// right end (docs/IME-DESIGN.md 12.4). It stays visible under every panel. Its keys go after the
/// other keys and before the ghost keys.
fn strip(input: &PlanInput, plan: &mut Plan) {
    let d = input.density;
    let (l, r) = match plan.bar_spans.as_slice() {
        [first, .., last] => (first.0, last.1),
        [only] => *only,
        [] => (0.0, plan.width),
    };
    let w = STRIP_BUTTON_DP * d;
    let t = plan.strip_top;
    let b = t + STRIP_DP * d;
    // In the middle, or left of a separating hinge.
    let cx = match plan.bar_spans.as_slice() {
        [first, _, ..] => first.1 - w / 2.0 - 8.0 * d,
        _ => (l + r) / 2.0,
    };
    let at = plan
        .keys
        .iter()
        .position(|k| k.ghost.is_some())
        .unwrap_or(plan.keys.len());
    let keys = [
        (KeyKind::Hide, Rect::new(l, t, l + w, b)),
        (KeyKind::Globe, Rect::new(l + w, t, l + 2.0 * w, b)),
        (
            KeyKind::ImeSwitch,
            Rect::new(cx - w / 2.0, t, cx + w / 2.0, b),
        ),
        (KeyKind::Voice, Rect::new(r - w, t, r, b)),
    ];
    for (i, (kind, rect)) in keys.into_iter().enumerate() {
        plan.keys.insert(
            at + i,
            Key {
                spec: KeySpec::new(kind, "", 1.0),
                rect,
                ghost: None,
            },
        );
    }
}

/// Two halves against the edges with standard QWERTY rows, the gap between them showing the other
/// half's nearest keys (docs/IME-DESIGN.md 12.3).
fn split(
    input: &PlanInput,
    grid: &[Vec<Cell>],
    plan: &mut Plan,
    side_l: f32,
    side_r: f32,
    row_top: impl Fn(usize) -> f32,
) {
    let d = input.density;
    let side_l = side_l.max(SPLIT_SIDE_DP * d);
    let side_r = side_r.max(SPLIT_SIDE_DP * d);
    let usable = input.width - side_l - side_r;
    let mut u = ((usable - SPLIT_GAP_DP * d) / 10.0).clamp(SPLIT_MIN_DP * d, SPLIT_MAX_DP * d);
    // A vertical hinge stays inside the gap: the left half ends before it (CUT units), the right
    // half (from the top row's cut, 5 units from its end) starts after it.
    let hinge = input.hinge.filter(|h| h.vertical);
    if let Some(h) = hinge {
        let m = 8.0 * d;
        u = u
            .min((h.rect.l - m - side_l) / CUT)
            .min((input.width - side_r - h.rect.r - m) / 5.0)
            .max(30.0 * d);
    }
    let xl = side_l;
    // Offset of the right half: the gap between the halves.
    let shift = usable - 10.0 * u;
    let (key_h, gap) = (plan.key_height, plan.gap_x);
    let gap_y = plan.gap_y;
    let mut ghosts = Vec::new();
    for (i, row) in grid.iter().enumerate() {
        let top = row_top(i);
        let cut = cut_of(row);
        let mut left = Vec::new();
        let mut right = Vec::new();
        for c in row {
            if c.x1 <= cut + 1e-3 {
                left.push((c.spec.clone(), c.x0, c.x1));
            } else if c.x0 >= cut - 1e-3 {
                right.push((c.spec.clone(), c.x0, c.x1));
            } else {
                // The space bar: one piece on each side of the cut.
                left.push((c.spec.weighted(cut - c.x0), c.x0, cut));
                right.push((c.spec.weighted(c.x1 - cut), cut, c.x1));
            }
        }
        for (spec, x0, x1) in &left {
            plan.keys.push(Key {
                spec: spec.clone(),
                rect: face(xl + x0 * u, xl + x1 * u, top, key_h, gap),
                ghost: None,
            });
        }
        for (spec, x0, x1) in &right {
            plan.keys.push(Key {
                spec: spec.clone(),
                rect: face(xl + shift + x0 * u, xl + shift + x1 * u, top, key_h, gap),
                ghost: None,
            });
        }
        // Ghost keys: from each cut towards the middle of the gap, the other half's keys in
        // QWERTY order, as many whole ones as fit in that side's half of the gap.
        let c_l = xl + cut * u;
        let c_r = c_l + shift;
        let mut lim_l = c_l + shift / 2.0;
        let mut lim_r = c_r - shift / 2.0;
        if let Some(h) = hinge {
            lim_l = lim_l.min(h.rect.l);
            lim_r = lim_r.max(h.rect.r);
        }
        let mid = top + key_h / 2.0;
        let (gh, gg) = (key_h * GHOST_SCALE, gap * GHOST_SCALE);
        let slot_t = top - gap_y / 2.0;
        let slot_b = top + key_h + gap_y / 2.0;
        let ghost = |spec: &KeySpec, l: f32, r: f32| Key {
            spec: spec.clone(),
            rect: Rect::new(l + gg / 2.0, mid - gh / 2.0, r - gg / 2.0, mid + gh / 2.0),
            ghost: Some(Rect::new(l, slot_t, r, slot_b)),
        };
        let mut x = c_l;
        for (spec, x0, x1) in right.iter().filter(|k| k.0.kind != KeyKind::Space) {
            let w = (x1 - x0) * u * GHOST_SCALE;
            if x + w > lim_l + 0.5 {
                break;
            }
            ghosts.push(ghost(spec, x, x + w));
            x += w;
        }
        let mut x = c_r;
        for (spec, x0, x1) in left.iter().rev().filter(|k| k.0.kind != KeyKind::Space) {
            let w = (x1 - x0) * u * GHOST_SCALE;
            if x - w < lim_r - 0.5 {
                break;
            }
            ghosts.push(ghost(spec, x - w, x));
            x -= w;
        }
    }
    plan.keys.extend(ghosts);
    plan.bar_spans = match hinge {
        Some(h) if h.separating => vec![(side_l, h.rect.l), (h.rect.r, input.width - side_r)],
        _ => vec![(side_l, input.width - side_r)],
    };
}

/// The middle row of letters is indented by half a key, as on a typewriter.
fn indent_for(row: usize, specs: &[KeySpec]) -> f32 {
    if row == 1 && specs.len() == 9 && specs.iter().all(|k| k.kind == KeyKind::Letter) {
        0.5
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: f32 = 3.0;

    fn phone(landscape: bool) -> PlanInput {
        if landscape {
            PlanInput::new(2400.0, 1080.0, D)
        } else {
            PlanInput::new(1080.0, 2400.0, D)
        }
    }

    /// An unfolded foldable, 730 x 823 dp (or turned, 823 x 730).
    fn unfolded(sideways: bool) -> PlanInput {
        if sideways {
            PlanInput::new(823.0 * D, 730.0 * D, D)
        } else {
            PlanInput::new(730.0 * D, 823.0 * D, D)
        }
    }

    fn letters(p: &Plan) -> usize {
        p.real_keys().iter().filter(|k| k.is_letter()).count()
    }

    fn key<'a>(p: &'a Plan, t: &str) -> &'a Key {
        p.real_keys().iter().find(|k| k.text() == t).unwrap()
    }

    fn ghosts(p: &Plan) -> Vec<&Key> {
        p.keys.iter().filter(|k| k.ghost.is_some()).collect()
    }

    fn no_overlap(keys: &[Key]) {
        for a in keys {
            for b in keys {
                if !std::ptr::eq(a, b) {
                    let overlap = a.rect.l < b.rect.r
                        && b.rect.l < a.rect.r
                        && a.rect.t < b.rect.b
                        && b.rect.t < a.rect.b;
                    assert!(!overlap, "{:?} overlaps {:?}", a.spec, b.spec);
                }
            }
        }
    }

    #[test]
    fn phone_is_standard_and_full_width() {
        let p = plan(&phone(false));
        assert_eq!(p.form, Form::Standard);
        assert_eq!(p.width, 1080.0);
        assert_eq!(letters(&p), 26);
        assert!(ghosts(&p).is_empty());
        for k in &p.keys {
            assert!(
                k.rect.l >= 10.0 * D
                    && k.rect.r <= p.width - 10.0 * D
                    && k.rect.t >= p.bar_height
                    && (k.in_strip() || k.rect.b <= p.strip_top - 8.0 * D)
            );
        }
        no_overlap(&p.keys);
        // The middle row is indented: "a" starts right of "q".
        assert!(key(&p, "a").rect.l > key(&p, "q").rect.l + key(&p, "q").rect.w() / 3.0);
        // Bottom row: 123 · emoji · space (5 keys wide) · ， · enter; then the function strip.
        let n = p.keys.len();
        let strip: Vec<&KeyKind> = p.keys[n - 4..].iter().map(|k| k.kind()).collect();
        assert_eq!(
            strip,
            [
                &KeyKind::Hide,
                &KeyKind::Globe,
                &KeyKind::ImeSwitch,
                &KeyKind::Voice
            ]
        );
        let bottom: Vec<&KeyKind> = p.keys[n - 9..n - 4].iter().map(|k| k.kind()).collect();
        assert_eq!(
            bottom,
            [
                &KeyKind::Page(Page::Symbols),
                &KeyKind::Emoji,
                &KeyKind::Space,
                &KeyKind::Char,
                &KeyKind::Enter
            ]
        );
        let space = key(&p, " ");
        assert!((space.rect.w() + p.gap_x - 5.0 * (key(&p, "q").rect.w() + p.gap_x)).abs() < 1.0);
        assert_eq!(key(&p, "，").spec.alt.as_deref(), Some("。"));
        // 44 dp keys, 54 dp rows, 8 dp from the bottom row to the system's band.
        assert_eq!(p.key_height, 44.0 * D);
        assert_eq!(p.key_height + p.gap_y, 54.0 * D);
        assert_eq!(space.rect.b + 8.0 * D, p.strip_top);
        assert_eq!(p.strip_top + STRIP_DP * D, p.height);
        assert!(p.keys[n - 4].rect.l < 20.0 * D && p.keys[n - 1].rect.r > p.width - 20.0 * D);
    }

    #[test]
    fn landscape_keys_are_shorter() {
        assert!(plan(&phone(true)).key_height < plan(&phone(false)).key_height);
        assert_eq!(plan(&phone(true)).form, Form::Standard);
    }

    #[test]
    fn unfolded_upright_splits_between_t_and_y() {
        let p = plan(&unfolded(false));
        assert_eq!(p.form, Form::Split);
        assert_eq!(letters(&p), 26);
        no_overlap(&p.keys);
        let left_of_gap = |t: &str| key(&p, t).rect.r < p.width / 2.0;
        for t in ["q", "t", "a", "g", "z", "v"] {
            assert!(left_of_gap(t), "{t}");
        }
        for t in ["y", "p", "h", "l", "b", "m"] {
            assert!(!left_of_gap(t), "{t}");
        }
        // 58 dp pitch, 8 dp between keys; the gap is what is left (about 126 dp).
        let (q, w) = (key(&p, "q"), key(&p, "w"));
        assert!((w.rect.l - q.rect.l - 58.0 * D).abs() < 0.5);
        assert!((q.rect.w() - 50.0 * D).abs() < 0.5);
        let gap = key(&p, "h").rect.l - key(&p, "g").rect.r - p.gap_x;
        assert!((gap - 126.0 * D).abs() < 1.0, "{}", gap / D);
        // Both halves have a space bar, together as wide as the whole keyboard's one.
        let spaces: Vec<&Key> = p
            .real_keys()
            .iter()
            .filter(|k| *k.kind() == KeyKind::Space)
            .collect();
        assert_eq!(spaces.len(), 2);
        assert!((spaces[0].spec.weight - 3.0).abs() < 1e-4);
        assert!((spaces[1].spec.weight - 2.0).abs() < 1e-4);
        assert_eq!(p.key_height, 48.0 * D);
    }

    #[test]
    fn ghost_keys_fill_half_the_gap() {
        // Upright: one column each side.
        let p = plan(&unfolded(false));
        let names: Vec<String> = ghosts(&p)
            .iter()
            .map(|k| format!("{:?}{}", k.kind(), k.text()))
            .collect();
        assert_eq!(
            names,
            [
                "Lettery", "Lettert", "Letterh", "Letterg", "Letterb", "Letterv", "Char，", "Emoji"
            ]
        );
        // Sideways: two columns each side.
        let p = plan(&unfolded(true));
        let g = ghosts(&p);
        assert!(g.iter().any(|k| k.text() == "u") && g.iter().any(|k| k.text() == "r"));
        assert!(!g.iter().any(|k| k.text() == "i"));
        no_overlap(&p.keys);
        for k in &g {
            // 0.9 of a key, vertically centred on its row.
            assert!((k.rect.h() - 0.9 * p.key_height).abs() < 0.5);
            assert!(*k.kind() != KeyKind::Space);
        }
        // y's ghost starts where t's half of the gap between them ends.
        let (t, y) = (key(&p, "t"), g.iter().find(|k| k.text() == "y").unwrap());
        assert!((y.ghost.unwrap().l - (t.rect.r + p.gap_x / 2.0)).abs() < 0.5);
        assert_eq!(
            p.ghost_at(y.rect.cx(), y.rect.cy())
                .map(|i| p.keys[i].text()),
            Some("y")
        );
        assert_eq!(p.ghost_at(t.rect.cx(), t.rect.cy()), None);
    }

    #[test]
    fn split_gap_follows_a_vertical_hinge() {
        let hinge = Hinge {
            rect: Rect::new(1300.0, 0.0, 1320.0, 2480.0),
            vertical: true,
            half_opened: false,
            separating: true,
        };
        let mut input = PlanInput::new(2200.0, 2480.0, D);
        input.hinge = Some(hinge);
        let p = plan(&input);
        assert_eq!(p.form, Form::Split);
        for k in &p.keys {
            let r = k.ghost.unwrap_or(k.rect);
            assert!(
                r.r <= hinge.rect.l || r.l >= hinge.rect.r,
                "{:?} crosses the hinge",
                k.spec
            );
        }
        assert_eq!(p.bar_spans.len(), 2);
    }

    #[test]
    fn forms_follow_the_rules() {
        let form = |i: &PlanInput| choose_form(i);
        assert_eq!(form(&phone(false)), Form::Standard);
        assert_eq!(form(&unfolded(false)), Form::Split);
        assert_eq!(form(&unfolded(true)), Form::Split);
        // Tablets: centred.
        assert_eq!(form(&PlanInput::new(2560.0, 1600.0, 2.0)), Form::Centered);
        // The user's choice wins; a phone has no room to split.
        let mut i = unfolded(false);
        i.choice = Some(Choice::Whole);
        assert_eq!(form(&i), Form::Centered);
        let mut i = phone(false);
        i.choice = Some(Choice::Split);
        assert_eq!(form(&i), Form::Standard);
        i.choice = Some(Choice::Floating);
        assert_eq!(form(&i), Form::Floating);
        // The setting, then the form being kept while pinyin is typed.
        let mut i = unfolded(false);
        i.split = SplitMode::Off;
        assert_eq!(form(&i), Form::Centered);
        i.keep = Some(Form::Split);
        assert_eq!(form(&i), Form::Split);
        assert_eq!(phone(false).class(), "phone");
        assert_eq!(unfolded(false).class(), "unfolded-upright");
        assert_eq!(unfolded(true).class(), "unfolded-sideways");
    }

    #[test]
    fn wide_tablet_is_centered() {
        let p = plan(&PlanInput::new(2560.0, 1600.0, 2.0));
        assert_eq!(p.form, Form::Centered);
        assert_eq!(p.width, (10.0 * 46.0 + 24.0) * 2.0);
        assert_eq!(p.offset_x, ((2560.0 - p.width) / 2.0).floor());
    }

    #[test]
    fn tabletop_keeps_the_keyboard_below_the_fold() {
        let mut input = PlanInput::new(2200.0, 2480.0, D);
        input.hinge = Some(Hinge {
            rect: Rect::new(0.0, 1300.0, 2200.0, 1320.0),
            vertical: false,
            half_opened: true,
            separating: false,
        });
        assert_eq!(input.class(), "tabletop");
        let p = plan(&input);
        assert_eq!(p.form, Form::Centered);
        assert!(p.height <= 2480.0 - 1320.0);
    }

    #[test]
    fn floating_is_phone_sized() {
        let mut input = unfolded(false);
        input.choice = Some(Choice::Floating);
        let p = plan(&input);
        assert_eq!(p.form, Form::Floating);
        assert!(p.width <= 360.0 * D + 1.0);
    }

    #[test]
    fn side_insets_are_avoided_in_landscape() {
        // A narrow landscape window (550 dp) keeps the full-width form.
        let mut input = PlanInput::new(2200.0, 1000.0, 4.0);
        input.inset_left = 100.0;
        input.inset_right = 80.0;
        let p = plan(&input);
        assert_eq!(p.form, Form::Standard);
        for k in &p.keys {
            assert!(k.rect.l >= 100.0 && k.rect.r <= 2200.0 - 80.0);
        }
    }

    #[test]
    fn symbol_pages_have_their_keys() {
        for unf in [false, true] {
            let mut input = if unf { unfolded(false) } else { phone(false) };
            input.page = Page::Symbols;
            let p = plan(&input);
            assert!(p.keys.iter().any(|k| k.text() == "1"));
            assert!(
                p.keys
                    .iter()
                    .any(|k| k.spec.kind == KeyKind::Page(Page::Letters))
            );
            no_overlap(p.real_keys());
        }
    }

    #[test]
    fn margins_keep_keys_off_the_edges() {
        let base = PlanInput::new(1080.0, 2400.0, 3.0);
        let mut wide = base.clone();
        wide.margin_side = 48.0;
        wide.margin_bottom = base.margin_bottom + 36.0;
        let a = plan(&base);
        let b = plan(&wide);
        let left = |p: &Plan| p.keys.iter().map(|k| k.rect.l).fold(f32::MAX, f32::min);
        let right = |p: &Plan| p.keys.iter().map(|k| k.rect.r).fold(f32::MIN, f32::max);
        assert!(left(&b) >= 48.0 && left(&b) > left(&a));
        assert!(right(&b) <= 1080.0 - 48.0);
        assert_eq!(b.height, a.height + 36.0);
        // Same rows, so the bottom row now ends 36 px higher relative to the view's bottom.
        let bottom = |p: &Plan| {
            p.keys
                .iter()
                .filter(|k| !k.in_strip())
                .map(|k| k.rect.b)
                .fold(f32::MIN, f32::max)
        };
        assert_eq!(bottom(&a), bottom(&b));
        // A cutout wider than the margin wins over it.
        let mut cut = wide.clone();
        cut.inset_left = 100.0;
        assert!(left(&plan(&cut)) >= 100.0);
        // The system's band below the keys is part of the view, with no keys in it.
        let mut nav = base.clone();
        nav.inset_bottom = 48.0 * D;
        let n = plan(&nav);
        assert_eq!(n.height, a.height + 48.0 * D);
        assert_eq!(bottom(&n), bottom(&a));
    }

    #[test]
    fn one_handed_narrows_the_keys_toward_a_side() {
        let mut i = PlanInput::new(1080.0, 2400.0, 3.0);
        i.choice = Some(Choice::Left);
        let p = plan(&i);
        assert_eq!(p.form, Form::Standard);
        let btn = p
            .keys
            .iter()
            .find(|k| *k.kind() == KeyKind::OneHand)
            .unwrap();
        assert_eq!(btn.text(), "left");
        let letters_r = p
            .keys
            .iter()
            .filter(|k| k.is_letter())
            .map(|k| k.rect.r)
            .fold(0.0, f32::max);
        assert!(letters_r < btn.rect.l);
        assert!(btn.rect.w() >= 40.0 * 3.0);
        i.choice = Some(Choice::Right);
        let p = plan(&i);
        let btn = p
            .keys
            .iter()
            .find(|k| *k.kind() == KeyKind::OneHand)
            .unwrap();
        let letters_l = p
            .keys
            .iter()
            .filter(|k| k.is_letter())
            .map(|k| k.rect.l)
            .fold(f32::MAX, f32::min);
        assert!(btn.rect.r < letters_l);
        // Not on large screens: one piece is centred there.
        let mut big = PlanInput::new(2560.0, 1600.0, 2.0);
        big.choice = Some(Choice::Left);
        assert!(!one_hand_available(&big));
        assert!(
            !plan(&big)
                .keys
                .iter()
                .any(|k| *k.kind() == KeyKind::OneHand)
        );
    }
}
