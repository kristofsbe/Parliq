//! GGUF models run by `transcribe.cpp` (04 §6.2 GGUF contract, ADR-111 "models from Hugging
//! Face"): the one adapter id, the architectures it runs, a bounded header reader, and the
//! manifest a user-added file gets.
//!
//! A GGUF model's manifest has one artifact (`role: "gguf"`), `adapter_id`
//! [`ADAPTER_ID`], `backend` [`BACKEND`], `family` = the file's `general.architecture`, and
//! `decoder_config.gguf = { architecture, variant }` (`variant` = the quantization, e.g.
//! `q8_0`). `capabilities` carries `streaming` (`none` | `native`), `languages`,
//! `auto_language_detect` and `accepts_language_hint`.
//!
//! The header comes from a person's disk or a Hugging Face repository and may be anything:
//! every count and length is bounded, and a prefix that ends early yields what it holds.

use super::manifest::{
    Artifact, Audio, Download, License, Manifest, SAMPLE_RATE_HZ, SCHEMA_VERSION, Source,
    root_sha256,
};
use parliq_core::{ModelId, Sha256};
use std::collections::BTreeMap;

/// The adapter that runs every GGUF model (the daily `parliq-worker`'s transcribe.cpp
/// backend; Labs uses the same one).
pub const ADAPTER_ID: &str = "transcribe-cpp-gguf";
pub const BACKEND: &str = "transcribe-cpp";
/// The deterministic zero lead-in every GGUF model gets (03, AGENTS.md first-word rule):
/// the transcribe.cpp engine's value, the same as the Core ML default's.
pub const GGUF_LEAD_IN_MS: u32 = 160;
/// The one artifact role of a GGUF manifest.
pub const ROLE: &str = "gguf";
/// `source.export_repo` of a file added from disk (no download URL).
pub const LOCAL_FILE: &str = "local-file";

/// `general.architecture` values the transcribe.cpp backend runs, with display names.
/// Keep in step with transcribe-cpp 0.4.1 (the version the worker backend pins) and Hex's
/// `custom_models::ARCHITECTURES` (anomalyco/hex@4c07a74, which lists the first six; its
/// catalog also runs `granite_speech5_ctc`). A new family needs an adapter first.
pub const SUPPORTED_ARCHITECTURES: &[(&str, &str)] = &[
    ("parakeet", "Parakeet"),
    ("whisper", "Whisper"),
    ("qwen3_asr", "Qwen3-ASR"),
    ("cohere_asr", "Cohere Transcribe"),
    ("sensevoice", "SenseVoice"),
    ("gigaam", "GigaAM"),
    ("granite_speech5_ctc", "Granite Speech 5"),
];

/// Families with no language input (their heads hear the language themselves); the others
/// take a hint (Hex `takes_language_hint`).
const NO_HINT: &[&str] = &["parakeet", "gigaam", "granite_speech5_ctc"];

/// How much of a file the header reader looks at: a speech model's header is mostly its
/// tokenizer, which comes after the keys we read.
pub const HEADER_PREFIX: u64 = 16 << 20;

const MAGIC: &[u8; 4] = b"GGUF";
const MAX_KEYS: u64 = 1 << 20;
const MAX_TENSORS: u64 = 1 << 20;
const MAX_STRING: u64 = 1 << 24;
const MAX_ARRAY: u64 = 1 << 26;
/// String arrays longer than this are skipped (tokenizer vocabularies), not kept.
const MAX_KEPT_ARRAY: u64 = 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GgufError {
    #[error("it isn't a GGUF file")]
    NotGguf,
    #[error("it is GGUF version {0}; Parliq reads versions 2 and 3")]
    Version(u32),
    #[error("its header is too large to be a speech model")]
    TooLarge,
    #[error("its header ends before general.architecture")]
    Truncated,
    #[error("it has no general.architecture, so Parliq can't tell which model family it is")]
    NoArchitecture,
    #[error("this model's architecture ({0}) isn't supported yet (needs an adapter)")]
    Unsupported(String),
    #[error("the file name {0:?} can't go in a download URL (letters, digits, . _ - / only)")]
    BadName(String),
    #[error("not a GGUF manifest: {0}")]
    Manifest(String),
}

