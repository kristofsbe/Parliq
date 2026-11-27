//! Per-take source analysis (S0 steps 5–7): tokens, word timings, protection map.

use parliq_core::text::ProtectedKind;
use parliq_core::{Transcript, WordToken};
use std::ops::Range;
use unicode_normalization::UnicodeNormalization;

use crate::itn;
use crate::normalize::OffsetMap;
use crate::rules::{EntryKind, Rules, fold_with_map};
use crate::tokenize::{TokFlags, TokKind, Token, fold_word, fold_word_into, tokenize};
use crate::wordlists::{MONTHS, YEAR_CUES, has};

#[derive(Clone, Debug)]
pub(crate) struct WordTiming {
    pub samples: Option<Range<u64>>,
    pub confidence: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Protected {
    pub span: Range<u32>,
    pub kind: ProtectedKind,
}

#[derive(Clone, Debug)]
pub(crate) struct TermSpan {
    pub span: Range<u32>,
    pub term: u32,
}

/// One item of a token sequence, for grammar runs over source, `src′` or `out`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Item<'a> {
    pub text: &'a str,
    pub kind: TokKind,
    /// Separated from the previous item by spaces only (no punctuation, no newline).
    pub joined: bool,
    /// A `Word` whose every hyphen part is a number-lexicon word ([`lexicon_token`]).
    pub lex: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct NumSeg {
    /// Item indices.
    pub items: Range<usize>,
    pub value: String,
    pub percent: bool,
}

pub(crate) struct Doc<'s> {
    pub src: &'s str,
    pub toks: Vec<Token>,
    /// Folded (lowercase, `’` → `'`) text of every content/punct token, back to back;
    /// `low_ends[i]` is token `i`'s end in it (whitespace tokens fold to "").
    lows: String,
    low_ends: Vec<u32>,
    /// Token index + 1 of the token starting at each source byte, 0 for none
    /// (`tok_starting_at` runs for every word of every decorator view and candidate).
    start_tok: Vec<u32>,
    /// The word token is a number-lexicon word (`lexicon_token`), once per take.
    pub lex: Vec<bool>,
    /// Bit `1 << kind` for every protected span intersecting the token.
    pub tok_prot: Vec<u8>,
    /// Canonical form per word token (07 §6.5 canonicalisation, no provenance); read
    /// through [`Doc::canon_words`].
    canon: Vec<crate::canon::Canon>,
    pub timings: Vec<WordTiming>,
    pub prot: Vec<Protected>,
    pub terms: Vec<TermSpan>,
    pub quotes: Vec<Range<u32>>,
    /// Source has any of `. , ; : ! ?`.
    pub punctuated: bool,
    pub folded: String,
    pub fmap: Vec<u32>,
    /// Word-boundary key matches in source coordinates: (entry, span).
    pub matches: Vec<(usize, Range<u32>)>,
    pub byte_range_fallback: u32,
    pub unaligned: u32,
}

fn is_boundary_char(c: Option<char>) -> bool {
    match c {
        None => true,
        Some(c) => !(c.is_alphanumeric() || c == '_' || c == '\u{200d}'),
    }
}

/// True when `src[span]` starts and ends on word boundaries (07 §S5 filtering).
pub(crate) fn on_word_boundaries(src: &str, span: &Range<u32>) -> bool {
    let (a, b) = (span.start as usize, span.end as usize);
    let before = src[..a].chars().next_back();
    let after = src[b..].chars().next();
    is_boundary_char(before) && is_boundary_char(after)
}

const PEEL_OPEN: &[char] = &['(', '[', '{', '"', '“', '‘', '\''];
const PEEL_CLOSE: &[char] = &[
    '.', ',', ';', ':', '!', '?', '…', ')', ']', '}', '"', '”', '’', '\'',
];

fn low_of<'a>(lows: &'a str, ends: &[u32], i: usize) -> &'a str {
    let a = if i == 0 { 0 } else { ends[i - 1] as usize };
    &lows[a..ends[i] as usize]
}

