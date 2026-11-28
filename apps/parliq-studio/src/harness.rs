//! Dev-harness only (`--features dev-harness`, dev bundles for `cargo xtask e2e`): runs a
//! script of Studio actions through the same handlers the keys call (`R`, `⌘B`, `A`,
//! `⌫⌫`, `⌘W`), so `e2e studio-actions` drives Studio without System Events automation
//! (a TCC prompt the harness must never raise). Every step logs `harness step` with its
//! outcome; a step that doesn't complete in [`STEP_TIMEOUT`] logs `ok=false` and the
//! script goes on, so the verdict names the step that failed.
//!
//! `--harness-script <file>`: a JSON array of steps:
//! `select N` (Nth row, newest first), `pin`, `apply`, `rerun`, `rerun-with <id|daily>`
//! (History's RE-RUN WITH choice for the next `rerun`), `delete`, `close`,
//! `wait pinned`, `wait copied`, `wait versions N`, `wait gone`, `wait navigate`,
//! `wait ms N`. Labs (13 §3.3.5, `e2e studio-labs`): `tab labs`, `labs corpus <id>`,
//! `labs models all`, `labs cleanup <off|verbatim|light|as_i_type>`, `labs run` (accepted),
//! `wait labs-done N` (N runs finished), `labs export <dir>`, `labs drill`, `labs card
//! <bench|ab>`, `labs ab`, `labs ab-rule first` (if any), `labs compare N` (the Nth past run).
//! Polly (`e2e studio-polly`): `polly` (types `polly` into search and presses ⏎), `wait squawk` (the
//! Squawk Report's numbers arrived), `wait polly gone` (the egg ended by itself).
//! Vocabulary (13 §3.3.3): `tab vocabulary|history`, `teach <heard> => <should be>` (on
//! the selected take), `wait preview`, `teach-save`, `add-term Name|sounds|…`,
//! `edit-term Name|sounds|…`, `delete-term Name`, `test <sentence>`, `wait saves N`,
//! `wait terms N`. USED and import (13 §3.3.3): `import-csv <file>` (its text pasted into the
//! import field), `import-save`, `wait import-plan N` (N edits previewed), `wait imports N`,
//! `wait used <Term> <N>`.
//! Settings and onboarding steps are in [`crate::setup_harness`].

use crate::app::{Detail, Studio, Tab};
use crate::vocab::PreviewState;
use parliq_core::TakeId;
use rune::TextEdit;
use rune::Tx;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const STEP_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Script {
    steps: VecDeque<String>,
    /// The step in progress and when it started.
    current: Option<(String, Instant)>,
    /// The take the last `delete` acted on, for `wait gone`.
    deleted: Option<TakeId>,
    /// The take the last `select` chose, until its detail lands.
    selecting: Option<TakeId>,
    /// A Labs counter's value when the step started.
    mark: u32,
}

