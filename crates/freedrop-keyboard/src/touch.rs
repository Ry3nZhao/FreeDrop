//! Which key a touch meant ("dynamic touch areas"). Keys never change how they look; what changes
//! is where the border between two neighbours lies for one touch.
//!
//!  - Each key has a protected core: the inner 60 % of its width and height. A touch there is that
//!    key, whatever the prediction says.
//!  - Between two neighbours lies an ambiguous band (the outer 20 % of each, and the gap between
//!    them). A touch in a band goes to the neighbour with the best score
//!    `log N(touch; centre + personal offset, σ) + λ · log(26 · P(letter | what was typed))`,
//!    so a likely next letter claims up to 20 % of a key width beyond its visible edge, and an
//!    unlikely one gives up as much.
//!  - P comes from the engine; keys that are not letters get a neutral prior. No letter is ever
//!    unreachable: its core is always its own, and P is never taken below 1e-4.
//!
//! The model also returns the runner-up letters with their log probabilities, which the engine uses
//! to try corrected spellings. Personal offsets: for each key, a slowly moving average of where the
//! user actually touches it (two numbers per key, in key-size units, nothing about what was typed).

use std::collections::HashMap;

use crate::layout::{Key, Rect};

pub const ALPHA: f32 = 0.05;
pub const MAX_OFFSET: f32 = 0.25;
/// Standard deviation of touches around a key's centre, in key widths and heights.
const SIGMA: f32 = 0.35;
/// Runner-ups are letters within this many key sizes of the touch.
const ALT_REACH: f32 = 0.6;

pub struct TouchModel {
    /// Weight of the prediction: 0 turns dynamic touch areas off.
    pub lambda: f32,
    pub personal: bool,
    /// key text -> (dx, dy) in units of the key's width / height.
    pub offsets: HashMap<String, [f32; 2]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// Index of the key in the plan.
    pub key: usize,
    /// For a letter: the chosen letter first, then up to two runner-ups, with log probabilities.
    pub alts: Vec<(u8, f32)>,
    /// The touch was inside the key's core.
    pub core: bool,
}

impl Default for TouchModel {
    fn default() -> Self {
        TouchModel {
            lambda: 1.0,
            personal: true,
            offsets: HashMap::new(),
        }
    }
}

fn core(r: &Rect) -> Rect {
    r.inset(0.2 * r.w(), 0.2 * r.h())
}

/// The band reaches 20 % of the key's size plus the whole gap: up to a neighbour's core.
fn reach(r: &Rect, gap_x: f32, gap_y: f32) -> Rect {
    r.outset(0.2 * r.w() + gap_x, 0.2 * r.h() + gap_y)
}

impl TouchModel {
    fn prior(&self, key: &Key, letters: Option<&[f32; 26]>) -> f32 {
        match (key.letter(), letters) {
            (Some(c), Some(p)) if self.lambda != 0.0 => {
                // Relative to a uniform letter: positive for likely letters, negative otherwise.
                self.lambda * (p[(c - b'a') as usize].max(1e-4) * 26.0).ln()
            }
            _ => 0.0,
        }
    }

    fn log_likelihood(&self, key: &Key, x: f32, y: f32) -> f32 {
        let o = if self.personal {
            self.offsets.get(key.text()).copied().unwrap_or([0.0; 2])
        } else {
            [0.0; 2]
        };
        let r = &key.rect;
        let cx = r.cx() + o[0] * r.w();
        let cy = r.cy() + o[1] * r.h();
        let dx = (x - cx) / (SIGMA * r.w());
        let dy = (y - cy) / (SIGMA * r.h());
        -0.5 * (dx * dx + dy * dy)
    }

    fn score(&self, key: &Key, x: f32, y: f32, letters: Option<&[f32; 26]>) -> f32 {
        self.log_likelihood(key, x, y) + self.prior(key, letters)
    }

