//! Studio › Vocabulary's elements and the teach sheet (13 §3.3.3, §5 tokens).
//! Square corners, 1 px borders, no shadows; ⚠ and ◆ in ember, everything else ink.

use crate::app::Studio;
use crate::view::{BODY, Ink, LABEL_W, ROW_TEXT, UI, button, field, mono, section};
use crate::vocab::{Check, PreviewState};
use parliq_core::text::TermSpec;
use parliq_ui::tokens::MONO_11;
use rune::{
    El, ScrollSpec, SelectionChange, Span, TextEdit, Tx, col, rich, row, rule, text, text_input,
};

const SHEET_W: f32 = 440.0;
/// The USED column: a fixed numeric column (13 §5.5), right-aligned.
const USED_W: f32 = 48.0;

/// History's detail texts report their selection here: what `T` prefills as heard.
pub fn heard_selection(s: &mut Studio, ch: &SelectionChange, _tx: &mut Tx) {
    s.vocab.heard = ch
        .selection()
        .map(|x| x.text().split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| t.chars().count() <= 64)
        .unwrap_or_default();
}

/// An ash line with ⚠ / ◆ in ember (13 §5.1).
fn note(line: impl Into<String>, ink: Ink) -> El {
    let line: String = line.into();
    let spans = match line.chars().next() {
        Some(c @ ('⚠' | '◆')) => vec![Span::new(0, c.len_utf8()).color(ink.accent)],
        _ => vec![],
    };
    rich(line, spans).font(MONO_11).color(ink.muted).wrap()
}

fn input(edit: &TextEdit, key: &str, label: &str, ink: Ink) -> El {
    text_input(edit, UI)
        .key(key)
        .single_line()
        .px(8.0)
        .py(5.0)
        .border(1.0, ink.border)
        .color(ink.fg)
        .caret(ink.accent, ink.fg.alpha(0.22))
        .placeholder(label, ink.muted)
        .label(label)
}

/// A 24 pt button without a key hint: `[preview]` (13 §3.3.3).
fn plain_button(key: &str, what: &str, ink: Ink) -> El {
    row()
        .key(key)
        .h(24.0)
        .px(8.0)
        .center_y()
        .border(1.0, ink.border)
        .hover(ink.hover)
        .role("button")
        .label(what)
        .child(
            text(format!("[{what}]"))
                .font(UI)
                .color(ink.fg)
                .single_line(),
        )
}

fn checkbox(key: &str, on: bool, what: &str, ink: Ink) -> El {
    row()
        .key(key)
        .gap(6.0)
        .center_y()
        .role("checkbox")
        .label(what)
        .child(mono(if on { "☒" } else { "☐" }, ink.fg))
        .child(text(what).font(UI).color(ink.fg).single_line())
}

fn check_lines(c: &Check, ink: Ink) -> El {
    let mut out = col().gap(2.0).key("check");
    for e in &c.errors {
        out = out.child(mono(format!("! {e}"), ink.fg).wrap());
    }
    for l in &c.lines {
        out = out.child(note(l.clone(), ink));
    }
    out
}

pub fn vocabulary(s: &Studio, ink: Ink) -> El {
    let v = &s.vocab;
    let n = v.library.as_ref().map_or(0, |l| l.terms.len());
    let search = input(&v.search, "vocab-search", "Search vocabulary", ink)
        .on_edit(|s: &mut Studio| &mut s.vocab.search)
        .w(200.0);
    let top = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(section("vocabulary", ink).grow(1.0))
        .child(mono(
            format!("{n} term{}", if n == 1 { "" } else { "s" }),
            ink.muted,
        ))
        .child(search)
        .child(
            button("vocab-new", "⌘N", "new", ink)
                .on_press_tx(|s: &mut Studio, tx| s.vocab.new_term(tx)),
        )
        .child(
            plain_button("vocab-import", "import csv", ink)
                .on_press_tx(|s: &mut Studio, tx| s.vocab.open_import(tx)),
        );
    let mut c = col()
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .child(top);
    if v.form.is_some() {
        c = c.child(form(s, ink));
    }
    if v.import.is_some() {
        c = c.child(import_sheet(s, ink));
    }
    c = c.child(terms(s, ink).grow(1.0).min_h(0.0));
    if let Some(n) = &v.notice {
        c = c.child(mono(n.clone(), ink.fg).wrap().key("vocab-notice"));
    }
    if !v.connected() {
        c = c.child(mono(
            "read-only: changes need the agent (open Studio from Parliq's menu)",
            ink.muted,
        ));
    }
    c.child(test_field(s, ink))
}

