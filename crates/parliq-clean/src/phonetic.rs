//! Phonetic keys for S6 snapping (07 §S6).
//!
//! An own implementation of the primary code of the public Double Metaphone algorithm,
//! reduced to the rules that matter for English vocabulary terms (initial silent
//! letters, `CH/SH/TH/PH/GH`, soft `C`/`G`, `-TIO-`, doubled letters). Vowels after
//! the first letter are dropped and an initial vowel codes as `A`.

fn is_vowel(c: u8) -> bool {
    matches!(c, b'A' | b'E' | b'I' | b'O' | b'U' | b'Y')
}

/// Primary phonetic code of one word, appended to `out` (S6 keys every word of a take;
/// no allocation for words up to 48 letters).
pub(crate) fn metaphone_into(word: &str, out: &mut String) {
    let mut stack = [0u8; 48];
    let mut n = 0usize;
    let mut overflow = false;
    for c in word.bytes().filter(u8::is_ascii_alphabetic) {
        if n == stack.len() {
            overflow = true;
            break;
        }
        stack[n] = c.to_ascii_uppercase();
        n += 1;
    }
    let heap: Vec<u8>;
    let w: &[u8] = if overflow {
        heap = word
            .bytes()
            .filter(u8::is_ascii_alphabetic)
            .map(|c| c.to_ascii_uppercase())
            .collect();
        &heap
    } else {
        &stack[..n]
    };
    let n = w.len();
    if n == 0 {
        return;
    }
    let at = |i: usize| -> u8 { w.get(i).copied().unwrap_or(0) };
    let mut i = 0;
    if n >= 2 && matches!(&w[..2], b"GN" | b"KN" | b"PN" | b"WR" | b"PS") {
        i = 1;
    } else if w[0] == b'X' {
        out.push('S');
        i = 1;
    } else if is_vowel(w[0]) || (matches!(w[0], b'W' | b'Y') && is_vowel(at(1))) {
        out.push('A');
        i = 1;
    }
    while i < n {
        let c = w[i];
        let next = at(i + 1);
        if c != b'C' && c == next {
            // Doubled consonants collapse.
            i += 1;
            continue;
        }
        match c {
            b'A' | b'E' | b'I' | b'O' | b'U' | b'Y' => {}
            b'B' => {
                if !(i + 1 == n && i > 0 && w[i - 1] == b'M') {
                    out.push('P');
                }
            }
            b'C' => {
                if next == b'H' {
                    out.push('X');
                    i += 1;
                } else if matches!(next, b'I' | b'E' | b'Y') {
                    out.push('S');
                } else {
                    out.push('K');
                    if matches!(next, b'K' | b'C' | b'Q') {
                        i += 1;
                    }
                }
            }
            b'D' => {
                if next == b'G' && matches!(at(i + 2), b'E' | b'I' | b'Y') {
                    out.push('J');
                    i += 2;
                } else {
                    out.push('T');
                    if next == b'T' {
                        i += 1;
                    }
                }
            }
            b'G' => {
                if next == b'H' {
                    if i == 0 {
                        out.push('K');
                    }
                    i += 1;
                } else if next == b'N' {
                    // Silent in -GN / -GNED.
                } else if matches!(next, b'E' | b'I' | b'Y') {
                    out.push('J');
                } else {
                    out.push('K');
                }
            }
            b'H' => {
                let prev_vowel = i == 0 || is_vowel(w[i - 1]);
                if prev_vowel && is_vowel(next) {
                    out.push('H');
                }
            }
            b'K' => {
                if !(i > 0 && w[i - 1] == b'C') {
                    out.push('K');
                }
            }
            b'P' => {
                if next == b'H' {
                    out.push('F');
                    i += 1;
                } else {
                    out.push('P');
                }
            }
            b'Q' => out.push('K'),
            b'S' => {
                if next == b'H' {
                    out.push('X');
                    i += 1;
                } else if next == b'I' && matches!(at(i + 2), b'O' | b'A') {
                    out.push('X');
                } else {
                    out.push('S');
                }
            }
            b'T' => {
                if next == b'I' && matches!(at(i + 2), b'O' | b'A') {
                    out.push('X');
                } else if next == b'H' {
                    out.push('0');
                    i += 1;
                } else if !(next == b'C' && at(i + 2) == b'H') {
                    out.push('T');
                }
            }
            b'V' => out.push('F'),
            b'W' => {
                if is_vowel(next) && i == 0 {
                    out.push('A');
                }
            }
            b'X' => out.push_str("KS"),
            b'Z' => out.push('S'),
            other => out.push(other as char),
        }
        i += 1;
    }
}

/// Concatenated primary codes of each word, no separators (07 §S6 step 3).
pub(crate) fn key(phrase: &str) -> String {
    let mut out = String::new();
    for w in phrase.split_whitespace() {
        metaphone_into(w, &mut out);
    }
    out
}

/// Levenshtein distance over chars (bytes when both are ASCII, no allocation for short
/// inputs).
pub(crate) fn lev(a: &str, b: &str) -> usize {
    if a.is_ascii() && b.is_ascii() && b.len() < 64 {
        return lev_seq(a.as_bytes(), b.as_bytes());
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    lev_seq(&a, &b)
}

fn lev_seq<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    let mut prev_buf = [0usize; 64];
    let mut cur_buf = [0usize; 64];
    let mut prev_vec;
    let mut cur_vec;
    let (prev, cur): (&mut [usize], &mut [usize]) = if b.len() < 64 {
        (&mut prev_buf[..=b.len()], &mut cur_buf[..=b.len()])
    } else {
        prev_vec = vec![0usize; b.len() + 1];
        cur_vec = vec![0usize; b.len() + 1];
        (&mut prev_vec[..], &mut cur_vec[..])
    };
    for (j, p) in prev.iter_mut().enumerate() {
        *p = j;
    }
    let (mut prev, mut cur) = (prev, cur);
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// `1 − lev / max(len)`; 1.0 for two empty strings.
pub(crate) fn similarity(a: &str, b: &str) -> f32 {
    let m = a.chars().count().max(b.chars().count());
    if m == 0 {
        return 1.0;
    }
    1.0 - lev(a, b) as f32 / m as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects the 07 §S6 worked example (C19) and the C20 near miss.
    #[test]
    fn worked_example() {
        assert_eq!(key("glado"), "KLT");
        assert_eq!(key("gladeo"), "KLT");
        assert_eq!(key("glide"), "KLT");
        let score = |span: &str, term: &str| {
            0.6 * similarity(&key(span), &key(term)) + 0.4 * similarity(span, term)
        };
        assert!((score("glado", "gladeo") - 0.933).abs() < 0.001);
        assert!((score("glide", "gladeo") - 0.867).abs() < 0.001);
    }
}
