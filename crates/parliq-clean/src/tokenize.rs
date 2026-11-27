//! S0 steps 5–6 (07 §6.3): tokenizer, code/link detection, sentence segmentation.
//!
//! The same tokenizer runs on the source and on every rendered candidate (07 §6.4 step 3),
//! so render bugs can't hide behind provenance. No regex crate: every pattern is a small
//! hand-written matcher.

use std::ops::Range;
use std::sync::OnceLock;
use unicode_normalization::char::canonical_combining_class;

use crate::fasthash::FxHashMap;
use crate::wordlists::{ABBREVIATIONS, FILLERS, NEG, PRONOUNS, QUANTIFIERS, has};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokKind {
    Word,
    Number,
    Code,
    Punct,
    Space,
    Newline,
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct TokFlags: u32 {
        const NEGATION = 1 << 0;
        const QUANTIFIER = 1 << 1;
        const PRONOUN = 1 << 2;
        const SENTENCE_START = 1 << 3;
        const ASR_CAPITAL = 1 << 4;
        const LOW_CONF = 1 << 5;
        const COMMON = 1 << 6;
        const ACRONYM = 1 << 7;
        const FILLER_FORM = 1 << 8;
        const IN_QUOTE = 1 << 9;
        /// This token closes a sentence (last closer of a run, or `\n`).
        const SENT_END = 1 << 10;
        /// Part of a line-leading list marker (`1.`, `2)`, `-`, `*`, `•`).
        const LIST_MARKER = 1 << 11;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Token {
    pub span: Range<u32>,
    pub kind: TokKind,
    pub flags: TokFlags,
    /// Index into the aligned word timings (source tokens only).
    pub word: Option<u16>,
    /// Sentence index (S0 step 6).
    pub sent: u32,
}

impl Token {
    pub fn text<'s>(&self, s: &'s str) -> &'s str {
        &s[self.span.start as usize..self.span.end as usize]
    }
    pub fn is_content(&self) -> bool {
        matches!(self.kind, TokKind::Word | TokKind::Number | TokKind::Code)
    }
    pub fn is_ws(&self) -> bool {
        matches!(self.kind, TokKind::Space | TokKind::Newline)
    }
    pub fn has(&self, f: TokFlags) -> bool {
        self.flags.contains(f)
    }
}

const OPENERS: &[char] = &['(', '[', '{', '"', '“', '‘', '\''];

fn is_opener(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '"' | '“' | '‘' | '\'')
}

fn is_closer(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '!' | '?' | '…' | ')' | ']' | '}' | '"' | '”' | '’' | '\''
    )
}

pub(crate) fn is_mark(c: char) -> bool {
    canonical_combining_class(c) != 0
}

fn is_lnm(c: char) -> bool {
    c.is_alphanumeric() || is_mark(c)
}

fn is_ln(c: char) -> bool {
    c.is_alphanumeric()
}

/// Lowercase, `’` → `'` (07 §6.2.1 folding for one word).
pub(crate) fn fold_word(w: &str) -> String {
    if w.is_ascii() {
        return w.to_ascii_lowercase();
    }
    let mut s = String::with_capacity(w.len());
    fold_word_into(w, &mut s);
    s
}

/// [`fold_word`], appended to `out`.
pub(crate) fn fold_word_into(w: &str, out: &mut String) {
    if w.is_ascii() {
        out.extend(w.bytes().map(|b| char::from(b.to_ascii_lowercase())));
        return;
    }
    for c in w.chars() {
        if c == '’' {
            out.push('\'');
        } else {
            out.extend(c.to_lowercase());
        }
    }
}

/// Calls `f` with the folded word, without allocating for short ASCII words.
pub(crate) fn with_fold<R>(w: &str, f: impl FnOnce(&str) -> R) -> R {
    if w.len() <= 32 && w.is_ascii() {
        let mut buf = [0u8; 32];
        for (i, b) in w.bytes().enumerate() {
            buf[i] = b.to_ascii_lowercase();
        }
        f(std::str::from_utf8(&buf[..w.len()]).unwrap_or(""))
    } else {
        f(&fold_word(w))
    }
}

