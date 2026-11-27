//! Cleanup-owned shared types (07 · Cleanup and guards §6.2.5): `Patch`, `HeldBack`,
//! `CleanRecord`, `GuardReport` and friends. Store, Studio and Labs read these
//! without linking the `parliq-clean` pipeline.
//!
//! All `SrcSpan`s are byte ranges in the S0-normalised source (`CleanRecord::source`).

use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

/// Byte range in the S0 output (`CleanRecord::source`). An empty span is an insertion point.
pub type SrcSpan = Range<u32>;

/// Stable vocabulary term id (02b `terms.id`, positive).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TermId(pub u32);

/// Stable user replacement rule id (02b `user_rules.id`, positive).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UserRuleId(pub u32);

// ── Vocabulary (07 §6.2.3, 02b `terms` / `user_rules`) ──────────────────────────────

/// One vocabulary term (02b `terms`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermSpec {
    pub id: TermId,
    /// e.g. "T3 Code".
    pub canonical: String,
    /// As-I-type form, e.g. "t3code".
    pub typed: Option<String>,
    /// At most 8, e.g. ["t three code", "tea three code"].
    pub sounds_like: Vec<String>,
    /// Emit exactly `canonical` in every style.
    pub keep_case: bool,
    /// The user marks this term's spellings as risky.
    pub force_risky: bool,
}

/// A whole-word, case-insensitive user replacement rule (02b `user_rules`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRuleSpec {
    pub id: UserRuleId,
    pub from: String,
    pub to: String,
}

/// A term as the user enters it: [`TermSpec`] without the store-assigned id (02b `NewTerm`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTerm {
    pub canonical: String,
    pub typed: Option<String>,
    pub sounds_like: Vec<String>,
    pub keep_case: bool,
    pub force_risky: bool,
}

impl NewTerm {
    pub fn with_id(self, id: TermId) -> TermSpec {
        TermSpec {
            id,
            canonical: self.canonical,
            typed: self.typed,
            sounds_like: self.sounds_like,
            keep_case: self.keep_case,
            force_risky: self.force_risky,
        }
    }
}

/// One change to the vocabulary library (02b `VocabularyEdit`). Every saved batch of
/// edits writes one new `rule_revisions` snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum VocabularyEdit {
    AddTerm(NewTerm),
    UpdateTerm(TermSpec),
    DeleteTerm(TermId),
    AddRule { from: String, to: String },
    UpdateRule(UserRuleSpec),
    DeleteRule(UserRuleId),
}

/// A library row with its own revision (02b `VocabularyEntry`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum VocabularyEntry {
    Term { term: TermSpec, revision: u64 },
    Rule { rule: UserRuleSpec, revision: u64 },
}

/// Who a compiled vocabulary key belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Owner {
    Term(TermId),
    UserRule(UserRuleId),
}

/// A vocabulary entry that compiles but deserves a look (07 §6.2.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RulesWarning {
    RiskySpelling { term: TermId, spelling: String },
    ContainsNegation { owner: Owner, key: String },
    ContainsNumber { owner: Owner, key: String },
    ChangesPronoun { owner: Owner, key: String },
    ChangesQuantifier { owner: Owner, key: String },
}

/// Index of a patch in emission order within one take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PatchId(pub u16);

/// Pipeline order. S1 is reserved (removed in R2); S5L runs between S5 and S6.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Stage {
    S2Command,
    S3Filler,
    S4Repair,
    S5Dictionary,
    S5List,
    S6Snap,
    S7Number,
    S8Style,
    S9Join,
}

