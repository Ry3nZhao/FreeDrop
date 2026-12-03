//! What the keyboard learns on this device: how often the user picked a word for a reading, and
//! which word followed which. Nothing else (no sentences, times or apps). Stored as a small text
//! file next to the dictionary; readings are stored as spelled syllables so that the file survives
//! a dictionary update.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::syllables::{SylId, Syllables};

/// Most words kept; the least used are dropped beyond this.
const MAX_WORDS: usize = 20_000;
const MAX_PAIRS: usize = 20_000;
const MAX_TEXT_CHARS: usize = 16;

#[derive(Default)]
pub struct UserDict {
    /// reading → (text, count)
    words: HashMap<Vec<SylId>, Vec<(String, u32)>>,
    /// first syllable → readings that start with it
    by_first: HashMap<SylId, Vec<Vec<SylId>>>,
    /// previous text → (next text, count)
    pairs: HashMap<String, Vec<(String, u32)>>,
    path: Option<PathBuf>,
    dirty: bool,
}

impl UserDict {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads `path` if it exists (a missing or unreadable file is an empty dictionary).
    pub fn load(path: &Path, syl: &Syllables) -> Self {
        let mut d = UserDict {
            path: Some(path.to_path_buf()),
            ..Default::default()
        };
        let Ok(text) = fs::read_to_string(path) else {
            return d;
        };
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["w", count, text, reading] => {
                    if let (Ok(n), Some(r)) = (count.parse::<u32>(), syl.parse_reading(reading)) {
                        d.add_word(r, text, n);
                    }
                }
                ["p", count, a, b] => {
                    if let Ok(n) = count.parse::<u32>() {
                        d.add_pair(a, b, n);
                    }
                }
                _ => {}
            }
        }
        d.dirty = false;
        d
    }

    fn add_word(&mut self, reading: Vec<SylId>, text: &str, n: u32) {
        if reading.is_empty() || text.is_empty() || text.contains(['\t', '\n']) {
            return;
        }
        let list = self.words.entry(reading.clone()).or_default();
        if list.is_empty() {
            self.by_first.entry(reading[0]).or_default().push(reading);
        }
        match list.iter_mut().find(|e| e.0 == text) {
            Some(e) => e.1 = e.1.saturating_add(n),
            None => list.push((text.to_string(), n)),
        }
        list.sort_by_key(|a| std::cmp::Reverse(a.1));
        self.dirty = true;
    }

    fn add_pair(&mut self, a: &str, b: &str, n: u32) {
        if a.is_empty() || b.is_empty() || a.contains(['\t', '\n']) || b.contains(['\t', '\n']) {
            return;
        }
        let list = self.pairs.entry(a.to_string()).or_default();
        match list.iter_mut().find(|e| e.0 == b) {
            Some(e) => e.1 = e.1.saturating_add(n),
            None => list.push((b.to_string(), n)),
        }
        list.sort_by_key(|x| std::cmp::Reverse(x.1));
        list.truncate(8);
        self.dirty = true;
    }

    /// The user picked `text` for `reading`.
    pub fn learn(&mut self, reading: Vec<SylId>, text: &str) {
        if text.chars().count() > MAX_TEXT_CHARS || reading.len() != text.chars().count() {
            return;
        }
        self.add_word(reading, text, 1);
        self.trim();
    }

    /// `b` was entered right after `a`.
    pub fn learn_pair(&mut self, a: &str, b: &str) {
        if a.chars().count() > MAX_TEXT_CHARS || b.chars().count() > MAX_TEXT_CHARS {
            return;
        }
        self.add_pair(a, b, 1);
        self.trim();
    }

    fn trim(&mut self) {
        let n: usize = self.words.values().map(Vec::len).sum();
        if n > MAX_WORDS {
            // Drop everything used once; then halve the remaining counts' influence.
            for list in self.words.values_mut() {
                list.retain(|e| e.1 > 1);
                for e in list.iter_mut() {
                    e.1 /= 2;
                }
            }
            self.words.retain(|_, l| !l.is_empty());
            self.rebuild_index();
        }
        if self.pairs.len() > MAX_PAIRS {
            self.pairs.retain(|_, l| l.iter().any(|e| e.1 > 1));
        }
    }

    fn rebuild_index(&mut self) {
        self.by_first.clear();
        for r in self.words.keys() {
            self.by_first.entry(r[0]).or_default().push(r.clone());
        }
    }

    pub fn words_for(&self, reading: &[SylId]) -> &[(String, u32)] {
        self.words.get(reading).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Readings that start with syllable `s`.
    pub fn starting_with(&self, s: SylId) -> &[Vec<SylId>] {
        self.by_first.get(&s).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn followers(&self, a: &str) -> &[(String, u32)] {
        self.pairs.get(a).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn len(&self) -> usize {
        self.words.values().map(Vec::len).sum::<usize>() + self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forgets everything and deletes the file.
    pub fn clear(&mut self) -> io::Result<()> {
        self.words.clear();
        self.by_first.clear();
        self.pairs.clear();
        self.dirty = false;
        if let Some(p) = &self.path {
            match fs::remove_file(p) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Writes the file if anything changed (to a temporary file, then renamed over it).
    pub fn save(&mut self, syl: &Syllables) -> io::Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        let tmp = path.with_extension("tmp");
        {
            let mut f = io::BufWriter::new(fs::File::create(&tmp)?);
            for (reading, list) in &self.words {
                let r = syl.format_reading(reading);
                for (text, n) in list {
                    writeln!(f, "w\t{n}\t{text}\t{r}")?;
                }
            }
            for (a, list) in &self.pairs {
                for (b, n) in list {
                    writeln!(f, "p\t{n}\t{a}\t{b}")?;
                }
            }
            f.flush()?;
        }
        fs::rename(&tmp, &path)?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syl() -> Syllables {
        let names: Vec<String> = ["bei", "da", "jing", "xue"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        Syllables::new(names, vec![1.0; 4])
    }

    #[test]
    fn learns_saves_and_clears() {
        let dir = std::env::temp_dir().join(format!("freedrop-ime-user-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user.txt");
        let s = syl();
        let mut d = UserDict::load(&path, &s);
        assert!(d.is_empty());
        let r = s.parse_reading("bei jing").unwrap();
        d.learn(r.clone(), "北京");
        d.learn(r.clone(), "北京");
        d.learn(r.clone(), "背景");
        d.learn(s.parse_reading("da").unwrap(), "大学"); // length mismatch: ignored
        d.learn_pair("北京", "大学");
        d.save(&s).unwrap();

        let d2 = UserDict::load(&path, &s);
        assert_eq!(
            d2.words_for(&r),
            [("北京".to_string(), 2), ("背景".to_string(), 1)]
        );
        assert_eq!(d2.starting_with(r[0]).len(), 1);
        assert_eq!(d2.followers("北京")[0].0, "大学");
        assert!(d2.words_for(&s.parse_reading("da").unwrap()).is_empty());

        let mut d2 = d2;
        d2.clear().unwrap();
        assert!(!path.exists());
        assert!(UserDict::load(&path, &s).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
