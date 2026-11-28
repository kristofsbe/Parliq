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
//! - The realtime preview is a separate non-editable element drawn at the caret rect (13
//!   §3.2), never part of the document, its undo or autosave (AC-8.6). The field holds
//!   Rune's input focus while shown (not the keyboard: the panel isn't key), so its caret
//!   is drawn and `Cx::caret` reports where the next take lands.
//! - The title's `→ app ▾` opens a picker of the running apps; the pick is Send's
//!   destination for this draft (13 §3.2, §2.8 `⌘↩`). A Send whose activation fails opens it.
//! - Other threads feed it owned messages through [`RuneEditor`] (`EditorSurface`).

pub mod doc;

use crate::tokens::{self, MONO_11, SANS_15};
use doc::Doc;
use parliq_core::design::{Appearance, motion, roles};
use parliq_core::settings::OutputStyle;
use parliq_platform::{
    AppLister, Destination, EditorAvailability, EditorCommand, EditorContext, EditorEvent,
    EditorSink, EditorSurface, EditorTake, Preview,
};
use rune::{
    Align, Availability, Cx, El, KeyEvent, KeyPolicy, OverlayHandle, OverlayInput, OverlayOptions,
    OverlaySpec, ScreenEdge, Span, Tx, col, edit::Key, el, row, text, text_input,
};
use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 13 §3.2: 520 × 360 pt by default, bottom right of the display.
pub const SIZE: (f32, f32) = (520.0, 360.0);
const MARGIN: f32 = 24.0;
/// 13 §2.8 step 5.
const AUTOSAVE_AFTER: Duration = Duration::from_secs(2);
/// 13 §3.2: `⌘⌫` discards with `↶ undo` for 5 s.
const DISCARD_UNDO: Duration = Duration::from_secs(5);
/// How long a footer note (`copied`) stays.
const NOTE_FOR: Duration = Duration::from_millis(900);
/// How long a send-failed footer note stays (screen review #9).
const NOTE_FAILED_FOR: Duration = Duration::from_secs(3);
/// macOS `NSFloatingWindowLevel`: above normal windows, below the HUD's status level.
const FLOATING_LEVEL: isize = 3;
/// The caret preview moves to the next line when less than this is left right of the caret.
const PREVIEW_MIN_W: f32 = 140.0;
/// The text's left edge in window points (13 §3.2: 16 pt inset).
const TEXT_LEFT: f32 = 16.0;
/// The caret preview keeps the newest characters of the stable text.
const PREVIEW_CHARS: usize = 160;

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

    fn duration(self) -> Duration {
        match self {
            Note::Copied => NOTE_FOR,
            Note::SendFailed => NOTE_FAILED_FOR,
        }
    }
}

fn style_label(s: OutputStyle) -> &'static str {
    match s {
        OutputStyle::Light => "light",
        OutputStyle::AsIType => "as I type",
        OutputStyle::Verbatim => "verbatim",
    }
}

fn next_style(s: OutputStyle) -> OutputStyle {
    match s {
        OutputStyle::Light => OutputStyle::AsIType,
        OutputStyle::AsIType => OutputStyle::Verbatim,
        OutputStyle::Verbatim => OutputStyle::Light,
    }
}

/// The editor's state on the UI thread.
pub struct EditorState {
    doc: Doc,
    shown: bool,
    destination: Option<Destination>,
    style: OutputStyle,
    preview: Option<Preview>,
    preview_at: Option<Instant>,
    /// When the text last changed without a save since (autosave due 2 s later).
    dirty_since: Option<Instant>,
    note: Option<(Note, Instant)>,
    /// `⌘⌫` keeps the text for 5 s so `↶ undo` (or ⌘Z) brings it back.
    discarded: Option<(Doc, Instant)>,
    /// A Send is in flight for this document revision: the text stays until the coordinator
    /// answers, and takes arriving meanwhile queue in `deferred_takes` instead of being wiped.
    sending_revision: Option<u64>,
    /// Takes that arrived while a Send was in flight; replayed once Send settles.
    deferred_takes: Vec<EditorTake>,
    /// The destination picker's running apps while it's open, and the highlighted row.
    picker: Option<Vec<Destination>>,
    picker_sel: usize,
    /// Lasting reason shown inside the picker when a failed Send opened it (screen review #9).
    picker_reason: Option<String>,
    /// The user picked the destination: takes don't replace it until the draft ends.
    picked: bool,
    apps: Option<AppLister>,
    /// Where the view last drew the preview (`[x, y]` at the caret), for the harness.
    drawn_at: Cell<Option<[f32; 2]>>,
    sink: Option<EditorSink>,
    context: Arc<Mutex<EditorContext>>,
    handle: Option<OverlayHandle<EditorState>>,
}

