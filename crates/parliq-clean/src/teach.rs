//! Teach from History and the Vocabulary tab's verdicts (13 §2.12, §3.3.3; 01 AC-14.1).
//!
//! Three pure pieces, shared by the agent (which serves 02b `TeachPreview`) and Studio
//! (which shows the gate's decision while the user types):
//! - [`teach_edit`] turns "heard X, should be Y" into the one [`VocabularyEdit`] to save:
//!   a new term with X as its sounds-like spelling, or X added to the term already named Y.
//! - [`apply_edit`] applies an edit to a library in memory, as the store will, so the
//!   candidate compiles (and fails) before anything is saved.
//! - [`check_term`] and [`check_heard`] say in words what S5's risky-spelling rule, S6's
//!   common-word gate and its ASR-acronym rule (ADR-071) decide for a term.
//! - [`replay`] cleans stored raw transcripts with the current and the candidate rules and
//!   returns the takes whose text would change ("would change N takes"). It covers
//!   cleanup only (S5 spellings and recasing, S6 snapping, rules): the engine's S2c bias
//!   needs the audio and the model, so a replay can't show it.

use crate::rules::fold_key;
use crate::{CleanConfig, CleanInput, CommonWords, Lists, Rules, Scratch, Style, Target};
use parliq_core::Transcript;
use parliq_core::text::{
    NewTerm, Owner, RulesWarning, TermId, TermSpec, UserRuleId, UserRuleSpec, VocabularyEdit,
};

/// The edit that teaches `heard` → `canonical`: the term already named `canonical` (folded)
/// gains `heard` as a sounds-like spelling, else a new term is added with it. A `heard`
/// that folds to the term's own name or typed form adds no spelling (S5 recases the name).
pub fn teach_edit(
    library: &[TermSpec],
    heard: &str,
    canonical: &str,
    typed: Option<&str>,
    keep_case: bool,
) -> VocabularyEdit {
    let heard = heard.trim();
    let canonical = canonical.trim();
    let typed = typed.map(str::trim).filter(|t| !t.is_empty());
    let fc = fold_key(canonical);
    let names = |t: Option<&str>| {
        let mut v = vec![fc.clone()];
        v.extend(t.map(fold_key));
        v
    };
    let fh = fold_key(heard);
    if let Some(existing) = library.iter().find(|t| fold_key(&t.canonical) == fc) {
        let mut t = existing.clone();
        let own = names(t.typed.as_deref());
        if !fh.is_empty() && !own.contains(&fh) && !t.sounds_like.iter().any(|s| fold_key(s) == fh)
        {
            t.sounds_like.push(heard.to_owned());
        }
        if typed.is_some() {
            t.typed = typed.map(str::to_owned);
        }
        t.keep_case |= keep_case;
        return VocabularyEdit::UpdateTerm(t);
    }
    let own = names(typed);
    VocabularyEdit::AddTerm(NewTerm {
        canonical: canonical.to_owned(),
        typed: typed.map(str::to_owned),
        sounds_like: if fh.is_empty() || own.contains(&fh) {
            Vec::new()
        } else {
            vec![heard.to_owned()]
        },
        keep_case,
        force_risky: false,
    })
}

