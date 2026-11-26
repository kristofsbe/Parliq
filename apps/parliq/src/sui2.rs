//! `--sui2 <out.json>`: the machine-measurable half of S-UI2 (12 §S-UI2) inside the
//! real agent: reveal-to-first-present latency, metering CPU and wakeups over 30 s of
//! synthetic levels, footprint hidden/visible/animating, and presents after hide.
//! Physical key-down timing and the real-mic ready cue stay human sessions on the MBP.

use parliq_macos::procstats::{ProcStats, self_stats};
use parliq_platform::{HudPhase, HudSurface};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const MIB: f64 = 1024.0 * 1024.0;

fn stats() -> ProcStats {
    self_stats().unwrap_or_default()
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[i.min(v.len() - 1)]
}

/// Samples the process over `secs`. `drive` feeds the meter every 10 ms; without it the
/// measuring thread sleeps, so its own wakeups don't count against the idle numbers.
/// A HUD whose presents S-UI2 can count: the Core Animation HUD (default on
/// macOS, ADR-040) or the Rune overlay (`--rune-hud`).
pub trait MeasuredHud: HudSurface {
    fn renderer(&self) -> &'static str;
    fn presents(&self) -> u64;
    fn surface_summary(&self) -> String;
}

impl MeasuredHud for parliq_ui::hud::RuneHud {
    fn renderer(&self) -> &'static str {
        "rune"
    }
    fn presents(&self) -> u64 {
        Self::presents(self)
    }
    fn surface_summary(&self) -> String {
        Self::surface_summary(self)
    }
}

impl MeasuredHud for parliq_macos::hud::CaHud {
    fn renderer(&self) -> &'static str {
        "core-animation"
    }
    fn presents(&self) -> u64 {
        Self::presents(self)
    }
    fn surface_summary(&self) -> String {
        Self::surface_summary(self)
    }
}

fn window(
    hud: &dyn MeasuredHud,
    secs: u64,
    mut drive: Option<&mut dyn FnMut(f32)>,
) -> serde_json::Value {
    let (s0, p0, t0) = (stats(), hud.presents(), Instant::now());
    while t0.elapsed() < Duration::from_secs(secs) {
        match drive.as_mut() {
            Some(d) => {
                d(t0.elapsed().as_secs_f32());
                sleep(Duration::from_millis(10));
            }
            None => sleep(Duration::from_secs(secs)),
        }
    }
    let (s1, p1, wall) = (stats(), hud.presents(), t0.elapsed().as_secs_f64());
    let surface = hud.surface_summary();
    serde_json::json!({
        "seconds": wall,
        "cpu_pct_one_core": (s1.cpu_ns - s0.cpu_ns) as f64 / 1e9 / wall * 100.0,
        "wakeups_per_s": (s1.wakeups - s0.wakeups) as f64 / wall,
        "presents": p1 - p0,
        "presents_per_s": (p1 - p0) as f64 / wall,
        "phys_footprint_mib": s1.phys_footprint as f64 / MIB,
        "surface": surface,
    })
}

pub fn spawn(
    hud: Arc<dyn MeasuredHud>,
    quit: impl FnOnce() + Send + 'static,
    out: String,
    build: &'static str,
) {
    std::thread::spawn(move || {
        sleep(Duration::from_secs(3)); // launch settles; the HUD is prewarmed and hidden
        let meter = hud.meter();
        let hidden = window(&*hud, 10, None);

        // Reveal: hidden → listening, time to the first drawn `listening` frame (the
        // compositor stamp; WindowServer ordering is the screen-capture rig's job).
        let mut reveal = Vec::new();
        for g in 1..=100u64 {
            let t0 = Instant::now();
            hud.set_phase(HudPhase::Listening, g);
            while t0.elapsed() < Duration::from_millis(500) {
                if let Some(at) = hud.listening_presented(g) {
                    reveal.push(at.saturating_duration_since(t0).as_secs_f64() * 1e3);
                    break;
                }
                std::thread::yield_now();
            }
            sleep(Duration::from_millis(120));
            hud.set_phase(HudPhase::Hidden, g);
            sleep(Duration::from_millis(150));
        }

        hud.set_phase(HudPhase::Listening, 1000);
        meter.publish(-120.0);
        let silent = window(&*hud, 10, None);
        let mut synth =
            |t: f32| meter.publish(-45.0 + 30.0 * (t * 5.0).sin().abs() * (t * 1.3).cos().abs());
        let metering = window(&*hud, 30, Some(&mut synth));
        hud.set_phase(HudPhase::Hidden, 1000);
        let after_hide = window(&*hud, 10, None);

        let n = reveal.len();
        let report = serde_json::json!({
            "spike": "S-UI2 (machine half)",
            "build_id": build,
            "hud_renderer": hud.renderer(),
            "note": "preliminary unless run on the MBP M1 Pro; reveal is set_phase → first drawn listening frame (Rune compositor) or first committed listening transaction (Core Animation), not WindowServer ordering",
            "hidden_10s": hidden,
            "reveal_ms": {
                "trials": n,
                "p50": percentile(&mut reveal.clone(), 0.5),
                "p95": percentile(&mut reveal, 0.95),
            },
            "listening_silence_10s": silent,
            "metering_30s": metering,
            "after_hide_10s": after_hide,
        });
        let _ = std::fs::write(
            &out,
            serde_json::to_string_pretty(&report).unwrap_or_default(),
        );
        quit();
    });
}
