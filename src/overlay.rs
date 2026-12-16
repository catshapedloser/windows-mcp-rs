//! Win32 layered-window host (v2) for the animated "Gemini is working" activity overlay.
//! Runs on its own thread so tool calls never block. Frame and Paw windows are 100% click-through;
//! the top Status Bar receives clicks ONLY for its Pause/Stop buttons while staying WS_EX_NOACTIVATE
//! (never steals focus). All overlay windows use WDA_EXCLUDEFROMCAPTURE so screenshots/OCR never see them.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::control::{AgentControl, RunState};
use crate::overlay_draw::{self, PawMood, StatusBarHitRects, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Click,
    Type,
    Scroll,
    Shortcut,
    Window,
    Scan,
    Success,
    Error,
    Wake,
}

#[derive(Clone, Debug)]
pub struct OverlayEvent {
    pub kind: ActionKind,
    pub target_hwnd: Option<isize>,
    pub point: Option<(i32, i32)>,
    pub caption: String,
    pub step: String,
    pub next_step: Option<String>,
    pub highlight_rect: Option<(i32, i32, i32, i32)>,
    pub theme_override: Option<String>,
}

impl OverlayEvent {
    pub fn wake() -> Self {
        Self::simple(ActionKind::Wake, None, None, String::new(), String::new())
    }

    pub fn simple(kind: ActionKind, target_hwnd: Option<isize>, point: Option<(i32, i32)>, caption: String, step: String) -> Self {
        Self {
            kind,
            target_hwnd,
            point,
            caption,
            step,
            next_step: None,
            highlight_rect: None,
            theme_override: None,
        }
    }
}

#[derive(Clone)]
pub struct OverlayHandle {
    tx: Option<Sender<OverlayEvent>>,
}

impl OverlayHandle {
    pub fn disabled() -> OverlayHandle {
        OverlayHandle { tx: None }
    }

    pub fn start(enabled: bool, ui_scale: f32, control: Arc<AgentControl>) -> OverlayHandle {
        if !enabled {
            return OverlayHandle::disabled();
        }
        let (tx, rx) = mpsc::channel::<OverlayEvent>();
        let _ = std::thread::Builder::new()
            .name("gemini-overlay".into())
            .spawn(move || run_loop(rx, ui_scale.clamp(0.35, 1.5), control));
        OverlayHandle { tx: Some(tx) }
    }

    /// `[W39-02]` Reposition the floating pill/chat box (cross-OS parity hook).
    pub fn notify_move_pill(&self, _spec: PillPositionSpec) {}

