//! UI Automation tree capture. One IUIAutomation + reusable IUIAutomationCacheRequests; each window
//! subtree is fetched with a single BuildUpdatedCache cross-process call, then walked locally with
//! pruning (offscreen/invisible filtered server-side, empty unnamed containers collapsed,
//! duplicate bounding boxes merged, depth cap).

use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Accessibility::*;

use crate::util::clean_name;

/// Best effort target for a preview ring on a worker or a runtime thread.
pub fn element_rect_at_point(x:i32,y:i32) -> windows::core::Result<RECT> {
    use windows::Win32::System::Com::{CoInitializeEx,CoUninitialize,COINIT_MULTITHREADED};
    use windows::Win32::Foundation::{POINT,RPC_E_CHANGED_MODE};
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {unsafe {CoUninitialize()}}
        }
    }
    unsafe {
        let status=CoInitializeEx(None,COINIT_MULTITHREADED);
        if status != RPC_E_CHANGED_MODE {status.ok()?;}
        let _apartment=Apartment(status.is_ok());
        let auto:IUIAutomation=CoCreateInstance(&CUIAutomation,None,CLSCTX_INPROC_SERVER)?;
        auto.ElementFromPoint(POINT{x,y})?.CurrentBoundingRectangle()
    }
}

pub struct Uia {
    pub auto: IUIAutomation,
    tree_req: IUIAutomationCacheRequest,
    live_tree_req: IUIAutomationCacheRequest,
    find_req: IUIAutomationCacheRequest,
    doc_cond: IUIAutomationCondition,
}

const PROPS: &[UIA_PROPERTY_ID] = &[
    UIA_NamePropertyId,
    UIA_ControlTypePropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_AutomationIdPropertyId,
    UIA_LocalizedControlTypePropertyId,
    UIA_IsPasswordPropertyId,
    UIA_ValueValuePropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_IsScrollPatternAvailablePropertyId,
    UIA_ScrollVerticallyScrollablePropertyId,
    UIA_ScrollHorizontallyScrollablePropertyId,
    UIA_ScrollVerticalScrollPercentPropertyId,
    UIA_AcceleratorKeyPropertyId,
    UIA_ValueIsReadOnlyPropertyId,
];

fn variant_bool(b: bool) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = windows::Win32::Foundation::VARIANT_BOOL(if b { -1 } else { 0 });
    }
    v
}

fn variant_i32(i: i32) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = i;
    }
    v
}

fn variant_str(s: &str) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BSTR;
        inner.Anonymous.bstrVal = std::mem::ManuallyDrop::new(BSTR::from(s));
    }
    v
}

enum Val {
    B(bool),
    S(String),
    F(f64),
    I(i32),
    None,
}

