//! The pinyin syllable inventory of a dictionary.
//!
//! Syllables are numbered in byte order of their spelling, so every set "all syllables that start
//! with this prefix" is a contiguous interval of ids. Tokens of the input (a full syllable, an
//! abbreviation such as `zh`, the unfinished last syllable) are therefore id intervals.

use std::collections::HashMap;

pub type SylId = u16;

#[derive(Debug, Clone)]
pub struct Syllables {
    names: Vec<String>,
    exact: HashMap<String, SylId>,
    /// prefix → inclusive id interval of the syllables that start with it (exact names included).
    prefixes: HashMap<String, (SylId, SylId)>,
    /// Relative frequency of each syllable (sums to 1), from the single characters' weights.
    freq: Vec<f32>,
    /// Relative frequency of each first letter of a syllable, `a`..`z`.
    initial: [f32; 26],
}

impl Syllables {
    /// `names` must be sorted, unique, and lowercase ASCII; `freq` is per name (any scale).
    pub fn new(names: Vec<String>, freq: Vec<f32>) -> Self {
        assert_eq!(names.len(), freq.len());
        debug_assert!(names.windows(2).all(|w| w[0] < w[1]));
        let mut exact = HashMap::new();
        let mut prefixes: HashMap<String, (SylId, SylId)> = HashMap::new();
        for (i, name) in names.iter().enumerate() {
            let id = i as SylId;
            exact.insert(name.clone(), id);
            for end in 1..=name.len() {
                prefixes
                    .entry(name[..end].to_string())
                    .and_modify(|r| r.1 = id)
                    .or_insert((id, id));
            }
        }
        let total: f32 = freq.iter().sum::<f32>().max(f32::MIN_POSITIVE);
        let freq: Vec<f32> = freq.iter().map(|f| f / total).collect();
        let mut initial = [0f32; 26];
        for (name, f) in names.iter().zip(&freq) {
            let c = name.as_bytes()[0];
            if c.is_ascii_lowercase() {
                initial[(c - b'a') as usize] += f;
            }
        }
        Syllables {
            names,
            exact,
            prefixes,
            freq,
            initial,
        }
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn name(&self, id: SylId) -> &str {
        &self.names[id as usize]
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn id(&self, name: &str) -> Option<SylId> {
        self.exact.get(name).copied()
    }

    /// The syllables that start with `prefix`, as an inclusive id interval.
    pub fn with_prefix(&self, prefix: &str) -> Option<(SylId, SylId)> {
        self.prefixes.get(prefix).copied()
    }

    pub fn freq(&self, id: SylId) -> f32 {
        self.freq[id as usize]
    }

    pub fn freqs(&self) -> &[f32] {
        &self.freq
    }

    /// How often a syllable starts with each letter `a`..`z`.
    pub fn initial_freq(&self) -> &[f32; 26] {
        &self.initial
    }

    /// Parses a space separated reading such as `bei jing`.
    pub fn parse_reading(&self, reading: &str) -> Option<Vec<SylId>> {
        reading.split(' ').map(|s| self.id(s)).collect()
    }

    pub fn format_reading(&self, ids: &[SylId]) -> String {
        let mut out = String::new();
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(self.name(*id));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Syllables {
        let names: Vec<String> = ["a", "an", "ang", "zha", "zhang", "zhong", "zi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let n = names.len();
        Syllables::new(names, vec![1.0; n])
    }

    #[test]
    fn prefixes_are_intervals() {
        let s = table();
        assert_eq!(s.with_prefix("a"), Some((0, 2)));
        assert_eq!(s.with_prefix("an"), Some((1, 2)));
        assert_eq!(s.with_prefix("z"), Some((3, 6)));
        assert_eq!(s.with_prefix("zh"), Some((3, 5)));
        assert_eq!(s.with_prefix("zho"), Some((5, 5)));
        assert_eq!(s.with_prefix("b"), None);
        assert_eq!(s.id("zhong"), Some(5));
        assert_eq!(s.parse_reading("zhong a"), Some(vec![5, 0]));
        assert_eq!(s.parse_reading("zhong x"), None);
    }

    #[test]
    fn initial_frequencies() {
        let s = table();
        let i = s.initial_freq();
        assert!((i[0] - 3.0 / 7.0).abs() < 1e-6);
        assert!((i[25] - 4.0 / 7.0).abs() < 1e-6);
    }
}
