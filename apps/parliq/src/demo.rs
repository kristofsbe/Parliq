//! `--hud-demo`: cycles the HUD through its M0 states with a synthetic meter,
//! so the bubble can be recorded and inspected without a microphone (S-UI2 prep).

use parliq_platform::{HudPhase, HudSurface};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

pub fn spawn(hud: Arc<dyn HudSurface>) {
    std::thread::spawn(move || {
        sleep(Duration::from_millis(1500));
        let meter = hud.meter();
        for generation in 1..=4u64 {
            hud.set_phase(HudPhase::Arming, generation);
            // The second cycle shows the slow-arming copy.
            sleep(Duration::from_millis(if generation == 2 {
                900
            } else {
                250
            }));
            hud.set_phase(HudPhase::Listening, generation);
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(2500) {
                let t = start.elapsed().as_secs_f32();
                let dbfs = -45.0 + 30.0 * (t * 5.0).sin().abs() * (t * 1.3).cos().abs();
                meter.publish(dbfs);
                sleep(Duration::from_millis(25));
            }
            if let Some(at) = hud.listening_presented(generation) {
                tracing::info!(
                    generation,
                    ago_ms = at.elapsed().as_millis() as u64,
                    "listening frame drawn"
                );
            }
            hud.set_phase(HudPhase::Processing, generation);
            sleep(Duration::from_millis(300));
            hud.set_phase(
                HudPhase::Outcome {
                    kind: parliq_platform::HudOutcome::Pasted,
                    words: 132,
                    partial: generation == 2 || generation == 4,
                    onset: generation == 3,
                    held: if generation == 4 { 2 } else { 0 },
                },
                generation,
            );
            // The fourth cycle is the widest line: `◆ 2 kept as said` plus `✂?`.
            sleep(Duration::from_millis(if generation == 4 {
                4_000
            } else {
                900
            }));
            hud.set_phase(HudPhase::Hidden, generation);
            sleep(Duration::from_millis(800));
        }
    });
}