fn get(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Val {
    unsafe {
        let Ok(mut v) = el.GetCachedPropertyValue(id) else { return Val::None };
        let inner = &*v.Anonymous.Anonymous;
        let out = match inner.vt {
            VT_BOOL => Val::B(inner.Anonymous.boolVal.0 != 0),
            VT_BSTR => Val::S((*inner.Anonymous.bstrVal).to_string()),
            VT_R8 => Val::F(inner.Anonymous.dblVal),
            VT_I4 => Val::I(inner.Anonymous.lVal),
            _ => Val::None,
        };
        let _ = VariantClear(&mut v);
        out
    }
}

fn gb(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> bool {
    matches!(get(el, id), Val::B(true))
}
fn gs(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> String {
    match get(el, id) {
        Val::S(s) => s,
        _ => String::new(),
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: String,
    pub name: String,
    pub rect: RECT,
    pub center: (i32, i32),
    pub action: Option<&'static str>,
    pub value: Option<String>,
    pub shortcut: Option<String>,
    pub scroll: Option<f64>,
    pub focused: bool,
    pub text_only: bool,
    /// action inferred only from a generic pattern on a container (Chromium clickable divs)
    pub weak: bool,
    pub label: Option<usize>,
    pub live: Option<IUIAutomationElement>,
    pub children: Vec<Node>,
}

pub struct WalkOpts {
    pub dom: bool,
    pub max_depth: usize,
    pub clip: RECT,
}

impl Uia {
    pub fn new() -> windows::core::Result<Uia> {
        unsafe {
            let auto: IUIAutomation = match CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) {
                Ok(a) => a,
                Err(_) => CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?,
            };
            let tree_req = auto.CreateCacheRequest()?;
            for p in PROPS {
                tree_req.AddProperty(*p)?;
            }
            tree_req.SetTreeScope(TreeScope_Subtree)?;
            let visible = auto.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &variant_bool(false))?;
            let filter = auto.CreateAndCondition(&auto.ControlViewCondition()?, &visible)?;
            tree_req.SetTreeFilter(&filter)?;
            tree_req.SetAutomationElementMode(AutomationElementMode_None)?;

            let live_tree_req = auto.CreateCacheRequest()?;
            for p in PROPS {
                live_tree_req.AddProperty(*p)?;
            }
            live_tree_req.SetTreeScope(TreeScope_Subtree)?;
            // Use ControlViewCondition without IsOffscreen filter so covered/minimized windows still return controls.
            live_tree_req.SetTreeFilter(&auto.ControlViewCondition()?)?;
            live_tree_req.SetAutomationElementMode(AutomationElementMode_Full)?;

            let find_req = auto.CreateCacheRequest()?;
            for p in [UIA_NamePropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_AutomationIdPropertyId, UIA_ValueValuePropertyId] {
                find_req.AddProperty(p)?;
            }
            let doc_cond = auto.CreateOrCondition(
                &auto.CreatePropertyCondition(UIA_AutomationIdPropertyId, &variant_str("RootWebArea"))?,
                &auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &variant_i32(UIA_DocumentControlTypeId.0))?,
            )?;
            Ok(Uia { auto, tree_req, live_tree_req, find_req, doc_cond })
        }
    }

    /// Fetch a whole window subtree in one cross-process call.
    pub fn window_tree(&self, hwnd: HWND, opts: &WalkOpts) -> Option<Node> {
        unsafe {
            let el = self.auto.ElementFromHandle(hwnd).ok()?;
            let root = el.BuildUpdatedCache(&self.tree_req).ok()?;
            let mut n = make_node(&root, opts, false)?;
            walk_children(&root, &mut n, opts, 1, false);
            Some(n)
        }
    }

    /// Fetch a single window subtree retaining live IUIAutomationElement handles so covered
    /// windows can be acted on by label without ElementFromPoint.
    pub fn window_tree_live(&self, hwnd: HWND, opts: &WalkOpts) -> Option<Node> {
        unsafe {
            let el = self.auto.ElementFromHandle(hwnd).ok()?;
            let root = el.BuildUpdatedCache(&self.live_tree_req).ok()?;
            let mut n = make_node(&root, opts, true)?;
            walk_children(&root, &mut n, opts, 1, true);
            Some(n)
        }
    }

    /// Fast zero-subtree lookup of the browser's RootWebArea bounding RECT (saves 120-600ms per CDP Snapshot).
    pub fn dom_rect_fast(&self, hwnd: HWND) -> Option<RECT> {
        unsafe {
            let el = self.auto.ElementFromHandle(hwnd).ok()?;
            let arr = el.FindAllBuildCache(TreeScope_Descendants, &self.doc_cond, &self.find_req).ok()?;
            let mut best: Option<(RECT, i64)> = None;
            for i in 0..arr.Length().unwrap_or(0) {
                let d = arr.GetElement(i).ok()?;
                let r = d.CachedBoundingRectangle().unwrap_or_default();
                let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                let is_root = gs(&d, UIA_AutomationIdPropertyId) == "RootWebArea";
                let score = area + if is_root { 1 << 40 } else { 0 };
                if area > 0 && best.as_ref().map(|b| score > b.1).unwrap_or(true) {
                    best = Some((r, score));
                }
            }
            best.map(|(r, _)| r)
        }
    }

    /// Locate the browser's web document (RootWebArea) inside a window and capture its subtree.
    pub fn dom_tree(&self, hwnd: HWND, opts_base: &WalkOpts) -> Option<(Node, RECT, String)> {
        unsafe {
            let el = self.auto.ElementFromHandle(hwnd).ok()?;
            let arr = el.FindAllBuildCache(TreeScope_Descendants, &self.doc_cond, &self.find_req).ok()?;
            let mut best: Option<(IUIAutomationElement, RECT, i64)> = None;
            for i in 0..arr.Length().unwrap_or(0) {
                let d = arr.GetElement(i).ok()?;
                let r = d.CachedBoundingRectangle().unwrap_or_default();
                let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                let is_root = gs(&d, UIA_AutomationIdPropertyId) == "RootWebArea";
                let score = area + if is_root { 1 << 40 } else { 0 };
                if area > 0 && best.as_ref().map(|b| score > b.2).unwrap_or(true) {
                    best = Some((d, r, score));
                }
            }
            let (doc, rect, _) = best?;
            let url = gs(&doc, UIA_ValueValuePropertyId);
            let opts = WalkOpts { dom: true, max_depth: opts_base.max_depth, clip: intersect(rect, opts_base.clip) };
            // find_req uses the default (full) element mode, so `doc` is a live element.
            let root = doc.BuildUpdatedCache(&self.tree_req).ok()?;
            let mut n = make_node(&root, &opts, false).unwrap_or(Node {
                kind: "document".into(),
                name: String::new(),
                rect,
                center: center(rect),
                action: Some("scroll"),
                value: None,
                shortcut: None,
                scroll: None,
                focused: false,
                text_only: false,
                weak: false,
                label: None,
                live: None,
                children: vec![],
            });
            walk_children(&root, &mut n, &opts, 1, false);
            Some((n, rect, url))
        }
    }

    pub fn focused_name(&self) -> Option<(String, String)> {
        unsafe {
            let el = self.auto.GetFocusedElement().ok()?;
            let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let kind = el.CurrentLocalizedControlType().map(|b| b.to_string()).unwrap_or_default();
            Some((name, kind))
        }
    }
}

fn center(r: RECT) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

pub fn intersect(a: RECT, b: RECT) -> RECT {
    RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) }
}

