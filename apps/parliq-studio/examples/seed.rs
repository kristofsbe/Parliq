//! Seeds a History store for developing Studio without the agent (desk-1):
//! `cargo run -p parliq-studio --example seed -- <dir>`, then
//! `cargo run -p parliq-studio -- --data-dir <dir>` (or `--snap out.png` headless).
//!
//! It writes through the real store writer and spool writer, so Studio reads exactly what
//! the agent would write: a delivered take with audio, a cleaned take with applied and
//! held-back edits and a cold start, an onset-suspect take, a draft and a cancelled take.
#![allow(clippy::expect_used, clippy::unwrap_used)] // dev tool

use parliq_audio::spool::{
    SealKind, SpoolConfig, SpoolNotice, SpoolOutput, SpoolWriter, StartRecord,
};
use parliq_core::{
    AudioArtifactId, Authority, CaptureStart, CleanPath, CleanRecord, CoverageCause,
    DeliveryAttemptId, DumpId, GestureId, GuardId, GuardReport, HeldBack, HeldBy, InferenceStats,
    ModelId, OnsetEvidence, OnsetReport, Patch, PatchClass, PatchId, Reason, ReleaseFence, RuleId,
    SampleIndex, Sha256, Stage, StartCoverage, TakeId, Transcript, TranscriptVersionId,
};
use parliq_store::delivery::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
use parliq_store::*;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

struct Notices(mpsc::Sender<SpoolNotice>);
impl SpoolOutput for Notices {
    fn notice(&mut self, n: SpoolNotice) {
        let _ = self.0.send(n);
    }
}

