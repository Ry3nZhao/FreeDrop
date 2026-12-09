//! Fuzzy pinyin (模糊拼音): pairs of sounds the user does not tell apart, such as `z`/`zh` or
//! `in`/`ing`. With a pair turned on, a typed syllable also reads as its partner (`zi` as `zhi`),
//! at a small extra cost, so the exact reading still comes first when both are words. The typed
//! spelling need not be pinyin itself (`din` for `ding`).

use std::collections::{HashMap, HashSet};

use crate::syllables::{SylId, Syllables};

/// One pair, as the settings name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rule {
    ZZh,
    CCh,
    SSh,
    NL,
    FH,
    RL,
    AnAng,
    EnEng,
    InIng,
    IanIang,
    UanUang,
}

impl Rule {
    pub const ALL: [Rule; 11] = [
        Rule::ZZh,
        Rule::CCh,
        Rule::SSh,
        Rule::NL,
        Rule::FH,
        Rule::RL,
        Rule::AnAng,
        Rule::EnEng,
        Rule::InIng,
        Rule::IanIang,
        Rule::UanUang,
    ];

    /// The name in `config.json` (`"z-zh"`).
    pub fn name(self) -> &'static str {
        match self {
            Rule::ZZh => "z-zh",
            Rule::CCh => "c-ch",
            Rule::SSh => "s-sh",
            Rule::NL => "n-l",
            Rule::FH => "f-h",
            Rule::RL => "r-l",
            Rule::AnAng => "an-ang",
            Rule::EnEng => "en-eng",
            Rule::InIng => "in-ing",
            Rule::IanIang => "ian-iang",
            Rule::UanUang => "uan-uang",
        }
    }

    pub fn from_name(s: &str) -> Option<Rule> {
        Rule::ALL.into_iter().find(|r| r.name() == s)
    }

    /// The two spellings of the pair, and whether it pairs initials (else finals).
    fn sides(self) -> (&'static str, &'static str, bool) {
        match self {
            Rule::ZZh => ("z", "zh", true),
            Rule::CCh => ("c", "ch", true),
            Rule::SSh => ("s", "sh", true),
            Rule::NL => ("n", "l", true),
            Rule::FH => ("f", "h", true),
            Rule::RL => ("r", "l", true),
            Rule::AnAng => ("an", "ang", false),
            Rule::EnEng => ("en", "eng", false),
            Rule::InIng => ("in", "ing", false),
            Rule::IanIang => ("ian", "iang", false),
            Rule::UanUang => ("uan", "uang", false),
        }
    }
}

const INITIALS: [&str; 23] = [
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r",
    "z", "c", "s", "y", "w",
];

fn split(name: &str) -> (&str, &str) {
    INITIALS
        .iter()
        .find(|i| name.starts_with(**i) && name.len() > i.len())
        .map_or(("", name), |i| name.split_at(i.len()))
}

/// For each spelling, the syllables (other than itself) it may stand for.
#[derive(Debug, Clone, Default)]
pub struct Fuzzy {
    spell: HashMap<String, Vec<SylId>>,
    /// Every prefix of those spellings, so the reader keeps going through `fon` to `fong`.
    prefixes: HashSet<String>,
}

impl Fuzzy {
    pub fn new(syl: &Syllables, rules: &[Rule]) -> Fuzzy {
        let mut f = Fuzzy::default();
        if rules.is_empty() {
            return f;
        }
        for (id, name) in syl.names().iter().enumerate() {
            let (init, fin) = split(name);
            let mut inits = vec![init.to_string()];
            let mut fins = vec![fin.to_string()];
            for r in rules {
                let (a, b, initial) = r.sides();
                if initial {
                    if init == a {
                        inits.push(b.to_string());
                    } else if init == b {
                        inits.push(a.to_string());
                    }
                    continue;
                }
                // `yan`/`yang` and `wan`/`wang` are spellings of ian/iang and uan/uang.
                let fin_as = match (init, fin) {
                    ("y", "an" | "ang") => format!("i{fin}"),
                    ("w", "an" | "ang") => format!("u{fin}"),
                    _ => fin.to_string(),
                };
                let other = if fin_as == a {
                    b
                } else if fin_as == b {
                    a
                } else {
                    continue;
                };
                fins.push(match init {
                    "y" | "w" => other[1..].to_string(),
                    _ => other.to_string(),
                });
            }
            for i in &inits {
                for fi in &fins {
                    let spelling = format!("{i}{fi}");
                    if spelling == *name {
                        continue;
                    }
                    let ids = f.spell.entry(spelling.clone()).or_default();
                    if !ids.contains(&(id as SylId)) {
                        ids.push(id as SylId);
                    }
                    for end in 1..=spelling.len() {
                        f.prefixes.insert(spelling[..end].to_string());
                    }
                }
            }
        }
        f
    }

    /// The syllables a typed `spelling` may also stand for.
    pub fn for_spelling(&self, spelling: &str) -> &[SylId] {
        self.spell.get(spelling).map_or(&[], |v| v.as_slice())
    }

    /// Some fuzzy spelling starts with `prefix`.
    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.prefixes.contains(prefix)
    }

    pub fn is_empty(&self) -> bool {
        self.spell.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Syllables {
        let names = [
            "an", "ang", "lan", "lang", "li", "lin", "ling", "nan", "nang", "ni", "nin", "ning",
            "shi", "si", "wan", "wang", "xian", "xiang", "yan", "yang", "zhang", "zan", "zang",
            "zhan", "zhi", "zi", "fu", "hu",
        ];
        let mut names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        names.sort();
        let freq = vec![1.0; names.len()];
        Syllables::new(names, freq)
    }

    fn names(s: &Syllables, f: &Fuzzy, of: &str) -> Vec<String> {
        let mut v: Vec<String> = f
            .for_spelling(of)
            .iter()
            .map(|&i| s.name(i).to_string())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn pairs_of_initials_and_finals() {
        let s = table();
        let f = Fuzzy::new(&s, &[Rule::ZZh, Rule::AnAng]);
        assert_eq!(names(&s, &f, "zi"), vec!["zhi"]);
        assert_eq!(names(&s, &f, "zhi"), vec!["zi"]);
        // Both at once: zan reads as zang, zhan and zhang.
        assert_eq!(names(&s, &f, "zan"), vec!["zang", "zhan", "zhang"]);
        assert!(f.for_spelling("si").is_empty());
        // A spelling that is not pinyin itself: zhang typed as zang is there anyway, and "zhin"
        // is nothing.
        assert!(f.for_spelling("zhin").is_empty());
        // ian/iang is its own pair, also as yan/yang.
        assert!(f.for_spelling("xian").is_empty());
        let f = Fuzzy::new(&s, &[Rule::IanIang, Rule::UanUang, Rule::NL, Rule::InIng]);
        assert_eq!(names(&s, &f, "xian"), vec!["xiang"]);
        assert_eq!(names(&s, &f, "yan"), vec!["yang"]);
        assert_eq!(names(&s, &f, "wang"), vec!["wan"]);
        assert_eq!(names(&s, &f, "lin"), vec!["ling", "nin", "ning"]);
        assert!(f.has_prefix("xia"));
        let f = Fuzzy::new(&s, &[Rule::FH]);
        assert_eq!(names(&s, &f, "hu"), vec!["fu"]);
        assert_eq!(names(&s, &f, "fu"), vec!["hu"]);
        assert!(Fuzzy::new(&s, &[]).is_empty());
        assert_eq!(Rule::from_name("in-ing"), Some(Rule::InIng));
    }
}
