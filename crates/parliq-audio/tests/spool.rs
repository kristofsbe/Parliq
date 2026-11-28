//! S11 · Spool crash and ENOSPC injection (03 acceptance test 5, 12 §S11), through the real
//! writer thread and the startup recovery reader.
//!
//! Kill tests re-run this test binary as a child (`s11_child`), let it reach a named write
//! step, and kill it there (SIGKILL on Unix). ENOSPC tests inject `StorageFull` in-process at
//! the same steps; one more uses a real `ENOSPC` from `/dev/full` where it exists.
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_audio::spool::{
    self, EndReason, Fault, FaultHook, FaultPoint, RecoveredState, ScanEntry, SealKind,
    SpoolConfig, SpoolFeed, SpoolHandle, SpoolNotice, SpoolOutput, SpoolReader, SpoolWriter,
    StartRecord,
};
use parliq_core::{
    CaptureStart, CoverageCause, GestureId, ReleaseFence, SampleIndex, StartCoverage, TakeId,
};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const BLOCK: u64 = 1_600;

/// The deterministic test signal.
fn sig(i: u64) -> i16 {
    ((i as u32).wrapping_mul(2_654_435_761) >> 16) as i16
}

fn signal(from: u64, to: u64) -> Vec<i16> {
    (from..to).map(sig).collect()
}