    /// Fire-and-forget notification; never blocks the caller.
    pub fn notify(&self, ev: OverlayEvent) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(ev);
        }
    }

    /// `[W31-02]` / `[W33-02]` Cross-OS parity status badge / live narration pill updater on Windows.
    pub fn notify_status_badge(
        &self,
        kind: ActionKind,
        caption: String,
        step: String,
        badge: String,
    ) {
        let formatted_caption = crate::overlay_draw::format_status_badge_caption(&caption, &badge);
        self.notify(OverlayEvent::simple(kind, None, None, formatted_caption, step));
    }

    /// `[W19-01]` Adds a vector annotation and immediately wakes the Windows overlay loop (`[W19-02]`).
    pub fn add_annotation(&self, ann: overlay_draw::OverlayAnnotation) {
        if let Ok(mut g) = WIN_ANNOTATIONS.get_or_init(|| Mutex::new(Vec::new())).lock() {
            while g.len() >= MAX_WIN_ANNOTATIONS {
                g.remove(0);
            }
            g.push((None, None, WinAnnotationItem::plain(ann)));
        }
        self.notify(OverlayEvent::wake());
    }

    /// `[W21-02]` Adds a tag-scoped vector annotation (e.g. `"safety_gate"`, `"human_focus"`),
    /// replacing any existing annotation with the same tag so tag clears never wipe unrelated overlays.
    pub fn add_tagged_annotation(&self, tag: &str, ann: overlay_draw::OverlayAnnotation) {
        if let Ok(mut g) = WIN_ANNOTATIONS.get_or_init(|| Mutex::new(Vec::new())).lock() {
            g.retain(|(t, _, _)| t.as_deref() != Some(tag));
            while g.len() >= MAX_WIN_ANNOTATIONS {
                g.remove(0);
            }
            g.push((Some(tag.to_string()), None, WinAnnotationItem::plain(ann)));
        }
        self.notify(OverlayEvent::wake());
    }

    /// `[W23-02]` Adds a tag-scoped vector annotation with an explicit TTL in milliseconds so
    /// `"human_focus"` / `"safety_gate"` overlays expire automatically and allow zero-CPU idle-hide.
    pub fn add_tagged_annotation_ttl(&self, tag: &str, ann: overlay_draw::OverlayAnnotation, ttl_ms: u64) {
        self.add_tagged_annotation_full(tag, ann, ttl_ms, false, false, None, None, true);
    }

    /// `[W30-02]` / `[W32-01]` Adds a tag-scoped vector annotation with optional spotlight dimming
    /// (`dim_background`), live `GetWindowRect` window-move tracking (`anchor_track`), and optional
    /// tag replacement (`replace_tag`) so repeated tagged overlays never stack duplicates.
    pub fn add_tagged_annotation_full(
        &self,
        tag: &str,
        ann: overlay_draw::OverlayAnnotation,
        ttl_ms: u64,
        dim_background: bool,
        anchor_track: bool,
        anchor_window_id: Option<u32>,
        anchor_origin: Option<[i32; 2]>,
        replace_tag: bool,
    ) {
        let exp = if ttl_ms > 0 {
            Some(Instant::now() + Duration::from_millis(ttl_ms.clamp(500, 600_000)))
        } else {
            None
        };
        let item = WinAnnotationItem {
            ann,
            dim_background,
            anchor_track,
            anchor_window_id,
            anchor_origin,
        };
        if let Ok(mut g) = WIN_ANNOTATIONS.get_or_init(|| Mutex::new(Vec::new())).lock() {
            if replace_tag {
                g.retain(|(t, _, _)| t.as_deref() != Some(tag));
            }
            while g.len() >= MAX_WIN_ANNOTATIONS {
                g.remove(0);
            }
            g.push((Some(tag.to_string()), exp, item));
            enforce_win_dim_cutout_cap(&mut g, MAX_WIN_DIM_CUTOUTS);
        }
        self.notify(OverlayEvent::wake());
    }

    /// `[W22-03]` / `[W24-02]` Stores customizable caption pill style in `WIN_CAPTION_STYLE` and wakes render loop.
    pub fn notify_caption_style(&self, style: &crate::control::CaptionStyle) {
        let lock = WIN_CAPTION_STYLE.get_or_init(|| Mutex::new(style.clone()));
        if let Ok(mut g) = lock.lock() {
            *g = style.clone();
        }
        self.notify(OverlayEvent::wake());
    }

    /// `[W21-02]` Clears only annotations matching `tag`, preserving all other annotations.
    pub fn clear_annotations_by_tag(&self, tag: &str) {
        if let Ok(mut g) = WIN_ANNOTATIONS.get_or_init(|| Mutex::new(Vec::new())).lock() {
            g.retain(|(t, _, _)| t.as_deref() != Some(tag));
        }
        self.notify(OverlayEvent::wake());
    }

    pub fn draw_rect(&self, x: i32, y: i32, w: i32, h: i32, color: (u8, u8, u8), label: String) {
        self.add_annotation(overlay_draw::OverlayAnnotation::Rect { x, y, w, h, color, label });
    }

    pub fn draw_circle(&self, cx: i32, cy: i32, r: i32, color: (u8, u8, u8), label: String) {
        self.add_annotation(overlay_draw::OverlayAnnotation::Circle { cx, cy, r, color, label });
    }

    pub fn draw_arrow(&self, x1: i32, y1: i32, x2: i32, y2: i32, color: (u8, u8, u8), label: String) {
        self.add_annotation(overlay_draw::OverlayAnnotation::Arrow { x1, y1, x2, y2, color, label });
    }

    pub fn draw_text(&self, x: i32, y: i32, text: String, color: (u8, u8, u8)) {
        self.add_annotation(overlay_draw::OverlayAnnotation::Text { x, y, text, color });
    }

    /// `[W18-02]` Stores the active cursor speed mode (`warp`/`fast`/`glide`/`slow`) in an atomic slot
    /// rendered by the Windows layered status overlay pill.
    pub fn notify_speed_sync(&self, mode: &str) {
        if let Ok(mut g) = WIN_SPEED_MODE.get_or_init(|| Mutex::new("glide".to_string())).lock() {
            *g = mode.trim().to_ascii_lowercase();
        }
        self.notify(OverlayEvent::wake());
    }

    pub fn notify_teach(&self, _step: Option<crate::overlay_draw::TeachStep>) {
        // Windows layered overlay reads `overlay_draw::global_teach().current_step()` live each frame.
        self.notify(OverlayEvent::wake());
    }

    pub fn notify_safety_gate(&self, info: Option<crate::safety_gate::SafetyGateOverlayInfo>) {
        if let Ok(mut g) = WIN_SAFETY_GATE.get_or_init(|| Mutex::new(None)).lock() {
            *g = info.map(|i| (i, Instant::now()));
        }
        self.notify(OverlayEvent::wake());
    }

    pub fn notify_hud_card(&self, card: Option<crate::overlay_draw::HudCardSpec>) {
        if let Ok(mut g) = WIN_HUD_CARD.get_or_init(|| Mutex::new(None)).lock() {
            *g = card.map(|c| {
                let ttl = Duration::from_millis(c.ttl_ms.clamp(1_000, 60_000));
                (c, Instant::now() + ttl)
            });
        }
        self.notify(OverlayEvent::wake());
    }

    pub fn clear_annotations(&self) {
        if let Ok(mut g) = WIN_ANNOTATIONS.get_or_init(|| Mutex::new(Vec::new())).lock() {
            g.clear();
        }
        self.notify(OverlayEvent::wake());
    }
}

#[derive(Clone, Debug)]
pub(crate) struct WinAnnotationItem {
    ann: overlay_draw::OverlayAnnotation,
    dim_background: bool,
    anchor_track: bool,
    anchor_window_id: Option<u32>,
    anchor_origin: Option<[i32; 2]>,
}

impl WinAnnotationItem {
    fn plain(ann: overlay_draw::OverlayAnnotation) -> Self {
        Self {
            ann,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        }
    }
}

pub(crate) const MAX_WIN_DIM_CUTOUTS: usize = overlay_draw::MAX_SPOTLIGHT_CUTOUTS;

