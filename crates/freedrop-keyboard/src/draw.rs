//! What the key area looks like, as a draw list for the shell (docs/IME-BRIDGE.md, 4.5).
//!
//! Look (docs/IME-DESIGN.md, 12.6): a plain grey board, solid rounded keys without outlines (a faint
//! bottom shadow in light mode only); letter keys light, function keys a step darker; one accent
//! colour, used only for an active state (Shift locked, Enter showing an action, voice listening).
//! Function keys are drawn shapes rather than words. The split keyboard's ghost keys are the same
//! keys at 0.9 size, faint and without shadow. The function strip under the keys has no key faces.
//! The candidate bar is drawn by the shell with the same palette, set apart from the keys only by
//! its own background colour.

use crate::frame::Op;
use crate::layout::{self, Form, Key, KeyKind, Page, Plan, Rect};
use crate::strings::Lang;
use crate::variants;

/// The keyboard theme: colours in the order of the frame's palette (docs/IME-BRIDGE.md, 4.5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// The board behind the keys.
    pub bg: u32,
    /// Letter, digit, symbol and space keys.
    pub key: u32,
    /// Function keys (Shift, Delete, 123, language, Enter without an action).
    pub func: u32,
    /// A pressed letter key (a pressed function key turns `key`).
    pub pressed: u32,
    pub ink: u32,
    pub faint: u32,
    /// The thin shadow under each key (transparent: none).
    pub shadow: u32,
    /// The one accent colour, for an active state only.
    pub acc: u32,
    pub acc_fg: u32,
    /// The candidate bar's background.
    pub bar: u32,
}

impl Palette {
    pub fn new(night: bool) -> Palette {
        if night {
            Palette {
                bg: 0xFF1A1A1C,
                key: 0xFF505054,
                func: 0xFF313134,
                pressed: 0xFF6C6C71,
                ink: 0xFFF4F4F6,
                faint: 0x8CF4F4F6,
                shadow: 0,
                acc: 0xFF3B7FF2,
                acc_fg: 0xFFFFFFFF,
                bar: 0xFF222224,
            }
        } else {
            Palette {
                bg: 0xFFD4D6DC,
                key: 0xFFFFFFFF,
                func: 0xFFADB2BC,
                pressed: 0xFFBEC2CA,
                ink: 0xFF0E0E10,
                faint: 0x8C0E0E10,
                shadow: 0x4D6A6E78,
                acc: 0xFF2F6FEB,
                acc_fg: 0xFFFFFFFF,
                bar: 0xFFDCDEE3,
            }
        }
    }

