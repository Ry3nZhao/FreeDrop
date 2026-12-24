//! The frame: what the core hands to the Kotlin shell after every event (docs/IME-BRIDGE.md,
//! section 4). This module writes it ([`FrameBuilder`]) and, for tests and the desktop renderer,
//! reads it back ([`Frame::parse`]).

/// Contract version (`ImeCore.version()`).
pub const VERSION: u16 = 6;
const MAGIC: u32 = 0x424B_4446; // "FDKB"

pub const F_REDRAW: u16 = 1;
pub const F_LAYOUT: u16 = 2;
pub const F_BAR: u16 = 4;
pub const F_NODES: u16 = 8;
pub const F_DEGRADED: u16 = 16;

/// An edit or request for the shell (section 4.1).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Commit(String),
    Composing(String),
    FinishComposing,
    DeleteBefore(u16),
    Key(u16),
    EditorAction(u16),
    Backspace,
    Haptic(u8),
    ImePicker,
    OpenSettings,
    Hide,
    LoadDictionary,
    Save,
    QueryTextBefore {
        id: u8,
        n: u16,
    },
    QueryCaps {
        id: u8,
    },
    /// Read the clipboard: answer with its text (null if none) and whether it is marked sensitive.
    QueryClipboard {
        id: u8,
    },
    /// Start listening for voice input; the shell reports back through `ImeCore.voice`.
    VoiceStart,
    VoiceStop,
    /// A key pressed with shift held (shift down, key, shift up): arrows extend the selection.
    KeyShift(u16),
    /// The system's key click: [`SOUND_STANDARD`], [`SOUND_DELETE`], [`SOUND_SPACE`],
    /// [`SOUND_RETURN`].
    Sound(u8),
    /// An editing command on the editor: [`EDIT_UNDO`], [`EDIT_REDO`], [`EDIT_PASTE`].
    Edit(u8),
}

pub const EDIT_UNDO: u8 = 0;
pub const EDIT_REDO: u8 = 1;
pub const EDIT_PASTE: u8 = 2;

pub const SOUND_STANDARD: u8 = 0;
pub const SOUND_DELETE: u8 = 1;
pub const SOUND_SPACE: u8 = 2;
pub const SOUND_RETURN: u8 = 3;

/// Android key codes the core sends.
pub mod keycode {
    pub const DPAD_UP: u16 = 19;
    pub const DPAD_DOWN: u16 = 20;
    pub const DPAD_LEFT: u16 = 21;
    pub const DPAD_RIGHT: u16 = 22;
    pub const ENTER: u16 = 66;
}

/// Where the keyboard sits (section 4.3).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layout {
    pub form: u8,
    pub width: f32,
    pub height: f32,
    pub x: f32,
    pub y: f32,
    pub full_window: bool,
    pub touch: [f32; 4],
    pub bar_top: f32,
    pub bar_height: f32,
    pub bar_spans: Vec<(f32, f32)>,
    pub keys_top: f32,
    pub keys_bottom: f32,
    pub background: u32,
}

pub const BAR_IDLE: u8 = 0;
pub const BAR_CANDIDATES: u8 = 1;
pub const BAR_PREDICTIONS: u8 = 2;
/// The emoji panel: `items` fill the panel over the keys, the bar shows `tools`.
pub const BAR_EMOJI: u8 = 3;

pub const TOOL_FLOAT: u8 = 1;
pub const TOOL_DOCK: u8 = 2;
pub const TOOL_SETTINGS: u8 = 3;
pub const TOOL_HIDE: u8 = 4;
pub const TOOL_CLIPBOARD: u8 = 5;
/// "⋯": the menu with the keyboard's forms and settings.
pub const TOOL_MORE: u8 = 6;
/// Back from the emoji panel to the keys.
pub const TOOL_KEYBOARD: u8 = 7;
pub const TOOL_DELETE: u8 = 8;
/// Undo, redo, paste: right of the clipboard on large screens (docs/IME-IOS-PARITY.md, C3).
pub const TOOL_UNDO: u8 = 9;
pub const TOOL_REDO: u8 = 10;
pub const TOOL_PASTE: u8 = 11;

