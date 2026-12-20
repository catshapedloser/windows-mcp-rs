//! Minimal raw bindings to CoreFoundation, ApplicationServices (Accessibility), CoreGraphics and
//! the Objective-C runtime. Only what the macOS backend uses; no extra crates.

#![allow(non_snake_case, non_upper_case_globals, improper_ctypes)]

use std::ffi::{c_char, c_void, CStr};
use std::sync::OnceLock;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFArrayRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type AXUIElementRef = *const c_void;
pub type AXObserverRef = *const c_void;
pub type AXObserverCallback = unsafe extern "C" fn(
    observer: AXObserverRef,
    element: AXUIElementRef,
    notification: CFStringRef,
    refcon: *mut c_void,
);
pub type CGEventRef = *const c_void;
pub type CGImageRef = *const c_void;
pub type CGColorSpaceRef = *const c_void;
pub type CGContextRef = *const c_void;
pub type CGEventTapProxy = *const c_void;
pub type CFMachPortRef = *const c_void;
pub type CFRunLoopRef = *const c_void;
pub type CFRunLoopSourceRef = *const c_void;
pub type CGEventTapCallBack = extern "C" fn(
    proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;
pub type CFIndex = isize;
pub type Boolean = u8;
pub type AXError = i32;
pub type Id = *mut c_void;

pub const kCFStringEncodingUTF8: u32 = 0x0800_0100;
pub const kCFNumberSInt64Type: i32 = 4;
pub const kCFNumberDoubleType: i32 = 13;
pub const kAXErrorSuccess: AXError = 0;
pub const kAXErrorAttributeUnsupported: AXError = -25205;
pub const kAXErrorAPIDisabled: AXError = -25211;
pub const kAXErrorNoValue: AXError = -25212;
pub const kAXValueCGPointType: u32 = 1;
pub const kAXValueCGSizeType: u32 = 2;
pub const kAXValueAXErrorType: u32 = 5;

pub const kCGWindowListOptionOnScreenOnly: u32 = 1 << 0;
pub const kCGNullWindowID: u32 = 0;
pub const kCGWindowImageDefault: u32 = 0;
pub const kCGImageAlphaPremultipliedFirst: u32 = 2;
pub const kCGBitmapByteOrder32Little: u32 = 2 << 12;
pub const kCGInterpolationMedium: i32 = 4;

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
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct CFRange {
    pub location: CFIndex,
    pub length: CFIndex,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> Boolean;
    pub fn CFHash(cf: CFTypeRef) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFArrayGetTypeID() -> usize;
    pub fn CFBooleanGetTypeID() -> usize;
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFDictionaryGetTypeID() -> usize;
    pub fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, enc: u32, ext: Boolean) -> CFStringRef;
    pub fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    pub fn CFStringGetCStringPtr(s: CFStringRef, enc: u32) -> *const c_char;
    pub fn CFStringGetCString(s: CFStringRef, buf: *mut c_char, size: CFIndex, enc: u32) -> Boolean;
    pub fn CFStringGetMaximumSizeForEncoding(len: CFIndex, enc: u32) -> CFIndex;
    pub fn CFArrayGetCount(a: CFArrayRef) -> CFIndex;
    pub fn CFArrayGetValueAtIndex(a: CFArrayRef, i: CFIndex) -> CFTypeRef;
    pub fn CFArrayGetValues(a: CFArrayRef, range: CFRange, values: *mut CFTypeRef);
    pub fn CFArrayCreate(alloc: CFTypeRef, values: *const CFTypeRef, n: CFIndex, cb: *const c_void) -> CFArrayRef;
    pub fn CFBooleanGetValue(b: CFTypeRef) -> Boolean;
    pub fn CFNumberGetValue(n: CFTypeRef, ty: i32, out: *mut c_void) -> Boolean;
    pub fn CFNumberCreate(alloc: CFTypeRef, ty: i32, val: *const c_void) -> CFTypeRef;
    pub fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    pub fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: CFIndex, kcb: *const c_void, vcb: *const c_void) -> CFDictionaryRef;
    pub fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
    pub fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: CFIndex) -> CFTypeRef;
    pub fn CFDataCreateMutable(alloc: CFTypeRef, cap: CFIndex) -> CFTypeRef;
    pub fn CFDataGetLength(data: CFTypeRef) -> CFIndex;
    pub fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    pub static kCFTypeArrayCallBacks: [usize; 5];
    pub static kCFTypeDictionaryKeyCallBacks: [usize; 6];
    pub static kCFTypeDictionaryValueCallBacks: [usize; 5];
    pub static kCFBooleanTrue: CFTypeRef;
    pub static kCFBooleanFalse: CFTypeRef;
    pub fn CFMachPortCreateRunLoopSource(
        allocator: CFTypeRef,
        port: CFMachPortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
    pub fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    pub fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    pub fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    pub fn CFRunLoopRun();
    pub fn CFRunLoopRunInMode(mode: CFStringRef, seconds: f64, return_after_source_handled: Boolean) -> i32;
    pub static kCFRunLoopCommonModes: CFStringRef;
    pub static kCFRunLoopDefaultMode: CFStringRef;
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
    pub fn AXUIElementCopyParameterizedAttributeValue(e: AXUIElementRef, attr: CFStringRef, parameter: CFTypeRef, out: *mut CFTypeRef) -> AXError;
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
    pub fn AXObserverCreate(
        application: i32,
        callback: AXObserverCallback,
        out_observer: *mut AXObserverRef,
    ) -> AXError;
    pub fn AXObserverAddNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
        refcon: *mut c_void,
    ) -> AXError;
    pub fn AXObserverRemoveNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
    ) -> AXError;
    pub fn AXObserverGetRunLoopSource(observer: AXObserverRef) -> CFRunLoopSourceRef;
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
    pub static kCGWindowIsOnscreen: CFStringRef;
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
    pub fn CGDisplayCreateImage(display: u32) -> CGImageRef;
    pub fn CGDisplayCreateImageForRect(display: u32, rect: CGRect) -> CGImageRef;
    pub fn CGWindowListCreateImage(screen_bounds: CGRect, list_option: u32, window_id: u32, image_option: u32) -> CGImageRef;
    pub fn CGImageGetWidth(image: CGImageRef) -> usize;
    pub fn CGImageGetHeight(image: CGImageRef) -> usize;
    pub fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    pub fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    pub fn CGContextSetInterpolationQuality(c: CGContextRef, quality: i32);
    pub fn CGContextDrawImage(c: CGContextRef, rect: CGRect, image: CGImageRef);
    pub fn CGBitmapContextCreateImage(c: CGContextRef) -> CGImageRef;
    pub fn CGEventCreate(src: CFTypeRef) -> CGEventRef;
    pub fn CGEventGetLocation(e: CGEventRef) -> CGPoint;
    pub fn CGEventCreateMouseEvent(src: CFTypeRef, ty: u32, pos: CGPoint, button: u32) -> CGEventRef;
    pub fn CGEventCreateKeyboardEvent(src: CFTypeRef, key: u16, down: bool) -> CGEventRef;
    pub fn CGEventKeyboardSetUnicodeString(e: CGEventRef, len: usize, s: *const u16);
    pub fn CGEventSetFlags(e: CGEventRef, flags: u64);
    pub fn CGEventSetIntegerValueField(e: CGEventRef, field: u32, v: i64);
    pub fn CGEventSetDoubleValueField(e: CGEventRef, field: u32, v: f64);
    pub fn CGEventSetLocation(event: CGEventRef, location: CGPoint);
    pub fn CGEventCreateScrollWheelEvent2(src: CFTypeRef, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CGEventRef;
    pub fn CGEventPost(tap: u32, e: CGEventRef);
    pub fn CGEventPostToPid(pid: i32, e: CGEventRef);
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    fn cp_direct_capture_status() -> i32;
    pub fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
    pub fn CGEventSourceFlagsState(state_id: i32) -> u64;
    pub fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
    pub fn CGEventGetIntegerValueField(e: CGEventRef, field: u32) -> i64;
    pub fn CGEventGetFlags(e: CGEventRef) -> u64;
    pub fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    pub fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
}

