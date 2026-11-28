//! The layout-correct paste key (06 step 3): the active layout's Command-layer key
//! for `v`, via TIS and `UCKeyTranslate`, adapted from Hex `src/keyboard.rs`
//! (https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/keyboard.rs#L94).
//!
//! **Thread:** main only (TIS/TSM); every function takes a `MainThreadMarker`.

use super::ffi::{self, Cf};
use objc2::MainThreadMarker;

/// The prepared paste chord for one input source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteChord {
    pub keycode: u16,
    /// The selected input source when the chord was resolved (layout generation).
    pub source_id: String,
    /// The layout the key code came from (`ascii-capable` when the current one had
    /// no Unicode layout data).
    pub layout: &'static str,
}

/// The selected input source's ID (an IME's ID when one is active).
pub fn current_source_id(_mtm: MainThreadMarker) -> Option<String> {
    // SAFETY: TIS copy returns an owned source or null; the property is a CFString
    // borrowed from the live source.
    unsafe {
        let src = Cf::own(ffi::TISCopyCurrentKeyboardInputSource())?;
        let id = ffi::TISGetInputSourceProperty(src.ptr(), ffi::kTISPropertyInputSourceID);
        if id.is_null() {
            return None;
        }
        let s = (*(id as *const objc2_core_foundation::CFString)).to_string();
        Some(s)
    }
}

/// Resolves the Command-layer key that types `v` on the current layout, falling back
/// to the ASCII-capable layout (input methods and non-Latin layouts), as AppKit does.
pub fn resolve(mtm: MainThreadMarker) -> Result<PasteChord, String> {
    let source_id = current_source_id(mtm).unwrap_or_default();
    // SAFETY: TIS copy functions return owned sources or null.
    let current = unsafe { Cf::own(ffi::TISCopyCurrentKeyboardLayoutInputSource()) };
    if let Some(code) = current.as_ref().and_then(command_v) {
        return Ok(PasteChord {
            keycode: code,
            source_id,
            layout: "current",
        });
    }
    // SAFETY: as above.
    let ascii = unsafe { Cf::own(ffi::TISCopyCurrentASCIICapableKeyboardLayoutInputSource()) };
    if let Some(code) = ascii.as_ref().and_then(command_v) {
        return Ok(PasteChord {
            keycode: code,
            source_id,
            layout: "ascii-capable",
        });
    }
    Err(format!(
        "no key types Command-v on input source {source_id:?}"
    ))
}

/// The lowest key code whose Command layer (then plain layer) types `v`.
fn command_v(source: &Cf) -> Option<u16> {
    find_key(source, "v", true)
}

/// Active-layout keycodes for the global `⌃⌥` shortcuts (review 2026-11-28 B18: AZERTY
/// puts Z on keycode 13 instead of ANSI 6). Falls back to ANSI positions when unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutKeys {
    pub v: i64,
    pub e: i64,
    pub r: i64,
    pub z: i64,
}

impl Default for ShortcutKeys {
    fn default() -> Self {
        Self {
            v: 9,
            e: 14,
            r: 15,
            z: 6,
        }
    }
}

/// Resolves the active layout's keycodes for `v`, `e`, `r`, `z` (`⌃⌥` globals; plain layer
/// first, then Command layer, then ASCII-capable fallback, then ANSI defaults).
pub fn resolve_shortcut_keys(_mtm: MainThreadMarker) -> ShortcutKeys {
    let mut keys = ShortcutKeys::default();
    // SAFETY: TIS copy functions return owned sources or null.
    let current = unsafe { Cf::own(ffi::TISCopyCurrentKeyboardLayoutInputSource()) };
    let ascii = unsafe { Cf::own(ffi::TISCopyCurrentASCIICapableKeyboardLayoutInputSource()) };
    let lookup = |ch: &str, fallback: i64| -> i64 {
        current
            .as_ref()
            .and_then(|s| find_key(s, ch, false))
            .or_else(|| ascii.as_ref().and_then(|s| find_key(s, ch, false)))
            .map_or(fallback, i64::from)
    };
    keys.v = lookup("v", keys.v);
    keys.e = lookup("e", keys.e);
    keys.r = lookup("r", keys.r);
    keys.z = lookup("z", keys.z);
    keys
}

fn find_key(source: &Cf, target: &str, command_first: bool) -> Option<u16> {
    // SAFETY: the property is CFData holding a UCKeyboardLayout, alive with `source`.
    let layout = unsafe {
        let data =
            ffi::TISGetInputSourceProperty(source.ptr(), ffi::kTISPropertyUnicodeKeyLayoutData);
        if data.is_null() {
            return None;
        }
        ffi::CFDataGetBytePtr(data)
    };
    if layout.is_null() {
        return None;
    }
    let find =
        |state| (0u16..128).find(|&k| translate(layout, k, state).as_deref() == Some(target));
    if command_first {
        find(ffi::COMMAND_MODIFIER_STATE).or_else(|| find(0))
    } else {
        find(0).or_else(|| find(ffi::COMMAND_MODIFIER_STATE))
    }
}

fn translate(layout: *const u8, key: u16, modifier_state: u32) -> Option<String> {
    let mut dead = 0u32;
    let mut out = [0u16; 4];
    let mut len = 0usize;
    // SAFETY: `layout` points at live layout data; buffers are valid for their lengths.
    let status = unsafe {
        ffi::UCKeyTranslate(
            layout,
            key,
            ffi::KEY_ACTION_DISPLAY,
            modifier_state,
            u32::from(ffi::LMGetKbdType()),
            ffi::NO_DEAD_KEYS,
            &mut dead,
            out.len(),
            &mut len,
            out.as_mut_ptr(),
        )
    };
    (status == 0 && len > 0)
        .then(|| String::from_utf16(&out[..len.min(out.len())]).ok())
        .flatten()
        .map(|s| s.to_lowercase())
}
