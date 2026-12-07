//! Nemotron Speech Streaming EN 0.6B (1120 ms, cache-aware) on ONNX Runtime.
//!
//! Same pipeline as the Core ML engine (04 §5): the stateful mel runs over the whole
//! stream (lead-in, take, trailing silence), the encoder consumes one
//! `[9 cached | 112 new]` mel window per 1120 ms chunk with explicit cache tensors, and
//! the shared greedy loop decodes each chunk's 14 encoder frames as soon as they exist.
//! `finalize` only appends the trailing silence, pads to the chunk boundary and encodes
//! what is left, so release cost does not grow with the take (05).

use crate::manifest::{ManifestView, parse_tokens};
use crate::runner::{OrtStepRunner, StepNames};
use crate::{OrtOptions, Provider, environment, infer_err, load_err};
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{DynValue, Tensor};
use parliq_audio::mel::{MelConfig, StatefulMel};
use parliq_core::{AudioFrame, InferenceStats, ReleaseFence, SampleIndex, Transcript};
use parliq_decode::{
    BiasConfig, BiasState, DecodedPiece, DecoderRunner, DecoderScratch, DecoderSpec, DecoderState,
    FrameMap, PieceIndex, Tokenizer, decode_transducer_chunk_biased,
};
use parliq_engine::bias::bias_state;
use parliq_engine::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, EngineSession, InferencePriority,
    PunctuationSupport, SpeechEngine, StreamCadence, StreamUpdate, StreamingMode,
    VocabularySupport,
};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const ADAPTER_ID: &str = "ort-nemotron-en-sherpa";

/// Encoder cache geometry and chunking, read from the export's ONNX metadata and checked
/// against the manifest.
#[derive(Clone, Debug)]
struct Shapes {
    bins: usize,
    hop: usize,
    subsampling: usize,
    /// New mel frames per chunk (`chunk_shift`).
    chunk_mel: usize,
    /// Cached mel frames in front of each chunk (`window_size - chunk_shift`).
    pre_cache: usize,
    cache_channel: [i64; 4],
    cache_time: [i64; 4],
}

impl Shapes {
    fn total_mel(&self) -> usize {
        self.chunk_mel + self.pre_cache
    }
    fn chunk_samples(&self) -> usize {
        self.chunk_mel * self.hop
    }
}

pub struct OrtNemotronEngine {
    enc: Rc<RefCell<Session>>,
    dec: Rc<RefCell<Session>>,
    joint: Rc<RefCell<Session>>,
    names: Rc<StepNames>,
    enc_out: [String; 5],
    tokenizer: Rc<Tokenizer>,
    spec: DecoderSpec,
    shapes: Shapes,
    mel_cfg: MelConfig,
    trailing_ms: u32,
    caps: EngineCapabilities,
    load_us: RefCell<Option<u64>>,
    /// The tokenizer's pieces by character, for building each take's shadow trie.
    pieces: Rc<PieceIndex>,
    bias_cfg: std::cell::Cell<BiasConfig>,
}

fn names<const N: usize>(list: Vec<String>, what: &str) -> Result<[String; N], EngineError> {
    let n = list.len();
    list.try_into()
        .map_err(|_| load_err(format!("{what}: expected {N} tensors, the graph has {n}")))
}

fn meta(s: &Session, key: &str) -> Result<usize, EngineError> {
    s.metadata()
        .map_err(load_err)?
        .custom(key)
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| load_err(format!("encoder metadata lacks `{key}`")))
}

fn session(
    path: &Path,
    threads: Option<usize>,
    prepack: bool,
    provider: Provider,
) -> Result<Session, EngineError> {
    let mut b = Session::builder(environment()?)
        .map_err(load_err)?
        .with_optimization_level(GraphOptimizationLevel::All)
        .map_err(load_err)?;
    match provider {
        Provider::Cpu => {}
        #[cfg(feature = "cuda")]
        Provider::Cuda { device } => {
            // Sequential execution and one engine thread per session, like 04 §5's
            // DirectML rules; the arena grows only by what a request needs, so idle VRAM
            // stays near the weights.
            b = b
                .with_parallel_execution(false)
                .map_err(load_err)?
                .with_execution_providers([ort::ep::CUDA::default()
                    .with_device_id(device)
                    .with_arena_extend_strategy(ort::ep::ArenaExtendStrategy::SameAsRequested)
                    .build()
                    .error_on_failure()])
                .map_err(|e| load_err(format!("CUDA EP: {e}")))?;
        }
        #[cfg(not(feature = "cuda"))]
        Provider::Cuda { .. } => {
            return Err(load_err(
                "this build has no CUDA EP (build parliq-ort with the `cuda` feature)",
            ));
        }
    }
    if let Some(n) = threads {
        b = b.with_intra_threads(n).map_err(load_err)?;
    }
    if !prepack {
        b = b.with_prepacking(false).map_err(load_err)?;
    }
    b.commit_from_file(path)
        .map_err(|e| load_err(format!("{}: {e}", path.display())))
}