    pub fn to_vec(self) -> Vec<u32> {
        vec![
            self.bg,
            self.key,
            self.func,
            self.pressed,
            self.ink,
            self.faint,
            self.shadow,
            self.acc,
            self.acc_fg,
            self.bar,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shift {
    #[default]
    Off,
    Once,
    Lock,
}

/// Everything that decides how the key area looks right now.
pub struct Scene<'a> {
    pub plan: &'a Plan,
    pub pal: Palette,
    /// px per dp, and px per sp (density × font scale).
    pub dp: f32,
    pub sp: f32,
    pub lang: Lang,
    pub chinese: bool,
    pub shift: Shift,
    pub enter_label: Option<&'static str>,
    pub pressed: Option<usize>,
    /// (key, text shown, shown in the accent colour)
    pub preview: Option<(usize, String, bool)>,
    pub cursor_mode: bool,
    /// A panel (candidates, emoji) covers the keys.
    pub expanded: bool,
    /// Voice input is listening (its button in the accent colour).
    pub voice: bool,
    /// Per letter key: the span of x (along its centre line) that resolves to it.
    pub zones: Vec<(usize, f32, f32)>,
    /// The clipboard panel, drawn instead of the keys.
    pub clip: Option<ClipScene>,
    /// The row of variants a long press shows.
    pub popup: Option<Popup>,
}

/// A long press's row of variants (docs/IME-IOS-PARITY.md, section 1).
#[derive(Debug, Clone, PartialEq)]
pub struct Popup {
    /// The key held.
    pub key: usize,
    pub items: Vec<String>,
    /// The item the finger is on.
    pub sel: usize,
    /// The whole row; item `i` is the `i`-th cell from the left, each `cell` wide.
    pub rect: Rect,
    pub cell: f32,
}

impl Popup {
    /// The row over `key`: the first cell above the key, the others to its right (to its left
    /// when the right edge is near, the first one still nearest the finger).
    pub fn new(key: usize, k: &Rect, items: Vec<String>, width: f32, dp: f32) -> Popup {
        let cell = k.w().max(32.0 * dp);
        let n = items.len() as f32;
        let h = k.h() * 1.15;
        // Above the key, but never above the keyboard's window (it would be cut off).
        let b = (k.t - 4.0 * dp).max(h + 2.0 * dp);
        let mut l = k.cx() - cell / 2.0;
        let rtl = l + n * cell > width - 2.0 * dp;
        if rtl {
            l = k.cx() + cell / 2.0 - n * cell;
        }
        let l = l.clamp(2.0 * dp, (width - n * cell - 2.0 * dp).max(2.0 * dp));
        let items = if rtl {
            items.into_iter().rev().collect()
        } else {
            items
        };
        let sel = if rtl { items.len() - 1 } else { 0 };
        Popup {
            key,
            items,
            sel,
            rect: Rect::new(l, b - h, l + n * cell, b),
            cell,
        }
    }

    /// Follows the finger at `x`.
    pub fn select(&mut self, x: f32) {
        let i = ((x - self.rect.l) / self.cell).floor();
        self.sel = (i.max(0.0) as usize).min(self.items.len() - 1);
    }
}

pub struct ClipRow {
    pub rect: Rect,
    pub title: String,
    pub detail: String,
    /// A footer button (centred label) rather than an item.
    pub button: bool,
    pub pressed: bool,
    /// Drawn in the accent colour (the menu's current choice).
    pub accent: bool,
}

pub struct ClipScene {
    pub area: Rect,
    pub rows: Vec<ClipRow>,
    /// Shown when there is nothing to list.
    pub empty: Option<String>,
}

struct Pen {
    ops: Vec<Op>,
}

fn r4(r: &Rect) -> [f32; 4] {
    [r.l, r.t, r.r, r.b]
}

impl Pen {
    fn fill(&mut self, r: Rect, radius: f32, color: u32) {
        self.ops.push(Op::FillRect {
            r: r4(&r),
            radius,
            color,
        });
    }
    /// A solid key face with its thin shadow `drop` px below it (none if transparent).
    fn key(&mut self, r: Rect, radius: f32, drop: f32, face: u32, shadow: u32) {
        if shadow >> 24 != 0 && drop > 0.0 {
            self.fill(Rect::new(r.l, r.t + drop, r.r, r.b + drop), radius, shadow);
        }
        self.fill(r, radius, face);
    }
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        cx: f32,
        cy: f32,
        size: f32,
        max_width: f32,
        color: u32,
        bold: bool,
        text: &str,
    ) {
        self.ops.push(Op::Text {
            cx,
            cy,
            size,
            max_width,
            color,
            bold,
            left: false,
            text: text.to_string(),
        });
    }

    /// Text starting at `x`, vertically centred on `cy`.
    #[allow(clippy::too_many_arguments)]
    fn text_left(&mut self, x: f32, cy: f32, size: f32, max_width: f32, color: u32, text: &str) {
        self.ops.push(Op::Text {
            cx: x,
            cy,
            size,
            max_width,
            color,
            bold: false,
            left: true,
            text: text.to_string(),
        });
    }
    fn path(&mut self, color: u32, width: f32, pts: &[(f32, f32)], close: bool) {
        let mut cmds: Vec<(u8, f32, f32)> = pts
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| (if i == 0 { 0 } else { 1 }, x, y))
            .collect();
        if close {
            cmds.push((2, 0.0, 0.0));
        }
        self.ops.push(Op::Path {
            color,
            width,
            round: true,
            cmds,
        });
    }
    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: u32) {
        self.ops.push(Op::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
        });
    }
    fn circle(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
        self.ops.push(Op::Circle {
            cx,
            cy,
            r,
            width,
            color,
        });
    }
}

/// The character flicking `k` down types, where that gesture exists (centred and split forms).
fn flick_hint(s: &Scene, k: &Key) -> Option<&'static str> {
    if !matches!(s.plan.form, Form::Centered | Form::Split) {
        return None;
    }
    variants::flick(k, s.chinese)
}

fn is_func(k: &Key) -> bool {
    !matches!(k.kind(), KeyKind::Letter | KeyKind::Char | KeyKind::Space)
}

/// Opacity of ghost keys.
pub const GHOST_ALPHA: f32 = 0.42;