/// Tokenizes `text` into `out` (cleared first).
pub(crate) fn tokenize(text: &str, out: &mut Vec<Token>) {
    out.clear();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = next_char(text, i);
        if c == '\n' {
            out.push(tok(i, i + 1, TokKind::Newline));
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            let start = i;
            while i < bytes.len() {
                let d = next_char(text, i);
                if d == '\n' || !d.is_whitespace() {
                    break;
                }
                i += d.len_utf8();
            }
            out.push(tok(start, i, TokKind::Space));
            continue;
        }
        let start = i;
        while i < bytes.len() {
            let d = next_char(text, i);
            if d.is_whitespace() {
                break;
            }
            i += d.len_utf8();
        }
        tokenize_chunk(text, start, i, out);
    }
    flag_tokens(text, out);
}

fn next_char(s: &str, i: usize) -> char {
    match s.as_bytes().get(i) {
        Some(&b) if b.is_ascii() => char::from(b),
        _ => s[i..].chars().next().unwrap_or(' '),
    }
}

fn tok(a: usize, b: usize, kind: TokKind) -> Token {
    Token {
        span: a as u32..b as u32,
        kind,
        flags: TokFlags::empty(),
        word: None,
        sent: 0,
    }
}

fn tokenize_chunk(text: &str, start: usize, end: usize, out: &mut Vec<Token>) {
    let chunk = &text[start..end];
    // Peel leading openers.
    let mut a = 0usize;
    for (j, c) in chunk.char_indices() {
        if is_opener(c) {
            out.push(tok(start + j, start + j + c.len_utf8(), TokKind::Punct));
            a = j + c.len_utf8();
        } else {
            break;
        }
    }
    // Peel trailing closers (a final `'` stays on a core ending in `s`: `takes'`).
    let mut b = chunk.len();
    while b > a {
        let Some(c) = chunk[a..b].chars().next_back() else {
            break;
        };
        if !is_closer(c) {
            break;
        }
        if (c == '\'' || c == '’') && {
            let core = &chunk[a..b - c.len_utf8()];
            core.ends_with('s') || core.ends_with('S')
        } {
            break;
        }
        b -= c.len_utf8();
    }
    if b > a {
        let core = &chunk[a..b];
        let base = start + a;
        // Fast path for the common core, a plain ASCII word (`classify_core` → None and
        // `split_words` → one `Word`).
        let cb = core.as_bytes();
        if cb.iter().all(u8::is_ascii_alphabetic) && !cb[1..].iter().any(u8::is_ascii_uppercase) {
            out.push(tok(base, base + core.len(), TokKind::Word));
        } else {
            match classify_core(core) {
                Some(kind) => out.push(tok(base, base + core.len(), kind)),
                None => split_words(core, base, out),
            }
        }
    }
    for (j, c) in chunk[b..].char_indices() {
        let s = start + b + j;
        out.push(tok(s, s + c.len_utf8(), TokKind::Punct));
    }
}

/// Splits an unclassified core into `Word` tokens and `Punct` for the rest.
fn split_words(core: &str, base: usize, out: &mut Vec<Token>) {
    if core.is_ascii() {
        split_words_on(
            core,
            base,
            out,
            |k| core.as_bytes().get(k).map(|&b| (k, b as char)),
            core.len(),
        );
    } else {
        let chars: Vec<(usize, char)> = core.char_indices().collect();
        split_words_on(core, base, out, |k| chars.get(k).copied(), chars.len());
    }
}

fn split_words_on(
    core: &str,
    base: usize,
    out: &mut Vec<Token>,
    at: impl Fn(usize) -> Option<(usize, char)>,
    n: usize,
) {
    let ch = |k: usize| at(k).map_or('\0', |x| x.1);
    let mut k = 0;
    while k < n {
        let (j, c) = at(k).unwrap_or((core.len(), '\0'));
        if !is_lnm(c) {
            out.push(tok(base + j, base + j + c.len_utf8(), TokKind::Punct));
            k += 1;
            continue;
        }
        let s = j;
        while k < n && is_lnm(ch(k)) {
            k += 1;
        }
        // (?:['’]\p{L}+)*
        while k + 1 < n && (ch(k) == '\'' || ch(k) == '’') && ch(k + 1).is_alphabetic() {
            k += 1;
            while k < n && ch(k).is_alphabetic() {
                k += 1;
            }
        }
        // (?:-[\p{L}\p{N}]+)*
        while k + 1 < n && ch(k) == '-' && is_ln(ch(k + 1)) {
            k += 1;
            while k < n && is_ln(ch(k)) {
                k += 1;
            }
        }
        // Plural possessive: a final `'` stays on a word ending in `s` (`takes'`).
        if k + 1 == n && matches!(ch(k), '\'' | '’') && matches!(ch(k - 1), 's' | 'S') {
            k += 1;
        }
        let e = at(k).map_or(core.len(), |x| x.0);
        let w = &core[s..e];
        let kind = if w.bytes().all(|c| c.is_ascii_digit()) {
            TokKind::Number
        } else {
            TokKind::Word
        };
        out.push(tok(base + s, base + e, kind));
    }
}

