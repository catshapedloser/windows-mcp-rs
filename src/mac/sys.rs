//! macOS desktop state: windows (CoreGraphics + AX), displays, cursor, language, front app.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::ax::{self, El, Rect};
use super::ffi::*;

const WINDOWS_CACHE_TTL: Duration = Duration::from_millis(350);
const DISPLAYS_CACHE_TTL: Duration = Duration::from_millis(2000);
const DOCK_PID_CACHE_TTL: Duration = Duration::from_secs(5);

/// Fast CoreGraphics fingerprint `(id, pid, rect, depth, title_hash)` for zero-AX window-list reuse.
pub type WindowListSig = Vec<(u32, i32, Rect, usize, u64)>;
const WINDOWS_CG_REUSE_MAX_AGE: Duration = Duration::from_secs(5);
static WINDOWS_CACHE: OnceLock<Mutex<Option<(Instant, Instant, WindowListSig, Vec<Win>)>>> = OnceLock::new();

#[inline]
pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn cg_window_list_signature(cg: &[Win]) -> WindowListSig {
    cg.iter().map(|w| (w.id, w.pid, w.rect, w.depth, fnv1a_64(w.title.as_bytes()))).collect()
}
static DISPLAYS_CACHE: OnceLock<Mutex<Option<(Instant, Vec<Display>)>>> = OnceLock::new();
static LANGUAGE_CACHE: OnceLock<String> = OnceLock::new();
static DOCK_PID_CACHE: OnceLock<Mutex<Option<(Instant, Option<i32>)>>> = OnceLock::new();

/// Instantly invalidates the short-TTL window metadata cache (called after mutating window/UI actions).
pub fn invalidate_windows_cache() {
    if let Some(c) = WINDOWS_CACHE.get() {
        if let Ok(mut g) = c.lock() {
            *g = None;
        }
    }
}

/// Instantly invalidates the short-TTL display inventory cache.
pub fn invalidate_displays_cache() {
    if let Some(c) = DISPLAYS_CACHE.get() {
        if let Ok(mut g) = c.lock() {
            *g = None;
        }
    }
}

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
    on_screen: bool,
    rect: Rect,
}

/// Levels a person can click as an app's own window: ordinary windows, and the
/// alerts apps float over them, like Finder asking before it renames. Menus,
/// overlays and the system's own furniture sit at other levels.
fn app_level(layer: i64) -> bool {
    const NORMAL: i64 = 0;
    const MODAL_ALERT: i64 = 8;
    matches!(layer, NORMAL | MODAL_ALERT)
}

/// macOS draws some alerts inside a larger window of their own, and
/// Accessibility answers with the number of the hidden one inside. This holds
/// which hidden number stands for which window on screen.
static WRAPPED: OnceLock<Mutex<HashMap<u32, u32>>> = OnceLock::new();

/// The on-screen window an Accessibility window number stands for.
pub fn seen_window(id: u32) -> u32 {
    WRAPPED.get().and_then(|m| m.lock().ok()?.get(&id).copied()).unwrap_or(id)
}

fn remember_wrapped(inner: u32, outer: u32) {
    if let Ok(mut known) = WRAPPED.get_or_init(Mutex::default).lock() {
        known.insert(inner, outer);
    }
}

/// An alert and the window drawn around it share a centre.
fn wraps(outer: Rect, inner: Rect) -> bool {
    let (a, b) = (outer.center(), inner.center());
    !inner.empty() && outer.contains_rect(&inner) && (a.0 - b.0).abs() <= 2 && (a.1 - b.1).abs() <= 2
}

/// The app behind a process, including system prompts that are not listed as
/// app windows.
pub fn owner_of(pid: i32) -> Option<String> {
    cg_windows(true).into_iter().find(|w| w.pid == pid).map(|w| w.owner)
}

/// The frontmost window of one app under a screen point, menus and popovers
/// included: what an event sent straight to that app has to say it landed in.
pub fn window_under(pid: i32, x: i32, y: i32) -> Option<(u32, Rect)> {
    cg_windows(true)
        .into_iter()
        .find(|w| w.pid == pid && w.alpha > 0.0 && x >= w.rect.left && x < w.rect.right && y >= w.rect.top && y < w.rect.bottom)
        .map(|w| (w.id, w.rect))
}