/// Multiplies the opacity of every colour in `ops` by `a`.
fn fade(ops: &mut [Op], a: f32) {
    let f = |c: &mut u32| {
        let alpha = ((*c >> 24) as f32 * a).round() as u32;
        *c = (*c & 0x00FF_FFFF) | (alpha.min(255) << 24);
    };
    for op in ops {
        match op {
            Op::FillRect { color, .. }
            | Op::StrokeRect { color, .. }
            | Op::Text { color, .. }
            | Op::Path { color, .. }
            | Op::Circle { color, .. }
            | Op::Line { color, .. } => f(color),
            Op::ClipPush { .. } | Op::ClipPop => {}
        }
    }
}

pub fn draw(s: &Scene) -> Vec<Op> {
    let mut p = Pen { ops: Vec::new() };
    let d = s.dp;
    let plan = s.plan;
    if let Some(c) = &s.clip {
        draw_clip(&mut p, s, c);
    }
    // The function strip shows under every panel.
    for (i, k) in plan.keys.iter().enumerate() {
        if k.in_strip() {
            draw_strip_key(&mut p, s, i, k);
        }
    }
    if s.clip.is_none() && !s.expanded {
        for (i, k) in plan.keys.iter().enumerate() {
            if k.in_strip() {
                continue;
            }
            if *k.kind() == KeyKind::OneHand {
                if !s.cursor_mode {
                    draw_one_hand(&mut p, s, i, k);
                }
                continue;
            }
            let from = p.ops.len();
            draw_key(&mut p, s, i, k);
            if k.ghost.is_some() {
                fade(&mut p.ops[from..], GHOST_ALPHA);
            }
        }
        let mut zone_color = s.pal.acc;
        zone_color = (zone_color & 0x00FF_FFFF) | 0x6E00_0000;
        for &(i, lo, hi) in &s.zones {
            let k = &plan.keys[i];
            p.fill(
                Rect::new(lo, k.rect.b + 1.5 * d, hi, k.rect.b + 3.5 * d),
                0.0,
                zone_color,
            );
        }
    }
    if plan.form == Form::Floating {
        let y = plan.height - 5.0 * d;
        let cx = plan.width / 2.0;
        p.fill(
            Rect::new(cx - 18.0 * d, y - 2.0 * d, cx + 18.0 * d, y + 2.0 * d),
            2.0 * d,
            s.pal.faint,
        );
    }
    if let Some(pop) = &s.popup {
        draw_popup(&mut p, s, pop);
    } else if let Some((i, text, accent)) = &s.preview {
        draw_preview(&mut p, s, &plan.keys[*i], text, *accent);
    }
    p.ops
}

fn draw_key(p: &mut Pen, s: &Scene, i: usize, k: &Key) {
    let d = s.dp;
    let pal = &s.pal;
    let b = k.rect;
    let enter_action = *k.kind() == KeyKind::Enter && s.enter_label.is_some();
    let pressed = s.pressed == Some(i);
    // Ghost keys are 0.9 of a key: text and corners follow.
    let (z, drop) = if k.ghost.is_some() {
        (layout::GHOST_SCALE, 0.0)
    } else {
        (1.0, d)
    };
    let sp = s.sp * z;
    let fill = if pressed && is_func(k) {
        pal.key
    } else if pressed {
        pal.pressed
    } else if enter_action {
        pal.acc
    } else if *k.kind() == KeyKind::Shift && s.shift != Shift::Off {
        pal.key
    } else if is_func(k) {
        pal.func
    } else {
        pal.key
    };
    p.key(b, 6.0 * d * z, drop, fill, pal.shadow);
    if s.cursor_mode {
        return;
    }
    let ink = if enter_action { pal.acc_fg } else { pal.ink };
    let max_w = b.w() - 6.0 * d;
    // Where flicking down types the character above (large screens), that character sits small
    // and faint over the key's own (docs/IME-IOS-PARITY.md, C2).
    let hint = flick_hint(s, k);
    let (cy, small) = match hint {
        Some(h) => {
            p.text(
                b.cx(),
                b.t + 0.27 * b.h(),
                12.0 * sp,
                max_w,
                pal.faint,
                false,
                h,
            );
            (b.t + 0.62 * b.h(), 0.88)
        }
        None => (b.cy(), 1.0),
    };
    match k.kind() {
        KeyKind::Letter => {
            let t = if s.shift != Shift::Off {
                k.text().to_uppercase()
            } else {
                k.text().to_string()
            };
            p.text(b.cx(), cy, 23.0 * sp * small, max_w, ink, false, &t);
        }
        KeyKind::Char => p.text(b.cx(), cy, 20.0 * sp * small, max_w, ink, false, k.text()),
        KeyKind::Space => p.text(
            b.cx(),
            b.cy(),
            14.0 * sp,
            max_w,
            pal.faint,
            false,
            s.lang.space(s.chinese),
        ),
        KeyKind::Page(page) => {
            let label = match page {
                Page::Symbols => "123",
                Page::More => "#+=",
                Page::Letters => {
                    if s.chinese {
                        "拼"
                    } else {
                        "ABC"
                    }
                }
            };
            p.text(b.cx(), b.cy(), 15.0 * sp, max_w, ink, false, label);
        }
        KeyKind::Shift => draw_shift(p, s, &b),
        KeyKind::Delete => draw_delete(p, s, &b, ink),
        KeyKind::Enter => match s.enter_label {
            Some(l) => p.text(b.cx(), b.cy(), 15.0 * sp, max_w, ink, false, l),
            None => draw_return(p, s, &b, ink),
        },
        KeyKind::Emoji => draw_emoji(p, s, &b, ink),
        KeyKind::Globe => draw_globe(p, s, &b, ink),
        KeyKind::ImeSwitch => draw_ime_switch(p, s, &b, ink),
        KeyKind::Voice => draw_voice(p, s, &b, ink),
        KeyKind::Hide => draw_hide(p, s, &b, ink),
        KeyKind::OneHand => {}
    }
}

