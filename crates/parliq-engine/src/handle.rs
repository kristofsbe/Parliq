//! The engine thread and its command handle (04 §2.2 engine-thread confinement).
//!
//! Native inference objects are created, used and dropped on one thread. Other threads post
//! owned commands over a bounded queue; takes are served in FIFO order.
//!
//! The thread also owns 05 §7's one fenced replay: it keeps each live take's audio as
//! canonical `i16` (2 bytes a sample, freed at `finalize`/`cancel`), and when a session's
//! result can't be trusted ([`EngineError::Replay`], or a backend error during the take) it
//! runs `transcribe_batch` once over exactly `[0, fence_sample)` and marks the transcript's
//! `fallback_reason`. No retry beyond that one attempt.

use crate::{BiasContext, CancelToken, EngineError, InferencePriority, SpeechEngine};
use parliq_core::{AudioFrame, FallbackReason, ReleaseFence, SampleIndex, TakeId, Transcript};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, SyncSender};

/// Commands queued for the engine thread. Audio crosses as owned buffers.
enum EngineCmd {
    Prewarm,
    Begin {
        take: TakeId,
        bias: BiasContext,
        priority: InferencePriority,
    },
    Push {
        take: TakeId,
        start: SampleIndex,
        samples: Vec<f32>,
    },
    Finalize {
        take: TakeId,
        fence: ReleaseFence,
        reply: SyncSender<Result<Transcript, EngineError>>,
    },
    Cancel {
        take: TakeId,
    },
}

/// Receives the final transcript of one take.
pub struct FinalizeReply(Receiver<Result<Transcript, EngineError>>);

impl FinalizeReply {
    /// Blocks the calling thread (never the release path's tap or HAL threads).
    pub fn wait(self) -> Result<Transcript, EngineError> {
        self.0.recv().map_err(|_| EngineError::Disconnected)?
    }
}

/// `Send + Clone` handle to the engine thread.
#[derive(Clone)]
pub struct EngineHandle {
    tx: SyncSender<EngineCmd>,
}

impl EngineHandle {
    /// Spawns the engine thread and builds the engine on it. Returns at once: commands
    /// queue while the model loads (a first press during start-up is transcribed when the
    /// load finishes), and a failed load answers every `finalize` with the load error.
    /// `queue` must hold the pushes of a take made during the load.
    pub fn spawn<F>(factory: F, queue: usize) -> Result<Self, EngineError>
    where
        F: FnOnce() -> Result<Rc<dyn SpeechEngine>, EngineError> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel::<EngineCmd>(queue);
        std::thread::Builder::new()
            .name("parliq-engine".into())
            .spawn(move || match factory() {
                Ok(engine) => serve(&engine, &rx),
                Err(e) => {
                    tracing::error!(error = %e, "engine failed to load");
                    let msg = e.to_string();
                    while let Ok(cmd) = rx.recv() {
                        if let EngineCmd::Finalize { reply, .. } = cmd {
                            let _ = reply.send(Err(EngineError::Load(msg.clone())));
                        }
                    }
                }
            })
            .map_err(|e| EngineError::Load(format!("engine thread: {e}")))?;
        Ok(Self { tx })
    }

    fn post(&self, cmd: EngineCmd) -> Result<(), EngineError> {
        self.tx.send(cmd).map_err(|_| EngineError::Disconnected)
    }

    pub fn prewarm(&self) -> Result<(), EngineError> {
        self.post(EngineCmd::Prewarm)
    }

    pub fn begin(
        &self,
        take: TakeId,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<(), EngineError> {
        self.post(EngineCmd::Begin {
            take,
            bias,
            priority,
        })
    }

    /// Queues take audio. Blocks only if the engine is a full queue behind.
    pub fn push(
        &self,
        take: TakeId,
        start: SampleIndex,
        samples: Vec<f32>,
    ) -> Result<(), EngineError> {
        self.post(EngineCmd::Push {
            take,
            start,
            samples,
        })
    }

    pub fn finalize(
        &self,
        take: TakeId,
        fence: ReleaseFence,
    ) -> Result<FinalizeReply, EngineError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.post(EngineCmd::Finalize { take, fence, reply })?;
        Ok(FinalizeReply(rx))
    }

    pub fn cancel(&self, take: TakeId) -> Result<(), EngineError> {
        self.post(EngineCmd::Cancel { take })
    }
}

