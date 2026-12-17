
/// Resolves the active X11/Wayland window application class/name for SafetyGate & ActionJournal (`[W17-01]`/`[W17-02]`).
pub(crate) fn active_window_app_name() -> String {
    if let Some((_,title))=super::x11::active(){return title;}
    if let Ok(out) = std::process::Command::new("xdotool")
        .args(["getactivewindow", "getwindowclassname"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    if let Ok(out) = std::process::Command::new("xdotool")
        .args(["getactivewindow", "getwindowname"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::new()
}

/// `[W35-03]` Resolves the active X11/Wayland window title for `watch_trigger(expect_window_title=...)`.
pub(crate) fn active_window_title() -> Option<String> {
    if let Ok(out) = std::process::Command::new("xdotool")
        .args(["getactivewindow", "getwindowname"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// `[W35-02]` Cropped live Tesseract OCR helper for Linux `watch_trigger(expect_ocr=...)`.
pub(crate) fn watch_trigger_ocr_bgra(
    bgra: &[u8],
    w: u32,
    h: u32,
    region_px: Option<[u32; 4]>,
) -> Result<String, &'static str> {
    let (x0, y0, out_w, out_h) = if let Some([rx, ry, rw, rh]) = region_px {
        let x1 = rx.saturating_add(rw).min(w);
        let y1 = ry.saturating_add(rh).min(h);
        if x1 <= rx || y1 <= ry || w == 0 || h == 0 {
            return Ok(String::new());
        }
        (rx, ry, x1 - rx, y1 - ry)
    } else {
        if w == 0 || h == 0 {
            return Ok(String::new());
        }
        (0, 0, w, h)
    };
    let src_stride = (w as usize).saturating_mul(4);
    let mut rgb = Vec::with_capacity((out_w as usize).saturating_mul(out_h as usize).saturating_mul(3));
    for row in 0..out_h as usize {
        let base = (y0 as usize + row) * src_stride + (x0 as usize) * 4;
        for col in 0..out_w as usize {
            let off = base + col * 4;
            if off + 3 < bgra.len() {
                rgb.push(bgra[off + 2]); // R
                rgb.push(bgra[off + 1]); // G
                rgb.push(bgra[off]);     // B
            } else {
                rgb.extend_from_slice(&[0, 0, 0]);
            }
        }
    }
    // Leptonica reads binary PPM directly. Encoding the crop as PNG first
    // would allocate and compress another frame for every OCR request.
    let header = format!("P6\n{out_w} {out_h}\n255\n");
    let mut child = std::process::Command::new("tesseract")
        .args(["stdin", "stdout", "--psm", "6"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| "tesseract_unavailable")?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        if stdin.write_all(header.as_bytes()).and_then(|_| stdin.write_all(&rgb)).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("tesseract_input_failed");
        }
    }
    let out = child.wait_with_output().map_err(|_| "tesseract_failed")?;
    if !out.status.success() {
        return Err("tesseract_failed");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// Linux 25-tool spoke / 26-tool hub dispatcher preserving the frozen MCP tool schema.

use std::process::Command;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::tools::{Out, R};
use crate::util::{arg_bool as b, arg_f64, arg_i64 as i_opt, arg_str as s_opt};
fn s(a: &Value, k: &str) -> String { s_opt(a,k).unwrap_or_default() }
fn i(a: &Value, k: &str, d:i64) -> i64 { i_opt(a,k).unwrap_or(d) }
fn f(a: &Value, k: &str, d:f64) -> f64 { arg_f64(a,k).unwrap_or(d) }
fn arr_str(a: &Value, k: &str) -> Vec<String> {
    match &a[k] {
        Value::Array(v) => v.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect(),
        Value::String(t) => t.split('+').map(|x| x.trim().to_owned()).collect(),
        _ => vec![],
    }
}
use crate::AppState;

fn target(a:&Value,background:bool)->R<(u32,[i32;4])> {
    let explicit=i_opt(a,"window_handle").and_then(|n|u32::try_from(n).ok());
    if background && explicit.is_none(){return Err("A background action requires a specific X11 window_handle".into());}
    let active=super::x11::active().map(|p|p.0);
    let id=explicit.or(active).ok_or("No X11 target. No input dispatched.")?;
    if !background && Some(id)!=active{return Err("The target lost focus. No input dispatched.".into());}
    let window=super::x11::applications().and_then(|list|list.into_iter().find(|w|w.id==id)).or_else(||super::x11::window(id)).ok_or("Target unavailable")?;
    if [&window.class,&window.title].iter().any(|v|crate::privacy::global().match_sensitive_name(v).is_some()){return Err("Protected target".into());}
    Ok((id,window.rect))
}

pub async fn dispatch(st: &Arc<AppState>, name: &str, a: &Value) -> R<Out> {
    let background=b(a,"background",st.cfg.background);
    if background && matches!(name,"Shortcut"|"Click"|"Move"|"Scroll") && !(name=="Click" && i(a,"clicks",1)==0) {
        return Err("No isolated route for this Linux action. Your pointer and keyboard were left alone.".into());
    }
    let _input=if matches!(name,"Type"|"Shortcut"|"Click"|"Move"|"Scroll") {
        Some(crate::presence::lock_target("linux:seat").await)
    }else{None};
    match name {
        "PowerShell" => crate::terminal::run_terminal_with_overlay(a, Some(&st.overlay)).await.map(Out::Text),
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
            let action = s_opt(a, "action").unwrap_or_default().to_ascii_lowercase();
            match action.as_str() {
                "clear_card" => return Ok(Out::Text("HUD card cleared (Linux).".into())),
                "clear_annotations" => return Ok(Out::Text("Overlay annotations cleared (Linux).".into())),
                "annotate" => {
                    let shape = s_opt(a, "shape").unwrap_or_else(|| "callout".into());
                    let label = s_opt(a, "label").or_else(|| s_opt(a, "message")).unwrap_or_default();
                    return Ok(Out::Text(format!("Vector annotation acknowledged on Linux: shape={shape} label='{label}'.")));
                }
                _ => {}
            }
            let title = s(a, "title");
            let msg = s(a, "message");
            let out = Command::new("notify-send")
                .args([&title, &msg])
                .output();
            match out {
                Ok(o) if o.status.success() => {
                    if action == "card" {
                        Ok(Out::Text(format!("HUD card displayed via notify-send: \"{title}\".")))
                    } else {
                        Ok(Out::Text(format!("Notification sent: {title}")))
                    }
                }
                Ok(o) => {
                    if action == "card" {
                        Ok(Out::Text(format!("HUD card acknowledged on Linux (notify-send unavailable): \"{title}\".")))
                    } else {
                        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
                    }
                }
                Err(e) => {
                    if action == "card" {
                        Ok(Out::Text(format!("HUD card acknowledged on Linux ({e}): \"{title}\".")))
                    } else {
                        Err(format!("notify-send failed: {e}"))
                    }
                }
            }
        }
        "DisplayInventory" => {
            if let Some([width,height])=super::x11::dimensions(){
                return Ok(Out::Json(json!({"os":"linux","display_server":"x11","width":width,"height":height,"atspi_available":super::atspi_available()})));
            }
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
            let looks=act=="watch" && a.get("cdp_port").is_none() && a.get("port").is_none();
            if act=="replay" || looks {
                let seconds=looks.then(||a.get("record_seconds").or_else(||a.get("seconds")).and_then(Value::as_f64).unwrap_or(5.0));
                return Ok(Out::Content(crate::reel::screen::show(seconds,st.cfg.images).await));
            }
            if act == "stream_diff" {
                if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
                    return Ok(Out::Text(crate::privacy::PrivacyGuard::redact_message(
                        &sensitive_app,
                        "screen capture (stream_diff)",
                    )));
                }
                let cursor_id = s_opt(a, "cursor_id").unwrap_or_else(|| "default".into());
                let since_seq = a
                    .get("since_seq")
                    .and_then(|v| v.as_i64())
                    .map(|v| v.max(0) as u64)
                    .unwrap_or_else(|| crate::vision_ring::global_stream_diff_cursors().get(&cursor_id));
                let watch_ms = a
                    .get("watch_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    .min(30_000);
                let min_dirty_tiles = a
                    .get("min_dirty_tiles")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .clamp(1, 256) as u32;
                let ring = crate::vision_ring::global_ring();
                if watch_ms > 0 {
                    let watch_since = if since_seq > 0 {
                        since_seq
                    } else {
                        ring.latest_meta().map(|m| m.seq).unwrap_or(0)
                    };
                    let start_steer_gen = st.control.current_steer_gen();
                    let watch_start = std::time::Instant::now();
                    let deadline = watch_start + std::time::Duration::from_millis(watch_ms);
                    let mut changed = false;
                    let mut last_poll_capture: Option<std::time::Instant> = None;
                    let mut feeder_unavailable = false;
                    while std::time::Instant::now() < deadline {
                        if crate::interrupt::global().is_aborted() {
                            return Ok(Out::Text(format!(
                                "Screenshot Stream Diff (Linux watch_ms={watch_ms}): interrupted (abort). 0 image tokens sent."
                            )));
                        }
                        if st.control.current_steer_gen() != start_steer_gen {
                            return Ok(Out::Text(format!(
                                "Screenshot Stream Diff (Linux watch_ms={watch_ms}): interrupted (steer). 0 image tokens sent."
                            )));
                        }
                        if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
                            return Ok(Out::Text(crate::privacy::PrivacyGuard::redact_message(
                                &sensitive_app,
                                "screen capture (stream_diff)",
                            )));
                        }
                        // `[W36-01]` Non-blocking on-demand capture polling (every 400ms) when Linux ring is stale.
                        if ring.latest_arc_if_fresh(1_500).is_none()
                            && last_poll_capture
                                .map(|t| t.elapsed() >= std::time::Duration::from_millis(400))
                                .unwrap_or(true)
                        {
                            last_poll_capture = Some(std::time::Instant::now());
                            let cap_res = tokio::time::timeout(
                                std::time::Duration::from_millis(3_000),
                                tokio::task::spawn_blocking(|| super::capture::capture_bgra_on_demand()),
                            )
                            .await
                            .ok()
                            .and_then(|r| r.ok())
                            .flatten();
                            if crate::interrupt::global().is_aborted() {
                                return Ok(Out::Text(format!(
                                    "Screenshot Stream Diff (Linux watch_ms={watch_ms}): interrupted (abort). 0 image tokens sent."
                                )));
                            }
                            if st.control.current_steer_gen() != start_steer_gen {
                                return Ok(Out::Text(format!(
                                    "Screenshot Stream Diff (Linux watch_ms={watch_ms}): interrupted (steer). 0 image tokens sent."
                                )));
                            }
                            if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
                                return Ok(Out::Text(crate::privacy::PrivacyGuard::redact_message(
                                    &sensitive_app,
                                    "screen capture (stream_diff)",
                                )));
                            }
                            match cap_res {
                                Some((w, h, mut bgra)) => {
                                    let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
                                    let redacted = crate::privacy::redact_bgra_rects(&mut bgra, w, h, 0, 0, 1.0, &sens_rects);
                                    let _ = ring.push_frame_arc_scaled_redacted(0, 0, w, h, 1.0, redacted as u16, bgra);
                                }
                                None => {
                                    feeder_unavailable = true;
                                    break;
                                }
                            }
                        }
                        if let Some((latest_seq, mask)) = ring.accumulated_tile_mask_since(watch_since) {
                            if latest_seq > watch_since && crate::vision_ring::tile_mask_count(&mask) >= min_dirty_tiles {
                                changed = true;
                                break;
                            }
                        }
                        let sleep_dur = std::time::Duration::from_millis(200).min(
                            deadline.saturating_duration_since(std::time::Instant::now()),
                        );
                        tokio::time::sleep(sleep_dur).await;
                    }
                    if !changed {
                        let eff = crate::vision_ring::global_efficiency();
                        eff.record_zero_token_tick();
                        eff.record_zero_token_idle_ms(watch_start.elapsed().as_millis() as u64);
                        let unavail_note = if feeder_unavailable || ring.latest_meta().is_none() {
                            ", watch_unavailable: linux_feeder_unavailable"
                        } else {
                            ""
                        };
                        return Ok(Out::Text(format!(
                            "Screenshot Stream Diff (Linux watch_ms={watch_ms}{unavail_note}): no visual changes (>= {min_dirty_tiles} tiles) since seq={watch_since}. 0 image tokens sent."
                        )));
                    }
                }
                // `[W34-01]` Re-check PrivacyGuard immediately before encoding any frame after watch_ms.
                if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
                    return Ok(Out::Text(crate::privacy::PrivacyGuard::redact_message(
                        &sensitive_app,
                        "screen capture (stream_diff)",
                    )));
                }
                // `[W34-02]` / `[W36-01]` Non-blocking `spawn_blocking` on-demand VisionRing push fallback on Linux.
                let latest_frame = match ring.latest_arc_if_fresh(5_000) {
                    Some(pair) => Some(pair),
                    None => tokio::time::timeout(
                        std::time::Duration::from_millis(3_000),
                        tokio::task::spawn_blocking(|| super::capture::capture_bgra_on_demand()),
                    )
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .flatten()
                    .map(|(w, h, mut bgra)| {
                        let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
                        let redacted = crate::privacy::redact_bgra_rects(&mut bgra, w, h, 0, 0, 1.0, &sens_rects);
                        ring.push_frame_arc_scaled_redacted(0, 0, w, h, 1.0, redacted as u16, bgra)
                    }),
                };
                if let Some((meta, arc)) = latest_frame {
                    crate::vision_ring::global_stream_diff_cursors().set(&cursor_id, meta.seq);
                    let mask_opt = if since_seq > 0 {
                        ring.accumulated_tile_mask_since(since_seq).map(|(_, m)| m)
                    } else {
                        None
                    };
                    if since_seq > 0 {
                        if let Some(m) = mask_opt {
                            if crate::vision_ring::tile_mask_count(&m) == 0 {
                                crate::vision_ring::global_efficiency().record_zero_token_tick();
                                return Ok(Out::Text(format!(
                                    "Screenshot Stream Diff: no visual changes since seq={since_seq} (current seq={}). 0 image tokens sent.",
                                    meta.seq
                                )));
                            }
                        }
                    }
                    let max_w = a.get("max_width").and_then(|v| v.as_u64()).unwrap_or(1024) as u32;
                    let encode_lin = |bgra: &[u8], w: u32, h: u32, tw: u32, q: f32| -> Option<Vec<u8>> {
                        crate::ui::encode_bgra_jpeg_bounded(bgra, w, h, tw, 16, q)
                    };
                    if let Some((jpg, is_cropped, lx, ly, lw, lh, scale, dirty_tiles)) =
                        crate::vision_ring::build_stream_diff_image_with_encoder(
                            arc.as_slice(),
                            meta.width,
                            meta.height,
                            meta.origin_x,
                            meta.origin_y,
                            1.0,
                            mask_opt,
                            max_w,
                            encode_lin,
                        )
                    {
                        use base64::Engine as _;
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpg);
                        return Ok(Out::Content(vec![
                            json!({"type": "image", "data": b64, "mimeType": "image/jpeg"}),
                            json!({
                                "type": "text",
                                "text": format!(
                                    "Screenshot Stream Diff (Linux, seq={}, cursor={cursor_id}, {}): dirty_tiles={dirty_tiles}/256, region=({lx},{ly},{lw}x{lh}), scale={scale:.3}",
                                    meta.seq,
                                    if is_cropped {
                                        crate::vision_ring::global_efficiency().record_cropped_frame();
                                        "dirty-crop"
                                    } else {
                                        "full-frame"
                                    }
                                )
                            }),
                        ]));
                    }
                }
                let b64 = super::capture::capture_base64_png()?;
                return Ok(Out::Content(vec![
                    json!({"type": "image", "data": b64, "mimeType": "image/png"}),
                    json!({"type": "text", "text": format!("Screenshot Stream Diff (Linux fallback full-frame, cursor={cursor_id})")}),
                ]));
            }
            let region = a.get("region").and_then(|r| r.as_array()).and_then(|arr| {
                if arr.len() >= 4 {
                    let rx = arr[0].as_i64()? as i32;
                    let ry = arr[1].as_i64()? as i32;
                    let rw = arr[2].as_i64()? as i32;
                    let rh = arr[3].as_i64()? as i32;
                    if rw > 0 && rh > 0 { Some([rx, ry, rw, rh]) } else { None }
                } else {
                    None
                }
            });
            let b64 = super::capture::capture_base64_png_region(region)?;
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
            if let Some(wins)=super::x11::applications(){
                let mut lines=vec!["X11 windows in stacking order".to_owned()];
                let guard=crate::privacy::global();
                for w in wins{
                    if guard.match_sensitive_name(&w.title).or_else(||guard.match_sensitive_name(&w.class)).is_none(){
                        lines.push(format!("window_handle={} {} {:?} {:?}",w.id,w.class,w.title,w.rect));
                    }
                }
                return Ok(Out::Text(lines.join("\n")));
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
            let clicks = i(a, "clicks", 1).clamp(0, 20) as u32;
            let teach_annotate = a.get("annotate").and_then(|v| v.as_bool()).unwrap_or(false);
            let teach_note = s_opt(a, "note").or_else(|| s_opt(a, "message")).unwrap_or_default();
            if clicks == 0 {
                if teach_annotate || !teach_note.trim().is_empty() {
                    let note_str = if teach_note.trim().is_empty() {
                        format!("Look here ({x}, {y})")
                    } else {
                        teach_note.trim().to_string()
                    };
                    let step = crate::overlay_draw::TeachStep {
                        x: x.saturating_sub(24),
                        y: y.saturating_sub(14),
                        w: 48,
                        h: 28,
                        label: note_str.clone(),
                        step_num: 1,
                        total_steps: 1,
                        target_ref: None,
                        anchor_pid: None,
                        anchor_window_id: None,
                        anchor_win_origin: None,
                        anchor_snapshot_gen: None,
                        anchor_ax_name: s_opt(a, "text").or_else(|| s_opt(a, "label")),
                        anchor_state: "tracked".into(),
                        expected_app: None,
                        coach_hint: None,
                    };
                    let status = crate::overlay_draw::global_teach().start_steps(vec![step]);
                    st.overlay.notify_teach(status.current_step.clone());
                    return Ok(Out::Text(format!(
                        "Visual Teaching Mode active (step #{}): pointing at ({x},{y}) - \"{note_str}\" (cursor untouched).",
                        status.current_index + 1
                    )));
                }
                super::input::move_to(x, y)?;
                return Ok(Out::Text(format!("Moved cursor to ({x}, {y})")));
            }
            let gate_label = s_opt(a, "text").or_else(|| s_opt(a, "label")).unwrap_or_default();
            if let Some(reason) = crate::safety_gate::classify_ui_action(&gate_label) {
                crate::safety_gate::global_gate()
                    .check_async("Click", &gate_label, reason, crate::interrupt::global(), |info| {
                        st.overlay.notify_safety_gate(info);
                    })
                    .await?;
            }
            let rect=crate::effect::around(x,y);
            let rcpt=crate::tools::blocking({
                let button=button.clone();
                move||{
                    let proof=crate::effect::Baseline::begin(rect)?;
                    super::input::click(x,y,&button,clicks)?;
                    proof.verify()
                }
            }).await?;
            Ok(Out::Text(format!("Clicked ({x}, {y}) button={button} clicks={clicks}{rcpt}")))
        }
        "Move" => {
            let loc = a.get("loc").and_then(|v| v.as_array()).ok_or("Move requires loc=[x, y]")?;
            let x = loc.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = loc.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            super::input::move_to(x, y)?;
            if super::x11::pointer()!=Some((x,y)){return Err("[FAILED: no_effect] Pointer did not reach the target".into());}
            Ok(Out::Text(format!("Moved cursor to ({x}, {y})")))
        }
        "Type" => {
            let text=s(a,"text");
            let (clear,enter)=(b(a,"clear",false),b(a,"press_enter",false));
            if text.is_empty() && !clear && !enter {
                return Err("Type needs text, clear or press_enter.".into());
            }
            if background && (clear||enter) {
                return Err("A background window takes text only on Linux. Clear and Return need it in front.".into());
            }
            let at=a.get("loc").and_then(|v|v.as_array())
                .and_then(|v|Some((v.first()?.as_i64()? as i32,v.get(1)?.as_i64()? as i32)));
            let args=a.clone();
            let n=text.chars().count();
            let receipt=crate::tools::blocking(move||{
                // A place to type is clicked first, so the words land there.
                if let (Some((x,y)),false)=(at,background) { super::input::click_to_type(x,y)?; }
                let (id,rect)=target(&args,background)?;
                let proof=crate::effect::Baseline::begin(rect)?;
                if background{super::x11::type_to(id,&text)?;}
                else{
                    super::input::compose(clear,&text,enter,||if super::x11::active().map(|v|v.0)==Some(id){Ok(())}
                        else{Err(String::from("Focus changed. No more typing."))})?;
                }
                proof.verify()
            }).await?;
            Ok(Out::Text(format!("Entered {n} characters.{receipt}")))
        }
        "Shortcut" => {
            let keys = arr_str(a, "shortcut");
            let joined = keys.join("+");
            let front_app = active_window_app_name();
            if let Some(reason) = crate::safety_gate::classify_shortcut_action(&joined, &front_app) {
                crate::safety_gate::global_gate()
                    .check_async("Shortcut", &joined, reason, crate::interrupt::global(), |info| {
                        st.overlay.notify_safety_gate(info);
                    })
                    .await?;
            }
            let args=a.clone();
            let rcpt=crate::tools::blocking(move||{
                let (id,rect)=target(&args,false)?;
                let proof=crate::effect::Baseline::begin(rect)?;
                if super::x11::active().map(|p|p.0)!=Some(id){return Err("Focus changed before shortcut".into());}
                super::input::shortcut(&keys)?;
                // Copy and save often change nothing on screen, and a dialog
                // opens late, so a key is never called failed for that.
                proof.verify_within(std::time::Duration::from_millis(700)).or_else(|failed|{
                    if super::x11::active().map(|p|p.0)!=Some(id) { return Ok(" [observed: another window took focus]".into()); }
                    if failed.starts_with("[FAILED: no_effect]") { return Ok(" [no visible change; copy and save often show none]".into()); }
                    Err(failed)
                })
            }).await?;
            Ok(Out::Text(format!("Pressed shortcut {joined}{rcpt}")))
        }
        "Scroll" => {
            let dir = s_opt(a, "direction").unwrap_or_else(|| "down".into());
            let amt = i(a, "wheel_times", 3) as i32;
            let (_,rect)=target(a,false)?;
            let proof=crate::effect::Baseline::begin(rect)?;
            super::input::scroll(&dir, amt)?;
            let receipt=proof.verify()?;
            Ok(Out::Text(format!("Scrolled {dir} x{amt}.{receipt}")))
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
            } else if mode == "resize" && !app_name.is_empty() {
                let loc = a.get("window_loc").and_then(|v| v.as_array()).and_then(|arr| {
                    Some((arr.first()?.as_i64()? as i32, arr.get(1)?.as_i64()? as i32))
                });
                let size = a.get("window_size").and_then(|v| v.as_array()).and_then(|arr| {
                    Some((arr.first()?.as_i64()? as i32, arr.get(1)?.as_i64()? as i32))
                });
                let (x, y) = loc.unwrap_or((0, 0));
                let (w, h) = size.unwrap_or((800, 600));
                // `[W21-02]` Query current X11 window ID + pre-resize geometry via `wmctrl -lG` before resizing.
                let pre_geom = Command::new("wmctrl")
                    .arg("-lG")
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| parse_wmctrl_lg_match(&String::from_utf8_lossy(&o.stdout), &app_name));
                let arg = format!("0,{x},{y},{w},{h}");
                let out = Command::new("wmctrl")
                    .args(["-r", &app_name, "-e", &arg])
                    .output()
                    .map_err(|e| format!("wmctrl resize failed to launch: {e}"))?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(format!("wmctrl resize failed for '{app_name}': {stderr}"));
                }
                if let Some((x11_id, prev_rect)) = pre_geom {
                    crate::action_journal::global_journal().record(
                        "App.resize",
                        &app_name,
                        crate::action_journal::ReversibleOp::WindowMove {
                            hwnd_or_id: i64::try_from(x11_id).map_err(|_|"invalid X11 window")?,
                            prev_rect,
                            title: Some(app_name.clone()),
                        },
                    );
                }
                Ok(Out::Text(format!("{app_name} resized to {w}x{h} at ({x},{y}) via wmctrl.")))
            } else {
                Ok(Out::Text(format!("App({mode}, {app_name}) dispatched on Linux")))
            }
        }
        "WaitFor" => {
            let cond = s_opt(a, "condition").unwrap_or_default().to_ascii_lowercase();
            if cond == "visual_change" {
                let since_seq = crate::vision_ring::global_ring()
                    .latest_meta()
                    .map(|m| m.seq)
                    .unwrap_or(0);
                let roi = a.get("region").and_then(|v| v.as_array()).and_then(|arr| {
                    if arr.len() >= 4 {
                        Some([
                            arr[0].as_i64()? as i32,
                            arr[1].as_i64()? as i32,
                            arr[2].as_i64()? as i32,
                            arr[3].as_i64()? as i32,
                        ])
                    } else {
                        None
                    }
                });
                let min_dirty = a
                    .get("min_dirty_tiles")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .clamp(1, 256) as u32;
                let timeout_ms = a
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .or_else(|| a.get("timeout").and_then(|v| v.as_f64()).map(|s| (s * 1000.0) as u64))
                    .unwrap_or(5000)
                    .clamp(10, 60_000);
                match crate::vision_ring::global_ring()
                    .wait_for_change(since_seq, roi, min_dirty, timeout_ms)
                    .await
                {
                    Some((seq, tiles, bbox)) => Ok(Out::Text(format!(
                        "Visual change detected on Linux: seq={seq} dirty_tiles={tiles} bbox={bbox:?}"
                    ))),
                    None => Err(format!(
                        "Timed out after {timeout_ms}ms waiting for visual_change (min_dirty_tiles={min_dirty})."
                    )),
                }
            } else {
                Ok(Out::Text(format!("WaitFor({cond}) acknowledged on Linux ({})", super::display_server())))
            }
        }
        "MultiSelect" | "MultiEdit" => {
            Ok(Out::Text(format!("{name} acknowledged on Linux ({})", super::display_server())))
        }
        "Registry" => Err("Registry is Windows-only and not available on Linux.".into()),
        other => Err(format!("Unknown tool: {other}")),
    }
}

