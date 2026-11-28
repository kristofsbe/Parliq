//! Studio's state and its handlers (13 §3.3.1 shell, §3.3.2 History, §4.4 keys).

use crate::agent_link::{AgentLink, AgentRequest, LinkEvent};
use crate::backend::{Backend, ReadyAudio, Reply, Request};
use crate::search;
use parliq_core::{PatchId, TakeId, TranscriptVersionId};
use parliq_ipc::{EntityRef, StudioTab, StudioUiState};
use parliq_store::{CleanData, HistoryCursor, HistoryRow, TakeDetail};
use rune::{Key, KeyEvent, Player, PlayerState, TextEdit, Tx};
use std::time::Duration;

/// The rail's tabs (13 §3.3.1). Only History is built in this milestone slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    History,
    Vocabulary,
    Labs,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::History, Tab::Vocabulary, Tab::Labs, Tab::Settings];

    /// `--tab <name>` (02b `StudioTab`, as the menu passes it).
    pub fn parse(s: &str) -> Option<Tab> {
        Some(match s {
            "history" => Tab::History,
            "vocabulary" => Tab::Vocabulary,
            "labs" => Tab::Labs,
            "settings" => Tab::Settings,
            _ => return None,
        })
    }

    /// 02b `StudioTab` (navigation and saved UI state). Tabs Studio doesn't have yet
    /// open History.
    pub fn from_ipc(t: StudioTab) -> Tab {
        match t {
            StudioTab::Vocabulary => Tab::Vocabulary,
            StudioTab::Labs => Tab::Labs,
            StudioTab::Settings => Tab::Settings,
            StudioTab::History | StudioTab::Onboarding | StudioTab::About => Tab::History,
        }
    }

    pub fn to_ipc(self) -> StudioTab {
        match self {
            Tab::History => StudioTab::History,
            Tab::Vocabulary => StudioTab::Vocabulary,
            Tab::Labs => StudioTab::Labs,
            Tab::Settings => StudioTab::Settings,
        }
    }

    pub fn rail_label(self) -> &'static str {
        match self {
            Tab::History => "01 HIST",
            Tab::Vocabulary => "02 VOCAB",
            Tab::Labs => "03 LABS",
            Tab::Settings => "04 SET",
        }
    }
}

pub enum Detail {
    None,
    Loading,
    Loaded(Box<TakeDetail>),
    Failed(String),
}

pub enum Audio {
    None,
    /// Waveform preview loaded on select, before Play exports a playback WAV
    /// (screen review 2026-11-28 #15).
    WaveOnly {
        take: TakeId,
        wave: String,
        duration_ms: u64,
    },
    Loading(TakeId),
    Ready {
        take: TakeId,
        wave: String,
        duration_ms: u64,
        player: Option<Player>,
    },
    Failed(TakeId, String),
}

/// Two-step History delete confirmation (02b rule 4): first `⌫` asks the agent for
/// `PreviewDelete`, then shows linked draft and bench-run impact before the second `⌫`
/// confirms with that exact impact digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmDelete {
    Loading(TakeId),
    Ready {
        take: TakeId,
        expected: u64,
        drafts: u32,
        benches: u32,
        digest: parliq_core::Sha256,
    },
}

pub fn delete_confirm_message(drafts: u32, benches: u32) -> String {
    let mut extras = Vec::new();
    if drafts > 0 {
        extras.push(format!(
            "{drafts} linked {}",
            if drafts == 1 { "draft" } else { "drafts" }
        ));
    }
    if benches > 0 {
        extras.push(format!(
            "{benches} bench {}",
            if benches == 1 { "run" } else { "runs" }
        ));
    }
    match extras.as_slice() {
        [] => "press ⌫ again to delete this take and its audio".into(),
        [one] => format!("press ⌫ again to delete this take, its audio, and {one}"),
        [a, b] => format!("press ⌫ again to delete this take, its audio, {a}, and {b}"),
        _ => "press ⌫ again to delete this take and its audio".into(),
    }
}

