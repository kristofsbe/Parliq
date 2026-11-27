//! The floating editor (13 §2.7–2.9, §3.2; M6b): a Rune overlay with a `rune-kit`
//! `TextArea`, registered at launch with `prewarm: false` and `KeyPolicy::OnDemand`, so no
//! window or GPU surface exists until it first shows. [`GpuPolicy`] says why it keeps them
//! after that instead of `release_gpu_when_hidden()`.
//!
//! - Shown without activation; it takes the keyboard only on a click (OnDemand). Dictation
//!   inserts programmatically, so it never needs key focus.
//! - Every take is one undo step at the caret (editor mode) or appended to the draft (text
//!   that wasn't pasted, recovered takes) — [`doc::Doc`].
//! - Autosave is event-driven: 2 s after the last edit and after each take. No timers run
//!   while nothing changes; a hidden editor runs no view at all.
//! - The realtime preview is a separate non-editable line, never part of the document, its
//!   undo or autosave (AC-8.6).
//! - Other threads feed it owned messages through [`RuneEditor`] (`EditorSurface`).

pub mod doc;

use crate::tokens::{self, MONO_11, SANS_15};
use doc::Doc;
use parliq_core::design::{Appearance, motion, roles};
use parliq_platform::{
    Destination, EditorAvailability, EditorCommand, EditorContext, EditorEvent, EditorSink,
    EditorSurface, EditorTake, Preview,
};
use rune::{
    Align, Availability, Cx, El, KeyEvent, KeyPolicy, OverlayHandle, OverlayInput, OverlayOptions,
    OverlaySpec, ScreenEdge, Tx, col, edit::Key, el, row, text,
};
use rune_kit::Kit;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 13 §3.2: 520 × 360 pt by default, bottom right of the display.
pub const SIZE: (f32, f32) = (520.0, 360.0);
const MARGIN: f32 = 24.0;
/// 13 §2.8 step 5.
const AUTOSAVE_AFTER: Duration = Duration::from_secs(2);
/// 13 §3.2: `⌘⌫` discards with `↶ undo` for 5 s.
const DISCARD_UNDO: Duration = Duration::from_secs(5);
/// How long a footer note (`copied`, `couldn't send`) stays.
const NOTE_FOR: Duration = Duration::from_millis(900);
/// macOS `NSFloatingWindowLevel`: above normal windows, below the HUD's status level.
const FLOATING_LEVEL: isize = 3;

/// A short footer note in place of the key hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Note {
    Copied,
    SendFailed,
}

impl Note {
    fn text(self) -> &'static str {
        match self {
            Note::Copied => "copied",
            Note::SendFailed => "couldn't send · kept",
        }
    }
}

/// The editor's state on the UI thread.
pub struct EditorState {
    doc: Doc,
    shown: bool,
    destination: Option<Destination>,
    preview: Option<Preview>,
    preview_at: Option<Instant>,
    /// When the text last changed without a save since (autosave due 2 s later).
    dirty_since: Option<Instant>,
    note: Option<(Note, Instant)>,
    /// `⌘⌫` keeps the text for 5 s so `↶ undo` (or ⌘Z) brings it back.
    discarded: Option<(Doc, Instant)>,
    /// A Send is in flight: the text stays until the coordinator answers.
    sending: bool,
    sink: Option<EditorSink>,
    context: Arc<Mutex<EditorContext>>,
    handle: Option<OverlayHandle<EditorState>>,
    kits: [Kit; 2],
}

impl EditorState {
    fn new(context: Arc<Mutex<EditorContext>>) -> Self {
        Self {
            doc: Doc::default(),
            shown: false,
            destination: None,
            preview: None,
            preview_at: None,
            dirty_since: None,
            note: None,
            discarded: None,
            sending: false,
            sink: None,
            context,
            handle: None,
            kits: [kit(Appearance::Light), kit(Appearance::Dark)],
        }
    }

    fn emit(&self, e: EditorEvent) {
        if let Some(sink) = &self.sink {
            sink(e);
        }
    }

    fn publish_context(&self) {
        if let Ok(mut c) = self.context.lock() {
            *c = self.doc.context();
        }
    }

    /// Saves now if the text changed (after each take, before Send, on hide).
    fn save_now(&mut self) {
        self.dirty_since = None;
        if self.doc.dirty() {
            let revision = self.doc.mark_saved();
            self.emit(EditorEvent::Saved {
                text: self.doc.text().to_owned(),
                revision,
            });
        }
    }