/// What the registry reads from a GGUF header: its string, bool and short string-array
/// keys. Tokenizer arrays and tensors are skipped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GgufHeader {
    pub version: u32,
    pub tensors: u64,
    pub strings: BTreeMap<String, String>,
    pub bools: BTreeMap<String, bool>,
    pub u32s: BTreeMap<String, u32>,
    pub string_arrays: BTreeMap<String, Vec<String>>,
    /// Every key was read (false: the prefix ended first).
    pub complete: bool,
}

impl GgufHeader {
    pub fn string(&self, key: &str) -> Option<&str> {
        self.strings
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }

    pub fn architecture(&self) -> Option<&str> {
        self.string("general.architecture")
    }

    /// The declared languages that look like ISO codes (`en`, `yue`, `pt-BR`); others drop.
    pub fn languages(&self) -> Vec<String> {
        self.string_arrays
            .get("general.languages")
            .map(|v| {
                v.iter()
                    .map(|l| l.trim().to_owned())
                    .filter(|l| iso_like(l))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn lang_detect(&self) -> bool {
        self.bools
            .get("stt.capability.lang_detect")
            .copied()
            .unwrap_or(false)
    }

    /// The quantization from `general.file_type` (llama.cpp's `LLAMA_FTYPE` numbering).
    pub fn file_type(&self) -> Option<&'static str> {
        Some(match self.u32s.get("general.file_type")? {
            0 => "f32",
            1 => "f16",
            2 => "q4_0",
            3 => "q4_1",
            7 => "q8_0",
            8 => "q5_0",
            9 => "q5_1",
            10 => "q2_k",
            11 => "q3_k_s",
            12 => "q3_k_m",
            13 => "q3_k_l",
            14 => "q4_k_s",
            15 => "q4_k_m",
            16 => "q5_k_s",
            17 => "q5_k_m",
            18 => "q6_k",
            32 => "bf16",
            _ => return None,
        })
    }
}

/// `en`, `yue`, `pt-BR`, `zh-Hant`: 2–3 lowercase letters, optionally a region or script.
fn iso_like(l: &str) -> bool {
    let (lang, rest) = l.split_once('-').unwrap_or((l, ""));
    (2..=3).contains(&lang.len())
        && lang.bytes().all(|b| b.is_ascii_lowercase())
        && (rest.is_empty() || (rest.len() <= 4 && rest.bytes().all(|b| b.is_ascii_alphanumeric())))
}

/// Reads the header from the first bytes of a GGUF file. `prefix` may be the whole file or
/// a range read; a prefix that ends after `general.architecture` returns what it holds
/// (`complete: false`).
pub fn parse_header(prefix: &[u8]) -> Result<GgufHeader, GgufError> {
    let mut r = Cursor { buf: prefix, at: 0 };
    let magic = r.take(4).ok_or(GgufError::NotGguf)?;
    if magic != MAGIC {
        return Err(GgufError::NotGguf);
    }
    let version = r.u32().ok_or(GgufError::NotGguf)?;
    if !(2..=3).contains(&version) {
        return Err(GgufError::Version(version));
    }
    let tensors = r.u64().ok_or(GgufError::Truncated)?;
    let keys = r.u64().ok_or(GgufError::Truncated)?;
    if tensors > MAX_TENSORS || keys > MAX_KEYS {
        return Err(GgufError::TooLarge);
    }
    let mut h = GgufHeader {
        version,
        tensors,
        ..GgufHeader::default()
    };
    let mut complete = true;
    for _ in 0..keys {
        match read_kv(&mut r, &mut h) {
            Ok(()) => {}
            Err(KvError::End) => {
                complete = false;
                break;
            }
            Err(KvError::Bad) => return Err(GgufError::TooLarge),
        }
    }
    h.complete = complete;
    if h.architecture().is_none() {
        return Err(if complete {
            GgufError::NoArchitecture
        } else {
            GgufError::Truncated
        });
    }
    Ok(h)
}

/// Reads the first [`HEADER_PREFIX`] bytes of a file and parses them.
pub fn read_file_header(path: &std::path::Path) -> Result<GgufHeader, std::io::Error> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)?
        .take(HEADER_PREFIX)
        .read_to_end(&mut buf)?;
    parse_header(&buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// The architecture if transcribe.cpp runs it.
pub fn supported(h: &GgufHeader) -> Result<&'static str, GgufError> {
    let arch = h.architecture().ok_or(GgufError::NoArchitecture)?;
    SUPPORTED_ARCHITECTURES
        .iter()
        .find(|(a, _)| *a == arch)
        .map(|(a, _)| *a)
        .ok_or_else(|| GgufError::Unsupported(arch.to_owned()))
}

/// The family's display name (`Whisper`), or the raw architecture.
pub fn family_name(arch: &str) -> &str {
    SUPPORTED_ARCHITECTURES
        .iter()
        .find(|(a, _)| *a == arch)
        .map_or(arch, |(_, n)| n)
}

/// The quantization in a file name: `whisper-tiny.en-Q8_0.gguf` → `q8_0`,
/// `ggml-model-q5_0.bin` → `q5_0`.
pub fn quant_from_name(name: &str) -> Option<String> {
    const QUANTS: &[&str] = &[
        "q4_k_m", "q4_k_s", "q5_k_m", "q5_k_s", "q3_k_m", "q3_k_s", "q3_k_l", "q2_k", "q6_k",
        "q4_k", "q5_k", "q8_0", "q5_0", "q5_1", "q4_0", "q4_1", "bf16", "f16", "f32",
    ];
    let base = name.rsplit('/').next()?.to_ascii_lowercase();
    let stem = base
        .strip_suffix(".gguf")
        .or_else(|| base.strip_suffix(".bin"))
        .unwrap_or(&base);
    QUANTS
        .iter()
        .find(|q| {
            stem.ends_with(&format!("-{q}"))
                || stem.ends_with(&format!(".{q}"))
                || stem.ends_with(&format!("_{q}"))
        })
        .map(|q| (*q).to_owned())
}

/// Where a user-added GGUF file comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOrigin {
    /// `org/repo` on Hugging Face; `None` for a file added from disk.
    pub repo: Option<String>,
    /// The 40-hex commit the download is pinned to (trust on first use).
    pub commit: Option<String>,
    /// The path in the repository (or the file name from disk), `/`-separated.
    pub path: String,
    pub bytes: u64,
    pub sha256: Sha256,
    /// The repository card's license, when the header names none.
    pub card_license: Option<String>,
}