pub const kCGEventSourceStateCombinedSessionState: i32 = 0;
pub const kCGEventLeftMouseDown: u32 = 1;
pub const kCGEventRightMouseDown: u32 = 3;
pub const kCGEventMouseMoved: u32 = 5;
pub const kCGEventLeftMouseDragged: u32 = 6;
pub const kCGEventRightMouseDragged: u32 = 7;
pub const kCGEventKeyDown: u32 = 10;
pub const kCGEventScrollWheel: u32 = 22;
pub const kCGEventOtherMouseDown: u32 = 25;
pub const kCGEventTapDisabledByTimeout: u32 = 0xFFFF_FFFE;
pub const kCGEventTapDisabledByUserInput: u32 = 0xFFFF_FFFF;
pub const kCGHIDEventTap: u32 = 0;
pub const kCGHeadInsertEventTap: u32 = 0;
pub const kCGEventTapOptionListenOnly: u32 = 1;
pub const kCGKeyboardEventKeycode: u32 = 9;
pub const kCGEventSourceUserData: u32 = 42;
// CoreGraphics CGEventField constants verified against macOS SDK CGEventTypes.h
pub const kCGMouseEventPressure: u32 = 2;
pub const kCGMouseEventSubtype: u32 = 7;
pub const kCGTabletEventPointPressure: u32 = 19;
pub const kCGTabletEventTiltX: u32 = 20;
pub const kCGTabletEventTiltY: u32 = 21;
pub const kCGEventMouseSubtypeTabletPoint: i64 = 1;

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

#[inline]
pub fn cf_string_type_id() -> usize {
    static ID: OnceLock<usize> = OnceLock::new();
    *ID.get_or_init(|| unsafe { CFStringGetTypeID() })
}

#[inline]
pub fn cf_array_type_id() -> usize {
    static ID: OnceLock<usize> = OnceLock::new();
    *ID.get_or_init(|| unsafe { CFArrayGetTypeID() })
}

#[inline]
pub fn cf_boolean_type_id() -> usize {
    static ID: OnceLock<usize> = OnceLock::new();
    *ID.get_or_init(|| unsafe { CFBooleanGetTypeID() })
}

#[inline]
pub fn cf_number_type_id() -> usize {
    static ID: OnceLock<usize> = OnceLock::new();
    *ID.get_or_init(|| unsafe { CFNumberGetTypeID() })
}

#[inline]
pub fn ax_ui_element_type_id() -> usize {
    static ID: OnceLock<usize> = OnceLock::new();
    *ID.get_or_init(|| unsafe { AXUIElementGetTypeID() })
}

#[inline]
pub fn ax_value_type_id() -> usize {
    static ID: OnceLock<usize> = OnceLock::new();
    *ID.get_or_init(|| unsafe { AXValueGetTypeID() })
}

#[inline]
pub unsafe fn is_type(v: CFTypeRef, id: usize) -> bool {
    !v.is_null() && CFGetTypeID(v) == id
}

/// Borrows the UTF-8 contents of a `CFStringRef` without heap allocation for strings <= 255 UTF-8 bytes
/// (and zero-copy when `CFStringGetCStringPtr` succeeds).
#[inline]
pub unsafe fn with_cf_str<R>(v: CFTypeRef, f: impl FnOnce(&str) -> R) -> Option<R> {
    if !is_type(v, cf_string_type_id()) {
        return None;
    }
    let fast = CFStringGetCStringPtr(v, kCFStringEncodingUTF8);
    if !fast.is_null() {
        let cstr = CStr::from_ptr(fast);
        return match cstr.to_str() {
            Ok(s) => Some(f(s)),
            Err(_) => Some(f(&cstr.to_string_lossy())),
        };
    }
    let len = CFStringGetLength(v);
    if len <= 0 {
        return Some(f(""));
    }
    let cap = (CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8) + 1).max(1) as usize;
    if cap <= 256 {
        let mut stack = [0u8; 256];
        if CFStringGetCString(v, stack.as_mut_ptr() as *mut c_char, cap as CFIndex, kCFStringEncodingUTF8) == 0 {
            return None;
        }
        let cstr = CStr::from_ptr(stack.as_ptr() as *const c_char);
        return match cstr.to_str() {
            Ok(s) => Some(f(s)),
            Err(_) => Some(f(&cstr.to_string_lossy())),
        };
    }
    let mut buf = vec![0u8; cap];
    if CFStringGetCString(v, buf.as_mut_ptr() as *mut c_char, cap as CFIndex, kCFStringEncodingUTF8) == 0 {
        return None;
    }
    let cstr = CStr::from_ptr(buf.as_ptr() as *const c_char);
    match cstr.to_str() {
        Ok(s) => Some(f(s)),
        Err(_) => Some(f(&cstr.to_string_lossy())),
    }
}

pub unsafe fn to_string(v: CFTypeRef) -> Option<String> {
    with_cf_str(v, str::to_owned)
}

pub unsafe fn to_f64(v: CFTypeRef) -> Option<f64> {
    if is_type(v, cf_number_type_id()) {
        let mut d = 0f64;
        if CFNumberGetValue(v, kCFNumberDoubleType, &mut d as *mut f64 as *mut c_void) != 0 {
            return Some(d);
        }
    }
    if is_type(v, cf_boolean_type_id()) {
        return Some(if CFBooleanGetValue(v) != 0 { 1.0 } else { 0.0 });
    }
    None
}

