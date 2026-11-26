//! `--s10 <out.json> <fixtures dir>`: spike S10, paste route × app fixtures (12 §S10;
//! 06 · Route fixture table and acceptance tests 2, 3 and 6).
//!
//! Pastes a fixed payload set (ASCII, accents with combining marks, emoji with
//! surrogate pairs and ZWJ, multi-line, a ~2 KB paragraph) through the real
//! [`Deliverer`] into each installed target with the target frontmost, once per route
//! (`ToPid`, then `Hid`), and checks every landing with a readback that does not use
//! the deliverer's own verification:
//! - TextEdit and Notes: the focused text area's whole AX value, before and after;
//! - Terminal and Ghostty: the bytes a raw-mode tty reader (`term-reader.sh`) receives;
//! - Safari and Chrome: the page reports its field value (length and FNV-1a hash) in
//!   the window title (`s10.js`), read through AX;
//! - Visual Studio Code: the edited file, saved by `files.autoSave`.
//!
//! Also: the Command-layer chord under Belgian AZERTY, Dvorak–QWERTY⌘ and Dvorak, a
//! held-modifier Draft, and a pasteboard provider that never answers (Draft at the
//! snapshot deadline, at most one stalled reader, nothing posted). The clipboard
//! sentinel is compared after every attempt.
//!
//! Launched by `cargo xtask s10` through LaunchServices, like the delivery probe, so
//! TCC attributes posting and AX to the installed agent.

use super::probe::{
    self, ProbeWindow, board_snapshot, deliver_with, describe, install_edit_menu, pump,
    write_sentinel,
};
use super::{Deliverer, MacClipboard, Snapshot, ffi};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, MainThreadMarker, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSPasteboard, NSPasteboardItem,
    NSPasteboardItemDataProvider, NSPasteboardType, NSPasteboardWriting, NSRunningApplication,
    NSWorkspace,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGPreflightPostEventAccess,
};
use objc2_foundation::{NSArray, NSString};
use parliq_deliver::{DeliveryOutcome, PasteRoute};
use parliq_platform::{ClipboardTxn, SYNTHETIC_EVENT_TAG};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BRACKET_START: &str = "\u{1b}[200~";
const BRACKET_END: &str = "\u{1b}[201~";
/// How long a readback may take to show the payload after the receipt.
const LAND_DEADLINE: Duration = Duration::from_secs(4);
/// The browser fixture commits one second after the last input event.
const COMMIT_DEADLINE: Duration = Duration::from_secs(5);

/// Run start, so every record carries `t_s` to line it up with the recording.
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn t_s() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

// ---------------------------------------------------------------- payloads

fn payloads() -> Vec<(&'static str, String)> {
    let mut long = String::new();
    let mut i = 1;
    while long.len() < 2000 {
        long.push_str(&format!(
            "Sentence {i} of the long paragraph keeps going with plain words, commas, \
             and one period. "
        ));
        i += 1;
    }
    long.push_str("The end.");
    vec![
        ("ascii", "Hello from Parliq, take one.".to_string()),
        (
            "accents",
            "Naïve café, déjà vu: Ærøskøbing, Größe, e\u{301}cole, n\u{303}, ½ ✓".to_string(),
        ),
        ("emoji", "Emoji 😀 👍🏽 👨‍👩‍👧 🇧🇪 done".to_string()),
        (
            "multiline",
            "Line one\nLine two\n\tindented three\nlast line".to_string(),
        ),
        ("long", long),
    ]
}

/// Ways a field may legitimately normalize line breaks (HTML `<input>` value
/// sanitization, a terminal's Return for LF, contenteditable's trailing break).
fn candidates(payload: &str) -> Vec<(&'static str, String)> {
    use unicode_normalization::UnicodeNormalization;
    let mut v = vec![("exact", payload.to_string())];
    let nfc: String = payload.nfc().collect();
    if nfc != payload {
        // Canonically equivalent: WebKit composes combining marks on paste.
        v.push(("nfc", nfc));
    }
    if payload.contains('\n') {
        v.push(("lf_to_cr", payload.replace('\n', "\r")));
        v.push(("lf_stripped", payload.replace('\n', "")));
        v.push(("lf_to_space", payload.replace('\n', " ")));
        v.push(("tab_to_spaces", payload.replace('\t', "    ")));
    }
    v.push(("trailing_lf_added", format!("{payload}\n")));
    v
}

fn classify(payload: &str, landed: &str) -> String {
    if landed.is_empty() {
        return "nothing".into();
    }
    candidates(payload)
        .into_iter()
        .find(|(_, c)| c == landed)
        .map(|(n, _)| {
            if n == "exact" {
                "exact".to_string()
            } else {
                format!("normalized:{n}")
            }
        })
        .unwrap_or_else(|| "mismatch".into())
}

