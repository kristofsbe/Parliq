//! Startup recovery and sealed reads (03 · Spool step 4, Public boundary `SpoolReader`).
//!
//! Recovery keeps the maximal prefix with contiguous records from sample 0, complete audio
//! bytes and matching CRCs; torn journal or PCM suffixes are ignored. A sealed take counts
//! as complete only when its digest validates. Unaccepted provisional takes are removed.
//! Coverage comes from the sidecar's recorded start; without it recovery reports
//! `partial` + `unknown`, never `full`.

use super::format::{self, HEADER_LEN, RECORD_LEN, Record};
use super::sha256::Hasher;
use super::{
    CaptureMeta, EndReason, SealKind, SealRecord, SealedAudio, SpoolError, SpoolPhase, read_meta,
    sync_dir, write_meta,
};
use parliq_core::{
    AudioArtifactId, CoverageCause, OnsetEvidence, SampleIndex, Sha256, StartCoverage, TakeId,
};
use parliq_platform::signpost::{DISK_ID, Name, SignpostSpan};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// The validated readable prefix of a take's journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix {
    /// Exclusive end of the valid prefix.
    pub through: u64,
    pub records: Vec<Record>,
    /// Index bytes past the valid prefix (torn or invalid records).
    pub ignored_index_bytes: u64,
    /// PCM bytes past the valid prefix.
    pub ignored_pcm_bytes: u64,
    digest: Sha256,
}

impl Prefix {
    /// SHA-256 of the prefix's PCM bytes `[0, through)`.
    pub fn digest(&self) -> Sha256 {
        self.digest
    }
}

/// Validates `blocks.idx` against `audio.pcm` from sample 0 and stops at the first record
/// that isn't contiguous, overflows, runs past the audio bytes or fails its CRC.
pub fn validate_prefix(dir: &Path) -> Result<Prefix, SpoolError> {
    let idx = fs::read(dir.join(format::INDEX_FILE))?;
    let mut pcm = File::open(dir.join(format::PCM_FILE))?;
    let pcm_len = pcm.metadata()?.len();
    let mut hasher = Hasher::new();
    let mut p = Prefix {
        through: 0,
        records: Vec::new(),
        ignored_index_bytes: 0,
        ignored_pcm_bytes: pcm_len,
        digest: Hasher::new().finish(),
    };
    if idx.len() < HEADER_LEN {
        // Torn right after creation: an empty prefix.
        p.ignored_index_bytes = idx.len() as u64;
        return Ok(p);
    }
    if !format::header_ok(&idx) {
        return Err(SpoolError::Index("bad header"));
    }
    let mut buf = Vec::new();
    let (recs, _) = idx[HEADER_LEN..].as_chunks::<RECORD_LEN>();
    let mut used = HEADER_LEN;
    for raw in recs {
        let r = Record::decode(raw);
        let Some(end) = r.end() else { break };
        if r.start != p.through || end * 2 > pcm_len {
            break;
        }
        buf.resize(r.frames as usize * 2, 0);
        pcm.seek(SeekFrom::Start(r.start * 2))?;
        pcm.read_exact(&mut buf)?;
        if format::crc32(&buf) != r.crc {
            break;
        }
        hasher.update(&buf);
        p.records.push(r);
        p.through = end;
        used += RECORD_LEN;
    }
    p.ignored_index_bytes = (idx.len() - used) as u64;
    p.ignored_pcm_bytes = pcm_len - p.through * 2;
    p.digest = hasher.finish();
    Ok(p)
}