/// `[W34-02]` Enforces a FIFO cap (`max_cutouts`, default 32 matching macOS `maxDimCutouts`) on
/// `dim_background` spotlight annotations so repeated dimmed overlays never grow unbounded.
pub(crate) fn enforce_win_dim_cutout_cap(
    list: &mut Vec<(Option<String>, Option<Instant>, WinAnnotationItem)>,
    max_cutouts: usize,
) {
    let cap = max_cutouts.max(1);
    let mut dim_count = list.iter().filter(|(_, _, item)| item.dim_background).count();
    while dim_count > cap {
        if let Some(pos) = list.iter().position(|(_, _, item)| item.dim_background) {
            list.remove(pos);
            dim_count -= 1;
        } else {
            break;
        }
    }
}

/// `[W34-02]` Computes the bounding monitor/union rectangle `[left, top, width, height]` covering
/// all active annotations across monitors, clamped to `virtual_bounds` (`[vx, vy, vw, vh]`).
/// `[W36-01]` Maximum total Win32 overlay annotations kept in FIFO memory.
pub(crate) const MAX_WIN_ANNOTATIONS: usize = 128;

/// `[W36-UX]` Persistent sticky pill flag on Windows (`true` keeps the floating pill visible while active).
static WIN_PILL_STICKY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_win_pill_sticky(sticky: bool) {
    WIN_PILL_STICKY.store(sticky, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_win_pill_sticky() -> bool {
    WIN_PILL_STICKY.load(std::sync::atomic::Ordering::Relaxed)
}

static WIN_ANNOTATIONS: OnceLock<Mutex<Vec<(Option<String>, Option<Instant>, WinAnnotationItem)>>> = OnceLock::new();
static WIN_CAPTION_STYLE: OnceLock<Mutex<crate::control::CaptionStyle>> = OnceLock::new();

pub(crate) fn current_win_caption_style() -> Option<crate::control::CaptionStyle> {
    WIN_CAPTION_STYLE
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.clone()))
}
static WIN_SAFETY_GATE: OnceLock<Mutex<Option<(crate::safety_gate::SafetyGateOverlayInfo, Instant)>>> = OnceLock::new();
static WIN_HUD_CARD: OnceLock<Mutex<Option<(crate::overlay_draw::HudCardSpec, Instant)>>> = OnceLock::new();
static WIN_SPEED_MODE: OnceLock<Mutex<String>> = OnceLock::new();

/// Returns the active Windows cursor speed mode stored by `notify_speed_sync`.
pub fn active_win_speed_mode() -> String {
    WIN_SPEED_MODE
        .get()
        .and_then(|l| l.lock().ok())
        .map(|g| g.clone())
        .unwrap_or_else(|| "glide".to_string())
}

/// `[W23-02]` Pure helper that prunes expired tagged annotations at `now`.
pub(crate) fn prune_expired_annotations<T>(
    entries: &mut Vec<(Option<String>, Option<Instant>, T)>,
    now: Instant,
) {
    entries.retain(|(_, exp, _)| exp.map(|e| now < e).unwrap_or(true));
}

fn active_win_safety_gate() -> Option<crate::safety_gate::SafetyGateOverlayInfo> {
    let mu = WIN_SAFETY_GATE.get()?;
    let mut g = mu.lock().ok()?;
    let (mut info, started) = g.as_ref()?.clone();
    let elapsed = started.elapsed().as_millis() as u64;
    if elapsed >= info.timeout_ms.saturating_add(500) {
        *g = None;
        return None;
    }
    info.remaining_ms = info.timeout_ms.saturating_sub(elapsed);
    Some(info)
}

fn active_win_annotations_with_cutouts() -> (Vec<overlay_draw::OverlayAnnotation>, Vec<[i32; 4]>) {
    let Some(mu) = WIN_ANNOTATIONS.get() else {
        return (Vec::new(), Vec::new());
    };
    let Ok(mut g) = mu.lock() else {
        return (Vec::new(), Vec::new());
    };
    prune_expired_annotations(&mut g, Instant::now());
    let mut anns = Vec::with_capacity(g.len());
    let mut cutouts = Vec::new();
    g.retain(|(_, _, item)| {
        let mut resolved = item.ann.clone();
        if item.anchor_track {
            if let (Some(hwnd_raw), Some([orig_x, orig_y])) = (item.anchor_window_id, item.anchor_origin) {
                let hw = HWND(hwnd_raw as usize as *mut _);
                if !unsafe { IsWindow(Some(hw)).as_bool() } {
                    return false;
                }
                let mut wr = RECT::default();
                if unsafe { GetWindowRect(hw, &mut wr).is_ok() } {
                    let dx = wr.left - orig_x;
                    let dy = wr.top - orig_y;
                    if dx != 0 || dy != 0 {
                        let shifted = overlay_draw::translate_annotations(std::slice::from_ref(&resolved), dx, dy);
                        if let Some(first) = shifted.into_iter().next() {
                            resolved = first;
                        }
                    }
                }
            }
        }
        if item.dim_background {
            cutouts.push(overlay_draw::annotation_spotlight_rect(&resolved));
        }
        anns.push(resolved);
        true
    });
    (anns, cutouts)
}

fn active_win_annotations() -> Vec<overlay_draw::OverlayAnnotation> {
    active_win_annotations_with_cutouts().0
}

fn active_win_hud_card() -> Option<crate::overlay_draw::HudCardSpec> {
    let lock = WIN_HUD_CARD.get()?;
    let mut g = lock.lock().ok()?;
    if let Some((ref card, deadline)) = *g {
        if Instant::now() < deadline {
            return Some(card.clone());
        }
        *g = None;
    }
    None
}

struct PillClickState {
    control: Arc<AgentControl>,
    hits: Mutex<StatusBarHitRects>,
}