/// Tools drawn from the bar's left end, in order; the rest go to the right end.
pub fn tool_on_left(t: u8) -> bool {
    matches!(
        t,
        TOOL_CLIPBOARD | TOOL_KEYBOARD | TOOL_UNDO | TOOL_REDO | TOOL_PASTE
    )
}

/// The candidate bar (section 4.4).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bar {
    pub mode: u8,
    pub corrected: bool,
    pub expandable: bool,
    pub expanded: bool,
    /// The clipboard panel is open (its tool is drawn as active).
    pub clipboard: bool,
    /// The "⋯" menu is open.
    pub menu: bool,
    pub items: Vec<String>,
    pub tools: Vec<u8>,
}

impl Op {
    fn with_style(mut self, style: u8, s: String) -> Op {
        if let Op::Text {
            bold, left, text, ..
        } = &mut self
        {
            *bold = style & 1 != 0;
            *left = style & 2 != 0;
            *text = s;
        }
        self
    }
}

/// One drawing operation (section 4.5).
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    FillRect {
        r: [f32; 4],
        radius: f32,
        color: u32,
    },
    StrokeRect {
        r: [f32; 4],
        radius: f32,
        width: f32,
        color: u32,
    },
    Text {
        cx: f32,
        cy: f32,
        size: f32,
        max_width: f32,
        color: u32,
        bold: bool,
        /// `cx` is the left end, not the centre.
        left: bool,
        text: String,
    },
    /// `width` 0 fills. Commands: 0 move, 1 line (both with a point), 2 close.
    Path {
        color: u32,
        width: f32,
        round: bool,
        cmds: Vec<(u8, f32, f32)>,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        width: f32,
        color: u32,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: u32,
    },
    ClipPush {
        r: [f32; 4],
    },
    ClipPop,
}

/// One accessibility node (section 4.6).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: u32,
    pub rect: [f32; 4],
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub flags: u16,
    pub wake_at: i64,
    pub actions: Vec<Action>,
    pub layout: Option<Layout>,
    pub bar: Option<Bar>,
    pub palette: Vec<u32>,
    pub ops: Vec<Op>,
}