fn terms(s: &Studio, ink: Ink) -> El {
    let v = &s.vocab;
    if let Some(e) = &v.list_error {
        return col().child(mono(format!("! {e}"), ink.fg).wrap());
    }
    let Some(lib) = &v.library else {
        return col().child(mono("loading…", ink.muted));
    };
    let head = row()
        .w_full()
        .px(8.0)
        .gap(12.0)
        .child(mono("TERM", ink.muted).w(160.0))
        .child(mono("TYPED", ink.muted).w(100.0))
        .child(mono("SOUNDS LIKE", ink.muted).grow(1.0).min_w(0.0))
        .child(row().w(USED_W).justify_end().child(mono("USED", ink.muted)));
    let mut list = col().key("vocab-rows").w_full().gap(0.0);
    let shown = v.visible_terms();
    if shown.is_empty() {
        let line = if lib.terms.is_empty() {
            "no terms yet · ⌘N adds one, or T on a History take teaches one"
        } else {
            "no terms match"
        };
        list = list.child(mono(line, ink.muted).px(8.0).py(4.0));
    }
    for t in shown {
        list = list.child(term_row(s, t, ink));
    }
    if !lib.rules.is_empty() {
        list = list.child(section("rules", ink).pt(8.0));
        for r in &lib.rules {
            list = list.child(
                row()
                    .px(8.0)
                    .h(24.0)
                    .gap(12.0)
                    .center_y()
                    .child(text(r.from.clone()).font(ROW_TEXT).color(ink.fg).w(160.0))
                    .child(text(r.to.clone()).font(ROW_TEXT).color(ink.fg).w(100.0)),
            );
        }
    }
    col()
        .w_full()
        .gap(4.0)
        .child(head)
        .child(rule(1.0, ink.rule))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
}

