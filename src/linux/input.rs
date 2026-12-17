//! Linux HID input foundation (X11 `xdotool` / Wayland `ydotool` / `wtype`) with cached
//! binary resolution, synthetic event tracking (`0x574D_4350`), and sub-ms interrupt checks.

use std::process::Command;
use std::sync::OnceLock;

pub const SYNTHETIC_TAG: i64 = crate::interrupt::SYNTHETIC_EVENT_TAG;

fn probe_bin(name: &str) -> bool {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(meta) = std::fs::metadata(&cand) {
                        if (meta.permissions().mode() & 0o111) != 0 {
                            return true;
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    return true;
                }
            }
        }
    }
    false
}

fn has_xdotool() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| probe_bin("xdotool"))
}

fn has_ydotool() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| probe_bin("ydotool"))
}

fn has_wtype() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| probe_bin("wtype"))
}

fn run_cmd(bin: &str, args: &[&str]) -> Result<(), String> {
    crate::interrupt::check_interrupt()?;
    crate::interrupt::global().mark_synthetic_input();
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("{bin} failed to start: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{bin} exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

pub fn move_to(x: i32, y: i32) -> Result<(), String> {
    crate::interrupt::global().mark_synthetic_cursor(x, y);
    let xs = x.to_string();
    let ys = y.to_string();
    if super::display_server() == "wayland" && has_ydotool() {
        run_cmd("ydotool", &["mousemove", "--absolute", "-x", &xs, "-y", &ys])
    } else if has_xdotool() {
        run_cmd("xdotool", &["mousemove", &xs, &ys])
    } else {
        Err("Linux input requires xdotool (X11) or ydotool (Wayland)".into())
    }
}

fn current_cursor_pos() -> Option<(i32, i32)> {
    if has_xdotool() {
        let out = Command::new("xdotool").args(["getmouselocation", "--shell"]).output().ok()?;
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            let mut x = None;
            let mut y = None;
            for line in txt.lines() {
                if let Some(v) = line.strip_prefix("X=") { x = v.trim().parse::<i32>().ok(); }
                if let Some(v) = line.strip_prefix("Y=") { y = v.trim().parse::<i32>().ok(); }
            }
            if let (Some(cx), Some(cy)) = (x, y) {
                return Some((cx, cy));
            }
        }
    }
    None
}

fn proc_comm_for_pid(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
}

fn parse_hyprland_active_stem(json_out: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json_out).ok()?;
    if let Some(pid) = v.get("pid").and_then(|p| p.as_u64()).filter(|&p| p > 0) {
        if let Some(comm) = proc_comm_for_pid(pid as u32) {
            return Some(comm);
        }
    }
    v.get("class")
        .or_else(|| v.get("initialClass"))
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_sway_focused_stem(v: &serde_json::Value) -> Option<String> {
    if v.get("focused").and_then(|b| b.as_bool()).unwrap_or(false) {
        if let Some(pid) = v.get("pid").and_then(|p| p.as_u64()).filter(|&p| p > 0) {
            if let Some(comm) = proc_comm_for_pid(pid as u32) {
                return Some(comm);
            }
        }
        if let Some(app) = v
            .get("app_id")
            .and_then(|s| s.as_str())
            .or_else(|| v.get("window_properties").and_then(|wp| wp.get("class")).and_then(|s| s.as_str()))
        {
            let t = app.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = v.get(key).and_then(|n| n.as_array()) {
            for child in arr {
                if let Some(hit) = parse_sway_focused_stem(child) {
                    return Some(hit);
                }
            }
        }
    }
    None
}

/// `[W25-02]` 200ms cached foreground process stem supporting Hyprland (`hyprctl`),
/// Sway (`swaymsg`), and X11 (`xdotool`), sharing `crate::linux::run_cmd_with_timeout`.
/// `[W29-02]` / `[W31-01]` Detects KDE Plasma 5/6 sessions via `KDE_FULL_SESSION` OR `XDG_CURRENT_DESKTOP` containing `KDE`.
pub fn is_kde_session_env(kde_full_session: Option<&str>, xdg_current_desktop: Option<&str>) -> bool {
    if kde_full_session.map(|v| !v.trim().is_empty()).unwrap_or(false) {
        return true;
    }
    xdg_current_desktop
        .map(|v| v.to_ascii_lowercase().contains("kde"))
        .unwrap_or(false)
}

/// `[W27-02]` / `[W31-01]` Parses PID output from KDE Plasma Wayland `kdotool getactivewindow getwindowpid`.
pub(crate) fn parse_kdotool_pid(output: &str) -> Option<u32> {
    output
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&pid| pid > 0)
}

fn active_window_process_stem() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<(Instant, Option<String>)>> = OnceLock::new();
    let mu = CACHE.get_or_init(|| Mutex::new((Instant::now() - Duration::from_secs(10), None)));
    if let Ok(g) = mu.lock() {
        if g.0.elapsed() < Duration::from_millis(200) {
            return g.1.clone();
        }
    }
    let mut stem = None;
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").map(|v| !v.trim().is_empty()).unwrap_or(false) {
        stem = super::run_cmd_with_timeout("hyprctl", &["activewindow", "-j"], 150)
            .and_then(|out| parse_hyprland_active_stem(&out));
    }
    if stem.is_none() && std::env::var("SWAYSOCK").map(|v| !v.trim().is_empty()).unwrap_or(false) {
        stem = super::run_cmd_with_timeout("swaymsg", &["-t", "get_tree"], 150)
            .and_then(|out| serde_json::from_str::<serde_json::Value>(&out).ok())
            .and_then(|v| parse_sway_focused_stem(&v));
    }
    if stem.is_none()
        && is_kde_session_env(
            std::env::var("KDE_FULL_SESSION").ok().as_deref(),
            std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        )
    {
        stem = super::run_cmd_with_timeout("kdotool", &["getactivewindow", "getwindowpid"], 150)
            .and_then(|out| parse_kdotool_pid(&out))
            .and_then(proc_comm_for_pid);
    }
    if stem.is_none() && has_xdotool() {
        stem = super::run_cmd_with_timeout("xdotool", &["getactivewindow", "getwindowpid"], 150)
            .and_then(|pid_s| pid_s.trim().parse::<u32>().ok())
            .and_then(proc_comm_for_pid);
    }
    if let Ok(mut g) = mu.lock() {
        *g = (Instant::now(), stem.clone());
    }
    stem
}

