//! The vocabulary new takes use (07 §6.2.3, 04 §8.1, 02b `rule_revisions`).
//!
//! The store keeps the library and one immutable snapshot per change. The agent compiles
//! the current snapshot once into a [`Vocabulary`]: cleanup's `Rules` and the engine's
//! `BiasContext`, with the `rule_revisions` id they came from. A take freezes the
//! `Arc<Vocabulary>` current at key-down, so its cleanup, its biasing and its stored
//! `rule_revision_id` always agree. Whoever saves an edit (IPC, the dev harness) publishes
//! the recompiled value in the shared [`VocabularyCell`]; the coordinator reads it at the
//! next press. Portable: no platform code.

use parliq_clean::Rules;
use parliq_core::text::{TermSpec, UserRuleSpec, VocabularyEdit};
use parliq_engine::{BiasContext, BiasTerm};
use parliq_store::{Dictionary, RequestReceipt, RuleRevision, StoreError, StoreHandle};
use std::sync::{Arc, Mutex};

/// Goes into `rule_revisions.compiler_version` (and so `rules_sha256`): the cleanup
/// compiler and the common-word list it judged risky spellings with.
pub const COMPILER_VERSION: &str = concat!(
    "parliq-clean/",
    env!("CARGO_PKG_VERSION"),
    "+common-scowl-2020.12.07-l20"
);

/// One compiled vocabulary revision.
#[derive(Debug)]
pub struct Vocabulary {
    /// The `rule_revisions` row; `None` without History (nothing stored).
    pub revision: Option<u64>,
    pub terms: Vec<TermSpec>,
    /// Stored user rules, then the dev harness's `--user-rule`s (never stored).
    pub rules: Vec<UserRuleSpec>,
    pub compiled: Rules,
}

impl Vocabulary {
    /// No terms, no rules.
    pub fn empty() -> Self {
        Self {
            revision: None,
            terms: Vec::new(),
            rules: Vec::new(),
            compiled: Rules::default(),
        }
    }

    /// Compiles `dict` plus the harness's extra rules (renumbered past the stored ones).
    /// `None` when it doesn't compile (logged); the caller keeps what it had.
    pub fn build(revision: Option<u64>, dict: &Dictionary, extra: &[UserRuleSpec]) -> Option<Self> {
        let mut rules = dict.rules.clone();
        let base = rules.iter().map(|r| r.id.0).max().unwrap_or(0);
        rules.extend(extra.iter().zip(1u32..).map(|(r, i)| UserRuleSpec {
            id: parliq_core::UserRuleId(base + i),
            ..r.clone()
        }));
        match Rules::compile(&dict.terms, &rules) {
            Ok((compiled, warnings)) => {
                if !warnings.is_empty() {
                    tracing::warn!(?warnings, "vocabulary compiled with warnings");
                }
                Some(Self {
                    revision,
                    terms: dict.terms.clone(),
                    rules,
                    compiled,
                })
            }
            Err(errors) => {
                tracing::error!(?errors, revision, "vocabulary failed to compile");
                None
            }
        }
    }

    /// The engine's shadow-trie terms (04 §8.1), or an empty context when biasing is off.
    /// Never used for warm-up probes (the engine's prewarm builds no session with it).
    pub fn bias_context(&self, enabled: bool) -> BiasContext {
        if !enabled || self.terms.is_empty() {
            return BiasContext::default();
        }
        BiasContext {
            language: None,
            terms: self
                .terms
                .iter()
                .map(|t| BiasTerm {
                    term_id: t.id.0,
                    canonical: t.canonical.clone(),
                    typed: t.typed.clone(),
                    sounds_like: t.sounds_like.clone(),
                    weight_scale: 1.0,
                })
                .collect(),
            boost_nats: BiasContext::NORMAL_BOOST,
        }
    }
}

/// The compiled vocabulary new takes start with, shared between the coordinator, History
/// operations and whoever saves edits. A press reads it once; publishing never waits on
/// a take.
#[derive(Clone)]
pub struct VocabularyCell {
    current: Arc<Mutex<Arc<Vocabulary>>>,
    /// The harness's `--user-rule`s, added to every revision compiled here.
    extra: Arc<Vec<UserRuleSpec>>,
}

impl Default for VocabularyCell {
    fn default() -> Self {
        Self::new(Vocabulary::empty(), Vec::new())
    }
}

impl VocabularyCell {
    pub fn new(v: Vocabulary, extra: Vec<UserRuleSpec>) -> Self {
        Self {
            current: Arc::new(Mutex::new(Arc::new(v))),
            extra: Arc::new(extra),
        }
    }

    /// Compiles a stored revision (with the harness's extra rules) into a new cell.
    /// A revision that doesn't compile leaves cleanup with the extra rules only.
    pub fn from_revision(rev: Option<&RuleRevision>, extra: Vec<UserRuleSpec>) -> Self {
        let dict = rev.map(|r| r.dictionary.clone()).unwrap_or_default();
        let v = Vocabulary::build(rev.map(|r| r.id), &dict, &extra)
            .or_else(|| Vocabulary::build(None, &Dictionary::default(), &extra))
            .unwrap_or_else(Vocabulary::empty);
        Self::new(v, extra)
    }

