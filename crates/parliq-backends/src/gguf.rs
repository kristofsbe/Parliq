//! `transcribe-cpp-gguf`: every GGUF model transcribe.cpp runs (04 §5, §6.2 "GGUF models"),
//! through one adapter. One file per model, loaded with ggml (Metal on Apple silicon, CPU
//! elsewhere); the architecture comes from the file and must match the manifest's.
//!
//! The adapter is a [`SegmentDecoder`]: [`load`] wraps it in a [`SegmentedEngine`], so batch
//! models decode pause-delimited segments during the hold (ADR-0XX) and every path gets the
//! manifest's lead-in of zeros in front of each segment. Native transcribe.cpp streaming
//! (Parakeet Unified, Nemotron 3.5) is not used yet: those models run segmented too.
//!
//! Per decode: the buffer is padded with zeros to at least [`MIN_DECODE_MS`] (Hex pads every
//! Parakeet clip the same way; short clips otherwise lose words), the language hint is the
//! take's language when the manifest says the model accepts one (mapped through
//! `decoder_config.gguf.language_map`), else the model's default language when it can't
//! detect one, else none. A decode stopped for repetition or at its output cap keeps its
//! partial text (transcribe.cpp 0.4 reports those as errors). Special tags are stripped
//! (04 §2.1).

use parliq_core::{InferenceStats, SampleIndex, Transcript, WordToken};
use parliq_engine::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, InferencePriority,
    PunctuationSupport, SegmentDecoder, StreamingMode, VocabularySupport,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use transcribe_cpp as tc;

pub const ADAPTER_ID: &str = "transcribe-cpp-gguf";
pub const BACKEND: &str = "transcribe-cpp";

/// Shortest buffer a decode gets (zeros appended), as Hex's `MINIMUM_PARAKEET_DURATION`.
pub const MIN_DECODE_MS: u32 = 1_500;
const RATE: u64 = parliq_core::CANONICAL_RATE_HZ as u64;

/// What the adapter reads from `manifest.json` (the registry already verified it and its
/// artifacts; the adapter validates the parts it owns).
#[derive(Clone, Debug)]
pub struct GgufManifest {
    pub id: String,
    pub root_sha256: String,
    pub gguf: PathBuf,
    pub architecture: String,
    pub languages: Vec<String>,
    pub auto_language_detect: bool,
    pub accepts_language_hint: bool,
    pub punctuation: PunctuationSupport,
    pub lead_in_ms: u32,
    /// Take language → the model's runtime code (Nemotron 3.5 wants `en-US` for `en`).
    pub language_map: BTreeMap<String, String>,
}

