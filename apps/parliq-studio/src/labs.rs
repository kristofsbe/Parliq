//! Studio › Labs (13 §2.13, §3.3.5, §4.4): the Bench card (corpus, models, cleanup,
//! passes; `⌘R` run, `⌘.` stop; live progress; the scorecard table; `⌘E` export; past runs
//! and a run-to-run comparison; the per-take drill-down) and the Cleanup A/B card (per-rule
//! applied, held, survival and hold-back, with example takes per rule).
//!
//! The agent runs every bench and answers every query ([`crate::labs_link`]); this module
//! keeps the selection state and draws it. Formatting lives in [`crate::labs_present`].
//! Numbers are shown as stored, never animated (AGENTS.md · Text and numbers).

use crate::app::Studio;
use crate::labs_link::{LabsCall, LabsLink, LabsReply};
use crate::labs_present::{self as present, COLS};
use crate::view::{Ink, button, mono, section};
use parliq_core::ModelId;
use parliq_core::settings::OutputStyle;
use parliq_ipc::bench::{
    AbConfig, AbSource, BenchAttemptView, BenchCandidate, BenchChoices, BenchProgressView,
    BenchRunSummary, BenchRunView, BenchSpec, BenchTakeResultView, CleanupAbSpec, CleanupAbView,
    CorpusFilter,
};
use parliq_ipc::worker::TimingMode;
use parliq_ui::tokens::MONO_11;
use rune::{
    El, Key, KeyEvent, LocalTime, ScrollSpec, Span, TextEdit, Tx, col, rich, row, rule, text,
    text_input,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Re-read a running run's attempts at most this often from progress events.
const RUN_REFRESH: Duration = Duration::from_millis(800);
const COL_W: f32 = 64.0;
/// The model column takes what the numeric columns leave, down to this; its label truncates.
const MODEL_MIN_W: f32 = 160.0;
/// Space between the model label and the first numeric column, on top of the row gap
/// (13 §5.5 scale: 8 + 4 = 12 pt).
const MODEL_GAP: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Card {
    Bench,
    CleanupAb,
}

/// Labs' cleanup choices, in cycle order (`None` = off, 09 §3.4).
const STYLES: [Option<OutputStyle>; 4] = [
    None,
    Some(OutputStyle::Verbatim),
    Some(OutputStyle::Light),
    Some(OutputStyle::AsIType),
];
const LIMITS: [Option<u32>; 4] = [None, Some(10), Some(25), Some(50)];

pub fn style_name(s: Option<OutputStyle>) -> &'static str {
    match s {
        None => "off",
        Some(OutputStyle::Verbatim) => "verbatim",
        Some(OutputStyle::Light) => "light",
        Some(OutputStyle::AsIType) => "as_i_type",
    }
}

fn next_style(s: Option<OutputStyle>) -> Option<OutputStyle> {
    let i = STYLES.iter().position(|x| *x == s).unwrap_or(0);
    STYLES[(i + 1) % STYLES.len()]
}

pub struct Labs {
    pub link: LabsLink,
    pub card: Card,
    loaded: bool,
    pub choices: Option<BenchChoices>,
    pub choices_error: Option<String>,
    pub corpus: Option<String>,
    pub limit: Option<u32>,
    pub reviewed_only: bool,
    pub models: Vec<ModelId>,
    pub cleanup: Option<OutputStyle>,
    pub passes: u16,
    pub runs: Vec<BenchRunSummary>,
    pub runs_error: Option<String>,
    pub selected: Option<String>,
    pub run: Option<(BenchRunView, Vec<BenchAttemptView>)>,
    /// The run compared against the selected one.
    pub compare: Option<String>,
    pub compare_run: Option<(BenchRunView, Vec<BenchAttemptView>)>,
    /// Live progress of the run the agent is running.
    pub progress: Option<(String, BenchProgressView)>,
    last_refresh: Option<Instant>,
    pub drill: Option<String>,
    pub drill_rows: Vec<BenchTakeResultView>,
    pub export_dir: TextEdit,
    pub exported: Vec<PathBuf>,
    pub ab_corpus_source: bool,
    pub ab_a: Option<OutputStyle>,
    pub ab_b: Option<OutputStyle>,
    pub ab: Option<Box<CleanupAbView>>,
    pub ab_rule: Option<String>,
    pub notice: Option<String>,
    /// Counters for the dev harness's waits.
    pub finished_runs: u32,
    pub exports_done: u32,
    pub ab_done: u32,
    pub drills_done: u32,
}

/// `~/Parliq/labs`: outside Desktop, Documents and Downloads, which macOS guards with a
/// Files and Folders prompt Studio must never raise unasked. Any directory can be typed.
pub fn default_export_dir() -> String {
    "~/Parliq/labs".into()
}

fn expand(dir: &str) -> PathBuf {
    match dir.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(dir),
    }
}

impl Labs {
    pub fn new(link: LabsLink) -> Self {
        Self {
            link,
            card: Card::Bench,
            loaded: false,
            choices: None,
            choices_error: None,
            corpus: None,
            limit: None,
            reviewed_only: false,
            models: Vec::new(),
            cleanup: Some(OutputStyle::Light),
            passes: 1,
            runs: Vec::new(),
            runs_error: None,
            selected: None,
            run: None,
            compare: None,
            compare_run: None,
            progress: None,
            last_refresh: None,
            drill: None,
            drill_rows: Vec::new(),
            export_dir: TextEdit::new(default_export_dir()),
            exported: Vec::new(),
            ab_corpus_source: false,
            ab_a: None,
            ab_b: Some(OutputStyle::Light),
            ab: None,
            ab_rule: None,
            notice: None,
            finished_runs: 0,
            exports_done: 0,
            ab_done: 0,
            drills_done: 0,
        }
    }