static PILL_STATE: OnceLock<PillClickState> = OnceLock::new();

struct LayeredWin {
    hwnd: HWND,
    mem_dc: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    w: i32,
    h: i32,
    visible: bool,
}

impl LayeredWin {
    unsafe fn create(class_name: PCWSTR, title: PCWSTR, click_through: bool) -> Option<LayeredWin> {
        let mut ex = WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        if click_through {
            ex |= WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(ex, class_name, title, WS_POPUP, 0, 0, 1, 1, None, None, None, None).ok()?;
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let screen = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        Some(LayeredWin {
            hwnd,
            mem_dc,
            bmp: HBITMAP::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
            visible: false,
        })
    }

    unsafe fn ensure_size(&mut self, w: i32, h: i32) -> bool {
        let w = w.max(1);
        let h = h.max(1);
        if self.w == w && self.h == h && !self.bits.is_null() {
            return true;
        }
        if (w as i64)*(h as i64) > i32::MAX as i64 / 4 { return false; }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(self.mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return false;
        };
        if bits.is_null() || SelectObject(self.mem_dc, bmp.into()).0.is_null() {
            let _ = DeleteObject(bmp.into());
            return false;
        }
        // Deselect the previous DIB before deleting it or GDI leaks the object.
        if !self.bmp.0.is_null() { let _ = DeleteObject(self.bmp.into()); }
        self.bmp = bmp;
        self.bits = bits as *mut u8;
        self.w = w;
        self.h = h;
        true
    }

    fn paint(&mut self, x:i32, y:i32, w:i32, h:i32, draw:impl FnOnce(&mut [u8])) {
        // The owner stays on the message thread. Only borrow the DIB after
        // successful allocation, and end the borrow before presentation.
        unsafe {
            if self.ensure_size(w,h) && !self.bits.is_null() {
                let bytes=self.buf_mut();
                bytes.fill(0);
                draw(bytes);
                self.present(x,y);
            }
        }
    }

    unsafe fn buf_mut(&mut self) -> &mut [u8] {
        std::slice::from_raw_parts_mut(self.bits, (self.w as usize) * (self.h as usize) * 4)
    }

    unsafe fn present(&mut self, x: i32, y: i32) {
        if !self.visible {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            self.visible = true;
        }
        let pt_dst = POINT { x, y };
        let sz = SIZE { cx: self.w, cy: self.h };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            self.hwnd,
            None,
            Some(&pt_dst),
            Some(&sz),
            Some(self.mem_dc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }

    unsafe fn hide(&mut self) {
        if self.visible {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            self.visible = false;
        }
    }
}

impl Drop for LayeredWin {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.bmp.0.is_null() {
                let _ = DeleteObject(self.bmp.into());
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            let lx = (lparam.0 & 0xFFFF) as i16 as i32;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(ps) = PILL_STATE.get() {
                let hits = *ps.hits.lock().unwrap();
                let _ = overlay_draw::dispatch_pill_click(
                    hits,
                    lx,
                    ly,
                    &ps.control,
                    crate::interrupt::global(),
                );
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Size factor from the shorter side of the monitor the window is on (1.0 at 1080p, 1.6 at 2880x1800).
/// The process is per-monitor DPI aware, so all overlay sizes are physical pixels and screen-relative.
fn dpi_scale_for(hwnd: HWND) -> f32 {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let r = mi.rcMonitor;
            return overlay_draw::screen_factor(r.right - r.left, r.bottom - r.top);
        }
        overlay_draw::screen_factor(GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    }
}

fn window_rect(hwnd: isize) -> Option<RECT> {
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(h)).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_ok() && r.right > r.left + 8 && r.bottom > r.top + 8 {
            Some(r)
        } else {
            None
        }
    }
}

fn run_loop(rx: mpsc::Receiver<OverlayEvent>, ui_scale: f32, control: Arc<AgentControl>) {
    let _ = PILL_STATE.set(PillClickState {
        control: control.clone(),
        hits: Mutex::new(StatusBarHitRects::default()),
    });

    let class_name = w!("WindowsMcpGeminiOverlayV2");
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    }

    let Some(mut frame_win) = (unsafe { LayeredWin::create(class_name, w!("WindowsMcpOverlayFrame"), true) }) else {
        return;
    };
    let Some(mut paw_win) = (unsafe { LayeredWin::create(class_name, w!("WindowsMcpOverlayPaw"), true) }) else {
        return;
    };
    let Some(mut pill_win) = (unsafe { LayeredWin::create(class_name, w!("WindowsMcpOverlayPill"), false) }) else {
        return;
    };

    let start_time = Instant::now();
    let mut last_event_at: Option<Instant> = None;
    let mut target_hwnd: Option<isize> = None;
    let mut highlight_rect: Option<(i32, i32, i32, i32)> = None;
    let mut caption = String::new();
    let mut caption_started = Instant::now();
    let mut step = String::new();
    let mut next_step: Option<String> = None;
    let mut theme_override: Option<Theme> = None;

    // Curved Bezier paw glide state
    let mut paw_start = (400.0f32, 300.0f32);
    let mut paw_ctrl = (400.0f32, 260.0f32);
    let mut paw_end = (400.0f32, 300.0f32);
    let mut paw_pos = (400.0f32, 300.0f32);
    let mut glide_started = Instant::now();
    let glide_dur = 0.28f32;
    let mut has_paw = false;

    let mut mood = PawMood::Active;
    let mut mood_until = Instant::now();
    let mut click_at: Option<Instant> = None;
    let mut scan_at: Option<Instant> = None;
    let mut typing_until = Instant::now();
    let mut click_trail: Vec<(i32, i32, Instant)> = Vec::new();

    let mut frame_tick: u32 = 0;

    loop {
        // Pump Win32 messages so Pause/Stop clicks are instant
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Check if completely idle -> block with zero CPU until next event
        let win_hud_card = active_win_hud_card();
        let (win_annotations, win_cutouts) = active_win_annotations_with_cutouts();
        let has_safety_gate = active_win_safety_gate().is_some();
        let has_teach = crate::overlay_draw::global_teach().current_step().is_some();
        let active_alpha = compute_alpha(last_event_at, control.state());
        let pill_sticky = is_win_pill_sticky() && control.state() != RunState::Stopped;
        if active_alpha <= 0.005
            && win_hud_card.is_none()
            && win_annotations.is_empty()
            && !has_safety_gate
            && !has_teach
        {
            unsafe {
                frame_win.hide();
                paw_win.hide();
                if !pill_sticky {
                    pill_win.hide();
                }
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ev) => apply_event(
                    ev,
                    &mut last_event_at,
                    &mut target_hwnd,
                    &mut highlight_rect,
                    &mut caption,
                    &mut caption_started,
                    &mut step,
                    &mut next_step,
                    &mut theme_override,
                    &mut paw_start,
                    &mut paw_ctrl,
                    &mut paw_end,
                    &mut paw_pos,
                    &mut glide_started,
                    &mut has_paw,
                    &mut mood,
                    &mut mood_until,
                    &mut click_at,
                    &mut scan_at,
                    &mut typing_until,
                    &mut click_trail,
                ),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        // Drain any pending events
        while let Ok(ev) = rx.try_recv() {
            apply_event(
                ev,
                &mut last_event_at,
                &mut target_hwnd,
                &mut highlight_rect,
                &mut caption,
                &mut caption_started,
                &mut step,
                &mut next_step,
                &mut theme_override,
                &mut paw_start,
                &mut paw_ctrl,
                &mut paw_end,
                &mut paw_pos,
                &mut glide_started,
                &mut has_paw,
                &mut mood,
                &mut mood_until,
                &mut click_at,
                &mut scan_at,
                &mut typing_until,
                &mut click_trail,
            );
        }

        let now = Instant::now();
        let t = start_time.elapsed().as_secs_f32();
        let alpha = compute_alpha(last_event_at, control.state());
        let theme = theme_override.unwrap_or_else(|| Theme::parse(&control.theme()));

        // Advance Bezier curved glide + hop arc
        let u = (glide_started.elapsed().as_secs_f32() / glide_dur).clamp(0.0, 1.0);
        let e = if u >= 1.0 { 1.0 } else { let c1 = 1.35; let c3 = c1 + 1.0; 1.0 + c3 * (u - 1.0).powi(3) + c1 * (u - 1.0).powi(2) };
        let inv = 1.0 - e;
        paw_pos.0 = inv * inv * paw_start.0 + 2.0 * inv * e * paw_ctrl.0 + e * e * paw_end.0;
        paw_pos.1 = inv * inv * paw_start.1 + 2.0 * inv * e * paw_ctrl.1 + e * e * paw_end.1;
        let hop_z = if u < 0.99 { (u * std::f32::consts::PI).sin() } else { 0.0 };

        // Determine current paw mood
        let cur_mood = if now < mood_until {
            mood
        } else if now < typing_until {
            PawMood::Type
        } else if last_event_at.map(|le| le.elapsed().as_secs_f32() > 1.8).unwrap_or(false) {
            PawMood::Sleepy
        } else {
            PawMood::Active
        };

        let (squish, ripple_t) = if let Some(ca) = click_at {
            let dt = ca.elapsed().as_secs_f32();
            if dt < 0.55 {
                let sq = if dt < 0.14 { (dt / 0.14 * std::f32::consts::PI).sin() } else { 0.0 };
                (sq, Some((dt / 0.55).clamp(0.0, 1.0)))
            } else {
                click_at = None;
                (0.0, None)
            }
        } else {
            (0.0, None)
        };

        let scan_progress = if let Some(sa) = scan_at {
            let dt = sa.elapsed().as_secs_f32();
            if dt < 0.85 {
                Some(dt / 0.85)
            } else {
                scan_at = None;
                None
            }
        } else {
            None
        };

        // 1. Target window halftone glow + scan sweep + highlight box (silky 60fps motion)
        frame_tick = frame_tick.wrapping_add(1);
        let _ = frame_tick;
        {
            if let Some(hwnd) = target_hwnd {
                if let Some(r) = window_rect(hwnd) {
                    let w = (r.right - r.left).min(3840);
                    let h = (r.bottom - r.top).min(2160);
                    let dpi = dpi_scale_for(HWND(hwnd as *mut _));
                    let local_hi = highlight_rect.map(|(hx, hy, hw, hh)| (hx - r.left, hy - r.top, hw, hh));
                    unsafe {
                        if frame_win.ensure_size(w, h) {
                            click_trail.retain(|(_, _, at)| at.elapsed().as_secs_f32() < 3.6);
                            let local_trail: Vec<(f32, f32, f32)> = click_trail
                                .iter()
                                .map(|&(tx, ty, at)| ((tx - r.left) as f32, (ty - r.top) as f32, (at.elapsed().as_secs_f32() / 3.6).clamp(0.0, 1.0)))
                                .collect();
                            overlay_draw::draw_target_frame(
                                frame_win.buf_mut(),
                                w,
                                h,
                                t,
                                alpha,
                                theme,
                                dpi,
                                ui_scale,
                                scan_progress,
                                local_hi,
                                now < typing_until,
                                &local_trail,
                            );
                            {
                                let (anns, cutouts) = active_win_annotations_with_cutouts();
                                if !cutouts.is_empty() {
                                    let local_cutouts: Vec<[i32; 4]> = cutouts
                                        .iter()
                                        .map(|c| [c[0] - r.left, c[1] - r.top, c[2], c[3]])
                                        .collect();
                                    overlay_draw::draw_spotlight_dim(frame_win.buf_mut(), w, h, &local_cutouts, alpha);
                                }
                                if !anns.is_empty() {
                                    let local_anns = overlay_draw::translate_annotations(&anns, -r.left, -r.top);
                                    overlay_draw::draw_annotations(frame_win.buf_mut(), w, h, alpha, dpi * ui_scale, &local_anns);
                                }
                            }
                            if let Some(mut local_tstep) = crate::overlay_draw::global_teach().current_step() {
                                local_tstep.x -= r.left;
                                local_tstep.y -= r.top;
                                overlay_draw::draw_teach_highlight(frame_win.buf_mut(), w, h, t, &local_tstep, theme, dpi);
                            }
                            if let Some(mut local_card) = win_hud_card.clone() {
                                if let Some((ax, ay)) = local_card.anchor {
                                    local_card.anchor = Some((ax - r.left, ay - r.top));
                                }
                                let _ = overlay_draw::draw_hud_card(frame_win.buf_mut(), w, h, &local_card, theme, dpi * ui_scale);
                            }
                            frame_win.present(r.left, r.top);
                        }
                    }
                } else {
                    unsafe { frame_win.hide(); }
                }
            } else if let Some(mut tstep) = crate::overlay_draw::global_teach().current_step() {
                // [W16-02] Multi-monitor Teach fallback via MonitorFromPoint + GetMonitorInfoW
                let mut mon_left = 0i32;
                let mut mon_top = 0i32;
                let mut scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(640);
                let mut scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(480);
                unsafe {
                    use windows::Win32::Graphics::Gdi::{
                        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
                    };
                    let pt = POINT {
                        x: tstep.x + tstep.w / 2,
                        y: tstep.y + tstep.h / 2,
                    };
                    let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
                    if !hmon.is_invalid() {
                        let mut mi: MONITORINFO = std::mem::zeroed();
                        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                            mon_left = mi.rcMonitor.left;
                            mon_top = mi.rcMonitor.top;
                            scr_w = (mi.rcMonitor.right - mi.rcMonitor.left).max(640);
                            scr_h = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(480);
                        }
                    }
                    tstep.x -= mon_left;
                    tstep.y -= mon_top;
                    if frame_win.ensure_size(scr_w, scr_h) {
                        frame_win.buf_mut().fill(0);
                        overlay_draw::draw_teach_highlight(
                            frame_win.buf_mut(),
                            scr_w,
                            scr_h,
                            t,
                            &tstep,
                            theme,
                            1.0,
                        );
                        frame_win.present(mon_left, mon_top);
                    }
                }
            } else if let Some(mut card) = win_hud_card.clone() {
                let mut mon_left = 0i32;
                let mut mon_top = 0i32;
                let mut scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(640);
                let mut scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(480);
                if let Some((ax, ay)) = card.anchor {
                    unsafe {
                        use windows::Win32::Graphics::Gdi::{
                            GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
                        };
                        let hmon = MonitorFromPoint(POINT { x: ax, y: ay }, MONITOR_DEFAULTTONEAREST);
                        if !hmon.is_invalid() {
                            let mut mi: MONITORINFO = std::mem::zeroed();
                            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                                mon_left = mi.rcMonitor.left;
                                mon_top = mi.rcMonitor.top;
                                scr_w = (mi.rcMonitor.right - mi.rcMonitor.left).max(640);
                                scr_h = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(480);
                            }
                        }
                    }
                    card.anchor = Some((ax - mon_left, ay - mon_top));
                }
                frame_win.paint(mon_left, mon_top, scr_w, scr_h, |buffer| {
                    let _ = overlay_draw::draw_hud_card(buffer, scr_w, scr_h, &card, theme, ui_scale);
                    if !win_annotations.is_empty() {
                        if !win_cutouts.is_empty() {
                            let local_cutouts: Vec<[i32; 4]> = win_cutouts
                                .iter()
                                .map(|c| [c[0] - mon_left, c[1] - mon_top, c[2], c[3]])
                                .collect();
                            overlay_draw::draw_spotlight_dim(buffer, scr_w, scr_h, &local_cutouts, 1.0);
                        }
                        let offset_anns = overlay_draw::translate_annotations(&win_annotations, -mon_left, -mon_top);
                        overlay_draw::draw_annotations(buffer, scr_w, scr_h, 1.0, ui_scale, &offset_anns);
                    }
                });
            } else if !win_annotations.is_empty() {
                let virt_x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
                let virt_y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
                let virt_w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }
                    .max(unsafe { GetSystemMetrics(SM_CXSCREEN) })
                    .max(640);
                let virt_h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }
                    .max(unsafe { GetSystemMetrics(SM_CYSCREEN) })
                    .max(480);
                let mut mon_rects: Vec<[i32; 4]> = Vec::new();
                unsafe {
                    use windows::Win32::Graphics::Gdi::{
                        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
                    };
                    for ann in &win_annotations {
                        let (ax, ay) = match ann {
                            overlay_draw::OverlayAnnotation::Rect { x, y, .. } => (*x, *y),
                            overlay_draw::OverlayAnnotation::Circle { cx, cy, .. } => (*cx, *cy),
                            overlay_draw::OverlayAnnotation::Arrow { x1, y1, .. } => (*x1, *y1),
                            overlay_draw::OverlayAnnotation::Callout { x, y, .. } => (*x, *y),
                            overlay_draw::OverlayAnnotation::Text { x, y, .. } => (*x, *y),
                        };
                        let hmon = MonitorFromPoint(POINT { x: ax, y: ay }, MONITOR_DEFAULTTONEAREST);
                        if !hmon.is_invalid() {
                            let mut mi: MONITORINFO = std::mem::zeroed();
                            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                                let mr = [
                                    mi.rcMonitor.left,
                                    mi.rcMonitor.top,
                                    (mi.rcMonitor.right - mi.rcMonitor.left).max(640),
                                    (mi.rcMonitor.bottom - mi.rcMonitor.top).max(480),
                                ];
                                if !mon_rects.contains(&mr) {
                                    mon_rects.push(mr);
                                }
                            }
                        }
                    }
                }
                let [mon_left, mon_top, scr_w, scr_h] =
                    overlay_draw::compute_annotation_union_rect(&mon_rects, [virt_x, virt_y, virt_w, virt_h]);
                frame_win.paint(mon_left, mon_top, scr_w, scr_h, |buffer| {
                    if !win_cutouts.is_empty() {
                        let local_cutouts: Vec<[i32; 4]> = win_cutouts
                            .iter()
                            .map(|c| [c[0] - mon_left, c[1] - mon_top, c[2], c[3]])
                            .collect();
                        overlay_draw::draw_spotlight_dim(buffer, scr_w, scr_h, &local_cutouts, 1.0);
                    }
                    let offset_anns = overlay_draw::translate_annotations(&win_annotations, -mon_left, -mon_top);
                    overlay_draw::draw_annotations(buffer, scr_w, scr_h, 1.0, ui_scale, &offset_anns);
                });
            } else {
                unsafe { frame_win.hide(); }
            }
        }

        // 2. Expressive cat-paw cursor + typewriter caption bubble
        if has_paw {
            let dpi = dpi_scale_for(paw_win.hwnd);
            let eff = (dpi * ui_scale).clamp(0.5, 3.2);
            let (win_w, win_h) = overlay_draw::paw_window_size(eff);
            let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
            let right_room = win_w as f32 - 44.0 * eff;
            let bubble_left = (paw_pos.0 as i32) + right_room as i32 > scr_w;
            let local_px = if bubble_left { win_w as f32 - 62.0 * eff } else { 44.0 * eff };
            let local_py = win_h as f32 * 0.32;
            let lockon_t = if u > 0.35 && u < 1.0 { Some(((u - 0.35) / 0.65).clamp(0.0, 1.0)) } else { None };

            // Typewriter reveal (~60 chars/sec)
            let chars_shown = ((caption_started.elapsed().as_secs_f32() * 90.0) as usize).max(8);
            let revealed: String = caption.chars().take(chars_shown).collect();

            unsafe {
                if paw_win.ensure_size(win_w, win_h) {
                    overlay_draw::draw_paw_and_bubble(
                        paw_win.buf_mut(),
                        win_w,
                        win_h,
                        local_px,
                        local_py,
                        t,
                        alpha,
                        cur_mood,
                        squish,
                        ripple_t,
                        lockon_t,
                        hop_z,
                        &revealed,
                        next_step.as_deref(),
                        bubble_left,
                        theme,
                        dpi,
                        ui_scale,
                    );
                    paw_win.present((paw_pos.0 - local_px) as i32, (paw_pos.1 - local_py) as i32);
                }
            }
        }

        // 3. Interactive top-center status bar with sparkline & Pause/Stop buttons
        let dpi = dpi_scale_for(pill_win.hwnd);
        let eff = (dpi * ui_scale).clamp(0.5, 3.2);
        let (pill_w, pill_h) = overlay_draw::pill_size(eff);
        let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
        let pill_x = (scr_w - pill_w) / 2;
        let pill_y = (10.0 * eff) as i32;
        let spark = control.sparkline_buckets();
        unsafe {
            if pill_win.ensure_size(pill_w, pill_h) {
                let active_sg = active_win_safety_gate();
                let hits = if let Some(ref sg) = active_sg {
                    overlay_draw::draw_safety_gate_bar(
                        pill_win.buf_mut(),
                        pill_w,
                        pill_h,
                        sg,
                        theme,
                        dpi,
                        ui_scale,
                    )
                } else {
                    let cap_style = current_win_caption_style();
                    overlay_draw::draw_status_pill_with_style(
                        pill_win.buf_mut(),
                        pill_w,
                        pill_h,
                        t,
                        alpha,
                        &step,
                        control.step_count(),
                        control.elapsed_secs(),
                        control.computer(),
                        control.state(),
                        &spark,
                        theme,
                        dpi,
                        ui_scale,
                        cap_style.as_ref(),
                    )
                };
                if let Some(ps) = PILL_STATE.get() {
                    *ps.hits.lock().unwrap() = hits;
                }
                pill_win.present(pill_x, pill_y);
            }
        }

        std::thread::sleep(Duration::from_millis(16)); // ~60fps smooth motion
    }
}