/// FNV-1a over UTF-16 code units, as `s10.js` computes it.
fn fnv16(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for u in s.encode_utf16() {
        h ^= u32::from(u);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

// ---------------------------------------------------------------- targets

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Textarea,
    Input,
    ContentEditable,
}

impl Field {
    fn page(self) -> &'static str {
        match self {
            Field::Textarea => "textarea.html",
            Field::Input => "input.html",
            Field::ContentEditable => "contenteditable.html",
        }
    }
    fn kind(self) -> &'static str {
        match self {
            Field::Textarea => "textarea",
            Field::Input => "input",
            Field::ContentEditable => "contenteditable",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    TextEdit,
    Notes,
    Terminal,
    Ghostty,
    Safari(Field),
    Chrome(Field),
    VsCode,
}

struct AppDef {
    bundle: &'static str,
    path: &'static str,
}

impl Kind {
    fn name(self) -> String {
        match self {
            Kind::TextEdit => "TextEdit".into(),
            Kind::Notes => "Notes".into(),
            Kind::Terminal => "Terminal".into(),
            Kind::Ghostty => "Ghostty".into(),
            Kind::Safari(f) => format!("Safari · {}", f.kind()),
            Kind::Chrome(f) => format!("Google Chrome · {}", f.kind()),
            Kind::VsCode => "Visual Studio Code".into(),
        }
    }

    fn app(self) -> AppDef {
        let (bundle, path) = match self {
            Kind::TextEdit => ("com.apple.TextEdit", "/System/Applications/TextEdit.app"),
            Kind::Notes => ("com.apple.Notes", "/System/Applications/Notes.app"),
            Kind::Terminal => (
                "com.apple.Terminal",
                "/System/Applications/Utilities/Terminal.app",
            ),
            Kind::Ghostty => ("com.mitchellh.ghostty", "/Applications/Ghostty.app"),
            Kind::Safari(_) => ("com.apple.Safari", "/Applications/Safari.app"),
            Kind::Chrome(_) => ("com.google.Chrome", "/Applications/Google Chrome.app"),
            Kind::VsCode => (
                "com.microsoft.VSCode",
                "/Applications/Visual Studio Code.app",
            ),
        };
        AppDef { bundle, path }
    }
}

const TARGETS: &[Kind] = &[
    Kind::TextEdit,
    Kind::Notes,
    Kind::Terminal,
    Kind::Ghostty,
    Kind::Safari(Field::Textarea),
    Kind::Safari(Field::Input),
    Kind::Safari(Field::ContentEditable),
    Kind::Chrome(Field::Textarea),
    Kind::Chrome(Field::Input),
    Kind::Chrome(Field::ContentEditable),
    Kind::VsCode,
];

/// Targets 12/06 name that this host does not have.
const PENDING: &[(&str, &str)] = &[
    ("Slack", "/Applications/Slack.app"),
    ("T3 Code", "/Applications/T3 Code.app"),
];

enum Readback {
    Ax,
    File { path: PathBuf, terminal: bool },
    Title(Field),
}

struct Session {
    kind: Kind,
    pid: i32,
    bundle: &'static str,
    read: Readback,
}

struct Ctx {
    tmp: PathBuf,
    fixtures: PathBuf,
    /// Bundles running before the run: never terminated.
    running_before: Vec<&'static str>,
    /// Bundles this run launched, terminated at the end.
    launched: Vec<&'static str>,
    pkill: Vec<String>,
}

fn running(bundle: &str) -> Vec<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle))
        .to_vec()
}

fn frontmost() -> Option<(String, i32)> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some((
        app.bundleIdentifier()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        app.processIdentifier(),
    ))
}

fn wait_front(mtm: MainThreadMarker, bundle: &str, timeout: Duration) -> Option<i32> {
    let t = Instant::now();
    loop {
        if let Some((b, pid)) = frontmost()
            && b == bundle
        {
            return Some(pid);
        }
        if t.elapsed() > timeout {
            return None;
        }
        pump(mtm, Duration::from_millis(50));
    }
}

fn open(args: &[&str]) -> bool {
    Command::new("/usr/bin/open")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A key chord for fixture setup (new note, select all): never a paste.
fn post_key(pid: i32, keycode: u16, command: bool) {
    let source = CGEventSource::new(CGEventSourceStateID::Private);
    for down in [true, false] {
        if let Some(ev) = CGEvent::new_keyboard_event(source.as_deref(), keycode, down) {
            let flags = if command {
                CGEventFlags::MaskCommand
            } else {
                CGEventFlags(0)
            };
            CGEvent::set_flags(Some(&ev), flags);
            CGEvent::set_integer_value_field(
                Some(&ev),
                CGEventField::EventSourceUserData,
                SYNTHETIC_EVENT_TAG,
            );
            CGEvent::post_to_pid(pid, Some(&ev));
        }
    }
}

struct TitleState {
    focused: bool,
    commits: u64,
    len: u64,
    hash: u32,
    live: u64,
}

fn parse_title(t: &str, field: Field) -> Option<TitleState> {
    let at = t.find("S10|")?;
    let parts: Vec<&str> = t[at..].split('|').collect();
    if parts.len() < 7 || parts[1] != field.kind() {
        return None;
    }
    let live = parts[6]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    Some(TitleState {
        focused: parts[2] == "f",
        commits: parts[3].parse().ok()?,
        len: parts[4].parse().ok()?,
        hash: u32::from_str_radix(parts[5], 16).ok()?,
        live,
    })
}

fn title_state(d: &Deliverer, pid: i32, field: Field) -> Option<TitleState> {
    d.read_window_title(pid)
        .and_then(|t| parse_title(&t, field))
}

fn wait_title_focus(mtm: MainThreadMarker, d: &Deliverer, pid: i32, field: Field) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(8) {
        if title_state(d, pid, field).is_some_and(|s| s.focused) {
            return true;
        }
        pump(mtm, Duration::from_millis(100));
    }
    false
}

fn write_exec(path: &Path, body: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"))
}