    /// Loads choices and runs the first time the tab shows.
    pub fn ensure_loaded(&mut self) {
        if !self.loaded {
            self.loaded = true;
            self.link.send(LabsCall::Choices);
            self.link.send(LabsCall::Runs);
        }
    }

    /// The header's `bench N/M` while a run goes.
    pub fn header(&self) -> Option<String> {
        self.progress.as_ref().and_then(|(_, p)| present::header(p))
    }

    pub fn running(&self) -> bool {
        self.progress
            .as_ref()
            .is_some_and(|(_, p)| !p.stage.finished())
    }

    #[cfg(feature = "dev-harness")]
    pub fn select_corpus(&mut self, id: &str) {
        self.corpus = Some(id.to_owned());
    }

    /// Cycles to the next corpus in the choices.
    pub fn next_corpus(&mut self) {
        let Some(c) = &self.choices else { return };
        if c.corpora.is_empty() {
            return;
        }
        let i = self
            .corpus
            .as_ref()
            .and_then(|id| c.corpora.iter().position(|x| &x.id == id))
            .map_or(0, |i| (i + 1) % c.corpora.len());
        self.corpus = Some(c.corpora[i].id.clone());
    }

    pub fn toggle_model(&mut self, id: &ModelId) {
        match self.models.iter().position(|m| m == id) {
            Some(i) => {
                self.models.remove(i);
            }
            None => self.models.push(id.clone()),
        }
    }

    pub fn next_limit(&mut self) {
        let i = LIMITS.iter().position(|x| *x == self.limit).unwrap_or(0);
        self.limit = LIMITS[(i + 1) % LIMITS.len()];
    }