impl GgufManifest {
    pub fn read(root: &Path) -> Result<Self, EngineError> {
        let bad = |what: &str| EngineError::Load(format!("GGUF manifest: {what}"));
        let text = std::fs::read_to_string(root.join("manifest.json"))
            .map_err(|e| EngineError::Load(format!("manifest.json: {e}")))?;
        let v: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| EngineError::Load(format!("manifest.json: {e}")))?;
        if v["adapter_id"].as_str() != Some(ADAPTER_ID) {
            return Err(bad("adapter_id is not transcribe-cpp-gguf"));
        }
        let ggufs: Vec<&str> = v["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["role"].as_str() == Some("gguf"))
            .filter_map(|a| a["path"].as_str())
            .collect();
        let [gguf] = ggufs.as_slice() else {
            return Err(bad("needs exactly one artifact with role \"gguf\""));
        };
        let g = &v["decoder_config"]["gguf"];
        let architecture = g["architecture"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("decoder_config.gguf.architecture missing"))?
            .to_owned();
        let caps = &v["capabilities"];
        let strings = |x: &serde_json::Value| -> Vec<String> {
            x.as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        };
        let language_map = g["language_map"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect();
        Ok(Self {
            id: v["id"].as_str().unwrap_or_default().to_owned(),
            root_sha256: v["root_sha256"].as_str().unwrap_or_default().to_owned(),
            gguf: root.join(gguf),
            architecture,
            languages: strings(&caps["languages"]),
            auto_language_detect: caps["auto_language_detect"].as_bool().unwrap_or(false),
            accepts_language_hint: caps["accepts_language_hint"].as_bool().unwrap_or(false),
            punctuation: match caps["punctuation"].as_str() {
                Some("none") => PunctuationSupport::None,
                Some("terminal") => PunctuationSupport::Terminal,
                _ => PunctuationSupport::Full,
            },
            lead_in_ms: v["audio"]["lead_in_ms"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| bad("audio.lead_in_ms missing"))?,
            language_map,
        })
    }

    /// The language hint for a take (module docs), or `None` for the model's own detection.
    pub fn hint(&self, take_language: Option<&str>) -> Option<String> {
        if !self.accepts_language_hint {
            return None;
        }
        let supported = |l: &str| self.languages.iter().any(|x| x == "*" || x == l);
        // A BCP 47 tag's primary subtag (`nl-BE` → `nl`) when the full tag isn't listed.
        let pick = take_language.and_then(|l| {
            let primary = l.split(['-', '_']).next().unwrap_or(l);
            [l, primary]
                .into_iter()
                .find(|c| supported(c))
                .map(str::to_owned)
        });
        let lang = match pick {
            Some(l) => l,
            None if self.auto_language_detect => return None,
            None => self
                .languages
                .iter()
                .find(|l| *l == "en")
                .or(self.languages.iter().find(|l| *l != "*"))?
                .clone(),
        };
        Some(self.language_map.get(&lang).cloned().unwrap_or(lang))
    }
}

/// One loaded GGUF model and its one session. Engine thread only.
pub struct GgufDecoder {
    manifest: GgufManifest,
    caps: EngineCapabilities,
    session: RefCell<tc::Session>,
}

impl GgufDecoder {
    pub fn load(root: &Path, threads: Option<usize>) -> Result<Self, EngineError> {
        let manifest = GgufManifest::read(root)?;
        let load = |e: tc::Error| EngineError::Load(format!("{}: {e}", manifest.gguf.display()));
        let model =
            tc::Model::load_with(&manifest.gguf, &tc::ModelOptions::default()).map_err(load)?;
        let arch = model.arch();
        if arch != manifest.architecture {
            return Err(EngineError::Load(format!(
                "GGUF architecture {arch:?}, manifest says {:?}",
                manifest.architecture
            )));
        }
        let session = model
            .session_with(&tc::SessionOptions {
                n_threads: threads.and_then(|t| i32::try_from(t).ok()).unwrap_or(0),
                ..Default::default()
            })
            .map_err(load)?;
        tracing::info!(
            model = manifest.id,
            arch,
            variant = model.variant(),
            backend = model.backend(),
            "GGUF model loaded"
        );
        let caps = EngineCapabilities {
            model_id: manifest.id.clone(),
            model_sha256: manifest.root_sha256.clone(),
            adapter_id: ADAPTER_ID,
            backend: BACKEND,
            streaming: StreamingMode::None,
            languages: manifest.languages.clone(),
            auto_language_detect: manifest.auto_language_detect,
            vocabulary: VocabularySupport::None,
            emits_token_confidence: false,
            emits_alternates: false,
            emits_word_timestamps: true,
            supports_cadence_switch: false,
            concurrent_sessions: 1,
            punctuation: manifest.punctuation,
            lead_in_ms: manifest.lead_in_ms,
        };
        Ok(Self {
            manifest,
            caps,
            session: RefCell::new(session),
        })
    }

