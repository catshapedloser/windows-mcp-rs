//! Linux compile-ready desktop automation backend (`src/linux/`).
//!
//! Preserves the exact frozen 25-tool spoke / 26-tool hub MCP schema on Linux (`x86_64-unknown-linux-gnu`
//! and `aarch64-unknown-linux-gnu`) with:
//! - Warm shell pool (`PowerShell` -> bash/sh), `FileSystem`, `Browser` (Chrome CDP), `Scrape`,
//!   `SiteMemory`, `Batch`, `Wait`, `ReportProblem`, `Clipboard`, `Process`, `Notification`,
//!   `DisplayInventory`
//! - `VisionRing` + SIMD frame diff (`native/diff_simd.cpp`) in `capture.rs`
//! - X11 (`xdotool`) / Wayland (`ydotool`/`wtype`) / `uinput` HID input foundation in `input.rs`
//! - AT-SPI2 / window-list accessibility foundation in `tools.rs`

use std::time::{Instant, Duration};

pub mod capture;
pub mod x11;
pub mod input;
pub mod overlay;
pub mod tools;
pub mod worker;

/// Detects the active Linux display server (`"wayland"`, `"x11"`, or `"headless"`).
pub fn display_server() -> &'static str {
    if std::env::var("WAYLAND_DISPLAY").map(|v| !v.is_empty()).unwrap_or(false) {
        "wayland"
    } else if std::env::var("DISPLAY").map(|v| !v.is_empty()).unwrap_or(false) {
        "x11"
    } else {
        "headless"
    }
}

/// Returns true if an AT-SPI2 accessibility bus address or session bus is present.
pub fn atspi_available() -> bool {
    std::env::var("AT_SPI_BUS_ADDRESS").map(|v| !v.is_empty()).unwrap_or(false)
        || std::env::var("DBUS_SESSION_BUS_ADDRESS").map(|v| !v.is_empty()).unwrap_or(false)
}

/// `[W18-02]` Pure parser for `xprop -root _NET_ACTIVE_WINDOW` output.
pub fn parse_xprop_active_wid(out: &str) -> Option<String> {
    let wid = out
        .split_whitespace()
        .rev()
        .find(|tok| tok.starts_with("0x"))?
        .trim_end_matches(',');
    if wid == "0x0" || wid.is_empty() {
        None
    } else {
        Some(wid.to_string())
    }
}

/// `[W18-02]` Pure parser for `xprop -id <wid> _NET_WM_PID` output.
pub fn parse_xprop_pid(out: &str) -> Option<i32> {
    out.split('=')
        .nth(1)?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|&pid| pid > 0)
}

/// `[W18-02]` Pure parser for Wayland `hyprctl activewindow -j` JSON output.
pub fn parse_hyprctl_activewindow_pid(json_str: &str) -> Option<i32> {
    let v: serde_json::Value = serde_json::from_str(json_str).ok()?;
    v.get("pid")
        .and_then(|p| p.as_i64())
        .map(|p| p as i32)
        .filter(|&pid| pid > 0)
}

/// `[W18-02]` Pure parser for Wayland `swaymsg -t get_tree` JSON output (finds focused node PID).
pub fn parse_swaymsg_tree_pid(json_str: &str) -> Option<i32> {
    fn find_focused(v: &serde_json::Value) -> Option<i32> {
        if v.get("focused").and_then(|b| b.as_bool()) == Some(true) {
            if let Some(pid) = v.get("pid").and_then(|p| p.as_i64()).map(|p| p as i32).filter(|&p| p > 0) {
                return Some(pid);
            }
        }
        for key in ["nodes", "floating_nodes"] {
            if let Some(arr) = v.get(key).and_then(|a| a.as_array()) {
                for child in arr {
                    if let Some(pid) = find_focused(child) {
                        return Some(pid);
                    }
                }
            }
        }
        None
    }
    let v: serde_json::Value = serde_json::from_str(json_str).ok()?;
    find_focused(&v)
}