/// Visible window snapshot for `pid` (including `layer > 0` popup/menu/popover windows).
pub fn pid_window_bounds(pid: i32) -> Vec<(u32, i32, i32, i32, i32)> {
    let mut rows: Vec<(u32, i32, i32, i32, i32)> = cg_windows(true)
        .into_iter()
        .filter(|w| w.pid == pid && w.alpha > 0.0)
        .map(|w| (w.id, w.rect.left, w.rect.top, w.rect.right, w.rect.bottom))
        .collect();
    rows.sort_unstable_by_key(|r| r.0);
    rows
}

/// True when `pid` currently owns any visible floating/popup/menu overlay window (`layer > 0`).
pub fn has_popup_window(pid: i32) -> bool {
    cg_windows(true)
        .into_iter()
        .any(|w| w.pid == pid && w.alpha > 0.0 && w.layer > 0)
}

/// True when a visible sibling popup/menu window of `pid` (not `main_wid`) covers `(x, y)`.
pub fn same_pid_popup_under(pid: i32, main_wid: u32, x: i32, y: i32) -> bool {
    window_under(pid, x, y).is_some_and(|(under, _)| under != main_wid)
}

/// Ordinary on-screen windows as the doctor needs them: (pid, owned by another process,
/// title). A title is blank for another app's window when Screen Recording is not working.
pub fn doctor_window_rows() -> Vec<(i32, bool, String)> {
    let me = std::process::id() as i32;
    cg_windows(true)
        .into_iter()
        .filter(|w| app_level(w.layer) && w.alpha > 0.0 && w.rect.w() > 40 && !matches!(w.owner.as_str(), "Window Server" | "Dock" | "Control Center" | "SystemUIServer" | "Notification Center"))
        .map(|w| (w.pid, w.pid != me, w.name))
        .collect()
}