// ---------------------------------------------------------------------------- writing

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn rect(&mut self, r: &[f32; 4]) {
        for v in r {
            self.f32(*v);
        }
    }
    fn str(&mut self, s: &str) {
        // Longer strings are cut at a character boundary (nothing the keyboard shows is that long).
        let mut end = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
    }
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(4096));
        let mut flags = self.flags & !(F_LAYOUT | F_BAR | F_REDRAW);
        if self.layout.is_some() {
            flags |= F_LAYOUT;
        }
        if self.bar.is_some() {
            flags |= F_BAR;
        }
        if !self.palette.is_empty() {
            flags |= F_REDRAW;
        }
        w.u32(MAGIC);
        w.u16(VERSION);
        w.u16(flags);
        w.i64(self.wake_at);
        w.u16(self.actions.len() as u16);
        for a in &self.actions {
            match a {
                Action::Commit(s) => {
                    w.u8(1);
                    w.str(s)
                }
                Action::Composing(s) => {
                    w.u8(2);
                    w.str(s)
                }
                Action::FinishComposing => w.u8(3),
                Action::DeleteBefore(n) => {
                    w.u8(4);
                    w.u16(*n)
                }
                Action::Key(k) => {
                    w.u8(5);
                    w.u16(*k)
                }
                Action::EditorAction(a) => {
                    w.u8(6);
                    w.u16(*a)
                }
                Action::Backspace => w.u8(7),
                Action::Haptic(k) => {
                    w.u8(8);
                    w.u8(*k)
                }
                Action::ImePicker => w.u8(9),
                Action::OpenSettings => w.u8(10),
                Action::Hide => w.u8(11),
                Action::LoadDictionary => w.u8(12),
                Action::Save => w.u8(13),
                Action::QueryTextBefore { id, n } => {
                    w.u8(20);
                    w.u8(*id);
                    w.u16(*n)
                }
                Action::QueryClipboard { id } => {
                    w.u8(22);
                    w.u8(*id)
                }
                Action::QueryCaps { id } => {
                    w.u8(21);
                    w.u8(*id)
                }
                Action::VoiceStart => w.u8(23),
                Action::VoiceStop => w.u8(24),
                Action::KeyShift(k) => {
                    w.u8(25);
                    w.u16(*k)
                }
                Action::Sound(k) => {
                    w.u8(26);
                    w.u8(*k)
                }
                Action::Edit(k) => {
                    w.u8(27);
                    w.u8(*k)
                }
            }
        }
        if let Some(l) = &self.layout {
            w.u8(l.form);
            w.f32(l.width);
            w.f32(l.height);
            w.f32(l.x);
            w.f32(l.y);
            w.u8(l.full_window as u8);
            w.rect(&l.touch);
            w.f32(l.bar_top);
            w.f32(l.bar_height);
            w.u8(l.bar_spans.len() as u8);
            for (a, b) in &l.bar_spans {
                w.f32(*a);
                w.f32(*b);
            }
            w.f32(l.keys_top);
            w.f32(l.keys_bottom);
            w.u32(l.background);
        }
        if let Some(b) = &self.bar {
            w.u8(b.mode);
            w.u8(b.corrected as u8
                | (b.expandable as u8) << 1
                | (b.expanded as u8) << 2
                | (b.clipboard as u8) << 3
                | (b.menu as u8) << 4);
            w.u16(b.items.len() as u16);
            for s in &b.items {
                w.str(s);
            }
            w.u8(b.tools.len() as u8);
            for t in &b.tools {
                w.u8(*t);
            }
        }
        if !self.palette.is_empty() {
            w.u8(self.palette.len() as u8);
            for c in &self.palette {
                w.u32(*c);
            }
            w.u32(self.ops.len() as u32);
            for op in &self.ops {
                match op {
                    Op::FillRect { r, radius, color } => {
                        w.u8(1);
                        w.rect(r);
                        w.f32(*radius);
                        w.u32(*color);
                    }
                    Op::StrokeRect {
                        r,
                        radius,
                        width,
                        color,
                    } => {
                        w.u8(2);
                        w.rect(r);
                        w.f32(*radius);
                        w.f32(*width);
                        w.u32(*color);
                    }
                    Op::Text {
                        cx,
                        cy,
                        size,
                        max_width,
                        color,
                        bold,
                        left,
                        text,
                    } => {
                        w.u8(3);
                        w.f32(*cx);
                        w.f32(*cy);
                        w.f32(*size);
                        w.f32(*max_width);
                        w.u32(*color);
                        w.u8(*bold as u8 | (*left as u8) << 1);
                        w.str(text);
                    }
                    Op::Path {
                        color,
                        width,
                        round,
                        cmds,
                    } => {
                        w.u8(4);
                        w.u32(*color);
                        w.f32(*width);
                        w.u8(*round as u8);
                        w.u16(cmds.len() as u16);
                        for (c, x, y) in cmds {
                            w.u8(*c);
                            if *c != 2 {
                                w.f32(*x);
                                w.f32(*y);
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
                        w.u8(5);
                        w.f32(*cx);
                        w.f32(*cy);
                        w.f32(*r);
                        w.f32(*width);
                        w.u32(*color);
                    }
                    Op::Line {
                        x1,
                        y1,
                        x2,
                        y2,
                        width,
                        color,
                    } => {
                        w.u8(6);
                        w.f32(*x1);
                        w.f32(*y1);
                        w.f32(*x2);
                        w.f32(*y2);
                        w.f32(*width);
                        w.u32(*color);
                    }
                    Op::ClipPush { r } => {
                        w.u8(7);
                        w.rect(r);
                    }
                    Op::ClipPop => w.u8(8),
                }
            }
        }
        w.0
    }
}

