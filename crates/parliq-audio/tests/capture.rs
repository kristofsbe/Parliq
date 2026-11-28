//! The capture owner through the real `MicDriver` boundary, with a synthetic 48 kHz device
//! that delivers 10 ms blocks of a signal (by default a ramp: value = seconds since the
//! epoch began).
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_audio::capture::{CaptureCmd, CaptureConfig, CaptureHandle, CaptureOutput, StartReport};
use parliq_audio::spool::{self, SpoolConfig, SpoolNotice, SpoolOutput, SpoolReader, SpoolWriter};
use parliq_core::{
    CaptureStart, CoverageCause, GestureId, OnsetEvidence, ReleaseFence, SampleIndex,
    StartCoverage, TakeId,
};
use parliq_platform::{
    DeviceGeometry, DriverFormat, FrozenCapture, MicDriver, RawBlockMeta, RawBlockSinkHandle,
    SourceEpoch, SourceError,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;
const BLOCK: u32 = 480;

fn clock() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    // Offset so host times are never near zero.
    1_000_000_000 + BASE.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Device signal by epoch-local device sample index.
type Signal = fn(u64) -> f32;

fn ramp(i: u64) -> f32 {
    i as f32 / RATE as f32
}

/// Deterministic room noise, band RMS well under the gate floor.
fn room(i: u64) -> f32 {
    let h = (i as u32).wrapping_mul(2_654_435_761) >> 8;
    0.000_4 * ((h & 0xFFFF) as f32 / 65_536.0 - 0.5)
}

/// Continuous speech-level tone: speaking from before the press to after the release.
fn talking(i: u64) -> f32 {
    0.05 * (2.0 * std::f32::consts::PI * 600.0 * i as f32 / RATE as f32).sin() + room(i)
}

struct FakeDriver {
    sink: Arc<Mutex<Option<RawBlockSinkHandle>>>,
    run: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    epoch: u64,
    signal: Signal,
    bluetooth: bool,
    /// Drop this block (a device gap the pre-roll fills with silence).
    skip_block: Option<u64>,
}

impl FakeDriver {
    fn new(signal: Signal) -> Self {
        Self {
            sink: Arc::default(),
            run: Arc::default(),
            worker: None,
            epoch: 0,
            signal,
            bluetooth: false,
            skip_block: None,
        }
    }
}

impl MicDriver for FakeDriver {
    fn probe(&self, _: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        Ok(DeviceGeometry {
            name: "fake".into(),
            rate_hz: f64::from(RATE),
            channels: 1,
            slice_frames: BLOCK,
            bluetooth: self.bluetooth,
        })
    }
    fn prepare(
        &mut self,
        _: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok((
            SourceEpoch(0),
            DriverFormat {
                native_rate_hz: f64::from(RATE),
                native_channels: 1,
            },
        ))
    }
    fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        self.run.store(true, Ordering::SeqCst);
        let (sink, run, signal, skip) = (
            self.sink.clone(),
            self.run.clone(),
            self.signal,
            self.skip_block,
        );
        self.worker = Some(thread::spawn(move || {
            // A realistic cold open: the first block arrives ~20 ms after start.
            thread::sleep(Duration::from_millis(20));
            let t0 = clock();
            let mut n = 0u64;
            let mut buf = vec![0.0f32; BLOCK as usize];
            while run.load(Ordering::SeqCst) {
                let due = t0 + (n + 1) * u64::from(BLOCK) * 1_000_000_000 / u64::from(RATE);
                while clock() < due {
                    thread::sleep(Duration::from_micros(500));
                }
                for (i, s) in buf.iter_mut().enumerate() {
                    *s = signal(n * u64::from(BLOCK) + i as u64);
                }
                let meta = RawBlockMeta {
                    host_ns: t0 + n * u64::from(BLOCK) * 1_000_000_000 / u64::from(RATE),
                    device_sample: n * u64::from(BLOCK),
                    callback_ns: clock(),
                    frames: BLOCK,
                    channels: 1,
                    host_time_valid: true,
                    sample_time_valid: true,
                    discontinuity: false,
                };
                if skip != Some(n)
                    && let Some(s) = sink.lock().unwrap().as_mut()
                {
                    s.push(meta, &buf);
                }
                n += 1;
            }
        }));
        self.epoch += 1;
        Ok(SourceEpoch(self.epoch))
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        self.run.store(false, Ordering::SeqCst);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        Ok(())
    }
    fn close(&mut self) -> Result<(), SourceError> {
        self.stop()
    }
}