/// The S0 core classification table (07 §6.3 step 5). `None` = split into words.
pub(crate) fn classify_core(core: &str) -> Option<TokKind> {
    // Plain words (letters, apostrophes, inner hyphens) are never code or numbers.
    let plain = if core.is_ascii() {
        let b = core.as_bytes();
        b.iter().all(|&c| c.is_ascii_alphabetic() || c == b'\'')
            && !b.iter().skip(1).any(u8::is_ascii_uppercase)
    } else {
        core.chars()
            .all(|c| c.is_alphabetic() || c == '\'' || c == '’')
            && !core.chars().skip(1).any(|c| c.is_uppercase())
    };
    if plain {
        return None;
    }
    if is_url(core)
        || is_email(core)
        || is_handle(core)
        || is_path(core)
        || is_file_name(core)
        || is_identifier(core)
    {
        return Some(TokKind::Code);
    }
    if is_ordinal_or_decade(core) {
        return Some(TokKind::Number);
    }
    if is_mixed_alnum(core) {
        return Some(TokKind::Code);
    }
    if is_number(core) {
        return Some(TokKind::Number);
    }
    None
}

fn is_url(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix("www.") {
        return !rest.is_empty();
    }
    let Some(p) = s.find("://") else {
        return false;
    };
    let scheme = &s[..p];
    let mut cs = scheme.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        && s.len() > p + 3
}

fn is_email(s: &str) -> bool {
    let mut parts = s.split('@');
    let (Some(user), Some(host), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if user.is_empty() {
        return false;
    }
    let Some(dot) = host.rfind('.') else {
        return false;
    };
    let tld = &host[dot + 1..];
    dot > 0 && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
}

fn is_handle(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some('@' | '#')) && {
        let rest = cs.as_str();
        !rest.is_empty() && rest.chars().all(|c| is_ln(c) || c == '_' || c == '-')
    }
}

fn is_path(s: &str) -> bool {
    s.chars().count() >= 2
        && (s.starts_with('/')
            || s.starts_with("~/")
            || s.starts_with("./")
            || s.starts_with("../"))
}

fn is_file_name(s: &str) -> bool {
    if !s.contains('.') {
        return false;
    }
    let seg_ok =
        |g: &str| g.chars().count() >= 2 && g.chars().all(|c| is_ln(c) || c == '_' || c == '-');
    if !s.split('.').all(seg_ok) {
        return false;
    }
    let ext = s.rsplit('.').next().unwrap_or("");
    let mut cs = ext.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic())
        && ext.len() <= 8
        && cs.all(|c| c.is_ascii_alphanumeric())
}

