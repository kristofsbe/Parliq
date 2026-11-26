//! The capture owner through the real `MicDriver` boundary, with a synthetic 48 kHz device
//! that delivers 10 ms blocks of a ramp (value = seconds since the epoch began).
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_audio::capture::{CaptureCmd, CaptureConfig, CaptureHandle, CaptureOutput, StartReport};
use parliq_core::{
    CaptureStart, CoverageCause, GestureId, ReleaseFence, SampleIndex, StartCoverage,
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

#[derive(Default)]
struct FakeDriver {
    sink: Arc<Mutex<Option<RawBlockSinkHandle>>>,
    run: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    epoch: u64,
}

impl MicDriver for FakeDriver {
    fn probe(&self, _: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        Ok(DeviceGeometry {
            name: "fake".into(),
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
            SourceEpoch(0),
            DriverFormat {
                native_rate_hz: f64::from(RATE),
                native_channels: 1,
            },
        ))
    }
    fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        self.run.store(true, Ordering::SeqCst);
        let (sink, run) = (self.sink.clone(), self.run.clone());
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
                    *s = (n * u64::from(BLOCK) + i as u64) as f32 / RATE as f32;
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
    failed: Vec<String>,
    mic: Vec<bool>,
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
    fn failed(&mut self, _: Option<GestureId>, e: String) {
        self.0.lock().unwrap().failed.push(e);
    }
    fn mic(&mut self, live: bool) {
        self.0.lock().unwrap().mic.push(live);
    }
}

fn wait_for(log: &Mutex<Log>, what: &str, f: impl Fn(&Log) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !f(&log.lock().unwrap()) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn spawn() -> (CaptureHandle, Arc<Mutex<Log>>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let h = CaptureHandle::spawn(
        FakeDriver::default,
        CaptureConfig::new(clock),
        Box::new(Out(log.clone())),
    )
    .unwrap();
    (h, log)
}

// Protects AC first-word (03): a cold take is marked partial with its uncovered time, its
// canonical audio is contiguous from SampleIndex(0) and ends exactly at the projected fence
// (key-up + 120 ms base tail); a warm press then keeps 300 ms of same-epoch pre-roll.
#[test]
fn cold_take_is_partial_and_fenced_then_warm_press_keeps_preroll() {
    let (h, log) = spawn();
    let g1 = GestureId(1);
    h.send(CaptureCmd::Arm {
        gesture: g1,
        press_ns: clock(),
    });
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
        // The ramp resampled: each canonical step is 1/16000 s (away from the filter edge).
        for w in all[64..all.len() - 1].windows(2) {
            assert!(
                (w[1] - w[0] - 1.0 / 16_000.0).abs() < 2e-6,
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
    let press = clock();
    h.send(CaptureCmd::Arm {
        gesture: g2,
        press_ns: press,
    });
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

// Protects 03: an abandoned press never starts the warm window.
#[test]
fn abandoned_cold_press_returns_to_prepared() {
    let (h, log) = spawn();
    let g = GestureId(7);
    h.send(CaptureCmd::Arm {
        gesture: g,
        press_ns: clock(),
    });
    wait_for(&log, "ready", |l| !l.ready.is_empty());
    h.send(CaptureCmd::Abandon { gesture: g });
    wait_for(&log, "mic stop", |l| l.mic == [true, false]);
    assert!(log.lock().unwrap().fence.is_empty());
    h.send(CaptureCmd::Shutdown);
}
