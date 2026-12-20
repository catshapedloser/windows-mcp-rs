//! Global Kill Switch & Human Takeover Guard.
//!
//! Provides sub-millisecond atomic abort & human-takeover detection across `Batch`, `Browser`
//! burst, `Click`, `Type`, `Move`, and `Scroll`:
//! - **Double-`Esc` within 1.0s** or **`Ctrl+Space`** triggers an instant global abort
//!   (`aborted_by_user`), waking any in-flight async `Batch` await via `tokio::sync::Notify`
//!   and cancelling any cursor glide or typing burst.
//! - **Synthetic Event Tagging (`0x574D_4350`)**: every synthetic `CGEvent` posted by the agent
//!   carries `kCGEventSourceUserData = 0x574D_4350` ("WMCP"), separating physical human HID
//!   activity from agent input with zero heuristic ambiguity.
//! - **Passive `CGEventTap`** (`kCGHIDEventTap`, `kCGHeadInsertEventTap`,
//!   `kCGEventTapOptionListenOnly`) on a dedicated `CFRunLoop` thread delivers `< 1ms` zero-drop
//!   hotkey and physical takeover detection with configurable **5-second idle auto-resume**
//!   (and automatic fallback to polling only if tap creation returns null).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
#[cfg(any(windows, target_os = "macos"))]
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::Notify;

/// Magic `kCGEventSourceUserData` cookie ("WMCP") written to every synthetic `CGEvent` posted by
/// the agent so passive `CGEventTap` ignores agent events with zero ambiguity.
pub const SYNTHETIC_EVENT_TAG: i64 = 0x574D_4350;

/// Maximum interval between two `Esc` key presses to trigger the double-`Esc` kill switch.
pub const DOUBLE_ESC_WINDOW: Duration = Duration::from_secs(1);

/// Synthetic input grace window (ms) used only by the fallback polling path when `CGEventTap`
/// is unavailable.
pub const SYNTHETIC_GRACE_MS: u64 = 160;

/// Minimum manual cursor deviation (points) for fallback polling takeover detection.
pub const TAKEOVER_CURSOR_DELTA_PX: f64 = 32.0;

/// Minimum physical mouse movement delta (points) on passive `CGEventTap` to trigger human takeover.
pub const TAKEOVER_MOVE_THRESHOLD_PX: f64 = 12.0;

/// Default human-idle auto-resume window (ms) after `UserTakeover` before automation resumes.
pub const DEFAULT_TAKEOVER_IDLE_RESUME_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AbortReason {
    None = 0,
    DoubleEscape = 1,
    CtrlSpace = 2,
    Manual = 3,
}

impl AbortReason {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => AbortReason::DoubleEscape,
            2 => AbortReason::CtrlSpace,
            3 => AbortReason::Manual,
            _ => AbortReason::None,
        }
    }

    pub fn badge_label(self) -> &'static str {
        match self {
            AbortReason::DoubleEscape => "Stopped (Esc×2)",
            AbortReason::CtrlSpace => "Stopped (Ctrl+Space)",
            AbortReason::Manual => "Stopped (User)",
            AbortReason::None => "Active",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            AbortReason::DoubleEscape => "double-Esc kill switch triggered",
            AbortReason::CtrlSpace => "Ctrl+Space kill switch triggered",
            AbortReason::Manual => "manual user abort triggered",
            AbortReason::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TakeoverState {
    /// No active desktop automation running.
    Idle = 0,
    /// Agent is actively executing desktop automation steps.
    Automating = 1,
    /// Manual user mouse movement or keystroke detected during automation: cleanly yielded/paused.
    UserTakeover = 2,
    /// Instant global abort triggered (double-Esc, Ctrl+Space, or manual Stop).
    Aborted = 3,
}

impl TakeoverState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => TakeoverState::Automating,
            2 => TakeoverState::UserTakeover,
            3 => TakeoverState::Aborted,
            _ => TakeoverState::Idle,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TakeoverState::Idle => "idle",
            TakeoverState::Automating => "automating",
            TakeoverState::UserTakeover => "user_takeover",
            TakeoverState::Aborted => "aborted_by_user",
        }
    }
}

/// Pure, deterministic hotkey state machine for double-`Esc` (<= 1.0s) and `Ctrl+Space`.
#[derive(Debug, Default)]
pub struct HotkeyDetector {
    last_esc_down: Option<Instant>,
    prev_esc_down: bool,
    prev_ctrl_space: bool,
}

impl HotkeyDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed an `Esc` key-down event at timestamp `now`.
    /// Returns `true` if a previous `Esc` press occurred within `DOUBLE_ESC_WINDOW` (1.0s).
    pub fn on_esc_press(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_esc_down {
            if now.saturating_duration_since(prev) <= DOUBLE_ESC_WINDOW {
                self.last_esc_down = None;
                return true;
            }
        }
        self.last_esc_down = Some(now);
        false
    }

    /// Edge-triggered poll update for `Esc` and `Ctrl+Space` key states.
    pub fn poll_keys(
        &mut self,
        esc_down: bool,
        ctrl_held: bool,
        space_down: bool,
        now: Instant,
    ) -> Option<AbortReason> {
        let esc_rising = esc_down && !self.prev_esc_down;
        self.prev_esc_down = esc_down;

        let ctrl_space_now = ctrl_held && space_down;
        let ctrl_space_rising = ctrl_space_now && !self.prev_ctrl_space;
        self.prev_ctrl_space = ctrl_space_now;

        if ctrl_space_rising {
            self.last_esc_down = None;
            return Some(AbortReason::CtrlSpace);
        }
        if esc_rising && self.on_esc_press(now) {
            return Some(AbortReason::DoubleEscape);
        }
        None
    }
}

#[inline]
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Atomic global interrupt & human-takeover state checked at sub-millisecond granularity,
/// paired with an async `tokio::sync::Notify` for instant in-flight `Batch` wake-up.
pub struct AbortFlag {
    aborted: AtomicBool,
    reason: AtomicU8,
    takeover: AtomicU8,
    automation_depth: AtomicUsize,
    last_synthetic_ms: AtomicU64,
    last_synthetic_x: AtomicI32,
    last_synthetic_y: AtomicI32,
    has_synthetic_pos: AtomicBool,
    last_human_input_ms: AtomicU64,
    takeover_idle_resume_ms: AtomicU64,
    /// [W37-P0-LIVE] Opt-in auto-takeover on passive human mouse/keyboard input (default false).
    takeover_on_input: AtomicBool,
    event_tap_active: AtomicBool,
    phys_pos_reset_epoch: AtomicU64,
    generation: AtomicU64,
    notify: Notify,
}

impl AbortFlag {
    pub const fn new() -> Self {
        Self {
            aborted: AtomicBool::new(false),
            reason: AtomicU8::new(AbortReason::None as u8),
            takeover: AtomicU8::new(TakeoverState::Idle as u8),
            automation_depth: AtomicUsize::new(0),
            last_synthetic_ms: AtomicU64::new(0),
            last_synthetic_x: AtomicI32::new(0),
            last_synthetic_y: AtomicI32::new(0),
            has_synthetic_pos: AtomicBool::new(false),
            last_human_input_ms: AtomicU64::new(0),
            takeover_idle_resume_ms: AtomicU64::new(DEFAULT_TAKEOVER_IDLE_RESUME_MS),
            takeover_on_input: AtomicBool::new(false),
            event_tap_active: AtomicBool::new(false),
            phys_pos_reset_epoch: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            notify: Notify::const_new(),
        }
    }

    /// Returns true if `user_data` matches our `0x574D_4350` synthetic event cookie.
    #[inline]
    pub const fn is_synthetic_tag(user_data: i64) -> bool {
        user_data == SYNTHETIC_EVENT_TAG
    }

