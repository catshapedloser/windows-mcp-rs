//! macOS Accessibility (AX) client: element wrapper, tree walk, rendering, background actions.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::ffi::*;
use crate::util::clean_name;

pub(crate) mod controls;

// ------------------------------------------------------------------ geometry

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn from_cg(r: CGRect) -> Rect {
        Rect {
            left: r.origin.x.round() as i32,
            top: r.origin.y.round() as i32,
            right: (r.origin.x + r.size.width).round() as i32,
            bottom: (r.origin.y + r.size.height).round() as i32,
        }
    }
    pub fn w(&self) -> i32 {
        self.right - self.left
    }
    pub fn h(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
    pub fn center(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }
    pub fn intersect(&self, b: &Rect) -> Rect {
        Rect { left: self.left.max(b.left), top: self.top.max(b.top), right: self.right.min(b.right), bottom: self.bottom.min(b.bottom) }
    }
    pub fn has(&self, (x, y): (i32, i32)) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn contains_rect(&self, b: &Rect) -> bool {
        b.left >= self.left && b.top >= self.top && b.right <= self.right && b.bottom <= self.bottom
    }
    pub fn huge() -> Rect {
        Rect { left: i32::MIN / 2, top: i32::MIN / 2, right: i32::MAX / 2, bottom: i32::MAX / 2 }
    }
}

// ------------------------------------------------------------------ permission

pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Asks macOS to show the Accessibility prompt (adds this binary to the list, unchecked).
pub fn request_trust() -> bool {
    unsafe {
        let k = [kAXTrustedCheckOptionPrompt];
        let v = [kCFBooleanTrue];
        let d = Cf(CFDictionaryCreate(
            std::ptr::null(),
            k.as_ptr(),
            v.as_ptr(),
            1,
            kCFTypeDictionaryKeyCallBacks.as_ptr() as *const _,
            kCFTypeDictionaryValueCallBacks.as_ptr() as *const _,
        ));
        AXIsProcessTrustedWithOptions(d.get()) != 0
    }
}

pub fn exe_path() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "the mac-mcp-rs binary".into())
}

pub fn permission_hint() -> String {
    format!(
        "macOS Accessibility permission is not granted to this server. Grant Accessibility to {} in System Settings > Privacy & Security > Accessibility (turn the switch on), then retry.",
        exe_path()
    )
}

pub fn require_trust() -> Result<(), String> {
    if trusted() {
        Ok(())
    } else {
        Err(permission_hint())
    }
}

// ------------------------------------------------------------------ element

/// Retained AXUIElementRef.
pub struct El(pub AXUIElementRef);
unsafe impl Send for El {}
unsafe impl Sync for El {}

impl Drop for El {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
impl Clone for El {
    fn clone(&self) -> El {
        unsafe { El(CFRetain(self.0)) }
    }
}

struct Attrs(Vec<Cf>, Cf);
unsafe impl Send for Attrs {}
unsafe impl Sync for Attrs {}

struct StaticCf(Cf);
unsafe impl Send for StaticCf {}
unsafe impl Sync for StaticCf {}

fn static_cf(cell: &'static OnceLock<StaticCf>, s: &str) -> CFStringRef {
    cell.get_or_init(|| StaticCf(cfstr(s))).0.get()
}

/// Returns a cached static `CFStringRef` for hot AX attribute names to avoid per-IPC `CFString` allocs.
fn cached_attr_key(name: &str) -> Option<CFStringRef> {
    static K_ROLE: OnceLock<StaticCf> = OnceLock::new();
    static K_CHILDREN: OnceLock<StaticCf> = OnceLock::new();
    static K_VISIBLE_ROWS: OnceLock<StaticCf> = OnceLock::new();
    static K_VISIBLE_CHILDREN: OnceLock<StaticCf> = OnceLock::new();
    static K_SELECTED: OnceLock<StaticCf> = OnceLock::new();
    static K_HIDDEN: OnceLock<StaticCf> = OnceLock::new();
    static K_PARENT: OnceLock<StaticCf> = OnceLock::new();
    static K_POSITION: OnceLock<StaticCf> = OnceLock::new();
    static K_SIZE: OnceLock<StaticCf> = OnceLock::new();
    static K_TITLE: OnceLock<StaticCf> = OnceLock::new();
    static K_WINDOWS: OnceLock<StaticCf> = OnceLock::new();
    static K_FOCUSED_WINDOW: OnceLock<StaticCf> = OnceLock::new();
    static K_MAIN_WINDOW: OnceLock<StaticCf> = OnceLock::new();
    static K_FOCUSED_UI: OnceLock<StaticCf> = OnceLock::new();
    static K_FOCUSED_APP: OnceLock<StaticCf> = OnceLock::new();
    static K_VALUE: OnceLock<StaticCf> = OnceLock::new();
    static K_URL: OnceLock<StaticCf> = OnceLock::new();
    match name {
        "AXRole" => Some(static_cf(&K_ROLE, "AXRole")),
        "AXChildren" => Some(static_cf(&K_CHILDREN, "AXChildren")),
        "AXVisibleRows" => Some(static_cf(&K_VISIBLE_ROWS, "AXVisibleRows")),
        "AXVisibleChildren" => Some(static_cf(&K_VISIBLE_CHILDREN, "AXVisibleChildren")),
        "AXSelected" => Some(static_cf(&K_SELECTED, "AXSelected")),
        "AXHidden" => Some(static_cf(&K_HIDDEN, "AXHidden")),
        "AXParent" => Some(static_cf(&K_PARENT, "AXParent")),
        "AXPosition" => Some(static_cf(&K_POSITION, "AXPosition")),
        "AXSize" => Some(static_cf(&K_SIZE, "AXSize")),
        "AXTitle" => Some(static_cf(&K_TITLE, "AXTitle")),
        "AXWindows" => Some(static_cf(&K_WINDOWS, "AXWindows")),
        "AXFocusedWindow" => Some(static_cf(&K_FOCUSED_WINDOW, "AXFocusedWindow")),
        "AXMainWindow" => Some(static_cf(&K_MAIN_WINDOW, "AXMainWindow")),
        "AXFocusedUIElement" => Some(static_cf(&K_FOCUSED_UI, "AXFocusedUIElement")),
        "AXFocusedApplication" => Some(static_cf(&K_FOCUSED_APP, "AXFocusedApplication")),
        "AXValue" => Some(static_cf(&K_VALUE, "AXValue")),
        "AXURL" => Some(static_cf(&K_URL, "AXURL")),
        _ => None,
    }
}

const WALK_ATTRS: &[&str] = &[
    "AXRole",
    "AXSubrole",
    "AXRoleDescription",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXPosition",
    "AXSize",
    "AXEnabled",
    "AXFocused",
    "AXPlaceholderValue",
    "AXSelected",
    "AXHidden",
    "AXChildren",
];
const WALK_ATTR_COUNT: usize = 14;
const WALK_ATTR_COUNT_LEAF: usize = 13;
const A_ROLE: usize = 0;
const A_SUBROLE: usize = 1;
const A_ROLEDESC: usize = 2;
const A_TITLE: usize = 3;
const A_DESC: usize = 4;
const A_VALUE: usize = 5;
const A_POS: usize = 6;
const A_SIZE: usize = 7;
const A_ENABLED: usize = 8;
const A_FOCUSED: usize = 9;
const A_PLACEHOLDER: usize = 10;
const A_SELECTED: usize = 11;
const A_HIDDEN: usize = 12;
const A_CHILDREN: usize = 13;

fn walk_attrs() -> CFArrayRef {
    static A: OnceLock<Attrs> = OnceLock::new();
    A.get_or_init(|| {
        let v: Vec<Cf> = WALK_ATTRS.iter().map(|s| cfstr(s)).collect();
        let raw: Vec<CFTypeRef> = v.iter().map(|c| c.get()).collect();
        let arr = cfarray(&raw);
        Attrs(v, arr)
    })
    .1
    .get()
}

fn walk_attrs_no_children() -> CFArrayRef {
    static A: OnceLock<Attrs> = OnceLock::new();
    A.get_or_init(|| {
        let v: Vec<Cf> = WALK_ATTRS[..WALK_ATTR_COUNT_LEAF].iter().map(|s| cfstr(s)).collect();
        let raw: Vec<CFTypeRef> = v.iter().map(|c| c.get()).collect();
        let arr = cfarray(&raw);
        Attrs(v, arr)
    })
    .1
    .get()
}

fn find_role_attrs() -> CFArrayRef {
    static A: OnceLock<Attrs> = OnceLock::new();
    A.get_or_init(|| {
        let names = ["AXRole", "AXChildren"];
        let v: Vec<Cf> = names.iter().map(|s| cfstr(s)).collect();
        let raw: Vec<CFTypeRef> = v.iter().map(|c| c.get()).collect();
        let arr = cfarray(&raw);
        Attrs(v, arr)
    })
    .1
    .get()
}

impl El {
    /// Takes ownership of a +1 reference.
    pub fn owned(r: AXUIElementRef) -> Option<El> {
        if r.is_null() {
            None
        } else {
            Some(El(r))
        }
    }
    /// Retains a borrowed reference.
    #[inline]
    pub unsafe fn retained(r: CFTypeRef) -> Option<El> {
        if is_type(r, ax_ui_element_type_id()) {
            Some(El(CFRetain(r)))
        } else {
            None
        }
    }
    pub fn system() -> El {
        unsafe { El(AXUIElementCreateSystemWide()) }
    }
    pub fn app(pid: i32) -> El {
        unsafe {
            let e = El(AXUIElementCreateApplication(pid));
            AXUIElementSetMessagingTimeout(e.0, 1.5);
            e
        }
    }
    pub fn attr(&self, name: &str) -> Option<Cf> {
        let mut out: CFTypeRef = std::ptr::null();
        let r = if let Some(key) = cached_attr_key(name) {
            unsafe { AXUIElementCopyAttributeValue(self.0, key, &mut out) }
        } else {
            let k = cfstr(name);
            unsafe { AXUIElementCopyAttributeValue(self.0, k.get(), &mut out) }
        };
        if r == kAXErrorSuccess && !out.is_null() {
            Some(Cf(out))
        } else {
            None
        }
    }
    pub fn str_attr(&self, name: &str) -> Option<String> {
        self.attr(name).and_then(|v| unsafe { to_string(v.get()) })
    }
    pub fn bool_attr(&self, name: &str) -> Option<bool> {
        self.attr(name).and_then(|v| unsafe { to_bool(v.get()) })
    }
    pub fn f64_attr(&self, name: &str) -> Option<f64> {
        self.attr(name).and_then(|v| unsafe { to_f64(v.get()) })
    }
    pub fn el_attr(&self, name: &str) -> Option<El> {
        self.attr(name).and_then(|v| unsafe { El::retained(v.get()) })
    }
    pub fn els_attr(&self, name: &str) -> Vec<El> {
        match self.attr(name) {
            Some(v) => unsafe {
                let arr = v.get();
                if !is_type(arr, cf_array_type_id()) {
                    return vec![];
                }
                let n = CFArrayGetCount(arr);
                if n <= 0 {
                    return vec![];
                }
                let mut out = Vec::with_capacity(n as usize);
                for i in 0..n {
                    if let Some(el) = El::retained(CFArrayGetValueAtIndex(arr, i)) {
                        out.push(el);
                    }
                }
                out
            },
            None => vec![],
        }
    }
    pub fn role(&self) -> String {
        self.str_attr("AXRole").unwrap_or_default()
    }
    pub fn frame(&self) -> Option<Rect> {
        let p = self.attr("AXPosition").and_then(|v| unsafe { ax_point(v.get()) })?;
        let s = self.attr("AXSize").and_then(|v| unsafe { ax_size(v.get()) })?;
        Some(Rect::from_cg(CGRect { origin: p, size: s }))
    }
    pub fn actions(&self) -> Vec<String> {
        let mut out: CFArrayRef = std::ptr::null();
        let r = unsafe { AXUIElementCopyActionNames(self.0, &mut out) };
        if r != kAXErrorSuccess || out.is_null() {
            return vec![];
        }
        let a = Cf(out);
        unsafe { array_items(a.get()).into_iter().filter_map(|x| to_string(x)).collect() }
    }
    pub fn perform(&self, action: &str) -> Result<(), String> {
        crate::pilot::availability::require_desktop()?;
        let k = cfstr(action);
        let began = Instant::now();
        let r = unsafe { AXUIElementPerformAction(self.0, k.get()) };
        if taken(r, began.elapsed()) {
            Ok(())
        } else {
            Err(format!("{action} failed (AXError {r})"))
        }
    }
    pub fn set(&self, attr: &str, v: CFTypeRef) -> Result<(), String> {
        crate::pilot::availability::require_desktop()?;
        let k = cfstr(attr);
        let r = unsafe { AXUIElementSetAttributeValue(self.0, k.get(), v) };
        if r == kAXErrorSuccess {
            Ok(())
        } else {
            Err(format!("setting {attr} failed (AXError {r})"))
        }
    }
    pub fn set_bool(&self, attr: &str, b: bool) -> Result<(), String> {
        self.set(attr, unsafe { if b { kCFBooleanTrue } else { kCFBooleanFalse } })
    }
    pub fn set_str(&self, attr: &str, s: &str) -> Result<(), String> {
        let v = cfstr(s);
        self.set(attr, v.get())
    }
    pub fn set_point(&self, attr: &str, x: f64, y: f64) -> Result<(), String> {
        let p = CGPoint { x, y };
        let v = Cf(unsafe { AXValueCreate(kAXValueCGPointType, &p as *const _ as *const _) });
        self.set(attr, v.get())
    }
    pub fn set_size(&self, attr: &str, w: f64, h: f64) -> Result<(), String> {
        let p = CGSize { width: w, height: h };
        let v = Cf(unsafe { AXValueCreate(kAXValueCGSizeType, &p as *const _ as *const _) });
        self.set(attr, v.get())
    }
    pub fn settable(&self, attr: &str) -> bool {
        let k = cfstr(attr);
        let mut b: Boolean = 0;
        let r = unsafe { AXUIElementIsAttributeSettable(self.0, k.get(), &mut b) };
        r == kAXErrorSuccess && b != 0
    }
    pub fn pid(&self) -> i32 {
        let mut p = 0;
        unsafe { AXUIElementGetPid(self.0, &mut p) };
        p
    }
    /// Batch-fetches (title, fullscreen, minimized, frame) in a single AX IPC round-trip.
    pub fn window_meta(&self) -> (String, bool, bool, Option<Rect>) {
        static WIN_ATTRS: OnceLock<Attrs> = OnceLock::new();
        let attrs = WIN_ATTRS.get_or_init(|| {
            let names = ["AXTitle", "AXFullScreen", "AXMinimized", "AXPosition", "AXSize"];
            let v: Vec<Cf> = names.iter().map(|s| cfstr(s)).collect();
            let raw: Vec<CFTypeRef> = v.iter().map(|c| c.get()).collect();
            let arr = cfarray(&raw);
            Attrs(v, arr)
        });
        let mut out: CFArrayRef = std::ptr::null();
        let r = unsafe { AXUIElementCopyMultipleAttributeValues(self.0, attrs.1.get(), 0, &mut out) };
        if r != kAXErrorSuccess || out.is_null() {
            let title = self.str_attr("AXTitle").unwrap_or_default();
            let full = self.bool_attr("AXFullScreen").unwrap_or(false);
            let min = self.bool_attr("AXMinimized").unwrap_or(false);
            let frame = if min { self.frame() } else { None };
            return (title, full, min, frame);
        }
        let a = Cf(out);
        let mut items: [CFTypeRef; 5] = [std::ptr::null(); 5];
        let count = unsafe {
            if is_type(a.get(), cf_array_type_id()) {
                let n = CFArrayGetCount(a.get()).clamp(0, 5);
                if n > 0 {
                    CFArrayGetValues(a.get(), CFRange { location: 0, length: n }, items.as_mut_ptr());
                }
                n as usize
            } else {
                0
            }
        };
        let title = if count > 0 { unsafe { to_string(items[0]) }.unwrap_or_default() } else { String::new() };
        let full = if count > 1 { unsafe { to_bool(items[1]) }.unwrap_or(false) } else { false };
        let min = if count > 2 { unsafe { to_bool(items[2]) }.unwrap_or(false) } else { false };
        let frame = if count >= 5 {
            unsafe {
                match (ax_point(items[3]), ax_size(items[4])) {
                    (Some(pt), Some(sz)) => Some(Rect::from_cg(CGRect { origin: pt, size: sz })),
                    _ => None,
                }
            }
        } else {
            None
        };
        (title, full, min, frame)
    }
    pub fn window_id(&self) -> Option<u32> {
        let mut id = 0u32;
        let r = unsafe { _AXUIElementGetWindow(self.0, &mut id) };
        if r == kAXErrorSuccess && id != 0 {
            // Always the number of the window a person sees.
            Some(super::sys::seen_window(id))
        } else {
            None
        }
    }
    pub fn parent(&self) -> Option<El> {
        self.el_attr("AXParent")
    }
    /// Several attributes in one call; `None` for the ones it does not have.
    pub fn read_all<const N: usize>(&self, names: [&str; N]) -> [Option<Cf>; N] {
        let keys: Vec<Cf> = names.iter().map(|s| cfstr(s)).collect();
        let list = cfarray(&keys.iter().map(Cf::get).collect::<Vec<_>>());
        let mut out: CFArrayRef = std::ptr::null();
        let r = unsafe { AXUIElementCopyMultipleAttributeValues(self.0, list.get(), 0, &mut out) };
        if r != kAXErrorSuccess || out.is_null() {
            return std::array::from_fn(|i| self.attr(names[i]));
        }
        let got = Cf(out);
        let items = unsafe { array_items(got.get()) };
        // A missing attribute comes back as an AXValue holding the error, which no reader accepts.
        std::array::from_fn(|i| items.get(i).filter(|v| !v.is_null()).map(|v| unsafe { Cf(CFRetain(*v)) }))
    }
    /// The controls under this web element, in page order, off screen ones too.
    pub fn controls(&self, limit: usize) -> Vec<El> {
        let keys = ["AXSearchKey", "AXDirection", "AXResultsLimit", "AXImmediateDescendantsOnly"].map(cfstr);
        let (key, ahead, limit) = (cfstr("AXControlSearchKey"), cfstr("AXDirectionNext"), cfnum(limit as f64));
        let mut out: CFTypeRef = std::ptr::null();
        unsafe {
            let names = keys.each_ref().map(Cf::get);
            let values = [key.get(), ahead.get(), limit.get(), kCFBooleanFalse];
            let search = Cf(CFDictionaryCreate(
                std::ptr::null(),
                names.as_ptr(),
                values.as_ptr(),
                4,
                kCFTypeDictionaryKeyCallBacks.as_ptr() as *const _,
                kCFTypeDictionaryValueCallBacks.as_ptr() as *const _,
            ));
            let r = AXUIElementCopyParameterizedAttributeValue(self.0, cfstr("AXUIElementsForSearchPredicate").get(), search.get(), &mut out);
            if r != kAXErrorSuccess || out.is_null() {
                return vec![];
            }
            let got = Cf(out);
            if !is_type(got.get(), cf_array_type_id()) {
                return vec![];
            }
            array_items(got.get()).into_iter().filter_map(|x| El::retained(x)).collect()
        }
    }
    pub fn same(&self, o: &El) -> bool {
        unsafe { CFEqual(self.0, o.0) != 0 }
    }
}

#[inline]
pub unsafe fn ax_point(v: CFTypeRef) -> Option<CGPoint> {
    if !is_type(v, ax_value_type_id()) || AXValueGetType(v) != kAXValueCGPointType {
        return None;
    }
    let mut p = CGPoint::default();
    if AXValueGetValue(v, kAXValueCGPointType, &mut p as *mut _ as *mut _) != 0 {
        Some(p)
    } else {
        None
    }
}

#[inline]
pub unsafe fn ax_size(v: CFTypeRef) -> Option<CGSize> {
    if !is_type(v, ax_value_type_id()) || AXValueGetType(v) != kAXValueCGSizeType {
        return None;
    }
    let mut p = CGSize::default();
    if AXValueGetValue(v, kAXValueCGSizeType, &mut p as *mut _ as *mut _) != 0 {
        Some(p)
    } else {
        None
    }
}

/// Element at a global point (topmost window there).
pub fn element_at(x: i32, y: i32) -> Result<El, String> {
    let sys = El::system();
    let mut out: AXUIElementRef = std::ptr::null();
    let r = unsafe { AXUIElementCopyElementAtPosition(sys.0, x as f32, y as f32, &mut out) };
    if r == kAXErrorAPIDisabled {
        return Err(permission_hint());
    }
    if r != kAXErrorSuccess {
        return Err(format!("no accessible element at ({x},{y}) (AXError {r})"));
    }
    El::owned(out).ok_or_else(|| format!("no accessible element at ({x},{y})"))
}

pub fn set_global_timeout() {
    unsafe {
        let s = AXUIElementCreateSystemWide();
        AXUIElementSetMessagingTimeout(s, 1.5);
        CFRelease(s);
    }
}

// ------------------------------------------------------------------ tree

#[derive(Clone)]
pub struct Node {
    pub kind: String,
    pub role: String,
    pub name: String,
    pub rect: Rect,
    pub center: (i32, i32),
    pub action: Option<&'static str>,
    pub value: Option<String>,
    pub focused: bool,
    pub text_only: bool,
    pub label: Option<usize>,
    pub el: Option<El>,
    pub children: Vec<Node>,
}

impl Node {
    /// Folding a label into the control around it must not lose what the label reads.
    fn take_reading(&mut self, label: &mut Node) {
        self.value = self.value.take().or_else(|| label.value.take());
    }

