//! The floating editor's document (13 §2.8, §3.2; 02b · Transcript and draft revisions):
//! a Rune `TextEdit` plus what Parliq adds around it. Pure, so the take-as-one-undo-step
//! and join rules are tested without a window.

use parliq_platform::{EditorContext, EditorReason, EditorTake};
use rune::TextEdit;
use std::hash::{Hash, Hasher};

/// The editor's text and the revision counters 02b names.
pub struct Doc {
    pub edit: TextEdit,
    /// The autosave revision: bumped whenever the text differs from the last saved text.
    pub revision: u64,
    saved_hash: u64,
}

impl Default for Doc {
    fn default() -> Self {
        Self::new(String::new(), 0)
    }
}

impl Doc {
    pub fn new(text: String, revision: u64) -> Self {
        let mut edit = TextEdit::new(text);
        let end = edit.text.len();
        edit.set_caret(end);
        let saved_hash = hash_text(&edit.text);
        Self {
            edit,
            revision,
            saved_hash,
        }
    }

    pub fn text(&self) -> &str {
        &self.edit.text
    }

    pub fn words(&self) -> usize {
        self.edit.text.split_whitespace().count()
    }

    /// The text before the caret and an epoch that moves with any text or caret change
    /// (13 §2.8 step 3: the next take's S9 join uses the editor's own text).
    pub fn context(&self) -> EditorContext {
        let (_, end) = self.edit.range();
        let before = &self.edit.text[..end];
        let skip = before
            .chars()
            .count()
            .saturating_sub(EditorContext::BEFORE_CHARS);
        EditorContext {
            before: before.chars().skip(skip).collect(),
            epoch: self.epoch(),
        }
    }

    fn epoch(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.edit.text.hash(&mut h);
        self.edit.range().hash(&mut h);
        h.finish()
    }

    /// Inserts a finished take as **one undo step** (AC-8.2). Editor-mode takes go to the
    /// caret; text that wasn't pasted is appended at the end of the draft as its own
    /// paragraph (13 §2.7 step 1). A selection is never replaced: dictation must not delete
    /// what the user wrote, so the take lands after it.
    ///
    /// Cleanup already joined a take cleaned against the current context (its S9 leading
    /// space). When the document moved on since (`context_epoch` stale), or for appended
    /// drafts, the join is local: one space after a word or punctuation, nothing else.
    pub fn insert_take(&mut self, take: &EditorTake) {
        let text = take.text.as_str();
        if text.is_empty() {
            return;
        }
        let at_caret = take.reason == EditorReason::EditorMode;
        let fresh = at_caret && take.context_epoch == Some(self.epoch());
        let at = if at_caret {
            self.edit.range().1
        } else {
            self.edit.text.len()
        };
        let before = self.edit.text[..at].chars().next_back();
        // A take cleaned against this context carries its own S9 space; never double it.
        let (lead, body) = match before {
            None => ("", text.trim_start()),
            Some(_) if fresh => ("", text),
            Some('\n') if !at_caret => ("", text.trim_start()),
            Some(_) if !at_caret => ("\n\n", text.trim_start()),
            c => (join_lead(c), text.trim_start()),
        };
        let insert = format!("{lead}{body}");
        self.edit.undo_group(|e| {
            e.set_caret(at);
            e.insert(&insert);
        });
    }

    /// The separator the next editor-mode take gets before its first word at the caret
    /// (the S9 join rule [`Doc::insert_take`] and cleanup use), so the live preview reads
    /// as the inserted text will. Display only: the preview text never carries it.
    pub fn caret_lead(&self) -> &'static str {
        let (_, end) = self.edit.range();
        join_lead(self.edit.text[..end].chars().next_back())
    }

    /// Whether the text changed since the last [`Doc::mark_saved`].
    pub fn dirty(&self) -> bool {
        hash_text(&self.edit.text) != self.saved_hash
    }

    /// Records an autosave of the current text; returns its revision.
    pub fn mark_saved(&mut self) -> u64 {
        let h = hash_text(&self.edit.text);
        if h != self.saved_hash {
            self.saved_hash = h;
            self.revision += 1;
        }
        self.revision
    }

    /// Empties the editor for a new draft (after Send or discard); history goes too.
    pub fn reset(&mut self) {
        *self = Self::new(String::new(), 0);
    }
}

