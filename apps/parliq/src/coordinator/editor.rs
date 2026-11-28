//! The coordinator's side of the floating editor and realtime text (13 §2.5, §2.7–2.9;
//! 06 · Continue, revise and re-deliver). Portable: the editor is an `EditorSurface`.
//!
//! - Editor mode: a take's cleaned text goes to the editor's caret instead of the paste
//!   (cleaned against the editor's own text, S9); nothing is posted.
//! - A take whose delivery posted nothing (`Draft`, `Failed` with text) lands in the editor
//!   without focus; `Unconfirmed` never does (06). Without an editor it stays a History
//!   draft on ⌃⌥V, as in M1.
//! - Recovered takes (startup) and a cancelled take (⌃⌥Z within 60 s) are offered in the
//!   editor, never pasted.
//! - The editor's document is one draft (`reason = editor`) whose revisions autosave; Send
//!   activates its destination (the only activation Parliq performs) and delivers.
//! - Realtime: the engine's display-only previews go to the HUD and the editor while the
//!   toggle is on; decoding is the same either way.

use super::{Coordinator, Delivered, Event, Outcome, Take};
use crate::cleanup::TakeCleanup;
use crate::vocabulary::Vocabulary;
use parliq_core::settings::{Destination as OutputDestination, OutputSettings};
use parliq_core::{DraftId, GestureId, TakeId, Transcript};
use parliq_deliver::{TextRoute, after_delivery, before_delivery};
use parliq_engine::StreamUpdate;
use parliq_platform::{
    Destination, EditorAvailability, EditorEvent, EditorReason, EditorSurface, EditorTake, Preview,
};
use parliq_store::{DraftEnd, NewDraftRevision, StoreCmd, TargetApp};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// 13 §2.5: `⌃⌥Z` recovers a cancelled take for 60 s.
const RECOVER_WINDOW_NS: u64 = 60_000_000_000;
/// 06 Editor Send: at most 500 ms (initial) for verified foreground activation.
pub const SEND_ACTIVATION_WAIT: Duration = Duration::from_millis(500);
/// How long `⌃⌥Z` waits for a just-cancelled spool to finish sealing before giving up.
const SPOOL_SEAL_WAIT_POLLS: usize = 20;
const SPOOL_SEAL_WAIT_STEP: Duration = Duration::from_millis(100);

/// Frozen metadata of the last accepted take cancelled with Esc, for `⌃⌥Z` recovery
/// (review 2026-11-28 B11: keeps cleanup & vocabulary so recovered text is cleaned).
#[derive(Clone)]
pub(crate) struct CancelledTake {
    pub(crate) id: TakeId,
    pub(crate) at_ns: u64,
    pub(crate) cleanup: Option<TakeCleanup>,
    pub(crate) vocab: Arc<Vocabulary>,
}

/// Editor mode, realtime, the editor's draft and the recoverable cancel.
#[derive(Default)]
pub struct Flow {
    pub editor_mode: bool,
    pub realtime: bool,
    /// Cleanup style override picked in the editor footer (13 §3.2); applies to next editor take.
    pub editor_style: Option<parliq_core::settings::OutputStyle>,
    /// Editor mode's Send destination, frozen when it turned on (13 §2.8 step 1).
    destination: Option<Destination>,
    /// The editor document's draft row, once it autosaved.
    draft: Option<DraftId>,
    /// Newest saved revision of the current draft.
    saved_revision: u64,
    /// Revision currently being sent (`Some` while Send is in flight).
    pub(super) sending_revision: Option<u64>,
    /// `insert_take` calls sent to the async editor UI whose `EditorEvent::Saved` has not
    /// come back yet (review 2026-11-28 B10: Quit drain waits for these before closing).
    pub(super) pending_editor_saves: usize,
    /// Takes whose text is in the editor's document (02b `draft_sources`).
    sources: Vec<TakeId>,
    /// Takes that arrived while Send was in flight; promoted after Send settles.
    deferred_sources: Vec<TakeId>,
    /// The last accepted take cancelled with Esc, and its frozen cleanup/vocab.
    cancelled: Option<CancelledTake>,
    spool_root: Option<PathBuf>,
}

