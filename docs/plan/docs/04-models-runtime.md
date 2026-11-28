# 04 · Models, Inference Runtime & Vocabulary Biasing

**Scope:** Verified local ASR model shortlist (`en` + `nl-BE`), `SpeechEngine` / `EngineSession` Rust traits, Core ML (`objc2-core-ml`) ANE backend & per-family adapter reproducibility contracts, dev-time conversion pipeline, pure-Rust TDT/RNN-T/CTC decoder & tokenizer, optional Labs backends in `parliq-worker`, per-OS daily engines (Core ML on macOS; `parliq-ort` on Windows/Linux from M7/M8), model registry & manifest schema, residency state machine, QoS/memory-pressure policy, and vocabulary biasing.

**Related docs:** [02-architecture.md](02-architecture.md) · [02b-data-ipc.md](02b-data-ipc.md) · [03-audio.md](03-audio.md) · [05-streaming.md](05-streaming.md) · [07-cleanup-guards.md](07-cleanup-guards.md) · [08-platform-build.md](08-platform-build.md) · [09-labs.md](09-labs.md) · [10-performance.md](10-performance.md) · [11-v2-extensions.md](11-v2-extensions.md) · [12-spikes.md](12-spikes.md)

> **Evidence & Verification Tagging:** Hugging Face repository IDs, SHAs, file trees, tensor shapes, and licenses below were verified directly against the Hugging Face API on **25 November 2026**. Hardware numbers not yet measured on the target **MacBook Pro 14" M1 Pro (10-core, 16-core 1st-gen ANE, 32 GB, macOS 27.2.1)** are tagged `[unverified on M1 Pro]`. Reference WER/RTFx figures are shortlist evidence only; shipping selection is governed by [12-spikes.md](12-spikes.md) in strict priority order **(1) observed release speed, (2) footprint & energy, (3) accuracy** after qualifying floors.

---

## 1. Verified Model Shortlist & Selection Policy

### 1.1 Hugging Face Verification Audit (25 Nov 2026)

Every key candidate and community Core ML export was verified directly against live Hugging Face repositories and manifests:

