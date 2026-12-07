//! Property tests (07 §6.9.4, numbered 1–12 plus 9b).
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

mod common;

use parliq_clean::testing::{first_word_kept, negations, negations_out, numbers, src_prime};
use parliq_clean::{
    CleanConfig, CleanInput, CleanResult, InjectOp, InjectedPatch, Lists, Rules, Scratch, Style,
    Target, UserRuleSpec, clean,
};
use parliq_core::text::{CleanPath, PatchClass, RuleId, Stage};
use parliq_core::{Transcript, UserRuleId};
use proptest::prelude::*;
use proptest::sample::select;
use std::borrow::Cow;
use std::collections::BTreeSet;

fn tr(text: &str) -> Transcript {
    common::transcript(text, None, false, &[], true, None)
}

fn run<'a>(
    t: &'a Transcript,
    style: Style,
    target: Target<'a>,
    lists: Option<Lists>,
    rules: &Rules,
    cfg: &CleanConfig,
) -> CleanResult<'a> {
    let ci = CleanInput {
        transcript: t,
        style,
        target,
        screen_terms: &[],
        lists,
    };
    clean(&ci, rules, cfg, &mut Scratch::new())
}

fn standalone() -> Target<'static> {
    Target::Standalone { single_line: false }
}

fn render(res: &CleanResult) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    for p in &res.applied {
        out.push_str(&res.source[pos..p.span.start as usize]);
        out.push_str(&p.replacement);
        pos = p.span.end as usize;
    }
    out.push_str(&res.source[pos..]);
    out
}

// ── generators ──────────────────────────────────────────────────────────────────────

const PLAIN: &[&str] = &[
    "we", "should", "ship", "the", "bench", "today", "it", "is", "slow", "editor", "bubble",
    "fast", "keep", "cursor", "spool", "fence", "hotkey", "model", "takes", "release", "path",
    "review", "plan", "small", "check", "again", "later", "really", "maybe", "work", "app", "mini",
    "window", "text",
];
const SPICE: &[&str] = &[
    "um",
    "uh",
    "er",
    "not",
    "never",
    "don't",
    "can't",
    "no",
    "nothing",
    "twenty",
    "five",
    "three",
    "point",
    "two",
    "percent",
    "hundred",
    "a",
    "one",
    "42",
    "3.5",
    "I",
    "i",
    "you",
    "my",
    "only",
    "oh marky",
    "super whisper",
    "glido",
    "Hex",
    "nora vance",
    "sorry",
    "new line",
    "new paragraph",
    "Tuesday",
    "Thursday",
    "the the",
    "AGENTS.md",
    "Qwen3",
    "\"quoted words\"",
];
const PUNCT: &[&str] = &["", "", "", "", ",", ".", "?", "!", ";", ":"];

fn sentence() -> impl Strategy<Value = String> {
    prop::collection::vec(
        (
            prop_oneof![3 => select(PLAIN), 1 => select(SPICE)],
            select(PUNCT),
        ),
        2..14,
    )
    .prop_map(|ws| {
        let mut s = String::new();
        for (i, (w, p)) in ws.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(w);
            if i + 1 < ws.len() {
                s.push_str(p);
            }
        }
        s
    })
}

