//! `manifest.json` schema v1 (04 §6.2): parsing, validation and the root digest.

use parliq_core::{ModelId, Sha256};
use serde::{Deserialize, Serialize};
use sha2::Digest;

/// The only manifest schema this build reads.
pub const SCHEMA_VERSION: u32 = 1;
/// Files the registry writes next to the artifacts; an artifact may not use these names.
pub const MANIFEST_FILE: &str = "manifest.json";
pub const RECEIPT_FILE: &str = "receipt.verified.json";
/// Upper bound on the engine lead-in (03/04: a short deterministic zero run, 160 ms today).
pub const MAX_LEAD_IN_MS: u32 = 2_000;
/// Canonical capture rate (02); every v1 manifest is 16 kHz.
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// One model's adapter contract and pinned files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: ModelId,
    pub display_name: String,
    /// The adapter that runs this model (04 §3.2); the agent refuses ids it doesn't implement.
    pub adapter_id: String,
    pub family: String,
    pub backend: String,
    pub license: License,
    pub source: Source,
    /// Catalog models only: where the pinned files are fetched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<Download>,
    /// Checked by the adapter, not the registry.
    #[serde(default)]
    pub capabilities: serde_json::Value,
    pub audio: Audio,
    #[serde(default)]
    pub streaming_config: serde_json::Value,
    #[serde(default)]
    pub decoder_config: serde_json::Value,
    pub artifacts: Vec<Artifact>,
    /// See [`root_sha256`].
    pub root_sha256: Sha256,
    /// What Settings › Model shows beyond the contract: published error rates and speed,
    /// each with its source (display only, never read by an adapter). Additive to v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
}

/// Published figures about a model, as its publisher (or the cited source) states them.
/// Nothing here is a Parliq measurement: `xtask perf` and Labs make those.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Card {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_rates: Vec<PublishedRate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<PublishedSpeed>,
    /// The pinned page the license and figures were read from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

/// One published error rate (lower is better).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublishedRate {
    /// `wer` or `cer`.
    pub metric: String,
    pub percent: f64,
    pub language: String,
    /// The dataset and split, when the source names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    /// Plain text naming where the figure comes from.
    pub source: String,
}

impl PublishedRate {
    /// `1.60 % WER (en, LibriSpeech test-clean)`.
    pub fn label(&self) -> String {
        let data = match &self.dataset {
            Some(d) => format!("{}, {d}", self.language),
            None => self.language.clone(),
        };
        format!(
            "{:.2} % {} ({data})",
            self.percent,
            self.metric.to_uppercase()
        )
    }
}

/// An upstream speed figure (times real time) whose hardware and method are its source's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublishedSpeed {
    pub realtime: String,
    pub source: String,
}

/// The capability fields the registry and Settings read (04 §6.2 `capabilities`); the
/// adapter checks the rest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// ISO codes, or `*` for any language.
    pub languages: Vec<String>,
    /// Transcribes while the key is held (`cache_aware`, `native`, `buffered`); `none` is
    /// a batch model that transcribes after release.
    pub streams: bool,
    pub auto_language_detect: bool,
    /// Takes a language hint (a prompt or a decoder token).
    pub accepts_language_hint: bool,
}

impl Caps {
    /// The language choices Settings offers: `auto` when the model detects the language
    /// or declares none, then its languages when it takes a hint. Empty when there is
    /// nothing to choose (one language, or no hint input).
    pub fn language_choices(&self) -> Vec<String> {
        if !self.accepts_language_hint {
            return Vec::new();
        }
        let listed: Vec<&String> = self.languages.iter().filter(|l| *l != "*").collect();
        let mut out = Vec::new();
        if self.auto_language_detect || listed.is_empty() {
            out.push("auto".to_owned());
        }
        out.extend(listed.into_iter().cloned());
        if out.len() <= 1 { Vec::new() } else { out }
    }