/// SHA-256 of PCM samples `[0, end)` using the validated records.
fn digest_through(dir: &Path, prefix: &Prefix, end: u64) -> Result<Sha256, SpoolError> {
    if end == prefix.through {
        return Ok(prefix.digest);
    }
    let mut f = File::open(dir.join(format::PCM_FILE))?;
    let mut h = Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut left = end * 2;
    while left > 0 {
        let n = (buf.len() as u64).min(left) as usize;
        f.read_exact(&mut buf[..n])?;
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(h.finish())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveredState {
    /// The seal validated: the take's audio is exactly `[0, audio.through)`.
    Sealed { kind: SealKind, audio: SealedAudio },
    /// Accepted but never sealed (crash or failed seal): possible-post, offered for review.
    Unsealed,
    /// A seal record that didn't validate; treated like `Unsealed`.
    SealInvalid,
}

/// One accepted take found at startup.
#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub take: TakeId,
    pub dir: PathBuf,
    pub meta: CaptureMeta,
    pub state: RecoveredState,
    /// Valid readable prefix (equal to the seal end when sealed).
    pub through: SampleIndex,
    pub coverage: StartCoverage,
    pub start_uncovered_us: i64,
    pub onset_evidence: Option<OnsetEvidence>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScanEntry {
    Recovered(Box<Recovered>),
    /// A provisional take with no durable acceptance, deleted.
    RemovedProvisional {
        dir: PathBuf,
    },
    /// An accepted take whose files can't be read (reported, left in place).
    Unreadable {
        dir: PathBuf,
        error: String,
    },
}

/// Recovers one take directory that has a readable, accepted sidecar.
fn recover_take(dir: &Path, meta: CaptureMeta) -> Result<Recovered, SpoolError> {
    let prefix = validate_prefix(dir)?;
    let mut through = prefix.through;
    let state = match meta.seal {
        Some(s) if meta.phase == SpoolPhase::Sealed && s.end <= prefix.through => {
            if digest_through(dir, &prefix, s.end)? == s.sha256 {
                through = s.end;
                RecoveredState::Sealed {
                    kind: s.kind,
                    audio: SealedAudio {
                        id: s.artifact,
                        through: SampleIndex(s.end),
                        digest: s.sha256,
                        end_reason: s.reason,
                    },
                }
            } else {
                RecoveredState::SealInvalid
            }
        }
        Some(_) => RecoveredState::SealInvalid,
        None => RecoveredState::Unsealed,
    };
    let (coverage, uncovered) = match meta.start {
        Some(s) => (s.coverage, s.start_uncovered_us),
        None => (
            StartCoverage::Partial {
                cause: CoverageCause::Unknown,
            },
            0,
        ),
    };
    Ok(Recovered {
        take: meta.take,
        dir: dir.to_owned(),
        onset_evidence: meta.onset_evidence,
        meta,
        state,
        through: SampleIndex(through),
        coverage,
        start_uncovered_us: uncovered,
    })
}

/// Startup scan of the `takes/` root: recovers accepted takes and deletes provisional ones
/// (a missing or unaccepted sidecar means acceptance was never durable; an unreadable one is
/// kept and reported). Only directories named as a `TakeId` are touched.
pub fn scan(root: &Path) -> io::Result<Vec<ScanEntry>> {
    scan_dirs(&take_dirs(root)?)
}

/// The take directories under `root` right now. Startup recovery snapshots these before
/// capture can open a new take, so it never touches this session's takes (review
/// 2026-11-28 A1: a first press at launch raced the scan, which deleted or truncated it).
pub fn take_dirs(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for e in entries {
        let e = e?;
        if e.file_type()?.is_dir() && e.file_name().to_str().is_some_and(is_take_id) {
            out.push(e.path());
        }
    }
    Ok(out)
}

/// [`scan`] over a snapshot from [`take_dirs`]. A directory without a sidecar is
/// provisional (or half-removed: [`super::remove_take`] drops the sidecar first) and is
/// deleted; one whose sidecar can't be read or parsed is kept and reported, never deleted,
/// since it may hold an accepted take.
pub fn scan_dirs(dirs: &[PathBuf]) -> io::Result<Vec<ScanEntry>> {
    let mut out = Vec::new();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        match read_meta(dir) {
            Ok(meta) if meta.accepted => match recover_take(dir, meta) {
                Ok(r) => out.push(ScanEntry::Recovered(Box::new(r))),
                Err(err) => out.push(ScanEntry::Unreadable {
                    dir: dir.clone(),
                    error: err.to_string(),
                }),
            },
            Ok(_) => {
                fs::remove_dir_all(dir)?;
                out.push(ScanEntry::RemovedProvisional { dir: dir.clone() });
            }
            Err(SpoolError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                fs::remove_dir_all(dir)?;
                out.push(ScanEntry::RemovedProvisional { dir: dir.clone() });
            }
            Err(err) => out.push(ScanEntry::Unreadable {
                dir: dir.clone(),
                error: err.to_string(),
            }),
        }
    }
    Ok(out)
}

/// Seals a recovered take that was left open (03 step 4, M1 "killing the agent mid-take
/// recovers its valid checkpointed prefix"): the journal and audio are cut back to the
/// validated prefix, synced, and the sidecar gets a `Partial` seal with reason
/// [`EndReason::Recovered`] over exactly `[0, through)`. Startup only, never on the release
/// path. A take that is already validly sealed is returned as is.
pub fn seal_recovered(r: &Recovered) -> Result<SealedAudio, SpoolError> {
    if let RecoveredState::Sealed { audio, .. } = r.state {
        return Ok(audio);
    }
    let _span = SignpostSpan::begin(Name::SpoolSeal, DISK_ID);
    let dir = &r.dir;
    let prefix = validate_prefix(dir)?;
    // Cut the torn suffixes: a replacement index (synced, atomically switched), then audio.
    let tmp = dir.join("blocks.idx.tmp");
    let mut out = format::header().to_vec();
    for rec in &prefix.records {
        out.extend_from_slice(&rec.encode());
    }
    let mut f = File::create(&tmp)?;
    f.write_all(&out)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, dir.join(format::INDEX_FILE))?;
    sync_dir(dir);
    let pcm = OpenOptions::new()
        .write(true)
        .open(dir.join(format::PCM_FILE))?;
    pcm.set_len(prefix.through * 2)?;
    pcm.sync_data()?;
    let mut meta = r.meta.clone();
    let audio = SealedAudio {
        id: AudioArtifactId::new(),
        through: SampleIndex(prefix.through),
        digest: prefix.digest(),
        end_reason: EndReason::Recovered,
    };
    meta.phase = SpoolPhase::Sealed;
    meta.seal = Some(SealRecord {
        kind: SealKind::Partial,
        reason: EndReason::Recovered,
        end: prefix.through,
        sha256: audio.digest,
        artifact: audio.id,
        missing: None,
    });
    write_meta(dir, &meta, None, (super::FaultPoint::SealWrite, None))?;
    Ok(audio)
}

