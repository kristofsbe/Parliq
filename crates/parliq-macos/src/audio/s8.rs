//! S8 capture measurements (12 §S8), run from the signed agent bundle.
//!
//! `cargo xtask s8` launches `Parliq Dev.app --args --s8 <out.json> …` through
//! LaunchServices so TCC attributes microphone access to the bundle, never to
//! a terminal. This module measures what a machine can measure on its own:
//!
//! - **clock**: the mach timebase and the time domain of `CGEventGetTimestamp`
//!   (the key-event clock 06 hands to capture);
//! - **cold**: a timestamped function call standing in for key-down → first
//!   callback, first sample timestamp, first block seen by ingress and first
//!   non-zero block, per input device and per backend (AUHAL, AUHAL with a
//!   prepared unit, cpal), with the output route probed for an HFP switch;
//! - **warm**: the 03 warm window (input unit running, ring + pre-roll only):
//!   process CPU, wakeups and billed energy against an idle baseline, callback
//!   period/jitter/cost, discontinuities, host-vs-sample clock drift, and the
//!   pre-roll coverage test on real timestamps; once with per-block ingress
//!   wakes (03 as written) and once with 100 ms timer drains;
//! - **signal**: a short capture reporting per-channel level, to prove real
//!   samples flow (xtask plays a tone into BlackHole on mini-m4).
//!
//! Human-only parts of S8 (AirPods A2DP glitches by ear, live rapid-start
//! presses with a reference recording, onset-detector precision) are a manual
//! procedure in `bench/spikes/s8.md`; nothing here fakes them.

use super::alloc_audit;
use super::auhal::AuhalDriver;
use super::devices::{DeviceInfo, default_input, default_output, describe, input_devices};
use super::ffi::{now_ns, now_ticks, timebase};
use crate::procstats::{ProcStats, self_stats};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_graphics::CGEvent;
use parliq_audio::{Coverage, PreRoll, RingConfig, RingConsumer, fit_drift, raw_ring};
use parliq_core::{CoverageCause, TrackId};
use parliq_platform::{FrozenCapture, MicDriver, RawBlockMeta};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

const FIRST_BLOCK_TIMEOUT: Duration = Duration::from_secs(2);
/// After the first block, how long a trial keeps looking for non-zero samples.
const NONZERO_WINDOW_NS: u64 = 300_000_000;
const PREROLL_MS: u32 = 450;
const LOOKBACK_MS: u32 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Auhal,
    AuhalPrepared,
    Cpal,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Backend::Auhal => "auhal",
            Backend::AuhalPrepared => "auhal-prepared",
            Backend::Cpal => "cpal",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s {
            "auhal" => Some(Self::Auhal),
            "auhal-prepared" => Some(Self::AuhalPrepared),
            "cpal" => Some(Self::Cpal),
            _ => None,
        }
    }
    fn available() -> Vec<Self> {
        let mut v = vec![Self::Auhal, Self::AuhalPrepared];
        if cfg!(feature = "cpal") {
            v.push(Self::Cpal);
        }
        v
    }
}

struct Opts {
    out: PathBuf,
    label: String,
    trials: usize,
    gap: Duration,
    warm_secs: u64,
    baseline_secs: u64,
    signal_secs: u64,
    hold_secs: u64,
    devices: Vec<String>,
    /// Include Bluetooth inputs when no `--device` is given (they go last).
    bluetooth: bool,
    warm_device: Option<String>,
    backends: Vec<Backend>,
    phases: Vec<String>,
}

fn parse(args: &[String]) -> Option<Opts> {
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let num =
        |flag: &str, default: u64| value(flag).and_then(|s| s.parse().ok()).unwrap_or(default);
    let list = |flag: &str| -> Vec<String> {
        value(flag)
            .map(|s| s.split(',').map(str::to_string).collect())
            .unwrap_or_default()
    };
    let devices = args
        .windows(2)
        .filter(|w| w[0] == "--device")
        .map(|w| w[1].clone())
        .collect();
    let mut backends: Vec<Backend> = list("--backends")
        .iter()
        .filter_map(|s| Backend::parse(s))
        .filter(|b| Backend::available().contains(b))
        .collect();
    if backends.is_empty() {
        backends = Backend::available();
    }
    let mut phases = list("--phases");
    if phases.is_empty() {
        phases = vec!["cold".into(), "warm".into()];
    }
    Some(Opts {
        out: PathBuf::from(value("--s8")?),
        label: value("--label").unwrap_or_else(super::ffi::hostname),
        trials: num("--trials", 100) as usize,
        gap: Duration::from_millis(num("--gap-ms", 250)),
        warm_secs: num("--warm-secs", 120),
        baseline_secs: num("--baseline-secs", 30),
        signal_secs: num("--signal-secs", 3),
        hold_secs: num("--hold-secs", 6),
        devices,
        bluetooth: args.iter().any(|a| a == "--bluetooth"),
        warm_device: value("--warm-device"),
        backends,
        phases,
    })
}