fn is_identifier(s: &str) -> bool {
    // `_` between alphanumerics.
    if s.contains('_') {
        let mut prev: [char; 2] = ['\0', '\0'];
        for c in s.chars() {
            if prev[1] == '_' && prev[0].is_alphanumeric() && c.is_alphanumeric() {
                return true;
            }
            prev = [prev[1], c];
        }
    }
    if s.contains("::") || s.contains("()") || s.contains("=>") {
        return true;
    }
    let mut cs = s.chars();
    match cs.next() {
        // camelCase: ^[a-z]+[A-Z][\p{L}\p{N}]*$
        Some(c) if c.is_ascii_lowercase() => {
            let rest = cs.as_str();
            let lower = rest.chars().take_while(char::is_ascii_lowercase).count();
            let mut tail = rest[lower..].chars();
            if tail.next().is_some_and(|c| c.is_ascii_uppercase()) && tail.all(is_ln) {
                return true;
            }
        }
        // PascalCase compound: ^[A-Z][a-z]+[A-Z][\p{L}\p{N}]*$
        Some(c) if c.is_ascii_uppercase() => {
            let rest = cs.as_str();
            let lower = rest.chars().take_while(char::is_ascii_lowercase).count();
            let mut tail = rest[lower..].chars();
            if lower >= 1 && tail.next().is_some_and(|c| c.is_ascii_uppercase()) && tail.all(is_ln)
            {
                return true;
            }
        }
        // Flag: ^--?[a-z][\w-]*$
        Some('-') => {
            let body = s
                .strip_prefix("--")
                .or_else(|| s.strip_prefix('-'))
                .unwrap_or("");
            let mut bs = body.chars();
            if bs.next().is_some_and(|c| c.is_ascii_lowercase())
                && bs.all(|c| c.is_alphanumeric() || c == '_' || c == '-')
            {
                return true;
            }
        }
        _ => {}
    }
    false
}

fn is_ordinal_or_decade(s: &str) -> bool {
    let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let rest = &s[digits..];
    matches!(rest, "st" | "nd" | "rd" | "th" | "s")
}

fn is_mixed_alnum(s: &str) -> bool {
    let mut cs = s.chars();
    if !cs.next().is_some_and(is_ln) {
        return false;
    }
    if !s.chars().all(|c| is_ln(c) || c == '-') {
        return false;
    }
    s.chars().any(char::is_alphabetic) && s.chars().any(|c| c.is_ascii_digit())
}

/// `Number` patterns (07 §6.3): grouped or plain digits, optional sign, currency,
/// decimals and `%`.
pub(crate) fn is_number(s: &str) -> bool {
    let mut t = s;
    t = t.strip_prefix(['+', '-']).unwrap_or(t);
    t = t.strip_prefix(['$', '€', '£']).unwrap_or(t);
    t = t.strip_suffix('%').unwrap_or(t);
    let (int, frac) = match t.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (t, None),
    };
    if let Some(f) = frac
        && (f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    if int.is_empty() {
        return false;
    }
    if int.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // Grouped: \d{1,3}(,\d{3})+
    let groups: Vec<&str> = int.split(',').collect();
    groups.len() >= 2
        && (1..=3).contains(&groups[0].len())
        && groups.iter().all(|g| g.bytes().all(|b| b.is_ascii_digit()))
        && groups[1..].iter().all(|g| g.len() == 3)
}

fn is_marker_chunk(chunk: &str) -> bool {
    if matches!(chunk, "-" | "*" | "•") {
        return true;
    }
    let d = chunk.chars().take_while(|c| c.is_ascii_digit()).count();
    d > 0 && d + 1 == chunk.len() && (chunk.ends_with('.') || chunk.ends_with(')'))
}

const CLASS_NEG: u8 = 1;
const CLASS_QUANTIFIER: u8 = 2;
const CLASS_PRONOUN: u8 = 4;
const CLASS_FILLER: u8 = 8;

/// Pronoun contractions that flag `PRONOUN` (G4 canonicalises them to the pronoun).
const PRONOUN_CONTRACTIONS: &[&str] = &[
    "i'm", "i've", "i'll", "i'd", "we're", "we've", "we'll", "we'd", "you're", "you've", "you'll",
    "you'd",
];

/// Closed-set membership of one folded word (NEG, QUANTIFIERS, PRONOUNS plus their
/// contractions, FILLERS) in one hash lookup. The tokenizer flags every word of the source
/// and of every rendered candidate, so this runs a few thousand times per take.
fn word_class(low: &str) -> u8 {
    static TABLE: OnceLock<FxHashMap<&'static str, u8>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut m = FxHashMap::default();
        for (set, bit) in [
            (NEG, CLASS_NEG),
            (QUANTIFIERS, CLASS_QUANTIFIER),
            (PRONOUNS, CLASS_PRONOUN),
            (PRONOUN_CONTRACTIONS, CLASS_PRONOUN),
            (FILLERS, CLASS_FILLER),
        ] {
            for w in set {
                *m.entry(*w).or_insert(0) |= bit;
            }
        }
        m
    });
    table.get(low).copied().unwrap_or(0)
}