fn hello_pcm(root: &Path) -> Vec<i16> {
    let b = std::fs::read(root.join("fixtures/e2e/hello.wav")).expect("fixtures/e2e/hello.wav");
    let at = b.windows(4).position(|w| w == b"data").expect("data chunk") + 8;
    b[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect()
}

fn model() -> ModelRef {
    ModelRef {
        id: ModelId::new("nemotron-en-0.6b").unwrap(),
        sha256: Sha256([0x4f; 32]),
    }
}

fn patch(
    id: u16,
    span: std::ops::Range<u32>,
    new: &str,
    stage: Stage,
    class: PatchClass,
    rule: &'static str,
) -> Patch {
    Patch {
        id: PatchId(id),
        span,
        replacement: new.into(),
        stage,
        rule: RuleId::borrowed(rule),
        class,
        authority: Authority::Rule,
        reason: Reason::Filler,
        evidence: None,
    }
}

/// "um so the plan for the bench is oh marky with two passes, I can, sorry, can't run it"
fn cleaned() -> (String, CleanRecord) {
    let src =
        "um so the plan for the bench is oh marky with two passes, I can, sorry, can't run it";
    let find = |s: &str| {
        let a = src.find(s).unwrap() as u32;
        a..a + s.len() as u32
    };
    let applied = vec![
        patch(
            1,
            find("um "),
            "",
            Stage::S3Filler,
            PatchClass::Deletion,
            "filler.um",
        ),
        patch(
            2,
            find("oh marky"),
            "Omarchy",
            Stage::S6Snap,
            PatchClass::Lexical,
            "dict.sounds_like",
        ),
        patch(
            3,
            find("two"),
            "2",
            Stage::S7Number,
            PatchClass::Numeric,
            "number.cardinal",
        ),
    ];
    let held = HeldBack {
        patch: patch(
            4,
            find("can, sorry, "),
            "",
            Stage::S4Repair,
            PatchClass::Deletion,
            "repair.sorry",
        ),
        by: HeldBy::Guard(GuardId::G2Negations),
        detail: "repair would change a negation".into(),
    };
    let text = "So the plan for the bench is Omarchy with 2 passes, I can, sorry, can't run it.";
    let rec = CleanRecord {
        source: src.into(),
        text: text.into(),
        path: CleanPath::Patched,
        applied,
        held_back: vec![held],
        suggestions: vec![],
        heard_nothing: false,
        report: GuardReport::default(),
        rules_revision: 37,
        language: Some("en".into()),
    };
    (src.into(), rec)
}

struct Spec {
    ago_min: i64,
    app: &'static str,
    raw: String,
    clean: Option<CleanRecord>,
    onset: OnsetReport,
    end: TakeEnd,
    outcome: Option<(DeliveryOutcome, DeliveryEvidence, Option<&'static str>)>,
    audio: bool,
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("usage: seed <dir>"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let _ = std::fs::remove_dir_all(&dir);
    let (store, _) = Store::open(&dir, StoreOptions::default()).unwrap();
    let h = store.handle();
    let (tx, rx) = mpsc::channel();
    let (spool, seal, mut feed) =
        SpoolWriter::spawn(SpoolConfig::new(dir.join("takes")), Box::new(Notices(tx))).unwrap();
    let pcm = hello_pcm(&root);
    let post = |c: StoreCmd| h.try_post(c).map_err(|e| e.to_string()).unwrap();
    post(StoreCmd::RegisterModel {
        model: model(),
        manifest: serde_json::json!({ "id": "nemotron-en-0.6b" }),
        at_ms: now_ms(),
    });
    let warm = OnsetReport {
        start: CaptureStart::Warm,
        coverage: StartCoverage::Full,
        start_uncovered_us: 0,
        sample_ready_us: -120_000,
        ready_cue_us: Some(16_000),
        clip_suspected: None,
    };
    let cold = |clip: Option<OnsetEvidence>| OnsetReport {
        start: CaptureStart::Cold,
        coverage: StartCoverage::Partial {
            cause: CoverageCause::Cold,
        },
        start_uncovered_us: 41_000,
        sample_ready_us: 41_000,
        ready_cue_us: Some(52_000),
        clip_suspected: clip,
    };
    let (src, rec) = cleaned();
    let specs = vec![
        Spec {
            ago_min: 3 * 24 * 60,
            app: "Slack",
            raw: "Thanks Nora, the inset pipeline is ready for review".into(),
            clean: None,
            onset: warm,
            end: TakeEnd::Fenced,
            outcome: Some((
                DeliveryOutcome::Draft,
                DeliveryEvidence::NotDispatched,
                Some("target changed"),
            )),
            audio: true,
        },
        Spec {
            ago_min: 26 * 60,
            app: "Mail",
            raw: String::new(),
            clean: None,
            onset: warm,
            end: TakeEnd::Cancelled {
                reason: "esc".into(),
            },
            outcome: None,
            audio: false,
        },
        Spec {
            ago_min: 40,
            app: "Notes",
            raw: "hello world".into(),
            clean: None,
            onset: cold(Some(OnsetEvidence::EarlyFirstWord)),
            end: TakeEnd::Fenced,
            outcome: Some((
                DeliveryOutcome::Inserted,
                DeliveryEvidence::CaretAndSelection,
                None,
            )),
            audio: true,
        },
        Spec {
            ago_min: 12,
            app: "Ghostty",
            raw: src,
            clean: Some(rec),
            onset: cold(None),
            end: TakeEnd::Fenced,
            outcome: Some((
                DeliveryOutcome::Unconfirmed,
                DeliveryEvidence::DispatchOnly,
                None,
            )),
            audio: true,
        },
        Spec {
            ago_min: 2,
            app: "TextEdit",
            raw: "Hello world.".into(),
            clean: None,
            onset: warm,
            end: TakeEnd::Fenced,
            outcome: Some((DeliveryOutcome::Inserted, DeliveryEvidence::ExactText, None)),
            audio: true,
        },
    ];
    for (i, s) in specs.into_iter().enumerate() {
        let take = TakeId::new();
        let at = now_ms() - s.ago_min * 60_000;
        post(StoreCmd::TakeAccepted(Box::new(NewTake {
            take,
            dump: DumpId::new(),
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: at,
            key_down_host_ns: 1,
            settings_revision: None,
            rules_revision: None,
            resolved_settings: serde_json::json!({}),
            model: Some(model()),
            target: TargetApp {
                bundle_id: Some(format!("com.example.{}", s.app.to_lowercase())),
                display_name: Some(s.app.into()),
            },
        })));
        post(StoreCmd::OnsetReported {
            take,
            onset: s.onset,
        });
        let n = pcm.len() as u64;
        let fence = ReleaseFence {
            key_up_sample: SampleIndex(n.saturating_sub(1_920)),
            fence_sample: SampleIndex(n),
            key_up_host_ns: 2,
            extended_for_speech: false,
        };
        let cancelled = matches!(s.end, TakeEnd::Cancelled { .. });
        post(StoreCmd::TakeClosed {
            take,
            end: s.end,
            fence: (!cancelled).then_some(fence),
            at_ms: at + 1_000,
        });
        if cancelled {
            continue;
        }
        let version = TranscriptVersionId::new();
        let text = s.clean.as_ref().map_or(s.raw.clone(), |c| c.text.clone());
        post(StoreCmd::TranscriptStored(Box::new(NewTranscript {
            id: version,
            take,
            purpose: TranscriptPurpose::Original,
            parent: None,
            created_at_ms: at + 1_100,
            model: model(),
            transcript: Transcript {
                text: s.raw.clone(),
                words: vec![],
                language: Some("en".into()),
                audio_end: SampleIndex(n),
                fallback_reason: None,
                stats: InferenceStats::default(),
            },
            clean: s.clean,
            timing: serde_json::json!({ "key_up_to_transcript_ns": 61_000_000 + i as u64 * 7_000_000 }),
        })));
        if let Some((outcome, evidence, reason)) = s.outcome {
            post(StoreCmd::DeliveryRecorded(Box::new(NewAttempt {
                id: DeliveryAttemptId::new(),
                source: AttemptSource::Automatic,
                take: Some(take),
                transcript_version: Some(version),
                draft: None,
                created_at_ms: at + 1_200,
                result: Some(AttemptResult {
                    outcome,
                    evidence,
                    clipboard: Some(ClipboardDisposition::Restored),
                }),
                route: Some(PasteRoute::Hid),
                target: TargetApp::default(),
                input_source_id: None,
                payload: text,
                reason: reason.map(str::to_owned),
                trace: serde_json::json!({}),
            })));
        }
        if s.audio {
            feed.open(take, GestureId(i as u64 + 1), 1, "seed");
            feed.start(
                take,
                StartRecord {
                    capture_start: s.onset.start,
                    coverage: s.onset.coverage,
                    start_uncovered_us: s.onset.start_uncovered_us,
                    sample_ready_us: s.onset.sample_ready_us,
                    origin_host_ns: 1,
                },
            );
            for (k, chunk) in pcm.chunks(160).enumerate() {
                feed.pcm(take, k as u64 * 160, chunk);
            }
            feed.accept(take);
            feed.hold(take, 2);
            feed.fence(take, fence);
            seal.seal(take);
            let digest = loop {
                match rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("spool notice")
                {
                    SpoolNotice::Sealed {
                        take: t,
                        kind: SealKind::Complete,
                        audio,
                    } if t == take => break audio.digest,
                    SpoolNotice::Failed { error, .. } => panic!("spool failed: {error}"),
                    _ => {}
                }
            };
            post(StoreCmd::AudioClosed {
                take,
                audio: AudioEnd::Sealed {
                    samples: n,
                    sha256: digest,
                },
                at_ms: at + 1_300,
            });
        }
    }
    h.flush_blocking().unwrap();
    spool.shutdown();
    drop(store);
    println!("seeded {}", dir.display());
}
