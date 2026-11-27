//! Dev-harness only (`--features dev-harness`, dev bundles for `cargo xtask e2e`): runs a
//! script of Studio actions through the same handlers the keys call (`R`, `⌘B`, `A`,
//! `⌫⌫`, `⌘W`), so `e2e studio-actions` drives Studio without System Events automation
//! (a TCC prompt the harness must never raise). Every step logs `harness step` with its
//! outcome; a step that doesn't complete in [`STEP_TIMEOUT`] logs `ok=false` and the
//! script goes on, so the verdict names the step that failed.
//!
//! `--harness-script <file>`: a JSON array of steps:
//! `select N` (Nth row, newest first), `pin`, `apply`, `rerun`, `delete`, `close`,
//! `wait pinned`, `wait copied`, `wait versions N`, `wait gone`, `wait navigate`,
//! `wait ms N`.
//! Vocabulary (13 §3.3.3): `tab vocabulary|history`, `teach <heard> => <should be>` (on
//! the selected take), `wait preview`, `teach-save`, `add-term Name|sounds|…`,
//! `edit-term Name|sounds|…`, `delete-term Name`, `test <sentence>`, `wait saves N`,
//! `wait terms N`.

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
        let timed_out = at.elapsed() > STEP_TIMEOUT;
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
            (Some("delete"), _) => {
                self.deleted = s.selected;
                // ⌫ asks, the second ⌫ deletes (13 §3.3.2).
                s.delete();
                s.delete();
            }
            (Some("close"), _) => tx.close_window(),
            (Some(w), _) => vocab_start(w, step, s),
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
            ["wait", "pinned"] => detail.is_some_and(|d| d.pinned),
            ["wait", "copied"] => s.copied > 0,
            ["wait", "versions", ..] => detail.is_some_and(|d| d.versions.len() >= n(2)),
            ["wait", "gone"] => self
                .deleted
                .is_some_and(|t| !s.rows.is_empty() && s.rows.iter().all(|r| r.take != t)),
            ["wait", "navigate"] => s.navigated > 0,
            ["wait", "ms", ..] => at.elapsed() >= Duration::from_millis(n(2) as u64),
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
            ["test", ..] => s.vocab.test_out.is_some(),
            _ => true,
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
            s.vocab.form_sounds = TextEdit::new(&parts[1..].join(", "));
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
        _ => {}
    }
}

/// What a finished step shows, for the verdict: the preview's count and the taught take.
fn vocab_detail(step: &str, s: &Studio) -> String {
    match step {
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