    /// Nothing under here is text or holds a value: what it shows is only drawn.
    fn wordless(&self) -> bool {
        self.value.is_none() && self.role != "AXStaticText" && self.children.iter().all(Node::wordless)
    }

    /// Changes when anything under here says something else, comes or goes, or stops being usable.
    fn fingerprint(&self) -> u64 {
        fn add(node: &Node, into: &mut std::collections::hash_map::DefaultHasher) {
            use std::hash::Hash;
            (&node.role, &node.name, &node.value, node.action, node.children.len()).hash(into);
            node.children.iter().for_each(|child| add(child, into));
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        add(self, &mut hasher);
        std::hash::Hasher::finish(&hasher)
    }

    pub fn container(kind: &str, name: &str, rect: Rect) -> Node {
        Node {
            kind: kind.into(),
            role: String::new(),
            name: name.into(),
            rect,
            center: rect.center(),
            action: None,
            value: None,
            focused: false,
            text_only: false,
            label: None,
            el: None,
            children: vec![],
        }
    }
}

pub struct Walk {
    pub clip: Rect,
    pub dom: bool,
    pub max_depth: usize,
    pub deadline: Instant,
    pub visited: usize,
    pub max_visit: usize,
    pub truncated: bool,
}

impl Walk {
    pub fn new(clip: Rect, dom: bool, secs: f64) -> Walk {
        Walk {
            clip,
            dom,
            max_depth: if dom { 120 } else { 60 },
            deadline: Instant::now() + std::time::Duration::from_secs_f64(secs),
            visited: 0,
            max_visit: if dom { 8000 } else { 5000 },
            truncated: false,
        }
    }
    #[inline]
    fn exhausted(&mut self) -> bool {
        if self.visited >= self.max_visit || ((self.visited & 0xF) == 0 && Instant::now() >= self.deadline) {
            self.truncated = true;
            true
        } else {
            false
        }
    }
}

const SKIP_ROLES: &[&str] = &["AXScrollBar", "AXSplitter", "AXGrowArea", "AXValueIndicator", "AXRuler", "AXRulerMarker", "AXUnknown"];

/// Result of attempting to retrieve `AXChildren` inside the single batched
/// `AXUIElementCopyMultipleAttributeValues` IPC call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchChildren {
    /// `AXChildren` was not requested in the batch (e.g., at `max_depth` or root entry).
    NotRequested,
    /// Batch returned a valid `CFArrayRef` (including empty 0-element arrays).
    Array(CFArrayRef),
    /// Batch explicitly reported `kAXErrorAttributeUnsupported` or `kAXErrorNoValue`.
    Unsupported,
    /// Batch omitted or returned an unexpected error for `AXChildren`; fall back to single-attribute IPC.
    FallbackNeeded,
}

/// Stack-allocated attribute values from a single `AXUIElementCopyMultipleAttributeValues` call.
/// Zero heap allocations per node; `_backing` owns the underlying `CFArray`.
struct Vals {
    slots: [CFTypeRef; WALK_ATTR_COUNT],
    children: BatchChildren,
    _backing: Cf,
}

fn fetch(el: &El, with_children: bool) -> Option<Vals> {
    let mut out: CFArrayRef = std::ptr::null();
    let attrs = if with_children { walk_attrs() } else { walk_attrs_no_children() };
    let r = unsafe { AXUIElementCopyMultipleAttributeValues(el.0, attrs, 0, &mut out) };
    if r != kAXErrorSuccess || out.is_null() {
        return None;
    }
    let a = Cf(out);
    let mut slots: [CFTypeRef; WALK_ATTR_COUNT] = [std::ptr::null(); WALK_ATTR_COUNT];
    let ax_val_ty = ax_value_type_id();
    let count = unsafe {
        if !is_type(a.get(), cf_array_type_id()) {
            return None;
        }
        let n = CFArrayGetCount(a.get()).clamp(0, WALK_ATTR_COUNT as CFIndex);
        if n > 0 {
            CFArrayGetValues(a.get(), CFRange { location: 0, length: n }, slots.as_mut_ptr());
        }
        n as usize
    };
    let scalar_end = count.min(WALK_ATTR_COUNT_LEAF);
    for slot in &mut slots[..scalar_end] {
        let v = *slot;
        if unsafe { is_type(v, ax_val_ty) && AXValueGetType(v) == kAXValueAXErrorType } {
            *slot = std::ptr::null();
        }
    }
    let children = if !with_children {
        BatchChildren::NotRequested
    } else if count <= A_CHILDREN {
        BatchChildren::FallbackNeeded
    } else {
        batch_children(slots[A_CHILDREN])
    };
    Some(Vals { slots, children, _backing: a })
}
fn batch_children(v:CFTypeRef)->BatchChildren {
    let ax_val_ty = ax_value_type_id();
    if unsafe { is_type(v, cf_array_type_id()) } {
        BatchChildren::Array(v)
    } else if unsafe { is_type(v, ax_val_ty) && AXValueGetType(v) == kAXValueAXErrorType } {
        let mut err: AXError = 0;
        let ok = unsafe { AXValueGetValue(v, kAXValueAXErrorType, &mut err as *mut _ as *mut _) != 0 };
        if ok && (err == kAXErrorAttributeUnsupported || err == kAXErrorNoValue) {
            BatchChildren::Unsupported
        } else {
            BatchChildren::FallbackNeeded
        }
    } else {
        BatchChildren::FallbackNeeded
    }
}

impl Vals {
    #[inline]
    fn b(&self, i: usize) -> Option<bool> {
        unsafe { to_bool(self.slots[i]) }
    }
    #[inline]
    fn raw(&self, i: usize) -> CFTypeRef {
        self.slots[i]
    }
    #[inline]
    fn rect(&self) -> Option<Rect> {
        let p = unsafe { ax_point(self.slots[A_POS]) }?;
        let s = unsafe { ax_size(self.slots[A_SIZE]) }?;
        Some(Rect::from_cg(CGRect { origin: p, size: s }))
    }
    #[inline]
    fn known_empty_children(&self) -> bool {
        match self.children {
            BatchChildren::Array(arr) => unsafe { CFArrayGetCount(arr) <= 0 },
            BatchChildren::Unsupported => true,
            BatchChildren::NotRequested | BatchChildren::FallbackNeeded => false,
        }
    }
    #[inline]
    fn has_non_empty_text(&self, i: usize) -> bool {
        unsafe { with_cf_str(self.slots[i], |s| s.bytes().any(|b| !b.is_ascii_whitespace()) || !s.trim().is_empty()).unwrap_or(false) }
    }
    #[inline]
    fn clean_text(&self, i: usize) -> String {
        unsafe {
            with_cf_str(self.slots[i], |s| {
                if s.trim().is_empty() {
                    String::new()
                } else {
                    clean_name(s)
                }
            })
            .unwrap_or_default()
        }
    }
}

fn kind_of(role: &str, subrole: &str, desc: &str) -> String {
    if !desc.is_empty() {
        return desc.to_string();
    }
    let r = if !subrole.is_empty() && subrole != "AXUnknown" { subrole } else { role };
    r.trim_start_matches("AX").to_lowercase()
}

fn action_for(role: &str, subrole: &str, editable_value: bool) -> Option<&'static str> {
    match role {
        "AXTextField" | "AXTextArea" | "AXSearchField" => Some("type"),
        "AXComboBox" => Some(if editable_value { "type" } else { "select" }),
        "AXCheckBox" | "AXSwitch" | "AXToggle" => Some("toggle"),
        "AXRadioButton" | "AXTab" | "AXRow" | "AXOutlineRow" => Some("select"),
        "AXPopUpButton" => Some("select"),
        "AXButton" | "AXMenuButton" | "AXLink" | "AXMenuItem" | "AXMenuBarItem" | "AXMenuExtra" | "AXDockItem" | "AXDisclosureTriangle" | "AXColorWell" => {
            Some("click")
        }
        "AXSlider" | "AXStepper" | "AXIncrementor" | "AXLevelIndicator" => Some("adjust"),
        _ => match subrole {
            "AXSwitch" | "AXToggle" => Some("toggle"),
            "AXTabButton" => Some("select"),
            _ => None,
        },
    }
}

/// Early-pruning predicate for invisible, hidden, zero-size, or offscreen nodes.
#[inline]
pub fn should_prune_subtree(role: &str, hidden: bool, raw_rect: Rect, clip: Rect) -> bool {
    if SKIP_ROLES.contains(&role) || hidden {
        return true;
    }
    if role == "AXMenuBar" {
        return false;
    }
    raw_rect.empty() || raw_rect.intersect(&clip).empty()
}

/// A browser reports something scrolled out of a list as a one point sliver
/// stuck to that list's edge. Only an edge of something as large as a viewport
/// counts, so a tiny hidden checkbox inside its own label stays.
pub fn scrolled_away(r: Rect, holder: Rect) -> bool {
    const VIEWPORT: i32 = 120;
    holder.w() >= VIEWPORT
        && holder.h() >= VIEWPORT
        && ((r.h() <= 1 && (r.top <= holder.top || r.bottom >= holder.bottom))
            || (r.w() <= 1 && (r.left <= holder.left || r.right >= holder.right)))
}

/// Fast-path pruning for empty layout-only `AXGroup`/`AXScrollArea` wrappers that have
/// no title, no description, no interactive subrole, and zero children.
#[inline]
pub fn is_empty_layout_wrapper(role: &str, subrole: &str, has_title_or_desc: bool, known_empty_children: bool) -> bool {
    if !known_empty_children || has_title_or_desc {
        return false;
    }
    match role {
        "AXGroup" => !matches!(subrole, "AXSwitch" | "AXToggle" | "AXTabButton"),
        "AXScrollArea" => true,
        _ => false,
    }
}

/// True for guaranteed leaf roles whose AX subtree never carries interactive descendants,
/// avoiding a redundant `AXChildren` IPC round-trip per leaf element.
#[inline]
pub fn is_leaf_role(role: &str, has_name: bool) -> bool {
    match role {
        "AXStaticText"
        | "AXImage"
        | "AXSlider"
        | "AXProgressIndicator"
        | "AXSwitch"
        | "AXDisclosureTriangle"
        | "AXColorWell"
        | "AXLevelIndicator"
        | "AXBusyIndicator"
        | "AXRelevanceIndicator" => true,
        "AXCheckBox" | "AXRadioButton" => has_name,
        _ => false,
    }
}

/// Reusable scratch buffers shared across siblings and recursion levels during a single tree walk.
struct WalkScratch {
    /// DFS element stack: children are pushed in reverse order so `.pop()` visits front-to-back
    /// with zero per-node `Vec<El>` allocations and zero extra `CFRetain` calls.
    el_stack: Vec<El>,
}

impl WalkScratch {
    fn new() -> Self {
        Self { el_stack: Vec::with_capacity(64) }
    }
}

/// Outcome of zero-alloc inspection of a fetched AX element.
enum NodeBuild {
    /// Element is hidden, offscreen, skipped, or an empty layout-only wrapper.
    Pruned,
    /// Unnamed non-interactive `AXGroup` with children: hoist its children directly into `parent`
    /// without allocating an intermediate `Node` or `Vec<Node>`.
    HoistGroup,
    /// Materialized `Node` to walk and attach.
    Node(Node),
}

/// A browser lists a dropdown's options twice: the menu on screen, and the
/// page's own copy, which carries each name only as a value. Pressing the copy
/// changes the dropdown and leaves the menu open, so only the menu is offered.
fn page_copy_of_option(el: &El) -> bool {
    el.el_attr("AXParent")
        .and_then(|menu| menu.el_attr("AXParent"))
        .is_some_and(|owner| owner.role() == "AXPopUpButton")
}

fn build_node(el: &El, v: &Vals, w: &Walk, parent_has_action: bool, holder: Rect) -> NodeBuild {
    // Check hidden and geometry BEFORE touching any CFString.
    let hidden = v.b(A_HIDDEN).unwrap_or(false);
    if hidden {
        return NodeBuild::Pruned;
    }
    let raw_rect = v.rect().unwrap_or_default();
    if scrolled_away(raw_rect, holder) {
        return NodeBuild::Pruned;
    }
    let known_empty = v.known_empty_children();
    unsafe {
        with_cf_str(v.raw(A_ROLE), |role| {
            if should_prune_subtree(role, false, raw_rect, w.clip) {
                return NodeBuild::Pruned;
            }
            let has_title_or_desc = v.has_non_empty_text(A_TITLE) || v.has_non_empty_text(A_DESC);
            let subrole_fn = |subrole: &str| {
                if is_empty_layout_wrapper(role, subrole, has_title_or_desc, known_empty) {
                    return NodeBuild::Pruned;
                }
                if matches!(role, "AXGroup" | "AXGenericElement")
                    && !has_title_or_desc
                    && !parent_has_action
                    && !matches!(subrole, "AXSwitch" | "AXToggle" | "AXTabButton")
                {
                    return NodeBuild::HoistGroup;
                }
                let rect = raw_rect.intersect(&w.clip);
                let mut name = if has_title_or_desc {
                    let t = v.clean_text(A_TITLE);
                    if !t.is_empty() { t } else { v.clean_text(A_DESC) }
                } else {
                    String::new()
                };
                let value_raw = v.raw(A_VALUE);
                if role == "AXMenuItem" && name.is_empty() && to_string(value_raw).is_some_and(|s| !s.trim().is_empty()) && page_copy_of_option(el) {
                    return NodeBuild::Pruned;
                }
                let secure = subrole == "AXSecureTextField";
                let is_text_role = matches!(role, "AXStaticText" | "AXHeading");
                // A readout can carry a label ("Edit field", "Balance") and keep what it says in its value.
                let readout = role == "AXStaticText";
                let needs_value_str = readout
                    || (name.is_empty() && is_text_role)
                    || role == "AXComboBox"
                    || (!secure
                        && matches!(
                            role,
                            "AXTextField"
                                | "AXTextArea"
                                | "AXSearchField"
                                | "AXPopUpButton"
                                | "AXMenuButton"
                                | "AXDateField"
                                | "AXTimeField"
                        ));
                let value_str = if needs_value_str { to_string(value_raw) } else { None };
                if name.is_empty() && is_text_role {
                    if let Some(ref vs) = value_str {
                        if !vs.trim().is_empty() {
                            name = clean_name(vs);
                        }
                    }
                }
                if name.is_empty() && matches!(role, "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") {
                    name = v.clean_text(A_PLACEHOLDER);
                }
                let enabled = v.b(A_ENABLED).unwrap_or(true);
                let visible = !rect.empty();
                let mut action = if enabled && visible { action_for(role, subrole, value_str.is_some()) } else { None };
                if role == "AXScrollArea" || (role == "AXWebArea" && visible) {
                    action = Some("scroll");
                }
                if subrole == "AXSeparatorDockItem" {
                    action = None;
                }
                if role == "AXRow" && v.b(A_SELECTED).is_none() {
                    action = None;
                }
                // An icon view's files are images that can be picked.
                if action.is_none() && enabled && visible && !w.dom && role == "AXImage" && !name.is_empty() && v.b(A_SELECTED).is_some() {
                    action = Some("select");
                }
                let value = match role {
                    "AXCheckBox" | "AXSwitch" | "AXToggle" | "AXRadioButton" => to_f64(value_raw).map(|d| {
                        match d as i64 {
                            0 => "off",
                            1 => "on",
                            _ => "mixed",
                        }
                        .to_string()
                    }),
                    "AXSlider" | "AXStepper" | "AXIncrementor" | "AXLevelIndicator" | "AXProgressIndicator" => to_f64(value_raw).map(|d| format!("{d}")),
                    "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXPopUpButton" | "AXMenuButton" | "AXDateField" | "AXTimeField" if !secure => {
                        value_str.filter(|s| !s.trim().is_empty() && clean_name(s) != name).map(|s| crate::util::field_value(&s, clean_name(&s)))
                    }
                    "AXStaticText" => value_str.filter(|s| !s.trim().is_empty() && clean_name(s) != name).map(|s| crate::util::field_value(&s, clean_name(&s))),
                    _ => None,
                };
                let text_only = action.is_none() && visible && !name.is_empty() && (is_text_role || (w.dom && role == "AXImage"));
                let kind = with_cf_str(v.raw(A_ROLEDESC), |desc| kind_of(role, subrole, desc))
                    .unwrap_or_else(|| kind_of(role, subrole, ""));
                NodeBuild::Node(Node {
                    kind,
                    role: role.to_owned(),
                    name,
                    rect,
                    center: rect.center(),
                    action,
                    value,
                    focused: v.b(A_FOCUSED).unwrap_or(false),
                    text_only,
                    label: None,
                    el: if action.is_some() { Some(el.clone()) } else { None },
                    children: vec![],
                })
            };
            with_cf_str(v.raw(A_SUBROLE), subrole_fn).unwrap_or_else(|| subrole_fn(""))
        })
        .unwrap_or(NodeBuild::Pruned)
    }
}

/// Pushes retained `AXUIElementRef`s from `arr` onto `stack` in reverse order so `.pop()` visits front-to-back.
#[inline]
unsafe fn push_cf_array_els_rev(arr: CFArrayRef, stack: &mut Vec<El>) -> usize {
    if !is_type(arr, cf_array_type_id()) {
        return 0;
    }
    let count = CFArrayGetCount(arr);
    if count <= 0 {
        return 0;
    }
    stack.reserve(count as usize);
    let before = stack.len();
    for i in (0..count).rev() {
        let item = CFArrayGetValueAtIndex(arr, i);
        if let Some(el) = El::retained(item) {
            stack.push(el);
        }
    }
    stack.len() - before
}

