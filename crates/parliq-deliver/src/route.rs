//! Where a finished take's text goes (06 outcome table, 13 §2.7–2.8, AC-7.1, AC-8.2).
//!
//! Two decisions, both pure: before delivery (editor mode sends the take to the editor's
//! caret instead of pasting) and after it settles (text that wasn't posted lands in the
//! editor, or stays a History draft on ⌃⌥V when the editor can't open). `Unconfirmed` is
//! never a draft and never opens the editor: a paste was posted and may have landed.

use parliq_core::DeliveryOutcome;

/// What happens to a take's final text next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRoute {
    /// Run the delivery transaction (paste into the frozen target).
    Paste,
    /// Insert at the editor's caret as one undo step; the editor shows without focus.
    Editor,
    /// Keep the History draft only (⌃⌥V): the editor is unavailable.
    DraftOnly,
    /// Nothing more: pasted, sent, or no text.
    Done,
}

/// Before delivery. Editor mode with a usable editor skips the paste entirely (13 §2.8);
/// an interrupted or recovered take still goes through the sink, which never posts it.
pub fn before_delivery(editor_mode: bool, editor_usable: bool) -> TextRoute {
    if editor_mode && editor_usable {
        TextRoute::Editor
    } else {
        TextRoute::Paste
    }
}

/// After delivery settled. `kept_draft`: the receipt says the text was retained as a draft
/// (a `Failed` attempt that recovered to a draft, 06).
pub fn after_delivery(
    outcome: DeliveryOutcome,
    kept_draft: bool,
    has_text: bool,
    editor_usable: bool,
) -> TextRoute {
    let unposted = match outcome {
        DeliveryOutcome::Inserted | DeliveryOutcome::Unconfirmed => false,
        DeliveryOutcome::Draft => true,
        DeliveryOutcome::Failed => kept_draft || has_text,
    };
    match (unposted && has_text, editor_usable) {
        (false, _) => TextRoute::Done,
        (true, true) => TextRoute::Editor,
        (true, false) => TextRoute::DraftOnly,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DeliveryOutcome::*;

    // Protects AC-7.1 (unposted text goes to the editor), AC-6.3 / the 06 hard rule
    // (`Unconfirmed` is never converted to a draft) and 06's "if the editor cannot open,
    // keep the durable draft".
    #[test]
    fn after_delivery_table() {
        for (outcome, kept, text, editor, want) in [
            (Inserted, false, true, true, TextRoute::Done),
            (Unconfirmed, false, true, true, TextRoute::Done),
            (Unconfirmed, true, true, true, TextRoute::Done),
            (Unconfirmed, false, true, false, TextRoute::Done),
            (Draft, false, true, true, TextRoute::Editor),
            (Draft, false, true, false, TextRoute::DraftOnly),
            (Draft, false, false, true, TextRoute::Done),
            (Failed, true, true, true, TextRoute::Editor),
            (Failed, false, true, false, TextRoute::DraftOnly),
            (Failed, false, false, true, TextRoute::Done),
        ] {
            assert_eq!(
                after_delivery(outcome, kept, text, editor),
                want,
                "{outcome:?} kept={kept} text={text} editor={editor}"
            );
        }
    }

    // Protects AC-3.4 / AC-8.2: in editor mode every take goes to the editor's caret, and
    // without an editor it falls back to the ordinary paste path.
    #[test]
    fn editor_mode_skips_paste_only_with_an_editor() {
        assert_eq!(before_delivery(true, true), TextRoute::Editor);
        assert_eq!(before_delivery(true, false), TextRoute::Paste);
        assert_eq!(before_delivery(false, true), TextRoute::Paste);
    }
}