fn strip_peel(s: &str) -> &str {
    s.trim_start_matches(PEEL_OPEN).trim_end_matches(PEEL_CLOSE)
}

impl<'s> Doc<'s> {
    pub fn build(
        src: &'s str,
        map: &OffsetMap,
        tr: &Transcript,
        rules: &Rules,
        low_conf: f32,
    ) -> Self {
        let mut toks = Vec::with_capacity(src.len() / 4 + 4);
        tokenize(src, &mut toks);
        let mut lows = String::with_capacity(src.len());
        let mut low_ends = Vec::with_capacity(toks.len());
        let mut start_tok = vec![0u32; src.len()];
        for (i, t) in toks.iter().enumerate() {
            if !t.is_ws() {
                fold_word_into(t.text(src), &mut lows);
            }
            low_ends.push(lows.len() as u32);
            if let Some(s) = start_tok.get_mut(t.span.start as usize) {
                *s = i as u32 + 1;
            }
        }
        let mut d = Doc {
            src,
            toks,
            lows,
            low_ends,
            start_tok,
            tok_prot: Vec::new(),
            lex: Vec::new(),
            canon: Vec::new(),
            timings: Vec::new(),
            prot: Vec::new(),
            terms: Vec::new(),
            quotes: Vec::new(),
            punctuated: false,
            folded: String::new(),
            fmap: Vec::new(),
            matches: Vec::new(),
            byte_range_fallback: 0,
            unaligned: 0,
        };
        d.punctuated = d.toks.iter().any(|t| {
            t.kind == TokKind::Punct && matches!(t.text(src), "." | "," | ";" | ":" | "!" | "?")
        });
        d.lex = d
            .toks
            .iter()
            .map(|t| t.kind == TokKind::Word && lexicon_token(t.text(src)))
            .collect();
        d.align_words(map, &tr.words, low_conf);
        for (i, t) in d.toks.iter_mut().enumerate() {
            if t.kind == TokKind::Word && rules.common.contains(low_of(&d.lows, &d.low_ends, i)) {
                t.flags |= TokFlags::COMMON;
            }
        }
        d.canon = (0..d.toks.len())
            .map(|i| crate::canon::classify(d.low(i), None))
            .collect();
        fold_with_map(src, &mut d.folded, &mut d.fmap);
        d.find_matches(rules);
        d.find_quotes();
        d.build_protection(rules);
        d
    }

    fn align_words(&mut self, map: &OffsetMap, words: &[WordToken], low_conf: f32) {
        let src = self.src;
        let mut cursor = 0u32;
        let mut tcur = 0usize;
        for w in words {
            let stripped_word = strip_peel(w.text.trim());
            let mut found: Option<Range<u32>> = None;
            if let Some(r) = &w.byte_range {
                let raw_ok = r.start <= r.end
                    && (r.end as usize) <= map.segs.last().map_or(0, |s| s.raw.end as usize);
                if raw_ok {
                    let a = map.map_start(r.start);
                    let b = map.map_end(r.end);
                    if a >= cursor
                        && a <= b
                        && (b as usize) <= src.len()
                        && src.is_char_boundary(a as usize)
                        && src.is_char_boundary(b as usize)
                    {
                        let got = strip_peel(&src[a as usize..b as usize]);
                        if got == stripped_word || got.nfc().eq(stripped_word.nfc()) {
                            found = Some(a..b);
                        }
                    }
                }
                if found.is_none() {
                    self.byte_range_fallback += 1;
                }
            }
            if found.is_none() && !stripped_word.is_empty() {
                found = search_forward(src, cursor as usize, stripped_word);
            }
            match found {
                Some(r) => {
                    cursor = r.end;
                    let idx = self.timings.len() as u16;
                    self.timings.push(WordTiming {
                        samples: w.samples.as_ref().map(|s| s.start.0..s.end.0),
                        confidence: w.confidence,
                    });
                    while tcur < self.toks.len() && self.toks[tcur].span.end <= r.start {
                        tcur += 1;
                    }
                    let mut k = tcur;
                    while k < self.toks.len() && self.toks[k].span.start < r.end {
                        let t = &mut self.toks[k];
                        k += 1;
                        if t.word.is_none() && !t.is_ws() {
                            t.word = Some(idx);
                            if t.is_content() && w.confidence.is_some_and(|c| c < low_conf) {
                                t.flags |= TokFlags::LOW_CONF;
                            }
                        }
                    }
                }
                None => self.unaligned += 1,
            }
        }
    }

