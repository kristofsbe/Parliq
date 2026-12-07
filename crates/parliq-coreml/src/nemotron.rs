//! Nemotron Speech Streaming EN (`encoder-v2`, 1120 ms) on Core ML (04 §3.2, S1).
//!
//! The cache-aware encoder runs one 1120 ms chunk at a time as audio arrives, so a session
//! encodes during the take and `finalize` only flushes the last partial chunk. The predictor
//! and joint run behind `parliq_decode::DecoderRunner`: the split Core ML pair
//! (`decoder.mlmodelc` + `joint.mlmodelc`) by default, or the Accelerate / portable runners
//! over `decoder.parliq-bin` (S2b). They emit identical tokens; on mini-m4 the FP32 Accelerate
//! runner only ties Core ML on speed and holds more memory, so Core ML stays the default
//! (ADR-044, provisional) until the M1 Pro numbers or an FP16 kernel change that.
//!
//! Front end (M2, 05 §2): the portable stateful mel of `parliq-audio` over the whole stream
//! (lead-in, take, trailing silence), so chunk boundaries see real neighbouring audio and
//! live, batch and replay get bit-identical mel. It replaces the bundled FP16
//! `preprocessor.mlmodelc`, which S1 ran per chunk with zero padding at every boundary.
//!
//! Terminal (05 §5.2): `finalize` appends at least `TRAILING_SILENCE_MS` of digital silence inside
//! the engine and pads with silence to the chunk boundary (this export has only the 14-frame
//! bucket), so the last word always gets right context; the fence and spool are unchanged.
//! A session that consumed audio past the fence refuses to finalize
//! ([`EngineError::Replay`]) and the engine thread replays `[0, fence)` once (05 §7).

use crate::accelerate::accelerate_runner;
use crate::{ComputeUnits, CoreMlError, CoreMlModel, DType, Tensor};
use parliq_audio::mel::{MelConfig, StatefulMel};
use parliq_core::{FallbackReason, InferenceStats, ReleaseFence, SampleIndex, Transcript};
use parliq_decode::{
    BiasConfig, BiasState, CpuDecoderRunner, DecodeError, DecodedPiece, DecoderRunner,
    DecoderScratch, DecoderSpec, DecoderState, DecoderWeights, FrameMap, LstmState, PieceIndex,
    Tokenizer, decode_transducer_chunk_biased,
};
use parliq_engine::bias::bias_state;
use parliq_engine::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, EngineSession, InferencePriority,
    PunctuationSupport, SpeechEngine, StreamCadence, StreamUpdate, StreamingMode,
    VocabularySupport,
};
use parliq_platform::signpost::{Name, SignpostSpan};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

const HOP: usize = 160;
/// Mel frames per encoder frame (FastConformer 8x subsampling).
const SUBSAMPLING: usize = 8;
pub const ADAPTER_ID: &str = "coreml-nemotron-en-v2";
/// The converted predictor + joint pack, at the model root (`tools/convert/decoder_bin.py`).
pub const DECODER_BIN: &str = "decoder.parliq-bin";
const SHARED_DIR: &str = "nemotron_coreml_1120ms";
/// FluidInference's INT8 encoder, where the S1 fetch and `nemotron-en-v2-1120ms` keep it.
const DEFAULT_ENCODER: &str = "encoder-v2/1120ms/encoder_int8_v2.mlmodelc";
/// Least synthetic trailing silence appended inside the engine at `finalize` (05 §5.2); the
/// tail is then padded with silence to the chunk boundary, so the encoder sees more.
pub const TRAILING_SILENCE_MS: u32 = 320;

/// Which single-step network decodes (04 §4.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecoderKind {
    /// `decoder.parliq-bin` with Accelerate (`cblas_sgemv`, vForce).
    Accelerate,
    /// `decoder.parliq-bin` with the portable Rust kernels (reference; Windows/Linux later).
    Cpu,
    /// The split Core ML `decoder.mlmodelc` + `joint.mlmodelc`: the default (ADR-044).
    CoreMlStep,
}

enum Decoder {
    Pack {
        weights: Arc<DecoderWeights>,
        accelerate: bool,
    },
    CoreMl(Rc<StepModels>),
}

