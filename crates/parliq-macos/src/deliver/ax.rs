//! The AX worker (02 · threads; 06 steps 2 and 5, Verification): every AX call runs
//! on this one thread with a 40 ms messaging timeout, never on main. Focused
//! elements stay here in a generation-keyed table; other threads hold `AxFocusId`s.
//! Bounded field checks adapt Inlay's `TextInserter.swift`
//! (https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/TextInserter.swift#L239).

use super::ffi::{self, Cf, cfstr, raw};
use parliq_deliver::{AxFocusId, Observation};
use parliq_platform::{FocusEvidence, FocusProbe};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::mpsc;
use std::time::Duration;

/// Per-call AX messaging bound (06: initial 40 ms).
pub const AX_CALL_TIMEOUT: Duration = Duration::from_millis(40);
/// Focused elements kept for later rechecks and observation.
const TABLE_CAP: usize = 16;
/// Values longer than this are never read whole (06: no full rich documents).
const VALUE_READ_CAP: usize = 64 * 1024;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateSystemWide() -> *mut std::ffi::c_void;
    fn AXValueGetTypeID() -> usize;
}

/// One focus read at preparation.
#[derive(Clone, Debug, Default)]
pub struct FocusRead {
    pub id: Option<AxFocusId>,
    pub role: Option<String>,
    pub subrole: Option<String>,
    pub secure: bool,
    pub selection: Option<Range<u64>>,
    /// The AX error when the focused element could not be read.
    pub error: Option<i32>,
}

/// The prepared field compared with the one focused now.
#[derive(Clone, Debug)]
pub struct Recheck {
    pub same: bool,
    pub secure: bool,
    pub selection: Option<Range<u64>>,
}

/// State owned by the AX worker thread.
pub struct AxState {
    focused: BTreeMap<u64, (i32, Cf)>,
    next: u64,
}

type Job = Box<dyn FnOnce(&mut AxState) + Send>;

/// Handle to the AX worker; cheap to clone, usable from any thread.
#[derive(Clone)]
pub struct AxWorker {
    tx: mpsc::Sender<Job>,
}

impl AxWorker {
    pub fn spawn() -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("parliq-ax".into())
            .spawn(move || {
                // The system-wide element's timeout is the process-wide default.
                // SAFETY: owned result released by `Cf`.
                if let Some(sys) = unsafe { Cf::own(AXUIElementCreateSystemWide().cast_const()) } {
                    // SAFETY: live element.
                    unsafe {
                        ffi::AXUIElementSetMessagingTimeout(
                            sys.ptr(),
                            AX_CALL_TIMEOUT.as_secs_f32(),
                        )
                    };
                }
                let mut st = AxState {
                    focused: BTreeMap::new(),
                    next: 1,
                };
                while let Ok(job) = rx.recv() {
                    job(&mut st);
                }
            })?;
        Ok(Self { tx })
    }

    /// Runs `f` on the worker; the reply arrives on the returned receiver. A late
    /// reply is simply never read (06: ignore late or stale results).
    pub fn submit<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut AxState) -> R + Send + 'static,
    ) -> mpsc::Receiver<R> {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = self.tx.send(Box::new(move |st| {
            let _ = tx.send(f(st));
        }));
        rx
    }

    /// Runs `f` on the worker and waits at most `timeout` for the reply.
    pub fn call<R: Send + 'static>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&mut AxState) -> R + Send + 'static,
    ) -> Option<R> {
        self.submit(f).recv_timeout(timeout).ok()
    }
}

fn copy_attr(el: &Cf, name: &str) -> Result<Cf, i32> {
    let attr = cfstr(name);
    let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: live element and attribute; the Copy result is owned by `Cf`.
    let rc =
        unsafe { ffi::AXUIElementCopyAttributeValue(el.ptr().cast_mut(), raw(&attr), &mut out) };
    if rc != ffi::AX_OK {
        return Err(rc);
    }
    // SAFETY: owned Copy result.
    unsafe { Cf::own(out.cast_const()) }.ok_or(-1)
}

