//! kbd-render: draws keyboard frames to PNG on the desktop, for checking layouts and looks of every
//! form without a phone or emulator. The candidate bar is drawn the way the Kotlin shell draws it
//! (simplified); everything else comes from the frame's draw list.
//!
//! Usage: cargo run -p freedrop-keyboard --features render --bin kbd-render -- OUT_DIR
//!          [--font FILE.ttf|ttc] [--dict LAYER.lex,LAYER.lex...] [--design]
//! --design draws the redesign proposal's mock-ups instead (src/bin/design/mock.rs).
//! Without --dict a tiny built-in dictionary is used (enough for "nihao").

use std::path::{Path, PathBuf};

use freedrop_keyboard::frame::{self, Frame, Op};
use freedrop_keyboard::keyboard::{TOUCH_DOWN, TOUCH_UP};
use freedrop_keyboard::layout::{Hinge, Rect};
use freedrop_keyboard::{Keyboard, Window};
#[path = "design/mock.rs"]
mod design;

use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

const CHARS: &str =
    "---\nname: c\n...\n你\tni\t100\n好\thao\t90\n号\thao\t50\n拟\tni\t20\n浩\thao\t20\n";
const WORDS: &str = "---\nname: w\n...\n你好\tni hao\t80\n";

fn color(c: u32) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8((c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8)
}

fn paint(c: u32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color(c));
    p.anti_alias = true;
    p
}

fn round_rect(r: [f32; 4], radius: f32) -> Option<tiny_skia::Path> {
    let [l, t, rr, b] = r;
    let k = radius.min((rr - l) / 2.0).min((b - t) / 2.0).max(0.0);
    let c = k * 0.552;
    let mut pb = PathBuilder::new();
    pb.move_to(l + k, t);
    pb.line_to(rr - k, t);
    pb.cubic_to(rr - k + c, t, rr, t + k - c, rr, t + k);
    pb.line_to(rr, b - k);
    pb.cubic_to(rr, b - k + c, rr - k + c, b, rr - k, b);
    pb.line_to(l + k, b);
    pb.cubic_to(l + k - c, b, l, b - k + c, l, b - k);
    pb.line_to(l, t + k);
    pb.cubic_to(l, t + k - c, l + k - c, t, l + k, t);
    pb.close();
    pb.finish()
}

struct Canvas {
    pm: Pixmap,
    font: fontdue::Font,
    /// For characters `font` lacks (emoji), when the system has an emoji font.
    emoji: Option<fontdue::Font>,
    /// Offset of the keyboard view in the window.
    ox: f32,
    oy: f32,
}

impl Canvas {
    fn tf(&self) -> Transform {
        Transform::from_translate(self.ox, self.oy)
    }

    fn fill_path(&mut self, p: &tiny_skia::Path, c: u32) {
        let t = self.tf();
        self.pm.fill_path(p, &paint(c), FillRule::Winding, t, None);
    }