/// Encoder output for a whole take, `[t_len, enc_dim]` row-major (lead-in included).
pub struct EncodedTake {
    pub frames: Vec<f32>,
    pub t_len: usize,
    /// Frames per encoder call, in order (sums to `t_len`); the engine decodes chunk by chunk.
    pub chunks: Vec<usize>,
}

fn load_err(e: impl std::fmt::Display) -> EngineError {
    EngineError::Load(e.to_string())
}

fn infer_err(e: CoreMlError) -> EngineError {
    EngineError::Inference(e.to_string())
}

fn runner_err(e: CoreMlError) -> DecodeError {
    DecodeError::Runner(e.to_string())
}

fn scalar_i32(v: i32) -> Result<Tensor, CoreMlError> {
    let t = Tensor::zeros(&[1], DType::I32)?;
    t.write_i32(&[v])?;
    Ok(t)
}

/// Shapes read from the bundle's `metadata.json`.
#[derive(Clone, Debug)]
struct Shapes {
    chunk_mel: usize,
    pre_cache: usize,
    total_mel: usize,
    bins: usize,
    cache_channel: Vec<usize>,
    cache_time: Vec<usize>,
}

impl Shapes {
    fn chunk_samples(&self) -> usize {
        self.chunk_mel * HOP
    }
}

struct Models {
    enc: CoreMlModel,
}