/// Pushes `el`'s children onto `stack` in reverse order, reusing `batch` from the single-IPC
/// `AXUIElementCopyMultipleAttributeValues` call whenever available and falling back cleanly if omitted.
fn push_children_rev(el: &El, role: &str, batch: BatchChildren, stack: &mut Vec<El>) -> usize {
    const SMALL_LIST_THRESHOLD: CFIndex = 24;
    if matches!(role, "AXTable" | "AXOutline") {
        if let BatchChildren::Array(arr) = batch {
            if unsafe { CFArrayGetCount(arr) } <= 0 {
                return 0;
            }
        }
        if let Some(v) = el.attr("AXVisibleRows") {
            let pushed = unsafe { push_cf_array_els_rev(v.get(), stack) };
            if pushed > 0 {
                return pushed;
            }
        }
    } else if matches!(role, "AXList" | "AXGrid") {
        let query_visible = match batch {
            BatchChildren::Array(arr) => (unsafe { CFArrayGetCount(arr) }) > SMALL_LIST_THRESHOLD,
            BatchChildren::Unsupported => return 0,
            BatchChildren::NotRequested | BatchChildren::FallbackNeeded => true,
        };
        if query_visible {
            if let Some(v) = el.attr("AXVisibleChildren") {
                let pushed = unsafe { push_cf_array_els_rev(v.get(), stack) };
                if pushed > 0 {
                    return pushed;
                }
            }
        }
    }
    match batch {
        BatchChildren::Array(arr) => unsafe { push_cf_array_els_rev(arr, stack) },
        BatchChildren::Unsupported => 0,
        BatchChildren::NotRequested | BatchChildren::FallbackNeeded => match el.attr("AXChildren") {
            Some(v) => unsafe { push_cf_array_els_rev(v.get(), stack) },
            None => 0,
        },
    }
}

fn has_action(n: &Node) -> bool {
    n.action.is_some() || n.children.iter().any(has_action)
}

/// Computes `(next_structural_depth, next_raw_depth)` for `walk_stacked_children`.
/// Unnamed wrapper groups (`hoisted == true`, common in deeply nested Electron/React
/// `AXWebArea` subtrees) pass through without burning `max_depth`, while `max_raw`
/// still enforces a hard cycle/stack bound.
pub(crate) fn next_walk_depth(
    depth: usize,
    raw_depth: usize,
    hoisted: bool,
    max_depth: usize,
) -> Option<(usize, usize)> {
    let max_raw = max_depth.saturating_add(96);
    if raw_depth >= max_raw {
        return None;
    }
    if hoisted {
        Some((depth, raw_depth + 1))
    } else if depth < max_depth {
        Some((depth + 1, raw_depth + 1))
    } else {
        None
    }
}

/// Walks `el`'s children into `parent`, collapsing unnamed structure (same rules as the Windows UIA walk).
pub fn walk_children(el: &El, parent: &mut Node, w: &mut Walk, depth: usize) {
    let mut scratch = WalkScratch::new();
    let start = scratch.el_stack.len();
    let pushed = push_children_rev(el, &parent.role, BatchChildren::NotRequested, &mut scratch.el_stack);
    if pushed > 0 {
        walk_stacked_children(parent, w, depth, 0, Rect::default(), start, &mut scratch);
    }
}

/// Processes children already pushed in reverse order onto `scratch.el_stack[start..]`.
fn walk_stacked_children(
    parent: &mut Node,
    w: &mut Walk,
    depth: usize,
    raw_depth: usize,
    holder: Rect,
    start: usize,
    scratch: &mut WalkScratch,
) {
    if depth > w.max_depth || raw_depth > w.max_depth.saturating_add(96) {
        scratch.el_stack.truncate(start);
        return;
    }
    let fetch_children_in_batch = depth < w.max_depth && parent.role != "AXMenuBar";
    while scratch.el_stack.len() > start {
        if w.exhausted() {
            scratch.el_stack.truncate(start);
            return;
        }
        let c = scratch.el_stack.pop().unwrap();
        w.visited += 1;
        let Some(v) = fetch(&c, fetch_children_in_batch) else { continue };
        let selected = v.b(A_SELECTED).unwrap_or(false);
        let frame = v.rect().unwrap_or_default();
        let built = build_node(&c, &v, w, parent.action.is_some(), holder);
        match built {
            NodeBuild::Pruned => continue,
            NodeBuild::HoistGroup => {
                if let Some((next_d, next_raw)) = next_walk_depth(depth, raw_depth, true, w.max_depth) {
                    let child_start = scratch.el_stack.len();
                    let pushed = push_children_rev(&c, "AXGroup", v.children, &mut scratch.el_stack);
                    drop(v);
                    if pushed > 0 {
                        walk_stacked_children(parent, w, next_d, next_raw, frame, child_start, scratch);
                    }
                }
                continue;
            }
            NodeBuild::Node(mut node) => {
                // Closed menus under menu bar items: only walk an open one (reusing batched AXChildren).
                if node.role == "AXMenuBarItem" {
                    if selected {
                        let mut menu_scratch = WalkScratch::new();
                        let m_start = menu_scratch.el_stack.len();
                        let pushed = push_children_rev(&c, "AXMenuBarItem", v.children, &mut menu_scratch.el_stack);
                        drop(v);
                        if pushed > 0 {
                            while menu_scratch.el_stack.len() > m_start {
                                let m = menu_scratch.el_stack.pop().unwrap();
                                let mut mw = Walk { clip: Rect::huge(), dom: false, max_depth: 3, deadline: w.deadline, visited: 0, max_visit: 400, truncated: false };
                                let mut mn = Node::container("menu", "", Rect::default());
                                mn.role = "AXMenu".into();
                                walk_children(&m, &mut mn, &mut mw, 0);
                                node.children.extend(mn.children);
                            }
                        }
                    } else {
                        drop(v);
                    }
                    parent.children.push(node);
                    continue;
                }
                if !is_leaf_role(&node.role, !node.name.is_empty()) {
                    if let Some((next_d, next_raw)) = next_walk_depth(depth, raw_depth, false, w.max_depth) {
                        let child_start = scratch.el_stack.len();
                        let pushed = push_children_rev(&c, &node.role, v.children, &mut scratch.el_stack);
                        drop(v);
                        if pushed > 0 {
                            walk_stacked_children(&mut node, w, next_d, next_raw, frame, child_start, scratch);
                        }
                    } else {
                        drop(v);
                    }
                } else {
                    drop(v);
                }
                let generic = matches!(node.role.as_str(), "AXGroup" | "AXScrollArea" | "AXWebArea" | "AXCell" | "AXRow" | "AXList" | "AXImage");
                if generic && node.action.is_some() && node.action != Some("scroll") && node.children.iter().any(has_action) {
                    node.action = None;
                    node.el = None;
                }
                let keep_self = node.action.is_some() || node.text_only;
                if !keep_self && node.children.is_empty() {
                    continue;
                }
                let dup_box = node.rect == parent.rect && (node.name.is_empty() || node.name == parent.name);
                if !keep_self && (node.name.is_empty() || dup_box || w.dom) {
                    parent.children.append(&mut node.children);
                    continue;
                }
                if keep_self && dup_box && parent.action.is_some() {
                    parent.take_reading(&mut node);
                    parent.children.append(&mut node.children);
                    continue;
                }
                if node.text_only && parent.action.is_some() && parent.name.contains(&node.name) {
                    parent.take_reading(&mut node);
                    continue;
                }
                // A button's own static-text label adds nothing.
                if node.action.is_some() && node.name.is_empty() && node.children.len() == 1 && node.children[0].text_only {
                    let mut label = node.children.remove(0);
                    node.take_reading(&mut label);
                    node.name = label.name;
                }
                parent.children.push(node);
            }
        }
    }
}

/// Full subtree for one window (or any element), with the element itself as the root node.
/// Pass `known_role` when the element's AXRole is already known (e.g. `"AXWindow"`) to save an IPC call.
pub fn tree_of_with_role(el: &El, kind: &str, title: &str, known_role: Option<&str>, w: &mut Walk) -> Node {
    let mut root = Node::container(kind, title, w.clip);
    root.role = match known_role {
        Some(r) => r.to_string(),
        None => el.role(),
    };
    walk_children(el, &mut root, w, 0);
    if known_role == Some("AXWindow") {
        if let Some(editor) = loose_editor(el) {
            let mut scratch = WalkScratch::new();
            scratch.el_stack.push(editor);
            walk_stacked_children(&mut root, w, 0, 0, Rect::default(), 0, &mut scratch);
        }
    }
    root
}

/// What a window says, to tell whether a click changed something away from where it landed.
/// The flag says there was no text or value to read at all, only controls.
/// `None` when the window is too big to read in the time a click can spare.
pub fn words_of(window: &El) -> Option<(u64, bool)> {
    let mut walk = Walk::new(Rect::huge(), false, 0.06);
    let tree = tree_of_with_role(window, "window", "", Some("AXWindow"), &mut walk);
    (!walk.truncated).then(|| (tree.fingerprint(), tree.wordless()))
}

/// An editor an app hangs on itself rather than on any window, as Finder does
/// while a file is being renamed. It belongs to the window it sits over.
fn loose_editor(window: &El) -> Option<El> {
    let focused = El::app(window.pid()).el_attr("AXFocusedUIElement")?;
    if !matches!(focused.role().as_str(), "AXTextField" | "AXTextArea") {
        return None;
    }
    if focused.parent().is_none_or(|p| p.role() != "AXApplication") {
        return None;
    }
    let (outer, inner) = window.frame().zip(focused.frame())?;
    outer.contains_rect(&inner).then_some(focused)
}

/// Full subtree for one window (or any element), with the element itself as the root node.
pub fn tree_of(el: &El, kind: &str, title: &str, w: &mut Walk) -> Node {
    tree_of_with_role(el, kind, title, None, w)
}

/// Traverses multiple window subtrees concurrently on scoped OS threads while preserving front-to-back order.
pub fn walk_windows_parallel<'a, T: Send + 'a, F>(items: Vec<T>, f: F) -> Vec<(Node, bool)>
where
    F: Fn(T) -> (Node, bool) + Sync,
{
    if items.len() <= 1 {
        return items.into_iter().map(f).collect();
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = items.into_iter().map(|item| s.spawn(|| f(item))).collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

/// The menus an app is showing: right-click menus, the one open from its menu bar, and
/// that one's open submenus. None of them belongs to a window.
pub fn open_menus(app: &El) -> Vec<El> {
    let child_menus = |el: &El| el.els_attr("AXChildren").into_iter().filter(|c| c.role() == "AXMenu");
    let mut out: Vec<El> = child_menus(app).collect();
    let mut holder = app.el_attr("AXMenuBar");
    // macOS marks the item whose menu is showing as selected, one level at a time.
    for _ in 0..3 {
        let Some(menu) = holder.and_then(|h| {
            let chosen = h.els_attr("AXChildren").into_iter().find(|i| i.bool_attr("AXSelected") == Some(true))?;
            child_menus(&chosen).next()
        }) else { break };
        out.push(menu.clone());
        holder = Some(menu);
    }
    out
}

/// Is every part of `r` under one of `over`?
pub fn covered(r: Rect, over: &[Rect]) -> bool {
    if r.empty() {
        return true;
    }
    let Some((first, rest)) = over.split_first() else { return false };
    let cut = r.intersect(first);
    if cut.empty() {
        return covered(r, rest);
    }
    // The four strips of `r` that `first` leaves showing.
    [
        Rect { left: r.left, top: r.top, right: r.right, bottom: cut.top },
        Rect { left: r.left, top: cut.bottom, right: r.right, bottom: r.bottom },
        Rect { left: r.left, top: cut.top, right: cut.left, bottom: cut.bottom },
        Rect { left: cut.right, top: cut.top, right: r.right, bottom: cut.bottom },
    ]
    .into_iter()
    .all(|strip| covered(strip, rest))
}

/// Leaves out what other windows hide completely, and counts the controls and text left out.
/// Call after `assign_labels`, so a hidden control still answers to its id and name.
pub fn drop_covered(n: &mut Node, over: &[Rect]) -> usize {
    let mut gone = 0;
    n.children.retain_mut(|c| {
        // Nothing over the window hides what is not showing in it anyway.
        if c.role == OFF_SCREEN {
            return true;
        }
        gone += drop_covered(c, over);
        let (x, y) = c.center;
        let at = if c.rect.w() > 0 && c.rect.h() > 0 { c.rect } else { Rect { left: x, top: y, right: x + 1, bottom: y + 1 } };
        if !c.children.is_empty() || !covered(at, over) {
            return true;
        }
        gone += usize::from(c.action.is_some() || c.text_only);
        false
    });
    gone
}

pub fn assign_labels(n: &mut Node, out: &mut Vec<Label>) {
    label_tree(n, out, false);
}

fn label_tree(n: &mut Node, out: &mut Vec<Label>, out_of_sight: bool) {
    let out_of_sight = out_of_sight || n.role == OFF_SCREEN;
    if n.action.is_some() {
        n.label = Some(out.len());
        let rect = if n.rect.w() > 0 && n.rect.h() > 0 {
            Some([n.rect.left, n.rect.top, n.rect.w(), n.rect.h()])
        } else {
            None
        };
        let (pt, standing) = if out_of_sight { (NOWHERE, Standing::Off) } else { (n.center, Standing::Listed) };
        out.push(Label { pt, rect, el: n.el.clone(), name: n.name.clone(), kind: n.kind.clone(), scope: 0, standing });
    }
    for c in n.children.iter_mut() {
        label_tree(c, out, out_of_sight);
    }
}

/// Scopes for what is not a window; a window's scope is its number.
pub const PAGE_SCOPE: u64 = 1 << 40;
pub const MENU_SCOPE: u64 = 1 << 41;
pub const BAR_SCOPE: u64 = 1 << 42;
pub const DOCK_SCOPE: u64 = 1 << 43;
/// Ids are not grown past this: the longest gone are handed out again.
const ID_ROOM: usize = 1000;
/// Where the id of a vanished element points: nowhere on any screen.
pub const NOWHERE: (i32, i32) = (-1_000_000, -1_000_000);

/// Gives each element on screen the id it had at the last read, so a click sent
/// along with other calls, before their replies were read, lands on what it named.
///
/// `scopes` says which window each branch of `tree` is, in order.
pub fn keep_ids(previous: &[Label], mut fresh: Vec<Label>, scopes: &[u64], read: u64, tree: &mut Node) -> Vec<Label> {
    fn place(n: &Node, scope: u64, fresh: &mut [Label]) {
        if let Some(l) = n.label.and_then(|i| fresh.get_mut(i)) {
            l.scope = scope;
        }
        for c in &n.children {
            place(c, scope, fresh);
        }
    }
    for (branch, &scope) in tree.children.iter().zip(scopes) {
        place(branch, scope, &mut fresh);
    }
    // Open menus are read every time, so one that is not there has closed.
    let looked: Vec<u64> = scopes.iter().copied().chain([MENU_SCOPE]).collect();
    // A table restored from disk names no elements, so nothing carries over.
    let carried = previous.iter().any(|l| l.known().el.is_some() || l.known().rect.is_some());
    let (table, ids) = crate::ids::keep(if carried { previous } else { &[] }, fresh, &looked, read, ID_ROOM);
    fn renumber(n: &mut Node, ids: &[usize]) {
        if let Some(&id) = n.label.and_then(|i| ids.get(i)) {
            n.label = Some(id);
        }
        for c in n.children.iter_mut() {
            renumber(c, ids);
        }
    }
    renumber(tree, &ids);
    table
}

/// What the latest read said of an id's element.
#[derive(Clone, Default)]
pub enum Standing {
    #[default]
    Listed,
    /// On the page but scrolled out of sight: it has no point until scrolled to.
    Off,
    /// Its window was not read, so it may well still be there.
    Elsewhere,
    /// Its window was read and it was not in it: when, and what it was. The
    /// rest of the entry is then empty.
    Gone(Box<(u64, Label)>),
}

impl Label {
    /// Its box on screen, to draw on. What is scrolled out of sight is brought back first.
    pub fn shown_rect(&self) -> Option<[i32; 4]> {
        if matches!(self.standing, Standing::Off) {
            let el = self.el.as_ref()?;
            bring_into_view(el)?;
            return el.frame().map(|r| [r.left, r.top, r.w(), r.h()]);
        }
        Some(self.rect.unwrap_or([self.pt.0 - 24, self.pt.1 - 14, 48, 28]))
    }

    /// What this id last stood for, whether or not that is still on screen.
    fn known(&self) -> &Label {
        match &self.standing {
            Standing::Gone(was) => &was.1,
            _ => self,
        }
    }
}

impl crate::ids::Element for Label {
    fn key(&self) -> u64 {
        let l = self.known();
        match &l.el {
            // An element keeps its hash for as long as it exists.
            Some(el) => unsafe { CFHash(el.0 as CFTypeRef) as u64 },
            None => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (&l.kind, &l.name, l.rect).hash(&mut h);
                h.finish()
            }
        }
    }

    fn same(&self, other: &Label) -> bool {
        let (a, b) = (self.known(), other);
        a.kind == b.kind
            && match (&a.el, &b.el) {
                (Some(x), Some(y)) => x.same(y),
                (None, None) => a.name == b.name && a.rect == b.rect,
                _ => false,
            }
    }

    fn scope(&self) -> u64 {
        self.known().scope
    }

    fn gone(&self) -> Option<u64> {
        match &self.standing {
            Standing::Gone(was) => Some(was.0),
            _ => None,
        }
    }

    fn leave(&mut self, read: u64) {
        let hole = Label { pt: NOWHERE, rect: None, el: None, name: String::new(), kind: String::new(), scope: 0, standing: Standing::Listed };
        let was = std::mem::replace(self, hole);
        self.standing = Standing::Gone(Box::new((read, was)));
    }

    fn pass_over(&mut self) {
        if !matches!(self.standing, Standing::Off) {
            self.standing = Standing::Elsewhere;
        }
    }
}

#[derive(Clone)]
pub struct Label {
    pub pt: (i32, i32),
    /// Real `AXFrame` bounding box `[left, top, width, height]` in logical screen points.
    pub rect: Option<[i32; 4]>,
    pub el: Option<El>,
    pub name: String,
    /// What the tree calls it ("close button"): the only words an unnamed control has.
    pub kind: String,
    /// The window, menu or Dock it was last read in.
    pub scope: u64,
    pub standing: Standing,
}

#[inline]
fn write_escaped_quotes(s: &str, out: &mut String) {
    if !s.contains('"') {
        out.push_str(s);
        return;
    }
    for ch in s.chars() {
        out.push(if ch == '"' { '\'' } else { ch });
    }
}

/// A button is for clicking and a field for typing: saying so on every line costs
/// tokens and tells nothing. An id already says the element can be acted on.
fn goes_without_saying(n: &Node, action: &str) -> bool {
    match n.role.as_str() {
        // Typed into or picked from: the role does not say which.
        "AXComboBox" => false,
        "AXScrollArea" | "AXWebArea" => action == "scroll",
        "" => action == "click" && matches!(n.kind.as_str(), "button" | "link"),
        role => action_for(role, "", false) == Some(action),
    }
}

/// The branch of a page that holds what is scrolled out of sight on it.
pub const OFF_SCREEN: &str = "OffScreen";
/// How many of those are named; the rest are only counted.
const OFF_LISTED: usize = 12;

fn write_off_screen(n: &Node, out: &mut String) {
    let _ = write!(out, "{} (Click or Type by id scrolls there):", n.kind);
    for (i, c) in n.children.iter().enumerate() {
        out.push_str(if i == 0 { " " } else { ", " });
        out.push_str(&c.kind);
        if !c.name.is_empty() {
            out.push_str(" \"");
            write_escaped_quotes(&c.name, out);
            out.push('"');
        }
        if let Some(l) = c.label {
            let _ = write!(out, " [id:{l}]");
        }
    }
    if !n.name.is_empty() {
        out.push_str(", ");
        out.push_str(&n.name);
    }
}

/// Adds under the first web page in `n` the controls scrolled above or below it,
/// found with the search a browser offers screen readers: one call however long
/// the page is, and no scrolling.
pub fn list_scrolled_out(n: &mut Node) -> bool {
    if n.role != "AXWebArea" {
        return n.children.iter_mut().any(list_scrolled_out);
    }
    let Some(web) = n.el.clone() else { return true };
    let view = web.parent().and_then(|p| p.frame()).map_or(n.rect, |p| p.intersect(&n.rect));
    let mut above = Vec::new();
    let mut below = Vec::new();
    for el in web.controls(200) {
        let [role, subrole, title, desc, placeholder, position, size] = el.read_all([
            "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXPlaceholderValue", "AXPosition", "AXSize",
        ]);
        let text = |v: &Option<Cf>| v.as_ref().and_then(|v| unsafe { to_string(v.get()) }).unwrap_or_default();
        let (Some(at), Some(big)) = (
            position.as_ref().and_then(|v| unsafe { ax_point(v.get()) }),
            size.as_ref().and_then(|v| unsafe { ax_size(v.get()) }),
        ) else {
            continue;
        };
        let rect = Rect::from_cg(CGRect { origin: at, size: big });
        // One point slivers are how a browser reports what an inner list has scrolled past.
        if rect.w() <= 1 || rect.h() <= 1 || view.empty() || !rect.intersect(&view).empty() {
            continue;
        }
        let (role, subrole) = (text(&role), text(&subrole));
        let Some(action) = action_for(&role, &subrole, false) else { continue };
        let mut name = [text(&title), text(&desc), text(&placeholder)].into_iter().find(|s| !s.trim().is_empty()).unwrap_or_default();
        if name.is_empty() {
            name = el.el_attr("AXTitleUIElement").and_then(|l| l.str_attr("AXValue")).unwrap_or_default();
        }
        let mut node = Node::container(&kind_of(&role, &subrole, ""), &clean_name(&name).chars().take(32).collect::<String>(), rect);
        node.role = role;
        node.action = Some(action);
        node.el = Some(el);
        if rect.top < view.top { above.push(node) } else { below.push(node) }
    }
    for (kind, mut found) in [("further up", above), ("further down", below)] {
        if found.is_empty() {
            continue;
        }
        // Nearest first: that is what is wanted next.
        if kind == "further up" {
            found.reverse();
        }
        let more = found.len().saturating_sub(OFF_LISTED);
        found.truncate(OFF_LISTED);
        let mut branch = Node::container(kind, &if more > 0 { format!("and {more} more") } else { String::new() }, view);
        branch.role = OFF_SCREEN.into();
        branch.children = found;
        n.children.push(branch);
    }
    true
}

/// The part of the screen `el` can show in: inside every scroller and window around it.
fn seen_through(el: &El) -> Rect {
    let mut seen = Rect::huge();
    let mut at = el.clone();
    for _ in 0..40 {
        let Some(up) = at.parent() else { break };
        if matches!(up.role().as_str(), "AXScrollArea" | "AXWindow" | "AXSheet") {
            if let Some(r) = up.frame() {
                seen = seen.intersect(&r);
            }
        }
        at = up;
    }
    seen
}

/// Scrolls `el` into sight and gives its center once it has come to rest.
pub fn bring_into_view(el: &El) -> Option<(i32, i32)> {
    let mut at = el.frame().filter(|r| !r.empty())?;
    let view = seen_through(el);
    if view.has(at.center()) {
        return Some(at.center());
    }
    el.perform("AXScrollToVisible").ok()?;
    // The scroll is answered before the frames have moved.
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(30));
        let now = el.frame().filter(|r| !r.empty())?;
        if now == at && view.has(now.center()) {
            return Some(now.center());
        }
        at = now;
    }
    None
}

