//! Hugging Face links for Settings › Model › add (ADR-111 "models from Hugging Face").
//!
//! [`parse_link`] is pure: it accepts `https://huggingface.co/<org>/<repo>`, its
//! `/tree/<rev>`, `/blob/<rev>/<file>` and `/resolve/<rev>/<file>` forms, and `hf.co` or
//! scheme-less spellings of them, and refuses every other host. The network calls (feature
//! `download`) are the only ones the privacy rule allows besides pinned downloads: the
//! revision → commit lookup, the file listing with its LFS SHA-256s, and one HTTP `Range`
//! read of the chosen file's header. All of them run only when the user adds a model.

use parliq_core::Sha256;

/// A parsed Hugging Face model link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HfLink {
    /// `org/repo`.
    pub repo: String,
    /// A branch, tag or commit; `None` = the default branch.
    pub revision: Option<String>,
    /// A file in the repository, `/`-separated.
    pub file: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LinkError {
    #[error("paste a Hugging Face link (https://huggingface.co/<org>/<repo>)")]
    Empty,
    #[error(
        "only Hugging Face links can be added ({0} isn't huggingface.co); for another source, download the .gguf and add it from disk"
    )]
    Host(String),
    #[error("use an https:// link")]
    Insecure,
    #[error("that's a Hugging Face {0}, not a model repository")]
    NotModel(&'static str),
    #[error("the link names no repository (https://huggingface.co/<org>/<repo>)")]
    NoRepo,
    #[error("{0:?} isn't a valid repository, revision or file name")]
    Invalid(String),
}

const HOSTS: &[&str] = &["huggingface.co", "www.huggingface.co", "hf.co"];

/// `[A-Za-z0-9._-]`, not `.`/`..`, at most 96 characters (Hugging Face's own limit).
fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Safe `/`-separated repo-relative path: no leading/trailing `/`, no empty segments,
/// every segment passes [`name_ok`] (blocks `..`, backslashes, query/fragment injection).
pub(crate) fn path_ok(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.ends_with('/')
        && path.split('/').all(name_ok)
}

/// Safe `<org>/<name>` repository slug.
#[cfg(feature = "download")]
pub(crate) fn repo_ok(repo: &str) -> bool {
    match repo.split_once('/') {
        Some((org, name)) => !name.contains('/') && name_ok(org) && name_ok(name),
        None => false,
    }
}

pub fn parse_link(input: &str) -> Result<HfLink, LinkError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(LinkError::Empty);
    }
    let rest = if let Some(r) = s.strip_prefix("https://") {
        r
    } else if s.starts_with("http://") {
        return Err(LinkError::Insecure);
    } else if s.contains("://") {
        return Err(LinkError::Host(s.split("://").nth(1).unwrap_or(s).into()));
    } else {
        s
    };
    // Drop a query or fragment (`?download=true`, `#readme`).
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    if !HOSTS.contains(&host.as_str()) {
        return Err(LinkError::Host(host));
    }
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match parts.first() {
        Some(&"datasets") => return Err(LinkError::NotModel("dataset")),
        Some(&"spaces") => return Err(LinkError::NotModel("space")),
        Some(&"api") => return Err(LinkError::NotModel("API URL")),
        _ => {}
    }
    let [org, name, tail @ ..] = parts.as_slice() else {
        return Err(LinkError::NoRepo);
    };
    for p in [org, name] {
        if !name_ok(p) {
            return Err(LinkError::Invalid((*p).into()));
        }
    }
    let repo = format!("{org}/{name}");
    let (revision, file) = match tail {
        [] => (None, None),
        ["tree", rev, ..] => (Some(*rev), None),
        ["blob" | "resolve", rev, file @ ..] if !file.is_empty() => (Some(*rev), Some(file)),
        _ => return Err(LinkError::Invalid(path.into())),
    };
    if let Some(r) = revision
        && !name_ok(r)
    {
        return Err(LinkError::Invalid(r.into()));
    }
    let file = match file {
        Some(segs) => {
            if let Some(bad) = segs.iter().find(|p| !name_ok(p)) {
                return Err(LinkError::Invalid((*bad).into()));
            }
            Some(segs.join("/"))
        }
        None => None,
    };
    Ok(HfLink {
        repo,
        revision: revision.map(str::to_owned),
        file,
    })
}

/// A 40-hex commit id.
pub fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One downloadable model file in a repository at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HfFile {
    pub path: String,
    pub bytes: u64,
    /// The LFS object id, which is the file's SHA-256.
    pub sha256: Sha256,
}

