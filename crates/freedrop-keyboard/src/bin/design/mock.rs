//! Design mock-ups for the keyboard redesign proposal (docs/IME-DESIGN.md, section 12).
//!
//! This is drawing only: the geometry below is the *proposed* layout, computed here on its own so the
//! proposal can be looked at before anything in the keyboard core changes. Nothing in the library
//! uses it. Run with `kbd-render OUT_DIR --design`.

use std::path::Path;

use freedrop_keyboard::frame::Op;
use tiny_skia::Pixmap;

use super::{Canvas, color};

/// Proposed theme tokens (section 12.6).
struct Theme {
    board: u32,
    bar: u32,
    key: u32,
    func: u32,
    ink: u32,
    faint: u32,
    /// Key shadow; none in dark mode.
    shadow: u32,
    acc: u32,
    acc_fg: u32,
    app: u32,
    app_ink: u32,
    field: u32,
}

const LIGHT: Theme = Theme {
    board: 0xFFD4D6DC,
    bar: 0xFFDCDEE3,
    key: 0xFFFFFFFF,
    func: 0xFFADB2BC,
    ink: 0xFF0E0E10,
    faint: 0x8C0E0E10,
    shadow: 0x4D6A6E78,
    acc: 0xFF2F6FEB,
    acc_fg: 0xFFFFFFFF,
    app: 0xFFF2F2F4,
    app_ink: 0xFF0E0E10,
    field: 0xFFFFFFFF,
};

const DARK: Theme = Theme {
    board: 0xFF1A1A1C,
    bar: 0xFF222224,
    key: 0xFF505054,
    func: 0xFF313134,
    ink: 0xFFF4F4F6,
    faint: 0x8CF4F4F6,
    shadow: 0,
    acc: 0xFF3B7FF2,
    acc_fg: 0xFFFFFFFF,
    app: 0xFF0B0B0C,
    app_ink: 0xFFE8E8EA,
    field: 0xFF1E1E20,
};

#[derive(Clone, Copy, PartialEq)]
enum Form {
    /// One piece across the width.
    Whole,
    /// One piece, phone-sized, centred (large screens on a table).
    Centered,
    /// Two halves anchored to the side edges.
    Split,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// Nothing typed: the bar shows only the clipboard entry and the "more" button.
    Idle,
    /// Pinyin being typed: candidates.
    Typing,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Letter(char),
    Shift,
    Delete,
    Numbers,
    Lang,
    Space,
    Comma,
    Enter,
}

impl Kind {
    fn func(self) -> bool {
        matches!(
            self,
            Kind::Shift | Kind::Delete | Kind::Numbers | Kind::Lang | Kind::Enter
        )
    }
}

/// A key in keyboard units: row 0..4, from x0 to x1 (the whole keyboard is 10 units wide).
struct K {
    row: usize,
    x0: f32,
    x1: f32,
    kind: Kind,
}

/// The proposed QWERTY grid (section 12.4): standard row offsets, the bottom row
/// `123 · 中/A · space · ， · enter`.
fn grid() -> Vec<K> {
    let mut v = Vec::new();
    for (i, c) in "qwertyuiop".chars().enumerate() {
        v.push(K {
            row: 0,
            x0: i as f32,
            x1: i as f32 + 1.0,
            kind: Kind::Letter(c),
        });
    }
    for (i, c) in "asdfghjkl".chars().enumerate() {
        let x = 0.5 + i as f32;
        v.push(K {
            row: 1,
            x0: x,
            x1: x + 1.0,
            kind: Kind::Letter(c),
        });
    }
    v.push(K {
        row: 2,
        x0: 0.0,
        x1: 1.5,
        kind: Kind::Shift,
    });
    for (i, c) in "zxcvbnm".chars().enumerate() {
        let x = 1.5 + i as f32;
        v.push(K {
            row: 2,
            x0: x,
            x1: x + 1.0,
            kind: Kind::Letter(c),
        });
    }
    v.push(K {
        row: 2,
        x0: 8.5,
        x1: 10.0,
        kind: Kind::Delete,
    });
    v.push(K {
        row: 3,
        x0: 0.0,
        x1: 1.5,
        kind: Kind::Numbers,
    });
    v.push(K {
        row: 3,
        x0: 1.5,
        x1: 2.5,
        kind: Kind::Lang,
    });
    v.push(K {
        row: 3,
        x0: 2.5,
        x1: 7.5,
        kind: Kind::Space,
    });
    v.push(K {
        row: 3,
        x0: 7.5,
        x1: 8.5,
        kind: Kind::Comma,
    });
    v.push(K {
        row: 3,
        x0: 8.5,
        x1: 10.0,
        kind: Kind::Enter,
    });
    v
}