impl OrtNemotronEngine {
    /// Loads a verified model root (04 §6.1): `manifest.json` plus the artifacts it names.
    pub fn load(dir: &Path, opts: &OrtOptions) -> Result<Self, EngineError> {
        let t0 = Instant::now();
        let m = ManifestView::read(dir)?;
        if m.adapter_id != ADAPTER_ID {
            return Err(load_err(format!(
                "adapter {} is not {ADAPTER_ID}",
                m.adapter_id
            )));
        }
        let mel_cfg = MelConfig::nemo_128();
        m.check_audio(&mel_cfg)?;
        let d = &m.decoder_config;
        if d.kind != "rnnt" || !d.duration_bins.is_empty() || d.blank_idx != d.vocab_size {
            return Err(load_err(format!(
                "decoder_config {d:?} is not an RNN-T with the blank last"
            )));
        }
        let files = m.files(dir)?;
        let prepack = !opts.no_prepacking;
        let step = if opts.step_on_provider {
            opts.provider
        } else {
            Provider::Cpu
        };
        let enc = session(&files.encoder, opts.encoder_threads, prepack, opts.provider)?;
        let dec = session(&files.decoder, Some(1), prepack, step)?;
        let joint = session(&files.joint, Some(1), prepack, step)?;

        let window = meta(&enc, "window_size")?;
        let chunk_mel = meta(&enc, "chunk_shift")?;
        let shapes = Shapes {
            bins: meta(&enc, "feat_dim")?,
            hop: mel_cfg.hop,
            subsampling: meta(&enc, "subsampling_factor")?,
            chunk_mel,
            pre_cache: window.checked_sub(chunk_mel).unwrap_or(usize::MAX),
            cache_channel: [
                1,
                meta(&enc, "cache_last_channel_dim1")? as i64,
                meta(&enc, "cache_last_channel_dim2")? as i64,
                meta(&enc, "cache_last_channel_dim3")? as i64,
            ],
            cache_time: [
                1,
                meta(&enc, "cache_last_time_dim1")? as i64,
                meta(&enc, "cache_last_time_dim2")? as i64,
                meta(&enc, "cache_last_time_dim3")? as i64,
            ],
        };
        let consistent = shapes.bins == m.audio.n_mels
            && shapes.pre_cache == m.audio.pre_encode_cache_frames
            && shapes.subsampling > 0
            && chunk_mel.is_multiple_of(shapes.subsampling)
            // The mel cache is the chunk's last `pre_cache` frames (review 2026-11-28 A10).
            && chunk_mel >= shapes.pre_cache
            && shapes.cache_channel[3] as usize == d.encoder_dim
            && meta(&enc, "vocab_size")? == d.vocab_size
            && meta(&enc, "pred_hidden")? == d.decoder_hidden
            && meta(&enc, "pred_rnn_layers")? == d.decoder_layers;
        if !consistent {
            return Err(load_err(format!(
                "encoder metadata {shapes:?} disagrees with the manifest"
            )));
        }
        let io = |s: &Session| -> (Vec<String>, Vec<String>) {
            (
                s.inputs().iter().map(|i| i.name().to_owned()).collect(),
                s.outputs().iter().map(|o| o.name().to_owned()).collect(),
            )
        };
        let (enc_in, enc_out) = io(&enc);
        let expected_in = [
            "audio_signal",
            "length",
            "cache_last_channel",
            "cache_last_time",
            "cache_last_channel_len",
        ];
        if enc_in != expected_in {
            return Err(load_err(format!(
                "encoder inputs {enc_in:?}, expected {expected_in:?}"
            )));
        }
        let (dec_in, dec_out) = io(&dec);
        let (joint_in, joint_out) = io(&joint);
        let step = StepNames {
            dec_in: names(dec_in, "decoder inputs")?,
            dec_out: names(dec_out, "decoder outputs")?,
            joint_in: names(joint_in, "joint inputs")?,
            joint_out: names::<1>(joint_out, "joint outputs")?[0].clone(),
        };
        let spec = DecoderSpec {
            blank_id: u32::try_from(d.blank_idx).map_err(load_err)?,
            vocab_size: d.vocab_size,
            enc_dim: d.encoder_dim,
            pred_dim: d.decoder_hidden,
            lstm_layers: d.decoder_layers,
            duration_bins: Vec::new(),
        };
        let vocab = std::fs::read_to_string(&files.vocab).map_err(load_err)?;
        let tokenizer = Tokenizer::from_pieces(parse_tokens(&vocab, d.vocab_size)?);
        let caps = EngineCapabilities {
            model_id: m.id.clone(),
            model_sha256: m.root_sha256.clone(),
            adapter_id: ADAPTER_ID,
            backend: "ort",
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
            lead_in_ms: m.audio.lead_in_ms,
        };
        Ok(Self {
            enc: Rc::new(RefCell::new(enc)),
            dec: Rc::new(RefCell::new(dec)),
            joint: Rc::new(RefCell::new(joint)),
            names: Rc::new(step),
            enc_out: names(enc_out, "encoder outputs")?,
            pieces: Rc::new(PieceIndex::new(&tokenizer)),
            bias_cfg: std::cell::Cell::new(BiasConfig::default()),
            tokenizer: Rc::new(tokenizer),
            spec,
            shapes,
            mel_cfg,
            trailing_ms: m.audio.trailing_silence_ms,
            caps,
            load_us: RefCell::new(Some(t0.elapsed().as_micros() as u64)),
        })
    }