/// An edit that names a row the library doesn't have.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("no such {0} in the vocabulary")]
pub struct MissingRow(pub &'static str);

/// `edit` applied to a library in memory, as the store applies it (new rows get the next
/// id). The result still has to compile: pass it to [`Rules::compile`].
pub fn apply_edit(
    terms: &[TermSpec],
    rules: &[UserRuleSpec],
    edit: &VocabularyEdit,
) -> Result<(Vec<TermSpec>, Vec<UserRuleSpec>), MissingRow> {
    let mut terms = terms.to_vec();
    let mut rules = rules.to_vec();
    match edit {
        VocabularyEdit::AddTerm(t) => {
            let id = terms.iter().map(|t| t.id.0).max().unwrap_or(0) + 1;
            terms.push(t.clone().with_id(TermId(id)));
        }
        VocabularyEdit::UpdateTerm(t) => {
            let slot = terms
                .iter_mut()
                .find(|x| x.id == t.id)
                .ok_or(MissingRow("term"))?;
            *slot = t.clone();
        }
        VocabularyEdit::DeleteTerm(id) => {
            let n = terms.len();
            terms.retain(|t| t.id != *id);
            if terms.len() == n {
                return Err(MissingRow("term"));
            }
        }
        VocabularyEdit::AddRule { from, to } => {
            let id = rules.iter().map(|r| r.id.0).max().unwrap_or(0) + 1;
            rules.push(UserRuleSpec {
                id: UserRuleId(id),
                from: from.clone(),
                to: to.clone(),
            });
        }
        VocabularyEdit::UpdateRule(r) => {
            let slot = rules
                .iter_mut()
                .find(|x| x.id == r.id)
                .ok_or(MissingRow("user rule"))?;
            *slot = r.clone();
        }
        VocabularyEdit::DeleteRule(id) => {
            let n = rules.len();
            rules.retain(|r| r.id != *id);
            if rules.len() == n {
                return Err(MissingRow("user rule"));
            }
        }
    }
    Ok((terms, rules))
}

/// What the gates decide for one heard form (a sounds-like spelling, or the span the user
/// selected in a take).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeardGate {
    /// Not a common word: S5 replaces it exactly and S6 may snap near misses.
    Safe,
    /// The term's own name (or typed form): S5 restores its case; nothing to learn.
    Name,
    /// A common single word: S5 replaces it only when the model marked the word unsure,
    /// and S6 never snaps a common word (07 §S5 risky spellings, §S6 gate).
    Common,
    /// Marked risky by hand (`force_risky`): treated like a common word.
    ForcedRisky,
    /// Spelled in capitals as heard (`GPU`): S6 never snaps an ASR acronym (ADR-071);
    /// as a sounds-like spelling S5 still replaces it exactly.
    Acronym,
    /// Fewer than 2 letters or digits: the compiler refuses it.
    TooShort,
}

impl HeardGate {
    /// One line for the teach sheet and the Vocabulary list (13 §3.3.3).
    pub fn line(&self, heard: &str) -> String {
        let h = heard.trim();
        match self {
            HeardGate::Safe => format!("\"{h}\" is not a common word: safe"),
            HeardGate::Name => format!("\"{h}\" is the name itself: its case is restored"),
            HeardGate::Common => format!(
                "⚠ \"{h}\" is a common word: too common to snap; applies only when the model is unsure"
            ),
            HeardGate::ForcedRisky => {
                format!("⚠ \"{h}\" is marked risky: applies only when the model is unsure")
            }
            HeardGate::Acronym => format!(
                "\"{h}\" was heard as an acronym: never snapped; replaced only as typed here"
            ),
            HeardGate::TooShort => {
                format!("\"{h}\" is too short: a spelling needs 2 letters or digits")
            }
        }
    }

    /// The gate holds the form back unless the model reports low confidence. The daily
    /// models (Core ML, ORT) report none, so for them it never applies (ADR-071).
    pub fn needs_confidence(&self) -> bool {
        matches!(self, HeardGate::Common | HeardGate::ForcedRisky)
    }
}

/// The gate for `heard` taught to a term named `canonical` (typed form `typed`). Case
/// matters only for the acronym rule: `GPU` as selected in a take is an acronym, `gpu` is not.
pub fn check_heard(
    heard: &str,
    canonical: &str,
    typed: Option<&str>,
    force_risky: bool,
    common: &CommonWords,
) -> HeardGate {
    let k = fold_key(heard);
    if k.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
        return HeardGate::TooShort;
    }
    if k == fold_key(canonical) || typed.is_some_and(|t| fold_key(t) == k) {
        return HeardGate::Name;
    }
    if force_risky {
        return HeardGate::ForcedRisky;
    }
    if !k.contains(' ') && common.contains(&k) {
        return HeardGate::Common;
    }
    let letters = heard.chars().filter(|c| c.is_alphabetic()).count();
    if letters >= 2 && !heard.chars().any(char::is_lowercase) {
        return HeardGate::Acronym;
    }
    HeardGate::Safe
}

/// What the gates decide for a stored term: its name, and each sounds-like spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermCheck {
    /// The folded name is a common single word: S5 restores its case only when the model
    /// capitalised it or the name has several words (07 §S5 recase rule).
    pub common_name: bool,
    pub spellings: Vec<(String, HeardGate)>,
}

impl TermCheck {
    /// Ash lines under the term's row: only what isn't plain "safe".
    pub fn notes(&self, canonical: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.common_name {
            out.push(format!(
                "\"{}\" is a common word: its case is restored only when the model capitalised it",
                canonical.trim()
            ));
        }
        out.extend(
            self.spellings
                .iter()
                .filter(|(_, g)| *g != HeardGate::Safe)
                .map(|(s, g)| g.line(s)),
        );
        out
    }