/// Where the split cuts each row: between t|y on the top row, g|h, v|b and through the space bar
/// below. The halves are exactly standard QWERTY pulled apart.
fn cut(row: usize) -> f32 {
    if row == 0 { 5.0 } else { 5.5 }
}

/// Splits the space bar at the cut so each thumb has one.
fn split_grid() -> Vec<K> {
    let mut v = Vec::new();
    for k in grid() {
        let c = cut(k.row);
        if k.x0 < c && k.x1 > c {
            v.push(K {
                row: k.row,
                x0: k.x0,
                x1: c,
                kind: k.kind,
            });
            v.push(K {
                row: k.row,
                x0: c,
                x1: k.x1,
                kind: k.kind,
            });
        } else {
            v.push(k);
        }
    }
    v
}

struct Spec {
    name: &'static str,
    caption: &'static str,
    /// Window in px and px per dp.
    w: f32,
    h: f32,
    d: f32,
    form: Form,
    state: State,
    /// The field's action is "send" (Enter in the accent colour).
    send: bool,
    /// Key pitch in dp instead of the proposal's formula (the test phone's current proportions).
    unit: Option<f32>,
    /// A vertical hinge in the middle (unfolded, held upright).
    hinge: bool,
}

/// Proposed metrics, in dp (section 12.5).
struct Metrics {
    side: f32,
    bottom: f32,
    nav: f32,
    bar: f32,
    key_h: f32,
    pitch_v: f32,
    gap_h: f32,
    unit: f32,
}

fn metrics(s: &Spec) -> Metrics {
    let wdp = s.w / s.d;
    let hdp = s.h / s.d;
    let landscape = wdp > hdp;
    match s.form {
        Form::Whole => {
            let side = 10.0;
            Metrics {
                side,
                bottom: 8.0,
                nav: 40.0,
                bar: 44.0,
                key_h: 44.0,
                pitch_v: 54.0,
                gap_h: 6.0,
                unit: (wdp - 2.0 * side) / 10.0,
            }
        }
        Form::Centered => Metrics {
            side: 0.0,
            bottom: 8.0,
            nav: 40.0,
            bar: 44.0,
            key_h: 44.0,
            pitch_v: 54.0,
            gap_h: 6.0,
            unit: 46.0,
        },
        Form::Split => {
            let side = if s.unit.is_some() { 4.0 } else { 12.0 };
            Metrics {
                side,
                bottom: 8.0,
                nav: 40.0,
                bar: 46.0,
                key_h: if landscape { 44.0 } else { 48.0 },
                pitch_v: if landscape { 53.0 } else { 58.0 },
                gap_h: 8.0,
                // Keys 7–9.2 mm (44–58 dp), each half (5.5 units ≤ 51 mm) within a thumb's
                // comfortable reach, and a gap of at least 96 dp.
                unit: s
                    .unit
                    .unwrap_or(((wdp - 2.0 * side - 96.0) / 10.0).clamp(44.0, 58.0)),
            }
        }
    }
}

struct Pen<'a> {
    c: &'a mut Canvas,
}

impl Pen<'_> {
    fn fill(&mut self, l: f32, t: f32, r: f32, b: f32, radius: f32, color: u32) {
        if color >> 24 == 0 {
            return;
        }
        self.c.op(&Op::FillRect {
            r: [l, t, r, b],
            radius,
            color,
        });
    }
    fn text(&mut self, cx: f32, cy: f32, size: f32, color: u32, s: &str) {
        self.c.text(cx, cy, size, 0.0, color, false, s);
    }
    fn text_left(&mut self, x: f32, cy: f32, size: f32, color: u32, s: &str) {
        self.c.text(x, cy, size, 0.0, color, true, s);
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
        self.c.op(&Op::Path {
            color,
            width,
            round: true,
            cmds,
        });
    }
    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: u32) {
        self.c.op(&Op::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
        });
    }
}

