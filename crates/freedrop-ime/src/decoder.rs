//! From typed letters to candidates.
//!
//! 1. **Tokens.** Every substring that can be read as pinyin becomes a token: a full syllable, an
//!    abbreviation (one letter, or `zh`/`ch`/`sh`, standing for any syllable that starts with it),
//!    or the unfinished last syllable. A token is an interval of syllable ids (see
//!    [`crate::syllables`]). An apostrophe forces a syllable boundary.
//! 2. **Edges.** From every start position, a depth-first walk over tokens narrows the range of
//!    dictionary readings one syllable at a time; whenever a reading ends exactly there, that span
//!    of letters can be that word. The cost of an edge is the word's negative log probability plus
//!    penalties for abbreviated or unfinished syllables. Words the user has learned add edges too.
//! 3. **Sentence.** The cheapest path of edges over all letters (a unigram model).
//! 4. **Candidates.** The sentence, then the words that start at the first letter: longer spans
//!    first, cheaper first within one span.
//!
//! [`Decoder::decode`] also tries corrected spellings: other keys near each touch (from the
//! keyboard's touch model), two neighbouring letters swapped, an extra letter. A correction is
//! offered first only when it reads much better than what was typed.

use std::collections::HashSet;

use crate::fuzzy::Fuzzy;
use crate::lexicon::{Lexicon, Q_SCALE};
use crate::syllables::{SylId, Syllables};
use crate::user::UserDict;
/// Base score of a prediction the user has typed before (see [`Decoder::predict_scored`]).
pub const LEARNED: u32 = 1000;

/// Extra cost of an abbreviated syllable (`b` for `bei`).
const C_ABBR: f32 = 3.0;
/// Extra cost of the unfinished last syllable.
const C_PARTIAL: f32 = 1.5;
/// Extra cost of a syllable read through a fuzzy pair (`zi` as `zhi`).
const C_FUZZY: f32 = 2.0;
/// Cost of a letter that cannot be read as pinyin at all.
const C_RAW: f32 = 40.0;
/// Extra cost of every word in a sentence, on top of its own cost (favours longer words).
const C_WORD: f32 = 1.0;
/// Deepest word, in syllables.
const MAX_DEPTH: usize = 10;
/// Work limit for the walk from one start position.
const MAX_STEPS: usize = 30_000;
/// Edges kept per (start, end) span.
const MAX_EDGES_PER_SPAN: usize = 48;
/// Most candidates returned.
const MAX_CANDIDATES: usize = 300;
/// Entries read per reading when listing candidates.
const ENTRIES_PER_READING: usize = 40;
/// How much better (in nats) a correction must read than the typed letters.
const CORRECTION_MARGIN: f32 = 3.0;
const C_SWAP: f32 = 4.0;
/// Time allowed for trying corrections per key press.
const CORRECTION_TIME: std::time::Duration = std::time::Duration::from_millis(15);
const C_DELETE: f32 = 5.0;
/// Learned words: cost of a word picked once, and how much each doubling of use takes off.
const USER_BASE: f32 = 12.0;
const USER_BOOST: f32 = 1.5;

/// One key press: the letter it was read as, then other letters it may have been, each with its
/// log probability from the touch model (the first is the most likely).
#[derive(Debug, Clone)]
pub struct Key {
    pub alts: Vec<(u8, f32)>,
}

impl Key {
    pub fn exact(c: u8) -> Self {
        Key {
            alts: vec![(c, 0.0)],
        }
    }
}