    pub fn tokenizer(&self) -> &Tokenizer {
        &self.tokenizer
    }

    pub fn decoder_spec(&self) -> &DecoderSpec {
        &self.spec
    }

    /// The single-step network over this engine's ORT graphs (parity checks).
    pub fn runner(&self) -> Result<OrtStepRunner, EngineError> {
        Ok(OrtStepRunner::new(
            self.dec.clone(),
            self.joint.clone(),
            self.names.clone(),
            self.spec.clone(),
        )?)
    }

    /// Overrides the shadow-trie knobs other than the boost (S2c tuning in Labs).
    pub fn set_bias_config(&self, cfg: BiasConfig) {
        self.bias_cfg.set(cfg);
    }

    /// Samples per encoder chunk (1120 ms): the natural push size.
    pub fn chunk_samples(&self) -> usize {
        self.shapes.chunk_samples()
    }

    /// A session; `bias` is `None` on warm-up probes, so a warm-up never primes the decoder
    /// with vocabulary (04 §8.3).
    fn session(&self, bias: Option<&BiasContext>) -> Result<OrtNemotronSession, EngineError> {
        let s = &self.shapes;
        let mut runner: Box<dyn DecoderRunner> = Box::new(self.runner()?);
        let dec_state = DecoderState::start(runner.as_mut())?;
        let zeros = |shape: [i64; 4]| -> Result<DynValue, EngineError> {
            let n = shape.iter().product::<i64>() as usize;
            Ok(Tensor::from_array((shape, vec![0.0f32; n]))
                .map_err(infer_err)?
                .into_dyn())
        };
        Ok(OrtNemotronSession {
            enc: self.enc.clone(),
            enc_out: self.enc_out.clone(),
            tokenizer: self.tokenizer.clone(),
            spec: self.spec.clone(),
            shapes: s.clone(),
            scratch: DecoderScratch::new(&self.spec),
            runner,
            dec_state,
            mel: StatefulMel::new(self.mel_cfg.clone()),
            pending: Vec::with_capacity(s.bins * s.chunk_mel * 2),
            mel_cache: vec![0.0; s.bins * s.pre_cache],
            window: Tensor::from_array((
                [1i64, s.bins as i64, s.total_mel() as i64],
                vec![0.0f32; s.bins * s.total_mel()],
            ))
            .map_err(infer_err)?,
            length: Tensor::from_array(([1i64], vec![s.total_mel() as i64])).map_err(infer_err)?,
            cache_channel: zeros(s.cache_channel)?,
            cache_time: zeros(s.cache_time)?,
            cache_len: Tensor::from_array(([1i64], vec![0i64]))
                .map_err(infer_err)?
                .into_dyn(),
            enc_t: Vec::new(),
            lead_in: self.caps.lead_in_samples(),
            trailing_ms: self.trailing_ms,
            pushed: 0,
            enc_frames: 0,
            pieces: Vec::new(),
            bias: bias.and_then(|b| bias_state(b, &self.pieces, self.bias_cfg.get())),
            stats: InferenceStats {
                load_us: self.load_us.borrow_mut().take(),
                ..InferenceStats::default()
            },
            first_word: None,
        })
    }
}