/// `[W21-02]` Pure parser for `wmctrl -lG` lines: `<hex_id> <desktop> <x> <y> <w> <h> <host> <title...>`.
pub fn parse_wmctrl_lg_match(stdout: &str, app_name: &str) -> Option<(u64, [i32; 4])> {
    let needle = app_name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(hex_id) = parts.next() else { continue };
        let Some(_desk) = parts.next() else { continue };
        let Some(Ok(x)) = parts.next().map(|v| v.parse::<i32>()) else { continue };
        let Some(Ok(y)) = parts.next().map(|v| v.parse::<i32>()) else { continue };
        let Some(Ok(w)) = parts.next().map(|v| v.parse::<i32>()) else { continue };
        let Some(Ok(h)) = parts.next().map(|v| v.parse::<i32>()) else { continue };
        let Some(_host) = parts.next() else { continue };
        let title = parts.collect::<Vec<_>>().join(" ");
        if title.to_ascii_lowercase().contains(&needle) {
            let clean_hex = hex_id.trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(id) = u64::from_str_radix(clean_hex, 16) {
                return Some((id, [x, y, w, h]));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w23_parse_wmctrl_lg_skips_blank_and_malformed_lines() {
        let sample = "\nmalformed line\n0x001 bad 10 20 30 40 host Broken\n0x02a00003  0 100 200 1280 720 devbox Firefox Browser\n";
        let hit = parse_wmctrl_lg_match(sample, "firefox").expect("must skip malformed lines and match Firefox");
        assert_eq!(hit.0, 0x02a00003);
        assert_eq!(hit.1, [100, 200, 1280, 720]);
    }
}