impl EditorState {
    fn new(context: Arc<Mutex<EditorContext>>) -> Self {
        Self {
            doc: Doc::default(),
            shown: false,
            destination: None,
            style: OutputStyle::Light,
            preview: None,
            preview_at: None,
            dirty_since: None,
            note: None,
            discarded: None,
            sending_revision: None,
            deferred_takes: Vec::new(),
            picker: None,
            picker_sel: 0,
            picker_reason: None,
            picked: false,
            apps: None,
            drawn_at: Cell::new(None),
            sink: None,
            context,
            handle: None,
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
        if shown {
            // Rune's input focus, not the keyboard (the panel only becomes key on a click):
            // the caret draws and `Cx::caret` places the realtime preview there (13 §3.2).
            self.doc.edit.focused = true;
        } else {
            self.picker = None;
            self.picker_reason = None;
        }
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

    /// The title's `→ app ▾`: lists the running apps (the current destination highlighted),
    /// or closes the list when it's open.
    fn toggle_picker(&mut self) {
        if self.picker.take().is_some() {
            self.picker_reason = None;
            return;
        }
        let Some(apps) = &self.apps else { return };
        let list = apps();
        let current = self.destination.as_ref().map(|d| d.bundle_id.as_str());
        // Screen review #9: if the previous destination is gone, prefer a real app over Finder.
        self.picker_sel = list
            .iter()
            .position(|d| Some(d.bundle_id.as_str()) == current)
            .or_else(|| list.iter().position(|d| d.bundle_id != "com.apple.finder"))
            .unwrap_or(0);
        self.picker = Some(list);
    }

    /// A picker row: the draft's Send destination from now on (the coordinator stores it as
    /// the draft's target).
    fn pick(&mut self, bundle_id: &str) {
        let found = self
            .picker
            .as_ref()
            .and_then(|l| l.iter().find(|d| d.bundle_id == bundle_id).cloned());
        let Some(d) = found else { return };
        self.picker = None;
        self.picker_reason = None;
        self.picked = true;
        self.destination = Some(d.clone());
        self.emit(EditorEvent::Destination(d));
    }

    /// The draft ended (sent, new): the next one takes its destination from its takes again.
    fn draft_ended(&mut self) {
        self.picked = false;
        self.picker = None;
        self.picker_reason = None;
    }

    fn cycle_style(&mut self) {
        self.style = next_style(self.style);
        self.emit(EditorEvent::Style(self.style));
    }

    fn run(&mut self, command: EditorCommand, tx: &mut Tx) {
        match command {
            EditorCommand::OpenPicker => self.toggle_picker(),
            EditorCommand::Pick(bundle_id) => self.pick(&bundle_id),
            EditorCommand::Send => {
                if self.doc.text().trim().is_empty() || self.sending_revision.is_some() {
                    return;
                }
                self.save_now();
                self.sending_revision = Some(self.doc.revision);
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
                self.draft_ended();
                self.discarded = None;
                self.publish_context();
                self.emit(EditorEvent::Discarded);
            }
            EditorCommand::Report => self.emit(EditorEvent::Snapshot {
                text: self.doc.text().to_owned(),
                visible: self.shown,
                preview: self.preview.clone(),
                destination: self.destination.clone(),
                picker: self.picker.clone(),
                preview_at: self
                    .preview
                    .as_ref()
                    .and(self.drawn_at.get())
                    .map(|[x, y]| [x.round() as i32, y.round() as i32]),
                preview_lead: self
                    .preview
                    .as_ref()
                    .map(|_| self.doc.caret_lead().to_owned()),
            }),
        }
    }

    /// Applies a take to `self.doc` immediately (or queues it if a Send is in flight).
    fn insert_take_now(&mut self, take: EditorTake) {
        if self.sending_revision.is_some() {
            self.deferred_takes.push(take);
            return;
        }
        if take.destination.is_some() && !self.picked {
            self.destination = take.destination.clone();
        }
        // A discarded draft whose undo window is still open goes for good: new text
        // starts a new draft.
        if self.discarded.take().is_some() {
            self.emit(EditorEvent::Discarded);
        }
        self.preview = None;
        self.doc.insert_take(&take);
        self.publish_context();
        self.save_now();
        self.set_shown(true);
    }

    /// Settles an in-flight Send: resets only when nothing changed since Send started,
    /// then replays any takes that arrived while Send was in flight.
    fn finish_send(&mut self, delivered: bool) -> bool {
        let sent_rev = self.sending_revision.take();
        let deferred = std::mem::take(&mut self.deferred_takes);
        if delivered {
            // Only clear if the user didn't edit past the revision we sent.
            if sent_rev == Some(self.doc.revision) {
                self.doc.reset();
                self.draft_ended();
                self.publish_context();
            }
            for take in deferred {
                self.insert_take_now(take);
            }
            false
        } else {
            for take in deferred {
                self.insert_take_now(take);
            }
            // 13 §2.8 `⌘↩`: the draft stays and the destination picker opens with a lasting
            // reason explaining why Send failed (screen review #9).
            self.set_shown(true);
            if self.picker.is_none() {
                self.toggle_picker();
            }
            self.picker_reason = Some(match &self.destination {
                Some(d) => format!(
                    "couldn't send to {} · draft kept · pick another app",
                    d.name.to_lowercase()
                ),
                None => "couldn't send · draft kept · pick an app".into(),
            });
            true
        }
    }

    fn note(&mut self, note: Note, tx: &mut Tx) {
        self.note = Some((note, Instant::now()));
        tx.wake_after(note.duration());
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
    if let Some((note, at)) = s.note {
        let dur = note.duration();
        if now >= at + dur {
            s.note = None;
            changed = true;
        } else {
            tx.wake_after(at + dur - now);
        }
    }
    changed
}

/// 13 §3.2 shortcuts (`⌘↩` is a command chord, so the field never sees it). While the picker is
/// open, ↑/↓ move, ↩ picks and Esc closes it.
fn on_key(s: &mut EditorState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(list) = &s.picker {
        let n = list.len();
        match &e.key {
            Key::Up => s.picker_sel = s.picker_sel.saturating_sub(1),
            Key::Down if n > 0 => s.picker_sel = (s.picker_sel + 1).min(n - 1),
            Key::Enter => {
                if let Some(d) = list.get(s.picker_sel) {
                    let b = d.bundle_id.clone();
                    s.pick(&b);
                }
            }
            Key::Escape => {
                s.picker = None;
                s.picker_reason = None;
            }
            _ => return false,
        }
        return true;
    }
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

fn view(s: &EditorState, cx: &mut Cx<EditorState>) -> El {
    let dark = cx.env().system_dark;
    let r = roles(if dark {
        Appearance::Dark
    } else {
        Appearance::Light
    });
    let (bg, fg, ash, ember, rule, border, shadow) = (
        tokens::color(r.bg),
        tokens::color(r.fg),
        tokens::color(r.muted),
        tokens::color(r.accent),
        tokens::color(r.rule),
        tokens::color(r.border),
        tokens::color(r.shadow),
    );
    s.publish_context();

    let caret = if s.apps.is_some() { " ▾" } else { "" };
    let destination = match &s.destination {
        Some(d) => format!("→ {}{caret}", d.name.to_lowercase()),
        // Screen review #16: "→ draft ▾" reads oddly; without a target, Send delivers to
        // whichever app is frontmost.
        None => format!("→ frontmost app{caret}"),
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
        .child(
            text(destination)
                .key("destination")
                .font(MONO_11)
                .color(fg)
                .role("button")
                .label("Send destination")
                .hit()
                .on_press_tx(|s: &mut EditorState, tx| s.run(EditorCommand::OpenPicker, tx)),
        )
        .child(el().grow(1.0))
        .child(text(state).key("saved").font(MONO_11).color(ash));

    let body = if let Some(list) = &s.picker {
        picker_view(
            list,
            s.picker_sel,
            s.destination.as_ref(),
            s.picker_reason.as_deref(),
            fg,
            ash,
            bg,
            ember,
        )
    } else if s.discarded.is_some() {
        col().key("body").w_full().grow(1.0).padding(16.0).child(
            text("discarded · ↶ undo (⌘Z)")
                .key("undo")
                .font(MONO_11)
                .color(ash)
                .hit()
                .on_press_tx(|s: &mut EditorState, tx| s.run(EditorCommand::UndoDiscard, tx)),
        )
    } else {
        // 13 §3.2: Space Grotesk 15/22, 16 pt insets, ember caret (screen review #16).
        let input = text_input(&s.doc.edit, SANS_15)
            .key("body")
            .w_full()
            .color(fg)
            .caret(ember, ember.alpha(0.25))
            .placeholder("hold ⌥ and speak", ash)
            .label("Parliq draft")
            .on_edit(|s: &mut EditorState| &mut s.doc.edit)
            .on_input_change(|s: &mut EditorState, tx| s.edited(tx))
            // A plain Return in a paragraph arrives as the field's submit: it breaks the
            // line. Send is `⌘↩` only (13 §3.2), handled in `on_key` before the field.
            .on_submit(|s: &mut EditorState, tx| {
                s.doc.edit.insert("\n");
                s.edited(tx);
            })
            .on_input_key(on_key);
        col()
            .key("body-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(TEXT_LEFT)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .child(input)
    };

    // The realtime preview (AC-8.6): its own element, never the document. At the caret rect
    // when the field reports one (13 §3.2), else the line under the text.
    let at_caret = match (&s.preview, cx.caret("body"), &s.picker) {
        (Some(p), Some(c), None) if s.discarded.is_none() => Some((p, c)),
        _ => None,
    };
    s.drawn_at.set(at_caret.map(|(_, c)| [c[0], c[1]]));
    let lead = s.doc.caret_lead();
    let caret_preview = at_caret.map(|(p, c)| caret_preview(p, lead, c, fg, ash, bg, ember));
    let preview = s.preview.as_ref().filter(|_| at_caret.is_none()).map(|p| {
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
            .child(text("▌").font(SANS_15).color(ember))
    });

    // 13 §3.2 footer: word count, clickable style selector (applies to next take), key hints.
    let footer = row()
        .key("footer")
        .w_full()
        .h(24.0)
        .center_y()
        .px(16.0)
        .gap(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], rule);
    let footer = match s.note {
        Some((note, _)) => footer.child(text(note.text()).key("hints").font(MONO_11).color(fg)),
        None => footer
            .child(
                text(format!("{} w ·", s.doc.words()))
                    .font(MONO_11)
                    .color(ash),
            )
            .child(
                text(format!("{} ▾", style_label(s.style)))
                    .key("editor-style")
                    .font(MONO_11)
                    .color(fg)
                    .role("button")
                    .label("Cleanup style for next take")
                    .hit()
                    .on_press(|s: &mut EditorState| s.cycle_style()),
            )
            .child(el().grow(1.0))
            .child(
                text("⌥ talk   ⌘↩ insert   ⌘⇧C copy   esc")
                    .key("hints")
                    .font(MONO_11)
                    .color(ash),
            ),
    };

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
    let root = el()
        .key("root")
        .size(SIZE.0, SIZE.1)
        .child(
            el().key("shadow")
                .size(SIZE.0 - 2.0, SIZE.1 - 2.0)
                .pin(Some(2.0), Some(2.0), None, None)
                .fill(shadow),
        )
        .child(panel);
    match caret_preview {
        Some(p) => root.child(p),
        None => root,
    }
}

/// The destination picker (13 §3.2): the running apps, the current one inverse; a click
/// or ↩ picks, Esc closes.
#[allow(clippy::too_many_arguments)]
fn picker_view(
    list: &[Destination],
    sel: usize,
    current: Option<&Destination>,
    reason: Option<&str>,
    fg: rune::Color,
    ash: rune::Color,
    bg: rune::Color,
    ember: rune::Color,
) -> El {
    let mut c = col()
        .key("picker")
        .role("list")
        .label("Send to")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(8.0)
        .py(6.0)
        .gap(2.0);
    if let Some(why) = reason {
        c = c.child(
            row()
                .key("picker-reason")
                .w_full()
                .px(8.0)
                .py(3.0)
                .gap(6.0)
                .center_y()
                .fill(ember)
                .child(text("!").font(MONO_11).color(bg))
                .child(text(why).font(MONO_11).color(bg).wrap().grow(1.0)),
        );
    }
    c = c.child(
        text("send to · ↑↓ ↩ pick · esc")
            .font(MONO_11)
            .color(ash)
            .px(8.0),
    );
    if list.is_empty() {
        c = c.child(
            text("no other apps are running")
                .font(MONO_11)
                .color(ash)
                .px(8.0),
        );
    }
    let mut rows = col().key("picker-rows").w_full().gap(0.0);
    for (i, d) in list.iter().enumerate() {
        let on = i == sel;
        let mark = if current.is_some_and(|c| c.bundle_id == d.bundle_id) {
            "→ "
        } else {
            "  "
        };
        let b = d.bundle_id.clone();
        let mut r = row()
            .key(format!("pick-{}", d.bundle_id))
            .role("option")
            .label(d.name.as_str())
            .w_full()
            .h(22.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .child(
                text(format!("{mark}{}", d.name.to_lowercase()))
                    .font(MONO_11)
                    .color(if on { bg } else { fg })
                    .single_line(),
            )
            .child(el().grow(1.0))
            .child(
                text(d.bundle_id.as_str())
                    .font(MONO_11)
                    .color(if on { bg } else { ash })
                    .single_line()
                    .truncate_head(),
            )
            .hit()
            .on_press_tx(move |s: &mut EditorState, tx| s.run(EditorCommand::Pick(b.clone()), tx));
        if on {
            r = r.fill(fg);
        }
        rows = rows.child(r);
    }
    c.child(
        rows.scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .grow(1.0)
        .min_h(0.0),
    )
}

/// Conservative width estimate for one character in Space Grotesk 15 pt (screen review #2),
/// used to keep the first preview line beside the caret on a single line so continuation
/// lines wrap from `TEXT_LEFT` instead of indenting under the caret.
fn char_width_15(ch: char) -> f32 {
    match ch {
        ' ' => 4.4,
        'i' | 'l' | 'j' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 4.6,
        't' | 'f' | 'r' | '(' | ')' | '[' | ']' | '-' | '1' => 6.0,
        'm' | 'w' | 'M' | 'W' | '—' | '▌' => 13.0,
        c if c.is_ascii_uppercase() => 10.2,
        _ => 8.6,
    }
}

/// Splits `s` into `(first_line_end_byte, rest_start_byte)` at a word boundary so
/// `s[..first_line_end_byte]` fits within `max_w` pt of Space Grotesk 15. Returns
/// `(s.len(), s.len())` when the whole string fits on one line, or `(0, 0)` when even the
/// first word doesn't fit beside the caret.
fn split_first_line(s: &str, max_w: f32) -> (usize, usize) {
    let mut w = 0.0f32;
    let mut last_space: Option<(usize, usize)> = None;
    let mut saw_non_space = false;
    for (i, ch) in s.char_indices() {
        let cw = char_width_15(ch);
        if w + cw > max_w {
            return match last_space {
                Some((end, next)) => (end, next),
                None => (0, 0),
            };
        }
        w += cw;
        if ch == ' ' {
            if saw_non_space {
                last_space = Some((i, i + ch.len_utf8()));
            }
        } else {
            saw_non_space = true;
        }
    }
    (s.len(), s.len())
}

/// Builds color spans for the slice `s[lo..hi]` given the byte boundaries of stable and
/// tentative text inside `s`.
fn slice_spans(
    lo: usize,
    hi: usize,
    t0: usize,
    t1: usize,
    fg: rune::Color,
    ash: rune::Color,
    ember: rune::Color,
) -> Vec<Span> {
    let mut spans = Vec::with_capacity(3);
    for (a, b, color) in [
        (lo, hi.min(t0), fg),
        (lo.max(t0), hi.min(t1), ash),
        (lo.max(t1), hi, ember),
    ] {
        if a < b {
            spans.push(Span::new(a - lo, b - lo).color(color));
        }
    }
    spans
}

/// The realtime preview at the caret rect (13 §3.2, screen review #2): stable in the text
/// colour, tentative in ash, the ember `▌`, on the panel's background so nothing after the
/// caret shows through. Line 1 sits right of the caret when there's room; continuation
/// lines wrap at full width from `TEXT_LEFT` so text doesn't indent into a narrow column.
fn caret_preview(
    p: &Preview,
    lead: &str,
    caret: [f32; 4],
    fg: rune::Color,
    ash: rune::Color,
    bg: rune::Color,
    ember: rune::Color,
) -> El {
    let [x, y, _, h] = caret;
    let right = SIZE.0 - TEXT_LEFT;
    let beside = right - x >= PREVIEW_MIN_W;
    let bottom = SIZE.1 - 26.0; // above the footer rule
    let stable = tail(&p.stable, PREVIEW_CHARS);
    let gap = if stable.is_empty() || p.tentative.is_empty() {
        ""
    } else {
        " "
    };
    let lead = if beside && !(stable.is_empty() && p.tentative.is_empty()) {
        lead
    } else {
        ""
    };
    let content = format!("{lead}{stable}{gap}{}▌", p.tentative);
    let t0 = lead.len() + stable.len() + gap.len();
    let t1 = t0 + p.tentative.len();

    let x0 = x + 3.0;
    let first_w = (right - x0 - 4.0).max(0.0);
    let (line1_end, rest_start) = if beside {
        split_first_line(&content, first_w)
    } else {
        (0, 0)
    };

    if line1_end == 0 {
        // Whole preview starts cleanly at `TEXT_LEFT` on the next line (drop leading space).
        let trim = content.len() - content.trim_start_matches(' ').len();
        let spans = slice_spans(trim, content.len(), t0, t1, fg, ash, ember);
        let y0 = y + h;
        return col()
            .key("preview")
            .role("status")
            .label("live preview")
            .pin(Some(TEXT_LEFT), Some(y0), None, None)
            .w(right - TEXT_LEFT)
            .max_h((bottom - y0).max(h))
            .clip_rounded(0.0)
            .fill(bg)
            .child(
                text(&content[trim..])
                    .font(SANS_15)
                    .color(fg)
                    .spans(spans)
                    .wrap()
                    .w_full(),
            );
    }

    let line1_spans = slice_spans(0, line1_end, t0, t1, fg, ash, ember);
    let first = col()
        .key("preview-line1")
        .pin(Some(x0), Some(y), None, None)
        .w((right - x0).max(1.0))
        .max_h((bottom - y).max(h))
        .clip_rounded(0.0)
        .fill(bg)
        .child(
            text(&content[..line1_end])
                .font(SANS_15)
                .color(fg)
                .spans(line1_spans)
                .single_line(),
        );
    let mut wrap = el()
        .key("preview")
        .role("status")
        .label("live preview")
        .size(SIZE.0, SIZE.1)
        .pin(Some(0.0), Some(0.0), None, None)
        .child(first);
    if rest_start < content.len() && y + h < bottom {
        let rest_spans = slice_spans(rest_start, content.len(), t0, t1, fg, ash, ember);
        let y_next = y + h;
        wrap = wrap.child(
            col()
                .key("preview-rest")
                .pin(Some(TEXT_LEFT), Some(y_next), None, None)
                .w(right - TEXT_LEFT)
                .max_h((bottom - y_next).max(h))
                .clip_rounded(0.0)
                .fill(bg)
                .child(
                    text(&content[rest_start..])
                        .font(SANS_15)
                        .color(fg)
                        .spans(rest_spans)
                        .wrap()
                        .w_full(),
                ),
        );
    }
    wrap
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

    /// Where the destination picker gets the running apps (13 §3.2 `→ app ▾`). Without it
    /// the title shows the destination only.
    pub fn set_app_lister(&self, apps: AppLister) {
        self.handle.update_if(move |s, _| {
            s.apps = Some(apps);
            false
        });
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
            s.insert_take_now(take);
            tx.instant();
        });
    }

    fn set_visible(&self, visible: bool, destination: Option<Destination>) {
        self.handle.update(move |s, tx| {
            if destination.is_some() && !s.picked {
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
            if s.finish_send(delivered) {
                s.note(Note::SendFailed, tx);
            }
        });
    }

    fn set_style(&self, style: OutputStyle) {
        self.handle.update_if(move |s, _| {
            if s.style == style {
                return false;
            }
            s.style = style;
            s.shown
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

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_platform::EditorReason;

    fn take(text: &str) -> EditorTake {
        EditorTake {
            text: text.into(),
            reason: EditorReason::EditorMode,
            destination: None,
            context_epoch: None,
        }
    }

    // review 2026-11-28 #10: a take inserted while Editor Send is in flight must not be
    // wiped when Send succeeds, and must be kept alongside the original if Send fails.
    #[test]
    fn send_in_flight_preserves_new_take_on_success_and_failure() {
        let mut s = EditorState::new(Arc::new(Mutex::new(EditorContext::default())));
        s.insert_take_now(take("first take."));
        assert_eq!(s.doc.text(), "first take.");
        // Begin Send at current revision.
        s.save_now();
        s.sending_revision = Some(s.doc.revision);
        s.set_shown(false);
        // A new take arrives while Send is in flight.
        s.insert_take_now(take("second take."));
        assert_eq!(s.doc.text(), "first take.");
        assert_eq!(s.deferred_takes.len(), 1);
        // Send succeeds: first take clears, second take is preserved and shown.
        assert!(!s.finish_send(true));
        assert_eq!(s.doc.text(), "second take.");
        assert!(s.shown);

        // Now test Send failure while a third take is queued: both stay.
        s.save_now();
        s.sending_revision = Some(s.doc.revision);
        s.set_shown(false);
        s.insert_take_now(take("third take."));
        assert!(s.finish_send(false));
        assert_eq!(s.doc.text(), "second take. third take.");
        assert!(s.shown);
    }

    // screen review 2026-11-28 #2: caret preview splits at a word boundary so line 1 stays
    // beside the caret and continuation lines wrap from TEXT_LEFT instead of caret x.
    #[test]
    fn caret_preview_splits_first_line_at_word_boundary() {
        let s = " Please send the final draft to the whole team before lunch tomorrow▌";
        let (end, rest) = split_first_line(s, 300.0);
        assert!(end > 0 && end < s.len(), "should split: {end}..{rest}");
        assert!(rest > end, "space consumed between lines");
        assert!(!s[..end].ends_with(' '));
        assert!(!s[rest..].starts_with(' '));
        // Short string fits on one line.
        assert_eq!(
            split_first_line(" hello▌", 300.0),
            (" hello▌".len(), " hello▌".len())
        );
        // Tiny width drops the whole preview to the next line cleanly.
        assert_eq!(split_first_line(" supercalifragilistic▌", 40.0), (0, 0));
    }

    // screen review 2026-11-28 #9: failed Send keeps a lasting reason in the picker and
    // skips Finder when another regular app is available.
    #[test]
    fn failed_send_sets_picker_reason_and_skips_finder() {
        let mut s = EditorState::new(Arc::new(Mutex::new(EditorContext::default())));
        s.destination = Some(Destination {
            bundle_id: "com.apple.TextEdit".into(),
            name: "TextEdit".into(),
        });
        s.apps = Some(Arc::new(|| {
            vec![
                Destination {
                    bundle_id: "com.apple.finder".into(),
                    name: "Finder".into(),
                },
                Destination {
                    bundle_id: "app.parliq.target.dev".into(),
                    name: "Parliq Target".into(),
                },
            ]
        }));
        s.sending_revision = Some(1);
        assert!(s.finish_send(false));
        assert_eq!(s.picker_sel, 1, "should select Parliq Target, not Finder");
        assert!(
            s.picker_reason
                .as_deref()
                .is_some_and(|r| r.contains("textedit")),
            "picker_reason={:?}",
            s.picker_reason
        );
        s.pick("app.parliq.target.dev");
        assert_eq!(s.picker_reason, None);
    }
}
