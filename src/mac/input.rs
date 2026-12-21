//! Real mouse/keyboard input through CGEvent (needs the Accessibility permission).
//!
//! Physical `CGEventPost` HID sequences are serialized with a dedicated `HID_LOCK` mutex so
//! concurrent `spawn_blocking` automation tasks never interleave mouse/key down/up events,
//! while read-only AX queries and background actions run fully in parallel.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use super::ffi::*;

static HID_LOCK: Mutex<()> = Mutex::new(());

/// Configurable cursor movement physics mode.
/// Default is `Warp` (instant) so headless benchmarks pay zero overhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CursorGlideMode {
    Warp = 0,
    Fast = 1,
    Glide = 2,
    Slow = 3,
}

impl CursorGlideMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fast" | "quick" | "snappy" => CursorGlideMode::Fast,
            "glide" | "smooth" | "human" | "follow" => CursorGlideMode::Glide,
            "slow" | "demo" | "cinematic" => CursorGlideMode::Slow,
            _ => CursorGlideMode::Warp,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => CursorGlideMode::Fast,
            2 => CursorGlideMode::Glide,
            3 => CursorGlideMode::Slow,
            _ => CursorGlideMode::Warp,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CursorGlideMode::Warp => "warp",
            CursorGlideMode::Fast => "fast",
            CursorGlideMode::Glide => "glide",
            CursorGlideMode::Slow => "slow",
        }
    }
}

static CURSOR_MODE: AtomicU8 = AtomicU8::new(CursorGlideMode::Warp as u8);
static CURSOR_GLIDE_MS: AtomicU64 = AtomicU64::new(220);
static CURSOR_ENV_INIT: std::sync::Once = std::sync::Once::new();

fn init_cursor_from_env() {
    CURSOR_ENV_INIT.call_once(|| {
        if let Ok(env_val) = std::env::var("MAC_MCP_CURSOR_MODE") {
            if !env_val.trim().is_empty() {
                CURSOR_MODE.store(CursorGlideMode::parse(&env_val) as u8, Ordering::Release);
            }
        }
        if let Ok(env_val) = std::env::var("MAC_MCP_CURSOR_GLIDE_MS") {
            if let Ok(ms) = env_val.trim().parse::<u64>() {
                CURSOR_GLIDE_MS.store(ms.clamp(20, 2000), Ordering::Release);
            }
        }
    });
}

pub fn configure_cursor_glide(mode: &str, base_ms: u64) {
    init_cursor_from_env();
    CURSOR_MODE.store(CursorGlideMode::parse(mode) as u8, Ordering::Release);
    CURSOR_GLIDE_MS.store(base_ms.clamp(20, 2000), Ordering::Release);
}

pub fn set_cursor_mode(mode: &str) -> CursorGlideMode {
    init_cursor_from_env();
    let parsed = CursorGlideMode::parse(mode);
    CURSOR_MODE.store(parsed as u8, Ordering::Release);
    parsed
}

pub fn set_cursor_glide_ms(base_ms: u64) -> u64 {
    init_cursor_from_env();
    let clamped = base_ms.clamp(20, 2000);
    CURSOR_GLIDE_MS.store(clamped, Ordering::Release);
    clamped
}

pub fn current_glide_mode() -> CursorGlideMode {
    init_cursor_from_env();
    CursorGlideMode::from_u8(CURSOR_MODE.load(Ordering::Acquire))
}

pub fn current_glide_base_ms() -> u64 {
    init_cursor_from_env();
    CURSOR_GLIDE_MS.load(Ordering::Acquire)
}

/// Quintic minimum-jerk ease-in-out curve `10t^3 - 15t^4 + 6t^5` for natural human-followable motion.
#[inline]
pub fn minimum_jerk(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (10.0 + t * (-15.0 + 6.0 * t))
}

/// Distance-adaptive cursor glide duration in seconds (`0.0` in `Warp` mode).
pub fn adaptive_glide_duration_s(
    from: (i32, i32),
    to: (i32, i32),
    mode: CursorGlideMode,
    base_ms: u64,
) -> f64 {
    if mode == CursorGlideMode::Warp {
        return 0.0;
    }
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 2.0 {
        return 0.0;
    }
    let scale = (dist / 500.0).sqrt().clamp(0.45, 1.65);
    let base_s = (base_ms.clamp(20, 2000) as f64) / 1000.0;
    match mode {
        CursorGlideMode::Warp => 0.0,
        CursorGlideMode::Fast => (base_s * 0.55 * scale).clamp(0.05, 0.24),
        CursorGlideMode::Glide => (base_s * scale).clamp(0.09, 0.48),
        CursorGlideMode::Slow => (base_s * 1.75 * scale).clamp(0.18, 0.85),
    }
}

/// Generates smooth minimum-jerk waypoints from `from` to `to` for the given `duration_s` at 60Hz.
pub fn plan_glide_points(from: (i32, i32), to: (i32, i32), duration_s: f64) -> Vec<(i32, i32)> {
    if duration_s <= 0.0 || from == to {
        return vec![to];
    }
    let steps = ((duration_s * 60.0).round() as usize).clamp(2, 600);
    let mut pts = Vec::with_capacity(steps);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let eased = minimum_jerk(t);
        let x = from.0 + ((to.0 - from.0) as f64 * eased).round() as i32;
        let y = from.1 + ((to.1 - from.1) as f64 * eased).round() as i32;
        pts.push((x, y));
    }
    if let Some(last) = pts.last_mut() {
        *last = to;
    }
    pts
}

const HID: u32 = 0; // kCGHIDEventTap
const MOUSE_MOVED: u32 = 5;
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const LEFT_DRAGGED: u32 = 6;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const FIELD_CLICK_STATE: u32 = 1;

/// Maximum UTF-16 code units sent in one `CGEventKeyboardSetUnicodeString` keydown/keyup pair.
/// CoreGraphics supports up to 20 UniChars per event; 16 stays safely within the macOS limit.
pub const UNICODE_BURST_MAX_UNITS: usize = 16;

/// Safe macOS HID cadence between consecutive chunked keyboard bursts for native apps.
pub const INTER_CHUNK_DELAY_NATIVE: Duration = Duration::from_millis(2);
/// Safe macOS HID cadence between consecutive chunked keyboard bursts for web/Chromium/Electron inputs.
pub const INTER_CHUNK_DELAY_WEB: Duration = Duration::from_millis(4);
/// Post-burst drain delay after the final chunk so target input queues finish committing trailing text.
pub const TAIL_DRAIN_NATIVE: Duration = Duration::from_millis(10);
pub const TAIL_DRAIN_WEB: Duration = Duration::from_millis(30);
/// Pause between Cmd+A and Backspace so async web/Electron renderers apply selection before deleting.
pub const SELECT_ALL_DELETE_GAP: Duration = Duration::from_millis(12);

/// Returns `(inter_chunk_delay, tail_drain)` for native vs web/Chromium/Electron targets.
pub const fn chunk_cadence(web: bool) -> (Duration, Duration) {
    if web {
        (INTER_CHUNK_DELAY_WEB, TAIL_DRAIN_WEB)
    } else {
        (INTER_CHUNK_DELAY_NATIVE, TAIL_DRAIN_NATIVE)
    }
}

pub const SHIFT: u64 = 0x0002_0000;
pub const CONTROL: u64 = 0x0004_0000;
pub const OPTION: u64 = 0x0008_0000;
pub const COMMAND: u64 = 0x0010_0000;
pub const FN: u64 = 0x0080_0000;