impl Stage {
    /// S8 and S9 are decorators: recomputed every hold-back round.
    pub fn is_decorator(self) -> bool {
        matches!(self, Stage::S8Style | Stage::S9Join)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PatchClass {
    /// Spaces only (S8 spacing, S9 join space).
    Whitespace,
    /// Same word: case, apostrophe, terminal '.', term recase.
    Orthographic,
    /// Removes tokens.
    Deletion,
    /// Different tokens (dictionary, snap, user rule).
    Lexical,
    /// Spoken number to digits (S7 only).
    Numeric,
    /// Line / paragraph breaks and list markers.
    Structural,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Authority {
    /// Built-in rule.
    Rule,
    /// User-authored vocabulary spelling or replacement rule: guarded like `Rule`, G4-exempt.
    UserRule,
    /// An edit proven by a structural check (S4 typed repair, S5L explicit list).
    Verified,
}

/// Rule identifier such as `filler.um` or `itn.cardinal`.
///
/// Built-in ids are `Cow::Borrowed` consts. Ids read back from JSON are owned and
/// validated against `[a-z0-9_]+(\.[a-z0-9_]+)*`, at most 64 bytes. Unknown but
/// well-formed ids are kept verbatim.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(transparent)]
pub struct RuleId(pub Cow<'static, str>);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid rule id {0:?}: expected [a-z0-9_]+(.[a-z0-9_]+)*, at most 64 bytes")]
pub struct RuleIdError(pub String);

impl RuleId {
    pub const fn borrowed(s: &'static str) -> Self {
        Self(Cow::Borrowed(s))
    }

    pub fn parse(s: impl Into<String>) -> Result<Self, RuleIdError> {
        let s = s.into();
        if Self::valid(&s) {
            Ok(Self(Cow::Owned(s)))
        } else {
            Err(RuleIdError(s))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn valid(s: &str) -> bool {
        s.len() <= 64
            && !s.is_empty()
            && s.split('.').all(|seg| {
                !seg.is_empty()
                    && seg
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RuleId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        RuleId::parse(s).map_err(serde::de::Error::custom)
    }
}

/// Built-in rule ids used by `parliq-clean` (07 §6.3).
pub mod rules {
    use super::RuleId;

    pub const CMD_NEW_LINE: RuleId = RuleId::borrowed("cmd.new_line");
    pub const CMD_NEW_PARAGRAPH: RuleId = RuleId::borrowed("cmd.new_paragraph");

    pub const FILLER_UM: RuleId = RuleId::borrowed("filler.um");
    pub const FILLER_UMM: RuleId = RuleId::borrowed("filler.umm");
    pub const FILLER_UH: RuleId = RuleId::borrowed("filler.uh");
    pub const FILLER_UHH: RuleId = RuleId::borrowed("filler.uhh");
    pub const FILLER_ERM: RuleId = RuleId::borrowed("filler.erm");
    pub const FILLER_ER: RuleId = RuleId::borrowed("filler.er");
    pub const FILLER_AH: RuleId = RuleId::borrowed("filler.ah");

    pub const DUP_THE: RuleId = RuleId::borrowed("dup.the");
    pub const DUP_A: RuleId = RuleId::borrowed("dup.a");
    pub const DUP_AN: RuleId = RuleId::borrowed("dup.an");
    pub const DUP_I: RuleId = RuleId::borrowed("dup.i");
    pub const DUP_TO: RuleId = RuleId::borrowed("dup.to");
    pub const DUP_OF: RuleId = RuleId::borrowed("dup.of");
    pub const DUP_AND: RuleId = RuleId::borrowed("dup.and");
    pub const DUP_WE: RuleId = RuleId::borrowed("dup.we");
    pub const DUP_YOU: RuleId = RuleId::borrowed("dup.you");
    pub const DUP_MY: RuleId = RuleId::borrowed("dup.my");
    pub const DUP_IT: RuleId = RuleId::borrowed("dup.it");
    pub const DUP_IN: RuleId = RuleId::borrowed("dup.in");
    pub const DUP_ON: RuleId = RuleId::borrowed("dup.on");
    pub const DUP_IS: RuleId = RuleId::borrowed("dup.is");

    pub const REPAIR_TYPED: RuleId = RuleId::borrowed("repair.typed");
    pub const REPAIR_NEGATION_DIFF: RuleId = RuleId::borrowed("repair.negation_diff");
    pub const REPAIR_FIRST_WORD: RuleId = RuleId::borrowed("repair.first_word");

    pub const DICT_SOUNDS_LIKE: RuleId = RuleId::borrowed("dict.sounds_like");
    pub const DICT_RECASE: RuleId = RuleId::borrowed("dict.recase");
    pub const DICT_TYPED: RuleId = RuleId::borrowed("dict.typed");
    pub const DICT_USER_RULE: RuleId = RuleId::borrowed("dict.user_rule");

    pub const LIST_BULLETS: RuleId = RuleId::borrowed("list.explicit.bullets");
    pub const LIST_NUMBERED: RuleId = RuleId::borrowed("list.explicit.numbered");
    pub const LIST_SINGLE_LINE: RuleId = RuleId::borrowed("list.single_line");
    pub const LIST_ALTERNATIVES: RuleId = RuleId::borrowed("list.alternatives");

    pub const SNAP_PHONETIC: RuleId = RuleId::borrowed("snap.phonetic");

    pub const ITN_CARDINAL: RuleId = RuleId::borrowed("itn.cardinal");
    pub const ITN_DECIMAL: RuleId = RuleId::borrowed("itn.decimal");
    pub const ITN_PERCENT: RuleId = RuleId::borrowed("itn.percent");
    pub const ITN_YEAR: RuleId = RuleId::borrowed("itn.year");
    pub const ITN_MAGNITUDE: RuleId = RuleId::borrowed("itn.magnitude");

    pub const STYLE_SPACING: RuleId = RuleId::borrowed("style.spacing");
    pub const STYLE_SENTENCE_CASE: RuleId = RuleId::borrowed("style.sentence_case");
    pub const STYLE_PRONOUN_I: RuleId = RuleId::borrowed("style.pronoun_i");
    pub const STYLE_FINAL_PERIOD: RuleId = RuleId::borrowed("style.final_period");
    pub const STYLE_PARAGRAPH: RuleId = RuleId::borrowed("style.paragraph");
    pub const STYLE_LOWERCASE: RuleId = RuleId::borrowed("style.lowercase");
    pub const STYLE_APOSTROPHE_STRIP: RuleId = RuleId::borrowed("style.apostrophe_strip");
    pub const STYLE_DROP_FINAL_PERIOD: RuleId = RuleId::borrowed("style.drop_final_period");

    pub const JOIN_SPACE: RuleId = RuleId::borrowed("join.space");
    pub const JOIN_CASE: RuleId = RuleId::borrowed("join.case");

    /// Fault injection (tests and the `fault-inject` feature only).
    pub const TEST_INJECT: RuleId = RuleId::borrowed("test.inject");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Command {
    NewLine,
    NewParagraph,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RepairClass {
    Number,
    Weekday,
    Month,
    DayPart,
    Term,
    Version,
    /// The S4 negation-difference shape ("can, sorry, can't"); always emitted held.
    NegationDiff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TermVia {
    Spelling,
    Canonical,
    Typed,
    Snap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NumKind {
    Cardinal,
    Decimal,
    Percent,
    Year,
    Magnitude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListKind {
    Bullets,
    Numbered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListRole {
    Command,
    Label,
    Joiner,
    EndList,
    ItemEnd,
    LeadIn,
    Marker,
    ListEnd,
}

bitflags::bitflags! {
    /// The S8 operations merged into one per-token patch (07 §S8 "One patch per token").
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct StyleOp: u16 {
        const SENTENCE_CASE = 1 << 0;
        const PRONOUN_I = 1 << 1;
        const FINAL_PERIOD = 1 << 2;
        const LOWERCASE = 1 << 3;
        const APOSTROPHE_STRIP = 1 << 4;
        const DROP_FINAL_PERIOD = 1 << 5;
        const SPACING = 1 << 6;
        const PARAGRAPH = 1 << 7;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JoinOp {
    LeadingSpace,
    TrailingSpace,
    FirstLetterCase,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reason {
    Command(Command),
    Filler,
    Stutter,
    Repair {
        abandoned: SrcSpan,
        cue: Box<str>,
        class: RepairClass,
    },
    Term {
        term: TermId,
        via: TermVia,
    },
    UserRule {
        rule: UserRuleId,
    },
    /// `value` as rendered, e.g. "2.5", "2024".
    Number {
        value: Box<str>,
        kind: NumKind,
    },
    List {
        list: u8,
        kind: ListKind,
        role: ListRole,
    },
    Style(StyleOp),
    Join(JoinOp),
    /// Fault injection only.
    Injected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListTrigger {
    Command,
    Labels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListMode {
    Comma,
    Sentence,
    Pause,
    Labels,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Evidence {
    Confidence(f32),
    Phonetic {
        score: f32,
        phon: f32,
        orth: f32,
    },
    NumberProof {
        parsed: Box<str>,
        rendered: Box<str>,
        reparsed: Box<str>,
        verbalised: Box<str>,
    },
    Pause {
        samples: u64,
    },
    ListProof {
        trigger: ListTrigger,
        mode: ListMode,
        items: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub id: PatchId,
    pub span: SrcSpan,
    /// "" for a deletion.
    pub replacement: Box<str>,
    pub stage: Stage,
    pub rule: RuleId,
    pub class: PatchClass,
    pub authority: Authority,
    pub reason: Reason,
    pub evidence: Option<Evidence>,
}

impl Patch {
    /// The S5L list index this patch belongs to, if any.
    pub fn list_index(&self) -> Option<u8> {
        match self.reason {
            Reason::List { list, .. } => Some(list),
            _ => None,
        }
    }
}

/// What the protection map marks as untouchable (07 §6.2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtectedKind {
    Negation,
    Quantifier,
    Number,
    Term,
    Quote,
    Code,
    AsrProperNoun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GuardId {
    G0Provenance,
    G1Numbers,
    G2Negations,
    G3Names,
    G4Pronouns,
    G5Structure,
    G6Verbatim,
    G7Answered,
    G8Survival,
}

impl GuardId {
    pub const ALL: [GuardId; 9] = [
        GuardId::G0Provenance,
        GuardId::G1Numbers,
        GuardId::G2Negations,
        GuardId::G3Names,
        GuardId::G4Pronouns,
        GuardId::G5Structure,
        GuardId::G6Verbatim,
        GuardId::G7Answered,
        GuardId::G8Survival,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    /// Short label used in fixtures and logs: `G0` … `G8`.
    pub fn short(self) -> &'static str {
        ["G0", "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8"][self as usize]
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum HeldBy {
    Protect(ProtectedKind),
    Guard(GuardId),
    Refusal(RuleId),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldBack {
    pub patch: Patch,
    pub by: HeldBy,
    /// One human line from 07 §6.6, e.g. "would drop your first word".
    pub detail: Box<str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CleanPath {
    /// Zero patches emitted (applied or held).
    Identity,
    /// A verified candidate (may include held patches).
    Patched,
    /// The verified safe set (07 §6.4 fallback).
    SafeSet,
    /// Pipeline bug: plain source (see report).
    Verbatim,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum SuggestionWhy {
    RiskyNoConfidence,
    SnapBelowGate { score: f32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub span: SrcSpan,
    pub term: TermId,
    pub why: SuggestionWhy,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GuardReport {
    /// Verified renders performed, summed over chunks (≤ 6 per chunk).
    pub candidates: u16,
    pub rounds: u8,
    pub chunks: u16,
    /// The returned text passed G0–G8 (false only on `Verbatim`).
    pub verified: bool,
    pub ran: [bool; 9],
    pub failed: [u16; 9],
    /// S5L lists present in the returned text.
    pub lists: u8,
    pub pipeline_bug: Option<Box<str>>,
    pub micros: u32,
}

/// The persisted, owned cleanup record. 02b maps it to `transcript_versions` JSON columns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CleanRecord {
    pub source: String,
    pub text: String,
    pub path: CleanPath,
    pub applied: Vec<Patch>,
    pub held_back: Vec<HeldBack>,
    pub suggestions: Vec<Suggestion>,
    pub heard_nothing: bool,
    pub report: GuardReport,
    pub rules_revision: u64,
    pub language: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 07 §6.2.5: RuleId read back from SQLite JSON validates its grammar.
    #[test]
    fn rule_id_validates_on_deserialize() {
        let cases = [
            (r#""filler.um""#, true),
            (r#""list.explicit.numbered""#, true),
            (r#""some.future_rule2""#, true),
            (r#""Filler.um""#, false),
            (r#""filler..um""#, false),
            (r#""""#, false),
            (r#"".lead""#, false),
            (r#""a b""#, false),
        ];
        for (json, ok) in cases {
            assert_eq!(serde_json::from_str::<RuleId>(json).is_ok(), ok, "{json}");
        }
        let long = format!("\"{}\"", "a".repeat(65));
        assert!(serde_json::from_str::<RuleId>(&long).is_err());
    }
}