    /// Any spelling that needs a confidence the daily model doesn't report.
    pub fn risky(&self) -> bool {
        self.spellings.iter().any(|(_, g)| g.needs_confidence())
    }
}

/// [`TermCheck`] for a term (stored, or being edited).
pub fn check_term(
    canonical: &str,
    typed: Option<&str>,
    sounds_like: &[String],
    force_risky: bool,
    common: &CommonWords,
) -> TermCheck {
    let fc = fold_key(canonical);
    TermCheck {
        common_name: !fc.contains(' ') && common.contains(&fc),
        spellings: sounds_like
            .iter()
            .map(|s| {
                (
                    s.clone(),
                    check_heard(s, canonical, typed, force_risky, common),
                )
            })
            .collect(),
    }
}

/// A compile warning in the user's words (13 §3.3.3: an ash line under the row).
pub fn warning_line(w: &RulesWarning) -> String {
    let key = |o: &Owner, k: &str| match o {
        Owner::Term(_) => format!("\"{k}\""),
        Owner::UserRule(_) => format!("rule \"{k}\""),
    };
    match w {
        RulesWarning::RiskySpelling { spelling, .. } => HeardGate::Common.line(spelling),
        RulesWarning::ContainsNegation { owner, key: k } => {
            format!(
                "{} contains a negation: guards check every use",
                key(owner, k)
            )
        }
        RulesWarning::ContainsNumber { owner, key: k } => {
            format!(
                "{} adds or changes a number: guards check every use",
                key(owner, k)
            )
        }
        RulesWarning::ChangesPronoun { owner, key: k } => {
            format!(
                "{} changes a pronoun: guards check every use",
                key(owner, k)
            )
        }
        RulesWarning::ChangesQuantifier { owner, key: k } => {
            format!(
                "{} changes a quantifier: guards check every use",
                key(owner, k)
            )
        }
    }
}

/// One stored take to replay, with its frozen cleanup inputs.
pub struct ReplayItem<'a, K> {
    pub key: K,
    pub transcript: &'a Transcript,
    pub style: Style,
    pub lists: Option<Lists>,
    pub config: &'a CleanConfig,
}

/// A take whose cleaned text differs under the candidate rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change<K> {
    pub key: K,
    /// Cleaned with the current rules.
    pub before: String,
    /// Cleaned with the candidate rules.
    pub after: String,
}

/// Cleans every item with `current` and `candidate` (the same style, lists and config, the
/// standalone target, as History re-runs use) and returns the ones whose text differs,
/// in input order. Both sides are replayed, so an older take's stored text (an older
/// model, settings or cleanup) never counts as a change the edit makes. `between` runs
/// after each item (the agent yields to live dictation there).
pub fn replay<'a, K>(
    items: impl IntoIterator<Item = ReplayItem<'a, K>>,
    current: &Rules,
    candidate: &Rules,
    mut between: impl FnMut(),
) -> Vec<Change<K>> {
    let mut scratch = Scratch::new();
    let mut out = Vec::new();
    for it in items {
        let input = CleanInput {
            transcript: it.transcript,
            style: it.style,
            target: Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: it.lists,
        };
        let after = crate::clean(&input, candidate, it.config, &mut scratch)
            .text
            .into_owned();
        let before = crate::clean(&input, current, it.config, &mut scratch)
            .text
            .into_owned();
        if before != after {
            out.push(Change {
                key: it.key,
                before,
                after,
            });
        }
        between();
    }
    out
}