/// The one-handed keyboard's button back to full width: a chevron pointing away from the keys.
fn draw_one_hand(p: &mut Pen, s: &Scene, i: usize, k: &Key) {
    let d = s.dp;
    let b = k.rect;
    if s.pressed == Some(i) {
        p.fill(b.inset(4.0 * d, 0.0), 8.0 * d, s.pal.func);
    }
    let (cx, cy, w, h) = (b.cx(), b.cy(), 5.0 * d, 9.0 * d);
    let dir = if k.text() == "left" { 1.0 } else { -1.0 };
    p.path(
        s.pal.ink,
        glyph_width(s),
        &[
            (cx - dir * w / 2.0, cy - h),
            (cx + dir * w / 2.0, cy),
            (cx - dir * w / 2.0, cy + h),
        ],
        false,
    );
}

/// A button of the function strip: no face, a pill while pressed.
fn draw_strip_key(p: &mut Pen, s: &Scene, i: usize, k: &Key) {
    let d = s.dp;
    let b = k.rect;
    if s.pressed == Some(i) {
        p.fill(b.inset(4.0 * d, 4.0 * d), 8.0 * d, s.pal.func);
    }
    let ink = if *k.kind() == KeyKind::Voice && s.voice {
        s.pal.acc
    } else {
        s.pal.ink
    };
    // Icons sized as on a 44 dp key.
    let icon = Rect::new(
        b.cx() - 22.0 * d,
        b.cy() - 18.0 * d,
        b.cx() + 22.0 * d,
        b.cy() + 18.0 * d,
    );
    match k.kind() {
        KeyKind::Globe => draw_globe(p, s, &icon, ink),
        KeyKind::ImeSwitch => draw_ime_switch(p, s, &icon, ink),
        KeyKind::Voice => draw_voice(p, s, &icon, ink),
        KeyKind::Hide => draw_hide(p, s, &icon, ink),
        _ => {}
    }
}

/// A round face: outline, two eyes, a smile.
fn draw_emoji(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    let r = b.w().min(b.h()) * 0.24;
    let (cx, cy) = (b.cx(), b.cy());
    let gw = glyph_width(s);
    p.circle(cx, cy, r, gw, ink);
    p.circle(cx - r * 0.36, cy - r * 0.25, r * 0.11, 0.0, ink);
    p.circle(cx + r * 0.36, cy - r * 0.25, r * 0.11, 0.0, ink);
    let pts: Vec<(f32, f32)> = (0..=8)
        .map(|i| {
            let a = std::f32::consts::PI * (0.2 + 0.6 * i as f32 / 8.0);
            (cx + r * 0.55 * a.cos(), cy + r * 0.12 + r * 0.42 * a.sin())
        })
        .collect();
    p.path(ink, gw, &pts, false);
}

