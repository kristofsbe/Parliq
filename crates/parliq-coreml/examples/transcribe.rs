//! Transcribes 16 kHz mono WAVs with the M1 engine:
//! `transcribe [--models DIR] [--decoder coreml|accelerate|cpu] [--stream] [--term T]... a.wav ...`.
//! `--stream` runs the live path instead of `transcribe_batch`: one session, the lead-in,
//! 20 ms pushes and `finalize` at the clip end (the ADR-062 first-word re-check).
//! With `--term`, each file is also decoded with those terms in the shadow trie (04 §8.1).
//! `--models` defaults to `$PARLIQ_MODELS/nemotron-en` or `~/parliq-models/nemotron-en`.
//! Prints the process footprint after load + prewarm and after the last file (S2b compares
//! decoders in fresh processes this way).

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("transcribe needs macOS (Core ML)");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use parliq_core::{AudioFrame, ReleaseFence, SampleIndex};
    use parliq_coreml::footprint;
    use parliq_coreml::nemotron::{DecoderKind, NemotronEngine};
    use parliq_engine::{BiasContext, BiasTerm, CancelToken, InferencePriority, SpeechEngine};
    use std::path::PathBuf;
    use std::time::Instant;

    let mut args = std::env::args().skip(1).peekable();
    let mut models = std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("parliq-models")))
        .ok_or("set HOME or PARLIQ_MODELS")?
        .join("nemotron-en");
    let mut kind = DecoderKind::CoreMlStep;
    let mut stream = false;
    let mut terms = Vec::new();
    loop {
        match args.peek().map(String::as_str) {
            Some("--models") => {
                args.next();
                models = PathBuf::from(args.next().ok_or("--models needs a path")?);
            }
            Some("--stream") => {
                args.next();
                stream = true;
            }
            Some("--term") => {
                args.next();
                let canonical = args.next().ok_or("--term needs a term")?;
                terms.push(BiasTerm {
                    term_id: terms.len() as u32 + 1,
                    canonical,
                    typed: None,
                    sounds_like: Vec::new(),
                    weight_scale: 1.0,
                });
            }
            Some("--decoder") => {
                args.next();
                kind = match args.next().as_deref() {
                    Some("coreml") => DecoderKind::CoreMlStep,
                    Some("accelerate") => DecoderKind::Accelerate,
                    Some("cpu") => DecoderKind::Cpu,
                    _ => return Err("--decoder takes coreml, accelerate or cpu".into()),
                };
            }
            _ => break,
        }
    }
    let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
    let engine = std::rc::Rc::new(NemotronEngine::load_with(&models, 160, kind)?);
    engine.prewarm()?;
    let f = footprint::current()?;
    println!(
        "decoder {kind:?}: phys_footprint {:.1} MiB, neural {:.1} MiB after load + prewarm",
        mib(f.phys_footprint),
        mib(f.neural_footprint)
    );
    for wav in args {
        let audio = parliq_audio::wav::read_mono_16k(std::path::Path::new(&wav))?;
        let t0 = Instant::now();
        let t = if stream {
            let mut s = engine
                .clone()
                .begin_session(BiasContext::default(), InferencePriority::Dictation)?;
            s.push_lead_in()?;
            for (i, block) in audio.chunks(320).enumerate() {
                s.push(AudioFrame {
                    start: SampleIndex(i as u64 * 320),
                    samples: block,
                })?;
            }
            let end = SampleIndex(audio.len() as u64);
            s.finalize(ReleaseFence {
                key_up_sample: end,
                fence_sample: end,
                key_up_host_ns: 0,
                extended_for_speech: false,
            })?
        } else {
            engine.transcribe_batch(
                &audio,
                &BiasContext::default(),
                InferencePriority::Dictation,
                &CancelToken::default(),
            )?
        };
        println!(
            "{wav}: {:.1} s audio in {:.1} ms\n  {}\n  stats {:?}",
            audio.len() as f64 / 16_000.0,
            t0.elapsed().as_secs_f64() * 1e3,
            t.text,
            t.stats
        );
        if !terms.is_empty() {
            let bias = BiasContext {
                language: None,
                terms: terms.clone(),
                boost_nats: BiasContext::NORMAL_BOOST,
            };
            let b = engine.transcribe_batch(
                &audio,
                &bias,
                InferencePriority::Dictation,
                &CancelToken::default(),
            )?;
            println!("  biased: {}\n  stats {:?}", b.text, b.stats);
        }
    }
    let f = footprint::current()?;
    println!(
        "decoder {kind:?}: phys_footprint {:.1} MiB (peak {:.1}), neural {:.1} MiB at exit",
        mib(f.phys_footprint),
        mib(f.lifetime_max_phys_footprint),
        mib(f.neural_footprint)
    );
    Ok(())
}
