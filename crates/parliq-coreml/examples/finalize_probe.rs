//! Finalize latency probe (speed work, 10 §1.2 `I1`): replays the `m1` take shape through a
//! live session on a user-interactive thread and times `finalize`, so the engine's part of
//! `I1` can be compared across host states without the agent, the harness or BlackHole.
//!
//! `finalize_probe [--models DIR] [--trials N] [--gap-ms MS] [--spin N] [--wake none|predict]
//!  [--qos ui|default] wav`
//!
//! Each trial idles `--gap-ms`, then pushes 300 ms of silence, the clip and 300 ms of
//! silence in 10.6 ms blocks at real-time pace (the warm look-back, the fixture and the
//! harness's hold) and finalizes. `--spin N` keeps N busy threads running (the "loaded host"
//! case). `--wake predict` runs the engine's prewarm when the session begins (a key-down
//! wake). Prints per-trial finalize ms and the slowest push (the in-hold chunk encode).

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("finalize_probe needs macOS (Core ML)");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use parliq_core::{AudioFrame, ReleaseFence, SampleIndex};
    use parliq_coreml::nemotron::{DecoderKind, NemotronEngine};
    use parliq_engine::{BiasContext, InferencePriority, SpeechEngine};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos: u32, rel: i32) -> i32;
    }
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

    let mut args = std::env::args().skip(1).peekable();
    let mut models = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("parliq-models/nemotron-en"))
        .ok_or("set HOME")?;
    let (mut trials, mut gap_ms, mut spin) = (10usize, 2500u64, 0usize);
    let (mut wake, mut ui, mut kind) = (false, true, DecoderKind::CoreMlStep);
    let (mut lead_ms, mut spin_qos, mut rt) = (None::<u64>, 0x21u32, false);
    let mut lead_threads = 1usize;
    let mut wav = None;
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--models" => models = PathBuf::from(val()?),
            "--trials" => trials = val()?.parse()?,
            "--gap-ms" => gap_ms = val()?.parse()?,
            "--spin" => spin = val()?.parse()?,
            "--wake" => wake = val()? == "predict",
            "--qos" => ui = val()? == "ui",
            "--spin-lead-ms" => lead_ms = Some(val()?.parse()?),
            "--spin-qos" => {
                spin_qos = match val()?.as_str() {
                    "utility" => 0x11,
                    "background" => 0x09,
                    "default" => 0x15,
                    "user-initiated" => 0x19,
                    _ => 0x21,
                }
            }
            "--rt" => rt = true,
            "--lead-threads" => lead_threads = val()?.parse()?,
            "--decoder" => {
                kind = match val()?.as_str() {
                    "accelerate" => DecoderKind::Accelerate,
                    "cpu" => DecoderKind::Cpu,
                    _ => DecoderKind::CoreMlStep,
                }
            }
            _ => wav = Some(PathBuf::from(a)),
        }
    }
    let wav = wav.ok_or("give a 16 kHz wav")?;
    if ui {
        // SAFETY: affects only the calling thread's scheduling class.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    }
    if rt {
        set_time_constraint();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let spinners: Vec<_> = (0..spin)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    std::hint::black_box(x);
                }
            })
        })
        .collect();

    let engine = std::rc::Rc::new(NemotronEngine::load_with(&models, 160, kind)?);
    engine.prewarm()?;
    let clip = parliq_audio::wav::read_mono_16k(&wav)?;
    let mut audio = vec![0.0f32; 4800];
    audio.extend_from_slice(&clip);
    audio.extend(std::iter::repeat_n(0.0, 4800));
    let block = 170usize;
    let pace = Duration::from_micros(10_625);
    let (mut fin, mut push_max) = (Vec::new(), Vec::new());
    for trial in 0..trials {
        std::thread::sleep(Duration::from_millis(gap_ms));
        let t_begin = Instant::now();
        if wake {
            engine.prewarm()?;
        }
        let wake_ms = t_begin.elapsed().as_secs_f64() * 1e3;
        let mut s = engine
            .clone()
            .begin_session(BiasContext::default(), InferencePriority::Dictation)?;
        s.push_lead_in()?;
        let start = Instant::now();
        let mut slowest = 0.0f64;
        let blocks = audio.len().div_ceil(block);
        let lead_blocks = lead_ms.map(|l| (l * 1000 / 10_625) as usize);
        let window_stop = Arc::new(AtomicBool::new(false));
        let mut window: Option<Vec<std::thread::JoinHandle<()>>> = None;
        for (i, b) in audio.chunks(block).enumerate() {
            if window.is_none() && lead_blocks.is_some_and(|l| i + l >= blocks) {
                window = Some(
                    (0..lead_threads)
                        .map(|_| {
                            let stop = window_stop.clone();
                            std::thread::spawn(move || {
                                // SAFETY: affects only this thread's scheduling class.
                                unsafe { pthread_set_qos_class_self_np(spin_qos, 0) };
                                while !stop.load(Ordering::Relaxed) {
                                    std::hint::spin_loop();
                                }
                            })
                        })
                        .collect(),
                );
            }
            let due = start + pace * i as u32;
            if let Some(d) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
            let t = Instant::now();
            s.push(AudioFrame {
                start: SampleIndex((i * block) as u64),
                samples: b,
            })?;
            slowest = slowest.max(t.elapsed().as_secs_f64() * 1e3);
        }
        let end = SampleIndex(audio.len() as u64);
        let t = Instant::now();
        let tr = s.finalize(ReleaseFence {
            key_up_sample: end,
            fence_sample: end,
            key_up_host_ns: 0,
            extended_for_speech: false,
        })?;
        let f = t.elapsed().as_secs_f64() * 1e3;
        window_stop.store(true, Ordering::Relaxed);
        for h in window.into_iter().flatten() {
            let _ = h.join();
        }
        println!(
            "trial {trial}: finalize {f:.1} ms, slowest push {slowest:.1} ms, wake {wake_ms:.1} ms, \
             encode {:.1} ms decode {:.1} ms (take totals) `{}`",
            tr.stats.encode_us.unwrap_or(0) as f64 / 1e3,
            tr.stats.decode_us.unwrap_or(0) as f64 / 1e3,
            tr.text
        );
        fin.push(f);
        push_max.push(slowest);
    }
    stop.store(true, Ordering::Relaxed);
    for h in spinners {
        let _ = h.join();
    }
    let p50 = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    println!(
        "summary gap {gap_ms} ms spin {spin} lead {lead_ms:?} x{lead_threads} spin-qos {spin_qos:#x} rt {rt} wake {wake} qos-ui {ui}: finalize p50 {:.1} ms, \
         in-hold chunk p50 {:.1} ms",
        p50(&mut fin),
        p50(&mut push_max)
    );
    Ok(())
}

/// Mach time-constraint policy on the calling thread (what audio threads use), to see whether
/// it buys the clock a spinner does.
#[cfg(target_os = "macos")]
fn set_time_constraint() {
    #[repr(C)]
    struct Policy {
        period: u32,
        computation: u32,
        constraint: u32,
        preemptible: i32,
    }
    unsafe extern "C" {
        fn mach_thread_self() -> u32;
        fn thread_policy_set(thread: u32, flavor: u32, policy: *const Policy, count: u32) -> i32;
    }
    // ~1 ms units in Mach ticks (24 MHz timebase on Apple silicon).
    let ms = 24_000u32;
    let p = Policy {
        period: 0,
        computation: 5 * ms,
        constraint: 50 * ms,
        preemptible: 1,
    };
    // SAFETY: THREAD_TIME_CONSTRAINT_POLICY (2) with a correctly sized policy struct.
    let rc = unsafe { thread_policy_set(mach_thread_self(), 2, &p, 4) };
    println!("time-constraint policy rc {rc}");
}
