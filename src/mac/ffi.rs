//! Minimal raw bindings to CoreFoundation, ApplicationServices (Accessibility), CoreGraphics and
//! the Objective-C runtime. Only what the macOS backend uses; no extra crates.

#![allow(non_snake_case, non_upper_case_globals, improper_ctypes)]

use std::ffi::{c_char, c_void, CStr};

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFArrayRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type AXUIElementRef = *const c_void;
pub type CGEventRef = *const c_void;
pub type CFIndex = isize;
pub type Boolean = u8;
pub type AXError = i32;
pub type Id = *mut c_void;

pub const kCFStringEncodingUTF8: u32 = 0x0800_0100;
pub const kCFNumberSInt64Type: i32 = 4;
pub const kCFNumberDoubleType: i32 = 13;
pub const kAXErrorSuccess: AXError = 0;
pub const kAXErrorAPIDisabled: AXError = -25211;
pub const kAXValueCGPointType: u32 = 1;
pub const kAXValueCGSizeType: u32 = 2;
pub const kAXValueAXErrorType: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> Boolean;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFArrayGetTypeID() -> usize;
    pub fn CFBooleanGetTypeID() -> usize;
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFDictionaryGetTypeID() -> usize;
    pub fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, enc: u32, ext: Boolean) -> CFStringRef;
    pub fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    pub fn CFStringGetCString(s: CFStringRef, buf: *mut c_char, size: CFIndex, enc: u32) -> Boolean;
    pub fn CFStringGetMaximumSizeForEncoding(len: CFIndex, enc: u32) -> CFIndex;
    pub fn CFArrayGetCount(a: CFArrayRef) -> CFIndex;
    pub fn CFArrayGetValueAtIndex(a: CFArrayRef, i: CFIndex) -> CFTypeRef;
    pub fn CFArrayCreate(alloc: CFTypeRef, values: *const CFTypeRef, n: CFIndex, cb: *const c_void) -> CFArrayRef;
    pub fn CFBooleanGetValue(b: CFTypeRef) -> Boolean;
    pub fn CFNumberGetValue(n: CFTypeRef, ty: i32, out: *mut c_void) -> Boolean;
    pub fn CFNumberCreate(alloc: CFTypeRef, ty: i32, val: *const c_void) -> CFTypeRef;
    pub fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    pub fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: CFIndex, kcb: *const c_void, vcb: *const c_void) -> CFDictionaryRef;
    pub fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
    pub static kCFTypeArrayCallBacks: [usize; 5];
    pub static kCFTypeDictionaryKeyCallBacks: [usize; 6];
    pub static kCFTypeDictionaryValueCallBacks: [usize; 5];
    pub static kCFBooleanTrue: CFTypeRef;
    pub static kCFBooleanFalse: CFTypeRef;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub fn AXIsProcessTrusted() -> Boolean;
    pub fn AXIsProcessTrustedWithOptions(opts: CFDictionaryRef) -> Boolean;
    pub static kAXTrustedCheckOptionPrompt: CFStringRef;
    pub fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    pub fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    pub fn AXUIElementCopyAttributeValue(e: AXUIElementRef, attr: CFStringRef, out: *mut CFTypeRef) -> AXError;
    pub fn AXUIElementCopyMultipleAttributeValues(e: AXUIElementRef, attrs: CFArrayRef, options: u32, out: *mut CFArrayRef) -> AXError;
    pub fn AXUIElementCopyActionNames(e: AXUIElementRef, out: *mut CFArrayRef) -> AXError;
    pub fn AXUIElementPerformAction(e: AXUIElementRef, action: CFStringRef) -> AXError;
    pub fn AXUIElementSetAttributeValue(e: AXUIElementRef, attr: CFStringRef, value: CFTypeRef) -> AXError;
    pub fn AXUIElementIsAttributeSettable(e: AXUIElementRef, attr: CFStringRef, out: *mut Boolean) -> AXError;
    pub fn AXUIElementCopyElementAtPosition(app: AXUIElementRef, x: f32, y: f32, out: *mut AXUIElementRef) -> AXError;
    pub fn AXUIElementGetPid(e: AXUIElementRef, out: *mut i32) -> AXError;
    pub fn AXUIElementSetMessagingTimeout(e: AXUIElementRef, secs: f32) -> AXError;
    pub fn AXUIElementGetTypeID() -> usize;
    pub fn AXValueGetTypeID() -> usize;
    pub fn AXValueGetType(v: CFTypeRef) -> u32;
    pub fn AXValueGetValue(v: CFTypeRef, ty: u32, out: *mut c_void) -> Boolean;
    pub fn AXValueCreate(ty: u32, ptr: *const c_void) -> CFTypeRef;
    /// Private but long-stable (used by every macOS window manager): AX window -> CGWindowID.
    pub fn _AXUIElementGetWindow(e: AXUIElementRef, out: *mut u32) -> AXError;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub fn CGWindowListCopyWindowInfo(opt: u32, rel: u32) -> CFArrayRef;
    pub static kCGWindowNumber: CFStringRef;
    pub static kCGWindowOwnerPID: CFStringRef;
    pub static kCGWindowOwnerName: CFStringRef;
    pub static kCGWindowName: CFStringRef;
    pub static kCGWindowLayer: CFStringRef;
    pub static kCGWindowBounds: CFStringRef;
    pub static kCGWindowAlpha: CFStringRef;
    pub fn CGRectMakeWithDictionaryRepresentation(d: CFDictionaryRef, r: *mut CGRect) -> bool;
    pub fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    pub fn CGMainDisplayID() -> u32;
    pub fn CGDisplayBounds(d: u32) -> CGRect;
    pub fn CGDisplayPixelsWide(d: u32) -> usize;
    pub fn CGDisplayPixelsHigh(d: u32) -> usize;
    pub fn CGDisplayCopyDisplayMode(d: u32) -> CFTypeRef;
    pub fn CGDisplayModeGetPixelWidth(m: CFTypeRef) -> usize;
    pub fn CGDisplayModeGetPixelHeight(m: CFTypeRef) -> usize;
    pub fn CGDisplayModeGetRefreshRate(m: CFTypeRef) -> f64;
    pub fn CGDisplayModeRelease(m: CFTypeRef);
    pub fn CGDisplayRotation(d: u32) -> f64;
    pub fn CGDisplayIsBuiltin(d: u32) -> u32;
    pub fn CGEventCreate(src: CFTypeRef) -> CGEventRef;
    pub fn CGEventGetLocation(e: CGEventRef) -> CGPoint;
    pub fn CGEventCreateMouseEvent(src: CFTypeRef, ty: u32, pos: CGPoint, button: u32) -> CGEventRef;
    pub fn CGEventCreateKeyboardEvent(src: CFTypeRef, key: u16, down: bool) -> CGEventRef;
    pub fn CGEventKeyboardSetUnicodeString(e: CGEventRef, len: usize, s: *const u16);
    pub fn CGEventSetFlags(e: CGEventRef, flags: u64);
    pub fn CGEventSetIntegerValueField(e: CGEventRef, field: u32, v: i64);
    pub fn CGEventCreateScrollWheelEvent2(src: CFTypeRef, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CGEventRef;
    pub fn CGEventPost(tap: u32, e: CGEventRef);
    pub fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    pub fn objc_getClass(name: *const c_char) -> Id;
    pub fn sel_registerName(name: *const c_char) -> Id;
    pub fn objc_msgSend();
    pub fn objc_autoreleasePoolPush() -> *mut c_void;
    pub fn objc_autoreleasePoolPop(p: *mut c_void);
}