fn open_target(
    mtm: MainThreadMarker,
    d: &Deliverer,
    ctx: &mut Ctx,
    kind: Kind,
) -> Result<Session, String> {
    let app = kind.app();
    if !Path::new(app.path).exists() {
        return Err(format!("not installed ({})", app.path));
    }
    if !ctx.running_before.contains(&app.bundle) && !ctx.launched.contains(&app.bundle) {
        ctx.launched.push(app.bundle);
    }
    let front = |mtm, secs| {
        wait_front(mtm, app.bundle, Duration::from_secs(secs))
            .ok_or_else(|| "did not come to the front".to_string())
    };
    let session = |pid, read| Session {
        kind,
        pid,
        bundle: app.bundle,
        read,
    };
    match kind {
        Kind::TextEdit => {
            let doc = ctx.tmp.join("textedit.txt");
            std::fs::write(&doc, "").map_err(|e| e.to_string())?;
            open(&["-F", "-a", app.path, &doc.to_string_lossy()]);
            let pid = front(mtm, 10)?;
            pump(mtm, Duration::from_millis(800));
            Ok(session(pid, Readback::Ax))
        }
        Kind::Notes => {
            open(&["-F", "-a", app.path]);
            let pid = front(mtm, 15)?;
            pump(mtm, Duration::from_millis(2000));
            // Escape cancels the first-launch iCloud prompt (Return would open System
            // Settings); then ⌘N (US key code for n) makes a new note with the caret
            // in its body. An empty body has no AX value yet, so it reads as "".
            post_key(pid, 53, false);
            pump(mtm, Duration::from_millis(800));
            post_key(pid, 45, true);
            pump(mtm, Duration::from_millis(1500));
            Ok(session(pid, Readback::Ax))
        }
        Kind::Terminal | Kind::Ghostty => {
            let tag = if matches!(kind, Kind::Terminal) {
                "terminal"
            } else {
                "ghostty"
            };
            let out = ctx.tmp.join(format!("{tag}.bin"));
            std::fs::write(&out, "").map_err(|e| e.to_string())?;
            let reader = ctx.fixtures.join("term-reader.sh");
            let script = ctx.tmp.join(format!("{tag}-s10-reader.command"));
            write_exec(
                &script,
                &format!(
                    "#!/bin/sh\nexec /bin/sh {} {}\n",
                    sh_quote(&reader),
                    sh_quote(&out)
                ),
            )
            .map_err(|e| e.to_string())?;
            ctx.pkill.push(out.to_string_lossy().into_owned());
            let script_s = script.to_string_lossy().into_owned();
            if matches!(kind, Kind::Terminal) {
                open(&["-a", app.path, &script_s]);
            } else {
                open(&[
                    "-na",
                    app.path,
                    "--args",
                    &format!("--command={script_s}"),
                    "--wait-after-command=false",
                    "--confirm-close-surface=false",
                    "--quit-after-last-window-closed=true",
                    "--window-save-state=never",
                ]);
            }
            let pid = front(mtm, 15)?;
            // The reader prints one line before raw mode; then it is ready.
            let t = Instant::now();
            while std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) == 0
                && t.elapsed() < Duration::from_secs(10)
            {
                pump(mtm, Duration::from_millis(100));
            }
            pump(mtm, Duration::from_millis(1200));
            // The reader's banner is not part of any payload.
            let _ = std::fs::write(&out, "");
            Ok(session(
                pid,
                Readback::File {
                    path: out,
                    terminal: true,
                },
            ))
        }
        Kind::Safari(field) => {
            let page = ctx.fixtures.join(field.page());
            open(&["-a", app.path, &page.to_string_lossy()]);
            let pid = front(mtm, 15)?;
            // A new Safari window keeps key focus in the address field; Tab moves it
            // into the page, whose focus handler focuses the fixture field.
            if !wait_title_focus(mtm, d, pid, field) {
                post_key(pid, 48, false);
                if !wait_title_focus(mtm, d, pid, field) {
                    return Err(format!(
                        "the fixture page did not report a focused field (title {:?})",
                        d.read_window_title(pid)
                    ));
                }
            }
            Ok(session(pid, Readback::Title(field)))
        }
        Kind::Chrome(field) => {
            let page = ctx.fixtures.join(field.page());
            let data = ctx.tmp.join("chrome-data");
            ctx.pkill.push(data.to_string_lossy().into_owned());
            open(&[
                "-na",
                app.path,
                "--args",
                &format!("--user-data-dir={}", data.to_string_lossy()),
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
                "--password-store=basic",
                "--use-mock-keychain",
                &format!("file://{}", page.to_string_lossy()),
            ]);
            let pid = front(mtm, 20)?;
            if !wait_title_focus(mtm, d, pid, field) {
                return Err("the fixture page did not report a focused field".into());
            }
            Ok(session(pid, Readback::Title(field)))
        }
        Kind::VsCode => {
            let base = ctx.tmp.join("vscode");
            let user = base.join("data/User");
            std::fs::create_dir_all(&user).map_err(|e| e.to_string())?;
            std::fs::write(
                user.join("settings.json"),
                r#"{
  "files.autoSave": "afterDelay",
  "files.autoSaveDelay": 100,
  "workbench.startupEditor": "none",
  "workbench.tips.enabled": false,
  "workbench.welcomePage.walkthroughs.openOnInstall": false,
  "telemetry.telemetryLevel": "off",
  "update.mode": "none",
  "security.workspace.trust.enabled": false,
  "editor.formatOnPaste": false,
  "editor.quickSuggestions": { "other": false, "comments": false, "strings": false },
  "files.insertFinalNewline": false,
  "files.trimTrailingWhitespace": false,
  "files.eol": "\n",
  "window.restoreWindows": "none",
  "extensions.autoCheckUpdates": false,
  "extensions.autoUpdate": false,
  "chat.disableAIFeatures": true
}"#,
            )
            .map_err(|e| e.to_string())?;
            let file = base.join("target.txt");
            std::fs::write(&file, "").map_err(|e| e.to_string())?;
            let data = base.join("data");
            ctx.pkill.push(data.to_string_lossy().into_owned());
            open(&[
                "-na",
                app.path,
                "--args",
                "--user-data-dir",
                &data.to_string_lossy(),
                "--extensions-dir",
                &base.join("ext").to_string_lossy(),
                "--disable-extensions",
                "--password-store=basic",
                "--new-window",
                &file.to_string_lossy(),
            ]);
            let pid = front(mtm, 30)?;
            pump(mtm, Duration::from_millis(4000));
            Ok(session(
                pid,
                Readback::File {
                    path: file,
                    terminal: false,
                },
            ))
        }
    }
}

// ---------------------------------------------------------------- readback

enum Before {
    Text(String),
    Bytes(usize),
    Commits(u64),
}

impl Session {
    fn before(&self, d: &Deliverer) -> Result<Before, String> {
        match &self.read {
            // An empty text area may have no AX value at all (Notes): read it as "".
            Readback::Ax => Ok(Before::Text(
                d.read_focused_value(self.pid).unwrap_or_default(),
            )),
            Readback::File { path, .. } => Ok(Before::Bytes(
                std::fs::read(path).map(|b| b.len()).unwrap_or(0),
            )),
            Readback::Title(field) => match title_state(d, self.pid, *field) {
                Some(s) if s.focused && s.live == 0 => Ok(Before::Commits(s.commits)),
                Some(s) if !s.focused => Err("fixture field not focused".into()),
                Some(_) => Err("fixture field not empty".into()),
                None => Err("fixture title unreadable".into()),
            },
        }
    }