fn string_attr(el: &Cf, name: &str) -> Option<String> {
    copy_attr(el, name).ok().and_then(|v| v.string())
}

fn cf_range(v: &Cf) -> Option<ffi::CFRange> {
    let mut r = ffi::CFRange::default();
    // SAFETY: type-checked AXValue; `r` matches kAXValueCFRangeType.
    let ok = unsafe {
        ffi::CFGetTypeID(v.ptr()) == AXValueGetTypeID()
            && ffi::AXValueGetValue(
                v.ptr(),
                ffi::AX_VALUE_CFRANGE,
                (&mut r as *mut ffi::CFRange).cast(),
            )
    };
    ok.then_some(r)
}

/// Whether the element's `AXValue` can be set: false for a terminal's scrollback view,
/// whose value and selection never follow a paste (S10, ADR-048).
fn value_settable(el: &Cf) -> bool {
    let attr = cfstr("AXValue");
    let mut settable = 0u8;
    // SAFETY: live element and attribute; `settable` is a valid Boolean out-pointer.
    let rc = unsafe { ffi::AXUIElementIsAttributeSettable(el.ptr(), raw(&attr), &mut settable) };
    rc == ffi::AX_OK && settable != 0
}

fn selection(el: &Cf) -> Option<Range<u64>> {
    let r = cf_range(&copy_attr(el, "AXSelectedTextRange").ok()?)?;
    let start = u64::try_from(r.location).ok()?;
    let len = u64::try_from(r.length).ok()?;
    Some(start..start + len)
}

/// The text at `[start, start + len)` (UTF-16), by `AXStringForRange`, else from a
/// bounded `AXValue`.
fn text_at(el: &Cf, start: u64, len: u64) -> Option<String> {
    let range = ffi::CFRange {
        location: isize::try_from(start).ok()?,
        length: isize::try_from(len).ok()?,
    };
    // SAFETY: AXValueCreate copies `range`; the result is owned by `Cf`.
    let param = unsafe {
        Cf::own(ffi::AXValueCreate(
            ffi::AX_VALUE_CFRANGE,
            (&range as *const ffi::CFRange).cast(),
        ))
    }?;
    let attr = cfstr("AXStringForRange");
    let mut out: ffi::CFTypeRef = std::ptr::null();
    // SAFETY: live element, attribute and parameter; owned Copy result.
    let rc = unsafe {
        ffi::AXUIElementCopyParameterizedAttributeValue(el.ptr(), raw(&attr), param.ptr(), &mut out)
    };
    if rc == ffi::AX_OK
        && let Some(s) = unsafe { Cf::own(out) }.and_then(|v| v.string())
    {
        return Some(s);
    }
    let value = string_attr(el, "AXValue")?;
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() > VALUE_READ_CAP {
        return None;
    }
    let (s, e) = (start as usize, (start + len) as usize);
    units.get(s..e).and_then(|u| String::from_utf16(u).ok())
}

fn is_secure(role: Option<&str>, subrole: Option<&str>) -> bool {
    subrole == Some("AXSecureTextField") || role == Some("AXSecureTextField")
}

impl AxState {
    fn app(pid: i32) -> Option<Cf> {
        // SAFETY: owned Create result; live element for the timeout call.
        unsafe {
            let app = Cf::own(ffi::AXUIElementCreateApplication(pid))?;
            ffi::AXUIElementSetMessagingTimeout(app.ptr(), AX_CALL_TIMEOUT.as_secs_f32());
            Some(app)
        }
    }

    fn focused_of(pid: i32) -> Result<Cf, i32> {
        let app = Self::app(pid).ok_or(-1)?;
        let el = copy_attr(&app, "AXFocusedUIElement")?;
        // SAFETY: live element.
        unsafe { ffi::AXUIElementSetMessagingTimeout(el.ptr(), AX_CALL_TIMEOUT.as_secs_f32()) };
        Ok(el)
    }

