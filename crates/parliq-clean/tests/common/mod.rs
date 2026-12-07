//! Shared fixture plumbing: the 07 §6.9.2 lexicon, pinned commonness, synthetic timings.
#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]

use parliq_clean::{CommonWords, Rules, TermSpec, UserRuleSpec};
use parliq_core::{SampleIndex, TermId, Transcript, UserRuleId, WordToken};
use std::collections::HashMap;
use std::path::PathBuf;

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
    #[serde(default)]
    force_risky: bool,
}

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn fixture(name: &str) -> String {
    let p = crate_dir().join("../../fixtures/cleanup").join(name);
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    s.strip_suffix('\n').unwrap_or(&s).to_string()
}

pub fn lexicon() -> Vec<TermSpec> {
    let text =
        std::fs::read_to_string(crate_dir().join("tests/lexicon.toml")).expect("lexicon.toml");
    let lex: Lexicon = toml::from_str(&text).expect("lexicon parses");
    lex.term
        .into_iter()
        .map(|t| TermSpec {
            id: TermId(t.id),
            canonical: t.canonical,
            typed: t.typed,
            sounds_like: t.sounds_like,
            keep_case: t.keep_case,
            force_risky: t.force_risky,
        })
        .collect()
}

/// The shipped list plus `inset kite granola rune ruin glide`, minus `glado glido marky
/// omarchy` (07 §6.9.1 pinned commonness).
pub fn pinned_common() -> CommonWords {
    CommonWords::shipped()
        .with(&["inset", "kite", "granola", "rune", "ruin", "glide"])
        .without(&["glado", "glido", "marky", "omarchy"])
}

pub fn rules(extra: &[(String, String)]) -> Rules {
    let user: Vec<UserRuleSpec> = extra
        .iter()
        .enumerate()
        .map(|(i, (f, t))| UserRuleSpec {
            id: UserRuleId(i as u32 + 1),
            from: f.clone(),
            to: t.clone(),
        })
        .collect();
    match Rules::compile_with(&lexicon(), &user, &pinned_common()) {
        Ok((r, _)) => r,
        Err(e) => panic!("rules failed to compile: {e:?}"),
    }
}

/// Synthetic timings (07 §6.9.1): 4 800 samples per word plus a 1 280-sample gap, extra
/// pause after named words, `byte_range` from the raw string.
pub fn transcript(
    input: &str,
    conf: Option<&HashMap<String, f32>>,
    no_conf: bool,
    pauses: &[(String, f64)],
    timings: bool,
    language: Option<String>,
) -> Transcript {
    let mut words = Vec::new();
    let mut t: u64 = 0;
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if (bytes[i] as char).is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !(bytes[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        let text = &input[start..i];
        let key = text.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        let c = if no_conf {
            None
        } else {
            Some(
                conf.and_then(|m| m.get(key).or_else(|| m.get(text)).copied())
                    .unwrap_or(0.95),
            )
        };
        let samples = timings.then(|| SampleIndex(t)..SampleIndex(t + 4_800));
        t += 4_800 + 1_280;
        if let Some((_, s)) = pauses.iter().find(|(w, _)| w == text || w == key) {
            t += (*s * 16_000.0) as u64;
        }
        words.push(WordToken {
            text: text.to_string(),
            byte_range: timings.then_some(start as u32..i as u32),
            samples,
            confidence: c,
            alternates: Default::default(),
            flags: Default::default(),
            speaker: None,
        });
    }
    Transcript {
        text: input.to_string(),
        words,
        language,
        audio_end: SampleIndex(t),
        fallback_reason: None,
        stats: Default::default(),
    }
}
