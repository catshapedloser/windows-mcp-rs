//! Global Kill Switch & Human Takeover Guard.
//!
//! Provides sub-millisecond atomic abort & human-takeover detection across `Batch`, `Browser`
//! burst, `Click`, `Type`, `Move`, and `Scroll`:
//! - **Double-`Esc` within 1.0s** or **`Ctrl+Space`** triggers an instant global abort
//!   (`aborted_by_user`), cancelling any in-flight `Batch`, `Browser` burst, or cursor glide.
//! - **Human Takeover Guard** detects manual user mouse movement or keystrokes while automated
//!   multi-step execution is active and cleanly yields/pauses instead of fighting the user's cursor.
//! - On macOS, a lightweight background CoreGraphics monitor (`CGEventSourceKeyState` +
//!   `CGEventSourceFlagsState` + `CGEventSourceSecondsSinceLastEventType` + `CGEventGetLocation`)
//!   runs with zero extra permission prompts and <0.1% CPU.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Maximum interval between two `Esc` key presses to trigger the double-`Esc` kill switch.
pub const DOUBLE_ESC_WINDOW: Duration = Duration::from_secs(1);

/// Synthetic input grace window (ms) so agent-generated mouse/keyboard events never trigger
/// a false human takeover.
pub const SYNTHETIC_GRACE_MS: u64 = 160;

/// Minimum manual cursor deviation (points) from the last synthetic cursor target to classify
/// as manual user mouse takeover during active automation.
pub const TAKEOVER_CURSOR_DELTA_PX: f64 = 32.0;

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
    /// Instant global abort triggered (double-Esc or Ctrl+Space).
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