pub struct Studio {
    pub tab: Tab,
    pub backend: Backend,
    pub link: Box<dyn AgentLink>,
    pub search: TextEdit,
    /// The query the list shows; a search runs when the box's text differs.
    pub query: String,
    seq: u64,
    pub rows: Vec<HistoryRow>,
    /// Bumped when `rows` is replaced, for `virtual_rows_version`.
    pub rows_version: u64,
    pub more: Option<HistoryCursor>,
    pub list_error: Option<String>,
    pub loaded_once: bool,
    pub selected: Option<TakeId>,
    pub detail: Detail,
    pub audio: Audio,
    /// One status line for actions (copied, needs the agent, …).
    pub notice: Option<String>,
    /// Confirm before ⌫ deletes (13 §3.3.2, 02b rule 4).
    pub confirm_delete: Option<ConfirmDelete>,
    pub export: Option<crate::audio::ExportDir>,
    waker: Option<rune::Waker>,
    /// The agent stored a held override: copy that version's text once its detail lands
    /// (13 §2.6 step 4: apply outside the editor copies; nothing is re-pasted).
    pending_copy: Option<TranscriptVersionId>,
    /// An in-flight re-run `(take, previous version count)` so the "re-run: the agent is
    /// transcribing…" notice updates when the new version arrives (screen review 2026-11-28 #8).
    pending_rerun: Option<(TakeId, usize)>,
    /// An agent event changed History: re-read the list (and the open take) once.
    stale: Option<Option<TakeId>>,
    /// Held edits applied and copied, and tab switches from the agent, this session
    /// (counted for the dev harness's waits and the log).
    pub copied: u32,
    pub navigated: u32,
    /// Studio › Labs (13 §3.3.5).
    pub labs: crate::labs::Labs,
    /// The Polly easter egg while it plays (13 §7.1).
    pub polly: Option<crate::polly::Polly>,
    /// Rune's clock at the latest `poll`, in seconds (simulated in headless runs).
    pub clock: f64,
    /// Studio › Vocabulary and the teach sheet (13 §3.3.3).
    pub vocab: crate::vocab::VocabState,
    /// Settings (13 §3.3.4) and the replies it shares with onboarding.
    pub settings: crate::settings::SettingsPane,
    /// History's re-run model (13 §2.12 step 5): `None` = the daily model.
    pub rerun_with: Option<parliq_ipc::ModelKey>,
    /// Onboarding (13 §3.3.6), shown in place of the tabs while `Some`.
    pub onboarding: Option<crate::onboarding::Onboarding>,
    #[cfg(feature = "dev-harness")]
    pub harness: Option<crate::harness::Script>,
}

impl Studio {
    pub fn new(
        tab: Tab,
        backend: Backend,
        link: Box<dyn AgentLink>,
        export: Option<crate::audio::ExportDir>,
    ) -> Self {
        let mut s = Self {
            tab,
            backend,
            link,
            search: TextEdit::new(""),
            query: String::new(),
            seq: 0,
            rows: Vec::new(),
            rows_version: 0,
            more: None,
            list_error: None,
            loaded_once: false,
            selected: None,
            detail: Detail::None,
            audio: Audio::None,
            notice: None,
            confirm_delete: None,
            export,
            waker: None,
            pending_copy: None,
            pending_rerun: None,
            stale: None,
            copied: 0,
            navigated: 0,
            labs: crate::labs::Labs::new(crate::labs_link::LabsLink::inline(
                Box::new(crate::labs_link::NoLabs("Labs isn't connected".into())),
                false,
            )),
            polly: None,
            clock: 0.0,
            vocab: Default::default(),
            settings: Default::default(),
            rerun_with: None,
            onboarding: None,
            #[cfg(feature = "dev-harness")]
            harness: None,
        };
        s.reload();
        // Headless runs serve inline: land the first page (and its first detail) now.
        s.pump();
        s
    }

    /// Restores the UI state the agent kept from the last close (13 §3.3.1). An explicit
    /// `--tab` from the menu wins over the saved tab.
    pub fn restore(&mut self, saved: StudioUiState, keep_tab: bool) {
        tracing::info!(
            tab = ?saved.tab,
            selected = saved.selected.is_some(),
            query = !saved.query.is_empty(),
            "ui state restored"
        );
        if !keep_tab && let Some(t) = saved.tab {
            self.tab = Tab::from_ipc(t);
        }
        if !saved.query.is_empty() {
            self.search = TextEdit::new(&saved.query);
            self.query = saved.query;
            self.reload();
        }
        if let Some(take) = saved.selected {
            self.select(take);
        }
        self.pump();
    }

