//! The Spool (03 · Spool layout and durability): each `takes/<TakeId>/` holds `audio.pcm`
//! (headerless LE s16), `blocks.idx` (versioned append-only journal) and `capture.json`
//! (the sidecar: identity, acceptance, coverage, fence, phase and optional seal).
//!
//! ```text
//! Provisional → OpenAccepted → Sealed(Complete | Partial | Cancelled)
//!      └→ Discarded
//! ```
//!
//! [`SpoolWriter`] runs on its own thread and is never on the release path: the capture
//! owner only enqueues ([`SpoolFeed`]), and every sync happens on the writer. Checkpoints
//! (audio first, index second, each `sync_data`) run at least once per second while an
//! accepted take is being spoken, stop at key-up, and resume only when the coordinator asks
//! for the seal after the post or a settled no-post decision ([`SpoolHandle::seal`]).
//! [`recover`] and [`SpoolReader`] read it back.

mod format;
mod recover;
mod sha256;
mod writer;

pub use format::{INDEX_FILE, META_FILE, PCM_FILE, Record, crc32};
pub use recover::{
    Prefix, Recovered, RecoveredState, ScanEntry, SpoolReader, scan, scan_dirs, seal_recovered,
    take_dirs, validate_prefix,
};
pub use sha256::{Hasher as Sha256Hasher, digest as sha256};
pub use writer::{SpoolConfig, SpoolFeed, SpoolHandle, SpoolWriter};

use parliq_core::{
    AudioArtifactId, CaptureStart, DumpId, OnsetEvidence, ReleaseFence, SampleIndex, Sha256,
    StartCoverage, TakeId,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

/// Sidecar format version.
pub const META_VERSION: u32 = 1;

/// Why a take's audio ended (03 · Public boundary).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// The fence was reached.
    Released,
    /// Esc on an accepted take.
    Cancelled,
    /// A new press arrived before the take's audio was complete.
    Superseded,
    /// The device stopped, vanished or never delivered audio.
    Device,
    /// The disk is full (`ENOSPC`): the spool stopped at the last complete block.
    DiskFull,
    /// The ingress → writer queue overflowed (writer stalled).
    WriterStalled,
    /// Any other I/O failure.
    Io,
    /// The agent shut down with the take open.
    Shutdown,
    /// Startup recovery sealed the valid prefix of a take left open (crash, kill or a
    /// failed seal).
    Recovered,
}

/// Terminal seal kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SealKind {
    Complete,
    Partial,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpoolPhase {
    Provisional,
    OpenAccepted,
    Sealed,
}

/// The take's start as ingress recorded it (03 · start coverage).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRecord {
    pub capture_start: CaptureStart,
    pub coverage: StartCoverage,
    pub start_uncovered_us: i64,
    pub sample_ready_us: i64,
    pub origin_host_ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealRecord {
    pub kind: SealKind,
    pub reason: EndReason,
    /// Exclusive end: the sealed extent is exactly `[0, end)`.
    pub end: u64,
    pub sha256: Sha256,
    pub artifact: AudioArtifactId,
    /// Known missing canonical range `[from, to)` for a partial seal.
    pub missing: Option<[u64; 2]>,
}

/// `capture.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptureMeta {
    pub format: u32,
    pub take: TakeId,
    pub gesture: u64,
    pub accepted: bool,
    pub phase: SpoolPhase,
    pub device: String,
    pub press_host_ns: u64,
    #[serde(default)]
    pub start: Option<StartRecord>,
    #[serde(default)]
    pub onset_evidence: Option<OnsetEvidence>,
    #[serde(default)]
    pub key_up_host_ns: Option<u64>,
    #[serde(default)]
    pub fence: Option<ReleaseFence>,
    /// Canonical ranges inside the take that ingress filled with silence after a device gap.
    #[serde(default)]
    pub known_gaps: Vec<[u64; 2]>,
    /// Hard partial boundary recorded while open (disk full, writer stalled, I/O error).
    #[serde(default)]
    pub partial: Option<(u64, EndReason)>,
    #[serde(default)]
    pub dump: Option<DumpId>,
    /// The coordinator's frozen `ResolvedTakeSettings`, opaque here.
    #[serde(default)]
    pub settings: Option<serde_json::Value>,
    #[serde(default)]
    pub seal: Option<SealRecord>,
}

/// The durable artifact acknowledgment (03 · Public boundary).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SealedAudio {
    pub id: AudioArtifactId,
    pub through: SampleIndex,
    pub digest: Sha256,
    pub end_reason: EndReason,
}

