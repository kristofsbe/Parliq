//! Transcribes 16 kHz mono WAVs with the ORT engine: `ort_transcribe <model-root> <wav>…`.
//! `PARLIQ_ORT_EP=cuda` runs the encoder on the CUDA EP (needs the `cuda` feature).
use parliq_engine::{BiasContext, CancelToken, InferencePriority, SpeechEngine};
use std::path::Path;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = args
        .next()
        .ok_or("usage: ort_transcribe <model-root> <wav>…")?;
    let t = Instant::now();
    let provider = match std::env::var("PARLIQ_ORT_EP").as_deref() {
        Ok("cuda") => parliq_ort::Provider::Cuda { device: 0 },
        _ => parliq_ort::Provider::Cpu,
    };
    let opts = parliq_ort::OrtOptions {
        provider,
        ..Default::default()
    };
    let engine = parliq_ort::OrtNemotronEngine::load(Path::new(&root), &opts)?;
    println!(
        "load {:.0} ms ({})",
        t.elapsed().as_secs_f64() * 1e3,
        parliq_ort::runtime_label(provider)
    );
    engine.prewarm()?;
    for wav in args {
        let pcm = parliq_audio::wav::read_mono_16k(Path::new(&wav))?;
        let t = Instant::now();
        let tr = engine.transcribe_batch(
            &pcm,
            &BiasContext::default(),
            InferencePriority::LabsBench,
            &CancelToken::default(),
        )?;
        let secs = t.elapsed().as_secs_f64();
        let audio = pcm.len() as f64 / 16_000.0;
        println!(
            "{wav}: {audio:.2} s audio, {:.0} ms, RTF {:.3}\n  {:?}\n  {:?}",
            secs * 1e3,
            secs / audio,
            tr.text,
            tr.stats
        );
    }
    Ok(())
}