/// `[W19-02]` / `[W21-02]` Smooth mouse glide on Linux honoring global/per-app `mouse_speed_multiplier`.
pub fn smooth_move(from: (i32, i32), to: (i32, i32), duration_s: f64, app: Option<&str>) -> Result<(), String> {
    let mult = crate::control::global_mouse_speed_for_app(app);
    let (eff_dur, steps_u) = crate::control::scale_mouse_move_timing(duration_s, mult);
    if eff_dur <= 0.0 || from == to {
        return move_to(to.0, to.1);
    }
    let steps = (steps_u as i32).clamp(1, 200);
    let step_ms = ((eff_dur * 1000.0) / steps as f64).round().max(1.0) as u64;
    for i in 1..=steps {
        crate::interrupt::check_interrupt()?;
        move_to(
            from.0 + (to.0 - from.0) * i / steps,
            from.1 + (to.1 - from.1) * i / steps,
        )?;
        std::thread::sleep(std::time::Duration::from_millis(step_ms));
    }
    move_to(to.0, to.1)
}

pub fn click(x: i32, y: i32, button: &str, clicks: u32) -> Result<(), String> {
    let app = active_window_process_stem();
    let mult = crate::control::global_mouse_speed_for_app(app.as_deref());
    let (eff_dur, _) = crate::control::scale_mouse_move_timing(0.14, mult);
    if eff_dur <= 0.0 {
        move_to(x, y)?;
    } else {
        let from = current_cursor_pos().unwrap_or((x, y));
        smooth_move(from, (x, y), 0.14, app.as_deref())?;
    }
    let btn = match button {
        "right" => "3",
        "middle" => "2",
        _ => "1",
    };
    let rep = clicks.max(1).to_string();
    if super::display_server() == "wayland" && has_ydotool() {
        let code = match button {
            "right" => "0xC1",
            "middle" => "0xC2",
            _ => "0xC0",
        };
        for _ in 0..clicks.max(1) {
            run_cmd("ydotool", &["click", code])?;
        }
        Ok(())
    } else if has_xdotool() {
        run_cmd("xdotool", &["click", "--repeat", &rep, btn])
    } else if has_ydotool() {
        let code = match button {
            "right" => "0xC1",
            "middle" => "0xC2",
            _ => "0xC0",
        };
        for _ in 0..clicks.max(1) {
            run_cmd("ydotool", &["click", code])?;
        }
        Ok(())
    } else {
        Err("Linux click requires xdotool (X11) or ydotool (Wayland)".into())
    }
}