    fn find_matches(&mut self, rules: &Rules) {
        let mut raw = Vec::new();
        rules.find_all(&self.folded, &mut raw);
        let flen = self.folded.len();
        for (e, r) in raw {
            let a = self.fmap[r.start];
            let b = if r.end >= flen {
                self.src.len() as u32
            } else {
                self.fmap[r.end]
            };
            let span = a..b;
            if a < b && on_word_boundaries(self.src, &span) {
                self.matches.push((e, span));
            }
        }
        self.matches
            .sort_by_key(|(e, s)| (s.start, std::cmp::Reverse(s.end), *e));
    }

    fn find_quotes(&mut self) {
        let s = self.src;
        // Every quote opens on one of these; most takes have none.
        if !s.contains(['"', '“', '`']) {
            return;
        }
        let chars: Vec<(usize, char)> = s.char_indices().collect();
        let mut k = 0;
        while k < chars.len() {
            let (i, c) = chars[k];
            let close = match c {
                '"' => '"',
                '“' => '”',
                '`' => '`',
                _ => {
                    k += 1;
                    continue;
                }
            };
            let prev = if k == 0 { None } else { Some(chars[k - 1].1) };
            let word_start = prev.is_none_or(|p| p.is_whitespace() || PEEL_OPEN.contains(&p))
                && chars.get(k + 1).is_some_and(|n| !n.1.is_whitespace());
            if !word_start {
                k += 1;
                continue;
            }
            let mut m = k + 1;
            let mut found = None;
            while m < chars.len() {
                let (j, d) = chars[m];
                if d == close && m > k + 1 && !chars[m - 1].1.is_whitespace() {
                    let next = chars.get(m + 1).map(|x| x.1);
                    if next.is_none_or(|n| n.is_whitespace() || PEEL_CLOSE.contains(&n)) {
                        found = Some(j + d.len_utf8());
                        break;
                    }
                }
                m += 1;
            }
            match found {
                Some(end) => {
                    self.quotes.push(i as u32..end as u32);
                    k = m + 1;
                }
                None => k += 1,
            }
        }
        for q in &self.quotes {
            for t in &mut self.toks {
                if t.span.start >= q.start && t.span.end <= q.end {
                    t.flags |= TokFlags::IN_QUOTE;
                }
            }
        }
    }