pub unsafe fn to_bool(v: CFTypeRef) -> Option<bool> {
    if is_type(v, cf_boolean_type_id()) {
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
    if !is_type(a, cf_array_type_id()) {
        return vec![];
    }
    let n = CFArrayGetCount(a);
    if n <= 0 {
        return vec![];
    }
    let mut out = vec![std::ptr::null(); n as usize];
    CFArrayGetValues(a, CFRange { location: 0, length: n }, out.as_mut_ptr());
    out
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

#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    pub fn CGImageSourceCreateWithData(data: CFTypeRef, opts: CFDictionaryRef) -> CFTypeRef;
    pub fn CGImageSourceCopyPropertiesAtIndex(src: CFTypeRef, idx: usize, opts: CFDictionaryRef) -> CFDictionaryRef;
    pub fn CGImageSourceCreateThumbnailAtIndex(src: CFTypeRef, idx: usize, opts: CFDictionaryRef) -> CFTypeRef;
    pub fn CGImageSourceCreateImageAtIndex(src: CFTypeRef, idx: usize, opts: CFDictionaryRef) -> CFTypeRef;
    pub fn CGImageDestinationCreateWithData(data: CFTypeRef, uti: CFStringRef, count: usize, opts: CFDictionaryRef) -> CFTypeRef;
    pub fn CGImageDestinationAddImage(dest: CFTypeRef, img: CFTypeRef, props: CFDictionaryRef);
    pub fn CGImageDestinationFinalize(dest: CFTypeRef) -> bool;
    pub static kCGImagePropertyPixelWidth: CFStringRef;
    pub static kCGImagePropertyPixelHeight: CFStringRef;
    pub static kCGImageSourceCreateThumbnailFromImageAlways: CFStringRef;
    pub static kCGImageSourceThumbnailMaxPixelSize: CFStringRef;
    pub static kCGImageSourceCreateThumbnailWithTransform: CFStringRef;
    pub static kCGImageDestinationLossyCompressionQuality: CFStringRef;
}

/// Encodes an in-memory `CGImageRef` directly to JPEG bytes via macOS ImageIO, downscaling in
/// memory with CoreGraphics if `orig_w > target_w`. Zero subprocesses, zero `/tmp` disk I/O.
pub unsafe fn encode_cgimage_to_jpeg(img: CGImageRef, target_w: u32, quality: f64) -> Option<Vec<u8>> {
    if img.is_null() || target_w == 0 {
        return None;
    }
    let orig_w = CGImageGetWidth(img);
    let orig_h = CGImageGetHeight(img);
    if orig_w == 0 || orig_h == 0 {
        return None;
    }
    let scaled_holder: Option<Cf>;
    let encode_ref = if orig_w > target_w as usize {
        let dst_w = target_w as usize;
        let dst_h = ((orig_h as f64) * (dst_w as f64 / orig_w as f64)).round().max(1.0) as usize;
        let cs = Cf(CGColorSpaceCreateDeviceRGB());
        if cs.get().is_null() {
            return None;
        }
        let ctx = Cf(CGBitmapContextCreate(
            std::ptr::null_mut(),
            dst_w,
            dst_h,
            8,
            dst_w * 4,
            cs.get(),
            kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst,
        ));
        if ctx.get().is_null() {
            return None;
        }
        CGContextSetInterpolationQuality(ctx.get(), kCGInterpolationMedium);
        let draw_rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: dst_w as f64, height: dst_h as f64 },
        };
        CGContextDrawImage(ctx.get(), draw_rect, img);
        let scaled = Cf(CGBitmapContextCreateImage(ctx.get()));
        if scaled.get().is_null() {
            return None;
        }
        let r = scaled.get();
        scaled_holder = Some(scaled);
        r
    } else {
        scaled_holder = None;
        img
    };

    let cf_out = Cf(CFDataCreateMutable(std::ptr::null(), 0));
    if cf_out.get().is_null() {
        return None;
    }
    let uti = cfstr("public.jpeg");
    let dest = Cf(CGImageDestinationCreateWithData(cf_out.get(), uti.get(), 1, std::ptr::null()));
    if dest.get().is_null() {
        return None;
    }
    let q_num = cfnum(quality.clamp(0.1, 1.0));
    let d_keys = [kCGImageDestinationLossyCompressionQuality];
    let d_vals = [q_num.get()];
    let d_opts = Cf(CFDictionaryCreate(
        std::ptr::null(),
        d_keys.as_ptr(),
        d_vals.as_ptr(),
        1,
        kCFTypeDictionaryKeyCallBacks.as_ptr() as *const _,
        kCFTypeDictionaryValueCallBacks.as_ptr() as *const _,
    ));
    CGImageDestinationAddImage(dest.get(), encode_ref, d_opts.get());
    let ok = CGImageDestinationFinalize(dest.get());
    drop(scaled_holder);
    if !ok {
        return None;
    }
    let len = CFDataGetLength(cf_out.get());
    let ptr = CFDataGetBytePtr(cf_out.get());
    if len <= 0 || ptr.is_null() {
        return None;
    }
    Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
}

/// Check each new direct capture, including legacy fallback paths. Reading
/// an already running, authorized stream does not need an AX scan per frame.
pub fn require_direct_capture() -> Result<(), String> {
    match screen_access() {
        ScreenAccess::Ready => Ok(()),
        ScreenAccess::Off => Err("Screen Recording is off. Choose a window in Pilot or check Privacy on this Mac.".into()),
        ScreenAccess::NoticeWaiting => Err("A screen access notice is waiting on this Mac for its owner. Pictures are paused until it is answered; Snapshot still reads the controls.".into()),
        ScreenAccess::ChosenWindowOnly => Err("This isolated build uses only a window chosen on the Mac.".into()),
        ScreenAccess::Unknown => Err("Couldn’t check screen access. Choose a window in Pilot on this Mac.".into()),
    }
}

/// Why this process may or may not take a new picture of the screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ScreenAccess {
    Ready,
    Off,
    NoticeWaiting,
    ChosenWindowOnly,
    Unknown,
}

impl ScreenAccess {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Off => "off",
            Self::NoticeWaiting => "notice_waiting",
            Self::ChosenWindowOnly => "chosen_window_only",
            Self::Unknown => "unknown",
        }
    }
}

pub fn screen_access() -> ScreenAccess {
    match unsafe { cp_direct_capture_status() } {
        0 => ScreenAccess::Ready,
        1 => ScreenAccess::Off,
        2 => ScreenAccess::NoticeWaiting,
        4 => ScreenAccess::ChosenWindowOnly,
        _ => ScreenAccess::Unknown,
    }
}

