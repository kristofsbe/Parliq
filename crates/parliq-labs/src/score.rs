//! WER-raw (09 §3.1 step C, §3.2): quote folding, lowercase, punctuation stripped outside
//! tokens, then an exact Wagner–Fischer alignment with the `Match < Sub < Del < Ins`
//! tie-break. Class-A grouping, WER-term-norm, CWER and NER come with the full scorer.

use serde::{Deserialize, Serialize};

/// Edit counts against a reference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WerCounts {
    pub ref_words: u32,
    pub substitutions: u32,
    pub deletions: u32,
    pub insertions: u32,
}

impl WerCounts {
    pub fn errors(&self) -> u32 {
        self.substitutions + self.deletions + self.insertions
    }

    /// `None` when the reference is empty (09: NULL when `ref_word_count == 0`).
    pub fn wer(&self) -> Option<f64> {
        (self.ref_words > 0).then(|| f64::from(self.errors()) / f64::from(self.ref_words))
    }

    pub fn add(&mut self, o: &WerCounts) {
        self.ref_words += o.ref_words;
        self.substitutions += o.substitutions;
        self.deletions += o.deletions;
        self.insertions += o.insertions;
    }
}

/// WER-raw tokens: folded quotes, lowercase, punctuation kept only inside a token
/// (`don't`, `3.5`, `mbp-m1`).
pub fn tokens(text: &str) -> Vec<String> {
    let folded: String = text
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            c => c,
        })
        .collect();
    folded
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Aligns `hypothesis` to `reference` and counts the edits.
pub fn wer_raw(reference: &str, hypothesis: &str) -> WerCounts {
    let r = tokens(reference);
    let h = tokens(hypothesis);
    // cost, (subs, dels, ins) per cell; one row at a time.
    let mut prev: Vec<(u32, WerCounts)> = (0..=h.len())
        .map(|j| {
            let ins = j as u32;
            (
                ins,
                WerCounts {
                    insertions: ins,
                    ..WerCounts::default()
                },
            )
        })
        .collect();
    for (i, rw) in r.iter().enumerate() {
        let mut row = Vec::with_capacity(h.len() + 1);
        let dels = i as u32 + 1;
        row.push((
            dels,
            WerCounts {
                deletions: dels,
                ..WerCounts::default()
            },
        ));
        for (j, hw) in h.iter().enumerate() {
            let (dc, mut d) = prev[j];
            let diag = if rw == hw {
                (dc, d)
            } else {
                d.substitutions += 1;
                (dc + 1, d)
            };
            let (uc, mut u) = prev[j + 1];
            u.deletions += 1;
            let up = (uc + 1, u);
            let (lc, mut l) = row[j];
            l.insertions += 1;
            let left = (lc + 1, l);
            // Tie-break Match/Sub < Del < Ins.
            let best = if diag.0 <= up.0 && diag.0 <= left.0 {
                diag
            } else if up.0 <= left.0 {
                up
            } else {
                left
            };
            row.push(best);
        }
        prev = row;
    }
    let mut out = prev[h.len()].1;
    out.ref_words = r.len() as u32;
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // 09 §3.1–3.2 WER-raw: normalization and the exact edit counts on named cases,
    // including the bench's first-word miss ("After" dropped) and an empty reference.
    #[test]
    fn wer_raw_cases() {
        // (reference, hypothesis, (ref words, S, D, I))
        type Case<'a> = (&'a str, &'a str, (u32, u32, u32, u32));
        let cases: [Case; 6] = [
            ("Hello world.", "hello, world", (2, 0, 0, 0)),
            (
                "AFTER EARLY NIGHTFALL THE YELLOW LAMPS",
                "early nightfall, the yellow lamps",
                (6, 0, 1, 0),
            ),
            ("don’t stop", "don't stop", (2, 0, 0, 0)),
            ("a b c", "a x c d", (3, 1, 0, 1)),
            ("", "anything", (0, 0, 0, 1)),
            ("one two", "", (2, 0, 2, 0)),
        ];
        for (r, h, (n, s, d, i)) in cases {
            let c = wer_raw(r, h);
            assert_eq!(
                (c.ref_words, c.substitutions, c.deletions, c.insertions),
                (n, s, d, i),
                "{r:?} vs {h:?}"
            );
        }
        assert_eq!(wer_raw("", "x").wer(), None);
    }
}
