//! Canonicalisation for G2, G4, G5(c) and G8 (07 §6.5 shared definitions).
//!
//! Every form `style.apostrophe_strip` can produce has a row, so stripping never changes
//! the canonical sequence. The four ambiguous stripped forms (`cant wont its lets`) are
//! resolved by provenance: they expand only when their source form had the apostrophe.

use crate::tokenize::fold_word;

const NEGATIONS: &[&str] = &[
    "neither", "never", "no", "nobody", "none", "nor", "not", "nothing", "nowhere", "without",
];

/// A canonical word that carries negation.
pub(crate) fn is_negation(w: &str) -> bool {
    crate::wordlists::has(NEGATIONS, w)
}

fn table(w: &str) -> Option<[&'static str; 2]> {
    Some(match w {
        "don't" | "dont" => ["do", "not"],
        "doesn't" | "doesnt" => ["does", "not"],
        "didn't" | "didnt" => ["did", "not"],
        "isn't" | "isnt" => ["is", "not"],
        "aren't" | "arent" => ["are", "not"],
        "wasn't" | "wasnt" => ["was", "not"],
        "weren't" | "werent" => ["were", "not"],
        "haven't" | "havent" => ["have", "not"],
        "hasn't" | "hasnt" => ["has", "not"],
        "hadn't" | "hadnt" => ["had", "not"],
        "wouldn't" | "wouldnt" => ["would", "not"],
        "couldn't" | "couldnt" => ["could", "not"],
        "shouldn't" | "shouldnt" => ["should", "not"],
        "can't" | "cannot" => ["can", "not"],
        "won't" => ["will", "not"],
        "shan't" => ["shall", "not"],
        "ain't" | "aint" => ["ain", "not"],
        "i'm" | "im" => ["i", "am"],
        "i've" | "ive" => ["i", "have"],
        "you're" | "youre" => ["you", "are"],
        "you've" | "youve" => ["you", "have"],
        "we've" | "weve" => ["we", "have"],
        "they're" | "theyre" => ["they", "are"],
        "they've" | "theyve" => ["they", "have"],
        "you'll" | "youll" => ["you", "will"],
        "they'll" | "theyll" => ["they", "will"],
        "we'll" => ["we", "will"],
        "we're" => ["we", "are"],
        "i'll" => ["i", "will"],
        "i'd" => ["i", "'d"],
        "we'd" => ["we", "'d"],
        "he'll" => ["he", "will"],
        "she'll" => ["she", "will"],
        "he'd" => ["he", "'d"],
        "she'd" => ["she", "'d"],
        "that's" | "thats" => ["that", "is"],
        "what's" | "whats" => ["what", "is"],
        "there's" | "theres" => ["there", "is"],
        "it's" => ["it", "is"],
        "let's" => ["let", "us"],
        _ => return None,
    })
}

/// Canonical words of one `Word` token. `source_form` is the source token an S8/S9
/// orthographic patch rewrote (provenance), if any.
pub(crate) fn words(token: &str, source_form: Option<&str>) -> Vec<String> {
    let src = source_form.map(fold_word);
    words_folded(&fold_word(token), src.as_deref())
}

/// How a folded word canonicalises, without the words themselves (`Doc` keeps one per
/// source token instead of allocating them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Canon {
    /// The folded word itself.
    Same,
    /// A fixed expansion.
    Pair([&'static str; 2]),
    /// `base` + `not` for a word ending in `n't` (base = the word minus `n't`).
    NotSplit,
}

/// The canonical form of folded word `w`; `src` is its folded source form (provenance).
pub(crate) fn classify(w: &str, src: Option<&str>) -> Canon {
    let provenance = |apos: &str| src == Some(apos);
    let expanded: Option<[&'static str; 2]> = match w {
        "cant" if provenance("can't") => Some(["can", "not"]),
        "wont" if provenance("won't") => Some(["will", "not"]),
        "its" if provenance("it's") => Some(["it", "is"]),
        "lets" if provenance("let's") => Some(["let", "us"]),
        "cant" | "wont" | "its" | "lets" => None,
        other => table(other),
    };
    if let Some(e) = expanded {
        return Canon::Pair(e);
    }
    if w.len() > 3 && w.ends_with("n't") {
        return Canon::NotSplit;
    }
    Canon::Same
}

/// The words of `classify(w, ..)` for folded word `w`: one or two.
pub(crate) fn canon_words(w: &str, c: Canon) -> ([&str; 2], usize) {
    match c {
        Canon::Same => ([w, ""], 1),
        Canon::Pair(p) => (p, 2),
        Canon::NotSplit => ([&w[..w.len() - 3], "not"], 2),
    }
}

/// [`words`] for an already folded token and source form.
pub(crate) fn words_folded(w: &str, src: Option<&str>) -> Vec<String> {
    let (ws, n) = canon_words(w, classify(w, src));
    ws[..n].iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects C25, C84, C85: AIT stripping is invisible after canonicalisation, and the
    // ambiguous stripped forms resolve by provenance only.
    #[test]
    fn provenance_and_table() {
        assert_eq!(words("don't", None), words("dont", Some("don't")));
        assert_eq!(words("You've", None), words("youve", Some("You've")));
        assert_eq!(words("cant", Some("can't")), vec!["can", "not"]);
        assert_eq!(words("cant", None), vec!["cant"]);
        assert_eq!(words("its", Some("it's")), vec!["it", "is"]);
        assert_eq!(words("its", None), vec!["its"]);
        assert_eq!(words("mustn't", None), vec!["must", "not"]);
        assert!(NEGATIONS.windows(2).all(|w| w[0] < w[1]));
    }
}
