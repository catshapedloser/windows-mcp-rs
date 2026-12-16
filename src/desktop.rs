//! Win32 desktop state: windows (z-order), displays, cursor, language, virtual desktops, focus.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::{from_wide, wide};

#[derive(Clone, Debug)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    pub class: String,
    pub pid: u32,
    pub depth: usize,
    pub status: &'static str,
    pub rect: RECT,
    pub frame: RECT,
}

impl Win {
    pub fn h(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Display {
    pub index: usize,
    pub device: String,
    pub primary: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub work: (i32, i32, i32, i32),
    pub dpi: u32,
}

pub fn window_text(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn is_cloaked(h: HWND) -> bool {
    let mut v: u32 = 0;
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut _ as *mut _, 4).is_ok() && v != 0 }
}

pub fn frame_rect(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(h, &mut r);
        }
    }
    r
}

/// Top-level, user-visible application windows in z-order (topmost first).
pub fn windows() -> Vec<Win> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<HWND>);
        v.push(h);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::with_capacity(512);
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize));
    }
    let mut out = Vec::new();
    for (depth, h) in all.into_iter().enumerate() {
        unsafe {
            if !IsWindowVisible(h).as_bool() || is_cloaked(h) {
                continue;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
            if ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0 {
                continue;
            }
            if !owner.is_invalid() && ex & WS_EX_APPWINDOW.0 == 0 {
                continue;
            }
            let title = window_text(h);
            if title.is_empty() {
                continue;
            }
            let class = class_name(h);
            if class == "Progman" || class == "WorkerW" || class == "Windows.UI.Core.CoreWindow" && title == "Search" {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let iconic = IsIconic(h).as_bool();
            let status = if iconic { "Minimized" } else if IsZoomed(h).as_bool() { "Maximized" } else { "Normal" };
            let mut rect = RECT::default();
            if !iconic {
                let _ = GetWindowRect(h, &mut rect);
            }
            let frame = if iconic { RECT::default() } else { frame_rect(h) };
            out.push(Win { hwnd: h.0 as isize, title, class, pid, depth, status, rect, frame });
        }
    }
    out
}

pub fn foreground() -> Option<isize> {
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() {
        return None;
    }
    let root = unsafe { GetAncestor(h, GA_ROOTOWNER) };
    Some(if root.is_invalid() { h.0 as isize } else { root.0 as isize })
}

/// Windows that are not minimized and not completely covered by windows above them.
pub fn visible_windows(wins: &[Win]) -> Vec<Win> {
    let mut out = Vec::new();
    unsafe {
        let covered = CreateRectRgn(0, 0, 0, 0);
        let tmp = CreateRectRgn(0, 0, 0, 0);
        for w in wins {
            if w.status == "Minimized" {
                continue;
            }
            let f = w.frame;
            if f.right <= f.left || f.bottom <= f.top {
                continue;
            }
            let r = CreateRectRgn(f.left, f.top, f.right, f.bottom);
            let kind = CombineRgn(Some(tmp), Some(r), Some(covered), RGN_DIFF);
            if kind != NULLREGION {
                out.push(w.clone());
            }
            CombineRgn(Some(covered), Some(covered), Some(r), RGN_OR);
            let _ = DeleteObject(r.into());
        }
        let _ = DeleteObject(covered.into());
        let _ = DeleteObject(tmp.into());
    }
    out
}

pub fn displays() -> Vec<Display> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<HMONITOR>);
        v.push(m);
        BOOL(1)
    }
    let mut mons: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut mons as *mut _ as isize));
    }
    let mut out = Vec::new();
    for m in mons {
        unsafe {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(m, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
                continue;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let r = mi.monitorInfo.rcMonitor;
            let w = mi.monitorInfo.rcWork;
            out.push(Display {
                index: 0,
                device: from_wide(&mi.szDevice),
                primary: mi.monitorInfo.dwFlags & 1 != 0,
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                work: (w.left, w.top, w.right, w.bottom),
                dpi: dx,
            });
        }
    }
    out.sort_by_key(|d| (!d.primary, d.left, d.top));
    for (i, d) in out.iter_mut().enumerate() {
        d.index = i;
    }
    out
}