/// Fast-path in-process macOS screen capture using `CGDisplayCreateImage` /
/// `CGDisplayCreateImageForRect` (single display) or `CGWindowListCreateImage` (multi-display
/// union / fallback), followed by in-memory ImageIO JPEG encoding.
/// Returns `Some((jpeg_bytes, backend_name))` on success, or `None` if the OS denies or obsoletes
/// direct CoreGraphics capture so callers can transparently fall back to `/usr/sbin/screencapture`.
pub fn capture_region_jpeg_in_memory(
    region: CGRect,
    display_id: Option<u32>,
    target_w: u32,
    quality: f64,
) -> Option<(Vec<u8>, &'static str)> {
    require_direct_capture().ok()?;
    if region.size.width <= 0.0 || region.size.height <= 0.0 || target_w == 0 {
        return None;
    }
    unsafe {
        if let Some(did) = display_id {
            let bounds = CGDisplayBounds(did);
            let full_display = (region.origin.x - bounds.origin.x).abs() <= 1.0
                && (region.origin.y - bounds.origin.y).abs() <= 1.0
                && (region.size.width - bounds.size.width).abs() <= 1.0
                && (region.size.height - bounds.size.height).abs() <= 1.0;
            let raw = if full_display {
                CGDisplayCreateImage(did)
            } else {
                let local = CGRect {
                    origin: CGPoint {
                        x: region.origin.x - bounds.origin.x,
                        y: region.origin.y - bounds.origin.y,
                    },
                    size: region.size,
                };
                CGDisplayCreateImageForRect(did, local)
            };
            if !raw.is_null() {
                let img = Cf(raw);
                if let Some(bytes) = encode_cgimage_to_jpeg(img.get(), target_w, quality) {
                    return Some((bytes, "cgdisplay"));
                }
            }
        }
        let raw = CGWindowListCreateImage(
            region,
            kCGWindowListOptionOnScreenOnly,
            kCGNullWindowID,
            kCGWindowImageDefault,
        );
        if !raw.is_null() {
            let img = Cf(raw);
            if let Some(bytes) = encode_cgimage_to_jpeg(img.get(), target_w, quality) {
                return Some((bytes, "cgwindowlist"));
            }
        }
        None
    }
}

/// Resizes and re-encodes an image (JPEG/PNG) in memory via macOS ImageIO (zero subprocesses, zero extra disk I/O).
/// Returns `Some(jpeg_bytes)` on success, or `None` if ImageIO could not decode/encode.
pub fn resize_jpeg_in_memory(raw_bytes: &[u8], target_w: u32, quality: f64) -> Option<Vec<u8>> {
    if raw_bytes.is_empty() || target_w == 0 {
        return None;
    }
    unsafe {
        let cf_in = Cf(CFDataCreate(std::ptr::null(), raw_bytes.as_ptr(), raw_bytes.len() as CFIndex));
        if cf_in.get().is_null() {
            return None;
        }
        let img_src = Cf(CGImageSourceCreateWithData(cf_in.get(), std::ptr::null()));
        if img_src.get().is_null() {
            return None;
        }
        let props = Cf(CGImageSourceCopyPropertiesAtIndex(img_src.get(), 0, std::ptr::null()));
        let (orig_w, orig_h) = if !props.get().is_null() {
            (
                to_f64(dict_get(props.get(), kCGImagePropertyPixelWidth)).unwrap_or(0.0),
                to_f64(dict_get(props.get(), kCGImagePropertyPixelHeight)).unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0)
        };
        let cg_img = if orig_w > target_w as f64 && orig_w > 0.0 {
            // kCGImageSourceThumbnailMaxPixelSize caps the longest side; scale up for portrait so width == target_w.
            let max_px = if orig_h > orig_w {
                ((target_w as f64) * (orig_h / orig_w)).round() as f64
            } else {
                target_w as f64
            };
            let max_num = cfnum(max_px);
            let keys = [
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceThumbnailMaxPixelSize,
            ];
            let vals = [kCFBooleanTrue, kCFBooleanTrue, max_num.get()];
            let opts = Cf(CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                keys.len() as CFIndex,
                kCFTypeDictionaryKeyCallBacks.as_ptr() as *const _,
                kCFTypeDictionaryValueCallBacks.as_ptr() as *const _,
            ));
            Cf(CGImageSourceCreateThumbnailAtIndex(img_src.get(), 0, opts.get()))
        } else {
            Cf(CGImageSourceCreateImageAtIndex(img_src.get(), 0, std::ptr::null()))
        };
        if cg_img.get().is_null() {
            return None;
        }
        let cf_out = Cf(CFDataCreateMutable(std::ptr::null(), 0));
        if cf_out.get().is_null() {
            return None;
        }
        let uti = cfstr("public.jpeg");
        let dest = Cf(CGImageDestinationCreateWithData(cf_out.get(), uti.get(), 1, std::ptr::null()));
        if dest.get().is_null() {
            return None;
        }
        let q_num = cfnum(quality.clamp(0.1, 1.0));
        let d_keys = [kCGImageDestinationLossyCompressionQuality];
        let d_vals = [q_num.get()];
        let d_opts = Cf(CFDictionaryCreate(
            std::ptr::null(),
            d_keys.as_ptr(),
            d_vals.as_ptr(),
            1,
            kCFTypeDictionaryKeyCallBacks.as_ptr() as *const _,
            kCFTypeDictionaryValueCallBacks.as_ptr() as *const _,
        ));
        CGImageDestinationAddImage(dest.get(), cg_img.get(), d_opts.get());
        if !CGImageDestinationFinalize(dest.get()) {
            return None;
        }
        let len = CFDataGetLength(cf_out.get());
        let ptr = CFDataGetBytePtr(cf_out.get());
        if len <= 0 || ptr.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
    }
}

#[cfg(test)]
mod imageio_tests {
    use super::*;