fn area(r: RECT) -> i64 {
    if r.right <= r.left || r.bottom <= r.top {
        0
    } else {
        (r.right - r.left) as i64 * (r.bottom - r.top) as i64
    }
}

fn kind_name(ct: UIA_CONTROLTYPE_ID, localized: &str) -> String {
    if !localized.is_empty() {
        return localized.to_string();
    }
    match ct {
        UIA_ButtonControlTypeId => "button",
        UIA_EditControlTypeId => "edit",
        UIA_HyperlinkControlTypeId => "link",
        UIA_TextControlTypeId => "text",
        UIA_DocumentControlTypeId => "document",
        UIA_WindowControlTypeId => "window",
        _ => "element",
    }
    .to_string()
}

unsafe fn make_node(el: &IUIAutomationElement, opts: &WalkOpts, keep_live: bool) -> Option<Node> {
    let ct = el.CachedControlType().unwrap_or(UIA_CustomControlTypeId);
    let raw_rect = el.CachedBoundingRectangle().unwrap_or_default();
    let rect = intersect(raw_rect, opts.clip);
    let name = clean_name(&el.CachedName().map(|b| b.to_string()).unwrap_or_default());
    let localized = el.CachedLocalizedControlType().map(|b| b.to_string()).unwrap_or_default();
    let enabled = gb(el, UIA_IsEnabledPropertyId);
    let focusable = gb(el, UIA_IsKeyboardFocusablePropertyId);
    let invoke = gb(el, UIA_IsInvokePatternAvailablePropertyId);
    let toggle = gb(el, UIA_IsTogglePatternAvailablePropertyId);
    let select = gb(el, UIA_IsSelectionItemPatternAvailablePropertyId);
    let expand = gb(el, UIA_IsExpandCollapsePatternAvailablePropertyId);
    let has_value = gb(el, UIA_IsValuePatternAvailablePropertyId);
    let readonly = gb(el, UIA_ValueIsReadOnlyPropertyId);
    let scroll_pat = gb(el, UIA_IsScrollPatternAvailablePropertyId);
    let vs = gb(el, UIA_ScrollVerticallyScrollablePropertyId);
    let hs = gb(el, UIA_ScrollHorizontallyScrollablePropertyId);
    let password = gb(el, UIA_IsPasswordPropertyId);

    let action: Option<&'static str> = if !enabled || (!keep_live && area(rect) == 0) {
        None
    } else {
        match ct {
            UIA_EditControlTypeId => Some("type"),
            UIA_ComboBoxControlTypeId => Some(if has_value && !readonly { "type" } else { "select" }),
            UIA_CheckBoxControlTypeId => Some("toggle"),
            UIA_RadioButtonControlTypeId | UIA_TabItemControlTypeId | UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_DataItemControlTypeId => {
                if invoke || select || toggle || focusable || expand { Some("select") } else { None }
            }
            UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId | UIA_MenuItemControlTypeId | UIA_HyperlinkControlTypeId => Some("click"),
            UIA_SliderControlTypeId | UIA_SpinnerControlTypeId => Some("adjust"),
            UIA_DocumentControlTypeId if has_value && !readonly && focusable => Some("type"),
            _ if toggle => Some("toggle"),
            _ if invoke => Some("click"),
            _ if expand => Some("expand"),
            _ if select => Some("select"),
            _ => None,
        }
    };
    let scrollable = scroll_pat && (vs || hs) && area(rect) > 0;
    let generic = matches!(ct, UIA_GroupControlTypeId | UIA_PaneControlTypeId | UIA_CustomControlTypeId | UIA_DocumentControlTypeId | UIA_TextControlTypeId | UIA_ImageControlTypeId | UIA_ListControlTypeId | UIA_TableControlTypeId | UIA_ToolBarControlTypeId);
    let weak = generic && action.is_some() && action != Some("type");
    let action = action.or(if scrollable { Some("scroll") } else { None });
    let is_text = opts.dom && ct == UIA_TextControlTypeId && !name.is_empty() && area(rect) > 0;
    let value = if has_value && !password {
        let v = clean_name(&gs(el, UIA_ValueValuePropertyId));
        if v.is_empty() || v == name { None } else { Some(crate::util::field_value(&v, v.clone())) }
    } else {
        None
    };
    let scroll = if scrollable && vs {
        match get(el, UIA_ScrollVerticalScrollPercentPropertyId) {
            Val::F(p) if p >= 0.0 => Some(p),
            _ => None,
        }
    } else {
        None
    };
    let shortcut = {
        let s = gs(el, UIA_AcceleratorKeyPropertyId);
        if s.is_empty() { None } else { Some(s) }
    };
    let _ = (Val::I(0), Val::None);
    Some(Node {
        kind: kind_name(ct, &localized),
        name,
        rect,
        center: center(rect),
        action,
        value,
        shortcut,
        scroll,
        focused: gb(el, UIA_HasKeyboardFocusPropertyId),
        text_only: is_text && action.is_none(),
        weak,
        label: None,
        live: if keep_live { Some(el.clone()) } else { None },
        children: Vec::new(),
    })
}

