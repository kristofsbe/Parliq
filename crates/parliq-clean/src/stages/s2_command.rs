//! S2 · spoken commands: `new paragraph` → `\n\n`, `new line` → `\n` (07 §S2).

use parliq_core::text::{Authority, Command, PatchClass, Reason, Stage, rules};
use std::ops::Range;

use super::{Content, is_filler, mk};
use crate::doc::Doc;
use crate::pipeline::Ctx;
use crate::tokenize::{TokFlags, TokKind};
use crate::wordlists::{DETERMINERS, has};

const PAUSE: u64 = 4_800;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandSpan {
    pub span: Range<u32>,
    pub replacement: &'static str,
    pub cmd: Command,
    /// Token range of the phrase words.
    pub words: Range<usize>,
}

/// Previous token index skipping whitespace, filler words and a filler's own `,`/`…`.
fn prev_non_filler(doc: &Doc, mut i: usize) -> Option<usize> {
    loop {
        let p = doc.prev_content(i)?;
        let t = &doc.toks[p];
        if t.kind == TokKind::Word && t.has(TokFlags::FILLER_FORM) {
            i = p;
            continue;
        }
        if t.kind == TokKind::Punct
            && matches!(t.text(doc.src), "," | "…")
            && doc.prev_content(p).is_some_and(|q| {
                doc.toks[q].has(TokFlags::FILLER_FORM) && doc.toks[q].span.end == t.span.start
            })
        {
            i = p;
            continue;
        }
        return Some(p);
    }
}

fn next_non_filler(doc: &Doc, mut i: usize) -> Option<usize> {
    loop {
        let n = doc.next_content(i)?;
        if doc.toks[n].kind == TokKind::Word && doc.toks[n].has(TokFlags::FILLER_FORM) {
            i = n;
            continue;
        }
        return Some(n);
    }
}

/// Re-derives every S2 command span from the source (07 §6.5 validated evidence).
pub(crate) fn detect(doc: &Doc, single_line: bool) -> Vec<CommandSpan> {
    let mut out = Vec::new();
    let src = doc.src;
    let n = doc.toks.len();
    for i in 0..n {
        let t = &doc.toks[i];
        if t.kind != TokKind::Word || doc.low(i) != "new" {
            continue;
        }
        let Some(j) = doc.next_content(i) else {
            continue;
        };
        // Only a single space between the two words.
        if doc.toks[j].kind != TokKind::Word || j != i + 2 || doc.toks[i + 1].kind != TokKind::Space
        {
            continue;
        }
        let cmd = match doc.low(j).as_str() {
            "line" => Command::NewLine,
            "paragraph" => Command::NewParagraph,
            _ => continue,
        };
        // 4. Not protected (quote or code).
        if t.has(TokFlags::IN_QUOTE) || doc.toks[j].has(TokFlags::IN_QUOTE) {
            continue;
        }
        // 1. Left boundary.
        let left = match prev_non_filler(doc, i) {
            None => true,
            Some(p) => {
                let pt = &doc.toks[p];
                pt.kind == TokKind::Newline
                    || pt.has(TokFlags::SENT_END)
                    || (pt.kind == TokKind::Punct && matches!(pt.text(src), "," | ";" | ":"))
                    || doc.pause_before(i).is_some_and(|g| g >= PAUSE)
            }
        };
        if !left {
            continue;
        }
        // 2. Right boundary.
        let right = match next_non_filler(doc, j) {
            None => true,
            Some(q) => {
                let qt = &doc.toks[q];
                qt.kind == TokKind::Newline
                    || (qt.kind == TokKind::Punct
                        && matches!(qt.text(src), "." | "," | ";" | ":" | "!" | "?"))
                    || doc.pause_after(j).is_some_and(|g| g >= PAUSE)
            }
        };
        if !right {
            continue;
        }
        // 3. No determiner directly before.
        if i >= 2
            && doc.toks[i - 1].kind == TokKind::Space
            && doc.toks[i - 2].kind == TokKind::Word
            && has(DETERMINERS, &doc.low(i - 2))
        {
            continue;
        }
        // Span.
        let mut start = t.span.start;
        // A previous command already took the space before (two commands in a row).
        let space_taken = out
            .last()
            .is_some_and(|c: &CommandSpan| i >= 1 && c.span.end > doc.toks[i - 1].span.start);
        if i >= 1 && doc.toks[i - 1].kind == TokKind::Space && !space_taken {
            start = doc.toks[i - 1].span.start;
            if i >= 2 {
                let pt = &doc.toks[i - 2];
                let after_filler = i >= 3 && doc.toks[i - 3].has(TokFlags::FILLER_FORM);
                if pt.kind == TokKind::Punct && matches!(pt.text(src), "," | ";") && !after_filler {
                    start = pt.span.start;
                }
            }
        }
        let mut end = doc.toks[j].span.end;
        let mut k = j + 1;
        if k < n
            && doc.toks[k].kind == TokKind::Punct
            && matches!(doc.toks[k].text(src), "." | "," | ";" | ":")
        {
            end = doc.toks[k].span.end;
            k += 1;
        }
        if k < n && doc.toks[k].kind == TokKind::Space {
            end = doc.toks[k].span.end;
        }
        let replacement = if single_line {
            " "
        } else {
            match cmd {
                Command::NewLine => "\n",
                Command::NewParagraph => "\n\n",
            }
        };
        out.push(CommandSpan {
            span: start..end,
            replacement,
            cmd,
            words: i..j + 1,
        });
    }
    // At the very start or end of the take (nothing but whitespace, fillers with their own
    // punctuation, or other commands before / after) the replacement is empty.
    let gone = |t: &crate::tokenize::Token, spans: &[Range<u32>]| {
        t.is_ws()
            || t.has(TokFlags::FILLER_FORM)
            || spans
                .iter()
                .any(|s| s.start <= t.span.start && t.span.end <= s.end)
    };
    let spans: Vec<Range<u32>> = out.iter().map(|c| c.span.clone()).collect();
    for cs in &mut out {
        let before = doc
            .toks
            .iter()
            .take_while(|t| t.span.end <= cs.span.start)
            .enumerate()
            .all(|(k, t)| {
                gone(t, &spans)
                    || (t.kind == TokKind::Punct
                        && matches!(t.text(src), "," | "…")
                        && k > 0
                        && doc.toks[k - 1].has(TokFlags::FILLER_FORM))
            });
        // Trailing punctuation alone doesn't make a line ("we, new line um." → "we.").
        let after = doc
            .toks
            .iter()
            .filter(|t| t.span.start >= cs.span.end)
            .all(|t| gone(t, &spans) || t.kind == TokKind::Punct);
        if before || after {
            cs.replacement = "";
        }
    }
    out
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    for cs in detect(cx.doc, cx.single_line) {
        let rule = match cs.cmd {
            Command::NewLine => rules::CMD_NEW_LINE,
            Command::NewParagraph => rules::CMD_NEW_PARAGRAPH,
        };
        let _ = is_filler;
        c.push(mk(
            cs.span,
            cs.replacement,
            Stage::S2Command,
            rule,
            PatchClass::Structural,
            Authority::Rule,
            Reason::Command(cs.cmd),
            None,
        ));
    }
}