fn draw(s: &Spec, th: &Theme, font: &[u8], out: &Path) {
    let font = fontdue::Font::from_bytes(font, fontdue::FontSettings::default()).expect("font");
    let mut pm = Pixmap::new(s.w as u32, s.h as u32).unwrap();
    pm.fill(color(th.app));
    let mut canvas = Canvas {
        pm,
        font,
        emoji: None,
        ox: 0.0,
        oy: 0.0,
    };
    let mut p = Pen { c: &mut canvas };
    let d = s.d;
    let m = metrics(s);
    let (w, h) = (s.w, s.h);

    // Keyboard panel, from the top of the bar to the bottom of the screen (the system's navigation
    // band is painted in the board colour too).
    let nav_t = h - m.nav * d;
    let keys_b = nav_t - m.bottom * d;
    let keys_t = keys_b - (3.0 * m.pitch_v + m.key_h) * d;
    let bar_b = keys_t - 8.0 * d;
    let bar_t = bar_b - m.bar * d;
    let (panel_l, panel_r) = match s.form {
        Form::Centered => {
            let kw = 10.0 * m.unit * d + 24.0 * d;
            ((w - kw) / 2.0, (w + kw) / 2.0)
        }
        _ => (0.0, w),
    };

    // A bit of app above: the caption and the input field.
    p.text_left(
        24.0 * d,
        40.0 * d,
        15.0 * d,
        th.app_ink & 0x99FF_FFFF,
        s.caption,
    );
    if s.hinge {
        p.line(
            w / 2.0,
            70.0 * d,
            w / 2.0,
            bar_t - 70.0 * d,
            d,
            th.app_ink & 0x22FF_FFFF,
        );
        p.text(
            w / 2.0,
            60.0 * d,
            11.0 * d,
            th.app_ink & 0x66FF_FFFF,
            "铰链",
        );
    }
    let field_b = bar_t - 10.0 * d;
    let field_t = field_b - 44.0 * d;
    p.fill(12.0 * d, field_t, w - 12.0 * d, field_b, 10.0 * d, th.field);
    let fy = (field_t + field_b) / 2.0;
    let fx = 26.0 * d;
    match s.state {
        State::Idle => {
            p.fill(fx, fy - 11.0 * d, fx + 2.0 * d, fy + 11.0 * d, d, th.acc);
        }
        State::Typing => {
            p.text_left(fx, fy, 17.0 * d, th.app_ink, "今天下午");
            let x = fx + 4.0 * 17.0 * d + 2.0 * d;
            p.text_left(x, fy, 17.0 * d, th.app_ink, "ni hao");
            p.line(
                x,
                fy + 13.0 * d,
                x + 52.0 * d,
                fy + 13.0 * d,
                1.2 * d,
                th.app_ink,
            );
        }
    }

    // The panel always spans the width (the window is docked); a centred keyboard keeps its keys and
    // candidates within its own width.
    p.fill(0.0, bar_t, w, h, 0.0, th.board);
    p.fill(0.0, bar_t, w, bar_b, 0.0, th.bar);

    // The candidate bar.
    let by = (bar_t + bar_b) / 2.0;
    let bl = panel_l + (m.side + 4.0) * d;
    let br = panel_r - (m.side + 4.0) * d;
    match s.state {
        State::Idle => {
            clipboard_icon(&mut p, bl + 14.0 * d, by, d, th.faint);
            for i in 0..3 {
                let x = br - 14.0 * d + (i as f32 - 1.0) * 6.0 * d;
                p.c.op(&Op::Circle {
                    cx: x,
                    cy: by,
                    r: 1.8 * d,
                    width: 0.0,
                    color: th.faint,
                });
            }
        }
        State::Typing => {
            let cands = ["你好", "拟好", "你", "尼", "泥", "妮", "逆", "倪"];
            let mut x = bl;
            for (i, c) in cands.iter().enumerate() {
                let tw = c.chars().count() as f32 * 18.0 * d;
                let cw = (tw + 28.0 * d).max(48.0 * d);
                if x + cw > br - 40.0 * d {
                    break;
                }
                if i == 0 {
                    p.fill(x, bar_t + 6.0 * d, x + cw, bar_b - 6.0 * d, 8.0 * d, th.key);
                }
                p.text(x + cw / 2.0, by, 18.0 * d, th.ink, c);
                x += cw;
            }
            // "More candidates": a chevron, no divider.
            let cx = br - 14.0 * d;
            p.path(
                th.ink,
                1.6 * d,
                &[
                    (cx - 6.0 * d, by - 3.0 * d),
                    (cx, by + 3.0 * d),
                    (cx + 6.0 * d, by - 3.0 * d),
                ],
                false,
            );
        }
    }

    // Keys.
    let u = m.unit * d;
    let (keys, x0, gap) = match s.form {
        Form::Split => {
            let x0 = m.side * d;
            let gap = w - 2.0 * m.side * d - 10.0 * u;
            (split_grid(), x0, gap)
        }
        Form::Whole => (grid(), m.side * d, 0.0),
        Form::Centered => (grid(), (w - 10.0 * u) / 2.0, 0.0),
    };
    let hg = m.gap_h * d / 2.0;
    for k in &keys {
        let shift = if s.form == Form::Split && k.x0 >= cut(k.row) {
            gap
        } else {
            0.0
        };
        let t = keys_t + k.row as f32 * m.pitch_v * d;
        let face = Face {
            l: x0 + k.x0 * u + shift + hg,
            r: x0 + k.x1 * u + shift - hg,
            t,
            b: t + m.key_h * d,
            z: 1.0,
            ghost: false,
        };
        draw_key(&mut p, s, th, k.kind, &face);
    }

    // Ghost keys (section 12.3): in each side's half of the gap, the other half's nearest keys in
    // QWERTY order outward from the cut line, at GHOST_SCALE size, drawn faint, as many as fit.
    if s.form == Form::Split {
        let half = gap / 2.0;
        for row in 0..4 {
            let c = x0 + cut(row) * u;
            let t = keys_t + row as f32 * m.pitch_v * d;
            let mid = t + m.key_h * d / 2.0;
            let kh = m.key_h * d * GHOST_SCALE;
            let all = grid();
            let mut right: Vec<&K> = all
                .iter()
                .filter(|k| k.row == row && k.x0 >= cut(row) && k.kind != Kind::Space)
                .collect();
            right.sort_by(|a, b| a.x0.total_cmp(&b.x0));
            let mut left: Vec<&K> = all
                .iter()
                .filter(|k| k.row == row && k.x0 < cut(row) && k.kind != Kind::Space)
                .collect();
            left.sort_by(|a, b| b.x1.total_cmp(&a.x1));
            let g = hg * GHOST_SCALE;
            // Left half's inner side: the right half's keys, outward to the right.
            let mut x = c;
            for k in right {
                let w = (k.x1 - k.x0) * u * GHOST_SCALE;
                if x + w > c + half + 0.5 {
                    break;
                }
                let f = Face {
                    l: x + g,
                    r: x + w - g,
                    t: mid - kh / 2.0,
                    b: mid + kh / 2.0,
                    z: GHOST_SCALE,
                    ghost: true,
                };
                draw_key(&mut p, s, th, k.kind, &f);
                x += w;
            }
            // Right half's inner side: the left half's keys, outward to the left.
            let mut x = c + gap;
            for k in left {
                let w = (k.x1 - k.x0) * u * GHOST_SCALE;
                if x - w < c + gap - half - 0.5 {
                    break;
                }
                let f = Face {
                    l: x - w + g,
                    r: x - g,
                    t: mid - kh / 2.0,
                    b: mid + kh / 2.0,
                    z: GHOST_SCALE,
                    ghost: true,
                };
                draw_key(&mut p, s, th, k.kind, &f);
                x -= w;
            }
        }
    }

    // The system's navigation band: gesture handle and, while a keyboard shows, the system's own
    // "hide keyboard" (⌄) and "switch keyboard" (⌨) buttons. No keys reach into it.
    let nav_cy = nav_t + m.nav * d / 2.0;
    let sys = th.ink & 0x80FF_FFFF;
    p.fill(
        w / 2.0 - 54.0 * d,
        h - 10.0 * d,
        w / 2.0 + 54.0 * d,
        h - 6.0 * d,
        2.0 * d,
        sys,
    );
    let kx = 32.0 * d;
    p.fill(
        kx - 9.0 * d,
        nav_cy - 6.0 * d,
        kx + 9.0 * d,
        nav_cy + 6.0 * d,
        2.0 * d,
        0,
    );
    p.c.op(&Op::StrokeRect {
        r: [
            kx - 9.0 * d,
            nav_cy - 6.0 * d,
            kx + 9.0 * d,
            nav_cy + 6.0 * d,
        ],
        radius: 2.0 * d,
        width: 1.3 * d,
        color: sys,
    });
    let hx = w - 32.0 * d;
    p.path(
        sys,
        1.6 * d,
        &[
            (hx - 7.0 * d, nav_cy - 3.0 * d),
            (hx, nav_cy + 4.0 * d),
            (hx + 7.0 * d, nav_cy - 3.0 * d),
        ],
        false,
    );

    canvas.pm.save_png(out).expect("write png");
}