// ------------------------------------------------------------------ helpers

/// Owned CF object (released on drop).
pub struct Cf(pub CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
impl Cf {
    pub fn get(&self) -> CFTypeRef {
        self.0
    }
}

pub fn cfstr(s: &str) -> Cf {
    unsafe { Cf(CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as CFIndex, kCFStringEncodingUTF8, 0)) }
}

pub unsafe fn is_type(v: CFTypeRef, id: usize) -> bool {
    !v.is_null() && CFGetTypeID(v) == id
}

pub unsafe fn to_string(v: CFTypeRef) -> Option<String> {
    if !is_type(v, CFStringGetTypeID()) {
        return None;
    }
    let len = CFStringGetLength(v);
    let cap = CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8) + 1;
    let mut buf = vec![0u8; cap.max(1) as usize];
    if CFStringGetCString(v, buf.as_mut_ptr() as *mut c_char, cap, kCFStringEncodingUTF8) == 0 {
        return None;
    }
    Some(CStr::from_ptr(buf.as_ptr() as *const c_char).to_string_lossy().into_owned())
}

pub unsafe fn to_f64(v: CFTypeRef) -> Option<f64> {
    if is_type(v, CFNumberGetTypeID()) {
        let mut d = 0f64;
        if CFNumberGetValue(v, kCFNumberDoubleType, &mut d as *mut f64 as *mut c_void) != 0 {
            return Some(d);
        }
    }
    if is_type(v, CFBooleanGetTypeID()) {
        return Some(if CFBooleanGetValue(v) != 0 { 1.0 } else { 0.0 });
    }
    None
}