pub const K_RETURN: u16 = 36;
pub const K_TAB: u16 = 48;
pub const K_DELETE: u16 = 51;
pub const K_ESCAPE: u16 = 53;
pub const K_FORWARD_DELETE: u16 = 117;
pub const K_A: u16 = 0;
const K_V: u16 = 9;
pub const K_UP: u16 = 126;
pub const K_DOWN: u16 = 125;

#[inline]
pub fn with_hid_lock<R>(f: impl FnOnce() -> R) -> R {
    let _guard = HID_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

/// Synthetic event tag written to `kCGEventSourceUserData` (field 42) on every posted `CGEvent`
/// so the passive `CGEventTap` distinguishes agent events from physical human input with zero ambiguity.
pub const SYNTHETIC_EVENT_TAG: i64 = crate::interrupt::SYNTHETIC_EVENT_TAG;

pub(super) fn check_input() -> Result<(), String> {
    crate::interrupt::check_interrupt()?;
    crate::pilot::availability::require_desktop()
}
fn post_unlocked(e: CGEventRef) {
    if !e.is_null() {
        unsafe {
            CGEventSetIntegerValueField(e, kCGEventSourceUserData, SYNTHETIC_EVENT_TAG);
            CGEventPost(HID, e);
            CFRelease(e);
        }
    }
}

fn pt(x: i32, y: i32) -> CGPoint {
    CGPoint { x: x as f64, y: y as f64 }
}

fn move_to_unlocked(x: i32, y: i32) {
    crate::interrupt::global().mark_synthetic_cursor(x, y);
    unsafe { post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), MOUSE_MOVED, pt(x, y), 0)) }
}

pub fn move_to(x: i32, y: i32) {
    if check_input().is_err(){return}
    with_hid_lock(|| move_to_unlocked(x, y));
}

fn button_types(button: &str) -> (u32, u32, u32) {
    match button {
        "right" => (RIGHT_DOWN, RIGHT_UP, 1),
        "middle" => (OTHER_DOWN, OTHER_UP, 2),
        _ => (LEFT_DOWN, LEFT_UP, 0),
    }
}