/// The manifest a user-added GGUF gets: id `custom-<16 hex of its root digest>`, so the
/// same file added twice is the same model, and a download pinned to `origin.commit`.
pub fn user_manifest(h: &GgufHeader, origin: &FileOrigin) -> Result<Manifest, GgufError> {
    let arch = supported(h)?;
    if !url_safe(&origin.path) {
        return Err(GgufError::BadName(origin.path.clone()));
    }
    let artifact = Artifact {
        role: ROLE.into(),
        path: origin.path.clone(),
        bytes: origin.bytes,
        sha256: origin.sha256,
    };
    let artifacts = vec![artifact];
    let root = root_sha256(&artifacts);
    let id = ModelId::new(format!("custom-{}", &root.to_string()[..16]))
        .map_err(|e| GgufError::Manifest(e.to_string()))?;
    let file_name = origin.path.rsplit('/').next().unwrap_or(&origin.path);
    let variant = quant_from_name(file_name)
        .or_else(|| h.file_type().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into());
    let display_name = user_display_name(
        h.string("general.name"),
        (variant != "unknown").then_some(variant.as_str()),
        origin.repo.as_deref(),
        &origin.path,
    );
    let languages = h.languages();
    let download = match (&origin.repo, &origin.commit) {
        (Some(repo), Some(commit)) => Some(Download {
            base_url: format!("https://huggingface.co/{repo}/resolve/{commit}/"),
        }),
        _ => None,
    };
    let upstream_repo = h
        .string("general.repo_url")
        .map(|u| u.trim_start_matches("https://huggingface.co/").to_owned())
        .or_else(|| origin.repo.clone())
        .unwrap_or_else(|| file_name.to_owned());
    let m = Manifest {
        schema_version: SCHEMA_VERSION,
        id,
        display_name,
        adapter_id: ADAPTER_ID.into(),
        family: arch.into(),
        backend: BACKEND.into(),
        license: License {
            upstream: h
                .string("general.license")
                .map(str::to_owned)
                .or_else(|| origin.card_license.clone())
                .unwrap_or_else(|| "not declared (see the repository)".into()),
            export: None,
        },
        source: Source {
            upstream_repo,
            upstream_sha: "unknown".into(),
            export_repo: Some(origin.repo.clone().unwrap_or_else(|| LOCAL_FILE.into())),
            export_sha: origin.commit.clone(),
            converter_version: None,
        },
        download,
        capabilities: serde_json::json!({
            // A user file streams only once an adapter qualifies it (Hex does the same).
            "streaming": "none",
            "languages": languages,
            "auto_language_detect": h.lang_detect(),
            "accepts_language_hint": !NO_HINT.contains(&arch),
        }),
        audio: Audio {
            sample_rate: SAMPLE_RATE_HZ,
            lead_in_ms: GGUF_LEAD_IN_MS,
            rest: Default::default(),
        },
        streaming_config: serde_json::Value::Null,
        decoder_config: serde_json::json!({
            "gguf": {
                "architecture": arch,
                "variant": variant,
                "stt_variant": h.string("stt.variant"),
            }
        }),
        artifacts,
        root_sha256: root,
        card: origin.repo.as_ref().map(|repo| super::manifest::Card {
            source_url: Some(match &origin.commit {
                Some(c) => format!("https://huggingface.co/{repo}/tree/{c}"),
                None => format!("https://huggingface.co/{repo}"),
            }),
            ..Default::default()
        }),
    };
    validate(&m)?;
    Ok(m)
}

