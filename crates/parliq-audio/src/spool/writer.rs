//! The spool writer thread and its two handles.
//!
//! [`SpoolFeed`] belongs to the capture owner: it enqueues without blocking (an unbounded
//! channel with a sample budget, plus a buffer pool so steady-state blocks don't allocate).
//! [`SpoolHandle`] is the coordinator's: it asks for the seal after the post or a settled
//! no-post decision and attaches the frozen settings. The writer does all file work.

use super::format::{self, Record};
use super::sha256::Hasher;
use super::{
    CaptureMeta, EndReason, Fault, FaultHook, FaultPoint, META_FILE, META_VERSION, SealKind,
    SealRecord, SealedAudio, SpoolNotice, SpoolOutput, SpoolPhase, StartRecord, reason_for,
    storage_full, sync_dir, write_meta,
};
use parliq_core::{
    AudioArtifactId, DumpId, GestureId, OnsetEvidence, ReleaseFence, SampleIndex, TakeId,
};
use parliq_platform::signpost::{DISK_ID, Name, SignpostSpan};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct SpoolConfig {
    /// The private `takes/` directory; one subdirectory per take.
    pub root: PathBuf,
    /// Writer block target (03: initial 100 ms = 1,600 samples). Final records can be shorter.
    pub block_samples: usize,
    /// Accepted active audio is checkpointed at least this often (03: initial 1 s).
    pub checkpoint_every: Duration,
    /// Ingress → writer budget (03: initial 2 s of canonical PCM).
    pub queue_samples: usize,
    /// Safety net: a fenced take the coordinator never asked to seal is sealed after this.
    pub auto_seal_after: Duration,
    /// S11 fault injection; `None` in production.
    pub faults: Option<FaultHook>,
}

impl SpoolConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            block_samples: 1_600,
            checkpoint_every: Duration::from_secs(1),
            queue_samples: 32_000,
            auto_seal_after: Duration::from_secs(15),
            faults: None,
        }
    }
}

enum Msg {
    Open {
        take: TakeId,
        gesture: GestureId,
        press_ns: u64,
        device: String,
    },
    Start {
        take: TakeId,
        record: StartRecord,
    },
    Pcm {
        take: TakeId,
        start: u64,
        pcm: Vec<i16>,
    },
    Gap {
        take: TakeId,
        from: u64,
        to: u64,
    },
    Overflow {
        take: TakeId,
        at: u64,
    },
    Accept {
        take: TakeId,
    },
    Hold {
        take: TakeId,
        key_up_ns: u64,
    },
    Onset {
        take: TakeId,
        evidence: OnsetEvidence,
    },
    Fence {
        take: TakeId,
        fence: ReleaseFence,
    },
    Annotate {
        take: TakeId,
        dump: Option<DumpId>,
        settings: Option<serde_json::Value>,
    },
    Seal {
        take: TakeId,
    },
    Cancel {
        take: TakeId,
    },
    Interrupt {
        take: TakeId,
        reason: EndReason,
    },
    Discard {
        take: TakeId,
    },
    Shutdown,
}

/// The coordinator's handle (`Clone`, `Send`).
#[derive(Clone)]
pub struct SpoolHandle {
    tx: Sender<Msg>,
}

impl SpoolHandle {
    /// After the post or a settled no-post decision: seal to exactly `[0, fence)`. Sent
    /// before the fence is known, the seal waits for it.
    pub fn seal(&self, take: TakeId) {
        let _ = self.tx.send(Msg::Seal { take });
    }

    /// Records the Dump and the frozen `ResolvedTakeSettings` in the sidecar (persisted with
    /// the next sidecar write: acceptance, checkpoint or seal).
    pub fn annotate(
        &self,
        take: TakeId,
        dump: Option<DumpId>,
        settings: Option<serde_json::Value>,
    ) {
        let _ = self.tx.send(Msg::Annotate {
            take,
            dump,
            settings,
        });
    }

    /// An interrupted take: seal the verified prefix as `Partial`.
    pub fn interrupt(&self, take: TakeId, reason: EndReason) {
        let _ = self.tx.send(Msg::Interrupt { take, reason });
    }