    /// Resolves a touch at (`x`, `y`) among `keys`. `letters` is the probability of each next letter
    /// a..z, or None for no prediction (English, symbols). None when nothing is near.
    pub fn resolve(
        &self,
        x: f32,
        y: f32,
        keys: &[Key],
        letters: Option<&[f32; 26]>,
        gap_x: f32,
        gap_y: f32,
    ) -> Option<Resolved> {
        let in_core = keys.iter().position(|k| core(&k.rect).contains(x, y));
        let best = match in_core {
            Some(i) => i,
            None => {
                // Outside every core: the touched key competes with its neighbours.
                let mut best: Option<(usize, f32)> = None;
                for (i, k) in keys.iter().enumerate() {
                    if !reach(&k.rect, gap_x, gap_y).contains(x, y) {
                        continue;
                    }
                    let s = self.score(k, x, y, letters);
                    if best.is_none_or(|b| s > b.1) {
                        best = Some((i, s));
                    }
                }
                best?.0
            }
        };
        let mut alts = Vec::new();
        if let Some(chosen) = keys[best].letter() {
            // Letters around the touch (also around a core touch), by posterior.
            let mut scored: Vec<(usize, f32)> = keys
                .iter()
                .enumerate()
                .filter(|(_, k)| {
                    k.is_letter()
                        && k.rect
                            .outset(ALT_REACH * k.rect.w(), ALT_REACH * k.rect.h())
                            .contains(x, y)
                })
                .map(|(i, k)| (i, self.score(k, x, y, letters)))
                .collect();
            if !scored.iter().any(|s| s.0 == best) {
                scored.push((best, self.score(&keys[best], x, y, letters)));
            }
            let top = scored.iter().map(|s| s.1).fold(f32::MIN, f32::max);
            let norm = scored.iter().map(|s| (s.1 - top).exp()).sum::<f32>().ln();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            let lp = |s: f32| s - top - norm;
            // The chosen key first, even when it won through its core.
            let own = scored.iter().find(|s| s.0 == best).unwrap().1;
            alts.push((chosen, lp(own)));
            for &(i, s) in &scored {
                if i != best && alts.len() < 3 {
                    alts.push((keys[i].letter().unwrap(), lp(s)));
                }
            }
        }
        Some(Resolved {
            key: best,
            alts,
            core: in_core.is_some(),
        })
    }

    /// The user touched `key` at (`x`, `y`) and kept it (no immediate delete).
    pub fn learn(&mut self, key: &Key, x: f32, y: f32) {
        if !self.personal || !key.is_letter() {
            return;
        }
        let dx = ((x - key.rect.cx()) / key.rect.w()).clamp(-0.5, 0.5);
        let dy = ((y - key.rect.cy()) / key.rect.h()).clamp(-0.5, 0.5);
        let o = self
            .offsets
            .entry(key.text().to_string())
            .or_insert([0.0; 2]);
        o[0] = (o[0] + ALPHA * (dx - o[0])).clamp(-MAX_OFFSET, MAX_OFFSET);
        o[1] = (o[1] + ALPHA * (dy - o[1])).clamp(-MAX_OFFSET, MAX_OFFSET);
    }
}