/// Bounded before/after excerpts around the first and last differing characters, with
/// `context` characters either side (02b `TeachChange` carries excerpts, not whole texts).
/// Cuts are marked with `…`.
pub fn excerpt(before: &str, after: &str, context: usize) -> (String, String) {
    let b: Vec<char> = before.chars().collect();
    let a: Vec<char> = after.chars().collect();
    let head = b.iter().zip(&a).take_while(|(x, y)| x == y).count();
    let tail = b[head..]
        .iter()
        .rev()
        .zip(a[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let cut = |s: &[char]| {
        let from = head.saturating_sub(context);
        let to = (s.len() - tail + context).min(s.len());
        let mut out = String::new();
        if from > 0 {
            out.push('…');
        }
        out.extend(&s[from..to]);
        if to < s.len() {
            out.push('…');
        }
        out
    };
    (cut(&b), cut(&a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::{SampleIndex, WordToken};

    fn tr(text: &str) -> Transcript {
        Transcript {
            text: text.into(),
            words: Vec::new(),
            language: None,
            audio_end: SampleIndex(0),
            fallback_reason: None,
            stats: Default::default(),
        }
    }

    /// Words with byte ranges and one confidence, so S5's risky path and S6's LOW_CONF gate
    /// can be exercised (the daily models report none).
    fn tr_conf(text: &str, low: &str) -> Transcript {
        let mut words = Vec::new();
        let mut at = 0u32;
        for w in text.split(' ') {
            let start = at;
            at += w.len() as u32;
            let bare = w.trim_end_matches(['.', ',']);
            words.push(WordToken {
                text: bare.into(),
                byte_range: Some(start..start + bare.len() as u32),
                samples: None,
                confidence: Some(if bare == low { 0.2 } else { 0.95 }),
                alternates: Default::default(),
                flags: Default::default(),
                speaker: None,
            });
            at += 1;
        }
        Transcript { words, ..tr(text) }
    }

    fn term(id: u32, canonical: &str, sounds: &[&str]) -> TermSpec {
        TermSpec {
            id: TermId(id),
            canonical: canonical.into(),
            typed: None,
            sounds_like: sounds.iter().map(|s| (*s).into()).collect(),
            keep_case: false,
            force_risky: false,
        }
    }

    fn compile(terms: &[TermSpec]) -> Rules {
        match Rules::compile(terms, &[]) {
            Ok((r, _)) => r,
            Err(e) => panic!("compile: {e:?}"),
        }
    }

    // Protects AC-14.1 and the M4 exit row ("teaching a term fixes it in the preview before
    // saving"): each row teaches heard → canonical against a library, replays History
    // through cleanup with the candidate rules, and names which takes change and to what.
    #[test]
    fn teach_preview_fixtures() {
        struct Row {
            id: &'static str,
            library: Vec<TermSpec>,
            heard: &'static str,
            canonical: &'static str,
            history: Vec<Transcript>,
            /// (index into history, expected after-text)
            changed: Vec<(usize, &'static str)>,
        }
        let rows = vec![
            Row {
                // The misheard name in the taught take and in an earlier one is fixed; a
                // near-miss common phrase stays as said.
                id: "TP1 misheard name fixed in every take that has it",
                library: vec![],
                heard: "Ghosty",
                canonical: "Ghostty",
                history: vec![
                    tr("Open a new tab in Ghosty and run the tests."),
                    tr("Our ghost story kept the kids awake."),
                    tr("I restarted ghosty twice."),
                ],
                changed: vec![
                    (0, "Open a new tab in Ghostty and run the tests."),
                    (2, "I restarted Ghostty twice."),
                ],
            },
            Row {
                // A two-word heard form (S5 multi-word spelling).
                id: "TP2 two-word heard form",
                library: vec![],
                heard: "oh marky",
                canonical: "Omarchy",
                history: vec![tr("Install oh marky on the laptop."), tr("Hello world.")],
                changed: vec![(0, "Install Omarchy on the laptop.")],
            },
            Row {
                // A common heard word without confidences: held (S5 risky, S6 gate), so the
                // preview is honest and shows nothing (ADR-071).
                id: "TP3 common word without confidence changes nothing",
                library: vec![],
                heard: "ruin",
                canonical: "Rune",
                history: vec![tr("Don't ruin the build.")],
                changed: vec![],
            },
            Row {
                // The same common word, marked unsure by a model that reports confidence.
                id: "TP4 common word the model was unsure of",
                library: vec![],
                heard: "ruin",
                canonical: "Rune",
                history: vec![tr_conf("I wrote it in ruin today.", "ruin")],
                changed: vec![(0, "I wrote it in Rune today.")],
            },
            Row {
                // Teaching a second spelling to an existing term updates it; the takes the
                // first spelling already fixes don't count.
                id: "TP5 existing term gains a spelling",
                library: vec![term(1, "Parliq", &["par lick"])],
                heard: "parlay",
                canonical: "parliq",
                history: vec![tr("The par lick build is fine."), tr("Ship parlay today.")],
                changed: vec![(1, "Ship Parliq today.")],
            },
            Row {
                // An ASR acronym is never snapped (ADR-071), but as a sounds-like spelling
                // it's an exact replacement.
                id: "TP6 acronym as a spelling",
                library: vec![],
                heard: "GPU",
                canonical: "GPUI",
                history: vec![tr("Render it with GPU first.")],
                changed: vec![(0, "Render it with GPUI first.")],
            },
        ];
        let cfg = CleanConfig::default();
        for r in rows {
            let lib_rules = compile(&r.library);
            let edit = teach_edit(&r.library, r.heard, r.canonical, None, false);
            let (terms, rules) = apply_edit(&r.library, &[], &edit).unwrap_or_default();
            let candidate = match Rules::compile(&terms, &rules) {
                Ok((c, _)) => c,
                Err(e) => panic!("{}: candidate compile: {e:?}", r.id),
            };
            let items = r.history.iter().enumerate().map(|(i, t)| ReplayItem {
                key: i,
                transcript: t,
                style: Style::Light,
                lists: None,
                config: &cfg,
            });
            let got: Vec<(usize, String)> = replay(items, &lib_rules, &candidate, || {})
                .into_iter()
                .map(|c| (c.key, c.after))
                .collect();
            let want: Vec<(usize, String)> =
                r.changed.iter().map(|(i, s)| (*i, (*s).into())).collect();
            assert_eq!(got, want, "{}", r.id);
        }
    }

    // Protects 13 §3.3.3 (the teach sheet's safety line) and ADR-071 (common words never
    // snap; ASR acronyms never snap).
    #[test]
    fn heard_gate_lines() {
        let common = CommonWords::shipped();
        let cases = [
            ("glido", "Gladeo", HeardGate::Safe),
            ("ruin", "Rune", HeardGate::Common),
            ("GPU", "GPUI", HeardGate::Acronym),
            ("omarchy", "Omarchy", HeardGate::Name),
            ("x", "Xylo", HeardGate::TooShort),
            ("oh marky", "Omarchy", HeardGate::Safe),
        ];
        for (heard, canonical, want) in cases {
            let got = check_heard(heard, canonical, None, false, &common);
            assert_eq!(got, want, "{heard} → {canonical}");
        }
        assert_eq!(
            check_heard("glido", "Gladeo", None, true, &common),
            HeardGate::ForcedRisky
        );
        assert_eq!(
            HeardGate::Safe.line("glido"),
            "\"glido\" is not a common word: safe"
        );
        assert!(
            HeardGate::Common
                .line("ruin")
                .starts_with("⚠ \"ruin\" is a common word")
        );
        let c = check_term(
            "Ghost",
            None,
            &["rest".into(), "rasst".into()],
            false,
            &common,
        );
        assert!(c.common_name && c.risky());
        assert_eq!(c.notes("Ghost").len(), 2, "{:?}", c.notes("Ghost"));
    }

    // Protects the store parity of the in-memory candidate (02b EditVocabulary): the edit
    // the teach sheet saves is the one the preview compiled.
    #[test]
    fn teach_edit_and_apply() {
        let lib = vec![term(3, "Parliq", &["par lick"])];
        let VocabularyEdit::UpdateTerm(t) = teach_edit(&lib, "parlay", "PARLIQ", None, false)
        else {
            panic!("expected an update of the existing term");
        };
        assert_eq!((t.id, t.sounds_like.len()), (TermId(3), 2));
        // Re-teaching a known spelling, or the name itself, adds nothing.
        assert_eq!(
            teach_edit(&lib, "Par Lick", "Parliq", None, false),
            VocabularyEdit::UpdateTerm(lib[0].clone())
        );
        let VocabularyEdit::AddTerm(n) = teach_edit(&lib, "omarchy", "Omarchy", None, false) else {
            panic!("expected a new term");
        };
        assert!(n.sounds_like.is_empty());
        let (terms, _) = apply_edit(&lib, &[], &VocabularyEdit::AddTerm(n)).unwrap_or_default();
        assert_eq!(terms[1].id, TermId(4));
        assert_eq!(
            apply_edit(&lib, &[], &VocabularyEdit::DeleteTerm(TermId(9))),
            Err(MissingRow("term"))
        );
    }

    // Protects 02b `TeachChange` excerpts: bounded, centred on the change.
    #[test]
    fn excerpts() {
        let (b, a) = excerpt(
            "one two three four five Ghosty six seven eight nine ten",
            "one two three four five Ghostty six seven eight nine ten",
            8,
        );
        assert_eq!(b, "…ve Ghosty six se…");
        assert_eq!(a, "…ve Ghostty six se…");
        assert_eq!(excerpt("ab", "ab", 3), ("ab".into(), "ab".into()));
    }
}