pub fn type_text(text: &str) -> Result<(), String> {
    if super::display_server() == "wayland" && has_wtype() {
        run_cmd("wtype", &["--", text])
    } else if has_xdotool() {
        run_cmd("xdotool", &["type", "--delay", "2", "--", text])
    } else if has_ydotool() {
        run_cmd("ydotool", &["type", "--", text])
    } else {
        Err("Linux typing requires xdotool (X11), wtype, or ydotool (Wayland)".into())
    }
}

pub fn shortcut(keys: &[String]) -> Result<(), String> {
    let combo = keys.join("+");
    if super::display_server() == "wayland" && has_wtype() {
        let mut args: Vec<String> = Vec::new();
        for (idx, k) in keys.iter().enumerate() {
            if idx + 1 < keys.len() {
                args.push("-M".into());
                args.push(k.to_ascii_lowercase());
            } else {
                args.push("-k".into());
                args.push(k.to_ascii_lowercase());
            }
        }
        for k in keys.iter().take(keys.len().saturating_sub(1)).rev() {
            args.push("-m".into());
            args.push(k.to_ascii_lowercase());
        }
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        return run_cmd("wtype", &refs);
    }
    if has_xdotool() {
        run_cmd("xdotool", &["key", "--clearmodifiers", "--", &combo])
    } else {
        Err(format!("Linux shortcut '{combo}' requires xdotool (X11) or wtype (Wayland)"))
    }
}

/// Click a place to type in, and give its window a moment to take the focus.
pub fn click_to_type(x: i32, y: i32) -> Result<(), String> {
    click(x, y, "left", 1)?;
    std::thread::sleep(std::time::Duration::from_millis(60));
    Ok(())
}

/// One whole turn at the keyboard in the front window. Call it from a blocking
/// task: it pauses as a person does. `front` is asked before every step.
pub fn compose(clear: bool, text: &str, enter: bool, front: impl Fn() -> Result<(), String>) -> Result<(), String> {
    let key = |keys: &[&str]| shortcut(&keys.iter().map(|k| k.to_string()).collect::<Vec<_>>());
    if clear {
        front()?;
        key(&["ctrl", "a"])?;
    }
    if !text.is_empty() {
        front()?;
        type_text(text)?;
    } else if clear {
        front()?;
        key(&["BackSpace"])?;
    }
    if enter {
        // A file or address box ignores Enter until it has read the text.
        std::thread::sleep(std::time::Duration::from_millis(150));
        front()?;
        key(&["Return"])?;
    }
    Ok(())
}


pub fn scroll(direction: &str, amount: i32) -> Result<(), String> {
    let rep_n = amount.unsigned_abs().max(1);
    if super::display_server() == "wayland" && has_ydotool() {
        let (axis, step) = match direction {
            "up" => ("-y", rep_n as i32),
            "down" => ("-y", -(rep_n as i32)),
            "left" => ("-x", -(rep_n as i32)),
            "right" => ("-x", rep_n as i32),
            _ => ("-y", -(rep_n as i32)),
        };
        let step_s = step.to_string();
        return run_cmd("ydotool", &["mousemove", "--wheel", "--", axis, &step_s]);
    }
    let btn = match direction {
        "up" => "4",
        "down" => "5",
        "left" => "6",
        "right" => "7",
        _ => "5",
    };
    let rep = rep_n.to_string();
    if has_xdotool() {
        run_cmd("xdotool", &["click", "--repeat", &rep, btn])
    } else {
        Err("Linux scroll requires xdotool (X11) or ydotool (Wayland)".into())
    }
}

#[cfg(test)]
mod w27_kde_wayland_tests {
    use super::*;

    #[test]
    fn test_w27_parse_kdotool_pid_kde_wayland() {
        assert_eq!(parse_kdotool_pid("12345\n"), Some(12345));
        assert_eq!(parse_kdotool_pid("warning: foo\n4242\n"), Some(4242));
        assert_eq!(parse_kdotool_pid("0\n"), None);
        assert_eq!(parse_kdotool_pid("not-a-pid"), None);
    }
}

#[cfg(test)]
mod w31_linux_input_tests {
    use super::*;

    #[test]
    fn test_w31_is_kde_session_env_and_parse_kdotool_pid() {
        assert!(is_kde_session_env(Some("true"), None));
        assert!(is_kde_session_env(None, Some("KDE")));
        assert!(is_kde_session_env(None, Some("plasma:KDE")));
        assert!(!is_kde_session_env(None, Some("ubuntu:GNOME")));
        assert!(!is_kde_session_env(None, None));
        assert!(!is_kde_session_env(Some("   "), Some("Hyprland")));
        assert_eq!(parse_kdotool_pid("12345\n"), Some(12345));
        assert_eq!(parse_kdotool_pid("0\n"), None);
    }
}
