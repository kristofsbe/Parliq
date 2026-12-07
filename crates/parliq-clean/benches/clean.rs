//! Cleanup benches (07 §6.9.5): `cargo bench -p parliq-clean`.
//!
//! A plain `Instant` loop that prints p50/p95 per bench. The `clean.pipeline` budget
//! (≤ 1 ms p95 for 320 words) is owned by 10-performance.md and gated on the M1 Pro by
//! `xtask perf`; numbers from other machines are informative only.
#![allow(clippy::expect_used, clippy::unwrap_used)] // bench harness

use parliq_clean::{
    CleanConfig, CleanInput, CommonWords, InjectOp, InjectedPatch, Rules, Scratch, Style, Target,
    TermSpec, UserRuleSpec, clean,
};
use parliq_core::text::{PatchClass, RuleId, Stage};
use parliq_core::{SampleIndex, TermId, Transcript, UserRuleId, WordToken};
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(serde::Deserialize)]
struct Lexicon {
    term: Vec<LexTerm>,
}

#[derive(serde::Deserialize)]
struct LexTerm {
    id: u32,
    canonical: String,
    typed: Option<String>,
    #[serde(default)]
    sounds_like: Vec<String>,
    #[serde(default)]
    keep_case: bool,
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn lexicon() -> Vec<TermSpec> {
    let text = std::fs::read_to_string(dir().join("tests/lexicon.toml")).unwrap();
    let lex: Lexicon = toml::from_str(&text).unwrap();
    lex.term
        .into_iter()
        .map(|t| TermSpec {
            id: TermId(t.id),
            canonical: t.canonical,
            typed: t.typed,
            sounds_like: t.sounds_like,
            keep_case: t.keep_case,
            force_risky: false,
        })
        .collect()
}

fn transcript(text: &str) -> Transcript {
    let mut words = Vec::new();
    let mut t = 0u64;
    let mut pos = 0usize;
    for w in text.split(' ') {
        if !w.is_empty() {
            words.push(WordToken {
                text: w.into(),
                byte_range: Some(pos as u32..(pos + w.len()) as u32),
                samples: Some(SampleIndex(t)..SampleIndex(t + 4_800)),
                confidence: Some(0.95),
                alternates: Default::default(),
                flags: Default::default(),
                speaker: None,
            });
        }
        t += 6_080;
        pos += w.len() + 1;
    }
    Transcript {
        text: text.to_string(),
        words,
        language: None,
        audio_end: SampleIndex(t),
        fallback_reason: None,
        stats: Default::default(),
    }
}

fn measure(name: &str, iters: usize, mut f: impl FnMut()) {
    for _ in 0..iters / 10 + 1 {
        f();
    }
    let mut samples: Vec<Duration> = (0..iters)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .collect();
    samples.sort();
    let p = |q: f64| samples[((samples.len() - 1) as f64 * q) as usize];
    println!(
        "{name:<22} p50 {:>8.1} µs   p95 {:>8.1} µs   ({iters} runs)",
        p(0.50).as_secs_f64() * 1e6,
        p(0.95).as_secs_f64() * 1e6
    );
}

fn main() {
    let common = CommonWords::shipped()
        .with(&["inset", "kite", "granola", "rune", "ruin", "glide"])
        .without(&["glado", "glido", "marky", "omarchy"]);
    let terms = lexicon();
    let (rules, _) = Rules::compile_with(&terms, &[], &common).unwrap();
    let cfg = CleanConfig::default();
    let mut scratch = Scratch::new();

    let dump =
        std::fs::read_to_string(dir().join("../../fixtures/cleanup/braindump_320w.txt")).unwrap();
    let dump = dump.trim_end();
    assert_eq!(dump.split_whitespace().count(), 320);
    let t320 = transcript(dump);
    for (name, style) in [
        ("clean/light_320w", Style::Light),
        ("clean/ait_320w", Style::AsIType),
    ] {
        let ci = CleanInput {
            transcript: &t320,
            style,
            target: Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: None,
        };
        let r = clean(&ci, &rules, &cfg, &mut scratch);
        eprintln!(
            "  {name}: path {:?}, {} applied, {} held, {} candidates",
            r.path,
            r.applied.len(),
            r.held_back.len(),
            r.report.candidates
        );
        measure(name, 2_000, || {
            black_box(clean(black_box(&ci), &rules, &cfg, &mut scratch));
        });
    }

    // Decorators that flip a negation, past the local check: G2 names one culprit per
    // round, so every chunk runs all loop candidates and then the fallback ladder.
    let flip = |find: &str, replace: &str| InjectedPatch {
        stage: Stage::S8Style,
        op: InjectOp::Replace {
            find: find.into(),
            replace: replace.into(),
        },
        class: PatchClass::Lexical,
        rule: RuleId::borrowed("test.inject"),
        bypass_local: true,
        list: None,
    };
    let worst = CleanConfig {
        inject: vec![
            flip("don't want", "do want"),
            flip("don't think", "do think"),
            flip("never lose", "always lose"),
            flip("not before", "before"),
            flip("never block", "always block"),
        ],
        ..CleanConfig::default()
    };
    let ci = CleanInput {
        transcript: &t320,
        style: Style::Light,
        target: Target::Standalone { single_line: false },
        screen_terms: &[],
        lists: None,
    };
    let r = clean(&ci, &rules, &worst, &mut scratch);
    eprintln!(
        "  clean/worst_holdback: path {:?}, {} applied, {} held, {} candidates",
        r.path,
        r.applied.len(),
        r.held_back.len(),
        r.report.candidates
    );
    measure("clean/worst_holdback", 1_000, || {
        black_box(clean(black_box(&ci), &rules, &worst, &mut scratch));
    });

    let sixty: String = dump.split(' ').take(60).collect::<Vec<_>>().join(" ");
    let t60 = transcript(&sixty);
    let ci = CleanInput {
        transcript: &t60,
        style: Style::Verbatim,
        target: Target::Standalone { single_line: false },
        screen_terms: &[],
        lists: None,
    };
    measure("clean/identity_60w", 5_000, || {
        black_box(clean(black_box(&ci), &rules, &cfg, &mut scratch));
    });

    // 500 terms × 4 spellings + 50 rules.
    let many: Vec<TermSpec> = (0..500u32)
        .map(|i| TermSpec {
            id: TermId(i + 1),
            canonical: format!("Term{i} Zq"),
            typed: Some(format!("term{i}zq")),
            sounds_like: (0..4).map(|k| format!("zz{i} spell{k}")).collect(),
            keep_case: false,
            force_risky: false,
        })
        .collect();
    let user: Vec<UserRuleSpec> = (0..50u32)
        .map(|i| UserRuleSpec {
            id: UserRuleId(i + 1),
            from: format!("qrule{i}"),
            to: format!("out{i}"),
        })
        .collect();
    measure("rules/compile_500", 50, || {
        black_box(Rules::compile_with(&many, &user, &common).unwrap());
    });
}
