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
    Globe,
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
    pub rect: Rect,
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
    /// Split on large near-square screens and along a vertical hinge.
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    pub width: f32,
    pub height: f32,
    pub density: f32,
    pub hinge: Option<Hinge>,
    pub page: Page,
    pub chinese: bool,
    /// The user asked for the floating keyboard in this posture.
    pub floating: bool,
    pub split: SplitMode,
    /// Bottom inset the keyboard must leave free (gesture bar), px.
    pub inset_bottom: f32,
    /// Left / right insets (cutouts in landscape), px.
    pub inset_left: f32,
    pub inset_right: f32,
    /// Room kept between the keys and the left / right display edges (curved or rounded screens),
    /// px. Counted from the edge, so a larger inset already covers it.
    pub margin_side: f32,
    /// Extra room under the bottom row, above `inset_bottom`, px.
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
            floating: false,
            split: SplitMode::Auto,
            inset_bottom: 0.0,
            inset_left: 0.0,
            inset_right: 0.0,
            margin_side: 0.0,
            margin_bottom: 0.0,
        }
    }

    /// "large" on screens at least 600 dp in both directions (tablets, unfolded), else "phone".
    pub fn posture(&self) -> &'static str {
        if self.width.min(self.height) / self.density >= 600.0 {
            "large"
        } else {
            "phone"
        }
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
    pub keys: Vec<Key>,
    /// Horizontal ranges of the candidate bar that are usable (it never crosses a separating hinge).
    pub bar_spans: Vec<(f32, f32)>,
    pub key_height: f32,
    /// Horizontal and vertical gaps between keys, px.
    pub gap_x: f32,
    pub gap_y: f32,
}

const LARGE_DP: f32 = 600.0;
const FLOATING_WIDTH_DP: f32 = 360.0;
const CENTERED_MAX_DP: f32 = 640.0;
const SPLIT_KEY_DP: f32 = 48.0;
/// Height of the drag handle under the floating keyboard, dp.
pub const HANDLE_DP: f32 = 14.0;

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
    let mut low = vec![KeySpec::new(KeyKind::Shift, "", 1.4)];
    low.extend("zxcvbnm".chars().map(KeySpec::letter));
    low.push(KeySpec::new(KeyKind::Delete, "", 1.4));
    let bottom = vec![
        KeySpec::new(KeyKind::Page(Page::Symbols), "", 1.4),
        KeySpec::new(KeyKind::Globe, "", 1.2),
        KeySpec::char(if chinese { "，" } else { "," }, 1.0),
        KeySpec::new(KeyKind::Space, " ", 4.2),
        KeySpec::new(KeyKind::Enter, "", 2.2),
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
    let mut low = vec![KeySpec::new(KeyKind::Page(other), "", 1.4)];
    low.extend(chars(r3, 1.2));
    low.push(KeySpec::new(KeyKind::Delete, "", 1.4));
    let bottom = vec![
        KeySpec::new(KeyKind::Page(Page::Letters), "", 1.4),
        KeySpec::new(KeyKind::Globe, "", 1.2),
        KeySpec::char(if chinese { "。" } else { "." }, 1.0),
        KeySpec::new(KeyKind::Space, " ", 4.2),
        KeySpec::new(KeyKind::Enter, "", 2.2),
    ];
    vec![chars(r1, 1.0), chars(r2, 1.0), low, bottom]
}

pub fn rows(input: &PlanInput) -> Vec<Vec<KeySpec>> {
    match input.page {
        Page::Letters => letter_rows(input.chinese),
        p => symbol_rows(p, input.chinese),
    }
}

pub fn choose_form(input: &PlanInput) -> Form {
    if input.floating {
        return Form::Floating;
    }
    let w_dp = input.width / input.density;
    let h_dp = input.height / input.density;
    if w_dp < LARGE_DP {
        return Form::Standard;
    }
    let vertical_hinge = input.hinge.is_some_and(|h| h.vertical);
    match input.split {
        SplitMode::On => Form::Split,
        SplitMode::Off => {
            if w_dp > CENTERED_MAX_DP + 40.0 {
                Form::Centered
            } else {
                Form::Standard
            }
        }
        SplitMode::Auto if vertical_hinge => Form::Split,
        SplitMode::Auto if w_dp / h_dp < 1.4 => Form::Split,
        SplitMode::Auto => Form::Centered,
    }
}