pub fn displays_line(ds: &[Display]) -> String {
    ds.iter()
        .map(|d| {
            format!(
                "{}:{} ({},{},{},{}){}",
                d.index,
                d.device,
                d.left,
                d.top,
                d.right,
                d.bottom,
                if d.primary { " primary" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The origin can be negative, including when the primary display is on the right.
pub struct VirtualRect {
    pub left: i32,
    pub top: i32,
    width: i32,
    height: i32,
}

impl VirtualRect {
    pub fn w(&self) -> i32 { self.width }
    pub fn h(&self) -> i32 { self.height }
}

pub fn virtual_rect() -> VirtualRect {
    unsafe {
        VirtualRect {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

pub fn language() -> String {
    let mut buf = [0u16; 85];
    unsafe {
        windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buf);
    }
    from_wide(&buf)
}

fn reg_binary(key: HKEY, sub: &str, name: &str) -> Option<Vec<u8>> {
    unsafe {
        let mut size = 0u32;
        let s = wide(sub);
        let n = wide(name);
        if RegGetValueW(key, windows::core::PCWSTR(s.as_ptr()), windows::core::PCWSTR(n.as_ptr()), RRF_RT_REG_BINARY, None, None, Some(&mut size)).is_err() {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(key, windows::core::PCWSTR(s.as_ptr()), windows::core::PCWSTR(n.as_ptr()), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).ok().ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn reg_string(key: HKEY, sub: &str, name: &str) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        let s = wide(sub);
        let n = wide(name);
        RegGetValueW(key, windows::core::PCWSTR(s.as_ptr()), windows::core::PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; size as usize / 2 + 1];
        RegGetValueW(key, windows::core::PCWSTR(s.as_ptr()), windows::core::PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).ok().ok()?;
        Some(from_wide(&buf))
    }
}

fn guid_str(b: &[u8]) -> String {
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        d1, d2, d3, b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// (active desktop name, all desktop names)
pub fn virtual_desktops() -> (String, Vec<String>) {
    const K: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";
    let ids = reg_binary(HKEY_CURRENT_USER, K, "VirtualDesktopIDs").unwrap_or_default();
    let cur = reg_binary(HKEY_CURRENT_USER, K, "CurrentVirtualDesktop");
    let mut names = Vec::new();
    let mut active = String::from("Desktop 1");
    for (i, c) in ids.chunks_exact(16).enumerate() {
        let g = guid_str(c);
        let name = reg_string(HKEY_CURRENT_USER, &format!("{K}\\Desktops\\{g}"), "Name").unwrap_or_else(|| format!("Desktop {}", i + 1));
        if cur.as_deref() == Some(c) {
            active = name.clone();
        }
        names.push(name);
    }
    if names.is_empty() {
        names.push(active.clone());
    }
    (active, names)
}

/// Brings a window to the foreground, defeating the foreground lock with a synthetic Alt tap.
pub fn focus_window(h: HWND) -> bool {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if GetForegroundWindow() == h {
            return true;
        }
        let alt = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VK_MENU, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
            },
        };
        SendInput(&[alt(false), alt(true)], std::mem::size_of::<INPUT>() as i32);
        let _ = BringWindowToTop(h);
        let ok = SetForegroundWindow(h).as_bool();
        if !ok {
            let fg = GetForegroundWindow();
            let t1 = GetWindowThreadProcessId(fg, None);
            let t2 = windows::Win32::System::Threading::GetCurrentThreadId();
            let _ = windows::Win32::System::Threading::AttachThreadInput(t2, t1, true);
            let _ = SetForegroundWindow(h);
            let _ = windows::Win32::System::Threading::AttachThreadInput(t2, t1, false);
        }
        for _ in 0..20 {
            if GetForegroundWindow() == h {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        GetForegroundWindow() == h
    }
}

pub fn find_window(wins: &[Win], name: &str) -> Option<Win> {
    let strip = |s: &str| {
        let s = s.trim();
        if s.starts_with('(') {
            if let Some(i) = s.find(") ") {
                if s[1..i].chars().all(|c| c.is_ascii_digit()) {
                    return s[i + 2..].to_string();
                }
            }
        }
        s.to_string()
    };
    let n = strip(name);
    wins.iter()
        .map(|w| (crate::util::fuzzy_score(&strip(&w.title), &n).max(crate::util::fuzzy_score(&w.title, name)), w))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, w)| (*s, -(w.depth as i32)))
        .map(|(_, w)| w.clone())
}

pub fn process_name(pid: u32) -> String {
    use windows::Win32::System::Threading::*;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = windows::Win32::Foundation::CloseHandle(h);
        if r.is_err() {
            return String::new();
        }
        let p = String::from_utf16_lossy(&buf[..n as usize]);
        p.rsplit('\\').next().unwrap_or("").to_ascii_lowercase()
    }
}

/// `[W21-02]` Fast cached foreground process stem (`GetForegroundWindow` -> `GetWindowThreadProcessId`
/// -> `QueryFullProcessImageNameW`), cached 200ms by HWND to avoid per-move `EnumWindows` overhead.
pub fn foreground_process_stem() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<Option<(isize, Instant, String)>>> = OnceLock::new();
    let fg = foreground()?;
    let hwnd_key = fg;
    let now = Instant::now();
    if let Ok(g) = CACHE.get_or_init(|| Mutex::new(None)).lock() {
        if let Some((cached_hwnd, ts, ref name)) = *g {
            if cached_hwnd == hwnd_key && now.duration_since(ts) < Duration::from_millis(200) {
                return if name.is_empty() { None } else { Some(name.clone()) };
            }
        }
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(HWND(fg as *mut _), Some(&mut pid));
    }
    let pname = if pid != 0 {
        process_name(pid)
            .strip_suffix(".exe")
            .map(|s| s.to_string())
            .unwrap_or_else(|| process_name(pid))
    } else {
        String::new()
    };
    if let Ok(mut g) = CACHE.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some((hwnd_key, now, pname.clone()));
    }
    if pname.is_empty() { None } else { Some(pname) }
}

pub fn is_browser(w: &Win) -> bool {
    matches!(
        process_name(w.pid).as_str(),
        "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe" | "opera.exe" | "vivaldi.exe" | "chromium.exe" | "arc.exe"
    )
}