    fn build_protection(&mut self, rules: &Rules) {
        // Terms: leftmost-longest exact protection-entry matches.
        let mut last_end = 0u32;
        for (e, span) in &self.matches {
            if let EntryKind::Protect { term } = rules.entries[*e].kind
                && span.start >= last_end
            {
                self.terms.push(TermSpan {
                    span: span.clone(),
                    term,
                });
                last_end = span.end;
            }
        }
        let mut prot = Vec::new();
        for q in &self.quotes {
            prot.push(Protected {
                span: q.clone(),
                kind: ProtectedKind::Quote,
            });
        }
        for t in &self.terms {
            prot.push(Protected {
                span: t.span.clone(),
                kind: ProtectedKind::Term,
            });
        }
        let in_term = |sp: &Range<u32>| {
            self.terms
                .iter()
                .any(|t| t.span.start <= sp.start && sp.end <= t.span.end)
        };
        for (i, t) in self.toks.iter().enumerate() {
            match t.kind {
                TokKind::Code => prot.push(Protected {
                    span: t.span.clone(),
                    kind: ProtectedKind::Code,
                }),
                TokKind::Number => prot.push(Protected {
                    span: t.span.clone(),
                    kind: ProtectedKind::Number,
                }),
                TokKind::Word => {
                    if t.has(TokFlags::NEGATION) {
                        let mut span = t.span.clone();
                        // The bigram `no one`.
                        if self.low(i) == "no"
                            && let Some(n) = self.next_content(i)
                            && self.low(n) == "one"
                        {
                            span.end = self.toks[n].span.end;
                        }
                        prot.push(Protected {
                            span,
                            kind: ProtectedKind::Negation,
                        });
                    }
                    if t.has(TokFlags::QUANTIFIER) {
                        prot.push(Protected {
                            span: t.span.clone(),
                            kind: ProtectedKind::Quantifier,
                        });
                    }
                    let low = self.low(i);
                    let is_i = low == "i" || low.starts_with("i'");
                    if t.has(TokFlags::ASR_CAPITAL)
                        && !t.has(TokFlags::SENTENCE_START)
                        && !t.has(TokFlags::ACRONYM)
                        && !t.has(TokFlags::FILLER_FORM)
                        && !is_i
                        && !in_term(&t.span)
                    {
                        prot.push(Protected {
                            span: t.span.clone(),
                            kind: ProtectedKind::AsrProperNoun,
                        });
                    }
                }
                _ => {}
            }
        }
        // Number-word runs the S7 grammar parses (any value).
        let items: Vec<Item> = self.items_all();
        let content_idx: Vec<usize> = self
            .toks
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.is_ws())
            .map(|(i, _)| i)
            .collect();
        for seg in number_segments(&items) {
            let first = &self.toks[content_idx[seg.items.start]];
            if first.kind == TokKind::Number {
                continue;
            }
            let last = &self.toks[content_idx[seg.items.end - 1]];
            prot.push(Protected {
                span: first.span.start..last.span.end,
                kind: ProtectedKind::Number,
            });
        }
        let mut mask = vec![0u8; self.toks.len()];
        for p in &prot {
            let first = self.toks.partition_point(|t| t.span.end <= p.span.start);
            for (k, t) in self.toks.iter().enumerate().skip(first) {
                if t.span.start >= p.span.end {
                    break;
                }
                if intersects(&t.span, &p.span) {
                    mask[k] |= 1 << (p.kind as u8);
                }
            }
        }
        self.tok_prot = mask;
        self.prot = prot;
    }

    /// Token `i` intersects a protected span of a kind other than `except`.
    pub fn tok_protected_except(&self, i: usize, except: Option<ProtectedKind>) -> bool {
        let m = self.tok_prot[i] & !except.map_or(0, |k| 1u8 << (k as u8));
        m != 0
    }

    /// All non-whitespace tokens as grammar items.
    /// Canonical words of token `i` (07 §6.5, no provenance): a word's canonical form,
    /// a number or code token as written, nothing for punctuation and whitespace.
    pub fn canon_words(&self, i: usize) -> ([&str; 2], usize) {
        match self.toks[i].kind {
            TokKind::Word => crate::canon::canon_words(self.low(i), self.canon[i]),
            TokKind::Number | TokKind::Code => ([self.text(i), ""], 1),
            _ => (["", ""], 0),
        }
    }

    pub fn items_all(&self) -> Vec<Item<'s>> {
        self.items_where(|_| true)
    }

    /// Grammar items of the source tokens that pass `keep`.
    pub fn items_where(&self, keep: impl Fn(usize) -> bool) -> Vec<Item<'s>> {
        items_with(self.src, &self.toks, keep, |i| self.lex[i])
    }

    pub fn next_content(&self, i: usize) -> Option<usize> {
        (i + 1..self.toks.len()).find(|&j| !self.toks[j].is_ws())
    }

    pub fn prev_content(&self, i: usize) -> Option<usize> {
        (0..i).rev().find(|&j| !self.toks[j].is_ws())
    }

    /// Indices of the tokens lying wholly inside `span`. Tokens are sorted, disjoint and
    /// non-empty, so they form one run from the first token starting at or after
    /// `span.start`.
    pub fn toks_within(&self, span: &Range<u32>) -> Range<usize> {
        let a = self.toks.partition_point(|t| t.span.start < span.start);
        let mut b = a;
        while b < self.toks.len() && self.toks[b].span.end <= span.end {
            b += 1;
        }
        a..b
    }

    /// Marks every token lying wholly inside one of `spans`.
    pub fn mark_within<'r>(&self, spans: impl IntoIterator<Item = &'r Range<u32>>) -> Vec<bool> {
        let mut m = vec![false; self.toks.len()];
        for s in spans {
            for k in self.toks_within(s) {
                m[k] = true;
            }
        }
        m
    }

    /// Token index whose span starts at `byte`.
    pub fn tok_starting_at(&self, byte: u32) -> Option<usize> {
        match self.start_tok.get(byte as usize) {
            Some(&k) if k > 0 => Some(k as usize - 1),
            _ => None,
        }
    }

    pub fn samples(&self, i: usize) -> Option<&Range<u64>> {
        self.toks[i]
            .word
            .and_then(|w| self.timings.get(w as usize))
            .and_then(|t| t.samples.as_ref())
    }

    /// Pause in samples between the previous content word's end and token `i`'s start.
    pub fn pause_before(&self, i: usize) -> Option<u64> {
        let cur = self.samples(i)?;
        let mut j = i;
        while let Some(p) = self.prev_content(j) {
            if self.toks[p].word.is_some() && self.toks[p].word != self.toks[i].word {
                let prev = self.samples(p)?;
                return Some(cur.start.saturating_sub(prev.end));
            }
            j = p;
        }
        None
    }

    /// Pause in samples between token `i`'s end and the next content word's start.
    pub fn pause_after(&self, i: usize) -> Option<u64> {
        let cur = self.samples(i)?;
        let mut j = i;
        while let Some(n) = self.next_content(j) {
            if self.toks[n].word.is_some() && self.toks[n].word != self.toks[i].word {
                let next = self.samples(n)?;
                return Some(next.start.saturating_sub(cur.end));
            }
            j = n;
        }
        None
    }

    pub fn text(&self, i: usize) -> &'s str {
        self.toks[i].text(self.src)
    }

    pub fn low(&self, i: usize) -> &str {
        low_of(&self.lows, &self.low_ends, i)
    }
}