/// The encoder bundle inside a model root: the `.mlmodelc` of the manifest's `encoder`
/// artifacts when the root is a registry install (another export of the same graph, e.g.
/// the palettized `nemotron-en-v2-1120ms-lut46`, ADR-104), else the S1 fetch's INT8 path.
fn encoder_path(dir: &Path) -> Result<String, EngineError> {
    let text = match std::fs::read_to_string(dir.join("manifest.json")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(DEFAULT_ENCODER.into()),
        Err(e) => return Err(load_err(e)),
    };
    let m: serde_json::Value = serde_json::from_str(&text).map_err(load_err)?;
    let mut bundles = m["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["role"] == "encoder")
        .filter_map(|a| a["path"].as_str())
        .filter_map(|p| p.find(".mlmodelc/").map(|i| &p[..i + ".mlmodelc".len()]));
    let first = bundles
        .next()
        .ok_or_else(|| EngineError::Load("manifest.json lists no encoder .mlmodelc".into()))?;
    if bundles.any(|b| b != first) {
        return Err(EngineError::Load(
            "manifest.json lists more than one encoder bundle".into(),
        ));
    }
    Ok(first.to_owned())
}

/// The split Core ML predictor and joint.
pub struct StepModels {
    dec: CoreMlModel,
    joint: CoreMlModel,
}

pub struct NemotronEngine {
    models: Rc<Models>,
    decoder: Decoder,
    tokenizer: Rc<Tokenizer>,
    spec: DecoderSpec,
    shapes: Shapes,
    caps: EngineCapabilities,
    /// Load time of the four models, reported in the first transcript's stats.
    load_us: RefCell<Option<u64>>,
    /// Least synthetic trailing silence at `finalize`, ms (05 §5.2).
    trailing_ms: u32,
    /// The tokenizer's pieces by character, for building each take's shadow trie.
    pieces: Rc<PieceIndex>,
}

impl NemotronEngine {
    /// Loads from a model root laid out like the S1 fetch: `encoder-v2/1120ms/` and
    /// `nemotron_coreml_1120ms/` under `dir`, decoding with the split Core ML pair.
    pub fn load(dir: &Path, lead_in_ms: u32) -> Result<Self, EngineError> {
        Self::load_with(dir, lead_in_ms, DecoderKind::CoreMlStep)
    }

    /// Like [`load`](Self::load) with an explicit decoder; `Accelerate` and `Cpu` read
    /// `decoder.parliq-bin` from `dir`.
    pub fn load_with(dir: &Path, lead_in_ms: u32, kind: DecoderKind) -> Result<Self, EngineError> {
        let t0 = Instant::now();
        let shared = dir.join(SHARED_DIR);
        let meta_text = std::fs::read_to_string(shared.join("metadata.json")).map_err(load_err)?;
        let meta: serde_json::Value = serde_json::from_str(&meta_text).map_err(load_err)?;
        let num = |k: &str| -> Result<usize, EngineError> {
            meta.get(k)
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| EngineError::Load(format!("metadata.json lacks `{k}`")))
        };
        let dims = |k: &str| -> Result<Vec<usize>, EngineError> {
            meta.get(k)
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_u64())
                        .map(|v| v as usize)
                        .collect()
                })
                .ok_or_else(|| EngineError::Load(format!("metadata.json lacks `{k}`")))
        };
        let shapes = Shapes {
            chunk_mel: num("chunk_mel_frames")?,
            pre_cache: num("pre_encode_cache")?,
            total_mel: num("total_mel_frames")?,
            bins: num("mel_features")?,
            cache_channel: dims("cache_channel_shape")?,
            cache_time: dims("cache_time_shape")?,
        };
        if !shapes.chunk_mel.is_multiple_of(SUBSAMPLING)
            || shapes.total_mel != shapes.chunk_mel + shapes.pre_cache
            // The mel cache is the chunk's last `pre_cache` frames (review 2026-11-28 A10).
            || shapes.chunk_mel < shapes.pre_cache
        {
            return Err(EngineError::Load(format!(
                "unexpected chunk geometry {shapes:?}"
            )));
        }
        let vocab_size = num("vocab_size")?;
        let blank = num("blank_idx")?;
        if blank != vocab_size {
            return Err(EngineError::Load("blank is not the last token".into()));
        }
        let spec = DecoderSpec {
            blank_id: u32::try_from(blank).map_err(load_err)?,
            vocab_size,
            enc_dim: num("encoder_dim")?,
            pred_dim: num("decoder_hidden")?,
            lstm_layers: num("decoder_layers")?,
            duration_bins: Vec::new(),
        };
        let vocab_text =
            std::fs::read_to_string(shared.join("tokenizer.json")).map_err(load_err)?;
        let tokenizer = Tokenizer::from_vocab_json(&vocab_text)?;
        if tokenizer.len() != vocab_size {
            return Err(EngineError::Load(format!(
                "tokenizer has {} pieces, metadata says {vocab_size}",
                tokenizer.len()
            )));
        }
        if shapes.bins != MelConfig::nemo_128().n_mels {
            return Err(EngineError::Load(format!(
                "{} mel bins; the front end makes 128",
                shapes.bins
            )));
        }
        let ane = ComputeUnits::CpuAndNeuralEngine;
        let models = Models {
            enc: CoreMlModel::load(&dir.join(encoder_path(dir)?), ane).map_err(load_err)?,
        };
        let decoder = match kind {
            DecoderKind::CoreMlStep => Decoder::CoreMl(Rc::new(StepModels::load(&shared)?)),
            DecoderKind::Accelerate | DecoderKind::Cpu => {
                let weights = DecoderWeights::load(&dir.join(DECODER_BIN))?;
                if weights.spec != spec {
                    return Err(EngineError::Load(format!(
                        "{DECODER_BIN} is for {:?}, the model is {spec:?}",
                        weights.spec
                    )));
                }
                Decoder::Pack {
                    weights: Arc::new(weights),
                    accelerate: kind == DecoderKind::Accelerate,
                }
            }
        };
        let caps = EngineCapabilities {
            model_id: "nvidia/nemotron-speech-streaming-en-0.6b@encoder-v2-1120ms".into(),
            // The pinned file hashes live in bench/spikes/s1-files.sha256 until the registry
            // manifest (04 §6) carries them.
            model_sha256: String::new(),
            adapter_id: ADAPTER_ID,
            backend: "coreml-ane",
            streaming: StreamingMode::CacheAware,
            languages: vec!["en".into()],
            auto_language_detect: false,
            vocabulary: VocabularySupport::DecoderBias,
            emits_token_confidence: false,
            emits_alternates: false,
            emits_word_timestamps: true,
            supports_cadence_switch: false,
            concurrent_sessions: 1,
            punctuation: PunctuationSupport::Full,
            lead_in_ms,
        };
        Ok(Self {
            models: Rc::new(models),
            decoder,
            pieces: Rc::new(PieceIndex::new(&tokenizer)),
            tokenizer: Rc::new(tokenizer),
            spec,
            shapes,
            caps,
            load_us: RefCell::new(Some(t0.elapsed().as_micros() as u64)),
            trailing_ms: TRAILING_SILENCE_MS,
        })
    }

    /// Least synthetic trailing silence at `finalize` (default [`TRAILING_SILENCE_MS`]).
    /// Whether it spills the tail into a second chunk decides one or two encoder calls at
    /// release; Labs and the S4 probe tune it.
    pub fn set_trailing_silence_ms(&mut self, ms: u32) {
        self.trailing_ms = ms;
    }

    pub fn decoder_kind(&self) -> DecoderKind {
        match &self.decoder {
            Decoder::Pack {
                accelerate: true, ..
            } => DecoderKind::Accelerate,
            Decoder::Pack { .. } => DecoderKind::Cpu,
            Decoder::CoreMl(_) => DecoderKind::CoreMlStep,
        }
    }

    pub fn decoder_spec(&self) -> &DecoderSpec {
        &self.spec
    }

    pub fn tokenizer(&self) -> &Tokenizer {
        &self.tokenizer
    }

    fn runner(&self) -> Result<Box<dyn DecoderRunner>, EngineError> {
        Ok(match &self.decoder {
            Decoder::Pack {
                weights,
                accelerate: true,
            } => Box::new(accelerate_runner(weights.clone())),
            Decoder::Pack { weights, .. } => Box::new(CpuDecoderRunner::new(weights.clone())),
            Decoder::CoreMl(m) => {
                Box::new(CoreMlStepRunner::new(m.clone(), self.spec.clone()).map_err(infer_err)?)
            }
        })
    }

    /// Runs the whole take through the front end and encoder exactly as `transcribe_batch`
    /// does and returns the encoder frames, so decoders can be compared on identical input.
    pub fn encode_batch(&self, samples_16k: &[f32]) -> Result<EncodedTake, EngineError> {
        let mut s = self.session(None)?;
        s.keep_encoded = Some(Vec::new());
        s.push_lead_in()?;
        for (i, block) in samples_16k.chunks(self.shapes.chunk_samples()).enumerate() {
            s.push(parliq_core::AudioFrame {
                start: SampleIndex((i * self.shapes.chunk_samples()) as u64),
                samples: block,
            })?;
        }
        s.flush(SampleIndex(samples_16k.len() as u64))?;
        let frames = s.keep_encoded.take().unwrap_or_default();
        Ok(EncodedTake {
            t_len: frames.len() / self.spec.enc_dim,
            frames,
            chunks: std::mem::take(&mut s.chunk_frames),
        })
    }

    /// A session; `bias` is `None` on warm-up probes, so a warm-up never primes the decoder
    /// with vocabulary (04 §8.3).
    fn session(&self, bias: Option<&BiasContext>) -> Result<NemotronSession, EngineError> {
        let s = &self.shapes;
        let mut runner = self.runner()?;
        let dec_state = DecoderState::start(runner.as_mut())?;
        Ok(NemotronSession {
            models: self.models.clone(),
            tokenizer: self.tokenizer.clone(),
            spec: self.spec.clone(),
            shapes: s.clone(),
            scratch: DecoderScratch::new(&self.spec),
            runner,
            dec_state,
            mel_in: Tensor::zeros(&[1, s.bins, s.total_mel], DType::F32).map_err(infer_err)?,
            mel_len: scalar_i32(i32::try_from(s.total_mel).map_err(load_err)?)
                .map_err(infer_err)?,
            cache_channel: Tensor::zeros(&s.cache_channel, DType::F32).map_err(infer_err)?,
            cache_time: Tensor::zeros(&s.cache_time, DType::F32).map_err(infer_err)?,
            cache_len: scalar_i32(0).map_err(infer_err)?,
            mel_cache: vec![0.0; s.bins * s.pre_cache],
            window: vec![0.0; s.bins * s.total_mel],
            enc_t: Vec::new(),
            enc_raw: Vec::new(),
            mel: StatefulMel::new(MelConfig::nemo_128()),
            pending: Vec::with_capacity(s.bins * s.chunk_mel * 2),
            lead_in: self.caps.lead_in_samples(),
            pushed: 0,
            enc_frames: 0,
            pieces: Vec::new(),
            bias: bias.and_then(|b| bias_state(b, &self.pieces, BiasConfig::default())),
            stats: InferenceStats {
                load_us: self.load_us.borrow_mut().take(),
                ..InferenceStats::default()
            },
            first_word: None,
            first_word_done: false,
            keep_encoded: None,
            chunk_frames: Vec::new(),
            trailing_ms: self.trailing_ms,
            terminal: false,
        })
    }
}