pub fn click_flags(x: i32, y: i32, button: &str, clicks: u32, flags: u64) {
    if check_input().is_err(){return}
    with_hid_lock(|| {
        let (d, u, b) = button_types(button);
        let count = clicks.max(1);
        move_to_unlocked(x, y);
        let discrete = count > 3;
        for i in 1..=count {
            if check_input().is_err() {
                break;
            }
            let click_state = if discrete { 1 } else { i as i64 };
            unsafe {
                for ty in [d, u] {
                    let e = CGEventCreateMouseEvent(std::ptr::null(), ty, pt(x, y), b);
                    if !e.is_null() {
                        CGEventSetIntegerValueField(e, FIELD_CLICK_STATE, click_state);
                        if flags != 0 {
                            CGEventSetFlags(e, flags);
                        }
                    }
                    post_unlocked(e);
                }
            }
            if discrete && i < count {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    });
}

/// An app that is not in front ignores a mouse event that does not name the
/// window it lands in. Chrome drops such clicks without a sound.
struct Addressed {
    window: u32,
    origin: (i32, i32),
}

/// Chooses the topmost visible same-PID window under the click point first (preserving
/// open dropdown/menu popups), falling back to an explicit occluded `window_handle`.
pub(super) fn choose_addressed_window(
    under_same_pid: Option<(u32, (i32, i32))>,
    explicit_wid: Option<(u32, (i32, i32))>,
) -> Option<(u32, (i32, i32))> {
    under_same_pid.or(explicit_wid)
}

impl Addressed {
    fn under(pid: i32, at: (i32, i32)) -> Option<Self> {
        super::sys::window_under(pid, at.0, at.1).map(|(window, r)| Self { window, origin: (r.left, r.top) })
    }

    /// Prefers the topmost visible same-PID window under `at` (e.g. an open dropdown popup),
    /// falling back to `wid` only when no visible same-PID window covers `at`.
    fn for_target(pid: i32, wid: Option<u32>, at: (i32, i32)) -> Option<Self> {
        let under = Self::under(pid, at).map(|a| (a.window, a.origin));
        let explicit = wid
            .and_then(|id| super::sys::visible_window(id).filter(|w| w.pid == pid))
            .map(|w| (w.id, (w.rect.left, w.rect.top)));
        choose_addressed_window(under, explicit).map(|(window, origin)| Self { window, origin })
    }

    unsafe fn stamp(&self, e: CGEventRef, at: (i32, i32)) {
        // kCGWindowNumber, then the two "window under the mouse pointer" fields.
        for field in [51, 91, 92] {
            CGEventSetIntegerValueField(e, field, i64::from(self.window));
        }
        type Place = unsafe extern "C" fn(CGEventRef, CGPoint);
        static PLACE: std::sync::OnceLock<Option<Place>> = std::sync::OnceLock::new();
        let place = PLACE.get_or_init(|| {
            let found = libc::dlsym(libc::RTLD_DEFAULT, c"CGEventSetWindowLocation".as_ptr());
            (!found.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, Place>(found))
        });
        if let Some(place) = place {
            place(e, pt(at.0 - self.origin.0, at.1 - self.origin.1));
        }
    }
}

unsafe fn send_mouse(pid: i32, to: &Option<Addressed>, ty: u32, at: (i32, i32), button: u32, clicks: Option<i64>) -> bool {
    let e = CGEventCreateMouseEvent(std::ptr::null(), ty, pt(at.0, at.1), button);
    if e.is_null() {
        return false;
    }
    CGEventSetIntegerValueField(e, kCGEventSourceUserData, SYNTHETIC_EVENT_TAG);
    if let Some(clicks) = clicks {
        CGEventSetIntegerValueField(e, FIELD_CLICK_STATE, clicks);
    }
    if let Some(to) = to {
        to.stamp(e, at);
    }
    CGEventPostToPid(pid, e);
    CFRelease(e as CFTypeRef);
    true
}

/// `[W39-01]` Posts synthetic mouse click(s) directly to a target PID (and optional
/// `window_handle`) via `CGEventPostToPid` with `kCGEventMouseMoved` pre-warm and
/// proper `FIELD_CLICK_STATE = 1..=clicks` WITHOUT moving the real cursor or stealing focus.
pub fn click_to_pid_window(
    pid: i32,
    wid: Option<u32>,
    x: i32,
    y: i32,
    button: &str,
    clicks: u32,
) -> bool {
    if check_input().is_err(){return false}
    if pid <= 0 {
        return false;
    }
    let (d, u, b) = button_types(button);
    let count = clicks.max(1);
    let discrete = count > 3;
    let mut posted = false;
    crate::interrupt::global().mark_synthetic_input();
    let to = Addressed::for_target(pid, wid, (x, y));
    // Pre-warm target PID hover/hit-test state with kCGEventMouseMoved (5).
    unsafe { send_mouse(pid, &to, 5, (x, y), 0, None) };
    for i in 1..=count {
        if check_input().is_err() {
            break;
        }
        let click_state = if discrete { 1 } else { i as i64 };
        for ty in [d, u] {
            posted |= unsafe { send_mouse(pid, &to, ty, (x, y), b, Some(click_state)) };
        }
        if discrete && i < count {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    posted
}

/// `[W39-01]` Posts synthetic mouse click(s) directly to a target PID via `CGEventPostToPid`.
pub fn click_to_pid(pid: i32, x: i32, y: i32, button: &str, clicks: u32) -> bool {
    click_to_pid_window(pid, None, x, y, button, clicks)
}

pub fn click(x: i32, y: i32, button: &str, clicks: u32) {
    click_flags(x, y, button, clicks, 0)
}

/// Line units as (vertical, horizontal). CoreGraphics counts up and left as
/// positive, so horizontal is flipped to keep "right" positive here.
fn wheel(horizontal: bool, amount: i32) -> (i32, i32) {
    if horizontal { (0, -amount * 3) } else { (amount * 3, 0) }
}

pub fn scroll(horizontal: bool, amount: i32) {
    if check_input().is_err(){return}
    with_hid_lock(|| {
        crate::interrupt::global().mark_synthetic_input();
        let (v, h) = wheel(horizontal, amount);
        unsafe { post_unlocked(CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, v, h, 0)) }
    });
}

/// Splits large scroll wheel counts (e.g. `wheel_times = 60..400`) into bounded
/// per-event impulses so Chromium/Electron compositors never drop or clamp single
/// giant wheel ticks. Preserves exact sign and total sum.
pub(crate) fn plan_scroll_chunks(amount: i32, max_chunk: i32) -> Vec<i32> {
    if amount == 0 {
        return Vec::new();
    }
    let cap = i64::from(max_chunk.max(1));
    let sign = if amount < 0 { -1 } else { 1 };
    let mut rem = i64::from(amount).abs();
    let mut chunks = Vec::with_capacity(((rem + cap - 1) / cap) as usize);
    while rem > 0 {
        let step = rem.min(cap) as i32;
        chunks.push(step * sign);
        rem -= i64::from(step);
    }
    chunks
}

/// The wheel turned over one app's window (optionally pinned to `wid`), leaving
/// the pointer where it is. Large wheel counts are chunked into bounded impulses
/// (`<= 10` notches per event) so Chromium/Electron reliably scrolls both up and down.
pub fn scroll_to_pid_window(
    pid: i32,
    wid: Option<u32>,
    x: i32,
    y: i32,
    horizontal: bool,
    amount: i32,
) -> bool {
    if pid <= 0 || check_input().is_err() {
        return false;
    }
    let bounded = amount.clamp(-1000, 1000);
    let chunks = plan_scroll_chunks(bounded, 10);
    if chunks.is_empty() {
        return true;
    }
    let to = Addressed::for_target(pid, wid, (x, y));
    crate::interrupt::global().mark_synthetic_input();
    let last = chunks.len().saturating_sub(1);
    let mut posted = false;
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if check_input().is_err() {
            break;
        }
        let (v, h) = wheel(horizontal, chunk);
        unsafe {
            let e = CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, v, h, 0);
            if e.is_null() {
                continue;
            }
            CGEventSetIntegerValueField(e, kCGEventSourceUserData, SYNTHETIC_EVENT_TAG);
            CGEventSetLocation(e, pt(x, y));
            if let Some(ref addr) = to {
                addr.stamp(e, (x, y));
            }
            CGEventPostToPid(pid, e);
            CFRelease(e as CFTypeRef);
            posted = true;
        }
        if idx < last {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    posted
}

/// The wheel turned over one app's window, leaving the pointer where it is.
/// Many web pages show Accessibility no scroll area but still take this.
pub fn scroll_to_pid(pid: i32, x: i32, y: i32, horizontal: bool, amount: i32) -> bool {
    scroll_to_pid_window(pid, None, x, y, horizontal, amount)
}

/// Where the pointer goes with the button down, and how long to wait between
/// points. Two points ease in and out. More make one unbroken stroke at an even
/// speed, so a curve does not stutter at every corner.
pub fn plan_drag(path: &[(i32, i32)], duration_s: f64) -> (Vec<(i32, i32)>, Duration) {
    let (points, duration) = match *path {
        [from, to] => (plan_glide_points(from, to, duration_s.max(0.12)), duration_s.max(0.12)),
        _ => {
            let (mut points, mut length) = (Vec::new(), 0.0);
            for pair in path.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let (dx, dy) = (f64::from(b.0 - a.0), f64::from(b.1 - a.1));
                let run = dx.hypot(dy);
                let steps = (run / 6.0).ceil().max(1.0) as usize;
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    points.push((a.0 + (dx * t).round() as i32, a.1 + (dy * t).round() as i32));
                }
                length += run;
            }
            (points, duration_s.max(length / 1500.0).max(0.12))
        }
    };
    let step = Duration::from_secs_f64((duration / points.len().max(1) as f64).max(0.002));
    (points, step)
}

pub fn drag(from: (i32, i32), to: (i32, i32), duration_s: f64) {
    let _ = drag_interruptible(from, to, duration_s);
}

pub fn drag_interruptible(from: (i32, i32), to: (i32, i32), duration_s: f64) -> Result<(), String> {
    drag_path_interruptible(&[from, to], duration_s)
}

pub fn drag_path_interruptible(path: &[(i32, i32)], duration_s: f64) -> Result<(), String> {
    check_input()?;
    let from = *path.first().ok_or("a drag needs points")?;
    let (pts, step_delay) = plan_drag(path, duration_s);
    with_hid_lock(|| {
        move_to_unlocked(from.0, from.1);
        unsafe {
            post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DOWN, pt(from.0, from.1), 0));
        }
        let mut last_pt = from;
        let mut aborted: Option<String> = None;
        for (i, &(x, y)) in pts.iter().enumerate() {
            if let Err(e) = check_input() {
                aborted = Some(e);
                break;
            }
            crate::interrupt::global().mark_synthetic_cursor(x, y);
            unsafe { post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DRAGGED, pt(x, y), 0)) }
            last_pt = (x, y);
            if i + 1 < pts.len() {
                std::thread::sleep(step_delay);
            }
        }
        unsafe { post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), LEFT_UP, pt(last_pt.0, last_pt.1), 0)) }
        match aborted {
            Some(e) => Err(e),
            None => Ok(()),
        }
    })
}

/// Executes a 120 Hz sub-pixel cubic Bezier stroke with CoreGraphics tablet
/// pressure & tilt (`kCGMouseEventPressure` + `kCGTabletEventPointPressure`),
/// checking the global `AbortFlag` before every sample and guaranteeing pen-up
/// (`LEFT_UP`) even on abort (`AF-06`).
pub fn stroke_plan_interruptible(plan: &crate::pilot::stroke::StrokePlan) -> Result<(), String> {
    check_input()?;
    let first = *plan.samples.first().ok_or("stroke plan has no samples")?;
    let stamp_stylus = |e: CGEventRef, s: &crate::pilot::stroke::MotorSample| unsafe {
        if !e.is_null() {
            CGEventSetIntegerValueField(e, kCGMouseEventSubtype, kCGEventMouseSubtypeTabletPoint);
            CGEventSetDoubleValueField(e, kCGMouseEventPressure, f64::from(s.pressure));
            CGEventSetDoubleValueField(e, kCGTabletEventPointPressure, f64::from(s.pressure));
            CGEventSetDoubleValueField(e, kCGTabletEventTiltX, f64::from(s.tilt_x));
            CGEventSetDoubleValueField(e, kCGTabletEventTiltY, f64::from(s.tilt_y));
        }
        e
    };
    with_hid_lock(|| {
        let p0 = CGPoint { x: first.x, y: first.y };
        crate::interrupt::global().mark_synthetic_cursor(first.x.round() as i32, first.y.round() as i32);
        unsafe {
            post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), MOUSE_MOVED, p0, 0));
            let down = stamp_stylus(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DOWN, p0, 0), &first);
            post_unlocked(down);
        }
        let mut last = first;
        let mut aborted: Option<String> = None;
        for (i, sample) in plan.samples.iter().enumerate().skip(1) {
            if let Err(e) = check_input() {
                aborted = Some(e);
                break;
            }
            let pos = CGPoint { x: sample.x, y: sample.y };
            crate::interrupt::global().mark_synthetic_cursor(sample.x.round() as i32, sample.y.round() as i32);
            unsafe {
                let ev = stamp_stylus(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DRAGGED, pos, 0), sample);
                post_unlocked(ev);
            }
            last = *sample;
            if i + 1 < plan.samples.len() {
                std::thread::sleep(Duration::from_micros(u64::from(sample.dt_us)));
            }
        }
        let lift = crate::pilot::stroke::MotorSample { pressure: 0.0, ..last };
        unsafe {
            let up = stamp_stylus(
                CGEventCreateMouseEvent(std::ptr::null(), LEFT_UP, CGPoint { x: last.x, y: last.y }, 0),
                &lift,
            );
            post_unlocked(up);
        }
        match aborted {
            Some(e) => Err(e),
            None => Ok(()),
        }
    })
}