    /// Cheap check that something landed (for the time to first observed text).
    fn changed(&self, d: &Deliverer, before: &Before) -> bool {
        match (&self.read, before) {
            (Readback::Ax, Before::Text(b)) => {
                d.read_focused_value(self.pid).is_some_and(|v| v != *b)
            }
            (Readback::File { path, .. }, Before::Bytes(n)) => {
                std::fs::metadata(path)
                    .map(|m| m.len() as usize)
                    .unwrap_or(0)
                    != *n
            }
            (Readback::Title(field), Before::Commits(c)) => {
                title_state(d, self.pid, *field).is_some_and(|s| s.live > 0 || s.commits != *c)
            }
            _ => false,
        }
    }

    /// Waits for the landing to settle and classifies it against `payload`.
    fn settle(
        &self,
        mtm: MainThreadMarker,
        d: &Deliverer,
        before: &Before,
        payload: &str,
    ) -> Value {
        let t = Instant::now();
        match (&self.read, before) {
            (Readback::Ax, Before::Text(b)) => {
                let mut last: Option<String> = None;
                let mut stable_since = Instant::now();
                while t.elapsed() < LAND_DEADLINE {
                    let v = d.read_focused_value(self.pid);
                    if v != last {
                        last = v;
                        stable_since = Instant::now();
                    } else if last.as_deref().is_some_and(|v| v != b)
                        && stable_since.elapsed() > Duration::from_millis(300)
                    {
                        break;
                    }
                    pump(mtm, Duration::from_millis(40));
                }
                let now = last.unwrap_or_default();
                let (landed, appended) = match now.strip_prefix(b.as_str()) {
                    Some(rest) => (rest.to_string(), true),
                    None => (now.clone(), false),
                };
                json!({
                    "method": "ax_value",
                    "match": classify(payload, &landed),
                    "appended_at_end": appended,
                    "landed_len16": landed.encode_utf16().count(),
                    "landed_preview": preview(&landed),
                })
            }
            (Readback::File { path, terminal }, Before::Bytes(n)) => {
                let mut last_len = usize::MAX;
                let mut stable_since = Instant::now();
                let mut bytes = Vec::new();
                while t.elapsed() < LAND_DEADLINE {
                    bytes = std::fs::read(path).unwrap_or_default();
                    if bytes.len() != last_len {
                        last_len = bytes.len();
                        stable_since = Instant::now();
                    } else if bytes.len() > *n
                        && stable_since.elapsed() > Duration::from_millis(400)
                    {
                        break;
                    }
                    pump(mtm, Duration::from_millis(40));
                }
                let new = bytes.get(*n..).unwrap_or_default();
                let raw = String::from_utf8_lossy(new).into_owned();
                let mut landed = raw.as_str();
                let bracketed = landed.starts_with(BRACKET_START) && landed.ends_with(BRACKET_END);
                if bracketed {
                    landed = &landed[BRACKET_START.len()..landed.len() - BRACKET_END.len()];
                }
                json!({
                    "method": if *terminal { "tty_bytes" } else { "saved_file" },
                    "match": classify(payload, landed),
                    "bracketed_paste": bracketed,
                    "valid_utf8": std::str::from_utf8(new).is_ok(),
                    "landed_len16": landed.encode_utf16().count(),
                    "landed_preview": preview(landed),
                })
            }
            (Readback::Title(field), Before::Commits(c)) => {
                let mut got = None;
                while t.elapsed() < COMMIT_DEADLINE {
                    if let Some(s) = title_state(d, self.pid, *field)
                        && s.commits > *c
                    {
                        got = Some(s);
                        break;
                    }
                    pump(mtm, Duration::from_millis(60));
                }
                let Some(s) = got else {
                    return json!({ "method": "page_title_hash", "match": "nothing" });
                };
                let m = if s.len == 0 {
                    "nothing".to_string()
                } else {
                    candidates(payload)
                        .into_iter()
                        .find(|(_, cand)| {
                            cand.encode_utf16().count() as u64 == s.len && fnv16(cand) == s.hash
                        })
                        .map(|(n, _)| {
                            if n == "exact" {
                                "exact".to_string()
                            } else {
                                format!("normalized:{n}")
                            }
                        })
                        .unwrap_or_else(|| "mismatch".into())
                };
                json!({
                    "method": "page_title_hash",
                    "match": m,
                    "landed_len16": s.len,
                    "landed_fnv1a": format!("{:08x}", s.hash),
                    "expected_len16": payload.encode_utf16().count(),
                    "expected_fnv1a": format!("{:08x}", fnv16(payload)),
                })
            }
            _ => json!({ "method": "none", "match": "nothing" }),
        }
    }
}

fn preview(s: &str) -> String {
    let n = s.chars().count();
    if n <= 120 {
        s.to_string()
    } else {
        let head: String = s.chars().take(60).collect();
        let tail: String = s.chars().skip(n - 40).collect();
        format!("{head}…({n} chars)…{tail}")
    }
}

fn clipboard_ok(sentinel: &Option<Snapshot>) -> bool {
    let now = board_snapshot();
    let markers = now.as_ref().is_some_and(|s| {
        s.items.iter().flatten().any(|f| {
            f.ty == super::ATTEMPT_MARKER
                || super::clipboard::MANAGER_MARKERS.contains(&f.ty.as_str())
        })
    });
    sentinel.is_some() && *sentinel == now && !markers
}

fn route_name(r: PasteRoute) -> &'static str {
    if r == PasteRoute::Hid {
        "hid"
    } else {
        "to_pid"
    }
}

