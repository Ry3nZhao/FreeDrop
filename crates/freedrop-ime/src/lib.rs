//! The engine of the FreeDrop keyboard (Android): a compact pinyin dictionary compiled from
//! rime-ice, decoding of typed letters into candidates, the probability of each next letter (for
//! the keyboard's dynamic touch areas), spelling correction, prediction after a word is entered,
//! and what the keyboard learns on the device.
//!
//! Nothing here touches the network or logs what is typed.

pub mod compile;
pub mod decoder;
pub mod fuzzy;
pub mod lexicon;
pub mod syllables;
pub mod user;

use std::io;
use std::path::Path;

pub use decoder::{Candidate, Decoded, Decoder, Key};
pub use fuzzy::{Fuzzy, Rule};
pub use lexicon::Lexicon;
pub use user::UserDict;

/// A dictionary (one or more layers) plus the learned words.
pub struct Engine {
    layers: Vec<Lexicon>,
    user: UserDict,
    learning: bool,
    fuzzy: Fuzzy,
}

fn mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "dictionary layers do not belong together",
    )
}

/// Opens dictionary layers and checks that they belong to one dictionary (same syllables, same
/// ln Z). An empty list is an error.
pub fn open_layers(paths: &[&Path]) -> io::Result<Vec<Lexicon>> {
    let mut layers = Vec::with_capacity(paths.len());
    for p in paths {
        let lex = Lexicon::open(p)?;
        if let Some(first) = layers.first() {
            let first: &Lexicon = first;
            if first.syllables().names() != lex.syllables().names() || first.lnz() != lex.lnz() {
                return Err(mismatch());
            }
        }
        layers.push(lex);
    }
    if layers.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no dictionary"));
    }
    Ok(layers)
}

impl Engine {
    /// Opens a compiled dictionary and the learned-words file (created when first saved).
    pub fn open(dict: &Path, user: Option<&Path>) -> io::Result<Self> {
        Self::open_layers(&[dict], user)
    }

    /// Opens the layers of a dictionary (first the base, then each addition) and the learned
    /// words.
    pub fn open_layers(dicts: &[&Path], user: Option<&Path>) -> io::Result<Self> {
        let layers = open_layers(dicts)?;
        let user = match user {
            Some(p) => UserDict::load(p, layers[0].syllables()),
            None => UserDict::new(),
        };
        Ok(Engine {
            layers,
            user,
            learning: true,
            fuzzy: Fuzzy::default(),
        })
    }

    pub fn from_parts(lex: Lexicon, user: UserDict) -> Self {
        Engine {
            layers: vec![lex],
            user,
            learning: true,
            fuzzy: Fuzzy::default(),
        }
    }

    /// An engine over dictionary layers that are already open.
    pub fn from_layers(layers: Vec<Lexicon>, user: UserDict) -> Self {
        assert!(!layers.is_empty(), "an engine needs a dictionary");
        Engine {
            layers,
            user,
            learning: true,
            fuzzy: Fuzzy::default(),
        }
    }

    /// Switches to other layers of the same dictionary (another size), keeping what was learned.
    pub fn set_layers(&mut self, layers: Vec<Lexicon>) -> io::Result<()> {
        let same = layers
            .first()
            .is_some_and(|l| l.syllables().names() == self.layers[0].syllables().names());
        if !same {
            return Err(mismatch());
        }
        self.layers = layers;
        Ok(())
    }

    /// The first (base) layer.
    pub fn lexicon(&self) -> &Lexicon {
        &self.layers[0]
    }

    pub fn layers(&self) -> &[Lexicon] {
        &self.layers
    }

    fn decoder(&self) -> Decoder<'_> {
        let mut d = Decoder::new(
            &self.layers,
            if self.learning {
                Some(&self.user)
            } else {
                None
            },
        );
        if !self.fuzzy.is_empty() {
            d.fuzzy = Some(&self.fuzzy);
        }
        d
    }

    /// Turns on these fuzzy pinyin pairs (and off the others).
    pub fn set_fuzzy(&mut self, rules: &[Rule]) {
        self.fuzzy = Fuzzy::new(self.layers[0].syllables(), rules);
    }

    pub fn decode(&self, keys: &[Key]) -> Decoded {
        self.decoder().decode(keys)
    }

    pub fn next_letters(&self, letters: &[u8]) -> [f32; 26] {
        self.decoder().next_letters(letters)
    }

    pub fn predict(&self, prev: &str, max: usize) -> Vec<String> {
        self.decoder().predict(prev, max)
    }

    /// Predictions with scores (see `Decoder::predict_scored`).
    pub fn predict_scored(&self, prev: &str, max: usize) -> Vec<(String, u32)> {
        self.decoder().predict_scored(prev, max)
    }

    /// Whether learned words are used and new ones recorded.
    pub fn set_learning(&mut self, on: bool) {
        self.learning = on;
    }

    /// Records that `text` was picked for `reading` (space separated syllables).
    pub fn learn(&mut self, text: &str, reading: &str) {
        if !self.learning {
            return;
        }
        if let Some(r) = self.layers[0].syllables().parse_reading(reading) {
            self.user.learn(r, text);
        }
    }

    pub fn learn_pair(&mut self, a: &str, b: &str) {
        if self.learning {
            self.user.learn_pair(a, b);
        }
    }

    pub fn clear_learned(&mut self) -> io::Result<()> {
        self.user.clear()
    }

    pub fn save(&mut self) -> io::Result<()> {
        self.user.save(self.layers[0].syllables())
    }

    pub fn format_reading(&self, reading: &[syllables::SylId]) -> String {
        self.layers[0].syllables().format_reading(reading)
    }
}