    /// What 13 §3.3.1 restores next time: tab, selection and query.
    pub fn ui_state(&self) -> StudioUiState {
        StudioUiState {
            tab: Some(self.tab.to_ipc()),
            selected: self.selected,
            query: self.query.clone(),
        }
    }

    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.backend.set_waker(waker.clone());
        self.link.set_waker(waker.clone());
        self.labs.link.set_waker(waker.clone());
        self.vocab.set_waker(waker.clone());
        self.waker = Some(waker);
    }

    /// Re-runs the list query from the top.
    pub fn reload(&mut self) {
        self.seq += 1;
        self.backend.send(Request::List {
            seq: self.seq,
            filter: search::parse(&self.query),
            after: None,
        });
    }

    pub fn load_more(&mut self) {
        if let Some(after) = self.more.take() {
            self.backend.send(Request::List {
                seq: self.seq,
                filter: search::parse(&self.query),
                after: Some(after),
            });
        }
    }

    pub fn select(&mut self, take: TakeId) {
        if self.selected == Some(take) {
            return;
        }
        self.selected = Some(take);
        self.confirm_delete = None;
        self.pending_rerun = None;
        self.notice = None;
        self.stop_audio();
        self.detail = Detail::Loading;
        self.backend.send(Request::Detail { take });
    }

    /// Moves the selection by `delta` rows (↑/↓).
    pub fn step(&mut self, delta: isize, tx: &mut Tx) {
        if self.rows.is_empty() {
            return;
        }
        let at = self
            .selected
            .and_then(|t| self.rows.iter().position(|r| r.take == t));
        let next = match at {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize,
        };
        let take = self.rows[next].take;
        self.select(take);
        tx.scroll_into_view(row_key(take));
        if next + 1 == self.rows.len() {
            self.load_more();
        }
    }

    fn stop_audio(&mut self) {
        if let Audio::Ready {
            player: Some(p), ..
        } = &self.audio
        {
            p.pause();
        }
        self.audio = Audio::None;
    }

    pub fn detail(&self) -> Option<&TakeDetail> {
        match &self.detail {
            Detail::Loaded(d) => Some(d),
            _ => None,
        }
    }

    /// `Space` / `▶`: loads the take's audio on first use, then plays or pauses.
    pub fn toggle_play(&mut self, tx: &mut Tx) {
        let Some(d) = self.detail() else { return };
        let take = d.summary.take;
        match &self.audio {
            Audio::Ready {
                take: t,
                player: Some(p),
                ..
            } if *t == take => {
                if matches!(p.state(), PlayerState::Playing) {
                    p.pause();
                } else {
                    p.play();
                    tx.wake_after(Duration::from_millis(100));
                }
            }
            Audio::Ready { take: t, .. } | Audio::Failed(t, _) if *t == take => {}
            Audio::Loading(t) if *t == take => {}
            _ => {
                let info = d.audio;
                self.audio = Audio::Loading(take);
                self.backend.send(Request::Audio { take, info });
            }
        }
    }

    pub fn copy_final(&mut self, tx: &mut Tx) {
        let Some(text) = self
            .detail()
            .and_then(|d| d.latest())
            .map(|v| v.final_text().to_owned())
        else {
            return;
        };
        tx.copy(text);
        self.notice = Some("copied final text".into());
    }

    fn ask(&mut self, req: AgentRequest, what: &str) {
        self.notice = Some(match self.link.request(req) {
            Ok(()) => format!("{what}: sent to the agent"),
            Err(e) => format!("{what} · {e}"),
        });
    }

    /// What the agent reported since the last frame.
    fn link_events(&mut self) -> bool {
        let events = self.link.poll();
        let changed = !events.is_empty();
        for e in events {
            match e {
                LinkEvent::Done { req, result } => {
                    let what = req.what();
                    tracing::info!(what, ok = result.is_ok(), "agent request done");
                    self.notice = Some(match (&req, result) {
                        (AgentRequest::Rerun { .. }, Ok(_)) => {
                            "re-run: the agent is transcribing; the new version appears here".into()
                        }
                        (AgentRequest::Rerun { .. }, Err(m)) => {
                            self.pending_rerun = None;
                            format!("{what} · {m}")
                        }
                        (
                            AgentRequest::ApplyHeld { take, .. },
                            Ok(Some(EntityRef::Transcript(v))),
                        ) => {
                            self.pending_copy = Some(v);
                            self.stale = Some(Some(*take));
                            "apply held edit: stored as a new version".into()
                        }
                        (AgentRequest::Delete { take, .. }, Ok(_)) => {
                            self.forget(*take);
                            "deleted the take and its audio".into()
                        }
                        (_, Ok(_)) => format!("{what}: done"),
                        (_, Err(m)) => format!("{what} · {m}"),
                    });
                }
                LinkEvent::DeletePreview { take, result } => {
                    if self.confirm_delete == Some(ConfirmDelete::Loading(take))
                        && self.selected == Some(take)
                    {
                        match result {
                            Ok(impact) => {
                                self.notice =
                                    Some(delete_confirm_message(impact.drafts, impact.benches));
                                self.confirm_delete = Some(ConfirmDelete::Ready {
                                    take,
                                    expected: impact.revision,
                                    drafts: impact.drafts,
                                    benches: impact.benches,
                                    digest: impact.digest,
                                });
                            }
                            Err(e) => {
                                self.confirm_delete = None;
                                self.notice = Some(format!("delete · {e}"));
                            }
                        }
                    }
                }
                LinkEvent::HistoryChanged { take } => {
                    if let Some(t) = take {
                        crate::settings::take_committed(self, t);
                    }
                    // One re-read per frame, however many commits arrived.
                    self.stale = Some(match self.stale {
                        None => take,
                        Some(prev) if prev == take => prev,
                        Some(_) => None,
                    });
                }
                LinkEvent::Gone(take) => {
                    self.forget(take);
                    self.stale = Some(None);
                }
                LinkEvent::AudioGone(take) => {
                    if self.selected == Some(take) {
                        self.stop_audio();
                    }
                    if let Some(dir) = &self.export {
                        crate::audio::remove(dir.path(), &take.to_string());
                    }
                    self.stale = Some(Some(take));
                }
                LinkEvent::Navigate(tab) => {
                    tracing::info!(?tab, "navigate");
                    if tab == StudioTab::Onboarding && self.onboarding.is_none() {
                        self.onboarding = Some(Default::default());
                    }
                    self.tab = Tab::from_ipc(tab);
                    self.navigated += 1;
                }
                LinkEvent::Bench { run, state } => self.labs.on_progress(run, state),
                LinkEvent::BenchChanged => self.labs.on_store_changed(),
                LinkEvent::VocabularyChanged => self.vocab.reload(),
                LinkEvent::Setup(e) => crate::settings::on_event(self, e),
                LinkEvent::Lost => {
                    self.notice = Some("the agent went away; History is read-only".into());
                }
            }
        }
        changed
    }

    /// Drops a deleted take from the view and unlinks any cached playback WAV (02b rule 2).
    fn forget(&mut self, take: TakeId) {
        self.rows.retain(|r| r.take != take);
        self.rows_version += 1;
        if self.selected == Some(take) {
            self.stop_audio();
            self.selected = None;
            self.confirm_delete = None;
            self.detail = Detail::Failed("this take is gone".into());
        }
        if let Some(dir) = &self.export {
            crate::audio::remove(dir.path(), &take.to_string());
        }
    }

    /// Re-reads after agent events: the list, and the open take if it may have changed.
    fn refresh(&mut self) {
        let Some(which) = self.stale.take() else {
            return;
        };
        self.reload();
        if let Some(sel) = self.selected
            && which.is_none_or(|t| t == sel)
        {
            self.backend.send(Request::Detail { take: sel });
        }
    }

    /// Copies a stored held override's text once its version is in the open detail.
    fn copy_pending(&mut self, tx: &mut Tx) {
        let Some(v) = self.pending_copy else { return };
        let Some(text) = self
            .detail()
            .and_then(|d| d.versions.iter().find(|x| x.id == v))
            .map(|x| x.final_text().to_owned())
        else {
            return;
        };
        tx.copy(text);
        self.pending_copy = None;
        self.copied += 1;
        self.notice = Some("applied the held edit · copied".into());
        tracing::info!("held edit applied and copied");
    }

    /// `R`: re-transcribe with the daily model or the one chosen beside the button (02b
    /// `Rerun`, through the agent; another model runs in a fresh worker).
    pub fn rerun(&mut self) {
        let Some(d) = self.detail() else { return };
        let take = d.summary.take;
        let expected = d.summary.revision;
        let prev_versions = d.versions.len();
        let model = self.rerun_with.clone();
        let what = match &model {
            Some(m) => {
                let name = self
                    .settings
                    .models
                    .iter()
                    .find(|v| v.model == *m)
                    .map_or(m.id.as_str(), crate::settings_view::model_name);
                format!("re-run with {name}")
            }
            None => "re-run".to_owned(),
        };
        let req = AgentRequest::Rerun {
            take,
            expected,
            model,
        };
        self.pending_rerun = Some((take, prev_versions));
        self.ask(req, &what);
    }

    /// `⌘B`: pin or unpin for the bench.
    pub fn toggle_pin(&mut self) {
        let Some(d) = self.detail() else { return };
        let req = AgentRequest::SetPin {
            take: d.summary.take,
            expected: d.summary.revision,
            pinned: !d.pinned,
        };
        self.ask(req, if d.pinned { "unpin" } else { "pin to bench" });
    }

    /// `A`: apply the first held-back edit (13 §2.6).
    pub fn apply_held(&mut self) {
        let Some(d) = self.detail() else { return };
        let first = d.latest().and_then(|v| match &v.clean {
            CleanData::Record(r) => r.held_back.first().map(|h| h.patch.id),
            _ => None,
        });
        let Some(patch) = first else {
            self.notice = Some("nothing was kept as said".into());
            return;
        };
        self.apply_patch(patch);
    }

    pub fn apply_patch(&mut self, patch: PatchId) {
        let Some(d) = self.detail() else { return };
        let Some(version) = d.latest().map(|v| v.id) else {
            return;
        };
        let req = AgentRequest::ApplyHeld {
            take: d.summary.take,
            version,
            expected: d.summary.revision,
            patch,
        };
        self.ask(req, "apply held edit");
    }

    /// `⌫`: first press previews linked drafts and bench runs with the agent; second press
    /// confirms and deletes with that exact impact digest (02b rule 4).
    pub fn delete(&mut self) {
        let Some(take) = self.detail().map(|d| d.summary.take) else {
            return;
        };
        match self.confirm_delete.clone() {
            Some(ConfirmDelete::Ready {
                take: t,
                expected,
                digest,
                ..
            }) if t == take => {
                self.confirm_delete = None;
                let req = AgentRequest::Delete {
                    take,
                    expected,
                    impact: digest,
                };
                self.ask(req, "delete");
            }
            Some(ConfirmDelete::Loading(t)) if t == take => {}
            _ => match self.link.request(AgentRequest::PreviewDelete { take }) {
                Ok(()) => {
                    self.confirm_delete = Some(ConfirmDelete::Loading(take));
                    self.notice = Some("checking what deleting this take removes…".into());
                }
                Err(e) => {
                    self.confirm_delete = None;
                    self.notice = Some(format!("delete · {e}"));
                }
            },
        }
    }

    /// Applies replies from the backend; true when anything changed.
    pub fn pump(&mut self) -> bool {
        let replies = self.backend.drain();
        let changed = !replies.is_empty();
        for r in replies {
            self.apply(r);
        }
        changed
    }

    fn apply(&mut self, r: Reply) {
        match r {
            Reply::List { seq, append, rows } => {
                if seq != self.seq {
                    return; // an older query's answer
                }
                self.loaded_once = true;
                match rows {
                    Ok(rows) => {
                        self.list_error = None;
                        self.more = (rows.len() as u32 == crate::backend::PAGE)
                            .then(|| rows.last().map(HistoryRow::cursor))
                            .flatten();
                        if !append {
                            // Counts only: dictated text never goes to the log.
                            tracing::info!(
                                rows = rows.len(),
                                query = !self.query.is_empty(),
                                "history loaded"
                            );
                        }
                        if append {
                            self.rows.extend(rows);
                        } else {
                            self.rows = rows;
                            self.rows_version += 1;
                        }
                        if self.selected.is_none()
                            && let Some(first) = self.rows.first().map(|r| r.take)
                        {
                            self.select(first);
                        }
                    }
                    Err(e) => {
                        self.rows.clear();
                        self.rows_version += 1;
                        self.list_error = Some(e);
                    }
                }
            }
            Reply::Detail { take, detail } => {
                if self.selected != Some(take) {
                    return;
                }
                let mut wave_req = None;
                self.detail = match detail {
                    Ok(Some(d)) => {
                        tracing::info!(
                            %take,
                            versions = d.versions.len(),
                            words = d.latest().map_or(0, |v| v.final_text().split_whitespace().count()),
                            outcome = %crate::present::outcome_line(&d),
                            marks = crate::present::coverage_lines(&d.summary).len(),
                            "take detail loaded"
                        );
                        // screen review 2026-11-28 #8: clear the stale "re-run: the agent is
                        // transcribing…" notice once the new version lands.
                        if self
                            .pending_rerun
                            .is_some_and(|(t, prev)| t == take && d.versions.len() > prev)
                        {
                            self.pending_rerun = None;
                            if self
                                .notice
                                .as_deref()
                                .is_some_and(|n| n.starts_with("re-run"))
                            {
                                self.notice = Some("re-run complete · new version shown".into());
                            }
                        }
                        // screen review 2026-11-28 #15: fetch the waveform on select so the
                        // audio strip shows its shape before Play is pressed.
                        let has_audio = matches!(
                            &self.audio,
                            Audio::Ready { take: t, .. }
                                | Audio::WaveOnly { take: t, .. }
                                | Audio::Loading(t)
                                if *t == take
                        );
                        if !has_audio && d.audio.state == parliq_store::AudioRowState::Sealed {
                            wave_req = Some(d.audio);
                        }
                        Detail::Loaded(d)
                    }
                    Ok(None) => Detail::Failed("this take is gone".into()),
                    Err(e) => Detail::Failed(e),
                };
                if let Some(info) = wave_req {
                    self.backend.send(Request::Waveform { take, info });
                }
            }
            Reply::Waveform { take, wave } => {
                if self.selected == Some(take)
                    && matches!(self.audio, Audio::None)
                    && let Ok((wave, duration_ms)) = wave
                {
                    self.audio = Audio::WaveOnly {
                        take,
                        wave,
                        duration_ms,
                    };
                }
            }
            Reply::Audio { take, audio } => {
                if self.selected != Some(take) {
                    if !self.rows.iter().any(|r| r.take == take)
                        && let Ok(a) = audio
                        && let Some(p) = a.wav
                    {
                        let _ = std::fs::remove_file(p);
                    }
                    return;
                }
                self.audio = match audio {
                    Ok(a) => self.ready(take, a),
                    Err(e) => Audio::Failed(take, e),
                };
            }
        }
    }

    fn ready(&self, take: TakeId, a: ReadyAudio) -> Audio {
        let player = a.wav.map(|path| {
            let p = Player::audio(path.to_string_lossy().into_owned());
            if let Some(w) = &self.waker {
                p.set_waker(w.clone());
            }
            p.play();
            p
        });
        Audio::Ready {
            take,
            wave: a.wave,
            duration_ms: a.duration_ms,
            player,
        }
    }

    /// Before every frame: replies, the search box, and the playhead while audio plays.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = self.link_events();
        self.refresh();
        changed |= self.pump();
        changed |= crate::labs::poll(self);
        changed |= self.poll_vocab(tx);
        changed |= crate::settings::poll(self, tx);
        self.copy_pending(tx);
        if self.search.text != self.query {
            self.query = self.search.text.clone();
            self.selected = None;
            self.detail = Detail::None;
            self.stop_audio();
            self.reload();
            changed = true;
        }
        if let Audio::Ready {
            player: Some(p), ..
        } = &self.audio
            && matches!(p.state(), PlayerState::Playing)
        {
            tx.wake_after(Duration::from_millis(100));
            changed = true;
        }
        if let Some(p) = self.polly.as_mut() {
            let (redraw, playing) = p.tick(self.clock, tx);
            changed |= redraw || !playing;
            if !playing {
                self.polly = None;
            }
        }
        #[cfg(feature = "dev-harness")]
        if let Some(mut h) = self.harness.take() {
            h.tick(self, tx);
            self.harness = Some(h);
            changed = true;
        }
        changed
    }

    /// 13 §4.4 Studio keys. Keys reach here when the focused control didn't take them.
    pub fn on_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        // Any key dismisses the Polly egg (13 §7.1) and does nothing else.
        if self.polly.take().is_some() {
            return true;
        }
        if let Some(handled) = crate::vocab::on_key(self, e, tx) {
            return handled;
        }
        let in_search = tx.focused() == Some("search");
        if self.tab == Tab::Labs && crate::labs::on_key(self, e, tx) {
            return true;
        }
        if e.mods.cmd {
            match &e.key {
                Key::Command('1') => self.tab = Tab::History,
                Key::Command('2') => self.tab = Tab::Vocabulary,
                Key::Command('3') => self.tab = Tab::Labs,
                Key::Command('4') | Key::Command(',') => self.tab = Tab::Settings,
                Key::Command('f') => {
                    self.tab = Tab::History;
                    tx.focus("search", true);
                }
                Key::Command('c') if !in_search => self.copy_final(tx),
                Key::Command('b') => self.toggle_pin(),
                Key::Command('w') => tx.close_window(),
                _ => return false,
            }
            return true;
        }
        if self.tab != Tab::History {
            return false;
        }
        match &e.key {
            Key::Up => self.step(-1, tx),
            Key::Down => self.step(1, tx),
            Key::Escape if in_search => tx.blur(),
            Key::Enter if in_search => {
                self.submit_search();
                tx.blur();
            }
            _ if in_search => return false,
            Key::Text(t) if t == " " => self.toggle_play(tx),
            Key::Text(t) if t.eq_ignore_ascii_case("r") => self.rerun(),
            Key::Text(t) if t.eq_ignore_ascii_case("a") => self.apply_held(),
            Key::Backspace | Key::Delete => self.delete(),
            _ => return false,
        }
        true
    }
}

