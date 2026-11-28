//! Startup recovery of interrupted takes (03 · Spool step 4, 02b §Recovery rule 1, 06
//! §Verification and outcome). Portable: spool, store and engine through their crates.
//!
//! `Store::open` has already marked every unresolved accepted take `Unconfirmed` /
//! `CrashUncertain` with a `recovery` attempt. This job runs next, on its own thread, once
//! dictation is up, and never on the release path:
//!
//! 1. scan the spool and match each accepted take to its store row by `TakeId`;
//! 2. seal what was left open to its validated prefix (`seal_recovered`) and post
//!    `AudioClosed`; re-post `AudioClosed` for a sealed take whose notice was lost;
//! 3. an accepted spool take with no store row gets `TakeAccepted` + `TakeRecovered`;
//! 4. for every recovered take, run its sealed prefix through the engine with the
//!    manifest's zero lead-in (the engine thread adds it to every session, live or not),
//!    store the text as a `rerun` transcript version and save it as a new draft.
//!
//! Recovery never posts. The draft is offered (Paste Last, the menu-bar item); its take
//! stays `Unconfirmed`, so Paste Last flags it `may_duplicate` (ADR "recovered takes
//! become drafts, the take stays Unconfirmed"). The job yields the engine to live
//! dictation: it waits between chunks while a take is active.

use crate::coordinator::{Event, Mailbox};
use parliq_audio::capture::pcm16_to_f32;
use parliq_audio::spool::{self, Recovered, RecoveredState, ScanEntry, SealKind, SpoolReader};
use parliq_core::{DraftId, ReleaseFence, SampleIndex, TakeId, Transcript};
use parliq_engine::{BiasContext, EngineError, EngineHandle, InferencePriority};
use parliq_store::{
    AudioEnd, AudioRowState, ModelRef, NewDraftRevision, NewTake, NewTranscript, RecoveryReport,
    StoreCmd, StoreHandle, StoreReader, TargetApp, TranscriptPurpose,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Samples per engine push while replaying (1 s of 16 kHz canonical audio).
const CHUNK: u64 = 16_000;
/// The draft reason recorded for recovered text.
pub const DRAFT_REASON: &str = "recovered";

pub struct RecoveryJob {
    /// The spool's take directories when the job was built, before capture started: the
    /// only ones recovery may touch (review 2026-11-28 A1).
    pub dirs: Vec<PathBuf>,
    pub report: RecoveryReport,
    pub store: StoreHandle,
    pub reader: StoreReader,
    pub engine: EngineHandle,
    pub model: Option<ModelRef>,
    /// `engine.language` at startup: the hint for takes that recorded none of their own.
    pub language: Option<String>,
    /// Set while a live take is active or in flight.
    pub busy: Arc<AtomicBool>,
}

/// Runs the job on its own thread; the coordinator hears `Event::Recovered` at the end.
pub fn spawn(job: RecoveryJob, mailbox: Mailbox) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("parliq-recovery".into())
        .spawn(move || {
            let (takes, texts) = job.run().into_iter().unzip();
            mailbox.post(Event::Recovered { texts, takes });
        })
}

impl RecoveryJob {
    /// Returns every draft it saved: the take and its text.
    pub fn run(&self) -> Vec<(TakeId, String)> {
        let entries = match spool::scan_dirs(&self.dirs) {
            Ok(e) => e,
            Err(e) => {
                tracing::error!(error = %e, "recovery: spool scan failed");
                return Vec::new();
            }
        };
        let unresolved: HashSet<TakeId> = self.report.takes.iter().map(|t| t.take).collect();
        let mut seen = HashSet::new();
        let mut texts = Vec::new();
        for entry in entries {
            match entry {
                ScanEntry::Recovered(r) => {
                    seen.insert(r.take);
                    // 02b rule 1: a deleted take's spool waits for the retention job's
                    // queued unlink; it is never replayed or recreated.
                    if self.reader.tombstoned(r.take).unwrap_or(false) {
                        tracing::info!(take = %r.take, "recovery: deleted take; unlink queued");
                        continue;
                    }
                    match self.reconcile(&r, &unresolved) {
                        Ok(Some(text)) => texts.push((r.take, text)),
                        Ok(None) => {}
                        Err(e) => {
                            tracing::error!(take = %r.take, error = %e, "recovery: take failed");
                        }
                    }
                }
                ScanEntry::Unreadable { dir, error } => {
                    tracing::error!(dir = %dir.display(), %error, "recovery: unreadable take");
                }
                ScanEntry::RemovedProvisional { .. } => {}
            }
        }
        for t in &self.report.takes {
            if !seen.contains(&t.take) {
                tracing::warn!(take = %t.take, "recovery: no spooled audio; kept in History");
            }
        }
        tracing::info!(drafts = texts.len(), "recovery finished");
        texts
    }