pub fn smooth_move(to: (i32, i32), duration_s: f64) {
    let _ = smooth_move_interruptible(to, duration_s);
}

/// Smooth minimum-jerk cursor glide checked against the global interrupt/takeover flag every frame.
pub fn smooth_move_interruptible(to: (i32, i32), duration_s: f64) -> Result<(), String> {
    check_input()?;
    let from = super::sys::cursor();
    let front_app = super::sys::focused_window_light().map(|w| w.app);
    let mult = crate::control::global_mouse_speed_for_app(front_app.as_deref());
    let (eff_dur, _) = crate::control::scale_mouse_move_timing(duration_s, mult);
    if eff_dur <= 0.0 || from == to {
        move_to(to.0, to.1);
        return Ok(());
    }
    let pts = plan_glide_points(from, to, eff_dur);
    let step_delay = Duration::from_secs_f64((eff_dur / pts.len().max(1) as f64).max(0.002));
    for (i, &(x, y)) in pts.iter().enumerate() {
        check_input()?;
        move_to(x, y);
        if i + 1 < pts.len() {
            std::thread::sleep(step_delay);
        }
    }
    Ok(())
}

/// Moves the cursor to `to` honoring the configured `CursorGlideMode` (instant `Warp` by default
/// for max benchmark speed, or smooth minimum-jerk glide when configured).
pub fn move_for_action(to: (i32, i32)) -> Result<(), String> {
    check_input()?;
    let mode = current_glide_mode();
    if mode == CursorGlideMode::Warp {
        move_to(to.0, to.1);
        return Ok(());
    }
    let from = super::sys::cursor();
    let dur = adaptive_glide_duration_s(from, to, mode, current_glide_base_ms());
    smooth_move_interruptible(to, dur)
}

fn key_unlocked(code: u16, flags: u64) {
    crate::interrupt::global().mark_synthetic_input();
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
            if !e.is_null() {
                CGEventSetFlags(e, flags);
            }
            post_unlocked(e);
        }
    }
}

pub fn key(code: u16, flags: u64) {
    if check_input().is_err(){return}
    with_hid_lock(|| key_unlocked(code, flags));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TypeAction {
    /// A plain-text burst of UTF-16 code units (never splits a surrogate pair).
    UnicodeBurst(Vec<u16>),
    /// A dedicated macOS virtual keycode (Return, Tab, Backspace, Escape, Forward Delete).
    Key(u16),
    /// One character as its own key press: the key on a US keyboard, and what it spells.
    Press { code: u16, shift: bool, units: Vec<u16> },
}

/// The key that spells `c` on a US keyboard, and whether it takes Shift. Characters with no key
/// keep code 0 and are read from the event's text.
fn us_key(c: char) -> (u16, bool) {
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    const PLAIN: &[u8] = b"`1234567890-=[]\\;',./";
    if c == ' ' {
        return (49, false);
    }
    let (plain, shift) = match SHIFTED.find(c) {
        Some(at) => (PLAIN[at] as char, true),
        None => (c, c.is_ascii_uppercase()),
    };
    keycode(plain.encode_utf8(&mut [0; 4])).map_or((0, false), |code| (code, shift))
}

/// For an app with no text field under the keyboard (a calculator, a game, a terminal). It reads
/// one key at a time and keeps only the first character of a longer burst.
pub(crate) fn plan_key_presses(text: &str) -> Vec<TypeAction> {
    plan_type_actions(text, 1)
        .into_iter()
        .map(|action| match action {
            TypeAction::UnicodeBurst(units) => {
                let spelled = char::decode_utf16(units.iter().copied()).next().and_then(Result::ok);
                let (code, shift) = spelled.map_or((0, false), us_key);
                TypeAction::Press { code, shift, units }
            }
            other => other,
        })
        .collect()
}

/// Key by key to whatever has the keyboard.
pub fn press_text(text: &str) {
    for action in plan_key_presses(text) {
        if check_input().is_err() {
            return;
        }
        post_type_action(&action);
        std::thread::sleep(Duration::from_millis(4));
    }
    std::thread::sleep(TAIL_DRAIN_NATIVE);
}

/// Splits `text` into chunked UTF-16 bursts (up to `max_units` UTF-16 code units per burst for
/// plain text runs, never splitting a UTF-16 surrogate pair across bursts) and dedicated key or
/// isolated control-char actions for newlines, tabs, and control characters.
pub(crate) fn plan_type_actions(text: &str, max_units: usize) -> Vec<TypeAction> {
    let cap = max_units.max(1);
    let mut actions = Vec::new();
    let mut buf: Vec<u16> = Vec::with_capacity(cap.min(UNICODE_BURST_MAX_UNITS));
    let flush = |buf: &mut Vec<u16>, actions: &mut Vec<TypeAction>| {
        if !buf.is_empty() {
            actions.push(TypeAction::UnicodeBurst(std::mem::take(buf)));
        }
    };
    for c in text.chars() {
        match c {
            '\r' => continue,
            '\n' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_RETURN));
            }
            '\t' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_TAB));
            }
            '\x08' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_DELETE));
            }
            '\x1b' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_ESCAPE));
            }
            '\x7f' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_FORWARD_DELETE));
            }
            c if c.is_control() => {
                flush(&mut buf, &mut actions);
                let mut b = [0u16; 2];
                let u = c.encode_utf16(&mut b);
                actions.push(TypeAction::UnicodeBurst(u.to_vec()));
            }
            _ => {
                let mut b = [0u16; 2];
                let u = c.encode_utf16(&mut b);
                if !buf.is_empty() && buf.len() + u.len() > cap {
                    flush(&mut buf, &mut actions);
                }
                buf.extend_from_slice(u);
                if buf.len() >= cap {
                    flush(&mut buf, &mut actions);
                }
            }
        }
    }
    flush(&mut buf, &mut actions);
    actions
}

fn post_unicode_burst_unlocked(units: &[u16]) {
    if units.is_empty() {
        return;
    }
    crate::interrupt::global().mark_synthetic_input();
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), 0, down);
            if !e.is_null() {
                CGEventSetFlags(e, 0);
                CGEventKeyboardSetUnicodeString(e, units.len(), units.as_ptr());
            }
            post_unlocked(e);
        }
    }
}