/// Ghost keys are this much of a real key's size (width, height, spacing and lettering).
const GHOST_SCALE: f32 = 0.9;
/// Ghost keys are drawn at this opacity.
const GHOST_ALPHA: f32 = 0.42;

fn fade(c: u32, a: f32) -> u32 {
    let alpha = ((c >> 24) as f32 * a).round() as u32;
    (alpha << 24) | (c & 0x00FF_FFFF)
}

struct Face {
    l: f32,
    r: f32,
    t: f32,
    b: f32,
    /// Size factor of the lettering and corners.
    z: f32,
    /// A ghost key: faint, no shadow.
    ghost: bool,
}

fn draw_key(p: &mut Pen, s: &Spec, th: &Theme, kind: Kind, f: &Face) {
    let d = s.d * f.z;
    let enter_send = kind == Kind::Enter && s.send && !f.ghost;
    let mut face = if enter_send {
        th.acc
    } else if kind.func() {
        th.func
    } else {
        th.key
    };
    let mut ink = if enter_send { th.acc_fg } else { th.ink };
    let mut faint = th.faint;
    if f.ghost {
        face = fade(face, GHOST_ALPHA);
        ink = fade(ink, GHOST_ALPHA);
        faint = fade(faint, GHOST_ALPHA);
    } else {
        p.fill(f.l, f.t + s.d, f.r, f.b + s.d, 6.0 * d, th.shadow);
    }
    p.fill(f.l, f.t, f.r, f.b, 6.0 * d, face);
    let (cx, cy) = ((f.l + f.r) / 2.0, (f.t + f.b) / 2.0);
    match kind {
        Kind::Letter(c) => p.text(cx, cy - d, 23.0 * d, ink, &c.to_string()),
        Kind::Comma => p.text(cx + 5.0 * d, cy - 4.0 * d, 22.0 * d, ink, "，"),
        Kind::Space => p.text(cx, cy, 15.0 * d, faint, "空格"),
        Kind::Numbers => p.text(cx, cy, 16.0 * d, ink, "123"),
        Kind::Lang => {
            p.text(cx - 4.0 * d, cy, 17.0 * d, ink, "中");
            p.text(cx + 9.0 * d, cy + 6.0 * d, 10.0 * d, faint, "A");
        }
        Kind::Shift => shift_glyph(p, cx, cy, 9.0 * d, d, ink),
        Kind::Delete => delete_glyph(p, cx, cy, 9.0 * d, d, ink),
        Kind::Enter => {
            if enter_send {
                p.text(cx, cy, 16.0 * d, ink, "发送");
            } else {
                return_glyph(p, cx, cy, 8.0 * d, d, ink);
            }
        }
    }
}