    /// `⌘R`: the selected corpus, models (in the order shown) and cleanup.
    pub fn start(&mut self) {
        let Some(corpus) = self.corpus.clone() else {
            self.notice = Some("choose a corpus".into());
            return;
        };
        let order: Vec<ModelId> = self
            .choices
            .as_ref()
            .map(|c| c.models.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default();
        let models: Vec<ModelId> = order
            .into_iter()
            .filter(|m| self.models.contains(m))
            .collect();
        if models.is_empty() {
            self.notice = Some("choose at least one model".into());
            return;
        }
        let spec = BenchSpec {
            corpus,
            filter: CorpusFilter {
                limit: self.limit,
                reviewed_only: self.reviewed_only,
                tag: None,
            },
            candidates: models
                .into_iter()
                .map(|model| BenchCandidate {
                    model,
                    cleanup: self.cleanup,
                    lists: None,
                })
                .collect(),
            passes: self.passes,
            timing: TimingMode::Background,
        };
        tracing::info!(corpus = %spec.corpus, candidates = spec.candidates.len(), "labs: start");
        self.notice = Some("starting: the agent freezes the corpus…".into());
        self.link.send(LabsCall::Start(spec));
    }

    /// `⌘.`: stop the run the agent is running.
    pub fn stop(&mut self) {
        match &self.progress {
            Some((run, p)) if !p.stage.finished() => {
                let run = run.clone();
                self.notice = Some("stopping after the unit in flight…".into());
                self.link.send(LabsCall::Stop { run });
            }
            _ => self.notice = Some("no bench is running".into()),
        }
    }

    /// `⌘E`: every export format of the selected run into the chosen directory.
    pub fn export(&mut self) {
        let Some(run) = self.selected.clone() else {
            self.notice = Some("select a run to export".into());
            return;
        };
        let dir = expand(self.export_dir.text.trim());
        self.notice = Some(format!("exporting to {}…", dir.display()));
        self.link.send(LabsCall::Export { run, dir });
    }

    pub fn select_run(&mut self, run: &str) {
        if self.selected.as_deref() == Some(run) {
            return;
        }
        self.selected = Some(run.to_owned());
        self.run = None;
        self.drill = None;
        self.drill_rows.clear();
        if self.compare.as_deref() == Some(run) {
            self.compare = None;
            self.compare_run = None;
        }
        self.link.send(LabsCall::Run {
            run: run.to_owned(),
        });
    }

    pub fn set_compare(&mut self, run: Option<String>) {
        self.compare_run = None;
        self.compare = run.filter(|r| Some(r) != self.selected.as_ref());
        if let Some(r) = self.compare.clone() {
            self.link.send(LabsCall::Run { run: r });
        }
    }

    /// `⏎`: the per-take drill-down of a candidate.
    pub fn drill_into(&mut self, attempt: &str) {
        self.drill = Some(attempt.to_owned());
        self.drill_rows.clear();
        self.link.send(LabsCall::Results {
            attempt: attempt.to_owned(),
        });
    }

    /// `⏎` with nothing chosen: the first candidate of the selected run.
    pub fn drill_first(&mut self) {
        let first = self
            .run
            .as_ref()
            .and_then(|(_, a)| a.first().map(|a| a.attempt_id.clone()));
        if let Some(a) = first {
            self.drill_into(&a);
        }
    }

    pub fn run_ab(&mut self) {
        let source = if self.ab_corpus_source {
            match self.corpus.clone() {
                Some(corpus) => AbSource::Corpus {
                    corpus,
                    filter: CorpusFilter {
                        limit: self.limit,
                        reviewed_only: self.reviewed_only,
                        tag: None,
                    },
                },
                None => {
                    self.notice = Some("choose a corpus".into());
                    return;
                }
            }
        } else {
            let attempt = self.drill.clone().or_else(|| {
                self.run
                    .as_ref()
                    .and_then(|(_, a)| a.first().map(|a| a.attempt_id.clone()))
            });
            match attempt {
                Some(attempt) => AbSource::Attempt { attempt },
                None => {
                    self.notice = Some("select a run: A/B replays its raw transcripts".into());
                    return;
                }
            }
        };
        self.ab_rule = None;
        self.notice = Some("cleanup a/b…".into());
        self.link.send(LabsCall::Ab(CleanupAbSpec {
            source,
            a: AbConfig {
                style: self.ab_a,
                lists: None,
            },
            b: AbConfig {
                style: self.ab_b,
                lists: None,
            },
        }));
    }

    /// Friendly display name for a model id from the loaded choices (screen review 2026-11-28 #18).
    pub fn model_label<'a>(&'a self, id: &'a str) -> &'a str {
        self.choices
            .as_ref()
            .and_then(|c| c.models.iter().find(|m| m.id.as_str() == id))
            .map(|m| m.display_name.as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(id)
    }

    /// A `BenchProgress` event from the agent.
    pub fn on_progress(&mut self, run: String, state: BenchProgressView) {
        let finished = state.stage.finished();
        let fresh = self.progress.as_ref().is_none_or(|(r, _)| *r != run);
        if fresh && !self.runs.iter().any(|r| r.run_id == run) {
            self.link.send(LabsCall::Runs);
        }
        if self.selected.is_none() {
            self.select_run(&run);
        }
        let due = self.last_refresh.is_none_or(|t| t.elapsed() >= RUN_REFRESH);
        if self.selected.as_deref() == Some(run.as_str()) && (due || finished) {
            self.last_refresh = Some(Instant::now());
            self.link.send(LabsCall::Run { run: run.clone() });
        }
        if finished {
            tracing::info!(%run, stage = ?state.stage, done = state.done, total = state.total, "labs: run finished");
            self.finished_runs += 1;
            if self
                .notice
                .as_deref()
                .is_some_and(|n| n.starts_with("bench running"))
            {
                self.notice = None;
            }
            self.link.send(LabsCall::Runs);
        }
        self.progress = Some((run, state));
    }

    /// Bench rows changed in the store (another client, or a run elsewhere).
    pub fn on_store_changed(&mut self) {
        if self.loaded && !self.running() {
            self.link.send(LabsCall::Runs);
        }
    }

    pub fn apply(&mut self, r: LabsReply) {
        match r {
            LabsReply::Choices(Ok(c)) => {
                if self.corpus.is_none() {
                    // Pinned when it has takes with audio, else the fixture clips.
                    self.corpus = c
                        .corpora
                        .iter()
                        .find(|x| x.with_audio > 0)
                        .or(c.corpora.first())
                        .map(|x| x.id.clone());
                }
                if self.models.is_empty() {
                    self.models = c.models.iter().map(|m| m.id.clone()).collect();
                }
                tracing::info!(
                    corpora = c.corpora.len(),
                    models = c.models.len(),
                    "labs: choices loaded"
                );
                self.choices_error = None;
                self.choices = Some(c);
            }
            LabsReply::Choices(Err(e)) => self.choices_error = Some(e),
            LabsReply::Runs(Ok(runs)) => {
                self.runs_error = None;
                if self.selected.is_none()
                    && let Some(first) = runs.first().map(|r| r.run_id.clone())
                {
                    self.runs = runs;
                    self.select_run(&first);
                } else {
                    self.runs = runs;
                }
            }
            LabsReply::Runs(Err(e)) => self.runs_error = Some(e),
            LabsReply::Run { run, view } => match view {
                Ok(Some(v)) => {
                    if let Some(p) = v.0.progress.clone()
                        && self.progress.as_ref().is_none_or(|(r, _)| *r == run)
                    {
                        self.progress = Some((run.clone(), p));
                    }
                    if self.selected.as_deref() == Some(run.as_str()) {
                        self.run = Some(*v);
                    } else if self.compare.as_deref() == Some(run.as_str()) {
                        self.compare_run = Some(*v);
                    }
                }
                Ok(None) => {
                    if self.selected.as_deref() == Some(run.as_str()) {
                        self.run = None;
                        self.notice = Some("this run is gone".into());
                    }
                }
                Err(e) => self.notice = Some(format!("run · {e}")),
            },
            LabsReply::Results { attempt, rows } => {
                if self.drill.as_deref() == Some(attempt.as_str()) {
                    match rows {
                        Ok(rows) => {
                            tracing::info!(rows = rows.len(), "labs: drill-down loaded");
                            self.drills_done += 1;
                            self.drill_rows = rows;
                        }
                        Err(e) => self.notice = Some(format!("results · {e}")),
                    }
                }
            }
            LabsReply::Started(Ok(run)) => {
                tracing::info!(%run, "labs: bench accepted");
                self.notice =
                    Some("bench running in the agent · closing Studio won't stop it".into());
                self.selected = None;
                self.select_run(&run);
                self.progress = None;
                self.link.send(LabsCall::Runs);
            }
            LabsReply::Started(Err(e)) => self.notice = Some(format!("start · {e}")),
            LabsReply::Stopped(r) => {
                self.notice = Some(match r {
                    Ok(()) => "stop requested".into(),
                    Err(e) => format!("stop · {e}"),
                })
            }
            LabsReply::Exported { files, .. } => match files {
                Ok(files) => {
                    tracing::info!(
                        files = ?files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>(),
                        "labs: export written"
                    );
                    self.exports_done += 1;
                    self.notice = Some(format!(
                        "exported {} files to {}",
                        files.len(),
                        files
                            .first()
                            .and_then(|f| f.parent())
                            .map(|d| d.display().to_string())
                            .unwrap_or_default()
                    ));
                    self.exported = files;
                }
                Err(e) => self.notice = Some(format!("export · {e}")),
            },
            LabsReply::Ab(Ok(v)) => {
                tracing::info!(
                    takes = v.takes,
                    rules = v.rules.len(),
                    differing = v.differing,
                    "labs: cleanup a/b loaded"
                );
                self.ab_done += 1;
                self.notice = None;
                self.ab = Some(v);
            }
            LabsReply::Ab(Err(e)) => self.notice = Some(format!("cleanup a/b · {e}")),
        }
    }
}

/// From `Studio::poll`: load on first show, apply replies.
pub fn poll(s: &mut Studio) -> bool {
    if s.tab == crate::app::Tab::Labs {
        s.labs.ensure_loaded();
    }
    let mut changed = false;
    // A reply can send a follow-up (runs → run); inline sources answer it at once.
    for _ in 0..4 {
        let replies = s.labs.link.drain();
        if replies.is_empty() {
            break;
        }
        changed = true;
        for r in replies {
            s.labs.apply(r);
        }
    }
    changed
}

/// 13 §4.4 Labs keys: `⌘R` run, `⌘.` stop, `⌘E` export, `⏎` drill into the first row.
pub fn on_key(s: &mut Studio, e: &KeyEvent, tx: &mut Tx) -> bool {
    if tx.focused() == Some("labs-export-dir") {
        if matches!(e.key, Key::Enter | Key::Escape) {
            tx.blur();
            return true;
        }
        return false;
    }
    let l = &mut s.labs;
    if e.mods.cmd {
        match &e.key {
            Key::Command('r') => l.start(),
            Key::Command('.') => l.stop(),
            Key::Command('e') => l.export(),
            _ => return false,
        }
        return true;
    }
    match &e.key {
        Key::Enter => l.drill_first(),
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------- view

fn chip(key: String, label: String, on: bool, ink: Ink) -> El {
    let r = row()
        .key(key)
        .h(22.0)
        .px(6.0)
        .center_y()
        .border(1.0, ink.border)
        .role("button")
        .label(label.clone())
        .child(mono(label, if on { ink.bg } else { ink.fg }));
    if on {
        r.fill(ink.fg)
    } else {
        r.hover(ink.hover)
    }
}

fn cellw(s: impl Into<String>, w: f32, c: rune::Color) -> El {
    mono(s, c).w(w)
}

/// A scorecard row: the model column flexes, the numeric columns keep `COL_W`.
fn table_row() -> El {
    row().w_full().gap(4.0)
}

/// The model column's cell: grows into the row's spare width, cuts a long label with "…" and
/// keeps `MODEL_GAP` before the numbers. `min_w` comes last: `truncate` resets it to 0.
fn model_cell(s: impl Into<String>, c: rune::Color) -> El {
    mono(s, c)
        .grow(1.0)
        .truncate()
        .mr(MODEL_GAP)
        .min_w(MODEL_MIN_W)
}

pub fn view(s: &Studio, ink: Ink) -> El {
    let l = &s.labs;
    let tabs = row()
        .gap(8.0)
        .child(
            chip(
                "labs-card-bench".into(),
                "BENCH".into(),
                l.card == Card::Bench,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.card = Card::Bench),
        )
        .child(
            chip(
                "labs-card-ab".into(),
                "CLEANUP A/B".into(),
                l.card == Card::CleanupAb,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.card = Card::CleanupAb),
        )
        .child(mono(
            if l.link.connected {
                ""
            } else {
                "· past runs read-only: the bench runs inside Parliq"
            },
            ink.muted,
        ));
    let body = match l.card {
        Card::Bench => col()
            .gap(10.0)
            .child(bench(l, ink))
            .child(make_active(s, ink)),
        Card::CleanupAb => cleanup_ab(l, ink),
    };
    // `min_w(0)`: a wide child scrolls or cuts inside the padding instead of widening the
    // pane past the window's right edge.
    let mut c = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .child(section("labs", ink))
        .child(tabs);
    if let Some(n) = &l.notice {
        c = c.child(mono(n.clone(), ink.fg).key("labs-notice").wrap());
    }
    c.child(
        col()
            .key("labs-body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(body.w_full().gap(8.0)),
    )
}

fn controls(l: &Labs, ink: Ink) -> El {
    let corpus = l
        .choices
        .as_ref()
        .and_then(|c| c.corpora.iter().find(|x| Some(&x.id) == l.corpus.as_ref()));
    let corpus_label = match corpus {
        Some(c) => format!("corpus: {} ({}) ▾", c.name, c.with_audio),
        None => "corpus: — ▾".into(),
    };
    // screen review 2026-11-28 #10 & #18: wrap controls across clear rows so [⌘R run] and
    // [⌘. stop] are never pushed off-screen at 980 px, and show display names for models.
    let mut models = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(mono("models:", ink.muted));
    if let Some(c) = &l.choices {
        for m in &c.models {
            let on = l.models.contains(&m.id);
            let id = m.id.clone();
            let name = if m.display_name.trim().is_empty() {
                m.id.as_str()
            } else {
                m.display_name.as_str()
            };
            models = models.child(
                chip(
                    format!("labs-model-{}", m.id),
                    format!("{} {name}", if on { "☑" } else { "☐" }),
                    false,
                    ink,
                )
                .on_press(move |s: &mut Studio| s.labs.toggle_model(&id)),
            );
        }
    }
    let line1 = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            chip("labs-corpus".into(), corpus_label, false, ink)
                .on_press(|s: &mut Studio| s.labs.next_corpus()),
        )
        .child(
            chip(
                "labs-limit".into(),
                match l.limit {
                    None => "all".into(),
                    Some(n) => format!("last {n}"),
                },
                false,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.next_limit()),
        )
        .child(
            chip(
                "labs-reviewed".into(),
                format!(
                    "{} reviewed refs only",
                    if l.reviewed_only { "☑" } else { "☐" }
                ),
                false,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.reviewed_only = !s.labs.reviewed_only),
        );
    let line3 = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            chip(
                "labs-cleanup".into(),
                format!("cleanup: {}", style_name(l.cleanup)),
                false,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.cleanup = next_style(s.labs.cleanup)),
        )
        .child(
            chip(
                "labs-passes".into(),
                format!("passes: {}", l.passes),
                false,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.passes = if s.labs.passes == 1 { 3 } else { 1 }),
        )
        .child(button("labs-run", "⌘R", "run", ink).on_press(|s: &mut Studio| s.labs.start()))
        .child(button("labs-stop", "⌘.", "stop", ink).on_press(|s: &mut Studio| s.labs.stop()));
    let mut c = col()
        .w_full()
        .gap(6.0)
        .child(line1)
        .child(models)
        .child(line3);
    if let Some(e) = &l.choices_error {
        c = c.child(mono(format!("! {e}"), ink.muted).wrap());
    }
    c
}

/// `Make active` (13 §2.13 step 5, ADR-110): makes a benched model the daily one, the same
/// `SelectDailyModel` as Settings › Model `[use]`; a model the agent can't run says why.
fn make_active(s: &Studio, ink: Ink) -> El {
    let mut r = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(mono("make active:", ink.muted));
    let Some(c) = &s.labs.choices else {
        return r;
    };
    let daily = s
        .settings
        .models
        .iter()
        .find(|m| m.daily)
        .map(|m| m.model.id.clone());
    for m in &c.models {
        let key = match m.sha256 {
            Some(sha) => parliq_ipc::ModelKey {
                id: m.id.clone(),
                sha256: sha,
            },
            None => continue,
        };
        let name = if m.display_name.trim().is_empty() {
            m.id.as_str()
        } else {
            m.display_name.as_str()
        };
        if daily.as_ref() == Some(&m.id) {
            r = r.child(
                mono(format!("{name} · in use"), ink.fg).key(format!("labs-active-{}", m.id)),
            );
        } else if let Some(why) = &m.needs {
            r = r.child(mono(format!("{name} · {why}"), ink.muted));
        } else {
            r = r.child(
                chip(
                    format!("labs-make-active-{}", m.id),
                    format!("● {name}"),
                    false,
                    ink,
                )
                .on_press(move |s: &mut Studio| crate::settings::use_model(s, key.clone())),
            );
        }
    }
    r
}

fn bench(l: &Labs, ink: Ink) -> El {
    let mut c = col().gap(10.0).child(controls(l, ink));
    if let Some((run_id, p)) = &l.progress {
        let run_still_active = l.run.as_ref().is_some_and(|(r, _)| {
            r.summary.run_id == *run_id
                && matches!(r.summary.status.as_str(), "running" | "queued" | "paused")
        });
        c = c.child(
            mono(
                present::progress_line_with(p, |id| l.model_label(id), run_still_active),
                ink.fg,
            )
            .key("labs-progress"),
        );
    }
    match &l.run {
        Some((run, attempts)) => c = c.child(scorecard(run, attempts, l, ink)),
        None if l.selected.is_some() => c = c.child(mono("loading run…", ink.muted)),
        None => {
            c = c.child(mono(
                "no runs yet · pick a corpus and models, then ⌘R",
                ink.muted,
            ))
        }
    }
    if let (Some((_, a)), Some((cv, b))) = (&l.run, &l.compare_run) {
        c = c.child(compare(a, cv, b, l, ink));
    }
    if l.drill.is_some() {
        c = c.child(drill(l, ink));
    }
    c.child(runs(l, ink))
}

fn table_head(ink: Ink) -> El {
    let mut r = table_row().child(model_cell("MODEL", ink.fg));
    for c in &COLS {
        r = r.child(cellw(c.head, COL_W, ink.fg));
    }
    col().child(r).child(rule(1.0, ink.fg))
}

fn scorecard(run: &BenchRunView, attempts: &[BenchAttemptView], l: &Labs, ink: Ink) -> El {
    let s = &run.summary;
    let when = LocalTime::at(s.created_at_ms);
    let head = format!(
        "run {:04}-{:02}-{:02} {:02}:{:02} · {} · {} items · {:.1} s audio · {} pass · {} · {} · on {}",
        when.year,
        when.month,
        when.day,
        when.hour,
        when.minute,
        s.corpus_id,
        s.item_count,
        s.total_audio_sec,
        s.passes,
        s.timing_mode,
        s.status,
        if run.host_label.is_empty() {
            "?"
        } else {
            &run.host_label
        },
    );
    let scs: Vec<_> = attempts.iter().map(|a| a.scorecard.as_deref()).collect();
    let best = present::best(&scs);
    let base = scs.first().copied().flatten();
    let mut t = col().key("labs-scorecard").gap(2.0).child(table_head(ink));
    for (i, a) in attempts.iter().enumerate() {
        let sc = a.scorecard.as_deref();
        let mut r = table_row().center_y().child(model_cell(
            format!(
                "{} {}",
                present::row_label_with(a, |id| l.model_label(id)),
                if a.status == "completed" {
                    String::new()
                } else {
                    format!("({} {}/{})", a.status, a.committed_units, a.total_units)
                }
            ),
            ink.fg,
        ));
        for (ci, c) in COLS.iter().enumerate() {
            let v = present::cell(sc, c);
            let on = best[ci] == Some(i);
            let cell = mono(v, if on { ink.bg } else { ink.fg }).w(COL_W);
            r = r.child(if on { cell.fill(ink.fg) } else { cell });
        }
        let id = a.attempt_id.clone();
        t = t.child(
            r.key(format!("labs-attempt-{i}"))
                .hover(ink.hover)
                .role("row")
                .on_press(move |s: &mut Studio| s.labs.drill_into(&id)),
        );
        // Deltas against the baseline (first) row, and the n/K cohorts.
        if i > 0 {
            let mut d = table_row().child(model_cell("  Δ vs first", ink.muted));
            for c in &COLS {
                d = d.child(cellw(
                    present::delta(base, sc, c).unwrap_or_default(),
                    COL_W,
                    ink.muted,
                ));
            }
            t = t.child(d);
        }
        if let Some(sc) = sc {
            let ns: Vec<String> = COLS
                .iter()
                .map(|c| present::cohort(sc, c).unwrap_or_default())
                .collect();
            if ns.iter().any(|n| !n.is_empty()) {
                let mut d = table_row().child(model_cell("  n/K", ink.muted));
                for n in ns {
                    d = d.child(cellw(n, COL_W, ink.muted));
                }
                t = t.child(d);
            }
        }
        if let Some(e) = &a.error {
            t = t.child(mono(format!("  ✗ {e}"), ink.muted).wrap());
        }
    }
    let export = row()
        .gap(8.0)
        .center_y()
        .child(
            button("labs-export", "⌘E", "export md + csv", ink)
                .on_press(|s: &mut Studio| s.labs.export()),
        )
        .child(mono("to", ink.muted))
        .child(export_dir_box(l, ink))
        .child(
            button("labs-drill", "⏎", "per-take drill-down", ink)
                .on_press(|s: &mut Studio| s.labs.drill_first()),
        );
    let mut c = col()
        .gap(6.0)
        .child(mono(head, ink.muted).wrap().key("labs-run-head"))
        .child(t)
        .child(mono(present::TABLE_NOTE, ink.muted).wrap())
        .child(export);
    if !l.exported.is_empty() {
        let names: Vec<String> = l
            .exported
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        c = c.child(
            mono(format!("wrote {}", names.join(", ")), ink.muted)
                .wrap()
                .key("labs-exported"),
        );
    }
    c
}

/// The export directory: an editable field while it has focus, else the path cut in the middle
/// ("…" keeps the root and the last folders, as Finder does) so a long path never clips
/// mid-glyph. A click on the cut path focuses the field through its model.
fn export_dir_box(l: &Labs, ink: Ink) -> El {
    const W: f32 = 280.0;
    if l.export_dir.focused {
        return text_input(&l.export_dir, crate::view::UI)
            .key("labs-export-dir")
            .single_line()
            .on_edit(|s: &mut Studio| &mut s.labs.export_dir)
            .w(W)
            .px(6.0)
            .py(3.0)
            .border(1.0, ink.border)
            .color(ink.fg)
            .label("Export directory");
    }
    let path = l.export_dir.text.clone();
    row()
        .key("labs-export-dir-view")
        .w(W)
        .px(6.0)
        .py(3.0)
        .border(1.0, ink.border)
        .hover(ink.hover)
        .role("button")
        .label(format!("Export directory: {path}"))
        .child(
            text(path)
                .font(crate::view::UI)
                .color(ink.fg)
                .grow(1.0)
                .truncate_middle(),
        )
        .on_press(|s: &mut Studio| s.labs.export_dir.focused = true)
}

fn compare(
    a: &[BenchAttemptView],
    bv: &BenchRunView,
    b: &[BenchAttemptView],
    l: &Labs,
    ink: Ink,
) -> El {
    let when = LocalTime::at(bv.summary.created_at_ms);
    let mut t = col()
        .key("labs-compare")
        .gap(2.0)
        .child(section(
            &format!(
                "compare · other = run {:02}:{:02} {} ({}) · Δ = other − this",
                when.hour,
                when.minute,
                short(&bv.summary.run_id),
                bv.summary.corpus_id
            ),
            ink,
        ))
        .child(table_head(ink));
    for p in present::compare_with(a, b, |id| l.model_label(id)) {
        let mut r = table_row().child(model_cell(p.label, ink.fg));
        for c in &COLS {
            r = r.child(cellw(present::cell(p.other, c), COL_W, ink.fg));
        }
        let mut d = table_row().child(model_cell("  Δ", ink.muted));
        for c in &COLS {
            d = d.child(cellw(
                present::delta(p.this, p.other, c).unwrap_or_else(|| "—".into()),
                COL_W,
                ink.muted,
            ));
        }
        t = t.child(r).child(d);
    }
    t
}

fn short(id: &str) -> String {
    id[id.len().saturating_sub(6)..].to_ascii_lowercase()
}

fn drill(l: &Labs, ink: Ink) -> El {
    let label = l
        .run
        .as_ref()
        .and_then(|(_, a)| a.iter().find(|x| Some(&x.attempt_id) == l.drill.as_ref()))
        .map(|a| present::row_label_with(a, |id| l.model_label(id)))
        .unwrap_or_default();
    let mut c = col()
        .key("labs-drill-rows")
        .gap(6.0)
        .child(section(&format!("per-take · {label}"), ink));
    if l.drill_rows.is_empty() {
        return c.child(mono("loading…", ink.muted));
    }
    for (i, r) in l.drill_rows.iter().enumerate() {
        let mut tags = Vec::new();
        if r.negation_errors > 0 {
            tags.push(format!("[NEG]×{}", r.negation_errors));
        }
        if r.number_errors > 0 {
            tags.push(format!("[NUM]×{}", r.number_errors));
        }
        if r.false_term_inserts > 0 {
            tags.push(format!("[NAME]×{}", r.false_term_inserts));
        }
        let meta = format!(
            "#{} pass {} · WER {} · CWER {} · NER {} · held {}/{} · key-up→text {} ms{}{}",
            r.ordinal,
            r.pass,
            r.wer.map_or("—".into(), |x| format!("{:.1}%", x * 100.0)),
            r.cwer.map_or("—".into(), |x| format!("{:.1}%", x * 100.0)),
            r.ner_score.map_or("—".into(), |x| format!("{x:.1}")),
            r.held_back_patches,
            r.total_proposed_patches,
            r.sim_keyup_to_text_ms
                .map_or("—".into(), |x| format!("{x:.0}")),
            if r.reviewed {
                ""
            } else {
                " · reference unreviewed"
            },
            if tags.is_empty() {
                String::new()
            } else {
                format!(" · {}", tags.join(" "))
            },
        );
        // Ember marks only critical-word errors (13 §3.3.5).
        let spans = match meta.find('[') {
            Some(at) => vec![Span::new(at, meta.len()).color(ink.accent)],
            None => vec![],
        };
        c = c.child(
            col()
                .key(format!("labs-take-{i}"))
                .gap(2.0)
                .child(rich(meta, spans).font(MONO_11).color(ink.muted).wrap())
                .child(
                    row()
                        .gap(12.0)
                        .items_start()
                        .child(text_col("reference", &r.reference, ink))
                        .child(text_col("delivered", &r.cleaned_text, ink)),
                ),
        );
    }
    c
}

fn text_col(name: &str, t: &str, ink: Ink) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(mono(name.to_uppercase(), ink.muted))
        .child(
            // Transcripts are shown as stored (AGENTS.md).
            text(if t.is_empty() {
                "—".to_owned()
            } else {
                t.to_owned()
            })
            .font(crate::view::ROW_TEXT)
            .color(ink.fg)
            .wrap()
            .selectable(true),
        )
}

fn runs(l: &Labs, ink: Ink) -> El {
    let mut c = col()
        .key("labs-runs")
        .gap(2.0)
        .child(section("past runs", ink));
    if let Some(e) = &l.runs_error {
        return c.child(mono(format!("! {e}"), ink.muted).wrap());
    }
    if l.runs.is_empty() {
        return c.child(mono("none stored", ink.muted));
    }
    for (i, r) in l.runs.iter().enumerate() {
        let on = l.selected.as_deref() == Some(r.run_id.as_str());
        let cmp = l.compare.as_deref() == Some(r.run_id.as_str());
        let t = LocalTime::at(r.created_at_ms);
        let models: Vec<&str> = r.models.iter().map(|id| l.model_label(id)).collect();
        let line = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}  {:<28} {:>3} items  {:<10} {}",
            t.year,
            t.month,
            t.day,
            t.hour,
            t.minute,
            r.corpus_id,
            r.item_count,
            r.status,
            models.join(", "),
        );
        let id = r.run_id.clone();
        let id2 = r.run_id.clone();
        let item = row()
            .key(format!("labs-run-{i}"))
            .w_full()
            .h(22.0)
            .px(6.0)
            .gap(8.0)
            .center_y()
            .role("row")
            .child(
                mono(line, if on { ink.bg } else { ink.fg })
                    .grow(1.0)
                    .truncate()
                    .on_press(move |s: &mut Studio| s.labs.select_run(&id)),
            )
            .child(
                chip(
                    format!("labs-compare-{i}"),
                    if cmp {
                        "comparing".into()
                    } else {
                        "compare".into()
                    },
                    cmp,
                    ink,
                )
                .on_press(move |s: &mut Studio| {
                    let next =
                        (s.labs.compare.as_deref() != Some(id2.as_str())).then(|| id2.clone());
                    s.labs.set_compare(next);
                }),
            );
        c = c.child(if on {
            item.fill(ink.fg)
        } else {
            item.hover(ink.hover)
        });
    }
    c
}

