//! The Linux/Windows daily path through real crate boundaries (14 M8, 04 §5): fixture
//! audio from a 48 kHz mic driver → capture owner → engine thread with the ORT engine
//! (CPU EP) → cleanup → delivery reducer. Skipped (with a note) when the pinned INT8
//! export isn't installed: `cargo xtask model fetch nemotron-en-ort-1120ms-int8 --dev`,
//! or point `PARLIQ_ORT_MODEL` at a model root.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_ort::OrtOptions;
use parliq_ort_perf::{Config, Pipeline, confirmed};
use std::path::PathBuf;

const MODEL: &str = "nemotron-en-ort-1120ms-int8";

fn model_root() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PARLIQ_ORT_MODEL") {
        return Some(PathBuf::from(p));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [
        home.join(".local/share/Parliq Dev/models/catalog")
            .join(MODEL),
        home.join("Library/Application Support/Parliq Dev/models/catalog")
            .join(MODEL),
    ]
    .into_iter()
    .find(|p| p.join("manifest.json").exists())
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

// Protects the M8 daily-path exit (fixture → text delivered, 14 M8) and AC-9.2 on the ORT
// engine: `hello.wav` held through the capture owner reads "Hello world", lands in the
// target with ExactText evidence and the user's clipboard restored, with realtime preview
// off and on; the preview emits during the take and doesn't change the delivered text.
#[test]
fn hello_take_is_delivered_with_and_without_preview() {
    let Some(model) = model_root() else {
        eprintln!("skipped: {MODEL} is not installed");
        return;
    };
    let mut p = Pipeline::start(&Config {
        model,
        ort: OrtOptions::default(),
    })
    .unwrap();
    let wav = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/e2e/hello.wav");
    let pcm = parliq_audio::wav::read_mono_16k(&wav).unwrap();

    let off = p.take(&pcm, false).unwrap();
    let on = p.take(&pcm, true).unwrap();
    for t in [&off, &on] {
        assert_eq!(words(&t.delivered), ["hello", "world"], "{:?}", t.delivered);
        let r = t.receipt.as_ref().expect("delivered");
        assert!(confirmed(r), "{r:?}");
        assert_eq!(r.clipboard, parliq_core::ClipboardDisposition::Restored);
        assert_eq!(t.row["board_after_is_users"], true);
        assert!(t.transcript.fallback_reason.is_none());
        let fence = &t.row["fence"];
        assert!(fence["fence_sample"].as_u64() >= fence["key_up_sample"].as_u64());
    }
    assert_eq!(off.row["preview_updates"], 0, "previews while unsubscribed");
    assert!(on.row["preview_updates"].as_u64().unwrap() >= 1);
    assert_eq!(off.delivered, on.delivered);
    assert!(p.shutdown(), "engine thread ended before exit");
}
