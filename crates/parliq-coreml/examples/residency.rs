//! Engine footprint over a take loop, the way the agent drives it (10 §1.1, 04 §7):
//! `residency [--models DIR] [--takes N] [--gap-ms MS] [--idle-s S] [--decoder coreml|accelerate]
//! [--cold-gap-s S] [--clip-ms MS] [--park-dwell-ms MS] wav`. `--park-dwell-ms` runs the engine
//! resident (04 §7.1): after the idle it waits for the dwell to park the model, prints the
//! footprint and its malloc categories, and times one take that reloads it (S5). `--clip-ms` keeps only the WAV's first MS (a short
//! take is one chunk, encoded at finalize).
//! Loads and prewarms Nemotron on an `EngineHandle` thread, then streams the WAV as N takes in
//! 10 ms blocks (begin → push … → finalize), and prints `phys_footprint` and
//! `ri_neural_footprint` after load, after each take and after an idle gap. `--cold-gap-s`
//! adds one more take after that long an idle, to time the first chunk once the OS has
//! evicted the ANE program. Run it from a shell and as an app (`open`): the kernel bills the
//! ANE share differently (10 §1.1, ADR-047).

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("residency needs macOS (Core ML)");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use parliq_core::{ReleaseFence, SampleIndex, TakeId};
    use parliq_coreml::footprint;
    use parliq_coreml::nemotron::{DecoderKind, NemotronEngine};
    use parliq_engine::{BiasContext, EngineHandle, InferencePriority, SpeechEngine};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    let mut args = std::env::args().skip(1).peekable();
    let mut models = std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("parliq-models")))
        .ok_or("set HOME or PARLIQ_MODELS")?
        .join("nemotron-en");
    let mut takes = 5u64;
    let mut gap_ms = 500u64;
    let mut idle_s = 5u64;
    let mut cold_gap_s = 0u64;
    let mut clip_ms = 0usize;
    let mut kind = DecoderKind::CoreMlStep;
    let mut park_dwell_ms = 0u64;
    loop {
        match args.peek().map(String::as_str) {
            Some("--models") => {
                args.next();
                models = PathBuf::from(args.next().ok_or("--models needs a path")?);
            }
            Some("--takes") => {
                args.next();
                takes = args.next().ok_or("--takes needs N")?.parse()?;
            }
            Some("--gap-ms") => {
                args.next();
                gap_ms = args.next().ok_or("--gap-ms needs MS")?.parse()?;
            }
            Some("--clip-ms") => {
                args.next();
                clip_ms = args.next().ok_or("--clip-ms needs MS")?.parse()?;
            }
            Some("--cold-gap-s") => {
                args.next();
                cold_gap_s = args.next().ok_or("--cold-gap-s needs S")?.parse()?;
            }
            Some("--decoder") => {
                args.next();
                kind = match args.next().as_deref() {
                    Some("coreml") => DecoderKind::CoreMlStep,
                    Some("accelerate") => DecoderKind::Accelerate,
                    _ => return Err("--decoder takes coreml or accelerate".into()),
                };
            }
            Some("--park-dwell-ms") => {
                args.next();
                park_dwell_ms = args.next().ok_or("--park-dwell-ms needs MS")?.parse()?;
            }
            Some("--idle-s") => {
                args.next();
                idle_s = args.next().ok_or("--idle-s needs S")?.parse()?;
            }
            _ => break,
        }
    }
    let wav = args.next().ok_or("give a 16 kHz WAV")?;
    let mut audio = parliq_audio::wav::read_mono_16k(std::path::Path::new(&wav))?;
    if clip_ms > 0 {
        audio.truncate(clip_ms * 16);
    }
    let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
    // System-wide wired memory from `vm_stat`: the ANE share is wired whichever ledger the
    // kernel bills it to.
    let wired = || -> f64 {
        let Ok(out) = std::process::Command::new("vm_stat").output() else {
            return 0.0;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let page = text
            .split("page size of ")
            .nth(1)
            .and_then(|r| r.split(' ').next())
            .and_then(|n| n.parse::<f64>().ok())
            .unwrap_or(16384.0);
        text.lines()
            .find(|l| l.starts_with("Pages wired down:"))
            .and_then(|l| l.split(':').nth(1))
            .and_then(|n| n.trim().trim_end_matches('.').parse::<f64>().ok())
            .map_or(0.0, |n| n * page / (1024.0 * 1024.0))
    };
    let report = |label: &str| -> Result<(), Box<dyn std::error::Error>> {
        let f = footprint::current()?;
        println!(
            "{label:<24} phys {:7.1} MiB  peak {:7.1}  neural {:7.1}  neural peak {:7.1}  system wired {:8.1}",
            mib(f.phys_footprint),
            mib(f.lifetime_max_phys_footprint),
            mib(f.neural_footprint),
            mib(f.lifetime_max_neural_footprint),
            wired()
        );
        Ok(())
    };
    report("start")?;
    let load = move || {
        let e = NemotronEngine::load_with(&models, 160, kind)?;
        e.prewarm()?;
        Ok(std::rc::Rc::new(e) as std::rc::Rc<dyn SpeechEngine>)
    };
    let engine = if park_dwell_ms > 0 {
        EngineHandle::spawn_resident(
            Box::new(load),
            parliq_engine::ResidentOptions {
                queue: 8192,
                dwell: parliq_engine::Dwell::After(Duration::from_millis(park_dwell_ms)),
                thread_init: None,
            },
        )?
    } else {
        EngineHandle::spawn(load, 8192)?
    };
    let take = |label: &str| -> Result<String, Box<dyn std::error::Error>> {
        let id = TakeId::new();
        let t0 = Instant::now();
        engine.begin(id, BiasContext::default(), InferencePriority::Dictation)?;
        for (j, block) in audio.chunks(160).enumerate() {
            engine.push(id, SampleIndex((j * 160) as u64), block.to_vec())?;
        }
        let end = SampleIndex(audio.len() as u64);
        let t = engine
            .finalize(
                id,
                ReleaseFence {
                    key_up_sample: end,
                    fence_sample: end,
                    key_up_host_ns: 0,
                    extended_for_speech: false,
                },
            )?
            .wait()?;
        report(label)?;
        println!(
            "{:<24} {:.1} ms wall, encode {:.1} ms over {} frames",
            "",
            t0.elapsed().as_secs_f64() * 1e3,
            t.stats.encode_us.unwrap_or(0) as f64 / 1e3,
            t.stats.encoder_frames.unwrap_or(0)
        );
        Ok(t.text)
    };
    let mut text = String::new();
    for i in 0..takes {
        text = take(&format!("after take {}", i + 1))?;
        std::thread::sleep(Duration::from_millis(gap_ms));
    }
    report("after gaps")?;
    for s in 1..=idle_s {
        std::thread::sleep(Duration::from_secs(1));
        if s % 5 == 0 || s == idle_s {
            report(&format!("idle {s} s"))?;
        }
    }
    if park_dwell_ms > 0 {
        while engine.residency() != parliq_core::ResidencyState::Parked {
            std::thread::sleep(Duration::from_millis(50));
        }
        report("parked")?;
        std::thread::sleep(Duration::from_secs(2));
        report("parked + 2 s")?;
        let pid = std::process::id().to_string();
        if let Ok(out) = std::process::Command::new("footprint").arg(&pid).output() {
            for l in String::from_utf8_lossy(&out.stdout).lines().take(12) {
                println!("  {l}");
            }
        }
        take("take after park (reload)")?;
    }
    if cold_gap_s > 0 {
        std::thread::sleep(Duration::from_secs(cold_gap_s.saturating_sub(idle_s)));
        report(&format!("before take after {cold_gap_s} s"))?;
        take(&format!("take after {cold_gap_s} s idle"))?;
    }
    println!("text: {text}");
    Ok(())
}
