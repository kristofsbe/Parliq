# 07 · Cleanup and meaning guards (`parliq-clean`)

Author: design sub-agent (Claude Opus 5.5), round E (fix round), 25 November 2026. Build-ready spec for the `parliq-clean` crate.

**Related docs:** [01-product.md](01-product.md) (F11, F12, F14; review responses for this doc are in 01 "Review responses") · [02-architecture.md](02-architecture.md) §"Core types" (`Transcript`, `WordToken`, `SampleIndex`; crate boundaries) · [02b-data-ipc.md](02b-data-ipc.md) (SQLite columns that persist `CleanRecord`, `held_overrides`, terms and rules) · [04-models-runtime.md](04-models-runtime.md) (confidences, `byte_range`, decoder biasing) · [05-streaming.md](05-streaming.md) §6.2 and §8 (stable preview text, confidence calibration) · [06-delivery.md](06-delivery.md) (`CaretContext`) · [09-labs.md](09-labs.md) (Cleanup A/B, `cleanup-fast` / `cleanup-full`) · [10-performance.md](10-performance.md) (owns the `clean.pipeline` budget) · [13-ui-design.md](13-ui-design.md) (how held-back edits are shown).

**Ownership.** This doc owns `Patch`, `HeldBack`, `CleanRecord` and the guard contract. Those value types live in `parliq-core::text`; 02 lists them and doesn't redefine them. Shared types (`Transcript`, `WordToken`, `SampleIndex`, `WordFlags`, `TermId`, `UserRuleId`) are owned by 02 §"Core types" and only *used* here; `parliq-core::text` re-exports them.

**Numbering.** Sections keep the A3 numbering (§6.0–§6.10) so existing cross-references such as "07 §6.2 protection map" and "07 §6.5 guards" in [09-labs.md](09-labs.md) still resolve.

**Status of numbers.** Thresholds marked **initial** are starting values; Labs › Cleanup A/B tunes them. Timing budgets are owned by [10-performance.md](10-performance.md); crate-local microbench targets in §6.9.5 are marked `[unverified]`.

---

## 6.0 Contract, thesis and changes from A3

### Contract

`parliq-clean` turns one finished `Transcript` into the text Parliq delivers. It's a pure Rust crate:
- no platform dependencies, no I/O, no threads, no allocation on the identity path;
- deterministic: the same input, rules and config always give byte-identical output;
- within the `clean.pipeline` budget owned by [10-performance.md](10-performance.md) §1.2 (320-word fixture, S0–S9 plus S5L and G0–G8, one M1 Pro P-core).

It may make text *look* nicer. It may never change *what was said*. When a proposed edit could change meaning, the edit is **held back** and the source words are kept. The user sees "kept as said", never "error".

**The output invariant.** The text `clean` returns is always the exact bytes of a candidate that passed every guard (§6.4), including the safe set (§6.4). Only on a renderer bug is it the source itself, with `report.verified = false` and the fact recorded. A held patch's bytes can never reach the returned text. Property test 8 (§6.9.4) checks this under random fault injection.

### Thesis (what Parliq does that Hex and Inlay don't)

1. **Guards check rule output, not only model output.** User rules (`for → 4`) and sounds-like spellings (`ruin → Rune`) can change meaning just as an LLM can. The guards protect users from their own rules.
2. **Edits are typed patches over source spans.** A guard failure holds back *the one offending patch* and keeps the rest. Hex and Inlay can only reject a whole rewrite.
3. **Provenance comes first, overlap heuristics second.** Every output token traces to a source token or to an applied patch whose rule may emit it. Survival and overlap ratios stay as a second line.
4. **Self-repair is narrow by default.** Typed-class repairs ("fourteen, sorry, thirty") are allowed. General phrase repair is a Lab. Hedges ("i mean", "like", "you know") are content.

### Changes from A3 §6 (this document wins)

| Area | A3 said | Now | Why |
|---|---|---|---|
| Crate API | `CleanResult` with a `patches: SmallVec<(Patch, PatchOutcome)>` | `CleanResult { applied: Vec<Patch>, held_back: Vec<HeldBack> }`, compiled `Rules`, free function `clean(input, rules, scratch)` | Shared vocabulary (draft §4) and the `Rules::compile` / `clean` boundary in [02-architecture.md](02-architecture.md) |
| Type home | Everything in `parliq-clean` | Persisted value types (`Patch`, `HeldBack`, `Stage`, ids) live in `parliq-core::text`. `parliq-clean` holds the pipeline. | 02 puts patch/guard metadata in core, so store, studio and Labs read history without linking the pipeline |
| Timing | Pauses in ms, timings "when the runtime gives them" | All timing in `SampleIndex` (16 kHz). Pause thresholds are given in samples, with ms in brackets. | Draft §4 vocabulary. 1 ms = 16 samples. |
| Steno | S1 computes the fence from audio energy | *Removed in R2:* no steno, no `DropFence`; S1 is reserved | User decision R2-2 |
| Caret | "2 chars before, 1 after" ad hoc | `parliq_core::CaretContext { before, after, single_line, .. }` from 06. A missing context means standalone text. | Matches 06 |
| Authority | `Rule / User / Verified` | `Rule / UserRule / Verified` (R2 removed `UserAct`, whose only producer was the steno tap) | A3 conflated user-authored rules (guarded) with live user acts. See §6.2. |
| Composition | Later stages "compose" with earlier patches through a `chain` field | No composition. S5 is style-aware and emits the final term form. S8/S9 never touch bytes an earlier patch covers. S8/S9 are recomputed after every hold-back round. | Removes a whole class of bugs. Holding back a filler re-derives capitalisation correctly. |
| Filler commas | `be, uh, really` → `be really` | `be, uh, really` → `be, really` (exact Hex behaviour) | Parliq never decides which comma was meaningful. Port Hex's tests verbatim. |
| ITN versions | Converts `Qwen three` after a name-like token | Only decimals (`three point five`) convert. A lone small integer after a name stays a word unless it's a vocabulary term. | "I told Ben one thing" must not become "Ben 1 thing" |
| ITN splits | "Unique parse" hand-waved | Exact rules: a number-word run that doesn't parse as **one** cardinal or year stays words. Ranges and approximations ("five to ten", "one or two") stay words. | Fixes `three thirty` → `three 30` |
| Risky spellings | Any spelling that is a common word | Only **single-word** spellings that are common words, plus user-marked ones | `super whisper` (two common words) must still fire |
| AIT acronyms | Lowercase everything | All-caps tokens of 2+ letters (`HUD`, `US`, `AX`) and PascalCase compounds (`AppKit`) keep their case | `US` → `us` changes meaning |
| AIT paragraphs | Spoken or ≥ 2.5 s pause | Spoken commands only | AIT targets are terminals and agent composers, where surprise newlines are risky |
| G4 exemptions | User rules exempt | `UserRule` authority exempt, in both directions (covers spellings such as `gpu i → GPUI`) | Consistent and explainable |
| G7 failure | Identity for the chunk | Safe set for the chunk, verified like any candidate, plus `pipeline_bug` | Same safety, nicer output |
| Test table | 40 cases | brain-dump style cases plus property tests; live totals in §6.9.3 (R2: steno cases removed, C90–C109 added; R2b: C110–C128 and property test 9b added) | Draft §5; round E added C78–C89 |

### Changes in round E (review fixes; this section wins over round C text)

| Area | Round C | Now | Review item |
|---|---|---|---|
| Hold-back loop | Could break and return the candidate computed before the last holds | One verified render per candidate. Only a candidate that passed is returned. The safe set is itself verified (§6.4). | R-sol #5, D17 |
| Authorised deletions | Trusted by rule id (`filler.*`, `dup.*`) | Re-validated from source tokens before they leave the guard baseline `src′` (§6.5) | R-sol #6 |
| Spoken commands in the baseline | Command words counted as content | Validated S2 command spans leave `src′` (§6.5) | R-sol #6 ("new paragraph") |
| G3(a) | Exact matches + S5/S6 patches, double-counting recased terms | Origin ledger, one entry per consumed source span | R-sol #6, D17 |
| G5(b) | Counted Structural patches | Per-patch newline deltas; only S2, S8 paragraph and authorised deletions may change newlines | R-sol #6, D17 |
| G5(c) | Checked command words; dup deletion trusted | Uses the corrected `src′`; unvalidated deletions stay in it | R-sol #6, D17 |
| G6 | All source quotes/code byte-for-byte | `src′` spans, with a per-span S5 whole-span exception | R-sol #6 |
| G8 equivalence | Any Lexical/Numeric patch | Only user-authored vocabulary/rules, same-term recase/typed form, S6 with phonetic evidence, S7 with number proof | R-sol #6 |
| `RuleId` | `&'static str` (can't deserialize) | `RuleId(Cow<'static, str>)`, validated | R-sol #5, R-gemini B3, D17 |
| Inputs | No language, no `cfg` in `render_with` | `Transcript.language` drives the stage set; `render_with` takes `cfg` | R-gemini B3, D17 |
| Canonicalisation | Missing 8 AIT contractions; "aligned" ambiguity | Full list; ambiguous stripped forms resolved by provenance (§6.5) | R-gemini B3, D17 |
| Core types | Restated `WordToken`/`Transcript` with `type SampleIndex = u64` | Read from 02 §"Core types"; `byte_range` mapped through S0's offset map, search only as fallback (§6.2.2) | R-opus B4, R-gemini B2, D1 |
| Shared ids (round F) | 07 also defined `TermId`, `UserRuleId` (and `DropFence`, removed in R2) | Defined once in 02 §"Core types"; `parliq-core::text` re-exports them (§6.2.5) | 02 ownership table |
| S0 special tokens | Stripped `<\|…\|>` anywhere | Adapters remove backend special tokens (04). S0 leaves literal text alone. | R-sol #6 |
| Steno result | HUD claimed "dropped" before final | *Removed in R2* with the steno tap | R-sol #12, D18, R2-2 |
| Fixtures | 77 cases | Every case re-verified; C20, C25, C55, C70, C72–C77 corrected; C78–C89 added | D17 |

---

## 6.1 What we adopted from Hex and Inlay

Both are MIT. Ported test vectors carry a header comment crediting the source file.

| Source | Behaviour | Parliq use |
|---|---|---|
| Hex `src/dictation/filler_words.rs` | English fillers `um umm uh uhh erm er ah`. Whole word, lowercase or first-letter-capitalised only (`ER`, `UM` survive). The filler's own trailing `,`/`…` goes with it; a sentence-start capital passes to the next word; line breaks are kept. | **S3 fillers, exact semantics.** Port Hex's unit tests. |
| Hex `src/dictation/spoken_formatting.rs` | "new line" / "new paragraph" matched anywhere on word boundaries | **S2, plus a clause-boundary and determiner block** (Hex fires on "add a new line to the file") |
| Hex `src/dictation/text_replacements.rs` | Longest match, then earliest, then rule order. Protection rules write back the original (`protecting()`). | **S5** selection order and self-protection of terms |
| Hex `src/dictation/vocabulary.rs` | Every term protects itself; spellings under 2 alphanumeric characters are ignored | **S5** and the compile-time checks in `Rules::compile` |
| Hex `src/dictation/style.rs`, `spacing.rs` | Polished and casual styles: spacing, sentence case, `i → I` | **S8** Light and As-I-type, **minus** contraction expansion |
| Hex `src/continuation.rs` | Join with a space and sentence-aware case while the input revision is unchanged | **S9** fallback context |
| Hex `src/dictation/apple_cleanup.rs` `rejection()`, `neutral_voice.rs` | Digits, negation counts, `PEOPLE` pronouns, reply openers, preamble, length window, protected quote/code/digit tokens | **G1, G2, G4, G6, G7** |
| Inlay `Server/src/domain/cleaner.ts` | Strip `<\|…\|>` tokens; silence-marker-only transcript → empty | **S0** |
| Inlay `Server/src/domain/dictionary.ts` `applyDictionary` | Case-folded, NFC, one alternation, longest first, grapheme offset map, no chaining | **S5** (via `aho-corasick` on folded text plus a byte offset map) |
| Inlay `Server/src/domain/correction.ts` | `negatives` (incl. "without"), `quantities`, contraction expansion; `preservationReason` (negation sequence **and position**, unsupported term, answer units); `isLocalizedRepair`; `verifyRepairs` cues and separators | **G2, G3, G5**, the S4 negation-variant refusal, and the S4 cue list |

---

## 6.2 Data model (Rust)

### 6.2.1 Crate layout and dependencies

```
crates/parliq-core/src/text.rs        # persisted value types (Patch, HeldBack, CleanRecord, PatchId, enums), serde; re-exports 02's TermId, UserRuleId
crates/parliq-clean/
  src/lib.rs          # pub fn clean, Rules, Scratch, CleanInput, CleanConfig
  src/tokenize.rs     # S0 tokenizer, code/link detection, sentence segmentation
  src/protect.rs      # protection map
  src/stages/{s2_command,s3_filler,s4_repair,s5_dict,s5l_list,s6_snap,s7_itn,s8_style,s9_join}.rs   # S1 reserved (R2)
  src/itn/{grammar,render,verbalise}.rs
  src/phonetic.rs     # Double Metaphone (own implementation, public algorithm)
  src/guards/{g0..g8}.rs, src/holdback.rs, src/align.rs
  src/wordlists/      # build.rs-generated sorted static tables (common20k, sets)
  tests/cases.toml    # §6.9 table, one entry per case
  tests/cases.rs      # table-driven runner
  tests/props.rs      # property tests (§6.9.4)
  benches/clean.rs    # criterion, 320-word fixture
```

Dependencies: `parliq-core`, `aho-corasick`, `unicode-normalization`, `unicode-segmentation`, `bitflags`. `serde` and `smallvec` come through `parliq-core`. Dev-only: `criterion`, `proptest`, `toml`. Nothing else. Case folding is per-`char` `to_lowercase()` plus `'’' → '\''`. Full Unicode case folding isn't needed for English v1; the folded-key function is one place to change if it ever is.

### 6.2.2 Input

**Shared types are not redefined here.** `parliq_core::{Transcript, WordToken, SampleIndex, WordFlags}` are owned by [02-architecture.md](02-architecture.md) §"Core types" (shape per D-resolutions item 1). `parliq_core::CaretContext` is owned by [06-delivery.md](06-delivery.md). `parliq-clean` reads only these fields:

| Field | Use in cleanup |
|---|---|
| `Transcript.text` | S0 input |
| `Transcript.words[i].text` | word alignment check and fallback search |
| `Transcript.words[i].byte_range: Option<Range<u32>>` | primary word alignment, in **raw** `Transcript.text` byte coordinates, mapped through S0 (below) |
| `Transcript.words[i].samples: Option<Range<SampleIndex>>` | S2/S4 pauses, S5L item boundaries, S8 paragraphs. `SampleIndex` is the 02 newtype; arithmetic uses `.0`. |
| `Transcript.words[i].confidence: Option<f32>` | `LOW_CONF` |
| `Transcript.language: Option<String>` | stage set (§6.10). `None` means `en`. |
| `CaretContext { before, after, single_line, .. }` | S9 join, S2 single-line replacement |

`alternates`, `flags`, `speaker`, `audio_end`, `fallback_reason` and `stats` are ignored by cleanup. (13's History `⚑` reads `WordFlags::DURATION_ANOMALY` and confidence directly.)

```rust
// parliq-clean
pub struct CleanInput<'a> {
    pub transcript: &'a parliq_core::Transcript,
    pub style: Style,
    pub target: Target<'a>,
    pub screen_terms: &'a [TermId],       // Labs › Words on screen; empty by default
    pub lists: Option<Lists>,             // `cleanup.lists` for this take; None = the style default (§S5L)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Style { Light, AsIType, Verbatim }