/// One paste: front check, readback baseline, the delivery (timing the first
/// independent observation), settle, then the sentinel comparison.
#[allow(clippy::too_many_arguments)]
fn attempt(
    mtm: MainThreadMarker,
    d: &Deliverer,
    s: &Session,
    g: u64,
    payload_id: &str,
    payload: &str,
    route: PasteRoute,
    sentinel: &Option<Snapshot>,
) -> Value {
    let base = json!({
        "target": s.kind.name(), "bundle": s.bundle, "route": route_name(route),
        "payload": payload_id,
    });
    // A modifier left held in the HID state (a fault this spike exists to find)
    // would draft every later take: record it, clear it, carry on.
    let held_before = super::post::modifiers_held();
    if held_before {
        release_modifiers();
        pump(mtm, Duration::from_millis(100));
    }
    let mut base = base;
    base["t_s"] = json!(t_s());
    base["modifiers_held_before"] = json!(held_before);
    let skip = |why: String| {
        let mut v = base.clone();
        v["skipped"] = json!(why);
        v
    };
    if !frontmost().is_some_and(|(b, pid)| b == s.bundle && pid == s.pid) {
        return skip(format!("target not frontmost (front: {:?})", frontmost()));
    }
    let before = match s.before(d) {
        Ok(b) => b,
        Err(e) => return skip(e),
    };
    let posts0 = d.posts();
    let t0 = Instant::now();
    let mut first_seen: Option<Duration> = None;
    let mut turn = 0u32;
    let (r, f) = deliver_with(mtm, d, g, payload, Some(route), &mut || {
        turn += 1;
        // AX readbacks share the AX worker with the deliverer: poll them sparingly.
        let every = if matches!(s.read, Readback::File { .. }) {
            1
        } else {
            4
        };
        if first_seen.is_none() && turn.is_multiple_of(every) && s.changed(d, &before) {
            first_seen = Some(t0.elapsed());
        }
    });
    let receipt_at = t0.elapsed();
    while first_seen.is_none() && t0.elapsed() < receipt_at + LAND_DEADLINE {
        if s.changed(d, &before) {
            first_seen = Some(t0.elapsed());
        }
        pump(mtm, Duration::from_millis(10));
    }
    let readback = s.settle(mtm, d, &before, payload);
    // A late duplicate would land now and show in the next attempt's baseline.
    let posts = d.posts() - posts0;
    let clip = clipboard_ok(sentinel);
    let mut v = base;
    v["receipt"] = json!(r);
    v["facts"] = json!(f);
    v["readback"] = readback;
    v["posts"] = json!(posts);
    v["press_to_receipt_ms"] = json!(receipt_at.as_secs_f64() * 1e3);
    v["press_to_first_observed_ms"] = json!(first_seen.map(|d| d.as_secs_f64() * 1e3));
    v["clipboard_sentinel_ok"] = json!(clip);
    v["modifiers_held_after"] = json!(super::post::modifiers_held());
    v
}

fn run_target(
    mtm: MainThreadMarker,
    d: &Deliverer,
    ctx: &mut Ctx,
    kind: Kind,
    sentinel: &Option<Snapshot>,
    g: &mut u64,
    attempts: &mut Vec<Value>,
) -> Value {
    let name = kind.name();
    println!("s10: {name} at {:.1} s", t_s());
    let s = match open_target(mtm, d, ctx, kind) {
        Ok(s) => s,
        Err(e) => {
            return json!({ "target": name, "bundle": kind.app().bundle, "available": false, "why": e });
        }
    };
    for route in [PasteRoute::ToPid, PasteRoute::Hid] {
        for (id, payload) in payloads() {
            *g += 1;
            attempts.push(attempt(mtm, d, &s, *g, id, &payload, route, sentinel));
        }
    }
    if matches!(kind, Kind::Notes) {
        // Empty the scratch note (⌘A, Delete) so Notes discards it.
        post_key(s.pid, 0, true);
        pump(mtm, Duration::from_millis(200));
        post_key(s.pid, 51, false);
        pump(mtm, Duration::from_millis(500));
    }
    json!({ "target": name, "bundle": s.bundle, "available": true, "pid": s.pid })
}

// ---------------------------------------------------------------- layouts

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCreateInputSourceList(properties: ffi::CFTypeRef, all: bool) -> ffi::CFTypeRef;
    fn TISSelectInputSource(source: ffi::CFTypeRef) -> i32;
    fn TISEnableInputSource(source: ffi::CFTypeRef) -> i32;
    fn TISDisableInputSource(source: ffi::CFTypeRef) -> i32;
    static kTISPropertyInputSourceIsEnabled: ffi::CFTypeRef;
}

fn source_id(src: ffi::CFTypeRef) -> Option<String> {
    // SAFETY: a live TIS source; the property is a borrowed CFString.
    unsafe {
        let id = ffi::TISGetInputSourceProperty(src, ffi::kTISPropertyInputSourceID);
        (!id.is_null()).then(|| (*(id as *const objc2_core_foundation::CFString)).to_string())
    }
}

fn source_enabled(src: ffi::CFTypeRef) -> bool {
    // SAFETY: as above; the property is a borrowed CFBoolean.
    unsafe {
        let v = ffi::TISGetInputSourceProperty(src, kTISPropertyInputSourceIsEnabled);
        !v.is_null() && objc2_core_foundation::CFBoolean::value(&*(v as *const _))
    }
}

/// Runs `f` with input source `id` selected, then restores the original source and
/// the enabled set. Main only.
fn with_source<R>(id: &str, f: impl FnOnce() -> R) -> Result<R, String> {
    // SAFETY: TIS create/copy results are owned by `Cf`; array elements are borrowed
    // while the array lives.
    unsafe {
        let all = ffi::Cf::own(TISCreateInputSourceList(std::ptr::null(), true))
            .ok_or("no input source list")?;
        let n = ffi::CFArrayGetCount(all.ptr());
        let src = (0..n)
            .map(|i| ffi::CFArrayGetValueAtIndex(all.ptr(), i))
            .find(|s| source_id(*s).as_deref() == Some(id))
            .ok_or_else(|| format!("{id} not installed"))?;
        let original = ffi::Cf::own(ffi::TISCopyCurrentKeyboardInputSource())
            .ok_or("no current input source")?;
        let was_enabled = source_enabled(src);
        if !was_enabled {
            TISEnableInputSource(src);
        }
        let selected = TISSelectInputSource(src);
        let r = (selected == 0).then(f);
        TISSelectInputSource(original.ptr());
        if !was_enabled {
            TISDisableInputSource(src);
        }
        r.ok_or_else(|| format!("TISSelectInputSource({id}) failed: {selected}"))
    }
}

