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
//! `wait ms N`, `polly` (types `polly` into search and presses ⏎), `wait squawk` (the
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
            _ => true,
        }
    }
}