fn tmp_root(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "parliq-s11-{name}-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[derive(Clone, Default)]
struct Notices(Arc<Mutex<Vec<SpoolNotice>>>);

impl SpoolOutput for Notices {
    fn notice(&mut self, n: SpoolNotice) {
        self.0.lock().unwrap().push(n);
    }
}

impl Notices {
    fn wait(&self, what: &str, f: impl Fn(&SpoolNotice) -> bool) -> SpoolNotice {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(n) = self.0.lock().unwrap().iter().find(|n| f(n)) {
                return n.clone();
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn cfg(root: &Path, faults: Option<FaultHook>) -> SpoolConfig {
    let mut c = SpoolConfig::new(root);
    c.checkpoint_every = Duration::from_millis(50);
    c.faults = faults;
    c
}

/// Fails (with `fault`) the `nth` (1-based) time `point` is reached, and only then.
fn fail_nth(point: FaultPoint, nth: usize, fault: Fault) -> FaultHook {
    let seen = AtomicUsize::new(0);
    Arc::new(move |p| {
        if p == point && seen.fetch_add(1, Ordering::SeqCst) + 1 == nth {
            fault
        } else {
            Fault::None
        }
    })
}

/// Fails every time one of `points` is reached (persistent disk-full).
fn fail_always(points: &'static [FaultPoint]) -> FaultHook {
    Arc::new(move |p| {
        if points.contains(&p) {
            Fault::Fail
        } else {
            Fault::None
        }
    })
}

fn feed(f: &mut SpoolFeed, take: TakeId, from: u64, to: u64) {
    let mut at = from;
    while at < to {
        let end = (at + 160).min(to);
        f.pcm(take, at, &signal(at, end));
        at = end;
    }
}

fn fence(at: u64) -> ReleaseFence {
    ReleaseFence {
        key_up_sample: SampleIndex(at.saturating_sub(1_920)),
        fence_sample: SampleIndex(at),
        key_up_host_ns: 1,
        extended_for_speech: false,
    }
}

fn start_record() -> StartRecord {
    StartRecord {
        capture_start: CaptureStart::Cold,
        coverage: StartCoverage::Partial {
            cause: CoverageCause::Cold,
        },
        start_uncovered_us: 31_000,
        sample_ready_us: 31_000,
        origin_host_ns: 5,
    }
}

fn spawn(root: &Path, faults: Option<FaultHook>) -> (SpoolWriter, SpoolHandle, SpoolFeed, Notices) {
    let n = Notices::default();
    let (w, h, f) = SpoolWriter::spawn(cfg(root, faults), Box::new(n.clone())).unwrap();
    (w, h, f, n)
}

fn recovered(entries: &[ScanEntry]) -> HashMap<TakeId, spool::Recovered> {
    entries
        .iter()
        .filter_map(|e| match e {
            ScanEntry::Recovered(r) => Some((r.take, (**r).clone())),
            _ => None,
        })
        .collect()
}

/// The recovered prefix has exactly the samples that were written.
fn assert_prefix_matches(dir: &Path, through: u64) {
    let pcm = std::fs::read(dir.join(spool::PCM_FILE)).unwrap();
    assert!(pcm.len() as u64 >= through * 2);
    for i in 0..through {
        let s = i16::from_le_bytes([pcm[(i * 2) as usize], pcm[(i * 2 + 1) as usize]]);
        assert_eq!(s, sig(i), "sample {i}");
    }
}

// Protects 03 spool step 3/4 (S11 baseline): a sealed take reads back exactly [0, fence)
// with the digest of its PCM, with coverage from the recorded start, and startup recovery
// finds it once and leaves it alone on a second scan.
#[test]
fn sealed_take_round_trips_through_reader_and_scan() {
    let root = tmp_root("seal");
    let (w, h, mut f, n) = spawn(&root, None);
    let take = TakeId::new();
    f.open(take, GestureId(1), 1, "fake");
    f.start(take, start_record());
    feed(&mut f, take, 0, 8_000);
    f.accept(take);
    n.wait("checkpoint", |n| {
        matches!(n, SpoolNotice::AcceptedCheckpoint { .. })
    });
    feed(&mut f, take, 8_000, 17_000);
    f.hold(take, 2);
    f.fence(take, fence(17_000));
    h.seal(take);
    let SpoolNotice::Sealed { kind, audio, .. } =
        n.wait("seal", |n| matches!(n, SpoolNotice::Sealed { .. }))
    else {
        unreachable!()
    };
    assert_eq!(kind, SealKind::Complete);
    assert_eq!(audio.through, SampleIndex(17_000));
    assert_eq!(audio.end_reason, EndReason::Released);
    let mut bytes = Vec::new();
    for s in signal(0, 17_000) {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    assert_eq!(audio.digest, spool::sha256(&bytes));

    let dir = root.join(take.to_string());
    let mut r = SpoolReader::open(&dir, Some(audio.digest)).unwrap();
    assert_eq!(r.end(), SampleIndex(17_000));
    assert_eq!(
        r.range(SampleIndex(1_590)..SampleIndex(3_210)).unwrap(),
        signal(1_590, 3_210)
    );
    assert!(
        r.range(SampleIndex(16_000)..SampleIndex(17_001)).is_err(),
        "bounded to the seal"
    );
    w.shutdown();

    for _ in 0..2 {
        let entries = spool::scan(&root).unwrap();
        assert_eq!(entries.len(), 1);
        let rec = recovered(&entries).remove(&take).unwrap();
        assert!(matches!(
            rec.state,
            RecoveredState::Sealed {
                kind: SealKind::Complete,
                ..
            }
        ));
        assert_eq!(rec.through, SampleIndex(17_000));
        assert_eq!(rec.coverage, start_record().coverage);
        assert_eq!(rec.start_uncovered_us, 31_000);
    }
    let _ = std::fs::remove_dir_all(&root);
}

// Protects 03 provisional admission: an abandoned provisional take is deleted, and a final
// correction (fence below written audio) trims through the replacement index.
#[test]
fn discard_and_fence_trim() {
    let root = tmp_root("trim");
    let (w, h, mut f, n) = spawn(&root, None);
    let a = TakeId::new();
    f.open(a, GestureId(1), 1, "fake");
    feed(&mut f, a, 0, 4_000);
    f.discard(a);
    n.wait("discard", |n| matches!(n, SpoolNotice::Discarded { .. }));
    assert!(!root.join(a.to_string()).exists());

    let b = TakeId::new();
    f.open(b, GestureId(2), 1, "fake");
    f.accept(b);
    feed(&mut f, b, 0, 16_000);
    f.fence(b, fence(12_345));
    h.seal(b);
    let SpoolNotice::Sealed { audio, .. } =
        n.wait("seal", |n| matches!(n, SpoolNotice::Sealed { .. }))
    else {
        unreachable!()
    };
    assert_eq!(audio.through, SampleIndex(12_345));
    let dir = root.join(b.to_string());
    assert_eq!(
        std::fs::metadata(dir.join(spool::PCM_FILE)).unwrap().len(),
        24_690
    );
    let p = spool::validate_prefix(&dir).unwrap();
    assert_eq!(p.through, 12_345);
    assert_eq!(p.records.last().unwrap().frames, 12_345 - 7 * 1_600);
    SpoolReader::open(&dir, Some(audio.digest)).unwrap();
    w.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- kill injection ----------

/// Child side: runs a scenario named by `PQ_S11_CHILD` in `PQ_S11_ROOT` and blocks at its
/// kill point (printing `PQ:at`) until the parent kills it. A no-op in normal runs.
#[test]
fn s11_child() {
    let (Ok(point), Ok(root)) = (std::env::var("PQ_S11_CHILD"), std::env::var("PQ_S11_ROOT"))
    else {
        return;
    };
    let park = || -> ! {
        println!("PQ:at");
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    };
    let blocks = Arc::new(AtomicUsize::new(0));
    let b2 = blocks.clone();
    let p2 = point.clone();
    let hook: FaultHook = Arc::new(move |p| {
        match (p2.as_str(), p) {
            ("pcm_torn", FaultPoint::PcmAppend) if b2.fetch_add(1, Ordering::SeqCst) == 5 => {
                return Fault::Short(1_001);
            }
            ("index_torn", FaultPoint::IndexAppend) if b2.fetch_add(1, Ordering::SeqCst) == 5 => {
                return Fault::Short(7);
            }
            ("pcm_torn", FaultPoint::PcmTorn) | ("index_torn", FaultPoint::IndexTorn) => park(),
            ("checkpoint", FaultPoint::Checkpoint) if b2.fetch_add(1, Ordering::SeqCst) == 2 => {
                park()
            }
            ("trim_switch", FaultPoint::TrimSwitch)
            | ("trim_truncate", FaultPoint::TrimTruncate)
            | ("seal_rename", FaultPoint::SealRename) => park(),
            _ => {}
        }
        Fault::None
    });
    struct Print;
    impl SpoolOutput for Print {
        fn notice(&mut self, n: SpoolNotice) {
            if let SpoolNotice::AcceptedCheckpoint { through, .. } = n {
                println!("PQ:checkpoint {}", through.0);
            }
        }
    }
    let (_w, h, mut f) =
        SpoolWriter::spawn(cfg(Path::new(&root), Some(hook)), Box::new(Print)).unwrap();
    let take: TakeId =
        serde_json::from_str(&format!("\"{}\"", std::env::var("PQ_S11_TAKE").unwrap())).unwrap();
    // A provisional take that is never accepted: recovery must delete it.
    let prov = TakeId::new();
    f.open(prov, GestureId(9), 1, "fake");
    feed(&mut f, prov, 0, 1_000); // less than a block: no PCM writes to count
    f.open(take, GestureId(1), 1, "fake");
    if point == "stream" {
        f.start(take, start_record());
    }
    f.accept(take);
    match point.as_str() {
        "trim_switch" | "trim_truncate" | "seal_rename" => {
            feed(&mut f, take, 0, 16_000);
            let end = if point == "seal_rename" {
                16_000
            } else {
                12_345
            };
            f.fence(take, fence(end));
            h.seal(take);
        }
        _ => {
            // Real time-ish: 10 ms of audio per ms until killed.
            let mut at = 0;
            loop {
                feed(&mut f, take, at, at + 1_600);
                at += 1_600;
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    thread::sleep(Duration::from_secs(30));
    panic!("kill point {point} never reached");
}

/// Runs the child until `PQ:at` (or `checkpoints` checkpoint lines), kills it, and returns
/// the last checkpoint it reported.
fn kill_at(root: &Path, take: TakeId, point: &str, checkpoints: usize) -> u64 {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["s11_child", "--exact", "--nocapture", "--test-threads=1"])
        .env("PQ_S11_CHILD", point)
        .env("PQ_S11_ROOT", root)
        .env("PQ_S11_TAKE", take.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut last = 0;
    let mut seen = 0;
    loop {
        let line = rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap_or_else(|_| panic!("child for {point} went quiet"));
        if let Some(n) = line.strip_prefix("PQ:checkpoint ") {
            last = n.parse().unwrap();
            seen += 1;
            if checkpoints > 0 && seen >= checkpoints {
                break;
            }
        } else if line == "PQ:at" {
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    last
}

// Protects S11 kill injection (03 acceptance 5): a kill at PCM append, index append,
// checkpoint, fence trim (before and after the index switch) and seal rename recovers the
// longest valid accepted prefix exactly once, never less than the last checkpoint, with
// torn suffixes ignored; the unaccepted provisional take is removed; coverage without
// evidence is partial + unknown.
#[test]
fn s11_kill_recovers_valid_prefix() {
    struct Case {
        point: &'static str,
        checkpoints: usize,
        /// Exact prefix expected, or `None` for "at least the last checkpoint".
        through: Option<u64>,
        ignored_index: u64,
        ignored_pcm: u64,
    }
    let cases = [
        Case {
            point: "stream",
            checkpoints: 4,
            through: None,
            ignored_index: 0,
            ignored_pcm: 0,
        },
        Case {
            point: "pcm_torn",
            checkpoints: 0,
            through: Some(5 * BLOCK),
            ignored_index: 0,
            ignored_pcm: 1_001,
        },
        Case {
            point: "index_torn",
            checkpoints: 0,
            through: Some(5 * BLOCK),
            ignored_index: 7,
            ignored_pcm: 3_200,
        },
        Case {
            point: "checkpoint",
            checkpoints: 0,
            through: None,
            ignored_index: 0,
            ignored_pcm: 0,
        },
        Case {
            point: "trim_switch",
            checkpoints: 0,
            through: Some(16_000),
            ignored_index: 0,
            ignored_pcm: 0,
        },
        Case {
            point: "trim_truncate",
            checkpoints: 0,
            through: Some(12_345),
            ignored_index: 0,
            ignored_pcm: 2 * (16_000 - 12_345),
        },
        Case {
            point: "seal_rename",
            checkpoints: 0,
            through: Some(16_000),
            ignored_index: 0,
            ignored_pcm: 0,
        },
    ];
    for c in cases {
        let root = tmp_root(c.point);
        let take = TakeId::new();
        let last_cp = kill_at(&root, take, c.point, c.checkpoints);
        let entries = spool::scan(&root).unwrap();
        let removed = entries
            .iter()
            .filter(|e| matches!(e, ScanEntry::RemovedProvisional { .. }))
            .count();
        assert_eq!(removed, 1, "{}: provisional take removed", c.point);
        let recs = recovered(&entries);
        assert_eq!(recs.len(), 1, "{}: exactly one recovered take", c.point);
        let r = &recs[&take];
        assert!(
            matches!(r.state, RecoveredState::Unsealed),
            "{}: {:?}",
            c.point,
            r.state
        );
        match c.through {
            Some(t) => assert_eq!(r.through.0, t, "{}", c.point),
            None => {
                assert!(
                    r.through.0 >= last_cp && r.through.0 > 0,
                    "{}: {} < checkpoint {last_cp}",
                    c.point,
                    r.through.0
                );
                assert_eq!(r.through.0 % BLOCK, 0, "{}: whole blocks", c.point);
            }
        }
        let p = spool::validate_prefix(&r.dir).unwrap();
        assert_eq!(p.ignored_index_bytes, c.ignored_index, "{}", c.point);
        if c.through.is_some() {
            assert_eq!(p.ignored_pcm_bytes, c.ignored_pcm, "{}", c.point);
        }
        assert_prefix_matches(&r.dir, r.through.0);
        let want_cov = if c.point == "stream" {
            start_record().coverage
        } else {
            StartCoverage::Partial {
                cause: CoverageCause::Unknown,
            }
        };
        assert_eq!(r.coverage, want_cov, "{}", c.point);
        // Exactly once: a second scan finds the same take, still in place.
        assert_eq!(
            recovered(&spool::scan(&root).unwrap()).len(),
            1,
            "{}",
            c.point
        );
        // Startup reconciliation seals exactly the recovered prefix (M1: killing the agent
        // mid-take recovers its valid checkpointed prefix), torn suffixes cut, and the
        // sealed take reads back through the digest-checked reader.
        let sealed = spool::seal_recovered(r).unwrap();
        assert_eq!(sealed.through, r.through, "{}", c.point);
        assert_eq!(sealed.end_reason, EndReason::Recovered, "{}", c.point);
        let p = spool::validate_prefix(&r.dir).unwrap();
        assert_eq!(
            (p.ignored_index_bytes, p.ignored_pcm_bytes),
            (0, 0),
            "{}: torn suffixes cut",
            c.point
        );
        let mut reader = SpoolReader::open(&r.dir, Some(sealed.digest)).unwrap();
        assert_eq!(reader.end(), r.through, "{}", c.point);
        assert_eq!(
            reader.range(SampleIndex(0)..r.through).unwrap(),
            signal(0, r.through.0),
            "{}",
            c.point
        );
        let again = recovered(&spool::scan(&root).unwrap());
        assert!(
            matches!(
                again[&take].state,
                RecoveredState::Sealed {
                    kind: SealKind::Partial,
                    ..
                }
            ),
            "{}: sealed once, found sealed on the next start",
            c.point
        );
        assert_eq!(spool::seal_recovered(&again[&take]).unwrap(), sealed);
        let _ = std::fs::remove_dir_all(&root);
    }
}

// ---------- ENOSPC injection ----------

/// What the startup scan should find after the writer shut down.
#[derive(Debug, PartialEq)]
enum After {
    Sealed(SealKind, u64),
    Unsealed(u64),
    Removed,
}

// Protects S11 ENOSPC (03 acceptance 5, 03 step 2 bounded fallback): StorageFull at each
// write step records a hard partial boundary at the last complete block (or the last
// checkpoint), stops writing that take, and the take still seals or recovers as a valid
// prefix; without a durable acceptance marker nothing is recovered.
#[test]
fn s11_enospc_degrades_to_recorded_partial() {
    use FaultPoint as P;
    let cases: [(&str, FaultHook, Option<u64>, After); 8] = [
        (
            "pcm append",
            fail_nth(P::PcmAppend, 4, Fault::Fail),
            Some(3 * BLOCK),
            After::Sealed(SealKind::Partial, 3 * BLOCK),
        ),
        (
            "short pcm write",
            fail_nth(P::PcmAppend, 4, Fault::Short(999)),
            Some(3 * BLOCK),
            After::Sealed(SealKind::Partial, 3 * BLOCK),
        ),
        (
            "short index write",
            fail_nth(P::IndexAppend, 4, Fault::Short(5)),
            Some(3 * BLOCK),
            After::Sealed(SealKind::Partial, 3 * BLOCK),
        ),
        (
            "checkpoint",
            fail_nth(P::Checkpoint, 2, Fault::Fail),
            None,
            After::Sealed(SealKind::Partial, 0),
        ),
        (
            "acceptance marker",
            fail_always(&[P::AcceptMarker, P::SealWrite]),
            Some(0),
            After::Removed,
        ),
        (
            "fence trim",
            fail_nth(P::TrimIndex, 1, Fault::Fail),
            None,
            After::Unsealed(16_000),
        ),
        (
            "seal write",
            fail_nth(P::SealWrite, 1, Fault::Short(10)),
            None,
            After::Unsealed(12_345),
        ),
        (
            "seal rename",
            fail_nth(P::SealRename, 1, Fault::Fail),
            None,
            After::Unsealed(12_345),
        ),
    ];
    for (name, hook, partial_at, after) in cases {
        let root = tmp_root("enospc");
        let (w, h, mut f, n) = spawn(&root, Some(hook));
        let take = TakeId::new();
        f.open(take, GestureId(1), 1, "fake");
        f.accept(take);
        // Spread the audio so more than one checkpoint can happen.
        for k in 0..4u64 {
            feed(&mut f, take, k * 4_000, (k + 1) * 4_000);
            thread::sleep(Duration::from_millis(60));
        }
        // Trim and seal cases fence below the written audio, so the seal trims first.
        let end = if name == "fence trim" || name.starts_with("seal") {
            12_345
        } else {
            16_000
        };
        f.fence(take, fence(end));
        h.seal(take);
        let terminal = n.wait(name, |n| {
            matches!(n, SpoolNotice::Sealed { .. } | SpoolNotice::Failed { .. })
        });
        let partial = n.0.lock().unwrap().iter().find_map(|n| match n {
            SpoolNotice::Partial {
                through, reason, ..
            } => Some((through.0, *reason)),
            _ => None,
        });
        match partial_at {
            Some(at) => assert_eq!(partial, Some((at, EndReason::DiskFull)), "{name}"),
            None if name == "checkpoint" => {
                assert!(
                    matches!(partial, Some((_, EndReason::DiskFull))),
                    "{name}: {partial:?}"
                );
            }
            None => assert_eq!(partial, None, "{name}"),
        }
        if let SpoolNotice::Sealed { kind, audio, .. } = &terminal {
            assert_eq!(*kind, SealKind::Partial, "{name}");
            assert_eq!(audio.end_reason, EndReason::DiskFull, "{name}");
            let dir = root.join(take.to_string());
            let meta: spool::CaptureMeta =
                serde_json::from_slice(&std::fs::read(dir.join(spool::META_FILE)).unwrap())
                    .unwrap();
            let seal = meta.seal.unwrap();
            assert_eq!(
                seal.missing,
                Some([audio.through.0, end]),
                "{name}: missing range recorded"
            );
            assert_eq!(
                meta.partial.map(|p| p.1),
                Some(EndReason::DiskFull),
                "{name}"
            );
        }
        w.shutdown();
        let entries = spool::scan(&root).unwrap();
        let got = match entries.as_slice() {
            [ScanEntry::Recovered(r)] => match &r.state {
                RecoveredState::Sealed { kind, audio } => {
                    assert_prefix_matches(&r.dir, audio.through.0);
                    After::Sealed(*kind, audio.through.0)
                }
                RecoveredState::Unsealed => {
                    assert_prefix_matches(&r.dir, r.through.0);
                    After::Unsealed(r.through.0)
                }
                s => panic!("{name}: {s:?}"),
            },
            [ScanEntry::RemovedProvisional { .. }] => After::Removed,
            e => panic!("{name}: {e:?}"),
        };
        match (&after, &got) {
            // A checkpoint failure stops writing wherever the stream was; any whole-block
            // partial seal is right.
            (After::Sealed(k, 0), After::Sealed(gk, t)) => {
                assert_eq!(k, gk, "{name}");
                assert!(*t > 0 && t % BLOCK == 0 && *t < 16_000, "{name}: {t}");
            }
            _ => assert_eq!(got, after, "{name}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

// Protects S11 with a real ENOSPC from the OS: `audio.pcm` resolves to /dev/full, so the
// first block fails with errno ENOSPC, recorded as DiskFull at sample 0; the take recovers
// as an empty accepted prefix. Skipped where /dev/full doesn't exist (macOS, Windows).
#[test]
fn s11_real_enospc_from_dev_full() {
    if !Path::new("/dev/full").exists() {
        return;
    }
    let root = tmp_root("devfull");
    let take = TakeId::new();
    let dir = root.join(take.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let linked = link_dev_full(&dir.join(spool::PCM_FILE));
    if !linked {
        return;
    }
    let (w, h, mut f, n) = spawn(&root, None);
    f.open(take, GestureId(1), 1, "fake");
    f.accept(take);
    feed(&mut f, take, 0, 4_000);
    let p = n.wait("partial", |n| matches!(n, SpoolNotice::Partial { .. }));
    assert_eq!(
        p,
        SpoolNotice::Partial {
            take,
            through: SampleIndex(0),
            reason: EndReason::DiskFull
        }
    );
    f.fence(take, fence(4_000));
    h.seal(take);
    n.wait("terminal", |n| {
        matches!(n, SpoolNotice::Sealed { .. } | SpoolNotice::Failed { .. })
    });
    w.shutdown();
    let recs = recovered(&spool::scan(&root).unwrap());
    assert_eq!(recs[&take].through, SampleIndex(0));
    let _ = std::fs::remove_dir_all(&root);
}

/// Symlinks `at` to /dev/full via `ln -s` (keeps the test free of platform cfgs).
fn link_dev_full(at: &Path) -> bool {
    Command::new("ln")
        .arg("-s")
        .arg("/dev/full")
        .arg(at)
        .status()
        .is_ok_and(|s| s.success())
}

// Protects 03 step 2: when the ingress → writer queue fills, a hard partial boundary is
// recorded and the take seals as Partial with the missing range, never as complete.
#[test]
fn writer_stall_records_hard_partial() {
    let root = tmp_root("stall");
    let stall = Arc::new(AtomicUsize::new(0));
    let s2 = stall.clone();
    let hook: FaultHook = Arc::new(move |p| {
        if p == FaultPoint::PcmAppend && s2.fetch_add(1, Ordering::SeqCst) == 1 {
            thread::sleep(Duration::from_millis(300)); // a stalled disk
        }
        Fault::None
    });
    let mut c = cfg(&root, Some(hook));
    c.queue_samples = 3_200;
    let n = Notices::default();
    let (w, h, mut f) = SpoolWriter::spawn(c, Box::new(n.clone())).unwrap();
    let take = TakeId::new();
    f.open(take, GestureId(1), 1, "fake");
    f.accept(take);
    feed(&mut f, take, 0, 3_200);
    thread::sleep(Duration::from_millis(50)); // the writer is now stuck in block 2
    feed(&mut f, take, 3_200, 16_000);
    let SpoolNotice::Partial {
        through, reason, ..
    } = n.wait("partial", |n| matches!(n, SpoolNotice::Partial { .. }))
    else {
        unreachable!()
    };
    assert_eq!(reason, EndReason::WriterStalled);
    assert!(through.0 >= 3_200 && through.0 < 16_000, "{through:?}");
    f.fence(take, fence(16_000));
    h.seal(take);
    let SpoolNotice::Sealed { kind, audio, .. } =
        n.wait("seal", |n| matches!(n, SpoolNotice::Sealed { .. }))
    else {
        unreachable!()
    };
    assert_eq!(kind, SealKind::Partial);
    assert_eq!(audio.through, through, "sealed through the boundary");
    w.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

// review 2026-11-28 A1: startup recovery scans only the directories that existed before
// capture started, so a take opened at launch is never deleted or truncated, and a take
// whose sidecar can't be parsed is kept (it may be accepted) instead of deleted.
#[test]
fn recovery_scan_skips_new_takes_and_keeps_unreadable_sidecars() {
    let root = tmp_root("snapshot");
    let torn = root.join(TakeId::new().to_string());
    std::fs::create_dir_all(&torn).unwrap();
    std::fs::write(torn.join(spool::META_FILE), b"{\"accepted\": tr").unwrap();
    let bare = root.join(TakeId::new().to_string());
    std::fs::create_dir_all(&bare).unwrap();
    let before = spool::take_dirs(&root).unwrap();
    // This session's first take appears after the snapshot.
    let live = root.join(TakeId::new().to_string());
    std::fs::create_dir_all(&live).unwrap();
    let entries = spool::scan_dirs(&before).unwrap();
    assert!(
        live.exists(),
        "a take opened after the snapshot is never touched"
    );
    assert!(torn.exists(), "an unparsable sidecar is kept");
    assert!(
        !bare.exists(),
        "a directory without a sidecar is provisional"
    );
    assert!(
        entries
            .iter()
            .any(|e| matches!(e, ScanEntry::Unreadable { dir, .. } if *dir == torn))
    );
    let _ = std::fs::remove_dir_all(&root);
}
