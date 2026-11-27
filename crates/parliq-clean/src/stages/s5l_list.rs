//! S5L · explicit lists, only when clearly asked for (07 §S5L).
//!
//! Trigger A: a noun command (`bullet points`, `numbered list`, …) at a clause start
//! followed by `:`, a sentence end or `\n`. Trigger B: ≥ 2 in-order labels of one family
//! (`number one … number two …`). Exactly one split mode per list; all or nothing.

use parliq_core::text::{
    Authority, Command, Evidence, HeldBy, ListKind, ListMode, ListRole, ListTrigger, Patch,
    PatchClass, Reason, RuleId, Stage, rules,
};
use std::ops::Range;

use super::{Content, ListInfo, mk, overlaps};
use crate::doc::Doc;
use crate::itn;
use crate::pipeline::Ctx;
use crate::tokenize::{TokFlags, TokKind};
use crate::wordlists::{LABEL_STOP, has};
use crate::{Lists, Target};

const LIST_PAUSE: u64 = 9_600;
const LABEL_PAUSE: u64 = 3_200;

const COMMANDS: &[(&[&str], ListKind)] = &[
    (&["bullet", "point", "list"], ListKind::Bullets),
    (&["bulleted", "list"], ListKind::Bullets),
    (&["bullet", "points"], ListKind::Bullets),
    (&["bullet", "list"], ListKind::Bullets),
    (&["numbered", "list"], ListKind::Numbered),
];