impl SpeechEngine for NemotronEngine {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.caps
    }

    /// One silent chunk through every model, so the first take doesn't pay the ANE warm-up.
    fn prewarm(&self) -> Result<(), EngineError> {
        let mut s = self.session(None)?;
        s.push_lead_in()?;
        let silence = vec![0.0; self.shapes.chunk_samples()];
        s.push(parliq_core::AudioFrame {
            start: SampleIndex(0),
            samples: &silence,
        })?;
        Ok(())
    }

    fn transcribe_batch(
        &self,
        samples_16k: &[f32],
        bias: &BiasContext,
        _priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        let mut s = self.session(Some(bias))?;
        s.push_lead_in()?;
        for (i, block) in samples_16k.chunks(self.shapes.chunk_samples()).enumerate() {
            if cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            s.push(parliq_core::AudioFrame {
                start: SampleIndex((i * self.shapes.chunk_samples()) as u64),
                samples: block,
            })?;
        }
        let end = SampleIndex(samples_16k.len() as u64);
        Box::new(s).finalize(ReleaseFence {
            key_up_sample: end,
            fence_sample: end,
            key_up_host_ns: 0,
            extended_for_speech: false,
        })
    }

    fn begin_session(
        self: Rc<Self>,
        bias: BiasContext,
        _priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError> {
        Ok(Box::new(self.session(Some(&bias))?))
    }
}