#[derive(Default)]
struct Log {
    ready: Vec<(GestureId, StartReport)>,
    audio: Vec<(GestureId, SampleIndex, Vec<f32>)>,
    fence: Vec<(GestureId, ReleaseFence)>,
    onset: Vec<(GestureId, OnsetEvidence)>,
    failed: Vec<String>,
    mic: Vec<bool>,
    meter: Vec<(u16, u16)>,
    gaps: Vec<GestureId>,
}

struct Out(Arc<Mutex<Log>>);

impl CaptureOutput for Out {
    fn ready(&mut self, g: GestureId, r: StartReport) {
        self.0.lock().unwrap().ready.push((g, r));
    }
    fn audio(&mut self, g: GestureId, s: SampleIndex, a: &[f32]) {
        self.0.lock().unwrap().audio.push((g, s, a.to_vec()));
    }
    fn fence(&mut self, g: GestureId, f: ReleaseFence) {
        self.0.lock().unwrap().fence.push((g, f));
    }
    fn onset_suspected(&mut self, g: GestureId, e: OnsetEvidence) {
        self.0.lock().unwrap().onset.push((g, e));
    }
    fn failed(&mut self, _: Option<GestureId>, e: String) {
        self.0.lock().unwrap().failed.push(e);
    }
    fn gap(&mut self, g: GestureId) {
        self.0.lock().unwrap().gaps.push(g);
    }
    fn mic(&mut self, live: bool) {
        self.0.lock().unwrap().mic.push(live);
    }
    fn meter(&mut self, peak: u16, rms: u16) {
        self.0.lock().unwrap().meter.push((peak, rms));
    }
}