pub unsafe fn to_bool(v: CFTypeRef) -> Option<bool> {
    if is_type(v, CFBooleanGetTypeID()) {
        return Some(CFBooleanGetValue(v) != 0);
    }
    to_f64(v).map(|d| d != 0.0)
}

pub fn cfnum(d: f64) -> Cf {
    unsafe { Cf(CFNumberCreate(std::ptr::null(), kCFNumberDoubleType, &d as *const f64 as *const c_void)) }
}

pub unsafe fn dict_get(d: CFDictionaryRef, k: CFStringRef) -> CFTypeRef {
    CFDictionaryGetValue(d, k)
}

pub unsafe fn array_items(a: CFArrayRef) -> Vec<CFTypeRef> {
    if !is_type(a, CFArrayGetTypeID()) {
        return vec![];
    }
    (0..CFArrayGetCount(a)).map(|i| CFArrayGetValueAtIndex(a, i)).collect()
}

pub fn cfarray(items: &[CFTypeRef]) -> Cf {
    unsafe { Cf(CFArrayCreate(std::ptr::null(), items.as_ptr(), items.len() as CFIndex, kCFTypeArrayCallBacks.as_ptr() as *const c_void)) }
}

// Objective-C message helpers (arm64 and x86_64: plain C ABI for these signatures).
pub unsafe fn cls(name: &CStr) -> Id {
    objc_getClass(name.as_ptr())
}
pub unsafe fn sel(name: &CStr) -> Id {
    sel_registerName(name.as_ptr())
}
pub unsafe fn msg_id(o: Id, s: &CStr) -> Id {
    let f: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(o, sel(s))
}
pub unsafe fn msg_id_idx(o: Id, s: &CStr, i: usize) -> Id {
    let f: unsafe extern "C" fn(Id, Id, usize) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(o, sel(s), i)
}
pub unsafe fn msg_id_obj(o: Id, s: &CStr, a: Id) -> Id {
    let f: unsafe extern "C" fn(Id, Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(o, sel(s), a)
}
pub unsafe fn msg_usize(o: Id, s: &CStr) -> usize {
    let f: unsafe extern "C" fn(Id, Id) -> usize = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(o, sel(s))
}
pub unsafe fn msg_f64(o: Id, s: &CStr) -> f64 {
    let f: unsafe extern "C" fn(Id, Id) -> f64 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(o, sel(s))
}
#[cfg(target_arch = "aarch64")]
pub unsafe fn msg_rect(o: Id, s: &CStr) -> CGRect {
    let f: unsafe extern "C" fn(Id, Id) -> CGRect = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(o, sel(s))
}
#[cfg(not(target_arch = "aarch64"))]
pub unsafe fn msg_rect(o: Id, s: &CStr) -> CGRect {
    extern "C" {
        fn objc_msgSend_stret();
    }
    let f: unsafe extern "C" fn(Id, Id) -> CGRect = std::mem::transmute(objc_msgSend_stret as unsafe extern "C" fn());
    f(o, sel(s))
}
pub unsafe fn nsstring(o: Id) -> Option<String> {
    if o.is_null() {
        return None;
    }
    let f: unsafe extern "C" fn(Id, Id) -> *const c_char = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let p = f(o, sel(c"UTF8String"));
    if p.is_null() {
        None
    } else {
        Some(CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}