unsafe fn walk_children(el: &IUIAutomationElement, parent: &mut Node, opts: &WalkOpts, depth: usize, keep_live: bool) {
    if depth > opts.max_depth {
        return;
    }
    let Ok(arr) = el.GetCachedChildren() else { return };
    let n = arr.Length().unwrap_or(0);
    for i in 0..n {
        let Ok(c) = arr.GetElement(i) else { continue };
        let Some(mut node) = make_node(&c, opts, keep_live) else { continue };
        walk_children(&c, &mut node, opts, depth + 1, keep_live);
        if node.weak && node.action != Some("scroll") && node.children.iter().any(has_action) {
            node.action = None; // wrapper around real controls: not a target itself
        }
        let keep_self = node.action.is_some() || node.text_only;
        if !keep_self && node.children.is_empty() {
            continue; // empty container / invisible leaf
        }
        // Collapse unnamed (or duplicate-of-parent) structural containers into the parent.
        let dup_box = node.rect == parent.rect && (node.name.is_empty() || node.name == parent.name);
        if !keep_self && (node.name.is_empty() || dup_box || opts.dom) {
            parent.children.extend(node.children.drain(..));
            continue;
        }
        if keep_self && dup_box && parent.action.is_some() {
            parent.children.extend(node.children.drain(..));
            continue;
        }
        // Text inside an interactive element with the same text adds nothing.
        if node.text_only && parent.action.is_some() && parent.name.contains(&node.name) {
            continue;
        }
        parent.children.push(node);
    }
}

/// Assigns labels to interactive nodes (depth-first), collecting their centers and optional live elements.
pub fn assign_labels(
    n: &mut Node,
    out: &mut Vec<(i32, i32)>,
    boxes: &mut Vec<RECT>,
    els: &mut Vec<Option<IUIAutomationElement>>,
) {
    if n.action.is_some() {
        n.label = Some(out.len());
        out.push(n.center);
        boxes.push(n.rect);
        els.push(n.live.clone());
    }
    for c in n.children.iter_mut() {
        assign_labels(c, out, boxes, els);
    }
}

fn has_action(n: &Node) -> bool {
    n.action.is_some() || n.children.iter().any(has_action)
}

pub fn count(n: &Node) -> usize {
    1 + n.children.iter().map(count).sum::<usize>()
}

/// An id already says the element can be acted on, and these names say how.
/// Other languages keep the action spelled out.
fn goes_without_saying(kind: &str, action: &str) -> bool {
    matches!(
        (kind, action),
        ("button" | "split button" | "menu item" | "link", "click")
            | ("edit", "type")
            | ("check box", "toggle")
            | ("radio button" | "tab item" | "list item" | "tree item", "select")
    )
}

fn line(n: &Node) -> String {
    let mut s = String::new();
    if n.action.is_some() || n.text_only {
        s.push_str(&format!("({},{}) ", n.center.0, n.center.1));
    }
    s.push_str(&n.kind);
    if !n.name.is_empty() {
        s.push_str(&format!(" \"{}\"", n.name.replace('"', "'")));
    }
    if let Some(l) = n.label {
        s.push_str(&format!(" [id:{l}]"));
    }
    if let Some(a) = n.action.filter(|a| !goes_without_saying(&n.kind, a)) {
        s.push_str(&format!(" [action: {a}]"));
    }
    if let Some(v) = &n.value {
        s.push_str(&crate::util::render_value(v));
    }
    if let Some(p) = n.scroll {
        s.push_str(&format!(" [scroll:{:.0}%]", p));
    }
    if let Some(k) = &n.shortcut {
        s.push_str(&format!(" [shortcut:{k}]"));
    }
    if n.focused {
        s.push_str(" [focused]");
    }
    s
}

/// One line per element, a space deeper for each level down; stops after `budget` lines.
pub fn render(n: &Node, depth: usize, out: &mut String, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    out.extend(std::iter::repeat_n(' ', depth));
    out.push_str(&line(n));
    out.push('\n');
    for c in &n.children {
        render(c, depth + 1, out, budget);
    }
}

