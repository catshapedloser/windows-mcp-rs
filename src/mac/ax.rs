//! macOS Accessibility (AX) client: element wrapper, tree walk, rendering, background actions.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::ffi::*;
use crate::util::clean_name;

// ------------------------------------------------------------------ geometry

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
];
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
    pub unsafe fn retained(r: CFTypeRef) -> Option<El> {
        if is_type(r, AXUIElementGetTypeID()) {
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
            Some(v) => unsafe { array_items(v.get()).into_iter().filter_map(|x| El::retained(x)).collect() },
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
        let k = cfstr(action);
        let r = unsafe { AXUIElementPerformAction(self.0, k.get()) };
        if r == kAXErrorSuccess {
            Ok(())
        } else {
            Err(format!("{action} failed (AXError {r})"))
        }
    }
    pub fn set(&self, attr: &str, v: CFTypeRef) -> Result<(), String> {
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
        let items = unsafe { array_items(a.get()) };
        let title = items.get(0).and_then(|&v| unsafe { to_string(v) }).unwrap_or_default();
        let full = items.get(1).and_then(|&v| unsafe { to_bool(v) }).unwrap_or(false);
        let min = items.get(2).and_then(|&v| unsafe { to_bool(v) }).unwrap_or(false);
        let frame = match (items.get(3), items.get(4)) {
            (Some(&p), Some(&s)) => unsafe {
                match (ax_point(p), ax_size(s)) {
                    (Some(pt), Some(sz)) => Some(Rect::from_cg(CGRect { origin: pt, size: sz })),
                    _ => None,
                }
            },
            _ => None,
        };
        (title, full, min, frame)
    }
    pub fn window_id(&self) -> Option<u32> {
        let mut id = 0u32;
        let r = unsafe { _AXUIElementGetWindow(self.0, &mut id) };
        if r == kAXErrorSuccess && id != 0 {
            Some(id)
        } else {
            None
        }
    }
    pub fn parent(&self) -> Option<El> {
        self.el_attr("AXParent")
    }
    pub fn same(&self, o: &El) -> bool {
        unsafe { CFEqual(self.0, o.0) != 0 }
    }
}

pub unsafe fn ax_point(v: CFTypeRef) -> Option<CGPoint> {
    if !is_type(v, AXValueGetTypeID()) || AXValueGetType(v) != kAXValueCGPointType {
        return None;
    }
    let mut p = CGPoint::default();
    if AXValueGetValue(v, kAXValueCGPointType, &mut p as *mut _ as *mut _) != 0 {
        Some(p)
    } else {
        None
    }
}