pub fn keys(s: &str) -> Vec<Key> {
    s.bytes().map(Key::exact).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub text: String,
    /// How many keys this candidate consumes from the start.
    pub consumed: usize,
    /// Its reading (empty for raw letters), for learning.
    pub reading: Vec<SylId>,
    pub cost: f32,
    /// A spelling correction of what was typed.
    pub corrected: bool,
    /// From the learned words.
    pub user: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Decoded {
    pub candidates: Vec<Candidate>,
    /// The typed letters, split into syllables as the best reading does (`bei jing da x`).
    pub preedit: String,
    /// The corrected letters, when the first candidate is a correction.
    pub corrected_input: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct Token {
    end: usize,
    lo: SylId,
    hi: SylId,
    cost: f32,
    skip: bool,
}

#[derive(Clone, Debug)]
enum Word {
    /// (layer, reading index)
    Reading(usize, usize),
    User(String),
    Raw,
    Skip,
}

#[derive(Clone, Debug)]
struct Edge {
    start: usize,
    end: usize,
    cost: f32,
    word: Word,
    reading: Vec<SylId>,
    /// Ends of the tokens inside this edge (for the preedit).
    cuts: Vec<usize>,
    /// Some syllable was abbreviated.
    rough: bool,
}

pub struct Decoder<'a> {
    /// The dictionary's layers (same syllables and ln Z); at least one.
    pub layers: &'a [Lexicon],
    pub user: Option<&'a UserDict>,
    /// Fuzzy pinyin pairs turned on.
    pub fuzzy: Option<&'a Fuzzy>,
}

struct Lattice {
    len: usize,
    edges: Vec<Edge>,
    /// best[i] = (cost, edge index) of the cheapest path covering letters[..i]
    best: Vec<(f32, Option<usize>)>,
}

impl Lattice {
    fn total(&self) -> f32 {
        self.best[self.len].0
    }

    fn path(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = self.len;
        while i > 0 {
            let Some(e) = self.best[i].1 else { break };
            out.push(e);
            i = self.edges[e].start;
        }
        out.reverse();
        out
    }
}

fn tokenize(syl: &Syllables, s: &[u8], fuzzy: Option<&Fuzzy>) -> Vec<Vec<Token>> {
    let n = s.len();
    let mut out = vec![Vec::new(); n];
    let mut name = String::new();
    for i in 0..n {
        if s[i] == b'\'' {
            out[i].push(Token {
                end: i + 1,
                lo: 0,
                hi: 0,
                cost: 0.0,
                skip: true,
            });
            continue;
        }
        name.clear();
        for j in i + 1..=(i + 6).min(n) {
            let c = s[j - 1];
            if !c.is_ascii_lowercase() {
                break;
            }
            name.push(c as char);
            let exact = syl.id(&name);
            if let Some(id) = exact {
                out[i].push(Token {
                    end: j,
                    lo: id,
                    hi: id,
                    cost: 0.0,
                    skip: false,
                });
            }
            for &v in fuzzy.map_or(&[][..], |f| f.for_spelling(&name)) {
                if Some(v) != exact {
                    out[i].push(Token {
                        end: j,
                        lo: v,
                        hi: v,
                        cost: C_FUZZY,
                        skip: false,
                    });
                }
            }
            let Some((lo, hi)) = syl.with_prefix(&name) else {
                // A longer fuzzy spelling may still come (`fon` on the way to `fong`).
                if fuzzy.is_some_and(|f| f.has_prefix(&name)) {
                    continue;
                }
                break;
            };
            let wider = exact.is_none() || lo != hi;
            if !wider {
                continue;
            }
            let initial = name.len() == 1 || matches!(name.as_str(), "zh" | "ch" | "sh");
            if j == n {
                out[i].push(Token {
                    end: j,
                    lo,
                    hi,
                    cost: C_PARTIAL,
                    skip: false,
                });
            } else if initial {
                out[i].push(Token {
                    end: j,
                    lo,
                    hi,
                    cost: C_ABBR,
                    skip: false,
                });
            }
        }
    }
    out
}

impl<'a> Decoder<'a> {
    pub fn new(layers: &'a [Lexicon], user: Option<&'a UserDict>) -> Self {
        assert!(!layers.is_empty(), "a decoder needs a dictionary");
        Decoder {
            layers,
            user,
            fuzzy: None,
        }
    }

    fn syllables(&self) -> &'a Syllables {
        self.layers[0].syllables()
    }

    fn word_cost(&self, q: u8) -> f32 {
        (self.layers[0].lnz() - q as f32 / Q_SCALE).max(0.0)
    }

    fn user_cost(&self, count: u32) -> f32 {
        (self.layers[0].lnz() - USER_BASE - USER_BOOST * (1.0 + count as f32).log2()).max(0.0)
    }

    fn lattice(&self, s: &[u8]) -> Lattice {
        let toks = tokenize(self.syllables(), s, self.fuzzy);
        let n = s.len();
        let mut edges = Vec::new();
        for start in 0..n {
            let before = edges.len();
            for layer in 0..self.layers.len() {
                self.walk(layer, &toks, start, &mut edges);
            }
            self.user_edges(&toks, start, &mut edges);
            // Keep the best few per span.
            let mut mine: Vec<Edge> = edges.drain(before..).collect();
            mine.sort_by(|a, b| a.end.cmp(&b.end).then(a.cost.total_cmp(&b.cost)));
            let mut kept = 0;
            let mut last_end = usize::MAX;
            for e in mine {
                if e.end != last_end {
                    last_end = e.end;
                    kept = 0;
                }
                if kept < MAX_EDGES_PER_SPAN {
                    kept += 1;
                    edges.push(e);
                }
            }
            for t in &toks[start] {
                if t.skip {
                    edges.push(Edge {
                        start,
                        end: t.end,
                        cost: 0.0,
                        word: Word::Skip,
                        reading: Vec::new(),
                        cuts: vec![t.end],
                        rough: false,
                    });
                }
            }
            if toks[start].is_empty() {
                edges.push(Edge {
                    start,
                    end: start + 1,
                    cost: C_RAW,
                    word: Word::Raw,
                    reading: Vec::new(),
                    cuts: vec![start + 1],
                    rough: true,
                });
            }
        }
        // Edges whose span cannot be continued still matter (e.g. `jinti` → 今 + raw); a raw
        // fallback for every position keeps the path total finite.
        for start in 0..n {
            if !toks[start].is_empty() && s[start] != b'\'' {
                edges.push(Edge {
                    start,
                    end: start + 1,
                    cost: C_RAW,
                    word: Word::Raw,
                    reading: Vec::new(),
                    cuts: vec![start + 1],
                    rough: true,
                });
            }
        }
        edges.sort_by_key(|e| e.start);
        let mut best: Vec<(f32, Option<usize>)> = vec![(f32::INFINITY, None); n + 1];
        best[0] = (0.0, None);
        for (k, e) in edges.iter().enumerate() {
            let base = best[e.start].0;
            if !base.is_finite() {
                continue;
            }
            let extra = match e.word {
                Word::Skip => 0.0,
                _ => C_WORD,
            };
            let c = base + e.cost + extra;
            if c < best[e.end].0 {
                best[e.end] = (c, Some(k));
            }
        }
        Lattice {
            len: n,
            edges,
            best,
        }
    }

    /// Depth-first walk over tokens from `start`, narrowing the dictionary range.
    fn walk(&self, layer: usize, toks: &[Vec<Token>], start: usize, edges: &mut Vec<Edge>) {
        struct St<'s> {
            lex: &'s Lexicon,
            layer: usize,
            toks: &'s [Vec<Token>],
            start: usize,
            prefix: Vec<SylId>,
            cuts: Vec<usize>,
            scratch: Vec<SylId>,
            key: Vec<SylId>,
            buf: Vec<SylId>,
            steps: usize,
        }
        let lex = &self.layers[layer];
        let mut st = St {
            lex,
            layer,
            toks,
            start,
            prefix: Vec::new(),
            cuts: Vec::new(),
            scratch: Vec::new(),
            key: Vec::new(),
            buf: Vec::new(),
            steps: 0,
        };
        let n_readings = lex.n_readings();

        fn go(
            d: &Decoder,
            st: &mut St,
            pos: usize,
            range: std::ops::Range<usize>,
            cost: f32,
            rough: bool,
            edges: &mut Vec<Edge>,
        ) {
            if pos >= st.toks.len() || st.prefix.len() >= MAX_DEPTH {
                return;
            }
            for t in st.toks[pos].clone() {
                if st.steps > MAX_STEPS {
                    return;
                }
                if t.skip {
                    // An apostrophe inside a word (`xi'an`).
                    if !st.prefix.is_empty() {
                        st.cuts.push(t.end);
                        go(d, st, t.end, range.clone(), cost, rough, edges);
                        st.cuts.pop();
                    }
                    continue;
                }
                // Readings in `range` whose next syllable is in [t.lo, t.hi]: jump from one
                // syllable that occurs there to the next, so only existing words are visited.
                let depth = st.prefix.len();
                let rough = rough || t.cost == C_ABBR;
                st.key.clear();
                st.key.extend_from_slice(&st.prefix);
                st.key.push(t.lo);
                let mut lo = st
                    .lex
                    .lower_bound(&st.key, &mut st.scratch)
                    .max(range.start);
                while lo < range.end {
                    st.steps += 1;
                    if st.steps > MAX_STEPS {
                        return;
                    }
                    let r = st.lex.reading(lo, &mut st.buf);
                    if st.buf.len() <= depth {
                        break;
                    }
                    let s = st.buf[depth];
                    if s > t.hi {
                        break;
                    }
                    let exact = st.buf.len() == depth + 1;
                    st.key.truncate(depth);
                    st.key.push(s + 1);
                    let hi = st.lex.lower_bound(&st.key, &mut st.scratch).min(range.end);
                    st.prefix.push(s);
                    st.cuts.push(t.end);
                    if exact {
                        edges.push(Edge {
                            start: st.start,
                            end: t.end,
                            cost: cost + t.cost + d.word_cost(st.lex.best_q(r)),
                            word: Word::Reading(st.layer, lo),
                            reading: st.prefix.clone(),
                            cuts: st.cuts.clone(),
                            rough,
                        });
                    }
                    if hi > lo + usize::from(exact) {
                        go(d, st, t.end, lo..hi, cost + t.cost, rough, edges);
                    }
                    st.cuts.pop();
                    st.prefix.pop();
                    lo = hi.max(lo + 1);
                }
            }
        }
        go(self, &mut st, start, 0..n_readings, 0.0, false, edges);
    }

    /// Learned words that are not (or not only) in the dictionary.
    fn user_edges(&self, toks: &[Vec<Token>], start: usize, edges: &mut Vec<Edge>) {
        let Some(user) = self.user else { return };
        let firsts: HashSet<SylId> = toks[start]
            .iter()
            .filter(|t| !t.skip)
            .flat_map(|t| t.lo..=t.hi)
            .collect();
        for s in firsts {
            for reading in user.starting_with(s) {
                // Match the reading against tokens; collect every way it fits.
                let mut ends: Vec<(usize, f32, Vec<usize>)> = vec![(start, 0.0, Vec::new())];
                for &syl in reading {
                    let mut next = Vec::new();
                    for (pos, cost, cuts) in &ends {
                        let mut p = *pos;
                        let mut cuts = cuts.clone();
                        // Apostrophes may sit between syllables.
                        while p < toks.len() && toks[p].iter().any(|t| t.skip) {
                            p += 1;
                            cuts.push(p);
                        }
                        if p >= toks.len() {
                            continue;
                        }
                        for t in &toks[p] {
                            if !t.skip && t.lo <= syl && syl <= t.hi {
                                let mut c = cuts.clone();
                                c.push(t.end);
                                next.push((t.end, cost + t.cost, c));
                            }
                        }
                    }
                    ends = next;
                    if ends.is_empty() {
                        break;
                    }
                }
                for (end, cost, cuts) in ends {
                    for (text, count) in user.words_for(reading) {
                        edges.push(Edge {
                            start,
                            end,
                            cost: cost + self.user_cost(*count),
                            word: Word::User(text.clone()),
                            reading: reading.clone(),
                            cuts: cuts.clone(),
                            rough: false,
                        });
                    }
                }
            }
        }
    }

    fn edge_text(&self, e: &Edge, s: &[u8]) -> String {
        match &e.word {
            Word::Reading(layer, i) => {
                let lex = &self.layers[*layer];
                let mut buf = Vec::new();
                let r = lex.reading(*i, &mut buf);
                let lex_best = lex.entries(r, 1).into_iter().next();
                let user_best = self.user.and_then(|u| u.words_for(&e.reading).first());
                match (lex_best, user_best) {
                    (Some((t, q)), Some((ut, n))) => {
                        if self.user_cost(*n) < self.word_cost(q) {
                            ut.clone()
                        } else {
                            t
                        }
                    }
                    (Some((t, _)), None) => t,
                    (None, Some((ut, _))) => ut.clone(),
                    (None, None) => String::new(),
                }
            }
            Word::User(t) => t.clone(),
            Word::Raw => String::from_utf8_lossy(&s[e.start..e.end]).into_owned(),
            Word::Skip => String::new(),
        }
    }

    fn preedit(&self, lat: &Lattice, s: &[u8]) -> String {
        let mut cuts: Vec<usize> = Vec::new();
        for k in lat.path() {
            cuts.extend_from_slice(&lat.edges[k].cuts);
        }
        let mut out = String::new();
        let mut last = 0;
        for c in cuts {
            if c <= last {
                continue;
            }
            let piece = String::from_utf8_lossy(&s[last..c]);
            if piece == "'" {
                // The apostrophe itself separates.
                if !out.ends_with('\'') {
                    if out.ends_with(' ') {
                        out.pop();
                    }
                    out.push('\'');
                }
            } else {
                if !out.is_empty() && !out.ends_with('\'') && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&piece);
            }
            last = c;
        }
        if last < s.len() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&String::from_utf8_lossy(&s[last..]));
        }
        out
    }

    /// Candidates for exactly these letters (no correction).
    fn candidates(&self, lat: &Lattice, s: &[u8]) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let path = lat.path();
        let words: Vec<&Edge> = path
            .iter()
            .map(|&k| &lat.edges[k])
            .filter(|e| !matches!(e.word, Word::Skip))
            .collect();
        if words.len() >= 2 {
            let text: String = words.iter().map(|e| self.edge_text(e, s)).collect();
            let reading: Vec<SylId> = words.iter().flat_map(|e| e.reading.clone()).collect();
            seen.insert(text.clone());
            out.push(Candidate {
                text,
                consumed: lat.len,
                reading,
                cost: lat.total(),
                corrected: false,
                user: false,
            });
        }
        // Words starting at the first letter (after leading apostrophes).
        let mut first = 0;
        while first < s.len() && s[first] == b'\'' {
            first += 1;
        }
        let mut spans: Vec<&Edge> = lat
            .edges
            .iter()
            .filter(|e| e.start == first && !matches!(e.word, Word::Skip | Word::Raw))
            .collect();
        spans.sort_by(|a, b| b.end.cmp(&a.end).then(a.cost.total_cmp(&b.cost)));
        let mut i = 0;
        let mut buf = Vec::new();
        while i < spans.len() && out.len() < MAX_CANDIDATES {
            let end = spans[i].end;
            let mut group: Vec<Candidate> = Vec::new();
            while i < spans.len() && spans[i].end == end {
                let e = spans[i];
                i += 1;
                let penalty = e.cost; // includes the word's own cost for the best entry
                match &e.word {
                    Word::Reading(layer, ri) => {
                        let lex = &self.layers[*layer];
                        let r = lex.reading(*ri, &mut buf);
                        let entries = lex.entries(r, ENTRIES_PER_READING);
                        let best = entries.first().map(|x| self.word_cost(x.1)).unwrap_or(0.0);
                        let base = penalty - best;
                        for (text, q) in entries {
                            group.push(Candidate {
                                text,
                                consumed: e.end,
                                reading: e.reading.clone(),
                                cost: base + self.word_cost(q),
                                corrected: false,
                                user: false,
                            });
                        }
                        if let Some(u) = self.user {
                            for (text, n) in u.words_for(&e.reading) {
                                group.push(Candidate {
                                    text: text.clone(),
                                    consumed: e.end,
                                    reading: e.reading.clone(),
                                    cost: base + self.user_cost(*n),
                                    corrected: false,
                                    user: true,
                                });
                            }
                        }
                    }
                    Word::User(text) => group.push(Candidate {
                        text: text.clone(),
                        consumed: e.end,
                        reading: e.reading.clone(),
                        cost: penalty,
                        corrected: false,
                        user: true,
                    }),
                    _ => {}
                }
            }
            group.sort_by(|a, b| a.cost.total_cmp(&b.cost));
            for c in group {
                if out.len() >= MAX_CANDIDATES {
                    break;
                }
                if seen.insert(c.text.clone()) {
                    out.push(c);
                }
            }
        }
        out
    }

    /// Decodes these keys, trying corrections.
    pub fn decode(&self, keys: &[Key]) -> Decoded {
        let literal: Vec<u8> = keys
            .iter()
            .map(|k| k.alts.first().map(|a| a.0).unwrap_or(b'\''))
            .collect();
        if literal.is_empty() {
            return Decoded::default();
        }
        let lat = self.lattice(&literal);
        let mut cands = self.candidates(&lat, &literal);
        let preedit = self.preedit(&lat, &literal);
        let base_cost = lat.total();
        // Swapped or extra letters are only looked for when the typed letters do not read well.
        let has_raw = lat.path().iter().any(|&k| lat.edges[k].rough);

        // Variants: (letters, penalty)
        let mut variants: Vec<(Vec<u8>, f32)> = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            let Some(&(_, top)) = k.alts.first() else {
                continue;
            };
            for &(c, lp) in k.alts.iter().skip(1) {
                let pen = top - lp;
                if pen < 4.0 && c.is_ascii_lowercase() {
                    let mut v = literal.clone();
                    v[i] = c;
                    variants.push((v, pen));
                }
            }
        }
        if has_raw {
            for i in 0..literal.len().saturating_sub(1) {
                if literal[i] != literal[i + 1]
                    && literal[i].is_ascii_lowercase()
                    && literal[i + 1].is_ascii_lowercase()
                {
                    let mut v = literal.clone();
                    v.swap(i, i + 1);
                    variants.push((v, C_SWAP));
                }
            }
            if literal.len() > 2 {
                for i in 0..literal.len() {
                    let mut v = literal.clone();
                    v.remove(i);
                    variants.push((v, C_DELETE));
                }
            }
        }
        variants.sort_by(|a, b| a.1.total_cmp(&b.1));
        variants.dedup_by(|a, b| a.0 == b.0);
        variants.truncate(12);

        let mut best: Option<(f32, Vec<u8>)> = None;
        let started = std::time::Instant::now();
        for (v, pen) in variants {
            if v == literal {
                continue;
            }
            // Keep typing responsive on slow phones: corrections are a bonus.
            if started.elapsed() > CORRECTION_TIME {
                break;
            }
            let l = self.lattice(&v);
            let total = l.total() + pen;
            if total + CORRECTION_MARGIN < base_cost
                && best.as_ref().is_none_or(|(c, _)| total < *c)
            {
                best = Some((total, v));
            }
        }
        let mut corrected_input = None;
        if let Some((_, v)) = best {
            let l = self.lattice(&v);
            // The correction's best reading of all the letters.
            let mut c = self.candidates(&l, &v);
            if let Some(top) = c.iter().position(|c| c.consumed == l.len) {
                let mut top = c.swap_remove(top);
                top.consumed = keys.len();
                top.corrected = true;
                cands.retain(|x| x.text != top.text);
                cands.insert(0, top);
                corrected_input = Some(String::from_utf8_lossy(&v).into_owned());
            }
        }
        Decoded {
            candidates: cands,
            preedit,
            corrected_input,
        }
    }

    /// How likely each letter `a`..`z` is to be typed next after `letters` (sums to 1).
    pub fn next_letters(&self, letters: &[u8]) -> [f32; 26] {
        let syl = self.syllables();
        let n = letters.len();
        let mut out = [0f32; 26];
        // Cheapest cover of letters[..p] with whole (or abbreviated) syllables.
        let toks = tokenize(syl, letters, None);
        let mut reach: Vec<(f32, Option<(usize, Token)>)> = vec![(f32::INFINITY, None); n + 1];
        reach[0] = (0.0, None);
        for i in 0..n {
            if !reach[i].0.is_finite() {
                continue;
            }
            for t in &toks[i] {
                let partial_end = t.end == n && !t.skip && t.cost == C_PARTIAL;
                if partial_end {
                    continue;
                }
                let c = reach[i].0 + t.cost;
                if c < reach[t.end].0 {
                    reach[t.end] = (c, Some((i, *t)));
                }
            }
        }
        // Open tails: letters[p..] is the start of a syllable (or empty).
        let mut tails: Vec<(f32, usize)> = (0..=n)
            .filter(|&p| reach[p].0.is_finite())
            .filter(|&p| {
                p == n || {
                    let open = std::str::from_utf8(&letters[p..]).unwrap_or("");
                    syl.with_prefix(open).is_some()
                }
            })
            .map(|p| (reach[p].0, p))
            .collect();
        tails.sort_by(|a, b| a.0.total_cmp(&b.0));
        tails.truncate(3);
        let Some(&(best, _)) = tails.first() else {
            // Nothing readable: no preference.
            return [1.0 / 26.0; 26];
        };
        let mut scratch = Vec::new();
        for &(cost, p) in &tails {
            let w = (best - cost).exp();
            let open = std::str::from_utf8(&letters[p..]).unwrap_or("");
            // Up to two exact syllables before p, for dictionary context.
            let mut ctx: Vec<SylId> = Vec::new();
            let mut q = p;
            while ctx.len() < 2 {
                let Some((from, t)) = reach[q].1 else { break };
                if t.skip {
                    q = from;
                    continue;
                }
                if t.lo != t.hi {
                    break;
                }
                ctx.insert(0, t.lo);
                q = from;
            }
            let ctx_weight = |s: SylId, scratch: &mut Vec<SylId>| -> f32 {
                if ctx.is_empty() {
                    return 1.0;
                }
                let mut key = ctx.clone();
                key.push(s);
                let n: usize = self
                    .layers
                    .iter()
                    .map(|lex| lex.prefix_range(&key, scratch).len())
                    .sum();
                if n == 0 { 0.05 } else { 1.0 + (n as f32).ln() }
            };
            // Continue the open syllable with letter c.
            let mut name = open.to_string();
            for (ci, slot) in out.iter_mut().enumerate() {
                name.truncate(open.len());
                name.push((b'a' + ci as u8) as char);
                if let Some((lo, hi)) = syl.with_prefix(&name) {
                    let mut sum = 0.0;
                    for s in lo..=hi {
                        sum += syl.freq(s) * ctx_weight(s, &mut scratch);
                    }
                    *slot += w * sum;
                }
            }
            // The open syllable is complete; a new one starts with c.
            if let Some(id) = syl.id(open) {
                let stop = syl.freq(id) * ctx_weight(id, &mut scratch);
                let init = syl.initial_freq();
                for ci in 0..26 {
                    out[ci] += w * stop * init[ci];
                }
            }
        }
        let total: f32 = out.iter().sum();
        if total > 0.0 {
            for v in &mut out {
                *v /= total;
            }
        } else {
            out = [1.0 / 26.0; 26];
        }
        out
    }

    /// Words likely to follow `prev` (already entered), best first.
    pub fn predict(&self, prev: &str, max: usize) -> Vec<String> {
        self.predict_scored(prev, max)
            .into_iter()
            .map(|p| p.0)
            .collect()
    }

    /// Like [`Decoder::predict`], with a score each: `LEARNED + n` for a pair the user typed `n`
    /// times, else the dictionary word's frequency byte (0..=255, higher is more common).
    pub fn predict_scored(&self, prev: &str, max: usize) -> Vec<(String, u32)> {
        let mut out: Vec<(String, u32)> = Vec::new();
        let push = |out: &mut Vec<(String, u32)>, s: &str, score: u32| {
            if !s.is_empty() && !out.iter().any(|o| o.0 == s) && out.len() < max {
                out.push((s.to_string(), score));
            }
        };
        if let Some(u) = self.user {
            for (t, n) in u.followers(prev) {
                push(&mut out, t, LEARNED + n);
            }
        }
        let chars: Vec<char> = prev.chars().collect();
        // Longer words that start with what was just entered (中国 → 人).
        let continuations = |first: char| -> Vec<(String, u8)> {
            let mut all: Vec<(String, u8)> = self
                .layers
                .iter()
                .flat_map(|lex| lex.continuations(first))
                .collect();
            all.sort_by_key(|w| std::cmp::Reverse(w.1));
            all
        };
        if chars.len() >= 2 {
            for (w, f) in continuations(chars[0]) {
                if let Some(rest) = w.strip_prefix(prev) {
                    push(&mut out, rest, f as u32);
                }
            }
        }
        // Words that start with the last character (天 → 气).
        if let Some(&last) = chars.last() {
            for (w, f) in continuations(last) {
                let rest: String = w.chars().skip(1).collect();
                push(&mut out, &rest, f as u32);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexicon::tests::sample;

    fn texts(d: &Decoded) -> Vec<&str> {
        d.candidates.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn whole_words_and_sentences() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        let d = dec.decode(&keys("nihao"));
        assert_eq!(texts(&d)[0], "你好");
        assert_eq!(d.preedit, "ni hao");
        let d = dec.decode(&keys("beijingdaxue"));
        assert_eq!(texts(&d)[0], "北京大学");
        let d = dec.decode(&keys("jintiantianqibucuo"));
        assert_eq!(texts(&d)[0], "今天天气不错");
        assert_eq!(d.candidates[0].consumed, 18);
        // Then words from the first letter, longest first.
        let t = texts(&d);
        let jt = t.iter().position(|x| *x == "今天").unwrap();
        let j = t.iter().position(|x| *x == "今").unwrap();
        assert!(jt < j);
    }

    #[test]
    fn ambiguity_by_frequency() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        // xian: 先 (one syllable) outranks 西安 (xi an), both offered.
        let d = dec.decode(&keys("xian"));
        let t = texts(&d);
        assert_eq!(t[0], "先");
        assert!(t.contains(&"西安"));
        // The apostrophe forces the split.
        let d = dec.decode(&keys("xi'an"));
        assert_eq!(texts(&d)[0], "西安");
        assert_eq!(d.preedit, "xi'an");
        let d = dec.decode(&keys("fangan"));
        assert_eq!(texts(&d)[0], "方案");
    }

    #[test]
    fn abbreviations_and_unfinished_syllables() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        assert_eq!(texts(&dec.decode(&keys("bjdx")))[0], "北京大学");
        assert_eq!(texts(&dec.decode(&keys("zhongg")))[0], "中国");
        assert_eq!(texts(&dec.decode(&keys("zg")))[0], "中国");
        let d = dec.decode(&keys("zhonggu"));
        assert_eq!(texts(&d)[0], "中国");
        assert_eq!(d.preedit, "zhong gu");
    }

    #[test]
    fn corrects_a_near_key() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        // "nihai": the last touch was between i and o.
        let mut k = keys("nihai");
        k[4].alts = vec![(b'i', -0.5), (b'o', -1.0)];
        let d = dec.decode(&k);
        assert_eq!(texts(&d)[0], "你好");
        assert!(d.candidates[0].corrected);
        assert_eq!(d.candidates[0].consumed, 5);
        assert_eq!(d.corrected_input.as_deref(), Some("nihao"));
        // A clear touch on a valid spelling is left alone.
        let d = dec.decode(&keys("nihao"));
        assert!(!d.candidates[0].corrected);
    }

    #[test]
    fn corrects_swapped_letters() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        let d = dec.decode(&keys("nihoa"));
        assert_eq!(texts(&d)[0], "你好");
        assert!(d.candidates[0].corrected);
    }

    #[test]
    fn next_letter_follows_pinyin() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        let p = dec.next_letters(b"zh");
        let at = |c: u8| p[(c - b'a') as usize];
        // zhong and zhuo: only o and u continue (plus h-syllables after a "z" abbreviation).
        assert!(at(b'o') + at(b'u') > 0.9, "{p:?}");
        assert_eq!(at(b'b'), 0.0);
        // After "zhong", "g" (guo) is favoured by the dictionary over other initials.
        let p = dec.next_letters(b"zhong");
        let at = |c: u8| p[(c - b'a') as usize];
        assert!(at(b'g') > at(b'x'), "{p:?}");
        let sum: f32 = p.iter().sum();
        assert!((sum - 1.0).abs() < 1e-4);
        // Empty input: the initials' distribution.
        let p = dec.next_letters(b"");
        assert!(p[(b'v' - b'a') as usize] == 0.0);
    }

    #[test]
    fn learned_words() {
        let lex = sample();
        let syl = lex.syllables().clone();
        let mut user = UserDict::new();
        // A phrase that is not in the dictionary.
        user.learn(syl.parse_reading("zhong guo xue").unwrap(), "中国学");
        for _ in 0..3 {
            user.learn(syl.parse_reading("ni").unwrap(), "泥");
        }
        user.learn_pair("中国", "人");
        let dec = Decoder::new(std::slice::from_ref(&lex), Some(&user));
        let d = dec.decode(&keys("zhongguoxue"));
        assert_eq!(texts(&d)[0], "中国学");
        let d = dec.decode(&keys("ni"));
        assert_eq!(texts(&d)[0], "泥");
        assert_eq!(dec.predict("中国", 5)[0], "人");
    }

    #[test]
    fn prediction_from_the_dictionary() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        let p = dec.predict("中", 5);
        assert!(p.contains(&"国".to_string()), "{p:?}");
        let p = dec.predict("中国", 5);
        assert!(p.contains(&"人".to_string()), "{p:?}");
    }

    #[test]
    fn unreadable_letters_stay_raw() {
        let lex = sample();
        let dec = Decoder::new(std::slice::from_ref(&lex), None);
        let d = dec.decode(&keys("vvv"));
        assert!(d.candidates.is_empty() || d.candidates[0].text.contains('v'));
    }
}