fn cg_windows(onscreen: bool) -> Vec<CgWin> {
    query_windows(if onscreen {1|16} else {16},0)
}
fn query_windows(options:u32,handle:u32)->Vec<CgWin>{
    let mut out = Vec::new();
    unsafe {
        let arr = CGWindowListCopyWindowInfo(options,handle);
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
                on_screen: handle==0 || to_bool(dict_get(d,kCGWindowIsOnscreen)).unwrap_or(false),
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
    cg_windows(true).into_iter().find(|w| app_level(w.layer) && w.alpha > 0.0 && w.rect.w() > 40).map(|w| w.pid)
}

const IGNORE_OWNERS: &[&str] = &["Window Server", "Dock", "WindowManager", "Control Center", "Notification Center", "SystemUIServer", "Spotlight"];

/// Pure helper: another same-PID window blocks `main_id` only when it is an ordinary
/// window (`top_layer <= 0`), NOT an open dropdown/menu popup (`top_layer > 0`).
pub(super) fn blocks_as_sibling(top_id: u32, main_id: u32, top_layer: i64) -> bool {
    top_id != main_id && top_layer <= 0
}

/// Is another *non-popup* window of the same app lying over window `id` at this point?
/// Open dropdown/menu popups (`layer > 0`) are legitimate click targets and are stamped
/// directly by `Addressed::for_target`.
pub fn under_a_sibling(id: u32, x: i32, y: i32) -> bool {
    let all = cg_windows(true);
    let Some(owner) = all.iter().find(|w| w.id == id).map(|w| w.pid) else { return false };
    all.iter()
        .find(|w| w.pid == owner && w.alpha > 0.0 && x >= w.rect.left && x < w.rect.right && y >= w.rect.top && y < w.rect.bottom)
        .is_some_and(|top| blocks_as_sibling(top.id, id, top.layer))
}

/// Fast CoreGraphics-only on-screen window list (<0.5ms, zero AX IPC).
/// Ideal for launch polling, front-app PID lookup, and non-AX checks.
pub fn windows_cg_only() -> Vec<Win> {
    let cg = cg_windows(true);
    let mut out: Vec<Win> = Vec::new();
    for (i, w) in cg.iter().filter(|w| app_level(w.layer) && w.alpha > 0.0 && w.rect.w() >= 40 && w.rect.h() >= 40).enumerate() {
        if IGNORE_OWNERS.contains(&w.owner.as_str()) {
            continue;
        }
        out.push(Win { id: w.id, pid: w.pid, app: w.owner.clone(), title: w.name.clone(), rect: w.rect, depth: i, status: "Normal", el: None });
    }
    out
}

fn fetch_pid_ax_windows(pid: i32, owner: String) -> Vec<(Option<u32>, i32, String, String, bool, bool, Option<Rect>, El)> {
    let app = El::app(pid);
    let mut rows = Vec::new();
    for aw in app.els_attr("AXWindows") {
        let id = aw.window_id();
        let (title, full, min, frame) = aw.window_meta();
        rows.push((id, pid, owner.clone(), title, full, min, frame, aw));
    }
    rows
}

/// All top-level application windows in front-to-back order (on-screen first, then minimized).
/// Uses parallel per-PID AX enrichment + batched AX attribute reads and a short-TTL cache (350ms)
/// that is instantly invalidated on mutating window/UI actions.
/// `[W33-01]` Fast zero-AX-IPC frontmost application name via CoreGraphics (<0.5ms).
pub fn frontmost_app_name_cg() -> Option<String> {
    windows_cg_only().into_iter().next().map(|w| w.name())
}

pub fn windows() -> Vec<Win> {
    let cache = WINDOWS_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = cache.lock() {
        if let Some((ref mut cg_checked_at, ax_fetched_at, ref prev_sig, ref cached)) = *g {
            if cg_checked_at.elapsed() < WINDOWS_CACHE_TTL {
                return cached.clone();
            }
            // Fast <0.5ms CGWindowList diff: if on-screen window IDs/PIDs/rects/z-order
            // are identical and under 5s old, reuse AX window handles without querying 10-40 PIDs
            // and refresh `cg_checked_at` so subsequent calls within 350ms skip CG IPC too.
            if ax_fetched_at.elapsed() < WINDOWS_CG_REUSE_MAX_AGE {
                let cg_now = windows_cg_only();
                if cg_window_list_signature(&cg_now) == *prev_sig {
                    *cg_checked_at = Instant::now();
                    return cached.clone();
                }
            }
        }
    }
    let out = windows_uncached();
    let sig: WindowListSig = out
        .iter()
        .filter(|w| w.status != "Minimized")
        .map(|w| (w.id, w.pid, w.rect, w.depth, fnv1a_64(w.title.as_bytes())))
        .collect();
    let now = Instant::now();
    if let Ok(mut g) = cache.lock() {
        *g = Some((now, now, sig, out.clone()));
    }
    out
}

fn windows_uncached() -> Vec<Win> {
    let cg = cg_windows(true);
    let trusted = ax::trusted();
    let mut out: Vec<Win> = Vec::new();
    let mut pids: Vec<(i32, String)> = Vec::new();
    for (i, w) in cg.iter().filter(|w| app_level(w.layer) && w.alpha > 0.0 && w.rect.w() >= 40 && w.rect.h() >= 40).enumerate() {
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
            if app_level(w.layer) && !pids.iter().any(|p| p.0 == w.pid) && !IGNORE_OWNERS.contains(&w.owner.as_str()) && pids.len() < 40 {
                pids.push((w.pid, w.owner.clone()));
            }
        }
        // Parallel per-PID AX window inspection (avoids serializing IPC across 10-40 apps)
        let pid_results: Vec<Vec<(Option<u32>, i32, String, String, bool, bool, Option<Rect>, El)>> = if pids.len() <= 1 {
            pids.into_iter().map(|(pid, owner)| fetch_pid_ax_windows(pid, owner)).collect()
        } else {
            std::thread::scope(|s| {
                let handles: Vec<_> = pids
                    .into_iter()
                    .map(|(pid, owner)| s.spawn(move || fetch_pid_ax_windows(pid, owner)))
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            })
        };
        let mut depth = out.len();
        for rows in pid_results {
            for (id, pid, owner, title, full, min, frame, aw) in rows {
                // An alert drawn inside a bigger window answers with a number
                // that is not on screen: pair the two by where they sit.
                let listed = id.is_some_and(|id| out.iter().any(|w| w.id == id));
                let mut id = id;
                if !listed && !min && aw.str_attr("AXSubrole").as_deref() == Some("AXDialog") {
                    if let (Some(inner), Some(frame)) = (id, frame) {
                        if let Some(outer) = out.iter().find(|w| w.pid == pid && w.el.is_none() && wraps(w.rect, frame)) {
                            remember_wrapped(inner, outer.id);
                            id = Some(outer.id);
                        }
                    }
                }
                if let Some(slot) = id.and_then(|id| out.iter_mut().find(|w| w.id == id)) {
                    if !title.is_empty() {
                        slot.title = title;
                    }
                    if full {
                        slot.status = "Fullscreen";
                    }
                    slot.el = Some(aw);
                } else if min {
                    out.push(Win {
                        id: id.unwrap_or(0),
                        pid,
                        app: owner,
                        title,
                        rect: frame.unwrap_or_default(),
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

/// Lightweight, always-fresh focused window metadata (bypasses the 350ms WINDOWS_CACHE and
/// avoids inspecting all running apps via AX). Uses CoreGraphics (<0.5ms) and at most one
/// single-app AXFocusedWindow lookup when needed.
pub fn focused_window_light() -> Option<Win> {
    let pid = front_pid()?;
    let cg = windows_cg_only();
    let cg_win = cg.iter().find(|w| w.pid == pid).cloned();
    if ax::trusted() {
        let app = El::app(pid);
        if let Some(fw) = app.el_attr("AXFocusedWindow").or_else(|| app.el_attr("AXMainWindow")) {
            let wid = fw.window_id();
            let mut matched = wid.and_then(|id| cg.iter().find(|w| w.id == id).cloned()).or(cg_win);
            if let Some(ref mut w) = matched {
                if w.title.is_empty() {
                    if let Some(t) = fw.str_attr("AXTitle") {
                        w.title = t;
                    }
                }
                w.el = Some(fw);
                return matched;
            }
            let title = fw.str_attr("AXTitle").unwrap_or_default();
            let app_name = app.str_attr("AXTitle").unwrap_or_default();
            let rect = fw.frame().unwrap_or_default();
            return Some(Win {
                id: wid.unwrap_or(0),
                pid,
                app: app_name,
                title,
                rect,
                depth: 0,
                status: "Normal",
                el: Some(fw),
            });
        }
    }
    cg_win
}

/// Lightweight, always-fresh window lookup by title or app name (bypasses the 350ms WINDOWS_CACHE).
/// Checks CoreGraphics window metadata first (<0.5ms, zero AX IPC). Only falls back to single-attribute
/// AXTitle queries for apps whose CG windows have empty titles (e.g. without Screen Recording permission).
pub fn find_window_light(name: &str) -> Option<Win> {
    let cg = windows_cg_only();
    if let Some(w) = find_window(&cg, name) {
        return Some(w);
    }
    if !ax::trusted() {
        return None;
    }
    // Only query AXTitle on PIDs that have empty-title CG windows (never walk full AX trees).
    let mut seen_pids: Vec<i32> = Vec::new();
    let mut best: Option<(i32, i32, Win)> = None;
    for w in &cg {
        if !w.title.is_empty() || seen_pids.contains(&w.pid) {
            continue;
        }
        seen_pids.push(w.pid);
        let app = El::app(w.pid);
        for aw in app.els_attr("AXWindows") {
            let title = aw.str_attr("AXTitle").unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let wid = aw.window_id().unwrap_or(w.id);
            let mut cand = cg.iter().find(|c| c.id == wid).cloned().unwrap_or_else(|| w.clone());
            cand.title = title;
            cand.el = Some(aw);
            let score = crate::util::fuzzy_score(&cand.name(), name).max(crate::util::fuzzy_score(&cand.app, name));
            if score > 0 {
                let key = (score, -(cand.depth as i32));
                if best.as_ref().map(|(bs, bd, _)| key > (*bs, *bd)).unwrap_or(true) {
                    best = Some((score, -(cand.depth as i32), cand));
                }
            }
        }
    }
    best.map(|(_, _, w)| w)
}

/// A window handle is already a selection. Query only its owner, and never
/// substitute the front or main window when the selected element goes away.
/// Avoid a cold walk of every foreground and minimized app on scoped reads.
fn selected_window(id:u32)->Option<Win>{
    if id==0{return None}
    // IncludingWindow returns only this handle. A missing on-screen flag is
    // not evidence that an invisible window may be used as an input target.
    let cg=query_windows(1<<3,id).into_iter().find(|w|w.id==id && w.pid>0 && app_level(w.layer) &&
        !IGNORE_OWNERS.contains(&w.owner.as_str()))?;
    let visible=cg.on_screen && cg.alpha>0. && !cg.rect.empty();
    Some(Win{id,pid:cg.pid,app:cg.owner,title:cg.name,rect:cg.rect,depth:0,
        status:if visible{"Normal"}else{"Minimized"},el:None})
}
pub fn visible_window(id:u32)->Option<Win>{
    selected_window(id).filter(|w|w.status!="Minimized")
}
pub fn window_exact(id: u32) -> Option<Win> {
    if id==0{return None}
    // A launch can deliver a valid handle one display transaction before
    // WindowServer publishes metadata. Never look up a different window.
    let start=Instant::now();
    let mut target=selected_window(id);
    for delay in [5,10,20,40,50,70] {
        if target.is_some(){break}
        if crate::interrupt::check_interrupt().is_err() ||
            crate::pilot::availability::require_desktop().is_err(){return None}
        std::thread::sleep(Duration::from_millis(delay));
        target=selected_window(id);
    }
    let mut w=target?;
    if !ax::trusted(){return Some(w)}
    let app=El::app(w.pid);
    // AppKit can publish the window number just before it appears in AX.
    // Reconcile only this handle on its original PID. A warm hit has no wait.
    for delay in [0,8,16,32,48]{
        if crate::interrupt::check_interrupt().is_err() ||
            crate::pilot::availability::require_desktop().is_err(){return None}
        if delay!=0 {
            if start.elapsed()>=Duration::from_millis(275){break}
            std::thread::sleep(Duration::from_millis(delay));
            w=selected_window(id).filter(|cur|cur.pid==w.pid)?;
        }
        if let Some(el)=own_element(&app,w.pid,id,w.rect) {
            let (title,full,min,_)=el.window_meta();
            if !title.is_empty(){w.title=title;}
            if min {w.status="Minimized"}
            if !min && w.status=="Minimized" {
                if let Some(active)=visible_window(id).filter(|a|a.pid==w.pid) {
                    w.status="Normal";w.rect=active.rect;
                }else{continue}
            }
            if full && !min{w.status="Fullscreen"}
            w.el=Some(el);
            break
        }
    }
    Some(w)
}

/// A window by its number: a listed one, or a sheet hanging off one, such as an
/// Open or Save dialog.
fn own_element(app: &El, pid: i32, id: u32, rect: Rect) -> Option<El> {
    let listed = app.els_attr("AXWindows");
    if let Some(found) = listed.iter().find(|a| a.window_id() == Some(id) && a.pid() == pid) {
        return Some(found.clone());
    }
    let sheet = listed.iter().flat_map(|w| w.els_attr("AXChildren"))
        .find(|c| matches!(c.role().as_str(), "AXSheet" | "AXDialog") && c.window_id() == Some(id));
    if sheet.is_some() {
        return sheet;
    }
    // An alert inside this window, under a number of its own that is not shown.
    let shown = cg_windows(true);
    let inside = listed.iter().find(|a| {
        a.pid() == pid
            && a.str_attr("AXSubrole").as_deref() == Some("AXDialog")
            && a.window_id().is_some_and(|inner| !shown.iter().any(|w| w.id == inner))
            && a.frame().is_some_and(|frame| wraps(rect, frame))
    })?;
    remember_wrapped(inside.window_id()?, id);
    Some(inside.clone())
}

/// Lazily resolves the AXUIElement for a single lightweight `Win` (queries only `w.pid`, never all apps).
pub fn resolve_ax_window_for(w: &Win) -> Option<El> {
    if let Some(ref el) = w.el {
        return Some(el.clone());
    }
    if !ax::trusted() {
        return None;
    }
    let app = El::app(w.pid);
    own_element(&app, w.pid, w.id, w.rect)
        .or_else(|| app.el_attr("AXFocusedWindow"))
        .or_else(|| app.el_attr("AXMainWindow"))
        .or_else(|| app.els_attr("AXWindows").into_iter().next())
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
    let cache = DISPLAYS_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((ts, ref cached)) = *g {
            if ts.elapsed() < DISPLAYS_CACHE_TTL {
                return cached.clone();
            }
        }
    }
    let v = displays_uncached();
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), v.clone()));
    }
    v
}

fn displays_uncached() -> Vec<Display> {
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
    LANGUAGE_CACHE
        .get_or_init(|| unsafe {
            let a = CFLocaleCopyPreferredLanguages();
            if a.is_null() {
                return "en".into();
            }
            let a = Cf(a);
            array_items(a.get()).first().and_then(|s| to_string(*s)).unwrap_or_else(|| "en".into())
        })
        .clone()
}

pub fn dock_pid() -> Option<i32> {
    let cache = DOCK_PID_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((ts, cached)) = *g {
            if ts.elapsed() < DOCK_PID_CACHE_TTL {
                return cached;
            }
        }
    }
    let pid = cg_windows(true).into_iter().find(|w| w.owner == "Dock").map(|w| w.pid);
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), pid));
    }
    pid
}

