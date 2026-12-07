//! Table-driven runner for the cleanup-full suite (07 §6.9.3, `tests/cases.toml`).
//! Ported vectors credit their source (Hex `filler_words.rs`, Inlay `correction.ts`) in 07 §6.1.
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

mod common;

use parliq_clean::{
    CaretView, CleanConfig, CleanInput, InjectOp, InjectedPatch, Lists, Scratch, Style, Target,
    clean,
};
use parliq_core::text::{CleanPath, HeldBy, PatchClass, RuleId, Stage, SuggestionWhy};
use std::collections::{BTreeSet, HashMap};

#[derive(serde::Deserialize)]
struct File {
    case: Vec<Case>,
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    #[serde(default)]
    fast: bool,
    style: Option<String>,
    input: Option<String>,
    input_file: Option<String>,
    conf: Option<toml::Value>,
    #[serde(default)]
    pauses: Vec<(String, f64)>,
    target: Option<toml::Value>,
    timings: Option<String>,
    language: Option<String>,
    lists: Option<String>,
    #[serde(default)]
    rules: Vec<RuleRow>,
    #[serde(default)]
    inject: Vec<Inject>,
    expect: Option<String>,
    expect_file: Option<String>,
    #[serde(default)]
    applied: Vec<String>,
    held: Option<Vec<(String, String)>>,
    held_detail: Option<String>,
    path: Option<String>,
    #[serde(default)]
    heard_nothing: bool,
    lists_out: Option<u8>,
    chunks: Option<u16>,
    candidates: Option<u16>,
    #[serde(default)]
    suggestions: Vec<String>,
    fallbacks: Option<u32>,
    #[serde(default)]
    pipeline_bug: bool,
    render_with: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct RuleRow {
    from: String,
    to: String,
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Inject {
    stage: String,
    find: Option<String>,
    replace: Option<String>,
    op: Option<String>,
    #[serde(default)]
    respawn: bool,
    class: Option<String>,
    rule: Option<String>,
    #[serde(default)]
    bypass_local: bool,
    list: Option<u8>,
}

fn stage(s: &str) -> Stage {
    match s {
        "S2" => Stage::S2Command,
        "S3" => Stage::S3Filler,
        "S4" => Stage::S4Repair,
        "S5" => Stage::S5Dictionary,
        "S5L" => Stage::S5List,
        "S6" => Stage::S6Snap,
        "S7" => Stage::S7Number,
        "S8" => Stage::S8Style,
        "S9" => Stage::S9Join,
        other => panic!("unknown stage {other}"),
    }
}

fn class(s: Option<&str>) -> PatchClass {
    match s.unwrap_or("lexical") {
        "whitespace" => PatchClass::Whitespace,
        "orthographic" => PatchClass::Orthographic,
        "deletion" => PatchClass::Deletion,
        "lexical" => PatchClass::Lexical,
        "numeric" => PatchClass::Numeric,
        "structural" => PatchClass::Structural,
        other => panic!("unknown class {other}"),
    }
}

fn held_by(h: &HeldBy) -> String {
    match h {
        HeldBy::Protect(k) => format!("Protect({k:?})"),
        HeldBy::Guard(g) => g.short().to_string(),
        HeldBy::Refusal(_) => "Refusal".to_string(),
    }
}

fn path_name(p: CleanPath) -> &'static str {
    match p {
        CleanPath::Identity => "identity",
        CleanPath::Patched => "patched",
        CleanPath::SafeSet => "safe_set",
        CleanPath::Verbatim => "verbatim",
    }
}

fn load() -> Vec<Case> {
    let text =
        std::fs::read_to_string(common::crate_dir().join("tests/cases.toml")).expect("cases.toml");
    let f: File = toml::from_str(&text).unwrap_or_else(|e| panic!("cases.toml: {e}"));
    f.case
}

/// Runs one case; returns the list of mismatches.
fn run_case(c: &Case) -> Vec<String> {
    let mut errs = Vec::new();
    let input = match (&c.input, &c.input_file) {
        (Some(s), _) => s.clone(),
        (None, Some(f)) => common::fixture(f),
        _ => panic!("{}: no input", c.id),
    };
    let expect = match (&c.expect, &c.expect_file) {
        (Some(s), _) => s.clone(),
        (None, Some(f)) => common::fixture(f),
        _ => panic!("{}: no expect", c.id),
    };
    let (conf, no_conf) = match &c.conf {
        Some(toml::Value::String(s)) if s == "none" => (None, true),
        Some(toml::Value::Table(t)) => (
            Some(
                t.iter()
                    .map(|(k, v)| (k.clone(), v.as_float().unwrap_or(0.95) as f32))
                    .collect::<HashMap<_, _>>(),
            ),
            false,
        ),
        None => (None, false),
        Some(other) => panic!("{}: bad conf {other:?}", c.id),
    };
    let timings = c.timings.as_deref() != Some("none");
    let tr = common::transcript(
        &input,
        conf.as_ref(),
        no_conf,
        &c.pauses,
        timings,
        c.language.clone(),
    );
    let style = match c.style.as_deref().unwrap_or("light") {
        "light" => Style::Light,
        "ait" => Style::AsIType,
        "verbatim" => Style::Verbatim,
        other => panic!("{}: style {other}", c.id),
    };
    let (before, after, caret_single);
    let target = match &c.target {
        None => Target::Standalone { single_line: false },
        Some(toml::Value::String(s)) if s == "standalone" => {
            Target::Standalone { single_line: false }
        }
        Some(toml::Value::String(s)) if s == "standalone_single_line" => {
            Target::Standalone { single_line: true }
        }
        Some(toml::Value::Table(t)) => {
            before = t
                .get("before")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            after = t
                .get("after")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            caret_single = t
                .get("single_line")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Target::Caret(CaretView {
                before: &before,
                after: &after,
                single_line: caret_single,
            })
        }
        Some(other) => panic!("{}: bad target {other:?}", c.id),
    };
    let lists = c.lists.as_deref().map(|l| match l {
        "off" => Lists::Off,
        "labels" => Lists::Labels,
        "labels+commands" => Lists::LabelsCommands,
        other => panic!("{}: lists {other}", c.id),
    });
    let user_rules: Vec<(String, String)> = c
        .rules
        .iter()
        .map(|r| (r.from.clone(), r.to.clone()))
        .collect();
    let rules = common::rules(&user_rules);
    let mut cfg = CleanConfig::default();
    for inj in &c.inject {
        let op = match inj.op.as_deref() {
            Some("delete_word") => {
                assert!(inj.respawn, "{}: delete_word needs respawn", c.id);
                InjectOp::DeleteWordRespawn
            }
            None => InjectOp::Replace {
                find: inj.find.clone().unwrap_or_default(),
                replace: inj.replace.clone().unwrap_or_default(),
            },
            Some(other) => panic!("{}: op {other}", c.id),
        };
        cfg.inject.push(InjectedPatch {
            stage: stage(&inj.stage),
            op,
            class: class(inj.class.as_deref()),
            rule: RuleId::parse(inj.rule.clone().unwrap_or_else(|| "test.inject".into()))
                .expect("rule id"),
            bypass_local: inj.bypass_local,
            list: inj.list,
        });
    }
    let ci = CleanInput {
        transcript: &tr,
        style,
        target,
        screen_terms: &[],
        lists,
    };
    let mut scratch = Scratch::new();
    let res = clean(&ci, &rules, &cfg, &mut scratch);
    if res.text != expect {
        errs.push(format!(
            "text\n   got: {:?}\n  want: {:?}",
            res.text, expect
        ));
    }
    let want_path = c
        .path
        .as_deref()
        .unwrap_or(if c.held.is_some() || !c.applied.is_empty() {
            "patched"
        } else {
            ""
        });
    if !want_path.is_empty() && path_name(res.path) != want_path {
        errs.push(format!("path {} want {want_path}", path_name(res.path)));
    }
    if res.heard_nothing != c.heard_nothing {
        errs.push(format!("heard_nothing {}", res.heard_nothing));
    }
    // Every case asserts report.verified unless the path is Verbatim.
    if res.report.verified != (res.path != CleanPath::Verbatim) {
        errs.push(format!("verified {}", res.report.verified));
    }
    if c.pipeline_bug != res.report.pipeline_bug.is_some() {
        errs.push(format!("pipeline_bug {:?}", res.report.pipeline_bug));
    }
    // Applied: each listed rule fires at least as often as listed.
    let mut got: HashMap<&str, usize> = HashMap::new();
    for p in &res.applied {
        *got.entry(p.rule.as_str()).or_default() += 1;
    }
    let mut want: HashMap<&str, usize> = HashMap::new();
    for r in &c.applied {
        *want.entry(r.as_str()).or_default() += 1;
    }
    for (r, n) in &want {
        if got.get(r).copied().unwrap_or(0) < *n {
            errs.push(format!("applied: want {r} ×{n}, got {:?}", got));
        }
    }
    // Held: exact multiset, one entry per S5L list.
    let mut seen_lists = BTreeSet::new();
    let mut held: Vec<(String, String)> = res
        .held_back
        .iter()
        .filter(|h| h.patch.list_index().is_none_or(|l| seen_lists.insert(l)))
        .map(|h| (h.patch.rule.as_str().to_string(), held_by(&h.by)))
        .collect();
    held.sort();
    let mut want_held = c.held.clone().unwrap_or_default();
    want_held.sort();
    if held != want_held {
        errs.push(format!("held got {held:?} want {want_held:?}"));
    }
    if let Some(d) = &c.held_detail
        && !res.held_back.iter().any(|h| &*h.detail == d)
    {
        errs.push(format!(
            "held detail {d:?} missing: {:?}",
            res.held_back.iter().map(|h| &h.detail).collect::<Vec<_>>()
        ));
    }
    if let Some(l) = c.lists_out
        && res.report.lists != l
    {
        errs.push(format!("lists {} want {l}", res.report.lists));
    }
    if let Some(n) = c.chunks
        && res.report.chunks != n
    {
        errs.push(format!("chunks {} want {n}", res.report.chunks));
    }
    if let Some(n) = c.candidates
        && res.report.candidates != n
    {
        errs.push(format!("candidates {} want {n}", res.report.candidates));
    }
    if let Some(n) = c.fallbacks
        && res.counters.word_byte_range_fallback != n
    {
        errs.push(format!(
            "byte_range fallbacks {}",
            res.counters.word_byte_range_fallback
        ));
    }
    let sugg: Vec<&str> = res
        .suggestions
        .iter()
        .map(|s| match s.why {
            SuggestionWhy::RiskyNoConfidence => "RiskyNoConfidence",
            SuggestionWhy::SnapBelowGate { .. } => "SnapBelowGate",
        })
        .collect();
    for s in &c.suggestions {
        if !sugg.contains(&s.as_str()) {
            errs.push(format!("suggestion {s} missing: {sugg:?}"));
        }
    }
    // The returned text is exactly the render of `applied` (07 §6.0 output invariant).
    if res.path != CleanPath::Identity && res.path != CleanPath::Verbatim {
        let mut out = String::new();
        let mut pos = 0usize;
        for p in &res.applied {
            out.push_str(&res.source[pos..p.span.start as usize]);
            out.push_str(&p.replacement);
            pos = p.span.end as usize;
        }
        out.push_str(&res.source[pos..]);
        if out != res.text {
            errs.push("text is not the render of applied".into());
        }
    }
    if let Some(want) = &c.render_with {
        let ids: Vec<_> = res.held_back.iter().map(|h| h.patch.id).collect();
        match res.render_with(&ci, &rules, &cfg, &ids) {
            Ok(s) if &s == want => {}
            other => errs.push(format!("render_with {other:?} want {want:?}")),
        }
        // 02b `ResolveHeld` renders from the stored record, not the live result: the
        // same override must come out of the persisted `CleanRecord`.
        let record = res.to_record(&rules);
        match parliq_clean::render_record_with(&record, &ci, &rules, &cfg, &ids) {
            Ok(s) if &s == want => {}
            other => errs.push(format!("render_record_with {other:?} want {want:?}")),
        }
    }
    errs
}

// Protects every live 07 §6.9.3 case (cleanup-full) and the cleanup-fast membership.
#[test]
fn cleanup_full() {
    let cases = load();
    let mut failures = Vec::new();
    let only = std::env::var("CASE").ok();
    for c in &cases {
        if only.as_deref().is_some_and(|o| o != c.id) {
            continue;
        }
        let errs = run_case(c);
        if !errs.is_empty() {
            failures.push(format!("{}:\n  {}", c.id, errs.join("\n  ")));
        }
    }
    let base: BTreeSet<&str> = cases
        .iter()
        .map(|c| c.id.split('-').next().unwrap_or(&c.id))
        .collect();
    let fast = cases.iter().filter(|c| c.fast).count();
    if only.is_none() {
        assert_eq!(
            base.len(),
            154,
            "live case count (07 §6.9.3 + review 2026-11-28 + upstream lessons 2026-12-07)"
        );
        assert_eq!(fast, 55, "cleanup-fast size (07 §6.9.3)");
    }
    if !failures.is_empty() {
        panic!(
            "{} of {} cases failed:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
    }
}
