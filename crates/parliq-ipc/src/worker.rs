//! The worker protocol (02b §Worker protocol): typed commands and replies over the
//! [`frame`](crate::frame) format on two inherited pipes, plus the PCM and result codecs.
//!
//! Startup is one [`WorkerInit`] from the client and one [`WorkerReady`] back; after that
//! every client frame is a [`WorkerCmd`] and every worker frame a [`WorkerResp`]. Stdout
//! carries frames only; diagnostics go to stderr.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use parliq_core::{
    AudioArtifactId, BenchAttemptId, JobId, LeaseId, ModelId, ReleaseFence, SampleIndex, Sha256,
    TakeId, Transcript,
};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::path::PathBuf;

pub const PROTOCOL_MAJOR: u16 = 1;
/// Minor 1: the daily role's take commands and replies (`Take*`), additive.
pub const PROTOCOL_MINOR: u16 = 1;

/// Most PCM frames in one `Samples` (64 KiB of s16 before encoding, 02b chunk limit).
pub const MAX_SAMPLES_FRAMES: u32 = 32_768;
/// Most UTF-8 bytes in one `ResultChunk` / `TextInputChunk`.
pub const MAX_TEXT_CHUNK: usize = 64 * 1024;
/// Largest staged result (02b: 32 MiB).
pub const MAX_RESULT_BYTES: u32 = 32 * 1024 * 1024;
/// Schema of [`WorkerResult`].
pub const RESULT_SCHEMA: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRole {
    Bench,
    /// The resident daily engine for models the agent doesn't run in-process (04 §5.2):
    /// one `Prepare`, then live takes (`TakeBegin` … `TakeEnd`). No idle exit: the agent's
    /// residency ends it (EOF or `Shutdown`) when the model parks.
    Daily,
}