    fn set_shown(&mut self, shown: bool) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if let Some(h) = &self.handle {
            if shown {
                h.show();
            } else {
                // Hidden means destroyed (`release_gpu_when_hidden`): the key focus goes
                // back to the app that had it.
                h.hide();
            }
        }
        if !shown {
            self.save_now();
            self.preview = None;
        }
        self.emit(EditorEvent::Visible(shown));
    }

    fn edited(&mut self, tx: &mut Tx) {
        self.publish_context();
        if self.doc.dirty() && self.dirty_since.is_none() {
            self.dirty_since = Some(Instant::now());
            tx.wake_after(AUTOSAVE_AFTER);
        }
    }

    fn run(&mut self, command: EditorCommand, tx: &mut Tx) {
        match command {
            EditorCommand::Send => {
                if self.doc.text().trim().is_empty() || self.sending {
                    return;
                }
                self.save_now();
                self.sending = true;
                self.emit(EditorEvent::Send {
                    text: self.doc.text().to_owned(),
                    destination: self.destination.clone(),
                    revision: self.doc.revision,
                });
                // 06 Editor Send: hide first, so the destination can take the foreground.
                self.set_shown(false);
            }
            EditorCommand::CopyAll => {
                let all = self.doc.text().to_owned();
                if all.is_empty() {
                    return;
                }
                let chars = all.chars().count();
                tx.copy(all);
                self.note(Note::Copied, tx);
                self.emit(EditorEvent::Copied { chars });
            }
            EditorCommand::Discard => {
                if self.doc.text().is_empty() {
                    return;
                }
                let old = std::mem::take(&mut self.doc);
                self.discarded = Some((old, Instant::now()));
                self.dirty_since = None;
                self.publish_context();
                tx.wake_after(DISCARD_UNDO);
            }
            EditorCommand::UndoDiscard => {
                if let Some((doc, _)) = self.discarded.take() {
                    self.doc = doc;
                    self.publish_context();
                }
            }
            EditorCommand::Hide => self.set_shown(false),
            EditorCommand::NewDraft => {
                // 13 §3.2 `⌘N`: the current draft stays in History.
                self.save_now();
                self.doc.reset();
                self.discarded = None;
                self.publish_context();
                self.emit(EditorEvent::Discarded);
            }
            EditorCommand::Report => self.emit(EditorEvent::Snapshot {
                text: self.doc.text().to_owned(),
                visible: self.shown,
                preview: self.preview.clone(),
                destination: self.destination.clone(),
            }),
        }
    }

    fn note(&mut self, note: Note, tx: &mut Tx) {
        self.note = Some((note, Instant::now()));
        tx.wake_after(NOTE_FOR);
    }
}

/// Timers are events (Rune AGENTS.md): autosave, the discard-undo window and footer notes.
fn poll(s: &mut EditorState, _t: f64, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let mut changed = false;
    if let Some(since) = s.dirty_since {
        let due = since + AUTOSAVE_AFTER;
        if now >= due {
            s.save_now();
            changed = true;
        } else {
            tx.wake_after(due - now);
        }
    }
    if let Some((_, at)) = s.discarded {
        if now >= at + DISCARD_UNDO {
            s.discarded = None;
            s.emit(EditorEvent::Discarded);
            changed = true;
        } else {
            tx.wake_after(at + DISCARD_UNDO - now);
        }
    }
    if let Some((_, at)) = s.note {
        if now >= at + NOTE_FOR {
            s.note = None;
            changed = true;
        } else {
            tx.wake_after(at + NOTE_FOR - now);
        }
    }
    changed
}

/// 13 §3.2 shortcuts. `⌘↩` also arrives as the `TextArea`'s submit.
fn on_key(s: &mut EditorState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let command = match &e.key {
        Key::Enter if e.mods.cmd => EditorCommand::Send,
        Key::Command('c') if e.mods.shift => EditorCommand::CopyAll,
        Key::Backspace if e.mods.cmd => EditorCommand::Discard,
        Key::Command('z') if s.discarded.is_some() && !e.mods.shift => EditorCommand::UndoDiscard,
        Key::Command('n') => EditorCommand::NewDraft,
        Key::Escape => EditorCommand::Hide,
        _ => return false,
    };
    s.run(command, tx);
    true
}

fn kit(a: Appearance) -> Kit {
    let r = roles(a);
    let mut k = Kit::neutral(a == Appearance::Dark);
    let (bg, fg, muted, accent) = (
        tokens::color(r.bg),
        tokens::color(r.fg),
        tokens::color(r.muted),
        tokens::color(r.accent),
    );
    k.c.bg_base = bg;
    k.c.hover = bg;
    k.c.text_base = fg;
    k.c.text_muted = muted;
    k.c.text_faint = muted;
    k.c.border_focus = bg; // the window's own border marks it; the field has none
    k.c.text_accent = accent;
    k.ty.ui = SANS_15;
    k.radius.md = 0.0;
    k.elevation = k.elevation.clone().with_input(Vec::new());
    k
}

