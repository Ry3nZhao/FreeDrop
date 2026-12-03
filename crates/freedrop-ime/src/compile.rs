//! Compiles rime-ice dictionary files (`*.dict.yaml`) into the binary format of [`crate::lexicon`].
//!
//! Each data line of a dictionary is `text<TAB>reading<TAB>weight` (reading = syllables separated
//! by spaces). A file may declare other columns (`tencent.dict.yaml` has only `text` and
//! `weight`); such words get a reading derived from the words and characters that do have one.
//! As in Rime, when the same word with the same reading appears again, the first one wins.

use std::collections::HashMap;
use std::io;

use crate::lexicon::LexiconBuilder;
use crate::syllables::SylId;

/// Weight given to lines that have none.
const DEFAULT_WEIGHT: f64 = 1.0;

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub lines: usize,
    pub words: usize,
    pub annotated: usize,
    pub unannotatable: usize,
    pub bad_reading: usize,
}

struct Word {
    text: String,
    reading: Option<Vec<String>>,
    weight: f64,
}

#[derive(Default)]
pub struct Compiler {
    words: Vec<Word>,
    pub stats: Stats,
}

impl Compiler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one dictionary file's contents (in import order: earlier files win on duplicates).
    pub fn add_yaml(&mut self, yaml: &str) -> io::Result<()> {
        let mut columns: Vec<String> = vec!["text".into(), "code".into(), "weight".into()];
        let mut lines = yaml.lines();
        // Header: up to the line "..."; only `columns:` matters.
        let mut in_columns = false;
        let mut declared: Vec<String> = Vec::new();
        let mut saw_end = false;
        for line in lines.by_ref() {
            let line = line.trim_end_matches('\r');
            if line == "..." {
                saw_end = true;
                break;
            }
            let trimmed = line.trim();
            if trimmed.starts_with("columns:") {
                in_columns = true;
                continue;
            }
            if in_columns {
                if let Some(c) = trimmed.strip_prefix("- ") {
                    declared.push(c.trim().to_string());
                    continue;
                }
                in_columns = false;
            }
        }
        if !saw_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "dictionary without a `...` header end",
            ));
        }
        if !declared.is_empty() {
            columns = declared;
        }
        let col = |name: &str| columns.iter().position(|c| c == name);
        let (text_col, code_col, weight_col) = (col("text"), col("code"), col("weight"));
        let Some(text_col) = text_col else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "dictionary without a text column",
            ));
        };
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            self.stats.lines += 1;
            let fields: Vec<&str> = line.split('\t').collect();
            let Some(text) = fields.get(text_col).filter(|t| !t.is_empty()) else {
                continue;
            };
            let reading = code_col
                .and_then(|c| fields.get(c))
                .filter(|c| !c.is_empty())
                .map(|c| c.split(' ').map(str::to_string).collect::<Vec<_>>());
            // Without declared columns a 2-field line is `text code`; the weight is optional.
            let weight = weight_col
                .and_then(|c| fields.get(c))
                .and_then(|w| w.trim().parse::<f64>().ok())
                .unwrap_or(DEFAULT_WEIGHT)
                .max(DEFAULT_WEIGHT);
            self.words.push(Word {
                text: text.to_string(),
                reading,
                weight,
            });
        }
        Ok(())
    }

    /// Builds the binary dictionary.
    pub fn build(mut self) -> io::Result<(Vec<u8>, Stats)> {
        // Syllable inventory: every syllable that occurs in a reading (lowercase letters only).
        let mut names: Vec<String> = self
            .words
            .iter()
            .filter_map(|w| w.reading.as_ref())
            .flatten()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()))
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        let ids: HashMap<&str, SylId> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i as SylId))
            .collect();
        let parse = |r: &[String]| -> Option<Vec<SylId>> {
            r.iter().map(|s| ids.get(s.as_str()).copied()).collect()
        };

        // Readings of known words and characters, for words that come without one.
        let mut best_word: HashMap<&str, (f64, Vec<SylId>)> = HashMap::new();
        let mut freq = vec![0f32; names.len()];
        for w in &self.words {
            let Some(r) = w.reading.as_deref().and_then(parse) else {
                continue;
            };
            if r.len() == 1 && w.text.chars().count() == 1 {
                freq[r[0] as usize] += w.weight as f32;
            }
            if r.len() == w.text.chars().count() {
                let e = best_word
                    .entry(w.text.as_str())
                    .or_insert((f64::MIN, Vec::new()));
                if w.weight > e.0 {
                    *e = (w.weight, r);
                }
            }
        }

        let mut builder = LexiconBuilder::new(names.clone(), freq);
        let mut seen: std::collections::HashSet<(String, Vec<SylId>)> = Default::default();
        let mut stats = std::mem::take(&mut self.stats);
        for w in &self.words {
            let reading = match &w.reading {
                Some(r) => match parse(r) {
                    Some(r) => r,
                    None => {
                        stats.bad_reading += 1;
                        continue;
                    }
                },
                None => match annotate(&w.text, &best_word) {
                    Some(r) => {
                        stats.annotated += 1;
                        r
                    }
                    None => {
                        stats.unannotatable += 1;
                        continue;
                    }
                },
            };
            if !seen.insert((w.text.clone(), reading.clone())) {
                continue;
            }
            builder.add(reading, w.text.clone(), w.weight.ln() as f32);
            stats.words += 1;
        }
        Ok((builder.build()?, stats))
    }
}

