//! Compiled vocabulary and user replacement rules (07 §6.2.3).

use aho_corasick::{AhoCorasick, MatchKind};
use parliq_core::text::{TermId, UserRuleId};
use std::collections::HashMap;
use std::ops::Range;
use unicode_normalization::UnicodeNormalization;

use crate::itn;
use crate::phonetic;
use crate::tokenize::fold_word;
use crate::wordlists::{CommonWords, NEG, PRONOUNS, QUANTIFIERS, has};

/// One vocabulary term (02b `terms`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UserRuleSpec {
    pub id: UserRuleId,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Owner {
    Term(TermId),
    UserRule(UserRuleId),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RulesError {
    #[error("empty key for {owner:?}")]
    EmptyKey { owner: Owner },
    #[error("key {key:?} of {owner:?} has fewer than 2 letters or digits")]
    TooShort { owner: Owner, key: String },
    #[error("key {key:?} is claimed by {a:?} and {b:?} with different outputs")]
    DuplicateKey { key: String, a: Owner, b: Owner },
    #[error("spelling {key:?} of term {spelling_of:?} is the name of term {term:?}")]
    SpellingIsAnotherTerm {
        key: String,
        spelling_of: TermId,
        term: TermId,
    },
    #[error("too many terms or spellings ({terms})")]
    TooMany { terms: usize },
    #[error("could not build the matcher: {0}")]
    Automaton(String),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RulesWarning {
    RiskySpelling { term: TermId, spelling: String },
    ContainsNegation { owner: Owner, key: String },
    ContainsNumber { owner: Owner, key: String },
    ChangesPronoun { owner: Owner, key: String },
    ChangesQuantifier { owner: Owner, key: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Spelling { term: u32 },
    Protect { term: u32 },
    UserRule { rule: u32 },
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub kind: EntryKind,
    pub risky: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct TermInfo {
    pub id: TermId,
    pub canonical: String,
    pub typed: Option<String>,
    pub keep_case: bool,
    pub multiword: bool,
    /// Folded canonical is in the common list.
    pub common: bool,
    pub folded_forms: Vec<String>,
    pub phon_key: String,
    pub letters: String,
}

impl TermInfo {
    /// The term form S5/S6 emit in a style (07 §S5 emission table).
    pub fn output(&self, ait: bool) -> String {
        if self.keep_case || !ait {
            self.canonical.clone()
        } else {
            self.typed
                .clone()
                .unwrap_or_else(|| self.canonical.to_lowercase())
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RuleInfo {
    pub id: UserRuleId,
    pub to: String,
}

/// Compiled vocabulary + user rules. Build once per vocabulary revision, share as `Arc`.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    ac: Option<AhoCorasick>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) terms: Vec<TermInfo>,
    pub(crate) user_rules: Vec<RuleInfo>,
    pub(crate) common: CommonWords,
    revision: u64,
}

/// Folds a key: NFC, lowercase, `’` → `'`, whitespace runs → one space, trimmed.
pub(crate) fn fold_key(s: &str) -> String {
    let nfc: String = s.nfc().collect();
    let low = fold_word(&nfc);
    low.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Folds source text for matching, with a byte map back to the source.
pub(crate) fn fold_with_map(src: &str, text: &mut String, map: &mut Vec<u32>) {
    text.clear();
    map.clear();
    for (i, c) in src.char_indices() {
        let before = text.len();
        if c == '’' {
            text.push('\'');
        } else if c != '\n' && c.is_whitespace() {
            text.push(' ');
        } else {
            text.extend(c.to_lowercase());
        }
        for _ in before..text.len() {
            map.push(i as u32);
        }
    }
    map.push(src.len() as u32);
}

fn alnum_count(s: &str) -> usize {
    s.chars().filter(|c| c.is_alphanumeric()).count()
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(0x0100_0000_01b3);
}

impl Rules {
    pub fn compile(
        terms: &[TermSpec],
        rules: &[UserRuleSpec],
    ) -> Result<(Rules, Vec<RulesWarning>), Vec<RulesError>> {
        Self::compile_with(terms, rules, &CommonWords::shipped())
    }

    /// Same, with an explicit common-word list (tests pin commonness, 07 §6.9.1).
    pub fn compile_with(
        terms: &[TermSpec],
        rules: &[UserRuleSpec],
        common: &CommonWords,
    ) -> Result<(Rules, Vec<RulesWarning>), Vec<RulesError>> {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        if terms.len() > 2000 {
            errors.push(RulesError::TooMany { terms: terms.len() });
        }
        // key → (entry, owner, output identity)
        let mut keys: Vec<(String, Entry, Owner)> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut term_infos = Vec::with_capacity(terms.len());
        let mut canon_owner: HashMap<String, TermId> = HashMap::new();

        for (ti, t) in terms.iter().enumerate() {
            let owner = Owner::Term(t.id);
            if t.sounds_like.len() > 8 {
                errors.push(RulesError::TooMany {
                    terms: t.sounds_like.len(),
                });
            }
            let fc = fold_key(&t.canonical);
            let ft = t.typed.as_deref().map(fold_key);
            let mut forms = vec![fc.clone()];
            if let Some(ft) = &ft
                && ft != &fc
            {
                forms.push(ft.clone());
            }
            for f in &forms {
                canon_owner.insert(f.clone(), t.id);
            }
            let letters: String = fc.chars().filter(|c| c.is_alphabetic()).collect();
            term_infos.push(TermInfo {
                id: t.id,
                canonical: t.canonical.clone(),
                typed: t.typed.clone(),
                keep_case: t.keep_case,
                multiword: fc.contains(' '),
                common: common.contains(&fc),
                folded_forms: forms.clone(),
                phon_key: phonetic::key(&fc),
                letters,
            });
            for f in &forms {
                add_key(
                    &mut keys,
                    &mut index,
                    &mut errors,
                    f,
                    Entry {
                        kind: EntryKind::Protect { term: ti as u32 },
                        risky: false,
                    },
                    owner,
                );
            }
        }
        for (ti, t) in terms.iter().enumerate() {
            let owner = Owner::Term(t.id);
            for s in &t.sounds_like {
                let k = fold_key(s);
                if k.is_empty() {
                    errors.push(RulesError::EmptyKey { owner });
                    continue;
                }
                if alnum_count(&k) < 2 {
                    errors.push(RulesError::TooShort { owner, key: k });
                    continue;
                }
                if let Some(other) = canon_owner.get(&k) {
                    if *other == t.id {
                        continue; // its own name already protects it
                    }
                    errors.push(RulesError::SpellingIsAnotherTerm {
                        key: k,
                        spelling_of: t.id,
                        term: *other,
                    });
                    continue;
                }
                let risky = t.force_risky || (!k.contains(' ') && common.contains(&k));
                if risky {
                    warnings.push(RulesWarning::RiskySpelling {
                        term: t.id,
                        spelling: s.clone(),
                    });
                }
                key_warnings(&mut warnings, owner, &k, &fold_key(&t.canonical));
                add_key(
                    &mut keys,
                    &mut index,
                    &mut errors,
                    &k,
                    Entry {
                        kind: EntryKind::Spelling { term: ti as u32 },
                        risky,
                    },
                    owner,
                );
            }
        }
        let mut user_rules = Vec::with_capacity(rules.len());
        for (ri, r) in rules.iter().enumerate() {
            let owner = Owner::UserRule(r.id);
            let k = fold_key(&r.from);
            if k.is_empty() {
                errors.push(RulesError::EmptyKey { owner });
                continue;
            }
            if alnum_count(&k) < 2 {
                errors.push(RulesError::TooShort { owner, key: k });
                continue;
            }
            key_warnings(&mut warnings, owner, &k, &fold_key(&r.to));
            user_rules.push(RuleInfo {
                id: r.id,
                to: r.to.clone(),
            });
            add_key(
                &mut keys,
                &mut index,
                &mut errors,
                &k,
                Entry {
                    kind: EntryKind::UserRule { rule: ri as u32 },
                    risky: false,
                },
                owner,
            );
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut revision = 0xcbf2_9ce4_8422_2325u64;
        for (k, e, o) in &keys {
            fnv(&mut revision, k.as_bytes());
            fnv(
                &mut revision,
                format!("{:?}{o:?}{}", e.kind, e.risky).as_bytes(),
            );
        }
        for t in terms {
            fnv(&mut revision, t.canonical.as_bytes());
            fnv(&mut revision, t.typed.as_deref().unwrap_or("").as_bytes());
            fnv(
                &mut revision,
                &[u8::from(t.keep_case), u8::from(t.force_risky)],
            );
        }
        for r in rules {
            fnv(&mut revision, r.to.as_bytes());
        }
        let ac = if keys.is_empty() {
            None
        } else {
            let pats: Vec<&str> = keys.iter().map(|(k, _, _)| k.as_str()).collect();
            match AhoCorasick::builder()
                .match_kind(MatchKind::Standard)
                .build(&pats)
            {
                Ok(ac) => Some(ac),
                Err(e) => return Err(vec![RulesError::Automaton(e.to_string())]),
            }
        };
        Ok((
            Rules {
                ac,
                entries: keys.into_iter().map(|(_, e, _)| e).collect(),
                terms: term_infos,
                user_rules,
                common: common.clone(),
                revision,
            },
            warnings,
        ))
    }

    /// Stored in History with each take.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Every (overlapping) key match in folded text: `(entry index, folded byte range)`.
    pub(crate) fn find_all(&self, folded: &str, out: &mut Vec<(usize, Range<usize>)>) {
        out.clear();
        if let Some(ac) = &self.ac {
            for m in ac.find_overlapping_iter(folded) {
                out.push((m.pattern().as_usize(), m.start()..m.end()));
            }
        }
    }

    pub(crate) fn term_by_id(&self, id: TermId) -> Option<&TermInfo> {
        self.terms.iter().find(|t| t.id == id)
    }
}

fn add_key(
    keys: &mut Vec<(String, Entry, Owner)>,
    index: &mut HashMap<String, usize>,
    errors: &mut Vec<RulesError>,
    key: &str,
    entry: Entry,
    owner: Owner,
) {
    if key.is_empty() {
        errors.push(RulesError::EmptyKey { owner });
        return;
    }
    if alnum_count(key) < 2 {
        errors.push(RulesError::TooShort {
            owner,
            key: key.to_string(),
        });
        return;
    }
    if let Some(&i) = index.get(key) {
        let (_, prev, prev_owner) = &keys[i];
        let same_output = match (prev.kind, entry.kind) {
            (
                EntryKind::Protect { term: a } | EntryKind::Spelling { term: a },
                EntryKind::Protect { term: b } | EntryKind::Spelling { term: b },
            ) => a == b,
            _ => false,
        };
        if !same_output {
            errors.push(RulesError::DuplicateKey {
                key: key.to_string(),
                a: *prev_owner,
                b: owner,
            });
        }
        return;
    }
    index.insert(key.to_string(), keys.len());
    keys.push((key.to_string(), entry, owner));
}

fn key_warnings(w: &mut Vec<RulesWarning>, owner: Owner, key: &str, output: &str) {
    let words: Vec<&str> = key.split(' ').collect();
    if words.iter().any(|x| has(NEG, x) || x.ends_with("n't")) {
        w.push(RulesWarning::ContainsNegation {
            owner,
            key: key.to_string(),
        });
    }
    let numeric =
        |s: &str| s.chars().any(|c| c.is_ascii_digit()) || s.split(' ').any(itn::is_number_word);
    if numeric(key) || numeric(output) {
        w.push(RulesWarning::ContainsNumber {
            owner,
            key: key.to_string(),
        });
    }
    let pron = |s: &str| s.split(' ').any(|x| has(PRONOUNS, x));
    if pron(key) || pron(output) {
        w.push(RulesWarning::ChangesPronoun {
            owner,
            key: key.to_string(),
        });
    }
    if words.iter().any(|x| has(QUANTIFIERS, x)) {
        w.push(RulesWarning::ChangesQuantifier {
            owner,
            key: key.to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(id: u32, canonical: &str, spellings: &[&str]) -> TermSpec {
        TermSpec {
            id: TermId(id),
            canonical: canonical.into(),
            typed: None,
            sounds_like: spellings.iter().map(|s| s.to_string()).collect(),
            keep_case: false,
            force_risky: false,
        }
    }

    // Protects the 07 §6.2.3 compile checks (Hex `vocabulary.rs` parity: < 2 alnum ignored,
    // conflicts block Inlay-style chaining).
    #[test]
    fn compile_checks() {
        let ok = Rules::compile(&[term(1, "Rune", &["ruin"])], &[]);
        let Ok((_, warnings)) = ok else {
            panic!("compile failed: {ok:?}");
        };
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, RulesWarning::RiskySpelling { .. }))
        );
        let errs =
            |t: &[TermSpec], r: &[UserRuleSpec]| Rules::compile(t, r).err().unwrap_or_default();
        assert!(matches!(
            errs(&[term(1, "Rune", &["r"])], &[])[..],
            [RulesError::TooShort { .. }]
        ));
        assert!(matches!(
            errs(&[term(1, "Hex", &[]), term(2, "Inlay", &["hex"])], &[])[..],
            [RulesError::SpellingIsAnotherTerm { .. }]
        ));
        let rule = |id, from: &str, to: &str| UserRuleSpec {
            id: UserRuleId(id),
            from: from.into(),
            to: to.into(),
        };
        assert!(matches!(
            errs(&[], &[rule(1, "foo", "a"), rule(2, "FOO", "b")])[..],
            [RulesError::DuplicateKey { .. }]
        ));
        let Ok((_, w)) = Rules::compile(&[], &[rule(1, "for", "4")]) else {
            panic!("rule compile failed");
        };
        assert!(
            matches!(w[..], [RulesWarning::ContainsNumber { .. }]),
            "{w:?}"
        );
        let Ok((_, w)) = Rules::compile(&[term(1, "Nodex", &["no decks"])], &[]) else {
            panic!("term compile failed");
        };
        assert!(
            w.iter()
                .any(|x| matches!(x, RulesWarning::ContainsNegation { .. }))
        );
    }
}