/// Entry point for `--s8 <out.json> [options]`; returns the process exit code.
pub fn run(args: &[String], build_id: &str) -> i32 {
    let Some(o) = parse(args) else {
        return 2;
    };
    let started = now_ns();
    let mut report = json!({
        "spike": "S8",
        "host": o.label,
        "build_id": build_id,
        "bundle_id": objc2_foundation::NSBundle::mainBundle().bundleIdentifier().map(|s| s.to_string()),
        "unix_time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "mic_permission": mic_permission(),
        "options": {
            "trials": o.trials, "gap_ms": o.gap.as_millis() as u64,
            "warm_secs": o.warm_secs, "baseline_secs": o.baseline_secs,
            "backends": o.backends.iter().map(|b| b.name()).collect::<Vec<_>>(),
            "bluetooth_inputs": o.bluetooth,
            "phases": o.phases,
        },
        "clock": clock_report(),
    });
    let devices = match select_devices(&o.devices, o.bluetooth) {
        Ok(d) if !d.is_empty() => d,
        Ok(_) => {
            report["error"] = json!("no input devices");
            return write(&o.out, &report, 2);
        }
        Err(e) => {
            report["error"] = json!(e);
            return write(&o.out, &report, 2);
        }
    };
    report["devices"] = Value::Array(devices.iter().map(device_json).collect());
    report["output_route_initial"] = output_route();

    let audit = alloc_audit::install();
    let self_test = if audit { alloc_audit::self_test() } else { 0 };

    if o.phases.iter().any(|p| p == "signal") {
        report["signal"] = signal_phase(&o, &devices);
    }
    if o.phases.iter().any(|p| p == "indicator") {
        report["indicator"] = indicator_phase(&o, &devices);
    }
    if o.phases.iter().any(|p| p == "cold") {
        report["cold_open"] = Value::Array(devices.iter().map(|d| cold_phase(&o, d)).collect());
    }
    if o.phases.iter().any(|p| p == "warm") {
        report["warm_window"] = warm_phase(&o, &devices);
    }

    let counts = alloc_audit::counts();
    alloc_audit::uninstall();
    report["alloc_audit"] = json!({
        "installed": audit,
        "self_test_allocs_seen": self_test,
        "method": "libmalloc malloc_logger hook counting allocations on the thread inside a capture callback (AUHAL: whole callback incl. AudioUnitRender; cpal: our data closure only)",
        "rt_callback_allocs": if audit && self_test > 0 { json!(counts.allocs) } else { Value::Null },
        "rt_callback_frees": if audit && self_test > 0 { json!(counts.frees) } else { Value::Null },
    });
    report["output_route_final"] = output_route();
    report["duration_s"] = json!(round((now_ns() - started) as f64 / 1e9, 1));
    write(&o.out, &report, 0)
}

fn write(out: &std::path::Path, report: &Value, code: i32) -> i32 {
    let text = serde_json::to_string_pretty(report).unwrap_or_default();
    match std::fs::write(out, text) {
        Ok(()) => code,
        Err(_) => 1,
    }
}

fn mic_permission() -> &'static str {
    // SAFETY: AVMediaTypeAudio is a framework constant.
    let status =
        unsafe { AVMediaTypeAudio.map(|t| AVCaptureDevice::authorizationStatusForMediaType(t)) };
    match status {
        Some(AVAuthorizationStatus::Authorized) => "authorized",
        Some(AVAuthorizationStatus::Denied) => "denied",
        Some(AVAuthorizationStatus::Restricted) => "restricted",
        _ => "not_determined",
    }
}

/// Input devices to test: the requested UIDs, or every wired one (plus
/// Bluetooth with `--bluetooth`). Bluetooth inputs go last because opening one
/// switches a headset to HFP, which would spoil the A2DP check.
fn select_devices(uids: &[String], bluetooth: bool) -> Result<Vec<DeviceInfo>, String> {
    let all = input_devices().map_err(|e| e.to_string())?;
    let mut v: Vec<DeviceInfo> = if uids.is_empty() {
        all.into_iter()
            .filter(|d| bluetooth || !d.bluetooth)
            .collect()
    } else {
        uids.iter()
            .map(|u| {
                all.iter()
                    .find(|d| &d.uid == u)
                    .cloned()
                    .ok_or_else(|| format!("no input device with UID {u}"))
            })
            .collect::<Result<_, _>>()?
    };
    v.sort_by_key(|d| d.bluetooth);
    Ok(v)
}

fn device_json(d: &DeviceInfo) -> Value {
    json!({
        "uid": d.uid, "name": d.name, "transport": d.transport, "bluetooth": d.bluetooth,
        "alive": d.alive, "input_channels": d.input_channels, "output_channels": d.output_channels,
        "nominal_rate_hz": d.nominal_rate_hz, "buffer_frames": d.buffer_frames,
        "input_latency_frames": d.input_latency_frames,
        "input_safety_offset_frames": d.input_safety_offset_frames,
        "running_somewhere": d.running_somewhere,
    })
}

/// Default output device facts that change when a Bluetooth headset drops
/// from A2DP to HFP (rate falls, an input stream appears).
fn output_route() -> Value {
    match default_output().map(describe) {
        Some(d) => json!({
            "uid": d.uid, "name": d.name, "transport": d.transport,
            "nominal_rate_hz": d.nominal_rate_hz,
            "input_channels": d.input_channels, "output_channels": d.output_channels,
        }),
        None => Value::Null,
    }
}

fn route_changed(a: &Value, b: &Value) -> bool {
    ["uid", "nominal_rate_hz", "input_channels"]
        .iter()
        .any(|k| a[k] != b[k])
}

