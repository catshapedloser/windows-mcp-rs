//! macOS desktop state: windows (CoreGraphics + AX), displays, cursor, language, front app.

use super::ax::{self, El, Rect};
use super::ffi::*;

#[derive(Clone)]
pub struct Win {
    pub id: u32,
    pub pid: i32,
    pub app: String,
    pub title: String,
    pub rect: Rect,
    pub depth: usize,
    pub status: &'static str,
    pub el: Option<El>,
}

impl Win {
    /// "Title - App" (or just the app name), used for display and fuzzy matching.
    pub fn name(&self) -> String {
        if self.title.is_empty() || self.title == self.app {
            self.app.clone()
        } else if self.title.ends_with(&format!(" - {}", self.app)) || self.title.ends_with(&format!(" — {}", self.app)) {
            self.title.clone()
        } else {
            format!("{} - {}", self.title, self.app)
        }
    }
}

struct CgWin {
    id: u32,
    pid: i32,
    owner: String,
    name: String,
    layer: i64,
    alpha: f64,
    rect: Rect,
}

fn cg_windows(onscreen: bool) -> Vec<CgWin> {
    let mut out = Vec::new();
    unsafe {
        // kCGWindowListOptionOnScreenOnly = 1, kCGWindowListExcludeDesktopElements = 16
        let arr = CGWindowListCopyWindowInfo(if onscreen { 1 | 16 } else { 16 }, 0);
        if arr.is_null() {
            return out;
        }
        let arr = Cf(arr);
        for d in array_items(arr.get()) {
            let num = |k: CFStringRef| to_f64(dict_get(d, k));
            let mut r = CGRect::default();
            let b = dict_get(d, kCGWindowBounds);
            if b.is_null() || !CGRectMakeWithDictionaryRepresentation(b, &mut r) {
                continue;
            }
            out.push(CgWin {
                id: num(kCGWindowNumber).unwrap_or(0.0) as u32,
                pid: num(kCGWindowOwnerPID).unwrap_or(0.0) as i32,
                owner: to_string(dict_get(d, kCGWindowOwnerName)).unwrap_or_default(),
                name: to_string(dict_get(d, kCGWindowName)).unwrap_or_default(),
                layer: num(kCGWindowLayer).unwrap_or(0.0) as i64,
                alpha: num(kCGWindowAlpha).unwrap_or(1.0),
                rect: Rect::from_cg(r),
            });
        }
    }
    out
}

/// PID of the frontmost application.
pub fn front_pid() -> Option<i32> {
    if ax::trusted() {
        if let Some(app) = El::system().el_attr("AXFocusedApplication") {
            let p = app.pid();
            if p > 0 {
                return Some(p);
            }
        }
    }
    cg_windows(true).into_iter().find(|w| w.layer == 0 && w.alpha > 0.0 && w.rect.w() > 40).map(|w| w.pid)
}

const IGNORE_OWNERS: &[&str] = &["Window Server", "Dock", "WindowManager", "Control Center", "Notification Center", "SystemUIServer", "Spotlight"];

/// All top-level application windows in front-to-back order (on-screen first, then minimized).
pub fn windows() -> Vec<Win> {
    let cg = cg_windows(true);
    let trusted = ax::trusted();
    let mut out: Vec<Win> = Vec::new();
    let mut pids: Vec<(i32, String)> = Vec::new();
    for (i, w) in cg.iter().filter(|w| w.layer == 0 && w.alpha > 0.0 && w.rect.w() >= 40 && w.rect.h() >= 40).enumerate() {
        if IGNORE_OWNERS.contains(&w.owner.as_str()) {
            continue;
        }
        if !pids.iter().any(|p| p.0 == w.pid) {
            pids.push((w.pid, w.owner.clone()));
        }
        out.push(Win { id: w.id, pid: w.pid, app: w.owner.clone(), title: w.name.clone(), rect: w.rect, depth: i, status: "Normal", el: None });
    }
    if trusted {
        // Apps that only have off-screen (minimized / hidden) windows.
        for w in cg_windows(false) {
            if w.layer == 0 && !pids.iter().any(|p| p.0 == w.pid) && !IGNORE_OWNERS.contains(&w.owner.as_str()) && pids.len() < 40 {
                pids.push((w.pid, w.owner.clone()));
            }
        }
        let mut depth = out.len();
        for (pid, owner) in pids {
            let app = El::app(pid);
            for aw in app.els_attr("AXWindows") {
                let id = aw.window_id();
                let title = aw.str_attr("AXTitle").unwrap_or_default();
                if let Some(slot) = id.and_then(|id| out.iter_mut().find(|w| w.id == id)) {
                    if !title.is_empty() {
                        slot.title = title;
                    }
                    if aw.bool_attr("AXFullScreen").unwrap_or(false) {
                        slot.status = "Fullscreen";
                    }
                    slot.el = Some(aw);
                } else if aw.bool_attr("AXMinimized").unwrap_or(false) {
                    out.push(Win {
                        id: id.unwrap_or(0),
                        pid,
                        app: owner.clone(),
                        title,
                        rect: aw.frame().unwrap_or_default(),
                        depth,
                        status: "Minimized",
                        el: Some(aw),
                    });
                    depth += 1;
                }
            }
        }
    }
    out
}

/// The focused window of the frontmost app (AX), falling back to its frontmost on-screen window.
pub fn focused_window(wins: &[Win]) -> Option<Win> {
    let pid = front_pid()?;
    if ax::trusted() {
        let app = El::app(pid);
        if let Some(fw) = app.el_attr("AXFocusedWindow").or_else(|| app.el_attr("AXMainWindow")) {
            if let Some(id) = fw.window_id() {
                if let Some(w) = wins.iter().find(|w| w.id == id) {
                    return Some(w.clone());
                }
            }
        }
    }
    wins.iter().filter(|w| w.pid == pid && w.status != "Minimized").min_by_key(|w| w.depth).cloned()
}