fn cleanup_ab(l: &Labs, ink: Ink) -> El {
    let source = if l.ab_corpus_source {
        format!("source: corpus {} ▾", l.corpus.as_deref().unwrap_or("—"))
    } else {
        let label = l
            .run
            .as_ref()
            .and_then(|(_, a)| {
                a.iter()
                    .find(|x| Some(&x.attempt_id) == l.drill.as_ref())
                    .or(a.first())
            })
            .map(|a| present::row_label_with(a, |id| l.model_label(id)))
            .unwrap_or_else(|| "—".into());
        format!("source: selected run · {label} ▾")
    };
    let controls = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            chip("labs-ab-source".into(), source, false, ink)
                .on_press(|s: &mut Studio| s.labs.ab_corpus_source = !s.labs.ab_corpus_source),
        )
        .child(
            chip(
                "labs-ab-a".into(),
                format!("A: {}", style_name(l.ab_a)),
                false,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.ab_a = next_style(s.labs.ab_a)),
        )
        .child(
            chip(
                "labs-ab-b".into(),
                format!("B: {}", style_name(l.ab_b)),
                false,
                ink,
            )
            .on_press(|s: &mut Studio| s.labs.ab_b = next_style(s.labs.ab_b)),
        )
        .child(
            button("labs-ab-run", "⏎", "compare", ink).on_press(|s: &mut Studio| s.labs.run_ab()),
        );
    let mut c = col().gap(10.0).child(controls);
    let Some(v) = &l.ab else {
        return c.child(mono(
            "replays frozen raw transcripts through two cleanup configs (09 §5.1): no audio, no worker",
            ink.muted,
        ));
    };
    let held = |x: &parliq_core::bench::Scorecard| {
        format!(
            "{} takes held · {} patches held",
            parliq_core::bench::fmt::pct_s(x.held_takes_pct),
            parliq_core::bench::fmt::ratio_pct(x.held_patch_rate)
        )
    };
    c = c.child(
        col()
            .key("labs-ab-summary")
            .gap(2.0)
            .child(
                mono(
                    format!(
                        "{} · A = {} · B = {} · {} takes · {} differ",
                        v.title, v.a_label, v.b_label, v.takes, v.differing,
                    ),
                    ink.fg,
                )
                .wrap(),
            )
            .child(
                mono(
                    present::ab_delta_line(v.cwer_delta, v.ner_cleanup_delta_delta),
                    ink.fg,
                )
                .wrap(),
            )
            .child(mono(format!("A: {}", held(&v.a)), ink.muted))
            .child(mono(format!("B: {}", held(&v.b)), ink.muted)),
    );
    let w = 56.0;
    let head = row()
        .gap(4.0)
        .child(cellw("RULE", 200.0, ink.fg))
        .child(cellw("A APPL", w, ink.fg))
        .child(cellw("A HELD", w, ink.fg))
        .child(cellw("A SURV", w, ink.fg))
        .child(cellw("A HOLD", w, ink.fg))
        .child(cellw("B APPL", w, ink.fg))
        .child(cellw("B HELD", w, ink.fg))
        .child(cellw("B SURV", w, ink.fg))
        .child(cellw("B HOLD", w, ink.fg))
        .child(cellw("HELD BY", 200.0, ink.fg));
    let mut t = col()
        .key("labs-ab-rules")
        .gap(2.0)
        .child(head)
        .child(rule(1.0, ink.fg));
    if v.rules.is_empty() {
        t = t.child(mono("no rule proposed a patch on these takes", ink.muted));
    }
    for (i, r) in v.rules.iter().enumerate() {
        let on = l.ab_rule.as_deref() == Some(r.rule.as_str());
        let fg = if on { ink.bg } else { ink.fg };
        let mut line = row()
            .gap(4.0)
            .child(cellw(r.rule.clone(), 200.0, fg).truncate());
        for x in present::ab_cells(&r.a)
            .into_iter()
            .chain(present::ab_cells(&r.b))
        {
            line = line.child(cellw(x, w, fg));
        }
        line = line.child(cellw(present::guards(&r.a, &r.b), 200.0, fg).truncate());
        let rule_id = r.rule.clone();
        let line =
            line.key(format!("labs-ab-rule-{i}"))
                .role("row")
                .on_press(move |s: &mut Studio| {
                    s.labs.ab_rule = (s.labs.ab_rule.as_deref() != Some(rule_id.as_str()))
                        .then(|| rule_id.clone());
                });
        t = t.child(if on {
            line.fill(ink.fg)
        } else {
            line.hover(ink.hover)
        });
    }
    c = c.child(t);
    // Drill-down: the takes for the chosen rule, else every take that differs.
    let items: Vec<_> = v
        .items
        .iter()
        .filter(|x| match &l.ab_rule {
            Some(r) => {
                x.a_rules.contains(r)
                    || x.b_rules.contains(r)
                    || x.a_held.iter().any(|(h, _)| h == r)
                    || x.b_held.iter().any(|(h, _)| h == r)
            }
            None => x.differs,
        })
        .collect();
    let mut d = col().key("labs-ab-items").gap(6.0).child(section(
        &match &l.ab_rule {
            Some(r) => format!("takes · {r}"),
            None => "takes that differ".into(),
        },
        ink,
    ));
    if items.is_empty() {
        d = d.child(mono("none", ink.muted));
    }
    for (i, x) in items.iter().enumerate() {
        let held: Vec<String> = x
            .a_held
            .iter()
            .map(|(r, g)| format!("A ◆ {r} by {g}"))
            .chain(x.b_held.iter().map(|(r, g)| format!("B ◆ {r} by {g}")))
            .collect();
        let mut item = col()
            .key(format!("labs-ab-item-{i}"))
            .gap(2.0)
            .child(mono(
                format!("{}{}", x.id, if x.differs { " · differs" } else { "" }),
                ink.muted,
            ))
            .child(
                row()
                    .gap(12.0)
                    .items_start()
                    .child(text_col("raw", &x.raw, ink))
                    .child(text_col("a", &x.a, ink))
                    .child(text_col("b", &x.b, ink)),
            );
        if !held.is_empty() {
            let line = held.join(" · ");
            let spans: Vec<Span> = line
                .match_indices('◆')
                .map(|(at, _)| Span::new(at, at + '◆'.len_utf8()).color(ink.accent))
                .collect();
            item = item.child(rich(line, spans).font(MONO_11).color(ink.muted).wrap());
        }
        d = d.child(item);
    }
    c.child(d)
}