/// Flattens a DOM tree into one line per element (document reading order).
pub fn flatten<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    for c in &n.children {
        if c.action.is_some() || c.text_only {
            out.push(c);
        }
        flatten(c, out);
    }
}

pub fn render_flat(nodes: &[&Node], indent: &str, budget: usize) -> String {
    let mut s = String::new();
    let k = nodes.len().min(budget);
    for n in nodes.iter().take(k) {
        s.push_str(indent);
        s.push_str(&line(n));
        s.push('\n');
    }
    s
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

#[allow(dead_code)]
fn _iface_check(a: &IUIAutomation) -> windows::core::Result<IUIAutomation> {
    a.cast()
}

// ---------------------------------------------------------------- Background actions
// Drive the element under a point through UI Automation control patterns, so the real mouse,
// keyboard and foreground window are left alone. Callers fall back to SendInput on Err.

pub enum BgAct<'a> {
    Click,
    AddSelect,
    SetText { text: &'a str, clear: bool, at_start: bool, press_enter: bool },
    Scroll { horiz: bool, amount: i32 },
}

impl Uia {
    fn ancestors_at(&self, x: i32, y: i32, max: usize) -> Result<Vec<IUIAutomationElement>, String> {
        let el = unsafe {
            self.auto
                .ElementFromPoint(windows::Win32::Foundation::POINT { x, y })
                .map_err(|e| format!("no element at ({x},{y}): {e}"))?
        };
        self.ancestors_of(&el, max)
    }

    fn ancestors_of(&self, el: &IUIAutomationElement, max: usize) -> Result<Vec<IUIAutomationElement>, String> {
        unsafe {
            let walker = self.auto.ControlViewWalker().map_err(|e| e.to_string())?;
            let mut out = vec![el.clone()];
            let mut cur = el.clone();
            for _ in 0..max {
                let Ok(p) = walker.GetParentElement(&cur) else { break };
                let ct = p.CurrentControlType().map(|c| c.0).unwrap_or(0);
                if ct == UIA_WindowControlTypeId.0 || ct == UIA_DocumentControlTypeId.0 || ct == UIA_PaneControlTypeId.0 && out.len() > 1 {
                    break;
                }
                out.push(p.clone());
                cur = p;
            }
            Ok(out)
        }
    }

    pub fn background(&self, x: i32, y: i32, act: &BgAct) -> Result<String, String> {
        let el = unsafe {
            self.auto
                .ElementFromPoint(windows::Win32::Foundation::POINT { x, y })
                .map_err(|e| format!("no element at ({x},{y}): {e}"))?
        };
        self.background_el(&el, act)
    }

    /// Drives a specific UIA element directly through control patterns (works even when covered).
    pub fn background_el(&self, target: &IUIAutomationElement, act: &BgAct) -> Result<String, String> {
        unsafe {
            match act {
                BgAct::Click => {
                    for el in self.ancestors_of(target, 3)? {
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                            if p.Invoke().is_ok() {
                                return Ok("Invoke".into());
                            }
                        }
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                            if p.Toggle().is_ok() {
                                return Ok("Toggle".into());
                            }
                        }
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                            if p.Select().is_ok() {
                                return Ok("Select".into());
                            }
                        }
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                            let st = p.CurrentExpandCollapseState().unwrap_or(ExpandCollapseState_Collapsed);
                            let r = if st == ExpandCollapseState_Expanded { p.Collapse() } else { p.Expand() };
                            if r.is_ok() {
                                return Ok("ExpandCollapse".into());
                            }
                        }
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
                            let has = p.CurrentDefaultAction().map(|s| !s.is_empty()).unwrap_or(false);
                            if has && p.DoDefaultAction().is_ok() {
                                return Ok("DefaultAction".into());
                            }
                        }
                    }
                    Err("element has no invoke/toggle/select/expand/default action".into())
                }
                BgAct::AddSelect => {
                    for el in self.ancestors_of(target, 3)? {
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                            if p.AddToSelection().is_ok() {
                                return Ok("AddToSelection".into());
                            }
                            if p.Select().is_ok() {
                                return Ok("Select".into());
                            }
                        }
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                            if p.Toggle().is_ok() {
                                return Ok("Toggle".into());
                            }
                        }
                    }
                    Err("element has no SelectionItem/Toggle pattern".into())
                }
                BgAct::SetText { text, clear, at_start, press_enter } => {
                    let ancs = self.ancestors_of(target, 2)?;
                    for el in &ancs {
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                            if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                                continue;
                            }
                            let old = if *clear { String::new() } else { p.CurrentValue().map(|b| b.to_string()).unwrap_or_default() };
                            let new = if *clear { text.to_string() } else if *at_start { format!("{text}{old}") } else { format!("{old}{text}") };
                            if p.SetValue(&BSTR::from(new.as_str())).is_ok() {
                                if !*press_enter {
                                    return Ok("UIA ValuePattern.SetValue".into());
                                }
                                if let Some(how) = self.submit_enter_bg(el) {
                                    return Ok(format!("UIA SetValue+{how}"));
                                }
                                return Err("SetValue succeeded but background Enter submission was unavailable".into());
                            }
                        }
                    }
                    // WM_SETTEXT fallback for native Win32/WinForms edit controls without ValuePattern
                    for el in &ancs {
                        if let Ok(hwnd) = el.CurrentNativeWindowHandle() {
                            if !hwnd.is_invalid() && windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)).as_bool() {
                                if wm_set_text_bg(hwnd, text, *clear, *at_start) {
                                    if !*press_enter {
                                        return Ok("WM_SETTEXT".into());
                                    }
                                    if let Some(how) = self.submit_enter_bg(el) {
                                        return Ok(format!("WM_SETTEXT+{how}"));
                                    }
                                    return Err("WM_SETTEXT succeeded but background Enter submission was unavailable".into());
                                }
                            }
                        }
                    }
                    Err("element has no writable ValuePattern or native edit HWND".into())
                }
                BgAct::Scroll { horiz, amount } => {
                    let ancs = self.ancestors_of(target, 8)?;
                    for el in &ancs {
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) {
                            let can = if *horiz { p.CurrentHorizontallyScrollable() } else { p.CurrentVerticallyScrollable() };
                            if !can.map(|b| b.as_bool()).unwrap_or(false) {
                                continue;
                            }
                            let step = if *amount > 0 { ScrollAmount_SmallDecrement } else { ScrollAmount_SmallIncrement };
                            let mut ok = true;
                            for _ in 0..amount.unsigned_abs().max(1) {
                                let r = if *horiz { p.Scroll(step, ScrollAmount_NoAmount) } else { p.Scroll(ScrollAmount_NoAmount, step) };
                                ok &= r.is_ok();
                            }
                            if ok {
                                return Ok("UIA ScrollPattern".into());
                            }
                        }
                    }
                    // RangeValuePattern fallback (sliders, spinboxes, custom scrollbars)
                    for el in &ancs {
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId) {
                            if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                                continue;
                            }
                            let cur = p.CurrentValue().unwrap_or(0.0);
                            let min = p.CurrentMinimum().unwrap_or(0.0);
                            let max = p.CurrentMaximum().unwrap_or(100.0);
                            let step = p.CurrentSmallChange().ok().filter(|v| *v > 0.0).unwrap_or((max - min) / 20.0);
                            let next = (cur + (*amount as f64) * step).clamp(min, max);
                            if p.SetValue(next).is_ok() {
                                return Ok("UIA RangeValuePattern".into());
                            }
                        }
                    }
                    Err("no scrollable or range-value element here".into())
                }
            }
        }
    }

    /// Attempts to submit Enter in the background without activating the window:
    /// 1) Invoke the enclosing window's default button (DM_GETDEFID or BS_DEFPUSHBUTTON).
    /// 2) Post WM_KEYDOWN/WM_CHAR/WM_KEYUP VK_RETURN directly to the element's native HWND.
    pub(crate) unsafe fn submit_enter_bg(&self, el: &IUIAutomationElement) -> Option<&'static str> {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::*;

        let native = el.CurrentNativeWindowHandle().ok().filter(|h| !h.is_invalid() && IsWindow(Some(*h)).as_bool());
        let root_hwnd = native.map(|h| {
            let r = GetAncestor(h, GA_ROOT);
            if r.is_invalid() { h } else { r }
        });

        // 1) Try window's default button via DM_GETDEFID or BS_DEFPUSHBUTTON child scan.
        if let Some(root) = root_hwnd {
            let mut def_btn: Option<HWND> = None;
            let res = SendMessageW(root, 0x0400 /* DM_GETDEFID */, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize;
            if ((res >> 16) & 0xFFFF) == 0x534B /* DC_HASDEFID */ {
                let id = (res & 0xFFFF) as i32;
                if let Ok(h) = GetDlgItem(Some(root), id) {
                    if !h.is_invalid() && IsWindowVisible(h).as_bool() && windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(h).as_bool() {
                        def_btn = Some(h);
                    }
                }
            }
            if def_btn.is_none() {
                unsafe extern "system" fn find_def(h: HWND, lp: LPARAM) -> BOOL {
                    if !IsWindowVisible(h).as_bool() || !windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(h).as_bool() {
                        return BOOL(1);
                    }
                    let mut cls = [0u16; 64];
                    let n = GetClassNameW(h, &mut cls);
                    let name = String::from_utf16_lossy(&cls[..n.max(0) as usize]).to_ascii_lowercase();
                    if name.contains("button") {
                        let style = GetWindowLongW(h, GWL_STYLE) as u32;
                        if (style & 0x0F) == 0x01 /* BS_DEFPUSHBUTTON */ {
                            *(lp.0 as *mut Option<HWND>) = Some(h);
                            return BOOL(0);
                        }
                    }
                    BOOL(1)
                }
                let _ = EnumChildWindows(Some(root), Some(find_def), LPARAM(&mut def_btn as *mut _ as isize));
            }
            if let Some(btn_hwnd) = def_btn {
                if let Ok(btn_el) = self.auto.ElementFromHandle(btn_hwnd) {
                    if let Ok(inv) = btn_el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                        if inv.Invoke().is_ok() {
                            return Some("InvokeDefaultButton");
                        }
                    }
                }
            }
        }

        // 2) Post WM_KEYDOWN / WM_CHAR / WM_KEYUP VK_RETURN to the element's native HWND.
        if let Some(hwnd) = native {
            let vk = WPARAM(0x0D); // VK_RETURN
            let lp_down = LPARAM(0x001C_0001);
            let lp_up = LPARAM(0xC01C_0001u32 as isize);
            if PostMessageW(Some(hwnd), WM_KEYDOWN, vk, lp_down).is_ok() {
                let _ = PostMessageW(Some(hwnd), WM_CHAR, vk, lp_down);
                let _ = PostMessageW(Some(hwnd), WM_KEYUP, vk, lp_up);
                return Some("PostReturn");
            }
        }
        None
    }
}