fn post_type_action(action: &TypeAction) {
    if check_input().is_err(){return}
    with_hid_lock(|| match action {
        TypeAction::UnicodeBurst(units) => post_unicode_burst_unlocked(units),
        TypeAction::Key(code) => key_unlocked(*code, 0),
        TypeAction::Press { code, shift, units } => {
            crate::interrupt::global().mark_synthetic_input();
            unsafe {
                for down in [true, false] {
                    let e = CGEventCreateKeyboardEvent(std::ptr::null(), *code, down);
                    if !e.is_null() {
                        CGEventSetFlags(e, if *shift { SHIFT } else { 0 });
                        CGEventKeyboardSetUnicodeString(e, units.len(), units.as_ptr());
                    }
                    post_unlocked(e);
                }
            }
        }
    });
}

/// Types text in chunked `CGEventKeyboardSetUnicodeString` bursts (up to 16 UTF-16 code units
/// per keydown/keyup pair) with dedicated keycodes for newlines, tabs, and control characters.
/// Uses native inter-chunk pacing and tail drain.
pub fn type_text(text: &str) {
    type_text_for_web(text, false);
}

/// Types text in chunked `CGEventKeyboardSetUnicodeString` bursts with target-aware pacing
/// (`4ms` inter-chunk + `30ms` tail drain for web/Chromium/Electron; `2ms` + `10ms` for native)
/// so async web input queues never drop or reorder trailing chunks.
/// Planning and inter-chunk pacing happen outside `HID_LOCK` to minimize lock hold time.
/// `[W37-P0-LIVE]` Returns `true` when `text` should use atomic UTF-8 pasteboard injection
/// (`< 30ms`, zero `?` emoji surrogate-pair corruption) rather than per-keystroke events:
/// any string with `chars().count() > 8`, containing `\n`, or containing any non-ASCII/emoji char.
pub(crate) fn should_use_pasteboard_type(text: &str) -> bool {
    !text.is_empty() && (text.chars().count() > 8 || text.contains('\n') || !text.is_ascii())
}

/// `[W39-01]` Formats a redacted payload summary (char count, line count, 8-hex FNV hash)
/// so clipboard/typed payloads are never leaked in default tool receipts.
pub fn redact_payload_receipt(text: &str) -> String {
    let chars = text.chars().count();
    let lines = text.lines().count().max(usize::from(!text.is_empty()));
    let mut h: u32 = 0x811c9dc5;
    for b in text.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    format!("[redacted: {chars} chars, {lines} lines, h={h:08x}]")
}

/// `[W39-01]` Atomic lossless pasteboard injection with full multi-type `NSPasteboardItem`
/// preservation, `changeCount` concurrency guard, PID-scoped `Cmd+V` routing in background mode,
/// adaptive settle (`45ms` native / `90ms` web/Electron/Office), and redacted receipt.
pub fn type_via_pasteboard_targeted(
    text: &str,
    target_pid: Option<i32>,
    bg: bool,
    web: bool,
) -> Result<String, String> {
    if text.is_empty() {
        return Ok(redact_payload_receipt(text));
    }
    // An app that is not in front ignores the paste shortcut, so behind the
    // owner's work the characters themselves are sent. Their clipboard stays put.
    if let Some(pid) = target_pid.filter(|p| *p > 0 && bg) {
        type_to_pid(pid, text)?;
        return Ok(redact_payload_receipt(text));
    }
    let saved = super::ffi::pasteboard_snapshot_items();
    if !super::ffi::pasteboard_set_string(text) {
        return Err("NSPasteboard setString failed".into());
    }
    let cc = super::ffi::pasteboard_change_count();
    with_hid_lock(|| {
        key_unlocked(K_V, COMMAND);
    });
    let settle_ms = if web { 90 } else { 45 };
    std::thread::sleep(Duration::from_millis(settle_ms));
    // Restore previous pasteboard items ONLY if user has not copied something new concurrently.
    if super::ffi::pasteboard_change_count() == cc {
        let _ = super::ffi::pasteboard_restore_items(&saved);
    }
    Ok(redact_payload_receipt(text))
}

/// `[W37-P0-LIVE]` / `[W39-01]` Foreground convenience wrapper for `type_via_pasteboard_targeted`.
pub fn type_via_pasteboard(text: &str) -> Result<(), String> {
    type_via_pasteboard_targeted(text, None, false, false).map(|_| ())
}

pub fn type_text_for_web(text: &str, web: bool) {
    if should_use_pasteboard_type(text) {
        if type_via_pasteboard(text).is_ok() {
            return;
        }
    }
    let actions = plan_type_actions(text, UNICODE_BURST_MAX_UNITS);
    if actions.is_empty() {
        return;
    }
    let (inter_chunk, tail_drain) = chunk_cadence(web);
    let last = actions.len().saturating_sub(1);
    for (idx, action) in actions.iter().enumerate() {
        if check_input().is_err() {
            return;
        }
        post_type_action(action);
        if idx < last {
            std::thread::sleep(inter_chunk);
        }
    }
    std::thread::sleep(tail_drain);
}

/// Types one character per keydown/keyup pair with an explicit pause between events and a clean
/// tail drain after the final event. Used as a slower retry fallback when a field rejects bursts.
pub fn type_text_paced(text: &str, pause_ms: u64) {
    let actions = plan_type_actions(text, 1);
    if actions.is_empty() {
        return;
    }
    let last = actions.len().saturating_sub(1);
    let delay = Duration::from_millis(pause_ms);
    for (idx, action) in actions.iter().enumerate() {
        if check_input().is_err() {
            return;
        }
        post_type_action(action);
        if idx < last && pause_ms > 0 {
            std::thread::sleep(delay);
        }
    }
    std::thread::sleep(Duration::from_millis(pause_ms.saturating_mul(2).max(10)));
}

/// Selects all and deletes within `HID_LOCK`, pausing briefly between Cmd+A and Backspace so
/// async Chromium/Electron/React renderers apply the selection before receiving Delete.
pub fn select_all_delete() {
    with_hid_lock(|| {
        key_unlocked(K_A, COMMAND);
        std::thread::sleep(SELECT_ALL_DELETE_GAP);
        key_unlocked(K_DELETE, 0);
    });
}

fn keycode(name: &str) -> Option<u16> {
    let n = name.to_lowercase();
    let c = match n.as_str() {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7, "c" => 8, "v" => 9,
        "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15, "y" => 16, "t" => 17,
        "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22, "5" => 23, "=" | "equal" | "plus" => 24, "9" => 25,
        "7" => 26, "-" | "minus" => 27, "8" => 28, "0" => 29, "]" => 30, "o" => 31, "u" => 32, "[" => 33, "i" => 34,
        "p" => 35, "enter" | "return" => 36, "l" => 37, "j" => 38, "'" | "quote" => 39, "k" => 40, ";" | "semicolon" => 41,
        "\\" | "backslash" => 42, "," | "comma" => 43, "/" | "slash" => 44, "n" => 45, "m" => 46, "." | "period" => 47,
        "tab" => 48, "space" | "spacebar" => 49, "`" | "grave" => 50, "backspace" | "back" => 51, "esc" | "escape" => 53,
        "f17" => 64, "f5" => 96, "f6" => 97, "f7" => 98, "f3" => 99, "f8" => 100, "f9" => 101, "f11" => 103,
        "f13" => 105, "f14" => 107, "f10" => 109, "f12" => 111, "f15" => 113, "help" | "insert" => 114, "home" => 115,
        "pageup" | "pgup" | "page_up" => 116, "delete" | "del" | "forwarddelete" => 117, "f4" => 118, "end" => 119,
        "f2" => 120, "pagedown" | "pgdn" | "page_down" => 121, "f1" => 122, "left" | "arrowleft" => 123,
        "right" | "arrowright" => 124, "down" | "arrowdown" => 125, "up" | "arrowup" => 126,
        _ => return None,
    };
    Some(c)
}