pub struct NemotronSession {
    models: Rc<Models>,
    tokenizer: Rc<Tokenizer>,
    spec: DecoderSpec,
    shapes: Shapes,
    scratch: DecoderScratch,
    runner: Box<dyn DecoderRunner>,
    dec_state: DecoderState,
    mel_in: Tensor,
    mel_len: Tensor,
    cache_channel: Tensor,
    cache_time: Tensor,
    cache_len: Tensor,
    /// The last `pre_cache` mel frames of the previous chunk, `[bins, pre_cache]`.
    mel_cache: Vec<f32>,
    window: Vec<f32>,
    /// Encoder output transposed to `[frames, enc_dim]`.
    enc_t: Vec<f32>,
    enc_raw: Vec<f32>,
    /// The stream's front end (lead-in, take, trailing silence).
    mel: StatefulMel,
    /// Mel frames not yet encoded, frame-major (`bins` per frame).
    pending: Vec<f32>,
    lead_in: usize,
    /// Take samples received (excludes lead-in).
    pushed: u64,
    enc_frames: u32,
    pieces: Vec<DecodedPiece>,
    /// The take's vocabulary shadows (04 §8.1); `None` when biasing is off.
    bias: Option<BiasState>,
    stats: InferenceStats,
    first_word: Option<SampleIndex>,
    first_word_done: bool,
    /// `encode_batch` only: every chunk's `[frames, enc_dim]` output, appended, and each
    /// chunk's frame count.
    keep_encoded: Option<Vec<f32>>,
    chunk_frames: Vec<usize>,
    trailing_ms: u32,
    /// `finalize` is flushing: the encoder call is the terminal chunk (10 §2.4).
    terminal: bool,
}

impl NemotronSession {
    fn encode_ready_chunks(&mut self) -> Result<(), EngineError> {
        let n = self.shapes.chunk_mel * self.shapes.bins;
        while self.pending.len() >= n {
            self.encode_chunk()?;
            self.pending.drain(..n);
        }
        Ok(())
    }