fn clipboard_icon(p: &mut Pen, cx: f32, cy: f32, d: f32, c: u32) {
    let s = 8.0 * d;
    p.c.op(&Op::StrokeRect {
        r: [cx - s * 0.75, cy - s * 0.8, cx + s * 0.75, cy + s],
        radius: 2.0 * d,
        width: 1.6 * d,
        color: c,
    });
    p.fill(cx - s * 0.35, cy - s, cx + s * 0.35, cy - s * 0.55, d, c);
    p.line(cx - s * 0.4, cy, cx + s * 0.4, cy, 1.6 * d, c);
    p.line(
        cx - s * 0.4,
        cy + s * 0.45,
        cx + s * 0.2,
        cy + s * 0.45,
        1.6 * d,
        c,
    );
}

fn shift_glyph(p: &mut Pen, cx: f32, cy: f32, z: f32, d: f32, c: u32) {
    let cy = cy + z * 0.1;
    p.path(
        c,
        1.6 * d,
        &[
            (cx, cy - z),
            (cx + z, cy),
            (cx + z * 0.45, cy),
            (cx + z * 0.45, cy + z * 0.7),
            (cx - z * 0.45, cy + z * 0.7),
            (cx - z * 0.45, cy),
            (cx - z, cy),
        ],
        true,
    );
}