    #[test]
    fn test_resize_jpeg_in_memory_roundtrip() {
        // Synthetic 1600x900 24-bit BMP natively decoded by ImageIO
        let w: u32 = 1600;
        let h: u32 = 900;
        let row_stride = ((w * 3 + 3) / 4) * 4;
        let img_size = row_stride * h;
        let file_size = 54 + img_size;
        let mut bmp = vec![0u8; file_size as usize];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&file_size.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        bmp[22..26].copy_from_slice(&(h as i32).to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[34..38].copy_from_slice(&img_size.to_le_bytes());
        for y in 0..h {
            let base = 54 + (y * row_stride) as usize;
            for x in 0..w {
                let off = base + (x * 3) as usize;
                bmp[off] = (x & 0xff) as u8;
                bmp[off + 1] = (y & 0xff) as u8;
                bmp[off + 2] = ((x + y) & 0xff) as u8;
            }
        }
        let t0 = std::time::Instant::now();
        let jpg = resize_jpeg_in_memory(&bmp, 800, 0.80).expect("ImageIO resize should succeed");
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(jpg.len() > 1000, "JPEG too small: {}", jpg.len());
        assert_eq!(&jpg[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
        unsafe {
            let cf_in = Cf(CFDataCreate(std::ptr::null(), jpg.as_ptr(), jpg.len() as CFIndex));
            let img_src = Cf(CGImageSourceCreateWithData(cf_in.get(), std::ptr::null()));
            let props = Cf(CGImageSourceCopyPropertiesAtIndex(img_src.get(), 0, std::ptr::null()));
            let out_w = to_f64(dict_get(props.get(), kCGImagePropertyPixelWidth)).unwrap_or(0.0);
            let out_h = to_f64(dict_get(props.get(), kCGImagePropertyPixelHeight)).unwrap_or(0.0);
            assert_eq!(out_w as u32, 800, "expected resized width 800, got {out_w}");
            assert_eq!(out_h as u32, 450, "expected resized height 450, got {out_h}");
        }
        eprintln!("[bench] ImageIO in-memory resize 1600x900->800x450: {dt_ms:.2}ms ({} bytes)", jpg.len());
    }

    #[test]
    fn test_encode_cgimage_to_jpeg_in_memory() {
        unsafe {
            let w = 1600usize;
            let h = 900usize;
            let cs = Cf(CGColorSpaceCreateDeviceRGB());
            assert!(!cs.get().is_null());
            let mut pixels = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    pixels[i] = (x & 0xff) as u8;
                    pixels[i + 1] = (y & 0xff) as u8;
                    pixels[i + 2] = ((x + y) & 0xff) as u8;
                    pixels[i + 3] = 255;
                }
            }
            let ctx = Cf(CGBitmapContextCreate(
                pixels.as_mut_ptr() as *mut c_void,
                w,
                h,
                8,
                w * 4,
                cs.get(),
                kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst,
            ));
            assert!(!ctx.get().is_null());
            let img = Cf(CGBitmapContextCreateImage(ctx.get()));
            assert!(!img.get().is_null());

            let t0 = std::time::Instant::now();
            let jpg = encode_cgimage_to_jpeg(img.get(), 800, 0.80).expect("CGImage->JPEG should succeed");
            let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(jpg.len() > 1000);
            assert_eq!(&jpg[0..2], &[0xFF, 0xD8]);
            assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);

            let cf_in = Cf(CFDataCreate(std::ptr::null(), jpg.as_ptr(), jpg.len() as CFIndex));
            let img_src = Cf(CGImageSourceCreateWithData(cf_in.get(), std::ptr::null()));
            let props = Cf(CGImageSourceCopyPropertiesAtIndex(img_src.get(), 0, std::ptr::null()));
            let out_w = to_f64(dict_get(props.get(), kCGImagePropertyPixelWidth)).unwrap_or(0.0);
            let out_h = to_f64(dict_get(props.get(), kCGImagePropertyPixelHeight)).unwrap_or(0.0);
            assert_eq!(out_w as u32, 800);
            assert_eq!(out_h as u32, 450);
            eprintln!("[bench] In-process CGImage->JPEG 1600x900->800x450: {dt_ms:.2}ms ({} bytes)", jpg.len());
        }
    }
}


/// Converts an in-memory `CGImageRef` into a tightly packed top-down BGRA pixel buffer.
pub unsafe fn cgimage_to_bgra(img: CGImageRef) -> Option<(Vec<u8>, u32, u32)> {
    if img.is_null() {
        return None;
    }
    let w = CGImageGetWidth(img);
    let h = CGImageGetHeight(img);
    if w == 0 || h == 0 {
        return None;
    }
    let stride = w.checked_mul(4)?;
    let total = stride.checked_mul(h)?;
    let mut buf = vec![0u8; total];
    let cs = Cf(CGColorSpaceCreateDeviceRGB());
    if cs.get().is_null() {
        return None;
    }
    let ctx = Cf(CGBitmapContextCreate(
        buf.as_mut_ptr() as *mut c_void,
        w,
        h,
        8,
        stride,
        cs.get(),
        kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst,
    ));
    if ctx.get().is_null() {
        return None;
    }
    let draw_rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: w as f64, height: h as f64 },
    };
    CGContextDrawImage(ctx.get(), draw_rect, img);
    drop(ctx);
    drop(cs);
    Some((buf, w as u32, h as u32))
}