| Model / Repo | Verification | Verified Facts & Design Impact |
|---|---|---|
| **`moondream/parakeet-ultra`** (`sha: 73175eb7aeb0`) | **Verified** | License **`CC-BY-4.0`**. Post-trained `nvidia/parakeet-tdt-0.6b-v3` (0.6B FastConformer-TDT, same 8,192-piece tokenizer, 25 EU languages). Official Moondream/Photon (bf16) benchmarks: 7-set Open ASR **5.80%** (vs v3 6.26%), FLEURS 25-lang mean **9.55%** (vs 11.62%), FLEURS **Dutch 5.46%** (vs v3 6.18%), English 3.55% (vs 4.25%). Sibling `moondream/parakeet-redux` (178 MB ternary) also exists (Labs candidate). |
| **`FluidInference/parakeet-ultra-coreml`** (`sha: 95eaa59a39d4`) | **Verified** | License **`CC-BY-4.0`**. Ships `Encoder.mlmodelc` (595 MB, int8 linear per-channel, fixed 15 s window `mel [1,128,1501] → enc [1,1024,188]`), `Decoder.mlmodelc` (FP16), `JointDecisionv3.mlmodelc` (FP16, top-K 64), `Preprocessor.mlmodelc`, `parakeet_v3_vocab.json` (and `parakeet_vocab.json`). Core ML INT8 WER: LibriSpeech clean **2.13%** (vs v3 2.27%), other **3.81%** (vs 4.12%), FLEURS 24-lang mean **11.67%** (vs 14.81%), **126.7× RTFx** on ANE. |
| **`nvidia/nemotron-speech-streaming-en-0.6b`** (`sha: ebe59e5a8171`) + **`FluidInference/nemotron-speech-streaming-en-0.6b-coreml`** (`sha: 0651794847e5`) | **Verified with critical caveats** | **License:** **NVIDIA Open Model License** (`license: other`), *not* Apache-2.0 (FluidInference README footer is stale). **Trained operating points:** Upstream trains `att_context_size = [70, R]` for **`R ∈ {0, 1, 6, 13}`** only (`1 / 2 / 7 / 14` encoder frames = `80 / 160 / 560 / 1120 ms`). **Day-1 Core ML tree:** FluidInference ships only `560ms`, `1120ms`, and `2240ms` (no `80ms`/`160ms`). Crucially, FluidInference's changelog confirms its original `encoder_int8` **ran on CPU on M2** (explaining the 9.6× RTFx figure); **`encoder-v2/{560,1120,2240}ms/encoder_int8_v2.mlmodelc`** is the ANE-compilable rewrite and is the mandatory **Day-1 bootstrap target** (Spike S1). Our `tools/convert/` pipeline (Spike S3) targets upstream `ebe59e5a8171` to test `160 ms` (`R=1`), trained terminal buckets (`{1,2,7,14}` encoder frames), and `MLState`. |
| **`nvidia/nemotron-3.5-asr-streaming-0.6b`** (`sha: ea30d66debe3740a`) + **`FluidInference/Nemotron-3.5-ASR-Streaming-Multilingual-0.6b-CoreML`** (`sha: a70b9d1c3359`) | **Verified (Dutch streaming candidate)** | License **OpenMDW-1.1** (`license: other`). Multilingual cache-aware FastConformer-RNNT (0.6B) with language-ID prompting across **40 language-locales** (19 transcription-ready incl. **Dutch `nl-NL`** and English `en-US`/`en-GB`; 13 broad-coverage; 8 adaptation-ready). Trained `att_context_size = [56, R]` for **`R ∈ {0, 1, 3, 6, 13}`** (`80 / 160 / 320 / 560 / 1120 ms`). Official FLEURS **Dutch (`nl-NL`) WER** (LangID): **11.46%** @ 1.12 s (`11.70%` auto), **11.97%** @ 560 ms, **12.17%** @ 320 ms, **13.43%** @ 160 ms, **14.03%** @ 80 ms; FLEURS EN **7.91%** @ 1.12 s. FluidInference Core ML ships `560 / 1120 / 2240 / 4480 ms` using a LAYERPOS `[42, 13]` mixed-precision encoder (first/last 3 layers INT8, middle 18 layers 6-bit palettized, ~55% smaller than FP16) + fused `decoder_joint` in two vocab variants: `latin/` (2,828-token writing-system Latin vocab, 103–147× RTFx @ 1.12–2.24 s, benchmarked on `en/es/fr/it/pt/de`) and `multilingual/` (full 13,087-token vocab covering all locales incl. `nl-NL`, 71–80× RTFx @ 1.12–2.24 s for Latin text; 23× @ 560 ms due to 13k joint size). S1/S2 verifies `nl-NL` `prompt_id` support in `latin/` vs `multilingual/` and benches streaming Dutch against offline Parakeet Ultra on Kristof's `nl-BE` takes. **S1 (26 Nov 2026, ADR-035):** the repo also ships `encoder-v2/{560,1120,2240}ms/encoder_v2.mlmodelc` (the same conv-cache rewrite that made Nemotron EN compile for the ANE), byte-identical for `latin/` and `multilingual/`; that is the Day-1 encoder. `prompt_id` is an **encoder** input, and both variants' `metadata.json` map `nl-NL`/`nl` → `16`, so `latin/` serves Dutch too; only the joint vocabulary differs. |
| **`FluidInference/parakeet-unified-en-0.6b-coreml`** (`sha: d32e972dd431`) | **Verified with license note** | Upstream `nvidia/parakeet-unified-en-0.6b` (`sha: fe53cd885760`) is **NVIDIA Open Model License** (Parliq manifests record upstream license separately from FluidInference's `cc-by-4.0` export tag). Ships offline 15 s (`_encoder[_int8].mlmodelc`, 143.6× RTFx, 1.68% LS clean WER) and four buffered streaming tiers `[L, C, R]`: `70_2_2` (320 ms, 10× RTFx), `70_7_1` (640 ms, 27× RTFx), `70_7_7` (1120 ms, 33× RTFx, best 2.25% sweep WER), and `70_13_13` (2080 ms, 65.9× RTFx, 1.79% LS clean WER) in FP16 and INT8. |

### 1.2 Benchmark Comparability Caveat

Do **not** compare published WER or RTFx figures directly across harnesses; always publish model ID, upstream SHA, export SHA, adapter ID, precision, hardware, corpus, and harness together:
- **Open ASR 9-set (`english_short_latest`):** includes noisy/reverberant speech (higher absolute WER than legacy 7/8-set).
- **FLEURS `nl`:** Moondream Photon bf16 reports **5.46%** vs **6.18%** (Ultra vs v3); Hex's `transcribe.cpp` Q8 GGUF harness reports **6.70%** vs **7.66%**; NVIDIA's Nemotron 3.5 card reports **11.46%** (`nl-NL`, streaming 1.12 s, LangID). Belgian Dutch (`nl-BE`) is not split separately in FLEURS and typically runs +1–3 pt worse than `nl-NL` `[unverified]`.

### 1.3 Candidate Comparison Matrix

| Model | Params | EN WER (Ref) | Dutch (`nl`) FLEURS WER (Ref) | Throughput (Ref / M1 Pro) | Disk Footprint | Runtime `phys_footprint` (Est.) | Streaming Mode | Native Vocab Bias | License (Upstream / Export) |
|---|---|---|---|---|---|---|---|---|---|
| **Nemotron Speech Streaming EN 0.6B** (`nvidia/nemotron-speech-streaming-en-0.6b`) | 0.62B | 6.89% (9-set) / 6.92% (8-set @ 1.12s; 7.09% @ 0.56s; 7.84% @ 0.16s; 8.70% @ 0.08s) | EN only | v1 ran on CPU (9.6× M2); **`encoder-v2` ANE target: measure in S1** `[unverified on M1 Pro]` | ~564 MB INT8 Core ML / ~380–460 MB mixed 6-bit `[est.]` | **220–340 MiB** ANE (0 MiB Metal) `[unverified on M1 Pro]` | **Cache-aware** (`[70, R]`, `R ∈ {0,1,6,13}`: 80/160/560/1120 ms; Day-1 `encoder-v2`: 560/1120/2240 ms) | Rust decoder shadow-trie (+ staged rescore) | NVIDIA OML |
| **Parakeet Unified EN 0.6B** (`nvidia/parakeet-unified-en-0.6b`) | 0.6B | 5.91% (8-set offline; 6.14% @ 2.08s; 6.52% @ 0.56s) / 1.68–1.79% LS clean Core ML INT8 | EN only | **66×** (`70_13_13`) / **33×** (`70_7_7`) / **27×** (`70_7_1`) / **10×** (`70_2_2`) / **144×** batch Core ML INT8 (FluidAudio) | ~600 MB INT8 Core ML / 731 MB GGUF Q8 | **250–380 MiB** Core ML `[unverified on M1 Pro]` | **Buffered** (`70_2_2` / `70_7_1` / `70_7_7` / `70_13_13`) | Rust decoder shadow-trie (+ staged rescore) | NVIDIA OML / FI tag `CC-BY-4.0` |
| **Nemotron 3.5 ASR Multilingual 0.6B** (`nvidia/nemotron-3.5-asr-streaming-0.6b`) | 0.6B | 7.91% FLEURS `en_us` @ 1.12s (8.89% FI Core ML `latin` @ 1.12s) | **11.46%** @ 1.12s / **11.97%** @ 560ms (FLEURS `nl-NL`, LangID) | **103–147×** (`latin/` 1.12–2.24s) / **71–80×** (`multilingual/` 1.12–2.24s, 23× @ 560ms) Core ML LAYERPOS (FluidAudio) `[unverified on M1 Pro]` | ~430–560 MB mixed INT8/6-bit Core ML `[est.]` | **240–360 MiB** ANE `[unverified on M1 Pro]` | **Cache-aware** (`[56, R]`, `R ∈ {0,1,3,6,13}`: 80–1120 ms; FI Core ML: 560–4480 ms) | Rust decoder shadow-trie (same engine path as EN) | OpenMDW-1.1 |
| **Parakeet Ultra** (`moondream/parakeet-ultra`) | 0.6B | 5.80% (7-set bf16) / 2.13% LS clean Core ML INT8 | **5.46%** (bf16) / **6.70%** (GGUF Q8, Hex) | **126.7×** Core ML INT8 ANE (FluidAudio) | **595 MB** encoder INT8 + ~35 MB dec/joint | **250–380 MiB** ANE `[unverified on M1 Pro]` | **None** (15 s offline / pause-segmented) | Rust decoder shadow-trie (+ staged rescore) | **CC-BY-4.0** |
| **Parakeet TDT 0.6B v3** (`nvidia/parakeet-tdt-0.6b-v3`) | 0.6B | 6.51% (9-set) / 6.26% (7-set) / 2.27% LS clean Core ML | 6.18% (bf16) / 7.66% (GGUF Q8) | 128.6× Core ML INT8 ANE | ~600 MB Core ML INT8 | **250–380 MiB** ANE `[unverified on M1 Pro]` | **None** (15 s window) | Rust decoder shadow-trie | **CC-BY-4.0** |
| **Whisper large-v3-turbo** (`openai/whisper-large-v3-turbo`) | 809M | 8.39% (9-set) / 4.38% FLEURS | **5.98%** (GGUF Q8) | 19–36× M4 Max Metal; 12–25× M1 Pro `[unverified]` | 886 MB GGUF Q8 / 574 MB Q5_0 | 400–850 MiB (worker) `[unverified]` | **None** (30 s autoregressive) | Prompt (≤ 220 chars) | **MIT** |
| **Moonshine v2 Streaming** (Small 140M / Medium 266M) | 140M / 266M | 7.84% / 6.65% (8-set, 80 ms) | EN only | 129× / 87× Metal (64× / 47× CPU) | 199 MB / 296 MB GGUF Q8 | 200–400 MiB (worker) | Sliding window (81.9 s cap) | None | **MIT** |
| **Qwen3-ASR (0.6B / 1.7B)** (`Qwen/Qwen3-ASR-*`) | 0.8B / 2.0B | 6.60% / 5.75% (9-set) | Supported (52 langs) | 75× / 45× M4 Max Metal; 15–30× M1 Pro `[unverified]` | 850 MB / 2.0 GB GGUF Q8 | 450 MiB / 1.4 GiB (worker) `[unverified]` | Offline in GGUF | Prompt (≤ 220 chars) | **Apache-2.0** |
| **Cohere Transcribe** (`CohereLabs/cohere-transcribe-03-2026`) | 2.0B | 6.26% (9-set) | ~5.8–8.1% (14 langs) | 77× M4 Max Metal | 2.41 GB GGUF Q8 | 1.5–2.8 GiB (worker) `[unverified]` | **None** | None | **Apache-2.0** |
| **Granite Speech 5.0** (2B / 470M TurboCTC) | 2.3B / 470M | 5.06% (2B) / 6.84% (TurboCTC) | No Dutch | Labs GGUF/ONNX | Safetensors / early GGUF | 1.5–2.5 GiB / 300 MiB (worker) `[unverified]` | **None** | 2B keyword bias | **Apache-2.0** |
| **Apple `SpeechAnalyzer`** (`SpeechTranscriber`, macOS 26+) | OS-managed | ~2.12% LS clean (M2 Pro) | Probe `nl-BE`/`nl-NL` in S7 | 40–70× RT; ~2% CPU (Hex) `[unverified on M1 Pro]` | **0 MB** app disk (OS asset) | **~0 MiB** app RAM (OS daemon billed separately) | **Yes** (`AsyncStream`) | SDK exposes `SpeechAnalyzer.setContext` / `AnalysisContext.contextualStrings` — probe actual effect in S7 | Apple OS |

### 1.4 Model Roles (Spike-Gated)

1. **Default Daily English Engine (Decided by Spikes S1–S4):** Head-to-head shootout between **Nemotron Speech Streaming EN 0.6B** (`encoder-v2` on Day 1; custom `tools/convert/` export in S3 for trained `160 ms` Sprint + terminal buckets + `MLState` if warranted) and **Parakeet Unified EN 0.6B** (`70_2_2` / `70_7_1` / `70_7_7` / `70_13_13`, which already ships strong Day-1 Core ML throughput without waiting on S3). Passing candidates must clear NER/CWER and 0-clipped-ending floors, **plus the R2b punctuation floors** (capability `full`; on the S2a spoken-list slice: enumeration comma recall ≥ 80%, explicit-list hit rate ≥ 8/10, false lists 0/15, all initial; [12](12-spikes.md)), because commas and list boundaries come only from the model, then win strictly on **(1) observed release-to-text latency, (2) footprint & SoC energy, (3) remaining accuracy**.
2. **Belgian Dutch (`nl-BE`) & Multilingual Alternate (decided by S1–S2, deferred until after M6b, ADR-032):** Head-to-head shootout between **Nemotron 3.5 ASR Streaming Multilingual 0.6B** (reuses the exact cache-aware streaming engine path as Nemotron EN, offering low-latency streaming Dutch if `nl-BE` accuracy clears the floor) and **Parakeet Ultra** (`FluidInference/parakeet-ultra-coreml`, `CC-BY-4.0`, substantially stronger published FLEURS `nl` accuracy at 5.46% bf16, running pause-segmented offline on ANE; fallback `parakeet-tdt-0.6b-v3-coreml`). Labs also supports Whisper large-v3-turbo and Qwen3-ASR 1.7B via `parliq-worker` (`backend-transcribe-cpp`). **S1 on the M1 Pro (2026-11-26):** Nemotron 3.5's 1120 ms Core ML encoders get no ANE speedup on the 1st-gen ANE (RTFx ~4.6, CPU-bound); only the 2240 ms export places, and that isn't a trained operating point. Parakeet Ultra passes. So on the baseline machine Ultra is the Dutch candidate unless a 1120 ms Nemotron 3.5 export that places on the M1 ANE appears (ADR-039).
3. **Optional OS-Managed Engine (Post-MVP Labs / v2):** **Apple `SpeechAnalyzer`** behind optional feature `backend-apple-speech`, explicitly deferred past v1 MVP. **No Swift (R2b):** it's built only if S7 finds a Rust-callable path (objc2 bindings) to `SpeechAnalyzer` without a Swift shim `[unverified]`; otherwise `backend-apple-speech` is dropped. If such a path exists, S7 probes `nl-BE` locale support, `AnalysisContext.contextualStrings` effectiveness, Speech TCC prompt requirements, and combined app + OS daemon memory.

---

## 2. Core Traits & Types (`parliq-engine`)

### 2.1 Shared Core Types (Owned by `02-architecture.md`)

All shared domain types are defined **once** in `parliq-core` and owned by [02-architecture.md](02-architecture.md) §"Core types" — never redefined here:
- `TakeId`, `DumpId`, `TrackId`, `SampleIndex(pub u64)`, `ReleaseFence`, `AudioFrame<'a>` (`DropFence` removed in R2)
- `Alternate { text, log_prob }`, `WordFlags` (incl. `DURATION_ANOMALY`), `WordToken { text, byte_range: Option<Range<u32>>, samples: Option<Range<SampleIndex>>, confidence: Option<f32>, alternates: SmallVec<[Alternate; 2]>, flags: WordFlags, speaker: Option<u16> }`
- `Transcript { text, words, language: Option<String>, audio_end: SampleIndex, fallback_reason: Option<FallbackReason>, stats: InferenceStats }`
- `FallbackReason`, `InferenceStats`

Every backend populates `byte_range` (in **raw** `Transcript.text` UTF-8 byte coordinates), `samples`, `confidence`, `alternates`, and `Transcript.language` only when its qualified adapter genuinely produces them; unavailable fields are set to `None` / empty (never fabricated). **Adapters must strip backend special tokens** (`<|…|>`, `<unk>`, timestamp tokens, and language-ID prompt tokens) before building `Transcript.text` so [07-cleanup-guards.md](07-cleanup-guards.md) S0 never has to touch literal text. `speaker` is always `None` in v1 (v2 diarization uses versioned `SpeakerAssignment` per [11-v2-extensions.md](11-v2-extensions.md)).

### 2.2 Engine Traits (`parliq-engine`)

Immutable model weights (`dyn SpeechEngine`) are strictly separated from mutable per-take state (`Box<dyn EngineSession>`).

**Engine-thread confinement (R2b).** Native inference objects (`Retained<MLModel>`, `MLState`, ORT sessions, ggml contexts) are created, used and dropped **only on the engine thread**. objc2-core-ml doesn't mark `MLModel` `Send`/`Sync`, so `SpeechEngine` and `EngineSession` carry **no** `Send`/`Sync` bound. Every other thread (coordinator, scheduler, worker bridge) holds an `EngineHandle`: a `Send + Clone` command handle that posts `EngineCmd` messages (`Begin`, `Push`, `Finalize`, `Cancel`, `Prewarm`, `Unload`) over a bounded queue to the engine thread and receives results as owned values (`Transcript`, `StreamUpdate`, `FirstWordTiming`, errors). Audio frames cross as owned or pool-leased buffers, never borrowed slices.

```rust
// crates/parliq-engine/src/traits.rs
use std::rc::Rc;
use parliq_core::{
    AudioFrame, FallbackReason, InferenceStats, ReleaseFence, SampleIndex, Transcript,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamingMode {
    None,       // Offline / pause-segmented (Parakeet Ultra, Whisper)
    Buffered,   // Sliding [L, C, R] window (Parakeet Unified)
    CacheAware, // Stateful encoder caches (Nemotron EN / Nemotron 3.5 Multilingual)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VocabularySupport {
    None,
    Prompt { max_chars: usize }, // Whisper, Qwen3-ASR
    DecoderBias,                 // Rust TDT/RNN-T shadow-trie (+ staged acoustic rescore)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum InferencePriority {
    LabsBench = 0,        // QOS_CLASS_BACKGROUND (or USER_INTERACTIVE in explicit idle timing mode)
    BatchFile = 1,        // QOS_CLASS_UTILITY (v2)
    LiveMeetingDraft = 2, // QOS_CLASS_USER_INITIATED (v2)
    Dictation = 3,        // QOS_CLASS_USER_INTERACTIVE — always wins
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamCadence {
    /// Energy-optimal streaming cadence (independent of HUD RT toggle).
    Cruise,
    /// Low-latency cadence near pause onset / expected release (S3-gated on Nemotron).
    Sprint,
    /// Silence after trailing flush: hold state, 0 ANE dispatches (S4-gated).
    PausedDtx,
}

#[derive(Clone, Debug)]
pub struct EngineCapabilities {
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: &'static str, // e.g. "coreml-nemotron-en-v2", "coreml-parakeet-unified"
    pub backend: &'static str,    // "coreml-ane" | "apple-speech" | "transcribe-cpp" | "ort"
    pub streaming: StreamingMode,
    pub languages: Vec<String>,
    pub auto_language_detect: bool,
    pub vocabulary: VocabularySupport,
    pub emits_token_confidence: bool,
    pub emits_alternates: bool,
    pub emits_word_timestamps: bool,
    pub supports_cadence_switch: bool, // True only when S3-verified or supported by adapter
    pub concurrent_sessions: usize,    // Qualified per adapter (never assumed without measurement)
    pub punctuation: PunctuationSupport, // R2b: daily EN engine must be Full
    pub lead_in_ms: u32,               // From the frozen manifest; zeros, identical on every path
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PunctuationSupport {
    None,     // no punctuation at all
    Terminal, // sentence-final marks only
    Full,     // commas and sentence marks; required for the daily EN engine (S2b floors)
}

#[derive(Clone, Debug, Default)]
pub struct BiasContext {
    pub language: Option<String>, // None => auto-detect or model default
    pub terms: Vec<BiasTerm>,     // Manual vocab + optional Labs AX screen terms
    pub boost_nats: f32,          // 0.0=Off, 2.0=Light, 2.5=Normal (default), 4.0=Strong
}

#[derive(Clone, Debug)]
pub struct BiasTerm {
    pub term_id: u32,
    pub canonical: String,
    pub sounds_like: Vec<String>,
    pub weight_scale: f32, // 1.0 manual vocab; 0.7 transient AX screen terms
}

/// Lossy display-only preview emitted when HUD realtime text is subscribed.
/// Ranges are stable previews, not immutable text; `finalize()` owns the final Transcript.
#[derive(Clone, Debug)]
pub struct StreamUpdate {
    pub stable_preview: String,
    pub tentative_preview: String,
    pub stable_through: SampleIndex,
}

// Lives on the engine thread only (no Send/Sync bound); other threads use EngineHandle.
pub trait SpeechEngine {
    fn capabilities(&self) -> &EngineCapabilities;

    /// Warm ANE compute plans & page-in weights without passing vocabulary prompts.
    fn prewarm(&self) -> Result<(), EngineError>;

    /// Offline whole-clip transcription (used for offline models and scheduler-owned replay fallback).
    fn transcribe_batch(
        &self,
        samples_16k: &[f32],
        bias: &BiasContext,
        priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError>;

    /// Create a stateful per-take session. Offline engines buffer audio and decode on `finalize()`.
    fn begin_session(
        self: Rc<Self>,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError>;
}

pub trait EngineSession {
    /// Called once, before the first `push`. The session generates `capabilities().lead_in_ms` of
    /// digital zeros itself (03 "Encoder lead-in"), so live, batch, recovery, re-run, worker and
    /// Labs paths feed identical input. Lead-in primes encoder caches and the mel window; it is
    /// never part of the Take and never carries real pre-roll.
    fn push_lead_in(&mut self) -> Result<(), EngineError>;

    /// Push monotonic 16 kHz audio frames. Returns `Some(StreamUpdate)` only when
    /// preview text state changes (UI decides whether to display it; decoding is identical).
    fn push(&mut self, frames: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError>;

    /// Start of the first decoded word on the Take timeline (lead-in already removed), once
    /// known. The engine owner forwards it once as `FirstWordTiming` to the coordinator, which
    /// feeds 03's onset-clip rule (first word ≤ 160 ms after the first valid sample).
    /// Batch sessions return None: the coordinator derives timing from the returned Transcript,
    /// because `finalize` consumes the session. A daily worker sends the 02b `FirstWordTiming` frame.
    fn first_word_start(&self) -> Option<SampleIndex>;

    /// Hint cadence transition (Cruise / Sprint / PausedDtx). No-op when unsupported by adapter.
    fn set_cadence(&mut self, cadence: StreamCadence);

    /// Flush remaining audio through `fence.fence_sample`, run terminal graph + optional rescore,
    /// and emit the final `Transcript`.
    fn finalize(self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError>;

    /// Abort cooperatively at call boundaries and release per-take state/scratch immediately.
    fn cancel(self: Box<Self>);
}
```

**Encoder lead-in (R2, made deterministic in R2b).** Models trained on segmented utterances can drop a first word that starts on the very first frame. Every session therefore primes itself with `lead_in_ms` of digital zeros through `push_lead_in` before live audio, and `transcribe_batch` prepends the same zeros internally. Real pre-roll is never used as lead-in; it's already inside the Take from `SampleIndex(0)`. Because the lead-in is generated from the frozen manifest, the worker protocol and crash recovery need no extra prefix data, and worker sample coordinates stay unsigned. Rules:
- **Offset correction.** Word `samples` ranges are produced on the lead-in-extended timeline and shifted back by `lead_in_ms × 16` samples. A word is dropped and counted (`lead_in_words_dropped`, trace only) only when the encoder chunk of its last frame saw nothing but lead-in zeros (`FrameMap::chunk_frames`; `1` for frame-local output). A word straddling `SampleIndex(0)` is kept with its start clamped to 0. Cache-aware Nemotron sees up to 13 frames ahead inside a chunk and emits a take's first token one or two frames *before* the onset, on a lead-in frame; the old "ends at or before 0" rule dropped it (M2 finding, ADR on the chunk-aware lead-in rule). Such a word is kept with `samples: None`: its frames don't say where in the chunk it starts, and a range at 0 would trip 03's `EarlyFirstWord` on speech that began ~0.3 s in.
- **Adapters.** For Nemotron cache-aware streaming, the lead-in is pushed as ordinary chunks at the current cadence. Encoder frames covering only lead-in are decoded like any other frames. For offline adapters it's a prefix of the batch buffer.
- **Parity.** A fixture runs one Take through live streaming, crash recovery, History re-run and the worker, and asserts identical front-end frames, the same retained first token and the same timestamp map (03 acceptance test 6c).
- **Proof.** S2b and S4 score first-word recall on the live rapid-start presses (03 acceptance test 6) with and without lead-in. The default length (**initial** 160 ms) is tuned there `[unverified]`, and a model whose first-word recall doesn't improve may set `lead_in_ms = 0` in its manifest.

### 2.3 Central `InferenceScheduler` & Priority Preemption

One `InferenceScheduler` inside `parliq` owns the active `ResidencyController`, engine lease, and worker admission policy:
- **`Dictation` (`QOS_CLASS_USER_INTERACTIVE`) always wins.** On physical key-down:
  1. Immediately halt new bench/background work-unit admission.
  2. Send `WorkerCmd::Pause` to any running `parliq-worker` bench job (cooperative yield at the next chunk/take boundary; see §5.1 for hard-stop handling of non-preemptible predictions).
  3. Start capture and the daily model independently without waiting on bench teardown.
- **No mid-call interruption claims:** Core ML and third-party native prediction calls are non-preemptible inside a single invocation. Cancellation and preemption are cooperative at call boundaries, backed by OS process control (`SIGSTOP` / `SIGKILL`) for `parliq-worker` when a bench call overruns its pause deadline.
- **Ordered dictation & fallback ownership:** The scheduler owns output deadlines and bounded fallback replays (max 1 whole-clip replay per Take, [05-streaming.md](05-streaming.md) §7). Multiple back-to-back dictation takes enqueue in FIFO order on the engine thread without blocking the hotkey tap or audio capture.

---

## 3. Core ML ANE Backend (`parliq-coreml`)

### 3.1 `objc2-core-ml` Directly in Rust

Parliq drives Core ML directly from Rust via `objc2-core-ml` (`0.3.x`), `objc2-foundation`, and `block2`:
- **Zero Swift toolchain in the daily build:** `cargo build` compiles the daily path with zero `swiftc` or `libswiftCore`.
- **Zero Metal policy:** Every `MLModelConfiguration` sets `MLComputeUnits::CPUAndNeuralEngine` (never `MLComputeUnits::All`, which allows silent Metal GPU routing).
- **Mandatory `autoreleasepool`:** Every `predictionFromFeatures:usingState:error:` and `predictionFromFeatures:options:error:` call runs inside `objc2::rc::autoreleasepool(|_| { ... })` so autoreleased `MLFeatureProvider` and `MLMultiArray` objects never accumulate across long takes.
- **Zero-copy `MLMultiArray` pooling:** Per-session input/output buffers are pre-allocated once (aligned `Float16` / `Float32` `MLMultiArray`s) and written in-place after validating shape and strides.
- **SDK 27 escape hatch:** If macOS 27 introduces a Core ML selector absent from `objc2-core-ml`, wrap only that selector via `objc2::msg_send!` or a `≤ 150`-LOC ObjC `.m` shim compiled by `cc`.

### 3.2 Reproducibility & Pinned Adapter Contracts

Core ML `.mlmodelc` bundles and GGUF/ONNX weights cannot be executed reliably from tensor shape/header inspection alone. Day-1 ships **explicit, reference-parity adapters** for pinned model families. Every supported adapter records and validates its full mathematical contract in `manifest.json` before load, probes whether the bundle provides separate `decoder` + `joint` vs. fused `decoder_joint` vs. top-K `JointDecisionv3`, and advertises only the `EngineCapabilities` it genuinely supports.

| Contract Field | Nemotron EN (`encoder-v2` / S3 custom) | Nemotron 3.5 Multilingual (`latin` / `multilingual`) | Parakeet Unified EN (`70_2_2`..`70_13_13` / offline) | Parakeet Ultra (`parakeet-ultra-coreml`) |
|---|---|---|---|---|
| **Pinned Repo & SHA** | `FluidInference/nemotron-speech-streaming-en-0.6b-coreml` (`0651794847e5`) / `nvidia/nemotron-speech-streaming-en-0.6b` (`ebe59e5a8171`) | `FluidInference/Nemotron-3.5-ASR-Streaming-Multilingual-0.6b-CoreML` (`a70b9d1c3359`) / `nvidia/nemotron-3.5-asr-streaming-0.6b` (`ea30d66debe3740a`) | `FluidInference/parakeet-unified-en-0.6b-coreml` (`d32e972dd431`) | `FluidInference/parakeet-ultra-coreml` (`95eaa59a39d4`) |
| **Frontend (Mel)** | 16 kHz, `n_fft=512`, `win=400`, `hop=160`, Hann, `preemph=0.97`, 128 Slaney log-Mel, `log_guard=2^-24`, `dither=0.0`, `center=true` (pad `256` on chunk 0, stateful overlap thereafter), **no** whole-utterance norm | Same FastConformer 128-Mel streaming frontend (`pre_encode_cache=9`); verify exact centering/norm against `preprocessor.mlmodelc` in S1 | Same 128-Mel frontend; per-window normalization per exported tier (`70_*` vs offline 15 s) — golden-checked vs `Preprocessor.mlmodelc` | Same 128-Mel frontend with **per-utterance** feature mean/var norm (`mel [1,128,1501]`) — golden-checked vs `Preprocessor.mlmodelc` |
| **Encoder Inputs / Outputs & Axes** | `mel [1, 128, C+9]` (`C ∈ {8,16,56,112}`; Day-1 `encoder-v2`: `56/112`+9; the 2240 ms export is unused because it is not a trained operating point), `cache_channel [1,24,70,1024]`, `cache_time [1,24,1024,8]`, `cache_len [1]` → `enc [1,1024,T_enc]` + updated caches (or `MLState` in S3) | `mel [1, 128, C+9]` (`56/112/224/448`+9 in FI; trained `[56, R]` for `R ∈ {0,1,3,6,13}` upstream) + `prompt_id [1]` i32 (language ID, `nl-NL` = 16) + caches (`att_context [42,13]` in FI LAYERPOS: `cache_channel [1,24,42,1024]`, `cache_time [1,24,1024,8]`, `cache_len [1]`) → `enc [1,1024,T_enc]`; Day-1 file `encoder-v2/<tier>ms/encoder_v2.mlmodelc` (S1) | `70_13_13`: `mel [1,128,769] → enc [1,1024,97]`; `70_7_7`: `560 ms` step; offline: `mel [1,128,1501] → enc [1,1024,188]` | Fixed 15 s window `mel [1,128,1501] → enc [1,1024,188]` + valid length mask |
| **Dtypes & Valid-Length Mask** | FP16 activations / INT8 per-channel weights (`encoder-v2`); explicit `valid_len` mask on terminal buckets (S3) | FP16 activations / LAYERPOS mixed INT8 (first/last 3 layers) + 6-bit LUT (middle 18 layers) | FP16 or INT8 encoder; explicit chunk-valid slice `[L .. L+C)` | INT8 per-channel encoder; FP16 decoder/joint; explicit `audio_len` mask |
| **Decoder Interface** | RNN-T (`2×640` LSTM, `vocab=1024`, `blank=1024`, `durs=[]`); M1 default split `decoder.mlmodelc` + `joint.mlmodelc`; `AccelerateDecoderRunner` over `decoder.parliq-bin` token-parity verified (S2b, ADR-044) | RNN-T (`latin`: `vocab=2828`; `multilingual`: `vocab=13087`); Day-1 fused `decoder_joint.mlmodelc` or separate `decoder`/`joint` | RNN-T (`2×640` LSTM, `vocab=1024`, `blank=1024`, `durs=[]`); probe separate vs fused | TDT (`vocab=8192`, `blank=8192`, `durs=[0,1,2,3,4]`); Day-1 `Decoder.mlmodelc` + top-K 64 `JointDecisionv3.mlmodelc`, target `AccelerateDecoderRunner` |
| **Tokenizer & Reconstruction** | SentencePiece Unigram (`vocab.json`, `▁` U+2581 word boundary, NFKC disabled/exact piece bytes, no special lang tag) | SentencePiece Unigram (`latin` 2,828 or full 13,087), language prompt prefix + `strip_lang_tags=true` | SentencePiece Unigram (`vocab.json`, 1,024 pieces) | SentencePiece Unigram (`parakeet_v3_vocab.json`, 8,192 pieces) |

> **Cache Tensor Footprint Math:** For Nemotron EN, `cache_channel [1, 24, 70, 1024]` = `1,720,320` elements = **3.28 MiB** in FP16 (**6.56 MiB** for an explicit front+back ping-pong pair, or 6.56 MiB per buffer in FP32). `cache_time [1, 24, 1024, 8]` = `196,608` elements = **0.375 MiB** in FP16 (**0.75 MiB** per ping-pong pair).

```rust
pub enum EncoderState {
    /// S3-gated target (macOS 15+): in-place MLState (cross-function handoff verified in S3).
    MlState(Retained<MLState>),
    /// Day-1 FluidInference compatibility & S3 fallback (a): double-buffered explicit MLMultiArrays.
    ExplicitPingPong {
        front: NemotronCacheBuffers,
        back: NemotronCacheBuffers,
    },
}

pub struct NemotronCacheBuffers {
    /// Verified shape: [1, 24, 70, 1024] (3.28 MiB FP16 / 6.56 MiB FP32 per buffer)
    pub cache_channel: Retained<MLMultiArray>,
    /// Verified shape: [1, 24, 1024, 8] (0.375 MiB FP16 / 0.75 MiB FP32 per buffer)
    pub cache_time: Retained<MLMultiArray>,
    /// Verified shape: [1] (scalar fill count, i32)
    pub cache_len: Retained<MLMultiArray>,
}
```

### 3.3 `MLComputePlan` Preferred-Placement Diagnostic

Silent CPU fallback on M1 Pro's 1st-gen ANE destroys both latency and energy. At model import / first load (and inside `tools/convert/`), Parliq inspects `MLComputePlan::loadContentsOfURL_configuration_completionHandler` and computes the fraction of Conformer encoder ops whose **preferred** device is `MLNeuralEngineComputeDevice`:
- **Important semantic rule:** `MLComputePlan` reports Core ML's **preferred placement**, *not* proof of actual runtime execution on ANE. Every qualification gate (Spikes S1, S3) pairs `MLComputePlan` (`≥ 95%` preferred ANE ops for custom exports, `≥ 90%` for Day-1 FluidInference bundles, `0` GPU preferred ops) with real prediction latency measurements and Instruments Neural Engine / `vmmap` verification.
- **What the `vmmap` check means (ADR-035):** **0 B inference Metal**, i.e. no growth of `IOAccelerator` / `AGX` / `Metal` regions over the pre-load baseline. `IOSurface` is not a GPU signal: Core ML backs `MLMultiArray` and ANE I/O with IOSurfaces even with `CPUOnly` units, so S1 records it per adapter (4–36 MiB on mini-m4) inside `phys_footprint` instead of requiring 0 B.
- **S1 measurements (mini-m4 M4, preliminary, not a gate; `bench/spikes/s1.md`):** every Day-1 encoder prefers the ANE for 96.6–99.5% of ops (99.3–100% cost-weighted) with 0 GPU ops. The ~0.6B encoder weights are billed to `ri_neural_footprint` (545–607 MiB), while `phys_footprint` stays 14–75 MiB after load and 20–118 MiB after 100 predictions (10 §1.1 reports the two separately). **Correction (ADR-047):** that billing holds only for a shell-launched process. In the agent, launched through LaunchServices, the same ANE share (571.5 MiB for Nemotron EN) is billed *into* `phys_footprint`, and `ri_neural_footprint` reads 0. Every Day-1 decoder/joint bundle (`decoder_joint`, `Decoder`, `JointDecisionv3`, `joint_decision_single_step`) and every preprocessor prefers the **CPU** (100% of ops), at roughly 120–540 µs per Core ML call: the measured case for `AccelerateDecoderRunner` (§4.1).
- **Recorded telemetry:** Saved into `receipt.verified.json` (`preferred_ane_op_pct`, `preferred_cpu_op_pct`, `preferred_gpu_op_pct`, `compute_plan_os_version`) and shown in Settings › Model and Labs scorecards.

### 3.4 Dev-Time Conversion Pipeline (`tools/convert/`, Spike S3-Gated)

Lives outside the Rust workspace (`Python 3.11+`, `torch`, `nemo_toolkit[asr]`, `coremltools >= 8.2`, `xcrun coremlcompiler`):

```text
Upstream Checkpoint (nvidia/nemotron-speech-streaming-en-0.6b, sha ebe59e5a8171)
 ├── 1. Mel params + golden mel_ref.npy -> manifest.json (portable Rust mel; optional `vDSP` `MelKernel` in `parliq-coreml`)
 ├── 2. SentencePiece tokenizer.model -> vocab.json (id, piece, score, special IDs)
 ├── 3. Prediction LSTM + Joint weights -> decoder.parliq-bin (decoder_bin.py, built for S2b; README)
 └── 4. Stateful Streaming Encoder (coremltools >= 8.2, min_deployment_target=macOS15)
        ├── Rewrite 3D (B,T,C) Linear/LayerNorm -> 4D (B,C,1,T) Conv2d(1x1) where ANE-faster
        ├── Trained operating points ONLY: att_context_size = [70, R], R in {0, 1, 6, 13}
        │     - step_cruise      (14 enc frames = 112 + 9 = 121 mel frames; R=13)
        │     - step_sprint      ( 2 enc frames =  16 + 9 =  25 mel frames; R=1)  [S3-gated]
        │     - step_terminal    (trained buckets {1, 2, 7, 14} enc frames = {8, 16, 56, 112} + 9 mel + valid_len)
        ├── State & function layout (S3-gated with fallback ladder):
        │     Primary: multi-function MLModel + shared MLState (verify RSS <= 1.1x & cross-function handoff)
        │     Fallback (a): ExplicitPingPong cache tensors (plain I/O, portable across functions)
        │     Fallback (b): single Core ML function with EnumeratedShapes over {1, 2, 7, 14} enc frames
        │     Fallback (c): fixed 560 ms (R=6) cadence + PausedDtx only (no mid-take switching)
        ├── Precision ladder (benchmarked on M1 Pro in Spike S3):
        │     (a) FP16 baseline (~1.2 GB)
        │     (b) INT8 linear symmetric weight-only per-channel (~564 MB)
        │     (c) LAYERPOS-style mixed INT8 (edge layers) / 6-bit K-means LUT (middle layers, ~380–460 MB)
        │     As built (ADR-104, mini-m4): `encoder_palettize.py` re-encodes FI's INT8 encoder-v2 as 6-bit
        │     LUTs with the feed-forward of layers 0–17 at 4 bits (374 MB, ANE share 369 MiB, WER within
        │     noise on LibriSpeech test-clean/test-other); 4-bit attention/conv or 4-bit FF everywhere lose accuracy
        ├── Compile: xcrun coremlcompiler compile Encoder.mlpackage out/
        └── Gate: MLComputePlan (>=95% preferred ANE) + real M1 Pro timing + PyTorch parity + mixed-cadence WER
```

**M1 Pro 1st-Gen ANE Rules:** Never use W8A8 activation quantization (triggers CPU fallback on M1 Pro's FP16-native ANE), unbounded `RangeDim`, `int64` scatter/gather, or > 4D transposes. Because each function in a Core ML multi-function package loads via `MLModelConfiguration.functionName` as its own `MLModel` and `newState` is bound per `MLModel`, S3 explicitly verifies cross-function `MLState` handoff, live resident weight sharing (`RSS ≤ 1.1×` single function), mixed-cadence accuracy, and `pad_and_drop_preencoded` alignment before enabling mid-take cadence switching.

---

## 4. Own Rust Decoder & Tokenizer (`parliq-decode`)

### 4.1 Pure Rust + Apple Accelerate (`cblas_sgemv`)

The encoder runs once per chunk on the ANE, whereas the RNN-T / TDT prediction network (2-layer LSTM, hidden 640, ~7M params) + joint network (~2M params) runs **sequentially one emitted token at a time** (30–250 steps per utterance). Calling Core ML `predictionFromFeatures` per token incurs per-call ObjC/Core ML runtime overhead (measured directly in Spike S1/S2 — not XPC), and top-K Core ML joints (like `JointDecisionv3`) hide full logits needed for entropy confidence and vocabulary biasing.

Executing the LSTM + joint matrix-vector products in Rust via Apple Accelerate **`cblas_sgemv`** (matrix-vector; one `sgemm` per encoder chunk for the joint's encoder projection) gives direct zero-copy access to raw logits:
- **Weights (`decoder.parliq-bin`, built):** `tools/convert/decoder_bin.py` reads the FP32 predictor and joint from the pinned upstream `model.safetensors` (SHA-256 checked), proves the name mapping and LSTM gate order against the S1 Core ML FP16 weights (bit-equal after the MIL `i,f,o,z` permutation), and writes a 37.1 MB FP32 pack. Format and provenance: `tools/convert/README.md`. Layer 0's input half is stored as a per-token table (`embed·W_ih0ᵀ + b`, 1025 × 2560, accumulated in float64), so a step reads 19.7 MB of LSTM weights instead of 26.2 MB.
- **Weight precision & memory accounting:** Apple Accelerate BLAS does not expose FP16 `gemv`. The FP32 pack costs **~38 MiB `phys_footprint`** over the Core ML split models (mini-m4, `bench/spikes/s2.json`), counted inside the Warm `≤ 380 MiB` budget when the Accelerate runner is in use. S2b measured the FP16 options: per-block `vImage` FP16→FP32 conversion plus `sgemv` is slower than FP32; a fused FP16 kernel (`fcvtl` + `fmla`) is ~1/3 faster than FP32 `sgemv` and would halve the pack, but needs inline asm while Rust's `f16` is unstable (ADR-044).
- **Zero-allocation loop:** All intermediate activations and logits live in buffers preallocated per runner and reused across steps; the encoder and predictor projections are cached while their input is bit-identical.
- **S2b result (mini-m4, preliminary):** on the S1 fixture the Accelerate and portable runners emit exactly the Core ML split decoder's tokens, match a float64 PyTorch golden to ~1e-6, and Accelerate decodes a 10 s take in ~96% of Core ML's time (slower predictor, much cheaper joint). The release path only pays the last chunk (~2 ms either way), so the Core ML split decoder stays the macOS default for now (ADR-044).

`parliq-decode` abstracts the single-step network behind `DecoderRunner`, cleanly separating immutable `DecoderSpec` from mutable `DecoderRunner`, `DecoderState`, and `DecoderScratch`:

```rust
pub struct DecoderSpec {
    pub blank_id: u32,
    pub vocab_size: usize,
    pub enc_dim: usize,
    pub pred_dim: usize,
    /// Empty for RNN-T; e.g. vec![0, 1, 2, 3, 4] for TDT.
    pub duration_bins: Vec<u8>,
}

pub struct DecoderScratch {
    pub logits_buf: Vec<f32>,
}

pub trait DecoderRunner {
    fn spec(&self) -> &DecoderSpec;

    /// Advance 2-layer LSTM prediction network by one non-blank token,
    /// writing output directly into caller-owned `pred_out`.
    fn step_predictor(
        &mut self,
        token_id: u32,
        state: &mut LstmState,
        pred_out: &mut [f32],
    ) -> Result<(), DecodeError>;

    /// Compute joint logits (vocab + blank [+ duration bins]) for one encoder frame `enc_t`
    /// and current predictor output `pred_out`.
    fn step_joint(
        &mut self,
        enc_t: &[f32],
        pred_out: &[f32],
        logits_out: &mut [f32],
    ) -> Result<(), DecodeError>;

    /// Hint before a chunk's frames are decoded, so a runner can batch per-frame work
    /// (the pack runners project the whole chunk with one `sgemm`). Default: no-op.
    fn begin_chunk(&mut self, enc_frames: &[f32], t_len: usize) -> Result<(), DecodeError> {
        Ok(())
    }
}
```

Implementations:
1. **`AccelerateDecoderRunner` (`parliq-coreml`, built; macOS target daily path, ADR-044):** `parliq_decode::NetRunner` over `decoder.parliq-bin` with Accelerate kernels (`cblas_sgemv`, `cblas_sgemm`, vForce/vDSP activations). `NemotronEngine::load_with(.., DecoderKind::Accelerate)` selects it.
2. **`CpuDecoderRunner` (`parliq-decode`, built):** the same `NetRunner` with plain-Rust kernels; the portable reference and the Windows/Linux decoder.
3. **`CoreMlStepRunner` (Day-1 bootstrap, current macOS default):** A Core ML export with separate predictor and full-logit joint calls (`decoder.mlmodelc` + `joint.mlmodelc`) can implement `DecoderRunner`. A fused or decision-only export (`decoder_joint.mlmodelc` / `JointDecisionv3.mlmodelc`) uses its own adapter over the verified token, duration and recurrent-state contract. It doesn't enter the full-logit loop or synthesize logits. Unavailable confidence, alternatives and biasing stay absent (`None`). S1 qualifies the matching path against reference fixtures.

### 4.2 TDT / RNN-T Decoder Algorithm (Compile-Verified Rust)

```rust
pub fn decode_transducer_chunk(
    runner: &mut dyn DecoderRunner,
    spec: &DecoderSpec,
    tokenizer: &Tokenizer,
    enc_frames: &[f32],     // [t_len, spec.enc_dim] row-major
    t_len: usize,
    base_enc_frame: u32,    // Encoded-frame cursor (mapped via frame_time_map to SampleIndex)
    state: &mut DecoderState,
    scratch: &mut DecoderScratch,
    bias_trie: Option<&ShadowTrie>,
    out_tokens: &mut Vec<DecodedPiece>,
) -> Result<(), DecodeError> {
    const MAX_SYMBOLS_PER_STEP: usize = 10;
    let blank = spec.blank_id;
    let vocab = spec.vocab_size;
    let durs = spec.duration_bins.as_slice(); // Immutable borrow of `spec`, disjoint from `runner`

    let mut t: usize = state.carry_frame_skip; // TDT jump that crossed previous chunk boundary
    while t < t_len {
        let enc_t = &enc_frames[t * spec.enc_dim..(t + 1) * spec.enc_dim];
        let mut emitted_at_t = 0usize;
        let mut frame_advanced = false;

        while emitted_at_t < MAX_SYMBOLS_PER_STEP {
            runner.step_joint(enc_t, &state.pred_out, &mut scratch.logits_buf)?;
            let token_logits = &scratch.logits_buf[..=vocab]; // 0..vocab + blank

            // 1. Normalized entropy H_t and top-2 margin in one linear pass (< 5 us)
            let (best_tok, best_lp, second_tok, second_lp, norm_entropy) =
                log_softmax_stats(token_logits);

            // 2. Duration jump for TDT (RNN-T: 0 on non-blank, 1 on blank)
            let dur_jump: usize = if durs.is_empty() {
                if best_tok == blank { 1 } else { 0 }
            } else {
                let dur_logits = &scratch.logits_buf[(vocab + 1)..];
                let d_idx = argmax(dur_logits);
                durs[d_idx] as usize
            };

            if best_tok == blank {
                t += dur_jump.max(1); // Never stall on blank
                frame_advanced = true;
                break;
            }

            // 3. Emit token; optionally record word-start checkpoint for staged rescoring
            if tokenizer.is_word_start(best_tok) {
                state.save_word_checkpoint(base_enc_frame + t as u32);
            }

            // 4. Optional offline shadow-trie branching at word boundaries (§8.1)
            // `scratch.logits_buf` is disjoint from `state`, so both borrows are valid.
            if let Some(trie) = bias_trie {
                state.advance_shadow_hypotheses(runner, trie, enc_t, token_logits, t)?;
            }

            out_tokens.push(DecodedPiece {
                id: best_tok,
                start_frame: base_enc_frame + t as u32,
                frame_span: dur_jump.max(1) as u16,
                log_prob: best_lp,
                normalized_entropy: norm_entropy,
                top2_margin: best_lp - second_lp,
                alt_token: (second_tok != blank).then_some((second_tok, second_lp)),
                duration_anomaly: !durs.is_empty()
                    && dur_jump >= 3
                    && tokenizer.piece_len(best_tok) <= 2,
            });

            // 5. Advance LSTM predictor into caller-owned `state.pred_out`
            runner.step_predictor(best_tok, &mut state.lstm_state, &mut state.pred_out)?;
            emitted_at_t += 1;

            if dur_jump > 0 {
                t += dur_jump;
                frame_advanced = true;
                break;
            }
        }
        // Only force a 1-frame advance if the cap was hit without already advancing `t`.
        if !frame_advanced {
            t += 1;
        }
    }
    state.carry_frame_skip = t.saturating_sub(t_len);
    Ok(())
}
```

**Mandatory decoder unit tests:** Golden tests cover zero-duration TDT emission, blank advance, exact `MAX_SYMBOLS_PER_STEP` cap with `dur_jump == 0` vs `dur_jump > 0` (verifying `t` advances exactly once), and cross-chunk `carry_frame_skip`.

**Staged / Labs-only decoders:** CTC greedy collapse + prefix beam search (`beam = 8`, for future CTC models such as Granite 5.0 TurboCTC) is deferred out of the v1 daily path and compiled only when Labs CTC support is added.

### 4.3 Pure-Rust Tokenizer (`parliq-decode::tokenizer`)

Zero C++ `sentencepiece` dependency:
- **Loaders:** Reads manifest-pinned `vocab.json` / `tokenizer.json` (`id -> {piece, score}`) or `tokenizer.model` via an ~80-LOC zero-dep protobuf wire parser for `ModelProto`. Strips all backend special tokens (`<|…|>`, `<unk>`, timestamp tokens, and language-ID prompt tokens with `strip_lang_tags=true` on Nemotron 3.5) before building `Transcript.text` (`07` S0 leaves literal text untouched).
- **Decode:** Reconstructs UTF-8 words from `▁` (`U+2581`) boundaries, populates `Transcript.language` when known (else `None`), records exact `WordToken.byte_range: Some(start..end)` in **raw** `Transcript.text` UTF-8 byte coordinates (so `parliq-clean` maps offsets directly through S0 without heuristic string search), maps `(start_frame, frame_span)` through `frame_time_map` ([05-streaming.md](05-streaming.md) §4.2) into optional frame-derived `WordToken.samples: Option<Range<SampleIndex>>` (clamped to `fence.fence_sample`, explicitly distinguished from acoustic forced-aligned word boundaries), and computes `confidence: Option<f32>` + `flags` (`WordFlags::DURATION_ANOMALY`, `WordFlags::FRAME_DERIVED`).
- **Encode (for vocabulary biasing):** Pure-Rust Viterbi Unigram DP (~10 µs per phrase over 1,024–13,087 pieces) encoding terms in multiple surface casings (`"t3code"`, `"T3Code"`, `"t3 code"`) to build the shadow trie. BPE merge encoding (for Whisper/Qwen prompt tools) is staged behind Labs features.

---

## 5. Optional Backends, Separate Worker & Per-OS Daily Engines

**Per-OS daily engine (R2).** The engine traits in §2 are platform-free. The executable injects which backend is daily:

| OS | Daily engine (in `parliq`) | Execution | Worker-only (Labs) | Milestone |
|---|---|---|---|---|
| macOS | `parliq-coreml` in-process for `coreml-nemotron-en-v2`; every other daily model in the **daily worker** (§5.2) | ANE (+CPU); Metal or CPU in the worker | `backend-ort` (M5), `backend-transcribe-cpp` (ADR-108 "daily worker"); `backend-whisper-cpp` later | M0–M6 |
| Windows | `parliq-ort` | DirectML EP, CPU EP fallback | `backend-transcribe-cpp` (Vulkan/CPU) | M7 |
| Linux | `parliq-ort` | CUDA EP where present, CPU EP otherwise | `backend-transcribe-cpp` (Vulkan/CPU) | M8 |

- **`parliq-ort` reuses our pipeline.** It runs only the encoder, prediction-network and joint graphs of Parakeet/Nemotron ONNX exports. The mel front end, tokenizer, TDT/RNN-T decoder (§4), vocabulary shadow-trie (§8.1) and `EngineSession` streaming orchestration ([05](05-streaming.md)) are the same Rust code as on macOS. Its adapter contract mirrors §3.2: pinned export SHA, tensor names/shapes, cache tensors and `valid_len`.
- **Streaming over ORT** needs cache-aware exports with explicit cache-tensor inputs and outputs at the trained operating points. Whether suitable exports exist (or our `tools/convert/` can emit them) is port spike **P1** ([12](12-spikes.md)) `[unverified]`.
- **P1 outcome order (R2b, follows 12):** (1) ORT streaming, if a cache-aware or buffered-window export qualifies; (2) **whole-take ORT CPU** batch (M1-style) only if **neither** a cache-tensor **nor** a buffered-window contract qualifies (a qualified buffered-window export counts as streaming, same rule as 12 §P1); (3) `transcribe.cpp` (ggml, Vulkan or CPU, as Hex ships on Windows/Linux) **only if ORT fails entirely**, and then in a **daily worker process**, so the agent links no C++ runtime. `transcribe.cpp` is also the Labs comparator on every OS.
- **Per-adapter qualification.** Each ORT adapter's streaming contract is qualified separately, per execution provider: buffered-window vs cache-tensor mode, accepted input lengths, cache reset and update between chunks and Takes, tail flush at the fence, and token and timestamp parity against the reference decoder.
- **DirectML session rules.** DirectML sessions run with sequential execution mode, memory patterns disabled, and `Run` calls serialized per session (one engine thread owns each session). GPU end-to-end timings (DirectML, CUDA) include host↔device transfers, not just kernel time.
- **Footprint.** The ORT dylib adds roughly 20–60 MB on disk and in the resident image `[unverified]`. On Windows/Linux this is accepted, and those budgets are set at M7/M8 from measurements ([10](10-performance.md)). The macOS rule below is unchanged.
- **GPU choice** (desk-1: RTX 3060 on the dual-boot drive; the VM has no GPU unless one is passed through): DirectML may lose to the CPU EP on small models, iGPUs or weak dGPUs. P1 times both once, like Hex's Auto device choice, and remembers the faster one per driver.
- **As built on desk-1 (M8 groundwork, Linux, ADR-093..096).** Numbers: `cargo xtask perf ort-stream --arms all --passes 3` at e82f17e, [`bench/perf/desk-1/2026-11-27-ort-stream.md`](../../../bench/perf/desk-1/2026-11-27-ort-stream.md). Functional, not budget-eligible: harness key edges, a fixture-playing 48 kHz mic through the real capture owner, delivery into an in-memory target (10 §3.1d).
  - **Execution providers.** `OrtOptions::provider` is `Cpu` (default) or `Cuda { device }`. CUDA needs `parliq-ort`'s `cuda` feature (ort then fetches its pinned CUDA 13 build of ORT 1.31) and, at run time, the CUDA 13 runtime (cudart, cuBLAS/cuBLASLt, cuRAND) and cuDNN 9. Registration fails loudly (`error_on_failure`), so nothing labelled CUDA ever ran on the CPU; a `cuda` build without the libraries still runs the CPU EP. CUDA sessions use sequential execution and `SameAsRequested` arena growth. The predictor and joint stay on the CPU EP (`step_on_provider` moves them; it saves 0.4 ms p50 for +140 MiB VRAM).
  - **The INT8 export is CPU-only.** Under CUDA its quantize and integer-matmul nodes stay on the CPU EP: 1,310 of 4,672 encoder nodes, with 1,088 host→device and 496 device→host copies per run (`examples/ort_placement.rs`). The same sherpa-onnx export unquantized, `nemotron-en-ort-1120ms-fp32` (pinned at `d75ac0f`, 2.4 GB of external weights), places 1,957 nodes on CUDA and 769 on the CPU EP with only 8 copies in total, so the CPU nodes don't sit between CUDA kernels. So the CUDA arm runs FP32 and the CPU arm INT8; CUDA INT8 and CPU FP32 are each worse than the matching arm on every row.
  - **Release and streaming (p50 / p95, all takes, 3 passes × 7 takes of 1–69 s).** Key-up → transcript: CPU INT8 89.1 / 97.2 ms, CUDA FP32 39.9 / 42.1 ms. Of that, the harness's `I0` (next 10 ms block plus the 03 fence) is 20.1 ms on both, and fence → transcript (`I1`) is 68.9 / 77.0 vs 19.8 / 21.8 ms: release pays the last encoder chunk, 64.9 ms per 1120 ms chunk on 6 Zen 4 cores vs 22.7 ms on the 3060. It doesn't grow with take length (69 s take: 76.4 vs 39.8 ms p50). Realtime preview changes every 1,129 ms on both (one per chunk) and trails the audio by 101 / 161 ms (CPU) and 80.7 / 161 ms (CUDA), the 160 ms preview throttle included.
  - **First call.** Session create 1,604 ms (CPU INT8) vs 1,375 ms (CUDA FP32), then prewarm (one silent chunk through every graph) 77.4 vs 217 ms. The first take after prewarm is no slower than warm ones.
  - **Footprint.** Process RSS while Warm: 1,154 MiB (CPU INT8: ORT's prepacked weights, ADR-061) vs 1,117 MiB (CUDA FP32: 699 MiB anonymous, 348 MiB of mapped CUDA libraries), plus 2,542 MiB VRAM for CUDA. During takes the CPU EP uses 33.9 % of a core against 3.1 % with CUDA. Idle power: after GPU work the RTX 3060 sits in P2 (40.4 W device-wide over a 20 s Warm window, vs P8 at 10.7 W with the CPU arm) and drops back to P8 16.4–17.5 s later with the CUDA context still resident; over a 180 s Warm window it averages 14.3 W against an 11.7 W baseline ([`…-ort-stream-idle180s.md`](../../../bench/perf/desk-1/2026-11-27-ort-stream-idle180s.md)).
  - **Exit.** The engine thread must end before the process does (`EngineHandle::shutdown`, ADR-095): with it still alive, the CUDA EP's per-thread state is torn down after the CUDA driver and aborts.
  - **Recommendation for M8** (ADR-096): CUDA FP32 as the Linux default where an NVIDIA GPU and the CUDA 13 + cuDNN 9 runtime are present and the encoder qualifies at first run, CPU EP INT8 otherwise. Speed outranks footprint; CUDA's costs are 2.5 GiB of VRAM, the CUDA runtime as a system dependency, and ~17 s of P2 after each take, not a card held in P2 while Warm.

**macOS (unchanged).** Default `cargo build` links **only** `parliq-coreml` into `parliq` (pure Rust + `objc2-core-ml`, zero C++/Metal/ORT/Swift). Optional runtimes sit behind Cargo features enabled **exclusively** on the separate signed executable **`Contents/Helpers/parliq-worker`** (`app.parliq.worker[.dev]`, [08-platform-build.md](08-platform-build.md)), verified by `cargo tree` in `xtask lint`:

| Cargo Feature (macOS: Worker Only) | Underlying Crate / Bridge | Models Unlocked | v1 Status & Cost |
|---|---|---|---|
| `backend-transcribe-cpp` | `transcribe-cpp` =0.4.1 (ggml + Metal; crates.io, `transcribe-cpp-sys` 0.4.2) | every GGUF transcribe.cpp loads: Parakeet v2/v3/Ultra/Unified and fine-tunes, Whisper (incl. legacy whisper.cpp `.bin`), Qwen3-ASR, Cohere Transcribe, SenseVoice, Granite Speech, GigaAM, Nemotron 3.5 | **Built** (ADR-108 "daily worker"): adapter `transcribe-cpp-gguf` (§6.2 GGUF models), the daily worker engine (§5.2) and Labs; on by default in the worker; CMake + C++/ObjC++; Metal memory reclaimed on worker exit (park) |
| `backend-ort` | `ort` (`onnxruntime`) via `parliq-ort` | HF ONNX exports (`sherpa-onnx`, Moonshine ONNX), Parakeet/Nemotron ONNX | **macOS: the M5 Labs backend** (+30–60 MB dylib; CoreML EP often falls back to CPU). **Windows/Linux: daily engine** (table above) |
| `backend-whisper-cpp` | `whisper-rs` (`whisper.cpp`) | Standalone Whisper GGML + Core ML hybrid | **Staged / Labs later** (redundant when `backend-transcribe-cpp` is present) |
| `backend-apple-speech` | objc2 bindings to `SpeechAnalyzer` / `SpeechTranscriber`, **only if reachable from Rust without Swift** `[unverified]` | OS-managed `en` + `nl-BE`/`nl-NL` | **Staged / post-MVP, conditional** (S7 first checks for a Swift-free path; if none, the backend is dropped) |

### 5.2 Daily worker engine (as built, ADR-108 "daily worker")

The agent dictates with any catalog or imported model a worker adapter runs, while it keeps linking no optional runtime (`xtask lint`'s `cargo tree` check is unchanged):

- **Dispatch** (`apps/parliq/src/daily_engine.rs`). The residency loader reads the daily selection at every load and builds the engine by `adapter_id`: `coreml-nemotron-en-v2` in-process (`NemotronEngine`); `transcribe-cpp-gguf` and `ort-nemotron-en-sherpa` as a `parliq_labs::daily::DailyWorkerEngine`; any other adapter fails the load with a typed error. Settings › Model marks exactly these adapters runnable (the ORT model is no longer "labs only").
- **One resident worker, owned by residency.** `DailyWorkerEngine::load` spawns `Contents/Helpers/parliq-worker` in role `Daily` (02b, protocol 1.1), sends `Prepare` with interactive timing (the worker clears an inherited background policy and runs user-interactive, §7.3) and `prewarm: true`, and returns once the model is loaded and warmed. The engine thread blocks for that load exactly as for a Core ML load; the take's audio queues behind it. Park (dwell, Warn/Critical pressure, model switch) drops the engine: `Shutdown`, EOF, reap off the engine thread; the worker's Metal/ORT memory goes with the process. A daily worker never exits on idle by itself, and exits on EOF if the agent dies.
- **Takes.** `begin` → `TakeBegin { take, kind, language }`; pushes are batched to 100 ms `TakeSamples` of canonical `i16` (exact, no credit wait); `finalize` → `TakeEnd { fence }` and waits for the staged, digest-checked result (30 s + the take's duration at most; a wedged worker is killed). The worker's own session generates the manifest lead-in, so the 04 §2.2 parity rule holds on this path too. Previews (`TakePreview`) are display-only and drained without blocking at each push. Several takes may be open at once (a recovery take paused for live dictation).
- **Failure.** A worker that exits or stops answering fails its open takes with `EngineError::Inference`; the engine thread runs its one fenced replay (05 §7) through `transcribe_batch`, for which the engine respawns the worker, and the result carries `fallback_reason: backend_recovery`. If the replay fails too, the take fails like any engine failure: its audio is already in the spool (03), recovery offers it and never pastes it (06), and nothing is pasted twice. Proof: `apps/parliq-worker/tests/daily.rs` (crash mid-take; park ends the process; the next press loads a new one).
- **Switching models** at run time: `DailyEngine::switch(engine, id)` verifies the new model, makes the loader use it and calls `EngineHandle::model_changed()` (`Warm → Unloaded → Parked`; an `Active` model goes when its take ends, and live takes finish on the model they began with). The agent calls it from the settings hook when `engine.daily_model` changes (settings apply only with no gesture in flight), then posts `coordinator::Event::DailyModel` so History names the new model. Dev runs use `--model <id>`.
- **Language.** `engine.language` (02b settings) goes into every take's `BiasContext.language`; the GGUF adapter turns it into a hint per its manifest (§6.2 GGUF models). The take freezes it in its `ResolvedTakeSettings` (`language`, null = the model's default), and every replay of a stored take uses that frozen value: recovery and a daily re-run through `TakeBegin.language`, a re-run with another model through the bench worker's `WorkerConfig.language` (ADR-0XX "replays keep the take's language"). Takes stored before the field fall back to the current setting. Lead-in and pause segmentation are the same on all of these paths (the worker's `SegmentedEngine`, ADR-109).
- **Footprint.** The agent holds no inference memory for worker models; the gates count the agent and the worker together, as for the S5 escape hatch above. Numbers: ADR-108 "daily worker".

### 5.1 Worker Isolation Protocol (`Contents/Helpers/parliq-worker`)

`parliq-worker` is a separate signed executable launched by the `parliq` agent for **all Labs bench jobs** (including Core ML benches) and **all optional third-party backends**:
- **Transport & sample transfer:** Two inherited private pipes (no filesystem Unix socket path, avoiding Darwin's 104-byte `sun_path` limit and stale socket files), using the exact `parliq-ipc` framing (32-bit big-endian length + UTF-8 JSON) and worker protocol owned by [02b-data-ipc.md](02b-data-ipc.md#worker-protocol). The agent reads bounded canonical ranges under active `SpoolReader` leases and streams them in credit-controlled `WorkerCmd::Samples` frames (or `TextInputChunk` for Cleanup A/B), so the worker never opens private spool files or SQLite directly.
- **Cooperative pause + hard stop (dictation preemption):**
  - Bench jobs run **only while dictation is idle**, at **`QOS_CLASS_BACKGROUND`** (`0x09`, preserving intended background process policy; `PRIO_DARWIN_PROCESS = 0` + `QOS_CLASS_USER_INTERACTIVE` is used only during explicit idle latency-timing runs per [08-platform-build.md](08-platform-build.md)). To keep ANE/CPU preemption bounded, overlap-eligible bench work units are capped at **≤ 1.12 s** paced chunks while dictation could occur.
  - On physical key-down, the agent stops new bench work-unit admission and sends `WorkerCmd::Pause`. The worker yields cooperatively at the next chunk/take safe point.
  - Because Core ML and third-party native predictions are **non-preemptible inside a single call**, if the worker does not acknowledge `Paused` within a bounded grace window (e.g., **40 ms**), the agent applies a **hard stop**: `SIGSTOP` to freeze worker CPU/dispatch immediately (resuming with `SIGCONT` only after dictation settles), or `SIGTERM` / `SIGKILL` (after 1 s) and retries that candidate from its last committed SQLite checkpoint ([09-labs.md](09-labs.md)). As built (ADR-072): freeze first; kill when the stop fails, after 60 s frozen, or on memory pressure. Any optional backend that cannot keep live `dictation-during-bench` within budget ([10-performance.md](10-performance.md)) is marked foreground-only (not runnable in background sweeps).
- **Distinct worker roles:** If Spike S5 triggers the Core ML out-of-process escape hatch (§7.1), the **daily dictation worker** runs as a separate role/instance from any **bench worker**, so memory-pressure policy always kills bench workers first without disturbing live dictation.
- **Crash & memory containment:** A worker crash or exit reclaims 100% of its process-owned Metal/ORT/scratch footprint immediately, leaving the agent, hotkey tap, and Spool untouched. (ANE daemon `aned` residue is measured and reported separately per §7.1 and [10-performance.md](10-performance.md).)

---

## 6. Model Registry & Manifest Schema (`parliq-store`)

### 6.1 Directory Layout

Under the profile-specific owner-private Application Support root (`~/Library/Application Support/Parliq/` normal, `Parliq Dev/` dev; [08-platform-build.md](08-platform-build.md)):

```text
~/Library/Application Support/Parliq/
├── models/
│   ├── .download.lock                     # flock(2) cross-process mutex for every registry write
│   ├── catalog/
│   │   ├── nemotron-en-v2-1120ms/         # the M1 default (FluidInference encoder-v2 1120 ms, S1)
│   │   │   ├── manifest.json              # the compiled-in pins, written at install
│   │   │   ├── receipt.verified.json      # { schema_version, root_sha256, total_bytes, verified_at_ms, preferred_ane_op_pct, files: [{path, size, mtime_ns, inode}] }
│   │   │   ├── encoder-v2/1120ms/encoder_int8_v2.mlmodelc/…
│   │   │   └── nemotron_coreml_1120ms/{preprocessor,decoder,joint}.mlmodelc/…, metadata.json, tokenizer.json
│   │   ├── nemotron-en-v2-1120ms-lut46/   # the same model, palettized encoder (ADR-104): encoder-v2/1120ms/encoder_lut46_v2.mlmodelc/…, imported
│   │   ├── <id>.partial/                  # staging: an interrupted install, resumed by the next one
│   │   └── nemotron-streaming-en-0.6b-ane-v1/   # S3 custom export (later)
│   │       ├── manifest.json
│   │       ├── receipt.verified.json
│   │       ├── Encoder.mlmodelc/          # Compiled Core ML bundle
│   │       ├── decoder.parliq-bin         # FP32 predictor + joint pack (tools/convert/README.md)
│   │       └── vocab.json                 # SentencePiece pieces + scores
│   ├── user-catalog/                      # pins of models the user added from Hugging Face (ADR-111)
│   │   └── custom-<16hex>.json            # a v1 manifest: download pinned to the commit seen at add time
│   └── custom/                            # User-imported Core ML / GGUF / ONNX models, and Hugging Face adds
│       └── custom-<16hex>/                # first 16 hex digits of the manifest's root_sha256
│           ├── manifest.json
│           └── ... (APFS clonefile(2) copy; validated in-place ref later)
```

Artifact paths are relative to the model directory and keep the export's own layout, so an adapter loads the directory as it was published. Owner: `parliq_store::models` (ADR-049). The agent resolves the default model at startup with `Registry::resolve`, off the release path. A current receipt means no hashing; a changed stamp means a full re-hash; a missing, outdated or corrupt copy is replaced from the S1 fetch when one is present (§6.3).

> **macOS Receipt Rule (from Hex):** `receipt.verified.json` records `(size, mtime_ns, inode)` per artifact to skip startup re-hashing — **never `st_dev`**, because macOS can renumber APFS volume device IDs across reboots.

### 6.2 `manifest.json` Schema (v1)

```json
{
  "schema_version": 1,
  "id": "nemotron-streaming-en-0.6b-ane-v1",
  "display_name": "Nemotron Speech Streaming EN 0.6B (ANE)",
  "adapter_id": "coreml-nemotron-en-s3",
  "family": "fastconformer-rnnt",
  "backend": "coreml-ane",
  "license": {
    "upstream": "NVIDIA Open Model License",
    "export": "parliq-local-convert (MIT script)"
  },
  "source": {
    "upstream_repo": "nvidia/nemotron-speech-streaming-en-0.6b",
    "upstream_sha": "ebe59e5a8171",
    "export_repo": "parliq-local-convert",
    "export_sha": "local",
    "converter_version": "parliq-convert-0.1.0"
  },
  "capabilities": {
    "streaming": "cache_aware",
    "languages": ["en"],
    "auto_language_detect": false,
    "vocabulary": "decoder_bias",
    "emits_token_confidence": true,
    "emits_alternates": true,
    "emits_word_timestamps": true,
    "supports_cadence_switch": true,
    "concurrent_sessions": 1,
    "punctuation": "full"
  },
  "audio": {
    "sample_rate": 16000,
    "n_mels": 128,
    "n_fft": 512,
    "win_length": 400,
    "hop_length": 160,
    "window": "hann",
    "mel_scale": "slaney",
    "preemph": 0.97,
    "log_guard": 5.960464477539063e-8,
    "center_pad": true,
    "feature_norm": "none",
    "pre_encode_cache_frames": 9,
    "dither": 0.0,
    "trailing_silence_ms": 320,
    "lead_in_ms": 160
  },
  "streaming_config": {
    "state_mode": "ml_state",
    "subsample_factor": 8,
    "trained_att_context_r": [0, 1, 6, 13],
    "cruise_encoder_frames": 14,
    "sprint_encoder_frames": 2,
    "terminal_encoder_frame_buckets": [1, 2, 7, 14],
    "uses_valid_len_mask": true,
    "cache_channel_shape": [1, 24, 70, 1024],
    "cache_time_shape": [1, 24, 1024, 8]
  },
  "decoder_config": {
    "kind": "rnnt",
    "runner": "accelerate_bin",
    "vocab_size": 1024,
    "blank_idx": 1024,
    "duration_bins": [],
    "decoder_layers": 2,
    "decoder_hidden": 640,
    "encoder_dim": 1024,
    "tokenizer_type": "sentencepiece_unigram",
    "strip_lang_tags": false
  },
  "artifacts": [
    { "role": "encoder", "path": "Encoder.mlmodelc/model.mil", "bytes": 123456, "sha256": "..." },
    { "role": "encoder", "path": "Encoder.mlmodelc/weights/weight.bin", "bytes": 412000000, "sha256": "..." },
    { "role": "decoder_bin", "path": "decoder.parliq-bin", "bytes": 37061190, "sha256": "243128c744ab63c4cd9ef995c9927a0990b07c043359b827b6aa984372de2079" },
    { "role": "vocab", "path": "vocab.json", "bytes": 32768, "sha256": "..." }
  ],
  "root_sha256": "sha256-of-sorted-path-bytes-sha256-lines"
}
```

- **Parsed and checked by the registry** (typed `ManifestError`s): `schema_version` = 1; non-empty `display_name`, `adapter_id`, `family`, `backend`, `source.upstream_repo`; at least one artifact; every `path` plain and relative (no root, `.`, `..`, empty component, backslash, `:` or control character, and not `manifest.json` / `receipt.verified.json`); no duplicate paths; `audio.sample_rate` = 16000; `audio.lead_in_ms` ≤ 2000; `download.base_url`, when present, an `https://` prefix ending in `/`; and `root_sha256` equal to the digest of the artifacts. `capabilities`, the rest of `audio`, `streaming_config` and `decoder_config` are kept verbatim for the adapter to validate.
- **`root_sha256`** is the SHA-256 of `"<sha256>  <path>\n"` lines sorted by path bytes, i.e. `sha256sum <files> | LC_ALL=C sort -k2 | sha256sum` run in the model directory. History stores it with every take as the model SHA (AC-13.1).
- **`download`** (catalog models only): `{ "base_url": "https://huggingface.co/<repo>/resolve/<pinned commit>/" }`; an artifact's URL is `base_url` + `path`.
- **`audio.lead_in_ms`** is what the agent passes to the engine (03's deterministic lead-in). The live default model's is 160.
- **`card`** (optional, additive, display only): `error_rates` (`metric` `wer`|`cer`, `percent`, `language`, `dataset?`, `source`), `speed` (`realtime`, `source`) and `source_url` (the pinned page the license and figures come from). Settings › Model shows it; no adapter reads it, and nothing in it is a Parliq measurement.
- **GGUF models (transcribe.cpp, ADR-111 "models from Hugging Face")**: `adapter_id` `transcribe-cpp-gguf`, `backend` `transcribe-cpp`, `family` = the file's `general.architecture`, exactly one artifact with `role: "gguf"`, `download.base_url` `https://huggingface.co/<org>/<repo>/resolve/<40-hex commit>/`, `decoder_config.gguf = { architecture, variant }` (`variant` = the quantization, e.g. `q8_0`; Hex's model variant goes in the additive `stt_variant`), and `capabilities.streaming` (`none`|`native`), `languages` (ISO codes or `["*"]`), `auto_language_detect`, `accepts_language_hint`. `parliq_store::models::gguf::validate` checks this on top of the v1 rules; the architecture must be one of `SUPPORTED_ARCHITECTURES` (transcribe-cpp 0.4.1: `parakeet`, `whisper`, `qwen3_asr`, `cohere_asr`, `sensevoice`, `gigaam`, `granite_speech5_ctc`). The compiled-in catalog carries Hex's 19 general-purpose GGUF models at anomalyco/hex@4c07a74 (ADR-111 lists them); the default stays `nemotron-en-v2-1120ms`.

#### GGUF models (`adapter_id: "transcribe-cpp-gguf"`, ADR-108 "daily worker")

One GGUF (or legacy whisper.cpp `.bin`) per model, run by transcribe.cpp. The manifest contract shared by the catalog and Settings/HF imports (additive to v1; the registry checks only the v1 rules above, the adapter the rest):

| Field | Value |
|---|---|
| `adapter_id` / `backend` | `"transcribe-cpp-gguf"` / `"transcribe-cpp"` |
| `family` | the GGUF `general.architecture` (`parakeet`, `whisper`, `qwen3_asr`, `cohere_asr`, `sensevoice`, `granite_speech5_ctc`, `gigaam`, …; Hex's `architecture`) |
| `download.base_url` | `https://huggingface.co/<org>/<repo>/resolve/<40-hex commit>/` |
| `artifacts` | exactly one `{ "role": "gguf", "path": "<filename>", "bytes": N, "sha256": "<hex>" }` |
| `capabilities.streaming` | `"none"` or `"native"` (transcribe.cpp streams the architecture: Parakeet Unified, Nemotron 3.5). **As built, `"native"` models also run pause-segmented** (native streaming isn't wired yet) |
| `capabilities.languages` | ISO codes, or `["*"]` for any |
| `capabilities.auto_language_detect` | bool |
| `capabilities.accepts_language_hint` | bool (new) |
| other `capabilities` keys | as for every model (`punctuation`: `full` / `terminal` / `none`, …) |
| `decoder_config.gguf` | `{ "architecture": "<same as family>", "variant": "q8_0" \| … }`, optional `"language_map": { "<take language>": "<runtime code>" }` (Nemotron 3.5: `en` → `en-US`; Whisper: `fil` → `tl`) |
| `audio` | `{ "sample_rate": 16000, "lead_in_ms": 160 }` |

- **Load.** The adapter refuses a manifest without exactly one `gguf` artifact or without `decoder_config.gguf.architecture`, and a file whose `general.architecture` differs from it. ggml picks Metal on Apple silicon (`Backend::Auto`, weights memory-mapped), CPU elsewhere.
- **Lead-in: 160 ms**, prepended as digital zeros to **every segment** a take decodes (not only the first), on every path. Why 160 ms: it is the default model's proven value, it costs ≤ 1% of a segment's compute, and the GGUF Parakeet heads were trained on segmented utterances like the Nemotron one (the first-word risk §2.2 describes). A model whose first-word recall doesn't improve may set 0 after an S2b-style check.
- **Decode.** Buffers shorter than 1.5 s are padded with trailing zeros (Hex pads every Parakeet clip to 1.5 s; shorter ones lose words). The language hint is the take's language when `accepts_language_hint` (a BCP 47 tag falls back to its primary subtag when only that is listed, then `language_map` applies); with no usable language a model that can't detect gets `en` if listed, else its first language; otherwise none. A decode stopped for repetition or at its output cap keeps its partial text. `<|…|>` tags and `<unk>` are stripped (§2.1). Word times come from transcribe.cpp's word rows; no confidences or alternates.
- **Segmentation.** `capabilities.streaming: "none"` (and, as built, `"native"`) models are wrapped in `parliq_engine::SegmentedEngine` (ADR-109 "pause segmentation", 05 §9): live takes decode pause-delimited segments during the hold, and `transcribe_batch` runs the same rule, so History re-run and recovery return the delivered text.
- **Vocabulary.** Not passed yet (`VocabularySupport::None`): Whisper/Qwen3-ASR prompts and Parakeet rescoring need Hex's patched transcribe.cpp or prompt-echo guards; a follow-up.

### 6.3 Download, Verification & Manual Import

- **Catalog download:** acquires `flock(.download.lock)`, downloads into `catalog/<id>.partial/` via `ureq` (resumable HTTP `Range`), verifies every artifact's size and SHA-256 against compiled-in pinned digests as it arrives (a failing file is deleted, the rest stays staged), writes `receipt.verified.json` and atomically renames into `models/catalog/<id>/`. Verified files from the S1 fetch are cloned in instead of downloaded. Today the downloader is behind parliq-store's `download` feature and only `cargo xtask model fetch` enables it; the in-app download (AC-17.1) brings it into the agent. **Not built yet:** the `2×` free-disk check and the `MLComputePlan` inspection at install (ADR-049).
- **Pause, resume and delete (13 §2.11, ADR-098 "model pause, resume and delete"):** pause sets a stop flag the HTTPS source checks after every 1 MiB chunk; the current file's prefix is synced and stays in `<id>.partial/` with every verified file, and `ModelError::Paused` ends the job. Resume is the same fetch: it keeps verified files, continues the prefix with `Range`, and checks every artifact's size and SHA-256 before the rename, as a first download does. `Registry::remove` deletes an installed model or a download's prefix under the registry lock: only the manifest's pinned artifacts, `manifest.json` and the receipt, then the directories they leave empty; foreign files stay. The agent refuses to delete the daily model (the model in use), a model it is downloading, and any model while a Labs bench runs.
- **Migration from the S1 fetch:** the agent's `resolve` and `model fetch` look in `$PARLIQ_MODELS/nemotron-en`, then `~/parliq-models/nemotron-en` (symlinks followed). A directory that holds every pinned file at its pinned size is cloned in and verified; nothing is re-downloaded, and the S1 tree is left in place for the spikes.
- **Add from Hugging Face (Settings › Model › add, ADR-111):** the user pastes a `huggingface.co`/`hf.co` link (repository, `tree`, `blob` or `resolve` form; any other host is refused). The agent resolves the revision to a commit, lists the `.gguf` files with their LFS SHA-256s and sizes, and, for the file the user picks, reads its first 1 MiB with one HTTP `Range` request to check `general.architecture` (and take `general.languages`, `general.license`, `stt.capability.lang_detect`). It then writes `models/user-catalog/custom-<16hex>.json` and downloads through the ordinary fetch above (resume, pause, delete all apply; delete also removes the pins). The pin is fixed at add time (trust on first use); re-adding is how a model is updated.
- **Add a GGUF from disk (Settings › Model › from disk):** the agent reads the named `.gguf` (absolute path, regular file, GGUF header with a supported architecture), hashes it and clones it into `custom/custom-<16hex>/` with no download URL (`source.export_repo = "local-file"`).
- **Daily model (ADR-110 "choose the daily model"):** `engine.daily_model` picks which installed model dictation runs; the agent switches it between takes through the engine's one switch path (`DailyEngine::switch` → `EngineHandle::model_changed()`, §5.2 and ADR-108) and refuses models whose adapter no daily engine runs. On macOS that is the Core ML adapter in-process and `transcribe-cpp-gguf` and `ort-nemotron-en-sherpa` in the daily worker, so every GGUF model, catalogue or user-added, can be the daily one.
- **Manual import (Studio › Settings/Labs › Import via the agent's native file picker, or dev-only `cargo xtask model import <path> [--adapter <id>] [--in-place]` per [08-platform-build.md](08-platform-build.md)):**
  - A directory with a `manifest.json` is verified against that manifest; if its `id` is a catalog id, its files must match this build's pins exactly (`PinMismatch` otherwise) and it installs into `catalog/`, else into `custom/custom-<16hex>/`. A directory without one (the S1 fetch layout) is matched to a catalog model by its files. `--in-place` isn't built yet.
  - **Supported-family rule (AC-15.5):** Adding another Core ML or GGUF export of an **already-supported model family** that matches a supported `adapter_id` and contract (§3.2) requires no code changes; a new model family requires implementing an adapter. Unknown bare `.mlmodelc` / `.gguf` / `.onnx` files without a matching adapter contract are rejected with a clear typed error rather than guessing shapes.
  - `.mlpackage` compiles once via `MLModel::compileModelAtURL`; `.mlmodelc` on the same APFS volume uses zero-copy `clonefile(2)` unless `--in-place`.
  - User-facing `parliq` CLI commands remain deferred to v2 ([11-v2-extensions.md](11-v2-extensions.md)).

---

## 7. Residency State Machine, Memory Pressure & QoS

### 7.1 Residency State Machine

Using the shared residency states (`Unloaded → Loading → Warm → Active → Parked`):

```mermaid
stateDiagram-v2
    [*] --> Unloaded : App launch (no verified model yet)
    Unloaded --> Parked : Active model verified on disk (0 weights loaded)
    Unloaded --> Loading : First-run download + compile / Force-Hot launch

    Parked --> Loading : Key-down pre-warm OR explicit Warm request
    Loading --> Active : Weights + ANE plan ready & take pending
    Loading --> Warm : Pre-warm finished, no active take
    Loading --> Parked : Load cancelled / failed (Spool preserved as Pending)

    Warm --> Active : Key-down (0 ms reload)
    Active --> Warm : Last active lease released (scratch freed immediately)
    Active --> Parked : Last active lease released while memory_pressure >= WARN

    Warm --> Parked : Idle timer T_idle (default 3 min) OR memory_pressure >= WARN
    Warm --> Unloaded : Model switched or deleted
    Parked --> Unloaded : Model deleted or uninstalled
    Active --> Unloaded : Unrecoverable backend fault (Spool preserved as Pending)
```

- **Memory budgets:** Owned by [10-performance.md](10-performance.md) §1.1. R2 raised them by the agent's Rune share; read the current values there. `parliq` holds **0 B inference Metal** on macOS.
- **ANE share (ADR-047, measured on mini-m4):**
  - **What and when:** the encoder's ANE share (571.5 MiB for the Nemotron EN int8 encoder, about its weight file) is resident from the first prediction until 5–10 s after the last one. Then the OS evicts it while the `MLModel` stays loaded, and the next encoder call reloads it in ~45–50 ms. So `Warm` in practice means "`MLModel` loaded, ANE share evicted" (~77 MiB in the agent), and the share is the cost of `Active` plus a 5–10 s tail.
  - **Billing:** for the LaunchServices-launched agent the share is billed into `phys_footprint`; for a shell process or a worker child it goes to `ri_neural_footprint`. Gates count it either way, so the worker escape hatch below can't pass a footprint gate by moving the share.
  - **Open:** the residency machine decides whether a key-down encoder touch hides the reload for short takes (≲ 1 s), and S5 decides how the share meets the Active budget.
  - **Lower-bit export (ADR-104, deferred, not in the catalog):** `nemotron-en-v2-1120ms-lut46`, the same graph with LUT-palettized weights, has a 369 MiB share. The adapter takes the encoder bundle from the manifest's `encoder` artifacts, so another export of this graph needs only a catalog entry. Dev bundles load it with `--model <id>` (`xtask perf|e2e --model`).
- **System / `aned` accounting:** Footprint gates measure `parliq` `phys_footprint` + `ri_neural_footprint` **and report `aned` daemon memory delta separately** ([10-performance.md](10-performance.md) §2.2, Spike S5), so ANE-side memory cannot hide behind a small `parliq` footprint.
- **Abandoned presses (R2b):** a press abandoned below the intent threshold, or a chord such as Right ⌥ used for typing, cancels the `Parked → Loading` warm-up it started at the next cooperative boundary and returns to `Parked`, unless another accepted take is pending. It never starts the warm-window or residency dwell timers ([03](03-audio.md)).
- **Launch into `Parked`:** Cold app startup loads **0 ASR weights**. On first key-down from `Parked`, `Loading` begins immediately on the engine thread while audio streams into `Ring` and canonical `Spool` (`takes/<id>/audio.pcm` + `blocks.idx`, [03-audio.md](03-audio.md)).
- **Zero scratch ratcheting:** On every `Active → Warm` transition, drop `EngineSession` (`MLState` + decode scratch arenas) and hint reusable arenas with `madvise(MADV_FREE_REUSABLE)`.
- **Warm dwell timeout (`Warm → Parked`):** Default **3 min (180 s)** measured from the last active daily lease release, configurable (`1 / 3 / 5 / 10 / 30 min` + "Keep hot"; owned in [02b-data-ipc.md](02b-data-ipc.md#settings-and-precedence)). **Reasoning:** 3 min balances fast zero-reload consecutive dictation pauses (1–3 min between coding-agent prompts) against long-idle memory occupancy. **Spike S5** measures actual `Parked → Active` OS page-cache reload latency and may shorten the default (e.g., to 60 s if reload p95 ≤ 150 ms and hidden inside speech for ≥ 95% of takes) or raise it (if reload > 250 ms), recording the measured decision in `15-decisions.md`. Memory pressure **always overrides** the dwell timer, including "Keep hot".
- **Escape hatch (gated by Spike S5):** Core ML runs in-process in `parliq` by default. Test the dedicated daily worker whenever post-unload `parliq` exceeds the Parked gate in [10-performance.md](10-performance.md) or S5 misses system reclaim. Apply this rule to every failing footprint. Select the worker only after it meets the required observed-text and footprint gates, including combined daily-process reporting and separate `aned` reporting. If neither route qualifies, record the failing cohort and an explicit budget or architecture decision in 15.

- **As built (M2, ADR-055):** `parliq_engine::Residency::on_event` is the pure reducer for this diagram (table tests in `residency.rs`); `EngineHandle::spawn_resident` runs it on the engine thread. A take's `begin` is the lease. From `Parked` it starts the load at once, and the take's pushes queue behind it. `finalize` or `cancel` of an accepted take is the release that restarts the dwell. `EngineHandle::abandon` (a press never accepted, including Esc before acceptance) ends a lease without starting or extending the dwell. A model loaded only for abandoned presses parks as soon as the load ends (the "cooperative boundary" is the end of the load: Core ML's load call can't be interrupted). The dwell timer is the engine thread's `recv_timeout`. A park drops every model handle. Core ML's IOSurface (~36 MiB) goes with it. About 41 MiB of live malloc stays in the process: `malloc_zone_pressure_relief` frees 0 B of it, and a reload reuses it (S5, ADR-055). Session scratch is dropped at every release, so there's no separate arena to hint. Residency is published lock-free (`EngineHandle::residency()`, which the HUD reads at a press) and to one observer: the agent's App Nap bracket, the `engine.load` signpost and `coordinator::Event::Engine`. The `Unloaded` transitions (`ModelVerified`, `ModelRemoved`) are in the reducer for the registry to drive. The agent starts `Parked` until the registry exists. `Active → Unloaded` on a backend fault isn't built: an inference error fails only its take.

### 7.2 Memory Pressure (`DispatchSourceMemoryPressure`)

Registered at startup on a dedicated utility GCD queue with mask **`DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL`** (matching [08-platform-build.md](08-platform-build.md)):
- **`NORMAL`:** Re-enables normal residency policy (never eagerly loads weights on its own).
- **`WARN`:** If `Warm`, immediately transition `Warm → Parked` (drop `MLModel`). If `Active`, set `park_after_take = true` so the active take finishes cleanly and parks immediately after lease release.
- **`CRITICAL`:** Immediately terminate any bench `parliq-worker`, drop secondary caches, purge UI caches, and park idle models. If a new take arrives while critical pressure blocks loading the daily model, preserve canonical audio in `Spool` and mark the take **`Pending` / retry** (matching [02-architecture.md](02-architecture.md); never silently switch to an uncompiled/unverified OS engine).

- **As built (M2):** `parliq_macos::residency::DispatchPressure` implements `parliq_platform::PressureMonitor` on the utility global queue. The handler maps the flags to the highest level and posts `coordinator::Event::Pressure`. The coordinator forwards it to `EngineHandle::memory_pressure`, which stores the level atomically and nudges the engine thread with a non-blocking `try_send`. Warn and Critical park a Warm model, set park-after-take on an Active or Loading one, and Normal clears that flag. Critical refuses a load from `Parked`: the take fails with `EngineError::Unavailable` and its audio stays in the spool. The "Pending / retry" recovery for such a take arrives with recovery (M4). The dev harness injects levels (`{"pressure":"warn"}`); `cargo xtask e2e pressure-dispatch` (needs `sudo`) drives the real source with `memory_pressure -S`.

### 7.3 QoS & Preventing E-Core Clamping

Hex proved that a process marked `TASK_BACKGROUND_APPLICATION` (`PRIO_DARWIN_BG`) can be clamped to E-cores even when `pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0)` succeeds. Rules (enforced in `parliq-macos`, [08-platform-build.md](08-platform-build.md)):
1. **Startup interactive policy:** Inspect `getpriority(PRIO_DARWIN_PROCESS, 0)` at process start in `parliq` (and in `parliq-worker` during live daily-worker or explicit idle latency-timing bench runs); clear with `setpriority(PRIO_DARWIN_PROCESS, 0, 0)` if non-zero, recheck, and surface the diagnostic status.
2. **Bracketed App Nap suppression:** Hold `NSProcessInfo.beginActivityWithOptions(NSActivityUserInitiatedAllowingIdleSystemSleep)` during **`Loading`, `Active`, and the post-take delivery tail** (matching `08`), releasing on every terminal path so `Parked` and `Warm` idle sleep is unaffected.
3. **Thread QoS separation:** Dictation engine thread runs at `QOS_CLASS_USER_INTERACTIVE` (`0x21`); retention and v2 batch jobs run at `QOS_CLASS_UTILITY` (`0x11`); normal background Labs sweeps in `parliq-worker` run at `QOS_CLASS_BACKGROUND` (`0x09`, per [02b-data-ipc.md](02b-data-ipc.md#worker-protocol) and [08-platform-build.md](08-platform-build.md)). QoS guides scheduling and is verified under real load on M1 Pro in Spike S5 rather than assumed to guarantee P-core placement.
- **As built (M2):** rule 1 is `parliq_macos::residency::clear_background_policy` at agent start, logged as `process policy at startup`, with `parliq --qos-check` as the self-check: under `taskpolicy -b`, `before` is 1 and `after` is 0. Rule 2 is `activity_follow`: a residency observer begins the activity on `Loading`/`Active` and ends it 3 s after the model goes idle, which covers delivery. Rule 3 is the engine thread's `thread_init`, which sets user-interactive QoS. QoS alone doesn't clock the P-cluster up for the terminal chunk on an idle host (36–39 ms vs 14 ms busy on mini-m4), so the release clock boost keeps one P-core busy from key-up until the text goes to delivery (ADR-097).

---

## 8. Vocabulary Biasing

Kristof's brain dumps contain dense out-of-vocabulary names (`t3code`, `omarchy`, `gpui`, `glaido`, `granola`, `sol 6.2 high`, `opus 5.5 high`, `gemini neon high`, `mbp-m1`). Biasing operates in coordinated layers:

```text
Vocabulary Store (manual terms + approved sounds-like + optional Labs AX screen terms)
  │
  ├──▶ Engine Layer (BiasContext, built once at take start, < 1 ms)
  │      ├── v1 Core: Offline/Chunk SentencePiece Shadow Trie (<= 256 terms, §8.1)
  │      ├── Staged / S2-validated: Streaming Post-Decode Acoustic Forward Rescoring (§8.2)
  │      └── Labs Prompt Models (Whisper / Qwen): Priority-sorted prompt (<= 220 chars; NEVER on warm-up)
  │
  └──▶ Cleanup Layer (parliq-clean S5 + S6, see 07-cleanup-guards.md)
         ├── S5: Single-pass leftmost-longest non-chaining sounds-like map (aho-corasick)
         ├── S6: Confidence-gated phonetic snap (Double Metaphone + edit distance >= 0.85)
         └── Protection Map: Matched vocabulary terms locked against downstream mutation (G3)
```

### 8.1 Shadow-Trie Branching (v1 Core, TDT / RNN-T)

Adopted from Hex's measured `decode_rnnt_tree` design (lifted recall `136/157 → 151/157` with `0` false insertions on term-free clips at `1.04–1.08×` decoder time):
- Build a compact SentencePiece prefix trie over active terms (canonical + multi-case variants, capped at 256 terms).
- Greedy decoding advances untouched as the primary hypothesis.
- At each word-start frame (`▁`), if any trie root piece lies within `4.0 nats` of the greedy best logit, spawn bounded shadow hypotheses (max 8 active) walking the trie with per-piece boost `boost_nats = 2.5` (scaled by `term.weight_scale`, and `0.6×` if phonetically distant).
- Replace the greedy word **only if** a completed trie hypothesis exceeds the greedy path's acoustic log-probability.
- **As built (M3, S2c; ADR in 15):**
  - The spawn window is 3.0 nats.
  - Shadows whose first piece is greedy's own ride greedy for free until they diverge.
  - A complete shadow wins when `shadow_lp + boost × term_pieces > greedy_lp` over the same frames, judged at greedy's next fresh-frame word start, at a blank-only frame, or at finalize.
  - Terms are spelled in any piece segmentation, so no Unigram encode is needed.
  - RNN-T only.
  - Measured on desk-1 ORT: recall 4/36 → 19/36, 0 false insertions, 1.084× decoder time ([bench/spikes/s2c.md](../../../bench/spikes/s2c.md)).

### 8.2 Streaming Post-Decode Acoustic Forward Rescoring (Staged / S2-Validated)

Because streaming chunks may commit subwords before a multi-word term finishes, this optional second pass is staged behind S2 measurement (after offline shadow-trie + S5/S6 prove the v1 baseline):
1. During `EngineSession::push`, retain word-start LSTM `(h, c)` checkpoints (~10 KB FP32 per word) and FP16 encoder frames (`25.6 KiB/s` = ~3.0 MiB for a 2-min take, freed on `finalize`).
2. At `finalize(fence)`, scan emitted 1–4 word spans against `BiasContext` and run exact transducer forward scoring from the saved `(h, c)` checkpoint.
3. Replace the span **iff** $\log P(\text{term} \mid \mathbf{e}_{t_s:t_e}) + \text{boost\_nats} \cdot |\text{pieces}| \ge \log P(\text{heard} \mid \mathbf{e}_{t_s:t_e})$.

### 8.3 Prompt-Based Models (Labs Only)

For Whisper large-v3-turbo and Qwen3-ASR (`VocabularySupport::Prompt { max_chars: 220 }`): pack highest-priority terms up to 220 chars (~30–50 terms). **Hard rule (Hex #1568):** Never pass `BiasContext` on silent warm-up probes.

---

## Resolved Architecture & Product Decisions

The Round C debate items touching `04`, `05`, `09`, `10`, and `12` are now resolved ([D-resolutions.md](../_reviews/D-resolutions.md)):
- **Processes & UI (D1, D2, D3):** Two processes (`parliq` agent + on-demand `parliq-studio` that quits on close) plus separate signed `Contents/Helpers/parliq-worker`. Studio uses **Rune** (measured in [S-ui-spike.md](../_reviews/S-ui-spike.md); GPUI is documented fallback); ~~resident HUD, popover, floating editor, and menu bar use AppKit/CALayer~~ **Superseded by R2 (ADR-026):** the HUD overlay and floating editor are Rune in the agent. Only the macOS `NSStatusItem` stays objc2. The `cargo tree` gate now bans only optional inference runtimes from the macOS agent.
- **Bundle & identities (D12):** `~/Applications/Parliq.app` (`app.parliq.agent`), `Contents/Helpers/Parliq Studio.app` (`app.parliq.studio`), `Contents/Helpers/parliq-worker` (`app.parliq.worker`), plus `.dev` variants ([08-platform-build.md](08-platform-build.md)).
- **Spool (D8):** Canonical headerless `takes/<id>/audio.pcm` + `blocks.idx` + `capture.json` via `SpoolReader` ([03-audio.md](03-audio.md)); WAV is export-only.
- **Retention:** Text kept **forever** by default (configurable), audio 30 d, cancelled 24 h, bench-pinned forever.
- **Residency dwell:** **3 min (180 s)** default after last active lease release (settable; memory pressure overrides; S5-tuned).

---

## Review responses

Every blocking issue and key review item addressed to `04`, `05`, `09`, `10`, and `12` across [R-sol.md](../_reviews/R-sol.md), [R-opus.md](../_reviews/R-opus.md), and [R-gemini.md](../_reviews/R-gemini.md):

| Review Item | Status | Resolution & Location |
|---|---|---|
| **R-opus B1 / D-res #5** (Nemotron untrained buckets `4/32/64`, mid-take cadence switch, cross-function `MLState`, Day-1 `encoder-v2`) | **Fixed** | Restricted to trained `att_context_size=[70, R]` (`R ∈ {0,1,6,13}` → `{1,2,7,14}` encoder frames + `valid_len`); made cadence switching & cross-function `MLState` S3-gated with 3-step fallback ladder; mandated `encoder-v2` for Day 1 (`04` §1.1, §3.4, §6.2; `05` §3.1, §5.2; `12` S1, S3). |
| **R-opus B2 / R-sol #2 / D-res #4** (Realtime toggle changed decoding geometry) | **Fixed** | Made `RT` strictly a display-only subscription on the identical session/cadence; removed RT-dependent cadence rows and `realtime_cadence` column (`04` §2.2, §6.2; `05` §1, §3.1, §3.2, §6.1; `09` §2.2; `10` §3.1). |
| **R-opus B3 / R-sol #1 / D-res #3** (Release fence disagreed with `03` on 400 ms cap, group delay, extension rule, stop tone) | **Fixed** | Delegated fence policy completely to `03-audio.md` (200 ms cap, active-run-in-last-80-ms rule, group delay as wait time only, no capture tone); kept only engine side (terminal graph + synthetic trailing silence) in `05` §5.1–§5.2 and aligned `12` S4. |
| **R-opus B4 / R-gemini B2 / R-sol §2 / D-res #1** (Incompatible `WordToken` / `Transcript` / `SampleIndex` / `DropFence`) | **Fixed** | Removed core type redefinitions from `04` §2.1 and `05`; linked directly to `02-architecture.md` §"Core types" (`SampleIndex(pub u64)`, `Transcript.words`, optional `byte_range`/`samples`/`confidence`, `SmallVec<[Alternate; 2]>`, `WordFlags`, `DropFence`). |
| **R-opus B5 / R-sol #8 / D-res #12** (`parliq --worker` over App Support socket vs separate `parliq-worker` over pipes + non-preemptible pause) | **Fixed** | Replaced with separate signed `Contents/Helpers/parliq-worker` over inherited `socketpair` + length-prefixed JSON, cooperative pause at ≤ 1.12 s safe points + `SIGSTOP`/kill hard stop, and separate daily-worker fallback role (`04` §2.3, §5.1; `09` §1; `10` §1.1; `12` S5). |
| **R-opus B6 / R-sol §2 / D-res #8** (`spool.pcm` / `audio.wav` vs canonical `audio.pcm` + `blocks.idx`) | **Fixed** | Adopted `03`'s canonical `audio.pcm` + `blocks.idx` + `capture.json` via `SpoolReader` everywhere (`04` §7.1; `09` §2.1, §4.1). |
| **R-opus B7 / R-sol §2 / D-res #10** (Residency dwell conflict, Warm RAM mismatch, `aned` memory unaccounted) | **Fixed** | Set 3 min default (settable, pressure-overridden, S5-tuned); linked `04` §7.1 to `10` §1.1 (`≤ 380 MiB` hard / `≤ 280 MiB` stretch); added separate `aned` daemon footprint + `vm_stat` reporting (`04` §7.1; `10` §1.1, §2.2; `12` S5). |
| **R-opus B9 / R-sol #13 / D-res #20** (Missing S-UI spike & D3 alignment) | **Fixed** | Added S-UI as **DONE** in `12` §3 referencing `_reviews/S-ui-spike.md` (Rune Studio, AppKit HUD/editor, `cargo tree` gate) and updated `10` §1.1 and `04` resolved decisions. |
| **R-sol #2 / D-res #5** (DTX sample timeline drift, duplicate resume audio, preview mutability, fallback replay ownership) | **Fixed** | Specified exact `frame_time_map` + `dtx_last_encoded_sample` clamping (`resume_start = max(onset - 2560, dtx_last_encoded_sample)`) on the original sample timeline, gated DTX on splice/time-map tests, renamed preview to `stable_preview`/`tentative_preview`, and replaced "prefer non-empty tail" with scheduler-owned single full-fenced replay bounded by output deadline (`05` §4.2, §6.2, §7). |
| **R-sol #3** (Missing Core ML/tokenizer reproducibility contracts & arbitrary import assumption) | **Fixed** | Added per-family reproducibility table (`04` §3.2), expanded `manifest.json` (`04` §6.2), required `adapter_id` matching on import (`04` §6.3), and gated capability flags on actual adapter probes. |
| **R-sol #4 / D-res #16** (Rust borrow errors & frame-skip bug in `04` §4.2; sigmoid margin bug in `05` §8) | **Fixed** | Rewrote and `rustc`-verified `decode_transducer_chunk` (`04` §4.1–§4.2) with disjoint `DecoderSpec`/`DecoderScratch`, caller-owned `pred_out`, and `!frame_advanced` guard; fixed `05` §8 margin formula to $2\sigma(\alpha \Delta_t) - 1 \in [0, 1)$ with `Option<f32>`. |
| **R-sol #7 / R-opus N3 / D-res #13** (Latency endpoint confusion & additive percentile budgets) | **Fixed** | Made physical key-up → exact target-observed text (`≤ 150/300 ms`) headline metric from real traces, defined named intervals `I0`–`I3`, marked component breakdown as planning allocations only, removed invented 70/30 split, and added zero-`fsync` critical-path assertion (`10` §1.2, §3.1; `12` S4). |
| **R-sol #9 / D-res #14** (Labs schema single-model run, mutable corpus, missing FK/purge, CWER/NER/hold-back edge cases) | **Fixed** | Authored canonical DDL block in `09` §2.2 (`bench_corpora` → `bench_corpus_snapshots` → `bench_runs` → `bench_attempts` → `bench_take_results`) with `ON DELETE CASCADE` purge links, nullable `scorecard_json`, idempotent checkpoints, fixed CWER/NER semantics, split `held_takes_pct` vs `held_patch_rate`, and renamed `cleanup-77`. |
| **R-sol #10 / R-opus N9 / D-res #15** (`rusage_info_v6` won't compile, `ri_energy_nj` mislabeled, lifetime max contamination, `MLComputePlan` claim, `--gate` duration) | **Fixed** | Defined and `rustc`-verified 464-byte `#[repr(C)] RusageInfoV6` from macOS 27.2.1 SDK (`10` §2.1); labeled `ri_energy_nj` as process-billed energy; mandated fresh worker PID per candidate (`09` §4.2–§4.3, `10` §2.1); framed `MLComputePlan` as preferred placement; fixed NUL-separated `powermetrics` integration and `--gate` smoke set (`10` §2.3, §4). |
| **R-sol #11 / R-opus N10 / D-res #20** (S1 coupling, S3 blocking S4, accuracy-only selection, missing fallbacks, S2/S3 timeboxes) | **Fixed** | Independent per-adapter S1 qualification; S4 unblocked from S3 when Unified wins; selection strictly ordered Speed → Footprint/Energy → Accuracy after qualifying floors; split S2 (`S2a`/`S2b`/`S2c`) & gave S3 4–5 d; added bounded fallbacks for every failure mode (`12` §2–§4). |
| **R-opus N1 / D-res #6** (Add Nemotron 3.5 ASR Multilingual for Dutch) | **Fixed** | Verified on HF (`nvidia/nemotron-3.5-asr-streaming-0.6b` + `FluidInference/Nemotron-3.5-ASR-Streaming-Multilingual-0.6b-CoreML`) and added to `04` §1.1, §1.3, §1.4, §3.2 and `12` S1, S2b. |
| **R-opus N2, N7, N8, N11; R-sol §2–§3** (Scope phasing, `cblas_sgemv` / 36 MiB weights / no XPC claim, `enc_frame_ring` & `cache_channel` byte math, bundle/signpost IDs, pressure mask, `NSProcessInfo` window, `parliq` CLI → `xtask`, Apple Speech SDK accuracy) | **Fixed** | Fixed all arithmetic (`3.28 MiB` cache, `25.6 KiB/s` enc ring), switched `sgemm` → `cblas_sgemv`, removed XPC claim and stale March date, staged optional features/rescoring, aligned all IDs (`app.parliq.agent`, `Parliq Studio.app`) and pressure mask (`NORMAL\|WARN\|CRITICAL`), added `dictation-during-bench`, and updated Apple Speech description (`04`, `05`, `09`, `10`, `12`). |
| **Round F convergence (`01` §11 & `02` Requests)** (Special-token stripping, `byte_range`/`language`, AC-15.5 scope, `FallbackReason` enum parity, ~~`StenoPreviewStatus`~~ (removed in R2), `02b` two-pipe + credit-controlled sample transfer, background QoS for Labs, conflict-safe result insert, run/export purge on source delete, `cleanup-fast`/`cleanup-full`, `cleanup_style = off`, Studio first-frame & `CGWindowListCopyWindowInfo` HUD timing, S-UI packaged checks & 15-min fixture, `08` `xtask` alignment) | **Fixed** | Applied across `04` (§2.1–§2.2, §4.3, §5.1, §6.3, §7.1, §7.3), `05` (§1, §6.2, §7), `09` (§1, §2.1–§2.2, §3.4, §4.1, §5.1, §6), `10` (§1.2, §3.1, §4), and `12` (S-UI, S4, S5). |

---

## Requests to other docs

Round E requests to `01`, `02`, `02b`, `08`, and `13` have been verified in Round F (see [`_reviews/F-gemini.md`](../_reviews/F-gemini.md)). Remaining minor cross-doc polish items are listed in `_reviews/F-gemini.md` §(c).

## R2 changes
- R2b: engine-thread confinement (`EngineHandle` command handle; no `Send`/`Sync` on `SpeechEngine`); deterministic zero lead-in from `lead_in_ms` with a parity fixture; `first_word_start` feeds 03's onset rule; abandoned presses cancel warm-up.
- R2b: `punctuation: none | terminal | full` capability (daily EN must be `full`); P1 outcome order ORT streaming → whole-take ORT CPU → `transcribe.cpp` in a daily worker; DirectML session rules; Swift staticlib route removed.
- Per-OS daily engines: Core ML on macOS, `parliq-ort` (DirectML/CPU on Windows, CUDA/CPU on Linux) at M7/M8. It reuses our mel front end, tokenizer and decoder. `transcribe.cpp` is the fallback.
- Streaming over ORT depends on cache-tensor exports (port spike P1). Batch is the fallback.
- New `EngineSession::push_lead_in` with offset correction. Words wholly inside the lead-in are dropped, and a straddling first word is kept.
- `StenoPreviewStatus` and `StreamUpdate.steno_preview` removed.
- The AppKit HUD/editor note is superseded by R2 (Rune in the agent).

## R2c changes

- P1 outcome order matches 12: a qualified buffered-window export counts as streaming; batch only when neither contract qualifies.
- macOS worker backends in M0–M6: `backend-ort` only; `transcribe-cpp`/`whisper-cpp` and the nl-BE selection are deferred until after M6b (ADR-032). Mel wording and batch first-word timing aligned with 05.