fn view(s: &EditorState, cx: &mut Cx<EditorState>) -> El {
    let dark = cx.env().system_dark;
    let r = roles(if dark {
        Appearance::Dark
    } else {
        Appearance::Light
    });
    let (bg, fg, ash, rule, border, shadow) = (
        tokens::color(r.bg),
        tokens::color(r.fg),
        tokens::color(r.muted),
        tokens::color(r.rule),
        tokens::color(r.border),
        tokens::color(r.shadow),
    );
    s.publish_context();
    let k = &s.kits[usize::from(dark)];

    let destination = match &s.destination {
        Some(d) => format!("→ {}", d.name.to_lowercase()),
        None => "→ draft".to_owned(),
    };
    let state = if s.dirty_since.is_some() {
        "draft · saving…"
    } else {
        "draft · saved"
    };
    let title = row()
        .key("title")
        .w_full()
        .h(24.0)
        .center_y()
        .px(16.0)
        .child(text(destination).key("destination").font(MONO_11).color(fg))
        .child(el().grow(1.0))
        .child(text(state).key("saved").font(MONO_11).color(ash));

    let body = if s.discarded.is_some() {
        col().key("body").w_full().grow(1.0).padding(16.0).child(
            text("discarded · ↶ undo (⌘Z)")
                .key("undo")
                .font(MONO_11)
                .color(ash)
                .hit()
                .on_press_tx(|s: &mut EditorState, tx| s.run(EditorCommand::UndoDiscard, tx)),
        )
    } else {
        let area = rune_kit::TextArea::new(&s.doc.edit)
            .label("Parliq draft")
            .placeholder("hold ⌥ and speak")
            .width(None)
            .max_height(SIZE.1 - 48.0 - 32.0)
            .on_edit(|s: &mut EditorState| &mut s.doc.edit)
            .on_change(|s: &mut EditorState, tx| s.edited(tx))
            .on_submit(|s: &mut EditorState, tx| s.run(EditorCommand::Send, tx))
            .on_key(on_key)
            .build(k);
        col()
            .key("body")
            .w_full()
            .grow(1.0)
            .px(8.0)
            .py(8.0)
            .child(area)
    };

    // The realtime preview (AC-8.6): its own element, never the document.
    let preview = s.preview.as_ref().map(|p| {
        row()
            .key("preview")
            .w_full()
            .px(16.0)
            .gap(4.0)
            .child(
                text(tail(&p.stable, 160))
                    .font(SANS_15)
                    .color(fg)
                    .truncate_head(),
            )
            .child(text(&p.tentative).font(SANS_15).color(ash))
            .child(text("▌").font(SANS_15).color(tokens::color(r.accent)))
    });

    let hints = match s.note {
        Some((note, _)) => note.text().to_owned(),
        None => format!("{} w    ⌥ talk   ⌘↩ insert   ⌘⇧C copy   esc", s.doc.words()),
    };
    let footer = row()
        .key("footer")
        .w_full()
        .h(24.0)
        .center_y()
        .px(16.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], rule)
        .child(text(hints).key("hints").font(MONO_11).color(ash));

    let mut panel = col()
        .key("editor")
        .role("dialog")
        .label("Parliq editor")
        .size(SIZE.0 - 2.0, SIZE.1 - 2.0)
        .pin(Some(0.0), Some(0.0), None, None)
        .fill(bg)
        .border(1.0, border)
        .child(title)
        .child(body);
    if let Some(p) = preview {
        panel = panel.child(p);
    }
    panel = panel.child(footer);
    // 13 §3.2: square, 1 px border, hard shadow.
    el().key("root")
        .size(SIZE.0, SIZE.1)
        .child(
            el().key("shadow")
                .size(SIZE.0 - 2.0, SIZE.1 - 2.0)
                .pin(Some(2.0), Some(2.0), None, None)
                .fill(shadow),
        )
        .child(panel)
}

/// The last `n` characters of `s`, whole characters only.
fn tail(s: &str, n: usize) -> String {
    let skip = s.chars().count().saturating_sub(n);
    s.chars().skip(skip).collect()
}

/// What happens to the editor's window and GPU surface when it hides.
///
/// 13 §3.2 asks for `ReleaseWhenHidden`. At the pinned Rune rev each destroy/recreate of a
/// macOS overlay leaves an IOSurface, graphics memory and a thread behind (+2.25 MiB per
/// show/hide, unbounded; `perf editor-open-close`), so the agent keeps the window after its
/// first show (+5.9 MiB once, flat) until a Rune bump fixes it (ADR "editor GPU policy").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuPolicy {
    /// Destroyed at once (13 §3.2, `release_gpu_when_hidden`).
    ReleaseWhenHidden,
    /// Destroyed after staying hidden this long.
    ReleaseAfter(Duration),
    /// Kept after the first show.
    Keep,
}

