//! Pause-segmented decoding for batch-only models (ADR-109).
//!
//! [`SegmentedEngine`] turns a [`SegmentDecoder`] (one whole-buffer decode per call) into a
//! [`SpeechEngine`] whose live session decodes finished segments while the key is held and
//! only the tail at `finalize`. Segments come from
//! [`parliq_audio::segment::PauseSegmenter`], a pure function of the take's samples, and
//! `transcribe_batch` runs the very same session over `[0, len)`. So live, History re-run,
//! crash recovery, the worker and Labs decode identical segments with identical inputs, and
//! join them by the same rule: the delivered text is what a re-run of the take returns.
//!
//! **Per segment** `[s, e)`: the decoder gets `lead_in_ms` of digital zeros followed by the
//! take's samples `[s, e)` (04 §2.2: the lead-in is generated, never real audio, and the
//! same on every path). Word sample ranges come back on that buffer's timeline and are moved
//! to the take's: minus the lead-in, plus `s`. A word that ends inside the lead-in is
//! dropped (it saw only zeros); one that straddles it is kept with its start clamped to `s`.
//! A segment is decoded when it is the take's only segment or holds at least one speech
//! frame (a silent tail after a pause would make Whisper or Cohere invent text).
//!
//! **Join**: the trimmed, non-empty segment texts in order, separated by one space; word
//! byte ranges are moved with their text. Nothing is re-cased or re-punctuated: cleanup
//! (07) sees the model's own segment text.

use crate::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, EngineSession, InferencePriority,
    SpeechEngine, StreamCadence, StreamUpdate,
};
use parliq_audio::segment::{PauseSegmenter, segments};
use parliq_core::{AudioFrame, InferenceStats, ReleaseFence, SampleIndex, Transcript, WordToken};
use std::ops::Range;
use std::rc::Rc;

/// A whole-buffer batch decoder (one call per segment). Lives on the engine thread.
pub trait SegmentDecoder {
    fn capabilities(&self) -> &EngineCapabilities;

    fn prewarm(&self) -> Result<(), EngineError>;

    /// Decodes `samples` (16 kHz, the lead-in already at its front). Word `samples` ranges
    /// are on `samples`' own timeline; text is free of backend special tokens (04 §2.1).
    fn decode(
        &self,
        samples: &[f32],
        bias: &BiasContext,
        priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError>;
}

/// A batch decoder run segment by segment.
pub struct SegmentedEngine<D> {
    decoder: D,
    /// False: one segment per take, decoded at `finalize` (the A/B baseline).
    segment: bool,
}

impl<D: SegmentDecoder> SegmentedEngine<D> {
    pub fn new(decoder: D) -> Self {
        Self {
            decoder,
            segment: true,
        }
    }

    /// The same engine without pause cuts: the whole take decodes at `finalize` (dev A/B).
    pub fn whole_take(decoder: D) -> Self {
        Self {
            decoder,
            segment: false,
        }
    }

    pub fn decoder(&self) -> &D {
        &self.decoder
    }
}

/// One decoded segment on the take's timeline.
#[derive(Clone, Debug)]
struct Piece {
    range: Range<u64>,
    text: String,
    words: Vec<WordToken>,
    language: Option<String>,
    stats: InferenceStats,
}

fn decode_piece<D: SegmentDecoder>(
    d: &D,
    audio: &[f32],
    range: Range<u64>,
    bias: &BiasContext,
    priority: InferencePriority,
) -> Result<Piece, EngineError> {
    let lead = d.capabilities().lead_in_samples();
    let mut buf = vec![0.0f32; lead];
    buf.extend_from_slice(&audio[range.start as usize..range.end as usize]);
    let t = d.decode(&buf, bias, priority, &CancelToken::default())?;
    Ok(place(t, lead as u64, range))
}

/// Moves a buffer-timeline transcript onto the take: trims the text and shifts every word.
fn place(t: Transcript, lead: u64, range: Range<u64>) -> Piece {
    let lead_trim = (t.text.len() - t.text.trim_start().len()) as u32;
    let text = t.text.trim().to_owned();
    let words = t
        .words
        .into_iter()
        .filter_map(|mut w| {
            if let Some(r) = &w.samples {
                if r.end.0 <= lead {
                    return None; // it saw only lead-in zeros
                }
                let s = r.start.0.saturating_sub(lead) + range.start;
                let e = (r.end.0 - lead + range.start).min(range.end);
                w.samples = Some(SampleIndex(s.min(e))..SampleIndex(e));
            }
            w.byte_range = w.byte_range.and_then(|b| {
                let (s, e) = (
                    b.start.checked_sub(lead_trim)?,
                    b.end.checked_sub(lead_trim)?,
                );
                (e as usize <= text.len()).then_some(s..e)
            });
            Some(w)
        })
        .collect();
    Piece {
        range,
        text,
        words,
        language: t.language,
        stats: t.stats,
    }
}

fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        _ => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    }
}