pub fn plan(input: &PlanInput) -> Plan {
    let d = input.density;
    let form = choose_form(input);
    let landscape = input.width > input.height;
    let mut key_h = if landscape && input.height / d < 500.0 {
        40.0
    } else {
        52.0
    } * d;
    let gap = 6.0 * d;
    let row_gap = 10.0 * d;
    let bar_h = (if landscape { 38.0 } else { 44.0 } * d).round();
    let pad = 3.0 * d;
    let rows = rows(input);
    let n_rows = rows.len() as f32;

    // A horizontal fold in tabletop posture: the keyboard stays below it.
    let mut max_height = f32::MAX;
    if let Some(h) = input.hinge
        && !h.vertical
        && (h.half_opened || h.separating)
    {
        max_height = input.height - h.rect.b - input.inset_bottom - input.margin_bottom;
    }
    let total =
        |kh: f32| bar_h + n_rows * kh + (n_rows - 1.0) * row_gap + 2.0 * pad + row_gap / 2.0;
    if total(key_h) > max_height {
        key_h = (30.0 * d).max(
            (max_height - bar_h - 2.0 * pad - row_gap / 2.0 - (n_rows - 1.0) * row_gap) / n_rows,
        );
    }
    let keys_height = n_rows * key_h + (n_rows - 1.0) * row_gap + 2.0 * pad + row_gap / 2.0;
    // The floating keyboard keeps no margins: it is away from the edges already.
    let floating = form == Form::Floating;
    let margin_bottom = if floating {
        0.0
    } else {
        input.margin_bottom.round()
    };
    let height = bar_h + keys_height.round() + input.inset_bottom + margin_bottom;
    let usable_l = input.inset_left.max(input.margin_side);
    let usable_r = input.width - input.inset_right.max(input.margin_side);
    let row_top = |i: usize| bar_h + pad + i as f32 * (key_h + row_gap) + row_gap / 2.0;

    match form {
        Form::Standard | Form::Centered | Form::Floating => {
            let width = match form {
                Form::Standard => input.width,
                Form::Centered => input.width.min(CENTERED_MAX_DP * d).round(),
                _ => input.width.min(FLOATING_WIDTH_DP * d).round(),
            };
            let offset_x = match form {
                Form::Standard => 0.0,
                _ => ((input.width - width) / 2.0).floor(),
            };
            // Keys avoid side insets only when the keyboard spans the whole width.
            let (l, r) = if form == Form::Standard {
                (usable_l, usable_r)
            } else {
                (0.0, width)
            };
            let mut keys = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                keys.extend(layout_row(
                    row,
                    l + pad,
                    r - pad,
                    row_top(i),
                    key_h,
                    gap,
                    indent_for(i, row),
                    false,
                    None,
                ));
            }
            let height = if form == Form::Floating {
                height - input.inset_bottom - margin_bottom + (HANDLE_DP * d).round()
            } else {
                height
            };
            Plan {
                form,
                width,
                height,
                bar_height: bar_h,
                offset_x,
                keys,
                bar_spans: vec![(l, r)],
                key_height: key_h,
                gap_x: gap,
                gap_y: row_gap,
            }
        }
        Form::Split => {
            // Two halves against the edges; the gap in the middle follows a vertical hinge.
            let width = input.width;
            let (mut gap_l, mut gap_r) = match input.hinge {
                Some(h) if h.vertical => (h.rect.l - 12.0 * d, h.rect.r + 12.0 * d),
                _ => (width / 2.0, width / 2.0),
            };
            // Each half holds about 5.5 keys at a thumb-friendly width.
            let key_w = SPLIT_KEY_DP * d;
            let half_width = 5.6 * (key_w + gap) + pad;
            gap_l = gap_l
                .min(usable_l + half_width)
                .max(usable_l + half_width * 0.8);
            gap_r = gap_r
                .max(usable_r - half_width)
                .min(usable_r - half_width * 0.8);
            let mut keys = Vec::new();
            for (i, (left, right)) in split_rows(&rows).iter().enumerate() {
                let top = row_top(i);
                keys.extend(layout_row(
                    left,
                    usable_l + pad,
                    gap_l,
                    top,
                    key_h,
                    gap,
                    0.0,
                    false,
                    Some(key_w),
                ));
                keys.extend(layout_row(
                    right,
                    gap_r,
                    usable_r - pad,
                    top,
                    key_h,
                    gap,
                    0.0,
                    true,
                    Some(key_w),
                ));
            }
            let bar_spans = match input.hinge {
                Some(h) if h.vertical && h.separating => {
                    vec![(usable_l, h.rect.l), (h.rect.r, usable_r)]
                }
                _ => vec![(usable_l, usable_r)],
            };
            Plan {
                form,
                width,
                height,
                bar_height: bar_h,
                offset_x: 0.0,
                keys,
                bar_spans,
                key_height: key_h,
                gap_x: gap,
                gap_y: row_gap,
            }
        }
    }
}