impl GpuPolicy {
    pub const DEFAULT: GpuPolicy = GpuPolicy::Keep;
}

/// The floating editor, registered on the agent's app before `try_run`.
#[derive(Clone)]
pub struct RuneEditor {
    handle: OverlayHandle<EditorState>,
    context: Arc<Mutex<EditorContext>>,
}

impl RuneEditor {
    /// Registers the editor overlay (13 §3.2: bottom right, floating level). Nothing native
    /// exists until the first `show`; every hide gives the window and GPU surface back.
    pub fn install<S: 'static>(app: &mut rune::App<S>) -> Self {
        Self::install_with(app, GpuPolicy::DEFAULT)
    }

    /// [`install`](Self::install) with a GPU policy (the footprint comparison in
    /// `perf editor-open-close`).
    pub fn install_with<S: 'static>(app: &mut rune::App<S>, gpu: GpuPolicy) -> Self {
        let context = Arc::new(Mutex::new(EditorContext::default()));
        let spec = OverlaySpec {
            edge: ScreenEdge::Bottom,
            margin: MARGIN,
            align: Align::End,
            inset: MARGIN,
            interactive: true,
            ..OverlaySpec::new("Parliq Editor", SIZE, view)
        };
        let configured = spec
            .options(OverlayOptions {
                prewarm: false,
                keys: KeyPolicy::OnDemand,
                input: OverlayInput::All,
                ..Default::default()
            })
            .macos_level(FLOATING_LEVEL)
            .on_key(on_key)
            .poll(poll);
        let configured = match gpu {
            GpuPolicy::ReleaseWhenHidden => configured.release_gpu_when_hidden(),
            GpuPolicy::ReleaseAfter(after) => configured.release_gpu_after(after),
            GpuPolicy::Keep => configured,
        };
        let handle = app.overlay(configured, EditorState::new(context.clone()));
        let h = handle.clone();
        handle.update_if(move |s, _| {
            s.handle = Some(h);
            false
        });
        Self { handle, context }
    }

    /// Frames presented since launch (footprint checks: zero while hidden).
    pub fn presents(&self) -> u64 {
        self.handle.surface_stats().totals.presents
    }
}

impl EditorSurface for RuneEditor {
    fn set_sink(&self, sink: EditorSink) {
        self.handle.update_if(move |s, _| {
            s.sink = Some(sink);
            false
        });
    }

    fn insert_take(&self, take: EditorTake) {
        self.handle.update(move |s, tx| {
            if take.destination.is_some() {
                s.destination = take.destination.clone();
            }
            // A discarded draft whose undo window is still open goes for good: new text
            // starts a new draft.
            if s.discarded.take().is_some() {
                s.emit(EditorEvent::Discarded);
            }
            s.preview = None;
            s.doc.insert_take(&take);
            s.publish_context();
            s.save_now();
            s.set_shown(true);
            tx.instant();
        });
    }

    fn set_visible(&self, visible: bool, destination: Option<Destination>) {
        self.handle.update(move |s, tx| {
            if destination.is_some() {
                s.destination = destination;
            }
            s.set_shown(visible);
            tx.instant();
        });
    }

    fn restore(&self, text: String, revision: u64) {
        self.handle.update_if(move |s, _| {
            s.doc = Doc::new(text, revision);
            s.publish_context();
            false
        });
    }

    fn preview(&self, preview: Option<Preview>) {
        let min = Duration::from_millis(u64::from(motion::RT_MIN_INTERVAL_MS));
        self.handle.update_if(move |s, tx| {
            if !s.shown {
                return false; // hidden: no view, nothing to draw
            }
            let now = Instant::now();
            // 13 §2.9: at most one update per 160 ms; a clear always lands.
            if preview.is_some() && s.preview_at.is_some_and(|at| now < at + min) {
                return false;
            }
            s.preview_at = Some(now);
            s.preview = preview;
            tx.instant();
            true
        });
    }

    fn command(&self, command: EditorCommand) {
        self.handle.update(move |s, tx| s.run(command, tx));
    }

    fn send_result(&self, delivered: bool) {
        self.handle.update(move |s, tx| {
            s.sending = false;
            if delivered {
                // The coordinator closed the draft as sent; a new one starts here.
                s.doc.reset();
                s.publish_context();
            } else {
                s.note(Note::SendFailed, tx);
                s.set_shown(true);
            }
        });
    }

    fn context(&self) -> Option<EditorContext> {
        self.context.lock().ok().map(|c| c.clone())
    }

    fn availability(&self) -> EditorAvailability {
        match self.handle.availability() {
            Availability::Unknown => EditorAvailability::Unknown,
            Availability::Available => EditorAvailability::Available,
            Availability::Unavailable => EditorAvailability::Unavailable,
        }
    }
}