/// Mach timebase and the time domain of `CGEventGetTimestamp`, measured on a
/// real round trip: post a marked F19 key-up at the HID tap (no app reacts to
/// a stray F19 up) and read its timestamp in a listen-only session tap. A
/// synthetic `CGEventCreate` event carries timestamp 0, so it can't be used.
fn clock_report() -> Value {
    let tb = timebase();
    let samples = cg_roundtrip(20);
    let classify = |&(post, ts, recv): &(u64, u64, u64)| {
        if (post..=recv).contains(&ts) {
            "mach_ticks"
        } else if (tb.ticks_to_ns(post)..=tb.ticks_to_ns(recv)).contains(&ts) {
            "nanoseconds"
        } else {
            "other"
        }
    };
    let kinds: Vec<&str> = samples.iter().map(classify).collect();
    let domain = match kinds.first() {
        None => "no_events_seen",
        Some(k) if kinds.iter().all(|x| x == k) => k,
        Some(_) => "mixed",
    };
    // Post → event timestamp and event timestamp → tap delivery, ns.
    let mut post_to_ts = Welford::default();
    let mut ts_to_tap = Welford::default();
    for sample @ &(post, ts, recv) in &samples {
        let (post_ns, ts_ns, recv_ns) = match classify(sample) {
            "mach_ticks" => (
                tb.ticks_to_ns(post),
                tb.ticks_to_ns(ts),
                tb.ticks_to_ns(recv),
            ),
            "nanoseconds" => (tb.ticks_to_ns(post), ts, tb.ticks_to_ns(recv)),
            _ => continue,
        };
        post_to_ts.add((ts_ns - post_ns) as f64);
        ts_to_tap.add((recv_ns - ts_ns) as f64);
    }
    json!({
        "timebase": { "numer": tb.numer, "denom": tb.denom },
        "audio_host_time_domain": "mach_ticks (AudioTimeStamp.mHostTime), converted with the cached timebase",
        "cg_event_timestamp_domain": domain,
        "cg_events_seen": samples.len(),
        "cg_post_to_timestamp_us": post_to_ts.json(1e-3),
        "cg_timestamp_to_tap_us": ts_to_tap.json(1e-3),
        "cg_example": samples.first().map(|&(p, t, r)| json!({ "post_ticks": p, "timestamp": t, "tap_ticks": r })),
        "note": "posted HID events through a listen-only session tap; physical key events are checked in the MBP session",
    })
}

const CG_MAGIC: i64 = 0x5051_5338; // "PQS8"
const KEY_F19: u16 = 80;
const CG_MAX: usize = 64;

struct CgSamples {
    n: std::sync::atomic::AtomicUsize,
    ts: [std::sync::atomic::AtomicU64; CG_MAX],
    recv: [std::sync::atomic::AtomicU64; CG_MAX],
}

unsafe extern "C-unwind" fn cg_tap(
    _proxy: objc2_core_graphics::CGEventTapProxy,
    _ty: objc2_core_graphics::CGEventType,
    event: std::ptr::NonNull<CGEvent>,
    user: *mut std::ffi::c_void,
) -> *mut CGEvent {
    use objc2_core_graphics::CGEventField;
    use std::sync::atomic::Ordering;
    let recv = now_ticks();
    // SAFETY: `user` is the leaked CgSamples; `event` is valid for the call.
    let (s, ev) = unsafe { (&*(user as *const CgSamples), event.as_ref()) };
    if CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData) == CG_MAGIC {
        let i = s.n.fetch_add(1, Ordering::Relaxed);
        if i < CG_MAX {
            s.ts[i].store(CGEvent::timestamp(Some(ev)), Ordering::Relaxed);
            s.recv[i].store(recv, Ordering::Relaxed);
        }
    }
    event.as_ptr()
}

/// (post ticks, event timestamp, tap receive ticks) per posted event.
fn cg_roundtrip(count: usize) -> Vec<(u64, u64, u64)> {
    use objc2_core_foundation::{
        CFMachPort, CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
    };
    use objc2_core_graphics::{
        CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    let count = count.min(CG_MAX);
    let samples: &'static CgSamples = Box::leak(Box::new(CgSamples {
        n: AtomicUsize::new(0),
        ts: std::array::from_fn(|_| AtomicU64::new(0)),
        recv: std::array::from_fn(|_| AtomicU64::new(0)),
    }));
    let ready = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let (r, st) = (ready.clone(), stop.clone());
    let addr = samples as *const CgSamples as usize;
    let tap_thread = thread::spawn(move || {
        let m = [CGEventType::KeyDown, CGEventType::KeyUp]
            .iter()
            .fold(0u64, |m, t| m | (1u64 << t.0));
        // SAFETY: valid callback; the leaked CgSamples outlives the tap.
        let tap = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                m,
                Some(cg_tap),
                addr as *mut std::ffi::c_void,
            )
        };
        let src = tap
            .as_deref()
            .and_then(|t| CFMachPort::new_run_loop_source(None, Some(t), 0));
        if let (Some(rl), Some(src)) = (CFRunLoop::current(), src) {
            // SAFETY: CoreFoundation mode constants.
            rl.add_source(Some(&src), unsafe { kCFRunLoopCommonModes });
            r.store(true, Ordering::SeqCst);
            while !st.load(Ordering::SeqCst) {
                // SAFETY: as above.
                CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.05, false);
            }
            // ADR-034: a tap left alive on a stopped loop swallows events.
            // Disable, remove and invalidate the source, invalidate the port.
            if let Some(t) = tap.as_deref() {
                CGEvent::tap_enable(t, false);
            }
            // SAFETY: as above.
            rl.remove_source(Some(&src), unsafe { kCFRunLoopCommonModes });
            src.invalidate();
        }
        if let Some(t) = tap.as_deref() {
            t.invalidate();
        }
        r.store(true, Ordering::SeqCst);
    });
    let t0 = now_ns();
    while !ready.load(Ordering::SeqCst) && now_ns() - t0 < 2_000_000_000 {
        thread::sleep(Duration::from_millis(10));
    }
    let mut posts = Vec::with_capacity(count);
    for _ in 0..count {
        if let Some(ev) = CGEvent::new_keyboard_event(None, KEY_F19, false) {
            CGEvent::set_integer_value_field(
                Some(&ev),
                CGEventField::EventSourceUserData,
                CG_MAGIC,
            );
            posts.push(now_ticks());
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
        }
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    let _ = tap_thread.join();
    let n = samples.n.load(Ordering::Relaxed).min(posts.len());
    (0..n)
        .map(|i| {
            (
                posts[i],
                samples.ts[i].load(Ordering::Relaxed),
                samples.recv[i].load(Ordering::Relaxed),
            )
        })
        .collect()
}

