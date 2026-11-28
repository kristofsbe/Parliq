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
    Loading(TakeId),
    Ready {
        take: TakeId,
        wave: String,
        duration_ms: u64,
        player: Option<Player>,
    },
    Failed(TakeId, String),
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
    /// Confirm before ⌫ deletes (13 §3.3.2).
    pub confirm_delete: Option<TakeId>,
    pub export: Option<crate::audio::ExportDir>,
    waker: Option<rune::Waker>,
    /// The agent stored a held override: copy that version's text once its detail lands
    /// (13 §2.6 step 4: apply outside the editor copies; nothing is re-pasted).
    pending_copy: Option<TranscriptVersionId>,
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

    /// Drops a deleted take from the view, its audio included (02b rule 2).
    fn forget(&mut self, take: TakeId) {
        self.rows.retain(|r| r.take != take);
        self.rows_version += 1;
        if self.selected == Some(take) {
            self.stop_audio();
            self.selected = None;
            self.confirm_delete = None;
            self.detail = Detail::Failed("this take is gone".into());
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
            take: d.summary.take,
            expected: d.summary.revision,
            model,
        };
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

    /// `⌫`: asks once, deletes on the second press.
    pub fn delete(&mut self) {
        let Some((take, expected)) = self.detail().map(|d| (d.summary.take, d.summary.revision))
        else {
            return;
        };
        if self.confirm_delete != Some(take) {
            self.confirm_delete = Some(take);
            self.notice = Some("press ⌫ again to delete this take and its audio".into());
            return;
        }
        self.confirm_delete = None;
        let req = AgentRequest::Delete { take, expected };
        self.ask(req, "delete");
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
                        Detail::Loaded(d)
                    }
                    Ok(None) => Detail::Failed("this take is gone".into()),
                    Err(e) => Detail::Failed(e),
                };
            }
            Reply::Audio { take, audio } => {
                if self.selected != Some(take) {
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