/// "cmd+shift+t", "ctrl+c", "enter", "win+space" ("win"/"super"/"meta" = Command).
pub fn shortcut(spec: &str) -> Result<(), String> {
    check_input()?;
    let parts: Vec<String> = spec.split('+').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("empty shortcut".into());
    }
    let mut flags = 0u64;
    let mut code = None;
    for p in &parts {
        match p.as_str() {
            "cmd" | "command" | "win" | "super" | "meta" | "windows" => flags |= COMMAND,
            "ctrl" | "control" => flags |= CONTROL,
            "alt" | "option" | "opt" => flags |= OPTION,
            "shift" => flags |= SHIFT,
            "fn" => flags |= FN,
            k => code = Some(keycode(k).ok_or_else(|| format!("Unknown key '{k}' in shortcut '{spec}'"))?),
        }
    }
    match code {
        Some(c) => {
            let f = if matches!(c, 115..=126) { flags | FN } else { flags };
            key(c, f);
        }
        None => {
            // Modifier-only press (e.g. "cmd"): tap the modifier key itself.
            let c = if flags & COMMAND != 0 { 55 } else if flags & CONTROL != 0 { 59 } else if flags & OPTION != 0 { 58 } else { 56 };
            key(c, 0);
        }
    }
    Ok(())
}

/// A drag delivered to one app, so the owner's pointer never moves.
pub fn drag_to_pid(pid: i32, path: &[(i32, i32)], duration_s: f64) -> Result<(), String> {
    check_input()?;
    let from = *path.first().ok_or("a drag needs points")?;
    if pid <= 0 {
        return Err("invalid target pid for background drag".into());
    }
    let (pts, step) = plan_drag(path, duration_s);
    let to = Addressed::under(pid, from);
    let post = |ty, at: (i32, i32)| unsafe {
        send_mouse(pid, &to, ty, at, 0, None);
    };
    crate::interrupt::global().mark_synthetic_input();
    post(5, from);
    post(LEFT_DOWN, from);
    let mut last = from;
    let mut stopped = Ok(());
    for &at in &pts {
        stopped = check_input();
        if stopped.is_err() {
            break;
        }
        post(LEFT_DRAGGED, at);
        last = at;
        std::thread::sleep(step);
    }
    // The button always comes back up, even when the owner stops it.
    post(LEFT_UP, last);
    stopped
}

/// Characters and keys delivered to one app only.
pub fn type_to_pid(pid: i32, text: &str) -> Result<(), String> {
    send_to_pid(pid, plan_type_actions(text, UNICODE_BURST_MAX_UNITS))
}

/// The same, one key at a time, for an app with no text field under the keyboard.
pub fn press_to_pid(pid: i32, text: &str) -> Result<(), String> {
    send_to_pid(pid, plan_key_presses(text))
}

