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
//! `wait ms N`. Labs (13 §3.3.5, `e2e studio-labs`): `tab labs`, `labs corpus <id>`,
//! `labs models all`, `labs cleanup <off|verbatim|light|as_i_type>`, `labs run` (accepted),
//! `wait labs-done N` (N runs finished), `labs export <dir>`, `labs drill`, `labs card
//! <bench|ab>`, `labs ab`, `labs ab-rule first` (if any), `labs compare N` (the Nth past run).
//! Polly (`e2e studio-polly`): `polly` (types `polly` into search and presses ⏎), `wait squawk` (the
//! Squawk Report's numbers arrived), `wait polly gone` (the egg ended by itself).

use crate::app::{Detail, Studio};
use parliq_core::TakeId;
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
            (Some("tab"), Some("labs")) => s.tab = crate::app::Tab::Labs,
            (Some("labs"), Some(what)) => self.start_labs(what, w.next(), s),
            (Some("polly"), _) => {
                s.search = rune::TextEdit::new(crate::polly::TRIGGER);
                s.submit_search();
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
            _ => true,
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