fn capture_for(d: &DeviceInfo) -> FrozenCapture {
    FrozenCapture {
        track: TrackId::Mic,
        device_uid: Some(d.uid.clone()),
        prefer_non_bluetooth: false,
        settings_revision: None,
    }
}

fn ring_config(d: &DeviceInfo) -> RingConfig {
    let rate = if d.nominal_rate_hz > 0.0 {
        d.nominal_rate_hz
    } else {
        48_000.0
    };
    let slice = (d.buffer_frames as usize).max(64);
    RingConfig::for_duration(
        Duration::from_millis(600),
        rate,
        slice,
        (slice * 2).max(1024),
        d.input_channels.max(1) as usize,
    )
}

/// One opened capture of any backend, closed on drop.
enum Driver {
    Auhal(AuhalDriver),
    #[cfg(feature = "cpal")]
    Cpal(super::cpal_driver::CpalDriver),
}

impl Driver {
    fn close(&mut self) {
        let _ = match self {
            Driver::Auhal(d) => d.close(),
            #[cfg(feature = "cpal")]
            Driver::Cpal(d) => d.close(),
        };
    }
}

#[derive(Default)]
struct Trial {
    ok: bool,
    error: Option<String>,
    not_cold: bool,
    open_us: f64,
    first_callback_us: f64,
    first_sample_us: Option<f64>,
    ready_us: f64,
    first_nonzero_us: Option<f64>,
    first_frames: u32,
    first_flags: (bool, bool),
    close_us: f64,
    route_during: Option<Value>,
    /// AUHAL prepared (initialized, not started): does the device already run?
    prepared_running: Option<bool>,
}

fn us(ns: i128) -> f64 {
    ns as f64 / 1000.0
}

/// One cold "press": everything before `press` is setup that a real capture
/// owner could do ahead of time; everything after is what the user waits for.
fn cold_trial(backend: Backend, d: &DeviceInfo, probe_route: bool) -> Trial {
    let mut t = Trial {
        not_cold: super::devices::is_running_somewhere(d.id),
        ..Trial::default()
    };
    let (prod, mut cons) = raw_ring(ring_config(d), Some(thread::current()));
    let cap = capture_for(d);
    let (press, opened, mut driver) = match backend {
        Backend::Auhal => {
            let mut drv = AuhalDriver::new();
            let press = now_ns();
            let r = drv.open(&cap, Box::new(prod));
            (press, r.map(|_| ()), Driver::Auhal(drv))
        }
        Backend::AuhalPrepared => {
            let mut drv = AuhalDriver::new();
            if let Err(e) = drv.prepare(&cap, Box::new(prod)) {
                t.error = Some(e.to_string());
                return t;
            }
            t.prepared_running = Some(super::devices::is_running_somewhere(d.id));
            let press = now_ns();
            let r = drv.start().map(|_| ());
            (press, r, Driver::Auhal(drv))
        }
        #[cfg(feature = "cpal")]
        Backend::Cpal => {
            let dev = match super::cpal_driver::resolve(Some(&d.uid)) {
                Ok(dev) => dev,
                Err(e) => {
                    t.error = Some(e.to_string());
                    return t;
                }
            };
            let mut drv = super::cpal_driver::CpalDriver::with_device(dev);
            let press = now_ns();
            let r = drv.open(&cap, Box::new(prod));
            (press, r.map(|_| ()), Driver::Cpal(drv))
        }
        #[cfg(not(feature = "cpal"))]
        Backend::Cpal => {
            t.error = Some("built without the cpal feature".into());
            return t;
        }
    };
    let open_done = now_ns();
    t.open_us = us(i128::from(open_done) - i128::from(press));
    if let Err(e) = opened {
        t.error = Some(e.to_string());
        driver.close();
        return t;
    }
    let p = i128::from(press);
    let deadline = press + FIRST_BLOCK_TIMEOUT.as_nanos() as u64;
    let mut first: Option<(RawBlockMeta, u64)> = None;
    let mut nonzero_deadline = u64::MAX;
    loop {
        let now = now_ns();
        let limit = if first.is_some() {
            nonzero_deadline
        } else {
            deadline
        };
        if now >= limit {
            break;
        }
        cons.wait(Duration::from_nanos((limit - now).min(50_000_000)));
        let seen = now_ns();
        let mut done = false;
        cons.drain(|m, s| {
            if first.is_none() && m.host_time_valid && m.frames > 0 {
                first = Some((*m, seen));
            }
            if first.is_some()
                && t.first_nonzero_us.is_none()
                && s.iter().any(|&x| x != 0.0 && x.is_finite())
            {
                t.first_nonzero_us = Some(us(i128::from(m.host_ns) - p));
                done = true;
            }
        });
        if let Some((_, seen)) = first
            && nonzero_deadline == u64::MAX
        {
            nonzero_deadline = seen + NONZERO_WINDOW_NS;
        }
        if done {
            break;
        }
    }
    if probe_route && first.is_some() {
        t.route_during = Some(output_route());
    }
    let close_start = now_ns();
    driver.close();
    t.close_us = us(i128::from(now_ns()) - i128::from(close_start));
    match first {
        Some((m, seen)) => {
            t.ok = true;
            t.first_callback_us = us(i128::from(m.callback_ns) - p);
            t.first_sample_us = m.host_time_valid.then(|| us(i128::from(m.host_ns) - p));
            t.ready_us = us(i128::from(seen) - p);
            t.first_frames = m.frames;
            t.first_flags = (m.host_time_valid, m.sample_time_valid);
        }
        None => t.error = Some("no valid block within 2 s".into()),
    }
    t
}