    fn run(
        &self,
        samples: &[f32],
        language: Option<String>,
    ) -> Result<tc::Transcript, EngineError> {
        let opts = tc::RunOptions {
            language,
            keep_special_tags: false,
            ..Default::default()
        };
        let mut s = self.session.borrow_mut();
        match s.run(samples, &opts) {
            Ok(t) => Ok(t),
            Err(
                tc::Error::OutputRepetition {
                    partial: Some(p), ..
                }
                | tc::Error::OutputTruncated {
                    partial: Some(p), ..
                },
            ) => {
                tracing::warn!("GGUF decode stopped early; keeping its partial text");
                Ok(*p)
            }
            Err(tc::Error::Aborted { .. }) => Err(EngineError::Cancelled),
            Err(e) => Err(EngineError::Inference(e.to_string())),
        }
    }
}

/// Removes `<|…|>` tags and `<unk>` and collapses the spaces they leave (04 §2.1).
pub fn strip_special(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = if tail.starts_with("<|") {
            tail.find("|>").map(|j| j + 2)
        } else if tail.starts_with("<unk>") {
            Some(5)
        } else {
            None
        };
        match end {
            Some(n) => rest = &tail[n..],
            None => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Builds the transcript on the decoded buffer's timeline: words located in order in the
/// stripped text, their times in samples clamped to `len`.
fn to_transcript(t: tc::Transcript, len: u64) -> Transcript {
    let text = strip_special(&t.text);
    let mut cursor = 0usize;
    let words = t
        .words
        .iter()
        .filter_map(|w| {
            let wt = strip_special(&w.text);
            if wt.is_empty() {
                return None;
            }
            let byte_range = text[cursor..].find(&wt).map(|i| {
                let s = cursor + i;
                cursor = s + wt.len();
                s as u32..cursor as u32
            });
            let ms = |m: i64| (u64::try_from(m).unwrap_or(0) * RATE / 1000).min(len);
            let samples = (w.t1_ms > 0).then(|| {
                let (s, e) = (ms(w.t0_ms), ms(w.t1_ms));
                SampleIndex(s.min(e))..SampleIndex(e)
            });
            Some(WordToken {
                text: wt,
                byte_range,
                samples,
                confidence: None,
                alternates: Default::default(),
                flags: Default::default(),
                speaker: None,
            })
        })
        .collect();
    let us = |ms: f32| (ms > 0.0).then(|| (f64::from(ms) * 1e3) as u64);
    Transcript {
        text,
        words,
        language: t.language.filter(|l| !l.is_empty()),
        audio_end: SampleIndex(len),
        fallback_reason: None,
        stats: InferenceStats {
            frontend_us: us(t.timings.mel_ms),
            encode_us: us(t.timings.encode_ms),
            decode_us: us(t.timings.decode_ms),
            ..Default::default()
        },
    }
}

impl SegmentDecoder for GgufDecoder {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.caps
    }

    /// One second of zeros through the model: Metal pipelines compiled, weights paged in.
    fn prewarm(&self) -> Result<(), EngineError> {
        let zeros = vec![0.0f32; RATE as usize];
        self.run(&zeros, self.manifest.hint(None)).map(|_| ())
    }

    fn decode(
        &self,
        samples: &[f32],
        bias: &BiasContext,
        _priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let min = (u64::from(MIN_DECODE_MS) * RATE / 1000) as usize;
        let len = samples.len() as u64;
        let t = if samples.len() < min {
            let mut padded = samples.to_vec();
            padded.resize(min, 0.0);
            self.run(&padded, self.manifest.hint(bias.language.as_deref()))?
        } else {
            self.run(samples, self.manifest.hint(bias.language.as_deref()))?
        };
        Ok(to_transcript(t, len))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // Protects 04 §2.1 (adapters strip backend special tokens before Transcript.text).
    #[test]
    fn special_tags_are_stripped() {
        for (raw, want) in [
            ("<|en|><|transcribe|> Hello there.", "Hello there."),
            ("a <unk> b", "a b"),
            ("x < y and <b>", "x < y and <b>"),
            ("<|nospeech|>", ""),
        ] {
            assert_eq!(strip_special(raw), want, "{raw:?}");
        }
    }

    fn manifest(hint: bool, detect: bool, langs: &[&str]) -> GgufManifest {
        GgufManifest {
            id: "m".into(),
            root_sha256: String::new(),
            gguf: PathBuf::new(),
            architecture: "x".into(),
            languages: langs.iter().map(|s| (*s).to_owned()).collect(),
            auto_language_detect: detect,
            accepts_language_hint: hint,
            punctuation: PunctuationSupport::Full,
            lead_in_ms: 160,
            language_map: [("en".to_owned(), "en-US".to_owned())].into(),
        }
    }

    // Protects the manifest contract's language rule (04 §6.2 GGUF): a hint only when the
    // model accepts one, BCP 47 tags fall back to their primary subtag, the language map
    // applies, and a model that can't detect gets its default language.
    #[test]
    fn language_hint_rule() {
        let cases: &[(&str, GgufManifest, Option<&str>, Option<&str>)] = &[
            (
                "no hint accepted",
                manifest(false, true, &["en", "nl"]),
                Some("nl"),
                None,
            ),
            (
                "auto-detect, no setting",
                manifest(true, true, &["*"]),
                None,
                None,
            ),
            (
                "any language",
                manifest(true, true, &["*"]),
                Some("nl-BE"),
                Some("nl-BE"),
            ),
            (
                "primary subtag",
                manifest(true, true, &["en", "nl"]),
                Some("nl-BE"),
                Some("nl"),
            ),
            (
                "mapped locale",
                manifest(true, true, &["en", "nl"]),
                Some("en"),
                Some("en-US"),
            ),
            (
                "unsupported → detect",
                manifest(true, true, &["en"]),
                Some("ja"),
                None,
            ),
            (
                "no detect → default",
                manifest(true, false, &["fr", "en"]),
                None,
                Some("en-US"),
            ),
            (
                "no detect, no en",
                manifest(true, false, &["fr", "de"]),
                Some("ja"),
                Some("fr"),
            ),
        ];
        for (name, m, take, want) in cases {
            assert_eq!(m.hint(*take).as_deref(), *want, "{name}");
        }
    }
}