impl Flow {
    pub(crate) fn cancelled(
        &mut self,
        take: TakeId,
        at_ns: u64,
        cleanup: Option<TakeCleanup>,
        vocab: Arc<Vocabulary>,
    ) {
        self.cancelled = Some(CancelledTake {
            id: take,
            at_ns,
            cleanup,
            vocab,
        });
    }

    pub fn recoverable(&self, now_ns: u64) -> bool {
        self.spool_root.is_some()
            && self
                .cancelled
                .as_ref()
                .is_some_and(|c| now_ns < c.at_ns.saturating_add(RECOVER_WINDOW_NS))
    }

    /// When the ⌃⌥Z window closes (the tap stops consuming it then).
    pub fn recover_deadline(&self) -> Option<u64> {
        self.cancelled
            .as_ref()
            .map(|c| c.at_ns.saturating_add(RECOVER_WINDOW_NS))
    }

    /// Retires an expired ⌃⌥Z recovery window so `recover_deadline` stops firing.
    pub fn expire_cancelled(&mut self, now_ns: u64) -> bool {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|c| now_ns >= c.at_ns.saturating_add(RECOVER_WINDOW_NS))
        {
            self.cancelled = None;
            return true;
        }
        false
    }

    fn push_source(&mut self, id: TakeId) {
        if self.sending_revision.is_some() {
            self.deferred_sources.push(id);
        } else {
            self.sources.push(id);
        }
    }
}

impl Coordinator {
    /// Installs the floating editor; its answers come back as [`Event::Editor`].
    pub fn set_editor(&mut self, editor: Arc<dyn EditorSurface>) {
        let mailbox = self.mailbox.clone();
        editor.set_sink(Arc::new(move |e| {
            mailbox.post(Event::Editor(e));
        }));
        self.editor = Some(editor);
    }

    /// The take spool's root, so a cancelled take can be re-read for ⌃⌥Z.
    pub fn set_spool_root(&mut self, root: PathBuf) {
        self.flow.spool_root = Some(root);
    }

    /// The editor's draft saved before this launch, reopened (hidden) in the editor.
    pub fn restore_editor_draft(&mut self, draft: DraftId, text: String, revision: u64) {
        if let Some(e) = &self.editor {
            e.restore(text, revision);
            self.flow.draft = Some(draft);
        }
    }