    /// Records engine-side onset evidence (`EarlyFirstWord`) in the sidecar.
    pub fn onset(&self, take: TakeId, evidence: OnsetEvidence) {
        let _ = self.tx.send(Msg::Onset { take, evidence });
    }
}

/// The capture owner's feed. Every call enqueues and returns; none touches the disk.
pub struct SpoolFeed {
    tx: Sender<Msg>,
    queued: Arc<AtomicUsize>,
    cap: usize,
    pool: Receiver<Vec<i16>>,
    /// The take whose audio overflowed the queue; its later audio is dropped.
    overflowed: Option<TakeId>,
}

impl SpoolFeed {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
    }

    /// A new provisional take.
    pub fn open(&mut self, take: TakeId, gesture: GestureId, press_ns: u64, device: &str) {
        self.send(Msg::Open {
            take,
            gesture,
            press_ns,
            device: device.to_owned(),
        });
    }

    pub fn start(&self, take: TakeId, record: StartRecord) {
        self.send(Msg::Start { take, record });
    }

    /// Canonical PCM16 at `start` (contiguous per take). Over the queue budget, records a
    /// hard partial boundary at `start` and drops this and all later audio of the take.
    pub fn pcm(&mut self, take: TakeId, start: u64, pcm: &[i16]) {
        if pcm.is_empty() || self.overflowed == Some(take) {
            return;
        }
        if self.queued.load(Ordering::Acquire) + pcm.len() > self.cap {
            self.overflowed = Some(take);
            self.send(Msg::Overflow { take, at: start });
            return;
        }
        let mut v = self.pool.try_recv().unwrap_or_default();
        v.clear();
        v.extend_from_slice(pcm);
        self.queued.fetch_add(pcm.len(), Ordering::AcqRel);
        self.send(Msg::Pcm {
            take,
            start,
            pcm: v,
        });
    }

    /// Ingress filled `[from, to)` with silence after a device gap.
    pub fn gap(&self, take: TakeId, from: u64, to: u64) {
        self.send(Msg::Gap { take, from, to });
    }

    /// The gesture passed the intent threshold: persist acceptance, then checkpoint.
    pub fn accept(&self, take: TakeId) {
        self.send(Msg::Accept { take });
    }

    /// Physical key-up: no disk sync for this take until the seal is requested.
    pub fn hold(&self, take: TakeId, key_up_ns: u64) {
        self.send(Msg::Hold { take, key_up_ns });
    }

    pub fn onset(&self, take: TakeId, evidence: OnsetEvidence) {
        self.send(Msg::Onset { take, evidence });
    }

    /// The final logical fence. A fence below audio already written trims it at seal.
    pub fn fence(&self, take: TakeId, fence: ReleaseFence) {
        self.send(Msg::Fence { take, fence });
    }

    /// Esc on an accepted take: seal what was captured as `Cancelled`.
    pub fn cancel(&self, take: TakeId) {
        self.send(Msg::Cancel { take });
    }

    pub fn interrupt(&self, take: TakeId, reason: EndReason) {
        self.send(Msg::Interrupt { take, reason });
    }

    /// An abandoned provisional take: delete it.
    pub fn discard(&self, take: TakeId) {
        self.send(Msg::Discard { take });
    }
}

/// Owns the writer thread.
pub struct SpoolWriter {
    tx: Sender<Msg>,
    join: Option<JoinHandle<()>>,
}

impl SpoolWriter {
    pub fn spawn(
        cfg: SpoolConfig,
        out: Box<dyn SpoolOutput>,
    ) -> io::Result<(Self, SpoolHandle, SpoolFeed)> {
        fs::create_dir_all(&cfg.root)?;
        let (tx, rx) = mpsc::channel();
        let (pool_tx, pool_rx) = mpsc::channel();
        let queued = Arc::new(AtomicUsize::new(0));
        let feed = SpoolFeed {
            tx: tx.clone(),
            queued: queued.clone(),
            cap: cfg.queue_samples,
            pool: pool_rx,
            overflowed: None,
        };
        let join = thread::Builder::new()
            .name("parliq-spool".into())
            .spawn(move || {
                Writer {
                    cfg,
                    out,
                    queued,
                    pool: pool_tx,
                    takes: HashMap::new(),
                    bytes: Vec::with_capacity(4_096),
                }
                .run(rx);
            })?;
        Ok((
            Self {
                tx: tx.clone(),
                join: Some(join),
            },
            SpoolHandle { tx },
            feed,
        ))
    }

