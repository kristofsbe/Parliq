//! Transcribes 16 kHz mono WAVs with the M1 engine: `transcribe [--models DIR] a.wav ...`.
//! `--models` defaults to `$PARLIQ_MODELS/nemotron-en` or `~/parliq-models/nemotron-en`.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("transcribe needs macOS (Core ML)");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use parliq_coreml::nemotron::NemotronEngine;
    use parliq_engine::{BiasContext, CancelToken, InferencePriority, SpeechEngine};
    use std::path::PathBuf;
    use std::time::Instant;

    let mut args = std::env::args().skip(1).peekable();
    let mut models = std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("parliq-models")))
        .ok_or("set HOME or PARLIQ_MODELS")?
        .join("nemotron-en");
    if args.peek().map(String::as_str) == Some("--models") {
        args.next();
        models = PathBuf::from(args.next().ok_or("--models needs a path")?);
    }
    let engine = NemotronEngine::load(&models, 160)?;
    engine.prewarm()?;
    for wav in args {
        let audio = parliq_audio::wav::read_mono_16k(std::path::Path::new(&wav))?;
        let t0 = Instant::now();
        let t = engine.transcribe_batch(
            &audio,
            &BiasContext::default(),
            InferencePriority::Dictation,
            &CancelToken::default(),
        )?;
        println!(
            "{wav}: {:.1} s audio in {:.1} ms\n  {}\n  stats {:?}",
            audio.len() as f64 / 16_000.0,
            t0.elapsed().as_secs_f64() * 1e3,
            t.text,
            t.stats
        );
    }
    Ok(())
}
