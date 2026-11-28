//! The floating editor boundary (13 §2.7–2.9, §3.2; 06 · Continue, revise and re-deliver).
//!
//! The coordinator feeds the editor owned messages through [`EditorSurface`]; the editor
//! answers with [`EditorEvent`]s through the sink it was given. The Rune overlay in
//! `parliq-ui` implements it on every OS. Portable: no native code.

use std::sync::Arc;

/// Why text landed in the editor (13 §2.7 reasons, 06 draft reasons).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorReason {
    /// Editor mode is on: every take goes to the editor's caret (13 §2.8).
    EditorMode,
    /// Nothing was posted (`Draft`/`Failed` with text, 06): the 06 reason, e.g.
    /// `secure_field`, `focus_changed`, `target_gone`, `not_dispatched`.
    Draft(String),
    /// A take recovered at startup (03 · Spool step 4): offered, never pasted (AC-21.2).
    Recovered,
    /// A cancelled take transcribed on the user's ⌃⌥Z or menu action (13 §2.5).
    RecoveredCancel,
}

impl EditorReason {
    /// The 02b `drafts.reason` this text is stored under.
    pub fn draft_reason(&self) -> &str {
        match self {
            EditorReason::EditorMode => "editor",
            EditorReason::Draft(r) => r,
            EditorReason::Recovered => "recovered",
            EditorReason::RecoveredCancel => "recovered_cancel",
        }
    }
}

/// One finished take for the editor, inserted at its caret as one undo step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorTake {
    pub text: String,
    pub reason: EditorReason,
    /// The app the text was meant for, shown as `→ <name>` and used by Send (13 §3.2).
    pub destination: Option<Destination>,
    /// The content epoch of [`EditorContext`] the take was cleaned against; a mismatch
    /// means the document changed since, so the editor joins it locally instead.
    pub context_epoch: Option<u64>,
}

/// A Send destination: the app frozen when editor mode turned on, or the take's target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub bundle_id: String,
    pub name: String,
}

/// The editor's own text around the caret, for the next take's S9 join (13 §2.8 step 3).
/// Published by the editor on every change; read by the coordinator before cleanup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditorContext {
    /// Up to [`EditorContext::BEFORE_CHARS`] characters before the caret.
    pub before: String,
    /// Changes whenever the text or the caret moves (02b content and selection epochs).
    pub epoch: u64,
}

impl EditorContext {
    pub const BEFORE_CHARS: usize = 64;
}

/// What the editor tells the coordinator. Delivered on the editor's UI thread; the
/// sink only posts (never blocks).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// `⌘↩`: send the exact text to the destination (06 Editor Send).
    Send {
        text: String,
        destination: Option<Destination>,
        revision: u64,
    },
    /// Autosave (13 §2.8 step 5): 2 s after the last edit and after each take.
    Saved { text: String, revision: u64 },
    /// `⌘⌫` past its 5 s undo window, or `⌘N`: the draft leaves the editor.
    Discarded,
    /// The editor was shown or hidden (Esc, Send, a take).
    Visible(bool),
    /// `⌘⇧C`: the whole text went to the clipboard (a user-directed write).
    Copied { chars: usize },
    /// The user picked another Send destination in the title's picker (13 §3.2 `→ app ▾`).
    /// It holds for this draft: later takes don't replace it.
    Destination(Destination),
    /// The user changed the cleanup style in the editor footer (13 §3.2); applies to the
    /// next take in editor mode.
    Style(parliq_core::settings::OutputStyle),
    /// The answer to [`EditorCommand::Report`] (the e2e harness's view of the editor).
    Snapshot {
        text: String,
        visible: bool,
        preview: Option<Preview>,
        destination: Option<Destination>,
        /// The destination picker's list while it's open.
        picker: Option<Vec<Destination>>,
        /// Where the preview was last drawn: at the caret rect `[x, y]` (13 §3.2), or
        /// `None` for the fallback line under the text.
        preview_at: Option<[i32; 2]>,
        /// The separator the preview shows before its text (the insertion's join at the
        /// caret: `" "` after a word or punctuation, else `""`); `None` with no preview.
        preview_lead: Option<String>,
    },
}

/// The editor's own actions, run as if its key was pressed (`⌘↩`, `⌘⇧C`, `⌘⌫`, `Esc`,
/// `⌘N`) or its title clicked: the menu and the e2e harness use these; the keys themselves
/// need key focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorCommand {
    Send,
    CopyAll,
    Discard,
    UndoDiscard,
    Hide,
    NewDraft,
    Report,
    /// The title's `→ app ▾`: open (or close) the running-apps destination picker.
    OpenPicker,
    /// A row of the open picker, by bundle id, as a click on it.
    Pick(String),
}

/// The running apps the destination picker lists (13 §3.2). **Thread:** the editor's UI
/// thread (main on macOS), only when the picker opens.
pub type AppLister = Arc<dyn Fn() -> Vec<Destination> + Send + Sync>;

/// The callback the editor answers through. **Thread:** called on the UI thread; posts only.
pub type EditorSink = Arc<dyn Fn(EditorEvent) + Send + Sync>;

/// Whether the platform could show the editor (Rune's overlay availability).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorAvailability {
    /// Not shown yet this session.
    Unknown,
    Available,
    /// The overlay failed to show (or this platform can't): the draft stays in History and
    /// on ⌃⌥V (06: "if the editor cannot open, keep the durable draft").
    Unavailable,
}

/// The floating editor. Fed from any thread through owned messages; it presents and holds
/// GPU resources only while shown (`release_gpu_when_hidden`).
pub trait EditorSurface: Send + Sync {
    /// Installs where [`EditorEvent`]s go. Called once at startup, before any take.
    fn set_sink(&self, sink: EditorSink);
    /// Appends a finished take at the caret as one undo step and shows the editor without
    /// taking key focus (13 §2.7 step 1). Never called for `Unconfirmed` (06).
    fn insert_take(&self, take: EditorTake);
    /// Shows (true) or hides (false) the editor without taking key focus (`⌃⌥E`).
    fn set_visible(&self, visible: bool, destination: Option<Destination>);
    /// Reopens a saved draft after a restart (13 §2.8 step 5), hidden until shown.
    fn restore(&self, text: String, revision: u64);
    /// Realtime preview at the caret (13 §2.8, display only; never part of the document,
    /// undo or autosave). `None` clears it.
    fn preview(&self, preview: Option<Preview>);
    /// Runs one of the editor's own actions.
    fn command(&self, command: EditorCommand);
    /// How the last [`EditorEvent::Send`] ended: delivered starts a new draft; otherwise
    /// the draft stays and the editor shows again with a note (13 §2.8 `⌘↩`).
    fn send_result(&self, delivered: bool);
    /// Updates the cleanup style shown in the editor footer (13 §3.2).
    fn set_style(&self, _style: parliq_core::settings::OutputStyle) {}
    /// The text before the caret, for cleanup's S9 join.
    fn context(&self) -> Option<EditorContext>;
    fn availability(&self) -> EditorAvailability;
}

/// A realtime preview line (05 §6.2): stable text in paper, tentative in ash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    /// The gesture generation it belongs to; a newer take's preview replaces it.
    pub generation: u64,
    pub stable: String,
    pub tentative: String,
}