/// The join rule (module docs).
fn join(pieces: &[Piece], audio_end: u64) -> Transcript {
    let mut text = String::new();
    let mut words = Vec::new();
    let mut stats = InferenceStats::default();
    let mut language = None;
    for p in pieces {
        stats.frontend_us = add(stats.frontend_us, p.stats.frontend_us);
        stats.encode_us = add(stats.encode_us, p.stats.encode_us);
        stats.decode_us = add(stats.decode_us, p.stats.decode_us);
        if language.is_none() {
            language.clone_from(&p.language);
        }
        if p.text.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        let at = text.len() as u32;
        text.push_str(&p.text);
        words.extend(p.words.iter().cloned().map(|mut w| {
            w.byte_range = w.byte_range.map(|b| b.start + at..b.end + at);
            w
        }));
    }
    Transcript {
        text,
        words,
        language,
        audio_end: SampleIndex(audio_end),
        fallback_reason: None,
        stats,
    }
}

impl<D: SegmentDecoder + 'static> SpeechEngine for SegmentedEngine<D> {
    fn capabilities(&self) -> &EngineCapabilities {
        self.decoder.capabilities()
    }

    fn prewarm(&self) -> Result<(), EngineError> {
        self.decoder.prewarm()
    }

    fn transcribe_batch(
        &self,
        samples_16k: &[f32],
        bias: &BiasContext,
        priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        // The live session's own code over [0, len): same cuts, same pieces, same join.
        let mut s = Segmented::new(bias.clone(), priority, self.segment);
        s.push(&self.decoder, samples_16k, cancel)?;
        let end = samples_16k.len() as u64;
        s.finish(&self.decoder, end)
    }

    fn begin_session(
        self: Rc<Self>,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError> {
        let state = Segmented::new(bias, priority, self.segment);
        Ok(Box::new(SegmentedSession {
            engine: self,
            state,
        }))
    }
}

/// The per-take state shared by the live session and the batch path.
struct Segmented {
    bias: BiasContext,
    priority: InferencePriority,
    segmenter: PauseSegmenter,
    /// The take's samples from `SampleIndex(0)`: a fence may drop a cut decided after it,
    /// and the tail is then re-decoded from an earlier cut.
    audio: Vec<f32>,
    /// Segments decoded during the hold, in order.
    done: Vec<Piece>,
    /// False: no cuts (one segment per take).
    segment: bool,
}

impl Segmented {
    fn new(bias: BiasContext, priority: InferencePriority, segment: bool) -> Self {
        Self {
            bias,
            priority,
            segmenter: PauseSegmenter::new(),
            audio: Vec::new(),
            done: Vec::new(),
            segment,
        }
    }

    fn push<D: SegmentDecoder>(
        &mut self,
        d: &D,
        samples: &[f32],
        cancel: &CancelToken,
    ) -> Result<(), EngineError> {
        self.audio.extend_from_slice(samples);
        if !self.segment {
            return Ok(());
        }
        let new: Vec<u64> = self.segmenter.push(samples).iter().map(|c| c.at).collect();
        for at in new {
            if cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let start = self.done.last().map_or(0, |p| p.range.end);
            let piece = decode_piece(d, &self.audio, start..at, &self.bias, self.priority)?;
            self.done.push(piece);
        }
        Ok(())
    }

    fn finish<D: SegmentDecoder>(mut self, d: &D, fence: u64) -> Result<Transcript, EngineError> {
        if fence > self.audio.len() as u64 {
            return Err(EngineError::Replay(
                parliq_core::FallbackReason::FenceOvershoot,
            ));
        }
        let ranges = segments(self.segmenter.cuts(), fence);
        let only = ranges.len() == 1;
        let mut done = std::mem::take(&mut self.done).into_iter().peekable();
        let mut pieces = Vec::with_capacity(ranges.len());
        for r in ranges {
            // Reuse what the hold decoded for exactly this range; anything else is decoded now.
            while done.peek().is_some_and(|p| p.range.start < r.start) {
                done.next();
            }
            if let Some(p) = done.next_if(|p| p.range == r) {
                pieces.push(p);
                continue;
            }
            if r.is_empty() || !(only || self.segmenter.speech_in(r.start, r.end)) {
                continue;
            }
            pieces.push(decode_piece(d, &self.audio, r, &self.bias, self.priority)?);
        }
        Ok(join(&pieces, fence))
    }