/// Where to act on `el`, last read at `then`. A scroll or a shifting page moves
/// things between a read and a click, so an element no longer under that point
/// is followed to where it is now.
pub fn where_now(el: &El, then: (i32, i32)) -> (i32, i32) {
    match el.frame() {
        Some(r) if !r.empty() && !r.has(then) => bring_into_view(el).unwrap_or(then),
        _ => then,
    }
}

/// Writes one formatted UI-tree line directly into `out` without intermediate `String` allocations.
fn write_line(n: &Node, out: &mut String) {
    if n.role == OFF_SCREEN {
        return write_off_screen(n, out);
    }
    if n.action.is_some() || n.text_only {
        let _ = write!(out, "({},{}) ", n.center.0, n.center.1);
    }
    out.push_str(&n.kind);
    if !n.name.is_empty() {
        out.push_str(" \"");
        write_escaped_quotes(&n.name, out);
        out.push('"');
    }
    if let Some(l) = n.label {
        let _ = write!(out, " [id:{l}]");
    }
    if let Some(a) = n.action.filter(|a| !goes_without_saying(n, a)) {
        out.push_str(" [action: ");
        out.push_str(a);
        out.push(']');
    }
    if let Some(v) = &n.value {
        if crate::util::full_values() {
            let _ = write!(out, " [value:{v:?}]");
        } else {
            out.push_str(" [value:\"");
            write_escaped_quotes(v, out);
            out.push_str("\"]");
        }
    }
    if n.focused {
        out.push_str(" [focused]");
    }
}

/// One line per element, a space deeper for each level down.
pub fn render(n: &Node, depth: usize, out: &mut String, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    out.extend(std::iter::repeat_n(' ', depth));
    write_line(n, out);
    out.push('\n');
    if n.role == OFF_SCREEN {
        return;
    }
    for c in &n.children {
        render(c, depth + 1, out, budget);
    }
}

pub fn flatten<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    for c in &n.children {
        if c.action.is_some() || c.text_only || c.role == OFF_SCREEN {
            out.push(c);
        }
        if c.role != OFF_SCREEN {
            flatten(c, out);
        }
    }
}

pub fn render_flat(nodes: &[&Node], indent: &str, budget: usize) -> String {
    let k = nodes.len().min(budget);
    let mut s = String::with_capacity(k.saturating_mul(96));
    for n in nodes.iter().take(k) {
        s.push_str(indent);
        write_line(n, &mut s);
        s.push('\n');
    }
    s
}

// ------------------------------------------------------------------ Wave 7 [W7-03]: Event-Driven AXObserver & Per-Window AX Subtree Cache

/// Base fallback TTL when no observer/vision metadata is available (150ms).
pub const SNAPSHOT_CACHE_TTL: Duration = Duration::from_millis(150);
/// Event-driven whole-snapshot reuse cap when AXObserver epoch + window geometry + VisionRing are clean.
pub const EVENT_DRIVEN_SNAPSHOT_TTL: Duration = Duration::from_secs(5);
/// Per-window subtree cache TTL for unchanged background windows.
pub const BG_WINDOW_CACHE_TTL: Duration = Duration::from_secs(20);
/// Per-window subtree cache TTL for an unchanged focused window (validated by AXObserver epoch + VisionRing).
pub const FG_WINDOW_CACHE_TTL: Duration = Duration::from_secs(8);

use std::sync::atomic::AtomicI32;

static PID_EPOCHS: OnceLock<Mutex<std::collections::HashMap<i32, Arc<AtomicU64>>>> = OnceLock::new();
static NEXT_PID_EPOCH_SEED: AtomicU64 = AtomicU64::new(1);
static OBSERVER_TARGET_PID: AtomicI32 = AtomicI32::new(0);
static OBSERVER_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn pid_epoch_atomic(pid: i32) -> Arc<AtomicU64> {
    let map = PID_EPOCHS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(g.entry(pid).or_insert_with(|| {
        let seed = NEXT_PID_EPOCH_SEED.fetch_add(1, Ordering::Relaxed);
        Arc::new(AtomicU64::new(seed))
    }))
}

/// Current AXObserver mutation epoch for `pid`.
pub fn pid_epoch(pid: i32) -> u64 {
    pid_epoch_atomic(pid).load(Ordering::Acquire)
}

/// Increments the mutation epoch for `pid` (called by `AXObserver` callback and tests).
pub fn bump_pid_epoch(pid: i32) -> u64 {
    pid_epoch_atomic(pid).fetch_add(1, Ordering::AcqRel) + 1
}

/// Full Wave 9 AXObserver notification subscription set (covers DOM/Electron/menu/sheet mutations).
pub const AX_OBSERVER_NOTIFICATIONS: [&str; 12] = [
    "AXFocusedWindowChanged",
    "AXUIElementDestroyed",
    "AXValueChanged",
    "AXTitleChanged",
    "AXWindowMoved",
    "AXWindowResized",
    "AXLayoutChanged",
    "AXCreated",
    "AXSelectedChildrenChanged",
    "AXFocusedUIElementChanged",
    "AXMenuOpened",
    "AXSheetCreated",
];

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// With no observer attached (the watched app quit, or attaching failed) the
/// run loop has no source to wait on and returns at once. Without this the
/// observer thread spins on a whole core until another app comes to the front.
fn rest_of_tick(spent: std::time::Duration) {
    if let Some(rest) = std::time::Duration::from_millis(150).checked_sub(spent) {
        std::thread::sleep(rest);
    }
}

/// Returns true when `pid` no longer exists (`kill(pid, 0) == -1 && errno == ESRCH`).
pub fn is_pid_exited(pid: i32) -> bool {
    if pid <= 0 {
        return true;
    }
    let rc = unsafe { kill(pid, 0) };
    if rc == 0 {
        return false;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(3 /* ESRCH */)
}

/// Evicts exited PIDs from `PID_EPOCHS` and purges matching `WINDOW_SUBTREE_CACHE` entries
/// to prevent unbounded multi-day growth and PID-reuse collisions.
pub fn prune_dead_pid_epochs() -> usize {
    let mut dead_pids: Vec<i32> = Vec::new();
    let evicted = if let Some(map) = PID_EPOCHS.get() {
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.len();
        g.retain(|&pid, _| {
            let alive = !is_pid_exited(pid);
            if !alive {
                dead_pids.push(pid);
            }
            alive
        });
        before.saturating_sub(g.len())
    } else {
        0
    };
    if let Some(cache) = WINDOW_SUBTREE_CACHE.get() {
        let mut wg = cache.lock().unwrap_or_else(|e| e.into_inner());
        wg.retain(|k, _| !dead_pids.contains(&k.pid) && !is_pid_exited(k.pid));
    }
    evicted
}

static AX_OBSERVER_EVENTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Returns true if the background `AXObserver` CFRunLoop daemon has been started.
pub fn observer_daemon_active() -> bool {
    OBSERVER_STARTED.load(Ordering::Acquire)
}

/// Monotonic counter incremented whenever `AXObserver` delivers a move/resize/UI notification.
pub fn ax_observer_event_count() -> u64 {
    AX_OBSERVER_EVENTS.load(Ordering::Acquire)
}

unsafe extern "C" fn ax_observer_cb(
    _observer: AXObserverRef,
    _element: AXUIElementRef,
    _notification: CFStringRef,
    refcon: *mut std::ffi::c_void,
) {
    AX_OBSERVER_EVENTS.fetch_add(1, Ordering::Release);
    let pid = refcon as usize as i32;
    if pid > 0 {
        bump_pid_epoch(pid);
    }
}

unsafe fn detach_ax_observer(
    rl: CFRunLoopRef,
    active_obs: &mut AXObserverRef,
    active_src: &mut CFRunLoopSourceRef,
    active_app_el: &mut AXUIElementRef,
    attached_pid: &mut i32,
) {
    if !active_obs.is_null() {
        if !active_app_el.is_null() {
            for n in &AX_OBSERVER_NOTIFICATIONS {
                let cfs = cfstr(n);
                let _ = AXObserverRemoveNotification(*active_obs, *active_app_el, cfs.get());
            }
            CFRelease(*active_app_el);
            *active_app_el = std::ptr::null();
        }
        if !active_src.is_null() {
            CFRunLoopRemoveSource(rl, *active_src, kCFRunLoopDefaultMode);
            *active_src = std::ptr::null();
        }
        CFRelease(*active_obs);
        *active_obs = std::ptr::null();
    }
    *attached_pid = 0;
}

/// Starts the lightweight `AXObserver` CFRunLoop daemon (idempotent) and switches its
/// subscription to `front_pid` whenever the frontmost application changes.
pub fn observe_frontmost_pid(front_pid: i32) {
    if front_pid <= 0 {
        return;
    }
    OBSERVER_TARGET_PID.store(front_pid, Ordering::Release);
    if !OBSERVER_STARTED.swap(true, Ordering::AcqRel) {
        let _ = std::thread::Builder::new()
            .name("mac-mcp-ax-observer".into())
            .spawn(|| unsafe {
                let mut attached_pid: i32 = 0;
                let mut active_obs: AXObserverRef = std::ptr::null();
                let mut active_src: CFRunLoopSourceRef = std::ptr::null();
                let mut active_app_el: AXUIElementRef = std::ptr::null();
                let mut ticks: u32 = 0;
                let rl = CFRunLoopGetCurrent();

                loop {
                    if attached_pid > 0 && is_pid_exited(attached_pid) {
                        detach_ax_observer(
                            rl,
                            &mut active_obs,
                            &mut active_src,
                            &mut active_app_el,
                            &mut attached_pid,
                        );
                        let _ = prune_dead_pid_epochs();
                    }
                    let want_pid = OBSERVER_TARGET_PID.load(Ordering::Acquire);
                    if want_pid > 0 && want_pid != attached_pid && !is_pid_exited(want_pid) && trusted() {
                        detach_ax_observer(
                            rl,
                            &mut active_obs,
                            &mut active_src,
                            &mut active_app_el,
                            &mut attached_pid,
                        );
                        let mut obs: AXObserverRef = std::ptr::null();
                        if AXObserverCreate(want_pid, ax_observer_cb, &mut obs) == kAXErrorSuccess && !obs.is_null() {
                            let app_el = AXUIElementCreateApplication(want_pid);
                            if !app_el.is_null() {
                                let refcon = want_pid as usize as *mut std::ffi::c_void;
                                for n in &AX_OBSERVER_NOTIFICATIONS {
                                    let cfs = cfstr(n);
                                    let _ = AXObserverAddNotification(obs, app_el, cfs.get(), refcon);
                                }
                                active_app_el = app_el;
                            }
                            let src = AXObserverGetRunLoopSource(obs);
                            if !src.is_null() {
                                CFRunLoopAddSource(rl, src, kCFRunLoopDefaultMode);
                                active_src = src;
                            }
                            active_obs = obs;
                            attached_pid = want_pid;
                        }
                    }
                    ticks = ticks.wrapping_add(1);
                    if ticks % 30 == 0 {
                        let _ = prune_dead_pid_epochs();
                    }
                    // Pump CFRunLoop for 150ms so AXObserver callbacks fire immediately
                    // while still re-checking frontmost PID switches promptly.
                    let started = std::time::Instant::now();
                    let _ = CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.15, 0);
                    rest_of_tick(started.elapsed());
                }
            });
    }
}

fn current_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Computes the Retina backing scale factor for a `VisionRing` frame relative to logical display points.
pub fn vision_frame_backing_scale(origin_x: i32, origin_y: i32, pixel_w: u32) -> f64 {
    let displays = super::sys::displays();
    for d in &displays {
        if d.rect.left == origin_x && d.rect.top == origin_y && d.rect.w() > 0 {
            let ratio = pixel_w as f64 / d.rect.w() as f64;
            if ratio >= 0.9 && ratio <= 4.1 {
                return ratio;
            }
            return d.scale.clamp(1.0, 4.0);
        }
    }
    if let Some(primary) = displays.iter().find(|d| d.primary).or_else(|| displays.first()) {
        if primary.rect.w() > 0 {
            let ratio = pixel_w as f64 / primary.rect.w() as f64;
            if ratio >= 1.5 && ratio <= 4.1 {
                return ratio;
            }
        }
    }
    1.0
}

/// Maps a logical-point `Rect` into 16x16 `VisionRing` tile bounds `[x0..x1, y0..y1]` with Retina scale normalization.
pub fn rect_to_vision_tile_bounds(
    rect: &Rect,
    origin_x: i32,
    origin_y: i32,
    pixel_w: u32,
    pixel_h: u32,
    scale: f64,
) -> (i32, i32, i32, i32) {
    if pixel_w == 0 || pixel_h == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return (0, 0, 0, 0);
    }
    let s = scale.clamp(1.0, 4.0);
    let px_l = (((rect.left - origin_x) as f64) * s).floor() as i32;
    let px_t = (((rect.top - origin_y) as f64) * s).floor() as i32;
    let px_r = (((rect.right - origin_x) as f64) * s).ceil() as i32;
    let px_b = (((rect.bottom - origin_y) as f64) * s).ceil() as i32;
    // Secondary-display / off-screen rect does not intersect captured display -> return empty range
    // so fail-closed callers (`rect_has_vision_dirty_tiles`) treat it as dirty.
    if px_r <= 0 || px_b <= 0 || px_l >= pixel_w as i32 || px_t >= pixel_h as i32 {
        return (0, 0, 0, 0);
    }
    // Wave 13 [W13-01]: Exact proportional tile math matching `dirty_tile_mask_pixel_bbox`
    // (`tile tx covers [(tx*W)/16 .. ((tx+1)*W)/16)`), eliminating drift on non-16px screens.
    let pw = pixel_w as i64;
    let ph = pixel_h as i64;
    let cl_l = px_l.max(0) as i64;
    let cl_t = px_t.max(0) as i64;
    let cl_r = (px_r.min(pixel_w as i32) - 1).max(cl_l as i32) as i64;
    let cl_b = (px_b.min(pixel_h as i32) - 1).max(cl_t as i32) as i64;
    let x0 = ((cl_l * 16 + 15) / pw).clamp(0, 15) as i32;
    let y0 = ((cl_t * 16 + 15) / ph).clamp(0, 15) as i32;
    let x1 = (((cl_r * 16 + 15) / pw) + 1).clamp((x0 + 1) as i64, 16) as i32;
    let y1 = (((cl_b * 16 + 15) / ph) + 1).clamp((y0 + 1) as i64, 16) as i32;
    (x0, y0, x1, y1)
}

/// Checks whether `VisionRing` observed any dirty tiles intersecting `rect` since `since_seq`.
/// Fails CLOSED (`true` = treat as dirty/unverified) whenever `VisionRing` is idle, stale (>= 2s),
/// off-display (secondary monitor), or history gap exceeds 32 frames.
pub fn rect_has_vision_dirty_tiles(rect: &Rect, since_seq: u64) -> bool {
    rect_has_vision_dirty_tiles_in(crate::vision_ring::global_ring(), rect, since_seq)
}

pub fn rect_has_vision_dirty_tiles_in(ring: &crate::vision_ring::VisionRing, rect: &Rect, since_seq: u64) -> bool {
    let Some(meta) = ring.latest_meta() else {
        return true;
    };
    if current_epoch_ms().saturating_sub(meta.timestamp_ms) >= 2_000 {
        return true;
    }
    let scale = meta.scale.clamp(0.5, 4.0);
    let (x0, y0, x1, y1) = rect_to_vision_tile_bounds(rect, meta.origin_x, meta.origin_y, meta.width, meta.height, scale);
    // Fail closed for off-display / secondary-monitor windows not covered by captured display.
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    if since_seq == 0 {return true;}
    if meta.seq <= since_seq {
        return false;
    }
    let Some((_, mask)) = ring.accumulated_tile_mask_since(since_seq) else {
        return true;
    };
    if crate::vision_ring::tile_mask_count(&mask) == 0 {
        return false;
    }
    for ty in y0..y1 {
        for tx in x0..x1 {
            if crate::vision_ring::tile_mask_is_dirty(&mask, tx as u32, ty as u32) {
                return true;
            }
        }
    }
    false
}

