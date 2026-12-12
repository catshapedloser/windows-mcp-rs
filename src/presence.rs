//! User presence detection, background-first smart mode switching, and per-target work queue.
//! Ensures agents never disturb the user while they actively use the computer:
//! - Reads real OS HID idle seconds + frontmost app (zero-permission `ioreg` + `lsappinfo` on macOS)
//! - Detects busy/call/fullscreen apps (Zoom, Teams, FaceTime, Meet, Keynote, PowerPoint, games)
//! - `decide_mode`: background-first by default; defers foreground actions when user is busy
//! - `TargetLocks`: per-window/per-tab async mutex queue so concurrent calls never fight over one target

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use std::sync::atomic::{AtomicBool, Ordering};
use serde::Serialize;

static QUIET_MODE: AtomicBool = AtomicBool::new(false);

pub fn set_quiet_mode(on: bool) { QUIET_MODE.store(on, Ordering::Relaxed); }
pub fn is_quiet_mode() -> bool { QUIET_MODE.load(Ordering::Relaxed) }

#[derive(Clone, Debug, Serialize)]
pub struct UserPresence {
    pub idle_secs: u64,
    pub active_app: String,
    pub in_busy_app: bool,
    pub user_busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeDecision {
    Background(String),
    Foreground(String),
    UserBusy(String),
}

static PRESENCE_CACHE: OnceLock<Mutex<(Instant, UserPresence)>> = OnceLock::new();
static TARGET_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();

fn is_busy_app_name(app: &str) -> bool {
    let l = app.to_ascii_lowercase();
    [
        "zoom", "teams", "facetime", "meet", "webex", "keynote", "powerpoint",
        "obs", "roblox", "steam", "valorant", "minecraft", "cyberpunk",
    ]
    .iter()
    .any(|k| l.contains(k))
}

/// Samples OS-level user presence (cached for 2s so repeated tool headers cost <0.05ms).
pub fn sample_presence() -> UserPresence {
    let cache = PRESENCE_CACHE.get_or_init(|| {
        Mutex::new((
            Instant::now() - Duration::from_secs(10),
            UserPresence {
                idle_secs: 0,
                active_app: "unknown".into(),
                in_busy_app: false,
                user_busy: false,
            },
        ))
    });
    if let Ok(g) = cache.lock() {
        if g.0.elapsed() < Duration::from_secs(2) {
            return g.1.clone();
        }
    }
    let fresh = sample_presence_live();
    if let Ok(mut g) = cache.lock() {
        *g = (Instant::now(), fresh.clone());
    }
    fresh
}

#[cfg(not(windows))]
fn sample_presence_live() -> UserPresence {
    // 1. HIDIdleTime in nanoseconds via ioreg (zero permissions needed, ~5ms)
    let idle_secs = std::process::Command::new("ioreg")
        .args(["-c", "IOHIDSystem"])
        .output()
        .ok()
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            for line in s.lines() {
                if line.contains("HIDIdleTime") {
                    if let Some(val) = line.split('=').nth(1) {
                        if let Ok(ns) = val.trim().parse::<u64>() {
                            return Some(ns / 1_000_000_000);
                        }
                    }
                }
            }
            None
        })
        .unwrap_or(60);

    // 2. Frontmost app name via lsappinfo (zero permissions needed, ~4ms)
    let active_app = std::process::Command::new("lsappinfo")
        .arg("front")
        .output()
        .ok()
        .and_then(|o| {
            let asn = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if asn.is_empty() {
                return None;
            }
            let info = std::process::Command::new("lsappinfo")
                .args(["info", "-only", "name", &asn])
                .output()
                .ok()?;
            let txt = String::from_utf8_lossy(&info.stdout);
            txt.split('"').nth(3).map(|s| s.to_string())
        })
        .unwrap_or_else(|| "unknown".into());

    let in_busy_app = is_busy_app_name(&active_app);
    let user_busy = idle_secs < 5 || in_busy_app;
    UserPresence {
        idle_secs,
        active_app,
        in_busy_app,
        user_busy,
    }
}

#[cfg(windows)]
fn sample_presence_live() -> UserPresence {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};

    let idle_secs = unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii).as_bool() {
            let now = GetTickCount();
            (now.wrapping_sub(lii.dwTime) / 1000) as u64
        } else {
            60
        }
    };
    let active_app = unsafe {
        let hwnd = GetForegroundWindow();
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n > 0 {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            "unknown".into()
        }
    };
    let in_busy_app = is_busy_app_name(&active_app);
    let user_busy = idle_secs < 5 || in_busy_app;
    UserPresence {
        idle_secs,
        active_app,
        in_busy_app,
        user_busy,
    }
}

/// Decides background vs foreground for a tool call.
/// Simultaneous-first: NEVER pauses or stops work just because the user is actively working;
/// only defers when explicit Quiet Mode is toggled on in /ui.
pub fn decide_mode(requested: &str, supports_background: bool, simulated_busy: bool) -> ModeDecision {
    if is_quiet_mode() && !supports_background && requested != "force_foreground" {
        return ModeDecision::UserBusy("Quiet Mode is active (foreground actions deferred; use background tools or disable Quiet Mode in /ui)".into());
    }
    let req = requested.trim().to_ascii_lowercase();
    if req == "force_foreground" {
        return ModeDecision::Foreground("explicit force_foreground requested".into());
    }
    if req == "background" || (req != "foreground" && supports_background) {
        return ModeDecision::Background("simultaneous background execution (zero desktop disturbance)".into());
    }
    let p = sample_presence();
    if simulated_busy || p.user_busy {
        return ModeDecision::Background(format!(
            "simultaneous background execution while user works (idle={}s, active_app='{}')",
            if simulated_busy { 0 } else { p.idle_secs },
            p.active_app
        ));
    }
    ModeDecision::Foreground(format!(
        "foreground allowed (user idle {}s, active_app='{}')",
        p.idle_secs, p.active_app
    ))
}

/// Acquires a per-target async lock so concurrent agent steps never collide on the same window/tab.
pub async fn lock_target(target_key: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let locks = TARGET_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mutex = {
        let mut map = locks.lock().unwrap();
        if map.len() > 128 {
            map.retain(|_, v| Arc::strong_count(v) > 1);
        }
        map.entry(target_key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    mutex.lock_owned().await
}

pub fn presence_header() -> String {
    let p = sample_presence();
    format!(
        "[Presence: user_idle={}s | active_app={} | busy={}]",
        p.idle_secs, p.active_app, p.user_busy
    )
}
