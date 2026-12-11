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

pub struct Uia {
    pub auto: IUIAutomation,
    tree_req: IUIAutomationCacheRequest,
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

            let find_req = auto.CreateCacheRequest()?;
            for p in [UIA_NamePropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_AutomationIdPropertyId, UIA_ValueValuePropertyId] {
                find_req.AddProperty(p)?;
            }
            let doc_cond = auto.CreateOrCondition(
                &auto.CreatePropertyCondition(UIA_AutomationIdPropertyId, &variant_str("RootWebArea"))?,
                &auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &variant_i32(UIA_DocumentControlTypeId.0))?,
            )?;
            Ok(Uia { auto, tree_req, find_req, doc_cond })
        }
    }

    /// Fetch a whole window subtree in one cross-process call.
    pub fn window_tree(&self, hwnd: HWND, opts: &WalkOpts) -> Option<Node> {
        unsafe {
            let el = self.auto.ElementFromHandle(hwnd).ok()?;
            let root = el.BuildUpdatedCache(&self.tree_req).ok()?;
            let mut n = make_node(&root, opts)?;
            walk_children(&root, &mut n, opts, 1);
            Some(n)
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
            let mut n = make_node(&root, &opts).unwrap_or(Node {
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
                children: vec![],
            });
            walk_children(&root, &mut n, &opts, 1);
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

unsafe fn make_node(el: &IUIAutomationElement, opts: &WalkOpts) -> Option<Node> {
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

    let action: Option<&'static str> = if !enabled || area(rect) == 0 {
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
        children: Vec::new(),
    })
}

unsafe fn walk_children(el: &IUIAutomationElement, parent: &mut Node, opts: &WalkOpts, depth: usize) {
    if depth > opts.max_depth {
        return;
    }
    let Ok(arr) = el.GetCachedChildren() else { return };
    let n = arr.Length().unwrap_or(0);
    for i in 0..n {
        let Ok(c) = arr.GetElement(i) else { continue };
        let Some(mut node) = make_node(&c, opts) else { continue };
        walk_children(&c, &mut node, opts, depth + 1);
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

/// Assigns labels to interactive nodes (depth-first), collecting their centers.
pub fn assign_labels(n: &mut Node, out: &mut Vec<(i32, i32)>, boxes: &mut Vec<RECT>) {
    if n.action.is_some() {
        n.label = Some(out.len());
        out.push(n.center);
        boxes.push(n.rect);
    }
    for c in n.children.iter_mut() {
        assign_labels(c, out, boxes);
    }
}

fn has_action(n: &Node) -> bool {
    n.action.is_some() || n.children.iter().any(has_action)
}

pub fn count(n: &Node) -> usize {
    1 + n.children.iter().map(count).sum::<usize>()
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
        s.push_str(&format!("  [id:{l}]"));
    }
    if let Some(a) = n.action {
        s.push_str(&format!("  [action: {a}]"));
    }
    if let Some(v) = &n.value {
        s.push_str(&crate::util::render_value(v));
    }
    if let Some(p) = n.scroll {
        s.push_str(&format!("  [scroll:{:.0}%]", p));
    }
    if let Some(k) = &n.shortcut {
        s.push_str(&format!("  [shortcut:{k}]"));
    }
    if n.focused {
        s.push_str("  [focused]");
    }
    s
}

/// Renders a tree with box-drawing connectors; stops after `budget` lines.
pub fn render(n: &Node, prefix: &str, last: bool, root: bool, out: &mut String, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    if root {
        out.push_str(&line(n));
    } else {
        out.push_str(prefix);
        out.push_str(if last { "└── " } else { "├── " });
        out.push_str(&line(n));
    }
    out.push('\n');
    let child_prefix = if root { String::new() } else { format!("{prefix}{}", if last { "    " } else { "│   " }) };
    let k = n.children.len();
    for (i, c) in n.children.iter().enumerate() {
        render(c, &child_prefix, i + 1 == k, false, out, budget);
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
    for (i, n) in nodes.iter().take(k).enumerate() {
        s.push_str(indent);
        s.push_str(if i + 1 == k { "└── " } else { "├── " });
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
    SetText { text: &'a str, clear: bool, at_start: bool },
    Scroll { horiz: bool, amount: i32 },
}

impl Uia {
    fn ancestors_at(&self, x: i32, y: i32, max: usize) -> Result<Vec<IUIAutomationElement>, String> {
        unsafe {
            let el = self
                .auto
                .ElementFromPoint(windows::Win32::Foundation::POINT { x, y })
                .map_err(|e| format!("no element at ({x},{y}): {e}"))?;
            let walker = self.auto.ControlViewWalker().map_err(|e| e.to_string())?;
            let mut out = vec![el.clone()];
            let mut cur = el;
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
        unsafe {
            match act {
                BgAct::Click => {
                    for el in self.ancestors_at(x, y, 3)? {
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
                BgAct::SetText { text, clear, at_start } => {
                    for el in self.ancestors_at(x, y, 2)? {
                        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                            if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                                continue;
                            }
                            let old = if *clear { String::new() } else { p.CurrentValue().map(|b| b.to_string()).unwrap_or_default() };
                            let new = if *clear { text.to_string() } else if *at_start { format!("{text}{old}") } else { format!("{old}{text}") };
                            if p.SetValue(&BSTR::from(new.as_str())).is_ok() {
                                return Ok("SetValue".into());
                            }
                        }
                    }
                    Err("element is not an editable value field".into())
                }
                BgAct::Scroll { horiz, amount } => {
                    for el in self.ancestors_at(x, y, 8)? {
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
                                return Ok("ScrollPattern".into());
                            }
                        }
                    }
                    Err("no scrollable element here".into())
                }
            }
        }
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