    pub fn current(&self) -> Arc<Vocabulary> {
        match self.current.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// Recompiles `rev` and makes it current for the next press. `false` (and nothing
    /// changes) when it doesn't compile.
    pub fn publish(&self, rev: &RuleRevision) -> bool {
        let Some(v) = Vocabulary::build(Some(rev.id), &rev.dictionary, &self.extra) else {
            return false;
        };
        match self.current.lock() {
            Ok(mut g) => *g = Arc::new(v),
            Err(p) => *p.into_inner() = Arc::new(v),
        }
        true
    }
}

/// The store-side compiler: refuses a library `parliq-clean` can't compile, with its
/// errors as the message (02b: nothing is written then).
pub fn store_compiler() -> parliq_store::Compile {
    Box::new(|d: &Dictionary| {
        Rules::compile(&d.terms, &d.rules)
            .map(|_| COMPILER_VERSION.to_owned())
            .map_err(|errors| {
                errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
    })
}

/// Saves `edits` as the next rule revision (compare-and-set on `expected`), reads it back
/// and publishes it. Blocks on the writer: IPC threads and startup only, never the paste
/// path. Returns the new rule revision id.
pub fn save_and_publish(
    store: &StoreHandle,
    reader: &parliq_store::StoreReader,
    cell: &VocabularyCell,
    expected: u64,
    edits: Vec<VocabularyEdit>,
    receipt: Option<RequestReceipt>,
) -> Result<u64, StoreError> {
    let saved = store.save_vocabulary_blocking(expected, edits, store_compiler(), receipt)?;
    let rev = reader.rule_revision(saved.rules_revision)?;
    if !cell.publish(&rev) {
        // The store compiled it with the same compiler, so this is a bug, not user input.
        return Err(StoreError::Inconsistent(format!(
            "rule revision {} compiled in the store but not in the agent",
            rev.id
        )));
    }
    Ok(saved.rules_revision)
}

/// `--vocab-term "Canonical|sounds like|another"` (dev harness, repeatable): adds terms
/// through the real store path at startup, for e2e.
#[cfg_attr(not(feature = "dev-harness"), allow(dead_code))]
pub fn parse_term_arg(v: &str) -> Option<parliq_core::text::NewTerm> {
    let mut parts = v.split('|').map(str::trim);
    let canonical = parts.next().filter(|c| !c.is_empty())?.to_owned();
    Some(parliq_core::text::NewTerm {
        canonical,
        typed: None,
        sounds_like: parts.filter(|s| !s.is_empty()).map(str::to_owned).collect(),
        keep_case: false,
        force_risky: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::text::{NewTerm, TermId};
    use parliq_store::{Store, StoreOptions};

    // Protects the M3 vocabulary row end to end through real crate boundaries: a term
    // saved in the store becomes a rule revision that cleanup's S5 maps and the engine's
    // BiasContext carries; a take frozen before the edit keeps the old revision.
    #[test]
    fn saved_term_reaches_cleanup_and_bias() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("parliq-vocab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (store, _) = Store::open(&dir, StoreOptions::default())?;
        let reader = store.reader()?;
        let extra = vec![UserRuleSpec {
            id: parliq_core::UserRuleId(1),
            from: "friday".into(),
            to: "5".into(),
        }];
        let cell = VocabularyCell::from_revision(Some(&reader.current_rules()?), extra);
        let before = cell.current();
        assert_eq!((before.revision, before.terms.len()), (Some(1), 0));
        let term = NewTerm {
            canonical: "Parliq".into(),
            typed: None,
            sounds_like: vec!["par lick".into()],
            keep_case: false,
            force_risky: false,
        };
        let id = save_and_publish(
            &store.handle(),
            &reader,
            &cell,
            1,
            vec![VocabularyEdit::AddTerm(term.clone())],
            None,
        )?;
        let now = cell.current();
        assert_eq!(now.revision, Some(id));
        assert_eq!(now.terms, vec![term.clone().with_id(TermId(1))]);
        assert_eq!(now.rules.len(), 1, "the harness rule rides along, unsaved");
        let bias = now.bias_context(true);
        assert_eq!(bias.terms[0].canonical, "Parliq");
        assert!(now.bias_context(false).terms.is_empty());
        let tr = parliq_core::Transcript {
            text: "I pushed the new par lick build.".into(),
            words: Vec::new(),
            language: None,
            audio_end: parliq_core::SampleIndex(0),
            fallback_reason: None,
            stats: Default::default(),
        };
        let input = parliq_clean::CleanInput {
            transcript: &tr,
            style: parliq_clean::Style::Light,
            target: parliq_clean::Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: None,
        };
        let mut scratch = parliq_clean::Scratch::new();
        let cfg = parliq_clean::CleanConfig::default();
        let cleaned = parliq_clean::clean(&input, &now.compiled, &cfg, &mut scratch);
        assert_eq!(cleaned.text, "I pushed the new Parliq build.");
        let old = parliq_clean::clean(&input, &before.compiled, &cfg, &mut scratch);
        assert_eq!(old.text, "I pushed the new par lick build.");
        // A library the compiler refuses writes nothing and publishes nothing.
        let dup = save_and_publish(
            &store.handle(),
            &reader,
            &cell,
            id,
            vec![VocabularyEdit::AddTerm(NewTerm {
                canonical: "Parlick".into(),
                ..term
            })],
            None,
        );
        assert!(matches!(dup, Err(StoreError::Invalid(_))), "{dup:?}");
        assert_eq!(cell.current().revision, Some(id));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