/// Personal offsets of every form, as stored in `touch.txt`: one line per key,
/// `form key dx dy`.
pub fn encode_offsets(all: &HashMap<String, HashMap<String, [f32; 2]>>) -> String {
    let mut lines: Vec<String> = all
        .iter()
        .flat_map(|(form, keys)| {
            keys.iter()
                .map(move |(k, o)| format!("{form} {k} {} {}", o[0], o[1]))
        })
        .collect();
    lines.sort();
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

pub fn decode_offsets(s: &str) -> HashMap<String, HashMap<String, [f32; 2]>> {
    let mut out: HashMap<String, HashMap<String, [f32; 2]>> = HashMap::new();
    for line in s.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        if f.len() != 4 {
            continue;
        }
        let (Ok(dx), Ok(dy)) = (f[2].parse::<f32>(), f[3].parse::<f32>()) else {
            continue;
        };
        if dx.abs() <= MAX_OFFSET && dy.abs() <= MAX_OFFSET && f[1].len() == 1 {
            out.entry(f[0].to_string())
                .or_default()
                .insert(f[1].to_string(), [dx, dy]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{PlanInput, plan};

    fn phone() -> crate::layout::Plan {
        plan(&PlanInput::new(1080.0, 2400.0, 3.0))
    }

    fn idx(p: &crate::layout::Plan, t: &str) -> usize {
        p.keys.iter().position(|k| k.text() == t).unwrap()
    }

    fn probs(likely: u8, p: f32, rest: f32) -> [f32; 26] {
        let mut a = [rest; 26];
        a[(likely - b'a') as usize] = p;
        a
    }

    #[test]
    fn core_always_wins() {
        let p = phone();
        let m = TouchModel::default();
        let o = &p.keys[idx(&p, "o")];
        let likely_p = probs(b'p', 0.99, 0.0001);
        let r = m
            .resolve(
                o.rect.cx() + o.rect.w() * 0.25,
                o.rect.cy(),
                &p.keys,
                Some(&likely_p),
                18.0,
                30.0,
            )
            .unwrap();
        assert_eq!(r.key, idx(&p, "o"));
        assert!(r.core);
        // p is still the runner-up for correction.
        assert_eq!(r.alts[0].0, b'o');
        assert_eq!(r.alts[1].0, b'p');
    }

    #[test]
    fn prediction_moves_the_border() {
        let p = phone();
        let m = TouchModel::default();
        let o = &p.keys[idx(&p, "o")];
        let pk = &p.keys[idx(&p, "p")];
        let (x, y) = (o.rect.r - o.rect.w() * 0.1, o.rect.cy());
        let likely_p = probs(b'p', 0.9, 0.001);
        let likely_o = probs(b'o', 0.9, 0.001);
        let at =
            |x: f32, l: Option<&[f32; 26]>| m.resolve(x, y, &p.keys, l, 18.0, 30.0).unwrap().key;
        assert_eq!(at(x, Some(&likely_p)), idx(&p, "p"));
        assert_eq!(at(x, Some(&likely_o)), idx(&p, "o"));
        // Without prediction, geometry decides.
        assert_eq!(at(x, None), idx(&p, "o"));
        // In p's core the prediction cannot pull it back to o.
        assert_eq!(
            at(pk.rect.l + pk.rect.w() * 0.3, Some(&likely_o)),
            idx(&p, "p")
        );
    }

    #[test]
    fn lambda_zero_is_geometry_only() {
        let p = phone();
        let m = TouchModel {
            lambda: 0.0,
            ..Default::default()
        };
        let o = &p.keys[idx(&p, "o")];
        let likely_p = probs(b'p', 0.9, 0.001);
        let r = m
            .resolve(
                o.rect.r - o.rect.w() * 0.1,
                o.rect.cy(),
                &p.keys,
                Some(&likely_p),
                18.0,
                30.0,
            )
            .unwrap();
        assert_eq!(r.key, idx(&p, "o"));
    }

    #[test]
    fn nothing_near_is_none() {
        let p = phone();
        let m = TouchModel::default();
        // Middle of the candidate bar.
        assert!(m.resolve(540.0, 20.0, &p.keys, None, 18.0, 30.0).is_none());
    }

    #[test]
    fn personal_offsets_learn_and_round_trip() {
        let p = phone();
        let mut m = TouchModel::default();
        let k = &p.keys[idx(&p, "k")];
        for _ in 0..200 {
            m.learn(k, k.rect.cx() + k.rect.w() * 0.2, k.rect.cy());
        }
        let o = m.offsets["k"];
        assert!(o[0] > 0.15 && o[0] <= MAX_OFFSET);
        let mut all = HashMap::new();
        all.insert("standard".to_string(), m.offsets.clone());
        let back = decode_offsets(&encode_offsets(&all));
        assert!((back["standard"]["k"][0] - o[0]).abs() < 1e-4);
    }
}