fn layouts(
    mtm: MainThreadMarker,
    d: &Deliverer,
    ctx: &mut Ctx,
    sentinel: &Option<Snapshot>,
    g: &mut u64,
) -> Value {
    println!("s10: layouts");
    let original = super::keymap::current_source_id(mtm);
    let mut out = Vec::new();
    let Ok(s) = open_target(mtm, d, ctx, Kind::TextEdit) else {
        return json!({ "error": "TextEdit did not open" });
    };
    let accents = payloads()
        .into_iter()
        .find(|(id, _)| *id == "accents")
        .map(|(_, p)| p)
        .unwrap_or_default();
    for id in [
        "com.apple.keylayout.Belgian",
        "com.apple.keylayout.DVORAK-QWERTYCMD",
        "com.apple.keylayout.Dvorak",
    ] {
        let r = with_source(id, || {
            pump(mtm, Duration::from_millis(400));
            let current = super::keymap::current_source_id(mtm);
            let mut rows = Vec::new();
            for route in [PasteRoute::ToPid, PasteRoute::Hid] {
                *g += 1;
                rows.push(attempt(
                    mtm, d, &s, *g, "accents", &accents, route, sentinel,
                ));
            }
            json!({ "selected": current, "attempts": rows })
        });
        pump(mtm, Duration::from_millis(300));
        out.push(match r {
            Ok(v) => json!({ "layout": id, "result": v }),
            Err(e) => json!({ "layout": id, "error": e }),
        });
    }
    let restored = super::keymap::current_source_id(mtm);
    json!({
        "original_source": original,
        "source_after": restored,
        "restored": original == restored,
        "layouts": out,
    })
}

// ---------------------------------------------------------------- held modifier

/// Command and Shift up at the HID tap, clearing a synthetic modifier left held.
fn release_modifiers() {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    for key in [55u16, 56] {
        if let Some(ev) = CGEvent::new_keyboard_event(source.as_deref(), key, false) {
            CGEvent::set_type(Some(&ev), CGEventType::FlagsChanged);
            CGEvent::set_flags(Some(&ev), CGEventFlags(0));
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
        }
    }
}

fn post_shift(down: bool) {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    if let Some(ev) = CGEvent::new_keyboard_event(source.as_deref(), 56, down) {
        CGEvent::set_type(Some(&ev), CGEventType::FlagsChanged);
        let flags = if down {
            CGEventFlags::MaskShift
        } else {
            CGEventFlags(0)
        };
        CGEvent::set_flags(Some(&ev), flags);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
    }
}

fn held_modifier(mtm: MainThreadMarker, d: &Deliverer, window: &ProbeWindow) -> Value {
    println!("s10: held modifier");
    window.set_plain(mtm, "");
    pump(mtm, Duration::from_millis(300));
    post_shift(true);
    pump(mtm, Duration::from_millis(100));
    let visible = super::post::modifiers_held();
    let result = if visible {
        let posts0 = d.posts();
        let (r, f) = probe::deliver(mtm, d, 70_000, "must not land");
        let posts = d.posts() - posts0;
        json!({
            "receipt": r, "facts": f, "posts": posts, "field": window.plain(),
            "pass": r.outcome == DeliveryOutcome::Draft && posts == 0 && window.plain().is_empty(),
        })
    } else {
        json!({ "pass": Value::Null, "note": "a synthetic HID Shift does not show in HIDSystemState; physical-only" })
    };
    post_shift(false);
    pump(mtm, Duration::from_millis(200));
    json!({
        "synthetic_shift_visible": visible,
        "result": result,
        "released": !super::post::modifiers_held(),
    })
}

// ---------------------------------------------------------------- stalled provider

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ParliqS10StalledProvider"]
    struct StalledProvider;

    unsafe impl NSObjectProtocol for StalledProvider {}

    unsafe impl NSPasteboardItemDataProvider for StalledProvider {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(
            &self,
            _pasteboard: Option<&NSPasteboard>,
            _item: &NSPasteboardItem,
            _type: &NSPasteboardType,
        ) {
            // A lazy provider that never answers.
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }
);

impl StalledProvider {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// `--s10-stall-provider`: promises `public.utf8-plain-text` on the general board
/// with a provider that blocks forever, prints `ready`, and serves its run loop
/// until killed. Runs as a plain child process of the S10 probe.
pub fn stall_provider() -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 2;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let provider = StalledProvider::new();
    let item = NSPasteboardItem::new();
    let types = NSArray::from_slice(&[&*NSString::from_str("public.utf8-plain-text")]);
    let ok = item.setDataProvider_forTypes(ProtocolObject::from_ref(&*provider), &types);
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let objs: Vec<&ProtocolObject<dyn NSPasteboardWriting>> =
        vec![ProtocolObject::from_ref(&*item)];
    let written = pb.writeObjects(&NSArray::from_slice(&objs));
    println!("ready {} {} {}", ok, written, pb.changeCount());
    app.run();
    0
}