    fn stroke_path(&mut self, p: &tiny_skia::Path, width: f32, c: u32) {
        let s = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        let t = self.tf();
        self.pm.stroke_path(p, &paint(c), &s, t, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        cx: f32,
        cy: f32,
        size: f32,
        max_width: f32,
        c: u32,
        left: bool,
        text: &str,
    ) {
        // Variation selectors and joiners take no room.
        let shown = |ch: char| !matches!(ch, '\u{FE00}'..='\u{FE0F}' | '\u{200D}');
        let font_for = |ch: char| -> &fontdue::Font {
            match &self.emoji {
                Some(e) if self.font.lookup_glyph_index(ch) == 0 => e,
                _ => &self.font,
            }
        };
        let width = |size: f32| -> f32 {
            text.chars()
                .filter(|&ch| shown(ch))
                .map(|ch| font_for(ch).metrics(ch, size).advance_width)
                .sum()
        };
        let mut size = size;
        if max_width > 0.0 && width(size) > max_width {
            size *= max_width / width(size);
        }
        let total = width(size);
        let lm = self.font.horizontal_line_metrics(size);
        let (ascent, descent) = lm
            .map(|m| (m.ascent, m.descent))
            .unwrap_or((size * 0.8, -size * 0.2));
        let baseline = cy + (ascent + descent) / 2.0;
        let mut x = if left { cx } else { cx - total / 2.0 };
        let (r, g, b, a) = ((c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8);
        let glyphs: Vec<_> = text
            .chars()
            .filter(|&ch| shown(ch))
            .map(|ch| font_for(ch).rasterize(ch, size))
            .collect();
        for (m, bitmap) in glyphs {
            let gx = (self.ox + x + m.xmin as f32).round() as i32;
            let gy = (self.oy + baseline - m.height as f32 - m.ymin as f32).round() as i32;
            let w = self.pm.width() as i32;
            let h = self.pm.height() as i32;
            let data = self.pm.data_mut();
            for yy in 0..m.height as i32 {
                for xx in 0..m.width as i32 {
                    let (px, py) = (gx + xx, gy + yy);
                    if px < 0 || py < 0 || px >= w || py >= h {
                        continue;
                    }
                    let cov = bitmap[(yy as usize) * m.width + xx as usize] as u32 * a as u32 / 255;
                    if cov == 0 {
                        continue;
                    }
                    let i = ((py * w + px) * 4) as usize;
                    // Premultiplied source-over.
                    let inv = 255 - cov;
                    data[i] = ((r as u32 * cov + data[i] as u32 * inv) / 255) as u8;
                    data[i + 1] = ((g as u32 * cov + data[i + 1] as u32 * inv) / 255) as u8;
                    data[i + 2] = ((b as u32 * cov + data[i + 2] as u32 * inv) / 255) as u8;
                    data[i + 3] = (cov + data[i + 3] as u32 * inv / 255) as u8;
                }
            }
            x += m.advance_width;
        }
    }

    fn op(&mut self, op: &Op) {
        match op {
            Op::FillRect { r, radius, color } => {
                if let Some(p) = round_rect(*r, *radius) {
                    self.fill_path(&p, *color);
                }
            }
            Op::StrokeRect {
                r,
                radius,
                width,
                color,
            } => {
                if let Some(p) = round_rect(*r, *radius) {
                    self.stroke_path(&p, *width, *color);
                }
            }
            Op::Text {
                cx,
                cy,
                size,
                max_width,
                color,
                text,
                left,
                ..
            } => self.text(*cx, *cy, *size, *max_width, *color, *left, text),
            Op::Path {
                color, width, cmds, ..
            } => {
                let mut pb = PathBuilder::new();
                for (c, x, y) in cmds {
                    match c {
                        0 => pb.move_to(*x, *y),
                        1 => pb.line_to(*x, *y),
                        _ => pb.close(),
                    }
                }
                if let Some(p) = pb.finish() {
                    if *width == 0.0 {
                        self.fill_path(&p, *color);
                    } else {
                        self.stroke_path(&p, *width, *color);
                    }
                }
            }
            Op::Circle {
                cx,
                cy,
                r,
                width,
                color,
            } => {
                if let Some(p) = PathBuilder::from_circle(*cx, *cy, *r) {
                    if *width == 0.0 {
                        self.fill_path(&p, *color);
                    } else {
                        self.stroke_path(&p, *width, *color);
                    }
                }
            }
            Op::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
            } => {
                let mut pb = PathBuilder::new();
                pb.move_to(*x1, *y1);
                pb.line_to(*x2, *y2);
                if let Some(p) = pb.finish() {
                    self.stroke_path(&p, *width, *color);
                }
            }
            Op::ClipPush { .. } | Op::ClipPop => {}
        }
    }
}

/// Renders one frame (with the layout and bar it carries) into a window-sized PNG.
fn render(
    frame: &Frame,
    layout: &frame::Layout,
    bar: &frame::Bar,
    win: &Window,
    font: &[u8],
    out: &Path,
) {
    let font = fontdue::Font::from_bytes(font, fontdue::FontSettings::default()).expect("font");
    let mut pm = Pixmap::new(win.width as u32, win.height as u32).unwrap();
    // The app behind the keyboard.
    pm.fill(color(if win.night { 0xFF0B0B0C } else { 0xFFF4F4F6 }));
    let oy = if layout.full_window {
        layout.y
    } else {
        win.height - layout.height
    };
    let emoji = std::fs::read("C:/Windows/Fonts/seguiemj.ttf")
        .ok()
        .and_then(|b| fontdue::Font::from_bytes(b, fontdue::FontSettings::default()).ok());
    let mut c = Canvas {
        pm,
        font,
        emoji,
        ox: layout.x,
        oy,
    };
    let pal = &frame.palette;
    let (bg, ink, faint, key, bar_bg) = (pal[0], pal[4], pal[5], pal[1], pal[9]);
    let d = win.density;
    if let Some(p) = round_rect(
        [0.0, 0.0, layout.width, layout.height],
        if layout.full_window { 10.0 * d } else { 0.0 },
    ) {
        c.fill_path(&p, bg);
    }
    // The candidate bar, as the shell draws it: its own background, no rules.
    let bar_h = layout.bar_height;
    c.op(&Op::FillRect {
        r: [0.0, 0.0, layout.width, bar_h],
        radius: 0.0,
        color: bar_bg,
    });
    let (span_l, span_r) = layout
        .bar_spans
        .first()
        .copied()
        .unwrap_or((0.0, layout.width));
    let span_r = layout.bar_spans.last().map_or(span_r, |s| s.1);
    if bar.items.is_empty() || bar.mode == frame::BAR_IDLE || bar.mode == frame::BAR_EMOJI {
        // As the shell draws them: the clipboard (or back to the keys) left, the rest right.
        let mut left = span_l + 28.0 * d;
        let mut x = span_r - 28.0 * d;
        let lefts = bar.tools.iter().filter(|t| frame::tool_on_left(**t));
        let rights = bar.tools.iter().rev().filter(|t| !frame::tool_on_left(**t));
        for t in lefts.chain(rights) {
            let cx = if frame::tool_on_left(*t) {
                // The edit group stands a little apart from the clipboard.
                if *t == frame::TOOL_UNDO && left > span_l + 28.0 * d {
                    left += 12.0 * d;
                }
                left += 48.0 * d;
                left - 48.0 * d
            } else {
                x -= 48.0 * d;
                x + 48.0 * d
            };
            let active = (*t == frame::TOOL_CLIPBOARD && bar.clipboard)
                || (*t == frame::TOOL_MORE && bar.menu);
            let col = if active { pal[7] } else { faint };
            let label = match *t {
                frame::TOOL_CLIPBOARD => "📋",
                frame::TOOL_MORE => "•••",
                frame::TOOL_KEYBOARD => "⌨",
                frame::TOOL_DELETE => "⌫",
                frame::TOOL_SETTINGS => "⚙",
                frame::TOOL_UNDO => "撤",
                frame::TOOL_REDO => "重",
                frame::TOOL_PASTE => "贴",
                _ => "?",
            };
            c.text(cx, bar_h / 2.0, 18.0 * d, 24.0 * d, col, false, label);
        }
    } else {
        let mut x = span_l + 8.0 * d;
        for (i, s) in bar.items.iter().enumerate() {
            let tw: f32 = s
                .chars()
                .map(|ch| c.font.metrics(ch, 18.0 * d).advance_width)
                .sum();
            let w = (tw + 24.0 * d).max(44.0 * d);
            if x + w > span_r - 44.0 * d {
                break;
            }
            if i == 0 && bar.mode == frame::BAR_CANDIDATES {
                // The first candidate (what Space types) sits on a key-coloured pill.
                c.op(&Op::FillRect {
                    r: [x + 2.0 * d, 6.0 * d, x + w - 2.0 * d, bar_h - 6.0 * d],
                    radius: 6.0 * d,
                    color: key,
                });
                if bar.corrected {
                    c.op(&Op::Circle {
                        cx: x + w - 9.0 * d,
                        cy: 11.0 * d,
                        r: 2.0 * d,
                        width: 0.0,
                        color: faint,
                    });
                }
            }
            c.text(x + w / 2.0, bar_h / 2.0, 18.0 * d, 0.0, ink, false, s);
            x += w;
        }
    }
    for op in &frame.ops {
        c.op(op);
    }
    if bar.expanded && bar.mode == frame::BAR_EMOJI {
        // The shell's panel over the keys (not the strip): a grid of emoji.
        let (top, bottom) = (layout.keys_top, layout.keys_bottom);
        c.op(&Op::FillRect {
            r: [0.0, top, layout.width, bottom],
            radius: 0.0,
            color: bg,
        });
        let avail = layout.width - 12.0 * d;
        let cols = (avail / (48.0 * d)).floor().max(1.0);
        let cw = avail / cols;
        let ch = 52.0 * d;
        for (i, e) in bar.items.iter().enumerate() {
            let (row, col) = ((i as f32 / cols).floor(), i as f32 % cols);
            let y = top + 4.0 * d + row * ch;
            if y + ch > bottom {
                break;
            }
            let x = 6.0 * d + col * cw;
            c.text(x + cw / 2.0, y + ch / 2.0, 26.0 * d, 0.0, ink, false, e);
        }
    }
    c.pm.save_png(out).expect("write png");
}

fn window(w: f32, h: f32, d: f32) -> Window {
    Window {
        width: w,
        height: h,
        density: d,
        font_scale: 1.0,
        inset_left: 0.0,
        inset_right: 0.0,
        inset_bottom: 0.0,
        hinge: None,
        night: false,
        corner_radius: 0.0,
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut font_path = PathBuf::from("C:/Windows/Fonts/msyh.ttc");
    let mut dict: Option<Vec<PathBuf>> = None;
    let mut out_dir = None;
    let mut design_only = false;
    while !args.is_empty() {
        let a = args.remove(0);
        match a.as_str() {
            "--font" => font_path = args.remove(0).into(),
            "--design" => design_only = true,
            "--dict" => dict = Some(args.remove(0).split(',').map(PathBuf::from).collect()),
            _ => out_dir = Some(PathBuf::from(a)),
        }
    }
    let out_dir = out_dir.expect("usage: kbd-render OUT_DIR [--font FILE] [--dict A.lex,B.lex]");
    std::fs::create_dir_all(&out_dir).unwrap();
    let font = std::fs::read(&font_path).unwrap_or_else(|e| panic!("{}: {e}", font_path.display()));
    if design_only {
        design::run(&out_dir, &font);
        return;
    }
    let tmp = std::env::temp_dir().join(format!("kbd-render-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let layers: Vec<PathBuf> = match dict {
        Some(d) => d,
        None => {
            let mut c = freedrop_ime::compile::Compiler::new();
            c.add_yaml(CHARS).unwrap();
            c.add_yaml(WORDS).unwrap();
            let (bytes, _) = c.build().unwrap();
            let p = tmp.join("base.lex");
            std::fs::write(&p, bytes).unwrap();
            vec![p]
        }
    };

    let hinge_v = Hinge {
        rect: Rect::new(1180.0, 0.0, 1200.0, 2480.0),
        vertical: true,
        half_opened: false,
        separating: true,
    };
    let hinge_h = Hinge {
        rect: Rect::new(0.0, 1230.0, 2200.0, 1250.0),
        vertical: false,
        half_opened: true,
        separating: false,
    };
    // (name, window, config json, state json, what to do)
    type Setup = fn(&mut Keyboard, &Window) -> Frame;
    let typing: Setup = |kb, _| {
        let mut f = kb.start_input(1, 0, false);
        let mut t = 1000;
        for ch in "nihao".chars() {
            let n = kb.nodes();
            let node = n.iter().find(|n| n.label == ch.to_string()).unwrap();
            let (x, y) = (
                (node.rect[0] + node.rect[2]) / 2.0,
                (node.rect[1] + node.rect[3]) / 2.0,
            );
            t += 150;
            kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, t);
            f = kb.touch_event(TOUCH_UP, 0, x, y, x, y, t + 50);
        }
        f
    };
    let pressed: Setup = |kb, _| {
        kb.start_input(1, 0, false);
        let n = kb.nodes();
        let node = n.iter().find(|n| n.label == "g").unwrap();
        let (x, y) = (
            (node.rect[0] + node.rect[2]) / 2.0,
            (node.rect[1] + node.rect[3]) / 2.0,
        );
        kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, 1000)
    };
    let idle: Setup = |kb, _| kb.start_input(1, 0, false);
    // Long press on e (English), the finger on the third variant.
    let variants: Setup = |kb, _| {
        kb.start_input(1, 0, false);
        let n = kb.nodes();
        let g = n.iter().find(|n| n.label.contains("英文")).unwrap().id;
        kb.node_click(g as i32);
        let n = kb.nodes();
        let c = |l: &str| {
            let r = n.iter().find(|n| n.label == l).unwrap().rect;
            ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0)
        };
        let ((x, y), (rx, _)) = (c("e"), c("r"));
        kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, 1000);
        kb.tick(1400);
        let x2 = x + 2.0 * (rx - x);
        kb.touch_event(1, 0, x2, y - 90.0, x2, y - 90.0, 1450)
    };
    let menu: Setup = |kb, _| {
        kb.start_input(1, 0, false);
        kb.bar(2, frame::TOOL_MORE as i32)
    };
    let emoji: Setup = |kb, _| {
        kb.start_input(1, 0, false);
        let n = kb.nodes();
        let e = n.iter().find(|n| n.label == "表情").unwrap().id;
        kb.node_click(e as i32)
    };
    let clipboard: Setup = |kb, _| {
        kb.start_input(1, 0, false);
        kb.clip_synced("周五下午三点在三楼会议室，记得带上周的报表", 1_000);
        kb.clip_synced(
            "https://example.com/a/very/long/link/that/does/not/fit",
            200_000,
        );
        kb.tick(400_000);
        kb.bar(2, 5);
        kb.answer(4, Some("hunter2"), true)
    };
    let send: Setup = |kb, _| kb.start_input(1, 4, false);
    let symbols: Setup = |kb, _| kb.start_input(2, 0, false);
    let english: Setup = |kb, _| {
        kb.start_input(1, 0, false);
        let n = kb.nodes();
        let g = n.iter().find(|n| n.label.contains("英文")).unwrap().id;
        kb.node_click(g as i32)
    };
    let mut night = window(1080.0, 2400.0, 3.0);
    night.night = true;
    let mut landscape = window(2400.0, 1080.0, 3.0);
    landscape.inset_left = 90.0;
    let mut unfolded_hinge = window(2200.0, 2480.0, 3.0);
    unfolded_hinge.hinge = Some(hinge_v);
    let mut tabletop = window(2200.0, 2480.0, 3.0);
    tabletop.hinge = Some(hinge_h);
    let mut unfolded_night = window(2190.0, 2469.0, 3.0);
    unfolded_night.night = true;
    // Gesture navigation's handle (the system's IME buttons hidden): 20 dp kept free.
    let mut nav_band = window(1080.0, 2400.0, 3.0);
    nav_band.inset_bottom = 60.0;
    let mut curved = window(1080.0, 2400.0, 3.0);
    curved.corner_radius = 130.0;
    let scenes: Vec<(&str, Window, &str, &str, Setup)> = vec![
        ("phone-curved-auto", curved.clone(), "", "", typing),
        (
            "phone-margin-none",
            curved,
            r#"{"edge_margin":"none"}"#,
            "",
            typing,
        ),
        (
            "phone-clipboard",
            window(1080.0, 2400.0, 3.0),
            "",
            "",
            clipboard,
        ),
        ("phone-idle", window(1080.0, 2400.0, 3.0), "", "", idle),
        (
            "phone-one-hand",
            window(1080.0, 2400.0, 3.0),
            "",
            r#"{"forms":{"phone":"left"}}"#,
            typing,
        ),
        (
            "phone-variants",
            window(1080.0, 2400.0, 3.0),
            "",
            "",
            variants,
        ),
        ("phone-menu", window(1080.0, 2400.0, 3.0), "", "", menu),
        ("phone-emoji", window(1080.0, 2400.0, 3.0), "", "", emoji),
        ("phone-emoji-night", night.clone(), "", "", emoji),
        ("phone-nav-band", nav_band, "", "", typing),
        ("phone-typing", window(1080.0, 2400.0, 3.0), "", "", typing),
        (
            "phone-pressed",
            window(1080.0, 2400.0, 3.0),
            "",
            "",
            pressed,
        ),
        (
            "phone-zones",
            window(1080.0, 2400.0, 3.0),
            r#"{"show_touch_areas":true}"#,
            "",
            typing,
        ),
        (
            "phone-send-english",
            window(1080.0, 2400.0, 3.0),
            "",
            "",
            send,
        ),
        (
            "phone-english",
            window(1080.0, 2400.0, 3.0),
            "",
            "",
            english,
        ),
        (
            "phone-symbols",
            window(1080.0, 2400.0, 3.0),
            "",
            "",
            symbols,
        ),
        ("phone-night", night.clone(), "", "", typing),
        ("phone-landscape", landscape, "", "", idle),
        (
            "unfolded-split",
            window(2190.0, 2469.0, 3.0),
            "",
            "",
            typing,
        ),
        ("unfolded-split-night", unfolded_night, "", "", idle),
        (
            "unfolded-sideways-split",
            window(2469.0, 2190.0, 3.0),
            "",
            "",
            idle,
        ),
        ("unfolded-hinge", unfolded_hinge, "", "", idle),
        ("unfolded-tabletop", tabletop, "", "", idle),
        (
            "tablet-centered",
            window(2560.0, 1600.0, 2.0),
            "",
            "",
            typing,
        ),
        (
            "unfolded-floating",
            window(2200.0, 2480.0, 3.0),
            "",
            r#"{"floating":{"large":true}}"#,
            typing,
        ),
    ];
    for (name, win, cfg, state, setup) in scenes {
        let dir = tmp.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        if !cfg.is_empty() {
            std::fs::write(dir.join("config.json"), cfg).unwrap();
        }
        if !state.is_empty() {
            std::fs::write(dir.join("state.json"), state).unwrap();
        }
        let mut kb = Keyboard::new(&dir, &dir, "zh");
        let first = kb.window(win.clone());
        let refs: Vec<&Path> = layers.iter().map(|p| p.as_path()).collect();
        kb.install(freedrop_ime::open_layers(&refs).unwrap())
            .unwrap();
        let mut layout = first.layout.clone().unwrap();
        let mut bar = first.bar.clone().unwrap();
        let mut f = setup(&mut kb, &win);
        // A frame carries layout and bar only when they changed; keep the latest of each.
        let full = kb.refresh();
        if let Some(l) = &f.layout {
            layout = l.clone();
        }
        layout = full.layout.clone().unwrap_or(layout);
        if let Some(b) = &f.bar {
            bar = b.clone();
        }
        bar = full.bar.clone().unwrap_or(bar);
        if f.palette.is_empty() {
            f = full;
        }
        let out = out_dir.join(format!("{name}.png"));
        render(&f, &layout, &bar, &win, &font, &out);
        println!("{}", out.display());
    }
}