    /// Encodes the first `chunk_mel` pending mel frames as one chunk and decodes it.
    fn encode_chunk(&mut self) -> Result<(), EngineError> {
        let s = &self.shapes;
        let t0 = Instant::now();
        // [pre_cache cached frames | this chunk's frames], bins-major.
        for b in 0..s.bins {
            let row = &mut self.window[b * s.total_mel..(b + 1) * s.total_mel];
            row[..s.pre_cache]
                .copy_from_slice(&self.mel_cache[b * s.pre_cache..(b + 1) * s.pre_cache]);
            for (t, v) in row[s.pre_cache..].iter_mut().enumerate() {
                *v = self.pending[t * s.bins + b];
            }
        }
        // The next chunk's cache: this chunk's last `pre_cache` frames.
        for b in 0..s.bins {
            for k in 0..s.pre_cache {
                self.mel_cache[b * s.pre_cache + k] =
                    self.pending[(s.chunk_mel - s.pre_cache + k) * s.bins + b];
            }
        }
        self.mel_in.write_f32(&self.window).map_err(infer_err)?;
        let t1 = Instant::now();
        add(&mut self.stats.frontend_us, t1 - t0);
        let ane = SignpostSpan::traced(if self.terminal {
            Name::EngineAneTerminal
        } else {
            Name::EngineAneChunk
        });
        let mut out = self
            .models
            .enc
            .predict(&[
                ("mel", &self.mel_in),
                ("mel_length", &self.mel_len),
                ("cache_channel", &self.cache_channel),
                ("cache_time", &self.cache_time),
                ("cache_len", &self.cache_len),
            ])
            .map_err(infer_err)?;
        let e = out.get("encoded").map_err(infer_err)?;
        let t_len = e.shape().last().copied().unwrap_or(0);
        e.read_f32(&mut self.enc_raw).map_err(infer_err)?;
        self.cache_channel = out.take("cache_channel_out").map_err(infer_err)?;
        self.cache_time = out.take("cache_time_out").map_err(infer_err)?;
        self.cache_len = out.take("cache_len_out").map_err(infer_err)?;
        drop(ane);
        let t2 = Instant::now();
        add(&mut self.stats.encode_us, t2 - t1);
        let dim = self.spec.enc_dim;
        if self.enc_raw.len() < dim * t_len {
            return Err(EngineError::Inference("encoder output too small".into()));
        }
        self.enc_t.resize(dim * t_len, 0.0);
        for t in 0..t_len {
            for ch in 0..dim {
                self.enc_t[t * dim + ch] = self.enc_raw[ch * t_len + t];
            }
        }
        if let Some(keep) = &mut self.keep_encoded {
            keep.extend_from_slice(&self.enc_t);
            self.chunk_frames.push(t_len);
        }
        let _decode = SignpostSpan::traced(Name::EngineDecode);
        decode_transducer_chunk_biased(
            self.runner.as_mut(),
            &self.tokenizer,
            &self.enc_t,
            t_len,
            self.enc_frames,
            &mut self.dec_state,
            &mut self.scratch,
            &mut self.pieces,
            self.bias.as_mut(),
        )?;
        self.enc_frames += u32::try_from(t_len).map_err(load_err)?;
        self.stats.encoder_frames = Some(u64::from(self.enc_frames));
        add(&mut self.stats.decode_us, t2.elapsed());
        if !self.first_word_done {
            (self.first_word_done, self.first_word) = self.first_word_from_pieces();
        }
        Ok(())
    }

    /// Feeds take samples to the front end and encodes every completed chunk.
    fn feed(&mut self, samples: &[f32]) -> Result<(), EngineError> {
        let t0 = Instant::now();
        self.mel.push(samples, &mut self.pending);
        add(&mut self.stats.frontend_us, t0.elapsed());
        self.encode_ready_chunks()
    }

