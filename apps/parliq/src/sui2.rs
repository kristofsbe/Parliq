//! `--sui2 <out.json>`: the machine-measurable half of S-UI2 (12 §S-UI2) inside the
//! real agent: reveal-to-first-present latency, metering CPU and wakeups over 30 s of
//! synthetic levels, footprint hidden/visible/animating, and presents after hide.
//! Physical key-down timing and the real-mic ready cue stay human sessions on the MBP.

use parliq_macos::procstats::{ProcStats, self_stats};
use parliq_platform::{HudPhase, HudSurface};
use parliq_ui::hud::RuneHud;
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

/// Waits until the overlay's present count passes `before`; returns the latency.
fn wait_present(hud: &RuneHud, before: u64, t0: Instant, limit: Duration) -> Option<f64> {
    while t0.elapsed() < limit {
        if hud.presents() > before {
            return Some(t0.elapsed().as_secs_f64() * 1e3);
        }
        std::thread::yield_now();
    }
    None
}

fn window(hud: &RuneHud, secs: u64, mut drive: impl FnMut(f32)) -> serde_json::Value {
    let (s0, p0, t0) = (stats(), hud.presents(), Instant::now());
    while t0.elapsed() < Duration::from_secs(secs) {
        drive(t0.elapsed().as_secs_f32());
        sleep(Duration::from_millis(10));
    }
    let (s1, p1, wall) = (stats(), hud.presents(), t0.elapsed().as_secs_f64());
    serde_json::json!({
        "seconds": wall,
        "cpu_pct_one_core": (s1.cpu_ns - s0.cpu_ns) as f64 / 1e9 / wall * 100.0,
        "wakeups_per_s": (s1.wakeups - s0.wakeups) as f64 / wall,
        "presents": p1 - p0,
        "presents_per_s": (p1 - p0) as f64 / wall,
        "phys_footprint_mib": s1.phys_footprint as f64 / MIB,
    })
}

pub fn spawn(
    hud: RuneHud,
    app: rune::AppHandle<parliq_ui::agent::AgentUi>,
    out: String,
    build: &'static str,
) {
    std::thread::spawn(move || {
        sleep(Duration::from_secs(3)); // launch settles; the HUD is prewarmed and hidden
        let meter = hud.meter();
        let hidden = window(&hud, 10, |_| {});

        // Reveal: hidden → listening, time to the overlay's next present (submit side;
        // WindowServer ordering is S-UI2's primary metric and needs the screen-capture rig).
        let mut reveal = Vec::new();
        let mut cue_vs_call = Vec::new();
        for g in 1..=100u64 {
            let before = hud.presents();
            let t0 = Instant::now();
            hud.set_phase(HudPhase::Listening, g);
            if let Some(ms) = wait_present(&hud, before, t0, Duration::from_millis(500)) {
                reveal.push(ms);
            }
            if let Some(at) = hud.listening_presented(g) {
                cue_vs_call.push(at.duration_since(t0).as_secs_f64() * 1e3);
            }
            sleep(Duration::from_millis(120));
            hud.set_phase(HudPhase::Hidden, g);
            sleep(Duration::from_millis(150));
        }

        hud.set_phase(HudPhase::Listening, 1000);
        let silent = window(&hud, 10, |_| meter.publish(-120.0));
        let metering = window(&hud, 30, |t| {
            meter.publish(-45.0 + 30.0 * (t * 5.0).sin().abs() * (t * 1.3).cos().abs())
        });
        hud.set_phase(HudPhase::Hidden, 1000);
        let after_hide = window(&hud, 10, |_| {});

        let n = reveal.len();
        let report = serde_json::json!({
            "spike": "S-UI2 (machine half)",
            "build_id": build,
            "note": "preliminary unless run on the MBP M1 Pro; reveal is set_phase → next present (submit side), not WindowServer ordering",
            "hidden_10s": hidden,
            "reveal_ms": {
                "trials": n,
                "p50": percentile(&mut reveal.clone(), 0.5),
                "p95": percentile(&mut reveal, 0.95),
            },
            "listening_frame_after_call_ms_p95": percentile(&mut cue_vs_call, 0.95),
            "listening_silence_10s": silent,
            "metering_30s": metering,
            "after_hide_10s": after_hide,
        });
        let _ = std::fs::write(
            &out,
            serde_json::to_string_pretty(&report).unwrap_or_default(),
        );
        app.quit();
    });
}
