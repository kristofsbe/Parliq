//! History work Studio asks for over IPC that needs more than a store write (02b
//! `Rerun`, `ResolveHeld`): re-transcribing a take through the agent's engine thread and
//! re-rendering a held edit from its stored `CleanRecord`. Portable; runs on IPC threads
//! and one re-run thread, never on the coordinator or the release path.

use crate::cleanup::{self, TakeCleanup};
use parliq_clean::{CleanInput, Rules, Target};
use parliq_core::settings::SettingsV1;
use parliq_core::text::{CleanRecord, HeldBack};
use parliq_core::{PatchId, Transcript, TranscriptVersionId};
use parliq_engine::EngineHandle;
use parliq_ipc::{ErrorCode, RerunKind, RerunSpec, SettingsBasis};
use parliq_store::{
    AudioLease, AudioLeases, ModelRef, NewTranscript, TranscriptPurpose, VersionInputs,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A refused History operation: the 02b error code and a message for the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError(pub ErrorCode, pub String);

impl OpError {
    fn new(code: ErrorCode, m: impl Into<String>) -> Self {
        Self(code, m.into())
    }
}

/// What the agent lends History operations.
pub struct HistoryOps {
    /// The daily engine (`None` = re-runs of speech are refused with `ModelUnavailable`).
    pub engine: Option<EngineHandle>,
    /// The daily engine's registry model, stamped on re-run versions (follows `[use]`).
    pub model: crate::daily_engine::DailyCell,
    /// Re-runs with another installed model (13 §2.12 step 5): the registry it is in and
    /// the worker that runs it. `None` = only the daily model re-runs.
    pub others: Option<OtherModels>,
    /// Set while a live take is active or in flight: a re-run yields between chunks.
    pub busy: Arc<AtomicBool>,
    /// The current compiled vocabulary (stored terms and rules, plus the harness's
    /// `--user-rule`s); re-runs and held-edit actions clean with it.
    pub vocabulary: crate::vocabulary::VocabularyCell,
    pub spool_root: PathBuf,
    pub leases: AudioLeases,
}

/// Where re-runs with a chosen model come from: never the agent's engine (it holds only
/// the daily model), always a fresh `parliq-worker` at background QoS (04 §5.1).
pub struct OtherModels {
    pub registry: parliq_store::models::Registry,
    pub worker: PathBuf,
}

/// A re-run admitted by [`HistoryOps::admit_rerun`], run later by [`HistoryOps::run_rerun`].
pub struct RerunJob {
    pub inputs: VersionInputs,
    pub spec: RerunSpec,
    /// Holds the take's audio for a speech re-run (02b rule 3: expiry drains it first).
    pub lease: Option<AudioLease>,
    /// The cleanup inputs, resolved at admission from the chosen basis.
    pub cleanup: TakeCleanup,
    /// A chosen model other than the daily one, verified at admission, and its worker.
    pub other: Option<(parliq_store::models::InstalledModel, PathBuf)>,
    /// The language hint a speech re-run replays with: the take's own frozen one, else
    /// the current `engine.language` ([`crate::live_settings::take_language`]).
    pub language: Option<String>,
}

/// What a re-run produced: the version, the resolved settings it used, and the model to
/// register first when it isn't the daily one (History rows name registered models).
pub type RerunOutput = (
    NewTranscript,
    serde_json::Value,
    Option<(ModelRef, serde_json::Value)>,
);

impl HistoryOps {
    /// Validates a re-run against the stored take before any work starts: the version
    /// exists, `expected` is the take's revision, the model is the daily one, and a speech
    /// re-run gets a read lease on the audio.
    pub fn admit_rerun(
        &self,
        inputs: VersionInputs,
        expected: u64,
        spec: RerunSpec,
        settings: &SettingsV1,
        reader: &parliq_store::StoreReader,
    ) -> Result<RerunJob, OpError> {
        if inputs.take_revision != expected {
            return Err(OpError::new(
                ErrorCode::Conflict,
                format!("take revision {} is current", inputs.take_revision),
            ));
        }
        let other = match &spec.model {
            Some(m)
                if self
                    .model
                    .get()
                    .is_none_or(|d| d.id != m.id || d.sha256 != m.sha256) =>
            {
                if spec.kind != RerunKind::Speech {
                    return Err(OpError::new(
                        ErrorCode::InvalidArgument,
                        "a cleanup-only re-run keeps the take's transcript; choose speech",
                    ));
                }
                let Some(o) = &self.others else {
                    return Err(OpError::new(
                        ErrorCode::ModelUnavailable,
                        "re-runs with another model need the bench worker",
                    ));
                };
                if !o.worker.exists() {
                    return Err(OpError::new(
                        ErrorCode::ModelUnavailable,
                        format!("no bench worker at {}", o.worker.display()),
                    ));
                }
                let im = o.registry.open(&m.id).map_err(|e| {
                    OpError::new(ErrorCode::ModelUnavailable, format!("{}: {e}", m.id))
                })?;
                if im.manifest.root_sha256 != m.sha256 {
                    return Err(OpError::new(
                        ErrorCode::ModelUnavailable,
                        format!("{} changed since the list was read", m.id),
                    ));
                }
                Some((im, o.worker.clone()))
            }
            _ => None,
        };
        let mut cleanup = match spec.basis {
            SettingsBasis::Original => {
                TakeCleanup::from_resolved(&inputs.resolved).unwrap_or_else(|| {
                    cleanup::resolve(&settings.cleanup, inputs.target_bundle.as_deref())
                })
            }
            SettingsBasis::Current => {
                cleanup::resolve(&settings.cleanup, inputs.target_bundle.as_deref())
            }
        };
        if let Some(style) = spec.style {
            cleanup.lists = parliq_clean::Lists::default_for(style);
            cleanup.style = style;
        }
        let lease = match spec.kind {
            RerunKind::CleanupOnly => None,
            RerunKind::Speech => {
                if self.engine.is_none() && other.is_none() {
                    return Err(OpError::new(ErrorCode::ModelUnavailable, "no engine"));
                }
                let lease = self
                    .leases
                    .lease_audio(
                        reader,
                        inputs.take,
                        parliq_store::LeaseHolder::Rerun,
                        parliq_store::MAX_LEASE_TTL,
                    )
                    .map_err(store_error)?;
                if lease.end.0 == 0 {
                    self.leases.release(lease.id);
                    return Err(OpError::new(
                        ErrorCode::Precondition,
                        "the take has no audio",
                    ));
                }
                Some(lease)
            }
        };
        let language = crate::live_settings::take_language(
            &inputs.resolved,
            settings.engine.language.as_deref(),
        );
        Ok(RerunJob {
            inputs,
            spec,
            lease,
            cleanup,
            other,
            language,
        })
    }

    /// Re-transcribes (speech) or re-cleans (cleanup only) and returns the new version
    /// and the resolved settings it used. Speech replays the sealed audio exactly as
    /// recovery does: the engine thread's manifest lead-in, then the canonical PCM, then
    /// `finalize` at the audio's end, yielding to live dictation between chunks.
    pub fn run_rerun(&self, job: &RerunJob) -> Result<RerunOutput, OpError> {
        let mut register = None;
        let (transcript, purpose, model) = match (&job.lease, &self.engine, &job.other) {
            (Some(lease), _, Some((im, worker))) => {
                let dir = self.spool_root.join(job.inputs.take.to_string());
                let pcm = read_pcm(&dir, lease.end);
                self.leases.release(lease.id);
                let pcm = pcm.map_err(|e| OpError::new(ErrorCode::Io, e))?;
                let busy = self.busy.clone();
                // Dictation first: the worker waits between frames while a take is live.
                let mut wait = move || {
                    let mut waited = false;
                    while busy.load(std::sync::atomic::Ordering::Acquire) {
                        waited = true;
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    waited
                };
                let t = parliq_labs::bench::transcribe_take(
                    worker,
                    parliq_labs::run::candidate(im).model,
                    job.language.clone(),
                    &pcm,
                    &mut wait,
                    std::time::Duration::from_secs(600),
                )
                .map_err(|e| OpError::new(ErrorCode::ModelUnavailable, e.to_string()))?;
                tracing::info!(
                    take = %job.inputs.take,
                    model = %im.id,
                    language = %job.language.as_deref().unwrap_or("default"),
                    "history: re-run with a chosen model"
                );
                register = Some((im.model_ref(), im.manifest_json()));
                (t, TranscriptPurpose::Rerun, im.model_ref())
            }
            (Some(lease), Some(engine), None) => {
                let dir = self.spool_root.join(job.inputs.take.to_string());
                let replayed = crate::recovery::replay(
                    engine,
                    job.inputs.take,
                    &dir,
                    lease.end,
                    job.language.clone(),
                    Some(&self.busy),
                );
                tracing::info!(
                    take = %job.inputs.take,
                    language = %job.language.as_deref().unwrap_or("default"),
                    "history: re-run with the daily model"
                );
                self.leases.release(lease.id);
                let t = replayed.map_err(|e| OpError::new(ErrorCode::Io, e.to_string()))?;
                let model = self.model.get().unwrap_or_else(|| job.inputs.model.clone());
                (t, TranscriptPurpose::Rerun, model)
            }
            _ => (
                job.inputs.transcript.clone(),
                TranscriptPurpose::CleanupRerun,
                job.inputs.model.clone(),
            ),
        };
        let vocab = self.vocabulary.current();
        let rules = &vocab.compiled;
        let record = clean_record(rules, &transcript, &job.cleanup);
        let mut resolved = job.inputs.resolved.clone();
        if let (Some(obj), Some(c)) = (
            resolved.as_object_mut(),
            job.cleanup.to_json(Some(rules.revision())).get("cleanup"),
        ) {
            obj.insert("cleanup".into(), c.clone());
        }
        let version = NewTranscript {
            id: TranscriptVersionId::new(),
            take: job.inputs.take,
            purpose,
            parent: Some(job.inputs.version),
            created_at_ms: parliq_store::now_ms(),
            model,
            transcript,
            clean: Some(record),
            timing: serde_json::json!({
                "source": "rerun",
                "basis": job.spec.basis,
                "kind": job.spec.kind,
            }),
        };
        Ok((version, resolved, register))
    }
}

/// The take's canonical PCM `[0, end)` from its sealed spool.
fn read_pcm(dir: &std::path::Path, end: parliq_core::SampleIndex) -> Result<Vec<i16>, String> {
    let mut reader =
        parliq_audio::spool::SpoolReader::open(dir, None).map_err(|e| e.to_string())?;
    let end = end.0.min(reader.end().0);
    reader
        .range(parliq_core::SampleIndex(0)..parliq_core::SampleIndex(end))
        .map_err(|e| e.to_string())
}

/// Runs cleanup once, off the coordinator, with the take's frozen inputs. Standalone
/// target, as the live path uses until delivery reads the caret (07 §6.7).
pub fn clean_record(rules: &Rules, tr: &Transcript, take: &TakeCleanup) -> CleanRecord {
    let input = CleanInput {
        transcript: tr,
        style: take.style,
        target: Target::Standalone { single_line: false },
        screen_terms: &[],
        lists: Some(take.lists),
    };
    let mut scratch = parliq_clean::Scratch::new();
    parliq_clean::clean(&input, rules, &take.config(), &mut scratch).to_record(rules)
}

/// 02b `ResolveHeld` Copy/NewDraft (07 §6.6, 13 §2.6 step 4): renders the stored version
/// with held patch `patch` applied (G0 render integrity only, as every user override) and
/// returns the new `held_override` version and the held edit. The record's rules must be
/// the ones compiled now; otherwise the override would render other rules than were held.
pub fn held_override(
    inputs: &VersionInputs,
    patch: PatchId,
    rules: &Rules,
) -> Result<(NewTranscript, HeldBack), OpError> {
    let record = inputs
        .record
        .as_ref()
        .ok_or_else(|| OpError::new(ErrorCode::Precondition, "this version has no cleanup"))?;
    let held = record
        .held_back
        .iter()
        .find(|h| h.patch.id == patch)
        .cloned()
        .ok_or_else(|| OpError::new(ErrorCode::Missing, "that edit isn't held in this version"))?;
    if record.rules_revision != rules.revision() {
        return Err(OpError::new(
            ErrorCode::Precondition,
            "the rules changed since this take; re-run cleanup first",
        ));
    }
    let take = TakeCleanup::from_resolved(&inputs.resolved).ok_or_else(|| {
        OpError::new(
            ErrorCode::Precondition,
            "the take's cleanup settings weren't stored",
        )
    })?;
    let input = CleanInput {
        transcript: &inputs.transcript,
        style: take.style,
        target: Target::Standalone { single_line: false },
        screen_terms: &[],
        lists: Some(take.lists),
    };
    let text = parliq_clean::render_record_with(record, &input, rules, &take.config(), &[patch])
        .map_err(|e| OpError::new(ErrorCode::Precondition, e.to_string()))?;
    let mut next = record.clone();
    // The applied patch (a whole list, when it belongs to one) leaves held_back.
    let list = held.patch.list_index();
    let (moved, kept): (Vec<HeldBack>, Vec<HeldBack>) = next
        .held_back
        .into_iter()
        .partition(|h| h.patch.id == patch || (list.is_some() && h.patch.list_index() == list));
    next.held_back = kept;
    next.applied.extend(moved.into_iter().map(|h| h.patch));
    next.applied.sort_by_key(|p| (p.span.start, p.span.end));
    next.text = text;
    let version = NewTranscript {
        id: TranscriptVersionId::new(),
        take: inputs.take,
        purpose: TranscriptPurpose::HeldOverride,
        parent: Some(inputs.version),
        created_at_ms: parliq_store::now_ms(),
        model: inputs.model.clone(),
        transcript: inputs.transcript.clone(),
        clean: Some(next),
        timing: serde_json::json!({ "source": "held_override", "patch": patch.0 }),
    };
    Ok((version, held))
}

/// Store errors → 02b codes (§Recovery: `Conflict` names the current revision; delete or
/// expiry winning is `Gone` / `AudioExpired`).
pub fn store_error(e: parliq_store::StoreError) -> OpError {
    use parliq_store::StoreError as S;
    let code = match &e {
        S::Conflict { .. } => ErrorCode::Conflict,
        S::DuplicateId => ErrorCode::DuplicateId,
        S::Gone(_) => ErrorCode::Gone,
        S::NotFound(_) => ErrorCode::Missing,
        S::AudioExpired => ErrorCode::AudioExpired,
        S::LeaseRevoked => ErrorCode::LeaseRevoked,
        S::Stale(_) => ErrorCode::Precondition,
        S::Invalid(_) => ErrorCode::InvalidArgument,
        S::Closed => ErrorCode::Busy,
        _ => ErrorCode::Io,
    };
    OpError(code, e.to_string())
}
