//! HTTPS artifact source (04 §6.3, AC-18.2): pinned URLs, resumable with `Range`.
//! The registry verifies every byte against the compiled-in SHA-256 afterwards, so a
//! redirect to a CDN can't change what gets installed.

use super::manifest::{Artifact, Manifest};
use super::{ArtifactSource, ModelError, io_err};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// `(artifact path, bytes on disk, pinned bytes)` while a file downloads.
pub type OnBytes = Box<dyn FnMut(&str, u64, u64)>;

pub struct HttpSource {
    agent: ureq::Agent,
    base_url: String,
    on_bytes: OnBytes,
    /// Set by the owner to pause (13 §2.11): the read loop stops at the next chunk and
    /// keeps the prefix on disk, so the next fetch resumes it with `Range`.
    stop: Option<Arc<AtomicBool>>,
}

/// Per-read body timeout: bounds stalled transfers so a dead server releases the registry
/// lock and a user's Pause can interrupt a stalled socket (review #13).
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);

impl HttpSource {
    pub fn new(m: &Manifest, on_bytes: OnBytes) -> Result<Self, ModelError> {
        let base_url = m
            .download
            .as_ref()
            .ok_or_else(|| ModelError::NoDownload(m.id.clone()))?
            .base_url
            .clone();
        Ok(Self::with_config(
            base_url,
            on_bytes,
            true,
            BODY_READ_TIMEOUT,
        ))
    }

    fn with_config(
        base_url: String,
        on_bytes: OnBytes,
        https_only: bool,
        read_timeout: Duration,
    ) -> Self {
        let agent = ureq::Agent::config_builder()
            .https_only(https_only)
            .timeout_resolve(Some(Duration::from_secs(20)))
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_send_request(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(read_timeout))
            .timeout_per_write(Some(read_timeout))
            .user_agent(concat!("parliq-model-fetch/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            base_url,
            on_bytes,
            stop: None,
        }
    }

    /// Pauses when `stop` is set: [`ModelError::Paused`] with the prefix kept.
    pub fn with_stop(mut self, stop: Arc<AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }

    fn stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|s| s.load(Ordering::Acquire))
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
        if self.stopped() {
            return Err(ModelError::Paused);
        }
        let mut req = self.agent.get(&url);
        if have > 0 {
            req = req.header("Range", format!("bytes={have}-"));
        }
        let resp = req.call().map_err(|e| {
            if self.stopped() {
                ModelError::Paused
            } else {
                http(e.to_string())
            }
        })?;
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
            if have < art.bytes && self.stopped() {
                (self.on_bytes)(&art.path, have, art.bytes);
                file.sync_all().map_err(io_err(dst))?;
                return Err(ModelError::Paused);
            }
            let n = match body.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    let _ = file.sync_all();
                    if self.stopped() {
                        (self.on_bytes)(&art.path, have, art.bytes);
                        return Err(ModelError::Paused);
                    }
                    return Err(http(e.to_string()));
                }
            };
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
            if have < art.bytes && self.stopped() {
                // Paused: keep the prefix for the next attempt to resume (and verify).
                (self.on_bytes)(&art.path, have, art.bytes);
                file.sync_all().map_err(io_err(dst))?;
                return Err(ModelError::Paused);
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use parliq_core::Sha256;
    use std::net::TcpListener;
    use std::time::Instant;

    fn dummy_art(bytes: u64) -> Artifact {
        Artifact {
            path: "model.bin".into(),
            role: "weights".into(),
            bytes,
            sha256: Sha256([0; 32]),
        }
    }

    // review 2026-11-28 #13: a stalled HTTP body read must time out promptly (releasing
    // the registry lock) instead of blocking indefinitely, and Pause during a stall
    // returns ModelError::Paused while keeping the partial prefix on disk.
    #[test]
    fn stalled_body_times_out_and_respects_pause() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            // Serve two stalled connections: first without pause, second with pause set.
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().expect("accept");
                let mut req = [0u8; 512];
                let _ = sock.read(&mut req);
                let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nabcd";
                let _ = sock.write_all(hdr.as_bytes());
                let _ = sock.flush();
                // Hold the socket open without sending the rest of the body.
                std::thread::sleep(Duration::from_secs(2));
            }
        });

        let dir = std::env::temp_dir().join(format!("pq-http-stall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let dst = dir.join("model.bin");
        let art = dummy_art(1000);

        // 1. Stalled server without pause -> bounded timeout error, prefix kept.
        let mut src = HttpSource::with_config(
            format!("http://{addr}/"),
            Box::new(|_, _, _| {}),
            false,
            Duration::from_millis(200),
        );
        let t0 = Instant::now();
        let err = src.supply(&art, &dst).unwrap_err();
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "stalled read should time out promptly, took {:?}",
            t0.elapsed()
        );
        assert!(matches!(err, ModelError::Http { .. }), "got {err:?}");
        assert_eq!(std::fs::read(&dst).expect("partial"), b"abcd");

        // 2. Stalled server with stop flipped while blocked -> ModelError::Paused.
        let _ = std::fs::remove_file(&dst);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stop2.store(true, Ordering::Release);
        });
        let mut src2 = HttpSource::with_config(
            format!("http://{addr}/"),
            Box::new(|_, _, _| {}),
            false,
            Duration::from_millis(200),
        )
        .with_stop(stop);
        let t1 = Instant::now();
        let err2 = src2.supply(&art, &dst).unwrap_err();
        assert!(
            t1.elapsed() < Duration::from_secs(1),
            "paused stall should return promptly, took {:?}",
            t1.elapsed()
        );
        assert!(matches!(err2, ModelError::Paused), "got {err2:?}");

        let _ = std::fs::remove_dir_all(&dir);
        drop(server);
    }
}