impl Script {
    pub fn load(path: &str) -> Option<Script> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| tracing::error!(%path, error = %e, "harness script unreadable"))
            .ok()?;
        let steps: Vec<String> = serde_json::from_str(&text)
            .map_err(|e| tracing::error!(error = %e, "harness script is not a JSON string array"))
            .ok()?;
        tracing::info!(steps = steps.len(), "harness script loaded");
        Some(Script {
            steps: steps.into(),
            current: None,
            deleted: None,
            selecting: None,
            mark: 0,
        })
    }

    /// Runs from `Studio::poll`: starts the next step, or checks the one in progress.
    pub fn tick(&mut self, s: &mut Studio, tx: &mut Tx) {
        if self.current.is_none() {
            let Some(step) = self.steps.pop_front() else {
                return;
            };
            self.start(&step, s, tx);
            self.current = Some((step, Instant::now()));
        }
        tx.wake_after(Duration::from_millis(100));
        let Some((step, at)) = self.current.clone() else {
            return;
        };
        let done = self.done(&step, at, s);
        // A bench run loads models in fresh workers at background QoS: minutes, not seconds.
        let limit = if step.starts_with("wait labs-done") {
            Duration::from_secs(900)
        } else {
            STEP_TIMEOUT
        };
        let timed_out = at.elapsed() > limit;
        if done || timed_out {
            tracing::info!(
                step = %step,
                ok = done,
                ms = at.elapsed().as_millis() as u64,
                notice = s.notice.as_deref().unwrap_or(""),
                vocab = s.vocab.notice.as_deref().unwrap_or(""),
                detail = %vocab_detail(&step, s),
                "harness step"
            );
            self.current = None;
        }
    }

    fn start(&mut self, step: &str, s: &mut Studio, tx: &mut Tx) {
        let mut w = step.split_whitespace();
        match (w.next(), w.next()) {
            (Some("pin"), _) => s.toggle_pin(),
            (Some("apply"), _) => s.apply_held(),
            (Some("rerun"), _) => s.rerun(),
            // History's RE-RUN WITH chooser (13 §2.12 step 5): `daily` or an installed id.
            (Some("rerun-with"), Some(id)) => {
                s.rerun_with = s
                    .settings
                    .models
                    .iter()
                    .find(|m| m.model.id.as_str() == id && !m.daily)
                    .map(|m| m.model.clone());
                if id != "daily" && s.rerun_with.is_none() {
                    tracing::error!(step, "harness: no such installed model to re-run with");
                }
            }
            (Some("delete"), _) => {
                self.deleted = s.selected;
                // First ⌫ previews impact with the agent; `done` confirms once Ready.
                s.delete();
            }
            (Some("close"), _) => tx.close_window(),
            (Some("tab"), Some("labs")) => s.tab = crate::app::Tab::Labs,
            (Some("labs"), Some(what)) => self.start_labs(what, w.next(), s),
            (Some("polly"), _) => {
                s.search = rune::TextEdit::new(crate::polly::TRIGGER);
                s.submit_search();
            }
            (Some(w), _) => {
                vocab_start(w, step, s);
                crate::setup_harness::start(step, s, tx);
            }
            _ => {}
        }
    }

    fn done(&mut self, step: &str, at: Instant, s: &mut Studio) -> bool {
        let words: Vec<&str> = step.split_whitespace().collect();
        let n = |i: usize| {
            words
                .get(i)
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0)
        };
        if words.first() == Some(&"select") && self.selecting.is_none() {
            let Some(take) = s.rows.get(n(1)).map(|r| r.take) else {
                return false;
            };
            self.selecting = Some(take);
            s.select(take);
        }
        let detail = match &s.detail {
            Detail::Loaded(d) => Some(d),
            _ => None,
        };
        match words.as_slice() {
            ["select", ..] => {
                let landed = detail.is_some_and(|d| Some(d.summary.take) == self.selecting);
                if landed {
                    self.selecting = None;
                }
                landed
            }
            ["delete"] => match &s.confirm_delete {
                Some(crate::app::ConfirmDelete::Ready { take, .. })
                    if Some(*take) == self.deleted =>
                {
                    s.delete();
                    true
                }
                Some(crate::app::ConfirmDelete::Loading(_)) => false,
                _ => true,
            },
            ["wait", "pinned"] => detail.is_some_and(|d| d.pinned),
            ["wait", "copied"] => s.copied > 0,
            ["wait", "versions", ..] => detail.is_some_and(|d| d.versions.len() >= n(2)),
            ["wait", "gone"] => self
                .deleted
                .is_some_and(|t| !s.rows.is_empty() && s.rows.iter().all(|r| r.take != t)),
            ["wait", "navigate"] => s.navigated > 0,
            ["wait", "squawk"] => s
                .polly
                .as_ref()
                .is_some_and(|p| matches!(p.report(), Some(Ok(_)))),
            ["wait", "polly", "gone"] => s.polly.is_none(),
            ["wait", "ms", ..] => at.elapsed() >= Duration::from_millis(n(2) as u64),
            ["wait", "labs-done", ..] => s.labs.finished_runs as usize >= n(2),
            ["labs", "corpus", id] => {
                s.labs.choices.is_some() && {
                    s.labs.select_corpus(id);
                    true
                }
            }
            ["labs", "models", "all"] => match &s.labs.choices {
                Some(c) => {
                    s.labs.models = c.models.iter().map(|m| m.id.clone()).collect();
                    !s.labs.models.is_empty()
                }
                None => false,
            },
            ["labs", "run"] => s.labs.running() || s.labs.finished_runs > self.mark,
            ["labs", "export", ..] => s.labs.exports_done > self.mark,
            ["labs", "drill"] => s.labs.drills_done > self.mark,
            ["labs", "ab"] => s.labs.ab_done > self.mark,
            ["labs", "ab-rule", "first"] => {
                let first = s
                    .labs
                    .ab
                    .as_ref()
                    .and_then(|v| v.rules.first().map(|r| r.rule.clone()));
                // Nothing to pick when no rule proposed a patch on these takes.
                s.labs.ab_rule = first;
                true
            }
            ["labs", "compare", ..] => {
                if s.labs.compare.is_none()
                    && let Some(r) = s.labs.runs.get(n(2)).map(|r| r.run_id.clone())
                {
                    s.labs.set_compare(Some(r));
                }
                s.labs.compare_run.is_some()
            }
            ["wait", "preview"] => s
                .vocab
                .teach
                .as_ref()
                .is_some_and(|t| matches!(t.preview, PreviewState::Ready(_))),
            ["wait", "saves", ..] => s.vocab.saves as usize >= n(2),
            ["wait", "terms", ..] => s
                .vocab
                .library
                .as_ref()
                .is_some_and(|l| l.terms.len() == n(2)),
            ["teach", ..] => s.vocab.teach.is_some(),
            ["wait", "import-plan", ..] => s
                .vocab
                .import
                .as_ref()
                .is_some_and(|i| i.plan.edits.len() == n(2)),
            ["wait", "imports", ..] => s.vocab.imports as usize >= n(2),
            ["wait", "used", name, ..] => s.vocab.library.as_ref().is_some_and(|l| {
                l.terms
                    .iter()
                    .find(|t| t.canonical.eq_ignore_ascii_case(name))
                    .is_some_and(|t| l.used.get(&t.id).copied().unwrap_or(0) as usize >= n(3))
            }),
            ["test", ..] => s.vocab.test_out.is_some(),
            _ => crate::setup_harness::done(step, s),
        }
    }

    fn start_labs(&mut self, what: &str, arg: Option<&str>, s: &mut Studio) {
        let l = &mut s.labs;
        match (what, arg) {
            ("cleanup", Some(style)) => {
                l.cleanup = match style {
                    "verbatim" => Some(parliq_core::settings::OutputStyle::Verbatim),
                    "light" => Some(parliq_core::settings::OutputStyle::Light),
                    "as_i_type" => Some(parliq_core::settings::OutputStyle::AsIType),
                    _ => None,
                }
            }
            ("run", _) => {
                self.mark = l.finished_runs;
                l.start();
            }
            ("export", Some(dir)) => {
                self.mark = l.exports_done;
                l.export_dir = rune::TextEdit::new(dir);
                l.export();
            }
            ("drill", _) => {
                self.mark = l.drills_done;
                l.drill_first();
            }
            ("card", Some("ab")) => l.card = crate::labs::Card::CleanupAb,
            ("card", _) => l.card = crate::labs::Card::Bench,
            ("ab", _) => {
                self.mark = l.ab_done;
                l.run_ab();
            }
            _ => {}
        }
    }
}