unsafe fn wm_set_text_bg(hwnd: HWND, text: &str, clear: bool, at_start: bool) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    let mut cls = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut cls);
    let cname = String::from_utf16_lossy(&cls[..n.max(0) as usize]).to_ascii_lowercase();
    if !cname.contains("edit") && !cname.contains("richedit") && !cname.contains("textbox") {
        return false;
    }
    let old = if clear {
        String::new()
    } else {
        let mut len: usize = 0;
        let _ = SendMessageTimeoutW(hwnd, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 300, Some(&mut len));
        if len > 0 && len < 1_000_000 {
            let mut buf = vec![0u16; len + 1];
            let mut got: usize = 0;
            let _ = SendMessageTimeoutW(hwnd, WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize), SMTO_ABORTIFHUNG, 300, Some(&mut got));
            String::from_utf16_lossy(&buf[..got.min(buf.len())])
        } else {
            String::new()
        }
    };
    let new_s = if clear {
        text.to_string()
    } else if at_start {
        format!("{text}{old}")
    } else {
        format!("{old}{text}")
    };
    let w = crate::util::wide(&new_s);
    let mut res: usize = 0;
    SendMessageTimeoutW(hwnd, WM_SETTEXT, WPARAM(0), LPARAM(w.as_ptr() as isize), SMTO_ABORTIFHUNG, 500, Some(&mut res)).0 != 0
}