pub enum Target<'a> {
    /// Caret context read during speech (06 prepared delivery), or the editor's own text.
    /// Borrowed view of 06's `CaretContext` (before, after, single_line), so `parliq-clean`
    /// doesn't depend on delivery types.
    Caret(CaretView<'a>),
    /// Verified continuation: the previous Parliq insertion, same input revision (Hex continuation).
    Continuation { previous: &'a str, single_line: bool },
    /// No safe context: standalone text, no guessed leading space, no mid-sentence case.
    Standalone { single_line: bool },
}
```

**Word alignment (byte_range first, search as fallback).** S0 (§6.3) records an `OffsetMap` from raw `Transcript.text` bytes to `source` bytes:

```rust
pub(crate) struct OffsetMap { segs: Vec<Seg> }      // sorted by raw_start, contiguous, covers the raw text
pub(crate) struct Seg { raw: Range<u32>, src: Range<u32>, copied: bool }
// copied = true : bytes copied unchanged (src.len() == raw.len()); offsets map 1:1 inside the segment
// copied = false: an S0 edit (whitespace collapse, NFC recomposition, control removal, trim);
//                 any raw offset inside maps to src.start (for a range start) or src.end (for a range end)
```

S0 cuts segments at edit boundaries. NFC recomposition is cut at whole combining sequences, so a word boundary never lands inside a `copied = false` segment.

For each word, in order, with a monotone cursor `c` in source bytes:
1. **Mapped.** If `byte_range = Some(r)`, `r` lies on char boundaries of the raw text, and `map_start(r.start) ≥ c`, let `m = map_start(r.start)..map_end(r.end)`. Strip leading openers and trailing closers (the S0 peel sets) from both `source[m]` and `word.text`. Accept if the stripped strings are equal after NFC. Set `c = m.end`.
2. **Fallback search.** Otherwise search forward from `c` for the stripped `word.text`, case-sensitive, skipping only whitespace and punctuation. Count `clean.word_byte_range_fallback` when `byte_range` was present but rejected.
3. **Unaligned.** A word found by neither gets no timing. Count `clean.word_unaligned`; it isn't fatal.

The result is `WordTiming { bytes: Range<u32>, samples: Option<Range<SampleIndex>>, confidence: Option<f32> }` per aligned word, in source coordinates. Fixture C83 checks a `byte_range` mapped across an S0 whitespace collapse with zero fallbacks.

### 6.2.3 Rules (vocabulary + user replacement rules, compiled)

```rust
pub struct TermSpec {
    pub id: TermId,                    // u32, stable DB id
    pub canonical: String,             // "T3 Code"
    pub typed: Option<String>,         // "t3code": As-I-type form
    pub sounds_like: Vec<String>,      // ≤ 8, e.g. ["t three code", "tea three code"]
    pub keep_case: bool,               // emit exactly `canonical` in every style
    pub force_risky: bool,             // user marks a spelling set as risky
}
pub struct UserRuleSpec { pub id: UserRuleId, pub from: String, pub to: String } // whole-word, case-insensitive

pub struct Rules { /* aho-corasick automaton over folded keys, entry table, term table,
                      phonetic index, revision hash */ }

impl Rules {
    pub fn compile(terms: &[TermSpec], rules: &[UserRuleSpec])
        -> Result<(Rules, Vec<RulesWarning>), Vec<RulesError>>;
    /// Same, with an explicit common-word list (tests pin commonness; see §6.9.2).
    pub fn compile_with(terms: &[TermSpec], rules: &[UserRuleSpec], common: &CommonWords)
        -> Result<(Rules, Vec<RulesWarning>), Vec<RulesError>>;
    pub fn revision(&self) -> u64;     // stored in History with each take
}

pub enum RulesError {
    EmptyKey { owner: Owner },
    TooShort { owner: Owner, key: String },                   // < 2 alphanumeric chars (Hex)
    DuplicateKey { key: String, a: Owner, b: Owner },         // same folded key, different output
    SpellingIsAnotherTerm { key: String, spelling_of: TermId, term: TermId },
    TooMany { terms: usize },                                 // > 2 000 terms or > 8 spellings per term
}
pub enum RulesWarning {
    RiskySpelling { term: TermId, spelling: String },         // single common word, see S5
    ContainsNegation { owner: Owner, key: String },           // will always be held by protect/G2
    ContainsNumber { owner: Owner, key: String },             // G1 will hold if a number changes
    ChangesPronoun { owner: Owner, key: String },             // allowed (G4 exempts UserRule), shown
    ChangesQuantifier { owner: Owner, key: String },          // will always be held by protect
}
```

Compile rules:
- **Keys.** Each `sounds_like` spelling maps to its term. Each `canonical` and `typed` form maps to its own term as a **protection entry**. Each user rule's `from` maps to `to`.
- **Folding.** A key is folded with NFC, `to_lowercase`, `’ → '`, and runs of whitespace collapsed to one space. Punctuation stays, so `oh, marky` never matches `oh marky`.
- **Conflicts.** Two entries with the same folded key and different outputs are a `DuplicateKey` error, which also blocks Inlay-style chaining. A spelling whose key equals another term's canonical or typed key is `SpellingIsAnotherTerm`.
- **Runtime cost.** The automaton is built once per vocabulary revision, off the main thread. The agent swaps `Arc<Rules>` at take admission.

### 6.2.4 Tokens and the protection map (internal, computed in S0)

```rust
pub(crate) struct Token { span: Range<u32>, kind: TokKind, flags: TokFlags, word: Option<u16> /* index into timings */ }
pub(crate) enum TokKind { Word, Number, Code, Punct, Space, Newline }
bitflags! { pub(crate) struct TokFlags: u32 {
    const NEGATION; const QUANTIFIER; const PRONOUN; const SENTENCE_START; const ASR_CAPITAL;
    const LOW_CONF; const COMMON; const ACRONYM; const FILLER_FORM; const IN_QUOTE;
} }

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum ProtectedKind { Negation, Quantifier, Number, Term, Quote, Code, AsrProperNoun }
pub(crate) struct Protected { span: Range<u32>, kind: ProtectedKind, term: Option<TermId> }
```

**Ownership table.** A patch whose span intersects a protected span is allowed only if its stage and class appear in the row. Otherwise the local check (§6.4 step 1) holds it back with `HeldBy::Protect(kind)`. No stage may delete protected tokens on its own authority (R2 removed the steno tap, the only ground-truth deletion). S5L deletes only its own command, label, joiner and `end list` words. The one protected exception is the numeric word of a revalidated structural label (`number **two**` as the second label), listed in the `Number` row; numbers and every other protected span inside a list item are untouched.

| Protected kind | Detection (S0) | May be edited by |
|---|---|---|
| `Negation` | Token in NEG (§6.5 shared sets) or the bigram `no one` | S8 `Orthographic` only (case; apostrophe strip in AIT) |
| `Quantifier` | `only all every none some most few twice half quarter double` | S8 `Orthographic` (case) |
| `Number` | Digit token, or a number-word run the S7 grammar parses (any value, incl. < 10) | S7; S5 when its match **fully contains** the number span; S4 `Verified` deletion of the abandoned X; S5L `Verified` deletion of the numeric word inside a revalidated structural label whose value equals its ordinal position (never a number inside an item); S8/S9 `Orthographic` case-only edits (`one, two` → `One, two`, C117) |
| `Term` | Exact folded match of a canonical or typed form (protection entry) | S5 (recase, typed form); S4 `Verified` deletion of X; S8/S9 `Orthographic` case-only edits (sentence case on a lowercase common term) |
| `Quote` | Matched `"…"`, `“…”`, `` `…` `` opening at a word start and closing at a word end (Hex `quoted_spans`) | nobody |
| `Code` | `TokKind::Code` (§6.3 S0 rules) | S5 when its match **fully contains** the code token (`MBP M1` → `mbp-m1`, `T3 code` → `T3 Code`); S5 may also *emit* code-like output; S4 `Verified` deletion of X in the `Version` class (`Qwen3, sorry, Qwen4`, C89) |
| `AsrProperNoun` | `ASR_CAPITAL` and not `SENTENCE_START`, not `ACRONYM`, not a Term, not a `FILLER_FORM` (`So, Um, …`), not the pronoun `I` / `I'm` / `I've` / `I'll` / `I'd` | S5, S6 (to a term form); S8 AIT lowercase; S8/S9 `Orthographic` case-only edits; S4 `Verified` deletion of X |

Precedence when spans nest: `Quote` > `Term` > `Code` > `Number` > `AsrProperNoun` > `Negation`/`Quantifier`. The innermost-owner rule applies: a patch must be allowed by **every** protected span it touches.

### 6.2.5 Patch, HeldBack, CleanResult (persisted, `parliq-core::text`)

```rust
pub type SrcSpan = Range<u32>;          // byte range in CleanResult::source (S0 output)

// Defined in 02 §"Core types", re-exported here. 02b's `terms.id` / `user_rules.id` store the inner u32.
pub use parliq_core::{TermId, UserRuleId};

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)] pub struct PatchId(pub u16);   // index in emission order within one take

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
// Pipeline order. S1 is reserved (removed in R2); S5L runs between S5 and S6.
pub enum Stage { S2Command, S3Filler, S4Repair, S5Dictionary, S5List, S6Snap, S7Number, S8Style, S9Join }

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PatchClass {
    Whitespace,    // spaces only (S8 spacing, S9 join space)
    Orthographic,  // same word: case, apostrophe, terminal '.', term recase
    Deletion,      // removes tokens (filler, dup, repair-abandoned, list command/label/joiner, user rule to "")
    Lexical,       // different tokens (dictionary, snap, user rule)
    Numeric,       // spoken number -> digits (S7 only)
    Structural,    // line / paragraph breaks and list markers (S2, S5L, S8 paragraphs)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Authority {
    Rule,       // built-in rule
    UserRule,   // user-authored vocabulary spelling or replacement rule: guarded like Rule; G4-exempt
    Verified,   // an edit proven by a structural check (S4 typed repair, S5L explicit list)
}

/// "filler.um", "dict.sounds_like", "itn.cardinal", ... Built-in ids are `Cow::Borrowed` consts;
/// ids read back from SQLite JSON are owned. Deserialisation validates the grammar
/// `[a-z0-9_]+(\.[a-z0-9_]+)*`, ≤ 64 bytes, and rejects anything else with a serde error.
/// An id this build doesn't know (older/newer rows) is kept verbatim and shown raw in History.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(transparent)]
pub struct RuleId(pub Cow<'static, str>);
impl<'de> Deserialize<'de> for RuleId { /* String -> validate -> RuleId(Cow::Owned) */ }
pub mod rules { use super::*;
    pub const FILLER_UM: RuleId = RuleId(Cow::Borrowed("filler.um"));
    pub const LIST_BULLETS: RuleId = RuleId(Cow::Borrowed("list.explicit.bullets"));
    pub const LIST_NUMBERED: RuleId = RuleId(Cow::Borrowed("list.explicit.numbered"));
    /* … one const per built-in rule id used in this doc … */ }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Patch {
    pub id: PatchId,
    pub span: SrcSpan,                 // empty span = insertion point
    pub replacement: Box<str>,         // "" for a deletion
    pub stage: Stage,
    pub rule: RuleId,
    pub class: PatchClass,
    pub authority: Authority,
    pub reason: Reason,
    pub evidence: Option<Evidence>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reason {
    Command(Command),                         // NewLine | NewParagraph
    Filler, Stutter,
    Repair { abandoned: SrcSpan, cue: Box<str>, class: RepairClass },
    Term { term: TermId, via: TermVia },      // Spelling | Canonical | Typed | Snap
    UserRule { rule: UserRuleId },
    Number { value: Box<str>, kind: NumKind },// value as rendered, e.g. "2.5", "2024"
    List { list: u8, kind: ListKind, role: ListRole }, // ListKind: Bullets | Numbered; ListRole: Command | Label | Joiner | EndList | ItemEnd | LeadIn | Marker | ListEnd
    Style(StyleOp),                           // SentenceCase | PronounI | FinalPeriod | Lowercase | ApostropheStrip | DropFinalPeriod | Spacing | Paragraph
    Join(JoinOp),                             // LeadingSpace | TrailingSpace | FirstLetterCase
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Evidence {
    Confidence(f32),
    Phonetic { score: f32, phon: f32, orth: f32 },
    NumberProof { parsed: Box<str>, rendered: Box<str>, reparsed: Box<str>, verbalised: Box<str> },
    Pause { samples: u64 },
    ListProof { trigger: ListTrigger, mode: ListMode, items: u8 }, // ListTrigger: Command | Labels; ListMode: Comma | Sentence | Pause | Labels; items ≥ 2
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum GuardId { G0Provenance, G1Numbers, G2Negations, G3Names, G4Pronouns,
                   G5Structure, G6Verbatim, G7Answered, G8Survival }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HeldBy { Protect(ProtectedKind), Guard(GuardId), Refusal(RuleId) }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeldBack { pub patch: Patch, pub by: HeldBy, pub detail: Box<str> }

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum CleanPath {
    Identity,   // zero patches emitted (applied or held)
    Patched,    // a verified candidate (may include held patches)
    SafeSet,    // the verified safe set (§6.4 fallback)
    Verbatim,   // pipeline bug: plain source (see report)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Suggestion { pub span: SrcSpan, pub term: TermId, pub why: SuggestionWhy } // RiskyNoConfidence | SnapBelowGate { score }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GuardReport {
    pub candidates: u16,               // verified renders performed, summed over chunks (≤ 6 per chunk, §6.4)
    pub rounds: u8,
    pub chunks: u16,
    pub verified: bool,                // the returned text passed G0–G8 (false only on Verbatim)
    pub ran: [bool; 9], pub failed: [u16; 9],
    pub lists: u8,                     // S5L lists present in the returned text
    pub pipeline_bug: Option<Box<str>>,
    pub micros: u32,
}

/// The persisted, owned record (parliq-core::text). Store, Studio and Labs read this without
/// linking the pipeline. 02b maps it to `transcript_versions` JSON columns.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanRecord {
    pub source: String, pub text: String, pub path: CleanPath,
    pub applied: Vec<Patch>, pub held_back: Vec<HeldBack>, pub suggestions: Vec<Suggestion>,
    pub heard_nothing: bool,
    pub report: GuardReport, pub rules_revision: u64, pub language: Option<String>,
}
```

`ProtectedKind` (§6.2.4) also lives in `parliq-core::text`, because `HeldBy::Protect` persists it.

```rust
// parliq-clean (not persisted; borrows the input)
pub struct CleanResult<'a> {
    pub source: Cow<'a, str>,          // S0 output; patch spans index into this
    pub text: Cow<'a, str>,            // what gets delivered; Borrowed on the identity path
    pub path: CleanPath,
    pub applied: Vec<Patch>,           // sorted by span.start, non-overlapping; exactly what `text` renders
    pub held_back: Vec<HeldBack>,
    pub suggestions: Vec<Suggestion>,  // e.g. risky spelling with no confidence available
    pub heard_nothing: bool,           // S0 silence marker or empty after S0
    pub report: GuardReport,
}

impl CleanResult<'_> {
    /// `source` with `applied` plus the given held-back patches, re-rendered with S8/S9 recomputed
    /// under `cfg` and `input.target`. This is a **user override** (popover "apply", History), so
    /// guards G1–G8 are not re-run; G0 render integrity is, and a render bug returns Err.
    pub fn render_with(&self, input: &CleanInput, rules: &Rules, cfg: &CleanConfig,
                       extra: &[PatchId]) -> Result<String, RenderBug>;
    pub fn to_record(&self, rules: &Rules) -> CleanRecord;
}
```

**Authorised deletion.** A `Deletion` patch whose evidence the guard layer **re-validates from source tokens** (§6.5 "Validated evidence"): S4 `repair.typed` (`Verified`), S5L `list.explicit.*` command, label, joiner, `end list` and item-end deletions (`Verified`), S3 `filler.*` and `dup.*`. Validated authorised deletions, and validated S2 command spans, are removed from the guards' source side `src′`. A patch that claims one of these rules but fails validation stays an ordinary patch: its tokens remain in `src′`, so the guards judge it.

### 6.2.6 Entry point

```rust
pub struct CleanConfig {
    pub stages: StageSet,                // per-stage toggles (Settings › Cleanup); all on by default
    pub low_conf: f32,                   // 0.50 initial (05 §8 calibration)
    pub snap: SnapConfig,                // threshold 0.85, max 3 per 100 words (initial)
    pub paragraph: ParagraphConfig,      // Light: take ≥ 80 words, paragraph ≥ 45 words, pause ≥ 24 000 samples (1.5 s)
    pub survival_min: f32,               // 0.97
    pub chunk_graphemes: u32,            // 1 200
    pub align_cells_max: u32,            // 4 000 000
    pub max_rounds: u8,                  // 3 (§6.4)
    pub labs: LabsCleanConfig,           // phrase_repair (R3): false; stop_phrase: None
    #[cfg(any(test, feature = "fault-inject"))]
    pub inject: Vec<InjectedPatch>,      // test-only: simulate rule bugs (§6.9)
}

pub struct Scratch { /* token arena, patch vecs, alignment buffers; reused per take */ }

pub fn clean<'a>(input: &CleanInput<'a>, rules: &Rules, cfg: &CleanConfig, scratch: &mut Scratch)
    -> CleanResult<'a>;

/// Realtime preview for the HUD (RT on): S0, S3, S5 and S8 only, no guards, no report.
/// Display only. It runs on the session's existing stable-preview updates (05 §6.2); RT never
/// changes cadence. The delivered text always comes from `clean` on the finalized Transcript.
pub fn preview(input: &CleanInput<'_>, rules: &Rules, cfg: &CleanConfig, scratch: &mut Scratch, out: &mut String);
```

**Language.** `clean` derives `lang` from `input.transcript.language`: `None`, `en` or `en-*` select the English stage set (S0, S2–S9 and S5L). Any other language runs S0, S5, S8 spacing and S9 only (§6.10); S5L is English-only in v1. Every stage reads `lang` through `cfg`-independent logic, so the same input always selects the same stages.

`clean` runs on the agent's pipeline thread ([02-architecture.md](02-architecture.md)). Studio links the crate too, for the Vocabulary test field and History re-runs. `parliq-labs` links it for Cleanup A/B. Labs' `cleanup_style = off` ([09-labs.md](09-labs.md)) means "don't call `clean`"; it isn't a `Style` value and never reaches users.

---

## 6.3 Pipeline stages, in order

Every stage reads the **current view** and emits patches **in source coordinates**. The current view is the source plus the content patches applied so far. Stages S2–S7 (including S5L) are **content stages**. Their patches are fixed once emitted, apart from hold-back. S8 and S9 are **decorators**. They're recomputed from scratch over the surviving content patches in every hold-back round (§6.4).

**Overlap rule.** A stage never emits a patch whose span overlaps an existing patch. It skips that candidate. Candidates that intersect protected spans *are* emitted; the local check in §6.4 holds them back, so the user can see what was refused.

### S0 · Normalise and tokenize (not a patch stage)

1. **Unicode.** NFC. Remove C0/C1 controls except `\n` and `\t` (ASR never emits them; count `clean.control_removed`). **Backend special tokens (`<|…|>`, `<unk>`, timestamps) are removed by the adapter before it builds `Transcript.text`** ([04-models-runtime.md](04-models-runtime.md)). S0 doesn't strip them, so literal text like `` `<|endoftext|>` `` inside a quote or code survives. A leaked special token is counted as `clean.special_token_leak` for the adapter's tests.
2. **Silence markers.** If the trimmed text (case-insensitive) consists only of markers from `[BLANK_AUDIO] [NO_SPEECH] [MUSIC] [SILENCE] [INAUDIBLE] (silence) (music) ♪ <|nospeech|>`, return `heard_nothing = true`, `text = ""`. This whole-text check is the only marker handling. Hallucinated phrases ("thanks for watching") are the silence gate's job ([05-streaming.md](05-streaming.md) §7), not S0's.
3. **Whitespace.** `\r\n` → `\n`. Runs of horizontal whitespace → one space. Trim both ends.
4. **Source and offset map.** The result is `CleanResult::source`. If the text is byte-identical to `Transcript.text`, it's `Cow::Borrowed` and the `OffsetMap` is one copied segment. Otherwise each edit in steps 1–3 closes a `copied` segment and opens an edit segment (§6.2.2). S0 edits aren't patches. The raw ASR text is stored separately by `parliq-store`.
5. **Tokenize.** Split into chunks (maximal non-whitespace runs). For each chunk:
   - **Peel leading openers** `( [ { " “ ‘ '` and **trailing closers** `. , ; : ! ? … ) ] } " ” ’ '` as `Punct` tokens. A trailing `'` is kept on the word when the core ends in `s` (plural possessive `takes'`).
   - **Classify the core:**

     | Kind | Pattern (core) |
     |---|---|
     | `Code` URL | `^[a-z][a-z0-9+.-]*://\S+$` or `^www\.\S+$` |
     | `Code` email | `^[^@\s]+@[^@\s]+\.[A-Za-z]{2,}$` |
     | `Code` handle/tag | `^[@#][\p{L}\p{N}_-]+$` |
     | `Code` path | starts with `/`, `~/`, `./`, `../` and is ≥ 2 chars |
     | `Code` file name | `^[\p{L}\p{N}_-]+(\.[\p{L}\p{N}_-]+)*\.[A-Za-z][A-Za-z0-9]{0,7}$`, with every dot-separated segment ≥ 2 chars (so `e.g`, `i.e`, `U.S` are words) |
     | `Code` identifier | contains `_` between alphanumerics; or camelCase `^[a-z]+[A-Z][\p{L}\p{N}]*$` (`macOS`, `iPhone`); or PascalCase compound `^[A-Z][a-z]+[A-Z][\p{L}\p{N}]*$` (`AppKit`, `GitHub`); or contains `::`, `()`, `=>`; or a flag `^--?[a-z][\w-]*$` |
     | `Code` mixed alphanumeric | `^[\p{L}\p{N}][\p{L}\p{N}-]*$` with ≥ 1 letter **and** ≥ 1 digit (`mbp-m1`, `M1`, `t3code`, `Qwen3`, `4K`), **except** ordinals `^\d+(st\|nd\|rd\|th)$` and decades `^\d+s$`, which are `Number` |
     | `Number` | `^[+-]?[$€£]?\d{1,3}(,\d{3})+(\.\d+)?%?$`, `^[+-]?[$€£]?\d+(\.\d+)?%?$`, ordinals, decades |
     | otherwise | split into `Word` tokens `[\p{L}\p{M}\p{N}]+(?:['’]\p{L}+)*(?:-[\p{L}\p{N}]+)*` and `Punct` for the rest (`—`, `/`, `&`) |

   - **Flags:**
     - `ASR_CAPITAL`: the first letter is uppercase.
     - `ACRONYM`: ≥ 2 letters, all uppercase, no lowercase.
     - `SENTENCE_START`: first word of the take, after a sentence end, after `\n`, or the first word after a line-leading list marker (`1.`, `2)`, `-`, `*`, `•`). This is the *source* flag used by S0–S7 and the guards. S8 recomputes sentence starts on the current view (§S8).
     - `NEGATION`, `QUANTIFIER`, `PRONOUN`: membership in the §6.5 sets.
     - `COMMON`: folded word in the common-20k list (§6.10).
     - `LOW_CONF`: the aligned word confidence is `< cfg.low_conf`.
     - `FILLER_FORM`: one of the filler words in lowercase or first-letter-capital form.
6. **Sentence ends.** A sentence ends at `.`, `!`, `?` or `…` followed by whitespace or end of text, or at `\n`. A run of closers (`...`, `?!`) is one end. Exceptions: a `.` after the abbreviations `e.g. i.e. etc. vs. mr. mrs. ms. dr. st. approx. incl. a.m. p.m. u.s.` (case-insensitive; so `10 a.m., then lunch` is one sentence, and a sentence that really ends on `a.m.` simply runs on, as with `etc.`), a `.` inside a `Code` token, and the `.`/`)` of a line-leading list marker (`1. ship it` is one sentence). **Sentence count** (G7c) is the number of non-empty segments between ends; a trailing fragment without a terminal mark counts as one.
7. **Protection map.** Build it per §6.2.4.

### S1 · Reserved (removed in R2)

S1 was the steno-tap drop. The user dropped that feature (R2-2), so there's no S1 stage, no `DropFence` input and no `StenoOutcome`. The number stays reserved so S2–S9 and existing references keep their meaning. The Lab `stop phrase` ("scratch that") lives on as part of S4 R3 phrase repair (Lab, off), with `authority = Rule`, so it's guarded.

### S2 · Spoken commands

Phrases: `new paragraph` → `\n\n`, `new line` → `\n`. Class `Structural`, rules `cmd.new_paragraph` / `cmd.new_line`. Matching is case-insensitive on word tokens. **Filler tokens (`FILLER_FORM`) are skipped** when testing boundaries, so "uh, new paragraph" works.

The phrase fires only if **all** of these hold:
1. **Left boundary.** The previous non-filler token is start of take, a sentence end, `,`, `;`, `:` or `\n`, **or** there's a pause of ≥ 4 800 samples (300 ms) between the previous word's end and the phrase's first word.
2. **Right boundary.** The next non-filler token is end of take, punctuation from `. , ; : ! ?`, or `\n`, **or** there's a pause of ≥ 4 800 samples before the next word.
3. **No determiner.** The previous word isn't one of `a an the another this that each every one no any some my your our their his her its`. This blocks "add a new line".
4. **Not protected.** The phrase isn't inside a `Quote` or `Code` span.

Span and replacement:
- The span covers a preceding `,`/`;` if present (a preceding `.!?` stays), the space before the phrase, the phrase, its trailing `. , ; :`, and the following whitespace.
- The replacement is `\n` or `\n\n`. On a single-line target (`CaretContext.single_line`, or `Standalone { single_line: true }`) the replacement is `" "`. At the very start or end of the take it is `""` on every target. *Start* means nothing but whitespace, fillers (with their own `,`/`…`) and other command spans lies before the span; *end* means nothing but those and punctuation lies after it (`we, new line um.` → `we.`).
- Two commands in a row don't overlap: when the space before a phrase already belongs to the previous command's span, the span starts at the phrase.

### S3 · Fillers and stutters

**(a) Fillers** (Hex semantics). These seven words: `um umm uh uhh erm er ah`. Each is matched as a whole `Word` token, lowercase or first-letter-capitalised only, so `ER`, `UM`, `umbrella`, `ahead`, `error`, `uh-huh` and `Uhura` are untouched. Rule `filler.<word>`, `Deletion`, `authority = Rule`. The deletion span:
- At text or line start: the filler, its trailing `,` / `…` / `...`, and the following whitespace.
- Elsewhere: the whitespace before the filler, the filler, and its trailing `,` / `…` / `...`. The following whitespace stays.
- If the next non-space char after the span is a closer (`. , ; : ! ? ) ] ” …`), **or the span reaches the end of the text**, the span also covers a `,` immediately before the filler. This is Hex's `trim_end(out, [','])`, so "work, um." becomes "work." and "Well, um" becomes "Well".
- **Comma pair after a glue word** (Hex d9d0f26). If the filler has its own `,`, the `,` before it directly follows a closed-class word that can't end a clause (`FILLER_GLUE`: articles, determiners, prepositions, be/auxiliaries, modals), and the word after the span starts lowercase and isn't a clause starter (`CLAUSE_START`: subject pronouns, `and but or so yet then`, wh-words, `if because although though unless while`), the span also covers that leading `,`. So "to be, uh, really cheap" → "to be really cheap" and "on the, uh, third floor" → "on the third floor", while "If we need to, um, we can ship" keeps its comma.
- **Meant, not hesitated** (Inlay cf3e207). A filler-form word is left alone when it's `uh` before `oh`/`huh` ("uh oh", "uh huh"), when it directly follows `word`, `spell` or `literal` ("the word um"), or when it follows `say`/`type` and ends the sentence ("people pause and say uh."). The same test is part of `filler.<w>` validation.

A filler span never includes whitespace or a `,` that an earlier patch (an S2 command, an earlier filler or stutter) already owns; that part is simply left out of the span, and a filler whose preceding whitespace is owned takes the text-start form.

The sentence-start capital passes on automatically, because S8 capitalises sentence starts in Light. "Like", "you know", "I mean", "kind of", "so", "well", "basically" and "actually" are **never** fillers.

**(b) Function-word stutter.** An immediate repeat of the same token (case-insensitive) from the set `the a an i and we`, separated by nothing but whitespace, one `,` directly after the first copy, or closed-set fillers with their own `,`/`…`. The stage reads the current view, so `the um the bubble` is a stutter; (b) is evaluated before (a), and its deletion covers the filler. Rule `dup.<word>`, `Deletion`, `authority = Rule`.
- The span is the **later** occurrence plus the separator before it (R2c), so the **first origin survives**. "The the bubble" → "The bubble" keeps the first `The`; "I I I think" keeps the first `I`. Fixtures assert the surviving token's source offset for doubles and triples.
- Triples apply twice (each later copy is deleted).
- Never content words ("really really"), never `that that`, `had had`, `no no`. Prepositions, `is`, `it`, `my` and `you` were dropped from the set (Hex d5ba195) because they repeat in fluent speech: "pushed to to test", "turn it on on Monday", "what it is is", "I told you you were right", "my my" (C144–C146).
- Never if either token is protected.

### S4 · Self-repair

**R1** (steno) was removed in R2.

**R2 typed-class repair.** Matches the shape `X SEP_L CUE SEP_R? Y`.
- **CUE** (case-insensitive word sequence): one of `sorry`, `i mean`, `i meant`, `no wait`, `correction`, `or rather`.
- **SEP_L** (required): `,`, `—`, `–`, ` - `, or a pause of ≥ 3 200 samples (200 ms) between X's last word and CUE.
- **SEP_R** (optional): `,`, `—`, a pause, or nothing.
- **X** is the maximal run of 1–3 tokens ending right before SEP_L that forms one class item. **Y** is the maximal run of 1–3 tokens starting right after SEP_R that forms one class item.

| Class | X and Y must both be |
|---|---|
| `Number` | a digit token, a number-word run the S7 grammar parses as one value, or a quantity word (`half quarter double twice`) |
| `Weekday` | `monday … sunday`, `today tomorrow tonight yesterday` |
| `Month` | `january … december` |
| `DayPart` | `morning afternoon evening night noon midnight` |
| `Term` | a `Term` protected span, or a run that matches a sounds-like spelling in `Rules` (looked up here because S5 hasn't run yet) |
| `Version` | a `Number` with a decimal, or a mixed-alphanumeric `Code` token |

Outcomes, checked **in this order** (first match wins):
1. **Refuse silently** (no patch) when CUE is inside a `Quote`, or the tokens on both sides of CUE belong to different sentences.
2. **Negation difference** (Inlay `isLocalizedRepair`, third case). For n = 1, 2, 3: let Xₙ be the n tokens before SEP_L and Yₙ the n tokens after SEP_R (no class requirement). If Xₙ and Yₙ are word-equal after canonicalisation (§6.5) and removing `NOT`, and differ by a negation, emit the patch (span Xₙ start up to Yₙ start) **already held**, as `HeldBack { by: Refusal(repair.negation_diff) }`. Example: "can, sorry, can't" (n = 1). The source stays, and the user can apply it from the popover. Its `Reason::Repair` carries `class = NegationDiff`.
3. **First content word** (R2b). If step 4 would emit (same class, no pronoun in X) and X would start at the take's first content origin (§6.5 G0), emit the patch **already held** as `HeldBack { by: Refusal(repair.first_word) }`. Example: `Sol, sorry, Opus should review this.` at take start stays as said (C128); the user can apply it from the popover.
4. **Same class** (table above), and X contains no pronoun: emit one `Deletion` patch.
   - **Negation before X** (Hex b155394): if the token right before X is a word containing a negation, the patch is emitted **already held** as in step 2 (`Refusal(repair.negation_diff)`), because the `not` would land on Y: "Not Tuesday, sorry, Wednesday" must not become "Not Wednesday" (C151). G2 can't catch it since the negation survives. "is not on Tuesday, sorry, Wednesday" still applies (C152).
   - Span: X start up to Y start (it removes `X SEP CUE SEP`).
   - Fields: `rule = repair.typed`, `authority = Verified`, `reason = Repair { abandoned: X span, cue, class }`.
5. Otherwise (X or Y outside the table, classes differ, or X contains a pronoun): refuse silently.

**R3 phrase repair** (Lab `verbal_repair_r3`, off by default): "scratch that" (the former S1 `stop phrase` Lab) and general "I mean" clause replacement. `authority = Rule`, so it goes through the guards like any rule.

### S5 · Dictionary and user replacement rules

**One pass, leftmost-longest, no chaining.**

1. **Matching.** Run the `Rules` automaton over a **folded copy of `source`** (same folding as the keys) with a byte offset map back to `source`. Use an overlapping search (standard match kind) and collect every candidate.
2. **Filtering.** Keep only candidates that:
   - start and end on **word boundaries**: the char before and the char after aren't a letter, number, `_` or ZWJ;
   - don't overlap a patch from S2–S4. This is what stops S5 from bridging across a deleted filler: "oh, um, marky" stays "oh, marky";
   - aren't inside a `Quote` span and don't *partially* overlap a `Code` token. A match that fully contains a `Code` token is fine (`MBP M1`), and so is a `Term` span, since S5 owns it.
3. **Selection.** Greedily take the leftmost candidate, then the longest, without overlaps. Compile-time conflict checks guarantee there are no other ties.
4. **Possessives.** The boundary check makes `'s` carry over naturally: `glido's` → `Glaido's`. A plural `s` doesn't match in v1.
5. **Emission, by entry type and style:**

| Entry | Light | As I type | Verbatim |
|---|---|---|---|
| sounds-like → term | emit `canonical` (`Lexical`, `dict.sounds_like`) | emit `typed` or, if none, `canonical` lowercased (keep-case: `canonical`) | stage off |
| canonical/typed form (protection) | emit `canonical` **only if** the case differs **and** (term is multi-word **or** its folded canonical isn't `COMMON` **or** the source token is `ASR_CAPITAL`); `Orthographic`, `dict.recase`; else no patch | emit `typed` (or lowercased canonical; keep-case: `canonical`) if different; `Lexical` if it changes tokens (`T3 Code` → `t3code`), else `Orthographic` | stage off |
| user rule | emit `to` (`Lexical`, or `Deletion` if `to == ""`), `dict.user_rule` | same | stage off |

   - S5 and user-rule patches carry `authority = UserRule`. `dict.recase` carries `Rule`.
   - Case of a user rule's output: if the source match starts a sentence, S8 capitalises it later as usual.
6. **Risky spellings.** A spelling is risky when it's a **single word** in the common-20k list, or the term has `force_risky` set. A risky spelling applies only if **every** token of the match is `LOW_CONF`. If the transcript carries no confidences, a risky spelling never applies; it becomes a `Suggestion { why: RiskyNoConfidence }`.
7. **Engine hits.** If the decoder's acoustic rescoring already produced a term ([04-models-runtime.md](04-models-runtime.md)), the token simply matches as a canonical form here. Nothing special is needed.

### S5L · Explicit lists (`list.explicit.bullets`, `list.explicit.numbered`)

**Default: no lists.** Brain dumps enumerate things all the time ("watch out for the fence, the spool and the hotkey", "use sol, gemini and opus as subagents"). Those stay one sentence, with whatever commas the model put in. S5L formats a list **only when you clearly ask for one**, and when anything about the request is unclear it does nothing. It never inserts commas into prose. Commas in casual enumerations are only as good as the daily model's punctuation, which is why model selection has a punctuation floor ([04-models-runtime.md](04-models-runtime.md) manifest `punctuation`, [12-spikes.md](12-spikes.md) S2a/S2b). A pause-comma rule for unpunctuated enumerations is a Labs › Cleanup A/B candidate only ([09-labs.md](09-labs.md)); it isn't in the v1 pipeline.

The user's main targets are AI agents, and prompts often contain list words meant **for the agent** ("summarize the diff. bullet points, no fluff"). So triggers are narrow, and the agent-facing style defaults to labels only (see `cleanup.lists` below).

S5L runs after S5 (so terms inside items already have their final form) and before S6/S7 (so `number one` labels are consumed before ITN or snapping can see them) and S8 (so sentence case lands after the markers). It's English-only in v1. A single-line target (`CaretContext.single_line` or `Standalone { single_line: true }`) never gets a list: the candidate list is reported as a held `Refusal(list.single_line)` and the text stays as said.

**Setting `cleanup.lists`** (02b owns the key and storage; values `off | labels | labels+commands`). It's part of the output style, resolved per app at key-down like the style itself:

| Style | Default `cleanup.lists` | Effect |
|---|---|---|
| Light | `labels+commands` | trigger A and trigger B |
| As I type (agent and terminal targets) | `labels` | trigger B only; a spoken "bullet points" stays an instruction to the agent |
| Verbatim | `off` | never |

The user can override the value per style or per app. **Open for the user** ([15-decisions.md](15-decisions.md)): whether agent targets should also get commands.

**Clause start.** For S5L a *clause start* is: the start of the take, right after a sentence end (`.` `?` `!`), after `\n`, or after `:`. In a transcript with **no punctuation at all** (some Labs runtimes, C91), a pause of ≥ 9 600 samples (600 ms, **initial**) before the word also counts. Filler tokens (`FILLER_FORM`) are skipped when testing it, as in S2. A label (trigger B) has a wider clause start, defined there.

**Trigger A · a list command** (only when `cleanup.lists = labels+commands`). One of these folded noun phrases at a clause start, longest match first:

| Kind | Phrases |
|---|---|
| Bullets | `bullet point list`, `bulleted list`, `bullet points`, `bullet list` |
| Numbered | `numbered list` |

Imperative and "as …" forms (`make a list`, `make a numbered list`, `as bullets`, `as a list`, `as a numbered list`) are **not** commands: they're nearly always a request to the agent and stay prose (C108, C111, C112).

The phrase must be followed **immediately** by `:` or a sentence end (`.` `?` `!`), or by `\n`. A `,` or `;` doesn't qualify ("bullet points, no fluff" is an instruction, C110). In an unpunctuated transcript a pause of ≥ 9 600 samples also qualifies. Then exactly one **split mode** applies to the whole list, never mixed:
- **Comma mode.** If the command ends with `:` **and** the sentence directly after it has ≥ 2 items separated by the model's `,` or `;`, the list is that sentence only. Items are its comma/semicolon runs; the list ends at that sentence's end (C90, C95, C121).
- **Sentence mode.** Otherwise (the command ends with a sentence end, or the next sentence has no inner `,`/`;`), items are whole sentences, and commas stay inside an item (C123). The list runs until a spoken `end list` (the only terminator spelling) at a clause start directly after an item, an S2 `new paragraph`, or the end of the take.
- **Unpunctuated transcript.** Only when the transcript has no punctuation at all, items split at pauses of ≥ 9 600 samples (C91). In a punctuated transcript a pause never splits an item (C124).

A bare `and` never splits. A joiner `and` is dropped **only directly before the final label** in trigger B (`… and number three …`). In comma mode, a single `and` that opens the **final** comma item (`…, and ship it`) is also a joiner and is dropped (orchestrator, R2c). A final item that opens with `or` (or any other conjunction: `nor but yet`) means the items aren't a plain list, so the whole list is emitted held as `Refusal(list.alternatives)` and the text stays as said. Anywhere else `and` is an ordinary item word.

**Trigger B · in-order item labels** (when `cleanup.lists` is `labels` or `labels+commands`). At least **two** consecutive labels of one family, in strict order, longest match first:

| Family | Labels | Output |
|---|---|---|
| Number | `number one`, `number two`, … `number twenty` (or the model's `number 1`, `number 2`, …) | numbered |
| Point | `point one`, `point two`, … (or `point 1`, …) | numbered |
| Bullet | `bullet point`, `bullet point`, … or `bullet`, `bullet`, … (one form per list) | bullets |

Label constraints:
- **Every label sits at a clause start**: the start of the take, or after `.` `,` `;` `:` `?` `!` or `\n`, optionally followed by `and`. Exception: with **≥ 3** in-order labels only the **first** needs a clause start, **and only when no punctuation occurs between the first label and the end of the last item** (R2c), which keeps unpunctuated `number one … number two … number three …` working (C119) without catching punctuated prose (C129). In a fully unpunctuated transcript a ≥ 600 ms pause also counts.
- **A label is followed** by `,` `:` `.`, or by a pause of ≥ 3 200 samples (200 ms), or by a word **outside** the stop set `is are was were priority issue thing reason problem question option point points list lists`. So `number one priority is speed` (C99, C113), `point one is that …` (C114) and `bullet points are fine …` (C115) are never labels.
- Numbering starts at one and increases by exactly one. A gap, a repeat, a restart (C118) or a mixed family means no list. Each later label must follow at least one item word.
- Items run from one label to the next. The **last item ends at its first sentence end** (or at the end of the take). Text after it is prose and is separated by `ListEnd` (C122).

**Label words and protection.** S0 marks `one`, `two`, … as `Number` spans. S5L may delete **only the numeric word inside a revalidated structural label** whose value equals its ordinal position (`number **two**` as the second label). This is the one S5L exception in the `Number` ownership row (§6.2.4). Numbers inside items stay protected and are never consumed.

**Lead-in.** The lead-in is the sentence directly before the command or first label, in the same paragraph:
- if it ends with `,` or has no terminal mark, that `,` becomes `:` or a `:` is added (`Structural`, `role = LeadIn`);
- a `.` `?` or `!` the model wrote **stays** and no colon is added (C92, C125);
- an earlier, unrelated sentence is never touched;
- with no lead-in sentence there's no `LeadIn` patch, and the list still forms (C90).

**Never triggers** (each has a fixture in §6.9.3): ordinals (`first … second … third`, C98), bare counting (`one, two, three`, C117), plain enumerations (`x, y and z`, C96, C97), announced counts (`the three things to watch are …`, C116), a single label (C99, C109), out-of-order or restarted labels (C101, C118), labels followed by a stop word (C113–C115), a command followed by `,` or a word (C110), imperative or "as …" phrasings (C108, C111, C112), and any command when `cleanup.lists = labels`.

**Items.** Every item must contain at least one word token after the consumed words are removed, and there must be at least two items. Otherwise there's no list.

**Item content follows prose.** S5L changes **structure only**. Inside an item, every other stage acts exactly as it would on the same words in prose (S3 fillers, S4 typed repairs within the item, S5 terms, S6 snaps, S7 numbers, S8 case), and its own guards apply. G5(d) proves this by comparing each item with the prose rendering of the same span (§6.5 G5). Optional edits that would conflict with the list structure (an S2 `new line` inside a list, an S8 paragraph break inside a list, an S4 repair whose span crosses an item boundary) are suppressed inside a successful list. A repair crossing an item boundary means no list.

**Patches.** All patches of one list share `reason = List { list, kind, role }` with the same `list` index, carry `rule = list.explicit.bullets | list.explicit.numbered`, `authority = Verified` and `evidence = ListProof { trigger, mode, items }`:
- `Deletion` (`role = Command | Label | EndList`): the command phrase, each label, or the terminating `end list`, **each including the single boundary mark directly after it** (`:` `,` `.` `?` `!`, if present) and the adjoining horizontal whitespace (R2c);
- `Deletion` (`role = Joiner`): the joiner `and` directly before the final label (trigger B) or opening the final comma item (comma mode), **including the `,` directly before it** if present, and the adjoining whitespace;
- `Deletion` (`role = ItemEnd`): one trailing `,` or `;` or a single `.` at the end of an item that is followed by another item (a `?` or `!` stays). The last item's `.` is removed only when the take ends there (S8 then adds no final period), when `ListEnd` follows, or when an S2 `new paragraph` ends the list (C132);
- `Structural` (`role = LeadIn`): the lead-in's colon (see Lead-in);
- `Structural` (`role = Marker`): at each item start, the separator before the item is replaced by `\n- ` (bullets) or `\n<k>. ` (numbered, `k` = 1…n). The first item of a list at the very start of the take gets `- ` / `1. ` without the newline;
- `Structural` (`role = ListEnd`): when text follows the last item, the separator after it becomes `\n\n`, so the following prose starts its own paragraph (C121, C122).

**All or nothing.** A list is one unit. If the local check or any guard holds **any** patch of a list, the hold-back step holds every patch with the same `list` index (`HeldBy` of the first offending patch, detail `"list kept as said"`). There are no partial lists, and the source words stay exactly as said. This counts once toward "◆ N kept as said".

**Interaction with other stages.**
- S8 Light capitalises each item's first word (the "after a line-leading list marker" rule); As I type keeps it lowercase. S8's final period is **not** added when the take ends inside a list item, including the last item of a list candidate that was held or refused (C137: the user asked for a list, so the as-said text gets no period either). S8 paragraphs never split a list.
- S2 `new line` inside a list is refused (the list already owns the newlines); `new paragraph` ends a sentence-mode list.

**Examples (Light):**
- `numbered list: fix the hotkey, bench parakeet, and ship it` → `1. Fix the hotkey⏎2. Bench parakeet⏎3. Ship it` (C90, comma mode).
- `Things to check. Number one, the release fence. Number two, the spool, and number three, the hotkey.` → `Things to check.⏎1. The release fence⏎2. The spool⏎3. The hotkey` (C92).
- `numbered list: fix the fence, bench parakeet, ship it. anyway the hud is still slow, and i want it fixed.` → `1. Fix the fence⏎2. Bench parakeet⏎3. Ship it⏎⏎Anyway the hud is still slow, and I want it fixed.` (C121).
- `watch out for the release fence the spool and the hotkey` → unchanged apart from S8 (C96).
- `summarize the diff. bullet points, no fluff, max five.` → no list (C110).

### S6 · Phonetic snapping (fuzzy)

S6 proposes `Lexical` patches (`snap.phonetic`, `authority = Rule`) for spans of 1–3 word tokens that sound like a term but didn't match exactly. Steps run in this order: the gate first, for speed.

1. **Gate (all required):**
   - no token in the span is protected by a kind other than `AsrProperNoun` (S6 owns that one), and none is a negation, a number, a quantifier or a pronoun, or covered by an earlier patch;
   - **and** at least one of these holds:
     - any token in the span is `LOW_CONF`;
     - the target term is in `input.screen_terms`;
     - **no** token in the span is `COMMON` or an `ACRONYM` (an all-caps ASR spelling such as `GPU` is as settled as a common word; S2c, C139).
2. **Candidates.** Terms whose phonetic key's first consonant class matches the span's, and whose folded length is within ±40 % of the span's, from a prebuilt index in `Rules`.
3. **Score:** `score = 0.6·P + 0.4·O` (**initial** weights).
   - `P = 1 − lev(K_span, K_term) / max(|K_span|, |K_term|)`, where K is the concatenated primary Double Metaphone codes of each word, with no separators.
   - `O = 1 − lev(fold(span), fold(term)) / max(len)`, computed on letters only. A possessive `'s` is stripped before scoring and re-attached to the output.
4. **Accept** if `score ≥ 0.85` (**initial**), at most 3 snaps per 100 words (extra candidates are dropped lowest-score first), and the best term beats the second-best by ≥ 0.05. Evidence is `Phonetic { score, phon, orth }`.
5. **Near misses.** A candidate that scores ≥ 0.85 but fails only the gate's "and at least one" clause becomes a `Suggestion { why: SnapBelowGate }`. It's never applied.

Worked example: `Glado's` with confidence 0.41 against `Glaido`.
- `K("glado") = KLT`, `K("glaido") = KLT`, so P = 1.0.
- `O = 1 − 1/6 = 0.833`.
- score = 0.933 → snap → `Glaido's`.

### S7 · Numbers (ITN with proof)

**Grammar (spoken English cardinals).**
- Units: `zero one … nineteen`. Tens: `twenty … ninety`. A hyphenated tens-unit (`twenty-five`) counts as two words.
- `hundred`, optionally preceded by one unit or `a`. `and` is allowed only directly after `hundred` or `thousand`.
- Magnitudes `thousand million billion trillion`, each optionally preceded by a sub-thousand group or `a`.
- **Decimal:** `<cardinal> point <digit-word>+`, where a digit word is a unit 0–9 or `oh` (= 0).
- **Percent:** `<cardinal | decimal> (percent | per cent)`.
- **Year** (only right after a cue word `in since by from until till before after during of`, or a month name):
  - `(nineteen | twenty) (<tens-unit 10–99> | oh <unit>)` → 1900–2099;
  - `two thousand (and)? <unit|teen>` → 2000–2019.

A **number run** is a maximal run of words from the grammar's lexicon, with `and`, `a` and hyphens allowed inside.

**Rules:**
1. **One value or nothing.** A run is converted only if it parses as **exactly one** value of one kind. A run that would split into ≥ 2 numbers stays words. Examples: `three thirty`, `one two three four`, `twenty twenty four` without a year cue.
2. **Ranges and approximations stay words.** A run directly followed by `or`, `to`, `through` or `-` plus another number word stays words. So does a run directly preceded by `<number word> (or|to|through)`. Examples: `one or two`, `five to ten`, `a hundred and twenty one or two`.
2b. **Spoken ordinals stay words** (Hex 67507b8). A run whose last word is a tens word directly followed by a unit ordinal `first … ninth`, or a run whose trimmed trailing `and` is followed by one, stays words: "the twenty first of March", "our thirty fifth release", "two hundred and first" would otherwise come out as `20 first` (C148–C149). "a twenty second timeout" stays words too; "twenty seconds" still converts (C150).
3. **Small cardinals stay words** (value < 10), except inside decimals and percents. This also covers pronoun `one` ("no one", "the one", "one of").
4. **Bare magnitudes stay words.** `a hundred`, `one thousand`, `a million`, i.e. a magnitude word with only `a`/`one` before it and nothing after it in the run.
5. **Skipped spans.** Ordinals (`first`), fractions (`half`), times, negative numbers (`minus five`), anything inside `Quote`, `Code` or `Term`, and anything an S5 match covers.
6. **Digits already in the source are left alone.**
7. **Fillers inside a run** (S7 reads the current view). A closed-set filler that S3 deletes is transparent inside a number run, so `twenty um five` is one run. The S7 patch spans the whole run and absorbs the filler deletions inside it (`twenty um five` → `25`); G1 ignores fillers (§6.5).

**Rendering:**

| Kind | Example | Render |
|---|---|---|
| cardinal 10–9 999 | `twenty five`, `six hundred`, `two thousand five hundred` | `25`, `600`, `2500` (no grouping) |
| cardinal ≥ 10 000 | `twelve thousand` | `12,000` |
| ≥ 1 million | `two million`, `two point five million` | `2 million`, `2.5 million` (multiplier digits + word) |
| decimal | `five point five`, `three point one four`, `two point oh` | `5.5`, `3.14`, `2.0` |
| percent | `forty percent`, `five percent`, `two point five per cent` | `40%`, `5%`, `2.5%` |
| year | `twenty twenty four`, `nineteen ninety nine`, `twenty oh five` | `2024`, `1999`, `2005` |

**Proof (all four must pass, or the run stays words):**
1. **Parse** the run → value V (a decimal string with exact scale) and kind.
2. **Render** V → string R.
3. **Reparse** R with the *written* grammar (digits, `,` groups, `.`, `%`, ` million`) → V′. Require V′ = V.
4. **Verbalise** R back to canonical words W′, and canonicalise the source run to W. Canonicalisation lowercases, turns hyphens into spaces, drops `and`, maps a leading `a` to `one`, maps `oh` to `zero` after `point`, and maps `per cent` to `percent`. Years verbalise in pair style. Require W′ = W.

Patch fields: class `Numeric`, `rule = itn.cardinal | itn.decimal | itn.percent | itn.year | itn.magnitude`, `authority = Rule`, `evidence = NumberProof`.

### S8 · Style (decorator)

S8 never touches bytes covered by a content patch. It operates on surviving source tokens and inter-token spaces. **Sentence starts are recomputed on the current view** (source plus surviving content patches), using the S0 sentence-end rules. So in C04 `So, uh... the thing`, deleting `uh...` leaves `the` after a comma, and it isn't capitalised.

**Light (default):**
1. **Spacing.** Remove a space before `, . ; : ! ? …` and collapse double spaces left at patch seams. Only horizontal spaces, never `\n`. `Whitespace`, `style.spacing`.
2. **Sentence case.** Uppercase the first letter of every current-view sentence-start word: the first word of the view, the first word after a sentence end, after `\n`, and after a line-leading list marker (`1.`, `-`). Skip `Code` tokens (`iPhone`, `mbp-m1`) and keep-case terms. `Orthographic`, `style.sentence_case`. **The first word of the take** is handled here only for a `Standalone` target. With a `Caret` or `Continuation` target, S9 owns its case.
3. **Pronoun I.** Standalone `i` → `I`, and `i'm i've i'll i'd` → `I'm I've I'll I'd`. `style.pronoun_i`.
4. **Final period.** Add `.` at the end of the take if the last non-space char isn't one of `. ? ! : …`, the take has ≥ 3 words, and the last token isn't `Code` (a period after a URL or path breaks it). Insertion patch, `style.final_period`.
5. **Paragraphs.** Only for takes of ≥ 80 words. At a sentence boundary where the pause before the next sentence's first word is ≥ 24 000 samples (1.5 s) and the running paragraph is ≥ 45 words, replace the single space with `\n\n`. `Structural`, `style.paragraph`. Not on single-line targets.
6. **Never:** add or remove commas, change `?` or `!`, split or join sentences, expand or contract anything, or lowercase anything.

**As I type:**
1. Spacing, as in Light.
2. **Lowercase** every `Word` token, except tokens in `Quote` or `Code`, `ACRONYM` tokens (`HUD`, `US`, `AX`), and keep-case terms. Terms were already given their typed form by S5. `I` → `i`. `Orthographic`, `style.lowercase`.
3. **Strip apostrophes** only from this allowlist, and never inside `Quote` or `Code`: `don't doesn't didn't isn't aren't wasn't weren't haven't hasn't hadn't won't wouldn't can't couldn't shouldn't i'm i've you're you've we've they're they've you'll they'll that's what's there's it's let's`. **Keep** `we'll we're i'll i'd he'll she'll we'd he'd she'd`, because stripping them makes other words. Four stripped forms are also ordinary words (`cant wont its lets`); the guards resolve them by provenance (§6.5 Canonicalisation). `style.apostrophe_strip`.
4. **Drop the final `.`** if the take ends with exactly one `.`. Keep `?`, `!` and `…`. `style.drop_final_period`.
5. **Paragraphs:** spoken commands only, no pause rule.

**Verbatim:** S8 is off.

**One patch per token.** S8 emits at most one patch per token. When several ops apply to the same token (AIT `I'm` → `im` is lowercase plus apostrophe strip), they merge into one patch. Its `rule` is the first applicable op in this order: `apostrophe_strip`, `lowercase`, `sentence_case`, `pronoun_i`. Its `reason = Style(ops)` lists all of them (`StyleOp` is a bitflag set).

### S9 · Join with caret context (decorator)

Inputs come from `input.target`, in order of preference:
- `Caret(ctx)`: the last two chars of `ctx.before` and the first char of `ctx.after`;
- `Continuation { previous }`: its last two chars, and no "after";
- `Standalone`: nothing.

Rules:
1. **Leading space** (`Whitespace`, `join.space`) when the char before the caret is alphanumeric or one of `. , ; : ! ? ) ] ” '` (a closing quote). No leading space after whitespace, `\n`, an opener `( [ “ "`, or when there's no context.
2. **First-letter case** (`Orthographic`, `join.case`), Light and AIT only, `Caret` and `Continuation` targets only (for `Standalone`, S8 sentence case covers the first word):
   - Look back past openers and spaces to the previous non-space char.
   - If it's `. ! ?`, `\n`, or start of field (empty `before`), use the style's sentence case (Light uppercases, AIT lowercases).
   - Otherwise lowercase the first letter, **unless** the first word is protected (`Term`, `Code`, `AsrProperNoun`, `ACRONYM`, or `I`).
3. **Trailing space** (`Whitespace`) only when the char after the caret is alphanumeric.

Verbatim applies rules 1 and 3 only.

### Identity path

- If S2–S9 (including S5L) emit **zero** patches (applied or held), return `text = source` (`Cow::Borrowed` when S0 changed nothing) with `path = Identity`. No render, no guard run, no allocation.
- **Whitespace fast path.** If every applied patch is `Whitespace`, the candidate still gets its one verified render, but only G0 (provenance, which also catches two tokens merged into one) and G5 (newline policy, list markers) run. The other guards are skipped, because changing horizontal spaces between unchanged tokens can't change meaning.

---

## 6.4 Guard execution and the hold-back algorithm

**Rule zero: one verified render per candidate.** A *candidate* is a set of applied patches. `verify` renders it once, re-tokenizes the rendered bytes, and runs the guards on exactly those bytes. `clean` only ever returns bytes that came out of a `verify` call that passed, except for the explicit `Verbatim` bug path at the end. Nothing is rendered after verification, and a candidate is never patched up after it fails: it is discarded and a new candidate is built.

```text
fn guard_chunk(chunk) -> (bytes, applied, path):
    content = S2..S7 patches in chunk (incl. S5L)      // fixed once emitted
    held    = S4 refusals (already HeldBack)           // §6.3 S4 steps 2 and 3
    vetoed  = {}                                       // decorator (rule, span) pairs a guard rejected
    for round in 0..=cfg.max_rounds:                   // max_rounds = 3 → at most 4 candidates
        cand = build_candidate(content \ held, vetoed) // local check (step 1), then S8/S9 recomputed
        v    = verify(chunk, cand)                     // ONE render + G0..G8 on those bytes
        if v.pass:            return (v.bytes, cand, Patched)
        if v.g7 or v.render_bug: break                 // never partially apply after G7 / a render bug
        new = culprits(v, cand) \ (held ∪ vetoed)      // step 5
        if new.is_empty(): new = next_risk_class(cand) // step 5, escalation
        if new.is_empty(): break                       // nothing left that could be the cause
        new = close_lists(new, content)                // any S5L patch held → its whole list held
        add new to held (content) / vetoed (decorators)

    // Fallback ladder. Each rung is a candidate and is verified exactly like the loop's.
    // The fallback inherits held and vetoed: anything a guard already rejected stays out of every rung.
    // S5L lists never enter the fallback: a list is optional formatting, not a correction.
    // Every rung runs the full G0, including the first-content-word check.
    safe = build_candidate(validated S3 filler.* \ held,
                           decorators = {style.spacing, style.sentence_case, join.*} \ vetoed)
    v = verify(chunk, safe);   if v.pass: return (v.bytes, safe, SafeSet)
    v = verify(chunk, {});     if v.pass: return (v.bytes, {},   SafeSet)   // the source, rendered and verified
    // Only a renderer bug gets here: even rendering the source with no patches failed G0.
    report.pipeline_bug = …; report.verified = false
    return (source(chunk), {}, Verbatim)
```

1. **Local check** (inside `build_candidate`). Hold back any content patch whose span intersects a protected span that doesn't list its stage and class (§6.2.4), and veto any decorator that would. This catches most problems for free. Examples: a spelling containing `no`, a user rule rewriting `only`, S8 recasing `AGENTS.md`.
2. **Chunks.** Takes longer than `cfg.chunk_graphemes` (1 200) are split at a **legal** sentence end nearest to each multiple of 1 200. A boundary is legal only if no protected span, no emitted patch (content or decorator), no S2 command span and no S5L list (from its first patch to its last) crosses it. If the nearest end is illegal, try the next sentence end in either direction, up to ±600 graphemes. If none is legal, don't split there: the chunk grows, and if it then exceeds the alignment budget the chunk takes the fallback ladder. A chunk owns the trailing whitespace before the next chunk. The take's text is the **byte concatenation of the verified chunk outputs**. Chunks are independent: a boundary is always a sentence end, the final period lives in the last chunk, and S9 join only in the first. Each chunk is guarded on its own, so one bad span doesn't cost the whole take (Inlay I12). C80 checks a quote that straddles the 1 200-grapheme point.
3. **The comparison pair.**
   - `src′` = the chunk's source tokens minus the tokens inside **validated** authorised deletions and **validated** S2 command spans in the candidate (§6.5 "Validated evidence").
   - `out` = the rendered candidate, **re-tokenized with the S0 tokenizer**, so render bugs can't hide behind provenance.
   - Each output token carries an `Origin`:
     - `Copied(src_token)`;
     - `Emitted(patch)`;
     - `Mixed(patch)`, when a patch replaced part of a token, e.g. `glido's` → `Glaido's`.
4. **Guards.** Run G0–G8 (§6.5), or G0 and G5 only on the whitespace fast path (§6.3 "Identity path"). Each failure carries `src_evidence` (token ranges in `src′`) and/or `out_evidence` (token ranges in `out`). G8 and G5(c) report the unaligned `src′` words as `src_evidence`.
5. **Culprits.** The culprits are the applied patches whose span touches `src_evidence` or that emitted bytes in `out_evidence`.
   - **Risk order** is the escalation when no new culprit is found: S6 snaps → S4 repairs → S5L lists (whole lists) → S2 commands → S5 user rules → S5 sounds-like → S8 paragraphs → S7 numbers → S3 dups. Hold the whole next class present in the candidate per round. Test-only injected patches (`test.inject`) sort first.
   - A held patch's `HeldBy::Guard` is the **first guard, in G0–G8 order, whose failure names it** (so a deletion of the take's first content origin is held by G0 even when G5(c) also fails, C78, C81).
   - Held decorators go to `vetoed`, keyed by `(rule, span)`, so the recomputed S8/S9 don't re-emit them. Vetoed decorators are also reported in `held_back`.
   - **G7 wins.** Every guard runs on each candidate; if G7 fails, the chunk goes straight to the fallback ladder even when other guards also failed (C69, C82 also fail G0 and G4).
   - **Lists are atomic.** `close_lists` adds every patch that shares an S5L `list` index with a held patch, so a list is either fully applied or fully held (§6.3 S5L).
6. **Bound and fallback.** At most `max_rounds + 1` loop candidates plus two fallback candidates are verified per chunk, so `report.candidates ≤ 6`.
   - The **safe set** is validated S3 `filler.*` and the decorators `style.spacing`, `style.sentence_case` and `join.*` recomputed over that set. It is expected to pass (fillers aren't in `src′`, and these decorators don't change words), but it is **verified**, not assumed.
   - If the safe set fails, the next rung is the empty candidate: the source with no patches, still rendered and verified.
   - If even that fails, the renderer itself is broken: the chunk is emitted as source, `path = Verbatim`, `report.verified = false` and `report.pipeline_bug` is set. This is the only path that can return unverified bytes, and those bytes are the ASR's own.
   - Every emitted patch that isn't in the returned rung and wasn't already held is recorded in `held_back` with `HeldBy::Guard` of the guard that sent the chunk to the fallback (G7, or G0 for a render bug) and detail `kept as said` (C69, C82 hold `[test.inject, G7]`).
7. **Report.** Held-back patches go to `CleanResult.held_back`, each with its `HeldBy` and a one-line `detail` written for humans ("would add a number"). Labs counts hold-back per patch and per affected take (§6.6).
   - User-visible wording is always about keeping your words ("kept as said"), never "error" ([13-ui-design.md](13-ui-design.md) §2.6).

**Why this terminates and can't leak.** Each loop round either returns a verified candidate, breaks, or adds at least one new patch to `held ∪ vetoed`; there are finitely many patches and at most four rounds. A held patch is excluded from every later candidate by construction, and every returned candidate was verified on the exact bytes returned. C81 (failure at round three) and property test 8 check it.

**Compute budget.** G2 position, G5(c) and G8 need an alignment: token-level LCS by Myers diff on interned token ids, which costs O((N + M) · D) for D edits. The work is capped at `cfg.align_cells_max` (4 M). If a loop candidate would exceed the cap, the chunk skips to the fallback ladder; the safe set's D is tiny (deletions only), so its verification stays far under the cap. A chunk of ≤ 1 200 graphemes can't hit the cap. Every other guard is linear. Worst-case cost is the `clean/worst_holdback` bench (§6.9.5).

---

## 6.5 Guards: exact rules

### Shared definitions

- **Words.** Lowercased `Word` tokens after folding `’` → `'`. `Number` and `Code` tokens are compared byte-exact unless a guard says otherwise.
- **Provenance of an `out` token.** Its `Origin` (§6.4 step 3). For a token produced by an S8/S9 orthographic patch, the *source form* is the source token that patch rewrote. Ambiguous words below are resolved by provenance, never by guessing from context.
- **NEG** = `not no never none nothing nobody nowhere neither nor without`, the bigram `no one`, every `…n't` form, `cannot`, and these apostrophe-less forms: `dont doesnt didnt isnt arent wasnt werent havent hasnt hadnt wouldnt couldnt shouldnt aint`.
  - `cant` and `wont` are NEG **only** when their source form is `can't` / `won't` (an `out` token made by `style.apostrophe_strip`). A `cant` or `wont` that the ASR wrote is the ordinary word, on both sides.
- **Canonicalisation (G2, G4, G5c, G8).** Applied token by token to `src′` and `out`, producing a sequence of canonical words:

  | Group | Forms (apostrophe and stripped) | Canonical |
  |---|---|---|
  | Negatives | `don't`/`dont` · `doesn't`/`doesnt` · `didn't`/`didnt` · `isn't`/`isnt` · `aren't`/`arent` · `wasn't`/`wasnt` · `weren't`/`werent` · `haven't`/`havent` · `hasn't`/`hasnt` · `hadn't`/`hadnt` · `wouldn't`/`wouldnt` · `couldn't`/`couldnt` · `shouldn't`/`shouldnt` | `<base> NOT` (`do NOT`, `does NOT`, …) |
  | Negatives, irregular | `can't`/`cannot` · `won't` · `shan't` · `ain't`/`aint` | `can NOT` · `will NOT` · `shall NOT` · `ain NOT` (opaque base; both sides agree) |
  | Negatives, provenance only | `cant` (source form `can't`) · `wont` (source form `won't`) | `can NOT` · `will NOT` |
  | Pronoun + clitic | `i'm`/`im` · `i've`/`ive` · `you're`/`youre` · `you've`/`youve` · `we've`/`weve` · `they're`/`theyre` · `they've`/`theyve` · `you'll`/`youll` · `they'll`/`theyll` | `i am` · `i have` · `you are` · `you have` · `we have` · `they are` · `they have` · `you will` · `they will` |
  | Pronoun + clitic, kept in AIT | `we'll` · `we're` · `i'll` · `i'd` · `we'd` · `he'll` · `she'll` · `he'd` · `she'd` | `we will` · `we are` · `i will` · `i 'd` · `we 'd` · `he will` · `she will` · `he 'd` · `she 'd` (`'d` stays opaque: would/had is ambiguous, and both sides agree) |
  | `'s` contractions | `that's`/`thats` · `what's`/`whats` · `there's`/`theres` | `that is` · `what is` · `there is` |
  | `'s` contractions, provenance only | `its` (source form `it's`) · `lets` (source form `let's`) | `it is` · `let us` |
  | Apostrophe forms of the above | `it's` · `let's` | `it is` · `let us` |

  Every form `style.apostrophe_strip` can produce (§6.3 S8) has a row, so stripping never changes the canonical sequence. An `its` or `lets` the ASR wrote stays `its` / `lets`.
- **PRONOUNS (G4)** = `i me my mine myself you your yours yourself yourselves we us our ours ourselves`, counted after canonicalisation.
- **QUANT** (quantity words that aren't numbers) = `half quarter double twice first second third fourth fifth sixth seventh eighth ninth tenth percent`. A QUANT word consumed by an applied S7 patch with `NumberProof` (`forty percent` → `40%`) leaves the QUANT sequence; its meaning is carried by the number's kind.
- **Number extraction (G1).** The ordered sequence of `(value, kind)` from `Number` tokens (sign, currency, `,` groups, decimals, `%`) and from S7-grammar number runs (all values, including < 10). Closed-set fillers and their own `,`/`…` are ignored on both sides (they carry no number, and an S7 patch may absorb them, §S7 rule 7). Digits inside `Code` tokens (`M1`, `Qwen3`) aren't numbers; G6 protects them. Numbers inside `Term` spans and term-emitting patches are **masked on both sides**: term digits are name parts, guarded by G3.
- **Validated evidence** (what may leave `src′`). The guard layer re-derives these from source tokens and the input; it never trusts a patch's rule id alone:

  | Patch | Validated when |
  |---|---|
  | S3 `filler.<w>` | the span holds exactly one `FILLER_FORM` word token plus the punctuation/whitespace the S3 span rule allows |
  | S3 `dup.<w>` | the deleted token is in the dup set, the **previous** token is the same word (case-insensitive) in the **same sentence**, separated only by whitespace, one `,` after the first copy, or closed-set fillers with their own `,`/`…`, neither is protected, and the first copy survives (R2c) |
  | S4 `repair.typed` (`Verified`) | X and Y re-classify to the same class per the S4 table, lie in one sentence, X has no pronoun, and CUE is in the cue list |
  | S2 `cmd.*` | the S2 boundary, determiner and protection conditions re-check on the source; only the command span leaves `src′` |
  | S5L `list.explicit.*` (`Verified`) | the trigger re-derives from source tokens and timings per §6.3 S5L under the take's `cleanup.lists` value (a noun command at a clause start followed by `:`, a sentence end or `\n`; or ≥ 2 in-order labels of one family, each at a clause start except as allowed for ≥ 3 labels in an unpunctuated span, each followed by punctuation, a ≥ 200 ms pause or a non-stop-set word); the split mode re-derives identically; each deleted span holds exactly a command phrase, one label (its numeric word equal to its ordinal), or one terminating `end list`, each plus **at most one boundary mark directly after it** (`:` `,` `.` `?` `!`); or one joiner `and` directly before the final label plus **at most one `,` directly before it**; or one item-end `,`/`;`/`.`; always plus adjoining whitespace (R2c); there are ≥ 2 items, each with ≥ 1 word; the target isn't single-line. Only the deleted command/label/joiner/`end list`/item-end tokens leave `src′` |

  A patch that fails validation stays in the candidate as an ordinary patch: its source tokens stay in `src′`, so G1–G8 judge it like any other edit (C78).
- **Equivalence (G5c, G8).** An applied patch whose source run and output run count as the same words. Granted only for:
  - S5 patches from **user-authored** vocabulary spellings and user rules (`authority = UserRule`), except rules whose `to` is empty (those are deletions);
  - `dict.recase` and S5 typed-form patches (same term, different form);
  - S6 snaps that carry `Phonetic` evidence passing §6.3 S6;
  - S7 patches that carry a passing `NumberProof`.

  Any other Lexical or Numeric patch (a Labs rule, an injected test patch) gets no equivalence: its source words count as removed and its output words as new.

### G0 · Provenance

- **Rule.** Every `out` token's origin must be valid:
  - `Copied(t)`: the bytes equal source token `t`, apart from changes made by an S8/S9 orthographic patch on that token.
  - `Emitted(p)` / `Mixed(p)`: the token must be something stage `p.stage` is allowed to emit:

    | Stage | May emit |
    |---|---|
    | S3, S4 | nothing |
    | S2 | `\n`, `\n\n`, one space or empty text, exactly as required by the validated S2 command and destination |
    | S5 | its entry's configured output |
    | S5L | for a validated list only: `:` (lead-in), `\n- ` or `\n<k>. ` markers with `k` = 1…n in order (no `\n` for an item at the start of the take), and one `\n\n` (`ListEnd`) after the last item when text follows |
    | S6 | the term's form |
    | S7 | the rendered number |
    | S8 | the same word with different case or no apostrophe, a terminal `.`, `\n`, spaces |
    | S9 | spaces, or the same word with a first-letter case change |

  - Any `out` token whose bytes don't map to an origin at all is a **render bug**.
  - S5, S6 and S7 are judged on the patch's whole replacement: exactly its entry's configured output (a user rule's `to` may carry sentence case on its first letter), the term's form, or the proof's rendered number. Injected content patches at S5–S7 simulate wrong entry outputs and are judged by G1–G8 only (C71, C72).
  - A `Whitespace`-class patch must have whitespace on both sides: its source span and its replacement. Otherwise it fails G0, because the whitespace fast path would skip G1–G8 for what is really a word edit.
  - Patch bytes glued onto a source token the patch doesn't touch (`not` + an inserted `I` → `notI`) fail G0 with that patch as the culprit; two source tokens merged without any patch bytes are a render bug.
- **First content word survives (R2 hard rule, R2b definition).** The protected token is the take's **first content origin**, in chunk 0 only. Find it in the source by skipping, in order and repeatedly:
  - leading closed-set fillers (`um umm uh uhh erm er ah`) that a validated S3 `filler.*` patch deletes;
  - a stutter: S3 `dup.*` deletes the **later** copies, so the protected origin is the **first** copy of a leading duplicate (its source offset is asserted in C135);
  - a validated structural instruction: an S2 command span, or S5L command and label words (including `numbered list` at take start, C106).

  The first `Word`, `Number` or `Code` token left is the first content origin. It must have an `out` token whose origin is that token (`Copied`, or rewritten in place by an S5/S6/S7/S8/S9 patch). **Nothing may delete it**, including an S4 `repair.typed` whose abandoned X would start at it: at take start that repair is held with `Refusal(repair.first_word)`. A leading filler can't mask a deletion: the check runs on the first content origin, not on token 0 (C127). Anything that removes it (a user rule to `""`, a Labs rule, an injected patch, a render seam, a repair) fails, with detail `would drop your first word`. `so`, `okay`, `ok`, `like`, `well`, `yeah`, `right` and `alright` are never fillers, so they always survive at the start of a take (C102–C105). The same check runs on the normal path, on every fallback rung (§6.4) and in property test 11.
- **Fail.** Hold the emitting patch. A render bug (bytes with no origin, or two source tokens merged into one `out` token) sends the chunk to the fallback ladder (§6.4) and sets `pipeline_bug`.
- ✓ `um so oh marky is fast` → `So Omarchy is fast.` (`Omarchy` emitted by S5 for term #Omarchy)
- ✗ An injected S8 bug emits `the` before `bench`. S8 may not emit new words, so it's held.

### G1 · Numbers

- **Rule.** `numbers(src′) == numbers(out)` as ordered `(value, kind)` sequences, with term masking. QUANT words form equal ordered sequences, minus QUANT words consumed by a proven S7 patch (`forty percent` → `40%`, C37).
- **Evidence:** the first differing element on each side.
- ✓ `twenty five takes` → `25 takes`
- ✓ `fourteen, sorry, thirty days` → `30 days` (`fourteen` is inside a `Verified` deletion, so it's not in `src′`)
- ✓ `sole six point two high` → `Sol 6.2 high` (masked on both sides as a term)
- ✗ User rule `for → 4`: `wait for the model` → `wait 4 the model` adds a number, so the rule's patch is held.
- ✗ Injected `fifteen` → `50`: value changed, held. (S7's proof can't produce this; the injection simulates a bug.)
- ✗ `42, not 24` → `24`: no verified repair, so 42 disappears from `out`. Held.

### G2 · Negations

- **Rule.**
  - (a) The ordered sequence of canonical negations in `src′` equals the one in `out`.
  - (b) **Position** (Inlay `preservationReason`). Align the non-negation canonical words of `src′` and `out` (LCS). For each negation in `src′`, find its nearest aligned non-negation neighbours on the left and right. The corresponding output negation must lie strictly between their images in `out`.
  - (c) No negation token may lie inside a `Deletion` patch (R2 removed the only exception, the steno tap).
  - No "no wait" exemption: Parliq doesn't delete it by default, so it's just a kept `no`.
- No exemptions for `UserRule`.
- ✓ AIT `I don't want Metal.` → `i dont want metal` (`do NOT` = `do NOT`, same position)
- ✓ `Um, not yet.` → `Not yet.`
- ✗ Spelling `no decks → Nodex`: `Don't use no decks for this.` would drop a `no`. The local check (Negation protected) holds it first; G2 would catch it otherwise.
- ✗ Lab R3 turns `we can, sorry, can't ship` into `we can ship`. The sequence changed, so it's held.
- ✗ Injected reorder `not only Hex but Inlay` → `only Hex but not Inlay`. The count is equal but (b) fails, so it's held.

### G3 · Names and vocabulary

- **Origin ledger.** Built per candidate, one entry per consumed source span:
  1. For each exact canonical/typed term occurrence in `src′` (a `Term` protected span outside validated deletions), add `(term, span)`.
  2. For each applied S5/S6 patch that emits a term form, remove every ledger entry whose span lies inside the patch's span, then add one entry `(emitted term, patch.span)`.

  So a recase or typed-form patch over an existing term (`T3 code` → `T3 Code`, `T3 Code` → `t3code`) replaces that occurrence's entry instead of adding a second one. `required[term]` is the number of ledger entries for the term.
- **Rule.**
  - (a) **No term lost.** For every term, `count(out, term) ≥ required[term]`, where `count(out, term)` counts `out` occurrences of the term's canonical or typed form (folded, per the S5 key folding).
  - (b) **No unsupported term** (Inlay). Every term occurrence in `out` has origin `Copied` from a term span, or `Emitted`/`Mixed` by an applied S5/S6 patch for that term.
  - (c) **ASR proper nouns survive** with the same letters. Exceptions: an `AsrProperNoun` span consumed by an applied S5/S6 term patch (then (a), (b) and (d) govern it), and lowercase in AIT.
  - (d) Every applied S6 patch carries `Phonetic` evidence that passes the gate and threshold.
- ✓ `oh marky` → `Omarchy` (ledger 1, out 1)
- ✓ `T3 code needs a GPU i backend.` → `T3 Code needs a GPUI backend.` (C22: ledger T3 Code 1 after the recase replaces the source entry, GPUI 1)
- ✓ `Omarchy is fine but oh marky crashed again.` → `… but Omarchy crashed again.` (C79: ledger 2, out 2)
- ✓ `Glado's{.41}` → `Glaido's` (S6, score 0.933)
- ✓ AIT `T3 Code settings` → `t3code settings` (C26: typed form, same term, ledger 1)
- ✗ S6 on `the glide{.96} path`: `glide` is common and confident, so the gate never proposes it. If it slipped through, (d) holds it.
- ✗ Injected spacing bug drops `Ben` from `Nora Vance`. Ledger 1, out 0: (a) fails, so it's held (C74).

### G4 · Pronouns ("who is speaking")

- **Rule.** For every p in PRONOUNS, after canonicalisation, `count(out, p) == count(src′, p)`. Pronouns inside validated authorised deletions are already outside `src′`. In short: no new pronoun, no extra uses, no silent drops.
- **Exemption:** patches with `authority = UserRule`, in both directions. You wrote the rule. Spellings that contain or produce pronouns raise `ChangesPronoun` at save.
- ✓ `I I think` → `I think` (`dup.i` is an authorised deletion)
- ✓ AIT `I'm sure` → `im sure` (`i am` = `i am`)
- ✓ `GPU i backend` → `GPUI backend` (UserRule spelling `gpu i`, exempt)
- ✗ Injected rule output `I can check that` for source `can you check that` adds `i` and drops `you`. Held.

### G5 · Lists and structure

- **Rule.**
  - (a) Line-leading list markers `^\s*(\d+[.)]|[-*•])\s+` (Inlay `markerPattern`) form equal ordered sequences in `src′` and `out`, **after removing from `out` the markers emitted by validated S5L `Marker` patches**. Markers the model wrote are never added, removed or renumbered.
  - (b) **Newline policy.** For each applied patch p, let `Δp = nl(p.replacement) − nl(source[p.span])`. Only five kinds of patch may have `Δp ≠ 0`: an S2 command patch (`cmd.*`), an S8 `style.paragraph` patch, a validated S5L `Marker` patch (exactly +1, or 0 for an item at the start of the take), a validated S5L `ListEnd` patch (exactly +2 over a separator without newlines, never more than `\n\n` in total), and a validated authorised deletion (which may remove newlines between the words it deletes). Any other patch with `Δp ≠ 0` fails. Then the rendered `out` must satisfy `nl(out) = nl(source) + Σ Δp`; a mismatch is a render bug. Both checks run on the whitespace fast path too.
  - (c) **Answer units** (Inlay `answerUnits`, stricter). Split `src′` into units at sentence ends and `\n`. A unit of ≤ 4 canonical words keeps all of them in `out`; a longer unit keeps ≥ 90 %. "Keeps" means aligned in the same LCS as G8, with §6.5 equivalences. Validated command spans and validated deletions are already outside `src′`; unvalidated deletions are not.
  - (d) **Explicit lists (S5L).** For each applied S5L list: its markers appear in `out` in order (`1.`…`n.` or all `-`), one per item, each at a line start; the token sequence of item k in `out` equals the **prose rendering** of source item k, i.e. what the same candidate renders for that span with the S5L patches removed, minus the validated consumed tokens and with case ignored at the item start. So no list-specific word edit can exist, and any S3/S5/S6/S7 patch inside an item is judged by its own guards exactly as in prose. No `out` word of item k has an origin outside source item k; at most one `ListEnd` follows the last item and only when text follows; the lead-in in `out` equals the lead-in in `src′` apart from an added or replacing `:`; and every source token outside the list (before the lead-in, after `ListEnd`) is unchanged by S5L. A failure holds the whole list (§6.4 step 5).
- ✓ `numbered list: fix the hotkey, bench parakeet, and ship it` → `1. Fix the hotkey⏎2. Bench parakeet⏎3. Ship it` (C90: three items match their source runs; `numbered list`, `:`, the item-end commas and the joiner `and` left `src′` as validated S5L deletions)
- ✗ An injected deletion that claims `list.explicit.numbered` and removes `don't` from item 2 fails validation, so `don't` stays in `src′` and G2(a) fails. The injection joins list 0, so the whole list is held (C100).
- ✓ `That's the first part. New paragraph. Second, the bench.` → two paragraphs (C53: `Δ = +2` for the one S2 patch; `New paragraph.` isn't an answer unit because the validated command left `src′`)
- ✓ `First thing. New line. Second thing.` on a single-line target → `First thing. Second thing.` (C55: S2 replacement `" "`, `Δ = 0`)
- ✓ Light `- hex⏎- inlay` → `- Hex⏎- Inlay` (markers unchanged; sentence case after markers; 2 words, so no final period)
- ✗ An injected "dup" deletion of `Two. ` in `Two. Two options.` fails validation (`two` isn't in the dup set, and the repeat crosses a sentence end), so `Two.` stays in `src′` and its 1-word unit loses its word. (c) fails and the patch is held (C78).
- ✗ An injected `Whitespace` patch that turns `⏎` into a space fails (b) even on the whitespace fast path (C73, C87).

### G6 · Quotes, code, links, paths

- **Rule.** Every `Quote` and `Code` span in `src′` appears **byte-identical** in `out`, judged per original span. Spans inside validated S4 deletions are already outside `src′` (C89). S5L never deletes quote or code tokens: a list whose consumed words would touch one isn't a valid list. The one exception: a span that lies **entirely inside** an applied S5 patch's span (`MBP M1` → `mbp-m1`, `T3 code` → `T3 Code`). S5 owns that whole span, and G3 checks the term.
- ✓ AIT `Check AGENTS.md now.` → `check AGENTS.md now`
- ✓ AIT `He said "Don't touch auth".` → `he said "Don't touch auth"`
- ✗ Injected style bug lowercases `AGENTS.md` → `agents.md`. Held.
- ✗ A filler pass deleting `er` inside `` `er_rate` `` is impossible: the token is `Code`, and the local check would hold it anyway.

### G7 · Answered instead of cleaned

This is a tripwire for rule bugs today and the gate for any future model (v2 tiny tagger, Labs).

- **Rule.**
  - (a) If `out` starts with an opener (`yes yeah yep no nope sure okay ok certainly absolutely of course here here's sorry`), `src′` must start with the same opener after its leading fillers.
  - (b) No preamble. `out` doesn't start with `here is`, `here's the`, `corrected text:` or `sure,` unless `src′` does. `out` has no `:` in its first 6 words that `src′` lacks, except one emitted by a validated S5L `LeadIn` patch.
  - (c) `sentences(out) ≤ sentences(src′) + structural patches` (S5L `Marker` and `ListEnd` patches count as structural).
  - (d) `len(out) ≤ len(src′) × 1.15 + 16 + Σ(len(S5/S7 replacement) − len(span)) + Σ len(S5L marker/lead-in/list-end replacement)`.
- **Fail.** No partial application: the chunk goes to the fallback ladder (§6.4), whose safe set is verified like any candidate, and `pipeline_bug` is set.
- ✓ `Yes, ship it.` → `Yes, ship it.`
- ✓ `um yes ship it` → `Yes ship it.`
- ✗ Injected output `Yes, I can check if Granola does this.` for `Can you check if Granola does this?` fails G7(a) and G4. Safe set.
- ✗ Injected `Here's the cleaned text: …` is a preamble. Safe set.

### G8 · Token survival

- **Rule.** `survival = matched / |content(src′)|`, from one LCS between the canonical content words of `src′` and `out`.
  - Content words exclude punctuation.
  - An applied patch with §6.5 **equivalence** collapses its source run and its output run into one shared token. A match on that token counts as all of its source words.
  - Patches without equivalence (Labs rules, injected patches, user-rule deletions) get no credit: their source words count as lost.
  - Canonicalisation applies, so AIT apostrophe stripping is invisible here (C84).
  - Require `survival ≥ cfg.survival_min` (0.97) in every style. HIVE (file 20 §0) found that agent accuracy tracks token survival.
  - Takes with < 10 content words need ≥ n − 1 survivors.
- **Fail.** The unaligned `src′` words are the evidence. Patches whose span covers them are culprits; if none does, escalate by risk order (§6.4 step 5).
- ✓ A 120-word dump with 4 fillers and 1 snap. The fillers aren't in `src′` and the snap is an equivalence, so survival = 1.00.
- ✓ A 40-word dump with one user rule deleting `basically`: 39/40 = 0.975 (C77).
- ✗ A Labs "drop hedges" experiment removes `i think`, `kind of`, `you know` from a 30-word dump: 24/30 = 0.80. The three deletions cover the unaligned words, so all three are held, and Cleanup A/B reports it (C76).

---

## 6.6 What the user sees when a guard says no

- The **source span is kept**, so the output reads as you said it.
- **HUD:** `◆ N kept as said` in ember for 4 s, and Piq raises its flag. The outcome line shows one `◆` item only, by priority `start may be cut` › `cold start` › `◆ N kept as said` (R2b; [13-ui-design.md](13-ui-design.md) owns the display). When a capture marker wins, the held edits are still recorded and reachable from History and the popover. Clicking the badge or pressing `⌃⌥H` opens the held-back popover ([13-ui-design.md](13-ui-design.md) §3.1.4). Each held edit shows the source span, a one-line reason from `HeldBack.detail`, the proposed text (from `CleanResult::render_with`), and `[apply]` / `[×]`. User rules also get `[edit rule]`.
- `[apply]` is an explicit user override. Outside the editor it puts the take's text, with that edit applied, on the clipboard: a user-directed clipboard write, outside 06's paste lease. In editor mode it replaces the take's run in place as one undo step, but only if the editor's document revision still matches the one the take was inserted at; otherwise it opens the edited text as a fresh draft. Nothing is re-pasted into another app.
- Each apply is logged as an **override**: a `held_overrides` row ([02b-data-ipc.md](02b-data-ipc.md)) with the rule, guard, take and document revision. Labs treats overrides as *candidate* false positives for tuning, not as confirmed ones.
- History shows held edits on the entry. Labs › Cleanup A/B reports two hold-back metrics with different denominators: `held_takes_pct` (takes with ≥ 1 held patch ÷ takes; the 01 quality bar) and `held_patch_rate` (held patches ÷ proposed patches; per rule and per guard).
- Settings › Cleanup › "Show held-back badge" (default on) hides only the HUD badge. History always records held edits.

Detail strings (exact):

| HeldBy | Detail template |
|---|---|
| `Protect(Negation)` | `would remove or move a "{neg}"` |
| `Protect(Number)` | `would change the number {n}` |
| `Protect(Quote/Code)` | `would edit quoted or code text` |
| `Protect(Quantifier)` | `would change "{q}"` |
| `Guard(G1)` | `would {add\|remove\|change} a number` |
| `Guard(G2)` | `would change a negation` |
| `Guard(G3)` | `would {lose\|invent} the name {term}` |
| `Guard(G4)` | `would change who is speaking` |
| `Guard(G5)` | `would change list or paragraph structure` |
| `Guard(G6)` | `would edit quoted or code text` |
| `Guard(G8)` | `would drop too many of your words` |
| `Refusal(repair.negation_diff)` | `repair would change a negation` |
| `Guard(G0)`, first word | `would drop your first word` |
| `Refusal(repair.first_word)` | `repair would drop your first word` |
| any hold on an S5L list | `list kept as said` |
| `Refusal(list.single_line)` | `a list needs line breaks; this field is single-line` |

---

## 6.7 Output styles

| Style | Fillers | Repairs | Dictionary / snap | Numbers | Case | Punctuation | Paragraphs | Lists | Default for |
|---|---|---|---|---|---|---|---|---|---|
| **Light** (default) | removed | typed | yes, canonical forms | ITN with proof | sentence case, `I`, term recase | the model's own, plus a final `.` (not after a list item) | spoken, or ≥ 1.5 s pauses in takes ≥ 80 words | explicit only: `cleanup.lists = labels+commands` (S5L) | everything not listed below |
| **As I type** | removed | typed | yes, typed forms | ITN with proof | lowercase, except quote/code/acronym/keep-case | the model's own minus the final `.`; apostrophes stripped from the allowlist | spoken only | labels only: `cleanup.lists = labels` (S5L) | Ghostty, Terminal, iTerm2, T3 Code, Claude, ChatGPT (bundle ids in [13-ui-design.md](13-ui-design.md) §3.3.4, the one default list) |
| **Verbatim** | kept | none | no | no | the model's | the model's | no | never | Labs, debugging |

- All three keep hedges, word order and phrasing.
- Guards apply to all three.
- Verbatim usually takes the identity path.
- The per-app table is read at key-down (frozen into the take's `SettingsSnapshot`, [02-architecture.md](02-architecture.md)).
- Enumerations without an explicit list request stay in the sentence (§6.3 S5L). `cleanup.lists` is resolved with the style at key-down and can be overridden per style or app.
- Punctuation comes from the model, so casual enumerations get commas only if the daily model punctuates well (the manifest `punctuation = full` requirement and the S2a/S2b comma floors). Parliq never inserts commas (a pause-comma rule is only a Labs › Cleanup A/B candidate). A model without punctuation (some Labs runtimes) gets only sentence case at the take start and the final period in Light.

---

## 6.8 Ordering rationale

- **S2 commands before fillers.** "uh, new paragraph" should still parse, and S2 skips fillers when testing boundaries.
- **S3 fillers before the dictionary.** S5 then sees clean spans. Removing a filler never *creates* a new dictionary match across the gap: S5 rejects candidates that overlap an earlier patch. "oh, um, marky" stays "oh, marky", because bridging across a deletion is too speculative.
- **S4 repair before the dictionary.** The abandoned span must not create term counts. S4 looks up spellings itself to classify `Term`.
- **S5 dictionary before S6 snap.** Exact beats fuzzy, and snapping never touches spans S5 claimed.
- **S5L lists after the dictionary, before snap and ITN.** Items carry their final term forms, and `number one` labels are consumed before S7 or S6 can turn them into `number 1` or a snap. Before S8, so sentence case lands after the markers.
- **S7 ITN after the dictionary.** Terms like `Sol 6.2 high` claim their numbers first, so ITN doesn't render "six point two" separately.
- **S8 style and S9 join last, recomputed per round.** They only decorate, and their decisions depend on which content edits survived.

---

## 6.9 Test suite (the crate's tests)

### 6.9.1 Fixture format (`crates/parliq-clean/tests/cases.toml`)

```toml
[[case]]
id      = "C14"
style   = "light"                       # light | ait | verbatim
input   = "Run it on the MBP M1, not the mini."
# optional:
conf    = { "ruin" = 0.38 }             # word -> confidence; unspecified words get 0.95 (or none if conf = "none")
pauses  = [[ "part.", 1.8 ]]            # pause in seconds after the word
target  = { before = "…thanks for the review", after = "", single_line = false }  # or "standalone" (default) | "standalone_single_line"
timings = "synthetic"                   # synthetic (default) | none  (none: no samples, no byte_range)
language = "en"                         # optional; omitted = None (treated as en)
rules   = [{ from = "for", to = "4" }]  # user rules in addition to the fixture vocabulary
inject  = [{ stage = "S8", find = "AGENTS.md", replace = "agents.md" }]  # fault injection (test-only)
# inject fields: stage, find, replace | op = "delete_word" + respawn = true (deletes the last word not yet vetoed), class (default "lexical"),
#                rule (default "test.inject"; e.g. "dup.two" to impersonate a rule), bypass_local (default false),
#                list (optional S5L list index the injected patch joins, so list atomicity is exercised)
expect  = "Run it on the mbp-m1, not the mini."
applied = ["dict.sounds_like"]          # multiset of rule ids, order-insensitive; decorators included
held    = []                            # [["dict.user_rule", "G1"]] or [["repair.typed", "Refusal"]] or [["test.inject", "Protect(Code)"]]
path    = "patched"                     # identity | patched | safe_set | verbatim
heard_nothing = false
lists   = 1                             # optional: report.lists
# every case also asserts report.verified == true unless path = "verbatim"
```

**Synthetic timings.** The harness gives every word 4 800 samples (300 ms) plus an 80 ms gap (1 280 samples), adds each `pauses` entry to the gap after the named word. It also fills every word's `byte_range` from the **raw** input string, so word alignment exercises the S0 offset map. `timings = "none"` leaves `samples` and `byte_range` empty. A `conf` of `"none"` sets all confidences to `None`.

**Fault injection.** The `inject` field (under `cfg(test)`, or the `fault-inject` feature) adds a patch at the given stage, with `authority = Rule`, `rule = "test.inject"` unless overridden, and class `Lexical` unless overridden. This simulates rule bugs that the guards must catch. Injected patches are emitted **before** the real stage's candidates, so a real patch that would overlap them never forms. An injection at S8 or S9 is a decorator: it is re-emitted every round until vetoed at its `(rule, span)`. `op = "delete_word", respawn = true` deletes the last word not yet vetoed, so it moves one word left each round. With `bypass_local = true`, an injected patch skips the §6.4 local protection check, so the global guard itself is exercised. Injected patches never receive §6.5 equivalence.

**Pinned commonness.** Tests compile `Rules` with `Rules::compile_with` and a common-word list equal to the shipped list plus `inlay hex granola rune ruin glide`, minus `glado glido marky omarchy`. That keeps C16–C23, C30, C31, C45, C66 and C79 independent of the shipped list's exact contents.

### 6.9.2 Fixture vocabulary (`tests/lexicon.toml`)

| Term | Typed form | Sounds-like spellings | Notes |
|---|---|---|---|
| Omarchy | omarchy | `oh marky`, `o marchy` | |
| Glaido | glaido | `glido`, `glade o` | |
| Superwhisper | superwhisper | `super whisper` | multi-word, so not risky |
| Inlay | inlay | `in lay` | canonical is common → no recase |
| T3 Code | t3code | `t three code`, `tea three code` | |
| GPUI | gpui | `gpu i` | contains pronoun `i` (warning) |
| Rune | rune | `ruin` | **risky** (single common word) |
| Sol 6.2 high | sol 6.2 high | `sole six point two high`, `soul six point two high` | |
| Opus 5.5 high | opus 5.5 high | `opus five point five high` | |
| Gemini Neon high | gemini neon high | `gemini neo high` | |
| mbp-m1 | mbp-m1 | `MBP M1`, `m b p m one` | keep_case |
| Nora Vance | nora vance | — | multi-word → recase |
| Granola | granola | — | common → no recase |
| Hex | hex | — | common → no recase |
| Nodex | nodex | `no decks` | used only by C68 (warning: contains negation) |

### 6.9.3 Case table

Notation:
- Inputs are raw ASR output. Nemotron and Parakeet emit punctuation and case. Cases C31, C56, C57, C63 and C66 use unpunctuated lowercase input, as some Labs runtimes produce.
- `{.41}` is a word's confidence.
- `‖1.8s‖` is a pause.
- `▌` marks the caret.
- `⏎` is `\n`.
- Style: **L** Light, **AIT** As I type, **V** Verbatim.
- *Unchanged* means `expect == input`. Decorator rule ids are listed when they fire.

**Fillers, stutters, hedges**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C01 | L | `Use the smaller model for the bubble.` | — | *unchanged* | identity path, 0 patches, `Cow::Borrowed` |
| C02 | L | `Um, so I think Whisper is way too big for what I need.` | — | `So I think Whisper is way too big for what I need.` | `filler.um`, `style.sentence_case` |
| C03 | L | `I want the bubble to be, uh, really cheap when its idle.` | — | `I want the bubble to be really cheap when its idle.` | `filler.uh`; `be` is a glue word, so the comma pair goes with the filler (Hex d9d0f26); ASR's `its` kept |
| C04 | L | `So, uh... the thing is, um, it should just work.` | — | `So, the thing is, it should just work.` | `filler.uh`, `filler.um` |
| C05 | L | `Er, ER visits are not the use case.` | — | `ER visits are not the use case.` | `filler.er`; all-caps `ER` survives; G2 ✓ |
| C06 | L | `The umbrella term here is cleanup, not rewriting.` | — | *unchanged* | `umbrella` isn't a filler; identity |
| C07 | L | `I mean, I'm not sure we need realtime, you know, like at all.` | — | *unchanged* | hedges are content; S4 doesn't fire (no same-class X/Y) |
| C08 | L | `It should just work, um.` | — | `It should just work.` | `filler.um`, preceding comma trimmed before a closer |
| C09 | L | `I I think the the bubble should hide when its idle.` | — | `I think the bubble should hide when its idle.` | `dup.i`, `dup.the`; G4 ✓ |
| C10 | L | `Its really really slow, and I think that that is the bug.` | — | *unchanged* | dup set excludes content words and `that` |
| C11 | L | `No, no, don't ship it yet.` | — | *unchanged* | `no` isn't in the dup set; G2 ✓ |

**Names and vocabulary**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C12 | L | `Can you look at how oh marky handles the menu bar?` | — | `Can you look at how Omarchy handles the menu bar?` | `dict.sounds_like`; G3 ✓ |
| C13 | L | `Compare super whisper, Glido and in lay for the HUD.` | — | `Compare Superwhisper, Glaido and Inlay for the HUD.` | `dict.sounds_like` ×3, one pass |
| C14 | L | `Run it on the MBP M1, not the mini.` | — | `Run it on the mbp-m1, not the mini.` | `dict.sounds_like` (keep-case); G1 masked; G2 ✓ |
| C15 | L | `Ask sole six point two high to review it, and opus five point five high too.` | — | `Ask Sol 6.2 high to review it, and Opus 5.5 high too.` | `dict.sounds_like` ×2; S7 skips claimed spans; G1 masked |
| C16 | L | `Port the HUD to ruin{.38} later.` | — | `Port the HUD to Rune later.` | risky spelling, `LOW_CONF` → `dict.sounds_like` |
| C17 | L | `Don't ruin{.97} the layout.` | — | *unchanged* | risky, high confidence → skip |
| C18 | L | `Port the HUD to ruin later.` | `conf = "none"` | *unchanged* | risky, no confidences → `Suggestion(RiskyNoConfidence)` |
| C19 | L | `We should copy Glado's{.41} onboarding.` | — | `We should review Gladeo's onboarding.` | `snap.phonetic` (0.933), possessive re-attached |
| C20 | L | `The glide{.96} path matters here.` | — | *unchanged* | snap gate: common and confident → no patch; scores 0.867 vs `Glaido`, so `Suggestion(SnapBelowGate)` |
| C21 | L | `I talked to nora vance about the inlay thing.` | — | `I talked to Nora Vance about the inlay thing.` | `dict.recase` (multi-word); `inlay` is common → no recase |
| C22 | L | `T3 code needs a GPU i backend.` | — | `T3 Code needs a GPUI backend.` | `dict.recase`, `dict.sounds_like`; G4 exempt (`UserRule`) |
| C23 | L | `I told Nora one thing about Kite.` | — | *unchanged* | small cardinal after a name stays a word; no recase of common `Hex` (already cased) |

**As I type**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C24 | AIT | `I don't want the bubble to use Metal.` | — | `i dont want the bubble to use metal` | `style.lowercase` ×2 (`I` → `i`, `Metal`), `style.apostrophe_strip`, `style.drop_final_period`; G2 `do NOT` ✓ |
| C25 | AIT | `We'll see if it's fast enough, I'm not convinced.` | — | `we'll see if its fast enough, im not convinced` | `style.lowercase` (`We'll`), `style.apostrophe_strip` ×2 (`it's`; `I'm` merged with lowercase), `style.drop_final_period`; `we'll` kept; G4 (`i am`, `we will`) ✓; G8: `its` canonicalises to `it is` by provenance ✓ |
| C26 | AIT | `Check AGENTS.md and the T3 Code settings.` | — | `check AGENTS.md and the t3code settings` | `Code` skipped; term typed form (`Lexical`); G6 ✓ |
| C27 | AIT | `He literally said "Don't touch auth" in the review.` | — | `he literally said "Don't touch auth" in the review` | `Quote` protected; G6 ✓ |
| C28 | AIT | `Can you make the HUD smaller? It's huge on the MBP M1.` | — | `can you make the HUD smaller? its huge on the mbp-m1` | `ACRONYM` kept; `?` kept; keep-case term |
| C29 | AIT | `Ask Sol 6.2 high and Gemini neo high to review the plan.` | — | `ask sol 6.2 high and gemini neon high to review the plan` | protection entry → typed form; spelling → typed form |
| C30 | AIT | `Use the Rune UI for the studio, not AppKit.` | — | `use the rune UI for the studio, not AppKit` | term typed form; `UI` acronym; PascalCase `Code` |
| C31 | AIT | `ok so dont use rune for the bubble its too heavy` | — | *unchanged* | identity path in AIT |

**Numbers**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C32 | L | `It was like twenty five takes in total.` | — | `It was like 25 takes in total.` | `itn.cardinal`, proof ✓; `like` kept |
| C33 | L | `Give me one or two options, not more.` | — | *unchanged* | small + approximation; G2 ✓ |
| C34 | L | `Try Qwen three point five on the bench.` | — | `Try Qwen 3.5 on the bench.` | `itn.decimal` |
| C35 | L | `Lets meet at three thirty tomorrow.` | — | *unchanged* | run splits into 2 numbers → words |
| C36 | L | `No one uses the realtime toggle.` | — | *unchanged* | `no one` is NEG; small cardinal |
| C37 | L | `Memory dropped by forty percent after the fix.` | — | `Memory dropped by 40% after the fix.` | `itn.percent` |
| C38 | L | `We had about a hundred and twenty one or two failures.` | — | *unchanged* | approximation (`… or two`) → words |
| C39 | L | `Since twenty twenty four I've used Superwhisper daily.` | — | `Since 2024 I've used Superwhisper daily.` | `itn.year` (cue `since`) |
| C40 | L | `It takes five to ten seconds on the mini.` | — | *unchanged* | range → words |
| C41 | L | `The model is like six hundred megs, maybe seven hundred.` | — | `The model is like 600 megs, maybe 700.` | `itn.cardinal` ×2; units stay words |
| C42 | L | `One in a million takes fails.` | — | *unchanged* | bare magnitude + small cardinal |
| C43 | L | `Set the timeout to two point five seconds.` | — | `Set the timeout to 2.5 seconds.` | `itn.decimal` |
| C44 | L | `Thirty two gigs of RAM is plenty.` | — | `32 gigs of RAM is plenty.` | `itn.cardinal` at sentence start |
| C45 | L | `Twenty twenty four was the year of hex.` | — | *unchanged* | no year cue → run splits → words |

**Repairs**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C46 | L | `Set the retention to fourteen, sorry, thirty days.` | — | `Set the retention to 30 days.` | `repair.typed` (Number), `itn.cardinal`; G1 on `src′` ✓ |
| C47 | L | `Set it to 42, not 24.` | — | *unchanged* | `not` isn't a cue; G1/G2 ✓ |
| C48 | L | `We can, sorry, can't ship this week.` | — | *unchanged* + `◆1` | held: `repair.typed` by `Refusal(repair.negation_diff)`; proposed `We can't ship this week.` |
| C49 | L | `Ship it Tuesday, sorry, Thursday.` | — | `Ship it Thursday.` | `repair.typed` (Weekday) |
| C50 | L | `Use Glaido, I mean, Superwhisper for that.` | — | `Use Superwhisper for that.` | `repair.typed` (Term); G3(a) on `src′` ✓; G4 (`I` inside a Verified deletion) ✓ |
| C51 | L | `Use the mini, no wait, the MBP M1 for the bench.` | — | `Use the mini, no wait, the mbp-m1 for the bench.` | no repair (classes differ); `dict.sounds_like`; G2 keeps `no` |
| C52 | — | *(removed in R2: steno-tap drop)* | — | — | — |

**Commands, structure, style**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C53 | L | `Thats the first part. New paragraph. Second, the bench.` | — | `Thats the first part.⏎⏎Second, the bench.` | `cmd.new_paragraph`; G5 ✓ |
| C54 | L | `Add a new line after the header in AGENTS.md.` | — | *unchanged* | determiner block; `AGENTS.md` is `Code`, the trailing `.` is punctuation |
| C55 | L | `First thing. New line. Second thing.` | `standalone_single_line` | `First thing. Second thing.` | `cmd.new_line` → `" "`; G5(b) Δ = 0; G5(c) ✓ (validated command left `src′`) |
| C56 | L | `so the bench should replay old takes` | — | `So the bench should replay old takes.` | `style.sentence_case`, `style.final_period` |
| C57 | L | `the repo is https://github.com/anomalyco/hex` | — | `The repo is https://github.com/anomalyco/hex` | no final period after `Code` |
| C58 | L | `‹50-word sentence block A› ‖1.8s‖ ‹40-word sentence block B›` (fixture `long_pause_90w`) | — | `A⏎⏎B` | `style.paragraph` (take ≥ 80, paragraph ≥ 45, pause ≥ 1.5 s); same input in AIT → no break |

**Join**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C59 | L | `Also check the bench.` | `…thanks for the review▌` | ` also check the bench.` | `join.space`, `join.case` |
| C60 | L | `Next, the editor.` | `Done. ▌` | `Next, the editor.` | no space (prev is a space); sentence case kept |
| C61 | L | `Mostly for long dumps.` | `the bench (▌` | `mostly for long dumps.` | no space after an opener; lowercase (looks past `(`) |
| C62 | L | `Omarchy too.` | `…like hex▌` | ` Omarchy too.` | protected term keeps case |
| C63 | L | `really` | `the ▌big model` | `really ` | no leading space; trailing space (next is alnum); < 3 words → no period |
| C64 | V | `Um, so I think hex is fine.` | `…ok▌` | ` Um, so I think hex is fine.` | Verbatim: `join.space` only; no case change; fillers kept |

**Silence**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C65 | L | `[BLANK_AUDIO]` | — | `""`, `heard_nothing = true` | S0 silence marker |
| C66 | L | `ok so dont use rune for the bubble its too heavy` | — | `Ok so dont use rune for the bubble its too heavy.` | sentence case + final period on unpunctuated input; `rune` common → no recase; G2 `dont` ✓ |

**Guards (user rules and fault injection)**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C67 | L | `Wait for the model to load, then dictate.` | rule `for → 4` | *unchanged* + `◆1` | `dict.user_rule` held by G1 (a number is added) |
| C68 | L | `Don't use no decks for this.` | term `Nodex` ← `no decks` | *unchanged* + `◆1` | held by `Protect(Negation)` (G2 would also fail) |
| C69 | L | `Can you check if Granola does this?` | inject S8 whole-text → `Yes, I can check if Granola does this.`, `bypass_local` | *unchanged* | G7(a) + G4 → safe set; `path = safe_set`, `pipeline_bug`; held `[test.inject, G7]` |
| C70 | AIT | `Check AGENTS.md now.` | inject S8 `AGENTS.md` → `agents.md` | `check AGENTS.md now` + `◆1` | local check vetoes the injection: held `[test.inject, Protect(Code)]` (G6 would also fail); `style.lowercase`, `style.drop_final_period` |
| C71 | L | `Fifteen takes failed.` | inject S7 `Fifteen` → `50`, `bypass_local` | *unchanged* + `◆1` | injected patch held by G1; the real `itn.cardinal` never formed (overlap) |
| C72 | L | `It's not only Hex but Inlay.` | inject S5 reorder → `It's only Hex but not Inlay.`, `bypass_local` | *unchanged* + `◆1` | G2(b) position (count equal, position moved); held `[test.inject, G2]` |
| C73 | L | `1. ship it⏎2. bench it` | inject S8 `⏎` → `" "`, class `whitespace` | `1. Ship it⏎2. Bench it.` + `◆1` | G5(b) policy vetoes the injection (G5a also fails); `style.sentence_case` ×2 (after list markers), `style.final_period` |
| C74 | L | `I talked to Nora Vance yesterday.` | inject S8 delete `Ben `, `bypass_local` | *unchanged* + `◆1` | G3(a): ledger 1, out 0; held `[test.inject, G3]` |
| C75 | L | `Run the bench on the mini.` | inject S8 insert `the ` before `bench` → `the the bench` | *unchanged* + `◆1` | G0 (S8 can't emit words); held `[test.inject, G0]` |
| C76 | L | `‹30-word dump with "i think", "kind of", "you know"›` (fixture `hedges_30w`) | inject three S5 deletions, one per hedge | *unchanged* + `◆3` | G8 survival 0.80, and G5(c) fails too (the dump is one 30-word unit that keeps 80 %); `i think` and `you know` each drop a pronoun, so they are held `[test.inject, G4]` ×2, and `kind of` `[test.inject, G5]` (first guard in G0–G8 order, §6.4 step 5); next candidate 1.00 |
| C77 | L | `‹40-word dump containing "basically" once, inside a sentence of ≥ 10 words›` (fixture `basically_40w`) | rule `basically → ""` | dump without `basically` | `dict.user_rule` (deletion, no equivalence), `style.spacing`; G8 39/40 = 0.975 ✓; G5(c) ≥ 90 % of that sentence ✓ |

**Round E additions (hold-back, ledger, evidence, canonicalisation)**

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C78 | L | `Two. Two options.` | inject S3 delete `Two. `, `rule = "dup.two"`, class `deletion`, `bypass_local` | *unchanged* + `◆1` | claimed dup fails validation (not in dup set, crosses a sentence end), so `Two.` stays in `src′`; the deletion removes the take's first content origin, so G0 fails first (G5(c) also fails: the 1-word unit loses its word); held `[dup.two, G0]` |
| C79 | L | `Omarchy is fine but oh marky crashed again.` | — | `Omarchy is fine but Omarchy crashed again.` | `dict.sounds_like`; G3 ledger 2 (one source occurrence, one patch), out 2 ✓ |
| C80 | L | `‹~1 300-grapheme dump; the sentence end nearest grapheme 1 200 lies inside a "…" quote›` (fixture `quote_split_1300g`) | — | dump with the quote byte-identical | chunk boundary moved to the next legal sentence end; `report.chunks = 2`; G6 ✓ in the chunk that owns the whole quote |
| C81 | L | `Um, ship the bench today.` | inject S8 `op = "delete_word"`, `respawn`, `bypass_local` | `Ship the bench today.` | rounds 0–3 delete `today`, `bench`, `the`, `ship` in turn; each fails G5(c) (a 4-word unit loses a word; G8's n − 1 rule alone would pass) and vetoes the injection at that span; `ship` is the first content origin, so round 3 is held by G0; the round-3 candidate is **not** returned; verified safe set: `filler.um`, `style.sentence_case`; `path = safe_set`; held `[test.inject, G5]` ×3 and `[test.inject, G0]`; `report.candidates = 5` |
| C82 | L | `Can you check if Granola does this?` | inject S8 `Can you check if Granola does this?` → `Yes, I can check if Granola does this.`, `bypass_local` | *unchanged* | G7(a) → fallback ladder; the verified safe set is empty of content patches and renders the source; `path = safe_set`, `pipeline_bug`; held `[test.inject, G7]` (R2: converted from a steno case) |
| C83 | L | `Port  the HUD to ruin{.38} later.` (two spaces in the raw text) | — | `Port the HUD to Rune later.` | `byte_range` mapped through the S0 whitespace collapse; `clean.word_byte_range_fallback = 0`; `ruin` gets its confidence → `dict.sounds_like` |
| C84 | AIT | `You've seen it, they're sure there's nothing we've missed and what's left is small.` | — | `youve seen it, theyre sure theres nothing weve missed and whats left is small` | `style.apostrophe_strip` ×5 (`You've` merged with its lowercase), `style.drop_final_period`; G8 = 1.00 with the full canonicalisation list (round C's list left it below 0.97); G2 `nothing` ✓; G4 ✓ |
| C85 | AIT | `I can't and won't ship it.` | — | `i cant and wont ship it` | `style.lowercase` (`I`), `style.apostrophe_strip` ×2, `style.drop_final_period`; G2: `cant` / `wont` are NEG by provenance (`can NOT`, `will NOT`) ✓ |
| C86 | — | *(removed in R2: steno-tap drop)* | — | — | — |
| C87 | AIT | `- hex⏎- inlay` | inject S8 `⏎` → `" "`, class `whitespace` | *unchanged* + `◆1` | whitespace fast path still runs G0 and G5; G5(b) vetoes the injection; `path = patched` (a patch was emitted and held) |
| C88 | — | *(removed in R2: steno-tap drop)* | — | — | — |
| C89 | L | `Use Qwen3, sorry, Qwen4 for the bench.` | — | `Use Qwen4 for the bench.` | `repair.typed` (Version); the `Code` row allows S4 `Verified` deletion of X; G6: `Qwen3` outside `src′`, `Qwen4` byte-identical ✓; G1: digits inside `Code` aren't numbers ✓ |

**R2 additions: explicit lists and first words**

Inputs follow the user's own style: lowercase or lightly punctuated brain dumps. Unless a case says otherwise, list output has no final period (S8 skips it after a list item).

| # | St | Input | Context | Expected | Fires / checks |
|---|---|---|---|---|---|
| C90 | L | `numbered list: fix the hotkey, bench parakeet, and ship it` | — | `1. Fix the hotkey⏎2. Bench parakeet⏎3. Ship it` | `list.explicit.numbered`, comma mode (command with its `:`, item-end ×2, joiner `and` with its `,`, marker ×3); a final item opening with `or` would hold the whole list; `style.sentence_case` ×3; no lead-in sentence, so no `LeadIn` patch; G5(d) ✓; `lists = 1` |
| C91 | L | `bullet points ‖0.8s‖ check the release fence ‖0.8s‖ check the spool ‖0.8s‖ check the hotkey` | `timings` with no punctuation from the model | `- Check the release fence⏎- Check the spool⏎- Check the hotkey` | `list.explicit.bullets`; the transcript has **no punctuation at all**, so the ≥ 600 ms pause after the command qualifies and items split at pauses |
| C92 | L | `Things to check. Number one, the release fence. Number two, the spool, and number three, the hotkey.` | — | `Things to check.⏎1. The release fence⏎2. The spool⏎3. The hotkey` | trigger B (labels 1-2-3 in order, each at a clause start: take start / `. ` / `, and`; each followed by `,`); lead-in `.` written by the model **stays** (R2b); labels (incl. their protected numeric words), joiner and item ends consumed; `style.sentence_case` ×3 |
| C93 | AIT | `bullet points: rune for studio, gpui as the fallback` | `lists = "labels+commands"` (override; AIT defaults to `labels`) | `- rune for studio⏎- gpui as the fallback` | `list.explicit.bullets`, comma mode; AIT keeps item starts lowercase; terms already in typed form, so no S5 patch. Without the override the AIT default `labels` gives *unchanged* |
| C94 | L | `Point one, the hud has to be fast. Point two, it can't clip the first word.` | — | `1. The hud has to be fast⏎2. It can't clip the first word` | trigger B (`point` family); G2 `can't` kept in item 2 ✓; G5(d) ✓ |
| C95 | L | `The plan. Numbered list: record twenty five clips, bench both models, pick one.` | — | `The plan.⏎1. Record 25 clips⏎2. Bench both models⏎3. Pick one` | comma mode; lead-in `.` stays; item content follows prose (R2b): `itn.cardinal` fires in item 1 exactly as it would in prose, and G5(d) compares the item with its prose rendering (G1 ✓); `one` in item 3 is an item number, never consumed (`Number` stays protected); `list.explicit.numbered` |
| C96 | L | `watch out for the release fence the spool and the hotkey` | — | `Watch out for the release fence the spool and the hotkey.` | **no list** (no trigger); no commas inserted; `style.sentence_case`, `style.final_period`; `lists = 0` |
| C97 | L | `use sol, gemini and opus as subagents` | — | `Use sol, gemini and opus as subagents.` | **no list**: a plain enumeration stays one sentence with the model's commas |
| C98 | L | `First we fix the hotkey, second the spool, third the hud.` | — | *unchanged* | **no list**: ordinals never trigger; identity path |
| C99 | L | `Number one priority is speed. Then footprint.` | — | *unchanged* | **no list**: a single label, and `priority` after it is a stop-set word, so it isn't a label at all |
| C100 | L | `Numbered list: ship it, don't bench it.` | inject S5L delete `don't `, `rule = "list.explicit.numbered"`, class `deletion`, `list = 0`, `bypass_local` | *unchanged* + `◆1` | the claimed list deletion fails validation (not a command, label, joiner or item end), so `don't` stays in `src′`; G2(a) fails; the injection joins list 0, so `close_lists` holds the whole list; `lists = 0` |
| C101 | L | `Number one, the fence. Number three, the spool.` | — | *unchanged* | **no list**: labels out of order (1 then 3) |
| C102 | L | `okay so the first word has to survive` | — | `Okay so the first word has to survive.` | first word kept (`okay` is never a filler); `style.sentence_case`, `style.final_period`; G0 first-word ✓ |
| C103 | L | `well, um, the first word matters` | — | `Well, the first word matters.` | `filler.um` (mid-sentence span); `well` kept; G0 first-word ✓ |
| C104 | L | `Um, like, the hud is too slow.` | — | `Like, the hud is too slow.` | `filler.um` removes the take's first token (closed filler set, allowed); `like` survives and gets `style.sentence_case` |
| C105 | L | `Okay, ship it today.` | rule `okay → ""` | *unchanged* + `◆1` | the user rule would remove the take's first word: G0 first-word fails; held `[dict.user_rule, G0]`, detail `would drop your first word` |
| C106 | L | `Uh, uh, numbered list: fix the fence, fix the spool.` | — | `1. Fix the fence⏎2. Fix the spool` | `filler.uh` ×2 (skipped for the clause-start test), then `list.explicit.numbered` (comma mode); the first content origin is `fix` (fillers and the structural command are skipped), and it survives ✓ |
| C107 | L | `Numbered list: fix the fence, fix the spool.` | `standalone_single_line` | *unchanged* + `◆1` | held `[list.explicit.numbered, Refusal]`: `Refusal(list.single_line)` |
| C108 | L | `make a list of the models we should bench` | — | `Make a list of the models we should bench.` | **no list**: `make a list` is not a command (R2b dropped imperative forms; it's a request to an agent) |
| C109 | L | `bullet the spool is the risky part` | — | `Bullet the spool is the risky part.` | **no list**: a single `bullet` label |
| C110 | AIT | `summarize the diff. bullet points, no fluff, max five.` | — | `summarize the diff. bullet points, no fluff, max five` | **no list**: AIT default `labels`; and even with commands on, `bullet points` is followed by `,`, so it's an instruction to the agent; `five` stays a word (S7 rule 3); AIT drops the final `.`; `lists = 0` |
| C111 | AIT | `make a list, then sort it by priority, and send it to sol` | — | *unchanged* | **no list**: `make a list` is not a command (R2b) |
| C112 | AIT | `write up the review ‖0.7s‖ as a numbered list. keep it short, no fluff.` | `lists = "labels+commands"` | `write up the review as a numbered list. keep it short, no fluff` | **no list**: `as a numbered list` is not a command, and the pause doesn't create a clause start in a punctuated transcript; AIT drops the final `.` |
| C113 | L | `number one priority is speed. number two priority is footprint.` | — | `Number one priority is speed. Number two priority is footprint.` | **no list**: each `number <k>` is followed by the stop-set word `priority`; `style.sentence_case` ×2 |
| C114 | L | `point one is that the hud is slow, point two is the spool` | — | `Point one is that the hud is slow, point two is the spool.` | **no list**: labels followed by `is` (stop set); not an S7 decimal (no cardinal before `point`) |
| C115 | AIT | `bullet points are fine but skip the bullet lists` | `lists = "labels+commands"` | *unchanged* | **no list**: the command is followed by `are`, not `:` or a sentence end; `bullet` before `points`/`lists` is followed by a stop-set word, so it isn't a label |
| C116 | L | `the three things to watch are the fence, the spool and the hotkey` | — | `The three things to watch are the fence, the spool and the hotkey.` | **no list**: an announced count isn't a trigger; the model's comma stays |
| C117 | L | `one, two, three, testing` | — | `One, two, three, testing.` | **no list**: bare counting; small cardinals stay words |
| C118 | L | `number one, the fence. number two, the spool. number one again, the hud.` | — | `Number one, the fence. Number two, the spool. Number one again, the hud.` | **no list**: a restart anywhere in the label run (1, 2, 1) means no list at all |
| C119 | L | `three things. number one the release fence number two the spool number three the hotkey` | — | `Three things.⏎1. The release fence⏎2. The spool⏎3. The hotkey` | trigger B with ≥ 3 labels: only the first needs a clause start (after `. `); each label is followed by a non-stop word; lead-in `.` stays |
| C120 | L | `bullet point, fix the hotkey. bullet point, bench parakeet.` | — | `- Fix the hotkey⏎- Bench parakeet` | trigger B with the singular `bullet point` label (longest match first; it isn't a command); item 1's `.` is an item end; the take ends in the list, so no final period |
| C121 | L | `numbered list: fix the fence, bench parakeet, ship it. anyway the hud is still slow, and i want it fixed.` | — | `1. Fix the fence⏎2. Bench parakeet⏎3. Ship it⏎⏎Anyway the hud is still slow, and I want it fixed.` | comma mode: the list is the one sentence after `numbered list:`; item 3's `.` goes and `ListEnd` (`\n\n`) separates the prose, whose comma stays inside it; G5(b) Δ = +2 for `ListEnd` |
| C122 | L | `to check. number one, the fence. number two, the spool. anyway the hud is slow.` | — | `To check.⏎1. The fence⏎2. The spool⏎⏎Anyway the hud is slow.` | trigger B: the last item ends at its first sentence end; `ListEnd` before the prose; nothing glued to item 2 |
| C123 | L | `bullet points. fix the hotkey, it's flaky on the legion. bench parakeet. ship it.` | — | `- Fix the hotkey, it's flaky on the legion⏎- Bench parakeet⏎- Ship it` | sentence mode (the command ends with `.`, which its `Command` deletion consumes, R2c): items are whole sentences, so the comma stays inside item 1 |
| C124 | L | `bullet points: fix the hotkey ‖0.9s‖ on the legion, bench parakeet` | — | `- Fix the hotkey on the legion⏎- Bench parakeet` | comma mode; in a punctuated transcript the pause never splits an item |
| C125 | L | `i think the hud is fine. number one, the fence. number two, the spool.` | — | `I think the hud is fine.⏎1. The fence⏎2. The spool` | the sentence before the list keeps its `.`; no `LeadIn` patch; G5(d) proves the text before the list is untouched |
| C126 | L | `the parser should end list items with a period` | — | `The parser should end list items with a period.` | `end list` is not at a clause start after a list item, so it's ordinary words; no list, nothing consumed |
| C127 | L | `um, okay, ship it today.` | rule `okay → ""` | `Okay, ship it today.` + `◆1` | `filler.um` removes the leading filler; the first content origin is `okay`, so the user rule that deletes it is held `[dict.user_rule, G0]`, detail `would drop your first word`; the leading `um` doesn't mask the check |
| C128 | L | `Hex, sorry, Inlay should handle this.` | — | *unchanged* + `◆1` | `repair.typed` (Term class) whose X would start at the first content origin: held `[repair.typed, Refusal]` by `Refusal(repair.first_word)`; proposed `Inlay should handle this.` |
| C129 | L | `number one, we rank them. then number two gets the budget and number three waits.` | — | `Number one, we rank them. Then number two gets the budget and number three waits.` | **no list**: three labels, but the span is punctuated, so the ≥ 3-label exception doesn't apply (R2c) and `number two` isn't at a clause start; `style.sentence_case` ×2 |
| C130 | L | `the plan for today, number one, the fence. number two, the spool.` | — | `The plan for today:⏎1. The fence⏎2. The spool` | trigger B; a **firing `LeadIn`**: the lead-in ends with `,`, which becomes `:`; label deletions take their `,`; item-end `.` on item 1; G5(d) ✓ |
| C131 | L | `bullet points. fix the fence. bench parakeet. end list. the hud is still slow.` | — | `- Fix the fence⏎- Bench parakeet⏎⏎The hud is still slow.` | sentence mode; `end list` at a clause start after an item terminates the list and its `EndList` deletion takes its `.`; `ListEnd` before the prose |
| C132 | L | `bullet points. fix the fence. bench parakeet. new paragraph ‖0.4s‖ the hud is still slow.` | — | `- Fix the fence⏎- Bench parakeet⏎⏎The hud is still slow.` | sentence mode; the S2 `new paragraph` command (its right boundary is the ≥ 300 ms pause) ends the list and supplies the break, so no `ListEnd` patch is emitted; item 2's `.` goes because the command ends the list |
| C133 | L | `number one. fix the fence. number two. bench parakeet.` | — | `1. Fix the fence⏎2. Bench parakeet` | trigger B with labels followed by `.`: each `Label` deletion consumes its `.` (R2c); item-end `.` on item 1; the take ends inside the list, so no final period |
| C134 | L | `bullet points. fence, spool, hotkey.` | — | `Bullet points. Fence, spool, hotkey.` | **no list (pinned)**: the command ends with `.`, so sentence mode applies, and there's only one sentence, so one item; comma mode needs `bullet points:`; `style.sentence_case` ×2 |
| C135 | L | `the the the bubble is slow` | — | `The bubble is slow.` | `dup.the` ×2 deletes the **later** copies (R2c); the surviving `The` has source offset 0, which is also the protected first content origin; `style.sentence_case`, `style.final_period` |
| C136 | AIT | `i i think the hud is fine` | — | `i think the hud is fine` | `dup.i` deletes the second `i`; the survivor has source offset 0; AIT keeps lowercase; G0 first-word ✓ |
| C137 | L | `bullet points: sol, gemini, or opus` | — | `Bullet points: sol, gemini, or opus` | comma-mode final item opens with `or`, so the items are alternatives, not a list; the whole list is held `[list.explicit.bullets, Refusal]` by `Refusal(list.alternatives)` and the text stays as said (+ `◆1`); S8 sentence case only (no final period: the take ends inside a list candidate) |
| C138 | V | `bullet points: rune for studio, gpui as the fallback` with `cleanup.lists = labels+commands` | — | `bullet points: rune for studio, gpui as the fallback` | **no list in Verbatim** (M3 integration bug): a saved explicit `cleanup.lists` never formats Verbatim takes (§6.7); identity path |
| C139 | L | `Ghostty renders the terminal on the GPU.` (term `GPUI`) | — | *unchanged* | `GPU` is an ASR acronym, which the S6 gate treats like a common word (S2c finding: it snapped to `GPUI`); identity path |
| C140 | L | `Our ghost story kept the kids awake.` (term `Ghostty`) | — | *unchanged* | `ghost` is common (SCOWL level 20 in the shipped list), so the S6 gate never proposes `Ghostty` (S2c finding on the term-free set); identity path |
| C141 | L | `We should ship hex and inlay today.` | rule `hex and inlay → stuff` | *unchanged* + `◆1` | the user rule would lose two names; G3(a) reports them in ledger order, so the held `[dict.user_rule, G3]` always reads `would lose the name Hex` (bug: G3 grouped the ledger in a hash map, so the detail alternated between `Hex` and `Inlay` from run to run) |
| C144 | L | `The repo I pushed to to test it is private.` | — | *unchanged* | `to` isn't in the dup set (Hex d5ba195) |
| C145 | L | `Turn it on on Monday, what it is is a plain state machine.` | — | *unchanged* | `on`, `is` aren't in the dup set |
| C146 | L | `I told you you were right.` | — | *unchanged* | `you` isn't in the dup set |
| C147 | L | `We we should check the, the metrics and and ship it.` | — | `We should check the metrics and ship it.` | `dup.we`, `dup.the`, `dup.and` (control for C144–C146) |
| C148 | L | `Move it to the twenty first of March.` | — | *unchanged* | S7 2b: tens word before an ordinal (Hex 67507b8) |
| C149 | L | `It is our thirty fifth release, we are two hundred and first in line.` | — | *unchanged* | S7 2b, both forms |
| C150 | L | `twenty seconds later it crashed` | — | `20 seconds later it crashed.` | plural unit still converts (control for C148) |
| C151 | L | `Ship it not Tuesday, sorry, Wednesday.` | — | *unchanged* + `◆1` | S4 negation before X: held `[repair.typed, Refusal]` (Hex b155394) |
| C152 | L | `The meeting is not on Tuesday, sorry, Wednesday.` | — | `The meeting is not on Wednesday.` | `repair.typed`; the negation isn't directly before X (control for C151) |
| C153 | L | `Uh oh, the build is red and he said uh huh.` | — | *unchanged* | S3(a) meant fillers (Inlay cf3e207) |
| C154 | L | `Type the word um here.` | — | *unchanged* | S3(a) mentioned filler |
| C155 | L | `Meet at 10 a.m., then lunch with the U.S. team at 2 p.m. on Friday.` | — | *unchanged* | S0 abbreviations `a.m. p.m. u.s.` (Hex 104a9f1) |
| C156 | L | `We can, uh, ship today from the, um, third floor.` | — | `We can ship today from the third floor.` | S3(a) comma pair after a glue word (Hex d9d0f26) |
| C157 | L | `If we need to, um, we can ship, uh, and then rest.` | — | `If we need to, we can ship, and then rest.` | clause starters keep the comma (control for C156) |

**Re-verification record (round E).** Every case C01–C77 was re-run by hand against the corrected rules in §6.3–§6.5. Corrections: C20 (records its near-miss suggestion), C25 (fires list), C55 (target name, G5 checks), C70, C72, C74, C75 (held entry and `◆1` made explicit), C73 (injection class, so the G5(b) policy is what catches it), C76 (three injections, culprits found from unaligned words), C77 (fixture sentence length, so G5(c) holds). Rule fixes that changed a case's *reasoning* but not its expected text: C04 (current-view sentence starts), C22 and C26 (G3 ledger), C37 (QUANT `percent` consumed by S7), C48 (S4 outcome order), C53 and C55 (validated command spans leave `src′`), C66 (`dont` is NEG on both sides). No case's expected text contradicts its own guards any more.

**R2 record.** C52, C86 and C88 were steno cases and are removed (IDs kept, rows marked). C82 was converted to a non-steno G7 case. C90–C109 are new.

**R2b record.** C90–C109 were re-run against the narrowed S5L rules, split modes, lead-in rule and the first-content-word definition. Expected text changed for C92 and C95 (the lead-in `.` stays); C93 now sets `lists = "labels+commands"` because As I type defaults to `labels`; notes changed for C90, C91, C99, C106 and C108. C110–C128 are new (agent instructions, label false positives, list ends, split modes, `end list` as words, first-content-word holds).

**R2c record.** C90 drops the comma-mode joiner `and` (a final `or` holds the list); C123's note records that the command's `.` is consumed. C129–C136 are new (punctuated ≥ 3-label span, a firing `LeadIn`, `end list` and `new paragraph` terminators, labels followed by `.`, the pinned `bullet points. a, b, c.` case, and stutter survivor offsets).

**Live totals (the one place they're stated; other docs refer here):** 152 live cases in this table (C01–C141 and C144–C157, minus C52, C86, C88; the suite also carries the review cases C142–C143, so `tests/cases.rs` counts 154), 13 property tests (§6.9.4, numbered 1–12 plus 9b), 55 cases in `cleanup-fast`. Suites are generated from this table, never re-listed elsewhere. Two named suites, used by [09-labs.md](09-labs.md) and [10-performance.md](10-performance.md):
- **`cleanup-full`**: every live case. It runs in `cargo test -p parliq-clean` and gates every change to the crate.
- **`cleanup-fast`**: C01–C40 plus C46, C48, C53, C67, C69, C78, C81, C82, C90, C96, C105, C110, C121, C127 and C135, so the quick Labs A/B gate also covers repair, commands, a user-rule hold, G7, the hold-back ladder, one list, one non-list enumeration, an agent instruction that must stay prose, a list followed by prose, the first-word guard and the stutter first-origin rule. (This replaces the round-C name `cleanup-40`.)

### 6.9.4 Property tests (`tests/props.rs`, proptest)

1. **Idempotence.** `clean(clean(x).text) == clean(x).text` for Light and AIT (with `Standalone`). Join is excluded because a second pass would see different context.
2. **Identity.** A Verbatim take with a `Standalone` target returns `Cow::Borrowed`.
3. **No chaining.** For any rules `a → b` and `b → c`, input `a` gives `b`, never `c`.
4. **Filler fuzz.** Insert ` um` / ` uh`, optionally followed by the filler's own `,` (never a preceding comma, and never right after a word's own `,`: S3(a) takes a leading comma with the filler after a glue word, C03, C156), at random word boundaries of clean sentences (no stutter already in them), then run Light. The result equals the Light output of the original sentence.
5. **Negation invariance.** For any input and any config, the canonical negation sequence of `text` equals that of `src′`.
6. **Number invariance.** For any input, `numbers(text) == numbers(src′)`, outside term masks.
7. **Render integrity.** Re-tokenizing `text` always yields origins for every byte (G0 never reports a render bug on generated inputs).
8. **Held never reaches output.** For random inputs, styles, targets and 0–4 random `inject` patches (any stage, class, `bypass_local`), `report.verified` is true (or `path == Verbatim`), `text` equals the render of exactly `applied`, and no held patch's replacement bytes appear at its span in `text`.
9. **No list without a trigger** (R2). Generate enumerations of 2–6 noun phrases joined by `,`, `and`, pauses, ordinals (`first`, `second`), counting words (`one, two`) and single labels, with no command phrase and no in-order label pair at a clause start. In every style, `report.lists == 0`, and every line-leading marker in `text` was already in the source.
9b. **Command words without a boundary stay prose** (R2b). Generate random sentences that contain a command phrase (`bullet points`, `numbered list`, `bullet list`, …) or an imperative/"as" form (`make a list`, `as bullets`) followed by `,`, `;` or a word, at random positions, plus random label words followed by a stop-set word. In every style and every `cleanup.lists` value, `report.lists == 0`.
10. **Fallback keeps holds.** Force the safe-set branch after holding an otherwise allowlisted filler or decorator. The held edit must stay excluded.
11. **First content word survives** (R2, R2b). For random inputs, optionally prefixed by random closed-set fillers, stutters and validated structural instructions, with random user rules (including deletions), random typed repairs at take start and 0–4 random injections, the take's first content origin (§6.5 G0) has an origin in `text`, on the normal path and on every forced fallback rung, unless `path == Verbatim`.
12. **Lists are atomic** (R2, R2b). For random trigger-A and trigger-B inputs with random injections and random trailing prose, either every patch of a list is applied or none is. When applied, each item's tokens in `text` equal the prose rendering of the source item minus consumed tokens, and every token outside the list is unchanged by S5L.

### 6.9.5 Benchmarks (`benches/clean.rs`, criterion)

| Bench | Input | Budget |
|---|---|---|
| `clean/identity_60w` | clean Verbatim take | ≤ 20 µs p95 `[unverified]` |
| `clean/light_320w` | `fixtures/cleanup/braindump_320w.txt` (fillers, 6 terms, 3 numbers, 2 negations) | the `clean.pipeline` budget in [10-performance.md](10-performance.md) §1.2 |
| `clean/ait_320w` | same | same |
| `clean/worst_holdback` | 320 words where every patch is held: 4 loop candidates + 2 fallback rungs, all verified | ≤ 2× the `clean.pipeline` p95 `[unverified]` (rare path) |
| `rules/compile_500` | 500 terms × 4 spellings + 50 rules | ≤ 20 ms `[unverified]` (off main thread) |

---

## 6.10 Implementation notes

- **Word lists.** These are generated by `build.rs` from `assets/wordlists/*.txt` into sorted `&'static str` blobs plus `&'static [u32]` offsets, looked up by binary search:
  - `en_common_20k.txt`: a public-domain frequency list (source recorded in the file header);
  - NEG, QUANT, PRONOUNS, the filler set, the dup set, the determiner block, cue words, year cues, the abbreviations list, and the S5L command phrases, label families and label stop set.

  The tables are clean, file-backed `__TEXT` pages: no dirty memory and no heap, which keeps the idle footprint budget safe. The 20k blob is about 160 KB `[unverified]`.
- **M0 implementation notes** (ADR-037). The shipped common-word list is an interim hand-written list of about 1 350 words (`crates/parliq-clean/src/wordlists/en_common.txt`, embedded with `include_str!` and looked up in a hash set) until the 20k frequency list is sourced; tests pin commonness, so fixtures don't depend on it. The closed sets are small sorted slices scanned linearly (length and first byte reject before any string compare); the tokenizer's per-word flags (NEG, quantifier, pronoun, filler) come from one hash lookup in a table built once from those sets. The phonetic key is an own implementation of the Double Metaphone **primary** code reduced to the rules English vocabulary terms need. G5(d) compares each item's words (case- and punctuation-insensitive) with the source item's surviving words and checks the markers; it doesn't re-render the prose candidate.
- **No regex crate.** Every pattern in §6.3 is a hand-written matcher over `char_indices`. Each is small, testable, and keeps the dependency list to the five crates in §6.2.1.
- **Scratch reuse.** `Scratch` holds `Vec<Token>`, `Vec<Patch>`, `Vec<Protected>`, the alignment buffers and the render `String`. They're cleared, not freed, per take. After a take longer than 2 000 tokens, buffers shrink back to 2 000-token capacity so a long dump doesn't ratchet the agent's footprint (Hex lesson H6).
- **Observability.** One `tracing` span `clean.pipeline` with fields `path`, `applied`, `held`, `rounds`, `candidates`, `verified` and `micros`, plus counters `clean.word_byte_range_fallback`, `clean.word_unaligned`, `clean.special_token_leak`, `clean.list_formatted` and `clean.list_held`. That's the `os_signpost` interval in [10-performance.md](10-performance.md).
- **Persistence.** `parliq-store` stores one `CleanRecord` (§6.2.5) per transcript version, as JSON columns of `transcript_versions` ([02b-data-ipc.md](02b-data-ipc.md) owns the DDL). Re-running cleanup from History uses the stored raw `Transcript`, never the delivered text.
- **Language.** The stage set is chosen from `Transcript.language` (§6.2.6). English (`None`, `en`, `en-*`) runs everything. Any other language (for example the `nl` candidates in [04-models-runtime.md](04-models-runtime.md)) runs S0, S5, S8 spacing and S9 only; S2 commands, S3 fillers, S4 cues, S5L list phrases, S6 snapping (English phonetics), S7 grammar and S8 case rules are English-specific. Guards run unchanged; the English word sets simply match less.
- **What's deliberately not here (v1):** spoken punctuation ("comma"), implicit list detection (enumerations without a command or labels; Inlay `lists.ts`-style grammar stays out), comma insertion (a pause-comma rule is a Labs › Cleanup A/B candidate only), contraction expansion, cleanup rules for languages other than English, and any model in the loop. Explicit lists (S5L) **are** in v1 since R2.

## R2 changes

- Steno-tap drop removed (R2-2): no S1 stage (reserved), no `DropFence` input, no `StenoOutcome`, no `UserAct` authority, no `steno_unapplied`; the safe set and fallback ladder no longer carry steno deletions. C52, C86, C88 removed; C82 converted.
- New stage **S5L** explicit lists (`list.explicit.bullets` / `list.explicit.numbered`), between S5 and S6: command phrase or ≥ 2 in-order labels at a clause start, all-or-nothing hold-back, English-only, never on single-line targets or in Verbatim.
- G5 extended: (a) ignores validated S5L markers, (b) allows S5L marker newlines, new (d) proves item word sequences. G0 gains S5L emit rights and the **first-word survival** check; G7(b)/(d) allow the S5L lead-in colon and markers.
- Enumerations without a trigger stay in the sentence; Parliq still inserts no commas (pause-comma is a Labs A/B candidate).
- Fixtures C90–C109 (lists, non-lists, first words); property tests 9 (no list without trigger), 11 (first word) and 12 (list atomicity) added, 10 reworded; `cleanup-fast` gains C90, C96, C105.
- Shared names for other docs: stage `S5L`, `Reason::List`, `Evidence::ListProof`, `GuardReport.lists`; detail strings `would drop your first word`, `list kept as said`.
- **R2b** (Astra/Fable resolutions R-8–R-13): S5L narrowed (noun commands only, followed by `:` or a sentence end; labels each at a clause start and not followed by a stop-set word; singular `bullet point`), one split mode per list (comma / sentence / unpunctuated pause), new `ListEnd` patch and `end list` terminator, lead-in keeps a model-written `.`, label numeric words are the only S5L exception to `Number` protection, item content follows prose (G5(d) compares against the prose rendering).
- **R2b**: setting `cleanup.lists = off | labels | labels+commands` (Light `labels+commands`, As I type `labels`, Verbatim `off`); first-content-word definition in G0 plus `Refusal(repair.first_word)` in S4; fixtures C110–C128, property test 9b; live totals stated once in §6.9.3 (125 cases, 13 property tests, 54 in `cleanup-fast`).

## R2c changes

- S3 stutter deletes the later copy, so the first origin survives (A3); the validation row and G0 follow.
- S5L: a single `and` opening the final comma item is a joiner (dropped); a final `or` holds the list; `end list` is the only terminator; Command/Label/EndList deletions take the single boundary mark after them and Joiner takes the `,` before it; the ≥ 3-label exception needs an unpunctuated span.
- C129–C136 added; totals now 133 cases, 13 property tests, 55 in `cleanup-fast`.

## M0 implementation changes (2026-11-26)

Found while building `parliq-clean` against this spec and its property tests (ADR-037). Each keeps meaning at least as safe as before.
- **Attribution:** `HeldBy::Guard` is the first guard in G0–G8 order that names the patch, and G7 always sends the chunk to the fallback ladder; patches left out of the returned rung are recorded as held. C69, C76, C78, C81 and C82 now say which guard holds what.
- **Current view:** S3 stutters see through closed-set fillers, and S7 treats a deleted filler inside a number run as transparent and absorbs it, as §6.3 already said stages read the current view. G1 ignores fillers. Without this, cleanup isn't idempotent (property 1).
- **Seams:** filler spans skip whitespace or a comma another patch owns, consecutive S2 commands don't overlap, and the empty S2 replacement at the take's edges is defined exactly.
- **G0:** whitespace-class patches must be whitespace on both sides, glued patch bytes fail G0, and S5–S7 are judged on their whole replacement.
- **Protection:** decorator case-only edits are allowed on `Number`, `Term` and `AsrProperNoun` spans (C117); fillers and the pronoun `I` are never `AsrProperNoun`.
- **Lists:** an S2 `new paragraph` that ends a list removes the last item's `.` (C132, whose input now has the pause its S2 right boundary needs); a held list candidate that ends the take gets no final period (C137, `Refusal(list.alternatives)`).
- **Types:** `RepairClass::NegationDiff`, `Reason::Injected` (fault injection), `CleanInput::lists`, `Target::Caret(CaretView)`, AIT protection-entry patches use `dict.typed`.

## M3 integration (2026-11-26)

Wiring `parliq-clean` into the agent (ADR-056). Nothing in §6.0–§6.10 changes.
- **Where it runs:** on the coordinator thread, on the finalized `Transcript`, before delivery. Only `CleanResult::text` is delivered, and it is always a verified candidate. The `clean.pipeline` signpost wraps the call.
- **Style at key-down:** the delivery owner freezes the frontmost app at the physical press (06). The coordinator resolves the style from that bundle id through 02b's `per_app_style` table (exact match, else `default_style`), and `cleanup.lists` falls back to the style default (§6.7). Until Settings exist, the agent uses 02b's revision-1 defaults.
- **Target:** `Target::Standalone { single_line: false }` until 06's prepared delivery passes a `CaretContext`. Without caret context there is no S9 leading space, and no guessed single-line refusal for S2/S5L.
- **Rules:** `Rules::compile(&[], &[])` until Vocabulary lands. The compiled rules hash is stored in the take's resolved settings and in `CleanRecord.rules_revision`; `takes.rule_revision_id` stays a `rule_revisions` row id.
- **Persistence:** the `CleanRecord` goes into `transcript_versions.clean_record_json` and `clean_text`, and the resolved style goes into `takes.resolved_settings_json`, all through the never-blocking store queue.
- **Verbatim never lists:** S5L and its validation are skipped in Verbatim even when `cleanup.lists` is set explicitly (C138). Before this, a saved `labels+commands` would have formatted Verbatim takes.
- **Bench:** `light_320w` p95 is ≈ 0.55 ms on desk-1 (Ryzen 5 7600X) and ≈ 0.47 ms on mini-m4 (M4, loaded host). The M1 Pro gate (`cleanup-microbench`) is still to run. The Myers trace keeps only the diagonals each step can read, so G2(b), G5(c) and G8's alignment is O(D²) in memory.

