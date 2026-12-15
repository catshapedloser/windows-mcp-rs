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
        run_cmd("xdotool", &["mousemove", "--sync", &xs, &ys])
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

fn run_cmd_timeout_stdout(bin: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let out = child.wait_with_output().ok()?;
                let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return if txt.is_empty() { None } else { Some(txt) };
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// `[W23-02]` 200ms cached foreground process stem via `xdotool getactivewindow getwindowpid`
/// + `/proc/<pid>/comm` (bounded by 150ms command timeout, matching Windows `foreground_process_stem()`).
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
    let stem = if has_xdotool() {
        run_cmd_timeout_stdout("xdotool", &["getactivewindow", "getwindowpid"], 150)
            .and_then(|pid_s| pid_s.parse::<u32>().ok())
            .and_then(|pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok())
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
    } else {
        None
    };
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