/// `[W20-02]` Parses a plain integer PID from `kdotool getactivewindow getwindowpid` or `xdotool`.
pub(crate) fn parse_plain_pid_output(raw: &str) -> Option<i32> {
    raw.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&p| p > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaylandProbe {
    Hyprland,
    Sway,
    Kde,
    Xdotool,
}

/// `[W22-02]` Pure compositor probe selector gated by session environment variables so
/// `front_pid_uncached()` never spawns irrelevant compositor binaries on every cache miss.
pub(crate) fn select_wayland_probes(
    hyprland_sig: Option<&str>,
    swaysock: Option<&str>,
    kde_full_session: Option<&str>,
    xdg_current_desktop: Option<&str>,
    display: Option<&str>,
) -> Vec<WaylandProbe> {
    let mut probes = Vec::with_capacity(4);
    if hyprland_sig.map(|s| !s.trim().is_empty()).unwrap_or(false) {
        probes.push(WaylandProbe::Hyprland);
    }
    if swaysock.map(|s| !s.trim().is_empty()).unwrap_or(false) {
        probes.push(WaylandProbe::Sway);
    }
    let is_kde = kde_full_session.map(|s| !s.trim().is_empty()).unwrap_or(false)
        || xdg_current_desktop
            .map(|s| s.to_ascii_uppercase().contains("KDE"))
            .unwrap_or(false);
    if is_kde {
        probes.push(WaylandProbe::Kde);
    }
    if display.map(|s| !s.trim().is_empty()).unwrap_or(false) {
        probes.push(WaylandProbe::Xdotool);
    }
    probes
}

/// `[W22-02]` Runs an external command with a hard wall-clock timeout (`timeout_ms`), killing and
/// reaping the child process if it stalls so `PrivacyGuard` / undo checks can never hang.
pub(crate) fn run_cmd_with_timeout(prog: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    const MAX_CAPTURE_BYTES: usize = 512 * 1024;
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // `[W24-01]` Drain stdout concurrently on a bounded reader thread BEFORE `try_wait()`
    // so outputs > 64 KB (e.g. `swaymsg -t get_tree`) never deadlock on Linux pipe buffers.
    let reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut captured = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if captured.len() < MAX_CAPTURE_BYTES {
                            let take = n.min(MAX_CAPTURE_BYTES - captured.len());
                            captured.extend_from_slice(&buf[..take]);
                        }
                    }
                    Err(_) => break,
                }
            }
            captured
        })
    });
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(10));
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let bytes = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    if !ok {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn front_pid_uncached() -> Option<i32> {
    const PROBE_TIMEOUT_MS: u64 = 150;
    let try_wayland = || -> Option<i32> {
        let hypr = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok();
        let sway = std::env::var("SWAYSOCK").ok();
        let kde = std::env::var("KDE_FULL_SESSION").ok();
        let xdg = std::env::var("XDG_CURRENT_DESKTOP").ok();
        let disp = std::env::var("DISPLAY").ok();
        let probes = select_wayland_probes(
            hypr.as_deref(),
            sway.as_deref(),
            kde.as_deref(),
            xdg.as_deref(),
            disp.as_deref(),
        );
        for probe in probes {
            match probe {
                WaylandProbe::Hyprland => {
                    if let Some(stdout) = run_cmd_with_timeout("hyprctl", &["activewindow", "-j"], PROBE_TIMEOUT_MS) {
                        if let Some(pid) = parse_hyprctl_activewindow_pid(&stdout) {
                            return Some(pid);
                        }
                    }
                }
                WaylandProbe::Sway => {
                    if let Some(stdout) = run_cmd_with_timeout("swaymsg", &["-t", "get_tree"], PROBE_TIMEOUT_MS) {
                        if let Some(pid) = parse_swaymsg_tree_pid(&stdout) {
                            return Some(pid);
                        }
                    }
                }
                WaylandProbe::Kde => {
                    if let Some(stdout) = run_cmd_with_timeout("kdotool", &["getactivewindow", "getwindowpid"], PROBE_TIMEOUT_MS) {
                        if let Some(pid) = parse_plain_pid_output(&stdout) {
                            return Some(pid);
                        }
                    }
                }
                WaylandProbe::Xdotool => {
                    if let Some(stdout) = run_cmd_with_timeout("xdotool", &["getactivewindow", "getwindowpid"], PROBE_TIMEOUT_MS) {
                        if let Some(pid) = parse_plain_pid_output(&stdout) {
                            return Some(pid);
                        }
                    }
                }
            }
        }
        None
    };

    let try_x11 = || -> Option<i32> {
        let active = std::process::Command::new("xprop")
            .args(["-root", "_NET_ACTIVE_WINDOW"])
            .output()
            .ok()?;
        if !active.status.success() {
            return None;
        }
        let wid = parse_xprop_active_wid(&String::from_utf8_lossy(&active.stdout))?;
        let pid_out = std::process::Command::new("xprop")
            .args(["-id", &wid, "_NET_WM_PID"])
            .output()
            .ok()?;
        if !pid_out.status.success() {
            return None;
        }
        parse_xprop_pid(&String::from_utf8_lossy(&pid_out.stdout))
    };

    if display_server() == "wayland" {
        try_wayland().or_else(try_x11)
    } else {
        try_x11().or_else(try_wayland)
    }
}

/// `[W16-01]` / `[W18-02]` Returns the PID of the currently focused Linux window with a 100ms
/// cache (avoiding subprocess storms on rapid voice partials) and Wayland (`hyprctl`/`swaymsg`) + X11 (`xprop`) support.
pub fn front_pid() -> Option<i32> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<Option<(Instant, Option<i32>)>>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = lock.lock() {
        if let Some((ts, pid)) = *g {
            if ts.elapsed() < Duration::from_millis(100) {
                return pid;
            }
        }
    }
    let fresh = front_pid_uncached();
    if let Ok(mut g) = lock.lock() {
        *g = Some((Instant::now(), fresh));
    }
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w18_02_linux_front_pid_parsers() {
        assert_eq!(
            parse_xprop_active_wid("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x3a00007"),
            Some("0x3a00007".to_string())
        );
        assert_eq!(parse_xprop_active_wid("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x0"), None);
        assert_eq!(parse_xprop_pid("_NET_WM_PID(CARDINAL) = 12345"), Some(12345));
        assert_eq!(parse_hyprctl_activewindow_pid(r#"{"address":"0x1","pid":12345,"class":"kitty"}"#), Some(12345));
        assert_eq!(
            parse_swaymsg_tree_pid(r#"{"nodes":[{"focused":false,"nodes":[{"focused":true,"pid":6789}]}]}"#),
            Some(6789)
        );
    }


    #[test]
    fn test_w20_02_linux_kdotool_and_xdotool_pid_parser() {
        assert_eq!(parse_plain_pid_output("12345\n"), Some(12345));
        assert_eq!(parse_plain_pid_output("  9876 \n"), Some(9876));
        assert_eq!(parse_plain_pid_output("0\n"), None);
        assert_eq!(parse_plain_pid_output("not-a-pid"), None);
        assert_eq!(parse_plain_pid_output(""), None);
    }

    #[test]
    fn test_w22_02_select_wayland_probes_and_run_cmd_with_timeout() {
        let p_hypr = select_wayland_probes(Some("sig123"), None, None, Some("Hyprland"), None);
        assert_eq!(p_hypr, vec![WaylandProbe::Hyprland]);

        let p_kde = select_wayland_probes(None, None, Some("true"), Some("KDE"), Some(":0"));
        assert_eq!(p_kde, vec![WaylandProbe::Kde, WaylandProbe::Xdotool]);

        let p_none = select_wayland_probes(None, None, None, None, None);
        assert!(p_none.is_empty());

        let t0 = Instant::now();
        let res = run_cmd_with_timeout("sleep", &["5"], 60);
        assert!(res.is_none(), "hung command must be killed on timeout");
        assert!(t0.elapsed() < Duration::from_secs(2), "timeout kill must return promptly");
    }
}