    fn preview(&self) -> Option<StreamUpdate> {
        let last = self.done.last()?;
        let t = join(&self.done, last.range.end);
        Some(StreamUpdate {
            stable_preview: t.text,
            tentative_preview: String::new(),
            stable_through: SampleIndex(last.range.end),
        })
    }
}

struct SegmentedSession<D> {
    engine: Rc<SegmentedEngine<D>>,
    state: Segmented,
}

impl<D: SegmentDecoder + 'static> EngineSession for SegmentedSession<D> {
    /// Every segment's decode starts with the lead-in (module docs); nothing to do here.
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        Ok(())
    }

    fn push(&mut self, frames: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
        let expected = self.state.audio.len() as u64;
        if frames.start.0 != expected {
            return Err(EngineError::OutOfOrder {
                expected,
                got: frames.start.0,
            });
        }
        let before = self.state.done.len();
        self.state.push(
            &self.engine.decoder,
            frames.samples,
            &CancelToken::default(),
        )?;
        Ok(if self.state.done.len() > before {
            self.state.preview()
        } else {
            None
        })
    }

    fn first_word_start(&self) -> Option<SampleIndex> {
        None
    }

    fn preview(&self) -> Option<StreamUpdate> {
        self.state.preview()
    }

    fn set_cadence(&mut self, _cadence: StreamCadence) {}

    fn finalize(self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
        let Self { engine, state } = *self;
        state.finish(&engine.decoder, fence.fence_sample.0)
    }

    fn cancel(self: Box<Self>) {}
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{PunctuationSupport, StreamingMode, VocabularySupport};
    use std::cell::RefCell;

    /// Records every buffer it is given and returns one word per call, spanning the
    /// buffer's last 1,000 samples, named by the call's length.
    struct Recorder {
        caps: EngineCapabilities,
        calls: RefCell<Vec<Vec<f32>>>,
    }

    impl SegmentDecoder for Recorder {
        fn capabilities(&self) -> &EngineCapabilities {
            &self.caps
        }
        fn prewarm(&self) -> Result<(), EngineError> {
            Ok(())
        }
        fn decode(
            &self,
            s: &[f32],
            _: &BiasContext,
            _: InferencePriority,
            _: &CancelToken,
        ) -> Result<Transcript, EngineError> {
            self.calls.borrow_mut().push(s.to_vec());
            let text = format!(" w{} ", s.len());
            let n = s.len() as u64;
            Ok(Transcript {
                words: vec![WordToken {
                    text: text.trim().into(),
                    byte_range: Some(1..text.len() as u32 - 1),
                    samples: Some(SampleIndex(n.saturating_sub(1_000))..SampleIndex(n)),
                    confidence: None,
                    alternates: Default::default(),
                    flags: Default::default(),
                    speaker: None,
                }],
                text,
                language: Some("en".into()),
                audio_end: SampleIndex(n),
                fallback_reason: None,
                stats: InferenceStats::default(),
            })
        }
    }

    fn engine(lead_in_ms: u32) -> Rc<SegmentedEngine<Recorder>> {
        Rc::new(SegmentedEngine::new(Recorder {
            caps: EngineCapabilities {
                model_id: "rec".into(),
                model_sha256: String::new(),
                adapter_id: "rec",
                backend: "rec",
                streaming: StreamingMode::None,
                languages: vec!["en".into()],
                auto_language_detect: false,
                vocabulary: VocabularySupport::None,
                emits_token_confidence: false,
                emits_alternates: false,
                emits_word_timestamps: true,
                supports_cadence_switch: false,
                concurrent_sessions: 1,
                punctuation: PunctuationSupport::Full,
                lead_in_ms,
            },
            calls: RefCell::default(),
        }))
    }

    /// Bursts of noise and pauses (`(speech_ms, pause_ms)`), deterministic.
    fn take(parts: &[(usize, usize)]) -> Vec<f32> {
        let mut seed = 11u32;
        let mut a = Vec::new();
        for &(speech, pause) in parts {
            for i in 0..speech * 16 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                // 60 ms dips every 300 ms, like syllables.
                let amp = if (i / 16) % 300 < 240 { 0.17 } else { 0.0005 };
                a.push(amp * ((seed as f32 / u32::MAX as f32) * 2.0 - 1.0));
            }
            a.extend((0..pause * 16).map(|i| 0.0005 * ((i % 7) as f32 / 7.0 - 0.5)));
        }
        a
    }

    fn fence(at: usize) -> ReleaseFence {
        ReleaseFence {
            key_up_sample: SampleIndex(at as u64),
            fence_sample: SampleIndex(at as u64),
            key_up_host_ns: 0,
            extended_for_speech: false,
        }
    }

    fn live(
        e: &Rc<SegmentedEngine<Recorder>>,
        audio: &[f32],
        block: usize,
        f: usize,
    ) -> Transcript {
        let mut s = e
            .clone()
            .begin_session(BiasContext::default(), InferencePriority::Dictation)
            .unwrap();
        s.push_lead_in().unwrap();
        let mut at = 0;
        for b in audio.chunks(block) {
            s.push(AudioFrame {
                start: SampleIndex(at as u64),
                samples: b,
            })
            .unwrap();
            at += b.len();
        }
        s.finalize(fence(f)).unwrap()
    }

    // Protects AGENTS.md "deterministic zero lead-in on every path" and ADR-109's re-run
    // rule: a live take (any push size, audio pushed past the fence) and transcribe_batch over
    // [0, fence) give the decoder byte-identical buffers, each the manifest's lead-in of zeros
    // followed by exactly one segment, and return the same transcript.
    #[test]
    fn live_and_batch_decode_identical_segments() {
        let audio = take(&[(4_000, 900), (5_000, 900), (2_500, 700)]);
        let lead = 160 * 16;
        for (f, block) in [
            (audio.len(), 160),
            (audio.len() - 3_000, 1_024),
            (9_000 * 16, 4_096),
        ] {
            let e = engine(160);
            let l = live(&e, &audio, block, f);
            let live_calls = e.decoder.calls.take();
            let b = e
                .transcribe_batch(
                    &audio[..f],
                    &BiasContext::default(),
                    InferencePriority::BatchFile,
                    &CancelToken::default(),
                )
                .unwrap();
            let batch_calls = e.decoder.calls.take();
            assert_eq!(l, b, "fence {f}");
            // Live may also have decoded a segment the fence later dropped; every piece the
            // join used was decoded from the same buffer as the batch's.
            for c in &batch_calls {
                assert!(
                    live_calls.contains(c),
                    "fence {f}: batch buffer not decoded live"
                );
                assert!(
                    c[..lead].iter().all(|&z| z == 0.0),
                    "lead-in is digital zeros"
                );
            }
            assert!(batch_calls.len() >= 2, "fence {f}: the take was segmented");
        }
    }

    // Protects the join and lead-in offset rules: texts trimmed and joined by one space,
    // byte ranges follow their text, word samples move to the take timeline (minus lead-in,
    // plus the segment start), and a word wholly inside the lead-in is dropped.
    #[test]
    fn join_and_offsets() {
        let lead = 2_560u64;
        let word = |text: &str, b: Range<u32>, s: Range<u64>| WordToken {
            text: text.into(),
            byte_range: Some(b),
            samples: Some(SampleIndex(s.start)..SampleIndex(s.end)),
            confidence: None,
            alternates: Default::default(),
            flags: Default::default(),
            speaker: None,
        };
        let t = |text: &str, words: Vec<WordToken>| Transcript {
            text: text.into(),
            words,
            language: None,
            audio_end: SampleIndex(0),
            fallback_reason: None,
            stats: InferenceStats::default(),
        };
        let a = place(
            t(
                "  Hello there.",
                vec![
                    word("um", 0..2, 0..100),
                    word("Hello", 2..7, 2_000..9_000),
                    word("there.", 8..14, 9_000..12_000),
                ],
            ),
            lead,
            0..48_000,
        );
        let b = place(t(" ", vec![]), lead, 48_000..60_000);
        let c = place(
            t(
                "General Kenobi. ",
                vec![word("General", 0..7, 3_000..8_000)],
            ),
            lead,
            60_000..90_000,
        );
        let j = join(&[a, b, c], 90_000);
        assert_eq!(j.text, "Hello there. General Kenobi.");
        let got: Vec<_> = j
            .words
            .iter()
            .map(|w| {
                (
                    j.text[w.byte_range.clone().unwrap().start as usize
                        ..w.byte_range.clone().unwrap().end as usize]
                        .to_owned(),
                    w.samples.clone().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("Hello".into(), SampleIndex(0)..SampleIndex(6_440)),
                ("there.".into(), SampleIndex(6_440)..SampleIndex(9_440)),
                ("General".into(), SampleIndex(60_440)..SampleIndex(65_440)),
            ]
        );
    }
}