/// What a user-added model is called in Settings, Labs and History: the header's
/// `general.name` with the quantization in the catalogue's style (`Whisper Tiny (English,
/// Q8_0)`, `SenseVoice Small (Q4_K_M)`), else the repository and the file stem
/// (`whisper-tiny.en-gguf/whisper-tiny.en-Q8_0`), else the file stem.
pub fn user_display_name(
    general_name: Option<&str>,
    variant: Option<&str>,
    repo: Option<&str>,
    path: &str,
) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.strip_suffix(".gguf").unwrap_or(file);
    let Some(name) = general_name.map(str::trim).filter(|n| !n.is_empty()) else {
        return match repo.filter(|r| *r != LOCAL_FILE) {
            Some(r) => format!("{}/{stem}", r.rsplit('/').next().unwrap_or(r)),
            None => stem.to_owned(),
        };
    };
    let quant = variant
        .map(str::to_ascii_uppercase)
        .filter(|q| !name.to_ascii_uppercase().contains(q.as_str()));
    match (quant, name.strip_suffix(')')) {
        (None, _) => name.to_owned(),
        (Some(q), Some(open)) if open.contains('(') => format!("{open}, {q})"),
        (Some(q), _) => format!("{name} ({q})"),
    }
}

/// A user-added manifest written before display names were derived (named by its file,
/// or blank) gets the repository + file-stem name when read; catalogue names and
/// header names are kept.
pub fn tidy_display_name(m: &mut Manifest) {
    let Some(repo) = m.source.export_repo.as_deref() else {
        return;
    };
    let Some(a) = m.artifacts.first().filter(|_| m.adapter_id == ADAPTER_ID) else {
        return;
    };
    let file = a.path.rsplit('/').next().unwrap_or(&a.path);
    let name = m.display_name.trim();
    if name.is_empty() || name == file || name == m.id.as_str() {
        m.display_name = user_display_name(None, None, Some(repo), &a.path);
    }
}

/// The GGUF contract on top of [`Manifest::validate`]: one `gguf` artifact, the adapter and
/// backend, a supported architecture that matches `family`, and the capability fields.
pub fn validate(m: &Manifest) -> Result<(), GgufError> {
    let bad = |s: &str| Err(GgufError::Manifest(s.into()));
    m.validate()
        .map_err(|e| GgufError::Manifest(e.to_string()))?;
    if m.adapter_id != ADAPTER_ID || m.backend != BACKEND {
        return bad("adapter_id or backend isn't transcribe.cpp's");
    }
    if m.artifacts.len() != 1 || m.artifacts[0].role != ROLE {
        return bad("a GGUF manifest has exactly one `gguf` artifact");
    }
    let g = &m.decoder_config["gguf"];
    let arch = g["architecture"].as_str().unwrap_or_default();
    if !SUPPORTED_ARCHITECTURES.iter().any(|(a, _)| *a == arch) {
        return Err(GgufError::Unsupported(arch.to_owned()));
    }
    if arch != m.family {
        return bad("family differs from decoder_config.gguf.architecture");
    }
    if g["variant"].as_str().is_none_or(str::is_empty) {
        return bad("decoder_config.gguf.variant is missing");
    }
    let c = &m.capabilities;
    if !matches!(c["streaming"].as_str(), Some("none" | "native")) {
        return bad("capabilities.streaming is `none` or `native`");
    }
    if !c["languages"].is_array()
        || !c["auto_language_detect"].is_boolean()
        || !c["accepts_language_hint"].is_boolean()
    {
        return bad("capabilities need languages, auto_language_detect, accepts_language_hint");
    }
    if let Some(d) = &m.download
        && !d.base_url.starts_with("https://huggingface.co/")
    {
        return bad("GGUF downloads come from huggingface.co");
    }
    Ok(())
}