    /// Seals fenced accepted takes, seals unfenced ones as `Partial(Shutdown)`, discards
    /// provisional ones, and joins the thread.
    pub fn shutdown(mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for SpoolWriter {
    fn drop(&mut self) {
        if let Some(j) = self.join.take() {
            let _ = self.tx.send(Msg::Shutdown);
            let _ = j.join();
        }
    }
}

struct TakeState {
    dir: PathBuf,
    meta: CaptureMeta,
    meta_dirty: bool,
    pcm: Option<File>,
    idx: Option<File>,
    /// Received samples not yet written; `buf[0]` is sample `written`.
    buf: Vec<i16>,
    received: u64,
    /// Complete, indexed end (the readable prefix).
    written: u64,
    synced: u64,
    records: Vec<Record>,
    hasher: Hasher,
    last_checkpoint: Option<Instant>,
    /// Key-up seen: no syncs until the seal is requested.
    hold: bool,
    /// Degraded: a hard partial boundary was recorded; nothing more is written.
    dead: Option<EndReason>,
    fenced_at: Option<Instant>,
    seal_requested: bool,
}

struct Writer {
    cfg: SpoolConfig,
    out: Box<dyn SpoolOutput>,
    queued: Arc<AtomicUsize>,
    pool: Sender<Vec<i16>>,
    takes: HashMap<TakeId, TakeState>,
    bytes: Vec<u8>,
}

/// Runs a write step through the fault hook.
fn faulted(
    faults: Option<&FaultHook>,
    point: FaultPoint,
    torn: FaultPoint,
    file: &mut File,
    bytes: &[u8],
) -> io::Result<()> {
    match faults.map_or(Fault::None, |f| f(point)) {
        Fault::None => file.write_all(bytes),
        Fault::Fail => Err(storage_full()),
        Fault::Short(n) => {
            file.write_all(&bytes[..n.min(bytes.len())])?;
            if let Some(f) = faults {
                f(torn);
            }
            Err(storage_full())
        }
    }
}

fn check(faults: Option<&FaultHook>, point: FaultPoint) -> io::Result<()> {
    match faults.map_or(Fault::None, |f| f(point)) {
        Fault::None => Ok(()),
        _ => Err(storage_full()),
    }
}

impl Writer {
    fn notice(&mut self, n: SpoolNotice) {
        self.out.notice(n);
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let msg = match rx.recv_timeout(self.next_deadline()) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Msg::Shutdown),
            };
            if let Some(m) = msg {
                if matches!(m, Msg::Shutdown) {
                    self.shutdown();
                    return;
                }
                self.handle(m);
            }
            self.housekeeping();
        }
    }

    fn next_deadline(&self) -> Duration {
        let now = Instant::now();
        let mut d = Duration::from_secs(3_600);
        for t in self.takes.values() {
            if let Some(at) = t.fenced_at {
                d = d.min((at + self.cfg.auto_seal_after).saturating_duration_since(now));
            }
            if t.meta.accepted && !t.hold && t.dead.is_none() && t.written > t.synced {
                let due = t
                    .last_checkpoint
                    .map_or(now, |c| c + self.cfg.checkpoint_every);
                d = d.min(due.saturating_duration_since(now));
            }
        }
        d.max(Duration::from_millis(1))
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Open {
                take,
                gesture,
                press_ns,
                device,
            } => self.open(take, gesture, press_ns, device),
            Msg::Pcm { take, start, pcm } => {
                self.queued.fetch_sub(pcm.len(), Ordering::AcqRel);
                self.pcm(take, start, &pcm);
                let _ = self.pool.send(pcm);
            }
            Msg::Start { take, record } => self.edit(take, |m| m.start = Some(record)),
            Msg::Gap { take, from, to } => self.edit(take, |m| m.known_gaps.push([from, to])),
            Msg::Onset { take, evidence } => {
                self.edit(take, |m| m.onset_evidence = Some(evidence));
            }
            Msg::Annotate {
                take,
                dump,
                settings,
            } => self.edit(take, |m| {
                m.dump = dump.or(m.dump);
                if settings.is_some() {
                    m.settings = settings;
                }
            }),
            Msg::Overflow { take, at } => {
                // Everything before `at` was queued ahead of this message and is written
                // now; the boundary is hard.
                let block = self.cfg.block_samples.max(1);
                while self
                    .takes
                    .get(&take)
                    .is_some_and(|t| t.dead.is_none() && !t.buf.is_empty())
                {
                    self.write_block(take, block);
                }
                self.degrade(take, Some(at), EndReason::WriterStalled);
            }
            Msg::Accept { take } => self.accept(take),
            Msg::Hold { take, key_up_ns } => {
                if let Some(t) = self.takes.get_mut(&take) {
                    t.hold = true;
                    t.meta.key_up_host_ns = Some(key_up_ns);
                }
            }
            Msg::Fence { take, fence } => {
                let Some(t) = self.takes.get_mut(&take) else {
                    return;
                };
                t.meta.fence = Some(fence);
                t.hold = true;
                t.fenced_at = Some(Instant::now());
                if t.seal_requested {
                    self.seal(take, SealKind::Complete, EndReason::Released);
                }
            }
            Msg::Seal { take } => {
                let Some(t) = self.takes.get_mut(&take) else {
                    return;
                };
                t.seal_requested = true;
                if t.meta.fence.is_some() {
                    self.seal(take, SealKind::Complete, EndReason::Released);
                }
            }
            Msg::Cancel { take } => {
                if self.takes.get(&take).is_some_and(|t| t.meta.accepted) {
                    self.seal(take, SealKind::Cancelled, EndReason::Cancelled);
                } else {
                    self.discard(take);
                }
            }
            Msg::Interrupt { take, reason } => {
                if self.takes.get(&take).is_some_and(|t| t.meta.accepted) {
                    self.seal(take, SealKind::Partial, reason);
                } else {
                    self.discard(take);
                }
            }
            Msg::Discard { take } => self.discard(take),
            Msg::Shutdown => {}
        }
    }

    fn edit(&mut self, take: TakeId, f: impl FnOnce(&mut CaptureMeta)) {
        if let Some(t) = self.takes.get_mut(&take) {
            f(&mut t.meta);
            t.meta_dirty = true;
        }
    }

    fn open(&mut self, take: TakeId, gesture: GestureId, press_ns: u64, device: String) {
        let dir = self.cfg.root.join(take.to_string());
        let meta = CaptureMeta {
            format: META_VERSION,
            take,
            gesture: gesture.0,
            accepted: false,
            phase: SpoolPhase::Provisional,
            device,
            press_host_ns: press_ns,
            start: None,
            onset_evidence: None,
            key_up_host_ns: None,
            fence: None,
            known_gaps: Vec::new(),
            partial: None,
            dump: None,
            settings: None,
            seal: None,
        };
        let files = (|| -> io::Result<(File, File)> {
            fs::create_dir_all(&dir)?;
            let opts = || {
                let mut o = OpenOptions::new();
                o.read(true).write(true).create(true).truncate(true);
                o
            };
            let pcm = opts().open(dir.join(format::PCM_FILE))?;
            let mut idx = opts().open(dir.join(format::INDEX_FILE))?;
            idx.write_all(&format::header())?;
            // Provisional sidecar: not synced, and a torn one reads as "never accepted".
            fs::write(
                dir.join(META_FILE),
                serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?,
            )?;
            Ok((pcm, idx))
        })();
        let mut t = TakeState {
            dir,
            meta,
            meta_dirty: false,
            pcm: None,
            idx: None,
            buf: Vec::with_capacity(self.cfg.block_samples * 2),
            received: 0,
            written: 0,
            synced: 0,
            records: Vec::new(),
            hasher: Hasher::new(),
            last_checkpoint: None,
            hold: false,
            dead: None,
            fenced_at: None,
            seal_requested: false,
        };
        match files {
            Ok((p, i)) => {
                t.pcm = Some(p);
                t.idx = Some(i);
                self.takes.insert(take, t);
            }
            Err(e) => {
                t.dead = Some(reason_for(&e));
                t.meta.partial = Some((0, reason_for(&e)));
                self.takes.insert(take, t);
                self.notice(SpoolNotice::Partial {
                    take,
                    through: SampleIndex(0),
                    reason: reason_for(&e),
                });
            }
        }
    }

    fn pcm(&mut self, take: TakeId, start: u64, pcm: &[i16]) {
        let block = self.cfg.block_samples.max(1);
        let Some(t) = self.takes.get_mut(&take) else {
            return;
        };
        if t.dead.is_some() {
            return;
        }
        if start != t.received {
            tracing::error!(take = %take, start, expected = t.received, "spool audio is not contiguous");
            self.degrade(take, None, EndReason::Io);
            return;
        }
        t.buf.extend_from_slice(pcm);
        t.received += pcm.len() as u64;
        while self
            .takes
            .get(&take)
            .is_some_and(|t| t.dead.is_none() && t.buf.len() >= block)
        {
            self.write_block(take, block);
        }
    }

    /// Writes the first `n` buffered samples as one block: PCM first, then its index record.
    fn write_block(&mut self, take: TakeId, n: usize) {
        let faults = self.cfg.faults.clone();
        let Some(t) = self.takes.get_mut(&take) else {
            return;
        };
        let (Some(pcm), Some(idx)) = (t.pcm.as_mut(), t.idx.as_mut()) else {
            return;
        };
        let n = n.min(t.buf.len());
        if n == 0 {
            return;
        }
        self.bytes.clear();
        format::pcm_bytes(&t.buf[..n], &mut self.bytes);
        let rec = Record {
            start: t.written,
            frames: n as u32,
            crc: format::crc32(&self.bytes),
        };
        let r = faulted(
            faults.as_ref(),
            FaultPoint::PcmAppend,
            FaultPoint::PcmTorn,
            pcm,
            &self.bytes,
        )
        .and_then(|()| {
            faulted(
                faults.as_ref(),
                FaultPoint::IndexAppend,
                FaultPoint::IndexTorn,
                idx,
                &rec.encode(),
            )
        });
        match r {
            Ok(()) => {
                t.written += n as u64;
                t.records.push(rec);
                t.hasher.update(&self.bytes);
                t.buf.drain(..n);
            }
            Err(e) => {
                tracing::warn!(take = %take, error = %e, "spool append failed");
                self.degrade(take, None, reason_for(&e));
            }
        }
    }

    /// Records a hard partial boundary (`at`, default the readable end) and stops writing.
    fn degrade(&mut self, take: TakeId, at: Option<u64>, reason: EndReason) {
        let Some(t) = self.takes.get_mut(&take) else {
            return;
        };
        if t.dead.is_some() {
            return;
        }
        let through = at.unwrap_or(t.written);
        t.dead = Some(reason);
        t.buf.clear();
        if t.meta.partial.is_none_or(|(p, _)| p > through) {
            t.meta.partial = Some((through, reason));
        }
        t.meta_dirty = true;
        self.notice(SpoolNotice::Partial {
            take,
            through: SampleIndex(through),
            reason,
        });
    }

    fn accept(&mut self, take: TakeId) {
        let faults = self.cfg.faults.clone();
        let Some(t) = self.takes.get_mut(&take) else {
            return;
        };
        if t.meta.accepted {
            return;
        }
        t.meta.accepted = true;
        t.meta.phase = SpoolPhase::OpenAccepted;
        if t.pcm.is_none() {
            return;
        }
        match write_meta(
            &t.dir,
            &t.meta,
            faults.as_ref(),
            (FaultPoint::AcceptMarker, None),
        ) {
            Ok(()) => t.meta_dirty = false,
            Err(e) => {
                // Without a durable marker a crash discards the take: nothing is recoverable.
                tracing::warn!(take = %take, error = %e, "acceptance marker failed");
                self.degrade(take, Some(0), reason_for(&e));
                return;
            }
        }
        self.checkpoint(take);
    }

    /// Syncs audio, then index (03 step 1), then a dirty sidecar.
    fn checkpoint(&mut self, take: TakeId) {
        let faults = self.cfg.faults.clone();
        let Some(t) = self.takes.get_mut(&take) else {
            return;
        };
        if !t.meta.accepted || t.hold || t.dead.is_some() || t.written <= t.synced {
            return;
        }
        let _span = SignpostSpan::begin(Name::SpoolSync, DISK_ID);
        let r = (|| -> io::Result<()> {
            check(faults.as_ref(), FaultPoint::Checkpoint)?;
            if let Some(p) = t.pcm.as_ref() {
                p.sync_data()?;
            }
            if let Some(i) = t.idx.as_ref() {
                i.sync_data()?;
            }
            if t.meta_dirty {
                write_meta(&t.dir, &t.meta, None, (FaultPoint::SealWrite, None))?;
                t.meta_dirty = false;
            }
            Ok(())
        })();
        t.last_checkpoint = Some(Instant::now());
        match r {
            Ok(()) => {
                t.synced = t.written;
                let through = SampleIndex(t.written);
                self.notice(SpoolNotice::AcceptedCheckpoint { take, through });
            }
            Err(e) => {
                tracing::warn!(take = %take, error = %e, "spool checkpoint failed");
                let synced = t.synced;
                self.degrade(take, Some(synced), reason_for(&e));
            }
        }
    }

    fn housekeeping(&mut self) {
        let now = Instant::now();
        let mut due = Vec::new();
        let mut auto = Vec::new();
        for (id, t) in &self.takes {
            if t.fenced_at
                .is_some_and(|f| now >= f + self.cfg.auto_seal_after)
            {
                auto.push(*id);
            } else if t
                .last_checkpoint
                .is_none_or(|c| now >= c + self.cfg.checkpoint_every)
            {
                due.push(*id);
            }
        }
        for id in due {
            self.checkpoint(id);
        }
        for id in auto {
            tracing::warn!(take = %id, "sealing a fenced take the coordinator never sealed");
            self.seal(id, SealKind::Complete, EndReason::Released);
        }
    }

    /// Seals and removes the take. On failure the files stay for startup recovery.
    fn seal(&mut self, take: TakeId, kind: SealKind, reason: EndReason) {
        let block = self.cfg.block_samples.max(1);
        // Flush the remainder as a final, possibly shorter record.
        while self
            .takes
            .get(&take)
            .is_some_and(|t| t.dead.is_none() && !t.buf.is_empty())
        {
            self.write_block(take, block);
        }
        let Some(mut t) = self.takes.remove(&take) else {
            return;
        };
        let faults = self.cfg.faults.clone();
        let span = SignpostSpan::begin(Name::SpoolSeal, DISK_ID);
        let sealed = seal_take(&mut t, kind, reason, faults.as_ref(), &mut self.bytes);
        drop(span);
        match sealed {
            Ok((kind, audio)) => self.notice(SpoolNotice::Sealed { take, kind, audio }),
            Err(e) => {
                tracing::warn!(take = %take, error = %e, "spool seal failed");
                self.notice(SpoolNotice::Failed {
                    take,
                    error: e.to_string(),
                });
            }
        }
    }

    fn discard(&mut self, take: TakeId) {
        let Some(t) = self.takes.remove(&take) else {
            return;
        };
        drop((t.pcm, t.idx));
        match fs::remove_dir_all(&t.dir) {
            Ok(()) => self.notice(SpoolNotice::Discarded { take }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.notice(SpoolNotice::Discarded { take });
            }
            Err(e) => self.notice(SpoolNotice::Failed {
                take,
                error: e.to_string(),
            }),
        }
    }

    fn shutdown(&mut self) {
        let ids: Vec<TakeId> = self.takes.keys().copied().collect();
        for id in ids {
            let Some(t) = self.takes.get(&id) else {
                continue;
            };
            match (t.meta.accepted, t.meta.fence.is_some()) {
                (true, true) => self.seal(id, SealKind::Complete, EndReason::Released),
                (true, false) => self.seal(id, SealKind::Partial, EndReason::Shutdown),
                (false, _) => self.discard(id),
            }
        }
    }
}