/// What a daily take is for (04 §2.3 priorities the worker can see).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeKind {
    /// A live dictation take.
    #[default]
    Dictation,
    /// Recovery, History re-run or the one fenced replay (`transcribe_batch`).
    Batch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerInit {
    pub protocol_major: u16,
    pub protocol_minor: u16,
    pub nonce: String,
    pub role: WorkerRole,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerReady {
    pub protocol_major: u16,
    pub protocol_minor: u16,
    /// Echo of the client's nonce.
    pub nonce: String,
    /// Adapter ids this build can load (feature-dependent).
    pub capabilities: Vec<String>,
    pub pid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkUnit {
    pub job: JobId,
    pub attempt: Option<BenchAttemptId>,
    pub snapshot_ordinal: u32,
    pub pass: u16,
    pub generation: u64,
    pub lease: LeaseId,
}

/// An agent-resolved, verified model root. The worker gets no authority to name other
/// paths; it checks the root's `manifest.json` against `root_sha256` and `adapter_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedModelInput {
    pub model: ModelId,
    pub root_sha256: Sha256,
    pub adapter_id: String,
    pub root: PathBuf,
}

/// 09 §1 rule 4: normal Labs runs are background; explicit isolated timing is interactive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingMode {
    #[default]
    Background,
    Interactive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerConfig {
    pub schema_version: u16,
    pub timing_mode: TimingMode,
    /// Encoder intra-op threads; `None` lets the backend choose.
    pub engine_threads: Option<u16>,
    /// Run one silent chunk through the engine after load (never scored).
    pub prewarm: bool,
    /// The language every unit's session gets as its hint (BCP 47), as a live take's
    /// `TakeBegin.language`: a History re-run passes the take's own (02b). `None` = the
    /// model's default. Additive (minor 1): older clients omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayMode {
    Offline,
    PacedStream,
    CleanupAb,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputSource {
    Take {
        take: TakeId,
        artifact: AudioArtifactId,
    },
    /// A clip outside History (a fixture, `term-free-guard`).
    External { asset_id: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkInput {
    pub source: InputSource,
    /// Canonical 16 kHz sample count and the SHA-256 of its s16le bytes.
    pub audio_samples: u64,
    pub audio_sha256: Sha256,
    /// Offset of the (recorded or synthetic) key-up from the clip start.
    pub key_up_offset_ms: Option<f64>,
    pub replay_mode: ReplayMode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WorkerCmd {
    Prepare {
        job: JobId,
        model: VerifiedModelInput,
        config: WorkerConfig,
    },
    Start {
        unit: WorkUnit,
        input: WorkInput,
    },
    Samples {
        unit: WorkUnit,
        start: SampleIndex,
        frames: u32,
        pcm_s16le_base64: String,
    },
    TextInputChunk {
        unit: WorkUnit,
        offset: u32,
        utf8: String,
    },
    EndTextInput {
        unit: WorkUnit,
        length: u32,
        digest: Sha256,
    },
    EndInput {
        unit: WorkUnit,
        fence: ReleaseFence,
    },
    Pause {
        job: JobId,
        generation: u64,
    },
    Resume {
        job: JobId,
        generation: u64,
    },
    Cancel {
        job: JobId,
        generation: u64,
    },
    ResultCommitted {
        unit: WorkUnit,
    },
    /// Daily role (minor 1): starts one take's session on the prepared engine. The worker
    /// generates the manifest's lead-in itself (04 §2.2), so samples start at `SampleIndex(0)`.
    TakeBegin {
        take: TakeId,
        kind: TakeKind,
        /// The take's language setting (BCP 47), or `None` for the model's default.
        language: Option<String>,
    },
    /// The take's next contiguous canonical samples. No credit: a live take can't wait.
    TakeSamples {
        take: TakeId,
        start: SampleIndex,
        frames: u32,
        pcm_s16le_base64: String,
    },
    /// Finalizes the take through `fence`; the worker answers with the take's result frames
    /// or `TakeFailed`.
    TakeEnd {
        take: TakeId,
        fence: ReleaseFence,
    },
    /// Drops the take's session (abandoned or cancelled press).
    TakeCancel {
        take: TakeId,
    },
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerError {
    Unsupported,
    Protocol,
    InvalidInput,
    ModelLoad,
    Runtime,
    Resource,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WorkerResp {
    Prepared {
        job: JobId,
        load_us: u64,
        /// The backend runtime and version, for the scorecard (minor addition).
        #[serde(default)]
        runtime: String,
    },
    Credit {
        unit: WorkUnit,
        frames: u32,
    },
    Progress {
        unit: WorkUnit,
        through: SampleIndex,
    },
    Paused {
        job: JobId,
        generation: u64,
        through: Option<SampleIndex>,
    },
    ResultBegin {
        unit: WorkUnit,
        length: u32,
        digest: Sha256,
    },
    ResultChunk {
        unit: WorkUnit,
        offset: u32,
        utf8: String,
    },
    ResultEnd {
        unit: WorkUnit,
    },
    Cancelled {
        job: JobId,
        generation: u64,
    },
    Failed {
        job: JobId,
        unit: Option<WorkUnit>,
        code: WorkerError,
        detail: String,
    },
    /// Daily role: the take's display-only preview (05 §6.2) changed. Never part of the
    /// result.
    TakePreview {
        take: TakeId,
        stable: String,
        tentative: String,
        stable_through: SampleIndex,
    },
    /// Daily role: a take's [`WorkerResult`], staged like a unit's (length, digest, chunks).
    TakeResultBegin {
        take: TakeId,
        length: u32,
        digest: Sha256,
    },
    TakeResultChunk {
        take: TakeId,
        offset: u32,
        utf8: String,
    },
    TakeResultEnd {
        take: TakeId,
    },
    TakeFailed {
        take: TakeId,
        code: WorkerError,
        detail: String,
    },
    Exiting,
}

/// Process footprint and resource counters sampled by the worker after a unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Footprint {
    /// macOS `phys_footprint`; resident set size elsewhere. Bytes.
    pub current: Option<u64>,
    /// Lifetime peak of the same measure, where the OS reports one. Bytes.
    pub peak: Option<u64>,
    /// The worker process's cumulative user + system CPU time, ns (rusage; a 1.x minor
    /// addition, defaulted).
    #[serde(default)]
    pub cpu_ns: Option<u64>,
    /// Cumulative process-billed energy, nJ (macOS `ri_energy_nj`; not SoC energy, 10 §2.1).
    /// `None` where the OS has no per-process counter.
    #[serde(default)]
    pub energy_nj: Option<u64>,
}

/// Where a unit's time went, measured inside the worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnitTiming {
    pub audio_samples: u64,
    /// Wall time inside backend calls (`push_lead_in`, every `push`, `finalize`).
    pub compute_us: u64,
    /// `EndInput` received → transcript ready: the simulated key-up → text.
    pub keyup_to_text_us: u64,
    /// `compute_us / audio duration`.
    pub rtf: f64,
}

/// The versioned value a unit returns, staged as hashed UTF-8 chunks (02b).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkerResult {
    pub schema_version: u16,
    pub transcript: Transcript,
    pub timing: UnitTiming,
    pub footprint: Footprint,
    /// The QoS the job thread actually ran at (09 §1 rule 4: recorded with each attempt).
    pub effective_qos: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CodecError {
    #[error("PCM payload is not valid base64")]
    Base64,
    #[error("PCM payload holds {got} frames, header says {want}")]
    FrameCount { got: usize, want: u32 },
    #[error("{0} PCM frames exceed the {MAX_SAMPLES_FRAMES}-frame limit")]
    TooManyFrames(usize),
    #[error("result of {0} bytes exceeds the staging limit")]
    ResultTooLarge(usize),
    #[error("result chunk at {got}, expected offset {want}")]
    ResultGap { got: u32, want: u32 },
    #[error("result length or digest mismatch")]
    ResultDigest,
    #[error("result body: {0}")]
    ResultJson(String),
}

/// Canonical PCM (`i16`) as padded base64 of little-endian bytes.
pub fn encode_pcm(samples: &[i16]) -> Result<String, CodecError> {
    if samples.len() > MAX_SAMPLES_FRAMES as usize {
        return Err(CodecError::TooManyFrames(samples.len()));
    }
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    Ok(B64.encode(bytes))
}

/// Decodes a `Samples` payload, checking it holds exactly `frames` samples.
pub fn decode_pcm(b64: &str, frames: u32) -> Result<Vec<i16>, CodecError> {
    if frames > MAX_SAMPLES_FRAMES {
        return Err(CodecError::TooManyFrames(frames as usize));
    }
    let bytes = B64.decode(b64).map_err(|_| CodecError::Base64)?;
    if bytes.len() != frames as usize * 2 {
        return Err(CodecError::FrameCount {
            got: bytes.len() / 2,
            want: frames,
        });
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect())
}

/// SHA-256 of canonical s16le PCM, as in `WorkInput::audio_sha256`.
pub fn pcm_sha256(samples: &[i16]) -> Sha256 {
    let mut h = sha2::Sha256::new();
    for s in samples {
        h.update(s.to_le_bytes());
    }
    Sha256(h.finalize().into())
}

/// Incremental [`pcm_sha256`] over `Samples` chunks as they arrive.
#[derive(Clone, Default)]
pub struct PcmDigest(sha2::Sha256);

impl PcmDigest {
    pub fn update(&mut self, samples: &[i16]) {
        for s in samples {
            self.0.update(s.to_le_bytes());
        }
    }
    pub fn finish(self) -> Sha256 {
        Sha256(self.0.finalize().into())
    }
}

fn sha256(bytes: &[u8]) -> Sha256 {
    Sha256(sha2::Sha256::digest(bytes).into())
}

/// `(length, digest, [(offset, chunk)])` of a staged result.
type Staged = (u32, Sha256, Vec<(u32, String)>);

/// A result's staged form: its JSON length and digest, and the JSON in chunks of at most
/// [`MAX_TEXT_CHUNK`] bytes on UTF-8 boundaries, each with its offset.
fn staged(result: &WorkerResult) -> Result<Staged, CodecError> {
    let json = serde_json::to_string(result).map_err(|e| CodecError::ResultJson(e.to_string()))?;
    if json.len() > MAX_RESULT_BYTES as usize {
        return Err(CodecError::ResultTooLarge(json.len()));
    }
    let mut chunks = Vec::new();
    let mut at = 0;
    while at < json.len() {
        let mut end = (at + MAX_TEXT_CHUNK).min(json.len());
        while !json.is_char_boundary(end) {
            end -= 1;
        }
        chunks.push((at as u32, json[at..end].to_owned()));
        at = end;
    }
    Ok((json.len() as u32, sha256(json.as_bytes()), chunks))
}

/// Splits a result into `ResultBegin`, chunks on UTF-8 boundaries, and `ResultEnd`.
pub fn result_frames(unit: WorkUnit, result: &WorkerResult) -> Result<Vec<WorkerResp>, CodecError> {
    let (length, digest, chunks) = staged(result)?;
    let mut out = vec![WorkerResp::ResultBegin {
        unit,
        length,
        digest,
    }];
    out.extend(
        chunks
            .into_iter()
            .map(|(offset, utf8)| WorkerResp::ResultChunk { unit, offset, utf8 }),
    );
    out.push(WorkerResp::ResultEnd { unit });
    Ok(out)
}

/// A daily take's result as `TakeResultBegin`, chunks and `TakeResultEnd` (same staging).
pub fn take_result_frames(
    take: TakeId,
    result: &WorkerResult,
) -> Result<Vec<WorkerResp>, CodecError> {
    let (length, digest, chunks) = staged(result)?;
    let mut out = vec![WorkerResp::TakeResultBegin {
        take,
        length,
        digest,
    }];
    out.extend(
        chunks
            .into_iter()
            .map(|(offset, utf8)| WorkerResp::TakeResultChunk { take, offset, utf8 }),
    );
    out.push(WorkerResp::TakeResultEnd { take });
    Ok(out)
}

/// Client-side staging of one result: contiguous chunks, then length and digest checks.
#[derive(Debug)]
pub struct ResultAssembler {
    length: u32,
    digest: Sha256,
    buf: String,
}

impl ResultAssembler {
    pub fn begin(length: u32, digest: Sha256) -> Result<Self, CodecError> {
        if length > MAX_RESULT_BYTES {
            return Err(CodecError::ResultTooLarge(length as usize));
        }
        Ok(Self {
            length,
            digest,
            buf: String::new(),
        })
    }

    pub fn chunk(&mut self, offset: u32, utf8: &str) -> Result<(), CodecError> {
        if offset as usize != self.buf.len() {
            return Err(CodecError::ResultGap {
                got: offset,
                want: self.buf.len() as u32,
            });
        }
        if self.buf.len() + utf8.len() > self.length as usize {
            return Err(CodecError::ResultDigest);
        }
        self.buf.push_str(utf8);
        Ok(())
    }

    pub fn finish(self) -> Result<WorkerResult, CodecError> {
        if self.buf.len() != self.length as usize || sha256(self.buf.as_bytes()) != self.digest {
            return Err(CodecError::ResultDigest);
        }
        serde_json::from_str(&self.buf).map_err(|e| CodecError::ResultJson(e.to_string()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn unit() -> WorkUnit {
        WorkUnit {
            job: JobId::new(),
            attempt: None,
            snapshot_ordinal: 0,
            pass: 0,
            generation: 1,
            lease: LeaseId::new(),
        }
    }

    // 02b staging: a result split across chunks reassembles only when contiguous and its
    // length and digest match; a gap or a tampered chunk fails closed.
    #[test]
    fn result_staging_fails_closed() {
        let text = "é".repeat(MAX_TEXT_CHUNK); // multi-byte, so chunk ends need care
        let result = WorkerResult {
            schema_version: RESULT_SCHEMA,
            transcript: Transcript {
                text,
                words: Vec::new(),
                language: Some("en".into()),
                audio_end: SampleIndex(16_000),
                fallback_reason: None,
                stats: Default::default(),
            },
            timing: UnitTiming::default(),
            footprint: Footprint::default(),
            effective_qos: "background".into(),
        };
        let frames = result_frames(unit(), &result).unwrap();
        assert!(frames.len() > 3);
        let assemble = |frames: &[WorkerResp]| -> Result<WorkerResult, CodecError> {
            let mut a = None;
            for f in frames {
                match f {
                    WorkerResp::ResultBegin { length, digest, .. } => {
                        a = Some(ResultAssembler::begin(*length, *digest)?)
                    }
                    WorkerResp::ResultChunk { offset, utf8, .. } => {
                        a.as_mut().unwrap().chunk(*offset, utf8)?
                    }
                    _ => {}
                }
            }
            a.unwrap().finish()
        };
        assert_eq!(assemble(&frames).unwrap(), result);

        let mut gap = frames.clone();
        gap.remove(2);
        assert!(matches!(assemble(&gap), Err(CodecError::ResultGap { .. })));

        let mut tampered = frames.clone();
        if let WorkerResp::ResultChunk { utf8, .. } = &mut tampered[1] {
            *utf8 = utf8.replacen('é', "e!", 1);
        }
        assert_eq!(assemble(&tampered), Err(CodecError::ResultDigest));
    }

    // 02b Samples codec: the header frame count must match the payload exactly.
    #[test]
    fn pcm_payload_matches_header() {
        let pcm = [0i16, 1, -1, i16::MAX, i16::MIN];
        let b64 = encode_pcm(&pcm).unwrap();
        assert_eq!(decode_pcm(&b64, 5).unwrap(), pcm);
        assert!(matches!(
            decode_pcm(&b64, 4),
            Err(CodecError::FrameCount { .. })
        ));
        assert_eq!(decode_pcm("%%%", 1), Err(CodecError::Base64));
        assert!(encode_pcm(&vec![0; MAX_SAMPLES_FRAMES as usize + 1]).is_err());
    }
}