/// Starts a Vocabulary step through the handlers the keys and buttons call.
fn vocab_start(word: &str, step: &str, s: &mut Studio) {
    let rest = step.split_once(' ').map_or("", |(_, r)| r).trim();
    let parts: Vec<&str> = rest.split('|').map(str::trim).collect();
    match word {
        "tab" => s.tab = Tab::parse(rest).unwrap_or(s.tab),
        "teach" => {
            let (heard, canonical) = rest.split_once("=>").unwrap_or((rest, rest));
            if let Some(take) = s.detail().map(|d| d.summary.take) {
                s.open_teach_with(take, heard.trim(), canonical.trim());
            }
        }
        "teach-save" => s.vocab.save_teach(),
        "add-term" | "edit-term" => {
            let existing = s.vocab.library.as_ref().and_then(|l| {
                l.terms
                    .iter()
                    .find(|t| t.canonical.eq_ignore_ascii_case(parts[0]))
                    .cloned()
            });
            if word == "edit-term" && existing.is_none() {
                return;
            }
            s.vocab
                .open_form(existing.as_ref().filter(|_| word == "edit-term"));
            s.vocab.form_canonical = TextEdit::new(parts[0]);
            s.vocab.form_sounds = TextEdit::new(parts[1..].join(", "));
            s.vocab.save_form();
        }
        "delete-term" => {
            let id = s.vocab.library.as_ref().and_then(|l| {
                l.terms
                    .iter()
                    .find(|t| t.canonical.eq_ignore_ascii_case(rest))
                    .map(|t| t.id)
            });
            if id.is_some() {
                s.vocab.selected = id;
                // ⌫ asks, the second ⌫ deletes.
                s.vocab.delete_selected();
                s.vocab.delete_selected();
            }
        }
        "test" => s.vocab.test = TextEdit::new(rest),
        "import-csv" => match std::fs::read_to_string(rest) {
            Ok(t) => s.vocab.import_text(&t),
            Err(e) => tracing::error!(error = %e, "harness: csv unreadable"),
        },
        "import-save" => s.vocab.save_import(),
        _ => {}
    }
}

/// What a finished step shows, for the verdict: the preview's count and the taught take.
fn vocab_detail(step: &str, s: &Studio) -> String {
    match step {
        _ if step.starts_with("wait import-plan") => s
            .vocab
            .import
            .as_ref()
            .map(|i| format!("summary={:?}", i.plan.summary()))
            .unwrap_or_default(),
        _ if step.starts_with("wait used") => s
            .vocab
            .library
            .as_ref()
            .map(|l| format!("used={:?}", l.used))
            .unwrap_or_default(),
        "wait preview" => match s.vocab.teach.as_ref().map(|t| &t.preview) {
            Some(PreviewState::Ready(p)) => format!(
                "matches={} scanned={} focus_after={:?}",
                p.matches,
                p.scanned,
                p.focus.as_ref().map_or("", |f| f.after.as_str())
            ),
            _ => String::new(),
        },
        _ if step.starts_with("test ") => s
            .vocab
            .test_out
            .as_ref()
            .map(|o| format!("out={:?}", o.text))
            .unwrap_or_default(),
        _ => String::new(),
    }
}