/// Posts a keyboard shortcut or key press directly to a target HWND without activating it.
pub fn post_shortcut_hwnd(hwnd: HWND, shortcut: &str) -> Result<String, String> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        if hwnd.is_invalid() || !IsWindow(Some(hwnd)).as_bool() {
            return Err("invalid target HWND".into());
        }
        let norm = shortcut.trim().to_ascii_lowercase().replace(' ', "");
        let mut res: usize = 0;
        // Direct Win32 edit/clipboard messages work even when unfocused.
        match norm.as_str() {
            "ctrl+a" | "control+a" => {
                if SendMessageTimeoutW(hwnd, 0x00B1 /* EM_SETSEL */, WPARAM(0), LPARAM(-1), SMTO_ABORTIFHUNG, 300, Some(&mut res)).0 != 0 {
                    return Ok("SendMessage EM_SETSEL".into());
                }
            }
            "ctrl+c" | "control+c" => {
                if SendMessageTimeoutW(hwnd, 0x0301 /* WM_COPY */, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 300, Some(&mut res)).0 != 0 {
                    return Ok("SendMessage WM_COPY".into());
                }
            }
            "ctrl+v" | "control+v" => {
                if SendMessageTimeoutW(hwnd, 0x0302 /* WM_PASTE */, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 300, Some(&mut res)).0 != 0 {
                    return Ok("SendMessage WM_PASTE".into());
                }
            }
            "ctrl+x" | "control+x" => {
                if SendMessageTimeoutW(hwnd, 0x0300 /* WM_CUT */, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 300, Some(&mut res)).0 != 0 {
                    return Ok("SendMessage WM_CUT".into());
                }
            }
            "ctrl+z" | "control+z" => {
                if SendMessageTimeoutW(hwnd, 0x0304 /* WM_UNDO */, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 300, Some(&mut res)).0 != 0 {
                    return Ok("SendMessage WM_UNDO".into());
                }
            }
            _ => {}
        }
        // Single non-modified virtual keys via PostMessageW
        let vk_opt: Option<(u16, u32, bool)> = match norm.as_str() {
            "enter" | "return" => Some((0x0D, 0x1C, true)),
            "tab" => Some((0x09, 0x0F, true)),
            "esc" | "escape" => Some((0x1B, 0x01, true)),
            "backspace" | "back" => Some((0x08, 0x0E, true)),
            "delete" | "del" => Some((0x2E, 0x53, false)),
            "space" => Some((0x20, 0x39, true)),
            "up" => Some((0x26, 0x48, false)),
            "down" => Some((0x28, 0x50, false)),
            "left" => Some((0x25, 0x4B, false)),
            "right" => Some((0x27, 0x4D, false)),
            "home" => Some((0x24, 0x47, false)),
            "end" => Some((0x23, 0x4F, false)),
            "pageup" | "pgup" => Some((0x21, 0x49, false)),
            "pagedown" | "pgdn" => Some((0x22, 0x51, false)),
            "f1" => Some((0x70, 0x3B, false)),
            "f2" => Some((0x71, 0x3C, false)),
            "f3" => Some((0x72, 0x3D, false)),
            "f4" => Some((0x73, 0x3E, false)),
            "f5" => Some((0x74, 0x3F, false)),
            _ => None,
        };
        if let Some((vk, scan, send_char)) = vk_opt {
            let lp_down = LPARAM(((scan << 16) | 1) as isize);
            let lp_up = LPARAM((0xC000_0001u32 | (scan << 16)) as isize);
            PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(vk as usize), lp_down)
                .map_err(|e| format!("PostMessageW WM_KEYDOWN: {e}"))?;
            if send_char {
                let _ = PostMessageW(Some(hwnd), WM_CHAR, WPARAM(vk as usize), lp_down);
            }
            let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(vk as usize), lp_up);
            return Ok("PostMessageW".into());
        }
        Err(format!("shortcut '{shortcut}' requires active keyboard focus"))
    }
}