pub fn find_window(wins: &[Win], name: &str) -> Option<Win> {
    wins.iter()
        .map(|w| (crate::util::fuzzy_score(&w.name(), name).max(crate::util::fuzzy_score(&w.app, name)), w))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, w)| (*s, -(w.depth as i32)))
        .map(|(_, w)| w.clone())
}

pub fn is_browser(w: &Win) -> bool {
    let a = w.app.to_lowercase();
    ["google chrome", "chrome", "chromium", "microsoft edge", "brave browser", "arc", "vivaldi", "opera", "safari", "firefox"]
        .iter()
        .any(|b| a == *b || a.starts_with(&format!("{b} ")))
}

pub fn is_chromium(w: &Win) -> bool {
    let a = w.app.to_lowercase();
    !a.contains("safari") && !a.contains("firefox") && is_browser(w)
}

// ------------------------------------------------------------------ displays

#[derive(Clone)]
pub struct Display {
    pub index: usize,
    pub id: u32,
    pub device: String,
    pub primary: bool,
    pub rect: Rect,
    pub work: Rect,
    pub scale: f64,
    pub pixels: (usize, usize),
    pub refresh: f64,
    pub rotation: f64,
    pub builtin: bool,
}

struct NsScreen {
    id: u32,
    name: String,
    visible: CGRect,
    frame: CGRect,
    scale: f64,
}

fn ns_screens() -> Vec<NsScreen> {
    let mut out = Vec::new();
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let c = cls(c"NSScreen");
        if !c.is_null() {
            let arr = msg_id(c, c"screens");
            let n = if arr.is_null() { 0 } else { msg_usize(arr, c"count") };
            let key = cfstr("NSScreenNumber");
            for i in 0..n {
                let s = msg_id_idx(arr, c"objectAtIndex:", i);
                let dd = msg_id(s, c"deviceDescription");
                let num = msg_id_obj(dd, c"objectForKey:", key.get() as Id);
                let id = if num.is_null() { 0 } else { msg_usize(num, c"unsignedIntValue") as u32 };
                let name = nsstring(msg_id(s, c"localizedName")).unwrap_or_default();
                out.push(NsScreen { id, name, visible: msg_rect(s, c"visibleFrame"), frame: msg_rect(s, c"frame"), scale: msg_f64(s, c"backingScaleFactor") });
            }
        }
        objc_autoreleasePoolPop(pool);
    }
    out
}

pub fn displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    unsafe {
        CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n);
    }
    let main = unsafe { CGMainDisplayID() };
    let main_h = unsafe { CGDisplayBounds(main).size.height };
    let ns = ns_screens();
    let mut v: Vec<Display> = ids[..n as usize]
        .iter()
        .map(|&id| unsafe {
            let b = CGDisplayBounds(id);
            let rect = Rect::from_cg(b);
            let mode = CGDisplayCopyDisplayMode(id);
            let (pw, ph, hz) = if mode.is_null() {
                (CGDisplayPixelsWide(id), CGDisplayPixelsHigh(id), 0.0)
            } else {
                let r = (CGDisplayModeGetPixelWidth(mode), CGDisplayModeGetPixelHeight(mode), CGDisplayModeGetRefreshRate(mode));
                CGDisplayModeRelease(mode);
                r
            };
            let s = ns.iter().find(|s| s.id == id);
            // NSScreen uses bottom-left origin coordinates; convert the visible frame to top-left.
            let work = s
                .map(|s| {
                    let f = s.visible;
                    Rect::from_cg(CGRect { origin: CGPoint { x: f.origin.x, y: main_h - (f.origin.y + f.size.height) }, size: f.size })
                })
                .unwrap_or(rect);
            let _ = s.map(|s| s.frame);
            let builtin = CGDisplayIsBuiltin(id) != 0;
            Display {
                index: 0,
                id,
                device: s.map(|s| s.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| if builtin { "Built-in Display".into() } else { format!("Display {id}") }),
                primary: id == main,
                rect,
                work,
                scale: s.map(|s| s.scale).unwrap_or_else(|| if rect.w() > 0 { pw as f64 / rect.w() as f64 } else { 1.0 }),
                pixels: (pw, ph),
                refresh: hz,
                rotation: CGDisplayRotation(id),
                builtin,
            }
        })
        .collect();
    v.sort_by_key(|d| (!d.primary, d.rect.left, d.rect.top));
    for (i, d) in v.iter_mut().enumerate() {
        d.index = i;
    }
    v
}

pub fn displays_line(ds: &[Display]) -> String {
    ds.iter()
        .map(|d| format!("{}:{} ({},{},{},{}){}", d.index, d.device, d.rect.left, d.rect.top, d.rect.right, d.rect.bottom, if d.primary { " primary" } else { "" }))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn cursor() -> (i32, i32) {
    unsafe {
        let e = CGEventCreate(std::ptr::null());
        if e.is_null() {
            return (0, 0);
        }
        let p = CGEventGetLocation(e);
        CFRelease(e);
        (p.x.round() as i32, p.y.round() as i32)
    }
}

pub fn language() -> String {
    unsafe {
        let a = CFLocaleCopyPreferredLanguages();
        if a.is_null() {
            return "en".into();
        }
        let a = Cf(a);
        array_items(a.get()).first().and_then(|s| to_string(*s)).unwrap_or_else(|| "en".into())
    }
}

pub fn dock_pid() -> Option<i32> {
    cg_windows(true).into_iter().find(|w| w.owner == "Dock").map(|w| w.pid)
}