    fn editor_usable(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|e| e.availability() != EditorAvailability::Unavailable)
    }

    /// Before delivery: editor mode sends the take to the editor (13 §2.8).
    pub(super) fn editor_route(&self) -> TextRoute {
        before_delivery(self.flow.editor_mode, self.editor_usable())
    }

    /// After delivery: unposted text goes to the editor (AC-7.1); `Unconfirmed` never.
    pub(super) fn route_after(&self, d: &Delivered, t: &Take) -> TextRoute {
        use parliq_core::DeliveryOutcome as O;
        let outcome = match (&d.receipt, &d.outcome) {
            (Some(r), _) => r.outcome,
            (None, Outcome::Inserted) => O::Inserted,
            (None, Outcome::Unconfirmed) => O::Unconfirmed,
            (None, Outcome::Draft) => O::Draft,
            (None, Outcome::Failed(_) | Outcome::Empty) => O::Failed,
        };
        let kept = d.receipt.as_ref().is_some_and(|r| r.draft);
        after_delivery(
            outcome,
            kept,
            !t.report.text.is_empty(),
            self.editor_usable(),
        )
    }

    /// Editor mode: the cleaned take goes to the editor's caret, one undo step; nothing is
    /// posted. `epoch`: the editor context cleanup joined against.
    pub(super) fn take_to_editor(&mut self, gesture: GestureId, mut t: Take, epoch: Option<u64>) {
        if let Some(e) = &self.editor {
            if self.flow.sending_revision.is_none() {
                self.flow.pending_editor_saves += 1;
            }
            e.insert_take(EditorTake {
                text: t.report.text.clone(),
                reason: EditorReason::EditorMode,
                destination: self.flow.destination.clone(),
                context_epoch: epoch,
            });
        }
        if t.stored {
            self.flow.push_source(t.id);
        }
        t.report.editor = Some("mode");
        self.complete(gesture, t, Outcome::Draft, None);
    }

    /// Text the delivery didn't post: appended to the editor's draft, shown without focus
    /// (13 §2.7 step 1), with the 06 reason.
    pub(super) fn draft_into_editor(
        &mut self,
        t: &mut Take,
        receipt: Option<&parliq_deliver::DeliveryReceipt>,
    ) {
        let reason = receipt
            .and_then(|r| r.reason)
            .and_then(|x| serde_json::to_value(x).ok())
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| {
                if t.draft_only {
                    "interrupted"
                } else {
                    "not_dispatched"
                }
                .into()
            });
        let destination = t
            .target_bundle
            .as_deref()
            .and_then(|b| self.sink.destination(b));
        if let Some(e) = &self.editor {
            if self.flow.sending_revision.is_none() {
                self.flow.pending_editor_saves += 1;
            }
            e.insert_take(EditorTake {
                text: t.report.text.clone(),
                reason: EditorReason::Draft(reason),
                destination,
                context_epoch: None,
            });
        }
        if t.stored {
            self.flow.push_source(t.id);
        }
        t.report.editor = Some("draft");
    }

    /// Startup recovery's drafts are offered in the editor (AC-21.2), never pasted. Their
    /// takes stay `Unconfirmed`, so the editor's draft keeps Paste Last's duplicate warning.
    pub(super) fn offer_recovered(&mut self, texts: &[String], takes: &[TakeId]) {
        let Some(e) = &self.editor else { return };
        for text in texts {
            if self.flow.sending_revision.is_none() {
                self.flow.pending_editor_saves += 1;
            }
            e.insert_take(EditorTake {
                text: text.clone(),
                reason: EditorReason::Recovered,
                destination: None,
                context_epoch: None,
            });
        }
        for &id in takes {
            self.flow.push_source(id);
        }
    }

    pub(super) fn editor_event(&mut self, e: EditorEvent) {
        if let Some(o) = self.observer.as_mut() {
            o.editor(&e);
        }
        match e {
            EditorEvent::Saved { text, revision } => {
                self.flow.pending_editor_saves = self.flow.pending_editor_saves.saturating_sub(1);
                self.flow.saved_revision = revision;
                if self.store.is_none() {
                    return;
                }
                let draft = *self.flow.draft.get_or_insert_with(DraftId::new);
                let target = self
                    .flow
                    .destination
                    .as_ref()
                    .map_or_else(TargetApp::default, |d| TargetApp {
                        bundle_id: Some(d.bundle_id.clone()),
                        display_name: Some(d.name.clone()),
                    });
                self.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
                    draft,
                    at_ms: parliq_store::now_ms(),
                    reason: EditorReason::EditorMode.draft_reason().into(),
                    dump: None,
                    target,
                    text,
                    selection_utf16: None,
                    sources: self.flow.sources.clone(),
                })));
                self.paste_last_eligible = true;
                self.publish_tap_flags();
            }
            EditorEvent::Discarded => {
                self.flow.pending_editor_saves = 0;
                self.close_draft(DraftEnd::Discarded);
            }
            EditorEvent::Send {
                text,
                destination,
                revision,
            } => {
                self.flow.sending_revision = Some(revision);
                let mailbox = self.mailbox.clone();
                let dest_for_deliver = destination.clone();
                let done: Box<dyn FnOnce(bool) + Send> = Box::new(move |ok| {
                    mailbox.post(Event::SendActivated {
                        ok,
                        text,
                        destination: dest_for_deliver,
                        revision,
                    });
                });
                match destination {
                    // 06: the one activation Parliq performs, on the user's explicit Send.
                    Some(d) => self.sink.activate(&d, done),
                    // No destination: the editor is a non-activating panel, so the app the
                    // user is in is still frontmost; deliver there.
                    None => done(true),
                }
            }
            // The picker's choice is the draft's target from now on (autosave, Send, takes).
            EditorEvent::Destination(d) => {
                tracing::info!(bundle = %d.bundle_id, "editor destination picked");
                self.flow.destination = Some(d);
            }
            EditorEvent::Style(style) => {
                tracing::info!(?style, "editor style picked");
                self.flow.editor_style = Some(style);
            }
            EditorEvent::Visible(_) | EditorEvent::Copied { .. } | EditorEvent::Snapshot { .. } => {
            }
        }
    }

    fn close_draft(&mut self, end: DraftEnd) {
        self.flow.sources.clear();
        self.flow.saved_revision = 0;
        if let Some(draft) = self.flow.draft.take()
            && self.store.is_some()
        {
            self.post(StoreCmd::DraftClosed {
                draft,
                end,
                at_ms: parliq_store::now_ms(),
            });
        }
    }

    pub(super) fn send_activated(
        &mut self,
        ok: bool,
        text: String,
        destination: Option<Destination>,
        revision: u64,
    ) {
        if !ok {
            tracing::info!("editor send: destination not frontmost; draft kept");
            self.flow.sending_revision = None;
            let deferred = std::mem::take(&mut self.flow.deferred_sources);
            self.flow.sources.extend(deferred);
            if let Some(e) = &self.editor {
                e.send_result(false);
            }
            if let Some(o) = self.observer.as_mut() {
                o.sent(&Outcome::Failed("activation".into()), text.chars().count());
            }
            return;
        }
        let mailbox = self.mailbox.clone();
        let payload = text.clone();
        // Review 2026-11-28 B1: require the frozen delivery target to match the activated
        // destination bundle so an app switch after activation never pastes into the wrong app.
        let expected_bundle = destination.map(|d| d.bundle_id);
        self.sink.deliver_with_notice(
            GestureId(0),
            text,
            false,
            expected_bundle,
            Box::new(|_, _| {}),
            Box::new(move |delivered| {
                mailbox.post(Event::SendDone {
                    delivered,
                    revision,
                    text: payload,
                });
            }),
        );
    }

    pub(super) fn send_done(&mut self, d: Delivered, revision: u64, text: String) {
        let chars = text.chars().count();
        let posted = matches!(d.outcome, Outcome::Inserted | Outcome::Unconfirmed);
        tracing::info!(outcome = ?d.outcome, revision, "editor send");
        self.flow.sending_revision = None;
        let deferred = std::mem::take(&mut self.flow.deferred_sources);
        if let (Some(r), Some(draft)) = (&d.receipt, self.flow.draft) {
            self.post(StoreCmd::DeliveryRecorded(Box::new(
                parliq_store::NewAttempt {
                    id: r.attempt,
                    source: parliq_store::AttemptSource::Send,
                    take: None,
                    transcript_version: None,
                    draft: Some((draft, revision)),
                    created_at_ms: parliq_store::now_ms(),
                    result: Some(parliq_store::AttemptResult {
                        outcome: r.outcome,
                        evidence: r.evidence,
                        clipboard: Some(r.clipboard),
                    }),
                    route: r.route,
                    target: TargetApp {
                        bundle_id: d.facts["target_bundle"].as_str().map(str::to_owned),
                        display_name: None,
                    },
                    input_source_id: d.facts["layout"].as_str().map(str::to_owned),
                    payload: text,
                    reason: r
                        .reason
                        .and_then(|x| serde_json::to_value(x).ok())
                        .and_then(|v| v.as_str().map(str::to_owned)),
                    trace: serde_json::json!({ "times": r.times, "facts": d.facts }),
                },
            )));
        }
        if posted && self.flow.saved_revision <= revision {
            self.close_draft(DraftEnd::Sent);
        }
        self.flow.sources.extend(deferred);
        if let Some(e) = &self.editor {
            e.send_result(posted);
        }
        if let Some(o) = self.observer.as_mut() {
            o.sent(&d.outcome, chars);
        }
    }

    /// ⌃⌥E / ⌃⌥R / the harness. Editor mode shows the editor without focus and freezes the
    /// frontmost app as its destination; realtime subscribes the engine's previews.
    pub(super) fn set_output(&mut self, editor_mode: Option<bool>, realtime: Option<bool>) {
        let mut changed = false;
        if let Some(on) = editor_mode
            && on != self.flow.editor_mode
            && (self.editor.is_some() || !on)
        {
            self.flow.editor_mode = on;
            if on {
                self.flow.destination = self.sink.frontmost();
            }
            if let Some(e) = &self.editor {
                e.set_visible(on, self.flow.destination.clone());
            }
            changed = true;
        }
        if let Some(on) = realtime
            && on != self.flow.realtime
        {
            self.flow.realtime = on;
            self.engine.set_preview(on);
            if !on {
                self.finish_beat();
                self.clear_preview();
            }
            changed = true;
        }
        if changed {
            tracing::info!(
                editor_mode = self.flow.editor_mode,
                realtime = self.flow.realtime,
                "output mode"
            );
            if let Some(o) = self.observer.as_mut() {
                o.output(self.flow.editor_mode, self.flow.realtime);
            }
        }
    }

    /// Settings › Output: the defaults a revision sets (02b `destination`,
    /// `realtime_visible`). The toggles change them for the session.
    pub(super) fn apply_output_settings(&mut self, o: &OutputSettings) {
        self.set_output(
            Some(o.destination == OutputDestination::Editor),
            Some(o.realtime_visible),
        );
    }

    /// A live take's preview, shown while realtime is on (13 §2.9). Display only.
    pub(super) fn preview(&mut self, take: TakeId, update: StreamUpdate) {
        if !self.flow.realtime {
            return;
        }
        let Some((gesture, t)) = self.takes.iter_mut().find(|(_, t)| t.id == take) else {
            return;
        };
        t.report.previews += 1;
        let p = Preview {
            generation: gesture.0,
            stable: update.stable_preview,
            tentative: update.tentative_preview,
        };
        t.shown_preview = Some(format!("{} {}", p.stable, p.tentative));
        self.hud.preview(Some(p.clone()));
        if self.flow.editor_mode
            && let Some(e) = &self.editor
        {
            e.preview(Some(p.clone()));
        }
        if let Some(o) = self.observer.as_mut() {
            o.preview(&p);
        }
    }

    pub(super) fn clear_preview(&self) {
        self.hud.preview(None);
        if let Some(e) = &self.editor {
            e.preview(None);
        }
    }

    /// ⌃⌥Z (13 §2.5): re-transcribes the cancelled take from its spool, off the
    /// coordinator, into the editor. Waits briefly only for the spool to finish sealing,
    /// then runs inference once (never retrying engine errors 20×) and runs cleanup on the
    /// recovered transcript (review 2026-11-28 B11).
    pub(super) fn recover_cancelled(&mut self) {
        let now = (self.clock)();
        if !self.flow.recoverable(now) || self.editor.is_none() {
            return;
        }
        let (Some(cancelled), Some(root)) =
            (self.flow.cancelled.take(), self.flow.spool_root.clone())
        else {
            return;
        };
        let take = cancelled.id;
        let cleanup = cancelled.cleanup;
        let vocab = cancelled.vocab;
        self.publish_tap_flags();
        let (engine, mailbox, busy) =
            (self.engine.clone(), self.mailbox.clone(), self.busy.clone());
        // Settings apply only between takes, so this is the language the take ran with.
        let language = self.language.clone();
        let spawned = std::thread::Builder::new()
            .name("parliq-recover-cancel".into())
            .spawn(move || {
                let dir = root.join(take.to_string());
                let result = replay_cancelled_once(
                    &dir,
                    SPOOL_SEAL_WAIT_POLLS,
                    SPOOL_SEAL_WAIT_STEP,
                    || {
                        crate::recovery::replay(
                            &engine,
                            take,
                            &dir,
                            parliq_core::SampleIndex(u64::MAX),
                            language.clone(),
                            Some(&busy),
                        )
                        .map_err(|e| e.to_string())
                    },
                );
                mailbox.post(Event::CancelRecovered {
                    take,
                    cleanup,
                    vocab,
                    result,
                });
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "recover cancelled: thread failed to start");
        }
    }

    pub(super) fn cancel_recovered(
        &mut self,
        take: TakeId,
        cleanup: Option<TakeCleanup>,
        vocab: Arc<Vocabulary>,
        result: Result<Transcript, String>,
    ) {
        match result {
            Ok(tr) => {
                // Review 2026-11-28 B11: run cleanup with the cancelled take's frozen style
                // and vocabulary before inserting into the editor (`RecoveredCancel` starts
                // a new paragraph, so `before` is `None` rather than mid-sentence text).
                let context = self.editor.as_ref().and_then(|e| e.context());
                let style = cleanup.or_else(|| self.cleaner.as_ref().map(|c| c.resolve(None)));
                let text = match (self.cleaner.as_mut(), style.as_ref()) {
                    (Some(c), Some(s)) => c.run(&tr, s, &vocab.compiled, 0, None).text,
                    _ => tr.text.trim().to_owned(),
                };
                if text.is_empty() {
                    tracing::info!(%take, "cancelled take recovered: heard nothing");
                    return;
                }
                tracing::info!(%take, chars = text.chars().count(), "cancelled take recovered");
                if let Some(e) = &self.editor {
                    if self.flow.sending_revision.is_none() {
                        self.flow.pending_editor_saves += 1;
                    }
                    e.insert_take(EditorTake {
                        text,
                        reason: EditorReason::RecoveredCancel,
                        destination: None,
                        context_epoch: context.map(|c| c.epoch),
                    });
                }
                self.flow.push_source(take);
            }
            Err(error) => tracing::warn!(%take, %error, "cancelled take not recovered"),
        }
    }

    /// 13 §2.9 step 4: when the delivered text differs from the live text the bubble last
    /// showed, the bubble shows the final text for [`FINAL_BEAT`] before the outcome line.
    /// Display only: the text was delivered before this runs, byte for byte the same with RT
    /// on or off. Returns false (show the outcome now) when there's nothing to beat.
    pub(super) fn begin_beat(
        &mut self,
        gesture: GestureId,
        t: &Take,
        outcome: super::OutcomeLine,
    ) -> bool {
        let Some(shown) = t.shown_preview.as_deref() else {
            return false;
        };
        let text = t.report.text.trim();
        if !self.flow.realtime
            || !self.hud.shows_preview()
            || text.is_empty()
            || text.split_whitespace().eq(shown.split_whitespace())
        {
            return false;
        }
        let p = Preview {
            generation: gesture.0,
            stable: text.to_owned(),
            tentative: String::new(),
        };
        self.hud.final_text(p);
        if let Some(o) = self.observer.as_mut() {
            o.final_beat(gesture, text);
        }
        let due = (self.clock)() + FINAL_BEAT.as_nanos() as u64;
        self.beat = Some((gesture, due, outcome));
        true
    }

    /// The beat is over (or cut short): the preview clears and the outcome line shows.
    pub(super) fn finish_beat(&mut self) {
        if let Some((gesture, _, o)) = self.beat.take() {
            self.clear_preview();
            self.show_outcome(gesture, o.kind, o.words, o.partial, o.onset, o.held);
        }
    }
}