fn send_to_pid(pid: i32, actions: Vec<TypeAction>) -> Result<(), String> {
    if pid <= 0 {
        return Err("invalid target pid for background typing".into());
    }
    let keys = super::ax::keys_pid(pid);
    for action in actions {
        check_input()?;
        let (code, flags, units) = match &action {
            TypeAction::UnicodeBurst(units) => (0, 0, Some(units)),
            TypeAction::Key(code) => (*code, 0, None),
            TypeAction::Press { code, shift, units } => (*code, if *shift { SHIFT } else { 0 }, Some(units)),
        };
        crate::interrupt::global().mark_synthetic_input();
        for down in [true, false] {
            unsafe {
                let e = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
                if e.is_null() {
                    continue;
                }
                CGEventSetFlags(e, flags);
                if let Some(units) = units {
                    CGEventKeyboardSetUnicodeString(e, units.len(), units.as_ptr());
                }
                CGEventSetIntegerValueField(e, kCGEventSourceUserData, SYNTHETIC_EVENT_TAG);
                CGEventPostToPid(keys, e);
                CFRelease(e as CFTypeRef);
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    Ok(())
}

/// Whether this is cmd+shift+g.
fn goes_to_folder(code: u16, flags: u64) -> bool {
    Some(code) == keycode("g") && flags == COMMAND | SHIFT
}

/// `[W37-P0-LIVE]` Delivers a keyboard shortcut directly to a specific PID via `CGEventPostToPid`
/// (proper keydown + keyup + modifier flags, tagged with `SYNTHETIC_EVENT_TAG`) without stealing focus.
pub fn shortcut_to_pid(pid: i32, spec: &str) -> Result<(), String> {
    check_input()?;
    if pid <= 0 {
        return Err("invalid target pid for background shortcut".into());
    }
    let parts: Vec<String> = spec.split('+').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("empty shortcut".into());
    }
    let mut flags = 0u64;
    let mut code = None;
    for p in &parts {
        match p.as_str() {
            "cmd" | "command" | "win" | "super" | "meta" | "windows" => flags |= COMMAND,
            "ctrl" | "control" => flags |= CONTROL,
            "alt" | "option" | "opt" => flags |= OPTION,
            "shift" => flags |= SHIFT,
            "fn" => flags |= FN,
            k => code = Some(keycode(k).ok_or_else(|| format!("Unknown key '{k}' in shortcut '{spec}'"))?),
        }
    }
    let (kcode, kflags) = match code {
        Some(c) => (c, if matches!(c, 115..=126) { flags | FN } else { flags }),
        None => {
            let c = if flags & COMMAND != 0 { 55 } else if flags & CONTROL != 0 { 59 } else if flags & OPTION != 0 { 58 } else { 56 };
            (c, 0)
        }
    };
    let keys = super::ax::keys_pid(pid);
    // A file box hears Go to Folder as a command only while its app is in front.
    // A typed slash opens the same sheet from behind.
    let slash = keys != pid && goes_to_folder(kcode, kflags);
    let (kcode, kflags) = if slash { (44, 0) } else { (kcode, kflags) };
    crate::interrupt::global().mark_synthetic_input();
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), kcode, down);
            if !e.is_null() {
                CGEventSetIntegerValueField(e, kCGEventSourceUserData, SYNTHETIC_EVENT_TAG);
                CGEventSetFlags(e, kflags);
                if slash {
                    CGEventKeyboardSetUnicodeString(e, 1, &u16::from(b'/'));
                }
                CGEventPostToPid(keys, e);
                CFRelease(e as CFTypeRef);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn only_go_to_folder_is_turned_into_a_slash() {
        let g = keycode("g").unwrap();
        assert!(goes_to_folder(g, COMMAND | SHIFT));
        assert!(!goes_to_folder(g, COMMAND) && !goes_to_folder(keycode("s").unwrap(), COMMAND | SHIFT));
    }

    #[test]
    fn a_stroke_passes_through_every_point_in_order() {
        let (points, step) = plan_drag(&[(0, 0), (60, 0), (60, 60)], 0.0);
        assert_eq!(points.last(), Some(&(60, 60)));
        assert!(points.contains(&(60, 0)));
        assert!(points.windows(2).all(|p| (p[1].0 - p[0].0).abs() <= 6 && (p[1].1 - p[0].1).abs() <= 6));
        assert!(step >= std::time::Duration::from_millis(2));
    }

    #[test]
    fn test_hid_lock_serializes_exclusively() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..4 {
                let a = active.clone();
                let m = max_active.clone();
                s.spawn(move || {
                    with_hid_lock(|| {
                        let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                        m.fetch_max(cur, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(10));
                        a.fetch_sub(1, Ordering::SeqCst);
                    });
                });
            }
        });
        assert_eq!(max_active.load(Ordering::SeqCst), 1, "HID_LOCK must serialize physical HID calls");
    }

    #[test]
    fn test_utf16_chunking_empty_and_ascii_boundaries() {
        assert!(plan_type_actions("", UNICODE_BURST_MAX_UNITS).is_empty());

        let short = plan_type_actions("hello", UNICODE_BURST_MAX_UNITS);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0], TypeAction::UnicodeBurst("hello".encode_utf16().collect()));

        let exact_16 = "0123456789abcdef";
        let actions_16 = plan_type_actions(exact_16, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions_16.len(), 1);
        assert_eq!(actions_16[0], TypeAction::UnicodeBurst(exact_16.encode_utf16().collect()));

        let len_17 = "0123456789abcdefg";
        let actions_17 = plan_type_actions(len_17, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions_17.len(), 2);
        assert_eq!(actions_17[0], TypeAction::UnicodeBurst("0123456789abcdef".encode_utf16().collect()));
        assert_eq!(actions_17[1], TypeAction::UnicodeBurst("g".encode_utf16().collect()));

        let len_32 = "0123456789abcdef0123456789ABCDEF";
        let actions_32 = plan_type_actions(len_32, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions_32.len(), 2);
        assert_eq!(actions_32[0], TypeAction::UnicodeBurst("0123456789abcdef".encode_utf16().collect()));
        assert_eq!(actions_32[1], TypeAction::UnicodeBurst("0123456789ABCDEF".encode_utf16().collect()));
    }

    #[test]
    fn test_utf16_chunking_never_splits_surrogate_pairs() {
        // 15 ASCII chars + 1 emoji (2 UTF-16 units) must flush at 15 and place the full pair in chunk 2.
        let boundary = "0123456789abcde😀";
        let actions = plan_type_actions(boundary, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions.len(), 2);
        match (&actions[0], &actions[1]) {
            (TypeAction::UnicodeBurst(c1), TypeAction::UnicodeBurst(c2)) => {
                assert_eq!(c1.len(), 15);
                assert_eq!(c2.len(), 2);
                assert_eq!(String::from_utf16(c1).unwrap(), "0123456789abcde");
                assert_eq!(String::from_utf16(c2).unwrap(), "😀");
            }
            _ => panic!("expected two UnicodeBurst actions, got {actions:?}"),
        }

        // 14 ASCII chars + 1 emoji (2 UTF-16 units) = exactly 16 UTF-16 units in one burst.
        let exact_fit = "0123456789abcd😀";
        let fit_actions = plan_type_actions(exact_fit, UNICODE_BURST_MAX_UNITS);
        assert_eq!(fit_actions.len(), 1);
        if let TypeAction::UnicodeBurst(c1) = &fit_actions[0] {
            assert_eq!(c1.len(), 16);
            assert_eq!(String::from_utf16(c1).unwrap(), exact_fit);
        } else {
            panic!("expected single UnicodeBurst");
        }

        // 9 emojis = 18 UTF-16 units -> 8 emojis (16 units) + 1 emoji (2 units).
        let emojis = "😀😃😄😁😆😅😂🤣😊";
        let emoji_actions = plan_type_actions(emojis, UNICODE_BURST_MAX_UNITS);
        assert_eq!(emoji_actions.len(), 2);
        let mut reconstructed = String::new();
        for action in &emoji_actions {
            match action {
                TypeAction::UnicodeBurst(units) => {
                    assert!(units.len() <= UNICODE_BURST_MAX_UNITS);
                    reconstructed.push_str(&String::from_utf16(units).expect("valid UTF-16 chunk"));
                }
                _ => panic!("unexpected non-burst action"),
            }
        }
        assert_eq!(reconstructed, emojis);

        // Mixed BMP non-ASCII + ZWJ emoji sequence: every chunk must stay <= 16 units and decode validly.
        let mixed = "日本語テスト🚀👩\u{200D}💻café—über🎉1234567890";
        let mixed_actions = plan_type_actions(mixed, UNICODE_BURST_MAX_UNITS);
        let mut out = String::new();
        for action in &mixed_actions {
            if let TypeAction::UnicodeBurst(units) = action {
                assert!(units.len() <= UNICODE_BURST_MAX_UNITS);
                out.push_str(&String::from_utf16(units).expect("must never split surrogate pair"));
            } else {
                panic!("unexpected action {action:?}");
            }
        }
        assert_eq!(out, mixed);
    }

    #[test]
    fn test_utf16_chunking_control_chars_and_newlines() {
        let input = "line1\r\nline2\tcol2\x08\x1b\x7f\x0cend";
        let actions = plan_type_actions(input, UNICODE_BURST_MAX_UNITS);
        assert_eq!(
            actions,
            vec![
                TypeAction::UnicodeBurst("line1".encode_utf16().collect()),
                TypeAction::Key(K_RETURN),
                TypeAction::UnicodeBurst("line2".encode_utf16().collect()),
                TypeAction::Key(K_TAB),
                TypeAction::UnicodeBurst("col2".encode_utf16().collect()),
                TypeAction::Key(K_DELETE),
                TypeAction::Key(K_ESCAPE),
                TypeAction::Key(K_FORWARD_DELETE),
                TypeAction::UnicodeBurst(vec![0x000c]),
                TypeAction::UnicodeBurst("end".encode_utf16().collect()),
            ]
        );
    }

    #[test]
    fn test_utf16_chunking_paced_mode_preserves_surrogates() {
        let actions = plan_type_actions("a😀\nb", 1);
        assert_eq!(
            actions,
            vec![
                TypeAction::UnicodeBurst("a".encode_utf16().collect()),
                TypeAction::UnicodeBurst("😀".encode_utf16().collect()),
                TypeAction::Key(K_RETURN),
                TypeAction::UnicodeBurst("b".encode_utf16().collect()),
            ]
        );
    }

    #[test]
    fn test_chunk_cadence_web_vs_native() {
        let (web_gap, web_drain) = chunk_cadence(true);
        let (nat_gap, nat_drain) = chunk_cadence(false);
        assert_eq!(web_gap, Duration::from_millis(4));
        assert_eq!(nat_gap, Duration::from_millis(2));
        assert!(web_gap > nat_gap);
        assert!(web_drain >= Duration::from_millis(20));
        assert!(nat_drain >= Duration::from_millis(8));
        assert!(SELECT_ALL_DELETE_GAP >= Duration::from_millis(10));
    }

    #[test]
    fn test_utf16_chunking_apple_support_and_multi_sentence() {
        let msg = "Yes, please connect me with an Apple Advisor.";
        let actions = plan_type_actions(msg, UNICODE_BURST_MAX_UNITS);
        assert_eq!(
            actions,
            vec![
                TypeAction::UnicodeBurst("Yes, please conn".encode_utf16().collect()),
                TypeAction::UnicodeBurst("ect me with an A".encode_utf16().collect()),
                TypeAction::UnicodeBurst("pple Advisor.".encode_utf16().collect()),
            ]
        );
        let mut rebuilt = String::new();
        for a in &actions {
            if let TypeAction::UnicodeBurst(u) = a {
                assert!(u.len() <= UNICODE_BURST_MAX_UNITS);
                rebuilt.push_str(&String::from_utf16(u).expect("valid UTF-16"));
            } else {
                panic!("unexpected key action");
            }
        }
        assert_eq!(rebuilt, msg);

        let multi = "Hi, I dropped my phone on concrete. The rear camera lens got scuffed.\nYes, please connect me with an Apple Advisor! 📱";
        let multi_actions = plan_type_actions(multi, UNICODE_BURST_MAX_UNITS);
        let mut out = String::new();
        for a in &multi_actions {
            match a {
                TypeAction::UnicodeBurst(u) => {
                    assert!(!u.is_empty() && u.len() <= UNICODE_BURST_MAX_UNITS);
                    out.push_str(&String::from_utf16(u).expect("valid UTF-16 chunk"));
                }
                TypeAction::Key(K_RETURN) => out.push('\n'),
                other => panic!("unexpected action: {other:?}"),
            }
        }
        assert_eq!(out, multi);
    }

    #[test]
    fn test_cursor_glide_mode_parsing_and_default_warp() {
        assert_eq!(CursorGlideMode::parse("warp"), CursorGlideMode::Warp);
        assert_eq!(CursorGlideMode::parse(""), CursorGlideMode::Warp);
        assert_eq!(CursorGlideMode::parse("glide"), CursorGlideMode::Glide);
        assert_eq!(CursorGlideMode::parse("smooth"), CursorGlideMode::Glide);
        assert_eq!(CursorGlideMode::parse("fast"), CursorGlideMode::Fast);
        assert_eq!(CursorGlideMode::parse("slow"), CursorGlideMode::Slow);
        assert_eq!(
            adaptive_glide_duration_s((0, 0), (1000, 500), CursorGlideMode::Warp, 220),
            0.0,
            "Warp mode must have 0.0s duration for max benchmark speed"
        );
    }

    #[test]
    fn test_minimum_jerk_glide_trajectory_smooth_and_monotonic() {
        assert_eq!(minimum_jerk(0.0), 0.0);
        assert!((minimum_jerk(0.5) - 0.5).abs() < 1e-9);
        assert_eq!(minimum_jerk(1.0), 1.0);

        let pts = plan_glide_points((100, 200), (700, 500), 0.25);
        assert!(pts.len() >= 10, "expected >= 10 frames for 0.25s glide, got {}", pts.len());
        assert_eq!(*pts.last().unwrap(), (700, 500));
        // Monotonic progression from start to end
        let mut prev_x = 100;
        let mut prev_y = 200;
        for &(x, y) in &pts {
            assert!(x >= prev_x && x <= 700, "x={x} out of monotonic bounds (prev {prev_x})");
            assert!(y >= prev_y && y <= 500, "y={y} out of monotonic bounds (prev {prev_y})");
            prev_x = x;
            prev_y = y;
        }
        // Ease-in-out: midpoint velocity is higher than initial velocity
        let first_step = pts[0].0 - 100;
        let mid = pts.len() / 2;
        let mid_step = pts[mid].0 - pts[mid - 1].0;
        assert!(mid_step > first_step, "minimum-jerk should accelerate cleanly in the middle");
    }

    #[test]
    fn test_adaptive_glide_duration_scales_with_distance_and_mode() {
        let short = adaptive_glide_duration_s((100, 100), (140, 120), CursorGlideMode::Glide, 220);
        let long = adaptive_glide_duration_s((0, 0), (1600, 900), CursorGlideMode::Glide, 220);
        let fast = adaptive_glide_duration_s((0, 0), (1600, 900), CursorGlideMode::Fast, 220);
        let slow = adaptive_glide_duration_s((0, 0), (1600, 900), CursorGlideMode::Slow, 220);
        assert!(short > 0.0 && long > short);
        assert!(fast < long && long < slow);
    }

    #[test]
    fn test_w37_unicode_emoji_cat_art_pasteboard_routing() {
        // Short single-line ASCII stays on per-keystroke path
        assert!(!should_use_pasteboard_type(""));
        assert!(!should_use_pasteboard_type("hello"));
        assert!(!should_use_pasteboard_type("12345678"));
        // >8 chars, multiline, or non-ASCII/emoji routes to lossless UTF-8 pasteboard injection
        assert!(should_use_pasteboard_type("123456789"));
        assert!(should_use_pasteboard_type("a\nb"));
        assert!(should_use_pasteboard_type("⬜"));

        // 10-line emoji cat art (same squares from Ana's Excel test)
        let cat_art = [
            "⬜⬜⬛⬜⬜⬜⬜⬜⬛⬜⬜",
            "⬜⬛🟧⬛⬜⬜⬜⬛🟧⬛⬜",
            "⬜⬛🟧🟧⬛⬛⬛🟧🟧⬛⬜",
            "⬜⬛🟧🟧🟧🟧🟧🟧🟧⬛⬜",
            "⬜⬛🟧⬛🟧🟧🟧⬛🟧⬛⬜",
            "⬜⬛🟧🟧🟧🟥🟧🟧🟧⬛⬜",
            "⬜⬜⬛🟧🟧🟫🟧🟧⬛⬜⬜",
            "⬜⬜⬜⬛🟪🟪🟪⬛⬜⬜⬜",
            "⬜⬜⬛🟧🟧🟧🟧🟧⬛⬜⬜",
            "⬜⬜⬛⬛⬛⬛⬛⬛⬛⬜⬜",
        ]
        .join("\n");
        assert!(should_use_pasteboard_type(&cat_art));
        // Verify UTF-8 round-trip preserves every emoji codepoint with zero '?' corruption
        assert!(!cat_art.contains('?'));
        let utf8_bytes = cat_art.as_bytes();
        let roundtrip = std::str::from_utf8(utf8_bytes).expect("valid utf8");
        assert_eq!(roundtrip, cat_art);
        assert_eq!(roundtrip.lines().count(), 10);
        assert!(!roundtrip.contains('?'));
    }
}