extern "C" {
    fn wmcp_sck_start(display_id: u32, fps: u32) -> i32;
    fn wmcp_sck_stop();
    pub fn pilot_wait_frame(last:u64,wait_ms:u32)->u64;
    fn wmcp_sck_set_idle_interval_ms(ms: u64);
    fn wmcp_sck_capture_window_once(
        window_id: u32,
        out_buf: *mut u8,
        out_cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> i32;
    fn wmcp_sck_copy_latest_bgra(
        out_buf: *mut u8,
        out_cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
        out_seq: *mut u64,
        out_ts_ms: *mut u64,
        max_age_ms: u64,
    ) -> i32;
    fn wmcp_sck_capture_once(
        display_id: u32,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        full_display: i32,
        sharp: i32,
        out_buf: *mut u8,
        out_cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> i32;
}

/// Wake the single capture owner on the first subscriber. Desktop voice and
/// file-only clients do not open an idle capture session. A short warm interval
/// avoids re-negotiating the stream between adjacent mouse or key operations.
static CAPTURE_THREAD:std::sync::OnceLock<std::thread::Thread>=std::sync::OnceLock::new();
pub fn wake_capture(){
    if let Some(worker)=CAPTURE_THREAD.get(){worker.unpark()}
}
pub fn start_sck_background_stream() {
    std::thread::Builder::new().name("pilot-capture".into()).spawn(||{
        use std::time::{Duration,Instant};
        if CAPTURE_THREAD.set(std::thread::current()).is_err(){return}
        let ring=crate::vision_ring::global_ring();
        let mut last_use=Instant::now();
        let mut retry=Duration::from_secs(1);
        let mut next_attempt=Instant::now();
        loop{
            let active=crate::vision_ring::hardware_status().sck_active;
            let requested=ring.active_demand_count()>0 && (ring.scoped() || !crate::privacy::global().is_zero_retention());
            let available=(!requested && !active) || crate::pilot::availability::require_desktop().is_ok();
            let demand=requested && available;
            if !demand{
                set_sck_idle_interval_ms(u64::MAX);
                if active && available && last_use.elapsed()<Duration::from_millis(800) {
                    std::thread::park_timeout(Duration::from_millis(125));
                    continue
                }
                if active {
                    unsafe{wmcp_sck_stop()}
                    if !available {ring.clear_and_zeroize();}
                }
                // unpark tokens survive a demand arriving between the check and park.
                std::thread::park();
                continue
            }
            last_use=Instant::now();
            if active{
                set_sck_idle_interval_ms(0);
                retry=Duration::from_secs(1);
                std::thread::park_timeout(Duration::from_millis(200));
                continue
            }
            if Instant::now()<next_attempt{
                std::thread::park_timeout(next_attempt.saturating_duration_since(Instant::now()));
                continue
            }
            set_sck_idle_interval_ms(0);
            let rc=unsafe{wmcp_sck_start(CGMainDisplayID(),60)};
            if rc!=0{
                next_attempt=Instant::now()+retry;
                retry=(retry*2).min(Duration::from_secs(30));
                eprintln!("ScreenCaptureKit startup {rc}, using bounded retry");
            } else {
                next_attempt=Instant::now()+Duration::from_secs(1);
            }
        }
    }).expect("capture owner");
}

/// Captures a display or screen region directly into a caller-provided pooled BGRA buffer,
/// preferring continuous `ScreenCaptureKit` (`SCStream`), then one-shot `SCScreenshotManager`,
/// and falling back to CoreGraphics only if ScreenCaptureKit is unavailable.
pub fn capture_region_bgra_pooled(
    region: CGRect,
    display_id: Option<u32>,
    buf: &mut crate::vision_ring::AlignedBgra,
) -> Option<(u32, u32, &'static str)> {
    crate::pilot::availability::require_desktop().ok()?;
    if region.size.width <= 0.0 || region.size.height <= 0.0 {
        return None;
    }
    let main_did = unsafe { CGMainDisplayID() };
    let target_did = display_id.unwrap_or(main_did);
    let bounds = unsafe { CGDisplayBounds(target_did) };
    let full_display = (region.origin.x - bounds.origin.x).abs() <= 1.0
        && (region.origin.y - bounds.origin.y).abs() <= 1.0
        && (region.size.width - bounds.size.width).abs() <= 1.0
        && (region.size.height - bounds.size.height).abs() <= 1.0;

    // 1. Fast path: copy latest warm frame from continuous ScreenCaptureKit SCStream
    if full_display && target_did == main_did {
        let mut w = 0u32;
        let mut h = 0u32;
        let mut seq = 0u64;
        let mut ts = 0u64;
        let rc = unsafe {
            wmcp_sck_copy_latest_bgra(
                buf.as_mut_ptr(),
                buf.len(),
                &mut w,
                &mut h,
                &mut seq,
                &mut ts,
                2000,
            )
        };
        if rc == 0 && w > 0 && h > 0 {
            let needed = (w as usize) * (h as usize) * 4;
            buf.truncate(needed);
            return Some((w, h, "sck:stream"));
        } else if rc == -2 && w > 0 && h > 0 {
            let needed = (w as usize) * (h as usize) * 4;
            buf.resize(needed, 0);
            let rc2 = unsafe {
                wmcp_sck_copy_latest_bgra(
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut w,
                    &mut h,
                    &mut seq,
                    &mut ts,
                    2000,
                )
            };
            if rc2 == 0 {
                return Some((w, h, "sck:stream"));
            }
        }
    }

    // 2. Native ScreenCaptureKit one-shot via SCScreenshotManager (macOS 14+ / 15+ / 27+)
    if let Some((w, h)) = sck_still(target_did, region, full_display, false, buf) {
        return Some((w, h, "sck:screenshot"));
    }

    // 3. Fallback: CoreGraphics. Never retry a declined capture through another API.
    require_direct_capture().ok()?;
    unsafe {
        if let Some(did) = display_id {
            let raw = if full_display {
                CGDisplayCreateImage(did)
            } else {
                let local = CGRect {
                    origin: CGPoint {
                        x: region.origin.x - bounds.origin.x,
                        y: region.origin.y - bounds.origin.y,
                    },
                    size: region.size,
                };
                CGDisplayCreateImageForRect(did, local)
            };
            if !raw.is_null() {
                let img = Cf(raw);
                if let Some((tmp, w, h)) = cgimage_to_bgra(img.get()) {
                    buf.copy_from_vec(&tmp);
                    return Some((w, h, "cgdisplay"));
                }
            }
        }
        let raw = CGWindowListCreateImage(
            region,
            kCGWindowListOptionOnScreenOnly,
            kCGNullWindowID,
            kCGWindowImageDefault,
        );
        if !raw.is_null() {
            let img = Cf(raw);
            if let Some((tmp, w, h)) = cgimage_to_bgra(img.get()) {
                buf.copy_from_vec(&tmp);
                return Some((w, h, "cgwindowlist"));
            }
        }
        None
    }
}

/// One ScreenCaptureKit still into `buf`, which grows if it was too small.
fn sck_still(display: u32, region: CGRect, full: bool, sharp: bool, buf: &mut crate::vision_ring::AlignedBgra) -> Option<(u32, u32)> {
    let (mut w, mut h) = (0u32, 0u32);
    let take = |buf: &mut crate::vision_ring::AlignedBgra, w: &mut u32, h: &mut u32| unsafe {
        wmcp_sck_capture_once(display, region.origin.x, region.origin.y, region.size.width, region.size.height,
            full as i32, sharp as i32, buf.as_mut_ptr(), buf.len(), w, h)
    };
    match take(buf, &mut w, &mut h) {
        0 if w > 0 && h > 0 => {
            buf.truncate(w as usize * h as usize * 4);
            Some((w, h))
        }
        -2 if w > 0 && h > 0 => {
            buf.resize(w as usize * h as usize * 4, 0);
            (take(buf, &mut w, &mut h) == 0).then_some((w, h))
        }
        _ => None,
    }
}

/// One part of a display at the display's own pixels, for a closer look.
pub fn capture_region_bgra_sharp(
    region: CGRect,
    display_id: Option<u32>,
) -> Option<(crate::vision_ring::AlignedBgra, u32, u32, &'static str)> {
    crate::pilot::availability::require_desktop().ok()?;
    let display = display_id.unwrap_or_else(|| unsafe { CGMainDisplayID() });
    let points = region.size.width.max(1.0) as usize * region.size.height.max(1.0) as usize;
    let mut buf = crate::vision_ring::global_ring().acquire_buffer(points * 16);
    let (w, h) = sck_still(display, region, false, true, &mut buf)?;
    Some((buf, w, h, "sck:sharp"))
}

/// Captures a display or screen region directly into a RAM-only top-down BGRA pixel buffer
/// using ScreenCaptureKit (`SCStream` / `SCScreenshotManager`) with CoreGraphics fallback.
/// Zero `/tmp` writes, zero subprocesses.
pub fn capture_region_bgra_in_memory(
    region: CGRect,
    display_id: Option<u32>,
) -> Option<(crate::vision_ring::AlignedBgra, u32, u32, &'static str)> {
    let est_w = region.size.width.max(1.0) as usize;
    let est_h = region.size.height.max(1.0) as usize;
    let mut buf = crate::vision_ring::global_ring().acquire_buffer(est_w * est_h * 4);
    let (w, h, backend) = capture_region_bgra_pooled(region, display_id, &mut buf)?;
    Some((buf, w, h, backend))
}

/// `[W39-01]` Captures a specific `CGWindowID` via ScreenCaptureKit `initWithDesktopIndependentWindow:`
/// across any display without occlusion from foreground windows.
pub fn capture_window_bgra_in_memory(
    window_id: u32,
    est_w: usize,
    est_h: usize,
) -> Option<(crate::vision_ring::AlignedBgra, u32, u32, &'static str)> {
    crate::pilot::availability::require_desktop().ok()?;
    if window_id == 0 {
        return None;
    }
    let mut buf = crate::vision_ring::global_ring().acquire_buffer(est_w.max(64) * est_h.max(64) * 4);
    let mut out_w: u32 = 0;
    let mut out_h: u32 = 0;
    let rc = unsafe {
        wmcp_sck_capture_window_once(window_id, buf.as_mut_ptr(), buf.len(), &mut out_w, &mut out_h)
    };
    if rc == -2 && out_w > 0 && out_h > 0 {
        let needed = (out_w as usize) * (out_h as usize) * 4;
        buf = crate::vision_ring::AlignedBgra::new_zeroed(needed);
        let rc2 = unsafe {
            wmcp_sck_capture_window_once(window_id, buf.as_mut_ptr(), buf.len(), &mut out_w, &mut out_h)
        };
        if rc2 == 0 && out_w > 0 && out_h > 0 {
            let used = (out_w as usize) * (out_h as usize) * 4;
            buf.truncate(used);
            return Some((buf, out_w, out_h, "sck_window"));
        }
        return None;
    }
    if rc == 0 && out_w > 0 && out_h > 0 {
        let used = (out_w as usize) * (out_h as usize) * 4;
        buf.truncate(used);
        return Some((buf, out_w, out_h, "sck_window"));
    }
    None
}

#[allow(dead_code)]
fn _legacy_capture_region_bgra_placeholder(
    region: CGRect,
    display_id: Option<u32>,
) -> Option<(Vec<u8>, u32, u32, &'static str)> {
    require_direct_capture().ok()?;
    if region.size.width <= 0.0 || region.size.height <= 0.0 {
        return None;
    }
    unsafe {
        if let Some(did) = display_id {
            let bounds = CGDisplayBounds(did);
            let full_display = (region.origin.x - bounds.origin.x).abs() <= 1.0
                && (region.origin.y - bounds.origin.y).abs() <= 1.0
                && (region.size.width - bounds.size.width).abs() <= 1.0
                && (region.size.height - bounds.size.height).abs() <= 1.0;
            let raw = if full_display {
                CGDisplayCreateImage(did)
            } else {
                let local = CGRect {
                    origin: CGPoint {
                        x: region.origin.x - bounds.origin.x,
                        y: region.origin.y - bounds.origin.y,
                    },
                    size: region.size,
                };
                CGDisplayCreateImageForRect(did, local)
            };
            if !raw.is_null() {
                let img = Cf(raw);
                if let Some((buf, w, h)) = cgimage_to_bgra(img.get()) {
                    return Some((buf, w, h, "cgdisplay"));
                }
            }
        }
        let raw = CGWindowListCreateImage(
            region,
            kCGWindowListOptionOnScreenOnly,
            kCGNullWindowID,
            kCGWindowImageDefault,
        );
        if !raw.is_null() {
            let img = Cf(raw);
            if let Some((buf, w, h)) = cgimage_to_bgra(img.get()) {
                return Some((buf, w, h, "cgwindowlist"));
            }
        }
        None
    }
}

/// Decodes any ImageIO-supported image (PNG, JPEG, WEBP, TIFF, GIF, HEIC) into a top-down BGRA buffer.
pub fn decode_image_to_bgra(raw_bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if raw_bytes.is_empty() {
        return None;
    }
    unsafe {
        let cf_in = Cf(CFDataCreate(std::ptr::null(), raw_bytes.as_ptr(), raw_bytes.len() as CFIndex));
        if cf_in.get().is_null() {
            return None;
        }
        let img_src = Cf(CGImageSourceCreateWithData(cf_in.get(), std::ptr::null()));
        if img_src.get().is_null() {
            return None;
        }
        let img = Cf(CGImageSourceCreateImageAtIndex(img_src.get(), 0, std::ptr::null()));
        if img.get().is_null() {
            return None;
        }
        cgimage_to_bgra(img.get())
    }
}

/// Encodes a top-down BGRA pixel buffer directly to JPEG in memory via CoreGraphics + ImageIO.
pub fn encode_bgra_to_jpeg(bgra: &[u8], w: u32, h: u32, target_w: u32, quality: f64) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || target_w == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    unsafe {
        let cs = Cf(CGColorSpaceCreateDeviceRGB());
        if cs.get().is_null() {
            return None;
        }
        let ctx = Cf(CGBitmapContextCreate(
            bgra.as_ptr() as *mut c_void,
            w as usize,
            h as usize,
            8,
            (w as usize) * 4,
            cs.get(),
            kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst,
        ));
        if ctx.get().is_null() {
            return None;
        }
        let img = Cf(CGBitmapContextCreateImage(ctx.get()));
        if img.get().is_null() {
            return None;
        }
        encode_cgimage_to_jpeg(img.get(), target_w, quality)
    }
}

/// `[W37-02]` Sets SCK frame ingestion throttle interval (`0` = full 60fps, `500` = <=2fps idle).
pub fn set_sck_idle_interval_ms(ms: u64) {
    unsafe { wmcp_sck_set_idle_interval_ms(ms); }
}

/// `[W37-P0-LIVE]` Fast in-process UTF-8 read from macOS `NSPasteboard.generalPasteboard` (< 0.5ms).
pub fn pasteboard_get_string() -> Option<String> {
    unsafe {
        let pool = msg_id(msg_id(cls(c"NSAutoreleasePool"), c"alloc"), c"init");
        let pb = msg_id(cls(c"NSPasteboard"), c"generalPasteboard");
        let res = if !pb.is_null() {
            let ns_str_cls = cls(c"NSString");
            let f_str: unsafe extern "C" fn(Id, Id, *const c_char) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let ty_ns = f_str(ns_str_cls, sel(c"stringWithUTF8String:"), c"public.utf8-plain-text".as_ptr());
            let val = msg_id_obj(pb, c"stringForType:", ty_ns);
            nsstring(val)
        } else {
            None
        };
        if !pool.is_null() {
            let _ = msg_id(pool, c"drain");
        }
        res
    }
}

/// `[W37-P0-LIVE]` Fast in-process UTF-8 write to macOS `NSPasteboard.generalPasteboard` (< 0.5ms).
pub fn pasteboard_set_string(text: &str) -> bool {
    let Ok(text_c) = std::ffi::CString::new(text) else {
        return false;
    };
    unsafe {
        let pool = msg_id(msg_id(cls(c"NSAutoreleasePool"), c"alloc"), c"init");
        let pb = msg_id(cls(c"NSPasteboard"), c"generalPasteboard");
        let ok = if !pb.is_null() {
            let _ = msg_id(pb, c"clearContents");
            let ns_str_cls = cls(c"NSString");
            let f_str: unsafe extern "C" fn(Id, Id, *const c_char) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let val_ns = f_str(ns_str_cls, sel(c"stringWithUTF8String:"), text_c.as_ptr());
            let ty_ns = f_str(ns_str_cls, sel(c"stringWithUTF8String:"), c"public.utf8-plain-text".as_ptr());
            if !val_ns.is_null() && !ty_ns.is_null() {
                let f_set: unsafe extern "C" fn(Id, Id, Id, Id) -> bool =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                f_set(pb, sel(c"setString:forType:"), val_ns, ty_ns)
            } else {
                false
            }
        } else {
            false
        };
        if !pool.is_null() {
            let _ = msg_id(pool, c"drain");
        }
        ok
    }
}


/// `[W39-01]` Full multi-type macOS `NSPasteboard` snapshot (preserves images, RTF, PDFs, files, Excel cells, and UTF-8).
#[derive(Clone, Debug, Default)]
pub struct PasteboardSnapshot {
    pub items: Vec<Vec<(String, Vec<u8>)>>,
}

/// `[W39-01]` Reads `NSPasteboard.generalPasteboard.changeCount`.
pub fn pasteboard_change_count() -> i64 {
    unsafe {
        let pool = msg_id(msg_id(cls(c"NSAutoreleasePool"), c"alloc"), c"init");
        let pb = msg_id(cls(c"NSPasteboard"), c"generalPasteboard");
        let cc = if !pb.is_null() {
            let f: unsafe extern "C" fn(Id, Id) -> i64 =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(pb, sel(c"changeCount"))
        } else {
            0
        };
        if !pool.is_null() {
            let _ = msg_id(pool, c"drain");
        }
        cc
    }
}

/// `[W39-01]` Clears `NSPasteboard.generalPasteboard`.
pub fn pasteboard_clear() {
    unsafe {
        let pool = msg_id(msg_id(cls(c"NSAutoreleasePool"), c"alloc"), c"init");
        let pb = msg_id(cls(c"NSPasteboard"), c"generalPasteboard");
        if !pb.is_null() {
            let _ = msg_id(pb, c"clearContents");
        }
        if !pool.is_null() {
            let _ = msg_id(pool, c"drain");
        }
    }
}

/// `[W39-01]` Snapshots all `NSPasteboardItem` type/data pairs (capped at 16MB total to avoid OOM on huge media).
pub fn pasteboard_snapshot_items() -> PasteboardSnapshot {
    let mut snap = PasteboardSnapshot::default();
    const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
    let mut total_bytes = 0usize;
    unsafe {
        let pool = msg_id(msg_id(cls(c"NSAutoreleasePool"), c"alloc"), c"init");
        let pb = msg_id(cls(c"NSPasteboard"), c"generalPasteboard");
        if !pb.is_null() {
            let items = msg_id(pb, c"pasteboardItems");
            if !items.is_null() {
                let f_count: unsafe extern "C" fn(Id, Id) -> usize =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let f_idx: unsafe extern "C" fn(Id, Id, usize) -> Id =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let f_bytes: unsafe extern "C" fn(Id, Id) -> *const u8 =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let n_items = f_count(items, sel(c"count"));
                for i in 0..n_items {
                    let item = f_idx(items, sel(c"objectAtIndex:"), i);
                    if item.is_null() {
                        continue;
                    }
                    let types = msg_id(item, sel_types_hack());
                    if types.is_null() {
                        continue;
                    }
                    let n_types = f_count(types, sel(c"count"));
                    let mut pairs: Vec<(String, Vec<u8>)> = Vec::new();
                    for j in 0..n_types {
                        let ty_ns = f_idx(types, sel(c"objectAtIndex:"), j);
                        let Some(ty_str) = nsstring(ty_ns) else { continue };
                        let data = msg_id_obj(item, c"dataForType:", ty_ns);
                        if data.is_null() {
                            continue;
                        }
                        let len = f_count(data, sel(c"length"));
                        if len == 0 || total_bytes.saturating_add(len) > MAX_TOTAL_BYTES {
                            continue;
                        }
                        let ptr = f_bytes(data, sel(c"bytes"));
                        if !ptr.is_null() {
                            let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
                            total_bytes += len;
                            pairs.push((ty_str, bytes));
                        }
                    }
                    if !pairs.is_empty() {
                        snap.items.push(pairs);
                    }
                }
            }
        }
        if !pool.is_null() {
            let _ = msg_id(pool, c"drain");
        }
    }
    snap
}

#[inline]
fn sel_types_hack() -> &'static std::ffi::CStr {
    c"types"
}