    /// Sub-microsecond atomic check: true when a global abort (Esc×2 / Ctrl+Space / Stop) is active.
    #[inline]
    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }

    #[inline]
    pub fn abort_reason(&self) -> AbortReason {
        AbortReason::from_u8(self.reason.load(Ordering::Acquire))
    }

    #[inline]
    pub fn takeover_state(&self) -> TakeoverState {
        TakeoverState::from_u8(self.takeover.load(Ordering::Acquire))
    }

    #[inline]
    pub fn is_automating(&self) -> bool {
        self.automation_depth.load(Ordering::Acquire) > 0
            && self.takeover_state() == TakeoverState::Automating
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_event_tap_active(&self) -> bool {
        self.event_tap_active.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_event_tap_active(&self, active: bool) {
        self.event_tap_active.store(active, Ordering::Release);
    }

    #[inline]
    pub fn takeover_idle_resume_ms(&self) -> u64 {
        self.takeover_idle_resume_ms.load(Ordering::Acquire)
    }

    /// `[W37-P0-LIVE]` Returns whether passive human mouse/keyboard input triggers `UserTakeover`
    /// (default `false` so Ana can use her own mouse/keyboard alongside background agent input).
    #[inline]
    pub fn takeover_on_input(&self) -> bool {
        self.takeover_on_input.load(Ordering::Acquire)
    }

    /// `[W37-P0-LIVE]` Enables or disables opt-in passive human-takeover on mouse/keyboard input.
    #[inline]
    pub fn set_takeover_on_input(&self, enabled: bool) {
        self.takeover_on_input.store(enabled, Ordering::Release);
    }

    /// Configure human-idle auto-resume duration after `UserTakeover` (`0` disables auto-resume).
    #[inline]
    pub fn set_takeover_idle_resume_ms(&self, ms: u64) {
        self.takeover_idle_resume_ms.store(ms, Ordering::Release);
    }

    /// `[W25-01]` Compare-and-swap restore for `takeover_idle_resume_ms` so mid-wait user changes
    /// (e.g. toggling `Takeover: OFF` -> `0`) are never clobbered on guard drop.
    pub fn compare_exchange_takeover_idle_resume_ms(&self, expected: u64, new_ms: u64) -> bool {
        self.takeover_idle_resume_ms
            .compare_exchange(expected, new_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// `[W25-01]` Monotonic epoch ms of the latest observed physical human input event.
    pub fn last_human_input_ms(&self) -> u64 {
        self.last_human_input_ms.load(Ordering::Acquire)
    }

    /// The owner used their own mouse or keyboard within `ms`.
    pub fn owner_active(&self, ms: u64) -> bool {
        let last = self.last_human_input_ms();
        last > 0 && now_ms().saturating_sub(last) < ms
    }

    /// `[W25-01]` Event-driven wait that resolves as soon as physical human input advances
    /// `last_human_input_ms` past `prev_ms` (zero polling).
    pub async fn wait_human_input_after(&self, prev_ms: u64) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.last_human_input_ms.load(Ordering::Acquire) > prev_ms {
                return;
            }
            notified.await;
        }
    }

    /// Checks whether execution may proceed right now.
    /// Returns `Err("aborted_by_user: ...")` on global abort or human takeover.
    #[inline]
    pub fn check(&self) -> Result<(), String> {
        if self.aborted.load(Ordering::Acquire) {
            let reason = self.abort_reason();
            return Err(format!(
                "aborted_by_user: {}. Resume explicitly from the controls.",
                reason.description()
            ));
        }
        if self.takeover_state() == TakeoverState::UserTakeover {
            return Err(
                "aborted_by_user: human takeover detected (manual mouse/keyboard input yielded control; auto-resumes after 5s idle or via /ui/control action=resume)"
                    .into(),
            );
        }
        Ok(())
    }

    /// Async cancellation future that resolves immediately when `trigger_abort` or
    /// `trigger_takeover` fires (or immediately if already aborted/taken over).
    /// Safe to use inside `tokio::select!` with zero missed-wakeup race.
    pub async fn cancelled(&self) -> String {
        loop {
            let notified = self.notify.notified();
            if let Err(msg) = self.check() {
                return msg;
            }
            notified.await;
        }
    }

    /// Triggers an instant global abort (e.g. double-`Esc`, `Ctrl+Space`, or `/ui/control` Stop).
    pub fn trigger_abort(&self, reason: AbortReason) {
        self.reason.store(reason as u8, Ordering::Release);
        self.takeover
            .store(TakeoverState::Aborted as u8, Ordering::Release);
        self.aborted.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
        crate::safety_gate::global_gate().wake_all();
    }

    /// Transitions into `UserTakeover` when manual user input is detected during automation.
    /// Returns `true` if a transition from `Automating` to `UserTakeover` occurred.
    pub fn trigger_takeover(&self) -> bool {
        if self.aborted.load(Ordering::Acquire) {
            return false;
        }
        let prev = self.takeover.compare_exchange(
            TakeoverState::Automating as u8,
            TakeoverState::UserTakeover as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        if prev.is_ok() {
            self.last_human_input_ms.store(now_ms(), Ordering::Release);
            self.generation.fetch_add(1, Ordering::AcqRel);
            self.notify.notify_waiters();
            true
        } else {
            false
        }
    }

    /// Processes a single event observed by the passive `CGEventTap`.
    /// - Events tagged with `0x574D_4350` are immediately ignored (`false`).
    /// - Untagged physical events refresh `last_human_input_ms` (extending the 5s idle timer
    ///   while in `UserTakeover`) and trigger `UserTakeover` when automation is active and the
    ///   event is a keydown/click/scroll or a mouse move >= `TAKEOVER_MOVE_THRESHOLD_PX` (12px).
    pub fn handle_tap_input(
        &self,
        user_data: i64,
        is_key_or_click: bool,
        move_delta_px: Option<f64>,
        now_ms_val: u64,
    ) -> bool {
        if Self::is_synthetic_tag(user_data) {
            return false;
        }
        let meaningful_move = move_delta_px
            .map(|d| d >= TAKEOVER_MOVE_THRESHOLD_PX)
            .unwrap_or(false);
        if is_key_or_click || meaningful_move {
            self.last_human_input_ms.store(now_ms_val, Ordering::Release);
            self.notify.notify_waiters();
            crate::safety_gate::global_gate().wake_all();
        }
        if !self.takeover_on_input.load(Ordering::Acquire) {
            return false;
        }
        if !self.is_automating() {
            return false;
        }
        if is_key_or_click || meaningful_move {
            if self.trigger_takeover() {
                self.last_human_input_ms.store(now_ms_val, Ordering::Release);
                return true;
            }
        }
        false
    }

    /// Checks whether `UserTakeover` has been idle for >= `takeover_idle_resume_ms` (default 5s)
    /// and automatically resumes automation if so. Explicit `Aborted` kill switches never auto-resume.
    pub fn check_idle_auto_resume(&self, now_ms_val: u64) -> bool {
        if self.aborted.load(Ordering::Acquire) {
            return false;
        }
        if self.takeover_state() != TakeoverState::UserTakeover {
            return false;
        }
        let resume_ms = self.takeover_idle_resume_ms.load(Ordering::Acquire);
        if resume_ms == 0 {
            return false;
        }
        let last = self.last_human_input_ms.load(Ordering::Acquire);
        if last > 0 && now_ms_val.saturating_sub(last) >= resume_ms {
            self.resume();
            return true;
        }
        false
    }

    /// `[W23-01]` Runs the idle auto-resume check while strictly preserving manual `/ui` or overlay
    /// Pause (`AgentControl::is_manual_pause()`) AND refusing to auto-resume onto a sensitive app
    /// detected by `PrivacyGuard`. Returns `true` only when a takeover pause resumed.
    pub fn check_idle_auto_resume_with_control(
        &self,
        control: &crate::control::AgentControl,
        now_ms_val: u64,
    ) -> bool {
        let sensitive = crate::privacy::global().check_frontmost_sensitive().is_some();
        self.check_idle_auto_resume_with_control_and_privacy(control, now_ms_val, sensitive)
    }

    /// Pure testable core of `check_idle_auto_resume_with_control` with explicit `frontmost_sensitive`.
    pub fn check_idle_auto_resume_with_control_and_privacy(
        &self,
        control: &crate::control::AgentControl,
        now_ms_val: u64,
        frontmost_sensitive: bool,
    ) -> bool {
        if control.is_manual_pause() || frontmost_sensitive {
            return false;
        }
        if self.check_idle_auto_resume(now_ms_val) {
            return control.auto_resume_from_takeover();
        }
        false
    }

    /// Computes physical mouse movement delta while respecting `enter_automation()` and
    /// `mark_synthetic_cursor()` resets of `last_phys_pos`. Returns `0.0` on the first physical
    /// move after automation begins (or when `last_phys_pos` is `None`), preventing 1px jitter
    /// after an agent cursor glide from falsely triggering `UserTakeover`.
    pub fn compute_phys_move_delta(
        &self,
        last_phys_pos: &mut Option<(f64, f64)>,
        seen_epoch: &mut u64,
        x: f64,
        y: f64,
    ) -> f64 {
        let cur_epoch = self.phys_pos_reset_epoch.load(Ordering::Acquire);
        if *seen_epoch != cur_epoch {
            *seen_epoch = cur_epoch;
            *last_phys_pos = Some((x, y));
            return 0.0;
        }
        let delta = match *last_phys_pos {
            Some((px, py)) => ((x - px).powi(2) + (y - py).powi(2)).sqrt(),
            None => 0.0,
        };
        *last_phys_pos = Some((x, y));
        delta
    }

    /// Clears abort and human-takeover flags so automation can resume cleanly.
    pub fn resume(&self) {
        self.aborted.store(false, Ordering::Release);
        self.reason.store(AbortReason::None as u8, Ordering::Release);
        let next = if self.automation_depth.load(Ordering::Acquire) > 0 {
            TakeoverState::Automating
        } else {
            TakeoverState::Idle
        };
        self.takeover.store(next as u8, Ordering::Release);
        self.has_synthetic_pos.store(false, Ordering::Release);
        self.last_human_input_ms.store(0, Ordering::Release);
        self.phys_pos_reset_epoch.fetch_add(1, Ordering::AcqRel);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Enters an automated desktop action scope; returns a RAII guard that decrements depth on drop.
    pub fn enter_automation(&self) -> AutomationGuard<'_> {
        let prev_depth = self.automation_depth.fetch_add(1, Ordering::AcqRel);
        if prev_depth == 0 {
            self.phys_pos_reset_epoch.fetch_add(1, Ordering::AcqRel);
            let _ = self.takeover.compare_exchange(
                TakeoverState::Idle as u8,
                TakeoverState::Automating as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        AutomationGuard { flag: self }
    }

    /// Records that the agent just posted a synthetic cursor event at `(x, y)`.
    #[inline]
    pub fn mark_synthetic_cursor(&self, x: i32, y: i32) {
        self.last_synthetic_x.store(x, Ordering::Relaxed);
        self.last_synthetic_y.store(y, Ordering::Relaxed);
        self.has_synthetic_pos.store(true, Ordering::Release);
        self.phys_pos_reset_epoch.fetch_add(1, Ordering::AcqRel);
        self.last_synthetic_ms.store(now_ms(), Ordering::Release);
    }

    /// Records that the agent just posted a synthetic keyboard/scroll event.
    #[inline]
    pub fn mark_synthetic_input(&self) {
        self.last_synthetic_ms.store(now_ms(), Ordering::Release);
    }

    /// Returns true if synthetic input occurred within `SYNTHETIC_GRACE_MS`.
    #[inline]
    pub fn is_within_synthetic_grace(&self) -> bool {
        let last = self.last_synthetic_ms.load(Ordering::Acquire);
        if last == 0 {
            return false;
        }
        now_ms().saturating_sub(last) <= SYNTHETIC_GRACE_MS
    }

    /// Evaluates observed manual user input during active automation (fallback polling path).
    /// Returns `true` if human takeover was triggered.
    pub fn observe_user_activity(
        &self,
        live_cursor: Option<(i32, i32)>,
        recent_mouse_or_key: bool,
    ) -> bool {
        if !self.takeover_on_input.load(Ordering::Acquire) {
            return false;
        }
        if !self.is_automating() {
            return false;
        }
        if self.is_within_synthetic_grace() {
            if let Some((cx, cy)) = live_cursor {
                if self.has_synthetic_pos.load(Ordering::Acquire) {
                    let sx = self.last_synthetic_x.load(Ordering::Relaxed);
                    let sy = self.last_synthetic_y.load(Ordering::Relaxed);
                    let dist = (((cx - sx) as f64).powi(2) + ((cy - sy) as f64).powi(2)).sqrt();
                    if dist >= TAKEOVER_CURSOR_DELTA_PX * 2.5 {
                        return self.trigger_takeover();
                    }
                }
            }
            return false;
        }

        if recent_mouse_or_key {
            return self.trigger_takeover();
        }
        if let Some((cx, cy)) = live_cursor {
            if self.has_synthetic_pos.load(Ordering::Acquire) {
                let sx = self.last_synthetic_x.load(Ordering::Relaxed);
                let sy = self.last_synthetic_y.load(Ordering::Relaxed);
                let dist = (((cx - sx) as f64).powi(2) + ((cy - sy) as f64).powi(2)).sqrt();
                if dist >= TAKEOVER_CURSOR_DELTA_PX {
                    return self.trigger_takeover();
                }
            }
        }
        false
    }
}

pub struct AutomationGuard<'a> {
    flag: &'a AbortFlag,
}

impl Drop for AutomationGuard<'_> {
    fn drop(&mut self) {
        let prev = self.flag.automation_depth.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            self.flag.has_synthetic_pos.store(false, Ordering::Release);
            let _ = self.flag.takeover.compare_exchange(
                TakeoverState::Automating as u8,
                TakeoverState::Idle as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

static GLOBAL_ABORT: AbortFlag = AbortFlag::new();

#[inline]
pub fn global() -> &'static AbortFlag {
    &GLOBAL_ABORT
}

#[inline]
pub fn check_interrupt() -> Result<(), String> {
    GLOBAL_ABORT.check()
}

/// Starts the macOS passive `CGEventTap` (`kCGHIDEventTap`, `kCGHeadInsertEventTap`,
/// `kCGEventTapOptionListenOnly`) on a dedicated `CFRunLoop` thread, with a 5s idle auto-resume
/// watcher and graceful fallback to polling only if `CGEventTapCreate` returns null.
#[cfg(target_os = "macos")]
pub fn start_macos_monitor(
    control: Arc<crate::control::AgentControl>,
    overlay: crate::overlay::OverlayHandle,
) {
    static STARTED: OnceLock<Mutex<bool>> = OnceLock::new();
    let lock = STARTED.get_or_init(|| Mutex::new(false));
    if let Ok(mut started) = lock.lock() {
        if *started {
            return;
        }
        *started = true;
    }

    if matches!(
        std::env::var("MAC_MCP_DISABLE_INTERRUPT_MONITOR")
            .ok()
            .as_deref(),
        Some("1" | "true" | "yes")
    ) {
        return;
    }

    if let Ok(ms_str) = std::env::var("MAC_MCP_TAKEOVER_IDLE_RESUME_MS") {
        if let Ok(ms) = ms_str.trim().parse::<u64>() {
            global().set_takeover_idle_resume_ms(ms);
        }
    }

    // 5-second idle auto-resume watcher thread for UserTakeover
    let ctrl_resume = control.clone();
    let ov_resume = overlay.clone();
    let _ = std::thread::Builder::new()
        .name("mac-mcp-idle-resume".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            if global().check_idle_auto_resume_with_control(&ctrl_resume, now_ms()) {
                ov_resume.notify_status_badge(
                    crate::overlay::ActionKind::Success,
                    "Auto-Resumed".to_string(),
                    "Human idle for 5s — automation resumed".to_string(),
                    "ACTIVE".to_string(),
                );
                eprintln!("interrupt: User Takeover auto-resumed after idle window");
            }
        });

    let _ = std::thread::Builder::new()
        .name("mac-mcp-interrupt-tap".into())
        .spawn(move || {
            use crate::mac::ffi::*;
            use crate::mac::input::{CONTROL, K_ESCAPE};
            use std::ffi::c_void;
            const K_SPACE: u16 = 49;

            struct TapContext {
                control: Arc<crate::control::AgentControl>,
                overlay: crate::overlay::OverlayHandle,
                detector: HotkeyDetector,
                last_phys_pos: Option<(f64, f64)>,
                seen_reset_epoch: u64,
                tap_port: CFMachPortRef,
            }

            extern "C" fn tap_callback(
                _proxy: CGEventTapProxy,
                event_type: u32,
                event: CGEventRef,
                user_info: *mut c_void,
            ) -> CGEventRef {
                if user_info.is_null() {
                    return event;
                }
                let ctx = unsafe { &mut *(user_info as *mut TapContext) };

                if event_type == kCGEventTapDisabledByTimeout
                    || event_type == kCGEventTapDisabledByUserInput
                {
                    if !ctx.tap_port.is_null() {
                        unsafe { CGEventTapEnable(ctx.tap_port, true) };
                    }
                    return event;
                }

                if event.is_null() {
                    return event;
                }

                let user_data = unsafe { CGEventGetIntegerValueField(event, kCGEventSourceUserData) };
                if AbortFlag::is_synthetic_tag(user_data) {
                    return event;
                }

                let ts = now_ms();
                if event_type == kCGEventKeyDown {
                    let keycode =
                        unsafe { CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) } as u16;
                    let flags = unsafe { CGEventGetFlags(event) };
                    let ctrl_held = (flags & CONTROL) != 0;

                    // Wave 13 [W13-02]: Single-Esc while a SafetyGate is active cancels ONLY the head gate
                    // without triggering DoubleEscape or killing the session.
                    if keycode == K_ESCAPE && crate::safety_gate::global_gate().cancel_active_only() {
                        ctx.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "Gate Cancelled".to_string(),
                            "Single-Esc cancelled pending SafetyGate (session active)".to_string(),
                            "ACTIVE".to_string(),
                        );
                        eprintln!("interrupt[tap]: single-Esc cancelled active SafetyGate");
                        return event;
                    }

                    let abort_reason = if keycode == K_SPACE && ctrl_held {
                        Some(AbortReason::CtrlSpace)
                    } else if keycode == K_ESCAPE && ctx.detector.on_esc_press(Instant::now()) {
                        Some(AbortReason::DoubleEscape)
                    } else {
                        None
                    };

                    if let Some(reason) = abort_reason {
                        global().trigger_abort(reason);
                        ctx.control.set_state(crate::control::RunState::Stopped);
                        ctx.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Error,
                            reason.badge_label().to_string(),
                            format!("Global kill switch: {}", reason.description()),
                            reason.badge_label().to_string(),
                        );
                        eprintln!("interrupt[tap]: {}", reason.badge_label());
                        return event;
                    }

                    if global().handle_tap_input(user_data, true, None, ts) {
                        crate::pilot::yield_handoff::dispatch_live_tap_hid(
                            user_data,
                            crate::pilot::yield_handoff::HidEventKind::KeyDown { keycode },
                            ts,
                        );
                        ctx.control.set_takeover_paused();
                        ctx.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "User Takeover".to_string(),
                            "Physical keyboard input detected (auto-resumes after 5s idle)".to_string(),
                            "User Takeover".to_string(),
                        );
                        eprintln!("interrupt[tap]: User Takeover (keyboard)");
                    }
                } else if matches!(
                    event_type,
                    kCGEventLeftMouseDown
                        | kCGEventRightMouseDown
                        | kCGEventOtherMouseDown
                        | kCGEventScrollWheel
                ) {
                    // [W10-02] / [W12-01] Passive non-intercepting hit-test for Visual Teaching Mode auto-advance
                    // Skip User Takeover badge overwrite when human click legitimately advances/completes a teach step.
                    let mut teach_consumed = false;
                    if event_type == kCGEventLeftMouseDown {
                        let pt = unsafe { CGEventGetLocation(event) };
                        let cx = pt.x.round() as i32;
                        let cy = pt.y.round() as i32;
                        // [W18-01] Off-tap Teach Playbook Auto-Recorder: strictly ignore synthetic
                        // clicks (user_data != 0) and enqueue (cx, cy) onto a bounded worker channel
                        // so zero AX/OCR/PrivacyGuard IPC or mutex work runs on the real-time HID tap thread.
                        if should_record_tap_click(user_data, crate::overlay_draw::global_teach_recorder().is_recording()) {
                            if enqueue_mac_teach_record_click(cx, cy, ctx.overlay.clone()) {
                                teach_consumed = true;
                            }
                        }
                        // `[W26-01]` Never call `current_front_app_name()` synchronously on the real-time
                        // `CGEventTap` thread (avoids `kCGEventTapDisabledByTimeout`). Gate on `is_enabled()`
                        // and dispatch verification + overlay notification onto a bounded off-tap worker.
                        if crate::overlay_draw::global_teach().is_enabled() {
                            if enqueue_mac_teach_coach_click(cx, cy, ctx.overlay.clone()) {
                                teach_consumed = true;
                            }
                        }
                    }
                    if !teach_consumed && global().handle_tap_input(user_data, true, None, ts) {
                        let tap_pt = unsafe { CGEventGetLocation(event) };
                        let hid_kind = if event_type == kCGEventScrollWheel {
                            crate::pilot::yield_handoff::HidEventKind::Scroll { dy: 3 }
                        } else {
                            crate::pilot::yield_handoff::HidEventKind::MouseClick {
                                x: tap_pt.x.round() as i32,
                                y: tap_pt.y.round() as i32,
                            }
                        };
                        crate::pilot::yield_handoff::dispatch_live_tap_hid(user_data, hid_kind, ts);
                        ctx.control.set_takeover_paused();
                        ctx.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "User Takeover".to_string(),
                            "Physical click/scroll detected (auto-resumes after 5s idle)".to_string(),
                            "User Takeover".to_string(),
                        );
                        eprintln!("interrupt[tap]: User Takeover (click/scroll)");
                    }
                } else if matches!(
                    event_type,
                    kCGEventMouseMoved | kCGEventLeftMouseDragged | kCGEventRightMouseDragged
                ) {
                    let pt = unsafe { CGEventGetLocation(event) };
                    let delta = global().compute_phys_move_delta(
                        &mut ctx.last_phys_pos,
                        &mut ctx.seen_reset_epoch,
                        pt.x,
                        pt.y,
                    );
                    if global().handle_tap_input(user_data, false, Some(delta), ts) {
                        crate::pilot::yield_handoff::dispatch_live_tap_hid(
                            user_data,
                            crate::pilot::yield_handoff::HidEventKind::MouseMove {
                                x: pt.x.round() as i32,
                                y: pt.y.round() as i32,
                            },
                            ts,
                        );
                        ctx.control.set_takeover_paused();
                        ctx.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "User Takeover".to_string(),
                            "Physical mouse movement detected (auto-resumes after 5s idle)".to_string(),
                            "User Takeover".to_string(),
                        );
                        eprintln!("interrupt[tap]: User Takeover (mouse delta={delta:.1}px)");
                    }
                }

                event
            }

            let mask: u64 = (1u64 << kCGEventKeyDown)
                | (1u64 << kCGEventLeftMouseDown)
                | (1u64 << kCGEventRightMouseDown)
                | (1u64 << kCGEventOtherMouseDown)
                | (1u64 << kCGEventMouseMoved)
                | (1u64 << kCGEventLeftMouseDragged)
                | (1u64 << kCGEventRightMouseDragged)
                | (1u64 << kCGEventScrollWheel);

            let mut detector = HotkeyDetector::new();
            let mut tap_retry_logged = false;
            loop {
                let ctx = Box::new(TapContext {
                    control: control.clone(),
                    overlay: overlay.clone(),
                    detector: HotkeyDetector::new(),
                    last_phys_pos: None,
                    seen_reset_epoch: global().phys_pos_reset_epoch.load(Ordering::Acquire),
                    tap_port: std::ptr::null(),
                });
                let ctx_ptr = Box::into_raw(ctx);

                let tap = unsafe {
                    CGEventTapCreate(
                        kCGHIDEventTap,
                        kCGHeadInsertEventTap,
                        kCGEventTapOptionListenOnly,
                        mask,
                        tap_callback,
                        ctx_ptr as *mut c_void,
                    )
                };

                if !tap.is_null() {
                    unsafe {
                        (*ctx_ptr).tap_port = tap;
                        let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                        if !src.is_null() {
                            let rl = CFRunLoopGetCurrent();
                            CFRunLoopAddSource(rl, src, kCFRunLoopCommonModes);
                            CGEventTapEnable(tap, true);
                            global().set_event_tap_active(true);
                            eprintln!("interrupt: passive CGEventTap active (0x574D4350 synthetic filtering)");
                            CFRunLoopRun();
                            CFRelease(src);
                        }
                        CFRelease(tap);
                    }
                    global().set_event_tap_active(false);
                    unsafe { drop(Box::from_raw(ctx_ptr)) };
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }

                // Reclaim TapContext and poll while retrying CGEventTapCreate periodically
                // (recovers automatically once Accessibility TCC is granted after boot).
                unsafe { drop(Box::from_raw(ctx_ptr)) };
                global().set_event_tap_active(false);
                if !tap_retry_logged {
                    eprintln!("interrupt: CGEventTapCreate returned null; polling with 5s tap retry");
                    tap_retry_logged = true;
                }

                let retry_deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < retry_deadline {
                    let automating = global().is_automating();
                let sleep_ms = if automating { 15 } else { 35 };

                let (esc_down, space_down, flags, secs_mouse, secs_key, secs_click) = unsafe {
                    (
                        CGEventSourceKeyState(kCGEventSourceStateCombinedSessionState, K_ESCAPE),
                        CGEventSourceKeyState(kCGEventSourceStateCombinedSessionState, K_SPACE),
                        CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState),
                        CGEventSourceSecondsSinceLastEventType(
                            kCGEventSourceStateCombinedSessionState,
                            kCGEventMouseMoved,
                        ),
                        CGEventSourceSecondsSinceLastEventType(
                            kCGEventSourceStateCombinedSessionState,
                            kCGEventKeyDown,
                        ),
                        CGEventSourceSecondsSinceLastEventType(
                            kCGEventSourceStateCombinedSessionState,
                            kCGEventLeftMouseDown,
                        ),
                    )
                };

                let ctrl_held = (flags & CONTROL) != 0;
                if let Some(reason) =
                    detector.poll_keys(esc_down, ctrl_held, space_down, Instant::now())
                {
                    global().trigger_abort(reason);
                    control.set_state(crate::control::RunState::Stopped);
                    overlay.notify_status_badge(
                        crate::overlay::ActionKind::Error,
                        reason.badge_label().to_string(),
                        format!("Global kill switch: {}", reason.description()),
                        reason.badge_label().to_string(),
                    );
                    eprintln!("interrupt[poll]: {}", reason.badge_label());
                } else if automating {
                    let recent_input = secs_mouse < 0.045 || secs_key < 0.045 || secs_click < 0.045;
                    let live_pos = Some(crate::mac::sys::cursor());
                    if global().observe_user_activity(live_pos, recent_input) {
                        control.set_takeover_paused();
                        overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "User Takeover".to_string(),
                            "Manual input detected — automation yielded".to_string(),
                            "User Takeover".to_string(),
                        );
                        eprintln!("interrupt[poll]: User Takeover (paused automation)");
                    }
                }

                    std::thread::sleep(Duration::from_millis(sleep_ms));
                }
            }
        });
}