fn cold_phase(o: &Opts, d: &DeviceInfo) -> Value {
    let route_before = output_route();
    let mut trials: Vec<Vec<Trial>> = o.backends.iter().map(|_| Vec::new()).collect();
    let k = o.backends.len();
    for i in 0..o.trials {
        for j in 0..k {
            // Rotate the backend order so no backend always follows another.
            let bi = (i + j) % k;
            thread::sleep(o.gap);
            trials[bi].push(cold_trial(o.backends[bi], d, i == 0));
        }
    }
    let route_after = output_route();
    let backends: Vec<Value> = o
        .backends
        .iter()
        .zip(&trials)
        .map(|(b, ts)| summarize_cold(*b, ts))
        .collect();
    let during: Vec<Value> = trials
        .iter()
        .filter_map(|ts| ts.first().and_then(|t| t.route_during.clone()))
        .collect();
    let hfp_suspect = during
        .iter()
        .chain(std::iter::once(&route_after))
        .any(|r| route_changed(&route_before, r));
    json!({
        "device_uid": d.uid,
        "device_name": d.name,
        "transport": d.transport,
        "backends": backends,
        "output_route": { "before": route_before, "during_first_trial": during, "after": route_after,
                          "changed": hfp_suspect },
    })
}

fn summarize_cold(b: Backend, ts: &[Trial]) -> Value {
    let ok: Vec<&Trial> = ts.iter().filter(|t| t.ok).collect();
    let cold: Vec<&Trial> = ok.iter().copied().filter(|t| !t.not_cold).collect();
    let pick = |f: &dyn Fn(&Trial) -> Option<f64>| -> Vec<f64> {
        cold.iter().filter_map(|t| f(t)).collect()
    };
    let mut errors: Vec<String> = ts.iter().filter_map(|t| t.error.clone()).collect();
    errors.sort();
    errors.dedup();
    json!({
        "backend": b.name(),
        "trials": ts.len(),
        "ok": ok.len(),
        "not_cold": ok.len() - cold.len(),
        "errors": errors,
        "first_flags_host_sample_valid": ok.first().map(|t| [t.first_flags.0, t.first_flags.1]),
        "first_frames": ok.first().map(|t| t.first_frames),
        "press_to_open_returned_us": dist(pick(&|t| Some(t.open_us))),
        "press_to_first_callback_us": dist(pick(&|t| Some(t.first_callback_us))),
        "press_to_first_sample_ts_us": dist(pick(&|t| t.first_sample_us)),
        "press_to_ingress_ready_us": dist(pick(&|t| Some(t.ready_us))),
        "press_to_first_nonzero_us": dist(pick(&|t| t.first_nonzero_us)),
        "nonzero_seen": cold.iter().filter(|t| t.first_nonzero_us.is_some()).count(),
        "device_running_while_prepared": ts.iter().filter_map(|t| t.prepared_running).filter(|&r| r).count(),
        "close_us": dist(pick(&|t| Some(t.close_us))),
        "raw_first_sample_ts_us": cold.iter().map(|t| t.first_sample_us.map(|v| round(v, 1))).collect::<Vec<_>>(),
        "raw_ingress_ready_us": cold.iter().map(|t| round(t.ready_us, 1)).collect::<Vec<_>>(),
    })
}

fn round(v: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (v * m).round() / m
}