/// Waits briefly for a cancelled take's spool to become readable (sealed), then runs
/// `run_replay` exactly once (review 2026-11-28 B11: never retries engine errors 20×).
fn replay_cancelled_once<T>(
    dir: &std::path::Path,
    max_polls: usize,
    step: Duration,
    mut run_replay: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let mut last_err = "cancelled take's audio is unreadable".to_owned();
    for i in 0..max_polls.max(1) {
        match parliq_audio::spool::SpoolReader::open(dir, None) {
            Ok(_) => return run_replay(),
            Err(e) => {
                last_err = e.to_string();
                if i + 1 < max_polls {
                    std::thread::sleep(step);
                }
            }
        }
    }
    Err(last_err)
}

/// 13 §2.9 step 4: how long the bubble shows the final text before the outcome line.
pub const FINAL_BEAT: Duration = Duration::from_millis(600);

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 #3: an Esc-cancel's 60 s recovery deadline must retire when
    // expired so `next_deadline()` returns None instead of spinning recv_timeout(0).
    #[test]
    fn recover_deadline_retires_after_window() {
        let mut f = Flow {
            spool_root: Some(PathBuf::from("/tmp")),
            ..Flow::default()
        };
        let t0 = 1_000_000_000u64;
        f.cancelled(TakeId::new(), t0, None, Arc::new(Vocabulary::empty()));
        assert!(f.recoverable(t0 + RECOVER_WINDOW_NS - 1));
        assert_eq!(f.recover_deadline(), Some(t0 + RECOVER_WINDOW_NS));
        assert!(!f.expire_cancelled(t0 + RECOVER_WINDOW_NS - 1));
        assert!(f.expire_cancelled(t0 + RECOVER_WINDOW_NS));
        assert!(!f.recoverable(t0 + RECOVER_WINDOW_NS));
        assert_eq!(f.recover_deadline(), None);
        assert!(!f.expire_cancelled(t0 + RECOVER_WINDOW_NS + 1));
    }

    // review 2026-11-28 B11: once the spool is open, replay runs at most once even if
    // inference fails (never retries engine errors 20×).
    #[test]
    fn cancel_recovery_does_not_retry_engine_errors() {
        use parliq_audio::spool::{SpoolConfig, SpoolNotice, SpoolOutput, SpoolWriter};
        use std::sync::mpsc;
        struct Sink(mpsc::Sender<SpoolNotice>);
        impl SpoolOutput for Sink {
            fn notice(&mut self, n: SpoolNotice) {
                let _ = self.0.send(n);
            }
        }
        let root = std::env::temp_dir().join(format!("parliq-b11-{}", TakeId::new()));
        let (tx, rx) = mpsc::channel();
        let (writer, _seal, mut feed) =
            SpoolWriter::spawn(SpoolConfig::new(&root), Box::new(Sink(tx))).unwrap();
        let take = TakeId::new();
        feed.open(take, GestureId(1), 1, "test");
        feed.pcm(take, 0, &[0i16; 1600]);
        feed.accept(take);
        feed.cancel(take);
        loop {
            if matches!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                SpoolNotice::Sealed { .. }
            ) {
                break;
            }
        }
        writer.shutdown();
        let dir = root.join(take.to_string());
        let mut calls = 0usize;
        let res: Result<(), String> =
            replay_cancelled_once(&dir, 20, Duration::from_millis(1), || {
                calls += 1;
                Err("engine inference error".into())
            });
        assert!(res.is_err());
        assert_eq!(calls, 1, "engine errors must not be retried 20x");
        let _ = std::fs::remove_dir_all(&root);
    }

    // review 2026-11-28 #10: takes arriving while Editor Send is in flight queue into
    // `deferred_sources` rather than mixing with the draft being closed as Sent.
    #[test]
    fn flow_defers_sources_while_send_in_flight() {
        let mut f = Flow::default();
        let t1 = TakeId::new();
        let t2 = TakeId::new();
        f.push_source(t1);
        f.sending_revision = Some(1);
        f.push_source(t2);
        assert_eq!(f.sources, vec![t1]);
        assert_eq!(f.deferred_sources, vec![t2]);
    }
}
