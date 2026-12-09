//! What a long press offers (docs/IME-IOS-PARITY.md, section 1): a row of variants, the first one
//! chosen until the finger slides to another. The key's own long-press character (a digit on the
//! top row, the full stop on the comma key) comes first, so "hold, let go" types what it always did.

use crate::layout::{Key, KeyKind};

/// Letters with marks, as offered on the letter's key.
fn accents(c: u8) -> &'static [&'static str] {
    match c {
        b'a' => &["à", "á", "â", "ä", "æ", "ã", "å", "ā"],
        b'c' => &["ç", "ć", "č"],
        b'e' => &["è", "é", "ê", "ë", "ē", "ė", "ę"],
        b'i' => &["ì", "í", "î", "ï", "ī", "į"],
        b'l' => &["ł"],
        b'n' => &["ñ", "ń"],
        b'o' => &["ò", "ó", "ô", "ö", "õ", "ø", "œ", "ō"],
        b's' => &["ß", "ś", "š"],
        b'u' => &["ù", "ú", "û", "ü", "ū"],
        b'v' => &["ü"],
        b'y' => &["ÿ"],
        b'z' => &["ž", "ź", "ż"],
        _ => &[],
    }
}

/// Related characters for keys of the symbol pages and the comma key.
fn related(s: &str) -> &'static [&'static str] {
    match s {
        "，" | "。" => &["。", "，", "？", "！", "、", "…"],
        "," | "." => &[".", ",", "?", "!", "'", "\""],
        "-" => &["–", "—", "•"],
        "/" => &["\\"],
        "$" | "¥" => &["¢", "£", "€", "¥", "₩"],
        "&" => &["§"],
        "\"" => &["“", "”", "„", "«", "»"],
        "“" | "”" => &["“", "”", "「", "」", "『", "』"],
        "'" => &["‘", "’", "`"],
        "?" => &["¿"],
        "!" => &["¡"],
        "0" => &["°"],
        "%" => &["‰"],
        "（" | "）" => &["（", "）", "【", "】", "《", "》"],
        _ => &[],
    }
}

/// The row a long press on `key` shows; empty when the key has none.
pub fn variants(key: &Key) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    };
    if let Some(alt) = &key.spec.alt {
        add(alt);
    }
    match key.kind() {
        KeyKind::Letter => {
            if let Some(c) = key.letter() {
                for a in accents(c) {
                    add(a);
                }
            }
        }
        KeyKind::Char => {
            // Without a long-press character of its own, the key's character comes first.
            if key.spec.alt.is_none() {
                add(key.text());
            }
            for r in related(key.text()) {
                add(r);
            }
            if key.spec.alt.is_none() && out.len() == 1 {
                return Vec::new();
            }
        }
        _ => return Vec::new(),
    }
    out
}

/// What flicking `key` down types on large screens (docs/IME-IOS-PARITY.md, section 6): the
/// digit or symbol iPad-style keyboards print above the letter.
pub fn flick(key: &Key, chinese: bool) -> Option<&'static str> {
    let t = key.text();
    let s = match (t, chinese) {
        ("q", _) => "1",
        ("w", _) => "2",
        ("e", _) => "3",
        ("r", _) => "4",
        ("t", _) => "5",
        ("y", _) => "6",
        ("u", _) => "7",
        ("i", _) => "8",
        ("o", _) => "9",
        ("p", _) => "0",
        ("a", _) => "@",
        ("s", _) => "#",
        ("d", false) => "$",
        ("d", true) => "¥",
        ("f", _) => "&",
        ("g", _) => "*",
        ("h", false) => "(",
        ("h", true) => "（",
        ("j", false) => ")",
        ("j", true) => "）",
        ("k", false) => "'",
        ("k", true) => "‘",
        ("l", false) => "\"",
        ("l", true) => "“",
        ("z", _) => "%",
        ("x", _) => "-",
        ("c", _) => "+",
        ("v", _) => "=",
        ("b", _) => "/",
        ("n", false) => ";",
        ("n", true) => "；",
        ("m", false) => ":",
        ("m", true) => "：",
        (",", _) => "!",
        ("，", _) => "！",
        _ => return None,
    };
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Page, PlanInput, plan};

    fn key(page: Page, chinese: bool, text: &str) -> Key {
        let mut i = PlanInput::new(1080.0, 2400.0, 3.0);
        i.page = page;
        i.chinese = chinese;
        plan(&i)
            .keys
            .into_iter()
            .find(|k| k.text() == text)
            .unwrap()
    }

    #[test]
    fn digit_first_then_accents() {
        let e = variants(&key(Page::Letters, false, "e"));
        assert_eq!(e[0], "3");
        assert!(e.contains(&"é".to_string()));
        assert_eq!(variants(&key(Page::Letters, false, "q")), vec!["1"]);
        assert!(variants(&key(Page::Letters, false, "k")).is_empty());
        assert_eq!(variants(&key(Page::Letters, false, "n")), vec!["ñ", "ń"]);
    }

    #[test]
    fn comma_key_keeps_its_full_stop_first() {
        let c = variants(&key(Page::Letters, true, "，"));
        assert_eq!(c[0], "。");
        assert!(c.contains(&"？".to_string()));
        let e = variants(&key(Page::Letters, false, ","));
        assert_eq!(&e[..2], &[".", ","]);
        let dash = variants(&key(Page::Symbols, false, "-"));
        assert_eq!(dash, vec!["-", "–", "—", "•"]);
        assert!(variants(&key(Page::Symbols, false, "@")).is_empty());
    }

    #[test]
    fn flicks_type_the_symbol_above() {
        assert_eq!(flick(&key(Page::Letters, false, "q"), false), Some("1"));
        assert_eq!(flick(&key(Page::Letters, true, "m"), true), Some("："));
        assert_eq!(flick(&key(Page::Letters, false, ","), false), Some("!"));
        assert_eq!(flick(&key(Page::Symbols, false, "@"), false), None);
    }
}