#[cfg(test)]
mod key_press_tests {
    use super::*;

    #[test]
    fn keys_go_one_at_a_time_with_the_key_that_spells_them() {
        let presses: Vec<(u16, bool, String)> = plan_key_presses("7*W =")
            .into_iter()
            .map(|a| match a {
                TypeAction::Press { code, shift, units } => (code, shift, String::from_utf16_lossy(&units)),
                other => panic!("not a key press: {other:?}"),
            })
            .collect();
        let want = [(26, false, "7"), (28, true, "*"), (13, true, "W"), (49, false, " "), (24, false, "=")];
        assert_eq!(presses, want.map(|(c, s, t)| (c, s, t.to_string())).to_vec());
    }

    #[test]
    fn an_emoji_stays_whole_and_return_stays_return() {
        let actions = plan_key_presses("\u{1F600}\n");
        assert!(matches!(&actions[0], TypeAction::Press { code: 0, shift: false, units } if units.len() == 2));
        assert!(matches!(actions[1], TypeAction::Key(K_RETURN)));
    }

    #[test]
    fn scroll_chunks_preserve_exact_sign_sum_and_bounds() {
        assert!(plan_scroll_chunks(0, 10).is_empty());
        for amt in [-400, -60, -17, -1, 1, 7, 60, 400] {
            let chunks = plan_scroll_chunks(amt, 10);
            assert!(!chunks.is_empty());
            assert_eq!(chunks.iter().map(|&c| i64::from(c)).sum::<i64>(), i64::from(amt));
            assert!(chunks.iter().all(|&c| c.abs() <= 10 && c.signum() == amt.signum()));
        }
    }
}
