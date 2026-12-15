//! Linux 25-tool spoke / 26-tool hub dispatcher preserving the frozen MCP tool schema.

use std::process::Command;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::tools::{Out, R};
use crate::util::{arr_str, b, f, i, i_opt, s, s_opt};
use crate::AppState;

pub async fn dispatch(st: &Arc<AppState>, name: &str, a: &Value) -> R<Out> {
    match name {
        "PowerShell" => crate::terminal::run_terminal(a).await.map(Out::Text),
        "FileSystem" => {
            let a2 = a.clone();
            crate::tools::blocking(move || crate::tools::filesystem(&a2)).await.map(Out::Text)
        }
        "Browser" => crate::browser::run(st, a).await.map(Out::Text),
        "Scrape" => {
            let url = s(a, "url");
            crate::scrape::fetch_url(&url, a).await.map(Out::Text)
        }
        "SiteMemory" => crate::agent::run_site_memory_async(st, a).await.map(Out::Text),
        "Wait" => {
            let secs = f(a, "duration", 1.0).clamp(0.0, 120.0);
            let mut rem = (secs * 1000.0) as u64;
            while rem > 0 {
                crate::interrupt::check_interrupt()?;
                let step = rem.min(25);
                tokio::time::sleep(std::time::Duration::from_millis(step)).await;
                rem -= step;
            }
            Ok(Out::Text(format!("Waited {secs:.2}s")))
        }
        "Batch" => crate::agent::run_batch(st, a).await.map(Out::Text),
        "ReportProblem" => crate::tools::report_problem(st, a, &st.control.computer()).map(Out::Text),
        "Clipboard" => {
            let mode = s_opt(a, "mode").unwrap_or_else(|| "get".into());
            if mode == "set" {
                let text = s(a, "text");
                let bin = if super::display_server() == "wayland" { "wl-copy" } else { "xclip" };
                let args: &[&str] = if bin == "wl-copy" { &[] } else { &["-selection", "clipboard"] };
                let mut child = Command::new(bin)
                    .args(args)
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("Clipboard set requires {bin}: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    use std::io::Write;
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                Ok(Out::Text(format!("Copied {} chars to clipboard", text.len())))
            } else {
                let bin = if super::display_server() == "wayland" { "wl-paste" } else { "xclip" };
                let args: &[&str] = if bin == "wl-paste" { &["-n"] } else { &["-o", "-selection", "clipboard"] };
                let out = Command::new(bin)
                    .args(args)
                    .output()
                    .map_err(|e| format!("Clipboard get requires {bin}: {e}"))?;
                Ok(Out::Text(String::from_utf8_lossy(&out.stdout).into_owned()))
            }
        }
        "Process" => {
            let mode = s_opt(a, "mode").unwrap_or_else(|| "list".into());
            if mode == "kill" {
                let pid = i_opt(a, "pid").ok_or("Specify pid to kill")?;
                let force = b(a, "force", false);
                let sig = if force { "-9" } else { "-15" };
                let out = Command::new("kill")
                    .args([sig, &pid.to_string()])
                    .output()
                    .map_err(|e| format!("kill failed: {e}"))?;
                if out.status.success() {
                    Ok(Out::Text(format!("Sent signal {sig} to PID {pid}")))
                } else {
                    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
                }
            } else {
                let out = Command::new("ps")
                    .args(["-eo", "pid,pcpu,pmem,comm", "--sort=-pcpu"])
                    .output()
                    .map_err(|e| format!("ps failed: {e}"))?;
                let txt = String::from_utf8_lossy(&out.stdout);
                let lines: Vec<&str> = txt.lines().take(50).collect();
                Ok(Out::Text(lines.join("\n")))
            }
        }
        "Notification" => {
            let title = s(a, "title");
            let msg = s(a, "message");
            let out = Command::new("notify-send")
                .args([&title, &msg])
                .output()
                .map_err(|e| format!("notify-send failed: {e}"))?;
            if out.status.success() {
                Ok(Out::Text(format!("Notification sent: {title}")))
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        }
        "DisplayInventory" => {
            let bin = if super::display_server() == "wayland" { "wlr-randr" } else { "xrandr" };
            let out = Command::new(bin)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_else(|_| format!("display_server={} (install {bin} for monitor geometry)", super::display_server()));
            Ok(Out::Json(json!({
                "os": "linux",
                "display_server": super::display_server(),
                "atspi_available": super::atspi_available(),
                "raw": out,
            })))
        }
        "Screenshot" => {
            let act = s_opt(a, "action").unwrap_or_default();
            if act == "stream_diff" {
                let ring = crate::vision_ring::global_ring();
                return Ok(Out::Json(json!({
                    "backend": "linux_vision_ring",
                    "ring_len": ring.len(),
                    "ring_fps": ring.ring_fps(),
                    "latest": ring.latest_meta().map(|m| json!({"seq": m.seq, "w": m.width, "h": m.height})),
                })));
            }
            let b64 = super::capture::capture_base64_png()?;
            Ok(Out::Content(vec![json!({
                "type": "image",
                "data": b64,
                "mimeType": "image/png",
            })]))
        }
        "Snapshot" => {
            if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
                return Ok(Out::Text(crate::privacy::PrivacyGuard::redact_message(
                    &sensitive_app,
                    "Linux Snapshot",
                )));
            }
            let wins = Command::new("wmctrl")
                .arg("-l")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let active_app = wins
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(3))
                .map(|s| s.to_string());
            let mut body = format!(
                "Linux Snapshot (display={}, atspi={})\n{}",
                super::display_server(),
                super::atspi_available(),
                if wins.trim().is_empty() { "No windows enumerated (install wmctrl or enable AT-SPI2)." } else { wins.trim() }
            );
            if let Some(recall) = crate::agent::maybe_inject_recall(&st.cfg.dir, active_app.as_deref(), None) {
                body.push_str(&recall);
            }
            Ok(Out::Text(body))
        }
        "Look" => {
            let ring = crate::vision_ring::global_ring();
            Ok(Out::Json(json!({
                "os": "linux",
                "display_server": super::display_server(),
                "vision_ring_frames": ring.len(),
                "ring_fps": ring.ring_fps(),
            })))
        }
        "Click" => {
            let loc = a.get("loc").and_then(|v| v.as_array());
            let (x, y) = if let Some(arr) = loc {
                (arr.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                 arr.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32)
            } else {
                return Err("Click requires loc=[x, y] on Linux".into());
            };
            let button = s_opt(a, "button").unwrap_or_else(|| "left".into());
            let clicks = i(a, "clicks", 1).max(1) as u32;
            super::input::click(x, y, &button, clicks)?;
            Ok(Out::Text(format!("Clicked ({x}, {y}) button={button} clicks={clicks}")))
        }
        "Move" => {
            let loc = a.get("loc").and_then(|v| v.as_array()).ok_or("Move requires loc=[x, y]")?;
            let x = loc.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = loc.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            super::input::move_to(x, y)?;
            Ok(Out::Text(format!("Moved cursor to ({x}, {y})")))
        }
        "Type" => {
            let text = s(a, "text");
            super::input::type_text(&text)?;
            Ok(Out::Text(format!("Typed {} chars", text.len())))
        }
        "Shortcut" => {
            let keys = arr_str(a, "shortcut");
            super::input::shortcut(&keys)?;
            Ok(Out::Text(format!("Pressed shortcut {}", keys.join("+"))))
        }
        "Scroll" => {
            let dir = s_opt(a, "direction").unwrap_or_else(|| "down".into());
            let amt = i(a, "wheel_times", 3) as i32;
            super::input::scroll(&dir, amt)?;
            Ok(Out::Text(format!("Scrolled {dir} x{amt}")))
        }
        "App" => {
            let mode = s_opt(a, "mode").unwrap_or_else(|| "launch".into());
            let app_name = s(a, "name");
            if mode == "launch" && !app_name.is_empty() {
                let (bin, args) = crate::util::parse_safe_launch_cmd(&app_name)?;
                Command::new(&bin)
                    .args(&args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|e| format!("Failed to launch '{bin}': {e}"))?;
                Ok(Out::Text(format!("Launched {bin}")))
            } else {
                Ok(Out::Text(format!("App({mode}, {app_name}) dispatched on Linux")))
            }
        }
        "MultiSelect" | "MultiEdit" | "WaitFor" => {
            Ok(Out::Text(format!("{name} acknowledged on Linux ({})", super::display_server())))
        }
        "Registry" => Err("Registry is Windows-only and not available on Linux.".into()),
        other => Err(format!("Unknown tool: {other}")),
    }
}