/// A directory name that is a `TakeId` (ULID text).
fn is_take_id(name: &str) -> bool {
    serde_json::from_value::<TakeId>(serde_json::Value::String(name.into())).is_ok()
}

/// Bounded reads of a sealed take (03 · `SpoolReader`). The store maps artifact IDs and
/// leases to directories; this reader works on the directory.
pub struct SpoolReader {
    pcm: File,
    end: u64,
    records: Vec<Record>,
    meta: CaptureMeta,
}

impl SpoolReader {
    /// Validates the seal, the index through the sealed extent and the PCM digest (and
    /// `expected`, when the caller holds one).
    pub fn open(dir: &Path, expected: Option<Sha256>) -> Result<Self, SpoolError> {
        let meta = read_meta(dir)?;
        let seal = match meta.seal {
            Some(s) if meta.phase == SpoolPhase::Sealed => s,
            _ => return Err(SpoolError::NotSealed),
        };
        let prefix = validate_prefix(dir)?;
        if seal.end > prefix.through {
            return Err(SpoolError::Index("sealed extent is not fully indexed"));
        }
        let digest = digest_through(dir, &prefix, seal.end)?;
        if digest != seal.sha256 || expected.is_some_and(|e| e != digest) {
            return Err(SpoolError::Digest);
        }
        Ok(Self {
            pcm: File::open(dir.join(format::PCM_FILE))?,
            end: seal.end,
            records: prefix.records,
            meta,
        })
    }

    pub fn end(&self) -> SampleIndex {
        SampleIndex(self.end)
    }

    pub fn meta(&self) -> &CaptureMeta {
        &self.meta
    }

    /// Samples in `range`, bounded to the sealed extent; every covered block's CRC is
    /// re-checked.
    pub fn range(&mut self, range: Range<SampleIndex>) -> Result<Vec<i16>, SpoolError> {
        let (from, to) = (range.start.0, range.end.0);
        if from > to || to > self.end {
            return Err(SpoolError::OutOfRange {
                from,
                to,
                end: self.end,
            });
        }
        let mut out = Vec::with_capacity((to - from) as usize);
        let mut buf = Vec::new();
        for r in &self.records {
            let r_end = r.start + u64::from(r.frames);
            if r_end <= from || r.start >= to {
                continue;
            }
            buf.resize(r.frames as usize * 2, 0);
            self.pcm.seek(SeekFrom::Start(r.start * 2))?;
            self.pcm.read_exact(&mut buf)?;
            if format::crc32(&buf) != r.crc {
                return Err(SpoolError::Index("block CRC changed since open"));
            }
            let a = from.max(r.start) - r.start;
            let b = to.min(r_end) - r.start;
            out.extend(
                buf[(a * 2) as usize..(b * 2) as usize]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes(*c)),
            );
        }
        Ok(out)
    }
}