impl Studio {
    /// ⏎ in History search: `polly` starts the easter egg (13 §7.1) and clears the box, so
    /// History is as it was once the egg is dismissed.
    pub fn submit_search(&mut self) {
        if crate::polly::triggered(&self.search.text) {
            self.search = TextEdit::new("");
            self.polly = Some(crate::polly::Polly::start(self.clock));
        }
    }
}

pub fn row_key(take: TakeId) -> String {
    format!("row-{take}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_link::{AgentLink, AgentRequest, AgentStatus, LinkError, LinkEvent};
    use crate::backend::{Backend, Unavailable};
    use parliq_core::{AudioArtifactId, DumpId, Sha256};
    use parliq_ipc::{DeleteImpact, HistoryEntity};
    use parliq_store::{AudioInfo, AudioRowState, OutputRowState, TakeRowState, TakeSummary};

    #[derive(Clone, Default)]
    struct FakeLink {
        sent: std::sync::Arc<std::sync::Mutex<Vec<AgentRequest>>>,
        events: std::sync::Arc<std::sync::Mutex<Vec<LinkEvent>>>,
    }

    impl AgentLink for FakeLink {
        fn request(&mut self, req: AgentRequest) -> Result<(), LinkError> {
            self.sent.lock().unwrap().push(req);
            Ok(())
        }
        fn status(&self) -> Option<AgentStatus> {
            None
        }
        fn poll(&mut self) -> Vec<LinkEvent> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }
    }

    // review 2026-11-28 C1 & C6a: first delete press previews linked drafts/bench runs and
    // shows their impact in the confirmation; second press deletes with that previewed digest;
    // forgetting a take unlinks its cached playback WAV.
    #[test]
    fn delete_shows_impact_and_forget_unlinks_playback_wav() {
        let export = crate::audio::ExportDir::create().unwrap();
        let take = TakeId::new();
        let wav = crate::audio::export(export.path(), &take.to_string(), &[0i16; 32]).unwrap();
        assert!(wav.exists());

        let link = FakeLink::default();
        let mut studio = Studio::new(
            Tab::History,
            Backend::inline(Box::new(Unavailable("offline".into())), None),
            Box::new(link.clone()),
            Some(export),
        );
        studio.selected = Some(take);
        studio.detail = Detail::Loaded(Box::new(TakeDetail {
            summary: TakeSummary {
                take,
                dump: DumpId::new(),
                ordinal: 0,
                revision: 3,
                state: TakeRowState::Complete,
                output: OutputRowState::Inserted,
                audio: AudioRowState::Sealed,
                capture_start: None,
                coverage: None,
                start_uncovered_us: None,
                sample_ready_us: None,
                ready_cue_us: None,
                clip_suspected: None,
            },
            accepted_at_ms: 1_000,
            app_name: None,
            app_bundle_id: None,
            audio: AudioInfo {
                artifact: AudioArtifactId::new(),
                state: AudioRowState::Sealed,
                samples: Some(32),
                sha256: None,
            },
            key_up_sample: None,
            fence_sample: None,
            model: None,
            settings_revision: 1,
            rule_revision: 1,
            timing: serde_json::json!({}),
            pinned: false,
            text_purged: false,
            versions: vec![],
            attempts: vec![],
        }));

        // First press requests PreviewDelete.
        studio.delete();
        assert_eq!(studio.confirm_delete, Some(ConfirmDelete::Loading(take)));
        assert!(matches!(
            link.sent.lock().unwrap().as_slice(),
            [AgentRequest::PreviewDelete { take: t }] if *t == take
        ));
        assert_eq!(
            delete_confirm_message(1, 2),
            "press ⌫ again to delete this take, its audio, 1 linked draft, and 2 bench runs"
        );

        // Deliver DeletePreview event.
        let digest = Sha256([9; 32]);
        link.events.lock().unwrap().push(LinkEvent::DeletePreview {
            take,
            result: Ok(DeleteImpact {
                entity: HistoryEntity::Take(take),
                revision: 3,
                drafts: 1,
                takes: 1,
                benches: 2,
                digest,
            }),
        });
        studio.link_events();
        assert_eq!(
            studio.notice.as_deref(),
            Some("press ⌫ again to delete this take, its audio, 1 linked draft, and 2 bench runs")
        );

        // Second press sends Delete with the exact previewed digest.
        studio.delete();
        assert!(studio.confirm_delete.is_none());
        assert!(matches!(
            link.sent.lock().unwrap().as_slice(),
            [
                AgentRequest::PreviewDelete { take: t1 },
                AgentRequest::Delete { take: t2, expected: 3, impact }
            ] if *t1 == take && *t2 == take && *impact == digest
        ));

        // Forgetting the take removes the cached playback WAV immediately (C6a).
        studio.forget(take);
        assert!(!wav.exists(), "playback WAV must be removed on take delete");
    }

    // screen review 2026-11-28 #8: the "re-run: the agent is transcribing…" notice updates
    // to "re-run complete · new version shown" once the take reloads with a new version.
    #[test]
    fn rerun_notice_clears_when_new_version_arrives() {
        use parliq_core::{AudioArtifactId, DumpId, Sha256, TranscriptVersionId};
        use parliq_store::{
            AudioInfo, AudioRowState, OutputRowState, TakeRowState, TakeSummary, TranscriptPurpose,
            VersionDetail,
        };

        let take = TakeId::new();
        let make_ver = |ordinal, purpose| VersionDetail {
            id: TranscriptVersionId::new(),
            ordinal,
            purpose,
            parent: None,
            created_at_ms: 0,
            model_id: "nemotron-en".into(),
            model_sha256: Sha256([0; 32]),
            rule_revision: 1,
            raw_text: "hello".into(),
            clean_text: "Hello.".into(),
            kept_text: None,
            clean: CleanData::Absent,
            timing: serde_json::json!({}),
        };
        let make_detail = |versions| {
            Box::new(TakeDetail {
                summary: TakeSummary {
                    take,
                    dump: DumpId::new(),
                    ordinal: 0,
                    revision: 1,
                    state: TakeRowState::Complete,
                    output: OutputRowState::Inserted,
                    audio: AudioRowState::Gone,
                    capture_start: None,
                    coverage: None,
                    start_uncovered_us: None,
                    sample_ready_us: None,
                    ready_cue_us: None,
                    clip_suspected: None,
                },
                accepted_at_ms: 1_000,
                app_name: None,
                app_bundle_id: None,
                audio: AudioInfo {
                    artifact: AudioArtifactId::new(),
                    state: AudioRowState::Gone,
                    samples: None,
                    sha256: None,
                },
                key_up_sample: None,
                fence_sample: None,
                model: None,
                settings_revision: 1,
                rule_revision: 1,
                timing: serde_json::json!({}),
                pinned: false,
                text_purged: false,
                versions,
                attempts: vec![],
            })
        };

        let link = FakeLink::default();
        let mut studio = Studio::new(
            Tab::History,
            Backend::inline(Box::new(Unavailable("offline".into())), None),
            Box::new(link.clone()),
            None,
        );
        studio.selected = Some(take);
        studio.detail = Detail::Loaded(make_detail(vec![make_ver(1, TranscriptPurpose::Original)]));

        studio.rerun();
        link.events.lock().unwrap().push(LinkEvent::Done {
            req: AgentRequest::Rerun {
                take,
                expected: 1,
                model: None,
            },
            result: Ok(None),
        });
        studio.link_events();
        assert_eq!(
            studio.notice.as_deref(),
            Some("re-run: the agent is transcribing; the new version appears here")
        );

        studio.apply(Reply::Detail {
            take,
            detail: Ok(Some(make_detail(vec![
                make_ver(1, TranscriptPurpose::Original),
                make_ver(2, TranscriptPurpose::Rerun),
            ]))),
        });
        assert_eq!(
            studio.notice.as_deref(),
            Some("re-run complete · new version shown")
        );
    }
}