/// Reads PCM bytes `[from, to)` (sample indices) from the take's audio file.
fn read_pcm(dir: &Path, from: u64, to: u64, out: &mut Vec<u8>) -> io::Result<()> {
    let mut f = File::open(dir.join(format::PCM_FILE))?;
    f.seek(SeekFrom::Start(from * 2))?;
    out.clear();
    out.resize(((to - from) * 2) as usize, 0);
    f.read_exact(out)
}

/// The seal sequence (03 step 3): optional fence trim through a replacement index, final
/// syncs, digest, then the seal sidecar by temp-write, sync and atomic rename.
fn seal_take(
    t: &mut TakeState,
    kind: SealKind,
    reason: EndReason,
    faults: Option<&FaultHook>,
    bytes: &mut Vec<u8>,
) -> io::Result<(SealKind, SealedAudio)> {
    let (mut kind, mut reason) = (kind, reason);
    let target = match kind {
        SealKind::Complete => t.meta.fence.map_or(t.written, |f| f.fence_sample.0),
        SealKind::Partial | SealKind::Cancelled => t.written,
    };
    if let Some(d) = t.dead {
        if kind == SealKind::Complete {
            kind = SealKind::Partial;
        }
        reason = if kind == SealKind::Cancelled {
            reason
        } else {
            d
        };
    }
    let mut trimmed = false;
    if t.written > target {
        trim(t, target, faults, bytes)?;
        trimmed = true;
    }
    let end = t.written.min(target);
    let missing = (end < target).then_some([end, target]);
    if missing.is_some() && kind == SealKind::Complete {
        kind = SealKind::Partial;
        reason = EndReason::Io;
    }
    if t.dead.is_some()
        && let Some(p) = t.pcm.as_ref()
    {
        // Drop any torn suffix left by a short write; the index already ignores it.
        let _ = p.set_len(end * 2);
    }
    check(faults, FaultPoint::Checkpoint)?;
    if let Some(p) = t.pcm.as_ref() {
        p.sync_data()?;
    }
    if let Some(i) = t.idx.as_ref() {
        i.sync_data()?;
    }
    let digest = if trimmed {
        let mut h = Hasher::new();
        let step = 1 << 16;
        let mut at = 0;
        while at < end {
            let to = (at + step).min(end);
            read_pcm(&t.dir, at, to, bytes)?;
            h.update(bytes);
            at = to;
        }
        h.finish()
    } else {
        t.hasher.clone().finish()
    };
    let artifact = AudioArtifactId::new();
    t.meta.phase = SpoolPhase::Sealed;
    t.meta.seal = Some(SealRecord {
        kind,
        reason,
        end,
        sha256: digest,
        artifact,
        missing,
    });
    write_meta(
        &t.dir,
        &t.meta,
        faults,
        (FaultPoint::SealWrite, Some(FaultPoint::SealRename)),
    )?;
    Ok((
        kind,
        SealedAudio {
            id: artifact,
            through: SampleIndex(end),
            digest,
            end_reason: reason,
        },
    ))
}