    /// Ends the stream at `fence_sample`: appends the trailing digital silence, pads with
    /// silence to the next chunk boundary and encodes the rest. Returns the take's audio
    /// end. Audio past the fence that already reached the front end can't be taken back,
    /// so that is a [`FallbackReason::FenceOvershoot`] for the scheduler's replay.
    fn flush(&mut self, fence_sample: SampleIndex) -> Result<SampleIndex, EngineError> {
        if self.pushed > fence_sample.0 {
            return Err(EngineError::Replay(FallbackReason::FenceOvershoot));
        }
        let silence = self.trailing_ms as usize * parliq_core::CANONICAL_RATE_HZ as usize / 1000;
        let chunk = self.shapes.chunk_mel;
        let frames = (self.mel.samples() as usize + silence)
            .div_ceil(HOP)
            .div_ceil(chunk)
            * chunk;
        // Nothing pushed and no trailing silence: nothing to encode (review 2026-11-28 A10).
        if frames == 0 {
            return Ok(SampleIndex(self.pushed));
        }
        let need = self.mel.samples_for_frame(frames as u64 - 1);
        let zeros = need.saturating_sub(self.mel.samples()) as usize;
        let t0 = Instant::now();
        let mel = SignpostSpan::traced(Name::EngineMel);
        self.mel.push_zeros(zeros, &mut self.pending);
        drop(mel);
        add(&mut self.stats.frontend_us, t0.elapsed());
        self.terminal = true;
        self.encode_ready_chunks()?;
        debug_assert!(self.pending.is_empty());
        self.pending.clear();
        Ok(SampleIndex(self.pushed))
    }

    fn frame_map(&self, audio_end: SampleIndex) -> FrameMap {
        FrameMap {
            samples_per_frame: (SUBSAMPLING * HOP) as u64,
            lead_in_samples: self.lead_in as u64,
            audio_end,
            chunk_frames: (self.shapes.chunk_mel / SUBSAMPLING) as u32,
        }
    }

    /// Whether a first word exists yet, and its start. A first word emitted before any take
    /// sample has no range, so its start stays unknown for good.
    fn first_word_from_pieces(&self) -> (bool, Option<SampleIndex>) {
        let w = self
            .tokenizer
            .words(&self.pieces, &self.frame_map(SampleIndex(u64::MAX)));
        match w.words.first() {
            Some(w) => (true, w.samples.as_ref().map(|r| r.start)),
            None => (false, None),
        }
    }
}

fn add(slot: &mut Option<u64>, d: std::time::Duration) {
    *slot = Some(slot.unwrap_or(0) + d.as_micros() as u64);
}

impl EngineSession for NemotronSession {
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        self.mel.push_zeros(self.lead_in, &mut self.pending);
        self.encode_ready_chunks()
    }

    fn push(
        &mut self,
        frames: parliq_core::AudioFrame<'_>,
    ) -> Result<Option<StreamUpdate>, EngineError> {
        if frames.start.0 != self.pushed {
            return Err(EngineError::OutOfOrder {
                expected: self.pushed,
                got: frames.start.0,
            });
        }
        self.pushed += frames.samples.len() as u64;
        self.feed(frames.samples)?;
        Ok(None)
    }

    fn first_word_start(&self) -> Option<SampleIndex> {
        self.first_word
    }

    /// 05 §6.2, a read of `pieces` through the detokenizer `finalize` uses: decoding
    /// state is untouched, so RT on/off can't change the transcript.
    fn preview(&self) -> Option<StreamUpdate> {
        let words = self
            .tokenizer
            .words(&self.pieces, &self.frame_map(SampleIndex(u64::MAX)));
        StreamUpdate::from_words(&words)
    }

    fn set_cadence(&mut self, _cadence: StreamCadence) {}

    fn finalize(mut self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
        let audio_end = self.flush(fence.fence_sample)?;
        if let Some(b) = self.bias.as_mut() {
            let _rescore = SignpostSpan::traced(Name::EngineVocabRescore);
            let t0 = Instant::now();
            b.finish(&mut self.dec_state, &mut self.pieces);
            add(&mut self.stats.decode_us, t0.elapsed());
            tracing::debug!(stats = ?b.stats, "vocabulary bias");
            self.stats.bias_spawned = Some(b.stats.spawned);
            self.stats.bias_accepted = Some(b.stats.accepted);
        }
        let words = self
            .tokenizer
            .words(&self.pieces, &self.frame_map(audio_end));
        Ok(Transcript {
            text: words.text,
            words: words.words,
            language: Some("en".into()),
            audio_end,
            fallback_reason: None,
            stats: self.stats,
        })
    }

    fn cancel(self: Box<Self>) {}
}