/// The middle row of letters is indented by half a key, as on a typewriter.
fn indent_for(row: usize, specs: &[KeySpec]) -> f32 {
    if row == 1 && specs.len() == 9 && specs.iter().all(|k| k.kind == KeyKind::Letter) {
        0.5
    } else {
        0.0
    }
}

/// Splits each row between the two halves, without repeating keys; the space bar appears on both.
pub fn split_rows(rows: &[Vec<KeySpec>]) -> Vec<(Vec<KeySpec>, Vec<KeySpec>)> {
    rows.iter()
        .map(|row| {
            if let Some(space) = row.iter().position(|k| k.kind == KeyKind::Space) {
                let mut left = row[..space].to_vec();
                left.push(row[space].weighted(2.4));
                let mut right = vec![row[space].weighted(2.4)];
                right.extend_from_slice(&row[space + 1..]);
                (left, right)
            } else {
                let total: f32 = row.iter().map(|k| k.weight).sum();
                let mut acc = 0.0;
                let mut cut = 0;
                for (i, k) in row.iter().enumerate() {
                    if acc + k.weight / 2.0 > total / 2.0 {
                        break;
                    }
                    acc += k.weight;
                    cut = i + 1;
                }
                (row[..cut].to_vec(), row[cut..].to_vec())
            }
        })
        .collect()
}

