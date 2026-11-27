//! Closed word sets (07 §6.5 shared sets, §6.3 stage sets) and the common-word list.
//!
//! The sets are tiny, so they are plain sorted `&'static [&str]` slices scanned by [`has`];
//! no heap, no build script.

use crate::fasthash::FxHashSet;
use std::borrow::Cow;

/// Membership test over a static set. The sets hold at most a few dozen short words, so a
/// linear scan that rejects on length and first byte beats `binary_search`'s full string
/// comparisons; it runs for every word of the source and of every candidate.
pub(crate) fn has(set: &[&str], w: &str) -> bool {
    let wb = w.as_bytes();
    let Some(&first) = wb.first() else {
        return set.contains(&"");
    };
    set.iter().any(|s| {
        let sb = s.as_bytes();
        sb.len() == wb.len() && sb[0] == first && sb == wb
    })
}

/// S3 closed filler set (Hex `filler_words.rs`).
pub(crate) const FILLERS: &[&str] = &["ah", "er", "erm", "uh", "uhh", "um", "umm"];

/// S3(b) function-word stutter set.
pub(crate) const DUP_SET: &[&str] = &[
    "a", "an", "and", "i", "in", "is", "it", "my", "of", "on", "the", "to", "we", "you",
];

/// S2 determiner block.
pub(crate) const DETERMINERS: &[&str] = &[
    "a", "an", "another", "any", "each", "every", "her", "his", "its", "my", "no", "one", "our",
    "some", "that", "the", "their", "this", "your",
];

/// NEG single words (07 §6.5), without the `…n't` forms, which are matched by suffix.
pub(crate) const NEG: &[&str] = &[
    "aint", "arent", "cannot", "couldnt", "didnt", "doesnt", "dont", "hadnt", "hasnt", "havent",
    "isnt", "neither", "never", "no", "nobody", "none", "nor", "not", "nothing", "nowhere",
    "shouldnt", "wasnt", "werent", "without", "wouldnt",
];

/// Protection-map quantifiers (07 §6.2.4).
pub(crate) const QUANTIFIERS: &[&str] = &[
    "all", "double", "every", "few", "half", "most", "none", "only", "quarter", "some", "twice",
];

/// G4 pronouns, counted after canonicalisation.
pub(crate) const PRONOUNS: &[&str] = &[
    "i",
    "me",
    "mine",
    "my",
    "myself",
    "our",
    "ours",
    "ourselves",
    "us",
    "we",
    "you",
    "your",
    "yours",
    "yourself",
    "yourselves",
];

/// G1 QUANT words (quantities that aren't numbers).
pub(crate) const QUANT: &[&str] = &[
    "double", "eighth", "fifth", "first", "fourth", "half", "ninth", "percent", "quarter",
    "second", "seventh", "sixth", "tenth", "third", "twice",
];

/// S0 abbreviations whose `.` doesn't end a sentence (without the final dot, lowercase).
pub(crate) const ABBREVIATIONS: &[&str] = &[
    "approx", "dr", "e.g", "etc", "i.e", "incl", "mr", "mrs", "ms", "st", "vs",
];

pub(crate) const WEEKDAYS: &[&str] = &[
    "friday",
    "monday",
    "saturday",
    "sunday",
    "thursday",
    "today",
    "tomorrow",
    "tonight",
    "tuesday",
    "wednesday",
    "yesterday",
];

pub(crate) const MONTHS: &[&str] = &[
    "april",
    "august",
    "december",
    "february",
    "january",
    "july",
    "june",
    "march",
    "may",
    "november",
    "october",
    "september",
];

pub(crate) const DAYPARTS: &[&str] = &[
    "afternoon",
    "evening",
    "midnight",
    "morning",
    "night",
    "noon",
];

/// S4 quantity words that form the `Number` repair class.
pub(crate) const QUANTITY_WORDS: &[&str] = &["double", "half", "quarter", "twice"];

/// S7 year cue words.
pub(crate) const YEAR_CUES: &[&str] = &[
    "after", "before", "by", "during", "from", "in", "of", "since", "till", "until",
];

/// S5L label stop set.
pub(crate) const LABEL_STOP: &[&str] = &[
    "are", "is", "issue", "list", "lists", "option", "point", "points", "priority", "problem",
    "question", "reason", "thing", "was", "were",
];