/// Strict positive-evidence dirty-tile check for `ActionEffectVerifier`: returns `true` ONLY when
/// `VisionRing` has captured a newer frame (`seq > since_seq`) with actual dirty tiles intersecting `rect`.
pub fn rect_has_vision_dirty_tiles_strict(rect: &Rect, since_seq: u64) -> bool {
    let ring = crate::vision_ring::global_ring();
    let Some(meta) = ring.latest_meta() else {
        return false;
    };
    if since_seq==0 || meta.seq<=since_seq || current_epoch_ms().saturating_sub(meta.timestamp_ms)>250 {return false;}
    let Some((seq,mask))=ring.accumulated_tile_mask_since(since_seq) else {return false;};
    if seq!=meta.seq || crate::vision_ring::tile_mask_count(&mask)==0 {
        return false;
    }
    let scale = meta.scale.clamp(0.5, 4.0);
    let (x0, y0, x1, y1) = rect_to_vision_tile_bounds(rect, meta.origin_x, meta.origin_y, meta.width, meta.height, scale);
    for ty in y0..y1 {
        for tx in x0..x1 {
            if crate::vision_ring::tile_mask_is_dirty(&mask,tx as u32, ty as u32) {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotCacheKey {
    pub region: Rect,
    pub use_dom: bool,
    pub full_values: bool,
    pub focused_window_id: Option<u32>,
    pub front_pid: Option<i32>,
    pub front_pid_epoch: u64,
    pub window_sig: Vec<(u32, i32, Rect, u64)>,
}

pub fn title_hash_fnv1a(title: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in title.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[derive(Clone)]
pub struct CachedAxSnapshot {
    pub tree_txt: String,
    pub labels: Arc<Vec<Label>>,
}

struct CacheEntry {
    ts: Instant,
    key: SnapshotCacheKey,
    vision_seq: u64,
    snapshot: CachedAxSnapshot,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
static SNAPSHOT_CACHE_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WindowCacheKey {
    pub win_id: u32,
    pub pid: i32,
    pub rect: Rect,
    pub clip: Rect,
    pub full_values: bool,
}

#[derive(Clone)]
pub struct CachedWindowTree {
    pub node: Node,
    pub truncated: bool,
    pub pid_epoch: u64,
    pub global_gen: u64,
    pub vision_seq: u64,
    pub cached_at: Instant,
}

static WINDOW_SUBTREE_CACHE: OnceLock<Mutex<std::collections::HashMap<WindowCacheKey, CachedWindowTree>>> =
    OnceLock::new();

struct CachedAuxTree {
    key_pid: i32,
    pid_epoch: u64,
    global_gen: u64,
    cached_at: Instant,
    nodes: Vec<Node>,
}

static MENUBAR_CACHE: OnceLock<Mutex<Option<CachedAuxTree>>> = OnceLock::new();
static DOCK_CACHE: OnceLock<Mutex<Option<CachedAuxTree>>> = OnceLock::new();

/// Looks up a cached per-window AX subtree if its PID epoch, global gen, rect, and VisionRing tiles are clean.
pub fn get_cached_window_tree(key: &WindowCacheKey, is_focused: bool) -> Option<(Node, bool)> {
    let cache = WINDOW_SUBTREE_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let g = cache.lock().unwrap_or_else(|e| e.into_inner());
    let entry = g.get(key)?;
    let age = entry.cached_at.elapsed();
    let ttl = if is_focused { FG_WINDOW_CACHE_TTL } else { BG_WINDOW_CACHE_TTL };
    if age >= ttl {
        return None;
    }
    if entry.global_gen != snapshot_cache_gen() {
        return None;
    }
    if entry.pid_epoch != pid_epoch(key.pid) {
        return None;
    }
    // Fail-closed: only extend TTL beyond SNAPSHOT_CACHE_TTL (150ms) when VisionRing confirms clean tiles.
    if age >= SNAPSHOT_CACHE_TTL && rect_has_vision_dirty_tiles(&key.clip, entry.vision_seq) {
        return None;
    }
    Some((entry.node.clone(), entry.truncated))
}

/// Stores a per-window AX subtree in the cache iff `start_gen` is still current.
pub fn put_cached_window_tree(key: WindowCacheKey, start_gen: u64, node: Node, truncated: bool) {
    if snapshot_cache_gen() != start_gen {
        return;
    }
    let vision_seq = crate::vision_ring::global_ring()
        .latest_meta()
        .map(|m| m.seq)
        .unwrap_or(0);
    let cache = WINDOW_SUBTREE_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 64 {
        g.retain(|_, v| v.cached_at.elapsed() < BG_WINDOW_CACHE_TTL);
    }
    g.insert(
        key.clone(),
        CachedWindowTree {
            node,
            truncated,
            pid_epoch: pid_epoch(key.pid),
            global_gen: start_gen,
            vision_seq,
            cached_at: Instant::now(),
        },
    );
}

pub fn get_cached_menubar(front_pid: i32) -> Option<Vec<Node>> {
    let cache = MENUBAR_CACHE.get_or_init(|| Mutex::new(None));
    let g = cache.lock().unwrap_or_else(|e| e.into_inner());
    let e = g.as_ref()?;
    if e.key_pid == front_pid
        && e.global_gen == snapshot_cache_gen()
        && e.pid_epoch == pid_epoch(front_pid)
        && e.cached_at.elapsed() < BG_WINDOW_CACHE_TTL
    {
        return Some(e.nodes.clone());
    }
    None
}

pub fn put_cached_menubar(front_pid: i32, start_gen: u64, nodes: Vec<Node>) {
    if snapshot_cache_gen() != start_gen {
        return;
    }
    let cache = MENUBAR_CACHE.get_or_init(|| Mutex::new(None));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(CachedAuxTree {
        key_pid: front_pid,
        pid_epoch: pid_epoch(front_pid),
        global_gen: start_gen,
        cached_at: Instant::now(),
        nodes,
    });
}

pub fn get_cached_dock(dock_pid: i32) -> Option<Option<Node>> {
    let cache = DOCK_CACHE.get_or_init(|| Mutex::new(None));
    let g = cache.lock().unwrap_or_else(|e| e.into_inner());
    let e = g.as_ref()?;
    if e.key_pid == dock_pid
        && e.global_gen == snapshot_cache_gen()
        && e.cached_at.elapsed() < Duration::from_secs(30)
    {
        return Some(e.nodes.first().cloned());
    }
    None
}

pub fn put_cached_dock(dock_pid: i32, start_gen: u64, node: Option<Node>) {
    if snapshot_cache_gen() != start_gen {
        return;
    }
    let cache = DOCK_CACHE.get_or_init(|| Mutex::new(None));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(CachedAuxTree {
        key_pid: dock_pid,
        pid_epoch: 0,
        global_gen: start_gen,
        cached_at: Instant::now(),
        nodes: node.into_iter().collect(),
    });
}

/// Returns the current cache invalidation generation; pass to `put_cached_snapshot` to prevent stale writes.
pub fn snapshot_cache_gen() -> u64 {
    SNAPSHOT_CACHE_GEN.load(Ordering::SeqCst)
}

/// Looks up a fresh AX snapshot matching `key`.
/// Reuses up to `EVENT_DRIVEN_SNAPSHOT_TTL` (5s) when AXObserver epoch, window geometry,
/// and VisionRing dirty tiles are all clean; falls back to `SNAPSHOT_CACHE_TTL` (150ms) otherwise.
pub fn get_cached_snapshot(key: &SnapshotCacheKey) -> Option<CachedAxSnapshot> {
    let cache = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    let g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref entry) = *g {
        if &entry.key == key {
            let age = entry.ts.elapsed();
            if age < SNAPSHOT_CACHE_TTL {
                return Some(entry.snapshot.clone());
            }
            if age < EVENT_DRIVEN_SNAPSHOT_TTL
                && !key.use_dom
                && !rect_has_vision_dirty_tiles(&key.region, entry.vision_seq)
            {
                return Some(entry.snapshot.clone());
            }
        }
    }
    None
}

/// Stores an AX snapshot iff no invalidation occurred since `start_gen`.
pub fn put_cached_snapshot(key: SnapshotCacheKey, start_gen: u64, tree_txt: String, labels: Arc<Vec<Label>>) {
    let cache = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if SNAPSHOT_CACHE_GEN.load(Ordering::SeqCst) != start_gen {
        return;
    }
    let vision_seq = crate::vision_ring::global_ring()
        .latest_meta()
        .map(|m| m.seq)
        .unwrap_or(0);
    *g = Some(CacheEntry {
        ts: Instant::now(),
        key,
        vision_seq,
        snapshot: CachedAxSnapshot { tree_txt, labels },
    });
}

/// Immediately invalidates the AX snapshot cache and all per-window / menu / Dock subtree caches
/// (called on Click, Type, Scroll, Shortcut, App, Move-drag, MultiSelect, MultiEdit, PrivacyGuard wipe).
pub fn invalidate_snapshot_cache() {
    SNAPSHOT_CACHE_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(cache) = SNAPSHOT_CACHE.get() {
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }
    if let Some(wc) = WINDOW_SUBTREE_CACHE.get() {
        let mut g = wc.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
    }
    if let Some(mc) = MENUBAR_CACHE.get() {
        let mut g = mc.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }
    if let Some(dc) = DOCK_CACHE.get() {
        let mut g = dc.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }
    let _ = crate::pilot::window_cache::privacy_wipe_global_window_cache();
}

pub fn all_text(n: &Node, out: &mut String) {
    if !n.name.is_empty() {
        out.push_str(&n.name);
        out.push('\n');
    }
    if let Some(v) = &n.value {
        out.push_str(v);
        out.push('\n');
    }
    for c in &n.children {
        all_text(c, out);
    }
}

pub fn find_by_name<'a>(n: &'a Node, needle: &str) -> Option<&'a Node> {
    let l = needle.to_lowercase();
    if n.name.to_lowercase().contains(&l) || n.value.as_ref().map(|v| v.to_lowercase().contains(&l)).unwrap_or(false) {
        return Some(n);
    }
    n.children.iter().find_map(|c| find_by_name(c, needle))
}

/// Breadth-first search for the first element with `role` (e.g. AXWebArea) under `el`.
/// Batches `AXRole` and `AXChildren` into a single Mach IPC round-trip per visited element.
pub fn find_role(el: &El, role: &str, max_nodes: usize) -> Option<El> {
    let mut q = std::collections::VecDeque::with_capacity(32);
    q.push_back(el.clone());
    let mut n = 0;
    let attrs = find_role_attrs();
    while let Some(e) = q.pop_front() {
        n += 1;
        if n > max_nodes {
            break;
        }
        let mut out: CFArrayRef = std::ptr::null();
        let r = unsafe { AXUIElementCopyMultipleAttributeValues(e.0, attrs, 0, &mut out) };
        if r == kAXErrorSuccess && !out.is_null() {
            let a = Cf(out);
            let mut pair: [CFTypeRef; 2] = [std::ptr::null(); 2];
            let count = unsafe {
                if is_type(a.get(), cf_array_type_id()) {
                    let len = CFArrayGetCount(a.get()).clamp(0, 2);
                    if len > 0 {
                        CFArrayGetValues(a.get(), CFRange { location: 0, length: len }, pair.as_mut_ptr());
                    }
                    len as usize
                } else {
                    0
                }
            };
            let matched = count >= 1 && unsafe { with_cf_str(pair[0], |s| s == role).unwrap_or(false) };
            if matched {
                return Some(e);
            }
            if count >= 2 && unsafe { is_type(pair[1], cf_array_type_id()) } {
                let kids_cnt = unsafe { CFArrayGetCount(pair[1]) };
                for i in 0..kids_cnt {
                    if let Some(child) = unsafe { El::retained(CFArrayGetValueAtIndex(pair[1], i)) } {
                        q.push_back(child);
                    }
                }
                continue;
            }
            // If batch returned an explicit unsupported/no-value AXError for AXChildren, skip fallback IPC.
            if count >= 2 && unsafe { is_type(pair[1], ax_value_type_id()) && AXValueGetType(pair[1]) == kAXValueAXErrorType } {
                let mut err: AXError = 0;
                if unsafe { AXValueGetValue(pair[1], kAXValueAXErrorType, &mut err as *mut _ as *mut _) != 0 }
                    && (err == kAXErrorAttributeUnsupported || err == kAXErrorNoValue)
                {
                    continue;
                }
            }
        } else if e.role() == role {
            return Some(e);
        }
        for c in e.els_attr("AXChildren") {
            q.push_back(c);
        }
    }
    None
}

// ------------------------------------------------------------------ background actions

pub enum BgAct<'a> {
    Click { right: bool },
    SetText { text: &'a str, clear: bool, at_start: bool, enter: bool },
    Scroll { horiz: bool, amount: i32 },
}

/// Whether an element belongs to a web page, in any browser or web-built app.
pub fn in_web_page(el: &El) -> bool {
    ancestors(el.clone(), 40).iter().any(|a| a.role() == "AXWebArea")
}

/// How a press is described when the app had not answered it yet.
pub const BUSY_PRESS: &str = "AXPress, the app is still working on it";

/// The app let the whole wait pass without answering.
fn busy_since(began: Instant) -> bool {
    began.elapsed() >= Duration::from_millis(1200)
}

/// Whether the app took an action. One that is still busy carrying it out, as
/// when it is building a dialog, does not answer in time. Finder answers "no
/// such attribute" to an open it has already done, a code no action is meant to
/// return. Pressing again, or clicking instead, would do the thing twice.
fn taken(code: AXError, waited: Duration) -> bool {
    const CANNOT_COMPLETE: AXError = -25204;
    code == kAXErrorSuccess
        || code == kAXErrorAttributeUnsupported
        || (code == CANNOT_COMPLETE && waited >= Duration::from_millis(1200))
}

/// Would a click at (x, y) miss `el` for something lying over it? Asked of the
/// window list: a hit test on web content never sees the browser's popups.
pub fn in_the_way(el: &El, x: i32, y: i32) -> bool {
    let mut at = el.clone();
    for _ in 0..40 {
        if matches!(at.role().as_str(), "AXSheet" | "AXWindow") {
            return at.window_id().is_some_and(|id| super::sys::under_a_sibling(id, x, y));
        }
        let Some(up) = at.parent() else { break };
        at = up;
    }
    false
}

pub fn ancestors(start: El, max: usize) -> Vec<El> {
    let mut out = vec![start];
    for _ in 0..max {
        let Some(p) = out.last().unwrap().parent() else { break };
        let r = p.role();
        if matches!(r.as_str(), "AXWindow" | "AXApplication" | "AXSheet") {
            break;
        }
        out.push(p);
    }
    out
}

/// How far above what was hit an item's own row or list can be.
const ITEM_DEPTH: usize = 5;

/// An element that is pressed or typed into in its own right, not picked. A
/// field that can also be opened is a file's name, not somewhere to type.
fn works_alone(role: &str, actions: &[String]) -> bool {
    let has = |a: &str| actions.iter().any(|x| x == a);
    has("AXPress")
        || has("AXPick")
        || (matches!(role, "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") && !has("AXOpen"))
}

/// Selects the row or grid item `start` sits in, as one click does. Finder
/// hangs this on a different node in each of its views, so walk up from what
/// was hit and believe only what reads back. `None` when nothing here is picked.
pub fn select_item(start: &El) -> Option<Result<(), String>> {
    if works_alone(&start.role(), &start.actions()) || in_web_page(start) {
        return None;
    }
    let took = |mut read: Box<dyn FnMut() -> bool + '_>| {
        let until = Instant::now() + Duration::from_millis(250);
        loop {
            if read() {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err("the item did not take the selection".to_string());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut below: Vec<El> = Vec::new();
    let mut el = start.clone();
    for _ in 0..=ITEM_DEPTH {
        let role = el.role();
        if matches!(role.as_str(), "AXWindow" | "AXSheet" | "AXApplication") {
            break;
        }
        if matches!(role.as_str(), "AXRow" | "AXOutlineRow") && el.settable("AXSelected") {
            if el.bool_attr("AXSelected") != Some(true) {
                let _ = el.set_bool("AXSelected", true);
            }
            return Some(took(Box::new(|| el.bool_attr("AXSelected") == Some(true))));
        }
        if !below.is_empty() && el.settable("AXSelectedChildren") {
            let mut outcome = Err("the item did not take the selection".to_string());
            // Highest first, and never a section of the list itself.
            for item in below.iter().rev().filter(|b| b.role() != "AXList") {
                let one = cfarray(&[item.0 as CFTypeRef]);
                let _ = el.set("AXSelectedChildren", one.get());
                outcome = took(Box::new(|| el.els_attr("AXSelectedChildren").iter().any(|s| s.same(item))));
                if outcome.is_ok() {
                    break;
                }
            }
            return Some(outcome);
        }
        let parent = el.parent();
        below.push(el);
        let Some(parent) = parent else { break };
        el = parent;
    }
    None
}

/// Opens the item `start` sits in, as two clicks do. `None` when nothing here
/// can be opened, so the two clicks are sent as they are.
pub fn open_item(start: &El) -> Option<Result<(), String>> {
    if in_web_page(start) {
        return None;
    }
    let item = ancestors(start.clone(), ITEM_DEPTH).into_iter().find(|e| e.actions().iter().any(|a| a == "AXOpen"))?;
    Some(item.perform("AXOpen"))
}

/// Browsers apply a new field value a moment after accepting it, so one
/// immediate read-back calls a successful edit ignored. Wait briefly for it.
fn value_took(wanted: &str, mut read: impl FnMut() -> String) -> bool {
    let limit = std::time::Instant::now() + std::time::Duration::from_millis(400);
    loop {
        if read() == wanted {
            return true;
        }
        if std::time::Instant::now() >= limit {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Plans the next normalized `AXScrollBar.AXValue` for `BgAct::Scroll`.
/// Returns `None` when the bar is not settable or `cur` is already pinned at the
/// travel limit (`1.0` scrolling down / `0.0` scrolling up), forcing fallback to
/// `CGEventPostToPid` wheel events instead of falsely claiming success on stale
/// Electron/Chromium outer scrollbars.
pub(crate) fn plan_ax_scrollbar_next(cur: f64, amount: i32, settable: bool) -> Option<f64> {
    if !settable || !cur.is_finite() || amount == 0 {
        return None;
    }
    let next = (cur - amount as f64 * 0.05).clamp(0.0, 1.0);
    if (next - cur).abs() < 1e-9 {
        return None;
    }
    Some(next)
}

/// True when a left click targets a web dropdown/menu/leaf where walking ancestors for
/// `AXPress` risks toggling a parent container and double-clicking the popup closed.
pub(super) fn is_web_dropdown_or_leaf(role: &str, in_web: bool) -> bool {
    in_web
        && matches!(
            role,
            "AXPopUpButton" | "AXMenuButton" | "AXMenuItem" | "AXComboBox" | "AXStaticText" | "AXImage"
        )
}

/// Performs `act` through Accessibility (no mouse, keyboard or focus change).
/// `target` is the element recorded by Snapshot for a label; otherwise the element at (x, y).
pub fn background(target: Option<&El>, x: i32, y: i32, act: &BgAct) -> Result<String, String> {
    require_trust()?;
    let start = match target {
        Some(e) => e.clone(),
        None => element_at(x, y)?,
    };
    match act {
        BgAct::Click { right } => {
            if !*right && is_web_dropdown_or_leaf(&start.role(), in_web_page(&start)) {
                return Err("web dropdown takes a single CGEvent click".into());
            }
            // Before anything else: an item's name and cell also offer to open
            // it, which one click must not do.
            if !*right {
                if let Some(done) = select_item(&start) {
                    done?;
                    return Ok("AXSelected".into());
                }
            }
            for el in ancestors(start, 3) {
                let acts = el.actions();
                let has = |a: &str| acts.iter().any(|x| x == a);
                if *right {
                    if has("AXShowMenu") && el.perform("AXShowMenu").is_ok() {
                        return Ok("AXShowMenu".into());
                    }
                    continue;
                }
                // An editor's AXConfirm is a submit action, never a proxy for focusing it.
                if matches!(el.role().as_str(), "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") {
                    // A web page takes keys only after a real click. Focus set
                    // from outside reports success and then drops them.
                    if in_web_page(&el) {
                        return Err("a web field takes a real click".into());
                    }
                    super::excel::focus_editor(&el)?;
                    return Ok("AXFocused".into());
                }
                let began = Instant::now();
                if has("AXPress") && el.perform("AXPress").is_ok() {
                    return Ok(match busy_since(began) {
                        true => BUSY_PRESS.into(),
                        false => "AXPress".into(),
                    });
                }
                if has("AXPick") && el.perform("AXPick").is_ok() {
                    return Ok("AXPick".into());
                }
                if has("AXConfirm") && el.perform("AXConfirm").is_ok() {
                    return Ok("AXConfirm".into());
                }
                if has("AXOpen") && el.perform("AXOpen").is_ok() {
                    return Ok("AXOpen".into());
                }
                let role = el.role();
                if matches!(role.as_str(), "AXRow" | "AXCell" | "AXOutlineRow") && el.settable("AXSelected") && el.set_bool("AXSelected", true).is_ok() {
                    return Ok("AXSelected".into());
                }
                if matches!(role.as_str(), "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") && el.set_bool("AXFocused", true).is_ok() {
                    return Ok("AXFocused".into());
                }
            }
            Err("element has no AXPress/AXPick/selectable action".into())
        }
        BgAct::SetText { text, clear, at_start, enter } => {
            for el in ancestors(start, 2) {
                if !el.settable("AXValue") {
                    continue;
                }
                let old = el.attr("AXValue").and_then(|v| unsafe { to_string(v.get()) });
                let Some(old) = old else { continue }; // not a text value (slider etc.)
                if *enter && !el.actions().iter().any(|a| a == "AXConfirm") {
                    return Err("field has no AXConfirm action for press_enter".into());
                }
                let new = if *clear {
                    text.to_string()
                } else if *at_start {
                    format!("{text}{old}")
                } else {
                    format!("{old}{text}")
                };
                el.set_str("AXValue", &new)?;
                if !value_took(&new, || el.str_attr("AXValue").unwrap_or_default()) {
                    return Err("the application ignored the AXValue change".into());
                }
                if *enter {
                    el.perform("AXConfirm")?;
                    return Ok("AXValue + AXConfirm".into());
                }
                return Ok("AXValue".into());
            }
            Err("element is not an editable text field".into())
        }
        BgAct::Scroll { horiz, amount } => {
            for el in ancestors(start, 12) {
                if el.role() != "AXScrollArea" {
                    continue;
                }
                let bar = el.el_attr(if *horiz { "AXHorizontalScrollBar" } else { "AXVerticalScrollBar" });
                let Some(bar) = bar else { continue };
                let Some(cur) = bar.f64_attr("AXValue") else { continue };
                // A wheel notch is ~3 lines; approximate as 5% of the scroll range per notch.
                let Some(next) = plan_ax_scrollbar_next(cur, *amount, bar.settable("AXValue")) else {
                    continue;
                };
                let v = cfnum(next);
                if bar.set("AXValue", v.get()).is_ok() {
                    let after_val = bar.f64_attr("AXValue").unwrap_or(cur);
                    if (after_val - cur).abs() >= 1e-6 {
                        return Ok("AXScrollBar".into());
                    }
                }
            }
            Err("no scrollable area here".into())
        }
    }
}


#[cfg(test)]
mod ax_turbo_tests {
    use super::*;

    fn sample_tree(branches: usize, depth_nodes: usize) -> Node {
        let mut root = Node::container("desktop", "", Rect { left: 0, top: 0, right: 1920, bottom: 1080 });
        for b in 0..branches {
            let mut win = Node::container("window", &format!("Window \"#{b}\""), Rect { left: 0, top: 0, right: 800, bottom: 600 });
            for i in 0..depth_nodes {
                let mut btn = Node::container("button", &format!("Action {b}-{i}"), Rect { left: 10, top: 10 + i as i32 * 20, right: 120, bottom: 28 + i as i32 * 20 });
                btn.action = Some("click");
                btn.value = if i % 4 == 0 { Some("val \"quoted\"".into()) } else { None };
                btn.focused = b == 0 && i == 0;
                win.children.push(btn);
            }
            root.children.push(win);
        }
        root
    }

    #[test]
    fn a_control_that_appears_moves_no_id_in_the_tree() {
        let button = |name: &str, x: i32| {
            let mut n = Node::container("button", name, Rect { left: x, top: 0, right: x + 9, bottom: 9 });
            n.action = Some("click");
            n
        };
        let read = |names: &[(&str, i32)], previous: &[Label], at: u64| {
            let mut root = Node::container("window", "w", Rect { left: 0, top: 0, right: 99, bottom: 99 });
            root.children = names.iter().map(|(name, x)| button(name, *x)).collect();
            let mut labels = Vec::new();
            assign_labels(&mut root, &mut labels);
            let scopes = vec![1; root.children.len()];
            let labels = keep_ids(previous, labels, &scopes, at, &mut root);
            (labels, root.children.iter().filter_map(|n| n.label).collect::<Vec<_>>())
        };
        let (first, ids) = read(&[("save", 10), ("close", 30)], &[], 1);
        assert_eq!(ids, [0, 1]);
        let (second, ids) = read(&[("fill", 50), ("close", 30)], &first, 2);
        assert_eq!(ids, [2, 1]);
        assert!(matches!(second[0].standing, Standing::Gone(_)) && second[0].name.is_empty() && second[0].pt == NOWHERE);
        assert_eq!(read(&[("save", 10)], &second, 3).1, [0]);
    }

    #[test]
    fn an_action_is_said_only_when_the_kind_does_not_say_it() {
        let line = |role: &str, action: &'static str| {
            let mut n = Node::container("thing", "", Rect { left: 0, top: 0, right: 9, bottom: 9 });
            n.role = role.into();
            n.action = Some(action);
            let mut out = String::new();
            write_line(&n, &mut out);
            out.contains("[action:")
        };
        assert!(!line("AXButton", "click"));
        assert!(!line("AXTextArea", "type"));
        assert!(line("AXComboBox", "select"));
        assert!(line("AXImage", "select"));
        assert!(line("AXGroup", "click"));
    }

    #[test]
    fn a_sliver_at_a_viewport_edge_is_scrolled_away() {
        let r = |left, top, width: i32, height: i32| Rect { left, top, right: left + width, bottom: top + height };
        let list = r(0, 506, 300, 472);
        assert!(scrolled_away(r(240, 977, 22, 1), list), "below the bottom edge");
        assert!(scrolled_away(r(374, 506, 1, 1), list), "above the top edge");
        assert!(!scrolled_away(r(240, 700, 1, 1), list), "a screen reader label in the middle stays");
        assert!(!scrolled_away(r(240, 956, 22, 22), list), "the last row in view stays");
        let label = r(20, 100, 200, 24);
        assert!(!scrolled_away(r(20, 100, 1, 1), label), "a hidden checkbox in its own label stays");
        assert!(scrolled_away(r(799, 40, 1, 30), r(0, 0, 800, 200)), "past the side of a carousel");
        assert!(!scrolled_away(r(0, 0, 1, 1), Rect::default()), "nothing is pruned without a parent");
    }

    #[test]
    fn what_is_scrolled_out_is_named_on_one_line_and_has_no_point() {
        let clip = Rect { left: 0, top: 0, right: 800, bottom: 600 };
        let mut page = Node::container("page", "Order", clip);
        let mut branch = Node::container("further down", "and 3 more", clip);
        branch.role = OFF_SCREEN.into();
        for (kind, name) in [("check box", "Gift wrap"), ("button", "Place order")] {
            let mut c = Node::container(kind, name, Rect { left: 10, top: 900, right: 90, bottom: 920 });
            c.action = Some("click");
            branch.children.push(c);
        }
        page.children.push(branch);
        let mut labels = Vec::new();
        assign_labels(&mut page, &mut labels);
        assert!(labels.iter().all(|l| matches!(l.standing, Standing::Off) && l.pt == NOWHERE));
        // Nothing over the window hides what is not showing in it.
        assert_eq!(drop_covered(&mut page, &[Rect::huge()]), 0);
        let line = r#"further down (Click or Type by id scrolls there): check box "Gift wrap" [id:0], button "Place order" [id:1], and 3 more"#;
        let (mut tree, mut budget) = (String::new(), 50);
        render(&page, 0, &mut tree, &mut budget);
        assert!(tree.ends_with(&format!(" {line}\n")) && tree.lines().count() == 2, "{tree}");
        let mut flat = Vec::new();
        flatten(&page, &mut flat);
        assert_eq!(render_flat(&flat, "", 50), format!("{line}\n"));
    }

    #[test]
    fn test_early_pruning_hidden_zero_size_offscreen_and_skip_roles() {
        let clip = Rect { left: 0, top: 0, right: 1440, bottom: 900 };
        let visible = Rect { left: 10, top: 10, right: 100, bottom: 40 };
        let zero_w = Rect { left: 10, top: 10, right: 10, bottom: 40 };
        let zero_h = Rect { left: 10, top: 10, right: 100, bottom: 10 };
        let offscreen = Rect { left: 1500, top: 10, right: 1600, bottom: 40 };

        assert!(!should_prune_subtree("AXButton", false, visible, clip));
        assert!(should_prune_subtree("AXButton", true, visible, clip));
        assert!(should_prune_subtree("AXButton", false, zero_w, clip));
        assert!(should_prune_subtree("AXButton", false, zero_h, clip));
        assert!(should_prune_subtree("AXButton", false, offscreen, clip));
        assert!(should_prune_subtree("AXScrollBar", false, visible, clip));
        assert!(should_prune_subtree("AXUnknown", false, visible, clip));
        // Menu bar is allowed even if its rect is empty/outside clip
        assert!(!should_prune_subtree("AXMenuBar", false, Rect::default(), clip));
    }

    #[test]
    fn test_leaf_role_pruning_preserves_containers() {
        assert!(is_leaf_role("AXStaticText", false));
        assert!(is_leaf_role("AXImage", false));
        assert!(is_leaf_role("AXSlider", true));
        assert!(is_leaf_role("AXCheckBox", true));
        assert!(!is_leaf_role("AXCheckBox", false));
        assert!(!is_leaf_role("AXGroup", true));
        assert!(!is_leaf_role("AXButton", true));
        assert!(!is_leaf_role("AXHeading", true));
        assert!(!is_leaf_role("AXTable", true));
    }

    #[test]
    fn test_render_and_render_flat_formatting_and_preallocation() {
        let mut root = sample_tree(3, 5);
        let mut labels = Vec::new();
        assign_labels(&mut root, &mut labels);
        assert_eq!(labels.len(), 15);

        let mut out = String::with_capacity(4096);
        let mut budget = 1500usize;
        render(&root, 0, &mut out, &mut budget);
        assert!(out.starts_with("desktop\n"));
        assert!(out.contains("window \"Window '#0'\""));
        assert!(out.contains("\n window \"Window '#2'\"\n"));
        assert!(out.contains("[id:0] [value:\"val 'quoted'\"] [focused]"), "a button need not say it is clicked");

        let mut flat = Vec::new();
        flatten(&root, &mut flat);
        assert_eq!(flat.len(), 15);
        let flat_out = render_flat(&flat, "    ", 10);
        assert_eq!(flat_out.lines().count(), 10);
        assert!(flat_out.lines().all(|line| line.starts_with("    (")));
    }

    #[test]
    fn test_walk_windows_parallel_preserves_order_and_runs_concurrently() {
        let t0 = Instant::now();
        let results = walk_windows_parallel(vec![0usize, 1, 2, 3], |idx| {
            std::thread::sleep(Duration::from_millis(150));
            (Node::container("window", &format!("Win-{idx}"), Rect::default()), idx == 2)
        });
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(results.len(), 4);
        for (i, (n, trunc)) in results.iter().enumerate() {
            assert_eq!(n.name, format!("Win-{i}"));
            assert_eq!(*trunc, i == 2);
        }
        // One at a time this takes 600ms.
        assert!(elapsed_ms < 450, "expected parallel execution (<450ms), got {elapsed_ms}ms");
    }

    #[test]
    fn test_snapshot_cache_hit_key_isolation_invalidation_and_ttl() {
        invalidate_snapshot_cache();
        let key1 = SnapshotCacheKey {
            region: Rect { left: 0, top: 0, right: 1920, bottom: 1080 },
            use_dom: false,
            full_values: false,
            focused_window_id: Some(42),
            front_pid: Some(1234),
            front_pid_epoch: 0,
            window_sig: vec![(42, 1234, Rect { left: 0, top: 0, right: 1920, bottom: 1080 }, title_hash_fnv1a("Main"))],
        };
        let key_dom = SnapshotCacheKey { use_dom: true, ..key1.clone() };
        let key_full = SnapshotCacheKey { full_values: true, ..key1.clone() };
        let key_win = SnapshotCacheKey { focused_window_id: Some(99), ..key1.clone() };

        assert!(get_cached_snapshot(&key1).is_none());

        let g0 = snapshot_cache_gen();
        let labels = Arc::new(vec![Label { pt: (10, 20), rect: Some([0, 10, 80, 24]), el: None, name: "Save".into(), kind: String::new(), scope: 0, standing: Default::default() }]);
        put_cached_snapshot(key1.clone(), g0, "desktop\n".into(), labels.clone());

        // Cache hit returns identical Arc and text
        let hit = get_cached_snapshot(&key1).expect("expected cache hit");
        assert_eq!(hit.tree_txt, "desktop\n");
        assert!(Arc::ptr_eq(&hit.labels, &labels));

        // Different keys must miss
        assert!(get_cached_snapshot(&key_dom).is_none());
        assert!(get_cached_snapshot(&key_full).is_none());
        assert!(get_cached_snapshot(&key_win).is_none());

        // Immediate invalidation clears cache and rejects stale-generation writes
        let stale_gen = snapshot_cache_gen();
        invalidate_snapshot_cache();
        assert!(get_cached_snapshot(&key1).is_none());
        put_cached_snapshot(key1.clone(), stale_gen, "stale\n".into(), labels.clone());
        assert!(get_cached_snapshot(&key1).is_none(), "stale generation write must be rejected");

        // Fresh write expires after 150ms TTL
        let g1 = snapshot_cache_gen();
        put_cached_snapshot(key1.clone(), g1, "fresh\n".into(), labels);
        assert!(get_cached_snapshot(&key1).is_some());
        std::thread::sleep(Duration::from_millis(165));
        assert!(get_cached_snapshot(&key1).is_none(), "cache entry should expire after 150ms TTL");
    }

    #[test]
    fn test_empty_layout_wrapper_pruning() {
        // Empty unnamed AXGroup / AXScrollArea with no children -> pruned
        assert!(is_empty_layout_wrapper("AXGroup", "", false, true));
        assert!(is_empty_layout_wrapper("AXGroup", "AXUnknown", false, true));
        assert!(is_empty_layout_wrapper("AXScrollArea", "", false, true));

        // Has title/description -> NOT pruned
        assert!(!is_empty_layout_wrapper("AXGroup", "", true, true));
        assert!(!is_empty_layout_wrapper("AXScrollArea", "", true, true));

        // Has children (or children unknown) -> NOT pruned
        assert!(!is_empty_layout_wrapper("AXGroup", "", false, false));
        assert!(!is_empty_layout_wrapper("AXScrollArea", "", false, false));

        // Interactive subrole on AXGroup -> NOT pruned
        assert!(!is_empty_layout_wrapper("AXGroup", "AXSwitch", false, true));
        assert!(!is_empty_layout_wrapper("AXGroup", "AXToggle", false, true));
        assert!(!is_empty_layout_wrapper("AXGroup", "AXTabButton", false, true));

        // Non-wrapper roles -> NOT pruned
        assert!(!is_empty_layout_wrapper("AXButton", "", false, true));
        assert!(!is_empty_layout_wrapper("AXTextField", "", false, true));
        assert!(!is_empty_layout_wrapper("AXWebArea", "", false, true));
    }

    #[test]
    fn test_with_cf_str_zero_alloc_roundtrip() {
        let short = cfstr("AXButton");
        let empty = cfstr("");
        let long_text = "x".repeat(400);
        let long_cf = cfstr(&long_text);
        unsafe {
            assert_eq!(with_cf_str(short.get(), |s| s == "AXButton"), Some(true));
            assert_eq!(with_cf_str(empty.get(), |s| s.is_empty()), Some(true));
            assert_eq!(with_cf_str(long_cf.get(), |s| s.len()), Some(400));
            assert_eq!(with_cf_str(std::ptr::null(), |s| s.len()), None);
        }
    }

    #[test]
    fn bench_cold_ax_single_ipc_vs_v023_baseline() {
        use crate::mac::sys;

        if !trusted() {
            return;
        }
        let ds = sys::displays();
        let region = ds.iter().fold(
            Rect { left: i32::MAX, top: i32::MAX, right: i32::MIN, bottom: i32::MIN },
            |a, d| Rect {
                left: a.left.min(d.rect.left),
                top: a.top.min(d.rect.top),
                right: a.right.max(d.rect.right),
                bottom: a.bottom.max(d.rect.bottom),
            },
        );
        // Use windows_cg_only() + resolve_ax_window_for() so this test never mutates global WINDOWS_CACHE.
        let mut wins = sys::windows_cg_only();
        for w in &mut wins {
            if w.status != "Minimized" {
                w.el = sys::resolve_ax_window_for(w);
            }
        }
        let fid = sys::focused_window_light().map(|w| w.id);
        let mut visible: Vec<&sys::Win> = wins.iter().filter(|w| w.status != "Minimized" && w.el.is_some()).collect();
        visible.sort_by_key(|w| (Some(w.id) != fid, w.depth));
        let mut targets: Vec<(&sys::Win, Rect)> = Vec::new();
        let mut shown: Vec<Rect> = Vec::new();
        for w in visible {
            let clip = w.rect.intersect(&region);
            if clip.empty() || shown.iter().any(|r| r.contains_rect(&clip)) || targets.len() >= 10 {
                continue;
            }
            shown.push(clip);
            targets.push((w, clip));
        }
        let front_pid_opt = sys::front_pid();
        let dock_pid_opt = sys::dock_pid();

        // v0.23.0-style 2-IPC walk (13-attr batch + separate AXChildren IPC + per-node Vec/String allocs)
        fn v023_children(el: &El, role: &str) -> Vec<El> {
            if matches!(role, "AXTable" | "AXOutline") {
                let rows = el.els_attr("AXVisibleRows");
                if !rows.is_empty() {
                    return rows;
                }
            }
            if matches!(role, "AXList" | "AXGrid") {
                let v = el.els_attr("AXVisibleChildren");
                if !v.is_empty() {
                    return v;
                }
            }
            el.els_attr("AXChildren")
        }
        fn v023_walk(el: &El, parent: &mut Node, w: &mut Walk, depth: usize, ipcs: &mut usize) {
            if depth > w.max_depth || w.exhausted() {
                return;
            }
            *ipcs += 1;
            let kids = v023_children(el, &parent.role);
            for c in kids {
                if w.exhausted() {
                    return;
                }
                w.visited += 1;
                *ipcs += 1;
                let mut out: CFArrayRef = std::ptr::null();
                let r = unsafe { AXUIElementCopyMultipleAttributeValues(c.0, walk_attrs_no_children(), 0, &mut out) };
                if r != kAXErrorSuccess || out.is_null() {
                    continue;
                }
                let a = Cf(out);
                let items: Vec<CFTypeRef> = unsafe { array_items(a.get()) }
                    .into_iter()
                    .map(|v| unsafe {
                        if is_type(v, AXValueGetTypeID()) && AXValueGetType(v) == kAXValueAXErrorType {
                            std::ptr::null()
                        } else {
                            v
                        }
                    })
                    .collect();
                let get_s = |i: usize| items.get(i).and_then(|v| unsafe { to_string(*v) }).unwrap_or_default();
                let get_b = |i: usize| items.get(i).and_then(|v| unsafe { to_bool(*v) });
                let role = get_s(A_ROLE);
                let hidden = get_b(A_HIDDEN).unwrap_or(false);
                let raw_rect = match (items.get(A_POS), items.get(A_SIZE)) {
                    (Some(&p), Some(&s)) => unsafe {
                        match (ax_point(p), ax_size(s)) {
                            (Some(pt), Some(sz)) => Rect::from_cg(CGRect { origin: pt, size: sz }),
                            _ => Rect::default(),
                        }
                    },
                    _ => Rect::default(),
                };
                if should_prune_subtree(&role, hidden, raw_rect, w.clip) {
                    continue;
                }
                let rect = raw_rect.intersect(&w.clip);
                let subrole = get_s(A_SUBROLE);
                let title = clean_name(&get_s(A_TITLE));
                let name = if !title.is_empty() { title } else { clean_name(&get_s(A_DESC)) };
                let enabled = get_b(A_ENABLED).unwrap_or(true);
                let visible = !rect.empty();
                let mut action = if enabled && visible { action_for(&role, &subrole, false) } else { None };
                if role == "AXScrollArea" || (role == "AXWebArea" && visible) {
                    action = Some("scroll");
                }
                let kind = kind_of(&role, &subrole, &get_s(A_ROLEDESC));
                let selected = get_b(A_SELECTED).unwrap_or(false);
                drop(items);
                drop(a);
                let mut node = Node {
                    kind,
                    role,
                    name,
                    rect,
                    center: rect.center(),
                    action,
                    value: None,
                    focused: false,
                    text_only: false,
                    label: None,
                    el: if action.is_some() { Some(c.clone()) } else { None },
                    children: vec![],
                };
                if node.role == "AXMenuBarItem" {
                    let _ = selected;
                    parent.children.push(node);
                    continue;
                }
                if !is_leaf_role(&node.role, !node.name.is_empty()) {
                    v023_walk(&c, &mut node, w, depth + 1, ipcs);
                }
                if node.action.is_some() || !node.children.is_empty() {
                    parent.children.push(node);
                }
            }
        }

        let runs = 7usize;
        let mut before_us = Vec::with_capacity(runs);
        let mut after_us = Vec::with_capacity(runs);
        let mut before_ipcs = 0usize;
        let mut after_visited = 0usize;
        let mut after_labels = 0usize;

        for r in 0..runs {
            // Interleave before & after on identical live desktop state
            let t0 = Instant::now();
            let mut ipcs = 0usize;
            for (w, clip) in &targets {
                let mut walk = Walk::new(*clip, false, 8.0);
                let mut root = Node::container("window", &w.name(), *clip);
                root.role = "AXWindow".into();
                v023_walk(w.el.as_ref().unwrap(), &mut root, &mut walk, 0, &mut ipcs);
            }
            if let Some(pid) = front_pid_opt {
                let app = El::app(pid);
                for c in app.els_attr("AXChildren") {
                    if c.role() == "AXMenuBar" {
                        let mut walk = Walk::new(region, false, 8.0);
                        walk.max_depth = 1;
                        let mut root = Node::container("menu bar", "", region);
                        root.role = "AXMenuBar".into();
                        v023_walk(&c, &mut root, &mut walk, 0, &mut ipcs);
                    }
                }
            }
            if let Some(dpid) = dock_pid_opt {
                let dock = El::app(dpid);
                let mut walk = Walk::new(region, false, 8.0);
                let mut root = Node::container("dock", "Dock", region);
                root.role = "AXApplication".into();
                v023_walk(&dock, &mut root, &mut walk, 0, &mut ipcs);
            }
            before_us.push(t0.elapsed().as_micros());
            if r == 0 {
                before_ipcs = ipcs;
            }

            // v0.24 single-IPC + zero-alloc + tighter pruning (parallel scope matching tools.rs)
            let t1 = Instant::now();
            let deadline = t1 + Duration::from_secs(8);
            let (win_results, menu_nodes, dock_node) = std::thread::scope(|s| {
                let win_handles: Vec<_> = targets
                    .iter()
                    .map(|(w, clip)| {
                        s.spawn(move || {
                            let mut walk = Walk::new(*clip, false, 0.0);
                            walk.deadline = deadline;
                            let n = tree_of_with_role(w.el.as_ref().unwrap(), "window", &w.name(), Some("AXWindow"), &mut walk);
                            (n, walk.visited)
                        })
                    })
                    .collect();
                let menu_handle = front_pid_opt.map(|pid| {
                    s.spawn(move || {
                        let mut out = Vec::new();
                        let mut vis = 0usize;
                        let app = El::app(pid);
                        for c in app.els_attr("AXChildren") {
                            if c.role() == "AXMenuBar" {
                                let mut walk = Walk::new(region, false, 0.0);
                                walk.deadline = deadline + Duration::from_secs(1);
                                walk.max_depth = 1;
                                out.push(tree_of_with_role(&c, "menu bar", "", Some("AXMenuBar"), &mut walk));
                                vis += walk.visited;
                            }
                        }
                        (out, vis)
                    })
                });
                let dock_handle = dock_pid_opt.map(|dpid| {
                    s.spawn(move || {
                        let dock = El::app(dpid);
                        let mut walk = Walk::new(region, false, 0.0);
                        walk.deadline = deadline + Duration::from_secs(1);
                        let n = tree_of_with_role(&dock, "dock", "Dock", Some("AXApplication"), &mut walk);
                        (n, walk.visited)
                    })
                });
                let wr: Vec<_> = win_handles.into_iter().filter_map(|h| h.join().ok()).collect();
                let mn = menu_handle.and_then(|h| h.join().ok()).unwrap_or_default();
                let dn = dock_handle.and_then(|h| h.join().ok());
                (wr, mn, dn)
            });
            let mut root = Node::container("desktop", "", region);
            let mut vis = 0usize;
            for (n, v) in win_results {
                vis += v;
                root.children.push(n);
            }
            vis += menu_nodes.1;
            for n in menu_nodes.0 {
                root.children.push(n);
            }
            if let Some((n, v)) = dock_node {
                vis += v;
                if !n.children.is_empty() {
                    root.children.push(n);
                }
            }
            let mut labels = Vec::with_capacity(256);
            assign_labels(&mut root, &mut labels);
            let mut out = String::with_capacity(32 * 1024);
            let mut budget = 1500usize;
            render(&root, 0, &mut out, &mut budget);
            after_us.push(t1.elapsed().as_micros());
            after_visited = vis;
            after_labels = labels.len();
        }
        before_us.sort();
        after_us.sort();
        let mid = runs / 2;
        let b_med = before_us[mid];
        let a_med = after_us[mid];
        let pct = ((b_med as f64 - a_med as f64) / b_med as f64) * 100.0;
        eprintln!(
            "[cold AX bench] BEFORE (v0.23 2-IPC): median={} us ({:.2} ms), min={} us | ipcs={}",
            b_med, b_med as f64 / 1000.0, before_us[0], before_ipcs
        );
        eprintln!(
            "[cold AX bench] AFTER  (v0.24 1-IPC): median={} us ({:.2} ms), min={} us | visited={} labels={} | speedup={:.1}%",
            a_med, a_med as f64 / 1000.0, after_us[0], after_visited, after_labels, pct
        );
        assert!(after_visited > 0);
    }

    #[test]
    fn test_w7_per_window_ax_cache_epoch_rect_and_global_invalidation() {
        invalidate_snapshot_cache();
        let pid = 987_654;
        let rect1 = Rect { left: 10, top: 20, right: 810, bottom: 620 };
        let rect2 = Rect { left: 15, top: 25, right: 815, bottom: 625 };
        let key1 = WindowCacheKey {
            win_id: 777,
            pid,
            rect: rect1,
            clip: rect1,
            full_values: false,
        };
        let key_moved = WindowCacheKey {
            win_id: 777,
            pid,
            rect: rect2,
            clip: rect2,
            full_values: false,
        };
        let gen = snapshot_cache_gen();
        let node = Node::container("window", "Finder", rect1);
        put_cached_window_tree(key1.clone(), gen, node, false);

        // Cache hit for unchanged window
        let hit = get_cached_window_tree(&key1, true).expect("per-window AX cache should hit");
        assert_eq!(hit.0.name, "Finder");
        assert!(!hit.1);

        // Cache miss on moved rect
        assert!(get_cached_window_tree(&key_moved, true).is_none());

        // Cache miss immediately after AXObserver PID epoch bump
        bump_pid_epoch(pid);
        assert!(get_cached_window_tree(&key1, true).is_none());

        // Re-populate and verify global invalidate_snapshot_cache() clears window + menu + dock caches
        let gen2 = snapshot_cache_gen();
        put_cached_window_tree(key1.clone(), gen2, Node::container("window", "Finder", rect1), false);
        put_cached_menubar(pid, gen2, vec![Node::container("menu bar", "Finder", rect1)]);
        put_cached_dock(pid + 1, gen2, Some(Node::container("dock", "Dock", rect1)));
        assert!(get_cached_window_tree(&key1, false).is_some());
        assert!(get_cached_menubar(pid).is_some());
        assert!(get_cached_dock(pid + 1).is_some());

        invalidate_snapshot_cache();
        assert!(get_cached_window_tree(&key1, false).is_none());
        assert!(get_cached_menubar(pid).is_none());
        assert!(get_cached_dock(pid + 1).is_none());
    }

    #[test]
    fn test_w9_ax_observer_dead_pid_pruning_notifications_and_fail_closed_retina_scale() {
        // 1. Expanded notification set covers DOM/Electron/menu/sheet mutations
        for req in [
            "AXCreated",
            "AXSelectedChildrenChanged",
            "AXFocusedUIElementChanged",
            "AXMenuOpened",
            "AXSheetCreated",
        ] {
            assert!(
                AX_OBSERVER_NOTIFICATIONS.contains(&req),
                "Missing Wave 9 AXObserver notification: {req}"
            );
        }

        // 2. Dead PID pruning removes exited PIDs while retaining current live PID
        let live_pid = std::process::id() as i32;
        let dead_pid = 999_991;
        bump_pid_epoch(live_pid);
        bump_pid_epoch(dead_pid);
        assert!(is_pid_exited(dead_pid));
        assert!(!is_pid_exited(live_pid));
        let pruned = prune_dead_pid_epochs();
        assert!(pruned >= 1, "Dead PID should be pruned from PID_EPOCHS");

        // 3. Retina 2x scale normalization maps logical points into accurate 16x16 tiles
        let logical_rect = Rect { left: 640, top: 360, right: 1280, bottom: 720 };
        let (x0, y0, x1, y1) = rect_to_vision_tile_bounds(&logical_rect, 0, 0, 2560, 1440, 2.0);
        assert_eq!((x0, y0, x1, y1), (8, 8, 16, 16));

        // 4. Fail-closed when VisionRing is empty
        crate::vision_ring::global_ring().clear_and_zeroize();
        assert!(
            rect_has_vision_dirty_tiles(&logical_rect, 0),
            "rect_has_vision_dirty_tiles must fail closed when VisionRing is idle/empty"
        );
    }

    #[test]
    fn test_w11_secondary_display_fail_closed_and_5_frame_clean_cache() {
        // Off-display / secondary monitor rect (negative coords outside primary 0..1280)
        let off_rect = Rect { left: -1200, top: 0, right: -200, bottom: 800 };
        assert_eq!(rect_to_vision_tile_bounds(&off_rect, 0, 0, 2560, 1440, 2.0), (0, 0, 0, 0));

        let ring = crate::vision_ring::VisionRing::new(4, 8);
        let (w, h) = (320u32, 160u32);
        let base = vec![30u8; (w * h * 4) as usize];
        let m0 = ring.push_frame(0, 0, w, h, base.clone());
        // Secondary display rect MUST fail closed (return true)
        assert!(rect_has_vision_dirty_tiles_in(&ring, &off_rect, m0.seq));

        // Push 5 frames modifying ONLY top-left pixel (tile 0,0)
        for step in 1..=5u8 {
            let mut f = base.clone();
            f[0] = 30u8.wrapping_add(step.wrapping_mul(30));
            ring.push_frame(0, 0, w, h, f);
        }
        // Bottom-right window rect on tiles (12..16, 12..16) must STAY CLEAN across 5-frame gap
        let br_rect = Rect { left: 240, top: 120, right: 320, bottom: 160 };
        assert!(
            !rect_has_vision_dirty_tiles_in(&ring, &br_rect, m0.seq),
            "5-frame gap with clean bottom-right tiles must remain cached via 32-frame tile history ring"
        );
        // Top-left window rect intersecting tile (0,0) MUST report dirty
        let tl_rect = Rect { left: 0, top: 0, right: 40, bottom: 40 };
        assert!(rect_has_vision_dirty_tiles_in(&ring, &tl_rect, m0.seq));
    }

    #[test]
    fn test_w11_snapshot_cache_title_hash_isolation_and_dead_pid_purge() {
        assert_ne!(title_hash_fnv1a("Inbox (1)"), title_hash_fnv1a("Inbox (2)"));
        // Non-zero monotonic PID epoch seed prevents epoch=0 collision on PID reuse
        let dead_pid = 999_991;
        let ep = pid_epoch(dead_pid);
        assert!(ep >= 1, "new PID epoch must be seeded from monotonic counter >= 1");

        let g0 = snapshot_cache_gen();
        let wk = WindowCacheKey {
            win_id: 7777,
            pid: dead_pid,
            rect: Rect { left: 0, top: 0, right: 400, bottom: 300 },
            clip: Rect { left: 0, top: 0, right: 400, bottom: 300 },
            full_values: false,
        };
        put_cached_window_tree(wk.clone(), g0, Node::container("window", "Ghost", wk.rect), false);
        let _ = prune_dead_pid_epochs();
        assert!(
            get_cached_window_tree(&wk, false).is_none(),
            "prune_dead_pid_epochs must purge dead PID entries from WINDOW_SUBTREE_CACHE"
        );
    }


    #[test]
    fn test_w13_rect_to_vision_tile_bounds_matches_pixel_bbox_non_16px() {
        for (pw, ph) in [(3024u32, 1964u32), (1512u32, 982u32)] {
            for ty in [0u32, 7, 15] {
                for tx in [0u32, 8, 15] {
                    let mut mask = [0u64; 4];
                    let bit = (ty * 16 + tx) as usize;
                    mask[bit >> 6] |= 1u64 << (bit & 63);
                    let (x0, y0, cw, ch) =
                        crate::vision_ring::dirty_tile_mask_pixel_bbox(&mask, pw, ph, 0).unwrap();
                    let rect = Rect {
                        left: x0 as i32,
                        top: y0 as i32,
                        right: (x0 + cw) as i32,
                        bottom: (y0 + ch) as i32,
                    };
                    let (rx0, ry0, rx1, ry1) = rect_to_vision_tile_bounds(&rect, 0, 0, pw, ph, 1.0);
                    assert_eq!((rx0 as u32, ry0 as u32, rx1 as u32, ry1 as u32), (tx, ty, tx + 1, ty + 1));
                }
            }
        }
    }

    #[test]
    fn stale_scrollbar_never_short_circuits_and_allows_fallback() {
        assert_eq!(plan_ax_scrollbar_next(1.0, -10, true), None);
        assert_eq!(plan_ax_scrollbar_next(0.0, 10, true), None);
        assert_eq!(plan_ax_scrollbar_next(0.5, -5, false), None);
        assert_eq!(plan_ax_scrollbar_next(f64::NAN, -5, true), None);
        assert_eq!(plan_ax_scrollbar_next(0.5, 0, true), None);
        let down = plan_ax_scrollbar_next(0.5, -4, true).expect("mid-range downward scroll moves");
        assert!((down - 0.7).abs() < 1e-9);
        let up = plan_ax_scrollbar_next(0.5, 4, true).expect("mid-range upward scroll moves");
        assert!((up - 0.3).abs() < 1e-9);
    }

    #[test]
    fn deep_electron_wrapper_passthrough_preserves_structural_depth() {
        let max_depth = 20usize;
        let mut depth = 5usize;
        let mut raw = 5usize;
        for _ in 0..40 {
            let (nd, nr) = next_walk_depth(depth, raw, true, max_depth)
                .expect("40 unnamed AXGroup/AXGenericElement wrappers must pass through");
            assert_eq!(nd, 5, "hoisted wrapper must not burn structural depth");
            depth = nd;
            raw = nr;
        }
        assert_eq!(next_walk_depth(5, max_depth + 96, true, max_depth), None);
        assert_eq!(next_walk_depth(max_depth, max_depth, false, max_depth), None);
    }
}

/// Enables Chromium/Electron Accessibility on `pid` only when not already enabled,
/// consulting the `AF-39` 30-second per-PID warm cache to avoid redundant IPC calls.
pub fn enable_app_ax(pid: i32) {
    if pid <= 0 || !trusted() {
        return;
    }
    if crate::pilot::window_cache::is_global_manual_ax_warm(pid) {
        return;
    }
    let app = El::app(pid);
    if app.bool_attr("AXManualAccessibility") != Some(true) {
        let _ = app.set_bool("AXManualAccessibility", true);
    }
    if app.bool_attr("AXEnhancedUserInterface") != Some(true) {
        let _ = app.set_bool("AXEnhancedUserInterface", true);
    }
    crate::pilot::window_cache::mark_global_manual_ax_armed(pid);
}

/// Resolves the AX element at `(x, y)` strictly inside `pid` / optional `wid`
/// without EVER falling back to system-wide `element_at(x, y)` (which hits
/// occluding foreground windows). Enables Electron/Chromium AX if needed.
pub fn element_in_window_at(pid: i32, wid: Option<u32>, x: i32, y: i32) -> Result<El, String> {
    require_trust()?;
    if pid <= 0 {
        return Err("invalid pid for element_in_window_at".into());
    }
    if let Some(w) = wid {
        let _ = crate::pilot::window_cache::lookup_global_window(w, pid);
        if let Some(win_info) = crate::mac::sys::visible_window(w) {
            if win_info.pid == pid {
                let rect = crate::pilot::window_cache::WindowRect {
                    left: win_info.rect.left,
                    top: win_info.rect.top,
                    right: win_info.rect.right,
                    bottom: win_info.rect.bottom,
                };
                let _ = crate::pilot::window_cache::upsert_global_window(w, pid, rect, None, true);
            } else {
                let _ = crate::pilot::window_cache::invalidate_global_pid(pid);
            }
        }
    }
    let first = element_at_pid(pid, x, y);
    let needs_ax_wake = match &first {
        Ok(el) => matches!(el.role().as_str(), "AXApplication" | "AXWindow"),
        Err(_) => true,
    };
    if needs_ax_wake {
        enable_app_ax(pid);
        if let Ok(el) = element_at_pid(pid, x, y) {
            return Ok(el);
        }
    }
    if let Ok(el) = first {
        return Ok(el);
    }
    if let Some(id) = wid {
        if let Some(win_el) = super::sys::visible_window(id)
            .filter(|w| w.pid == pid)
            .and_then(|w| super::sys::resolve_ax_window_for(&w))
        {
            return Ok(win_el);
        }
    }
    first
}

/// `[W39-01]` Strictly resolves the AX element at `(x, y)` inside a specific application PID.
/// NEVER falls back to system-wide `element_at(x, y)` so dual-input background clicks cannot
/// leak into the user's overlapping foreground window.
pub fn element_at_pid(pid: i32, x: i32, y: i32) -> Result<El, String> {
    require_trust()?;
    if pid <= 0 {
        return Err("invalid pid for element_at_pid".into());
    }
    let app = El::app(pid);
    let mut out: AXUIElementRef = std::ptr::null();
    let r = unsafe { AXUIElementCopyElementAtPosition(app.0, x as f32, y as f32, &mut out) };
    if r == 0 && !out.is_null() {
        Ok(El(out))
    } else {
        Err(format!("AXUIElementCopyElementAtPosition failed for pid {pid} (code {r})"))
    }
}

/// `[W39-01]` Performs `clicks` background AX clicks (`AXPress` / `AXShowMenu` / `AXPick`)
/// on `target` or the element at `(x, y)` in `pid` WITHOUT moving the cursor or stealing focus.
fn file_panel(el: &El) -> bool {
    matches!(el.str_attr("AXIdentifier").as_deref(), Some("open-panel" | "save-panel"))
}

/// The process that must be sent an app's keys. An open or save box is drawn by
/// a system helper, and the app it belongs to never passes it posted keys.
pub fn keys_pid(app: i32) -> i32 {
    // The box is the window, a sheet on it, or, while Go to Folder is open,
    // the focused sheet itself.
    let box_up = trusted()
        && El::app(app).el_attr("AXFocusedWindow").is_some_and(|w| {
            w.str_attr("AXIdentifier").as_deref() == Some("GoToWindow")
                || file_panel(&w)
                || w.els_attr("AXChildren").iter().take(40).any(file_panel)
        });
    box_up.then(|| panel_helper(app)).flatten().unwrap_or(app)
}

/// Apps whose process or bundle has this name, with windows or without.
pub fn pids_named(wanted: &str) -> Vec<i32> {
    let mut pids = [0i32; 4096];
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), std::mem::size_of_val(&pids) as i32) };
    let bundle = format!("/{}.app/contents/macos/", wanted.to_lowercase());
    pids.iter().take(listed.max(0) as usize).copied().filter(|&p| {
        let mut name = [0u8; 64];
        let len = unsafe { libc::proc_name(p, name.as_mut_ptr().cast(), name.len() as u32) };
        if name[..(len.max(0) as usize).min(name.len())].eq_ignore_ascii_case(wanted.as_bytes()) {
            return true;
        }
        let mut path = [0u8; 4096];
        let len = unsafe { libc::proc_pidpath(p, path.as_mut_ptr().cast(), path.len() as u32) };
        String::from_utf8_lossy(&path[..(len.max(0) as usize).min(path.len())]).to_lowercase().contains(&bundle)
    }).collect()
}

/// Does this app keep an item at the right of the menu bar?
pub fn has_status_item(pid: i32) -> bool {
    El::app(pid).el_attr("AXExtrasMenuBar").is_some()
}

/// The item an app keeps at the right of the menu bar, the commands in its menu
/// (listed while that menu is shut) and whatever panels or popovers it has up,
/// which float above the ordinary windows and are in no window list. Pressing a
/// command by its id works without opening the menu.
pub fn menu_bar_app(pid: i32) -> Option<Vec<Node>> {
    fn entry(el: El, kind: &str) -> Node {
        let name = ["AXTitle", "AXDescription", "AXHelp"].iter().find_map(|a| el.str_attr(a).filter(|s| !s.trim().is_empty())).unwrap_or_default();
        let mut node = Node::container(kind, &clean_name(&name).chars().take(60).collect::<String>(), el.frame().unwrap_or_default());
        if el.bool_attr("AXEnabled") != Some(false) {
            node.action = Some("click");
        }
        node.el = Some(el);
        node
    }
    let bar = El::app(pid).el_attr("AXExtrasMenuBar")?;
    let mut list = Node::container("menu bar", "", bar.frame().unwrap_or_default());
    for item in bar.els_attr("AXChildren") {
        let menus = item.els_attr("AXChildren").into_iter().filter(|c| c.role() == "AXMenu");
        let commands: Vec<Node> = menus.flat_map(|m| m.els_attr("AXChildren")).map(|c| entry(c, "menu item")).filter(|n| !n.name.is_empty()).collect();
        let mut node = entry(item, "status item");
        node.children = commands;
        list.children.push(node);
    }
    if list.children.is_empty() {
        return None;
    }
    let mut all = vec![list];
    for panel in El::app(pid).els_attr("AXWindows").into_iter().take(4) {
        let title = panel.str_attr("AXTitle").unwrap_or_default();
        let mut walk = Walk::new(Rect::huge(), false, 0.4);
        all.push(tree_of(&panel, "panel", &title, &mut walk));
    }
    Some(all)
}

/// The open and save helper working for this app. There is one per app that has
/// shown a box, so the name alone does not pick it.
fn panel_helper(app: i32) -> Option<i32> {
    type Responsible = unsafe extern "C" fn(i32) -> i32;
    static RESPONSIBLE: OnceLock<Option<Responsible>> = OnceLock::new();
    let responsible = (*RESPONSIBLE.get_or_init(|| unsafe {
        let found = libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_get_pid_responsible_for_pid".as_ptr());
        (!found.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, Responsible>(found))
    }))?;
    let mut pids = [0i32; 4096];
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), std::mem::size_of_val(&pids) as i32) };
    pids.iter().take(listed.max(0) as usize).copied().find(|&p| {
        // The kernel keeps only the first 31 characters of the name.
        let mut name = [0u8; 64];
        let len = unsafe { libc::proc_name(p, name.as_mut_ptr().cast(), name.len() as u32) };
        name[..(len.max(0) as usize).min(name.len())].starts_with(b"com.apple.appkit.xpc.openAndSa")
            && unsafe { responsible(p) } == app
    })
}

/// The part of a file dialog under a point. Accessibility's own hit test stops
/// at the sheet, though every part below it is listed with its frame.
fn part_at(panel: &El, x: i32, y: i32) -> El {
    let covers = |e: &El| e.frame().is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom);
    let mut at = panel.clone();
    for _ in 0..16 {
        let mut under: Vec<El> = at.els_attr("AXChildren").into_iter().take(600).filter(|c| covers(c)).collect();
        if under.is_empty() {
            break;
        }
        // A list's columns lie over its rows, and the row is what gets picked.
        if let Some(i) = under.iter().position(|c| matches!(c.role().as_str(), "AXRow" | "AXOutlineRow")) {
            return under.swap_remove(i);
        }
        let i = under.iter().position(|c| c.role() != "AXColumn").unwrap_or(0);
        at = under.swap_remove(i);
    }
    at
}