/// A list re-derived from the source.
#[derive(Clone, Debug)]
pub(crate) struct DerivedList {
    pub patches: Vec<Patch>,
    /// Emitted already held (single-line target, alternatives).
    pub refusal: Option<(RuleId, &'static str)>,
    pub region: Range<u32>,
    pub ends_take: bool,
}

struct L<'a, 'c> {
    cx: &'a Ctx<'c>,
    doc: &'a Doc<'c>,
    prior: &'a [Patch],
}

#[derive(Clone, Debug)]
struct Item {
    /// Content tokens of the item (after consumed words).
    first: usize,
    last: usize,
    /// Trailing item-end punctuation token, if any.
    end_punct: Option<usize>,
}

impl L<'_, '_> {
    fn src(&self) -> &str {
        self.doc.src
    }
    fn tok_text(&self, i: usize) -> &str {
        self.doc.text(i)
    }
    fn is_punct(&self, i: usize, set: &[&str]) -> bool {
        self.doc.toks[i].kind == TokKind::Punct && set.contains(&self.tok_text(i))
    }
    fn word(&self, i: usize) -> Option<&str> {
        (self.doc.toks[i].kind == TokKind::Word).then(|| self.doc.low(i))
    }
    /// Previous non-whitespace token, skipping filler words and a filler's own `,`.
    fn prev_skip_fillers(&self, i: usize) -> Option<usize> {
        let mut k = i;
        loop {
            let p = self.doc.prev_content(k)?;
            if self.doc.toks[p].has(TokFlags::FILLER_FORM) {
                k = p;
                continue;
            }
            if self.is_punct(p, &[",", "…"])
                && self
                    .doc
                    .prev_content(p)
                    .is_some_and(|q| self.doc.toks[q].has(TokFlags::FILLER_FORM))
            {
                k = p;
                continue;
            }
            return Some(p);
        }
    }
    /// Clause start for commands (07 §S5L).
    fn clause_start(&self, i: usize) -> bool {
        match self.prev_skip_fillers(i) {
            None => true,
            Some(p) => {
                let t = &self.doc.toks[p];
                t.kind == TokKind::Newline
                    || (t.kind == TokKind::Punct
                        && (t.has(TokFlags::SENT_END) || self.tok_text(p) == ":"))
                    || (!self.doc.punctuated
                        && self.doc.pause_before(i).is_some_and(|g| g >= LIST_PAUSE))
            }
        }
    }
    /// Wider clause start for labels: also after `,` `;`, optionally followed by `and`.
    fn label_clause_start(&self, i: usize) -> bool {
        let mut p = self.prev_skip_fillers(i);
        if let Some(a) = p
            && self.word(a) == Some("and")
        {
            p = self.prev_skip_fillers(a);
        }
        match p {
            None => true,
            Some(p) => {
                let t = &self.doc.toks[p];
                t.kind == TokKind::Newline
                    || self.is_punct(p, &[".", ",", ";", ":", "?", "!"])
                    || (!self.doc.punctuated
                        && self.doc.pause_before(i).is_some_and(|g| g >= LIST_PAUSE))
            }
        }
    }
    /// `words_at(i, phrase.len())` would match `phrase` word for word (folded), without
    /// building the index list.
    fn phrase_at(&self, i: usize, phrase: &[&str]) -> bool {
        let toks = &self.doc.toks;
        if toks[i].kind != TokKind::Word {
            return false;
        }
        let mut k = i;
        for (j, w) in phrase.iter().enumerate() {
            if j > 0 {
                if k + 2 >= toks.len()
                    || toks[k + 1].kind != TokKind::Space
                    || !toks[k + 2].is_content()
                {
                    return false;
                }
                k += 2;
            }
            if self.doc.low(k) != *w {
                return false;
            }
        }
        true
    }
    /// Consecutive word tokens separated by single spaces.
    fn words_at(&self, i: usize, n: usize) -> Option<Vec<usize>> {
        let mut v = vec![i];
        let mut k = i;
        if self.doc.toks[i].kind != TokKind::Word {
            return None;
        }
        while v.len() < n {
            if k + 2 >= self.doc.toks.len()
                || self.doc.toks[k + 1].kind != TokKind::Space
                || !self.doc.toks[k + 2].is_content()
            {
                return None;
            }
            k += 2;
            v.push(k);
        }
        Some(v)
    }
    fn next_tok(&self, i: usize) -> Option<usize> {
        (i + 1 < self.doc.toks.len()).then_some(i + 1)
    }
    /// Span end after the token `i` plus following horizontal whitespace.
    fn end_with_space(&self, i: usize) -> u32 {
        match self.next_tok(i) {
            Some(n) if self.doc.toks[n].kind == TokKind::Space => self.doc.toks[n].span.end,
            _ => self.doc.toks[i].span.end,
        }
    }
    fn space_before(&self, i: usize) -> Option<Range<u32>> {
        (i > 0 && self.doc.toks[i - 1].kind == TokKind::Space)
            .then(|| self.doc.toks[i - 1].span.clone())
    }
    fn new_paragraph_at(&self, i: usize) -> bool {
        self.prior.iter().any(|p| {
            matches!(p.reason, Reason::Command(Command::NewParagraph))
                && p.span.start <= self.doc.toks[i].span.start
                && self.doc.toks[i].span.end <= p.span.end
        })
    }
}

fn label_value(l: &L, i: usize) -> Option<u8> {
    let t = &l.doc.toks[i];
    match t.kind {
        TokKind::Number => l
            .tok_text(i)
            .parse::<u8>()
            .ok()
            .filter(|v| (1..=20).contains(v)),
        TokKind::Word => {
            let w = l.doc.low(i);
            let words = [w];
            if !itn::is_number_word(w) {
                return None;
            }
            itn::cardinal(&words)
                .and_then(|v| u8::try_from(v).ok())
                .filter(|v| (1..=20).contains(v))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Number,
    Point,
    BulletPoint,
    Bullet,
}

#[derive(Clone, Debug)]
struct Label {
    family: Family,
    value: u8,
    toks: Vec<usize>,
    /// The boundary mark directly after (`,` `:` `.`), if any.
    mark: Option<usize>,
}

fn find_labels(l: &L) -> Vec<Label> {
    let doc = l.doc;
    let mut out = Vec::new();
    let mut i = 0;
    while i < doc.toks.len() {
        let Some(w) = l.word(i) else {
            i += 1;
            continue;
        };
        let lab = match w {
            "number" | "point" => l.words_at(i, 2).and_then(|v| {
                label_value(l, v[1]).map(|val| Label {
                    family: if w == "number" {
                        Family::Number
                    } else {
                        Family::Point
                    },
                    value: val,
                    toks: v,
                    mark: None,
                })
            }),
            "bullet" => match l.words_at(i, 2) {
                Some(v) if l.word(v[1]) == Some("point") => Some(Label {
                    family: Family::BulletPoint,
                    value: 0,
                    toks: v,
                    mark: None,
                }),
                _ => Some(Label {
                    family: Family::Bullet,
                    value: 0,
                    toks: vec![i],
                    mark: None,
                }),
            },
            _ => None,
        };
        let Some(mut lab) = lab else {
            i += 1;
            continue;
        };
        let end = lab.toks[lab.toks.len() - 1];
        // Followed by `,` `:` `.`, a ≥ 200 ms pause, or a word outside the stop set.
        let followed = match l.next_tok(end) {
            Some(n) if doc.toks[n].kind == TokKind::Punct => {
                if l.is_punct(n, &[",", ":", "."]) {
                    lab.mark = Some(n);
                    true
                } else {
                    false
                }
            }
            Some(n) if doc.toks[n].kind == TokKind::Space => {
                let pause = doc.pause_after(end).is_some_and(|g| g >= LABEL_PAUSE);
                let next_word = doc.next_content(end).and_then(|k| l.word(k));
                pause || next_word.is_some_and(|w| !has(LABEL_STOP, w))
            }
            _ => false,
        };
        if followed {
            i = end + 1;
            out.push(lab);
        } else {
            i += 1;
        }
    }
    out
}

/// Re-derives every list in the source (used by the stage and by validation).
pub(crate) fn derive(cx: &Ctx, prior: &[Patch]) -> Vec<DerivedList> {
    let l = L {
        cx,
        doc: cx.doc,
        prior,
    };
    let mut out = Vec::new();
    if cx.lists == Lists::LabelsCommands
        && let Some(d) = trigger_a(&l)
    {
        out.push(d);
        return out;
    }
    if let Some(d) = trigger_b(&l) {
        out.push(d);
    }
    out
}

fn trigger_a(l: &L) -> Option<DerivedList> {
    let doc = l.doc;
    for i in 0..doc.toks.len() {
        if doc.toks[i].kind != TokKind::Word || !l.clause_start(i) {
            continue;
        }
        for (phrase, kind) in COMMANDS {
            if !l.phrase_at(i, phrase) {
                continue;
            }
            let Some(v) = l.words_at(i, phrase.len()) else {
                continue;
            };
            if !v.iter().zip(phrase.iter()).all(|(&k, w)| doc.low(k) == *w) {
                continue;
            }
            let end = v[v.len() - 1];
            let next = l.next_tok(end);
            let (mark, ok) = match next {
                Some(n) if l.is_punct(n, &[":"]) => (Some(n), true),
                Some(n)
                    if doc.toks[n].kind == TokKind::Punct
                        && doc.toks[n].has(TokFlags::SENT_END) =>
                {
                    (Some(n), true)
                }
                Some(n) if doc.toks[n].kind == TokKind::Newline => (None, true),
                Some(n) if doc.toks[n].kind == TokKind::Space => (
                    None,
                    !doc.punctuated && doc.pause_after(end).is_some_and(|g| g >= LIST_PAUSE),
                ),
                _ => (None, false),
            };
            if !ok {
                continue;
            }
            return build_a(l, *kind, &v, mark);
        }
    }
    None
}

fn build_a(l: &L, kind: ListKind, cmd: &[usize], mark: Option<usize>) -> Option<DerivedList> {
    let doc = l.doc;
    let src = l.src();
    let after = mark.unwrap_or(cmd[cmd.len() - 1]);
    let first_item_tok = doc
        .next_content(after)
        .filter(|&k| doc.toks[k].is_content())?;
    let colon = mark.is_some_and(|m| l.tok_text(m) == ":");
    // Collect the sentence after the command.
    let sent = doc.toks[first_item_tok].sent;
    let sentence: Vec<usize> = (first_item_tok..doc.toks.len())
        .filter(|&k| !doc.toks[k].is_ws() && doc.toks[k].sent == sent)
        .collect();
    let seps: Vec<usize> = sentence
        .iter()
        .copied()
        .filter(|&k| l.is_punct(k, &[",", ";"]))
        .collect();
    let mode = if colon && !seps.is_empty() {
        ListMode::Comma
    } else if !doc.punctuated {
        ListMode::Pause
    } else {
        ListMode::Sentence
    };
    let mut items: Vec<Item> = Vec::new();
    let mut joiners: Vec<Range<u32>> = Vec::new();
    let mut refusal: Option<(RuleId, &'static str)> = None;
    let mut end_list: Option<Range<u32>> = None;
    let mut np_after = false;
    match mode {
        ListMode::Comma => {
            let mut start = first_item_tok;
            let last_tok = *sentence.last()?;
            let terminal = if doc.toks[last_tok].has(TokFlags::SENT_END) {
                Some(last_tok)
            } else {
                None
            };
            let mut bounds: Vec<(usize, usize, Option<usize>)> = Vec::new();
            for &s in &seps {
                bounds.push((start, s, Some(s)));
                start = doc.next_content(s)?;
            }
            let end_excl = terminal.unwrap_or(last_tok + 1);
            bounds.push((start, end_excl, terminal));
            let nb = bounds.len();
            for (bi, (a, b, p)) in bounds.into_iter().enumerate() {
                let mut first = a;
                // A final item opening with `and` is a joiner; with `or` (or another
                // conjunction) the items are alternatives, so the list is held.
                if bi + 1 == nb {
                    match l.word(first) {
                        Some("and") => {
                            let prev_sep = items.last().and_then(|it: &Item| it.end_punct);
                            let js = prev_sep
                                .map_or(doc.toks[first].span.start, |s| doc.toks[s].span.start);
                            joiners.push(js..doc.toks[first].span.end);
                            if let Some(itm) = items.last_mut() {
                                itm.end_punct = None;
                            }
                            first = doc.next_content(first)?;
                        }
                        Some("or" | "nor" | "but" | "yet") => {
                            refusal = Some((rules::LIST_ALTERNATIVES, "list kept as said"));
                        }
                        _ => {}
                    }
                }
                let content: Vec<usize> =
                    (first..b).filter(|&k| doc.toks[k].is_content()).collect();
                let (Some(&f), Some(&la)) = (content.first(), content.last()) else {
                    return None;
                };
                items.push(Item {
                    first: f,
                    last: la,
                    end_punct: p,
                });
            }
        }
        ListMode::Sentence => {
            let mut k = first_item_tok;
            loop {
                let s = doc.toks[k].sent;
                // `end list` at a clause start directly after an item ends the list.
                if !items.is_empty()
                    && let Some(v) = l.words_at(k, 2)
                    && doc.low(v[0]) == "end"
                    && doc.low(v[1]) == "list"
                {
                    let e = v[1];
                    let mut end = doc.toks[e].span.end;
                    if let Some(n) = l.next_tok(e)
                        && l.is_punct(n, &[":", ",", ".", "?", "!"])
                    {
                        end = l.end_with_space(n);
                    } else {
                        end = end.max(l.end_with_space(e));
                    }
                    end_list = Some(doc.toks[v[0]].span.start..end);
                    break;
                }
                if l.new_paragraph_at(k) {
                    np_after = true;
                    break;
                }
                let toks: Vec<usize> = (k..doc.toks.len())
                    .filter(|&j| !doc.toks[j].is_ws() && doc.toks[j].sent == s)
                    .collect();
                // Stop the sentence at an S2 `new paragraph` inside it.
                let toks: Vec<usize> = match toks.iter().position(|&j| l.new_paragraph_at(j)) {
                    Some(p) => {
                        np_after = true;
                        toks[..p].to_vec()
                    }
                    None => toks,
                };
                let content: Vec<usize> = toks
                    .iter()
                    .copied()
                    .filter(|&j| doc.toks[j].is_content())
                    .collect();
                let (Some(&f), Some(&la)) = (content.first(), content.last()) else {
                    break;
                };
                let lastt = *toks.last()?;
                let end_punct = (lastt > la
                    && l.is_punct(lastt, &[".", ",", ";"])
                    && doc.toks[lastt].has(TokFlags::SENT_END))
                .then_some(lastt);
                items.push(Item {
                    first: f,
                    last: la,
                    end_punct,
                });
                if np_after {
                    break;
                }
                match doc.next_content(lastt) {
                    Some(n) if doc.toks[n].kind != TokKind::Newline => k = n,
                    _ => break,
                }
            }
        }
        ListMode::Pause | ListMode::Labels => {
            let content: Vec<usize> = (first_item_tok..doc.toks.len())
                .filter(|&k| doc.toks[k].is_content())
                .collect();
            let mut cur: Vec<usize> = Vec::new();
            for &k in &content {
                if !cur.is_empty() && doc.pause_before(k).is_some_and(|g| g >= LIST_PAUSE) {
                    items.push(Item {
                        first: cur[0],
                        last: cur[cur.len() - 1],
                        end_punct: None,
                    });
                    cur.clear();
                }
                cur.push(k);
            }
            if let (Some(&f), Some(&la)) = (cur.first(), cur.last()) {
                items.push(Item {
                    first: f,
                    last: la,
                    end_punct: None,
                });
            }
        }
    }
    if items.len() < 2 {
        return None;
    }
    let cmd_start = doc.toks[cmd[0]].span.start;
    let mut cmd_end = match mark {
        Some(m) => l.end_with_space(m),
        None => l.end_with_space(cmd[cmd.len() - 1]),
    };
    if cmd_end > doc.toks[items[0].first].span.start {
        cmd_end = doc.toks[items[0].first].span.start;
    }
    let _ = src;
    assemble(
        l,
        kind,
        ListTrigger::Command,
        mode,
        cmd[0],
        vec![(cmd_start..cmd_end, ListRole::Command)],
        items,
        joiners,
        end_list,
        np_after,
        refusal,
    )
}

fn trigger_b(l: &L) -> Option<DerivedList> {
    let doc = l.doc;
    let labels = find_labels(l);
    if labels.len() < 2 {
        return None;
    }
    let fam = labels[0].family;
    if labels.iter().any(|x| x.family != fam) {
        return None;
    }
    if matches!(fam, Family::Number | Family::Point)
        && labels
            .iter()
            .enumerate()
            .any(|(k, x)| x.value as usize != k + 1)
    {
        return None;
    }
    let kind = match fam {
        Family::Number | Family::Point => ListKind::Numbered,
        Family::BulletPoint | Family::Bullet => ListKind::Bullets,
    };
    let n = labels.len();
    // Items run from one label to the next; the last ends at its first sentence end.
    let mut items: Vec<Item> = Vec::new();
    let mut joiners: Vec<Range<u32>> = Vec::new();
    for (k, lab) in labels.iter().enumerate() {
        let start_after = lab.mark.unwrap_or(lab.toks[lab.toks.len() - 1]);
        let first = doc.next_content(start_after)?;
        let stop = if k + 1 < n {
            labels[k + 1].toks[0]
        } else {
            // First sentence end after the label (inclusive), or end of take.
            let s = doc.toks[first].sent;
            (first..doc.toks.len())
                .rfind(|&j| !doc.toks[j].is_ws() && doc.toks[j].sent == s)
                .map_or(doc.toks.len(), |j| j + 1)
        };
        let mut toks: Vec<usize> = (first..stop).filter(|&j| !doc.toks[j].is_ws()).collect();
        // Joiner `and` directly before the final label (with the `,` before it).
        if k + 2 == n
            && let Some(&lastw) = toks.last()
            && l.word(lastw) == Some("and")
        {
            toks.pop();
            let mut js = doc.toks[lastw].span.start;
            if let Some(&pc) = toks.last()
                && l.is_punct(pc, &[","])
            {
                js = doc.toks[pc].span.start;
                toks.pop();
            }
            joiners.push(js..doc.toks[lastw].span.end);
        }
        let content: Vec<usize> = toks
            .iter()
            .copied()
            .filter(|&j| doc.toks[j].is_content())
            .collect();
        let (Some(&f), Some(&la)) = (content.first(), content.last()) else {
            return None; // each later label must follow at least one item word
        };
        let lastt = *toks.last()?;
        let end_punct = (lastt > la && l.is_punct(lastt, &[".", ",", ";"])).then_some(lastt);
        items.push(Item {
            first: f,
            last: la,
            end_punct,
        });
    }
    // Clause starts: all labels, or only the first for ≥ 3 labels in an unpunctuated span.
    let span_start = labels[0].toks[0];
    let span_end = items[n - 1].last;
    let punct_inside = (span_start..=span_end).any(|j| {
        doc.toks[j].kind == TokKind::Punct
            && matches!(l.tok_text(j), "." | "," | ";" | ":" | "!" | "?")
    });
    let only_first = n >= 3 && !punct_inside;
    for (k, lab) in labels.iter().enumerate() {
        if (k == 0 || !only_first) && !l.label_clause_start(lab.toks[0]) {
            return None;
        }
    }
    let consumed: Vec<(Range<u32>, ListRole)> = labels
        .iter()
        .map(|lab| {
            let a = doc.toks[lab.toks[0]].span.start;
            let e = match lab.mark {
                Some(m) => l.end_with_space(m),
                None => l.end_with_space(lab.toks[lab.toks.len() - 1]),
            };
            (a..e, ListRole::Label)
        })
        .collect();
    assemble(
        l,
        kind,
        ListTrigger::Labels,
        ListMode::Labels,
        labels[0].toks[0],
        consumed,
        items,
        joiners,
        None,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble(
    l: &L,
    kind: ListKind,
    trigger: ListTrigger,
    mode: ListMode,
    block_start: usize,
    consumed: Vec<(Range<u32>, ListRole)>,
    items: Vec<Item>,
    joiners: Vec<Range<u32>>,
    end_list: Option<Range<u32>>,
    np_after: bool,
    mut refusal: Option<(RuleId, &'static str)>,
) -> Option<DerivedList> {
    let doc = l.doc;
    let cx = l.cx;
    let src = doc.src;
    let n = items.len();
    if !(2..=99).contains(&n) {
        return None;
    }
    let rule = match kind {
        ListKind::Bullets => rules::LIST_BULLETS,
        ListKind::Numbered => rules::LIST_NUMBERED,
    };
    let evidence = Evidence::ListProof {
        trigger,
        mode,
        items: n as u8,
    };
    let mk_p = |span: Range<u32>, repl: String, class: PatchClass, role: ListRole| {
        mk(
            span,
            repl,
            Stage::S5List,
            rule.clone(),
            class,
            Authority::Verified,
            Reason::List {
                list: 0,
                kind,
                role,
            },
            Some(evidence.clone()),
        )
    };
    let mut patches: Vec<Patch> = Vec::new();
    // Lead-in: the sentence directly before the list, same paragraph.
    let deleted = |j: usize| {
        l.prior.iter().any(|p| {
            p.class == PatchClass::Deletion
                && p.span.start <= doc.toks[j].span.start
                && doc.toks[j].span.end <= p.span.end
        })
    };
    if let Some(p) = doc.prev_content(block_start).filter(|&p| !deleted(p)) {
        let t = &doc.toks[p];
        if t.kind == TokKind::Punct && src[t.span.start as usize..t.span.end as usize] == *"," {
            patches.push(mk_p(
                t.span.clone(),
                ":".into(),
                PatchClass::Structural,
                ListRole::LeadIn,
            ));
        } else if t.is_content() {
            patches.push(mk_p(
                t.span.end..t.span.end,
                ":".into(),
                PatchClass::Structural,
                ListRole::LeadIn,
            ));
        }
    }
    for (span, role) in &consumed {
        patches.push(mk_p(
            span.clone(),
            String::new(),
            PatchClass::Deletion,
            *role,
        ));
    }
    for j in &joiners {
        patches.push(mk_p(
            j.clone(),
            String::new(),
            PatchClass::Deletion,
            ListRole::Joiner,
        ));
    }
    let last_item = &items[n - 1];
    let after_last = last_item.end_punct.unwrap_or(last_item.last);
    let text_follows = doc.next_content(after_last).is_some_and(|k| {
        let in_end_list = end_list
            .as_ref()
            .is_some_and(|e| e.start <= doc.toks[k].span.start && doc.toks[k].span.end <= e.end);
        !in_end_list
            || end_list
                .as_ref()
                .is_some_and(|e| (e.end as usize) < src.len())
    });
    let ends_take = !text_follows;
    let list_end = text_follows && !np_after;
    for (k, it) in items.iter().enumerate() {
        // Markers: replace the separator before the item block (or insert at take start).
        let block = if k == 0 {
            block_start
        } else if trigger == ListTrigger::Labels {
            consumed[k].0.start as usize
        } else {
            it.first
        };
        let block_tok = if trigger == ListTrigger::Labels && k > 0 {
            doc.tok_starting_at(block as u32)?
        } else {
            block
        };
        let label = match kind {
            ListKind::Bullets => "- ".to_string(),
            ListKind::Numbered => format!("{}. ", k + 1),
        };
        let at_take_start = (0..block_tok)
            .filter(|&j| doc.toks[j].is_content())
            .all(|j| {
                l.prior.iter().any(|p| {
                    p.class == PatchClass::Deletion
                        && p.span.start <= doc.toks[j].span.start
                        && doc.toks[j].span.end <= p.span.end
                })
            });
        if k == 0 && at_take_start {
            // The first item of a list at the very start of the take: no newline.
            let at = doc.toks[it.first].span.start;
            patches.push(mk_p(
                at..at,
                label,
                PatchClass::Structural,
                ListRole::Marker,
            ));
        } else {
            match l.space_before(block_tok) {
                Some(sp) => patches.push(mk_p(
                    sp,
                    format!("\n{label}"),
                    PatchClass::Structural,
                    ListRole::Marker,
                )),
                None => {
                    let at = doc.toks[block_tok].span.start;
                    patches.push(mk_p(
                        at..at,
                        format!("\n{label}"),
                        PatchClass::Structural,
                        ListRole::Marker,
                    ));
                }
            }
        }
        // Item ends.
        if let Some(e) = it.end_punct {
            let is_last = k + 1 == n;
            let p = &src[doc.toks[e].span.start as usize..doc.toks[e].span.end as usize];
            let ok = if is_last {
                p == "." && (ends_take || list_end || np_after)
            } else {
                matches!(p, "," | ";" | ".")
            };
            if ok {
                patches.push(mk_p(
                    doc.toks[e].span.clone(),
                    String::new(),
                    PatchClass::Deletion,
                    ListRole::ItemEnd,
                ));
            }
        }
    }
    if list_end {
        let sep = l
            .next_tok(after_last)
            .filter(|&s| doc.toks[s].kind == TokKind::Space)?;
        patches.push(mk_p(
            doc.toks[sep].span.clone(),
            "\n\n".into(),
            PatchClass::Structural,
            ListRole::ListEnd,
        ));
    }
    if let Some(e) = &end_list {
        patches.push(mk_p(
            e.clone(),
            String::new(),
            PatchClass::Deletion,
            ListRole::EndList,
        ));
    }
    // Item content must survive the consumption, and nothing may overlap.
    patches.sort_by_key(|p| (p.span.start, p.span.end));
    for w in patches.windows(2) {
        if overlaps(&w[0].span, &w[1].span) {
            return None;
        }
    }
    // A repair crossing an item boundary, or a `new line` inside the list: no list.
    let region = patches.first()?.span.start
        ..patches
            .last()?
            .span
            .end
            .max(doc.toks[last_item.last].span.end);
    for p in l.prior {
        if p.stage == Stage::S4Repair {
            let crosses = items.windows(2).any(|w| {
                let b = doc.toks[w[1].first].span.start;
                p.span.start < b && b < p.span.end
            });
            if crosses {
                return None;
            }
        }
        if matches!(p.reason, Reason::Command(Command::NewLine))
            && p.span.start >= region.start
            && p.span.end <= region.end
        {
            return None;
        }
    }
    if refusal.is_none() && cx.single_line {
        refusal = Some((
            rules::LIST_SINGLE_LINE,
            "a list needs line breaks; this field is single-line",
        ));
    }
    let _ = Target::Standalone { single_line: false };
    Some(DerivedList {
        patches,
        refusal,
        region,
        ends_take,
    })
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let prior: Vec<Patch> = c
        .patches
        .iter()
        .filter(|p| p.stage < Stage::S5List && !p.rule.as_str().starts_with("test."))
        .cloned()
        .collect();
    for (li, d) in derive(cx, &prior).into_iter().enumerate() {
        if d.ends_take {
            c.ends_in_list_candidate = true;
        }
        if d.patches.iter().any(|p| c.overlaps_any(&p.span)) {
            continue;
        }
        let mut idx = Vec::new();
        for mut p in d.patches {
            if let Reason::List { list, .. } = &mut p.reason {
                *list = li as u8;
            }
            let pushed = match &d.refusal {
                Some((rule, detail)) => c.push_held(p, HeldBy::Refusal(rule.clone()), detail),
                None => c.push(p),
            };
            if let Some(i) = pushed {
                idx.push(i);
            }
        }
        if !idx.is_empty() {
            c.lists.push(ListInfo { region: d.region });
        }
    }
}