impl StepModels {
    /// Loads `decoder.mlmodelc` and `joint.mlmodelc` from `shared` (`nemotron_coreml_1120ms/`).
    pub fn load(shared: &Path) -> Result<Self, EngineError> {
        let ane = ComputeUnits::CpuAndNeuralEngine;
        Ok(Self {
            dec: CoreMlModel::load(&shared.join("decoder.mlmodelc"), ane).map_err(load_err)?,
            joint: CoreMlModel::load(&shared.join("joint.mlmodelc"), ane).map_err(load_err)?,
        })
    }
}

/// The split Core ML predictor (`decoder.mlmodelc`) and full-logit joint (`joint.mlmodelc`).
pub struct CoreMlStepRunner {
    models: Rc<StepModels>,
    spec: DecoderSpec,
    token: Tensor,
    one: Tensor,
    h: Tensor,
    c: Tensor,
    enc: Tensor,
    pred: Tensor,
    buf: Vec<f32>,
}

impl CoreMlStepRunner {
    pub fn new(models: Rc<StepModels>, spec: DecoderSpec) -> Result<Self, CoreMlError> {
        let state = [spec.lstm_layers, 1, spec.pred_dim];
        Ok(Self {
            token: Tensor::zeros(&[1, 1], DType::I32)?,
            one: scalar_i32(1)?,
            h: Tensor::zeros(&state, DType::F32)?,
            c: Tensor::zeros(&state, DType::F32)?,
            enc: Tensor::zeros(&[1, spec.enc_dim, 1], DType::F32)?,
            pred: Tensor::zeros(&[1, spec.pred_dim, 1], DType::F32)?,
            buf: Vec::new(),
            models,
            spec,
        })
    }

    fn copy_out(&mut self, t: &Tensor, out: &mut [f32]) -> Result<(), DecodeError> {
        t.read_f32(&mut self.buf).map_err(runner_err)?;
        if self.buf.len() != out.len() {
            return Err(DecodeError::Shape(format!(
                "runner produced {} values, expected {}",
                self.buf.len(),
                out.len()
            )));
        }
        out.copy_from_slice(&self.buf);
        Ok(())
    }
}

impl DecoderRunner for CoreMlStepRunner {
    fn spec(&self) -> &DecoderSpec {
        &self.spec
    }

    fn step_predictor(
        &mut self,
        token_id: u32,
        state: &mut LstmState,
        pred_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let tok = i32::try_from(token_id).map_err(|e| DecodeError::Runner(e.to_string()))?;
        self.token.write_i32(&[tok]).map_err(runner_err)?;
        self.h.write_f32(&state.h).map_err(runner_err)?;
        self.c.write_f32(&state.c).map_err(runner_err)?;
        let out = self
            .models
            .dec
            .predict(&[
                ("token", &self.token),
                ("token_length", &self.one),
                ("h_in", &self.h),
                ("c_in", &self.c),
            ])
            .map_err(runner_err)?;
        let d = out.get("decoder_out").map_err(runner_err)?;
        self.copy_out(d, pred_out)?;
        let h = out.get("h_out").map_err(runner_err)?;
        self.copy_out(h, &mut state.h)?;
        let c = out.get("c_out").map_err(runner_err)?;
        self.copy_out(c, &mut state.c)?;
        Ok(())
    }

    fn step_joint(
        &mut self,
        enc_t: &[f32],
        pred_out: &[f32],
        logits_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        self.enc.write_f32(enc_t).map_err(runner_err)?;
        self.pred.write_f32(pred_out).map_err(runner_err)?;
        let out = self
            .models
            .joint
            .predict(&[("encoder", &self.enc), ("decoder", &self.pred)])
            .map_err(runner_err)?;
        let l = out.get("logits").map_err(runner_err)?;
        self.copy_out(l, logits_out)
    }
}