/// G7(a) openers (single words; `of course` is checked separately).
pub(crate) const OPENERS: &[&str] = &[
    "absolutely",
    "certainly",
    "here",
    "here's",
    "no",
    "nope",
    "ok",
    "okay",
    "sorry",
    "sure",
    "yeah",
    "yep",
    "yes",
];

/// S8 As-I-type apostrophe allowlist (07 §S8).
pub(crate) const APOSTROPHE_STRIP: &[&str] = &[
    "aren't",
    "can't",
    "couldn't",
    "didn't",
    "doesn't",
    "don't",
    "hadn't",
    "hasn't",
    "haven't",
    "i'm",
    "i've",
    "isn't",
    "it's",
    "let's",
    "shouldn't",
    "that's",
    "there's",
    "they'll",
    "they're",
    "they've",
    "wasn't",
    "we've",
    "weren't",
    "what's",
    "won't",
    "wouldn't",
    "you'll",
    "you're",
    "you've",
];

/// Silence markers for S0 step 2 (lowercase).
pub(crate) const SILENCE_MARKERS: &[&str] = &[
    "(music)",
    "(silence)",
    "<|nospeech|>",
    "[blank_audio]",
    "[inaudible]",
    "[music]",
    "[no_speech]",
    "[silence]",
    "♪",
];

const SHIPPED_COMMON: &str = include_str!("wordlists/en_common.txt");

/// The common-word list used for `COMMON`, risky spellings and the S6 gate.
///
/// Sorted, deduplicated, lowercase. Tests pin commonness with [`CommonWords::with`] and
/// [`CommonWords::without`] (07 §6.9.1).
#[derive(Clone, Debug)]
pub struct CommonWords {
    words: Vec<Cow<'static, str>>,
    set: FxHashSet<Cow<'static, str>>,
}

impl CommonWords {
    /// The list shipped with the crate.
    pub fn shipped() -> Self {
        let mut words: Vec<Cow<'static, str>> = SHIPPED_COMMON
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(Cow::Borrowed)
            .collect();
        words.sort_unstable();
        words.dedup();
        let set = words.iter().cloned().collect();
        Self { words, set }
    }

    /// Returns the list plus `extra` words (folded to lowercase).
    pub fn with(mut self, extra: &[&str]) -> Self {
        self.words
            .extend(extra.iter().map(|w| Cow::Owned(w.to_lowercase())));
        self.words.sort_unstable();
        self.words.dedup();
        self.set = self.words.iter().cloned().collect();
        self
    }

    /// Returns the list minus `remove` words.
    pub fn without(mut self, remove: &[&str]) -> Self {
        self.words
            .retain(|w| !remove.iter().any(|r| r.eq_ignore_ascii_case(w)));
        self.set = self.words.iter().cloned().collect();
        self
    }

    pub fn contains(&self, folded: &str) -> bool {
        self.set.contains(folded)
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

impl Default for CommonWords {
    fn default() -> Self {
        Self::shipped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects every closed set (07 §6.10): `has` compares folded words byte for byte, so an
    // entry with a capital or a curly apostrophe silently never matches; sorted keeps them
    // duplicate-free and reviewable.
    #[test]
    fn static_sets_are_folded_and_sorted() {
        let sets: &[(&str, &[&str])] = &[
            ("FILLERS", FILLERS),
            ("DUP_SET", DUP_SET),
            ("DETERMINERS", DETERMINERS),
            ("NEG", NEG),
            ("QUANTIFIERS", QUANTIFIERS),
            ("PRONOUNS", PRONOUNS),
            ("QUANT", QUANT),
            ("ABBREVIATIONS", ABBREVIATIONS),
            ("WEEKDAYS", WEEKDAYS),
            ("MONTHS", MONTHS),
            ("DAYPARTS", DAYPARTS),
            ("QUANTITY_WORDS", QUANTITY_WORDS),
            ("YEAR_CUES", YEAR_CUES),
            ("LABEL_STOP", LABEL_STOP),
            ("OPENERS", OPENERS),
            ("APOSTROPHE_STRIP", APOSTROPHE_STRIP),
            ("SILENCE_MARKERS", SILENCE_MARKERS),
        ];
        for (name, set) in sets {
            assert!(set.windows(2).all(|w| w[0] < w[1]), "{name} is not sorted");
            for w in *set {
                assert_eq!(
                    *w,
                    crate::tokenize::fold_word(w),
                    "{name}: {w} is not folded"
                );
            }
        }
        let c = CommonWords::shipped();
        assert!(c.contains("the") && !c.contains("omarchy"));
    }
}