    /// `choice` if this model offers it, else `None` (auto): a model switch never keeps a
    /// language the new model can't take.
    pub fn language_for(&self, choice: Option<&str>) -> Option<String> {
        let c = choice?;
        self.language_choices()
            .into_iter()
            .find(|l| l == c && l != "auto")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct License {
    pub upstream: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub upstream_repo: String,
    pub upstream_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converter_version: Option<String>,
}

/// A pinned HTTPS prefix; an artifact's URL is `base_url` + its `path`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Download {
    pub base_url: String,
}

/// The front-end contract. The registry reads `sample_rate` and `lead_in_ms`; the rest
/// is kept verbatim for the adapter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Audio {
    pub sample_rate: u32,
    /// Digital zeros the engine prepends on every path (AGENTS.md first-word rule).
    pub lead_in_ms: u32,
    #[serde(flatten)]
    pub rest: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub role: String,
    /// Relative to the model directory, `/`-separated.
    pub path: String,
    pub bytes: u64,
    pub sha256: Sha256,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ManifestError {
    #[error("manifest schema v{0} is not supported (this build reads v{SCHEMA_VERSION})")]
    Schema(u32),
    #[error("`{0}` is empty")]
    Empty(&'static str),
    #[error("the manifest lists no artifacts")]
    NoArtifacts,
    #[error("artifact path {0:?} is not a plain relative path")]
    BadPath(String),
    #[error("artifact path {0:?} is listed twice")]
    DuplicatePath(String),
    #[error("root_sha256 is {declared}, the artifacts give {computed}")]
    RootMismatch { declared: Sha256, computed: Sha256 },
    #[error("sample rate {0} Hz is not supported (v1 is {SAMPLE_RATE_HZ} Hz)")]
    SampleRate(u32),
    #[error("lead_in_ms {0} is over {MAX_LEAD_IN_MS}")]
    LeadIn(u32),
    #[error("download base_url {0:?} must be an https:// prefix ending in `/`")]
    InsecureUrl(String),
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let m: Manifest = serde_json::from_str(text)?;
        m.validate()?;
        Ok(m)
    }

    /// Structural checks that need no files: schema, paths, root digest, audio bounds.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(ManifestError::Schema(self.schema_version));
        }
        for (name, v) in [
            ("display_name", &self.display_name),
            ("adapter_id", &self.adapter_id),
            ("family", &self.family),
            ("backend", &self.backend),
            ("source.upstream_repo", &self.source.upstream_repo),
        ] {
            if v.trim().is_empty() {
                return Err(ManifestError::Empty(name));
            }
        }
        if self.artifacts.is_empty() {
            return Err(ManifestError::NoArtifacts);
        }
        let mut seen = std::collections::HashSet::new();
        for a in &self.artifacts {
            if !plain_relative(&a.path) {
                return Err(ManifestError::BadPath(a.path.clone()));
            }
            if !seen.insert(a.path.as_str()) {
                return Err(ManifestError::DuplicatePath(a.path.clone()));
            }
        }
        let computed = root_sha256(&self.artifacts);
        if computed != self.root_sha256 {
            return Err(ManifestError::RootMismatch {
                declared: self.root_sha256,
                computed,
            });
        }
        if self.audio.sample_rate != SAMPLE_RATE_HZ {
            return Err(ManifestError::SampleRate(self.audio.sample_rate));
        }
        if self.audio.lead_in_ms > MAX_LEAD_IN_MS {
            return Err(ManifestError::LeadIn(self.audio.lead_in_ms));
        }
        if let Some(d) = &self.download
            && !(d.base_url.starts_with("https://") && d.base_url.ends_with('/'))
        {
            return Err(ManifestError::InsecureUrl(d.base_url.clone()));
        }
        Ok(())
    }

    pub fn total_bytes(&self) -> u64 {
        self.artifacts.iter().map(|a| a.bytes).sum()
    }

    /// The capability fields Settings and the registry read (absent fields read false).
    pub fn caps(&self) -> Caps {
        let c = &self.capabilities;
        Caps {
            languages: c["languages"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|l| l.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            streams: !matches!(c["streaming"].as_str(), None | Some("none")),
            auto_language_detect: c["auto_language_detect"].as_bool().unwrap_or(false),
            accepts_language_hint: c["accepts_language_hint"].as_bool().unwrap_or(false),
        }
    }

    /// The digest History records with every take (`ModelRef.sha256`).
    pub fn model_ref(&self) -> crate::ModelRef {
        crate::ModelRef {
            id: self.id.clone(),
            sha256: self.root_sha256,
        }
    }
}

/// Why a manifest file couldn't be read.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("malformed manifest: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid manifest: {0}")]
    Invalid(#[from] ManifestError),
}

/// SHA-256 over `"<sha256-hex>  <path>\n"` lines sorted by path bytes, i.e. what
/// `sha256sum <files> | LC_ALL=C sort -k2 | sha256sum` prints from the model directory.
pub fn root_sha256(artifacts: &[Artifact]) -> Sha256 {
    let mut lines: Vec<(&str, String)> = artifacts
        .iter()
        .map(|a| (a.path.as_str(), format!("{}  {}\n", a.sha256, a.path)))
        .collect();
    lines.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut h = sha2::Sha256::new();
    for (_, l) in &lines {
        h.update(l.as_bytes());
    }
    Sha256(h.finalize().into())
}