/// Nearest-rank percentiles.
fn dist(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(f64::total_cmp);
    let pct = |p: f64| {
        let rank = ((p / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
        round(v[rank.min(v.len()) - 1], 1)
    };
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    json!({
        "n": v.len(), "min": round(v[0], 1), "p50": pct(50.0), "p95": pct(95.0),
        "p99": pct(99.0), "max": round(v[v.len() - 1], 1), "mean": round(mean, 1),
    })
}

/// Running mean / variance / extrema.
#[derive(Default)]
struct Welford {
    n: u64,
    mean: f64,
    m2: f64,
    min: f64,
    max: f64,
}

impl Welford {
    fn add(&mut self, x: f64) {
        if self.n == 0 {
            self.min = x;
            self.max = x;
        }
        self.n += 1;
        let d = x - self.mean;
        self.mean += d / self.n as f64;
        self.m2 += d * (x - self.mean);
        self.min = self.min.min(x);
        self.max = self.max.max(x);
    }
    fn json(&self, scale: f64) -> Value {
        if self.n == 0 {
            return Value::Null;
        }
        let sd = if self.n > 1 {
            (self.m2 / (self.n - 1) as f64).sqrt()
        } else {
            0.0
        };
        json!({
            "n": self.n, "mean": round(self.mean * scale, 2), "sd": round(sd * scale, 2),
            "min": round(self.min * scale, 2), "max": round(self.max * scale, 2),
        })
    }
}

fn warm_device(o: &Opts, devices: &[DeviceInfo]) -> Option<DeviceInfo> {
    if let Some(uid) = &o.warm_device {
        return devices.iter().find(|d| &d.uid == uid).cloned();
    }
    // 03: Bluetooth input forces the warm window off, so measure a wired one.
    let default = default_input();
    devices
        .iter()
        .find(|d| Some(d.id) == default && !d.bluetooth)
        .or_else(|| devices.iter().find(|d| !d.bluetooth))
        .cloned()
}

/// A process sample with its host time.
fn rusage_self() -> Option<(u64, ProcStats)> {
    self_stats().map(|s| (now_ns(), s))
}

fn rusage_delta(a: &(u64, ProcStats), b: &(u64, ProcStats)) -> Value {
    let dt = (b.0 - a.0) as f64 / 1e9;
    let (a, b) = (&a.1, &b.1);
    if dt <= 0.0 {
        return Value::Null;
    }
    json!({
        "seconds": round(dt, 2),
        "cpu_pct": round((b.cpu_ns - a.cpu_ns) as f64 / 1e9 / dt * 100.0, 4),
        "pkg_idle_wakeups_per_s": round((b.pkg_idle_wkups - a.pkg_idle_wkups) as f64 / dt, 2),
        "interrupt_wakeups_per_s": round((b.interrupt_wkups - a.interrupt_wkups) as f64 / dt, 2),
        "billed_energy_mw": round((b.energy_nj.saturating_sub(a.energy_nj)) as f64 / 1e6 / dt, 3),
    })
}

fn sub(a: &Value, b: &Value, key: &str) -> Value {
    match (a[key].as_f64(), b[key].as_f64()) {
        (Some(x), Some(y)) => json!(round(x - y, 4)),
        _ => Value::Null,
    }
}

fn warm_phase(o: &Opts, devices: &[DeviceInfo]) -> Value {
    let Some(d) = warm_device(o, devices) else {
        return json!({ "error": "no non-Bluetooth input device for the warm window" });
    };
    // Idle baseline: same process, mic closed.
    let base_start = unix_ms();
    let r0 = rusage_self();
    thread::sleep(Duration::from_secs(o.baseline_secs));
    let r1 = rusage_self();
    let mut baseline = match (r0, r1) {
        (Some(a), Some(b)) => rusage_delta(&a, &b),
        _ => Value::Null,
    };
    if !baseline.is_null() {
        baseline["wall_unix_ms"] = json!([base_start, unix_ms()]);
    }
    let mut variants = Vec::new();
    for (name, timer) in [("per_block_wake", false), ("timer_100ms", true)] {
        let dev = d.clone();
        let secs = o.warm_secs;
        let r = thread::Builder::new()
            .name(format!("s8-ingress-{name}"))
            .spawn(move || warm_run(&dev, secs, timer))
            .ok()
            .and_then(|h| h.join().ok())
            .unwrap_or_else(|| json!({ "error": "ingress thread failed" }));
        let mut r = r;
        if !r["process"].is_null() && !baseline.is_null() {
            r["delta_vs_baseline"] = json!({
                "cpu_pct": sub(&r["process"], &baseline, "cpu_pct"),
                "pkg_idle_wakeups_per_s": sub(&r["process"], &baseline, "pkg_idle_wakeups_per_s"),
                "interrupt_wakeups_per_s": sub(&r["process"], &baseline, "interrupt_wakeups_per_s"),
                "billed_energy_mw": sub(&r["process"], &baseline, "billed_energy_mw"),
            });
        }
        r["ingress_mode"] = json!(name);
        variants.push(r);
        thread::sleep(o.gap);
    }
    json!({
        "device_uid": d.uid, "device_name": d.name,
        "baseline_mic_closed": baseline,
        "variants": variants,
    })
}

/// Drains the ring into the pre-roll exactly like `WarmIdle` (03): no spool,
/// no engine. Runs on its own ingress thread.
fn warm_run(d: &DeviceInfo, secs: u64, timer: bool) -> Value {
    let (prod, mut cons) = raw_ring(ring_config(d), Some(thread::current()));
    if timer {
        cons.set_notify(false);
    }
    let rate = d.nominal_rate_hz.max(1.0) as u32;
    let mut pre = PreRoll::new(rate, PreRoll::samples_for_ms(rate, PREROLL_MS));
    pre.start_epoch(CoverageCause::Cold);
    let lookback = PreRoll::samples_for_ms(rate, LOOKBACK_MS) as u64;
    let mut drv = AuhalDriver::new();
    let press = now_ns();
    if let Err(e) = drv.open(&capture_for(d), Box::new(prod)) {
        return json!({ "error": e.to_string() });
    }
    // Cold start of the window, through the same coverage test.
    let mut cold = Value::Null;
    let deadline = press + FIRST_BLOCK_TIMEOUT.as_nanos() as u64;
    while cold.is_null() && now_ns() < deadline {
        cons.wait(Duration::from_millis(20));
        cons.drain(|m, s| pre.write_block(m, s, 0));
        if let Coverage::Ready(dec) = pre.coverage(press, lookback) {
            cold = decision_json(&dec, Some(now_ns() as i128 - press as i128));
        }
    }
    let expected_blocks =
        (secs as f64 * f64::from(rate) / f64::from(d.buffer_frames.max(64))) as usize;
    let mut points: Vec<(u64, u64)> = Vec::with_capacity(expected_blocks + 1024);
    let (mut arrival, mut stamp, mut drain_sizes) =
        (Welford::default(), Welford::default(), Welford::default());
    let (mut last_cb, mut last_host) = (0u64, 0u64);
    let mut peak = 0f32;
    let wall_start = unix_ms();
    let r0 = rusage_self();
    let t0 = now_ns();
    let end = t0 + secs * 1_000_000_000;
    let mut drains = 0u64;
    while now_ns() < end {
        if timer {
            thread::sleep(Duration::from_millis(100));
        } else {
            cons.wait(Duration::from_millis(250));
        }
        let n = consume(&mut cons, &mut pre, |m, s| {
            if m.sample_time_valid && m.host_time_valid {
                points.push((m.device_sample, m.host_ns));
            }
            if last_cb != 0 {
                arrival.add(m.callback_ns.saturating_sub(last_cb) as f64);
            }
            if last_host != 0 && m.host_time_valid {
                stamp.add(m.host_ns.saturating_sub(last_host) as f64);
            }
            last_cb = m.callback_ns;
            last_host = m.host_ns;
            peak = s.iter().fold(peak, |a, &x| a.max(x.abs()));
        });
        drains += 1;
        drain_sizes.add(n as f64);
    }
    let r1 = rusage_self();
    let wall_end = unix_ms();
    let elapsed = (now_ns() - t0) as f64 / 1e9;
    // Coverage on real timestamps: a press now (warm) and one older than the
    // ring (delayed Arm).
    let now = now_ns();
    let warm_press = match pre.coverage(now, lookback) {
        Coverage::Ready(dec) => decision_json(&dec, None),
        Coverage::Pending => json!("pending"),
    };
    let delayed = match pre.coverage(now - 1_000_000_000, lookback) {
        Coverage::Ready(dec) => decision_json(&dec, None),
        Coverage::Pending => json!("pending"),
    };
    let _ = drv.close();
    let cb = drv.stats();
    let ring = cons.stats();
    let drift = fit_drift(&points, f64::from(rate));
    json!({
        "seconds": round(elapsed, 2),
        // Wall clock only labels the window for powermetrics alignment.
        "wall_unix_ms": [wall_start, wall_end],
        "process": match (r0, r1) { (Some(a), Some(b)) => rusage_delta(&a, &b), _ => Value::Null },
        "ingress_drains_per_s": round(drains as f64 / elapsed, 2),
        // rusage wakeup counters miss IPC-driven wakeups (the HAL IO thread is
        // woken by coreaudiod), so count thread wakeups directly as well.
        "thread_wakeups_per_s_est": round((cb.callbacks + drains) as f64 / elapsed, 2),
        "blocks_per_drain": drain_sizes.json(1.0),
        "callbacks": {
            "count": cb.callbacks,
            "per_s": round(cb.callbacks as f64 / elapsed, 2),
            "max_frames_per_slice": cb.max_frames_per_slice,
            "arrival_interval_us": arrival.json(1e-3),
            "timestamp_interval_us": stamp.json(1e-3),
            "cost_max_us": round(cb.max_cost_ns as f64 / 1e3, 2),
            "cost_mean_us": if cb.callbacks > 0 { json!(round(cb.total_cost_ns as f64 / cb.callbacks as f64 / 1e3, 2)) } else { Value::Null },
            "render_errors": cb.render_errors,
            "oversize": cb.oversize,
            "sample_time_discontinuities": cb.discontinuities,
            "sink_drops": cb.sink_drops,
        },
        "ring": {
            "pushed": ring.pushed_blocks, "dropped": ring.dropped_blocks,
            "dropped_frames": ring.dropped_frames, "oversize": ring.oversize_blocks,
            "producer_wakes": ring.wakes, "overflow": ring.overflow,
        },
        "preroll_gaps": pre.gaps(),
        "peak_abs": peak,
        "clock_drift": drift.map(|r| json!({
            "points": r.points, "span_s": round(r.span_s, 2),
            "nominal_rate_hz": r.nominal_rate_hz, "fitted_rate_hz": round(r.fitted_rate_hz, 4),
            "rate_error_ppm": round(r.rate_error_ppm, 3),
            "nominal_drift_ms": round(r.nominal_drift_ms, 4),
            "calibrated_max_residual_ms": round(r.calibrated_max_residual_ms, 4),
        })),
        "coverage": { "window_open_cold": cold, "warm_press_now": warm_press, "press_1s_ago": delayed },
    })
}

fn consume(
    cons: &mut RingConsumer,
    pre: &mut PreRoll,
    mut f: impl FnMut(&RawBlockMeta, &[f32]),
) -> usize {
    cons.drain(|m, s| {
        pre.write_block(m, s, 0);
        f(m, s);
    })
}

fn decision_json(d: &parliq_audio::StartDecision, ready_us: Option<i128>) -> Value {
    json!({
        "capture_start": d.start,
        "start_coverage": d.coverage,
        "start_uncovered_us": d.start_uncovered_us,
        "start_rel_us": d.start_rel_us,
        "sample_ready_us": ready_us.map(|ns| (ns / 1000) as i64),
    })
}

/// Short capture reporting level per channel (proves real samples flow).
fn signal_phase(o: &Opts, devices: &[DeviceInfo]) -> Value {
    let Some(d) = warm_device(o, devices) else {
        return Value::Null;
    };
    let (prod, mut cons) = raw_ring(ring_config(&d), Some(thread::current()));
    let mut drv = AuhalDriver::new();
    if let Err(e) = drv.open(&capture_for(&d), Box::new(prod)) {
        return json!({ "device_uid": d.uid, "error": e.to_string() });
    }
    let ch = d.input_channels.max(1) as usize;
    let (mut peak, mut sumsq, mut nonzero) = (vec![0f32; ch], vec![0f64; ch], 0usize);
    let mut frames = 0usize;
    let end = now_ns() + o.signal_secs * 1_000_000_000;
    while now_ns() < end {
        cons.wait(Duration::from_millis(100));
        cons.drain(|m, s| {
            let c = usize::from(m.channels.max(1)).min(ch);
            for f in s.chunks_exact(usize::from(m.channels.max(1))) {
                for i in 0..c {
                    peak[i] = peak[i].max(f[i].abs());
                    sumsq[i] += f64::from(f[i]) * f64::from(f[i]);
                }
                frames += 1;
                if f.iter().any(|&x| x != 0.0) {
                    nonzero += 1;
                }
            }
        });
    }
    let _ = drv.close();
    let db = |x: f64| {
        if x > 0.0 {
            round(20.0 * x.log10(), 1)
        } else {
            f64::NEG_INFINITY
        }
    };
    json!({
        "device_uid": d.uid,
        "seconds": o.signal_secs,
        "frames": frames,
        "nonzero_frames": nonzero,
        "peak_dbfs": peak.iter().map(|&p| { let v = db(f64::from(p)); if v.is_finite() { json!(v) } else { Value::Null } }).collect::<Vec<_>>(),
        "rms_dbfs": sumsq.iter().map(|&s| { let v = db((s / frames.max(1) as f64).sqrt()); if v.is_finite() { json!(v) } else { Value::Null } }).collect::<Vec<_>>(),
    })
}

/// Holds the unit prepared (initialized, stopped) for `--hold-secs`, then
/// running, then closed, logging host times, so a screen recording can show
/// which state lights the macOS orange mic indicator.
fn indicator_phase(o: &Opts, devices: &[DeviceInfo]) -> Value {
    let Some(d) = warm_device(o, devices) else {
        return Value::Null;
    };
    let hold = Duration::from_secs(o.hold_secs);
    let mut marks = Vec::new();
    let footprint = || self_stats().map(|s| s.phys_footprint);
    marks.push(json!({ "state": "closed", "unix_ms": unix_ms(), "phys_footprint": footprint() }));
    thread::sleep(hold);
    let (prod, mut cons) = raw_ring(ring_config(&d), Some(thread::current()));
    let mut drv = AuhalDriver::new();
    if let Err(e) = drv.prepare(&capture_for(&d), Box::new(prod)) {
        return json!({ "error": e.to_string() });
    }
    marks.push(
        json!({ "state": "prepared", "unix_ms": unix_ms(), "phys_footprint": footprint(),
                       "device_running_somewhere": super::devices::is_running_somewhere(d.id) }),
    );
    thread::sleep(hold);
    if let Err(e) = drv.start() {
        return json!({ "error": e.to_string(), "marks": marks });
    }
    marks.push(
        json!({ "state": "running", "unix_ms": unix_ms(), "phys_footprint": footprint(),
                       "device_running_somewhere": super::devices::is_running_somewhere(d.id) }),
    );
    let end = now_ns() + hold.as_nanos() as u64;
    while now_ns() < end {
        cons.wait(Duration::from_millis(100));
        cons.drain(|_, _| {});
    }
    let _ = drv.close();
    marks.push(json!({ "state": "closed", "unix_ms": unix_ms(), "phys_footprint": footprint() }));
    thread::sleep(hold);
    marks.push(json!({ "state": "end", "unix_ms": unix_ms() }));
    json!({ "device_uid": d.uid, "hold_secs": o.hold_secs, "marks": marks })
}

/// Wall-clock ms, used only to label windows for external tools.
fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}