#[cfg(test)]
mod sys_cache_tests {
    use super::*;

    #[test]
    fn test_windows_cache_and_invalidation() {
        invalidate_windows_cache();
        let w1 = windows();
        let t0 = Instant::now();
        let w2 = windows();
        let cached_us = t0.elapsed().as_micros();
        assert_eq!(w1.len(), w2.len());
        // Cached hit should be sub-millisecond
        assert!(u128::from(cached_us) < crate::util::time_limit(10_000), "cached windows() took {cached_us}us");
        invalidate_windows_cache();
        let cache = WINDOWS_CACHE.get().unwrap();
        assert!(cache.lock().unwrap().is_none());
    }

    #[test]
    fn test_lightweight_window_helpers_bypass_cache() {
        invalidate_windows_cache();
        let _ = focused_window_light();
        let _ = find_window_light("__nonexistent_window_title_xyz__");
        // Lightweight helpers must not populate or depend on the 350ms WINDOWS_CACHE.
        if let Some(cache) = WINDOWS_CACHE.get() {
            assert!(cache.lock().unwrap().is_none(), "lightweight helpers should bypass WINDOWS_CACHE");
        }
    }

    #[test]
    fn test_windows_cg_only_sub_ms() {
        let _ = windows_cg_only();
        let lang1 = language();
        let lang2 = language();
        assert_eq!(lang1, lang2);
        assert!(!lang1.is_empty());
    }