    /// One accepted spool take. Returns the recovered draft text, if one was saved.
    fn reconcile(
        &self,
        r: &Recovered,
        unresolved: &HashSet<TakeId>,
    ) -> Result<Option<String>, String> {
        let row = self.reader.take(r.take).map_err(|e| e.to_string())?;
        let at_ms = parliq_store::now_ms();
        let recovered = match &row {
            Some(_) => unresolved.contains(&r.take),
            None => {
                // Its `TakeAccepted` never committed: create the row, then mark it. The row
                // keeps the take's own time (its ULID is minted at the press), so History
                // orders it where it happened, not at the recovery.
                self.post(StoreCmd::TakeAccepted(Box::new(NewTake {
                    take: r.take,
                    dump: r.meta.dump.unwrap_or_default(),
                    audio_artifact: parliq_core::AudioArtifactId::new(),
                    accepted_at_ms: r.take.0.timestamp_ms() as i64,
                    key_down_host_ns: r.meta.press_host_ns,
                    settings_revision: None,
                    rules_revision: None,
                    resolved_settings: r
                        .meta
                        .settings
                        .clone()
                        .unwrap_or_else(|| serde_json::json!({})),
                    model: self.model.clone(),
                    target: TargetApp::default(),
                })));
                self.post(StoreCmd::TakeRecovered {
                    take: r.take,
                    at_ms,
                });
                true
            }
        };
        let audio_open = row
            .as_ref()
            .is_none_or(|t| matches!(t.audio, AudioRowState::Open | AudioRowState::Partial));
        let sealed = match r.state {
            RecoveredState::Sealed { kind, audio } => {
                if audio_open {
                    self.post(StoreCmd::AudioClosed {
                        take: r.take,
                        audio: match kind {
                            SealKind::Complete => AudioEnd::Sealed {
                                samples: audio.through.0,
                                sha256: audio.digest,
                            },
                            SealKind::Partial | SealKind::Cancelled => AudioEnd::Partial {
                                samples: audio.through.0,
                            },
                        },
                        at_ms,
                    });
                }
                audio
            }
            RecoveredState::Unsealed | RecoveredState::SealInvalid => {
                let audio = spool::seal_recovered(r).map_err(|e| e.to_string())?;
                tracing::info!(take = %r.take, through = audio.through.0, "recovery: prefix sealed");
                self.post(StoreCmd::AudioClosed {
                    take: r.take,
                    audio: AudioEnd::Partial {
                        samples: audio.through.0,
                    },
                    at_ms,
                });
                audio
            }
        };
        if !recovered || sealed.through.0 == 0 {
            return Ok(None);
        }
        // The take's own frozen language (its row, else its sidecar), as it ran live.
        let resolved = match &row {
            Some(_) => self.reader.take_resolved_settings(r.take).ok().flatten(),
            None => r.meta.settings.clone(),
        };
        let language = crate::live_settings::take_language(
            &resolved.unwrap_or_default(),
            self.language.as_deref(),
        );
        let transcript = replay(
            &self.engine,
            r.take,
            &r.dir,
            sealed.through,
            language,
            Some(&self.busy),
        )
        .map_err(|e| e.to_string())?;
        let text = transcript.text.trim().to_owned();
        if let Some(model) = self.model.clone() {
            self.post(StoreCmd::TranscriptStored(Box::new(NewTranscript {
                id: parliq_core::TranscriptVersionId::new(),
                take: r.take,
                purpose: TranscriptPurpose::Rerun,
                parent: None,
                created_at_ms: parliq_store::now_ms(),
                model,
                transcript,
                clean: None,
                timing: serde_json::json!({ "source": "startup_recovery" }),
            })));
        }
        if text.is_empty() {
            return Ok(None);
        }
        self.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
            draft: DraftId::new(),
            at_ms: parliq_store::now_ms(),
            reason: DRAFT_REASON.into(),
            // The store files the draft under its source take's Dump.
            dump: None,
            target: TargetApp::default(),
            text: text.clone(),
            selection_utf16: None,
            sources: vec![r.take],
        })));
        tracing::info!(take = %r.take, chars = text.chars().count(), "recovery: draft saved");
        Ok(Some(text))
    }

    fn post(&self, cmd: StoreCmd) {
        if let Err(e) = self.store.try_post(cmd) {
            tracing::warn!(error = ?e, "recovery: history write dropped");
        }
    }
}

/// Replays a sealed take `[0, through)` through the engine exactly as live capture fed it:
/// the engine thread's `push_lead_in` (the manifest's `lead_in_ms` of zeros), then the
/// canonical PCM16 converted by [`pcm16_to_f32`], then `finalize` at `through`, with the
/// take's `language` as the hint its live take had ([`crate::live_settings::take_language`]).
/// With `busy`, waits between chunks while live dictation needs the engine.
pub fn replay(
    engine: &EngineHandle,
    take: TakeId,
    dir: &Path,
    through: SampleIndex,
    language: Option<String>,
    busy: Option<&AtomicBool>,
) -> Result<Transcript, EngineError> {
    let mut reader =
        SpoolReader::open(dir, None).map_err(|e| EngineError::Inference(e.to_string()))?;
    let end = through.0.min(reader.end().0);
    let yield_to_live = || {
        while busy.is_some_and(|b| b.load(Ordering::Acquire)) {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    yield_to_live();
    let bias = BiasContext {
        language,
        ..BiasContext::default()
    };
    engine.begin(take, bias, InferencePriority::BatchFile)?;
    let mut at = 0;
    while at < end {
        yield_to_live();
        let to = (at + CHUNK).min(end);
        let pcm = match reader.range(SampleIndex(at)..SampleIndex(to)) {
            Ok(p) => p,
            Err(e) => {
                let _ = engine.cancel(take);
                return Err(EngineError::Inference(e.to_string()));
            }
        };
        engine.push(
            take,
            SampleIndex(at),
            pcm.into_iter().map(pcm16_to_f32).collect(),
        )?;
        at = to;
    }
    let fence = ReleaseFence {
        key_up_sample: SampleIndex(end),
        fence_sample: SampleIndex(end),
        key_up_host_ns: 0,
        extended_for_speech: false,
    };
    engine.finalize(take, fence)?.wait()
}
