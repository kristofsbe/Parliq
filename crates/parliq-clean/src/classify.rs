//! Word classifiers for Labs' scorer (09 §3.1 step A): the same closed sets the guards and
//! the protection map use (07 §6.2.4, §6.5), so a bench counts a negation or a number
//! exactly where cleanup would have protected one. Inputs are single words; folding
//! (lowercase, curly apostrophes) happens here.

use crate::{canon, itn, tokenize::fold_word, wordlists};

/// The word carries negation: `not`, `never`, `no one`'s `no`, or a contraction such as
/// `don't`/`dont`/`can't`/`won't` (G2's canonical expansion).
pub fn is_negation(word: &str) -> bool {
    let w = fold_word(word);
    canon::is_negation(&w)
        || wordlists::has(wordlists::NEG, &w)
        || w.ends_with("n't")
        || canon::words(&w, None).iter().any(|c| canon::is_negation(c))
}

/// A protection-map quantifier (`all`, `only`, `half`, `none`…).
pub fn is_quantifier(word: &str) -> bool {
    wordlists::has(wordlists::QUANTIFIERS, &fold_word(word))
}

/// A word of the spoken-number lexicon that is a value by itself (`seven`, `twenty`,
/// `hundred`, `million`), not a joiner (`a`, `and`, `point`).
pub fn is_number_word(word: &str) -> bool {
    itn::is_number_word(&fold_word(word))
}

/// A joiner that may sit inside a spoken number run (`and`, `point`, `a`, `oh`, `percent`).
pub fn is_number_joiner(word: &str) -> bool {
    let w = fold_word(word);
    itn::in_lexicon(&w) && !itn::is_number_word(&w)
}

/// The exact value of a spoken run (`["twenty", "five"]` → `"25"`, `["forty",
/// "percent"]` → `"40%"`), or `None` when the run isn't exactly one number.
pub fn spoken_value(words: &[&str]) -> Option<String> {
    let folded: Vec<String> = words
        .iter()
        .flat_map(|w| {
            fold_word(w)
                .split('-')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    let refs: Vec<&str> = folded.iter().map(String::as_str).collect();
    itn::parse(&refs, false).map(|p| {
        if p.percent {
            format!("{}%", p.value)
        } else {
            p.value
        }
    })
}

/// The value of a written number token (`25`, `2,500`, `3.5`, `40%`), or `None`.
pub fn written_value(token: &str) -> Option<String> {
    let t = token
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '%');
    let (body, pct) = match t.strip_suffix('%') {
        Some(b) => (b, true),
        None => (t, false),
    };
    let body = body.trim_end_matches('.');
    if body.is_empty() || !body.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let digits: String = body.chars().filter(|&c| c != ',').collect();
    if !digits.chars().all(|c| c.is_ascii_digit() || c == '.') || digits.matches('.').count() > 1 {
        return None;
    }
    let v = if digits.contains('.') {
        digits
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    } else {
        digits.trim_start_matches('0').to_owned()
    };
    let v = if v.is_empty() { "0".to_owned() } else { v };
    Some(if pct { format!("{v}%") } else { v })
}

/// A filler from the closed S3 set (`um`, `uh`, `erm`…).
pub fn is_filler(word: &str) -> bool {
    wordlists::has(wordlists::FILLERS, &fold_word(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 09 §3.3 equivalence rules: value-equal spoken and written numbers, contracted
    // negations, and the closed sets the scorer shares with 07.
    #[test]
    fn classify_cases() {
        assert!(is_negation("don't") && is_negation("dont") && is_negation("Never"));
        assert!(is_negation("can’t") && is_negation("without") && !is_negation("note"));
        assert_eq!(spoken_value(&["twenty", "five"]).as_deref(), Some("25"));
        assert_eq!(spoken_value(&["twenty-five"]).as_deref(), Some("25"));
        assert_eq!(spoken_value(&["forty", "percent"]).as_deref(), Some("40%"));
        assert_eq!(spoken_value(&["fifteen"]).as_deref(), Some("15"));
        assert_eq!(written_value("2,500").as_deref(), Some("2500"));
        assert_eq!(written_value("40%").as_deref(), Some("40%"));
        assert_eq!(written_value("3.50").as_deref(), Some("3.5"));
        assert_eq!(written_value("v2"), None);
        assert!(is_number_word("seven") && !is_number_word("and") && is_number_joiner("and"));
        assert!(is_quantifier("Only") && is_filler("um") && !is_filler("hum"));
    }
}