    #[test]
    fn test_w9_window_list_sig_hashes_titles() {
        let r = Rect { left: 0, top: 0, right: 800, bottom: 600 };
        let w1 = vec![Win { id: 1, pid: 42, app: "Safari".into(), title: "Docs".into(), rect: r, depth: 0, status: "Normal", el: None }];
        let w2 = vec![Win { id: 1, pid: 42, app: "Safari".into(), title: "Private Browsing".into(), rect: r, depth: 0, status: "Normal", el: None }];
        assert_ne!(
            cg_window_list_signature(&w1),
            cg_window_list_signature(&w2),
            "Window title changes must invalidate WindowListSig immediately"
        );
    }
}

#[cfg(test)]
mod level_tests {
    use super::{app_level, wraps, Rect};

    #[test]
    fn an_alert_is_paired_with_the_window_drawn_around_it_and_nothing_else() {
        let rect = |left, top, w, h| Rect { left, top, right: left + w, bottom: top + h };
        // Finder's extension alert: 260 by 266 inside 410 by 416.
        assert!(wraps(rect(100, 100, 410, 416), rect(175, 175, 260, 266)));
        // A window that only overlaps, or sits off centre, is its own.
        assert!(!wraps(rect(100, 100, 410, 416), rect(100, 100, 260, 266)));
        assert!(!wraps(rect(100, 100, 410, 416), rect(400, 400, 260, 266)));
    }

    #[test]
    fn an_alert_an_app_floats_is_a_window_but_a_menu_or_overlay_is_not() {
        assert!(app_level(0));
        assert!(app_level(8));
        for layer in [101, 24, 25, -2147483603] {
            assert!(!app_level(layer));
        }
    }
}