pub unsafe fn ax_size(v: CFTypeRef) -> Option<CGSize> {
    if !is_type(v, AXValueGetTypeID()) || AXValueGetType(v) != kAXValueCGSizeType {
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
    fn exhausted(&mut self) -> bool {
        if self.visited >= self.max_visit || Instant::now() >= self.deadline {
            self.truncated = true;
            true
        } else {
            false
        }
    }
}

const SKIP_ROLES: &[&str] = &["AXScrollBar", "AXSplitter", "AXGrowArea", "AXValueIndicator", "AXRuler", "AXRulerMarker", "AXUnknown"];

struct Vals(Vec<CFTypeRef>, Cf);

fn fetch(el: &El) -> Option<Vals> {
    let mut out: CFArrayRef = std::ptr::null();
    let r = unsafe { AXUIElementCopyMultipleAttributeValues(el.0, walk_attrs(), 0, &mut out) };
    if r != kAXErrorSuccess || out.is_null() {
        return None;
    }
    let a = Cf(out);
    let items = unsafe { array_items(a.get()) };
    let items = items
        .into_iter()
        .map(|v| unsafe {
            if is_type(v, AXValueGetTypeID()) && AXValueGetType(v) == kAXValueAXErrorType {
                std::ptr::null()
            } else {
                v
            }
        })
        .collect();
    Some(Vals(items, a))
}

impl Vals {
    fn s(&self, i: usize) -> String {
        self.0.get(i).and_then(|v| unsafe { to_string(*v) }).unwrap_or_default()
    }
    fn b(&self, i: usize) -> Option<bool> {
        self.0.get(i).and_then(|v| unsafe { to_bool(*v) })
    }
    fn raw(&self, i: usize) -> CFTypeRef {
        self.0.get(i).copied().unwrap_or(std::ptr::null())
    }
    fn rect(&self) -> Option<Rect> {
        let p = unsafe { ax_point(self.raw(A_POS)) }?;
        let s = unsafe { ax_size(self.raw(A_SIZE)) }?;
        Some(Rect::from_cg(CGRect { origin: p, size: s }))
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

fn make_node(el: &El, v: &Vals, w: &Walk) -> Option<Node> {
    let role = v.s(A_ROLE);
    let hidden = v.b(A_HIDDEN).unwrap_or(false);
    let raw_rect = v.rect().unwrap_or_default();
    if should_prune_subtree(&role, hidden, raw_rect, w.clip) {
        return None;
    }
    let rect = raw_rect.intersect(&w.clip);
    let subrole = v.s(A_SUBROLE);
    let title = clean_name(&v.s(A_TITLE));
    let mut name = if !title.is_empty() { title } else { clean_name(&v.s(A_DESC)) };
    let value_raw = v.raw(A_VALUE);
    let secure = subrole == "AXSecureTextField";
    let is_text_role = matches!(role.as_str(), "AXStaticText" | "AXHeading");
    let needs_value_str = (name.is_empty() && is_text_role)
        || role == "AXComboBox"
        || (!secure
            && matches!(
                role.as_str(),
                "AXTextField"
                    | "AXTextArea"
                    | "AXSearchField"
                    | "AXPopUpButton"
                    | "AXMenuButton"
                    | "AXDateField"
                    | "AXTimeField"
            ));
    let value_str = if needs_value_str { unsafe { to_string(value_raw) } } else { None };
    if name.is_empty() && is_text_role {
        name = clean_name(value_str.as_deref().unwrap_or(""));
    }
    if name.is_empty() && matches!(role.as_str(), "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") {
        name = clean_name(&v.s(A_PLACEHOLDER));
    }
    let enabled = v.b(A_ENABLED).unwrap_or(true);
    let visible = !rect.empty();
    let mut action = if enabled && visible { action_for(&role, &subrole, value_str.is_some()) } else { None };
    if role == "AXScrollArea" || (role == "AXWebArea" && visible) {
        action = Some("scroll");
    }
    if subrole == "AXSeparatorDockItem" {
        action = None;
    }
    if role == "AXRow" && v.b(A_SELECTED).is_none() {
        action = None;
    }
    let value = match role.as_str() {
        "AXCheckBox" | "AXSwitch" | "AXToggle" | "AXRadioButton" => unsafe { to_f64(value_raw) }.map(|d| {
            match d as i64 {
                0 => "off",
                1 => "on",
                _ => "mixed",
            }
            .to_string()
        }),
        "AXSlider" | "AXStepper" | "AXIncrementor" | "AXLevelIndicator" | "AXProgressIndicator" => unsafe { to_f64(value_raw) }.map(|d| format!("{d}")),
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXPopUpButton" | "AXMenuButton" | "AXDateField" | "AXTimeField" if !secure => value_str.filter(|s| !s.trim().is_empty() && clean_name(s) != name).map(|s| crate::util::field_value(&s, clean_name(&s))),
        _ => None,
    };
    let text_only = action.is_none() && visible && !name.is_empty() && (is_text_role || (w.dom && role == "AXImage"));
    Some(Node {
        kind: kind_of(&role, &subrole, &v.s(A_ROLEDESC)),
        role,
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
}

fn children_of(el: &El, role: &str) -> Vec<El> {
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

fn has_action(n: &Node) -> bool {
    n.action.is_some() || n.children.iter().any(has_action)
}

/// Walks `el`'s children into `parent`, collapsing unnamed structure (same rules as the Windows UIA walk).
pub fn walk_children(el: &El, parent: &mut Node, w: &mut Walk, depth: usize) {
    if depth > w.max_depth || w.exhausted() {
        return;
    }
    let kids = children_of(el, &parent.role);
    for c in kids {
        if w.exhausted() {
            return;
        }
        w.visited += 1;
        let Some(v) = fetch(&c) else { continue };
        let selected = v.b(A_SELECTED).unwrap_or(false);
        let Some(mut node) = make_node(&c, &v, w) else { continue };
        drop(v);
        // Closed menus under menu bar items: only walk an open one (reuse already-fetched AXSelected).
        if node.role == "AXMenuBarItem" {
            if selected {
                for m in c.els_attr("AXChildren") {
                    let mut mw = Walk { clip: Rect::huge(), dom: false, max_depth: 3, deadline: w.deadline, visited: 0, max_visit: 400, truncated: false };
                    let mut mn = Node::container("menu", "", Rect::default());
                    mn.role = "AXMenu".into();
                    walk_children(&m, &mut mn, &mut mw, 0);
                    node.children.extend(mn.children);
                }
            }
            parent.children.push(node);
            continue;
        }
        if !is_leaf_role(&node.role, !node.name.is_empty()) {
            walk_children(&c, &mut node, w, depth + 1);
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
            parent.children.append(&mut node.children);
            continue;
        }
        if node.text_only && parent.action.is_some() && parent.name.contains(&node.name) {
            continue;
        }
        // A button's own static-text label adds nothing.
        if node.action.is_some() && node.name.is_empty() && node.children.len() == 1 && node.children[0].text_only {
            node.name = node.children.remove(0).name;
        }
        parent.children.push(node);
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
    root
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

pub fn assign_labels(n: &mut Node, out: &mut Vec<Label>) {
    if n.action.is_some() {
        n.label = Some(out.len());
        out.push(Label { pt: n.center, el: n.el.clone(), name: n.name.clone() });
    }
    for c in n.children.iter_mut() {
        assign_labels(c, out);
    }
}

#[derive(Clone)]
pub struct Label {
    pub pt: (i32, i32),
    pub el: Option<El>,
    pub name: String,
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

/// Writes one formatted UI-tree line directly into `out` without intermediate `String` allocations.
fn write_line(n: &Node, out: &mut String) {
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
        let _ = write!(out, "  [id:{l}]");
    }
    if let Some(a) = n.action {
        out.push_str("  [action: ");
        out.push_str(a);
        out.push(']');
    }
    if let Some(v) = &n.value {
        if crate::util::full_values() {
            let _ = write!(out, "  [value:{v:?}]");
        } else {
            out.push_str("  [value:\"");
            write_escaped_quotes(v, out);
            out.push_str("\"]");
        }
    }
    if n.focused {
        out.push_str("  [focused]");
    }
}

fn render_inner(n: &Node, prefix: &mut String, last: bool, root: bool, out: &mut String, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    if !root {
        out.push_str(prefix);
        out.push_str(if last { "└── " } else { "├── " });
    }
    write_line(n, out);
    out.push('\n');
    let k = n.children.len();
    if k == 0 || *budget == 0 {
        return;
    }
    let prev_len = prefix.len();
    if !root {
        prefix.push_str(if last { "    " } else { "│   " });
    }
    for (i, c) in n.children.iter().enumerate() {
        render_inner(c, prefix, i + 1 == k, false, out, budget);
        if *budget == 0 {
            break;
        }
    }
    prefix.truncate(prev_len);
}

pub fn render(n: &Node, prefix: &str, last: bool, root: bool, out: &mut String, budget: &mut usize) {
    let mut prefix_buf = String::with_capacity(prefix.len() + 128);
    prefix_buf.push_str(prefix);
    render_inner(n, &mut prefix_buf, last, root, out, budget);
}

pub fn flatten<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    for c in &n.children {
        if c.action.is_some() || c.text_only {
            out.push(c);
        }
        flatten(c, out);
    }
}

pub fn render_flat(nodes: &[&Node], indent: &str, budget: usize) -> String {
    let k = nodes.len().min(budget);
    let mut s = String::with_capacity(k.saturating_mul(96));
    for (i, n) in nodes.iter().take(k).enumerate() {
        s.push_str(indent);
        s.push_str(if i + 1 == k { "└── " } else { "├── " });
        write_line(n, &mut s);
        s.push('\n');
    }
    s
}

// ------------------------------------------------------------------ 150ms AX snapshot cache

/// Short-TTL AX UI-tree snapshot cache (150ms), invalidated immediately on any mutating UI action.
pub const SNAPSHOT_CACHE_TTL: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotCacheKey {
    pub region: Rect,
    pub use_dom: bool,
    pub full_values: bool,
    pub focused_window_id: Option<u32>,
}

#[derive(Clone)]
pub struct CachedAxSnapshot {
    pub tree_txt: String,
    pub labels: Arc<Vec<Label>>,
}

struct CacheEntry {
    ts: Instant,
    key: SnapshotCacheKey,
    snapshot: CachedAxSnapshot,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
static SNAPSHOT_CACHE_GEN: AtomicU64 = AtomicU64::new(0);

/// Returns the current cache invalidation generation; pass to `put_cached_snapshot` to prevent stale writes.
pub fn snapshot_cache_gen() -> u64 {
    SNAPSHOT_CACHE_GEN.load(Ordering::SeqCst)
}

/// Looks up a fresh (<150ms) AX snapshot matching `key`.
pub fn get_cached_snapshot(key: &SnapshotCacheKey) -> Option<CachedAxSnapshot> {
    let cache = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    let g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref entry) = *g {
        if entry.ts.elapsed() < SNAPSHOT_CACHE_TTL && &entry.key == key {
            return Some(entry.snapshot.clone());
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
    *g = Some(CacheEntry {
        ts: Instant::now(),
        key,
        snapshot: CachedAxSnapshot { tree_txt, labels },
    });
}

/// Immediately invalidates the AX snapshot cache (called on Click, Type, Scroll, Shortcut, App, Move-drag, MultiSelect, MultiEdit).
pub fn invalidate_snapshot_cache() {
    SNAPSHOT_CACHE_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(cache) = SNAPSHOT_CACHE.get() {
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }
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
pub fn find_role(el: &El, role: &str, max_nodes: usize) -> Option<El> {
    let mut q = std::collections::VecDeque::new();
    q.push_back(el.clone());
    let mut n = 0;
    while let Some(e) = q.pop_front() {
        n += 1;
        if n > max_nodes {
            break;
        }
        if e.role() == role {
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
            for el in ancestors(start, 3) {
                let acts = el.actions();
                let has = |a: &str| acts.iter().any(|x| x == a);
                if *right {
                    if has("AXShowMenu") && el.perform("AXShowMenu").is_ok() {
                        return Ok("AXShowMenu".into());
                    }
                    continue;
                }
                if has("AXPress") && el.perform("AXPress").is_ok() {
                    return Ok("AXPress".into());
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
                let now = el.str_attr("AXValue").unwrap_or_default();
                if now != new {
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
                let next = (cur - *amount as f64 * 0.05).clamp(0.0, 1.0);
                if (next - cur).abs() < 1e-9 {
                    return Ok("AXScrollBar (already at the end)".into());
                }
                let v = cfnum(next);
                if bar.set("AXValue", v.get()).is_ok() {
                    return Ok("AXScrollBar".into());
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
        render(&root, "", true, true, &mut out, &mut budget);
        assert!(out.starts_with("desktop\n"));
        assert!(out.contains("window \"Window '#0'\""));
        assert!(out.contains("[id:0]  [action: click]  [value:\"val 'quoted'\"]  [focused]"));
        assert!(out.contains("└── window \"Window '#2'\""));

        let mut flat = Vec::new();
        flatten(&root, &mut flat);
        assert_eq!(flat.len(), 15);
        let flat_out = render_flat(&flat, "    ", 10);
        assert_eq!(flat_out.lines().count(), 10);
        assert!(flat_out.lines().last().unwrap().starts_with("    └── "));
    }

    #[test]
    fn test_walk_windows_parallel_preserves_order_and_runs_concurrently() {
        let t0 = Instant::now();
        let results = walk_windows_parallel(vec![0usize, 1, 2, 3], |idx| {
            std::thread::sleep(Duration::from_millis(40));
            (Node::container("window", &format!("Win-{idx}"), Rect::default()), idx == 2)
        });
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(results.len(), 4);
        for (i, (n, trunc)) in results.iter().enumerate() {
            assert_eq!(n.name, format!("Win-{i}"));
            assert_eq!(*trunc, i == 2);
        }
        assert!(elapsed_ms < 140, "expected parallel execution (<140ms), got {elapsed_ms}ms");
    }

    #[test]
    fn test_snapshot_cache_hit_key_isolation_invalidation_and_ttl() {
        invalidate_snapshot_cache();
        let key1 = SnapshotCacheKey {
            region: Rect { left: 0, top: 0, right: 1920, bottom: 1080 },
            use_dom: false,
            full_values: false,
            focused_window_id: Some(42),
        };
        let key_dom = SnapshotCacheKey { use_dom: true, ..key1.clone() };
        let key_full = SnapshotCacheKey { full_values: true, ..key1.clone() };
        let key_win = SnapshotCacheKey { focused_window_id: Some(99), ..key1.clone() };

        assert!(get_cached_snapshot(&key1).is_none());

        let g0 = snapshot_cache_gen();
        let labels = Arc::new(vec![Label { pt: (10, 20), el: None, name: "Save".into() }]);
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
}