/// Computes chunk-level flags: word flags, list markers, sentence ends and starts.
fn flag_tokens(text: &str, toks: &mut [Token]) {
    // Word flags.
    for t in toks.iter_mut() {
        if t.kind != TokKind::Word && t.kind != TokKind::Code {
            continue;
        }
        let w = t.text(text);
        let mut f = TokFlags::empty();
        let (upper_first, letters, any_lower) = if w.is_ascii() {
            let b = w.as_bytes();
            (
                b.first().is_some_and(u8::is_ascii_uppercase),
                b.iter().filter(|c| c.is_ascii_alphabetic()).count(),
                b.iter().any(u8::is_ascii_lowercase),
            )
        } else {
            (
                w.chars().next().is_some_and(char::is_uppercase),
                w.chars().filter(|c| c.is_alphabetic()).count(),
                w.chars().any(char::is_lowercase),
            )
        };
        if upper_first {
            f |= TokFlags::ASR_CAPITAL;
        }
        if letters >= 2 && !any_lower {
            f |= TokFlags::ACRONYM;
        }
        if t.kind == TokKind::Word {
            with_fold(w, |low| {
                let class = word_class(low);
                if class & CLASS_NEG != 0 || low.ends_with("n't") {
                    f |= TokFlags::NEGATION;
                }
                if class & CLASS_QUANTIFIER != 0 {
                    f |= TokFlags::QUANTIFIER;
                }
                if class & CLASS_PRONOUN != 0 {
                    f |= TokFlags::PRONOUN;
                }
                if class & CLASS_FILLER != 0 {
                    let mut cs = w.chars();
                    let first_ok = cs.next().is_some();
                    if first_ok && cs.all(char::is_lowercase) {
                        f |= TokFlags::FILLER_FORM;
                    }
                }
            });
        }
        t.flags |= f;
    }
    // Chunk boundaries: indexes of tokens grouped by maximal non-whitespace runs.
    let n = toks.len();
    let mut chunk_start = 0usize;
    let mut line_start = true;
    let mut next_is_marker_follow = false;
    let mut sent = 0u32;
    let mut sentence_has_content = false;
    let mut k = 0usize;
    while k < n {
        if toks[k].is_ws() {
            if toks[k].kind == TokKind::Newline {
                toks[k].sent = sent;
                toks[k].flags |= TokFlags::SENT_END;
                if sentence_has_content {
                    sent += 1;
                    sentence_has_content = false;
                }
                line_start = true;
            } else {
                toks[k].sent = sent;
            }
            k += 1;
            chunk_start = k;
            continue;
        }
        // Gather the chunk [chunk_start, chunk_end).
        let mut chunk_end = k;
        while chunk_end < n && !toks[chunk_end].is_ws() {
            chunk_end += 1;
        }
        let ctext =
            &text[toks[chunk_start].span.start as usize..toks[chunk_end - 1].span.end as usize];
        let followed_by_ws = chunk_end == n || toks[chunk_end].is_ws();
        let is_marker = line_start && is_marker_chunk(ctext) && chunk_end < n && followed_by_ws;
        line_start = false;
        if is_marker {
            for t in &mut toks[chunk_start..chunk_end] {
                t.flags |= TokFlags::LIST_MARKER;
                t.sent = sent;
            }
            next_is_marker_follow = true;
            k = chunk_end;
            continue;
        }
        // Sentence end inside this chunk: trailing closer run containing . ! ? …
        let mut end_at: Option<usize> = None;
        if followed_by_ws {
            let mut j = chunk_end;
            let mut saw_end = false;
            while j > chunk_start && toks[j - 1].kind == TokKind::Punct {
                let p = toks[j - 1].text(text);
                if !p.chars().next().is_some_and(is_closer) {
                    break;
                }
                if matches!(p, "." | "!" | "?" | "…") {
                    saw_end = true;
                }
                j -= 1;
            }
            if saw_end {
                // Abbreviation exception: the core before a single `.`.
                let core_end = toks[j].span.start as usize;
                let core_start = toks[chunk_start].span.start as usize;
                let core = text[core_start..core_end].trim_start_matches(OPENERS);
                let first_closer = toks[j].text(text);
                let abbrev =
                    first_closer == "." && !core.is_empty() && has(ABBREVIATIONS, &fold_word(core));
                if !abbrev {
                    end_at = Some(chunk_end - 1);
                }
            }
        }
        for t in &mut toks[chunk_start..chunk_end] {
            t.sent = sent;
            if t.is_content() {
                if !sentence_has_content || next_is_marker_follow {
                    t.flags |= TokFlags::SENTENCE_START;
                }
                sentence_has_content = true;
                next_is_marker_follow = false;
            }
        }
        if let Some(e) = end_at {
            toks[e].flags |= TokFlags::SENT_END;
            if sentence_has_content {
                sent += 1;
                sentence_has_content = false;
            }
        }
        k = chunk_end;
        chunk_start = k;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Vec<(String, TokKind)> {
        let mut v = Vec::new();
        tokenize(s, &mut v);
        v.iter()
            .filter(|t| t.kind != TokKind::Space)
            .map(|t| (t.text(s).to_string(), t.kind))
            .collect()
    }

    // Protects the S0 classification table (07 §6.3 step 5) that C26, C54, C57, C89 rely on.
    #[test]
    fn classify_table() {
        use TokKind::*;
        let cases: &[(&str, TokKind)] = &[
            ("https://github.com/anomalyco/hex", Code),
            ("www.example.com", Code),
            ("me@parliq.app", Code),
            ("@kristof", Code),
            ("#tag", Code),
            ("~/bin", Code),
            ("./run.sh", Code),
            ("AGENTS.md", Code),
            ("er_rate", Code),
            ("macOS", Code),
            ("iPhone", Code),
            ("AppKit", Code),
            ("GitHub", Code),
            ("--release", Code),
            ("mbp-m1", Code),
            ("M1", Code),
            ("t3code", Code),
            ("Qwen3", Code),
            ("4K", Code),
            ("1st", Number),
            ("1990s", Number),
            ("12,000", Number),
            ("$5", Number),
            ("40%", Number),
            ("3.14", Number),
            ("hello", Word),
            ("don't", Word),
            ("twenty-five", Word),
        ];
        for (s, want) in cases {
            let got = kinds(s);
            assert_eq!(got.len(), 1, "{s}: {got:?}");
            assert_eq!(got[0].1, *want, "{s}");
        }
        // `e.g`, `i.e`, `U.S` are words, not file names (every segment must be ≥ 2 chars).
        for s in ["e.g", "i.e", "U.S"] {
            assert!(kinds(s).iter().all(|(_, k)| *k != Code), "{s}");
        }
        // Peeling: closers and openers become Punct; plural possessive keeps its quote.
        assert_eq!(
            kinds("(\"takes'\"),"),
            vec![
                ("(".into(), Punct),
                ("\"".into(), Punct),
                ("takes'".into(), Word),
                ("\"".into(), Punct),
                (")".into(), Punct),
                (",".into(), Punct)
            ]
        );
    }

    // Protects S0 step 6 sentence ends (G7c counts, S4 same-sentence check, S8 starts).
    #[test]
    fn sentence_ends() {
        let cases: &[(&str, u32)] = &[
            ("One. Two.", 2),
            ("Use e.g. this one.", 1),
            ("Check AGENTS.md now.", 1),
            ("1. ship it\n2. bench it", 2),
            ("Wait?! Really…", 2),
            ("no terminal mark", 1),
        ];
        for (s, want) in cases {
            let mut v = Vec::new();
            tokenize(s, &mut v);
            let sents: std::collections::BTreeSet<u32> = v
                .iter()
                .filter(|t| t.is_content())
                .map(|t| t.sent)
                .collect();
            assert_eq!(sents.len() as u32, *want, "{s}");
        }
        let mut v = Vec::new();
        let s = "1. ship it\n2. bench it";
        tokenize(s, &mut v);
        let starts: Vec<&str> = v
            .iter()
            .filter(|t| t.has(TokFlags::SENTENCE_START))
            .map(|t| t.text(s))
            .collect();
        assert_eq!(starts, vec!["ship", "bench"]);
    }
}