fn stalled_provider(mtm: MainThreadMarker, d: &Deliverer, window: &ProbeWindow) -> Value {
    println!("s10: stalled pasteboard provider");
    window.set_plain(mtm, "");
    pump(mtm, Duration::from_millis(300));
    let gen0 = MacClipboard.generation();
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return json!({ "pass": false, "error": e.to_string() }),
    };
    let mut child: Child = match Command::new(exe)
        .arg("--s10-stall-provider")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return json!({ "pass": false, "error": e.to_string() }),
    };
    let mut line = String::new();
    if let Some(out) = child.stdout.take() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut l = String::new();
            let _ = BufReader::new(out).read_line(&mut l);
            let _ = tx.send(l);
        });
        line = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default();
    }
    let gen1 = MacClipboard.generation();
    window.focus_plain(mtm);
    pump(mtm, Duration::from_millis(300));
    let mut presses = Vec::new();
    let mut max_stalled = d.stalled_reads();
    let posts0 = d.posts();
    for i in 0..5u64 {
        let t = Instant::now();
        let (r, f) = probe::deliver(mtm, d, 80_000 + i, &format!("stalled take {i}"));
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let stalled = d.stalled_reads();
        max_stalled = max_stalled.max(stalled);
        presses.push(json!({
            "press": i, "outcome": r.outcome, "draft": r.draft, "reason": r.reason,
            "evidence": r.evidence, "clipboard": r.clipboard,
            "deliver_to_receipt_ms": ms, "stalled_reads_after": stalled,
            "baseline_items": f.baseline_items, "field": window.plain(),
        }));
        pump(mtm, Duration::from_millis(150));
    }
    let posts = d.posts() - posts0;
    // The AX worker still answers while the reader is stuck.
    let ax_ok = d.read_window_title(std::process::id() as i32).is_some();
    let field_empty = window.plain().is_empty();
    let gen_untouched = MacClipboard.generation() == gen1;
    let _ = child.kill();
    let _ = child.wait();
    let t = Instant::now();
    while d.stalled_reads() > 0 && t.elapsed() < Duration::from_secs(15) {
        pump(mtm, Duration::from_millis(50));
    }
    let released_ms = (d.stalled_reads() == 0).then(|| t.elapsed().as_secs_f64() * 1e3);
    // Afterwards a normal take works again.
    let _ = write_sentinel();
    let sentinel = board_snapshot();
    window.set_plain(mtm, "");
    pump(mtm, Duration::from_millis(200));
    let (r, f) = probe::deliver(mtm, d, 80_100, "after the stall");
    let recovered = probe::inserted_exact(&r) && window.plain() == "after the stall";
    let clip = clipboard_ok(&sentinel);
    let all_draft = presses
        .iter()
        .all(|p| p["outcome"] == json!(DeliveryOutcome::Draft) && p["field"] == json!(""));
    let bounded = presses.iter().all(|p| {
        p["deliver_to_receipt_ms"]
            .as_f64()
            .is_some_and(|ms| ms < 1500.0)
    });
    let pass = gen1 != gen0
        && all_draft
        && bounded
        && posts == 0
        && max_stalled <= 1
        && field_empty
        && gen_untouched
        && recovered
        && clip;
    json!({
        "pass": pass,
        "provider_ready": line.trim(),
        "provider_published": gen1 != gen0,
        "presses": presses,
        "posts_during_stall": posts,
        "max_stalled_reads": max_stalled,
        "ax_worker_answered_during_stall": ax_ok,
        "clipboard_generation_untouched": gen_untouched,
        "stalled_read_released_after_kill_ms": released_ms,
        "after": { "receipt": r, "facts": f, "inserted_exact": recovered, "clipboard_sentinel_ok": clip },
    })
}

// ---------------------------------------------------------------- summary

fn summarize(attempts: &[Value]) -> Value {
    let mut by: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
    for a in attempts {
        let k = (
            a["target"].as_str().unwrap_or("?").to_string(),
            a["route"].as_str().unwrap_or("?").to_string(),
        );
        by.entry(k).or_default().push(a);
    }
    let rows: Vec<Value> = by
        .into_iter()
        .map(|((target, route), v)| {
            let count = |f: &dyn Fn(&Value) -> bool| v.iter().filter(|a| f(a)).count();
            let tally = |key: &str| {
                let mut m: BTreeMap<String, usize> = BTreeMap::new();
                for a in &v {
                    let s = match &a["receipt"][key] {
                        Value::String(s) => s.clone(),
                        Value::Null => "-".into(),
                        other => other.to_string(),
                    };
                    *m.entry(s).or_default() += 1;
                }
                m
            };
            let mut matches: BTreeMap<String, usize> = BTreeMap::new();
            for a in &v {
                let m = a["readback"]["match"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("skipped: {}", a["skipped"].as_str().unwrap_or("?")));
                *matches.entry(m).or_default() += 1;
            }
            let mut landed: Vec<u64> = v
                .iter()
                .filter_map(|a| a["press_to_first_observed_ms"].as_f64())
                .map(|ms| ms.round() as u64)
                .collect();
            json!({
                "target": target, "route": route, "attempts": v.len(),
                "landed_as_sent": count(&|a| {
                    a["readback"]["match"].as_str().is_some_and(|m| m == "exact" || m.starts_with("normalized"))
                }),
                "exact": count(&|a| a["readback"]["match"] == "exact"),
                "readback": matches,
                "outcome": tally("outcome"),
                "evidence": tally("evidence"),
                "clipboard": tally("clipboard"),
                "clipboard_sentinel_ok": count(&|a| a["clipboard_sentinel_ok"] == true),
                "double_posts": count(&|a| a["posts"].as_u64().is_some_and(|p| p > 1)),
                "press_to_first_observed_ms": probe::stats(&mut landed),
            })
        })
        .collect();
    json!(rows)
}

/// The route each target gets: `to_pid` where it landed every payload, else `hid`
/// where that did, else `draft` (06: Hid only where ToPid fails and Hid qualifies).
fn route_table(summary: &Value) -> Value {
    let mut by: BTreeMap<String, BTreeMap<String, bool>> = BTreeMap::new();
    for row in summary.as_array().into_iter().flatten() {
        let all = row["attempts"].as_u64().is_some_and(|n| n > 0)
            && row["landed_as_sent"] == row["attempts"]
            && row["clipboard_sentinel_ok"] == row["attempts"]
            && row["double_posts"] == 0;
        by.entry(row["target"].as_str().unwrap_or("?").to_string())
            .or_default()
            .insert(row["route"].as_str().unwrap_or("?").to_string(), all);
    }
    json!(
        by.into_iter()
            .map(|(target, routes)| {
                let ok = |r: &str| routes.get(r).copied().unwrap_or(false);
                let route = if ok("to_pid") {
                    "to_pid"
                } else if ok("hid") {
                    "hid"
                } else {
                    "draft"
                };
                json!({ "target": target, "route": route, "to_pid_ok": ok("to_pid"), "hid_ok": ok("hid") })
            })
            .collect::<Vec<_>>()
    )
}

// ---------------------------------------------------------------- entry