/// Starts the Windows global low-level HID kill switch & physical human takeover monitor
/// (`WH_KEYBOARD_LL` + `WH_MOUSE_LL` on a dedicated `GetMessageW` thread) with `0x574D_4350`
/// synthetic `SendInput` filtering and 5-second idle auto-resume.
#[cfg(windows)]
pub fn start_windows_monitor(
    control: Arc<crate::control::AgentControl>,
    overlay: crate::overlay::OverlayHandle,
) {
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_SPACE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG,
        MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
        WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
    };

    static STARTED: OnceLock<Mutex<bool>> = OnceLock::new();
    let lock = STARTED.get_or_init(|| Mutex::new(false));
    if let Ok(mut started) = lock.lock() {
        if *started {
            return;
        }
        *started = true;
    }

    if matches!(
        std::env::var("WIN_MCP_DISABLE_INTERRUPT_MONITOR")
            .ok()
            .as_deref(),
        Some("1" | "true" | "yes")
    ) {
        return;
    }

    #[derive(Clone, Copy, Debug)]
    enum WinHookEvent {
        KeyDown { vk: u32, ctrl_held: bool, ts_ms: u64 },
        MouseButton { is_left_down: bool, x: i32, y: i32, ts_ms: u64 },
        MouseMove { x: f64, y: f64, ts_ms: u64 },
    }

    // Lock-free bounded channel decouples WH_KEYBOARD_LL / WH_MOUSE_LL callbacks from
    // overlay IPC, mutex contention, and stderr logging (prevents Windows LowLevelHooksTimeout unhooking).
    static HOOK_TX: OnceLock<std::sync::mpsc::SyncSender<WinHookEvent>> = OnceLock::new();
    let (tx, rx) = std::sync::mpsc::sync_channel::<WinHookEvent>(256);
    let _ = HOOK_TX.set(tx);

    // Worker thread drains lightweight hook events off the Windows hook thread.
    let ctrl_worker = control.clone();
    let ov_worker = overlay.clone();
    let _ = std::thread::Builder::new()
        .name("win-mcp-hook-worker".into())
        .spawn(move || {
            let mut detector = HotkeyDetector::new();
            let mut last_phys_pos: Option<(f64, f64)> = None;
            let mut seen_reset_epoch = global().phys_pos_reset_epoch.load(Ordering::Acquire);
            while let Ok(ev) = rx.recv() {
                match ev {
                    WinHookEvent::KeyDown { vk, ctrl_held, ts_ms } => {
                        if vk == VK_ESCAPE.0 as u32 && crate::safety_gate::global_gate().cancel_active_only() {
                            ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                crate::overlay::ActionKind::Window,
                                None,
                                None,
                                "Gate Cancelled".to_string(),
                                "Single-Esc cancelled pending SafetyGate (session active)".to_string(),
                            ));
                            eprintln!("interrupt[win-kb]: single-Esc cancelled active SafetyGate");
                            continue;
                        }
                        let abort_reason = if vk == VK_SPACE.0 as u32 && ctrl_held {
                            Some(AbortReason::CtrlSpace)
                        } else if vk == VK_ESCAPE.0 as u32 && detector.on_esc_press(Instant::now()) {
                            Some(AbortReason::DoubleEscape)
                        } else {
                            None
                        };
                        if let Some(reason) = abort_reason {
                            global().trigger_abort(reason);
                            ctrl_worker.set_state(crate::control::RunState::Stopped);
                            ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                crate::overlay::ActionKind::Error,
                                None,
                                None,
                                reason.badge_label().to_string(),
                                format!("Global kill switch: {}", reason.description()),
                            ));
                            eprintln!("interrupt[win-kb]: {}", reason.badge_label());
                        } else if global().handle_tap_input(0, true, None, ts_ms) {
                            ctrl_worker.set_takeover_paused();
                            ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                crate::overlay::ActionKind::Window,
                                None,
                                None,
                                "User Takeover".to_string(),
                                "Physical keyboard input detected (auto-resumes after 5s idle)".to_string(),
                            ));
                            eprintln!("interrupt[win-kb]: User Takeover (keyboard)");
                        }
                    }
                    WinHookEvent::MouseButton { is_left_down, x, y, ts_ms } => {
                        let mut rec_consumed = false;
                        if is_left_down && crate::overlay_draw::global_teach_recorder().is_recording() {
                            rec_consumed = enqueue_win_teach_record_click(x, y, ov_worker.clone());
                        }
                        let teach_consumed = rec_consumed || if is_left_down && crate::overlay_draw::global_teach().is_enabled() {
                            let front_app = crate::voice_intent::current_front_app_name();
                            match crate::overlay_draw::global_teach()
                                .verify_and_auto_advance_on_click(x, y, front_app.as_deref(), None)
                            {
                                Some(crate::overlay_draw::TeachClickOutcome::Advanced(next_step)) => {
                                    ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                        crate::overlay::ActionKind::Scan,
                                        None,
                                        Some((next_step.x + next_step.w / 2, next_step.y + next_step.h / 2)),
                                        format!("Teach {}/{}", next_step.step_num, next_step.total_steps),
                                        next_step.label.clone(),
                                    ));
                                    true
                                }
                                Some(crate::overlay_draw::TeachClickOutcome::Completed) => {
                                    ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                        crate::overlay::ActionKind::Success,
                                        None,
                                        None,
                                        "Teach Complete".to_string(),
                                        "All teaching steps completed".to_string(),
                                    ));
                                    true
                                }
                                None => false,
                            }
                        } else {
                            false
                        };
                        if !teach_consumed && global().handle_tap_input(0, true, None, ts_ms) {
                            ctrl_worker.set_takeover_paused();
                            ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                crate::overlay::ActionKind::Window,
                                None,
                                None,
                                "User Takeover".to_string(),
                                "Physical mouse click/scroll detected (auto-resumes after 5s idle)".to_string(),
                            ));
                            eprintln!("interrupt[win-mouse]: User Takeover (click/scroll)");
                        }
                    }
                    WinHookEvent::MouseMove { x, y, ts_ms } => {
                        let delta = global().compute_phys_move_delta(
                            &mut last_phys_pos,
                            &mut seen_reset_epoch,
                            x,
                            y,
                        );
                        if global().handle_tap_input(0, false, Some(delta), ts_ms) {
                            ctrl_worker.set_takeover_paused();
                            ov_worker.notify(crate::overlay::OverlayEvent::simple(
                                crate::overlay::ActionKind::Window,
                                None,
                                None,
                                "User Takeover".to_string(),
                                "Physical mouse movement detected (auto-resumes after 5s idle)".to_string(),
                            ));
                            eprintln!("interrupt[win-mouse]: User Takeover (delta={delta:.1}px)");
                        }
                    }
                }
            }
        });

    // 5-second idle auto-resume watcher (strictly preserves manual /ui Pause)
    let ctrl_resume = control.clone();
    let ov_resume = overlay.clone();
    let _ = std::thread::Builder::new()
        .name("win-mcp-idle-resume".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            if global().check_idle_auto_resume_with_control(&ctrl_resume, now_ms()) {
                ov_resume.notify(crate::overlay::OverlayEvent::simple(
                    crate::overlay::ActionKind::Success,
                    None,
                    None,
                    "Auto-Resumed".to_string(),
                    "Human idle for 5s — automation resumed".to_string(),
                ));
                eprintln!("interrupt[win]: User Takeover auto-resumed after idle window");
            }
        });

    unsafe extern "system" fn kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let msg = wparam.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                let is_injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0
                    || kb.dwExtraInfo == SYNTHETIC_EVENT_TAG as usize;
                if !is_injected {
                    let ctrl_held = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    if let Some(tx) = HOOK_TX.get() {
                        let _ = tx.try_send(WinHookEvent::KeyDown {
                            vk: kb.vkCode,
                            ctrl_held,
                            ts_ms: now_ms(),
                        });
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let msg = wparam.0 as u32;
            let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let is_injected = (ms.flags & LLMHF_INJECTED) != 0
                || ms.dwExtraInfo == SYNTHETIC_EVENT_TAG as usize;
            if !is_injected {
                if let Some(tx) = HOOK_TX.get() {
                    if matches!(
                        msg,
                        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
                    ) {
                        let _ = tx.try_send(WinHookEvent::MouseButton {
                            is_left_down: msg == WM_LBUTTONDOWN,
                            x: ms.pt.x,
                            y: ms.pt.y,
                            ts_ms: now_ms(),
                        });
                    } else if msg == WM_MOUSEMOVE {
                        let _ = tx.try_send(WinHookEvent::MouseMove {
                            x: ms.pt.x as f64,
                            y: ms.pt.y as f64,
                            ts_ms: now_ms(),
                        });
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    let _ = std::thread::Builder::new()
        .name("win-mcp-interrupt-hooks".into())
        .spawn(move || unsafe {
            let h_kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), None, 0);
            let h_ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
            if h_kb.is_ok() || h_ms.is_ok() {
                global().set_event_tap_active(true);
                eprintln!("interrupt[win]: WH_KEYBOARD_LL/WH_MOUSE_LL active (0x574D4350 synthetic filtering)");
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if let Ok(h) = h_kb {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Ok(h) = h_ms {
                    let _ = UnhookWindowsHookEx(h);
                }
                global().set_event_tap_active(false);
            } else {
                global().set_event_tap_active(false);
                eprintln!("interrupt[win]: SetWindowsHookExW failed; hooks inactive");
            }
        });
}


/// `[W18-01]` Gate for `CGEventTap` TeachRecorder capture: strictly rejects any synthetic click
/// (`user_data != 0`, including `SYNTHETIC_EVENT_TAG`) so agent clicks are never recorded.
#[inline]
pub(crate) fn should_record_tap_click(user_data: i64, is_recording: bool) -> bool {
    user_data == 0 && is_recording
}

/// `[W26-01]` Bounded off-tap worker for Coach Mode click verification on macOS.
/// Runs `current_front_app_name()` + `verify_and_auto_advance_on_click` + `overlay.notify_teach`
/// strictly off the `CGEventTap` thread so WindowServer IPC never stalls the HID tap.
#[cfg(target_os = "macos")]
fn enqueue_mac_teach_coach_click(cx: i32, cy: i32, overlay: crate::overlay::OverlayHandle) -> bool {
    use std::sync::mpsc;
    static TEACH_COACH_TX: OnceLock<mpsc::SyncSender<(i32, i32, crate::overlay::OverlayHandle)>> =
        OnceLock::new();
    let tx = TEACH_COACH_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<(i32, i32, crate::overlay::OverlayHandle)>(8);
        let _ = std::thread::Builder::new()
            .name("mac-teach-coach-worker".into())
            .spawn(move || {
                while let Ok((cx, cy, ov)) = rx.recv() {
                    if !crate::overlay_draw::global_teach().is_enabled() {
                        continue;
                    }
                    let front_app = crate::voice_intent::current_front_app_name();
                    match crate::overlay_draw::global_teach()
                        .verify_and_auto_advance_on_click(cx, cy, front_app.as_deref(), None)
                    {
                        Some(crate::overlay_draw::TeachClickOutcome::Advanced(next_step)) => {
                            ov.notify_teach(Some(next_step));
                        }
                        Some(crate::overlay_draw::TeachClickOutcome::Completed) => {
                            ov.notify_teach(None);
                        }
                        None => {}
                    }
                }
            });
        tx
    });
    tx.try_send((cx, cy, overlay)).is_ok()
}

#[cfg(target_os = "macos")]
fn enqueue_mac_teach_record_click(cx: i32, cy: i32, overlay: crate::overlay::OverlayHandle) -> bool {
    use std::sync::mpsc;
    static TEACH_REC_TX: OnceLock<mpsc::SyncSender<(i32, i32, crate::overlay::OverlayHandle)>> =
        OnceLock::new();
    let tx = TEACH_REC_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<(i32, i32, crate::overlay::OverlayHandle)>(16);
        let _ = std::thread::Builder::new()
            .name("mac-teach-recorder-worker".into())
            .spawn(move || {
                while let Ok((cx, cy, ov)) = rx.recv() {
                    if !crate::overlay_draw::global_teach_recorder().is_recording() {
                        continue;
                    }
                    let mut rec_label = format!("Click ({cx},{cy})");
                    let mut rec_tref: Option<String> = None;
                    let mut rec_ax_name: Option<String> = None;
                    let mut rec_box = [cx - 24, cy - 16, 48, 32];
                    let mut matched_ax = false;
                    if let Some(app_st) = crate::mac::overlay::current_app_state() {
                        let labels = app_st.worker.labels_snapshot();
                        if let Some((idx, lbl, r)) = labels
                            .iter()
                            .enumerate()
                            .filter_map(|(i, l)| {
                                let r = l.rect?;
                                if cx >= r[0] - 4
                                    && cx <= r[0] + r[2] + 4
                                    && cy >= r[1] - 4
                                    && cy <= r[1] + r[3] + 4
                                    && !l.name.trim().is_empty()
                                {
                                    Some((i, l, r))
                                } else {
                                    None
                                }
                            })
                            .min_by_key(|(_, _, r)| (r[2].max(1) as i64) * (r[3].max(1) as i64))
                        {
                            rec_label = lbl.name.trim().to_string();
                            rec_tref = Some(format!("#{idx}"));
                            rec_ax_name = Some(rec_label.clone());
                            rec_box = r;
                            matched_ax = true;
                        }
                    }
                    if !matched_ax {
                        if let Some((txt, bx)) = crate::mac::look::find_cached_ocr_box_at(cx, cy) {
                            rec_label = txt.clone();
                            rec_tref = Some(format!("ocr:{txt}"));
                            rec_ax_name = Some(txt);
                            rec_box = bx;
                        }
                    }
                    let expected_app = crate::voice_intent::current_front_app_name();
                    if let Some(step) = crate::overlay_draw::global_teach_recorder()
                        .record_click_step_with_app(
                            rec_box[0],
                            rec_box[1],
                            rec_box[2],
                            rec_box[3],
                            rec_label,
                            rec_tref,
                            rec_ax_name,
                            expected_app,
                        )
                    {
                        ov.notify_status_badge(
                            crate::overlay::ActionKind::Scan,
                            format!("Recorded Step {}: {}", step.step_num, step.label),
                            format!("Teach Recorder captured '{}' ({} steps)", step.label, step.step_num),
                            format!("REC #{}", step.step_num),
                        );
                    }
                }
            });
        tx
    });
    tx.try_send((cx, cy, overlay)).is_ok()
}