/// Writer → coordinator. Order relative to capture notices isn't guaranteed (03).
#[derive(Clone, Debug, PartialEq)]
pub enum SpoolNotice {
    /// Accepted audio through `through` is synced.
    AcceptedCheckpoint {
        take: TakeId,
        through: SampleIndex,
    },
    /// A hard partial boundary: the spool holds a valid prefix through `through` and writes
    /// nothing more for this take. Live capture and dictation are unaffected.
    Partial {
        take: TakeId,
        through: SampleIndex,
        reason: EndReason,
    },
    Sealed {
        take: TakeId,
        kind: SealKind,
        audio: SealedAudio,
    },
    Discarded {
        take: TakeId,
    },
    /// Durability work failed; the take stays as written for startup recovery.
    Failed {
        take: TakeId,
        error: String,
    },
}

/// Called on the writer thread; implementations hand off and return quickly.
pub trait SpoolOutput: Send {
    fn notice(&mut self, notice: SpoolNotice);
}

#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("spool I/O: {0}")]
    Io(#[from] io::Error),
    #[error("bad capture.json: {0}")]
    Meta(#[from] serde_json::Error),
    #[error("bad spool index: {0}")]
    Index(&'static str),
    #[error("take is not sealed")]
    NotSealed,
    #[error("sealed digest mismatch")]
    Digest,
    #[error("range {from}..{to} is outside the sealed extent {end}")]
    OutOfRange { from: u64, to: u64, end: u64 },
}

/// Named write steps where S11 injects `ENOSPC` or a kill (03 acceptance test 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FaultPoint {
    /// Before a block's PCM `write_all`.
    PcmAppend,
    /// After a short PCM write (torn audio on disk), before the error returns.
    PcmTorn,
    /// Before a block's index record `write_all`.
    IndexAppend,
    /// After a short index write (torn record on disk), before the error returns.
    IndexTorn,
    /// Before a checkpoint's syncs.
    Checkpoint,
    /// Before the accepted-marker sidecar write.
    AcceptMarker,
    /// Before writing the replacement index for a fence trim.
    TrimIndex,
    /// Before atomically switching to the replacement index.
    TrimSwitch,
    /// Before truncating the PCM suffix past the fence.
    TrimTruncate,
    /// Before writing the seal sidecar's temp file.
    SealWrite,
    /// Before the seal sidecar's atomic rename.
    SealRename,
}

/// What an injected fault does at a [`FaultPoint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Fail with `StorageFull` (as `ENOSPC` does) before writing anything.
    Fail,
    /// Write only this many bytes, then fail with `StorageFull` (a short write).
    Short(usize),
}

/// Test seam for S11: consulted at every [`FaultPoint`]. `None` in production.
pub type FaultHook = Arc<dyn Fn(FaultPoint) -> Fault + Send + Sync>;

pub(crate) fn storage_full() -> io::Error {
    io::Error::from(io::ErrorKind::StorageFull)
}

/// Maps a write error to the recorded end reason.
pub(crate) fn reason_for(e: &io::Error) -> EndReason {
    if e.kind() == io::ErrorKind::StorageFull {
        EndReason::DiskFull
    } else {
        EndReason::Io
    }
}

/// Best-effort directory sync (unsupported on some platforms, e.g. Windows).
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Temp-write, sync, atomic rename and directory sync of `capture.json`.
pub(crate) fn write_meta(
    dir: &Path,
    meta: &CaptureMeta,
    faults: Option<&FaultHook>,
    points: (FaultPoint, Option<FaultPoint>),
) -> io::Result<()> {
    let fault = |p| faults.map_or(Fault::None, |f| f(p));
    let bytes = serde_json::to_vec_pretty(meta).map_err(io::Error::other)?;
    let tmp = dir.join("capture.json.tmp");
    let mut f = File::create(&tmp)?;
    match fault(points.0) {
        Fault::None => f.write_all(&bytes)?,
        Fault::Fail => return Err(storage_full()),
        Fault::Short(n) => {
            f.write_all(&bytes[..n.min(bytes.len())])?;
            return Err(storage_full());
        }
    }
    f.sync_all()?;
    drop(f);
    if let Some(p) = points.1
        && fault(p) != Fault::None
    {
        return Err(storage_full());
    }
    fs::rename(&tmp, dir.join(META_FILE))?;
    sync_dir(dir);
    Ok(())
}

pub(crate) fn read_meta(dir: &Path) -> Result<CaptureMeta, SpoolError> {
    Ok(serde_json::from_slice(&fs::read(dir.join(META_FILE))?)?)
}

/// Removes `root/<take>/` for retention or delete (02b rule 5). Idempotent: a missing
/// directory is success, so a purge interrupted by a crash just runs again. The sidecar
/// goes first, so a half-removed directory is never mistaken for an accepted take by the
/// startup scan (it would delete it as provisional instead). Never on the release path.
pub fn remove_take(root: &Path, take: TakeId) -> io::Result<()> {
    let dir = root.join(take.to_string());
    let gone = |r: io::Result<()>| match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    gone(fs::remove_file(dir.join(META_FILE)))?;
    gone(fs::remove_dir_all(&dir))?;
    sync_dir(root);
    Ok(())
}