/// Entry point for `--s10 <out> <fixtures>`; returns the process exit code.
pub fn run(out: &Path, fixtures: &Path, build_id: &str) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 2;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    install_edit_menu(mtm);
    let d = match Deliverer::new() {
        Ok(d) => d,
        Err(e) => {
            let _ = std::fs::write(out, json!({ "error": e.to_string() }).to_string());
            return 1;
        }
    };
    let _ = t_s();
    let tmp = std::env::temp_dir().join(format!("parliq-s10-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let all_bundles: Vec<&'static str> = TARGETS.iter().map(|k| k.app().bundle).collect();
    let mut ctx = Ctx {
        tmp: tmp.clone(),
        fixtures: fixtures.to_path_buf(),
        running_before: all_bundles
            .into_iter()
            .filter(|b| !running(b).is_empty())
            .collect(),
        launched: Vec::new(),
        pkill: Vec::new(),
    };
    let env = json!({
        "ax_trusted": unsafe { ffi::AXIsProcessTrusted() },
        "post_event_access": CGPreflightPostEventAccess(),
        "input_source": super::keymap::current_source_id(mtm),
        "running_before": ctx.running_before,
    });

    let window = ProbeWindow::new(mtm);
    window.focus_plain(mtm);
    pump(mtm, Duration::from_millis(300));
    let _sentinel_board = write_sentinel();
    let sentinel = board_snapshot();
    let mut g = 1000u64;
    let mut attempts = Vec::new();
    let mut targets = Vec::new();
    // `--s10-only <name>` narrows the run to matching targets (iteration aid).
    let only: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--s10-only")
            .and_then(|i| args.get(i + 1).cloned())
    };
    for &kind in TARGETS {
        if only
            .as_ref()
            .is_some_and(|o| !kind.name().contains(o.as_str()))
        {
            continue;
        }
        targets.push(run_target(
            mtm,
            &d,
            &mut ctx,
            kind,
            &sentinel,
            &mut g,
            &mut attempts,
        ));
    }
    let layouts = if only.is_none() {
        layouts(mtm, &d, &mut ctx, &sentinel, &mut g)
    } else {
        Value::Null
    };
    cleanup(mtm, &mut ctx);
    let held = held_modifier(mtm, &d, &window);
    let stall = stalled_provider(mtm, &d, &window);
    window.close();
    let final_board = board_snapshot();

    let pending: Vec<Value> = PENDING
        .iter()
        .map(|(n, p)| json!({ "target": n, "installed": Path::new(p).exists() }))
        .collect();
    let summary = summarize(&attempts);
    let route_table = route_table(&summary);
    let landed_all = |rows: &[Value]| {
        rows.iter().all(|a| {
            a["readback"]["match"]
                .as_str()
                .is_some_and(|m| m == "exact" || m.starts_with("normalized"))
        })
    };
    let layout_rows: Vec<Value> = layouts["layouts"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|l| {
            l["result"]["attempts"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let pass = !attempts.is_empty()
        && route_table
            .as_array()
            .is_some_and(|t| t.iter().all(|r| r["route"] != "draft"))
        && attempts.iter().all(|a| {
            a["skipped"].is_null()
                && a["clipboard_sentinel_ok"] == true
                && a["posts"] == 1
                && a["modifiers_held_after"] == false
        })
        && (only.is_some() || (layout_rows.len() == 6 && landed_all(&layout_rows)))
        && (only.is_some() || layouts["restored"] == true)
        && stall["pass"] == true;
    let doc = json!({
        "probe": "s10",
        "pass": pass,
        "route_table": route_table,
        "build_id": build_id,
        "bundle_id": objc2_foundation::NSBundle::mainBundle().bundleIdentifier().map(|s| s.to_string()),
        "unix_time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "env": env,
        "payloads": payloads().iter().map(|(id, p)| json!({
            "id": id, "utf8_bytes": p.len(), "utf16": p.encode_utf16().count(), "preview": preview(p),
        })).collect::<Vec<_>>(),
        "targets": targets,
        "pending_targets": pending,
        "summary": summary,
        "layouts": layouts,
        "held_modifier": held,
        "stalled_provider": stall,
        "sentinel": sentinel.as_ref().map(describe),
        "final_clipboard_after_stall_test": final_board.as_ref().map(describe),
        "attempts": attempts,
    });
    let _ = std::fs::write(out, serde_json::to_string_pretty(&doc).unwrap_or_default());
    let _ = std::fs::remove_dir_all(&tmp);
    0
}

fn cleanup(mtm: MainThreadMarker, ctx: &mut Ctx) {
    for pat in &ctx.pkill {
        let _ = Command::new("/usr/bin/pkill").args(["-f", pat]).status();
    }
    pump(mtm, Duration::from_millis(800));
    for bundle in &ctx.launched {
        for app in running(bundle) {
            if *bundle == "com.apple.TextEdit" {
                app.forceTerminate();
            } else {
                app.terminate();
            }
        }
    }
    pump(mtm, Duration::from_millis(2500));
    for bundle in &ctx.launched {
        for app in running(bundle) {
            app.forceTerminate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // S10 readback: the runner's hash must equal s10.js's FNV-1a over UTF-16 units,
    // or every browser landing reads as a mismatch. Values from node's s10.js fnv().
    #[test]
    fn fnv16_matches_the_fixture_page() {
        assert_eq!(fnv16(""), 0x811c_9dc5);
        assert_eq!(fnv16("a"), 0xe40c_292c);
    }

    // S10 readback: a terminal's Return for LF and <input>'s newline stripping are
    // named normalizations, never counted as exact.
    #[test]
    fn classify_names_line_break_normalizations() {
        assert_eq!(classify("a\nb", "a\nb"), "exact");
        assert_eq!(classify("a\nb", "a\rb"), "normalized:lf_to_cr");
        assert_eq!(classify("a\nb", "ab"), "normalized:lf_stripped");
        assert_eq!(classify("a\nb", "a b"), "normalized:lf_to_space");
        assert_eq!(classify("e\u{301}", "\u{e9}"), "normalized:nfc");
        assert_eq!(classify("ab", "abc"), "mismatch");
        assert_eq!(classify("ab", ""), "nothing");
    }
}