// ---------------------------------------------------------------- verify-after-act

impl Uia {
    /// The editable value field at (x, y) (the element or a near ancestor).
    pub fn field_at(&self, x: i32, y: i32) -> Option<IUIAutomationElement> {
        let els = self.ancestors_at(x, y, 2).ok()?;
        els.into_iter().find(|el| unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).is_ok() })
    }

    pub fn focused(&self) -> Option<IUIAutomationElement> {
        unsafe { self.auto.GetFocusedElement().ok() }
    }

    pub fn same(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
        unsafe { self.auto.CompareElements(a, b).map(|r| r.as_bool()).unwrap_or(false) }
    }

    /// True when keyboard focus is on `f` (or inside it / on its parent edit wrapper).
    pub fn has_focus(&self, f: &IUIAutomationElement) -> bool {
        unsafe {
            if f.CurrentHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false) {
                return true;
            }
            let Some(g) = self.focused() else { return false };
            if self.same(&g, f) {
                return true;
            }
            let Ok(w) = self.auto.ControlViewWalker() else { return false };
            let mut cur = g;
            for _ in 0..3 {
                let Ok(p) = w.GetParentElement(&cur) else { break };
                if self.same(&p, f) {
                    return true;
                }
                cur = p;
            }
            false
        }
    }

    pub fn field_state(&self, el: &IUIAutomationElement) -> Option<crate::tools::FieldState> {
        unsafe {
            let p = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).ok()?;
            let value = p.CurrentValue().ok()?.to_string();
            Some(crate::tools::FieldState {
                name: el.CurrentName().map(|b| b.to_string()).unwrap_or_default(),
                kind: el.CurrentLocalizedControlType().map(|b| b.to_string()).unwrap_or_default(),
                password: el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false),
                value,
            })
        }
    }

    /// "edit "Email" containing ..." for click reports.
    pub fn describe(&self, el: &IUIAutomationElement) -> String {
        unsafe {
            let kind = el.CurrentLocalizedControlType().map(|b| b.to_string()).unwrap_or_default();
            let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let mut s = if name.trim().is_empty() { kind } else { format!("{kind} {:?}", name.trim()) };
            if !el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
                if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                    if let Ok(v) = p.CurrentValue() {
                        let v = v.to_string();
                        if !v.is_empty() && v.chars().count() < 200 {
                            s.push_str(&format!(" containing {v:?}"));
                        }
                    }
                }
            }
            s
        }
    }

    /// Toggle state of the element at (x, y) or a near ancestor ("on"/"off"/"indeterminate").
    pub fn toggle_at(&self, x: i32, y: i32) -> Option<(String, IUIAutomationElement)> {
        for el in self.ancestors_at(x, y, 2).ok()? {
            unsafe {
                if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                    let s = match p.CurrentToggleState().map(|s| s.0).unwrap_or(-1) {
                        0 => "off/unchecked",
                        1 => "on/checked",
                        2 => "indeterminate",
                        _ => continue,
                    };
                    return Some((s.to_string(), el));
                }
            }
        }
        None
    }
}