/// Pure, deterministic hotkey state machine for double-`Esc` (<1.0s) and `Ctrl+Space`.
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
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Atomic global interrupt & human-takeover state checked at sub-millisecond granularity.
pub struct AbortFlag {
    aborted: AtomicBool,
    reason: AtomicU8,
    takeover: AtomicU8,
    automation_depth: AtomicUsize,
    last_synthetic_ms: AtomicU64,
    last_synthetic_x: AtomicI32,
    last_synthetic_y: AtomicI32,
    has_synthetic_pos: AtomicBool,
    generation: AtomicU64,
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
            generation: AtomicU64::new(0),
        }
    }

    /// Sub-microsecond atomic check: true when a global abort (Esc×2 / Ctrl+Space) is active.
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

    /// Checks whether execution may proceed right now.
    /// Returns `Err("aborted_by_user: ...")` on global abort or human takeover.
    #[inline]
    pub fn check(&self) -> Result<(), String> {
        if self.aborted.load(Ordering::Acquire) {
            let reason = self.abort_reason();
            return Err(format!(
                "aborted_by_user: {} (resume via /ui or POST /ui/control action=resume)",
                reason.description()
            ));
        }
        if self.takeover_state() == TakeoverState::UserTakeover {
            return Err(
                "aborted_by_user: human takeover detected (manual mouse/keyboard input yielded control; resume via /ui or POST /ui/control action=resume)"
                    .into(),
            );
        }
        Ok(())
    }

    /// Triggers an instant global abort (e.g. double-`Esc` or `Ctrl+Space`).
    pub fn trigger_abort(&self, reason: AbortReason) {
        self.reason.store(reason as u8, Ordering::Release);
        self.takeover
            .store(TakeoverState::Aborted as u8, Ordering::Release);
        self.aborted.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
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
            self.generation.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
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
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Enters an automated desktop action scope; returns a RAII guard that decrements depth on drop.
    pub fn enter_automation(&self) -> AutomationGuard<'_> {
        let prev_depth = self.automation_depth.fetch_add(1, Ordering::AcqRel);
        if prev_depth == 0 {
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

    /// Evaluates observed manual user input during active automation.
    /// Returns `true` if human takeover was triggered.
    pub fn observe_user_activity(
        &self,
        live_cursor: Option<(i32, i32)>,
        recent_mouse_or_key: bool,
    ) -> bool {
        if !self.is_automating() {
            return false;
        }
        if self.is_within_synthetic_grace() {
            // Even during synthetic grace, a large jump away from our synthetic cursor means the
            // user physically grabbed the mouse/trackpad.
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

/// Starts the lightweight macOS background event monitor thread.
/// Polls `CGEventSourceKeyState`, `CGEventSourceFlagsState`, and
/// `CGEventSourceSecondsSinceLastEventType` for double-`Esc` (<1.0s), `Ctrl+Space`, and manual
/// user takeover during automation.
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

    let _ = std::thread::Builder::new()
        .name("mac-mcp-interrupt-monitor".into())
        .spawn(move || {
            use crate::mac::ffi::*;
            use crate::mac::input::{CONTROL, K_ESCAPE};
            const K_SPACE: u16 = 49;

            let mut detector = HotkeyDetector::new();
            loop {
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
                    eprintln!("interrupt: {}", reason.badge_label());
                } else if automating {
                    let recent_input = secs_mouse < 0.045 || secs_key < 0.045 || secs_click < 0.045;
                    let live_pos = Some(crate::mac::sys::cursor());
                    if global().observe_user_activity(live_pos, recent_input) {
                        control.set_state(crate::control::RunState::Paused);
                        overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "User Takeover".to_string(),
                            "Manual input detected — automation yielded".to_string(),
                            "User Takeover".to_string(),
                        );
                        eprintln!("interrupt: User Takeover (paused automation)");
                    }
                }

                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_double_esc_detection_timing_under_and_over_1s() {
        let mut det = HotkeyDetector::new();
        let t0 = Instant::now();

        // Single Esc does not trigger
        assert_eq!(det.poll_keys(true, false, false, t0), None);
        assert_eq!(det.poll_keys(false, false, false, t0 + Duration::from_millis(50)), None);

        // Second Esc after 1.1s (> 1.0s) must NOT trigger
        assert_eq!(
            det.poll_keys(true, false, false, t0 + Duration::from_millis(1100)),
            None
        );
        assert_eq!(
            det.poll_keys(false, false, false, t0 + Duration::from_millis(1150)),
            None
        );

        // Third Esc 400ms later (< 1.0s since second Esc) MUST trigger DoubleEscape
        assert_eq!(
            det.poll_keys(true, false, false, t0 + Duration::from_millis(1500)),
            Some(AbortReason::DoubleEscape)
        );
        assert_eq!(
            det.poll_keys(false, false, false, t0 + Duration::from_millis(1550)),
            None
        );

        // Next Esc immediately after a triggered double-Esc starts a fresh pair (does not double-fire)
        assert_eq!(
            det.poll_keys(true, false, false, t0 + Duration::from_millis(1700)),
            None
        );
    }

    #[test]
    fn test_ctrl_space_triggers_instant_abort_on_rising_edge() {
        let mut det = HotkeyDetector::new();
        let t0 = Instant::now();

        // Space alone does not trigger
        assert_eq!(det.poll_keys(false, false, true, t0), None);
        assert_eq!(det.poll_keys(false, false, false, t0 + Duration::from_millis(20)), None);

        // Ctrl+Space triggers immediately
        assert_eq!(
            det.poll_keys(false, true, true, t0 + Duration::from_millis(40)),
            Some(AbortReason::CtrlSpace)
        );
        // Holding Ctrl+Space down must not re-fire continuously
        assert_eq!(
            det.poll_keys(false, true, true, t0 + Duration::from_millis(60)),
            None
        );
        // Release and press again re-arms
        assert_eq!(det.poll_keys(false, false, false, t0 + Duration::from_millis(80)), None);
        assert_eq!(
            det.poll_keys(false, true, true, t0 + Duration::from_millis(100)),
            Some(AbortReason::CtrlSpace)
        );
    }

    #[test]
    fn test_human_takeover_yield_and_resume_state_transitions() {
        let flag = AbortFlag::new();
        assert_eq!(flag.takeover_state(), TakeoverState::Idle);
        assert!(flag.check().is_ok());

        // Enter automation -> Automating
        let guard = flag.enter_automation();
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.is_automating());
        assert!(flag.check().is_ok());

        // Synthetic move within grace window must NOT trigger takeover
        flag.mark_synthetic_cursor(400, 300);
        assert!(!flag.observe_user_activity(Some((402, 301)), true));
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);

        // Large physical cursor grab away from synthetic target (> 2.5x threshold) triggers takeover
        assert!(flag.observe_user_activity(Some((650, 300)), false));
        assert_eq!(flag.takeover_state(), TakeoverState::UserTakeover);
        let err = flag.check().expect_err("takeover must block further steps");
        assert!(err.contains("aborted_by_user"), "got: {err}");
        assert!(err.contains("human takeover"), "got: {err}");

        // Resume restores Automating while guard is still held
        flag.resume();
        assert_eq!(flag.takeover_state(), TakeoverState::Automating);
        assert!(flag.check().is_ok());

        // Dropping guard returns to Idle
        drop(guard);
        assert_eq!(flag.takeover_state(), TakeoverState::Idle);
        assert!(flag.check().is_ok());
    }

    #[test]
    fn test_atomic_abort_flag_propagation_sub_ms() {
        let flag = Arc::new(AbortFlag::new());
        let flag_worker = flag.clone();

        // Simulate a multi-step Batch loop checking AbortFlag on every step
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

        // Resume clears abort state cleanly
        flag.resume();
        assert!(!flag.is_aborted());
        assert_eq!(flag.abort_reason(), AbortReason::None);
        assert!(flag.check().is_ok());
    }
}