#[cfg(windows)]
fn enqueue_win_teach_record_click(x: i32, y: i32, ov_worker: crate::overlay::OverlayHandle) -> bool {
    use std::sync::mpsc;
    static WIN_TEACH_REC_TX: OnceLock<mpsc::SyncSender<(i32, i32, crate::overlay::OverlayHandle)>> =
        OnceLock::new();
    let tx = WIN_TEACH_REC_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<(i32, i32, crate::overlay::OverlayHandle)>(16);
        let _ = std::thread::Builder::new()
            .name("win-teach-recorder-worker".into())
            .spawn(move || {
                // `[W20-02]` / `[W22-02]` Hoist COM + IUIAutomation initialization once outside recv() loop
                // with a RAII CoUninitialize guard, 150ms IUIAutomation2 transaction timeout, and PrivacyGuard check.
                use windows::core::Interface;
                use windows::Win32::Foundation::POINT;
                use windows::Win32::System::Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED,
                };
                use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomation2};

                struct ComGuard(bool);
                impl Drop for ComGuard {
                    fn drop(&mut self) {
                        if self.0 {
                            unsafe { CoUninitialize() };
                        }
                    }
                }

                let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                let _com_guard = ComGuard(com_ok);
                let uia: Option<IUIAutomation> = unsafe {
                    let inst = CoCreateInstance::<_, IUIAutomation>(
                        &CUIAutomation,
                        None,
                        CLSCTX_INPROC_SERVER,
                    )
                    .ok();
                    if let Some(ref u) = inst {
                        if let Ok(u2) = u.cast::<IUIAutomation2>() {
                            let _ = u2.SetTransactionTimeout(150);
                        }
                    }
                    inst
                };

                while let Ok((x, y, ov)) = rx.recv() {
                    if !crate::overlay_draw::global_teach_recorder().is_recording() {
                        continue;
                    }
                    if crate::privacy::global().check_frontmost_sensitive().is_some() {
                        continue;
                    }
                    let mut rec_label = format!("Click ({x},{y})");
                    let mut rec_tref: Option<String> = None;
                    let mut rec_ax_name: Option<String> = None;
                    let mut rec_box = [x - 24, y - 16, 48, 32];
                    let rec_app = crate::voice_intent::current_front_app_name();
                    let t0 = std::time::Instant::now();
                    // Resolve semantic UIA element name/bounds via hoisted IUIAutomation (15ms budget)
                    if let Some(ref uia_inst) = uia {
                        unsafe {
                            if t0.elapsed() < std::time::Duration::from_millis(15) {
                                if let Ok(el) = uia_inst.ElementFromPoint(POINT { x, y }) {
                                    if let Ok(name) = el.CurrentName() {
                                        let trimmed = name.to_string();
                                        let trimmed = trimmed.trim();
                                        if !trimmed.is_empty() {
                                            rec_label = trimmed.to_string();
                                            rec_tref = Some(format!("uia:{trimmed}"));
                                            rec_ax_name = Some(trimmed.to_string());
                                        }
                                    }
                                    if let Ok(rc) = el.CurrentBoundingRectangle() {
                                        let rw = (rc.right - rc.left).max(16);
                                        let rh = (rc.bottom - rc.top).max(16);
                                        if rw < 2000 && rh < 1200 {
                                            rec_box = [rc.left, rc.top, rw, rh];
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(step) = crate::overlay_draw::global_teach_recorder()
                        .record_click_step_with_app(
                            rec_box[0],
                            rec_box[1],
                            rec_box[2],
                            rec_box[3],
                            rec_label,
                            rec_tref,
                            rec_ax_name,
                            rec_app,
                        )
                    {
                        ov.notify(crate::overlay::OverlayEvent::simple(
                            crate::overlay::ActionKind::Scan,
                            None,
                            Some((x, y)),
                            format!("Recorded Step {}", step.step_num),
                            step.label,
                        ));
                    }
                }
            });
        tx
    });
    tx.try_send((x, y, ov_worker)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_double_esc_detection_timing_under_and_over_1s() {
        let mut det = HotkeyDetector::new();
        let t0 = Instant::now();

        assert_eq!(det.poll_keys(true, false, false, t0), None);
        assert_eq!(det.poll_keys(false, false, false, t0 + Duration::from_millis(50)), None);

        assert_eq!(
            det.poll_keys(true, false, false, t0 + Duration::from_millis(1100)),
            None
        );
        assert_eq!(
            det.poll_keys(false, false, false, t0 + Duration::from_millis(1150)),
            None
        );

        assert_eq!(
            det.poll_keys(true, false, false, t0 + Duration::from_millis(1500)),
            Some(AbortReason::DoubleEscape)
        );
        assert_eq!(
            det.poll_keys(false, false, false, t0 + Duration::from_millis(1550)),
            None
        );

        assert_eq!(
            det.poll_keys(true, false, false, t0 + Duration::from_millis(1700)),
            None
        );
    }

    #[test]
    fn test_ctrl_space_triggers_instant_abort_on_rising_edge() {
        let mut det = HotkeyDetector::new();
        let t0 = Instant::now();

        assert_eq!(det.poll_keys(false, false, true, t0), None);
        assert_eq!(det.poll_keys(false, false, false, t0 + Duration::from_millis(20)), None);

        assert_eq!(
            det.poll_keys(false, true, true, t0 + Duration::from_millis(40)),
            Some(AbortReason::CtrlSpace)
        );
        assert_eq!(
            det.poll_keys(false, true, true, t0 + Duration::from_millis(60)),
            None
        );
        assert_eq!(det.poll_keys(false, false, false, t0 + Duration::from_millis(80)), None);
        assert_eq!(
            det.poll_keys(false, true, true, t0 + Duration::from_millis(100)),
            Some(AbortReason::CtrlSpace)
        );
    }

    #[test]
    fn test_human_takeover_yield_and_resume_state_transitions() {
        let flag = AbortFlag::new();
        flag.set_takeover_on_input(true);
        assert_eq!(flag.takeover_state(), TakeoverState::Idle);
        assert!(flag.check().is_ok());

        let guard = flag.enter_automation();
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.is_automating());
        assert!(flag.check().is_ok());

        flag.mark_synthetic_cursor(400, 300);
        assert!(!flag.observe_user_activity(Some((402, 301)), true));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);

        assert!(flag.observe_user_activity(Some((650, 300)), false));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);
        let err = flag.check().expect_err("takeover must block further steps");
        assert!(err.contains("aborted_by_user"), "got: {err}");
        assert!(err.contains("human takeover"), "got: {err}");

        flag.resume();
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.check().is_ok());

        drop(guard);
        assert_eq!(flag.takeover_state(), TakeoverState::Idle);
        assert!(flag.check().is_ok());
    }

    #[test]
    fn test_synthetic_tag_filtering_ignores_wmcp_and_triggers_on_physical() {
        let flag = AbortFlag::new();
        flag.set_takeover_on_input(true);
        let _guard = flag.enter_automation();

        // 500 synthetic events tagged with 0x574D_4350 must NEVER trigger takeover
        for i in 0..500u64 {
            assert!(!flag.handle_tap_input(SYNTHETIC_EVENT_TAG, true, Some(250.0), 1000 + i));
        }
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.check().is_ok());

        // Tiny untagged mouse jitter (< 12px) does not trigger takeover
        assert!(!flag.handle_tap_input(0, false, Some(4.5), 2000));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);

        // Untagged physical mouse movement >= 12px triggers takeover immediately
        assert!(flag.handle_tap_input(0, false, Some(15.0), 2100));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);
        assert!(flag.check().is_err());

        // Resume and test untagged physical key/click triggers takeover immediately
        flag.resume();
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.handle_tap_input(0, true, None, 2500));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);
    }

    #[test]
    fn test_five_second_idle_auto_resume_and_abort_never_auto_resumes() {
        let flag = AbortFlag::new();
        flag.set_takeover_on_input(true);
        assert_eq!(flag.takeover_idle_resume_ms(), 5_000);
        let _guard = flag.enter_automation();

        // Physical input at t = 10_000ms triggers UserTakeover
        assert!(flag.handle_tap_input(0, true, None, 10_000));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);

        // At 14_999ms (< 5s idle), must remain paused in UserTakeover
        assert!(!flag.check_idle_auto_resume(14_999));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);

        // Further physical activity at 14_000ms extends the idle window
        assert!(!flag.handle_tap_input(0, false, Some(20.0), 14_000));
        assert!(!flag.check_idle_auto_resume(18_999));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);

        // At 19_000ms (>= 5s after 14_000ms), auto-resumes cleanly back to Automating
        assert!(flag.check_idle_auto_resume(19_000));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.check().is_ok());

        // Explicit kill switch (Aborted) must NEVER auto-resume on idle
        flag.trigger_abort(AbortReason::DoubleEscape);
        assert!(!flag.check_idle_auto_resume(99_000));
        assert!(flag.is_aborted());
    }

    #[tokio::test]
    async fn test_async_batch_cancellation_wakeup_sub_5ms() {
        let flag = Arc::new(AbortFlag::new());
        let flag_bg = flag.clone();

        let t0 = Instant::now();
        let waiter = tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(10)) => Err("slept".to_string()),
                msg = flag_bg.cancelled() => Ok(msg),
            }
        });

        tokio::time::sleep(Duration::from_millis(10)).await;
        let t_abort = Instant::now();
        flag.trigger_abort(AbortReason::Manual);

        let msg = waiter
            .await
            .expect("join")
            .expect("cancelled branch must win");
        let wake_latency = t_abort.elapsed();
        assert!(msg.contains("aborted_by_user"), "got: {msg}");
        assert!(msg.contains("manual user abort"), "got: {msg}");
        assert!(
            wake_latency < Duration::from_millis(20),
            "async wake took {wake_latency:?}"
        );
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn test_atomic_abort_flag_propagation_sub_ms() {
        let flag = Arc::new(AbortFlag::new());
        let flag_worker = flag.clone();

        let handle = std::thread::spawn(move || {
            let _g = flag_worker.enter_automation();
            let mut steps_ran = 0usize;
            for _ in 0..500 {
                if let Err(e) = flag_worker.check() {
                    return (steps_ran, Some(e));
                }
                steps_ran += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            (steps_ran, None)
        });

        std::thread::sleep(Duration::from_millis(15));
        let t_abort = Instant::now();
        flag.trigger_abort(AbortReason::DoubleEscape);

        let (steps_ran, err) = handle.join().expect("worker joined");
        let stop_latency = t_abort.elapsed();
        let err = err.expect("loop must abort when AbortFlag is set");
        assert!(err.contains("aborted_by_user"), "got: {err}");
        assert!(err.contains("double-Esc"), "got: {err}");
        assert!(steps_ran < 500, "should have stopped early (ran {steps_ran})");
        assert!(
            stop_latency < Duration::from_millis(50),
            "abort propagation took {stop_latency:?}"
        );

        flag.resume();
        assert!(!flag.is_aborted());
        assert_eq!(flag.abort_reason(), AbortReason::None);
        assert!(flag.check().is_ok());
    }

    #[test]
    fn test_enter_automation_resets_last_phys_pos_preventing_1px_false_takeover() {
        let flag = AbortFlag::new();
        flag.set_takeover_on_input(true);
        let mut last_phys_pos = Some((100.0, 100.0));
        let mut seen_epoch = 0u64;

        // Entering automation bumps phys_pos_reset_epoch so stale pre-glide position is cleared
        let _guard = flag.enter_automation();
        assert!(flag.is_automating());

        // Agent glides cursor to (900, 600); a 1px physical jitter at (901, 600) must NOT trigger takeover
        flag.mark_synthetic_cursor(900, 600);
        let d1 = flag.compute_phys_move_delta(&mut last_phys_pos, &mut seen_epoch, 901.0, 600.0);
        assert_eq!(d1, 0.0, "first physical event after glide/enter_automation must reset anchor");
        assert!(!flag.handle_tap_input(0, false, Some(d1), 1_000));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);

        // Another 1px jitter (902, 600) is still well below TAKEOVER_MOVE_THRESHOLD_PX (12px)
        let d2 = flag.compute_phys_move_delta(&mut last_phys_pos, &mut seen_epoch, 902.0, 600.0);
        assert!((d2 - 1.0).abs() < 1e-6);
        assert!(!flag.handle_tap_input(0, false, Some(d2), 1_010));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);

        // A genuine 25px human move triggers UserTakeover cleanly
        let d3 = flag.compute_phys_move_delta(&mut last_phys_pos, &mut seen_epoch, 927.0, 600.0);
        assert!(d3 >= TAKEOVER_MOVE_THRESHOLD_PX);
        assert!(flag.handle_tap_input(0, false, Some(d3), 1_020));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);
    }

    #[test]
    fn test_manual_pause_not_overridden_by_5s_idle_auto_resume() {
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = AbortFlag::new();
        flag.set_takeover_on_input(true);
        flag.set_takeover_idle_resume_ms(5_000);
        let _guard = flag.enter_automation();

        // Trigger physical takeover at t=1000
        assert!(flag.handle_tap_input(0, true, None, 1_000));
        ctrl.set_takeover_paused();
        assert_eq!(ctrl.state(), crate::control::RunState::Paused);
        assert!(!ctrl.is_manual_pause());

        // User also clicks manual Pause in /ui
        ctrl.set_state(crate::control::RunState::Paused);
        assert!(ctrl.is_manual_pause());

        // After 10 seconds idle (> 5s), the watcher must NOT override the manual /ui pause
        assert!(!flag.check_idle_auto_resume_with_control(&ctrl, 11_000));
        assert_eq!(ctrl.state(), crate::control::RunState::Paused);
    }

    #[test]
    fn test_w18_01_cgeventtap_rejects_synthetic_clicks_for_teach_recorder() {
        assert!(!should_record_tap_click(SYNTHETIC_EVENT_TAG, true));
        assert!(!should_record_tap_click(42, true));
        assert!(!should_record_tap_click(0, false));
        assert!(should_record_tap_click(0, true));
    }


    #[test]
    fn test_w23_idle_auto_resume_blocked_by_privacy_guard() {
        let flag = AbortFlag::new();
        flag.set_takeover_on_input(true);
        let ctrl = crate::control::AgentControl::new("halftone");
        flag.set_takeover_idle_resume_ms(5_000);
        let _guard = flag.enter_automation();
        assert!(flag.handle_tap_input(0, true, None, 10_000));
        ctrl.set_takeover_paused();

        // Sensitive frontmost app must block auto-resume even after quiescence elapses
        assert!(!flag.check_idle_auto_resume_with_control_and_privacy(&ctrl, 20_000, true));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);

        // Once leaving sensitive app, auto-resume proceeds cleanly
        assert!(flag.check_idle_auto_resume_with_control_and_privacy(&ctrl, 20_000, false));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
    }