fn compute_alpha(last_event_at: Option<Instant>, state: RunState) -> f32 {
    if state != RunState::Running {
        // Keep status bar visible while paused/stopped so user can click Resume!
        return 0.96;
    }
    let Some(last) = last_event_at else {
        return 0.0;
    };
    let idle = last.elapsed().as_secs_f32();
    if idle < 4.0 {
        1.0
    } else if idle < 18.0 {
        // Stay persistently visible across multi-turn agent thinking with a gentle living breath
        (0.90 + 0.07 * ((idle - 4.0) * 2.2).sin()).clamp(0.80, 1.0)
    } else if idle < 20.0 {
        // Silky cubic ease-out once the agent finishes
        let u = ((idle - 18.0) / 2.0).clamp(0.0, 1.0);
        let inv = 1.0 - u;
        (inv * inv * inv * 0.90).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_event(
    ev: OverlayEvent,
    last_event_at: &mut Option<Instant>,
    target_hwnd: &mut Option<isize>,
    highlight_rect: &mut Option<(i32, i32, i32, i32)>,
    caption: &mut String,
    caption_started: &mut Instant,
    step: &mut String,
    next_step: &mut Option<String>,
    theme_override: &mut Option<Theme>,
    paw_start: &mut (f32, f32),
    paw_ctrl: &mut (f32, f32),
    paw_end: &mut (f32, f32),
    paw_pos: &mut (f32, f32),
    glide_started: &mut Instant,
    has_paw: &mut bool,
    mood: &mut PawMood,
    mood_until: &mut Instant,
    click_at: &mut Option<Instant>,
    scan_at: &mut Option<Instant>,
    typing_until: &mut Instant,
    click_trail: &mut Vec<(i32, i32, Instant)>,
) {
    if ev.kind == ActionKind::Wake {
        return;
    }
    let now = Instant::now();
    *last_event_at = Some(now);
    if ev.target_hwnd.is_some() {
        *target_hwnd = ev.target_hwnd;
    }
    if ev.highlight_rect.is_some() {
        *highlight_rect = ev.highlight_rect;
    } else if matches!(ev.kind, ActionKind::Scan | ActionKind::Window) {
        *highlight_rect = None;
    }
    if let Some(th) = ev.theme_override {
        *theme_override = Some(Theme::parse(&th));
    }
    if !ev.caption.is_empty() && *caption != ev.caption {
        *caption = ev.caption;
        *caption_started = now;
    }
    if !ev.step.is_empty() {
        *step = ev.step;
    }
    *next_step = ev.next_step;

    if let Some((px, py)) = ev.point {
        let tx = px as f32;
        let ty = py as f32;
        if !*has_paw {
            *paw_start = (tx, ty);
            *paw_ctrl = (tx, ty);
            *paw_end = (tx, ty);
            *paw_pos = (tx, ty);
            *has_paw = true;
        } else {
            *paw_start = *paw_pos;
            *paw_end = (tx, ty);
            let mx = (paw_start.0 + tx) * 0.5;
            let my = (paw_start.1 + ty) * 0.5 - 38.0; // gentle upward arc
            *paw_ctrl = (mx, my);
            *glide_started = now;
        }
    }

    match ev.kind {
        ActionKind::Click => {
            *click_at = Some(now);
            if let Some((px, py)) = ev.point {
                click_trail.push((px, py, now));
                if click_trail.len() > 6 { click_trail.remove(0); }
            }
            *mood = PawMood::Click;
            *mood_until = now + Duration::from_millis(450);
        }
        ActionKind::Type => {
            *typing_until = now + Duration::from_millis(900);
            *mood = PawMood::Type;
            *mood_until = now + Duration::from_millis(900);
        }
        ActionKind::Scan => {
            *scan_at = Some(now);
            *mood = PawMood::Active;
            *mood_until = now + Duration::from_millis(850);
        }
        ActionKind::Success => {
            *mood = PawMood::Success;
            *mood_until = now + Duration::from_millis(950);
        }
        ActionKind::Error => {
            *mood = PawMood::Error;
            *mood_until = now + Duration::from_millis(1200);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w23_win_annotations_ttl_pruning() {
        let now = Instant::now();
        let mut entries = vec![
            (Some("expired".to_string()), Some(now - Duration::from_secs(1)), 1u32),
            (Some("active".to_string()), Some(now + Duration::from_secs(30)), 2u32),
            (None, None, 3u32),
        ];
        prune_expired_annotations(&mut entries, now);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].2, 2);
        assert_eq!(entries[1].2, 3);
    }
}

#[cfg(test)]
mod w33_overlay_tests {
    use crate::overlay_draw::format_status_badge_caption;

    #[test]
    fn test_w33_02_windows_notify_status_badge_formatting() {
        assert_eq!(
            format_status_badge_caption("Batch 1/3: Click", "STEP 1/3"),
            "[STEP 1/3] Batch 1/3: Click"
        );
        assert_eq!(
            format_status_badge_caption("[STEP 1/3] Already bracketed", "STEP 1/3"),
            "[STEP 1/3] Already bracketed"
        );
        assert_eq!(
            format_status_badge_caption("Plain caption", ""),
            "Plain caption"
        );
    }
}


/// `[W39-02]` Specification for agent/context-aware floating pill repositioning.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PillPositionSpec {
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub avoid_rect: Option<[f64; 4]>,
    #[serde(default)]
    pub force: bool,
}