/// Builds grammar items from the tokens that pass `keep` (whitespace is never an item).
#[cfg(any(test, feature = "fault-inject"))]
pub(crate) fn items_of<'a>(
    src: &'a str,
    toks: &[Token],
    keep: impl Fn(usize) -> bool,
) -> Vec<Item<'a>> {
    items_with(src, toks, keep, |i| lexicon_token(toks[i].text(src)))
}

/// [`items_of`] with the number-lexicon test of word token `i` supplied by the caller (the
/// source side reads `Doc::lex`, computed once per take).
pub(crate) fn items_with<'a>(
    src: &'a str,
    toks: &[Token],
    keep: impl Fn(usize) -> bool,
    lex: impl Fn(usize) -> bool,
) -> Vec<Item<'a>> {
    let mut items = Vec::new();
    let mut joined = false;
    for (i, t) in toks.iter().enumerate() {
        match t.kind {
            TokKind::Space => continue,
            TokKind::Newline => {
                joined = false;
                continue;
            }
            _ => {}
        }
        if !keep(i) {
            continue;
        }
        let space_before = i > 0 && toks[i - 1].kind == TokKind::Space;
        items.push(Item {
            text: t.text(src),
            kind: t.kind,
            joined: joined && space_before,
            lex: t.kind == TokKind::Word && lex(i),
        });
        joined = t.kind != TokKind::Punct;
    }
    items
}