impl SpeechEngine for OrtNemotronEngine {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.caps
    }

    /// One silent chunk through every graph, so the first take doesn't pay ORT's
    /// first-run allocation and kernel selection.
    fn prewarm(&self) -> Result<(), EngineError> {
        let mut s = self.session(None)?;
        s.push_lead_in()?;
        let silence = vec![0.0; self.chunk_samples()];
        s.push(AudioFrame {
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
        let n = self.chunk_samples();
        for (i, block) in samples_16k.chunks(n).enumerate() {
            if cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            s.push(AudioFrame {
                start: SampleIndex((i * n) as u64),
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

pub struct OrtNemotronSession {
    enc: Rc<RefCell<Session>>,
    enc_out: [String; 5],
    tokenizer: Rc<Tokenizer>,
    spec: DecoderSpec,
    shapes: Shapes,
    scratch: DecoderScratch,
    runner: Box<dyn DecoderRunner>,
    dec_state: DecoderState,
    mel: StatefulMel,
    /// Mel frames not yet encoded, frame-major (`bins` values per frame).
    pending: Vec<f32>,
    /// The previous chunk's last `pre_cache` frames, bins-major `[bins, pre_cache]`.
    mel_cache: Vec<f32>,
    /// `[1, bins, pre_cache + chunk_mel]` encoder input.
    window: Tensor<f32>,
    length: Tensor<i64>,
    cache_channel: DynValue,
    cache_time: DynValue,
    cache_len: DynValue,
    /// Encoder output transposed to `[frames, enc_dim]`.
    enc_t: Vec<f32>,
    lead_in: usize,
    trailing_ms: u32,
    /// Take samples received (excludes the lead-in).
    pushed: u64,
    enc_frames: u32,
    pieces: Vec<DecodedPiece>,
    /// The take's vocabulary shadows (04 §8.1); `None` when biasing is off.
    bias: Option<BiasState>,
    stats: InferenceStats,
    first_word: Option<SampleIndex>,
}

fn add(slot: &mut Option<u64>, d: Duration) {
    *slot = Some(slot.unwrap_or(0) + d.as_micros() as u64);
}

impl OrtNemotronSession {
    fn encode_ready_chunks(&mut self) -> Result<(), EngineError> {
        let n = self.shapes.chunk_mel * self.shapes.bins;
        while self.pending.len() >= n {
            self.encode_chunk()?;
            self.pending.drain(..n);
        }
        Ok(())
    }

    /// Encodes the first `chunk_mel` pending frames behind the cached ones and decodes them.
    fn encode_chunk(&mut self) -> Result<(), EngineError> {
        let s = self.shapes.clone();
        let total = s.total_mel();
        let t0 = Instant::now();
        {
            let w = self.window.extract_tensor_mut().1;
            for b in 0..s.bins {
                let row = &mut w[b * total..(b + 1) * total];
                row[..s.pre_cache]
                    .copy_from_slice(&self.mel_cache[b * s.pre_cache..(b + 1) * s.pre_cache]);
                for (t, v) in row[s.pre_cache..].iter_mut().enumerate() {
                    *v = self.pending[t * s.bins + b];
                }
            }
        }
        for b in 0..s.bins {
            for k in 0..s.pre_cache {
                self.mel_cache[b * s.pre_cache + k] =
                    self.pending[(s.chunk_mel - s.pre_cache + k) * s.bins + b];
            }
        }
        let t1 = Instant::now();
        add(&mut self.stats.frontend_us, t1 - t0);
        let mut enc = self.enc.borrow_mut();
        let mut out = enc
            .run(ort::inputs![
                "audio_signal" => &self.window,
                "length" => &self.length,
                "cache_last_channel" => &self.cache_channel,
                "cache_last_time" => &self.cache_time,
                "cache_last_channel_len" => &self.cache_len,
            ])
            .map_err(infer_err)?;
        let [o_enc, o_len, o_ch, o_time, o_chlen] = &self.enc_out;
        let dim = self.spec.enc_dim;
        let t_len = {
            let (_, lens) = out[o_len.as_str()]
                .try_extract_tensor::<i64>()
                .map_err(infer_err)?;
            let (shape, e) = out[o_enc.as_str()]
                .try_extract_tensor::<f32>()
                .map_err(infer_err)?;
            let frames = shape.last().copied().unwrap_or(0) as usize;
            let valid = lens
                .first()
                .map_or(frames, |&l| (l.max(0) as usize).min(frames));
            if e.len() < dim * frames {
                return Err(EngineError::Inference("encoder output too small".into()));
            }
            self.enc_t.resize(dim * valid, 0.0);
            for t in 0..valid {
                for ch in 0..dim {
                    self.enc_t[t * dim + ch] = e[ch * frames + t];
                }
            }
            valid
        };
        let take = |out: &mut ort::session::SessionOutputs<'_>, k: &str| {
            out.remove(k)
                .ok_or_else(|| EngineError::Inference(format!("encoder output `{k}` missing")))
        };
        self.cache_channel = take(&mut out, o_ch)?;
        self.cache_time = take(&mut out, o_time)?;
        self.cache_len = take(&mut out, o_chlen)?;
        drop(out);
        drop(enc);
        let t2 = Instant::now();
        add(&mut self.stats.encode_us, t2 - t1);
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
        self.enc_frames += u32::try_from(t_len).map_err(infer_err)?;
        self.stats.encoder_frames = Some(u64::from(self.enc_frames));
        add(&mut self.stats.decode_us, t2.elapsed());
        if self.first_word.is_none() {
            self.first_word = self.first_word_from_pieces();
        }
        Ok(())
    }

    /// Appends the trailing silence, pads with silence to the next chunk boundary and
    /// encodes the rest. Returns the take's audio end.
    fn flush(&mut self, fence_sample: SampleIndex) -> Result<SampleIndex, EngineError> {
        // Audio past the fence already reached the front end and its words would stay in
        // the text (the frame map clamps only timestamps): the scheduler replays exactly
        // [0, fence) instead, as for Core ML (review 2026-11-28 A9).
        if self.pushed > fence_sample.0 {
            return Err(EngineError::Replay(
                parliq_core::FallbackReason::FenceOvershoot,
            ));
        }
        let silence = self.trailing_ms as usize * parliq_core::CANONICAL_RATE_HZ as usize / 1000;
        let (hop, chunk) = (self.shapes.hop, self.shapes.chunk_mel);
        let frames = (self.mel.samples() as usize + silence)
            .div_ceil(hop)
            .div_ceil(chunk)
            * chunk;
        // Nothing pushed and no trailing silence: nothing to encode (review A10).
        if frames == 0 {
            return Ok(SampleIndex(self.pushed));
        }
        let need = self.mel.samples_for_frame(frames as u64 - 1);
        let zeros = need.saturating_sub(self.mel.samples()) as usize;
        let t0 = Instant::now();
        self.mel.push_zeros(zeros, &mut self.pending);
        add(&mut self.stats.frontend_us, t0.elapsed());
        self.encode_ready_chunks()?;
        self.pending.clear();
        Ok(SampleIndex(self.pushed))
    }

    fn frame_map(&self, audio_end: SampleIndex) -> FrameMap {
        FrameMap {
            samples_per_frame: (self.shapes.subsampling * self.shapes.hop) as u64,
            lead_in_samples: self.lead_in as u64,
            audio_end,
            // ADR-058: a token on a lead-in frame may come from take audio in its chunk.
            chunk_frames: (self.shapes.chunk_mel / self.shapes.subsampling) as u32,
        }
    }

    fn first_word_from_pieces(&self) -> Option<SampleIndex> {
        let w = self
            .tokenizer
            .words(&self.pieces, &self.frame_map(SampleIndex(u64::MAX)));
        w.words
            .first()
            .and_then(|w| w.samples.as_ref())
            .map(|r| r.start)
    }

    fn feed(&mut self, samples: &[f32]) -> Result<(), EngineError> {
        let t0 = Instant::now();
        self.mel.push(samples, &mut self.pending);
        add(&mut self.stats.frontend_us, t0.elapsed());
        self.encode_ready_chunks()
    }
}

impl EngineSession for OrtNemotronSession {
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        self.mel.push_zeros(self.lead_in, &mut self.pending);
        self.encode_ready_chunks()
    }

    fn push(&mut self, frames: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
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

    /// 05 §6.2, the same read as the Core ML engine's: decoding state is untouched, so the
    /// delivered text is byte-identical with realtime on or off (AC-9.2).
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