fn open_button(el: &El, depth: u8) -> Option<El> {
    if el.str_attr("AXIdentifier").as_deref() == Some("OKButton") {
        return Some(el.clone());
    }
    if depth > 14 {
        return None;
    }
    el.els_attr("AXChildren").into_iter().take(100).find_map(|c| open_button(&c, depth + 1))
}

/// A background click inside a file dialog. Another process draws its contents
/// and posted mouse events never reach it, but Accessibility does. `Ok(None)`
/// means this is not such a click and the usual path should take it.
pub fn panel_click(start: &El, by_point: Option<(i32, i32)>, clicks: u32) -> Result<Option<&'static str>, String> {
    let mut above = Some(start.clone());
    let panel = loop {
        let Some(el) = above else { return Ok(None) };
        if file_panel(&el) {
            break el;
        }
        above = el.parent();
    };
    let part = match by_point {
        Some((x, y)) => part_at(&panel, x, y),
        None => start.clone(),
    };
    let mut row = Some(part.clone());
    while row.as_ref().is_some_and(|e| !matches!(e.role().as_str(), "AXRow" | "AXOutlineRow" | "AXSheet" | "AXWindow")) {
        row = row.and_then(|e| e.parent());
    }
    let row = row.filter(|e| matches!(e.role().as_str(), "AXRow" | "AXOutlineRow"));
    // Gone means the dialog closed, or the list moved on to another folder.
    let gone = |el: &El| {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while !el.role().is_empty() {
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        true
    };
    // Icon and column views have no rows; their items are picked in the list.
    let item = match &row {
        Some(row) => {
            if row.bool_attr("AXSelected") != Some(true) {
                row.set_bool("AXSelected", true).map_err(|e| format!("[FAILED: no_effect] the row could not be selected: {e}"))?;
            }
            Some((row.clone(), "selected the row", "selected the row and pressed Open"))
        }
        None => match select_item(&part) {
            Some(done) => {
                done.map_err(|e| format!("[FAILED: no_effect] {e}"))?;
                Some((part.clone(), "selected the item", "selected the item and pressed Open"))
            }
            None => None,
        },
    };
    if let Some((picked, chosen, opened)) = item {
        if clicks < 2 {
            return Ok(Some(chosen));
        }
        let open = open_button(&panel, 0).or_else(|| panel.el_attr("AXDefaultButton"));
        let Some(open) = open else { return Err("[FAILED: no_effect] it is selected but the dialog has no Open button.".into()) };
        if open.bool_attr("AXEnabled") == Some(false) {
            return Err("[FAILED: no_effect] it is selected but Open is greyed out for it.".into());
        }
        // The press reports failure when the dialog closes under it.
        let pressed = open.perform("AXPress");
        return if gone(&picked) || pressed.is_ok() {
            Ok(Some(opened))
        } else {
            Err("[FAILED: no_effect] it is selected but Open did nothing.".into())
        };
    }
    match part.role().as_str() {
        "AXTextField" | "AXSearchField" | "AXComboBox" => {
            part.set_bool("AXFocused", true).map_err(|e| format!("[FAILED: no_effect] the field did not take focus: {e}"))?;
            Ok(Some("focused the field"))
        }
        _ if part.actions().iter().any(|a| a == "AXPress") => {
            let pressed = part.perform("AXPress");
            if pressed.is_ok() || gone(&part) {
                Ok(Some("pressed it"))
            } else {
                Err("[FAILED: no_effect] the control did not take the press.".into())
            }
        }
        _ => Ok(None),
    }
}