fn delete_glyph(p: &mut Pen, cx: f32, cy: f32, z: f32, d: f32, c: u32) {
    let (h, w) = (z * 1.3, z * 2.0);
    let l = cx - w / 2.0;
    p.path(
        c,
        1.6 * d,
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
    p.line(xc - r, cy - r, xc + r, cy + r, 1.6 * d, c);
    p.line(xc - r, cy + r, xc + r, cy - r, 1.6 * d, c);
}

fn return_glyph(p: &mut Pen, cx: f32, cy: f32, z: f32, d: f32, c: u32) {
    p.path(
        c,
        1.6 * d,
        &[
            (cx + z * 1.2, cy - z),
            (cx + z * 1.2, cy + z * 0.3),
            (cx - z * 1.2, cy + z * 0.3),
        ],
        false,
    );
    p.path(
        c,
        1.6 * d,
        &[
            (cx - z * 0.6, cy - z * 0.3),
            (cx - z * 1.2, cy + z * 0.3),
            (cx - z * 0.6, cy + z * 0.9),
        ],
        false,
    );
}

pub fn run(out_dir: &Path, font: &[u8]) {
    // Screens (px, px per dp):
    //  phone 1080 × 2400 @ 2.75 → 393 × 873 dp
    //  unfolded, held upright 1916 × 2160 @ 2.625 → 730 × 823 dp (vertical hinge in the middle)
    //  unfolded, held sideways 2160 × 1916 @ 2.625 → 823 × 730 dp
    //  cover screen 1080 × 2520 @ 3.0 → 360 × 840 dp
    let specs = [
        Spec {
            name: "phone-typing",
            caption: "手机竖屏 · 一体 · 输入中",
            w: 1080.0,
            h: 2400.0,
            d: 2.75,
            form: Form::Whole,
            state: State::Typing,
            send: true,
            unit: None,
            hinge: false,
        },
        Spec {
            name: "phone-idle",
            caption: "手机竖屏 · 一体 · 未输入（候选栏只有剪贴板和“更多”）",
            w: 1080.0,
            h: 2400.0,
            d: 2.75,
            form: Form::Whole,
            state: State::Idle,
            send: false,
            unit: None,
            hinge: false,
        },
        Spec {
            name: "cover-typing",
            caption: "外屏 · 一体",
            w: 1080.0,
            h: 2520.0,
            d: 3.0,
            form: Form::Whole,
            state: State::Typing,
            send: false,
            unit: None,
            hinge: false,
        },
        Spec {
            name: "unfolded-upright-split",
            caption: "展开竖持 · 分体（默认）· 空隙里浅色透出对面的键",
            w: 1916.0,
            h: 2160.0,
            d: 2.625,
            form: Form::Split,
            state: State::Typing,
            send: true,
            unit: None,
            hinge: true,
        },
        Spec {
            name: "unfolded-sideways-split",
            caption: "展开横持 · 分体（默认）· 每边透出 2 列",
            w: 2160.0,
            h: 1916.0,
            d: 2.625,
            form: Form::Split,
            state: State::Typing,
            send: false,
            unit: None,
            hinge: false,
        },
        Spec {
            name: "unfolded-upright-centered",
            caption: "展开 · 居中一体（放在桌上 / 桌面姿态时的默认，手持时可手动切换）",
            w: 1916.0,
            h: 2160.0,
            d: 2.625,
            form: Form::Centered,
            state: State::Typing,
            send: false,
            unit: None,
            hinge: true,
        },
    ];
    for s in &specs {
        for (tag, th) in [("light", &LIGHT), ("dark", &DARK)] {
            let out = out_dir.join(format!("design-{}-{tag}.png", s.name));
            draw(s, th, font, &out);
            println!("{}", out.display());
        }
    }
    // The same idea at the test phone's current proportions (key pitch about 1/14.5 of the width,
    // a gap of about 4.5 keys): two ghost columns a side.
    let current = Spec {
        name: "unfolded-upright-split-current",
        caption: "展开竖持 · 测试机现在的键距（空隙约 4.5 键宽，每边透出 2 列）",
        w: 1916.0,
        h: 2160.0,
        d: 2.625,
        form: Form::Split,
        state: State::Typing,
        send: false,
        unit: Some(730.0 / 14.5),
        hinge: true,
    };
    for (tag, th) in [("light", &LIGHT), ("dark", &DARK)] {
        let out = out_dir.join(format!("design-{}-{tag}.png", current.name));
        draw(&current, th, font, &out);
        println!("{}", out.display());
    }
}