/// A small keyboard: the input method picker.
fn draw_ime_switch(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    let z = b.w().min(b.h()) * 0.3;
    let (cx, cy) = (b.cx(), b.cy());
    let gw = glyph_width(s);
    let (w, h) = (z * 2.2, z * 1.45);
    let (l, t) = (cx - w / 2.0, cy - h / 2.0);
    p.path(
        ink,
        gw,
        &[(l, t), (l + w, t), (l + w, t + h), (l, t + h)],
        true,
    );
    for row in 0..2 {
        for col in 0..4 {
            let x = l + w * (0.2 + 0.2 * col as f32);
            let y = t + h * (0.3 + 0.22 * row as f32);
            p.circle(x, y, gw * 0.55, 0.0, ink);
        }
    }
    p.line(
        cx - w * 0.25,
        t + h * 0.76,
        cx + w * 0.25,
        t + h * 0.76,
        gw,
        ink,
    );
}

/// A chevron pointing down: hide the keyboard.
fn draw_hide(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    let z = b.w().min(b.h()) * 0.3;
    let (cx, cy) = (b.cx(), b.cy());
    p.path(
        ink,
        glyph_width(s),
        &[
            (cx - z * 0.8, cy - z * 0.35),
            (cx, cy + z * 0.4),
            (cx + z * 0.8, cy - z * 0.35),
        ],
        false,
    );
}

/// A microphone: a capsule, the cradle under it and its stem.
fn draw_voice(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    let z = b.w().min(b.h()) * 0.3;
    let (cx, cy) = (b.cx(), b.cy() - z * 0.25);
    let gw = glyph_width(s);
    let (hw, hh) = (z * 0.38, z * 0.62);
    // The capsule: two half circles joined by straight sides.
    let mut pts = Vec::new();
    for i in 0..=8 {
        let a = std::f32::consts::PI * (1.0 + i as f32 / 8.0);
        pts.push((cx + hw * a.cos(), cy - hh + hw + hw * a.sin()));
    }
    for i in 0..=8 {
        let a = std::f32::consts::PI * (i as f32 / 8.0);
        pts.push((cx + hw * a.cos(), cy + hh - hw + hw * a.sin()));
    }
    p.path(ink, gw, &pts, true);
    let cr = z * 0.7;
    let cradle: Vec<(f32, f32)> = (0..=10)
        .map(|i| {
            let a = std::f32::consts::PI * (i as f32 / 10.0);
            (cx + cr * a.cos(), cy + z * 0.05 + cr * a.sin())
        })
        .collect();
    p.path(ink, gw, &cradle, false);
    p.line(cx, cy + z * 0.75, cx, cy + z * 1.0, gw, ink);
}

fn glyph_width(s: &Scene) -> f32 {
    1.6 * s.dp
}

fn draw_shift(p: &mut Pen, s: &Scene, b: &Rect) {
    let z = b.w().min(b.h()) * 0.32;
    let (cx, cy) = (b.cx(), b.cy() + z * 0.1);
    let pts = [
        (cx, cy - z),
        (cx + z, cy),
        (cx + z * 0.45, cy),
        (cx + z * 0.45, cy + z * 0.7),
        (cx - z * 0.45, cy + z * 0.7),
        (cx - z * 0.45, cy),
        (cx - z, cy),
    ];
    // Off: an outline. Once: filled. Locked: filled in the accent colour, underlined.
    match s.shift {
        Shift::Off => p.path(s.pal.ink, glyph_width(s), &pts, true),
        Shift::Once => p.path(s.pal.ink, 0.0, &pts, true),
        Shift::Lock => p.path(s.pal.acc, 0.0, &pts, true),
    }
    if s.shift == Shift::Lock {
        p.line(
            cx - z * 0.6,
            cy + z * 1.05,
            cx + z * 0.6,
            cy + z * 1.05,
            glyph_width(s),
            s.pal.acc,
        );
    }
}

fn draw_delete(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    let h = (b.h() * 0.34).min(b.w() * 0.3);
    let w = h * 1.5;
    let l = b.cx() - w / 2.0;
    let cy = b.cy();
    let gw = glyph_width(s);
    p.path(
        ink,
        gw,
        &[
            (l, cy),
            (l + h * 0.55, cy - h / 2.0),
            (l + w, cy - h / 2.0),
            (l + w, cy + h / 2.0),
            (l + h * 0.55, cy + h / 2.0),
        ],
        true,
    );
    let xc = l + w * 0.62;
    let r = h * 0.18;
    p.line(xc - r, cy - r, xc + r, cy + r, gw, ink);
    p.line(xc - r, cy + r, xc + r, cy - r, gw, ink);
}