/// For `clicks == 2 || clicks == 3`, returns `Err` so the caller synthesizes true `clickCount == 2/3`
/// via `CGEventPostToPid` instead of flat `AXPress` loops.
pub fn background_click_multi(
    target: Option<&El>,
    pid: Option<i32>,
    x: i32,
    y: i32,
    right: bool,
    clicks: u32,
) -> Result<String, String> {
    require_trust()?;
    let count = clicks.max(1);
    let resolved: El = match target {
        Some(e) => e.clone(),
        None => match pid.filter(|p| *p > 0) {
            Some(p) => element_at_pid(p, x, y)?,
            None => element_at(x, y)?,
        },
    };
    if !right && count == 2 {
        if let Some(done) = open_item(&resolved) {
            done?;
            return Ok("AXOpen".into());
        }
    }
    if !right && (count == 2 || count == 3) {
        return Err(format!("background multi-click ({count}x) requires CGEventPostToPid clickCount synthesis"));
    }
    let mut method = String::new();
    for i in 0..count {
        if crate::interrupt::check_interrupt().is_err() {
            return Err("aborted_by_user".into());
        }
        let step_el = if i > 0 && count > 3 {
            pid.filter(|p| *p > 0)
                .and_then(|p| element_at_pid(p, x, y).ok())
                .unwrap_or_else(|| resolved.clone())
        } else {
            resolved.clone()
        };
        method = background(Some(&step_el), x, y, &BgAct::Click { right })?;
        if i + 1 < count {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    Ok(method)
}

/// `[W39-01]` Snapshots open modals (`AXSheet`, `AXDialog`, `AXPopover`, alert banners) for `pid`.
pub fn modal_stack_snapshot(pid: i32) -> Vec<String> {
    if pid <= 0 || !trusted() {
        return Vec::new();
    }
    let app = El::app(pid);
    let mut modals = Vec::new();
    for w in app.els_attr("AXWindows") {
        let role = w.role();
        let sub = w.str_attr("AXSubrole").unwrap_or_default();
        if matches!(role.as_str(), "AXSheet" | "AXDialog" | "AXPopover")
            || matches!(sub.as_str(), "AXDialog" | "AXSystemDialog" | "AXSheet")
        {
            let title = w.str_attr("AXTitle").unwrap_or_default();
            modals.push(format!("{role}:{}", if title.is_empty() { sub } else { title }));
        }
        for c in w.els_attr("AXChildren") {
            let cr = c.role();
            if matches!(cr.as_str(), "AXSheet" | "AXDialog" | "AXPopover") {
                let title = c
                    .str_attr("AXTitle")
                    .or_else(|| c.str_attr("AXDescription"))
                    .unwrap_or_default();
                modals.push(format!("{cr}:{title}"));
            }
        }
    }
    modals
}

/// `[W39-01]` Attempts background modal dismissal on `pid` by pressing `AXCancelButton` or a
/// `"Cancel"` button inside any open `AXSheet`/`AXDialog` without stealing focus.
pub fn dismiss_modal_cancel_bg(pid: i32) -> bool {
    if pid <= 0 || !trusted() {
        return false;
    }
    fn find_cancel_btn(el: &El, depth: u8) -> Option<El> {
        if depth > 5 {
            return None;
        }
        if let Some(cb) = el.el_attr("AXCancelButton") {
            return Some(cb);
        }
        if el.role() == "AXButton" {
            let t = el
                .str_attr("AXTitle")
                .or_else(|| el.str_attr("AXDescription"))
                .unwrap_or_default();
            if t.eq_ignore_ascii_case("cancel") || t.eq_ignore_ascii_case("close") || t.eq_ignore_ascii_case("dismiss") {
                return Some(el.clone());
            }
        }
        for c in el.els_attr("AXChildren").into_iter().take(40) {
            if let Some(hit) = find_cancel_btn(&c, depth + 1) {
                return Some(hit);
            }
        }
        None
    }
    let app = El::app(pid);
    for w in app.els_attr("AXWindows") {
        for c in w.els_attr("AXChildren") {
            let cr = c.role();
            if matches!(cr.as_str(), "AXSheet" | "AXDialog" | "AXPopover") {
                if let Some(btn) = find_cancel_btn(&c, 0) {
                    if btn.perform("AXPress").is_ok() {
                        return true;
                    }
                }
            }
        }
        let sub = w.str_attr("AXSubrole").unwrap_or_default();
        if matches!(w.role().as_str(), "AXSheet" | "AXDialog") || sub == "AXDialog" {
            if let Some(btn) = find_cancel_btn(&w, 0) {
                if btn.perform("AXPress").is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

/// `[W39-01]` Reads a status-bar / toolbar zoom percentage (e.g. `"100%"`, `"180%"`) from `pid`.
pub fn read_zoom_percent(pid: i32) -> Option<String> {
    if pid <= 0 || !trusted() {
        return None;
    }
    fn scan_zoom(el: &El, depth: u8) -> Option<String> {
        if depth > 4 {
            return None;
        }
        let role = el.role();
        if matches!(role.as_str(), "AXStaticText" | "AXButton" | "AXSlider" | "AXTextField") {
            for attr in ["AXValue", "AXTitle", "AXDescription"] {
                if let Some(s) = el.str_attr(attr) {
                    let trimmed = s.trim();
                    if let Some(num) = trimmed.strip_suffix('%') {
                        if !num.is_empty() && num.len() <= 4 && num.chars().all(|c| c.is_ascii_digit()) {
                            return Some(trimmed.to_string());
                        }
                    }
                }
            }
        }
        for c in el.els_attr("AXChildren").into_iter().take(48) {
            if let Some(z) = scan_zoom(&c, depth + 1) {
                return Some(z);
            }
        }
        None
    }
    let app = El::app(pid);
    for w in app.els_attr("AXWindows").into_iter().take(2) {
        if let Some(z) = scan_zoom(&w, 0) {
            return Some(z);
        }
    }
    None
}

#[cfg(test)]
mod readout_tests {
    use super::*;

    #[test]
    fn a_readout_keeps_what_it_says_and_a_new_number_changes_the_window() {
        let display = |says: &str| {
            let mut area = Node::container("scroll area", "", Rect::default());
            let mut label = Node::container("text", "Edit field", Rect::default());
            label.value = Some(says.into());
            area.take_reading(&mut label);
            area.name = label.name;
            assert_eq!(area.value.as_deref(), Some(says), "folding the label keeps the number");
            let mut window = Node::container("window", "Calculator", Rect::default());
            window.children.push(area);
            window.fingerprint()
        };
        assert_eq!(display("7"), display("7"), "a window that says the same is the same");
        assert_ne!(display("7"), display("78"));
    }
}

#[cfg(test)]
mod value_tests {
    #[test]
    fn a_value_that_lands_late_is_not_called_ignored() {
        let mut reads = 0;
        assert!(super::value_took("new", || {
            reads += 1;
            if reads > 3 { "new".into() } else { "old".into() }
        }));
        assert!(!super::value_took("new", || "old".into()));
    }
}

#[cfg(test)]
mod press_tests {
    use super::*;

    #[test]
    fn a_press_the_app_is_still_working_on_is_not_pressed_again() {
        assert!(taken(kAXErrorSuccess, Duration::ZERO));
        assert!(taken(-25204, Duration::from_millis(1500)));
        // Refused at once: nothing was done, so another way may be tried.
        assert!(!taken(-25204, Duration::from_millis(3)));
        // Finder's answer to every open it carries out.
        assert!(taken(-25205, Duration::from_millis(1)));
        assert!(!taken(-25206, Duration::from_millis(1500)));
    }

    #[test]
    fn a_file_name_is_picked_but_a_button_and_a_text_field_are_used_directly() {
        let has = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // As Finder reports a name in list view, and the date beside it.
        assert!(!works_alone("AXTextField", &has(&["AXOpen", "AXShowMenu", "AXConfirm"])));
        assert!(!works_alone("AXStaticText", &has(&[])));
        assert!(!works_alone("AXImage", &has(&["AXOpen", "AXShowMenu"])));
        // A folder's arrow, and a field someone types into.
        assert!(works_alone("AXDisclosureTriangle", &has(&["AXPress"])));
        assert!(works_alone("AXTextField", &has(&["AXConfirm"])));
    }

    #[test]
    fn covered_needs_the_whole_rect_and_counts_windows_together() {
        let r = |l, t, rr, b| Rect { left: l, top: t, right: rr, bottom: b };
        let halves = [r(0, 0, 50, 100), r(50, 0, 100, 100)];
        assert!(covered(r(20, 20, 80, 80), &halves), "two windows side by side hide what neither does alone");
        assert!(!covered(r(20, 20, 80, 80), &halves[..1]));
        assert!(!covered(r(20, 20, 101, 80), &halves), "a sliver showing keeps it");

        let mut win = Node::container("window", "w", r(0, 0, 200, 100));
        win.children = vec![Node::container("button", "under", r(10, 10, 40, 40)), Node::container("button", "shows", r(150, 10, 190, 40))];
        for c in &mut win.children {
            c.action = Some("click");
        }
        let mut labels = Vec::new();
        assign_labels(&mut win, &mut labels);
        assert_eq!(drop_covered(&mut win, &halves), 1);
        assert_eq!(win.children.len(), 1);
        assert_eq!(win.children[0].name, "shows");
        assert_eq!(labels.len(), 2, "the hidden button keeps its id");
    }
}
