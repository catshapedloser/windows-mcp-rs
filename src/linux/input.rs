//! Linux HID input foundation (X11 `xdotool` / Wayland `ydotool` / `wtype`) with synthetic
//! event tracking (`0x574D_4350`) and sub-ms interrupt checks.

use std::process::Command;

pub const SYNTHETIC_TAG: i64 = crate::interrupt::SYNTHETIC_EVENT_TAG;

fn has_bin(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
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
    if super::display_server() == "wayland" && has_bin("ydotool") {
        run_cmd("ydotool", &["mousemove", "--absolute", "-x", &xs, "-y", &ys])
    } else if has_bin("xdotool") {
        run_cmd("xdotool", &["mousemove", "--sync", &xs, &ys])
    } else {
        Err("Linux input requires xdotool (X11) or ydotool (Wayland)".into())
    }
}

pub fn click(x: i32, y: i32, button: &str, clicks: u32) -> Result<(), String> {
    move_to(x, y)?;
    let btn = match button {
        "right" => "3",
        "middle" => "2",
        _ => "1",
    };
    let rep = clicks.max(1).to_string();
    if has_bin("xdotool") {
        run_cmd("xdotool", &["click", "--repeat", &rep, btn])
    } else if has_bin("ydotool") {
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
    if super::display_server() == "wayland" && has_bin("wtype") {
        run_cmd("wtype", &[text])
    } else if has_bin("xdotool") {
        run_cmd("xdotool", &["type", "--delay", "2", "--", text])
    } else if has_bin("ydotool") {
        run_cmd("ydotool", &["type", text])
    } else {
        Err("Linux typing requires xdotool (X11), wtype, or ydotool (Wayland)".into())
    }
}

pub fn shortcut(keys: &[String]) -> Result<(), String> {
    let combo = keys.join("+");
    if has_bin("xdotool") {
        run_cmd("xdotool", &["key", "--clearmodifiers", &combo])
    } else {
        Err(format!("Linux shortcut '{combo}' requires xdotool (X11)"))
    }
}

pub fn scroll(direction: &str, amount: i32) -> Result<(), String> {
    let btn = match direction {
        "up" => "4",
        "down" => "5",
        "left" => "6",
        "right" => "7",
        _ => "5",
    };
    let rep = amount.unsigned_abs().max(1).to_string();
    if has_bin("xdotool") {
        run_cmd("xdotool", &["click", "--repeat", &rep, btn])
    } else {
        Err("Linux scroll requires xdotool (X11)".into())
    }
}