/// Lays out one row between `left` and `right`. Without `unit` the keys share the width by weight;
/// with it, each letter is `unit` wide and the row is packed against one side.
#[allow(clippy::too_many_arguments)]
pub fn layout_row(
    row: &[KeySpec],
    left: f32,
    right: f32,
    top: f32,
    key_h: f32,
    gap: f32,
    indent: f32,
    align_end: bool,
    unit: Option<f32>,
) -> Vec<Key> {
    if row.is_empty() {
        return Vec::new();
    }
    let weights: f32 = row.iter().map(|k| k.weight).sum::<f32>() + 2.0 * indent;
    let available = right - left;
    let u = match unit {
        Some(unit) => (unit + gap).min(available / weights),
        None => available / weights,
    };
    let used = u * (weights - 2.0 * indent);
    let mut x = match unit {
        None => left + indent * u,
        Some(_) if align_end => right - used,
        Some(_) => left,
    };
    row.iter()
        .map(|spec| {
            let w = spec.weight * u;
            let rect = Rect::new(x + gap / 2.0, top, x + w - gap / 2.0, top + key_h);
            x += w;
            Key {
                spec: spec.clone(),
                rect,
            }
        })
        .collect()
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

    fn letters(p: &Plan) -> usize {
        p.keys.iter().filter(|k| k.is_letter()).count()
    }

    fn key<'a>(p: &'a Plan, t: &str) -> &'a Key {
        p.keys.iter().find(|k| k.text() == t).unwrap()
    }

    #[test]
    fn phone_is_standard_and_full_width() {
        let p = plan(&phone(false));
        assert_eq!(p.form, Form::Standard);
        assert_eq!(p.width, 1080.0);
        assert_eq!(letters(&p), 26);
        for k in &p.keys {
            assert!(
                k.rect.l >= 0.0
                    && k.rect.r <= p.width
                    && k.rect.t >= p.bar_height
                    && k.rect.b <= p.height
            );
        }
        for a in &p.keys {
            for b in &p.keys {
                if !std::ptr::eq(a, b) {
                    let overlap = a.rect.l < b.rect.r
                        && b.rect.l < a.rect.r
                        && a.rect.t < b.rect.b
                        && b.rect.t < a.rect.b;
                    assert!(!overlap, "{:?} overlaps {:?}", a.spec, b.spec);
                }
            }
        }
        // The middle row is indented: "a" starts right of "q".
        assert!(key(&p, "a").rect.l > key(&p, "q").rect.l + key(&p, "q").rect.w() / 3.0);
    }

    #[test]
    fn landscape_keys_are_shorter() {
        assert!(plan(&phone(true)).key_height < plan(&phone(false)).key_height);
    }

    #[test]
    fn unfolded_square_screen_splits() {
        // ~ 2200 x 2480 px at 3x: 733 x 826 dp, near square.
        let p = plan(&PlanInput::new(2200.0, 2480.0, D));
        assert_eq!(p.form, Form::Split);
        let (t, y) = (key(&p, "t"), key(&p, "y"));
        assert!(y.rect.l - t.rect.r > 200.0);
        assert!(t.rect.w() < 60.0 * D);
        assert_eq!(letters(&p), 26);
    }

    #[test]
    fn split_gap_follows_a_vertical_hinge() {
        let hinge = Hinge {
            rect: Rect::new(1180.0, 0.0, 1200.0, 2480.0),
            vertical: true,
            half_opened: false,
            separating: true,
        };
        let mut input = PlanInput::new(2200.0, 2480.0, D);
        input.hinge = Some(hinge);
        let p = plan(&input);
        assert_eq!(p.form, Form::Split);
        for k in &p.keys {
            assert!(
                k.rect.r <= hinge.rect.l || k.rect.l >= hinge.rect.r,
                "{:?} crosses the hinge",
                k.spec
            );
        }
        assert_eq!(p.bar_spans.len(), 2);
    }

    #[test]
    fn wide_tablet_is_centered() {
        let p = plan(&PlanInput::new(2560.0, 1600.0, 2.0));
        assert_eq!(p.form, Form::Centered);
        assert!(p.width <= 640.0 * 2.0 + 1.0);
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
        input.split = SplitMode::Off;
        assert!(plan(&input).height <= 2480.0 - 1320.0);
    }

    #[test]
    fn floating_is_phone_sized() {
        let mut input = PlanInput::new(2200.0, 2480.0, D);
        input.floating = true;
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
        let mut input = phone(false);
        input.page = Page::Symbols;
        let p = plan(&input);
        assert!(p.keys.iter().any(|k| k.text() == "1"));
        assert!(
            p.keys
                .iter()
                .any(|k| k.spec.kind == KeyKind::Page(Page::Letters))
        );
    }

    #[test]
    fn margins_keep_keys_off_the_edges() {
        let base = PlanInput::new(1080.0, 2400.0, 3.0);
        let mut wide = base.clone();
        wide.margin_side = 48.0;
        wide.margin_bottom = 36.0;
        let a = plan(&base);
        let b = plan(&wide);
        let left = |p: &Plan| p.keys.iter().map(|k| k.rect.l).fold(f32::MAX, f32::min);
        let right = |p: &Plan| p.keys.iter().map(|k| k.rect.r).fold(f32::MIN, f32::max);
        assert!(left(&b) >= 48.0 && left(&b) > left(&a));
        assert!(right(&b) <= 1080.0 - 48.0);
        assert_eq!(b.height, a.height + 36.0);
        // Same rows, so the bottom row now ends 36 px higher relative to the view's bottom.
        let bottom = |p: &Plan| p.keys.iter().map(|k| k.rect.b).fold(f32::MIN, f32::max);
        assert_eq!(bottom(&a), bottom(&b));
        // A cutout wider than the margin wins over it.
        let mut cut = wide.clone();
        cut.inset_left = 100.0;
        assert!(left(&plan(&cut)) >= 100.0);
    }
}