struct Live {
    session: Box<dyn crate::EngineSession>,
    /// The first push error; reported by `finalize`.
    failed: Option<EngineError>,
    bias: BiasContext,
    priority: InferencePriority,
    /// The take's audio from `SampleIndex(0)`, for the one fenced replay; `None` once a push
    /// arrived out of order (the copy would not be the take).
    audio: Option<Vec<i16>>,
}

/// Canonical PCM is `i16 / 32768` (03), so this round trip is exact.
fn to_i16(s: f32) -> i16 {
    (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// Which failures the fenced replay may answer (05 §7 table).
fn replay_reason(e: &EngineError) -> Option<FallbackReason> {
    match e {
        EngineError::Replay(r) => Some(*r),
        EngineError::Inference(_) | EngineError::Decode(_) => Some(FallbackReason::BackendRecovery),
        _ => None,
    }
}

/// Finalizes a live take, replaying `[0, fence_sample)` once if the stream result is
/// rejected.
fn finish(
    engine: &Rc<dyn SpeechEngine>,
    l: Live,
    fence: ReleaseFence,
) -> Result<Transcript, EngineError> {
    let streamed = match l.failed {
        Some(e) => {
            l.session.cancel();
            Err(e)
        }
        None => l.session.finalize(fence),
    };
    let e = match streamed {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let Some(reason) = replay_reason(&e) else {
        return Err(e);
    };
    let end = fence.fence_sample.0 as usize;
    let Some(audio) = l.audio.filter(|a| a.len() >= end) else {
        tracing::warn!(error = %e, "no exact fenced audio for a replay");
        return Err(e);
    };
    tracing::warn!(error = %e, ?reason, samples = end, "replaying the fenced take once");
    let t0 = std::time::Instant::now();
    let samples: Vec<f32> = audio[..end]
        .iter()
        .map(|&s| f32::from(s) / 32_768.0)
        .collect();
    drop(audio);
    let mut t = engine.transcribe_batch(&samples, &l.bias, l.priority, &CancelToken::default())?;
    t.fallback_reason = Some(reason);
    t.stats.replay_us = Some(t0.elapsed().as_micros() as u64);
    Ok(t)
}

fn serve(engine: &Rc<dyn SpeechEngine>, rx: &Receiver<EngineCmd>) {
    let mut live: HashMap<TakeId, Live> = HashMap::new();
    let mut begin_errors: HashMap<TakeId, EngineError> = HashMap::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            EngineCmd::Prewarm => {
                if let Err(e) = engine.prewarm() {
                    tracing::warn!(error = %e, "engine prewarm failed");
                }
            }
            EngineCmd::Begin {
                take,
                bias,
                priority,
            } => {
                let started = engine
                    .clone()
                    .begin_session(bias.clone(), priority)
                    .and_then(|mut s| {
                        s.push_lead_in()?;
                        Ok(s)
                    });
                match started {
                    Ok(session) => {
                        live.insert(
                            take,
                            Live {
                                session,
                                failed: None,
                                bias,
                                priority,
                                audio: Some(Vec::new()),
                            },
                        );
                    }
                    Err(e) => {
                        begin_errors.insert(take, e);
                    }
                }
            }
            EngineCmd::Push {
                take,
                start,
                samples,
            } => {
                if let Some(l) = live.get_mut(&take) {
                    // Kept even after a session error: the replay needs the whole take.
                    match &mut l.audio {
                        Some(a) if a.len() as u64 == start.0 => {
                            a.extend(samples.iter().map(|&s| to_i16(s)));
                        }
                        _ => l.audio = None,
                    }
                    if l.failed.is_none()
                        && let Err(e) = l.session.push(AudioFrame {
                            start,
                            samples: &samples,
                        })
                    {
                        l.failed = Some(e);
                    }
                }
            }
            EngineCmd::Finalize { take, fence, reply } => {
                let result = match (live.remove(&take), begin_errors.remove(&take)) {
                    (Some(l), _) => finish(engine, l, fence),
                    (None, Some(e)) => Err(e),
                    (None, None) => Err(EngineError::NoSession),
                };
                let _ = reply.send(result);
            }
            EngineCmd::Cancel { take } => {
                if let Some(l) = live.remove(&take) {
                    l.session.cancel();
                }
                begin_errors.remove(&take);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{
        EngineCapabilities, EngineSession, PunctuationSupport, StreamCadence, StreamUpdate,
        StreamingMode, VocabularySupport,
    };
    use parliq_core::InferenceStats;
    use std::cell::RefCell;

    /// How the fake session ends a take.
    #[derive(Clone, Copy)]
    enum End {
        Ok,
        Finalize(fn() -> EngineError),
        Push(fn() -> EngineError),
    }

    /// A backend stand-in that records what `transcribe_batch` was given; the logic under
    /// test is the engine thread's replay policy, not the backend.
    struct Fake {
        end: End,
        batch_calls: Rc<RefCell<Vec<Vec<f32>>>>,
        caps: EngineCapabilities,
    }

    struct FakeSession {
        end: End,
        pushed: u64,
    }

    fn transcript(text: &str, end: u64) -> Transcript {
        Transcript {
            text: text.into(),
            words: Vec::new(),
            language: None,
            audio_end: SampleIndex(end),
            fallback_reason: None,
            stats: InferenceStats::default(),
        }
    }

    impl SpeechEngine for Fake {
        fn capabilities(&self) -> &EngineCapabilities {
            &self.caps
        }
        fn prewarm(&self) -> Result<(), EngineError> {
            Ok(())
        }
        fn transcribe_batch(
            &self,
            samples: &[f32],
            _: &BiasContext,
            _: InferencePriority,
            _: &CancelToken,
        ) -> Result<Transcript, EngineError> {
            self.batch_calls.borrow_mut().push(samples.to_vec());
            Ok(transcript("batch", samples.len() as u64))
        }
        fn begin_session(
            self: Rc<Self>,
            _: BiasContext,
            _: InferencePriority,
        ) -> Result<Box<dyn EngineSession>, EngineError> {
            Ok(Box::new(FakeSession {
                end: self.end,
                pushed: 0,
            }))
        }
    }

    impl EngineSession for FakeSession {
        fn push_lead_in(&mut self) -> Result<(), EngineError> {
            Ok(())
        }
        fn push(&mut self, f: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
            self.pushed += f.samples.len() as u64;
            match self.end {
                End::Push(e) if self.pushed > 320 => Err(e()),
                _ => Ok(None),
            }
        }
        fn first_word_start(&self) -> Option<SampleIndex> {
            None
        }
        fn set_cadence(&mut self, _: StreamCadence) {}
        fn finalize(self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
            match self.end {
                End::Finalize(e) => Err(e()),
                _ => Ok(transcript("stream", fence.fence_sample.0)),
            }
        }
        fn cancel(self: Box<Self>) {}
    }

    fn caps() -> EngineCapabilities {
        EngineCapabilities {
            model_id: "fake".into(),
            model_sha256: String::new(),
            adapter_id: "fake",
            backend: "fake",
            streaming: StreamingMode::CacheAware,
            languages: vec!["en".into()],
            auto_language_detect: false,
            vocabulary: VocabularySupport::None,
            emits_token_confidence: false,
            emits_alternates: false,
            emits_word_timestamps: false,
            supports_cadence_switch: false,
            concurrent_sessions: 1,
            punctuation: PunctuationSupport::Full,
            lead_in_ms: 160,
        }
    }

    /// Runs one take of 1,000 samples in 160-sample pushes (one out of order when asked)
    /// with the fence at 900, and returns the result and every batch call's input.
    fn run(end: End, out_of_order: bool) -> (Result<Transcript, EngineError>, Vec<Vec<f32>>) {
        let calls: Rc<RefCell<Vec<Vec<f32>>>> = Rc::default();
        let audio: Vec<f32> = (0..1_000).map(|i| (i as f32 - 500.0) / 32_768.0).collect();
        let engine: Rc<dyn SpeechEngine> = Rc::new(Fake {
            end,
            batch_calls: calls.clone(),
            caps: caps(),
        });
        let (tx, rx) = mpsc::sync_channel(64);
        let take = TakeId::new();
        tx.send(EngineCmd::Begin {
            take,
            bias: BiasContext::default(),
            priority: InferencePriority::Dictation,
        })
        .unwrap();
        for (i, b) in audio.chunks(160).enumerate() {
            let start = if out_of_order && i == 2 { 999 } else { i * 160 };
            tx.send(EngineCmd::Push {
                take,
                start: SampleIndex(start as u64),
                samples: b.to_vec(),
            })
            .unwrap();
        }
        let (reply, result) = mpsc::sync_channel(1);
        let fence = ReleaseFence {
            key_up_sample: SampleIndex(900),
            fence_sample: SampleIndex(900),
            key_up_host_ns: 0,
            extended_for_speech: false,
        };
        tx.send(EngineCmd::Finalize { take, fence, reply }).unwrap();
        drop(tx);
        serve(&engine, &rx);
        let r = result.recv().unwrap();
        let c = calls.borrow().clone();
        (r, c)
    }

    // Protects 05 §7's scheduler invariants: at most one replay per take, over exactly
    // [0, fence_sample) of the take's own samples, with the reason recorded; failures the
    // table doesn't cover, or a take whose copy isn't contiguous, are never replayed.
    #[test]
    fn fenced_replay_policy() {
        let expect: Vec<f32> = (0..900).map(|i| (i as f32 - 500.0) / 32_768.0).collect();
        let cases: [(&str, End, bool, Option<FallbackReason>, usize); 6] = [
            ("trusted stream", End::Ok, false, None, 0),
            (
                "fence overshoot",
                End::Finalize(|| EngineError::Replay(FallbackReason::FenceOvershoot)),
                false,
                Some(FallbackReason::FenceOvershoot),
                1,
            ),
            (
                "backend error mid-take",
                End::Push(|| EngineError::Inference("ANE went away".into())),
                false,
                Some(FallbackReason::BackendRecovery),
                1,
            ),
            (
                "backend error at finalize",
                End::Finalize(|| EngineError::Inference("timeout".into())),
                false,
                Some(FallbackReason::BackendRecovery),
                1,
            ),
            (
                "cancelled is not replayed",
                End::Finalize(|| EngineError::Cancelled),
                false,
                None,
                0,
            ),
            (
                "no contiguous copy, no replay",
                End::Finalize(|| EngineError::Replay(FallbackReason::FenceOvershoot)),
                true,
                None,
                0,
            ),
        ];
        for (name, end, ooo, reason, replays) in cases {
            let (r, calls) = run(end, ooo);
            assert_eq!(calls.len(), replays, "{name}");
            match (reason, replays) {
                (Some(want), 1) => {
                    let t = r.expect(name);
                    assert_eq!(t.text, "batch", "{name}");
                    assert_eq!(t.fallback_reason, Some(want), "{name}");
                    assert_eq!(calls[0], expect, "{name}: replay input");
                }
                (None, 0) if name == "trusted stream" => {
                    let t = r.expect(name);
                    assert_eq!((t.text.as_str(), t.fallback_reason), ("stream", None));
                }
                _ => assert!(r.is_err(), "{name}"),
            }
        }
    }
}