fn term_row(s: &Studio, t: &TermSpec, ink: Ink) -> El {
    let on = s.vocab.selected == Some(t.id);
    let (fg, muted) = if on {
        (ink.bg, ink.bg)
    } else {
        (ink.fg, ink.muted)
    };
    let (risky, notes) = s.vocab.term_notes(t);
    let sounds = if t.sounds_like.is_empty() {
        "—".to_owned()
    } else {
        t.sounds_like.join(" · ")
    };
    let id = t.id;
    let mut line = row()
        .key(format!("term-{}", id.0))
        .w_full()
        .h(24.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .role("row")
        .label(t.canonical.clone())
        .child(
            text(t.canonical.clone())
                .font(ROW_TEXT)
                .color(fg)
                .single_line()
                .truncate()
                .w(160.0),
        )
        .child(
            text(t.typed.clone().unwrap_or_else(|| "—".into()))
                .font(ROW_TEXT)
                .color(muted)
                .single_line()
                .truncate()
                .w(100.0),
        )
        .child(
            text(sounds)
                .font(ROW_TEXT)
                .color(fg)
                .single_line()
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .mr(12.0),
        );
    if risky {
        line = line.child(
            rich(
                "⚠ risky",
                vec![Span::new(0, '⚠'.len_utf8()).color(ink.accent)],
            )
            .font(MONO_11)
            .color(muted),
        );
    }
    if t.keep_case {
        line = line.child(mono("exact case", muted));
    }
    // USED: takes this term changed (cleanup patches and decoder biasing), from History.
    let used = s
        .vocab
        .library
        .as_ref()
        .and_then(|l| l.used.get(&id).copied())
        .unwrap_or(0);
    line = line.child(
        row()
            .w(USED_W)
            .justify_end()
            .child(mono(used.to_string(), fg).key(format!("term-used-{}", id.0))),
    );
    let line = line.on_press(move |s: &mut Studio| {
        s.vocab.selected = Some(id);
        s.vocab.confirm_delete = None;
    });
    let line = if on {
        line.fill(ink.fg)
    } else {
        line.hover(ink.hover)
    };
    let mut c = col()
        .key(format!("term-group-{}", id.0))
        .w_full()
        .child(line);
    for n in notes {
        c = c.child(note(n, ink).pl(20.0));
    }
    if on {
        c = c.child(
            row()
                .gap(8.0)
                .pl(8.0)
                .py(4.0)
                .child(
                    button("vocab-edit", "⏎", "edit", ink)
                        .on_press_tx(|s: &mut Studio, tx| s.vocab.edit_selected(tx)),
                )
                .child(
                    button("vocab-delete", "⌫", "delete", ink)
                        .on_press(|s: &mut Studio| s.vocab.delete_selected()),
                ),
        );
    }
    c
}

/// `[import csv]` (13 §3.3.3): paste rows, read the preview, confirm.
fn import_sheet(s: &Studio, ink: Ink) -> El {
    use crate::vocab_import::RowKind;
    let v = &s.vocab;
    let Some(sheet) = &v.import else { return col() };
    let plan = &sheet.plan;
    let mut c = col()
        .key("vocab-import")
        .w_full()
        .gap(6.0)
        .padding(8.0)
        .border(1.0, ink.border)
        .child(section("import csv", ink))
        .child(note(
            "paste rows: term, typed, sounds like (; between spellings), keep case · a header row may name the columns",
            ink,
        ))
        .child(
            text_input(&sheet.text, ROW_TEXT)
                .key("vocab-import-text")
                .on_edit(|s: &mut Studio| match s.vocab.import.as_mut() {
                    Some(i) => &mut i.text,
                    // Never shown without the sheet; the search box is a harmless sink.
                    None => &mut s.vocab.search,
                })
                .w_full()
                .min_h(72.0)
                .px(8.0)
                .py(5.0)
                .border(1.0, ink.border)
                .color(ink.fg)
                .caret(ink.accent, ink.fg.alpha(0.22))
                .placeholder("term, typed, sounds like, keep case", ink.muted)
                .label("CSV rows"),
        );
    if !plan.rows.is_empty() {
        c = c.child(mono(plan.summary(), ink.fg).key("vocab-import-summary"));
    }
    let mut list = col().gap(2.0).key("vocab-import-rows");
    for r in plan.rows.iter().take(40) {
        let (mark, what) = match &r.kind {
            RowKind::New => ("+", r.sounds.join(" · ")),
            RowKind::Adds(a) => ("~", format!("adds {}", a.join(" · "))),
            RowKind::Same => ("=", "already there".to_owned()),
            RowKind::Merged(l) => ("=", format!("merged into line {l}")),
            RowKind::Error(e) => ("!", format!("line {}: {e}", r.line)),
        };
        list = list.child(
            row()
                .w_full()
                .gap(12.0)
                .child(mono(mark, ink.fg).w(12.0))
                .child(
                    text(r.canonical.clone())
                        .font(ROW_TEXT)
                        .color(ink.fg)
                        .single_line()
                        .truncate()
                        .w(160.0),
                )
                .child(
                    text(r.typed.clone().unwrap_or_else(|| "—".into()))
                        .font(ROW_TEXT)
                        .color(ink.muted)
                        .single_line()
                        .truncate()
                        .w(100.0),
                )
                .child(
                    text(what)
                        .font(ROW_TEXT)
                        .color(ink.fg)
                        .single_line()
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .mr(12.0),
                ),
        );
        if !matches!(
            r.kind,
            RowKind::Same | RowKind::Merged(_) | RowKind::Error(_)
        ) {
            for n in &r.notes {
                list = list.child(note(n.clone(), ink).pl(24.0));
            }
        }
    }
    if plan.rows.len() > 40 {
        list = list.child(mono(
            format!("… {} more rows", plan.rows.len() - 40),
            ink.muted,
        ));
    }
    c = c.child(list);
    for e in &plan.errors {
        c = c.child(mono(format!("! {e}"), ink.fg).wrap());
    }
    let n = plan.edits.len();
    c.child(
        row()
            .gap(8.0)
            .child(
                button("vocab-import-save", "⌘⏎", &format!("import {n}"), ink)
                    .on_press(|s: &mut Studio| s.vocab.save_import()),
            )
            .child(
                button("vocab-import-cancel", "esc", "cancel", ink)
                    .on_press(|s: &mut Studio| s.vocab.close_import()),
            ),
    )
}

fn form(s: &Studio, ink: Ink) -> El {
    let v = &s.vocab;
    let Some(f) = &v.form else { return col() };
    let title = if f.id.is_some() {
        "edit term"
    } else {
        "new term"
    };
    let keep = f.keep_case;
    col()
        .key("vocab-form")
        .w_full()
        .gap(6.0)
        .padding(8.0)
        .border(1.0, ink.border)
        .child(section(title, ink))
        .child(field(
            "TERM",
            input(&v.form_canonical, "vocab-canonical", "Term", ink)
                .on_edit(|s: &mut Studio| &mut s.vocab.form_canonical),
            ink,
        ))
        .child(field(
            "TYPED",
            row()
                .gap(8.0)
                .center_y()
                .child(
                    input(&v.form_typed, "vocab-typed", "Typed form", ink)
                        .on_edit(|s: &mut Studio| &mut s.vocab.form_typed)
                        .w(200.0),
                )
                .child(mono("as I type writes this; empty = lower case", ink.muted)),
            ink,
        ))
        .child(field(
            "SOUNDS LIKE",
            input(
                &v.form_sounds,
                "vocab-sounds",
                "Sounds like, comma-separated",
                ink,
            )
            .on_edit(|s: &mut Studio| &mut s.vocab.form_sounds),
            ink,
        ))
        .child(field(
            "",
            checkbox("vocab-keep-case", keep, "keep exact case", ink)
                .on_press(|s: &mut Studio| s.vocab.toggle_form_case()),
            ink,
        ))
        .child(field("", check_lines(&v.form_check, ink), ink))
        .child(
            row()
                .gap(8.0)
                .pl(LABEL_W + 8.0)
                .child(
                    button("vocab-save", "⏎", "save", ink)
                        .on_press(|s: &mut Studio| s.vocab.save_form()),
                )
                .child(
                    button("vocab-cancel", "esc", "cancel", ink)
                        .on_press(|s: &mut Studio| s.vocab.close_form()),
                ),
        )
}

fn test_field(s: &Studio, ink: Ink) -> El {
    let v = &s.vocab;
    let mut c = col().w_full().gap(4.0).child(section("test", ink)).child(
        input(
            &v.test,
            "vocab-test",
            "Type a sentence to see what cleanup does",
            ink,
        )
        .on_edit(|s: &mut Studio| &mut s.vocab.test)
        .w_full(),
    );
    match &v.test_out {
        Some(o) => {
            c = c.child(
                row().gap(6.0).child(mono("→", ink.muted)).child(
                    text(o.text.clone())
                        .font(BODY)
                        .color(ink.fg)
                        .wrap()
                        .selectable(true)
                        .key("vocab-test-out"),
                ),
            );
            let mut trace = if o.patches.is_empty() {
                "no edits".to_owned()
            } else {
                o.patches.join(" · ")
            };
            trace.push_str(&format!("    {:.2} ms", o.micros as f64 / 1000.0));
            c = c.child(mono(trace, ink.muted).wrap());
            for h in &o.held {
                c = c.child(note(h.clone(), ink));
            }
        }
        None => {
            c = c.child(mono(
                "⌘T · runs cleanup here with this vocabulary (light style)",
                ink.muted,
            ));
        }
    }
    c
}

/// The teach sheet (13 §3.3.3), centred over a translucent backdrop scrim while open
/// (screen review 2026-11-28 #17).
pub fn teach_sheet(s: &Studio, ink: Ink, _left: f32, _top: f32) -> Option<El> {
    let v = &s.vocab;
    let sheet = v.teach.as_ref()?;
    let keep = sheet.keep_case;
    let mut c = col()
        .key("teach")
        .w(SHEET_W)
        .padding(12.0)
        .gap(8.0)
        .fill(ink.bg)
        .border(1.0, ink.fg)
        .role("dialog")
        .label("Teach")
        .child(section("teach", ink))
        .child(field(
            "HEARD",
            input(&v.teach_heard, "vocab-heard", "Heard", ink)
                .on_edit(|s: &mut Studio| &mut s.vocab.teach_heard),
            ink,
        ))
        .child(field(
            "SHOULD BE",
            input(&v.teach_canonical, "vocab-should-be", "Should be", ink)
                .on_edit(|s: &mut Studio| &mut s.vocab.teach_canonical),
            ink,
        ))
        .child(field(
            "TYPED",
            input(
                &v.teach_typed,
                "vocab-teach-typed",
                "Typed form (optional)",
                ink,
            )
            .on_edit(|s: &mut Studio| &mut s.vocab.teach_typed),
            ink,
        ))
        .child(field(
            "",
            checkbox("teach-keep-case", keep, "keep exact case", ink).on_press(|s: &mut Studio| {
                if let Some(t) = &mut s.vocab.teach {
                    t.keep_case = !t.keep_case;
                }
            }),
            ink,
        ))
        .child(rule(1.0, ink.rule));
    let (count, count_color, body) = match &sheet.preview {
        PreviewState::Idle => (
            if v.teach_check.edit.is_some() {
                "checking earlier takes…".to_owned()
            } else {
                "enter heard and should-be to preview".to_owned()
            },
            ink.muted,
            None,
        ),
        PreviewState::Waiting => ("replaying History…".to_owned(), ink.muted, None),
        PreviewState::Failed(e) => (format!("! {e}"), ink.fg, None),
        PreviewState::Ready(p) => {
            let n = p.matches;
            let line = format!(
                "would change {n} earlier take{} (of {} replayed)",
                if n == 1 { "" } else { "s" },
                p.scanned
            );
            (line, ink.fg, Some(p))
        }
    };
    let expanded = sheet.expanded;
    c = c.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(mono(count, count_color).key("teach-count").grow(1.0))
            .child(
                plain_button(
                    "teach-expand",
                    if expanded { "hide" } else { "preview" },
                    ink,
                )
                .on_press(|s: &mut Studio| {
                    if let Some(t) = &mut s.vocab.teach {
                        t.expanded = !t.expanded;
                    }
                }),
            ),
    );
    c = c.child(check_lines(&v.teach_check, ink));
    if let Some(p) = body {
        // M4 exit: the taught take, fixed in the preview before saving.
        if let Some(f) = &p.focus {
            let fixed = f.before != f.after;
            c = c.child(mono(
                if fixed {
                    "this take, after teaching:"
                } else {
                    "this take doesn't change:"
                },
                ink.muted,
            ));
            c = c.child(
                text(f.after.clone())
                    .font(BODY)
                    .color(ink.fg)
                    .wrap()
                    .key("teach-focus"),
            );
        }
        if expanded {
            let mut list = col().gap(6.0).key("teach-changes");
            for ch in &p.changes {
                list = list.child(
                    col()
                        .gap(1.0)
                        .child(note(format!("− {}", ch.before), ink))
                        .child(mono(format!("+ {}", ch.after), ink.fg).wrap()),
                );
            }
            if p.matches as usize > p.changes.len() {
                list = list.child(mono(
                    format!("… and {} more", p.matches as usize - p.changes.len()),
                    ink.muted,
                ));
            }
            c = c.child(
                col()
                    .max_h(180.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            );
        }
    }
    c = c.child(note(
        "preview: cleanup over stored transcripts · the engine's spelling bias needs audio and starts with your next take",
        ink,
    ));
    c = c.child(
        row()
            .w_full()
            .gap(8.0)
            .child(rune::el().grow(1.0))
            .child(
                button("teach-cancel", "esc", "cancel", ink)
                    .on_press(|s: &mut Studio| s.vocab.close_teach()),
            )
            .child(
                button("teach-save", "⏎", "teach", ink)
                    .on_press(|s: &mut Studio| s.vocab.save_teach()),
            ),
    );
    Some(
        rune::el()
            .key("teach-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(ink.bg.alpha(0.75))
            .hit()
            .center()
            .child(c),
    )
}