    /// Reads the focused element of `pid`: role, subrole, protected state and selection.
    /// Never reads a secure field's contents.
    pub fn probe_focus(&mut self, pid: i32) -> FocusRead {
        let el = match Self::focused_of(pid) {
            Ok(el) => el,
            Err(rc) => {
                return FocusRead {
                    error: Some(rc),
                    ..FocusRead::default()
                };
            }
        };
        let role = string_attr(&el, "AXRole");
        let subrole = string_attr(&el, "AXSubrole");
        let secure = is_secure(role.as_deref(), subrole.as_deref());
        let sel = if secure { None } else { selection(&el) };
        let generation = self.next;
        self.next += 1;
        self.focused.insert(generation, (pid, el));
        while self.focused.len() > TABLE_CAP {
            self.focused.pop_first();
        }
        FocusRead {
            id: Some(AxFocusId { generation, pid }),
            role,
            subrole,
            secure,
            selection: sel,
            error: None,
        }
    }

    /// Compares the prepared element with the one focused now.
    pub fn recheck(&mut self, id: AxFocusId) -> Option<Recheck> {
        let (pid, prepared) = self.focused.get(&id.generation)?;
        let now = Self::focused_of(*pid).ok()?;
        let role = string_attr(&now, "AXRole");
        let subrole = string_attr(&now, "AXSubrole");
        let secure = is_secure(role.as_deref(), subrole.as_deref());
        Some(Recheck {
            same: now.same(prepared),
            secure,
            selection: if secure { None } else { selection(&now) },
        })
    }

    /// One bounded post-dispatch read: same element, selection and the text where
    /// the payload should now be.
    pub fn observe(&mut self, id: AxFocusId, start: u64, len16: u64) -> Option<Observation> {
        let (pid, prepared) = self.focused.get(&id.generation)?;
        let now = Self::focused_of(*pid).ok()?;
        if !now.same(prepared) {
            return Some(Observation {
                same_element: false,
                selection: None,
                inserted: None,
            });
        }
        // A view whose value can't be set (a terminal) can't show the paste: opaque, so
        // the outcome is `sent` (DispatchOnly), never a false "couldn't verify".
        if !value_settable(&now) {
            return Some(Observation {
                same_element: true,
                selection: None,
                inserted: None,
            });
        }
        let sel = selection(&now);
        // Read up to the observed caret when it moved forward by about the payload, so a
        // field that composed the text (NFC) is compared with what actually landed.
        let len = match &sel {
            Some(r) if r.start == r.end && r.end >= start && r.end - start <= len16 => {
                r.end - start
            }
            _ => len16,
        };
        Some(Observation {
            same_element: true,
            selection: sel,
            inserted: text_at(&now, start, len),
        })
    }

    /// The focused element's whole value (probe only; never for secure fields).
    pub fn focused_value(&mut self, pid: i32) -> Option<String> {
        let el = Self::focused_of(pid).ok()?;
        let role = string_attr(&el, "AXRole");
        let subrole = string_attr(&el, "AXSubrole");
        if is_secure(role.as_deref(), subrole.as_deref()) {
            return None;
        }
        string_attr(&el, "AXValue")
    }

    /// The focused window's title (S10 browser fixtures report their field there).
    pub fn window_title(&mut self, pid: i32) -> Option<String> {
        let app = Self::app(pid)?;
        let win = copy_attr(&app, "AXFocusedWindow").ok()?;
        string_attr(&win, "AXTitle")
    }

    pub fn forget(&mut self, id: AxFocusId) {
        self.focused.remove(&id.generation);
    }
}

impl FocusProbe for AxState {
    fn probe(&mut self, pid: i32) -> FocusEvidence {
        let r = self.probe_focus(pid);
        match (r.error, r.role.as_deref()) {
            (Some(_), _) => FocusEvidence::Unavailable,
            (None, Some("AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")) => {
                FocusEvidence::Editable {
                    secure: r.secure,
                    selection: r.selection,
                }
            }
            _ if r.secure => FocusEvidence::Editable {
                secure: true,
                selection: None,
            },
            _ => FocusEvidence::Opaque,
        }
    }
}