/// `[W39-01]` Restores a full `PasteboardSnapshot` via `NSPasteboardItem` + `writeObjects:`.
pub fn pasteboard_restore_items(snap: &PasteboardSnapshot) -> bool {
    if snap.items.is_empty() {
        pasteboard_clear();
        return true;
    }
    unsafe {
        let pool = msg_id(msg_id(cls(c"NSAutoreleasePool"), c"alloc"), c"init");
        let pb = msg_id(cls(c"NSPasteboard"), c"generalPasteboard");
        let ok = if !pb.is_null() {
            let _ = msg_id(pb, c"clearContents");
            let arr = msg_id(cls(c"NSMutableArray"), c"array");
            let ns_str_cls = cls(c"NSString");
            let ns_data_cls = cls(c"NSData");
            let pb_item_cls = cls(c"NSPasteboardItem");
            let f_str: unsafe extern "C" fn(Id, Id, *const c_char) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let f_data: unsafe extern "C" fn(Id, Id, *const u8, usize) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let f_set_data: unsafe extern "C" fn(Id, Id, Id, Id) -> bool =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let f_add: unsafe extern "C" fn(Id, Id, Id) =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let f_write: unsafe extern "C" fn(Id, Id, Id) -> bool =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            for pairs in &snap.items {
                let item = msg_id(msg_id(pb_item_cls, c"alloc"), c"init");
                if item.is_null() {
                    continue;
                }
                let mut added_any = false;
                for (ty, bytes) in pairs {
                    let Ok(ty_c) = std::ffi::CString::new(ty.as_str()) else { continue };
                    let ty_ns = f_str(ns_str_cls, sel(c"stringWithUTF8String:"), ty_c.as_ptr());
                    let data_ns = f_data(ns_data_cls, sel(c"dataWithBytes:length:"), bytes.as_ptr(), bytes.len());
                    if !ty_ns.is_null() && !data_ns.is_null() {
                        if f_set_data(item, sel(c"setData:forType:"), data_ns, ty_ns) {
                            added_any = true;
                        }
                    }
                }
                if added_any {
                    f_add(arr, sel(c"addObject:"), item);
                }
                let _ = msg_id(item, c"release");
            }
            f_write(pb, sel(c"writeObjects:"), arr)
        } else {
            false
        };
        if !pool.is_null() {
            let _ = msg_id(pool, c"drain");
        }
        ok
    }
}