fn draw_return(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    let z = b.h().min(b.w()) * 0.22;
    let (cx, cy) = (b.cx(), b.cy());
    let gw = glyph_width(s);
    p.path(
        ink,
        gw,
        &[
            (cx + z * 1.2, cy - z),
            (cx + z * 1.2, cy + z * 0.3),
            (cx - z * 1.2, cy + z * 0.3),
        ],
        false,
    );
    p.path(
        ink,
        gw,
        &[
            (cx - z * 0.6, cy - z * 0.3),
            (cx - z * 1.2, cy + z * 0.3),
            (cx - z * 0.6, cy + z * 0.9),
        ],
        false,
    );
}

fn draw_globe(p: &mut Pen, s: &Scene, b: &Rect, ink: u32) {
    // A circle holding the language typed now (中 or A), the other one beside it, faint.
    let r = b.w().min(b.h()) * 0.26;
    let x = b.cx() - r * 0.55;
    p.circle(x, b.cy(), r * 0.95, glyph_width(s), ink);
    let (now, other) = if s.chinese {
        ("中", "A")
    } else {
        ("A", "中")
    };
    p.text(x, b.cy(), r * 1.15, r * 2.0, ink, true, now);
    p.text(
        b.cx() + r * 0.95,
        b.cy(),
        r * 0.9,
        r * 1.6,
        s.pal.faint,
        false,
        other,
    );
}

fn draw_clip(p: &mut Pen, s: &Scene, c: &ClipScene) {
    let d = s.dp;
    let pal = &s.pal;
    for r in &c.rows {
        let fill = if r.pressed {
            pal.pressed
        } else if r.accent {
            pal.acc
        } else if r.button {
            pal.func
        } else {
            pal.key
        };
        p.key(r.rect, 8.0 * d, d, fill, pal.shadow);
        if r.button {
            p.text(
                r.rect.cx(),
                r.rect.cy(),
                15.0 * s.sp,
                r.rect.w() - 8.0 * d,
                if r.accent && !r.pressed {
                    pal.acc_fg
                } else {
                    pal.ink
                },
                false,
                &r.title,
            );
        } else {
            let x = r.rect.l + 12.0 * d;
            let w = r.rect.w() - 24.0 * d;
            p.text_left(x, r.rect.cy() - 8.0 * d, 15.0 * s.sp, w, pal.ink, &r.title);
            p.text_left(
                x,
                r.rect.cy() + 12.0 * d,
                11.0 * s.sp,
                w,
                pal.faint,
                &r.detail,
            );
        }
    }
    if let Some(e) = &c.empty {
        let foot = c.rows.iter().map(|r| r.rect.t).fold(c.area.b, f32::min);
        p.text(
            c.area.cx(),
            (c.area.t + foot) / 2.0,
            14.0 * s.sp,
            c.area.w(),
            pal.faint,
            false,
            e,
        );
    }
}

fn draw_preview(p: &mut Pen, s: &Scene, k: &Key, text: &str, accent: bool) {
    let d = s.dp;
    let b = k.rect;
    let w = (b.w() * 1.5).max(44.0 * d);
    let h = b.h() * 1.25;
    let bottom = b.t - 4.0 * d;
    let l = (b.cx() - w / 2.0).clamp(2.0 * d, (s.plan.width - w - 2.0 * d).max(2.0 * d));
    let r = Rect::new(l, bottom - h, l + w, bottom);
    p.key(r, 8.0 * d, d, s.pal.key, s.pal.shadow);
    p.text(
        r.cx(),
        r.cy(),
        30.0 * s.sp,
        w - 8.0 * d,
        if accent { s.pal.acc } else { s.pal.ink },
        false,
        text,
    );
}

fn draw_popup(p: &mut Pen, s: &Scene, pop: &Popup) {
    let d = s.dp;
    p.key(pop.rect, 8.0 * d, d, s.pal.key, s.pal.shadow);
    for (i, t) in pop.items.iter().enumerate() {
        let l = pop.rect.l + i as f32 * pop.cell;
        let cell = Rect::new(l, pop.rect.t, l + pop.cell, pop.rect.b);
        let ink = if i == pop.sel {
            p.fill(cell.inset(3.0 * d, 3.0 * d), 6.0 * d, s.pal.acc);
            s.pal.acc_fg
        } else {
            s.pal.ink
        };
        let t = if s.shift != Shift::Off {
            t.to_uppercase()
        } else {
            t.clone()
        };
        p.text(
            cell.cx(),
            cell.cy(),
            24.0 * s.sp,
            pop.cell - 4.0 * d,
            ink,
            false,
            &t,
        );
    }
}