/// Artifact paths go into URLs unescaped (the HTTPS source's rule).
pub fn url_safe(path: &str) -> bool {
    !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

enum KvError {
    /// The prefix ended.
    End,
    /// A count or length over its bound.
    Bad,
}

struct Cursor<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.buf.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    fn skip(&mut self, n: u64) -> Option<()> {
        let n = usize::try_from(n).ok()?;
        self.take(n).map(|_| ())
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Some(u64::from_le_bytes(a))
    }
}

fn read_str(r: &mut Cursor<'_>) -> Result<String, KvError> {
    let n = r.u64().ok_or(KvError::End)?;
    if n > MAX_STRING {
        return Err(KvError::Bad);
    }
    let b = r.take(n as usize).ok_or(KvError::End)?;
    Ok(String::from_utf8_lossy(b).into_owned())
}

/// The byte size of a fixed-width GGUF value type, `None` for strings and arrays.
fn width(kind: u32) -> Option<u64> {
    Some(match kind {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        _ => return None,
    })
}

fn read_kv(r: &mut Cursor<'_>, h: &mut GgufHeader) -> Result<(), KvError> {
    let key = read_str(r)?;
    let kind = r.u32().ok_or(KvError::End)?;
    match kind {
        8 => {
            let v = read_str(r)?;
            h.strings.insert(key, v);
        }
        7 => {
            let b = r.take(1).ok_or(KvError::End)?;
            h.bools.insert(key, b[0] != 0);
        }
        4 => {
            let v = r.u32().ok_or(KvError::End)?;
            h.u32s.insert(key, v);
        }
        9 => {
            let elem = r.u32().ok_or(KvError::End)?;
            let n = r.u64().ok_or(KvError::End)?;
            if n > MAX_ARRAY {
                return Err(KvError::Bad);
            }
            if elem == 8 {
                let keep = n <= MAX_KEPT_ARRAY;
                let mut items = Vec::new();
                for _ in 0..n {
                    let s = read_str(r)?;
                    if keep {
                        items.push(s);
                    }
                }
                if keep {
                    h.string_arrays.insert(key, items);
                }
            } else {
                let w = width(elem).ok_or(KvError::Bad)?;
                r.skip(n.checked_mul(w).ok_or(KvError::Bad)?)
                    .ok_or(KvError::End)?;
            }
        }
        k => {
            let w = width(k).ok_or(KvError::Bad)?;
            r.skip(w).ok_or(KvError::End)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use sha2::Digest;

    /// A tiny synthetic GGUF v3 header (no tensors) with the given keys, in order.
    pub(crate) fn fixture(kv: &[(&str, Kv)]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&(kv.len() as u64).to_le_bytes());
        let s = |b: &mut Vec<u8>, v: &str| {
            b.extend_from_slice(&(v.len() as u64).to_le_bytes());
            b.extend_from_slice(v.as_bytes());
        };
        for (k, v) in kv {
            s(&mut b, k);
            match v {
                Kv::Str(v) => {
                    b.extend_from_slice(&8u32.to_le_bytes());
                    s(&mut b, v);
                }
                Kv::Bool(v) => {
                    b.extend_from_slice(&7u32.to_le_bytes());
                    b.push(u8::from(*v));
                }
                Kv::U32(v) => {
                    b.extend_from_slice(&4u32.to_le_bytes());
                    b.extend_from_slice(&v.to_le_bytes());
                }
                Kv::F32(v) => {
                    b.extend_from_slice(&6u32.to_le_bytes());
                    b.extend_from_slice(&v.to_le_bytes());
                }
                Kv::Strs(v) => {
                    b.extend_from_slice(&9u32.to_le_bytes());
                    b.extend_from_slice(&8u32.to_le_bytes());
                    b.extend_from_slice(&(v.len() as u64).to_le_bytes());
                    for x in v.iter() {
                        s(&mut b, x);
                    }
                }
                Kv::I32s(v) => {
                    b.extend_from_slice(&9u32.to_le_bytes());
                    b.extend_from_slice(&5u32.to_le_bytes());
                    b.extend_from_slice(&(v.len() as u64).to_le_bytes());
                    for x in v.iter() {
                        b.extend_from_slice(&x.to_le_bytes());
                    }
                }
            }
        }
        b
    }

    pub(crate) enum Kv {
        Str(&'static str),
        Bool(bool),
        U32(u32),
        F32(f32),
        Strs(Vec<String>),
        I32s(Vec<i32>),
    }

    fn whisper_tiny() -> Vec<u8> {
        // The keys and order of handy-computer/whisper-tiny.en-gguf's Q8_0 file (trimmed).
        fixture(&[
            ("general.architecture", Kv::Str("whisper")),
            ("general.name", Kv::Str("Whisper Tiny (English)")),
            ("general.license", Kv::Str("apache-2.0")),
            (
                "general.repo_url",
                Kv::Str("https://huggingface.co/openai/whisper-tiny.en"),
            ),
            ("general.languages", Kv::Strs(vec!["en".into()])),
            ("stt.variant", Kv::Str("whisper-tiny.en")),
            ("stt.capability.lang_detect", Kv::Bool(false)),
            ("stt.frontend.dither", Kv::F32(0.0)),
            ("stt.whisper.suppress_tokens", Kv::I32s(vec![1, 2, 7])),
            ("general.file_type", Kv::U32(7)),
            (
                "tokenizer.ggml.tokens",
                Kv::Strs((0..2000).map(|i| format!("t{i}")).collect()),
            ),
        ])
    }

    // ADR-111 (models from Hugging Face): the header reader takes what an import needs from a
    // real file's layout, skips the tokenizer, and reports a prefix cut inside it as partial.
    #[test]
    fn reads_a_whisper_header_and_its_prefixes() {
        let full = whisper_tiny();
        let h = parse_header(&full).unwrap();
        assert!(h.complete);
        assert_eq!(h.architecture(), Some("whisper"));
        assert_eq!(h.languages(), vec!["en".to_string()]);
        assert!(!h.lang_detect());
        assert_eq!(h.file_type(), Some("q8_0"));
        assert!(!h.string_arrays.contains_key("tokenizer.ggml.tokens"));
        // A range read that stops inside the tokenizer still yields the keys before it.
        let cut = parse_header(&full[..full.len() - 100]).unwrap();
        assert!(!cut.complete);
        assert_eq!(cut.string("stt.variant"), Some("whisper-tiny.en"));
        // One that stops before general.architecture's value can't name the family.
        assert_eq!(parse_header(&full[..30]), Err(GgufError::Truncated));
    }

    // ADR-111: anything that isn't a bounded GGUF v2/v3 header is refused with its reason.
    #[test]
    fn refuses_what_is_not_a_speech_gguf() {
        assert_eq!(parse_header(b"PK\x03\x04zip"), Err(GgufError::NotGguf));
        let mut v4 = whisper_tiny();
        v4[4] = 4;
        assert_eq!(parse_header(&v4), Err(GgufError::Version(4)));
        let mut huge = whisper_tiny();
        huge[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(parse_header(&huge), Err(GgufError::TooLarge));
        let none = fixture(&[("general.name", Kv::Str("x"))]);
        assert_eq!(parse_header(&none), Err(GgufError::NoArchitecture));
        let llama = parse_header(&fixture(&[("general.architecture", Kv::Str("llama"))])).unwrap();
        assert_eq!(
            supported(&llama),
            Err(GgufError::Unsupported("llama".into()))
        );
        assert_eq!(
            GgufError::Unsupported("llama".into()).to_string(),
            "this model's architecture (llama) isn't supported yet (needs an adapter)"
        );
    }

    // ADR-111: quantization names come from Hugging Face file names as they are published.
    #[test]
    fn quant_names() {
        for (name, q) in [
            ("whisper-tiny.en-Q8_0.gguf", Some("q8_0")),
            ("SenseVoiceSmall-Q4_K_M.gguf", Some("q4_k_m")),
            ("ggml-model-q5_0.bin", Some("q5_0")),
            ("sub/dir/model-F16.gguf", Some("f16")),
            ("model.gguf", None),
        ] {
            assert_eq!(quant_from_name(name).as_deref(), q, "{name}");
        }
    }

    // Protects the bug "Settings › Model listed a user add as `custom-70b29bf5eeca1529`":
    // every user add gets a readable name, and old file-named manifests are renamed on read.
    #[test]
    fn user_display_names() {
        let repo = Some("handy-computer/whisper-tiny.en-gguf");
        for (name, variant, repo, path, want) in [
            (
                Some("Whisper Tiny (English)"),
                Some("q8_0"),
                repo,
                "whisper-tiny.en-Q8_0.gguf",
                "Whisper Tiny (English, Q8_0)",
            ),
            (
                Some("SenseVoice Small"),
                Some("q4_k_m"),
                None,
                "s.gguf",
                "SenseVoice Small (Q4_K_M)",
            ),
            (
                Some("Model Q8_0"),
                Some("q8_0"),
                None,
                "m.gguf",
                "Model Q8_0",
            ),
            (
                Some("  "),
                None,
                repo,
                "sub/w-Q8_0.gguf",
                "whisper-tiny.en-gguf/w-Q8_0",
            ),
            (
                None,
                Some("q8_0"),
                Some(LOCAL_FILE),
                "w-Q8_0.gguf",
                "w-Q8_0",
            ),
            (None, None, None, "plain.gguf", "plain"),
        ] {
            assert_eq!(user_display_name(name, variant, repo, path), want, "{want}");
        }
        let h = parse_header(&whisper_tiny()).unwrap();
        let origin = FileOrigin {
            repo: repo.map(str::to_owned),
            commit: Some("9dd46e00ef0577e354e658c07b3ac5580e9cd211".into()),
            path: "whisper-tiny.en-Q8_0.gguf".into(),
            bytes: 1,
            sha256: Sha256(sha2::Sha256::digest(b"file").into()),
            card_license: None,
        };
        let mut m = user_manifest(&h, &origin).unwrap();
        tidy_display_name(&mut m);
        assert_eq!(m.display_name, "Whisper Tiny (English, Q8_0)");
        m.display_name = "whisper-tiny.en-Q8_0.gguf".into();
        tidy_display_name(&mut m);
        assert_eq!(m.display_name, "whisper-tiny.en-gguf/whisper-tiny.en-Q8_0");
    }

    // ADR-111: a user-added file gets a valid GGUF manifest pinned to its commit, named by
    // its digest, with the header's languages and the family's hint rule.
    #[test]
    fn user_manifest_from_a_header() {
        let h = parse_header(&whisper_tiny()).unwrap();
        let sha = Sha256(sha2::Sha256::digest(b"file").into());
        let origin = FileOrigin {
            repo: Some("handy-computer/whisper-tiny.en-gguf".into()),
            commit: Some("9dd46e00ef0577e354e658c07b3ac5580e9cd211".into()),
            path: "whisper-tiny.en-Q8_0.gguf".into(),
            bytes: 45_904_544,
            sha256: sha,
            card_license: None,
        };
        let m = user_manifest(&h, &origin).unwrap();
        assert!(m.id.as_str().starts_with("custom-"));
        assert_eq!(m.display_name, "Whisper Tiny (English, Q8_0)");
        assert_eq!(m.family, "whisper");
        assert_eq!(m.decoder_config["gguf"]["variant"], "q8_0");
        assert_eq!(
            m.download.as_ref().unwrap().base_url,
            "https://huggingface.co/handy-computer/whisper-tiny.en-gguf/resolve/9dd46e00ef0577e354e658c07b3ac5580e9cd211/"
        );
        assert_eq!(m.license.upstream, "apache-2.0");
        let caps = m.caps();
        assert_eq!(caps.languages, vec!["en".to_string()]);
        assert!(caps.accepts_language_hint && !caps.streams);
        // The same file from disk is the same model, without a download.
        let disk = user_manifest(
            &h,
            &FileOrigin {
                repo: None,
                commit: None,
                ..origin.clone()
            },
        )
        .unwrap();
        assert_eq!(disk.id, m.id);
        assert!(disk.download.is_none());
        assert_eq!(disk.source.export_repo.as_deref(), Some(LOCAL_FILE));
        let spaced = FileOrigin {
            path: "my model.gguf".into(),
            ..origin
        };
        assert!(matches!(
            user_manifest(&h, &spaced),
            Err(GgufError::BadName(_))
        ));
    }
}