/// Final correction to `end` (03 step 3): a same-directory replacement index with the
/// corrected final record, synced and atomically switched in before the PCM suffix is
/// truncated. Before the switch the old journal validates; after it the suffix is ignored.
fn trim(
    t: &mut TakeState,
    end: u64,
    faults: Option<&FaultHook>,
    bytes: &mut Vec<u8>,
) -> io::Result<()> {
    let mut keep: Vec<Record> = t
        .records
        .iter()
        .copied()
        .filter(|r| r.start < end)
        .collect();
    if let Some(last) = keep.last_mut() {
        let last_end = last.start + u64::from(last.frames);
        if last_end > end {
            read_pcm(&t.dir, last.start, end, bytes)?;
            last.frames = (end - last.start) as u32;
            last.crc = format::crc32(bytes);
        }
    }
    check(faults, FaultPoint::TrimIndex)?;
    let tmp = t.dir.join("blocks.idx.tmp");
    let mut f = File::create(&tmp)?;
    let mut out = format::header().to_vec();
    for r in &keep {
        out.extend_from_slice(&r.encode());
    }
    f.write_all(&out)?;
    f.sync_all()?;
    drop(f);
    check(faults, FaultPoint::TrimSwitch)?;
    fs::rename(&tmp, t.dir.join(format::INDEX_FILE))?;
    sync_dir(&t.dir);
    t.idx = Some(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(t.dir.join(format::INDEX_FILE))?,
    );
    t.records = keep;
    t.written = end;
    check(faults, FaultPoint::TrimTruncate)?;
    if let Some(p) = t.pcm.as_ref() {
        p.set_len(end * 2)?;
        p.sync_data()?;
    }
    Ok(())
}