fn wait_for(log: &Mutex<Log>, what: &str, f: impl Fn(&Log) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !f(&log.lock().unwrap()) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn spawn_with(signal: Signal) -> (CaptureHandle, Arc<Mutex<Log>>) {
    spawn_device(signal, false)
}

fn spawn_device(signal: Signal, bluetooth: bool) -> (CaptureHandle, Arc<Mutex<Log>>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let h = CaptureHandle::spawn(
        move || FakeDriver {
            bluetooth,
            ..FakeDriver::new(signal)
        },
        CaptureConfig::new(clock),
        Box::new(Out(log.clone())),
    )
    .unwrap();
    (h, log)
}

fn spawn() -> (CaptureHandle, Arc<Mutex<Log>>) {
    spawn_with(ramp)
}

fn arm(h: &CaptureHandle, gesture: GestureId) -> u64 {
    let press_ns = clock();
    h.send(CaptureCmd::Arm {
        gesture,
        take: TakeId::new(),
        press_ns,
    });
    press_ns
}

/// The take's audio, asserting it is contiguous from 0 and ends exactly at the fence.
fn take_audio(l: &Log, g: GestureId, f: &ReleaseFence) -> Vec<f32> {
    let mut all = Vec::new();
    for (_, s, a) in l.audio.iter().filter(|(ag, _, _)| *ag == g) {
        assert_eq!(s.0, all.len() as u64, "audio is contiguous");
        all.extend_from_slice(a);
    }
    assert_eq!(
        all.len() as u64,
        f.fence_sample.0,
        "audio ends exactly at the fence"
    );
    all
}

// Protects AC first-word (03): a cold take is marked partial with its uncovered time, its
// canonical audio is contiguous from SampleIndex(0) and ends exactly at the projected fence
// (key-up + 120 ms base tail); a warm press then keeps 300 ms of same-epoch pre-roll.
#[test]
fn cold_take_is_partial_and_fenced_then_warm_press_keeps_preroll() {
    let (h, log) = spawn();
    let g1 = GestureId(1);
    arm(&h, g1);
    wait_for(&log, "cold ready", |l| !l.ready.is_empty());
    let r = log.lock().unwrap().ready[0].1;
    assert_eq!(r.start, CaptureStart::Cold);
    assert_eq!(
        r.coverage,
        StartCoverage::Partial {
            cause: CoverageCause::Cold
        }
    );
    assert!(
        r.start_uncovered_us > 10_000 && r.start_uncovered_us < 200_000,
        "{r:?}"
    );

    thread::sleep(Duration::from_millis(250));
    let key_up = clock();
    h.send(CaptureCmd::Release {
        gesture: g1,
        key_up_ns: key_up,
    });
    wait_for(&log, "fence", |l| !l.fence.is_empty());
    {
        let l = log.lock().unwrap();
        let f = l.fence[0].1;
        let key_up_sample =
            ((key_up - r.origin_host_ns) as u128 * 16_000).div_ceil(1_000_000_000) as u64;
        assert_eq!(f.key_up_sample.0, key_up_sample);
        assert_eq!(f.fence_sample.0, key_up_sample + 1_920);
        let mut next = 0u64;
        let mut all = Vec::new();
        for (g, s, a) in &l.audio {
            assert_eq!(*g, g1);
            assert_eq!(s.0, next, "audio is contiguous");
            next += a.len() as u64;
            all.extend_from_slice(a);
        }
        assert_eq!(next, f.fence_sample.0, "audio ends exactly at the fence");
        // The ramp resampled and quantized once to PCM16 (03 step 2): each canonical step is
        // 1/16000 s within one LSB (away from the filter edge), on the exact i16 grid.
        for w in all[64..all.len() - 1].windows(2) {
            assert_eq!(w[0] * 32_768.0, (w[0] * 32_768.0).round());
            assert!(
                (w[1] - w[0] - 1.0 / 16_000.0).abs() < 1.0 / 32_768.0 + 2e-6,
                "{} -> {}",
                w[0],
                w[1]
            );
        }
        assert_eq!(l.mic, [true], "accepted take leaves the mic warm");
    }

    // Warm press after the ring has filled: full coverage reaching 300 ms back.
    thread::sleep(Duration::from_millis(500));
    let g2 = GestureId(2);
    arm(&h, g2);
    wait_for(&log, "warm ready", |l| l.ready.len() == 2);
    let w = log.lock().unwrap().ready[1].1;
    assert_eq!(w.start, CaptureStart::Warm);
    assert_eq!(w.coverage, StartCoverage::Full);
    assert_eq!(w.start_uncovered_us, 0);
    assert!(
        (w.sample_ready_us + 300_000).abs() <= 100,
        "pre-roll reaches back {w:?}"
    );

    // Abandoning inside the warm window keeps the window (no mic stop).
    h.send(CaptureCmd::Abandon { gesture: g2 });
    thread::sleep(Duration::from_millis(150));
    assert_eq!(log.lock().unwrap().mic, [true]);
    assert!(log.lock().unwrap().failed.is_empty());
    h.send(CaptureCmd::Shutdown);
}

/// An HFP headset's cold open (S8 session A2): 40 ms of digital zeros, then the ramp.
fn hfp(i: u64) -> f32 {
    if i < 1_920 { 0.0 } else { 0.25 + ramp(i) }
}

// Protects the first-word hard rule on Bluetooth input (03 · Ready cue, ADR-051): `Ready`
// (the `listening` cue) waits for the first non-zero sample, the zero run counts as
// uncovered, and the take starts at real audio. The same zeros on a wired device are
// trusted (BlackHole silence), so its `Ready` comes ~40 ms sooner.
#[test]
fn bluetooth_zero_run_holds_ready_and_counts_as_uncovered() {
    let mut uncovered = Vec::new();
    for bluetooth in [false, true] {
        let (h, log) = spawn_device(hfp, bluetooth);
        let g = GestureId(1);
        let press = arm(&h, g);
        wait_for(&log, "ready", |l| !l.ready.is_empty());
        let r = log.lock().unwrap().ready[0].1;
        assert_eq!(r.start, CaptureStart::Cold);
        assert_eq!(
            r.coverage,
            StartCoverage::Partial {
                cause: CoverageCause::Cold
            }
        );
        assert_eq!(r.start_uncovered_us, r.sample_ready_us, "{r:?}");
        assert!(r.origin_host_ns > press);
        uncovered.push(r.start_uncovered_us);
        thread::sleep(Duration::from_millis(100));
        h.send(CaptureCmd::Release {
            gesture: g,
            key_up_ns: clock(),
        });
        wait_for(&log, "fence", |l| !l.fence.is_empty());
        let l = log.lock().unwrap();
        let audio = take_audio(&l, g, &l.fence[0].1);
        if bluetooth {
            // Real audio from the first sample: no zeros were passed off as the take's start.
            assert!(audio[0] > 0.1, "first sample {}", audio[0]);
        } else {
            assert_eq!(audio[0], 0.0);
        }
        drop(l);
        h.send(CaptureCmd::Shutdown);
    }
    // The fake device's first block lands ≥ 20 ms after the start; on Bluetooth the take
    // starts 40 ms of zeros later.
    assert!(uncovered[0] >= 20_000, "{uncovered:?}");
    assert!(uncovered[1] >= 60_000, "{uncovered:?}");
}

// Protects 03: an abandoned press never starts the warm window.
#[test]
fn abandoned_cold_press_returns_to_prepared() {
    let (h, log) = spawn();
    let g = GestureId(7);
    arm(&h, g);
    wait_for(&log, "ready", |l| !l.ready.is_empty());
    h.send(CaptureCmd::Abandon { gesture: g });
    wait_for(&log, "mic stop", |l| l.mic == [true, false]);
    assert!(log.lock().unwrap().fence.is_empty());
    h.send(CaptureCmd::Shutdown);
}

// Protects 03 step 4 quiet shortcut on the live path: a warm take released after 120 ms of
// quiet, with a settled noise estimate, gets a zero tail and its audio ends at the key-up.
#[test]
fn quiet_warm_release_has_zero_tail() {
    let (h, log) = spawn_with(room);
    let g1 = GestureId(1);
    arm(&h, g1);
    wait_for(&log, "cold ready", |l| !l.ready.is_empty());
    h.send(CaptureCmd::Release {
        gesture: g1,
        key_up_ns: clock(),
    });
    wait_for(&log, "first fence", |l| !l.fence.is_empty());
    thread::sleep(Duration::from_millis(400));
    let g2 = GestureId(2);
    arm(&h, g2);
    wait_for(&log, "warm ready", |l| l.ready.len() == 2);
    thread::sleep(Duration::from_millis(600));
    h.send(CaptureCmd::Release {
        gesture: g2,
        key_up_ns: clock(),
    });
    wait_for(&log, "second fence", |l| l.fence.len() == 2);
    let l = log.lock().unwrap();
    let f = l.fence[1].1;
    assert_eq!(f.fence_sample, f.key_up_sample, "zero tail: {f:?}");
    assert!(!f.extended_for_speech);
    take_audio(&l, g2, &f);
    assert!(l.onset.is_empty(), "room noise is never onset evidence");
    h.send(CaptureCmd::Shutdown);
}

// Protects 03 onset-clip detector and step 4 extension on the live path: speech already
// under way at a cold open flags EarlyGate during the take, and speech through the release
// extends the fence to the 200 ms cap.
#[test]
fn talking_through_cold_start_and_release() {
    let (h, log) = spawn_with(talking);
    let g = GestureId(3);
    arm(&h, g);
    wait_for(&log, "onset evidence", |l| !l.onset.is_empty());
    assert!(
        log.lock().unwrap().fence.is_empty(),
        "reported during the take"
    );
    thread::sleep(Duration::from_millis(250));
    h.send(CaptureCmd::Release {
        gesture: g,
        key_up_ns: clock(),
    });
    wait_for(&log, "fence", |l| !l.fence.is_empty());
    let l = log.lock().unwrap();
    assert_eq!(l.onset, [(g, OnsetEvidence::EarlyGate)]);
    let f = l.fence[0].1;
    assert!(f.extended_for_speech, "{f:?}");
    assert_eq!(f.fence_sample.0, f.key_up_sample.0 + 3_200);
    take_audio(&l, g, &f);
    h.send(CaptureCmd::Shutdown);
}

#[derive(Clone, Default)]
struct Notices(Arc<Mutex<Vec<SpoolNotice>>>);
impl SpoolOutput for Notices {
    fn notice(&mut self, n: SpoolNotice) {
        self.0.lock().unwrap().push(n);
    }
}

// Protects 03 acceptance 2 (live/replay equality) and the spool lifecycle through the
// capture owner: the sealed artifact holds exactly the emitted take audio as PCM16, the
// recorded coverage and fence; an abandoned press leaves nothing behind.
#[test]
fn capture_spools_exactly_the_emitted_take() {
    let root = std::env::temp_dir().join(format!("parliq-capture-spool-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let notices = Notices::default();
    let (writer, spool_h, feed) =
        SpoolWriter::spawn(SpoolConfig::new(&root), Box::new(notices.clone())).unwrap();
    let log = Arc::new(Mutex::new(Log::default()));
    let h = CaptureHandle::spawn_with_spool(
        || FakeDriver::new(talking),
        CaptureConfig::new(clock),
        Box::new(Out(log.clone())),
        Some(feed),
    )
    .unwrap();

    let abandoned = TakeId::new();
    h.send(CaptureCmd::Arm {
        gesture: GestureId(1),
        take: abandoned,
        press_ns: clock(),
    });
    wait_for(&log, "ready", |l| !l.ready.is_empty());
    h.send(CaptureCmd::Abandon {
        gesture: GestureId(1),
    });

    let g = GestureId(2);
    let take = TakeId::new();
    h.send(CaptureCmd::Arm {
        gesture: g,
        take,
        press_ns: clock(),
    });
    h.send(CaptureCmd::Accept { gesture: g });
    thread::sleep(Duration::from_millis(400));
    h.send(CaptureCmd::Release {
        gesture: g,
        key_up_ns: clock(),
    });
    wait_for(&log, "fence", |l| !l.fence.is_empty());
    // The coordinator seals after the post.
    spool_h.seal(take);
    let deadline = Instant::now() + Duration::from_secs(5);
    let audio = loop {
        if let Some(a) = notices.0.lock().unwrap().iter().find_map(|n| match n {
            SpoolNotice::Sealed { take: t, audio, .. } if *t == take => Some(*audio),
            _ => None,
        }) {
            break a;
        }
        assert!(Instant::now() < deadline, "no seal");
        thread::sleep(Duration::from_millis(5));
    };
    let l = log.lock().unwrap();
    let f = l.fence.iter().find(|(fg, _)| *fg == g).unwrap().1;
    let live = take_audio(&l, g, &f);
    assert_eq!(audio.through, f.fence_sample);
    let mut r = SpoolReader::open(&root.join(take.to_string()), Some(audio.digest)).unwrap();
    let replay = r.range(SampleIndex(0)..f.fence_sample).unwrap();
    assert!(
        live.iter()
            .zip(&replay)
            .all(|(a, b)| *a == f32::from(*b) / 32_768.0),
        "live audio equals the spooled PCM16 / 32768"
    );
    let meta = r.meta().clone();
    assert_eq!(meta.fence, Some(f));
    assert_eq!(meta.onset_evidence, Some(OnsetEvidence::EarlyGate));
    // Abandoning the cold first press stopped the mic, so this press is cold too.
    assert!(
        meta.start
            .is_some_and(|s| s.capture_start == CaptureStart::Cold)
    );
    drop(l);
    h.send(CaptureCmd::Shutdown);
    writer.shutdown();
    assert!(
        !root.join(abandoned.to_string()).exists(),
        "abandoned take discarded"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = spool::scan(&root);
}

// Protects 14 M4 "settings changes without a restart" for `audio.warm_window`: turning the
// window off while it runs stops the mic now, and the next accepted take leaves it off.
// review 2026-11-28 A4: switching channel on the same device drops the warm pre-roll (it
// holds the old channel), so the next press starts cold instead of prepending 300 ms of it.
#[test]
fn channel_change_drops_warm_preroll() {
    let (h, log) = spawn();
    let take = |g: GestureId| {
        arm(&h, g);
        wait_for(&log, "ready", |l| l.ready.iter().any(|r| r.0 == g));
        thread::sleep(Duration::from_millis(100));
        h.send(CaptureCmd::Release {
            gesture: g,
            key_up_ns: clock(),
        });
        wait_for(&log, "fence", |l| l.fence.iter().any(|f| f.0 == g));
    };
    take(GestureId(1));
    thread::sleep(Duration::from_millis(200));
    h.send(CaptureCmd::SetInput {
        device_uid: None,
        prefer_non_bluetooth: true,
        channel: 1,
    });
    wait_for(&log, "warm mic closed", |l| l.mic == [true, false]);
    take(GestureId(2));
    let starts: Vec<_> = log
        .lock()
        .unwrap()
        .ready
        .iter()
        .map(|r| r.1.start)
        .collect();
    assert_eq!(starts, [CaptureStart::Cold, CaptureStart::Cold]);
    h.send(CaptureCmd::Shutdown);
}

// review 2026-11-28 A2: a device gap inside a take is filled with silence and reported
// once, so the coordinator keeps the take as a partial draft instead of auto-pasting it.
#[test]
fn device_gap_inside_take_is_reported_once() {
    let log = Arc::new(Mutex::new(Log::default()));
    let h = CaptureHandle::spawn(
        move || FakeDriver {
            skip_block: Some(30),
            ..FakeDriver::new(talking)
        },
        CaptureConfig::new(clock),
        Box::new(Out(log.clone())),
    )
    .unwrap();
    let g = GestureId(40);
    arm(&h, g);
    wait_for(&log, "ready", |l| l.ready.iter().any(|r| r.0 == g));
    thread::sleep(Duration::from_millis(500));
    h.send(CaptureCmd::Release {
        gesture: g,
        key_up_ns: clock(),
    });
    wait_for(&log, "fence", |l| l.fence.iter().any(|f| f.0 == g));
    let l = log.lock().unwrap();
    assert_eq!(l.gaps, [g]);
    let f = l.fence.iter().find(|f| f.0 == g).unwrap().1;
    assert!(!take_audio(&l, g, &f).is_empty());
    drop(l);
    h.send(CaptureCmd::Shutdown);
}

#[test]
fn warm_window_off_applies_live() {
    let (h, log) = spawn();
    let take = |g: GestureId| {
        arm(&h, g);
        wait_for(&log, "ready", |l| l.ready.iter().any(|r| r.0 == g));
        thread::sleep(Duration::from_millis(100));
        h.send(CaptureCmd::Release {
            gesture: g,
            key_up_ns: clock(),
        });
        wait_for(&log, "fence", |l| l.fence.iter().any(|f| f.0 == g));
    };
    take(GestureId(1));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        log.lock().unwrap().mic,
        [true],
        "default window keeps it warm"
    );
    h.send(CaptureCmd::SetWarmWindow(None));
    wait_for(&log, "warm window closed", |l| l.mic == [true, false]);
    take(GestureId(2));
    wait_for(&log, "no window after the next take", |l| {
        l.mic == [true, false, true, false]
    });
    let starts: Vec<_> = log
        .lock()
        .unwrap()
        .ready
        .iter()
        .map(|r| r.1.start)
        .collect();
    assert_eq!(starts, [CaptureStart::Cold, CaptureStart::Cold]);
    h.send(CaptureCmd::Shutdown);
}

// Protects 13 §3.3.4's live meter and 03's warm-mic rules: the meter opens a cold mic and
// reports peak/RMS at a low rate, feeds no take, and never starts the warm window: off
// again, the mic it opened stops. With warm off, a take during the meter doesn't stop the
// mic under it, and the meter off afterwards does.
#[test]
fn meter_opens_the_mic_but_never_warms_it() {
    let (h, log) = spawn_with(talking);
    h.send(CaptureCmd::Meter(true));
    wait_for(&log, "meter reports", |l| l.meter.len() >= 3);
    {
        let l = log.lock().unwrap();
        assert_eq!(l.mic, [true]);
        assert!(
            l.audio.is_empty() && l.ready.is_empty(),
            "no take, no audio out"
        );
        let (peak, rms) = l.meter[2];
        // 0.05 tone: peak ≈ 1638, RMS ≈ 1158 (PCM16 magnitudes).
        assert!(
            (1500..1800).contains(&peak) && (1000..1300).contains(&rms),
            "{:?}",
            l.meter
        );
    }
    // ~10 Hz, not per block.
    let n0 = log.lock().unwrap().meter.len();
    thread::sleep(Duration::from_millis(500));
    let n = log.lock().unwrap().meter.len() - n0;
    assert!((3..=7).contains(&n), "{n} reports in 500 ms");
    h.send(CaptureCmd::Meter(false));
    wait_for(&log, "mic closed with the meter", |l| {
        l.mic == [true, false]
    });

    // Warm off: a take under the meter ends without closing the meter's mic.
    h.send(CaptureCmd::SetWarmWindow(None));
    h.send(CaptureCmd::Meter(true));
    wait_for(&log, "mic open again", |l| l.mic == [true, false, true]);
    let g = GestureId(7);
    arm(&h, g);
    wait_for(&log, "ready", |l| l.ready.iter().any(|r| r.0 == g));
    thread::sleep(Duration::from_millis(100));
    h.send(CaptureCmd::Release {
        gesture: g,
        key_up_ns: clock(),
    });
    wait_for(&log, "fence", |l| l.fence.iter().any(|f| f.0 == g));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        log.lock().unwrap().mic,
        [true, false, true],
        "meter keeps it"
    );
    h.send(CaptureCmd::Meter(false));
    wait_for(&log, "closed after", |l| {
        l.mic == [true, false, true, false]
    });
    h.send(CaptureCmd::Shutdown);
}

// review 2026-11-28 #7: a second press during the previous take's release tail must bound
// the previous take at the second press and finish it cleanly once its last block arrives,
// instead of failing it as "superseded".
#[test]
fn second_press_during_release_tail_does_not_supersede_previous_take() {
    let (h, log) = spawn_with(talking);
    let g1 = GestureId(10);
    arm(&h, g1);
    wait_for(&log, "g1 ready", |l| l.ready.iter().any(|r| r.0 == g1));
    thread::sleep(Duration::from_millis(120));
    let up1 = clock();
    h.send(CaptureCmd::Release {
        gesture: g1,
        key_up_ns: up1,
    });
    // Press g2 immediately (30 ms after release, well inside g1's 120-200 ms speech tail
    // and before the HAL block covering press2 has even arrived).
    thread::sleep(Duration::from_millis(30));
    let g2 = GestureId(11);
    arm(&h, g2);
    wait_for(&log, "g1 fenced", |l| l.fence.iter().any(|f| f.0 == g1));
    wait_for(&log, "g2 ready", |l| l.ready.iter().any(|r| r.0 == g2));
    thread::sleep(Duration::from_millis(120));
    h.send(CaptureCmd::Release {
        gesture: g2,
        key_up_ns: clock(),
    });
    wait_for(&log, "g2 fenced", |l| l.fence.iter().any(|f| f.0 == g2));
    let l = log.lock().unwrap();
    assert!(
        l.failed.is_empty(),
        "g1 must not be failed as superseded: {:?}",
        l.failed
    );
    let f1 = l.fence.iter().find(|f| f.0 == g1).unwrap().1;
    let f2 = l.fence.iter().find(|f| f.0 == g2).unwrap().1;
    let a1 = take_audio(&l, g1, &f1);
    let a2 = take_audio(&l, g2, &f2);
    assert!(!a1.is_empty() && !a2.is_empty());
    drop(l);
    h.send(CaptureCmd::Shutdown);
}

// review 2026-11-28 #7 follow-up: a second press abandoned (or cancelled) while the previous
// take is still draining its tail must not stop the mic under it; the previous take still
// fences instead of waiting forever.
#[test]
fn abandoned_second_press_lets_draining_take_finish() {
    let (h, log) = spawn_with(talking);
    let g1 = GestureId(20);
    arm(&h, g1);
    wait_for(&log, "g1 ready", |l| l.ready.iter().any(|r| r.0 == g1));
    thread::sleep(Duration::from_millis(120));
    h.send(CaptureCmd::Release {
        gesture: g1,
        key_up_ns: clock(),
    });
    // Stamp the second press ahead of the audio delivered so far, so g1's bounded fence is
    // still in the future and g1 is certainly draining when g2 is abandoned.
    let g2 = GestureId(21);
    h.send(CaptureCmd::Arm {
        gesture: g2,
        take: TakeId::new(),
        press_ns: clock() + 100_000_000,
    });
    h.send(CaptureCmd::Abandon { gesture: g2 });
    wait_for(&log, "g1 fenced", |l| l.fence.iter().any(|f| f.0 == g1));
    let l = log.lock().unwrap();
    assert!(l.failed.is_empty(), "g1 must not fail: {:?}", l.failed);
    let f1 = l.fence.iter().find(|f| f.0 == g1).unwrap().1;
    assert!(!take_audio(&l, g1, &f1).is_empty());
    drop(l);
    h.send(CaptureCmd::Shutdown);
}

/// Fake driver that stops delivering blocks after `max_blocks` (simulates USB unplug / BT drop).
struct StallDriver {
    sink: Arc<Mutex<Option<RawBlockSinkHandle>>>,
    run: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    max_blocks: u64,
}

impl MicDriver for StallDriver {
    fn probe(&self, _: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        Ok(DeviceGeometry {
            name: "usb-mic".into(),
            rate_hz: f64::from(RATE),
            channels: 1,
            slice_frames: BLOCK,
            bluetooth: false,
        })
    }
    fn prepare(
        &mut self,
        _: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok((
            SourceEpoch(1),
            DriverFormat {
                native_rate_hz: f64::from(RATE),
                native_channels: 1,
            },
        ))
    }
    fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        self.run.store(true, Ordering::SeqCst);
        let (sink, run, max_blocks) = (self.sink.clone(), self.run.clone(), self.max_blocks);
        self.worker = Some(thread::spawn(move || {
            let t0 = clock();
            let buf = vec![0.05f32; BLOCK as usize];
            for n in 0..max_blocks {
                if !run.load(Ordering::SeqCst) {
                    break;
                }
                let meta = RawBlockMeta {
                    host_ns: t0 + n * u64::from(BLOCK) * 1_000_000_000 / u64::from(RATE),
                    device_sample: n * u64::from(BLOCK),
                    callback_ns: clock(),
                    frames: BLOCK,
                    channels: 1,
                    host_time_valid: true,
                    sample_time_valid: true,
                    discontinuity: false,
                };
                if let Some(s) = sink.lock().unwrap().as_mut() {
                    s.push(meta, &buf);
                }
                thread::sleep(Duration::from_millis(10));
            }
            // Then silently stop delivering blocks until stopped.
            while run.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
            }
        }));
        Ok(SourceEpoch(1))
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        self.run.store(false, Ordering::SeqCst);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        Ok(())
    }
    fn close(&mut self) -> Result<(), SourceError> {
        self.stop()
    }
}