fn take() -> impl Strategy<Value = String> {
    prop::collection::vec((sentence(), select(&[".", "?", "", "!"][..])), 1..4).prop_map(|ss| {
        ss.iter()
            .map(|(s, e)| format!("{s}{e}"))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn style() -> impl Strategy<Value = Style> {
    select(&[Style::Light, Style::AsIType, Style::Verbatim][..])
}

fn target() -> impl Strategy<Value = Target<'static>> {
    select(
        &[
            Target::Standalone { single_line: false },
            Target::Standalone { single_line: true },
            Target::Continuation {
                previous: "and then",
                single_line: false,
            },
            Target::Continuation {
                previous: "Done.",
                single_line: false,
            },
        ][..],
    )
}

/// 0–4 random injected patches (any stage, class, `bypass_local`).
fn injections() -> impl Strategy<Value = Vec<InjectedPatch>> {
    let stage = select(
        &[
            Stage::S2Command,
            Stage::S3Filler,
            Stage::S4Repair,
            Stage::S5Dictionary,
            Stage::S5List,
            Stage::S6Snap,
            Stage::S7Number,
            Stage::S8Style,
            Stage::S9Join,
        ][..],
    );
    let class = select(
        &[
            PatchClass::Whitespace,
            PatchClass::Orthographic,
            PatchClass::Deletion,
            PatchClass::Lexical,
            PatchClass::Numeric,
            PatchClass::Structural,
        ][..],
    );
    let find = select(
        &[
            "the", "not", "we", "I", "um", "five", ", ", " ", ".", "slow", "don't", "\n",
        ][..],
    );
    let replace = select(&["", "qqq", "The", "50", "I qqq", "\n", " ", "never", "yes,"][..]);
    let one = (
        stage,
        class,
        find,
        replace,
        any::<bool>(),
        any::<bool>(),
        prop::option::of(0u8..2),
    )
        .prop_map(
            |(stage, class, find, replace, bypass, respawn, list)| InjectedPatch {
                stage,
                op: if respawn && stage == Stage::S8Style {
                    InjectOp::DeleteWordRespawn
                } else {
                    InjectOp::Replace {
                        find: find.into(),
                        replace: replace.into(),
                    }
                },
                class,
                rule: RuleId::parse("test.inject").unwrap(),
                bypass_local: bypass,
                list: if stage == Stage::S5List { list } else { None },
            },
        );
    prop::collection::vec(one, 0..=4)
}

fn rules_plain() -> Rules {
    common::rules(&[])
}

// ── properties ──────────────────────────────────────────────────────────────────────

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, max_global_rejects: 1_000_000, ..ProptestConfig::default() })]

    // Property 1: idempotence for Light and As I type, standalone.
    #[test]
    fn p01_idempotence(text in take(), ait in any::<bool>()) {
        let rules = rules_plain();
        let cfg = CleanConfig::default();
        let st = if ait { Style::AsIType } else { Style::Light };
        let t1 = tr(&text);
        let r1 = run(&t1, st, standalone(), None, &rules, &cfg);
        let t2 = tr(&r1.text);
        let r2 = run(&t2, st, standalone(), None, &rules, &cfg);
        prop_assert_eq!(&r2.text, &r1.text);
    }

    // Property 2: a Verbatim, standalone take returns `Cow::Borrowed`.
    #[test]
    fn p02_identity(text in take()) {
        let rules = rules_plain();
        let t = tr(&text);
        let r = run(&t, Style::Verbatim, standalone(), None, &rules, &CleanConfig::default());
        prop_assert!(matches!(r.text, Cow::Borrowed(_)));
        prop_assert_eq!(r.path, CleanPath::Identity);
    }

    // Property 3: no chaining; a → b and b → c turn `a` into `b`, never `c`.
    #[test]
    fn p03_no_chaining(a in "zq[a-z]{3,6}", b in "zx[a-z]{3,6}", c in "zv[a-z]{3,6}") {
        let user = [
            UserRuleSpec { id: UserRuleId(1), from: a.clone(), to: b.clone() },
            UserRuleSpec { id: UserRuleId(2), from: b.clone(), to: c.clone() },
        ];
        let (rules, _) = Rules::compile_with(&[], &user, &common::pinned_common()).unwrap();
        let text = format!("please send {a} to the team");
        let t = tr(&text);
        let r = run(&t, Style::Light, standalone(), None, &rules, &CleanConfig::default());
        let words: Vec<String> = r.text.split(|ch: char| !ch.is_alphanumeric()).map(str::to_lowercase).collect();
        prop_assert!(words.contains(&b), "{}", r.text);
        prop_assert!(!words.contains(&c), "{}", r.text);
    }

    // Property 4: filler fuzz; inserting ` um` / ` uh` (optionally with its own `,`) at word
    // boundaries doesn't change the Light output.
    #[test]
    fn p04_filler_fuzz(
        words in prop::collection::vec((select(PLAIN), select(&["", "", "", ","][..])), 3..12),
        ins in prop::collection::vec((any::<prop::sample::Index>(), select(&[" um", " uh", " um,", " uh,"][..])), 1..4),
    ) {
        let rules = rules_plain();
        let cfg = CleanConfig::default();
        let n = words.len();
        let build = |extra: &[(usize, &str)]| {
            let mut s = String::new();
            for (i, (w, p)) in words.iter().enumerate() {
                if i > 0 {
                    s.push(' ');
                }
                s.push_str(w);
                if i + 1 < n {
                    s.push_str(p);
                }
                for (k, f) in extra {
                    if *k == i && i + 1 < n {
                        // The filler goes after the word and its own punctuation.
                        s.push_str(f);
                    }
                }
            }
            s.push('.');
            s
        };
        // Clean sentences: no stutter already in the base.
        prop_assume!(words.windows(2).all(|w| w[0].0 != w[1].0));
        // Never after a word's own `,`: that is a preceding comma, which S3(a) may take with
        // the filler after a glue word (C03, C156).
        let extra: Vec<(usize, &str)> = ins
            .iter()
            .map(|(ix, f)| (ix.index(n), *f))
            .filter(|(k, _)| words[*k].1.is_empty())
            .collect();
        let base = build(&[]);
        let fuzzed = build(&extra);
        let t0 = tr(&base);
        let t1 = tr(&fuzzed);
        let r0 = run(&t0, Style::Light, standalone(), None, &rules, &cfg);
        let r1 = run(&t1, Style::Light, standalone(), None, &rules, &cfg);
        prop_assert_eq!(&r1.text, &r0.text, "fuzzed: {:?}", fuzzed);
    }

    // Property 5: negation invariance for any input, config and injections.
    #[test]
    fn p05_negations(text in take(), st in style(), tg in target(), inj in injections()) {
        let rules = rules_plain();
        let cfg = CleanConfig { inject: inj, ..CleanConfig::default() };
        let t = tr(&text);
        let r = run(&t, st, tg, None, &rules, &cfg);
        prop_assert_eq!(negations_out(&r), negations(&r.source), "{:?} -> {:?}", r.source, r.text);
    }

    // Property 6: number invariance (no typed repairs or list labels in the generator).
    #[test]
    fn p06_numbers(
        words in prop::collection::vec(prop_oneof![
            3 => select(PLAIN),
            2 => select(&["twenty", "five", "three", "point", "two", "percent", "hundred", "a", "and", "42", "3.5", "1,000", "forty", "million", "since"][..]),
        ], 2..14),
        st in style(),
        inj in injections(),
    ) {
        let rules = rules_plain();
        let cfg = CleanConfig { inject: inj, ..CleanConfig::default() };
        let text = words.join(" ");
        let t = tr(&text);
        let ci = CleanInput { transcript: &t, style: st, target: standalone(), screen_terms: &[], lists: None };
        let r = clean(&ci, &rules, &cfg, &mut Scratch::new());
        let sp = src_prime(&ci, &rules, &cfg, &r);
        prop_assert_eq!(numbers(&r.text), numbers(&sp), "{:?} (src′ {:?}) -> {:?}", r.source, sp, r.text);
    }

    // Property 7: render integrity; G0 never reports a render bug on generated inputs.
    #[test]
    fn p07_render_integrity(text in take(), st in style(), tg in target()) {
        let rules = rules_plain();
        let t = tr(&text);
        let r = run(&t, st, tg, None, &rules, &CleanConfig::default());
        // G7 trips also set `pipeline_bug` (07 §6.5 G7); property 7 is about render bugs.
        let render_bug = r.report.pipeline_bug.as_deref().is_some_and(|b| !b.starts_with("G7"));
        prop_assert!(!render_bug, "{:?}: {:?}", text, r.report.pipeline_bug);
        prop_assert_ne!(r.path, CleanPath::Verbatim);
    }

    // Property 8: a held patch never reaches the output; text is exactly the render of applied.
    #[test]
    fn p08_held_never_in_output(text in take(), st in style(), tg in target(), inj in injections()) {
        let rules = rules_plain();
        let cfg = CleanConfig { inject: inj, ..CleanConfig::default() };
        let t = tr(&text);
        let r = run(&t, st, tg, None, &rules, &cfg);
        prop_assert!(r.report.verified || r.path == CleanPath::Verbatim);
        if r.path != CleanPath::Verbatim && r.path != CleanPath::Identity {
            prop_assert_eq!(render(&r), r.text.to_string());
        }
        let applied: BTreeSet<_> = r.applied.iter().map(|p| (p.id, p.span.start, p.span.end, p.replacement.clone())).collect();
        for h in &r.held_back {
            prop_assert!(!applied.contains(&(h.patch.id, h.patch.span.start, h.patch.span.end, h.patch.replacement.clone())));
        }
    }

    // Property 9: no list without a trigger; enumerations, ordinals, counting, single labels.
    #[test]
    fn p09_no_list_without_trigger(
        items in prop::collection::vec(select(&["the fence", "the spool", "the hotkey", "sol", "gemini", "opus", "the bench"][..]), 2..7),
        joiner in select(&[", ", " and ", " ", ", and "][..]),
        lead in select(&["", "first ", "one, two, ", "number one ", "bullet ", "the three things are "][..]),
        st in style(),
        lists in select(&[Lists::Off, Lists::Labels, Lists::LabelsCommands][..]),
    ) {
        let rules = rules_plain();
        let text = format!("{lead}{}", items.join(joiner));
        let t = common::transcript(&text, None, false, &[("spool".into(), 0.8)], true, None);
        let r = run(&t, st, standalone(), Some(lists), &rules, &CleanConfig::default());
        prop_assert_eq!(r.report.lists, 0, "{:?} -> {:?}", text, r.text);
        prop_assert!(!r.text.lines().skip(1).any(|l| l.starts_with("- ") || l.starts_with("1. ")), "{:?}", r.text);
    }

    // Property 9b: command words without a boundary stay prose.
    #[test]
    fn p09b_command_words_stay_prose(
        before in select(&["", "please ", "summarize this. ", "write it up "][..]),
        cmd in select(&["bullet points", "numbered list", "bullet list", "bulleted list", "make a list", "as bullets", "as a numbered list"][..]),
        after in select(&[", no fluff", "; keep it short", " are fine", " for the review", ", then send it"][..]),
        label in select(&["", " number one priority is speed", " point one is that it works", " bullet points are fine"][..]),
        st in style(),
        lists in select(&[Lists::Off, Lists::Labels, Lists::LabelsCommands][..]),
    ) {
        let rules = rules_plain();
        let text = format!("{before}{cmd}{after}{label}");
        let t = tr(&text);
        let r = run(&t, st, standalone(), Some(lists), &rules, &CleanConfig::default());
        prop_assert_eq!(r.report.lists, 0, "{:?} -> {:?}", text, r.text);
    }

    // Property 10: the fallback keeps holds; a decorator vetoed in the loop stays out of the
    // safe set (forced with max_rounds = 0).
    #[test]
    fn p10_fallback_keeps_holds(text in take(), word in select(&["Xyzzy", "qqq"][..])) {
        let rules = rules_plain();
        let first = text.split_whitespace().next().unwrap_or("x").trim_matches(|c: char| !c.is_alphanumeric()).to_string();
        prop_assume!(first.chars().all(|c| c.is_ascii_alphabetic()) && first.len() >= 2);
        let cfg = CleanConfig {
            max_rounds: 0,
            inject: vec![InjectedPatch {
                stage: Stage::S8Style,
                op: InjectOp::Replace { find: first.clone(), replace: word.into() },
                class: PatchClass::Orthographic,
                rule: RuleId::parse("style.sentence_case").unwrap(),
                bypass_local: true,
                list: None,
            }],
            ..CleanConfig::default()
        };
        let t = tr(&text);
        let r = run(&t, Style::Light, standalone(), None, &rules, &cfg);
        prop_assert!(!r.text.contains(word), "{:?} -> {:?}", text, r.text);
    }

    // Property 11: the first content word survives, normal path and forced fallback rungs.
    #[test]
    fn p11_first_word_survives(
        prefix in select(&["", "um, ", "uh uh ", "the the ", "new paragraph ", "numbered list: ", "Hex, sorry, ", "Tuesday, sorry, "][..]),
        text in take(),
        rule_word in select(&["okay", "we", "the", "ship", "um"][..]),
        rule_to in select(&["", "qqq"][..]),
        rounds in 0u8..=3,
        inj in injections(),
        st in style(),
    ) {
        let user = vec![(rule_word.to_string(), rule_to.to_string())];
        let rules = common::rules(&user);
        let cfg = CleanConfig { max_rounds: rounds, inject: inj, ..CleanConfig::default() };
        let full = format!("{prefix}okay {text}");
        let t = tr(&full);
        let ci = CleanInput { transcript: &t, style: st, target: standalone(), screen_terms: &[], lists: None };
        let r = clean(&ci, &rules, &cfg, &mut Scratch::new());
        prop_assert!(first_word_kept(&ci, &rules, &cfg, &r), "{:?} -> {:?}", full, r.text);
    }

    // Property 12: lists are atomic; every patch of a list is applied or none is, and S5L
    // only edits inside the list.
    #[test]
    fn p12_lists_atomic(
        a in prop_oneof![
            Just("numbered list: fix the fence, bench parakeet, ship it".to_string()),
            Just("bullet points: rune for studio, gpui as the fallback".to_string()),
            Just("number one, the fence. number two, the spool.".to_string()),
            Just("things to check. number one the fence number two the spool number three the hud".to_string()),
            Just("bullet points. fix the fence. bench parakeet.".to_string()),
        ],
        tail in select(&["", " anyway the hud is slow.", " end list. the hud is slow.", " and i don't want it."][..]),
        inj in injections(),
        st in select(&[Style::Light, Style::AsIType][..]),
    ) {
        let rules = rules_plain();
        let cfg = CleanConfig { inject: inj, ..CleanConfig::default() };
        let text = format!("{a}{tail}");
        let t = tr(&text);
        let r = run(&t, st, standalone(), Some(Lists::LabelsCommands), &rules, &cfg);
        let mut idx: BTreeSet<u8> = r.applied.iter().filter_map(|p| p.list_index()).collect();
        idx.extend(r.held_back.iter().filter_map(|h| h.patch.list_index()));
        for l in idx {
            let applied = r.applied.iter().filter(|p| p.list_index() == Some(l)).count();
            let held = r.held_back.iter().filter(|h| h.patch.list_index() == Some(l)).count();
            prop_assert!(applied == 0 || held == 0, "list {} split: {} applied, {} held ({:?})", l, applied, held, r.text);
        }
        prop_assert!(r.report.verified || r.path == CleanPath::Verbatim);
    }
}