/// A repository resolved to a commit, with its model files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HfListing {
    pub repo: String,
    pub commit: String,
    /// The card's `license` (or `license_name` for `other`).
    pub license: Option<String>,
    pub files: Vec<HfFile>,
}

/// Model files the add flow offers: GGUF only (a GGML `.bin` is a catalog-only case).
pub fn offered(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".gguf")
}

/// Parses the `/api/models/<repo>/revision/<rev>` answer: the commit and card license.
pub fn parse_revision(json: &serde_json::Value) -> Option<(String, Option<String>)> {
    let sha = json["sha"].as_str().filter(|s| is_commit(s))?.to_owned();
    let card = &json["cardData"];
    let license = match card["license"].as_str() {
        Some("other") => card["license_name"].as_str().or(Some("other")),
        other => other,
    }
    .map(str::to_owned);
    Some((sha, license))
}

/// Parses a tree or paths-info answer into its offered LFS files (others are skipped:
/// without an LFS SHA-256 there is nothing to pin, and unsafe paths are refused).
pub fn parse_files(json: &serde_json::Value) -> Vec<HfFile> {
    json.as_array()
        .map(|a| {
            a.iter()
                .filter(|e| e["type"].as_str() == Some("file"))
                .filter_map(|e| {
                    let path = e["path"].as_str()?;
                    if !path_ok(path) || !offered(path) {
                        return None;
                    }
                    let lfs = &e["lfs"];
                    let sha = lfs["oid"].as_str()?.parse::<Sha256>().ok()?;
                    let bytes = lfs["size"].as_u64().or_else(|| e["size"].as_u64())?;
                    Some(HfFile {
                        path: path.to_owned(),
                        bytes,
                        sha256: sha,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(feature = "download")]
pub use client::HfClient;

#[cfg(feature = "download")]
mod client {
    use super::{
        HfFile, HfLink, HfListing, is_commit, name_ok, parse_files, parse_revision, path_ok,
        repo_ok,
    };
    use crate::models::ModelError;
    use std::io::Read;
    use std::time::Duration;

    const API: &str = "https://huggingface.co/api/models";
    /// Metadata answers are small; a listing of a large repository stays under this.
    const MAX_JSON: u64 = 8 << 20;

    /// The add flow's Hugging Face calls (HTTPS only, no credentials).
    pub struct HfClient {
        agent: ureq::Agent,
    }

    impl Default for HfClient {
        fn default() -> Self {
            Self::new()
        }
    }

    impl HfClient {
        pub fn new() -> Self {
            let agent = ureq::Agent::config_builder()
                .https_only(true)
                .timeout_global(Some(Duration::from_secs(30)))
                .timeout_resolve(Some(Duration::from_secs(15)))
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_send_request(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(20)))
                .timeout_recv_body(Some(Duration::from_secs(20)))
                .timeout_per_read(Some(Duration::from_secs(15)))
                .timeout_per_write(Some(Duration::from_secs(15)))
                .user_agent(concat!("parliq-model-add/", env!("CARGO_PKG_VERSION")))
                .build()
                .into();
            Self { agent }
        }

        fn json(&self, url: &str) -> Result<serde_json::Value, ModelError> {
            let http = |reason: String| ModelError::Http {
                url: url.to_owned(),
                reason,
            };
            let resp = self
                .agent
                .get(url)
                .call()
                .map_err(|e| http(e.to_string()))?;
            let mut text = String::new();
            resp.into_body()
                .into_reader()
                .take(MAX_JSON)
                .read_to_string(&mut text)
                .map_err(|e| http(e.to_string()))?;
            serde_json::from_str(&text).map_err(|e| http(e.to_string()))
        }

        /// Resolves the link's revision to a commit and lists its `.gguf` files (the
        /// linked file only, when it names one).
        pub fn resolve(&self, link: &HfLink) -> Result<HfListing, ModelError> {
            if !repo_ok(&link.repo) {
                return Err(ModelError::Http {
                    url: link.repo.clone(),
                    reason: "invalid repository name".into(),
                });
            }
            let rev = link.revision.as_deref().unwrap_or("main");
            if !name_ok(rev) {
                return Err(ModelError::Http {
                    url: rev.to_owned(),
                    reason: "invalid revision name".into(),
                });
            }
            if let Some(f) = link.file.as_deref()
                && !path_ok(f)
            {
                return Err(ModelError::Http {
                    url: f.to_owned(),
                    reason: "invalid file path".into(),
                });
            }
            let url = format!("{API}/{}/revision/{rev}", link.repo);
            let (commit, license) =
                parse_revision(&self.json(&url)?).ok_or_else(|| ModelError::Http {
                    url: url.clone(),
                    reason: "no commit in the answer".into(),
                })?;
            let files: Vec<HfFile> = match &link.file {
                Some(f) => {
                    let url = format!("{API}/{}/paths-info/{commit}", link.repo);
                    let resp = self
                        .agent
                        .post(&url)
                        .content_type("application/x-www-form-urlencoded")
                        .send(format!("paths={f}"))
                        .map_err(|e| ModelError::Http {
                            url: url.clone(),
                            reason: e.to_string(),
                        })?;
                    let mut text = String::new();
                    resp.into_body()
                        .into_reader()
                        .take(MAX_JSON)
                        .read_to_string(&mut text)
                        .map_err(|e| ModelError::Http {
                            url: url.clone(),
                            reason: e.to_string(),
                        })?;
                    let v = serde_json::from_str(&text).map_err(|e| ModelError::Http {
                        url: url.clone(),
                        reason: e.to_string(),
                    })?;
                    parse_files(&v)
                }
                None => parse_files(
                    &self.json(&format!("{API}/{}/tree/{commit}?recursive=true", link.repo))?,
                ),
            };
            Ok(HfListing {
                repo: link.repo.clone(),
                commit,
                license,
                files,
            })
        }

        /// The first `max` bytes of a file at a commit (one `Range` request through the
        /// pinned `resolve` URL; the CDN redirect keeps the range).
        pub fn head(
            &self,
            repo: &str,
            commit: &str,
            path: &str,
            max: u64,
        ) -> Result<Vec<u8>, ModelError> {
            if !repo_ok(repo) || !is_commit(commit) || !path_ok(path) {
                return Err(ModelError::Http {
                    url: format!("https://huggingface.co/{repo}/resolve/{commit}/{path}"),
                    reason: "invalid repository, commit or file path".into(),
                });
            }
            let url = format!("https://huggingface.co/{repo}/resolve/{commit}/{path}");
            let http = |reason: String| ModelError::Http {
                url: url.clone(),
                reason,
            };
            let resp = self
                .agent
                .get(&url)
                .header("Range", format!("bytes=0-{}", max.saturating_sub(1)))
                .call()
                .map_err(|e| http(e.to_string()))?;
            let status = resp.status().as_u16();
            if status != 206 && status != 200 {
                return Err(http(format!("unexpected HTTP status {status}")));
            }
            let mut buf = Vec::new();
            resp.into_body()
                .into_reader()
                .take(max)
                .read_to_end(&mut buf)
                .map_err(|e| http(e.to_string()))?;
            Ok(buf)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(repo: &str, rev: Option<&str>, file: Option<&str>) -> HfLink {
        HfLink {
            repo: repo.into(),
            revision: rev.map(Into::into),
            file: file.map(Into::into),
        }
    }

    // ADR-111 (models from Hugging Face): the paste field takes every link form the site
    // shows for a model and its files, and nothing from another host.
    #[test]
    fn link_table() {
        let c = "9dd46e00ef0577e354e658c07b3ac5580e9cd211";
        let blob = format!("https://huggingface.co/org/repo/blob/{c}/model-Q8_0.gguf");
        let ok: Vec<(&str, HfLink)> = vec![
            (
                "https://huggingface.co/handy-computer/whisper-tiny.en-gguf",
                link("handy-computer/whisper-tiny.en-gguf", None, None),
            ),
            (
                "  huggingface.co/handy-computer/whisper-tiny.en-gguf/  ",
                link("handy-computer/whisper-tiny.en-gguf", None, None),
            ),
            ("hf.co/org/repo", link("org/repo", None, None)),
            (
                "https://www.huggingface.co/org/repo/tree/main",
                link("org/repo", Some("main"), None),
            ),
            (&blob, link("org/repo", Some(c), Some("model-Q8_0.gguf"))),
            (
                "https://huggingface.co/org/repo/resolve/main/sub/m.gguf?download=true",
                link("org/repo", Some("main"), Some("sub/m.gguf")),
            ),
            (
                "https://HuggingFace.co/org/repo#readme",
                link("org/repo", None, None),
            ),
        ];
        for (input, want) in ok {
            assert_eq!(parse_link(input), Ok(want), "{input}");
        }
        let bad: Vec<(&str, LinkError)> = vec![
            ("", LinkError::Empty),
            (
                "https://github.com/org/repo",
                LinkError::Host("github.com".into()),
            ),
            (
                "https://huggingface.co.evil.com/org/repo",
                LinkError::Host("huggingface.co.evil.com".into()),
            ),
            ("http://huggingface.co/org/repo", LinkError::Insecure),
            (
                "ftp://huggingface.co/org/repo",
                LinkError::Host("huggingface.co/org/repo".into()),
            ),
            (
                "https://huggingface.co/datasets/org/x",
                LinkError::NotModel("dataset"),
            ),
            (
                "https://huggingface.co/spaces/org/x",
                LinkError::NotModel("space"),
            ),
            ("https://huggingface.co/org", LinkError::NoRepo),
            (
                "https://huggingface.co/org/repo/blob/main/../x.gguf",
                LinkError::Invalid("..".into()),
            ),
            (
                "https://huggingface.co/org/re po",
                LinkError::Invalid("re po".into()),
            ),
            (
                "https://huggingface.co/org/repo/discussions/1",
                LinkError::Invalid("org/repo/discussions/1".into()),
            ),
            (
                "https://huggingface.co/org/repo/blob/main",
                LinkError::Invalid("org/repo/blob/main".into()),
            ),
        ];
        for (input, want) in bad {
            assert_eq!(parse_link(input), Err(want), "{input}");
        }
    }

    // ADR-111: the commit, license and LFS pins come from Hugging Face's API answers as they
    // are shaped (2026-11 `revision` and `tree` responses, trimmed).
    #[test]
    fn api_answers() {
        let rev = serde_json::json!({
            "sha": "53ce288f69326b415aeef030cfcb02a08a8096dd",
            "cardData": { "license": "other", "license_name": "openmdw-1.1" }
        });
        assert_eq!(
            parse_revision(&rev),
            Some((
                "53ce288f69326b415aeef030cfcb02a08a8096dd".into(),
                Some("openmdw-1.1".into())
            ))
        );
        assert_eq!(parse_revision(&serde_json::json!({ "sha": "main" })), None);
        let tree = serde_json::json!([
            { "type": "file", "path": "README.md", "size": 18006 },
            { "type": "directory", "path": "sub" },
            { "type": "file", "path": "whisper-tiny.en-Q8_0.gguf", "size": 45904544,
              "lfs": { "oid": "e8c9b73c06344307d8b346e07fbe93dd88d894627854bcff31523f1ce44394fa",
                       "size": 45904544, "pointerSize": 134 } },
            { "type": "file", "path": "ggml-model-q5_0.bin", "size": 9,
              "lfs": { "oid": "18733de634af639a43b0f8c5f5a2ea0920de4c5b32a5570ec130981581c0e5e7", "size": 9 } }
        ]);
        let files = parse_files(&tree);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "whisper-tiny.en-Q8_0.gguf");
        assert_eq!(files[0].bytes, 45_904_544);
        assert_eq!(
            files[0].sha256.to_string(),
            "e8c9b73c06344307d8b346e07fbe93dd88d894627854bcff31523f1ce44394fa"
        );
    }

    // review 2026-11-28 C17: parse_files must filter unsafe paths and HfClient::head must
    // reject unvalidated repo/commit/path before interpolating them into a URL.
    #[test]
    fn hf_rejects_unsafe_paths_and_head_inputs() {
        let oid = "e8c9b73c06344307d8b346e07fbe93dd88d894627854bcff31523f1ce44394fa";
        let tree = serde_json::json!([
            { "type": "file", "path": "../escape.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
            { "type": "file", "path": "/abs.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
            { "type": "file", "path": "a//b.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
            { "type": "file", "path": "a?x=1.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
            { "type": "file", "path": "a#frag.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
            { "type": "file", "path": "a\\b.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
            { "type": "file", "path": "sub/good-model.gguf", "size": 10, "lfs": { "oid": oid, "size": 10 } },
        ]);
        let files = parse_files(&tree);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "sub/good-model.gguf");

        #[cfg(feature = "download")]
        {
            let client = HfClient::new();
            let ok_commit = "53ce288f69326b415aeef030cfcb02a08a8096dd";
            assert!(client.head("org/repo", ok_commit, "../x.gguf", 64).is_err());
            assert!(
                client
                    .head("org/repo?x=1", ok_commit, "m.gguf", 64)
                    .is_err()
            );
            assert!(
                client
                    .head("org/repo", "not-a-commit", "m.gguf", 64)
                    .is_err()
            );
        }
    }
}
