//! The clipboard panel: what is on the clipboard now, and the last few texts that arrived from the
//! user's other devices through FreeDrop.
//!
//! Privacy (docs/IME-DESIGN.md, section 7):
//!  - Nothing here is ever written to disk. The recent list lives in the keyboard process's memory,
//!    holds at most [`MAX_RECENT`] texts, forgets each after [`TTL_MS`], and is gone when the
//!    process ends or the user clears it.
//!  - The current clipboard is read only when the user opens the panel, and not kept afterwards
//!    beyond what the system clipboard itself holds.
//!  - Content marked sensitive (password managers set `ClipDescription.EXTRA_IS_SENSITIVE`) is
//!    shown masked; it is never added to the recent list. Password fields get no panel.

use crate::layout::Rect;

pub const MAX_RECENT: usize = 5;
pub const TTL_MS: i64 = 60 * 60 * 1000;
/// Longer texts are not offered (they would not fit a preview, and are rarely meant to be typed).
pub const MAX_CHARS: usize = 20_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub text: String,
    pub sensitive: bool,
    /// Arrived from another device (FreeDrop wrote it to the clipboard).
    pub remote: bool,
    /// Uptime ms when it was seen.
    pub at: i64,
}

#[derive(Debug, Default)]
pub struct Clips {
    pub current: Option<Item>,
    /// Newest first.
    pub recent: Vec<Item>,
}

fn usable(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= MAX_CHARS
}

impl Clips {
    /// A text from another device was put on the clipboard.
    pub fn synced(&mut self, text: &str, now: i64) {
        if !usable(text) {
            return;
        }
        self.recent.retain(|i| i.text != text);
        self.recent.insert(
            0,
            Item {
                text: text.to_string(),
                sensitive: false,
                remote: true,
                at: now,
            },
        );
        self.recent.truncate(MAX_RECENT);
    }

    /// The clipboard as read when the panel opened.
    pub fn set_current(&mut self, text: Option<&str>, sensitive: bool, now: i64) {
        self.current = text.filter(|t| usable(t)).map(|t| Item {
            text: t.to_string(),
            sensitive,
            remote: false,
            at: now,
        });
    }

    pub fn expire(&mut self, now: i64) {
        self.recent.retain(|i| now - i.at < TTL_MS);
    }

    pub fn clear(&mut self) {
        self.recent.clear();
        self.current = None;
    }

    /// What the panel lists: the current clipboard first (unless it is the newest synced text,
    /// which then stands for it), then the synced texts.
    pub fn shown(&self) -> Vec<&Item> {
        let mut out: Vec<&Item> = Vec::new();
        if let Some(c) = &self.current
            && !self.recent.iter().any(|r| r.text == c.text)
        {
            out.push(c);
        }
        out.extend(self.recent.iter());
        out
    }
}

/// A target in the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// The n-th shown item.
    Item(usize),
    Clear,
    Back,
}

/// Lays the panel out in `area` (the key area): item rows from the top, as many as fit, and a
/// footer with "clear" and "back to the keyboard".
pub fn rows(area: Rect, items: usize, dp: f32) -> Vec<(Rect, Row)> {
    let gap = 6.0 * dp;
    let row_h = 52.0 * dp;
    let foot_h = 40.0 * dp;
    let foot_t = area.b - foot_h;
    let mut out = Vec::new();
    let mut top = area.t + gap;
    for i in 0..items {
        if top + row_h > foot_t - gap {
            break;
        }
        out.push((Rect::new(area.l, top, area.r, top + row_h), Row::Item(i)));
        top += row_h + gap;
    }
    let mid = (area.l + area.r) / 2.0;
    out.push((
        Rect::new(area.l, foot_t, mid - gap / 2.0, area.b),
        Row::Clear,
    ));
    out.push((
        Rect::new(mid + gap / 2.0, foot_t, area.r, area.b),
        Row::Back,
    ));
    out
}

/// One line of `text` that fits about `max_em` ems (CJK characters count one, others about half).
pub fn preview(text: &str, max_em: f32) -> String {
    let mut out = String::new();
    let mut width = 0.0;
    let mut space = false;
    for c in text.trim().chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
            width += 0.3;
        }
        space = false;
        let w = if c.is_ascii() { 0.55 } else { 1.0 };
        if width + w > max_em - 1.0 {
            out.push('…');
            return out;
        }
        out.push(c);
        width += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_is_short_and_forgets() {
        let mut c = Clips::default();
        for i in 0..8 {
            c.synced(&format!("t{i}"), i * 1000);
        }
        assert_eq!(c.recent.len(), MAX_RECENT);
        assert_eq!(c.recent[0].text, "t7");
        c.synced("t5", 9000);
        assert_eq!(c.recent[0].text, "t5");
        assert_eq!(c.recent.len(), MAX_RECENT);
        c.expire(7000 + TTL_MS);
        assert_eq!(c.recent.len(), 1);
        c.synced("   ", 1);
        assert_eq!(c.recent.len(), 1);
    }

    #[test]
    fn current_is_not_listed_twice() {
        let mut c = Clips::default();
        c.synced("hello", 0);
        c.set_current(Some("hello"), false, 1);
        assert_eq!(c.shown().len(), 1);
        assert!(c.shown()[0].remote);
        c.set_current(Some("local"), true, 2);
        assert_eq!(c.shown()[0].text, "local");
        assert!(c.shown()[0].sensitive);
    }

    #[test]
    fn rows_fit_the_area() {
        let r = rows(Rect::new(0.0, 0.0, 1000.0, 700.0), 5, 3.0);
        let items = r.iter().filter(|x| matches!(x.1, Row::Item(_))).count();
        assert!((2..5).contains(&items));
        assert!(r.iter().all(|x| x.0.b <= 700.0));
        assert_eq!(r.last().unwrap().1, Row::Back);
    }

    #[test]
    fn previews_are_one_short_line() {
        assert_eq!(preview("a\n\n  b", 10.0), "a b");
        let p = preview("这是一段很长很长很长的文字", 6.0);
        assert!(p.ends_with('…') && p.chars().count() <= 6);
    }
}