/// `a/b/c.bin`: no root, no `.`/`..`/empty components, no backslash or control
/// characters, and not one of the registry's own files.
fn plain_relative(path: &str) -> bool {
    !path.is_empty()
        && path != MANIFEST_FILE
        && path != RECEIPT_FILE
        && !path.chars().any(|c| c == '\\' || c.is_control())
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
        && !path.contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn art(path: &str, byte: u8) -> Artifact {
        Artifact {
            role: "encoder".into(),
            path: path.into(),
            bytes: 1,
            sha256: Sha256(sha2::Sha256::digest([byte]).into()),
        }
    }

    fn manifest(artifacts: Vec<Artifact>) -> Manifest {
        Manifest {
            schema_version: 1,
            id: ModelId::new("test-model").unwrap(),
            display_name: "Test".into(),
            adapter_id: "test-adapter".into(),
            family: "fastconformer-rnnt".into(),
            backend: "coreml-ane".into(),
            license: License {
                upstream: "MIT".into(),
                export: None,
            },
            source: Source {
                upstream_repo: "x/y".into(),
                upstream_sha: "abc".into(),
                export_repo: None,
                export_sha: None,
                converter_version: None,
            },
            download: None,
            capabilities: serde_json::Value::Null,
            audio: Audio {
                sample_rate: 16_000,
                lead_in_ms: 160,
                rest: Default::default(),
            },
            streaming_config: serde_json::Value::Null,
            decoder_config: serde_json::Value::Null,
            root_sha256: root_sha256(&artifacts),
            artifacts,
            card: None,
        }
    }

    // AC-18.2 (04 §6.2): a manifest that could escape the model dir or misstate its pins is refused, each rule with its own typed error.
    #[test]
    fn validation_table() {
        let ok = manifest(vec![art("a/b.bin", 1), art("c.json", 2)]);
        assert_eq!(ok.validate(), Ok(()));
        type Edit = Box<dyn Fn(&mut Manifest)>;
        let cases: Vec<(&str, Edit, ManifestError)> = vec![
            (
                "schema",
                Box::new(|m| m.schema_version = 2),
                ManifestError::Schema(2),
            ),
            (
                "empty adapter",
                Box::new(|m| m.adapter_id = " ".into()),
                ManifestError::Empty("adapter_id"),
            ),
            (
                "no artifacts",
                Box::new(|m| m.artifacts.clear()),
                ManifestError::NoArtifacts,
            ),
            (
                "rate",
                Box::new(|m| m.audio.sample_rate = 48_000),
                ManifestError::SampleRate(48_000),
            ),
            (
                "lead-in",
                Box::new(|m| m.audio.lead_in_ms = 5_000),
                ManifestError::LeadIn(5_000),
            ),
            (
                "http",
                Box::new(|m| {
                    m.download = Some(Download {
                        base_url: "http://example.org/".into(),
                    })
                }),
                ManifestError::InsecureUrl("http://example.org/".into()),
            ),
        ];
        for (name, edit, want) in cases {
            let mut m = ok.clone();
            edit(&mut m);
            assert_eq!(m.validate(), Err(want), "{name}");
        }
        for bad in [
            "/abs",
            "../up",
            "a/../b",
            "a//b",
            "./a",
            "a\\b",
            "C:x",
            "",
            "manifest.json",
        ] {
            let mut m = manifest(vec![art(bad, 1)]);
            m.root_sha256 = root_sha256(&m.artifacts);
            assert_eq!(
                m.validate(),
                Err(ManifestError::BadPath(bad.into())),
                "{bad:?}"
            );
        }
        let dup = manifest(vec![art("a", 1), art("a", 2)]);
        assert_eq!(
            dup.validate(),
            Err(ManifestError::DuplicatePath("a".into()))
        );
        let mut tampered = ok.clone();
        tampered.artifacts[0].sha256 = Sha256([0; 32]);
        assert!(matches!(
            tampered.validate(),
            Err(ManifestError::RootMismatch { .. })
        ));
    }

    // AC-13.1: the model SHA stored with every take is order-free and matches the
    // documented `sha256sum | sort | sha256sum` recipe.
    #[test]
    fn root_digest_is_order_free_and_documented() {
        let a = [art("b", 1), art("a", 2)];
        let b = [art("a", 2), art("b", 1)];
        assert_eq!(root_sha256(&a), root_sha256(&b));
        let text = format!("{}  a\n{}  b\n", b[0].sha256, b[1].sha256);
        assert_eq!(
            root_sha256(&a),
            Sha256(sha2::Sha256::digest(text.as_bytes()).into())
        );
    }
}
