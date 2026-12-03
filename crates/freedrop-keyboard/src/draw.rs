//! What the key area looks like, as a draw list for the shell (docs/IME-BRIDGE.md, 4.5).
//!
//! Look: the FreeDrop paper-and-teal palette, 1 dp strokes, no shadows or gradients; function keys
//! are drawn shapes rather than words. The candidate bar is drawn by the shell with the same palette.

use crate::frame::Op;
use crate::layout::{Form, Key, KeyKind, Page, Plan, Rect};
use crate::strings::Lang;

/// Colours in the order of the frame's palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: u32,
    pub key: u32,
    pub func: u32,
    pub pressed: u32,
    pub ink: u32,
    pub faint: u32,
    pub stroke: u32,
    pub acc: u32,
    pub acc_fg: u32,
}

impl Palette {
    pub fn new(night: bool) -> Palette {
        if night {
            Palette {
                bg: 0xFF141413,
                key: 0xFF22211F,
                func: 0xFF1B1A18,
                pressed: 0xFF2E2D2A,
                ink: 0xFFEEECE6,
                faint: 0x99EEECE6,
                stroke: 0x33EEECE6,
                acc: 0xFF2DD4BF,
                acc_fg: 0xFF0B1F1D,
            }
        } else {
            Palette {
                bg: 0xFFFBFAF7,
                key: 0xFFFFFFFF,
                func: 0xFFF3F1EB,
                pressed: 0xFFE6E3DA,
                ink: 0xFF1C1B18,
                faint: 0x991C1B18,
                stroke: 0x261C1B18,
                acc: 0xFF0F766E,
                acc_fg: 0xFFFFFFFF,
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
            self.stroke,
            self.acc,
            self.acc_fg,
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
    pub expanded: bool,
    /// Per letter key: the span of x (along its centre line) that resolves to it.
    pub zones: Vec<(usize, f32, f32)>,
    /// The clipboard panel, drawn instead of the keys.
    pub clip: Option<ClipScene>,
}

pub struct ClipRow {
    pub rect: Rect,
    pub title: String,
    pub detail: String,
    /// A footer button (centred label) rather than an item.
    pub button: bool,
    pub pressed: bool,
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
    fn stroke(&mut self, r: Rect, radius: f32, width: f32, color: u32) {
        self.ops.push(Op::StrokeRect {
            r: r4(&r),
            radius,
            width,
            color,
        });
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

fn is_func(k: &Key) -> bool {
    !matches!(k.kind(), KeyKind::Letter | KeyKind::Char | KeyKind::Space)
}

pub fn draw(s: &Scene) -> Vec<Op> {
    let mut p = Pen { ops: Vec::new() };
    let d = s.dp;
    let plan = s.plan;
    if matches!(plan.form, Form::Floating | Form::Centered) {
        p.stroke(
            Rect::new(
                0.5 * d,
                0.5 * d,
                plan.width - 0.5 * d,
                plan.height - 0.5 * d,
            ),
            10.0 * d,
            d,
            s.pal.stroke,
        );
    }
    if let Some(c) = &s.clip {
        draw_clip(&mut p, s, c);
    } else if !s.expanded {
        for (i, k) in plan.keys.iter().enumerate() {
            draw_key(&mut p, s, i, k);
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
    if let Some((i, text, accent)) = &s.preview {
        draw_preview(&mut p, s, &plan.keys[*i], text, *accent);
    }
    p.ops
}

fn draw_key(p: &mut Pen, s: &Scene, i: usize, k: &Key) {
    let d = s.dp;
    let pal = &s.pal;
    let b = k.rect;
    let enter_action = *k.kind() == KeyKind::Enter && s.enter_label.is_some();
    let fill = if s.pressed == Some(i) {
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
    p.fill(b, 5.0 * d, fill);
    p.stroke(
        b,
        5.0 * d,
        d,
        if enter_action { pal.acc } else { pal.stroke },
    );
    if s.cursor_mode {
        return;
    }
    let ink = if enter_action { pal.acc_fg } else { pal.ink };
    let max_w = b.w() - 6.0 * d;
    match k.kind() {
        KeyKind::Letter => {
            let t = if s.shift != Shift::Off {
                k.text().to_uppercase()
            } else {
                k.text().to_string()
            };
            p.text(b.cx(), b.cy(), 23.0 * s.sp, max_w, ink, false, &t);
        }
        KeyKind::Char => p.text(b.cx(), b.cy(), 20.0 * s.sp, max_w, ink, false, k.text()),
        KeyKind::Space => p.text(
            b.cx(),
            b.cy(),
            13.0 * s.sp,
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
            p.text(b.cx(), b.cy(), 15.0 * s.sp, max_w, ink, false, label);
        }
        KeyKind::Shift => draw_shift(p, s, &b),
        KeyKind::Delete => draw_delete(p, s, &b, ink),
        KeyKind::Enter => match s.enter_label {
            Some(l) => p.text(b.cx(), b.cy(), 15.0 * s.sp, max_w, ink, false, l),
            None => draw_return(p, s, &b, ink),
        },
        KeyKind::Globe => draw_globe(p, s, &b, ink),
    }
    if let (Some(alt), KeyKind::Letter) = (&k.spec.alt, k.kind()) {
        p.text(
            b.r - 7.0 * d,
            b.t + 8.0 * d,
            9.0 * s.sp,
            12.0 * d,
            pal.faint,
            false,
            alt,
        );
    }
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
    if s.shift != Shift::Off {
        p.path(s.pal.acc, 0.0, &pts, true);
    } else {
        p.path(s.pal.ink, glyph_width(s), &pts, true);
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
        } else if r.button {
            pal.func
        } else {
            pal.key
        };
        p.fill(r.rect, 8.0 * d, fill);
        p.stroke(r.rect, 8.0 * d, d, pal.stroke);
        if r.button {
            p.text(
                r.rect.cx(),
                r.rect.cy(),
                14.0 * s.sp,
                r.rect.w() - 8.0 * d,
                pal.ink,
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
    p.fill(r, 8.0 * d, s.pal.key);
    p.stroke(r, 8.0 * d, d, s.pal.stroke);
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