/// A reading for `text` from the readings of known words: the segmentation into the fewest known
/// pieces (longest words first), each piece read as that word is.
fn annotate(text: &str, known: &HashMap<&str, (f64, Vec<SylId>)>) -> Option<Vec<SylId>> {
    const MAX_PIECE: usize = 8;
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    // best[i] = (pieces, reading) for chars[..i]
    let mut best: Vec<Option<(usize, Vec<SylId>)>> = vec![None; n + 1];
    best[0] = Some((0, Vec::new()));
    let mut piece = String::new();
    for i in 0..n {
        let Some((pieces, reading)) = best[i].clone() else {
            continue;
        };
        for j in (i + 1)..=(i + MAX_PIECE).min(n) {
            piece.clear();
            piece.extend(&chars[i..j]);
            if let Some((_, r)) = known.get(piece.as_str()) {
                let better = match &best[j] {
                    None => true,
                    Some((p, _)) => pieces + 1 < *p,
                };
                if better {
                    let mut nr = reading.clone();
                    nr.extend_from_slice(r);
                    best[j] = Some((pieces + 1, nr));
                }
            }
        }
    }
    best[n].take().map(|b| b.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexicon::Lexicon;

    const CHARS: &str = "---\nname: chars\n...\n# comment\n中\tzhong\t100\n国\tguo\t90\n人\tren\t80\n行\txing\t70\n行\thang\t20\n银\tyin\t10\n";
    const WORDS: &str =
        "---\nname: words\n...\n中国\tzhong guo\t50\n银行\tyin hang\t40\n中国\tzhong guo\t1\n";
    const NOCODE: &str =
        "---\nname: t\ncolumns:\n  - text\n  - weight\n...\n中国人\t100\n中国银行\t100\n𠀀\t100\n";

    #[test]
    fn compiles_and_annotates() {
        let mut c = Compiler::new();
        c.add_yaml(CHARS).unwrap();
        c.add_yaml(WORDS).unwrap();
        c.add_yaml(NOCODE).unwrap();
        let (bytes, stats) = c.build().unwrap();
        assert_eq!(stats.annotated, 2);
        assert_eq!(stats.unannotatable, 1);
        let lex = Lexicon::from_bytes(bytes).unwrap();
        let syl = lex.syllables().clone();
        assert_eq!(syl.names(), ["guo", "hang", "ren", "xing", "yin", "zhong"]);
        let mut scratch = Vec::new();
        let mut buf = Vec::new();
        // 银行 uses the reading of the word, not the more common reading of 行.
        let key = syl.parse_reading("zhong guo yin hang").unwrap();
        let i = lex.lower_bound(&key, &mut scratch);
        let r = lex.reading(i, &mut buf);
        assert_eq!(buf, key);
        assert_eq!(lex.entries(r, 5)[0].0, "中国银行");
        // The duplicate 中国 kept the first weight.
        let key = syl.parse_reading("zhong guo").unwrap();
        let r = lex.reading(lex.lower_bound(&key, &mut scratch), &mut buf);
        let e = lex.entries(r, 5);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].1, (50f32.ln() * 12.0).round() as u8);
    }

    #[test]
    fn needs_header_end() {
        assert!(Compiler::new().add_yaml("中\tzhong\n").is_err());
    }
}