/// 07 §S9 leading space: one space after a word or closing punctuation; nothing at the
/// start of the text, after whitespace or after an opener.
fn join_lead(before: Option<char>) -> &'static str {
    match before {
        Some(c) if c.is_alphanumeric() || ".,;:!?)]”'\"".contains(c) => " ",
        _ => "",
    }
}

fn hash_text(t: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(text: &str, reason: EditorReason, epoch: Option<u64>) -> EditorTake {
        EditorTake {
            text: text.into(),
            reason,
            destination: None,
            context_epoch: epoch,
        }
    }

    // Protects AC-8.2 (each dictated take is one undo step, typing between takes works) and
    // 13 §2.8 step 3 (a take cleaned against the current caret context keeps cleanup's own
    // S9 join; a stale one is joined locally with one space, never two).
    #[test]
    fn takes_are_one_undo_step_each() {
        let mut d = Doc::default();
        let t1 = take("Ok so the plan.", EditorReason::EditorMode, None);
        d.insert_take(&t1);
        let fresh = d.context().epoch;
        d.insert_take(&take(
            " Second thing.",
            EditorReason::EditorMode,
            Some(fresh),
        ));
        assert_eq!(d.text(), "Ok so the plan. Second thing.");
        // The user types between takes; the next take's context is now stale.
        let stale = d.context().epoch;
        d.edit.insert(" Typed");
        d.insert_take(&take(" Third.", EditorReason::EditorMode, Some(stale)));
        assert_eq!(d.text(), "Ok so the plan. Second thing. Typed Third.");
        d.edit.undo();
        assert_eq!(d.text(), "Ok so the plan. Second thing. Typed");
        d.edit.undo();
        assert_eq!(d.text(), "Ok so the plan. Second thing.");
        d.edit.undo();
        assert_eq!(d.text(), "Ok so the plan.");
        d.edit.redo();
        assert_eq!(d.text(), "Ok so the plan. Second thing.");
    }

    // Protects the bug "the caret preview read `Thanks.Please` while the inserted text was
    // `Thanks. Please`": the preview's lead is the separator the insertion adds.
    #[test]
    fn caret_lead_is_the_inserted_separator() {
        for (before, lead) in [
            ("", ""),
            ("tomorrow. Thanks.", " "),
            ("word", " "),
            ("ends with space ", ""),
            ("line\n", ""),
            ("(", ""),
            ("“quoted”", " "),
        ] {
            let mut d = Doc::new(before.into(), 0);
            assert_eq!(d.caret_lead(), lead, "{before:?}");
            d.insert_take(&take("Please send.", EditorReason::EditorMode, None));
            assert_eq!(
                d.text(),
                format!("{before}{lead}Please send."),
                "{before:?}"
            );
        }
    }

    // Protects 13 §2.7 step 1 (unposted text is appended at the end of the current draft)
    // and AC-8.2's no-deletion rule: a selection is never replaced by a take.
    #[test]
    fn drafts_append_and_selections_survive() {
        let mut d = Doc::new("keep this".into(), 3);
        d.edit.set_selection(0, 4);
        d.insert_take(&take(
            "Hello world.",
            EditorReason::Draft("secure_field".into()),
            None,
        ));
        assert_eq!(d.text(), "keep this\n\nHello world.");
        d.edit.set_selection(0, 4);
        d.insert_take(&take("more", EditorReason::EditorMode, None));
        assert_eq!(d.text(), "keep more this\n\nHello world.");
        d.insert_take(&take("Recovered.", EditorReason::Recovered, None));
        assert!(d.text().ends_with("Hello world.\n\nRecovered."));
    }

    // Protects 13 §2.8 step 5 (autosave appends a revision only when the text changed) and
    // the S9 context window the coordinator reads (02b content and selection epochs).
    #[test]
    fn revisions_and_context() {
        let mut d = Doc::new("x".repeat(100), 4);
        assert!(!d.dirty());
        assert_eq!(d.mark_saved(), 4);
        let c = d.context();
        assert_eq!(c.before.chars().count(), EditorContext::BEFORE_CHARS);
        d.insert_take(&take("y", EditorReason::EditorMode, None));
        assert!(d.dirty());
        assert_ne!(d.context().epoch, c.epoch);
        assert_eq!(d.mark_saved(), 5);
        assert!(!d.dirty());
        d.edit.set_caret(0);
        assert_eq!(d.context().before, "");
    }
}
