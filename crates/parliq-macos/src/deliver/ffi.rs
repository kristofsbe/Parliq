//! Raw C entry points the objc2 crates don't cover: AX (HIServices), the Carbon
//! Pasteboard (flavor flags), TIS/UCKeyTranslate and secure event input.

use objc2_core_foundation::CFString;
use std::ffi::c_void;

pub type CFTypeRef = *const c_void;

/// `kAXValueCFRangeType`.
pub const AX_VALUE_CFRANGE: u32 = 4;
/// `kAXErrorSuccess`.
pub const AX_OK: i32 = 0;
/// `kPasteboardFlavorSystemTranslated`.
pub const FLAVOR_SYSTEM_TRANSLATED: u32 = 1 << 8;
/// `kPasteboardFlavorPromised`: the owner provides the data only when asked.
pub const FLAVOR_PROMISED: u32 = 1 << 9;
/// `badPasteboardFlavorErr`.
pub const BAD_PASTEBOARD_FLAVOR: i32 = -25133;
/// Carbon `cmdKey >> 8`: the UCKeyTranslate modifier state for the Command layer.
pub const COMMAND_MODIFIER_STATE: u32 = 1;
/// `kUCKeyActionDisplay`.
pub const KEY_ACTION_DISPLAY: u16 = 3;
/// `kUCKeyTranslateNoDeadKeysMask`.
pub const NO_DEAD_KEYS: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CFRange {
    pub location: isize,
    pub length: isize,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    // Same signature as `probes.rs` declares (one declaration per symbol).
    pub fn AXUIElementCopyAttributeValue(
        element: *mut c_void,
        attribute: *const c_void,
        value: *mut *mut c_void,
    ) -> i32;
    pub fn AXUIElementCopyParameterizedAttributeValue(
        element: CFTypeRef,
        attribute: CFTypeRef,
        parameter: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    pub fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> i32;
    pub fn AXUIElementIsAttributeSettable(
        element: CFTypeRef,
        attribute: CFTypeRef,
        settable: *mut u8,
    ) -> i32;
    pub fn AXValueCreate(ty: u32, value: *const c_void) -> CFTypeRef;
    pub fn AXValueGetValue(value: CFTypeRef, ty: u32, out: *mut c_void) -> bool;

    pub fn PasteboardCreate(name: CFTypeRef, out: *mut CFTypeRef) -> i32;
    pub fn PasteboardSynchronize(pasteboard: CFTypeRef) -> u32;
    pub fn PasteboardGetItemCount(pasteboard: CFTypeRef, count: *mut usize) -> i32;
    pub fn PasteboardGetItemIdentifier(
        pasteboard: CFTypeRef,
        index: isize,
        item: *mut *mut c_void,
    ) -> i32;
    pub fn PasteboardCopyItemFlavors(
        pasteboard: CFTypeRef,
        item: *mut c_void,
        flavors: *mut CFTypeRef,
    ) -> i32;
    pub fn PasteboardGetItemFlavorFlags(
        pasteboard: CFTypeRef,
        item: *mut c_void,
        flavor: CFTypeRef,
        flags: *mut u32,
    ) -> i32;
    pub fn PasteboardCopyItemFlavorData(
        pasteboard: CFTypeRef,
        item: *mut c_void,
        flavor: CFTypeRef,
        data: *mut CFTypeRef,
    ) -> i32;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    pub fn TISCopyCurrentKeyboardInputSource() -> CFTypeRef;
    pub fn TISCopyCurrentKeyboardLayoutInputSource() -> CFTypeRef;
    pub fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> CFTypeRef;
    pub fn TISGetInputSourceProperty(source: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    pub static kTISPropertyUnicodeKeyLayoutData: CFTypeRef;
    pub static kTISPropertyInputSourceID: CFTypeRef;
    pub fn UCKeyTranslate(
        layout: *const u8,
        key_code: u16,
        key_action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        actual_length: *mut usize,
        output: *mut u16,
    ) -> i32;
    pub fn LMGetKbdType() -> u8;
    pub fn IsSecureEventInputEnabled() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> bool;
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFDataGetTypeID() -> usize;
    pub fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    pub fn CFDataGetLength(data: CFTypeRef) -> isize;
    pub fn CFArrayGetCount(array: CFTypeRef) -> isize;
    pub fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
}

/// An owned (+1) CF reference, released on drop. Not `Send`: it stays on the thread
/// that created it (the AX worker, the snapshot worker or main).
pub struct Cf(CFTypeRef);

impl Cf {
    /// Takes ownership of a +1 reference from a Create/Copy call; `None` if null.
    ///
    /// # Safety
    /// `ptr` must be null or an owned CF reference.
    pub unsafe fn own(ptr: CFTypeRef) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub fn ptr(&self) -> CFTypeRef {
        self.0
    }

    pub fn same(&self, other: &Cf) -> bool {
        // SAFETY: both are live CF references.
        unsafe { CFEqual(self.0, other.0) }
    }

    /// The value as a Rust string, if it is a CFString.
    pub fn string(&self) -> Option<String> {
        // SAFETY: a type check precedes the cast; the reference is live.
        unsafe {
            (CFGetTypeID(self.0) == CFStringGetTypeID())
                .then(|| (*(self.0 as *const CFString)).to_string())
        }
    }

    /// The bytes, if it is a CFData.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        // SAFETY: a type check precedes the reads; the pointer/length pair is valid
        // while the reference lives.
        unsafe {
            if CFGetTypeID(self.0) != CFDataGetTypeID() {
                return None;
            }
            let len = usize::try_from(CFDataGetLength(self.0)).ok()?;
            let ptr = CFDataGetBytePtr(self.0);
            if len == 0 || ptr.is_null() {
                return Some(Vec::new());
            }
            Some(std::slice::from_raw_parts(ptr, len).to_vec())
        }
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { CFRelease(self.0) }
    }
}

/// A CFString to pass as an attribute or type name.
pub fn cfstr(s: &str) -> objc2_core_foundation::CFRetained<CFString> {
    CFString::from_str(s)
}

/// The raw pointer of a retained CFString, for C calls.
pub fn raw(s: &objc2_core_foundation::CFRetained<CFString>) -> CFTypeRef {
    objc2_core_foundation::CFRetained::as_ptr(s).as_ptr() as CFTypeRef
}