pub fn encode_nodes(nodes: &[Node]) -> Vec<u8> {
    let mut w = W(Vec::new());
    w.u16(nodes.len() as u16);
    for n in nodes {
        w.u32(n.id);
        w.rect(&n.rect);
        w.str(&n.label);
    }
    w.0
}

// ---------------------------------------------------------------------------- reading

struct R<'a> {
    b: &'a [u8],
    at: usize,
}

impl R<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at + n)?;
        self.at += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn rect(&mut self) -> Option<[f32; 4]> {
        Some([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }
    fn str(&mut self) -> Option<String> {
        let n = self.u16()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
}

impl Frame {
    /// Reads a frame back (tests, the desktop renderer). None if it is malformed.
    pub fn parse(bytes: &[u8]) -> Option<Frame> {
        let mut r = R { b: bytes, at: 0 };
        if r.u32()? != MAGIC || r.u16()? != VERSION {
            return None;
        }
        let flags = r.u16()?;
        let wake_at = r.i64()?;
        let mut f = Frame {
            flags,
            wake_at,
            ..Default::default()
        };
        for _ in 0..r.u16()? {
            let a = match r.u8()? {
                1 => Action::Commit(r.str()?),
                2 => Action::Composing(r.str()?),
                3 => Action::FinishComposing,
                4 => Action::DeleteBefore(r.u16()?),
                5 => Action::Key(r.u16()?),
                6 => Action::EditorAction(r.u16()?),
                7 => Action::Backspace,
                8 => Action::Haptic(r.u8()?),
                9 => Action::ImePicker,
                10 => Action::OpenSettings,
                11 => Action::Hide,
                12 => Action::LoadDictionary,
                13 => Action::Save,
                20 => Action::QueryTextBefore {
                    id: r.u8()?,
                    n: r.u16()?,
                },
                21 => Action::QueryCaps { id: r.u8()? },
                22 => Action::QueryClipboard { id: r.u8()? },
                23 => Action::VoiceStart,
                24 => Action::VoiceStop,
                25 => Action::KeyShift(r.u16()?),
                26 => Action::Sound(r.u8()?),
                27 => Action::Edit(r.u8()?),
                _ => return None,
            };
            f.actions.push(a);
        }
        if flags & F_LAYOUT != 0 {
            let mut l = Layout {
                form: r.u8()?,
                width: r.f32()?,
                height: r.f32()?,
                x: r.f32()?,
                y: r.f32()?,
                full_window: r.u8()? != 0,
                touch: r.rect()?,
                bar_top: r.f32()?,
                bar_height: r.f32()?,
                ..Default::default()
            };
            for _ in 0..r.u8()? {
                l.bar_spans.push((r.f32()?, r.f32()?));
            }
            l.keys_top = r.f32()?;
            l.keys_bottom = r.f32()?;
            l.background = r.u32()?;
            f.layout = Some(l);
        }
        if flags & F_BAR != 0 {
            let mode = r.u8()?;
            let bits = r.u8()?;
            let mut b = Bar {
                mode,
                corrected: bits & 1 != 0,
                expandable: bits & 2 != 0,
                expanded: bits & 4 != 0,
                clipboard: bits & 8 != 0,
                menu: bits & 16 != 0,
                ..Default::default()
            };
            for _ in 0..r.u16()? {
                b.items.push(r.str()?);
            }
            for _ in 0..r.u8()? {
                b.tools.push(r.u8()?);
            }
            f.bar = Some(b);
        }
        if flags & F_REDRAW != 0 {
            for _ in 0..r.u8()? {
                f.palette.push(r.u32()?);
            }
            for _ in 0..r.u32()? {
                let op = match r.u8()? {
                    1 => Op::FillRect {
                        r: r.rect()?,
                        radius: r.f32()?,
                        color: r.u32()?,
                    },
                    2 => Op::StrokeRect {
                        r: r.rect()?,
                        radius: r.f32()?,
                        width: r.f32()?,
                        color: r.u32()?,
                    },
                    3 => Op::Text {
                        cx: r.f32()?,
                        cy: r.f32()?,
                        size: r.f32()?,
                        max_width: r.f32()?,
                        color: r.u32()?,
                        bold: false,
                        left: false,
                        text: String::new(),
                    }
                    .with_style(r.u8()?, r.str()?),
                    4 => {
                        let color = r.u32()?;
                        let width = r.f32()?;
                        let round = r.u8()? != 0;
                        let mut cmds = Vec::new();
                        for _ in 0..r.u16()? {
                            let c = r.u8()?;
                            if c == 2 {
                                cmds.push((2, 0.0, 0.0));
                            } else {
                                cmds.push((c, r.f32()?, r.f32()?));
                            }
                        }
                        Op::Path {
                            color,
                            width,
                            round,
                            cmds,
                        }
                    }
                    5 => Op::Circle {
                        cx: r.f32()?,
                        cy: r.f32()?,
                        r: r.f32()?,
                        width: r.f32()?,
                        color: r.u32()?,
                    },
                    6 => Op::Line {
                        x1: r.f32()?,
                        y1: r.f32()?,
                        x2: r.f32()?,
                        y2: r.f32()?,
                        width: r.f32()?,
                        color: r.u32()?,
                    },
                    7 => Op::ClipPush { r: r.rect()? },
                    8 => Op::ClipPop,
                    _ => return None,
                };
                f.ops.push(op);
            }
        }
        (r.at == bytes.len()).then_some(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let f = Frame {
            flags: F_NODES,
            wake_at: 1234,
            actions: vec![
                Action::Composing("ni hao".into()),
                Action::Commit("你好".into()),
                Action::DeleteBefore(2),
                Action::QueryTextBefore { id: 1, n: 2 },
                Action::VoiceStart,
                Action::VoiceStop,
                Action::KeyShift(21),
                Action::Sound(2),
                Action::Edit(EDIT_REDO),
            ],
            layout: Some(Layout {
                form: 1,
                width: 100.0,
                bar_spans: vec![(0.0, 40.0), (60.0, 100.0)],
                background: 0xFFFBFAF7,
                ..Default::default()
            }),
            bar: Some(Bar {
                mode: BAR_CANDIDATES,
                corrected: true,
                expandable: true,
                expanded: false,
                clipboard: true,
                menu: true,
                items: vec!["你好".into(), "拟好".into()],
                tools: vec![],
            }),
            palette: vec![1, 2, 3],
            ops: vec![
                Op::FillRect {
                    r: [0.0, 1.0, 2.0, 3.0],
                    radius: 4.0,
                    color: 5,
                },
                Op::Text {
                    cx: 1.0,
                    cy: 2.0,
                    size: 3.0,
                    max_width: 4.0,
                    color: 5,
                    bold: true,
                    left: true,
                    text: "q".into(),
                },
                Op::Path {
                    color: 1,
                    width: 0.0,
                    round: true,
                    cmds: vec![(0, 1.0, 2.0), (1, 3.0, 4.0), (2, 0.0, 0.0)],
                },
                Op::ClipPush { r: [0.0; 4] },
                Op::ClipPop,
            ],
        };
        let back = Frame::parse(&f.encode()).unwrap();
        assert_eq!(back.flags, F_NODES | F_LAYOUT | F_BAR | F_REDRAW);
        assert_eq!(back.actions, f.actions);
        assert_eq!(back.layout, f.layout);
        assert_eq!(back.bar, f.bar);
        assert_eq!(back.ops, f.ops);
    }
}