// review 2026-11-28 #9: if a live mic stalls after delivering its first blocks (USB unplug,
// BT drop), the stall watchdog interrupts the take and closes the device instead of hanging.
#[test]
fn mic_stall_after_first_block_fails_take_and_closes_device() {
    let log = Arc::new(Mutex::new(Log::default()));
    let mut cfg = CaptureConfig::new(clock);
    cfg.stall_timeout = Duration::from_millis(150);
    let h = CaptureHandle::spawn(
        || StallDriver {
            sink: Arc::default(),
            run: Arc::default(),
            worker: None,
            max_blocks: 3,
        },
        cfg,
        Box::new(Out(log.clone())),
    )
    .unwrap();
    let g = GestureId(42);
    arm(&h, g);
    wait_for(&log, "ready", |l| l.ready.iter().any(|r| r.0 == g));
    h.send(CaptureCmd::Release {
        gesture: g,
        key_up_ns: clock(),
    });
    wait_for(&log, "stall failure", |l| !l.failed.is_empty());
    wait_for(&log, "mic closed after stall", |l| {
        l.mic.last() == Some(&false)
    });
    let l = log.lock().unwrap();
    assert!(
        l.failed[0].contains("stalled"),
        "expected stall error, got {:?}",
        l.failed
    );
    drop(l);
    h.send(CaptureCmd::Shutdown);
}

// review 2026-11-28 #9: Suspend (sleep/lock) cuts an active take with emitted audio cleanly
// at its emitted extent and closes hardware immediately.
#[test]
fn suspend_cuts_live_take_and_closes_mic() {
    let (h, log) = spawn_with(talking);
    let g = GestureId(50);
    arm(&h, g);
    wait_for(&log, "audio emitted", |l| !l.audio.is_empty());
    h.send(CaptureCmd::Suspend);
    wait_for(&log, "fenced on suspend", |l| {
        l.fence.iter().any(|f| f.0 == g)
    });
    wait_for(&log, "mic closed on suspend", |l| {
        l.mic.last() == Some(&false)
    });
    h.send(CaptureCmd::Shutdown);
}
