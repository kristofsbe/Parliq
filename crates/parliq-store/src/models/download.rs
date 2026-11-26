//! HTTPS artifact source (04 §6.3, AC-18.2): pinned URLs, resumable with `Range`.
//! The registry verifies every byte against the compiled-in SHA-256 afterwards, so a
//! redirect to a CDN can't change what gets installed.

use super::manifest::{Artifact, Manifest};
use super::{ArtifactSource, ModelError, io_err};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// `(artifact path, bytes on disk, pinned bytes)` while a file downloads.
pub type OnBytes = Box<dyn FnMut(&str, u64, u64)>;

pub struct HttpSource {
    agent: ureq::Agent,
    base_url: String,
    on_bytes: OnBytes,
}

impl HttpSource {
    pub fn new(m: &Manifest, on_bytes: OnBytes) -> Result<Self, ModelError> {
        let base_url = m
            .download
            .as_ref()
            .ok_or_else(|| ModelError::NoDownload(m.id.clone()))?
            .base_url
            .clone();
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent(concat!("parliq-model-fetch/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Ok(Self {
            agent,
            base_url,
            on_bytes,
        })
    }
}

/// Artifact paths go into URLs unescaped, so only plain characters are allowed.
fn url_safe(path: &str) -> bool {
    path.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

impl ArtifactSource for HttpSource {
    fn label(&self) -> &str {
        "https"
    }

    fn supply(&mut self, art: &Artifact, dst: &Path) -> Result<bool, ModelError> {
        let url = format!("{}{}", self.base_url, art.path);
        let http = |reason: String| ModelError::Http {
            url: url.clone(),
            reason,
        };
        if !url_safe(&art.path) {
            return Err(http("artifact path is not URL-safe".into()));
        }
        let mut have = std::fs::metadata(dst).map_or(0, |m| m.len());
        if have > art.bytes {
            std::fs::remove_file(dst).map_err(io_err(dst))?;
            have = 0;
        }
        if have == art.bytes {
            return Ok(true);
        }
        let mut req = self.agent.get(&url);
        if have > 0 {
            req = req.header("Range", format!("bytes={have}-"));
        }
        let resp = req.call().map_err(|e| http(e.to_string()))?;
        let mut file = match resp.status().as_u16() {
            206 if have > 0 => File::options().append(true).open(dst),
            200 => {
                have = 0;
                File::create(dst)
            }
            s => return Err(http(format!("unexpected HTTP status {s}"))),
        }
        .map_err(io_err(dst))?;
        let mut body = resp.into_body().into_reader();
        let mut buf = vec![0u8; 1 << 20];
        let mut last_report = 0u64;
        loop {
            let n = body.read(&mut buf).map_err(|e| http(e.to_string()))?;
            if n == 0 {
                break;
            }
            have += n as u64;
            if have > art.bytes {
                drop(file);
                let _ = std::fs::remove_file(dst);
                return Err(http(format!("server sent more than {} bytes", art.bytes)));
            }
            file.write_all(&buf[..n]).map_err(io_err(dst))?;
            if have - last_report >= 16 << 20 || have == art.bytes {
                (self.on_bytes)(&art.path, have, art.bytes);
                last_report = have;
            }
        }
        file.sync_all().map_err(io_err(dst))?;
        if have < art.bytes {
            // Connection closed early: keep the prefix for the next attempt to resume.
            return Err(http(format!(
                "stream ended at {have} of {} bytes; run fetch again to resume",
                art.bytes
            )));
        }
        Ok(true)
    }
}