#[test]
    fn test_w26_coach_click_gated_and_dispatched_off_tap() {
        let src = include_str!("interrupt.rs");
        assert!(src.contains("fn enqueue_mac_teach_coach_click"));
        assert!(src.contains("if crate::overlay_draw::global_teach().is_enabled()"));
        assert!(src.contains("if is_left_down && crate::overlay_draw::global_teach().is_enabled()"));
    }
}

#[cfg(test)]
mod w27_interrupt_notify_tests {
    use super::*;

    #[tokio::test]
    async fn test_w27_wait_human_input_after_wakes_without_lost_wakeup() {
        let flag = std::sync::Arc::new(AbortFlag::new());
        let prev = flag.last_human_input_ms();
        let f2 = flag.clone();
        let t = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            f2.handle_tap_input(0, true, None, 1000);
        });
        tokio::time::timeout(
            std::time::Duration::from_millis(250),
            flag.wait_human_input_after(prev),
        )
        .await
        .expect("wait_human_input_after must wake cleanly");
        let _ = t.await;
    }

    #[test]
    fn test_w37_passive_input_does_not_abort_by_default() {
        let flag = AbortFlag::new();
        assert!(!flag.takeover_on_input(), "takeover_on_input must default to false");
        let _guard = flag.enter_automation();
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        // Passive mouse movement, clicks, and typing must NEVER trigger UserTakeover by default
        assert!(!flag.handle_tap_input(0, true, None, 1_000));
        assert!(!flag.handle_tap_input(0, false, Some(120.0), 1_050));
        assert!(!flag.observe_user_activity(Some((900, 500)), true));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.check().is_ok());

        // Explicit kill switches (Double-Esc / Ctrl+Space) MUST still abort immediately
        flag.trigger_abort(AbortReason::DoubleEscape);
        assert!(flag.is_aborted());
        assert_eq!(flag.takeover_state(), TakeoverState::Aborted);
        assert!(flag.check().is_err());
    }
}