/// Patch span vs protected span intersection (an insertion intersects only strictly inside).
pub(crate) fn intersects(patch: &Range<u32>, p: &Range<u32>) -> bool {
    if patch.start == patch.end {
        p.start < patch.start && patch.start < p.end
    } else {
        patch.start < p.end && p.start < patch.end
    }
}

fn search_forward(src: &str, from: usize, needle: &str) -> Option<Range<u32>> {
    if needle.is_empty() || from > src.len() {
        return None;
    }
    let hay = &src[from..];
    let mut pos = 0usize;
    // Skip whitespace and punctuation only before the match.
    let skip: String = hay
        .chars()
        .take_while(|c| c.is_whitespace() || (!c.is_alphanumeric() && !needle.starts_with(*c)))
        .collect();
    pos += skip.len();
    if hay[pos..].starts_with(needle) {
        let a = from + pos;
        return Some(a as u32..(a + needle.len()) as u32);
    }
    None
}

/// Lowercase words of a token for the number grammar (hyphens split).
fn grammar_words(text: &str) -> Vec<String> {
    fold_word(text).split('-').map(str::to_string).collect()
}

/// Every hyphen part of the token is a number-lexicon word (no allocation).
pub(crate) fn lexicon_token(text: &str) -> bool {
    crate::tokenize::with_fold(text, |w| w.split('-').all(itn::in_lexicon))
}

/// Greedy one-value segmentation of number-word runs (07 §6.5 number extraction,
/// §6.2.4 `Number` detection). Digit tokens are not included.
pub(crate) fn number_segments(items: &[Item]) -> Vec<NumSeg> {
    let mut out = Vec::new();
    let n = items.len();
    let mut i = 0;
    while i < n {
        if !items[i].lex {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < n && items[j].joined && items[j].lex {
            j += 1;
        }
        // Run [i, j): segment greedily over the run's words, folded once.
        let run_words: Vec<Vec<String>> = items[i..j]
            .iter()
            .map(|it| grammar_words(it.text))
            .collect();
        let mut p = i;
        while p < j {
            let cue = p > 0 && items[p].joined && items[p - 1].kind == TokKind::Word && {
                crate::tokenize::with_fold(items[p - 1].text, |w| {
                    has(YEAR_CUES, w) || has(MONTHS, w)
                })
            };
            let mut best: Option<(usize, itn::Parsed)> = None;
            for q in (p + 1..=j).rev() {
                let refs: Vec<&str> = run_words[p - i..q - i]
                    .iter()
                    .flat_map(|ws| ws.iter().map(String::as_str))
                    .collect();
                if let Some(parsed) = itn::parse(&refs, cue) {
                    best = Some((q, parsed));
                    break;
                }
            }
            match best {
                Some((q, parsed)) => {
                    out.push(NumSeg {
                        items: p..q,
                        value: parsed.value,
                        percent: parsed.percent,
                    });
                    p = q;
                }
                None => p += 1,
            }
        }
        i = j;
    }
    out
}

/// Value of a written `Number` token: sign, currency, groups, decimals, `%`.
pub(crate) fn written_value(s: &str) -> (String, bool) {
    let mut t = s;
    let neg = t.starts_with('-');
    t = t.strip_prefix(['+', '-']).unwrap_or(t);
    let cur = t.chars().next().filter(|c| matches!(c, '$' | '€' | '£'));
    if let Some(c) = cur {
        t = &t[c.len_utf8()..];
    }
    match itn::reparse_written(t) {
        Some((v, pct)) => {
            let mut s = String::new();
            if neg {
                s.push('-');
            }
            if let Some(c) = cur {
                s.push(c);
            }
            s.push_str(&v);
            (s, pct)
        }
        None => (s.to_string(), false),
    }
}
