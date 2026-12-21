//! macOS tool implementations (same names and input schemas as the Windows build).

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};

use super::ax::{self, BgAct, El, Label, Node, Rect, Walk};
use super::input;
use super::sys::{self, Win};
use super::worker::Ctx;
use crate::tools::{blocking, filesystem, fmt_num, human, parse_list, Out, R};
use crate::util::*;
use crate::AppState;

fn overlay_for(st: &Arc<AppState>, a: &Value) -> crate::overlay::OverlayHandle {
    if arg_bool(a, "overlay", st.cfg.overlay) {
        st.overlay.clone()
    } else {
        crate::overlay::OverlayHandle::disabled()
    }
}

static LAST_TARGET_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Window names of the app this agent last acted in, as the element list writes them.
fn in_hand() -> Vec<String> {
    let pid = crate::client::last_pid(&LAST_TARGET_PID);
    sys::windows().iter().filter(|w| pid > 0 && w.pid == pid).map(|w| w.name().replace('"', "'")).collect()
}

#[inline]
fn record_last_target_pid(pid: i32) {
    if pid > 0 {
        crate::client::record_pid(&LAST_TARGET_PID,pid);
    }
}

pub async fn dispatch(st: &Arc<AppState>, name: &str, a: &Value) -> R<Out> {
    let mut tracer = crate::action_receipt::StageTracer::start(name);
    // Excel's temporary editor, popup and dialogs are process scoped. Keep an
    // entire gesture on one app while other app, DOM and file jobs keep moving.
    let _lane = if matches!(name, "Type"|"Click"|"Scroll"|"Move"|"Shortcut"|"MultiEdit"|"MultiSelect") {
        let target_pid=arg_i64(a,"label").and_then(|n|usize::try_from(n).ok())
            .and_then(|i|st.worker.labels_snapshot().get(i).and_then(|l|l.el.as_ref().map(El::pid)))
            .or_else(||arg_i64(a,"window_handle").and_then(|id|u32::try_from(id).ok()).and_then(sys::visible_window).map(|w|w.pid))
            .or_else(||parse_point(a.get("loc")).and_then(|(x,y)|ax::element_at(x,y).ok()).map(|e|e.pid()))
            .or_else(sys::front_pid).unwrap_or(0);
        let lock=crate::presence::lock_target(&format!("mac:pid:{target_pid}")).await;
        crate::interrupt::check_interrupt()?;
        Some(lock)
    } else {None};
    if matches!(
        name,
        "Snapshot" | "Screenshot" | "Click" | "Type" | "Scroll" | "Move" | "Shortcut" | "MultiSelect" | "MultiEdit" | "WaitFor"
    ) {
        crate::vision_ring::global_ring().touch_activity();
    }
    tracer.mark_queue();
    let a = a.clone();
    let max_w = st.cfg.max_image_width;
    let out = match name {
        "Snapshot" => {
            let t_snap0 = std::time::Instant::now();
            let mut o = SnapOpts::from(&a, max_w, true);
            if !st.cfg.images {
                o.text_only = o.use_vision;
                o.use_vision = false;
            }
            let full = arg_bool(&a, "full_values", false);
            let diff_mode = arg_bool(&a, "diff", false);
            let mut blocks = st
                .worker
                .run(move |c| {
                    crate::util::FULL_VALUES.sync_scope(full,||snapshot(c,&o))
                })
                .await?;
            if let Some(first) = blocks.first_mut() {
                if let Some(txt) = first.get("text").and_then(|v| v.as_str()).map(String::from) {
                    let app_hint = crate::agent::extract_focused_app_from_snapshot(&txt);
                    // A find leaves the diff base alone: the model never saw the rest.
                    // Only a plain full read is folded: a find, one window, a page or exact
                    // values were asked for by name, and a batch may check any line of it.
                    let narrow = full || arg_str(&a, "window_handle").is_some() || arg_bool(&a, "use_dom", false)
                        || crate::action_journal::ACTIVE_BATCH_ID.try_with(Option::is_some).unwrap_or(false);
                    let mut final_txt = match arg_str(&a, "find").filter(|f| !f.trim().is_empty()) {
                        Some(find) => crate::util::find_in_view(&txt, &find),
                        None if narrow => crate::client::update(st, &txt, diff_mode),
                        None => {
                            let seen = crate::util::fold_background(&txt, &in_hand());
                            if a["diff"] == "auto" {
                                crate::client::since_last_look(st, &seen)
                            } else {
                                crate::client::update(st, &seen, diff_mode)
                            }
                        }
                    };
                    if let Some(recall) = crate::agent::maybe_inject_recall(&st.cfg.dir, app_hint.as_deref(), None) {
                        final_txt.push_str(&recall);
                    }
                    first["text"] = json!(final_txt);
                }
            }
            let total_us = t_snap0.elapsed().as_micros() as u64;
            crate::vision_ring::global_efficiency().record_six_clock_us(total_us, 0, 0, 0, 0, total_us);
            Ok(Out::Content(blocks))
        }
        "Look" => {
            if let Some(act) = arg_str(&a, "action").filter(|x| matches!(x.as_str(), "analyze_frames" | "watch" | "record_start" | "record_stop" | "record_status" | "frames_list")) {
                return crate::frames::handle_frame_action(st, &act, &a).await.map(Out::Text);
            }
            // A model that can hear or watch is handed the file itself when it asks.
            if arg_str(&a, "engine").as_deref() == Some("native") {
                if let Some(file) = arg_str(&a, "file") {
                    return blocking(move || native_media(&file)).await.map(Out::Content);
                }
            }
            // A stretch of time is watched on the live stream, never answered with one still.
            let still = ["file", "url"].iter().any(|k| arg_str(&a, k).is_some());
            if let Some(secs) = a.get("record_seconds").and_then(Value::as_f64).filter(|s| *s > 0.0 && !still) {
                let window = a.get("window").filter(|v| !v.is_null()).map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string));
                let (told, frames) = crate::live_view::watch_for(window.as_deref(), secs).await?;
                let mut out = vec![json!({"type": "text", "text": told})];
                if let Some(picture) = frames.filter(|_| st.cfg.images) {
                    out.push(json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(picture), "mimeType": "image/jpeg"}));
                }
                return Ok(Out::Content(out));
            }
            super::look::run_look(st, &a).await.map(Out::Text)
        },
        "Browser" => crate::browser::run(st, &a).await.map(Out::Text),
        "Batch" => crate::agent::run_batch(st, &a).await.map(Out::Text),
        "SiteMemory" => crate::agent::run_site_memory_async(st, &a).await.map(Out::Text),
        "MediaProbe" => {
            if !st.cfg.media_probe {
                return Err("MediaProbe is disabled (set [rust] media_probe = true in config.toml)".into());
            }
            let shape = arg_str(&a, "shape").ok_or("shape is required")?;
            crate::media::probe(st, &shape).map(Out::Content)
        }
        "Screenshot" => {
            if arg_bool(&a, "pilot_marks", false) {
                crate::pilot::emit(json!({"phase":"peek"}));
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            if arg_str(&a, "action").as_deref() == Some("replay") {
                let id = crate::client::current().map(|c| c.id.clone()).unwrap_or_default();
                let (told, frames) = crate::live_view::replay(&id).await;
                let mut out = Vec::new();
                match frames.filter(|_| st.cfg.images) {
                    Some((picture, caption)) => {
                        out.push(json!({"type": "text", "text": format!("{} {caption}", told.unwrap_or_default())}));
                        out.push(json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(picture), "mimeType": "image/jpeg"}));
                    }
                    None => out.push(json!({"type": "text", "text": told.unwrap_or_else(crate::reel::account)})),
                }
                return Ok(Out::Content(out));
            }
            if let Some(act) = arg_str(&a, "action").filter(|x| matches!(x.as_str(), "record_start" | "record_stop" | "record_status" | "frames_list" | "analyze_frames" | "watch")) {
                return crate::frames::handle_frame_action(st, &act, &a).await.map(Out::Text);
            }
            if arg_str(&a, "action").as_deref() == Some("stream_diff") {
                let mw = max_w;
                let a2 = a.clone();
                let imgs = st.cfg.images;
                let ctrl_sd = st.control.clone();
                return blocking(move || screenshot_stream_diff(&a2, mw, imgs, Some(&ctrl_sd))).await.map(Out::Content);
            }
            let mut o = SnapOpts::from(&a, max_w, false);
            o.use_vision = true;
            o.use_ui_tree = false;
            o.use_dom = false;
            if !st.cfg.images {
                o.use_vision = false;
                o.use_ui_tree = true;
                o.text_only = true;
            }
            let overlay_ref = arg_str(&a, "overlay_ref");
            let mut blocks = st.worker.run(move |c| snapshot(c, &o)).await?;
            if let Some(ref_path) = overlay_ref {
                let note = blocking(move || -> R<String> {
                    let path = std::path::Path::new(&ref_path);
                    let aligned = if let Some((meta, frame)) =
                        crate::vision_ring::global_ring().latest_arc_if_fresh(2_000)
                    {
                        crate::pilot::artifact_assessor::compare_bgra_against_png_ref(
                            frame.as_slice(),
                            meta.width as usize,
                            meta.height as usize,
                            path,
                        )?
                    } else if let Some(win) = sys::front_pid()
                        .and_then(|pid| El::app(pid).el_attr("AXFocusedWindow"))
                        .and_then(|w| picture_of(&w))
                    {
                        crate::pilot::artifact_assessor::compare_bgra_against_png_ref(
                            win.bgra.as_slice(),
                            win.width,
                            win.height,
                            path,
                        )?
                    } else {
                        return Err("no live BGRA frame available for overlay_ref comparison".into());
                    };
                    Ok(format!(
                        "[overlay_ref_chamfer: score={:.3} mean_edge_dist_px={:.2} ref={ref_path}]",
                        aligned.score, aligned.mean_edge_dist_px
                    ))
                })
                .await;
                match note {
                    Ok(line) => blocks.push(json!({"type": "text", "text": line})),
                    Err(err) => blocks.push(json!({"type": "text", "text": format!("[overlay_ref_chamfer: error={err}]")})),
                }
            }
            Ok(Out::Content(blocks))
        }
        "DisplayInventory" => blocking(|| Ok(display_inventory())).await.map(Out::Json),
        "Click" => {
            let t0 = std::time::Instant::now();
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            let res = st.worker.run(move |c| { show_target(&a); click(c, &a, bg, &ov) }).await.map(Out::Text);
            let us = t0.elapsed().as_micros() as u64;
            crate::vision_ring::global_efficiency().record_six_clock_us(0, 0, us, 0, 0, us);
            res
        }
        "Type" => {
            let t0 = std::time::Instant::now();
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            let res = st.worker.run(move |c| { show_target(&a); type_tool(c, &a, bg, &ov) }).await.map(Out::Text);
            let us = t0.elapsed().as_micros() as u64;
            crate::vision_ring::global_efficiency().record_six_clock_us(0, 0, us, 0, 0, us);
            res
        }
        "Scroll" => {
            let t0 = std::time::Instant::now();
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            let res = st.worker.run(move |c| { show_target(&a); scroll(c, &a, bg, &ov) }).await.map(Out::Text);
            let us = t0.elapsed().as_micros() as u64;
            crate::vision_ring::global_efficiency().record_six_clock_us(0, 0, us, 0, 0, us);
            res
        }
        "Move" => {
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            st.worker.run(move |c| { show_target(&a); move_tool(c, &a, bg, &ov) }).await.map(Out::Text)
        }
        "Shortcut" => {
            let s = crate::safety_gate::extract_shortcut_string(&a).ok_or("shortcut is required")?;
            // A media key goes to whatever is playing, not to a window.
            if let Some(key) = super::media::key(&s) {
                blocking(move || super::media::press(key)).await?;
                return Ok(Out::Text(format!("Pressed {s}")));
            }
            let shortcut_start = Instant::now();
            let verify_enabled = true;
            let ov = overlay_for(st, &a);
            let front_app = sys::focused_window_light()
                .map(|w| w.app)
                .unwrap_or_default();
            if let Some(reason) = crate::safety_gate::classify_shortcut_action(&s, &front_app) {
                crate::safety_gate::global_gate()
                    .check_async("Shortcut", &s, reason, crate::interrupt::global(), |info| {
                        ov.notify_safety_gate(info);
                    })
                    .await?;
            }
            ov.notify(crate::overlay::OverlayEvent::simple(crate::overlay::ActionKind::Shortcut, None, None, format!("Shortcut {s}"), "Shortcut".into()));
            let s2 = s.clone();
            let bg_sc = bg_mode(st, &a);
            let sc_wh = arg_i64(&a, "window_handle").and_then(|h| u32::try_from(h).ok());
            let verify_tag = blocking(move || -> R<String> {
                ax::require_trust()?;
                show_target(&a);
                let scoped_win = sc_wh.and_then(sys::window_exact);
                if sc_wh.is_some() && scoped_win.is_none() { return Err("stale window handle, shortcut withheld".into()); }
                if let Some(w) = &scoped_win {
                    if El::app(w.pid).el_attr("AXFocusedWindow").and_then(|f|f.window_id()) != Some(w.id) {
                        return Err("another window owns keyboard focus in the target app".into());
                    }
                }
                // The front app may be the owner's. An unaimed shortcut goes to
                // the app Pilot was working in instead.
                let working = bg_sc
                    .then(|| crate::client::last_pid(&LAST_TARGET_PID))
                    .filter(|p| *p > 0 && !ax::is_pid_exited(*p));
                let mut pid = scoped_win.as_ref().map(|w| w.pid).or(working).or_else(sys::front_pid).unwrap_or(0);
                let norm_sc = s2.trim().to_ascii_lowercase();
                let is_escape = matches!(norm_sc.as_str(), "esc" | "escape");
                // A copy shows nothing, but the clipboard counts it.
                let clipboard = copies(&norm_sc).then(super::ffi::pasteboard_change_count);
                let is_zoom = matches!(norm_sc.as_str(), "cmd+=" | "cmd+plus" | "cmd+equal" | "cmd+-" | "cmd+minus" | "cmd+0");

                // `[W39-01]` For Escape without explicit window_handle, if frontmost app has no open modal
                // but the most recently targeted app (e.g. background Save sheet) DOES, route Escape there too.
                let mut modal_before = if is_escape && pid > 0 { ax::modal_stack_snapshot(pid) } else { Vec::new() };
                let mut routed_last_pid = false;
                if is_escape && sc_wh.is_none() && modal_before.is_empty() {
                    let last_pid = crate::client::last_pid(&LAST_TARGET_PID);
                    if last_pid > 0 && last_pid != pid {
                        let last_modals = ax::modal_stack_snapshot(last_pid);
                        if !last_modals.is_empty() {
                            pid = last_pid;
                            modal_before = last_modals;
                            routed_last_pid = true;
                        }
                    }
                }
                if bg_sc && sc_wh.is_none() && stray(pid) {
                    return Err(THEIRS.into());
                }
                record_last_target_pid(pid);
                let zoom_before = if is_zoom && pid > 0 { ax::read_zoom_percent(pid) } else { None };
                let pre = if verify_enabled {
                    let active_rect = scoped_win
                        .as_ref()
                        .map(|w| w.rect)
                        .or_else(|| sys::focused_window_light().map(|w| w.rect))
                        .or_else(|| sys::displays().into_iter().next().map(|d| d.rect))
                        .unwrap_or(Rect { left: 0, top: 0, right: 1440, bottom: 900 });
                    Some(ActionEffectSnapshot::capture_rect(pid, active_rect))
                } else {
                    None
                };
                if (bg_sc || sc_wh.is_some() || routed_last_pid) && pid > 0 {
                    input::shortcut_to_pid(pid, &s2)?;
                } else {
                    input::shortcut(&s2)?;
                }
                let mut extra_tags = String::new();
                if is_escape {
                    std::thread::sleep(Duration::from_millis(65));
                    let mut modal_after = if pid > 0 { ax::modal_stack_snapshot(pid) } else { Vec::new() };
                    // If macOS unfocused NSSavePanel/sheet ignored kVK_Escape (53), press its AXCancelButton in background.
                    if !modal_before.is_empty() && modal_after.len() >= modal_before.len() && pid > 0 {
                        if ax::dismiss_modal_cancel_bg(pid) {
                            std::thread::sleep(Duration::from_millis(65));
                            modal_after = ax::modal_stack_snapshot(pid);
                        }
                    }
                    extra_tags.push_str(&format!(
                        " [key=esc->Escape modal_delta: {}->{}]",
                        modal_before.len(),
                        modal_after.len()
                    ));
                } else if is_zoom {
                    std::thread::sleep(Duration::from_millis(55));
                    if let (Some(zb), Some(za)) = (zoom_before, ax::read_zoom_percent(pid)) {
                        if zb != za {
                            extra_tags.push_str(&format!(" [verified: zoom {zb} -> {za}]"));
                        }
                    }
                }
                ax::invalidate_snapshot_cache();
                sys::invalidate_windows_cache();
                if clipboard.is_some_and(|before| super::excel::wait(200, || (super::ffi::pasteboard_change_count() != before).then_some(())).is_ok()) {
                    let did = if norm_sc.ends_with('x') { "cut" } else { "copied" };
                    return Ok(format!("{extra_tags} [verified: {did}]"));
                }
                // Select all shows nothing in the outline; the field itself says.
                if pid > 0 && matches!(norm_sc.as_str(), "cmd+a" | "command+a" | "win+a") && super::excel::wait(150, || all_selected(pid).then_some(())).is_ok() {
                    return Ok(format!("{extra_tags} [verified: selected all]"));
                }
                if let Some(snap_val) = pre {
                    if let Some(rcpt) = ActionEffectVerifier::probe_delta_receipt(&snap_val, SHORTCUT_SETTLE)? {
                        crate::agent::record_action_verify(true, false, rcpt.ms);
                        return Ok(format!("{}{extra_tags}", format_delta_receipt(&rcpt)));
                    }
                }
                if extra_tags.contains("[verified: zoom") || (is_escape && !modal_before.is_empty() && ax::modal_stack_snapshot(pid).len() < modal_before.len()) {
                    return Ok(extra_tags);
                }
                // Copy, save and arrow keys often change nothing that can be seen.
                Ok(format!("{extra_tags}{UNSEEN_KEYS}"))
            })
            .await?;
            let sc_us = shortcut_start.elapsed().as_micros() as u64;
            crate::vision_ring::global_efficiency().record_six_clock_us(0, 0, sc_us, 0, 0, sc_us);
            Ok(Out::Text(format!("Pressed {s}.{verify_tag}")))
        }
        "Wait" => {
            let d = arg_f64(&a, "duration").ok_or("duration is required")?;
            if d > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(d.min(3600.0))).await;
            }
            Ok(Out::Text(format!("Waited for {} seconds.", fmt_num(d))))
        }
        "WaitFor" => wait_for(st, &a).await.map(Out::Text),
        "MultiSelect" => {
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            st.worker.run(move |c| multi_select(c, &a, bg, &ov)).await.map(Out::Text)
        }
        "MultiEdit" => {
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            st.worker.run(move |c| multi_edit(c, &a, bg, &ov)).await.map(Out::Text)
        }
        "Clipboard" => clipboard(&a).await.map(Out::Text),
        "App" => app(st, &a).await.map(Out::Text),
        "PowerShell" => crate::terminal::run_terminal_with_overlay(&a, Some(&st.overlay)).await.map(Out::Text),
        "FileSystem" => blocking(move || filesystem(&a)).await.map(Out::Text),
        "Process" => match arg_str(&a, "mode").as_deref() {
            Some("sysinfo") => crate::sysinfo::run_sysinfo(st, &a).await.map(Out::Text),
            Some("netprobe") => crate::sysinfo::run_netprobe(&a).await.map(Out::Text),
            Some("ports") => crate::sysinfo::run_ports().await.map(Out::Text),
            Some("top") => crate::sysinfo::run_top().await.map(Out::Text),
            _ => blocking(move || process(&a)).await.map(Out::Text),
        },
        "Registry" => registry(&a).await.map(Out::Text),
        "Notification" => {
            let ov = overlay_for(st, &a);
            notification(&a, &ov).await.map(Out::Text)
        }
        "Scrape" => scrape(st, &a).await.map(Out::Text),
        _ => Err(format!("Unknown tool: {name}")),
    };
    tracer.mark_serialize();
    let _ = tracer.finish();
    out
}

fn copies(shortcut: &str) -> bool {
    matches!(shortcut.split_once('+'), Some(("cmd" | "command" | "win", "c" | "x")))
}

const OWNER_BUSY_MS: u64 = 4_000;

/// The longest a key press or a click waits for something to change. Both
/// return as soon as it does.
const SHORTCUT_SETTLE: Duration = Duration::from_millis(400);
const CLICK_SETTLE: Duration = Duration::from_millis(500);
/// When, after a click, its window is read for new words; once more as the wait ends.
const CLICK_WORDS: [Duration; 2] = [Duration::from_millis(30), Duration::from_millis(120)];
pub(crate) const UNSEEN_KEYS: &str = " Sent, no change seen yet. Look before pressing it again.";
const TYPE_ELSEWHERE: &str = "To send keys to the app itself (a calculator, a game), Type with no loc or label; otherwise aim at a text field.";

/// In the Pilot app the owner wants to watch the work, so it happens in front
/// with the real pointer and keys, and steps behind them only while they are
/// using the computer. The `background` line in an installed config.toml was
/// written by the app, not chosen, so it does not decide this.
fn bg_mode(st: &Arc<AppState>, a: &Value) -> bool {
    // The app's agent has its own pointer and keys: it never borrows the owner's.
    crate::pilot::guides::desktop() || arg_bool(a, "background", st.cfg.background)
}

/// Puts an app in front so the owner can watch it being worked, but only while
/// they are not using the computer: it would take their typing with it.
fn may_show() -> bool {
    let behind = crate::client::current().is_some_and(|c| c.aside.load(std::sync::atomic::Ordering::Relaxed));
    !behind && crate::pilot::guides::desktop() && !crate::interrupt::global().owner_active(OWNER_BUSY_MS) && ax::trusted()
}

/// The window in front when they asked is the one the work is about, until the
/// work itself moves on.
pub(crate) fn task_window(pid: i32) {
    record_last_target_pid(pid);
}

/// Input nobody aimed must not follow the owner into an app they have moved to
/// since asking. The app they asked about is shared, and stays fair.
fn followed_them(pid: i32, busy: bool, front: Option<i32>, task: i32) -> bool {
    pid > 0 && busy && front == Some(pid) && task != pid
}

fn stray(pid: i32) -> bool {
    followed_them(
        pid,
        crate::interrupt::global().owner_active(OWNER_BUSY_MS),
        sys::front_pid(),
        crate::client::last_pid(&LAST_TARGET_PID),
    )
}

/// How a click that changed nothing in its own app begins its report.
pub(crate) const NOTHING_CHANGED: &str = "[FAILED: no_effect] no change in target window";
const THEIRS: &str = "The owner is using that window. Pass window_handle for the window you mean, theirs included. No input sent.";

/// Avoids `AXRaise`/`AXMain` on a parent window when its PID is already frontmost and
/// has an open popup/menu overlay, preventing macOS/Chrome from dismissing the dropdown.
pub(super) fn should_skip_raise_for_popup(is_frontmost_pid: bool, has_popup: bool) -> bool {
    is_frontmost_pid && has_popup
}

/// True when the set of visible `CGWindow` bounds (including `layer > 0` popups) changed.
pub(super) fn popup_window_bounds_changed(
    before: &[(u32, i32, i32, i32, i32)],
    after: &[(u32, i32, i32, i32, i32)],
) -> bool {
    before != after
}

fn show_target(a: &Value) {
    if !may_show() { return }
    let Some(w) = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok()).and_then(sys::window_exact) else { return };
    let app = El::app(w.pid);
    let is_front_pid = sys::front_pid() == Some(w.pid);
    let has_popup = is_front_pid && sys::has_popup_window(w.pid);
    let has_sibling_under = is_front_pid
        && arg_i64(a, "x")
            .zip(arg_i64(a, "y"))
            .is_some_and(|(x, y)| sys::same_pid_popup_under(w.pid, w.id, x as i32, y as i32));
    if should_skip_raise_for_popup(is_front_pid, has_popup || has_sibling_under) {
        return;
    }
    let in_front = || sys::front_pid() == Some(w.pid)
        && app.el_attr("AXFocusedWindow").and_then(|f| f.window_id()) == Some(w.id);
    if in_front() { return }
    let _ = app.set_bool("AXFrontmost", true);
    if let Some(window) = &w.el {
        if w.status == "Minimized" { let _ = window.set_bool("AXMinimized", false); }
        let _ = window.perform("AXRaise");
        let _ = window.set_bool("AXMain", true);
    }
    ax::invalidate_snapshot_cache();
    sys::invalidate_windows_cache();
    let asked = Instant::now();
    while !in_front() && asked.elapsed() < Duration::from_millis(250) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------- commands

/// Runs a program with a hard timeout; the whole process group is killed on timeout.
async fn run_cmd(prog: &str, args: &[&str], stdin: Option<&[u8]>, timeout_s: f64) -> R<(String, String, i32)> {
    use std::process::Stdio;
    let mut c = tokio::process::Command::new(prog);
    c.args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LANG", "en_US.UTF-8")
        .env("LC_CTYPE", "UTF-8")
        .process_group(0)
        .kill_on_drop(true);
    let mut child = c.spawn().map_err(|e| format!("failed to start {prog}: {e}"))?;
    let pid = child.id();
    if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
        use tokio::io::AsyncWriteExt;
        let d = data.to_vec();
        tokio::spawn(async move {
            let _ = si.write_all(&d).await;
            let _ = si.shutdown().await;
        });
    }
    match tokio::time::timeout(Duration::from_secs_f64(timeout_s.max(0.5)), child.wait_with_output()).await {
        Ok(Ok(o)) => Ok((
            String::from_utf8_lossy(&o.stdout).trim_end().to_string(),
            String::from_utf8_lossy(&o.stderr).trim_end().to_string(),
            o.status.code().unwrap_or(-1),
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => {
            if let Some(p) = pid {
                let _ = std::process::Command::new("/bin/kill").args(["-9", "--", &format!("-{p}")]).output();
            }
            Err(format!("{prog} timed out after {timeout_s} seconds"))
        }
    }
}

fn find_pwsh() -> Option<String> {
    for p in ["/usr/local/bin/pwsh", "/opt/homebrew/bin/pwsh", "/usr/local/microsoft/powershell/7/pwsh"] {
        if std::path::Path::new(p).exists() {
            return Some(p.into());
        }
    }
    None
}

/// PowerShell tool: pwsh when installed, else zsh as a login shell.
async fn shell(cmd: &str, timeout_s: f64) -> R<(String, i32, String)> {
    let (prog, args, label): (String, Vec<&str>, String) = match find_pwsh() {
        Some(p) => (p, vec!["-NoProfile", "-NonInteractive", "-Command", cmd], "pwsh".into()),
        None => ("/bin/zsh".into(), vec!["-lc", cmd], "/bin/zsh -lc".into()),
    };
    match run_cmd(&prog, &args, None, timeout_s).await {
        Ok((mut s, e, code)) => {
            if !e.is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(&e);
            }
            Ok((s, code, label))
        }
        Err(e) if e.contains("timed out") => Ok((format!("Command timed out after {timeout_s} seconds"), 1, label)),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------- Snapshot / Screenshot

struct SnapOpts {
    use_vision: bool,
    use_dom: bool,
    use_ui_tree: bool,
    wref: Option<i64>,
    href: Option<i64>,
    display: Option<Vec<usize>>,
    region: Option<[i32; 4]>,
    window_handle: Option<u32>,
    /// Set when the name asked for belongs to a menu bar app with no window.
    status_pid: Option<i32>,
    max_w: u32,
    text_only: bool,
    /// A part of the screen at the display's own pixels.
    sharp: bool,
}

impl SnapOpts {
    fn from(a: &Value, max_w: u32, _snapshot: bool) -> SnapOpts {
        let display = a.get("display").and_then(|d| d.as_array()).map(|v| v.iter().filter_map(|x| x.as_u64().map(|n| n as usize)).collect());
        let region = a.get("region").and_then(|r| r.as_array()).and_then(|arr| {
            if arr.len() >= 4 {
                let rx = arr[0].as_i64()? as i32;
                let ry = arr[1].as_i64()? as i32;
                let rw = arr[2].as_i64()? as i32;
                let rh = arr[3].as_i64()? as i32;
                if rw > 0 && rh > 0 {
                    Some([rx, ry, rw, rh])
                } else {
                    None
                }
            } else {
                None
            }
        });
        SnapOpts {
            use_vision: arg_bool(a, "use_vision", false),
            use_dom: arg_bool(a, "use_dom", false),
            use_ui_tree: arg_bool(a, "use_ui_tree", true),
            wref: arg_i64(a, "width_reference_line").or_else(|| arg_i64(a, "width_reference_lines")),
            href: arg_i64(a, "height_reference_line").or_else(|| arg_i64(a, "height_reference_lines")),
            display,
            region,
            window_handle: arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok()),
            status_pid: arg_i64(a, "status_pid").and_then(|p| i32::try_from(p).ok()),
            max_w,
            text_only: false,
            sharp: arg_bool(a, "sharp", false),
        }
    }
}

fn win_rows(ws: &[&Win]) -> Vec<Vec<String>> {
    ws.iter()
        // Cursor and pointer overlays: nothing that small is a window to work in.
        .filter(|w| w.status == "Minimized" || w.rect.w() >= 150 || w.rect.h() >= 150)
        .map(|w| {
            let (wd, ht) = if w.status == "Minimized" { (0, 0) } else { (w.rect.w(), w.rect.h()) };
            vec![clip_middle(&w.name(), 64), w.depth.to_string(), w.status.to_string(), wd.to_string(), ht.to_string(), w.id.to_string()]
        })
        .collect()
}

/// The Electron switch only. Other apps ignore it.
fn enable_electron_ax(pid: i32) {
    let app = El::app(pid);
    if app.bool_attr("AXManualAccessibility") != Some(true) {
        let _ = app.set_bool("AXManualAccessibility", true);
    }
}

fn enable_web_ax(pid: i32) {
    let app = El::app(pid);
    // Setting these again makes Chromium rebuild its tree, so a quick second Snapshot would find
    // nothing again: only set them when they are not on yet.
    if app.bool_attr("AXManualAccessibility") != Some(true) {
        let _ = app.set_bool("AXManualAccessibility", true);
    }
    if app.bool_attr("AXEnhancedUserInterface") != Some(true) {
        let _ = app.set_bool("AXEnhancedUserInterface", true);
    }
}

/// A window that already failed to show a page, with the title it had. Waiting
/// on it again only slows every read; a new title gets a new wait.
static NO_PAGE: std::sync::Mutex<Vec<(u32, String)>> = std::sync::Mutex::new(Vec::new());

/// Finds the browser page area (AXWebArea) in a window, enabling Chromium's AX tree if needed.
fn web_area(w: &Win) -> Option<El> {
    let wel = w.el.as_ref()?;
    if let Some(e) = ax::find_role(wel, "AXWebArea", 600) {
        return Some(e);
    }
    enable_web_ax(w.pid);
    // A popover or panel of a browser is not a page.
    if wel.str_attr("AXSubrole").is_some_and(|kind| kind != "AXStandardWindow") {
        return None;
    }
    let seen = (w.id, w.title.clone());
    let mut none = NO_PAGE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if none.contains(&seen) {
        return None;
    }
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(e) = ax::find_role(wel, "AXWebArea", 600) {
            return Some(e);
        }
    }
    none.retain(|(id, _)| *id != w.id);
    none.push(seen);
    let excess = none.len().saturating_sub(64);
    none.drain(..excess);
    *NO_PAGE.lock().unwrap_or_else(|e| e.into_inner()) = none;
    None
}

fn dom_tree(w: &Win, clip: Rect) -> Option<(Node, Rect, String, bool)> {
    let wa = web_area(w);
    let doc_rect = wa.as_ref().and_then(|e| e.frame()).map(|r| r.intersect(&clip));
    // Fast path: DevTools page read, mapped onto the web area's screen rectangle.
    if let Some(doc_rect) = doc_rect {
        if let Some(page) = crate::cdp::read_page(&w.title) {
            let sc = doc_rect.w() as f64 / page.inner_w.max(1.0);
            let mut doc = Node::container("document", "", doc_rect);
            doc.action = Some("scroll");
            doc.value = Some(page.url.clone());
            doc.el = wa.clone();
            for e in &page.els {
                let r = Rect {
                    left: doc_rect.left + (e.x * sc) as i32,
                    top: doc_rect.top + (e.y * sc) as i32,
                    right: doc_rect.left + ((e.x + e.w) * sc) as i32,
                    bottom: doc_rect.top + ((e.y + e.h) * sc) as i32,
                }
                .intersect(&doc_rect);
                if r.empty() {
                    continue;
                }
                let mut n = Node::container(&e.kind, &clean_name(&e.name), r);
                n.action = e.action;
                n.text_only = e.action.is_none();
                doc.children.push(n);
            }
            return Some((doc, doc_rect, page.url, true));
        }
    }
    let wa = wa?;
    let r = wa.frame().unwrap_or(clip).intersect(&clip);
    let mut walk = Walk::new(r, true, 8.0);
    let mut doc = ax::tree_of_with_role(&wa, "document", "", Some("AXWebArea"), &mut walk);
    doc.action = Some("scroll");
    doc.el = Some(wa.clone());
    let url = wa.str_attr("AXURL").or_else(|| wa.attr("AXURL").map(|_| String::new())).unwrap_or_default();
    if !url.is_empty() {
        doc.value = Some(url.clone());
    }
    Some((doc, r, url, false))
}

/// A reason the owner can act on, when there is one.
fn refusal(otherwise: &str) -> String {
    super::ffi::require_direct_capture().err().unwrap_or_else(|| otherwise.into())
}

fn check_tmp_screencapture_allowed() -> R<()> {
    if crate::privacy::global().is_zero_retention() {
        crate::privacy::PrivacyGuard::record_privacy_redacted_audit("zero_retention", "/tmp screencapture");
        return Err(
            "[PRIVACY REDACTED] /tmp screencapture fallback is disabled while zero_retention PrivacyGuard is enabled"
                .into(),
        );
    }
    Ok(())
}

fn capture_image(
    region: Rect,
    is_cropped: bool,
    display_id: Option<u32>,
    window_handle: Option<u32>,
    max_w: u32,
    wref: Option<i64>,
    href: Option<i64>,
    sharp: bool,
) -> R<(Value, String)> {
    // `[W39-01]` Only fail-closed on frontmost sensitive app when NOT explicitly targeting a verified non-sensitive window_handle.
    if window_handle.is_none() {
        if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
            return Err(crate::privacy::PrivacyGuard::redact_message(
                &sensitive_app,
                "screen capture",
            ));
        }
    }
    let mut target_w = (region.w().max(1) as u32).min(max_w.max(200));
    let cg_rect = super::ffi::CGRect {
        origin: super::ffi::CGPoint { x: region.left as f64, y: region.top as f64 },
        size: super::ffi::CGSize { width: region.w().max(1) as f64, height: region.h().max(1) as f64 },
    };
    let mut ring_diff_line: Option<String> = None;
    let mut redacted_windows: usize = 0;
    // A requested window never widens to the desktop behind it. If the
    // target closed or the system refused capture, report the real failure.
    let captured_bgra = match window_handle {
        Some(wh)=>Some(super::ffi::capture_window_bgra_in_memory(wh,region.w().max(1) as usize,region.h().max(1) as usize)
            .ok_or_else(||refusal("The requested window could not be captured. No display was shared."))?),
        // A first ScreenCaptureKit call on a busy Mac can run out of time.
        // The next one is warm, so try once more before giving up.
        None=>sharp.then(||super::ffi::capture_region_bgra_sharp(cg_rect, display_id)).flatten()
            .or_else(||super::ffi::capture_region_bgra_in_memory(cg_rect, display_id))
            .or_else(||super::ffi::capture_region_bgra_in_memory(cg_rect, display_id)),
    };
    let (bytes, backend): (Vec<u8>, &str) = if let Some((mut bgra, bw, bh, native_backend)) = captured_bgra {
        let dpi_scale = (bw as f64 / region.w().max(1) as f64).clamp(1.0, 4.0);
        if sharp && window_handle.is_none() {
            target_w = bw.min(max_w.max(200));
        }
        let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
        redacted_windows = crate::privacy::redact_bgra_rects(
            &mut bgra,
            bw,
            bh,
            region.left,
            region.top,
            dpi_scale,
            &sens_rects,
        );
        if let Some(native_jpg) = super::ffi::encode_bgra_to_jpeg(&bgra, bw, bh, target_w, 0.80) {
            // `[W29-01]` Only push full-display captures to global VisionRing so cropped ROI captures
            // never overwrite the ring's full-screen tile-diff geometry baseline.
            if !is_cropped {
                let (meta, _) = crate::vision_ring::global_ring().push_frame_arc_scaled_redacted(
                    region.left,
                    region.top,
                    bw,
                    bh,
                    dpi_scale,
                    redacted_windows as u16,
                    bgra,
                );
                if let Some(ref d) = meta.diff_from_prev {
                    ring_diff_line = Some(format!("Screenshot SIMD Diff: {}\n", d.format_compact()));
                }
            }
            (native_jpg, native_backend)
        } else if redacted_windows == 0 && window_handle.is_none() {
            if let Some((native_jpg, nb)) = super::ffi::capture_region_jpeg_in_memory(cg_rect, display_id, target_w, 0.80) {
                (native_jpg, nb)
            } else {
                return Err("in-memory JPEG encoding failed".into());
            }
        } else {
            return Err("in-memory JPEG encoding failed for redacted buffer".into());
        }
    } else {
        // Fallback CLI screencapture cannot mask individual windows; fail-closed if any sensitive window is visible.
        if let Some(sensitive_app) = crate::privacy::global().check_visible_windows_sensitive() {
            return Err(crate::privacy::PrivacyGuard::redact_message(
                &sensitive_app,
                "screen capture",
            ));
        }
        // Say why when the Mac refused: asking again cannot help then.
        super::ffi::require_direct_capture()?;
        check_tmp_screencapture_allowed().map_err(|_| "the screen could not be captured just now; take the screenshot again".to_string())?;
        let tmp = std::env::temp_dir().join(format!("mac-mcp-shot-{}-{}.jpg", std::process::id(), now() as u64));
        let tp = tmp.to_string_lossy().to_string();
        let r = format!("-R{},{},{},{}", region.left, region.top, region.w(), region.h());
        let out = std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-C", "-t", "jpg", &r, &tp]).output().map_err(|e| e.to_string())?;
        if !out.status.success() || !tmp.exists() {
            let hint = if unsafe { super::ffi::CGPreflightScreenCaptureAccess() } {
                String::new()
            } else {
                format!(
                    "; Screen Recording permission is not granted: add {} in System Settings > Privacy & Security > Screen & System Audio Recording",
                    ax::exe_path()
                )
            };
            return Err(format!("screencapture failed: {}{hint}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let raw_bytes = std::fs::read(&tmp).map_err(|e| e.to_string());
        let fallback_bytes = match raw_bytes {
            Ok(raw) => {
                if let Some(resized) = super::ffi::resize_jpeg_in_memory(&raw, target_w, 0.80) {
                    let _ = std::fs::remove_file(&tmp);
                    resized
                } else {
                    let _ = std::process::Command::new("/usr/bin/sips").args(["--resampleWidth", &target_w.to_string(), &tp]).output();
                    let fallback = std::fs::read(&tmp).unwrap_or(raw);
                    let _ = std::fs::remove_file(&tmp);
                    fallback
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        (fallback_bytes, "screencapture")
    };
    let scale = region.w() as f64 / target_w as f64;
    let mut lines = format!("Screenshot Original Size: ({},{}) points\n", region.w(), region.h());
    if (scale - 1.0).abs() > 1e-6 {
        lines.push_str(&format!(
            "Screenshot Coordinate Scale: {scale:.6} — multiply every image pixel coordinate by {scale:.6}{} before passing to Click, Move, Scroll, or any loc= argument\n",
            if region.left != 0 || region.top != 0 { format!(" and add the display origin ({},{})", region.left, region.top) } else { String::new() }
        ));
    } else if region.left != 0 || region.top != 0 {
        lines.push_str(&format!("Screenshot Coordinate Scale: 1.0, add the display origin ({},{}) to image pixel coordinates before passing to Click, Move, Scroll, or any loc= argument\n", region.left, region.top));
    } else {
        lines.push_str("Screenshot Coordinate Scale: 1.0 — image pixels equal screen coordinates (points)\n");
    }
    lines.push_str(&format!("Screenshot Backend: {backend}\n"));
    if let Some(dl) = ring_diff_line { lines.push_str(&dl); }
    if redacted_windows > 0 { lines.push_str(&format!("[redacted_windows: {redacted_windows}]\n")); }
    if !unsafe { super::ffi::CGPreflightScreenCaptureAccess() } {
        lines.push_str(&format!(
            "Note: Screen Recording permission is not granted, so other apps' windows may be missing from the image. Grant it to {} in System Settings > Privacy & Security > Screen & System Audio Recording.\n",
            ax::exe_path()
        ));
    }
    if wref.is_some() || href.is_some() {
        lines.push_str("Note: reference lines are not drawn on macOS images.\n");
    }
    Ok((json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&bytes), "mimeType": "image/jpeg"}), lines))
}

/// Pure helper: builds a tight dirty-crop or full-frame JPEG from a `VisionRing` frame + accumulated tile mask
/// using the shared platform-neutral `vision_ring::build_stream_diff_image_with_encoder` (with Retina scale snapping).
pub(crate) fn build_stream_diff_image(
    bgra: &[u8],
    bw: u32,
    bh: u32,
    origin_x: i32,
    origin_y: i32,
    backing_scale: f64,
    mask: Option<[u64; 4]>,
    max_w: u32,
) -> Option<(Vec<u8>, bool, i32, i32, i32, i32, f64, u32)> {
    crate::vision_ring::build_stream_diff_image_with_encoder(
        bgra,
        bw,
        bh,
        origin_x,
        origin_y,
        backing_scale,
        mask,
        max_w,
        |b, w, h, tw, q| super::ffi::encode_bgra_to_jpeg(b, w, h, tw, q as f64),
    )
}

/// Low-token dirty-region `Screenshot(action="stream_diff")` (Wave 11 [W11-03] & Wave 13 [W13-01]/[W13-03]).
fn screenshot_stream_diff(
    a: &Value,
    max_w: u32,
    images_enabled: bool,
    control: Option<&crate::control::AgentControl>,
) -> R<Vec<Value>> {
    // `[W28-01]` Block only if a sensitive app is frontmost; non-frontmost sensitive windows are
    // blacked out per-window in-memory via `redact_bgra_rects()`.
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &sensitive_app,
            "screen capture (stream_diff)",
        ));
    }
    let cursor_id = arg_str(a, "cursor_id").unwrap_or_else(|| "default".into());
    let mut since_seq = arg_i64(a, "since_seq")
        .map(|v| v.max(0) as u64)
        .unwrap_or_else(|| crate::vision_ring::global_stream_diff_cursors().get(&cursor_id));
    let watch_ms = arg_i64(a, "watch_ms").map(|v| v.clamp(100, 15_000) as u64);
    let min_dirty_tiles = arg_i64(a, "min_dirty_tiles")
        .map(|v| v.clamp(1, 256) as u32)
        .unwrap_or(1);

    let ring = crate::vision_ring::global_ring();
    if let Some(w_ms) = watch_ms {
        let watch_since = if since_seq > 0 {
            since_seq
        } else {
            ring.latest_meta().map(|m| m.seq).unwrap_or(0)
        };
        since_seq = watch_since;
        match ring.wait_for_change_blocking(
            watch_since,
            min_dirty_tiles,
            w_ms,
            crate::interrupt::global(),
            control,
        ) {
            Err(reason) => {
                return Ok(vec![json!({
                    "type": "text",
                    "text": format!("Screenshot Stream Diff (watch_ms={w_ms}): interrupted ({reason}). 0 image tokens sent.")
                })]);
            }
            Ok(false) => {
                let eff = crate::vision_ring::global_efficiency();
                eff.record_zero_token_tick();
                eff.record_zero_token_idle_ms(w_ms);
                return Ok(vec![json!({
                    "type": "text",
                    "text": format!("Screenshot Stream Diff (watch_ms={w_ms}): no visual changes (>= {min_dirty_tiles} tiles) since seq={watch_since}. 0 image tokens sent.")
                })]);
            }
            Ok(true) => {}
        }
        if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
            return Err(crate::privacy::PrivacyGuard::redact_message(
                &sensitive_app,
                "screen capture (stream_diff)",
            ));
        }
    }

    let live_sens_rects = crate::privacy::global().visible_sensitive_window_rects();
    let redacted_windows: usize;
    let (meta, arc) = if let Some(pair) = ring.latest_arc_if_fresh(2_000) {
        if pair.0.redacted_windows as usize == live_sens_rects.len() {
            redacted_windows = pair.0.redacted_windows as usize;
            pair
        } else {
            let disp = sys::displays().into_iter().find(|d| d.primary).or_else(|| sys::displays().into_iter().next());
            let region = disp.map(|d| d.rect).unwrap_or(Rect { left: 0, top: 0, right: 1440, bottom: 900 });
            let cg_rect = super::ffi::CGRect {
                origin: super::ffi::CGPoint { x: region.left as f64, y: region.top as f64 },
                size: super::ffi::CGSize { width: region.w().max(1) as f64, height: region.h().max(1) as f64 },
            };
            let (mut bgra, bw, bh, _) = super::ffi::capture_region_bgra_in_memory(cg_rect, None)
                .ok_or("stream_diff: in-memory screen capture unavailable")?;
            let scale = (bw as f64 / region.w().max(1) as f64).clamp(1.0, 4.0);
            redacted_windows = crate::privacy::redact_bgra_rects(
                &mut bgra,
                bw,
                bh,
                region.left,
                region.top,
                scale,
                &live_sens_rects,
            );
            ring.push_frame_arc_scaled_redacted(region.left, region.top, bw, bh, scale, redacted_windows as u16, bgra)
        }
    } else {
        let disp = sys::displays().into_iter().find(|d| d.primary).or_else(|| sys::displays().into_iter().next());
        let region = disp.map(|d| d.rect).unwrap_or(Rect { left: 0, top: 0, right: 1440, bottom: 900 });
        let cg_rect = super::ffi::CGRect {
            origin: super::ffi::CGPoint { x: region.left as f64, y: region.top as f64 },
            size: super::ffi::CGSize { width: region.w().max(1) as f64, height: region.h().max(1) as f64 },
        };
        let (mut bgra, bw, bh, _) = super::ffi::capture_region_bgra_in_memory(cg_rect, None)
            .ok_or("stream_diff: in-memory screen capture unavailable")?;
        let scale = (bw as f64 / region.w().max(1) as f64).clamp(1.0, 4.0);
        redacted_windows = crate::privacy::redact_bgra_rects(
            &mut bgra,
            bw,
            bh,
            region.left,
            region.top,
            scale,
            &live_sens_rects,
        );
        ring.push_frame_arc_scaled_redacted(region.left, region.top, bw, bh, scale, redacted_windows as u16, bgra)
    };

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
                return Ok(vec![json!({
                    "type": "text",
                    "text": format!(
                        "Screenshot Stream Diff: no visual changes since seq={since_seq} (current seq={}). 0 image tokens sent.",
                        meta.seq
                    )
                })]);
            }
        }
    }

    if !images_enabled {
        let dirty = mask_opt.map(|m| crate::vision_ring::tile_mask_count(&m)).unwrap_or(256);
        return Ok(vec![json!({
            "type": "text",
            "text": format!("Screenshot Stream Diff (text-only mode): seq={}, dirty_tiles={dirty}/256", meta.seq)
        })]);
    }

    let backing_scale = ax::vision_frame_backing_scale(meta.origin_x, meta.origin_y, meta.width);
    let (jpg, is_cropped, lx, ly, lw, lh, scale, dirty_tiles) = build_stream_diff_image(
        arc.as_slice(),
        meta.width,
        meta.height,
        meta.origin_x,
        meta.origin_y,
        backing_scale,
        mask_opt,
        max_w,
    )
    .ok_or("stream_diff: JPEG encoding failed")?;

    if is_cropped {
        crate::vision_ring::global_efficiency().record_cropped_frame();
    }
    let mode = if is_cropped { "dirty_crop" } else { "full_frame" };
    let redact_note = if redacted_windows > 0 {
        format!(" [redacted_windows: {redacted_windows}]")
    } else {
        String::new()
    };
    let text = format!(
        "Screenshot Stream Diff ({mode}): seq={} (since_seq={since_seq}), dirty_tiles={dirty_tiles}/256{redact_note}
         Logical Region: origin=({lx},{ly}) size=({lw}x{lh}) points
         Screenshot Coordinate Scale: {scale:.6} — multiply crop pixel coordinates by {scale:.6} and add origin ({lx},{ly}) before passing to Click/Move.
",
        meta.seq
    );
    Ok(vec![
        json!({"type": "text", "text": text}),
        json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&jpg), "mimeType": "image/jpeg"}),
    ])
}

fn snapshot(ctx: &mut Ctx, o: &SnapOpts) -> R<Vec<Value>> {
    if o.use_dom && !o.use_ui_tree {
        return Err("use_dom=True requires use_ui_tree=True".into());
    }
    // `[W28-01]` Block full snapshot only when a sensitive app is frontmost; side-by-side
    // sensitive windows are masked per-window in `capture_image()` and filtered out of AX trees.
    if o.window_handle.is_none() {
        if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
            ctx.replace_labels(Vec::new());
            return Ok(vec![json!({
                "type": "text",
                "text": crate::privacy::PrivacyGuard::redact_message(
                    &sensitive_app,
                    "Screenshot/Snapshot pixel capture and AX tree scraping"
                )
            })]);
        }
    }
    let trusted = ax::trusted();
    if let Some(pid) = o.status_pid {
        let mut root = Node::container("desktop", "", Rect::huge());
        root.children = ax::menu_bar_app(pid).ok_or("That app's menu bar item is gone. Read the desktop again.")?;
        let mut labels: Vec<Label> = Vec::new();
        ax::assign_labels(&mut root, &mut labels);
        ctx.replace_labels(labels);
        let mut flat = Vec::new();
        for part in &root.children {
            flat.push(part);
            ax::flatten(part, &mut flat);
        }
        return Ok(vec![json!({"type": "text", "text": format!(
            "UI Tree:\ndesktop\n{}\nUse these ids with background=true. Menu items can be pressed while the menu is shut.\n",
            ax::render_flat(&flat, "  ", 200))})]);
    }
    let ds = sys::displays();
    let sel: Vec<&sys::Display> = match &o.display {
        Some(idx) if !idx.is_empty() => {
            let mut v = Vec::new();
            for i in idx {
                v.push(ds.get(*i).ok_or_else(|| format!("display index {i} out of range (0..{})", ds.len()))?);
            }
            v
        }
        _ => ds.iter().collect(),
    };
    let base_region = Rect {
        left: sel.iter().map(|d| d.rect.left).min().unwrap_or(0),
        top: sel.iter().map(|d| d.rect.top).min().unwrap_or(0),
        right: sel.iter().map(|d| d.rect.right).max().unwrap_or(0),
        bottom: sel.iter().map(|d| d.rect.bottom).max().unwrap_or(0),
    };
    // `[W37-P0-LIVE]` Strict Snapshot(window_handle=...) scoping: resolve target window FIRST
    // so BOTH screenshot capture (cropped strictly to window bounds) and AX tree traversal
    // (only that window's AXUIElement, no unrelated apps/menu/dock) are strictly isolated.
    let scoped_win_opt: Option<Win> = if let Some(wh) = o.window_handle {
        let mut found = sys::window_exact(wh);
        // A dialog that is still loading answers Accessibility late. The read
        // waits for it, since the other answer is an error and a second try.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
        while o.use_ui_tree && !o.use_vision && found.as_ref().is_some_and(|w| w.el.is_none() && w.status != "Minimized")
            && std::time::Instant::now() < until
        {
            crate::interrupt::check_interrupt()?;
            std::thread::sleep(std::time::Duration::from_millis(250));
            found = sys::window_exact(wh);
        }
        match found {
            // The ids from the last good read stay: a wait re-reads a busy window
            // many times, and one miss must not take them away. Each is checked
            // against the screen before it is used.
            Some(w) if o.use_ui_tree && !o.use_vision && (w.el.is_none() || w.status=="Minimized")=>{
                return Err("The selected window is unavailable to Accessibility. No labels returned.".into());
            }
            Some(w) => {
                if crate::privacy::global().match_sensitive_name(&w.app).is_some()
                    || crate::privacy::global().match_sensitive_name(&w.title).is_some()
                {
                    return Err(format!("Window {wh} belongs to a sensitive app and is blocked by PrivacyGuard."));
                }
                Some(w)
            }
            None => return Err(format!("Window handle {wh} not found.")),
        }
    } else {
        None
    };
    // A browser or Electron window lists only its frame until something asks for the
    // page, so a read of that window asks. Without this the first read has no content.
    if let Some(w) = scoped_win_opt.as_ref().filter(|_| o.use_ui_tree) {
        if sys::is_browser(w) {
            let _ = web_area(w);
        } else {
            enable_electron_ax(w.pid);
        }
    }
    let is_cropped = o.region.is_some() || scoped_win_opt.is_some();
    let region = if let Some(ref sw) = scoped_win_opt {
        let clipped = base_region.intersect(&sw.rect);
        if clipped.empty() {
            sw.rect
        } else {
            clipped
        }
    } else if let Some([rx, ry, rw, rh]) = o.region {
        let req = Rect {
            left: rx,
            top: ry,
            right: rx.saturating_add(rw),
            bottom: ry.saturating_add(rh),
        };
        let clipped = base_region.intersect(&req);
        if clipped.empty() {
            return Err(format!(
                "Requested region [{rx},{ry},{rw},{rh}] does not intersect display bounds [{},{},{},{}]",
                base_region.left,
                base_region.top,
                base_region.w(),
                base_region.h()
            ));
        }
        clipped
    } else {
        base_region
    };
    if let Some(ref sw) = scoped_win_opt {
        record_last_target_pid(sw.pid);
    }
    let sel_owned: Vec<sys::Display> = sel.iter().map(|d| (*d).clone()).collect();
    // `[W39-01]` Resolve target display containing the cropped/window region center so secondary displays never fall back to primary.
    let single_display_id = if is_cropped {
        let (cx, cy) = region.center();
        sel_owned
            .iter()
            .find(|d| cx >= d.rect.left && cx < d.rect.right && cy >= d.rect.top && cy < d.rect.bottom)
            .or_else(|| {
                sel_owned
                    .iter()
                    .max_by_key(|d| {
                        let inter = d.rect.intersect(&region);
                        (inter.w().max(0) as i64) * (inter.h().max(0) as i64)
                    })
            })
            .map(|d| d.id)
    } else if sel_owned.len() == 1 {
        Some(sel_owned[0].id)
    } else {
        None
    };
    // Kick off screen capture in parallel with window metadata + AX tree walk.
    let capture_handle = if o.use_vision {
        let max_w = o.max_w;
        let wref = o.wref;
        let href = o.href;
        let cap_wh = o.window_handle;
        let sharp = o.sharp;
        Some(std::thread::spawn(move || capture_image(region, is_cropped, single_display_id, cap_wh, max_w, wref, href, sharp)))
    } else {
        None
    };

    let wins: Vec<Win> = if let Some(sw) = scoped_win_opt {
        vec![sw]
    } else {
        sys::windows()
            .into_iter()
            .filter(|w| {
                (w.status == "Minimized" || !w.rect.intersect(&region).empty())
                    && crate::privacy::global().match_sensitive_name(&w.app).is_none()
                    && crate::privacy::global().match_sensitive_name(&w.title).is_none()
            })
            .collect()
    };
    let fw = if o.window_handle.is_some() {
        wins.first().cloned()
    } else {
        sys::focused_window(&wins)
    };
    let fid = fw.as_ref().map(|w| w.id);
    let focused: Vec<&Win> = wins.iter().filter(|w| Some(w.id) == fid).collect();
    let opened: Vec<&Win> = wins.iter().filter(|w| Some(w.id) != fid).collect();
    let cur = sys::cursor();

    let mut image: Option<Value> = None;
    let mut img_lines = String::new();
    let mut use_ui_tree = o.use_ui_tree;
    // If UI tree is skipped (Screenshot fast path), join capture immediately so fallback to UI tree still works on capture error.
    let mut pending_capture = capture_handle;
    if !use_ui_tree {
        if let Some(h) = pending_capture.take() {
            match h.join().unwrap_or_else(|_| Err("capture thread panicked".into())) {
                Ok((i, l)) => {
                    image = Some(i);
                    img_lines = l;
                }
                Err(e) => {
                    img_lines = format!("Screenshot: image capture failed ({e}); the UI tree is listed instead.\n");
                    use_ui_tree = true;
                }
            }
        }
    }

    let mut tree_txt = String::with_capacity(if use_ui_tree { 32 * 1024 } else { 0 });
    if use_ui_tree && !trusted {
        tree_txt.push_str(&format!("(unavailable) {}\n", ax::permission_hint()));
        ctx.replace_labels(Vec::new());
    } else if use_ui_tree {
        let front_pid_for_obs = fw.as_ref().map(|w| w.pid).or_else(sys::front_pid);
        if let Some(fpid) = front_pid_for_obs {
            ax::observe_frontmost_pid(fpid);
        }
        let window_sig: Vec<(u32, i32, Rect, u64)> = wins
            .iter()
            .filter(|w| w.status != "Minimized")
            .take(12)
            .map(|w| (w.id, w.pid, w.rect, ax::title_hash_fnv1a(&w.title)))
            .collect();
        let cache_key = ax::SnapshotCacheKey {
            region,
            use_dom: o.use_dom,
            full_values: crate::util::full_values(),
            focused_window_id: fid,
            front_pid: front_pid_for_obs,
            front_pid_epoch: front_pid_for_obs.map(ax::pid_epoch).unwrap_or(0),
            window_sig,
        };
        // A cached outline is only good while its ids are the ones in force.
        let in_force = |c: &ax::CachedAxSnapshot| ctx.labels.is_empty() || Arc::ptr_eq(&c.labels, &ctx.labels);
        if let Some(cached) = ax::get_cached_snapshot(&cache_key).filter(in_force) {
            tree_txt = cached.tree_txt;
            ctx.replace_labels_arc(cached.labels);
        } else {
            let cache_gen = ax::snapshot_cache_gen();
            let budget_lines = 1500usize;
            let mut labels: Vec<Label> = Vec::with_capacity(256);
            let deadline_s = 8.0;
            if o.use_dom {
                let fw = fw.clone().ok_or("No focused window for use_dom")?;
                if !sys::is_browser(&fw) {
                    return Err(format!("use_dom=True requires a focused browser window (focused: {})", fw.name()));
                }
                let (doc, _, _, via_cdp) = dom_tree(&fw, fw.rect.intersect(&region)).ok_or("No browser document (AXWebArea) found in the focused window")?;
                let mut win_node = Node::container("window", &fw.name(), fw.rect);
                win_node.children.push(doc);
                ax::list_scrolled_out(&mut win_node);
                ax::assign_labels(&mut win_node, &mut labels);
                // Its own scope: a page read leaves out the browser around the page.
                labels = ax::keep_ids(&ctx.labels, labels, &[ax::PAGE_SCOPE | u64::from(fw.id)], crate::agent::current_labels_generation(), &mut win_node);
                let doc = &win_node.children[0];
                let mut flat = Vec::with_capacity(256);
                flat.push(doc);
                ax::flatten(doc, &mut flat);
                tree_txt.push_str("desktop\n");
                tree_txt.push_str(&format!(" window \"{}\"{}\n", fw.name().replace('"', "'"), if via_cdp { " [source: devtools]" } else { "" }));
                tree_txt.push_str(&ax::render_flat(&flat, "  ", budget_lines));
                if flat.len() > budget_lines {
                    tree_txt.push_str(&format!("\n... [truncated: {} more elements]\n", flat.len() - budget_lines));
                }
            } else {
                let mut root = Node::container("desktop", "", region);
                let deadline = Instant::now() + Duration::from_secs_f64(deadline_s);
                let mut truncated = false;
                // Visible windows front to back; skip ones fully hidden behind a single window in front.
                let mut visible: Vec<&Win> = wins
                    .iter()
                    .filter(|w| {
                        w.status != "Minimized"
                            && w.el.is_some()
                            && !crate::privacy::global().is_sensitive_app(&w.app)
                            && !crate::privacy::global().is_sensitive_app(&w.title)
                    })
                    .collect();
                visible.sort_by_key(|w| (Some(w.id) != fid, w.depth));
                // What hides a window is the windows in front of it, together. Only real ones count:
                // cursor overlays and floating agent panels are large or small sheets of clear glass.
                let hiding: Vec<(usize, Rect)> = wins
                    .iter()
                    .filter(|w| w.status != "Minimized")
                    .filter(|w| w.el.as_ref().and_then(|e| e.str_attr("AXSubrole")).is_some_and(|s| s == "AXStandardWindow" || s == "AXDialog"))
                    .map(|w| (w.depth, w.rect))
                    .collect();
                let mut targets: Vec<(&Win, Rect, Vec<Rect>)> = Vec::with_capacity(10);
                for w in visible {
                    let clip = w.rect.intersect(&region);
                    let over: Vec<Rect> = if Some(w.id) == fid {
                        Vec::new()
                    } else {
                        hiding.iter().filter(|(depth, _)| *depth < w.depth).map(|(_, r)| *r).collect()
                    };
                    if clip.empty() || ax::covered(clip, &over) || targets.len() >= 10 {
                        continue;
                    }
                    targets.push((w, clip, over));
                }
                let front_pid_opt = if o.window_handle.is_some() {
                    None
                } else {
                    fw.as_ref().map(|w| w.pid).or_else(sys::front_pid)
                };
                let front_app_name = front_pid_opt
                    .and_then(|pid| wins.iter().find(|w| w.pid == pid).map(|w| w.app.clone()))
                    .unwrap_or_default();
                let dock_pid_opt = if o.window_handle.is_some() { None } else { sys::dock_pid() };
                // Parallel per-window + menu bar + Dock AX traversal with per-window subtree cache
                // (unchanged background/foreground windows, menu bar, and Dock are served in <1ms from cache).
                let full_vals = crate::util::full_values();
                let (win_results, menu_nodes, dock_node) = std::thread::scope(|s| {
                    let win_handles: Vec<_> = targets
                        .into_iter()
                        .map(|(w, clip, over)| {
                            let id = w.id;
                            let is_focused = Some(w.id) == fid;
                            let wkey = ax::WindowCacheKey {
                                win_id: w.id,
                                pid: w.pid,
                                rect: w.rect,
                                clip,
                                full_values: full_vals,
                            };
                            (id, over, s.spawn(crate::util::carrying(move || {
                                if let Some(hit) = ax::get_cached_window_tree(&wkey, is_focused) {
                                    return hit;
                                }
                                let mut walk = Walk::new(clip, false, 0.0);
                                walk.deadline = deadline;
                                let n = ax::tree_of_with_role(w.el.as_ref().unwrap(), "window", &w.name(), Some("AXWindow"), &mut walk);
                                ax::put_cached_window_tree(wkey, cache_gen, n.clone(), walk.truncated);
                                (n, walk.truncated)
                            })))
                        })
                        .collect();
                    let menu_handle = front_pid_opt.map(|pid| {
                        let app_name = front_app_name.clone();
                        s.spawn(move || {
                            if let Some(cached_menu) = ax::get_cached_menubar(pid) {
                                return cached_menu;
                            }
                            let mut out = Vec::new();
                            let app = El::app(pid);
                            for c in app.els_attr("AXChildren") {
                                if c.role() == "AXMenuBar" {
                                    let mut walk = Walk::new(region, false, 0.0);
                                    walk.deadline = deadline + Duration::from_secs(1);
                                    walk.max_depth = 1;
                                    out.push(ax::tree_of_with_role(&c, "menu bar", &app_name, Some("AXMenuBar"), &mut walk));
                                }
                            }
                            ax::put_cached_menubar(pid, cache_gen, out.clone());
                            out
                        })
                    });
                    let dock_handle = dock_pid_opt.map(|dpid| {
                        s.spawn(move || {
                            if let Some(cached_dock) = ax::get_cached_dock(dpid) {
                                return cached_dock;
                            }
                            let dock = El::app(dpid);
                            let mut walk = Walk::new(region, false, 0.0);
                            walk.deadline = deadline + Duration::from_secs(1);
                            let n = ax::tree_of_with_role(&dock, "dock", "Dock", Some("AXApplication"), &mut walk);
                            let res = if n.children.is_empty() { None } else { Some(n) };
                            ax::put_cached_dock(dpid, cache_gen, res.clone());
                            res
                        })
                    });
                    let wr: Vec<_> = win_handles.into_iter().filter_map(|(id, over, h)| h.join().ok().map(|(n, t)| (id, over, n, t))).collect();
                    let mn = menu_handle.and_then(|h| h.join().ok()).unwrap_or_default();
                    let dn = dock_handle.and_then(|h| h.join().ok()).flatten();
                    (wr, mn, dn)
                });
                // An open menu is what gets acted on next, so it comes first. Read fresh each
                // time: menus open and close without any window changing.
                let menu_app = fw.as_ref().map(|w| w.pid).or_else(sys::front_pid);
                for menu in menu_app.map(|pid| ax::open_menus(&El::app(pid))).unwrap_or_default() {
                    let mut walk = Walk::new(Rect::huge(), false, 0.0);
                    walk.deadline = deadline + Duration::from_secs(1);
                    walk.max_depth = 1;
                    let mut shown = ax::tree_of_with_role(&menu, "open menu", "", Some("AXMenu"), &mut walk);
                    // The Option key versions of items sit hidden in the same spot, and
                    // Restart without its ellipsis restarts without asking. Offer what shows.
                    shown.children.dedup_by(|later, first| later.rect == first.rect);
                    root.children.push(shown);
                }
                let menus = root.children.len();
                let mut overs = Vec::with_capacity(win_results.len());
                for (id, over, mut n, trunc) in win_results {
                    truncated |= trunc;
                    if fw.as_ref().is_some_and(|w| w.id == id) {
                        ax::list_scrolled_out(&mut n);
                    }
                    root.children.push(n);
                    overs.push((id, over));
                }
                for n in menu_nodes {
                    root.children.push(n);
                }
                let has_dock = dock_node.is_some();
                if let Some(n) = dock_node {
                    root.children.push(n);
                }
                ax::assign_labels(&mut root, &mut labels);
                // One per branch of `root`, in the order pushed above.
                let mut scopes = vec![ax::MENU_SCOPE; menus];
                scopes.extend(overs.iter().map(|(id, _)| u64::from(*id)));
                scopes.resize(root.children.len() - usize::from(has_dock), ax::BAR_SCOPE);
                scopes.resize(root.children.len(), ax::DOCK_SCOPE);
                labels = ax::keep_ids(&ctx.labels, labels, &scopes, crate::agent::current_labels_generation(), &mut root);
                // The windows follow the menus, in the order of `overs`.
                for (win, (id, over)) in root.children.iter_mut().skip(menus).zip(overs) {
                    let gone = ax::drop_covered(win, &over);
                    if gone > 0 {
                        win.name = format!("{} [{gone} hidden behind other windows: window_handle={id} lists them]", win.name);
                    }
                }
                let mut budget = budget_lines;
                ax::render(&root, 0, &mut tree_txt, &mut budget);
                if budget == 0 {
                    tree_txt.push_str(&format!("\n... [truncated: reached the {budget_lines}-line output limit. Narrow the view with display=[..] or use_dom=True for a browser page]\n"));
                } else if truncated {
                    tree_txt.push_str("\n... [some windows were only partly read (element/time limit)]\n");
                }
            }
            let labels_arc = Arc::new(labels);
            ax::put_cached_snapshot(cache_key, cache_gen, tree_txt.clone(), labels_arc.clone());
            ctx.replace_labels_arc(labels_arc);
        }
    }
    if let Some(h) = pending_capture.take() {
        match h.join().unwrap_or_else(|_| Err("capture thread panicked".into())) {
            Ok((i, l)) => {
                image = Some(i);
                img_lines = l;
            }
            Err(e) => {
                img_lines = format!("Screenshot: image capture failed ({e}); the UI tree is listed instead.\n");
            }
        }
    }

    let mut t = String::with_capacity(tree_txt.len() + 2048);
    t.push_str(&format!("Cursor Position: ({}, {})\n", cur.0, cur.1));
    if !trusted {
        t.push_str(&format!("Accessibility: NOT GRANTED. {}\n", ax::permission_hint()));
    }
    t.push_str(&img_lines);
    if o.text_only {
        t.push_str("Screenshot: text mode (this client cannot see images). Every visible control and text is listed in the UI Tree below; pass an [id:N] as label= or its (x,y) as loc= to Click/Type/Scroll/Move. For a web page, call Snapshot with use_dom=true.\n");
    }
    t.push_str(&format!("Visible Displays: {}\n", sys::displays_line(&sel_owned)));
    t.push_str(&format!("System: macOS, {}; points; cmd is Command\n", sys::language()));
    if !use_ui_tree {
        t.push_str("UI Tree: Skipped for fast screenshot-only capture. Call Snapshot when you need interactive or scrollable elements.\n");
    }
    let hdr = ["Name", "Depth", "Status", "Width", "Height", "Handle"];
    t.push_str("\nFocused Window:\n");
    if focused.is_empty() {
        t.push_str("No active window found\n");
    } else {
        t.push_str(&table(&hdr, &win_rows(&focused)));
    }
    if !opened.is_empty() {
        t.push_str("\nOpened Windows:\n");
        t.push_str(&table(&hdr, &win_rows(&opened)));
    }
    if use_ui_tree {
        if o.use_vision && ctx.labels.iter().filter(|l| matches!(l.standing, ax::Standing::Listed)).count() <= 3 {
            let target_rect = fw
                .as_ref()
                .map(|w| super::ffi::CGRect {
                    origin: super::ffi::CGPoint { x: w.rect.left as f64, y: w.rect.top as f64 },
                    size: super::ffi::CGSize { width: w.rect.w().max(1) as f64, height: w.rect.h().max(1) as f64 },
                })
                .unwrap_or(super::ffi::CGRect {
                    origin: super::ffi::CGPoint { x: region.left as f64, y: region.top as f64 },
                    size: super::ffi::CGSize { width: region.w().max(1) as f64, height: region.h().max(1) as f64 },
                });
            if let Ok(vlabels) = super::look::scan_window_visual_labels(target_rect) {
                if !vlabels.is_empty() {
                    tree_txt.push_str("\n[Visual OCR Labels] (Canvas/Electron fallback; click with loc=\"#vN\" or loc=\"ocr:<text>\"):\n");
                    for (idx, (text, (vx, vy))) in vlabels.iter().enumerate() {
                        tree_txt.push_str(&format!("  #v{} \"{}\" @({},{})\n", idx + 1, text.replace('"', "'"), vx, vy));
                    }
                }
            }
        }
        t.push_str("\nUI Tree:\n");
        t.push_str(&tree_txt);
        t.push_str("\nlabel= takes [id:N]; loc= takes (x,y), ocr:<text> or #vN.\n");
    }
    let mut content = vec![json!({"type": "text", "text": t})];
    if let Some(i) = image {
        content.push(i);
    }
    Ok(content)
}

fn display_inventory() -> Value {
    Value::Array(
        sys::displays()
            .iter()
            .map(|d| {
                let (w, h) = (d.rect.w(), d.rect.h());
                json!({
                    "index": d.index,
                    "device": d.device,
                    "display_id": d.id,
                    "primary": d.primary,
                    "builtin": d.builtin,
                    "bounds": {"left": d.rect.left, "top": d.rect.top, "right": d.rect.right, "bottom": d.rect.bottom, "width": w, "height": h},
                    "work_area": {"left": d.work.left, "top": d.work.top, "right": d.work.right, "bottom": d.work.bottom, "width": d.work.w(), "height": d.work.h()},
                    "resolution": format!("{w}x{h}"),
                    "pixel_resolution": format!("{}x{}", d.pixels.0, d.pixels.1),
                    "orientation": if w >= h { "landscape" } else { "portrait" },
                    "rotation": d.rotation,
                    "refresh_hz": d.refresh,
                    "effective_dpi": (96.0 * d.scale).round() as i64,
                    "scale": d.scale,
                    "coordinate_units": "points",
                })
            })
            .collect(),
    )
}

// ---------------------------------------------------------------- input tools

struct Target {
    pt: (i32, i32),
    el: Option<El>,
    label_idx: Option<usize>,
    label_name: Option<String>,
}

/// A file as the MCP block a model takes in directly: sound and pictures as
/// themselves, video and PDF as a resource that says its type.
fn native_media(path: &str) -> R<Vec<Value>> {
    const MOST: u64 = 8 << 20;
    let mime = match path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        _ => return Err("engine='native' takes a sound, picture, video or PDF file.".into()),
    };
    if crate::privacy::global().match_sensitive_name(path).is_some() {
        return Err("That file looks private and is not attached.".into());
    }
    let size = std::fs::metadata(path).map_err(|e| format!("failed to read file '{path}': {e}"))?.len();
    if size > MOST {
        return Err(format!("{path} is {} MB; engine='native' takes up to 8 MB.", size >> 20));
    }
    let raw = std::fs::read(path).map_err(|e| format!("failed to read file '{path}': {e}"))?;
    let data = base64::engine::general_purpose::STANDARD.encode(raw);
    let block = match mime.split('/').next() {
        Some(kind @ ("audio" | "image")) => json!({"type": kind, "data": data, "mimeType": mime}),
        _ => json!({"type": "resource", "resource": {"uri": format!("file://{path}"), "mimeType": mime, "blob": data}}),
    };
    Ok(vec![json!({"type": "text", "text": format!("{path} ({} KB, {mime}), attached as it is.", size.div_ceil(1024))}), block])
}

fn label_anchor_rect(lb: &ax::Label) -> crate::pilot::anchor::AnchorRect {
    if let Some([x, y, w, h]) = lb.rect {
        crate::pilot::anchor::AnchorRect::new(f64::from(x), f64::from(y), f64::from(w.max(1)), f64::from(h.max(1)))
    } else {
        crate::pilot::anchor::AnchorRect::new(f64::from(lb.pt.0 - 8), f64::from(lb.pt.1 - 8), 16.0, 16.0)
    }
}

/// Attempts self-healing semantic anchor recovery (`AF-04`) when a label ID
/// shifted, went stale, or drifted in role. Enforces strict `canonical_role`
/// equality + `margin >= 0.12` refusal so symmetric controls never mis-fire.
fn try_heal_label(ctx: &Ctx, stale_idx: usize) -> Result<Target, String> {
    use crate::pilot::anchor::{
        canonical_role, capture_hybrid_anchor, resolve_hybrid, AnchorElement, AnchorRect,
        HybridResolveResult,
    };
    let stale = &ctx.labels[stale_idx];
    let mut scope_els = Vec::new();
    let mut target_pos = None;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (i, lb) in ctx.labels.iter().enumerate() {
        if lb.scope != stale.scope {
            continue;
        }
        let r = label_anchor_rect(lb);
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.w);
        max_y = max_y.max(r.y + r.h);
        if i == stale_idx {
            target_pos = Some(scope_els.len());
        }
        scope_els.push(AnchorElement {
            id: i as u64,
            role: if lb.kind.is_empty() {
                lb.el.as_ref().map(|e| e.role()).unwrap_or_default()
            } else {
                lb.kind.clone()
            },
            name: lb.name.clone(),
            rect: r,
        });
    }
    let Some(tpos) = target_pos else {
        return Err(format!("stale_label_ref: Element [id:{stale_idx}] has no scope anchor."));
    };
    let win_rect = AnchorRect::new(
        if min_x.is_finite() { min_x } else { 0.0 },
        if min_y.is_finite() { min_y } else { 0.0 },
        (max_x - min_x).max(200.0),
        (max_y - min_y).max(200.0),
    );
    let anchor = capture_hybrid_anchor(win_rect, tpos, &scope_els);
    let candidates: Vec<AnchorElement> = ctx
        .labels
        .iter()
        .enumerate()
        .filter(|(i, lb)| *i != stale_idx && lb.scope == stale.scope && matches!(lb.standing, ax::Standing::Listed))
        .filter_map(|(i, lb)| {
            let live_rect = lb
                .el
                .as_ref()
                .and_then(El::frame)
                .filter(|r| !r.empty())
                .map(|r| AnchorRect::new(f64::from(r.left), f64::from(r.top), f64::from(r.w().max(1)), f64::from(r.h().max(1))))
                .unwrap_or_else(|| label_anchor_rect(lb));
            let live_role = lb
                .el
                .as_ref()
                .map(|e| e.role())
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| lb.kind.clone());
            if canonical_role(&live_role).is_empty() {
                return None;
            }
            Some(AnchorElement {
                id: i as u64,
                role: live_role,
                name: lb.name.clone(),
                rect: live_rect,
            })
        })
        .collect();
    match resolve_hybrid(&anchor, win_rect, &candidates, 0.60, 0.12) {
        HybridResolveResult::Healed { id: healed_u64, .. } => {
            let healed_idx = healed_u64 as usize;
            let lb = &ctx.labels[healed_idx];
            let pt = lb.el.as_ref().map_or(lb.pt, |el| ax::where_now(el, lb.pt));
            Ok(Target {
                pt,
                el: lb.el.clone(),
                label_idx: Some(healed_idx),
                label_name: Some(lb.name.clone()),
            })
        }
        HybridResolveResult::Refused { reason, .. } => Err(format!(
            "stale_label_ref: Element [id:{stale_idx}] is no longer on screen or drifted ({reason}). Nothing was sent. Refresh Snapshot."
        )),
    }
}

/// The element an id stands for, if it is still on screen (with `AF-04` self-healing).
fn labelled(ctx: &Ctx, id: i64) -> R<Target> {
    let idx = usize::try_from(id).ok().filter(|i| *i < ctx.labels.len()).ok_or_else(|| {
        format!("Failed to find element with label {id}: run Snapshot first (known labels: 0..{})", ctx.labels.len())
    })?;
    let lb = &ctx.labels[idx];
    let pt = match &lb.standing {
        ax::Standing::Listed => {
            if let Some(el) = &lb.el {
                let live_role = el.role();
                if !live_role.is_empty()
                    && !lb.kind.is_empty()
                    && crate::pilot::anchor::canonical_role(&live_role)
                        != crate::pilot::anchor::canonical_role(&lb.kind)
                {
                    return try_heal_label(ctx, idx);
                }
                ax::where_now(el, lb.pt)
            } else {
                lb.pt
            }
        }
        ax::Standing::Off => lb.el.as_ref().and_then(ax::bring_into_view).ok_or_else(|| {
            format!("Element [id:{id}] is scrolled out of sight and did not scroll back. Nothing was sent. Use Scroll, then a new Snapshot.")
        })?,
        // Not looked at lately, so ask it where it is, if it still answers; else self-heal.
        ax::Standing::Elsewhere => match lb
            .el
            .as_ref()
            .filter(|e| !e.role().is_empty())
            .and_then(El::frame)
            .filter(|r| !r.empty())
            .map(|r| r.center())
        {
            Some(p) => p,
            None => return try_heal_label(ctx, idx),
        },
        ax::Standing::Gone(_) => return try_heal_label(ctx, idx),
    };
    Ok(Target { pt, el: lb.el.clone(), label_idx: Some(idx), label_name: Some(lb.name.clone()) })
}

fn resolve_opts(ctx: &Ctx, a: &Value, loc_key: &str, label_key: &str, allow_text_lookup: bool) -> R<Target> {
    if let Some(l) = arg_i64(a, label_key) {
        return labelled(ctx, l);
    }
    if let Some(loc_str) = a.get(loc_key).and_then(|v| v.as_str()).map(str::trim) {
        if loc_str.starts_with("som:") || loc_str.starts_with("SOM:") {
            let (sw, sh) = sys::displays()
                .into_iter()
                .next()
                .map(|d| (d.rect.w().max(640), d.rect.h().max(480)))
                .unwrap_or((1440, 900));
            if let Some([sx, sy]) = crate::targeting::resolve_som_ref(loc_str, sw, sh, 8, 6) {
                return Ok(Target {
                    pt: (sx, sy),
                    el: None,
                    label_idx: None,
                    label_name: Some(loc_str.to_string()),
                });
            }
        }
        if let Some(query) = loc_str
            .strip_prefix("ocr:")
            .or_else(|| loc_str.strip_prefix("OCR:"))
        {
            let (pt, matched) = super::look::find_or_scan_ocr_target(query)?;
            return Ok(Target {
                pt,
                el: None,
                label_idx: None,
                label_name: Some(matched),
            });
        }
        if loc_str.starts_with("#v") || loc_str.starts_with("#V") {
            let (pt, matched) = super::look::resolve_visual_label(loc_str)
                .ok_or_else(|| format!("Visual OCR label '{loc_str}' not found; run Snapshot first"))?;
            return Ok(Target {
                pt,
                el: None,
                label_idx: None,
                label_name: Some(matched),
            });
        }
    }
    if let Some(lbl_str) = a.get(label_key).and_then(|v| v.as_str()).map(str::trim) {
        if lbl_str.starts_with("#v") || lbl_str.starts_with("#V") {
            let (pt, matched) = super::look::resolve_visual_label(lbl_str)
                .ok_or_else(|| format!("Visual OCR label '{lbl_str}' not found; run Snapshot first"))?;
            return Ok(Target {
                pt,
                el: None,
                label_idx: None,
                label_name: Some(matched),
            });
        }
    }
    if let Some(p) = parse_point(a.get(loc_key)) {
        return Ok(Target { pt: p, el: None, label_idx: None, label_name: None });
    }
    if allow_text_lookup {
        if let Some(needle) = a.get("text").or_else(|| a.get("name")).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            let front_app = sys::focused_window_light().map(|w| w.app).unwrap_or_default();
            let (sw, sh) = sys::displays()
                .into_iter()
                .next()
                .map(|d| (d.rect.w().max(640), d.rect.h().max(480)))
                .unwrap_or((1440, 900));
            let matched_label_idx = std::cell::Cell::new(None);
            let nl = needle.to_ascii_lowercase();
            let cascade = crate::targeting::resolve_target_cascade_with_grounder(
                crate::targeting::global_targeting(),
                &front_app,
                needle,
                None,
                |_q| {
                    let hit = ctx.labels.iter().enumerate().find(|(_, lb)| {
                        lb.name.to_ascii_lowercase().contains(&nl)
                            || lb.el.as_ref().map(|e| {
                                let title = e.str_attr("AXTitle").unwrap_or_default().to_ascii_lowercase();
                                let desc = e.str_attr("AXDescription").unwrap_or_default().to_ascii_lowercase();
                                title.contains(&nl) || desc.contains(&nl)
                            }).unwrap_or(false)
                    });
                    if let Some((idx, lb)) = hit {
                        matched_label_idx.set(Some(idx));
                        (ctx.labels.len(), Some(([lb.pt.0, lb.pt.1], lb.name.clone())))
                    } else {
                        (ctx.labels.len(), None)
                    }
                },
                |q| {
                    if let Some(pt) = crate::targeting::resolve_som_ref(q, sw, sh, 8, 6) {
                        return Some((pt, q.to_string()));
                    }
                    super::look::find_or_scan_ocr_target(q)
                        .ok()
                        .map(|((x, y), matched)| ([x, y], matched))
                },
                |q| {
                    crate::grounder::query_pointer_grounder_env(q, None)
                        .map(|pt| (pt, format!("grounder:{q}")))
                },
                |q| {
                    let ql = q.to_ascii_lowercase();
                    let toks: Vec<&str> = ql.split_whitespace().filter(|w| w.len() >= 2).collect();
                    if toks.is_empty() {
                        return None;
                    }
                    ctx.labels.iter().enumerate().find_map(|(idx, lb)| {
                        let ln = lb.name.to_ascii_lowercase();
                        let hits = toks.iter().filter(|t| ln.contains(**t)).count();
                        if hits * 100 >= toks.len() * 60 {
                            matched_label_idx.set(Some(idx));
                            Some(([lb.pt.0, lb.pt.1], lb.name.clone()))
                        } else {
                            None
                        }
                    })
                },
            );
            if let Some(res) = cascade {
                let hit_idx = matched_label_idx.get();
                // A name that matched something in the list is reached the same way its id is.
                if let Some(i) = hit_idx.filter(|i| ctx.labels.get(*i).is_some_and(|l| matches!(l.standing, ax::Standing::Off))) {
                    return labelled(ctx, i as i64);
                }
                let el = hit_idx.and_then(|i| ctx.labels.get(i)).and_then(|lb| lb.el.clone());
                return Ok(Target {
                    pt: (res.point[0], res.point[1]),
                    el,
                    label_idx: hit_idx,
                    label_name: Some(res.target_ref),
                });
            }
        }
    }
    if allow_text_lookup {
        Err(format!("Either {loc_key}, {label_key}, or text must be provided."))
    } else {
        Err(format!("Either {loc_key} or {label_key} must be provided."))
    }
}

fn resolve(ctx: &Ctx, a: &Value, loc_key: &str, label_key: &str) -> R<Target> {
    resolve_opts(ctx, a, loc_key, label_key, true)
}

/// Hard-refused non-editable chrome/navigation roles that `Type` must never click.
fn is_non_editable_role(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXLink"
            | "AXTab"
            | "AXRadioButton"
            | "AXMenuItem"
            | "AXMenuBarItem"
            | "AXToolbar"
            | "AXCheckBox"
    )
}

/// Editable or editable-container roles allowed as `Type` targets.
fn is_allowed_type_role(role: &str, value_settable: bool, editable_attr: bool) -> bool {
    if value_settable || editable_attr {
        return true;
    }
    matches!(
        role,
        "AXTextField"
            | "AXTextArea"
            | "AXSearchField"
            | "AXComboBox"
            | "AXSecureTextField"
            | "AXWebArea"
            | "AXGroup"
    )
}

/// Resolves live coordinates for a `Type` target from its live `AXPosition`/`AXSize` frame,
/// rejecting stale/vanished `label` elements whose live role is empty and frame is unavailable.
fn resolve_live_type_point(
    cached_pt: (i32, i32),
    label_idx: Option<usize>,
    live_role: &str,
    live_frame: Option<Rect>,
) -> R<(i32, i32)> {
    if let Some(r) = live_frame.filter(|r| !r.empty()) {
        return Ok(r.center());
    }
    if let Some(idx) = label_idx {
        if live_role.is_empty() {
            return Err(format!(
                "Refused to Type into stale label #{idx} (element moved or no longer exists) - call Snapshot or Browser(fill) instead"
            ));
        }
    }
    Ok(cached_pt)
}

/// Validates that a `Type` target is editable before clicking or sending keys.
/// Hard-refuses non-editable chrome/navigation controls (such as browser bookmarks, tabs, or
/// buttons) so `Type` can never accidentally click a bookmark or close button.
fn validate_type_target_role(
    role: &str,
    title: &str,
    label_idx: Option<usize>,
    pt: (i32, i32),
    value_settable: bool,
    editable_attr: bool,
) -> R<()> {
    let target_desc = match label_idx {
        Some(idx) => format!("label #{idx}"),
        None => format!("({},{})", pt.0, pt.1),
    };
    let title_part = if title.trim().is_empty() {
        String::new()
    } else {
        format!(" {:?}", title.trim())
    };
    if is_non_editable_role(role) {
        return Err(format!(
            "Refused to Type into non-editable {target_desc} ({role}{title_part}) at ({},{}). {TYPE_ELSEWHERE}",
            pt.0, pt.1
        ));
    }
    if role == "AXStaticText" && !value_settable && !editable_attr {
        return Err(format!(
            "Refused to Type into non-editable {target_desc} ({role}{title_part}) at ({},{}). {TYPE_ELSEWHERE}",
            pt.0, pt.1
        ));
    }
    if !role.is_empty() && !is_allowed_type_role(role, value_settable, editable_attr) {
        return Err(format!(
            "Refused to Type into non-editable {target_desc} ({role}{title_part}) at ({},{}). {TYPE_ELSEWHERE}",
            pt.0, pt.1
        ));
    }
    Ok(())
}

// ------------------------------------------------ verify-after-act helpers

fn is_texty(role: &str) -> bool {
    matches!(role, "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXSecureTextField")
}

/// The text field at/around `el` (itself or a near ancestor) with a readable string value.
fn field_of(el: &El) -> Option<El> {
    ax::ancestors(el.clone(), 2).into_iter().find(|e| is_texty(&e.role()) && e.str_attr("AXValue").is_some())
}

/// The number spinners of the date or time field at or around `el`, in the
/// order the field shows them.
/// A click at a named element lands on whatever is drawn on top of it there.
fn clear_of(el: Option<&El>, x: i32, y: i32) -> R<()> {
    if el.is_some_and(|el| ax::in_the_way(el, x, y)) {
        return Err("A popup or another window is over it, so nothing was clicked. Snapshot shows it: use it or close it first.".into());
    }
    Ok(())
}

fn date_parts(el: &El) -> Option<Vec<El>> {
    let area = ax::ancestors(el.clone(), 3).into_iter().find(|e| e.role() == "AXDateTimeArea")?;
    fn spinners(el: &El, depth: u8, out: &mut Vec<El>) {
        for c in el.els_attr("AXChildren") {
            if c.role() == "AXIncrementor" { out.push(c) } else if depth > 0 { spinners(&c, depth - 1, out) }
        }
    }
    let mut parts = Vec::new();
    spinners(&area, 4, &mut parts);
    (!parts.is_empty()).then_some(parts)
}

/// Is this the number for one part, not a whole date?
fn one_part(text: &str) -> bool {
    (1..=4).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

/// The spinners `text` is for: the one named, when the text is just its number,
/// else all of the field's.
fn date_spinners(el: &El, text: &str) -> Option<Vec<El>> {
    let all = date_parts(el)?;
    Some(if one_part(text) && el.role() == "AXIncrementor" { vec![el.clone()] } else { all })
}

/// What each part of a date or time field should be given, in the order the
/// field shows them. A date written 2027-03-02 is reordered to fit. None when
/// the text cannot be told apart into those parts.
fn date_segments(text: &str, order: &[String]) -> Option<Vec<String>> {
    let mut words: Vec<String> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let names: Vec<String> = order.iter().map(|n| n.to_ascii_lowercase()).collect();
    if words.len() == 3 && words.len() == names.len() && words[0].len() == 4 && words.iter().all(|w| digits(w)) {
        let pick = |n: &str| match n { "year" => Some(words[0].clone()), "month" => Some(words[1].clone()), "day" => Some(words[2].clone()), _ => None };
        return names.iter().map(|n| pick(n)).collect();
    }
    // 03022027 with no separators, cut to the widths the parts have.
    if words.len() == 1 && digits(&words[0]) && words[0].len() == 8 && names.len() == 3 {
        let (all, mut at) = (words[0].clone(), 0);
        words = names.iter().map(|n| {
            let wide = if n == "year" { 4 } else { 2 };
            let part = all.get(at..at + wide).unwrap_or("").to_string();
            at += wide;
            part
        }).collect();
    }
    (words.len() == names.len() && words.iter().all(|w| !w.is_empty())).then_some(words)
}

fn type_date(parts: &[El], text: &str, enter: bool, bg: bool) -> R<String> {
    let order: Vec<String> = parts.iter().map(el_name).collect();
    let given = date_segments(text, &order)
        .ok_or_else(|| format!("[FAILED: wrong_value] this field has the parts {}. Give a date as YYYY-MM-DD.", order.join(", ")))?;
    let pid = parts[0].pid();
    record_last_target_pid(pid);
    // Each part is focused and given its own keys: not every field moves on by itself.
    // A web page moves focus a moment after it is asked, and keys sent before it has
    // are lost, so each step waits until the field says it took the last one.
    for (part, keys) in parts.iter().zip(&given) {
        let focused = || part.bool_attr("AXFocused").filter(|f| *f);
        let asked = part.set_bool("AXFocused", true).is_ok() && super::excel::wait(150, focused).is_ok();
        if !asked {
            let (x, y) = part.frame().filter(|r| !r.empty()).map(|r| r.center())
                .ok_or("[FAILED: no_effect] a part of the date field has no place on screen")?;
            clear_of(Some(part), x, y)?;
            if bg { input::click_to_pid(pid, x, y, "left", 1); } else { input::click(x, y, "left", 1); }
            let _ = super::excel::wait(250, focused);
        }
        std::thread::sleep(Duration::from_millis(40));
        if bg { input::press_to_pid(pid, keys)?; } else { input::press_text(keys); }
        match keys.parse::<f64>() {
            Ok(want) => { let _ = super::excel::wait(250, || part.f64_attr("AXValue").filter(|v| *v == want)); }
            Err(_) => std::thread::sleep(Duration::from_millis(40)),
        }
    }
    // AM and PM have no number to compare.
    let holds = |now: &[Option<f64>]| given.iter().zip(now).all(|(k, n)| k.parse::<f64>().map_or(true, |w| *n == Some(w)));
    let read = || parts.iter().map(|p| p.f64_attr("AXValue")).collect::<Vec<_>>();
    let now = super::excel::wait(400, || Some(read()).filter(|n| holds(n))).unwrap_or_else(|_| read());
    let shown = order.iter().zip(&now)
        .map(|(n, v)| v.map_or_else(|| format!("{n} ?"), |v| format!("{n} {v}")))
        .collect::<Vec<_>>().join(", ");
    if !holds(&now) {
        return Err(format!("[FAILED: wrong_value] the date field reads {shown}, not what was typed. Look before going on."));
    }
    if enter {
        if bg { input::shortcut_to_pid(pid, "return")?; } else { input::shortcut("return")?; }
    }
    Ok(format!("Typed into a date field. It now reads {shown} [verified: date parts read back]"))
}

/// A file's name in a Finder list. It shows a value but takes no focus, and
/// writing into it changes the picture and not the file.
fn finder_name(f: &El, pid: i32) -> bool {
    f.role() == "AXTextField"
        && f.actions().iter().any(|a| a == "AXOpen")
        && !f.settable("AXFocused")
        && f.str_attr("AXFilename").is_some()
        && El::app(pid).str_attr("AXTitle").as_deref() == Some("Finder")
}

/// The name that typing `text` should give a file shown as `shown`, where
/// Finder has selected `selected` (the name without its extension) for typing
/// over, and `hidden` is an extension the list does not show.
fn new_file_name(shown: &str, selected: &str, hidden: &str, text: &str, clear: bool, caret: &str) -> String {
    let text = text.strip_suffix(hidden).filter(|t| !hidden.is_empty() && !t.is_empty()).unwrap_or(text);
    let rest = shown.strip_prefix(selected).unwrap_or("");
    match caret {
        _ if clear => text.to_string(),
        "start" => format!("{text}{shown}"),
        "end" => format!("{}{text}{rest}", &shown[..shown.len() - rest.len()]),
        // A name with its own extension replaces the whole name.
        _ if text.contains('.') => text.to_string(),
        _ => format!("{text}{rest}"),
    }
}

/// Renames a file the way a person does: pick it, press Return, type, press
/// Return. All of it goes to Finder alone, so the owner keeps their keyboard.
/// Its failures are never `no_effect`: Finder asking a question changes the
/// window, and that must not read as a rename that happened.
fn rename_in_finder(pid: i32, field: &El, text: &str, clear: bool, caret: &str) -> R<String> {
    let shown = field.str_attr("AXValue").ok_or("[FAILED: not_renamed] this name cannot be read")?;
    let real = field.str_attr("AXFilename").unwrap_or_else(|| shown.clone());
    let hidden = real.strip_prefix(&shown).unwrap_or("").to_string();
    ax::select_item(field).ok_or("[FAILED: not_renamed] this file cannot be picked here")??;
    crate::interrupt::check_interrupt()?;
    input::shortcut_to_pid(pid, "return")?;
    let editing = || focused_el(pid).filter(|g| g.role() == "AXTextField" && g.str_attr("AXValue").as_deref() == Some(shown.as_str()));
    let editor = super::excel::wait(600, editing)
        .map_err(|_| "[FAILED: not_renamed] Finder did not open this name for editing. Nothing was renamed.")?;
    let selected = editor.str_attr("AXSelectedText").unwrap_or_else(|| shown.clone());
    let new = new_file_name(&shown, &selected, &hidden, text, clear, caret);
    let written = new != shown
        && editor.set_str("AXValue", &new).is_ok()
        && editor.str_attr("AXValue").as_deref() == Some(new.as_str());
    if !written {
        input::shortcut_to_pid(pid, "escape")?;
        return Err("[FAILED: not_renamed] the new name was not taken. Nothing was renamed.".into());
    }
    crate::interrupt::check_interrupt()?;
    input::shortcut_to_pid(pid, "return")?;
    let expected = format!("{new}{hidden}");
    let renamed = || field.str_attr("AXFilename").filter(|f| *f == expected || *f == new);
    let now = super::excel::wait(1200, renamed)
        .map_err(|_| "[FAILED: not_renamed] the file still has its old name. Finder may be asking about the new one; look before trying again.")?;
    Ok(format!("Renamed {real} to {now} [verified: Finder's file is now {now}]"))
}

/// What sits on a spot, so a click that did nothing says why.
fn holds(el: Option<&El>) -> String {
    let Some(el) = el else { return String::new() };
    let who = sys::owner_of(el.pid()).unwrap_or_else(|| "another app".into());
    let name = el_name(el);
    let name = if name.is_empty() { name } else { format!(" \"{name}\"") };
    format!(" The point holds a {}{name} of {who}.", el.role().trim_start_matches("AX"))
}

fn el_name(e: &El) -> String {
    for k in ["AXDescription", "AXTitle", "AXPlaceholderValue", "AXHelp"] {
        if let Some(s) = e.str_attr(k).filter(|s| !s.trim().is_empty()) {
            return s;
        }
    }
    e.el_attr("AXTitleUIElement").and_then(|t| t.str_attr("AXValue")).unwrap_or_default()
}

/// Every line of a rich editor, in order. Mail bodies nest well past two
/// levels and run past sixteen blocks, and a short read looks like a failed one.
fn static_text(e: &El, depth: u8, left: &mut u32, out: &mut String) {
    for child in e.els_attr("AXChildren") {
        if *left == 0 { return; }
        *left -= 1;
        if child.role() == "AXStaticText" {
            if let Some(t) = child.str_attr("AXValue") { out.push_str(&t); }
        } else if depth > 0 {
            static_text(&child, depth - 1, left, out);
        }
    }
}

/// Holds nothing at all, not even a picture or a table that replacing the value
/// would throw away.
fn bare(e: &El, depth: u8) -> bool {
    e.els_attr("AXChildren").iter().all(|child| match child.role().as_str() {
        "AXStaticText" => child.str_attr("AXValue").is_none_or(|t| t.is_empty()),
        "AXGroup" => depth > 0 && bare(child, depth - 1),
        _ => false,
    })
}

fn field_state(e: &El) -> Option<crate::tools::FieldState> {
    let mut value = e.str_attr("AXValue")?;
    if value.is_empty() && e.role() == "AXTextArea" {
        // Web contenteditable divs often report AXValue="" while placing text in child AXStaticText nodes.
        let (mut text, mut left) = (String::new(), 800);
        static_text(e, 12, &mut left, &mut text);
        if !text.is_empty() {
            value = text;
        }
    }
    let sub = e.str_attr("AXSubrole").unwrap_or_default();
    let kind = e.str_attr("AXRoleDescription").unwrap_or_else(|| e.role());
    Some(crate::tools::FieldState { name: el_name(e), password: sub == "AXSecureTextField" || e.role() == "AXSecureTextField", kind, value })
}

fn is_electron_like(app: &str) -> bool {
    let a = app.to_lowercase();
    ["electron", "code", "cursor", "slack", "discord", "claude", "notion", "linear", "figma", "obsidian", "teams", "postman"]
        .iter()
        .any(|k| a == *k || a.starts_with(&format!("{k} ")) || a.contains("electron"))
}

fn in_web(el: &El) -> bool {
    let mut cur = Some(el.clone());
    for _ in 0..60 {
        let Some(e) = cur else { return false };
        match e.role().as_str() {
            "AXWebArea" => return true,
            "AXWindow" | "AXApplication" => return false,
            _ => {}
        }
        cur = e.parent();
    }
    false
}

fn window_title_of(el: &El) -> String {
    if let Some(t) = el.el_attr("AXWindow").and_then(|w| w.str_attr("AXTitle")) {
        return t;
    }
    let mut cur = el.parent();
    for _ in 0..80 {
        let Some(e) = cur else { break };
        if e.role() == "AXWindow" {
            return e.str_attr("AXTitle").unwrap_or_default();
        }
        cur = e.parent();
    }
    String::new()
}

fn all_selected(pid: i32) -> bool {
    focused_el(pid).is_some_and(|f| matches!((f.str_attr("AXSelectedText"), f.str_attr("AXValue")), (Some(picked), Some(all)) if !all.is_empty() && picked == all))
}

fn focused_el(pid: i32) -> Option<El> {
    El::app(pid).el_attr("AXFocusedUIElement")
}

/// Which option the words mean: the same name, else the only one that starts
/// with them, else the only one that contains them. Never a guess between two.
fn match_option(wanted: &str, names: &[String]) -> Option<usize> {
    let wanted = wanted.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let names: Vec<String> = names.iter().map(|n| n.trim().to_lowercase()).collect();
    if let Some(same) = names.iter().position(|n| *n == wanted) {
        return Some(same);
    }
    let rules: [fn(&str, &str) -> bool; 2] = [|n, w| n.starts_with(w), |n, w| n.contains(w)];
    for fits in rules {
        let hits: Vec<usize> = (0..names.len()).filter(|i| fits(&names[*i], &wanted)).collect();
        match hits.as_slice() {
            [] => continue,
            [only] => return Some(*only),
            _ => return None,
        }
    }
    None
}

fn menu_items(of: &El, depth: u8, found: &mut Vec<(String, El)>) {
    for child in of.els_attr("AXChildren") {
        if child.role() == "AXMenuItem" {
            let name = el_name(&child);
            if !name.trim().is_empty() {
                found.push((name, child));
            }
        } else if depth > 0 {
            menu_items(&child, depth - 1, found);
        }
    }
}

/// The items of the menu a dropdown opened. A native one hangs under its
/// button. A browser's hangs elsewhere, so ask what has focus and what lies on top.
fn open_items(button: &El, pid: i32) -> Option<Vec<(String, El)>> {
    let mut found = Vec::new();
    menu_items(button, 2, &mut found);
    if found.is_empty() {
        let over = button
            .frame()
            .and_then(|r| {
                let (x, y) = r.center();
                ax::element_at(x, y).ok()
            })
            .filter(|e| e.pid() == pid);
        for start in [focused_el(pid), over].into_iter().flatten() {
            let holder = match start.role().as_str() {
                "AXMenuItem" => start.parent(),
                "AXMenu" => Some(start),
                _ => None,
            };
            if let Some(holder) = holder {
                menu_items(&holder, 1, &mut found);
            }
            if !found.is_empty() {
                break;
            }
        }
    }
    (!found.is_empty()).then_some(found)
}

/// Picks from a dropdown by name: open it, press the matching option and read
/// the new value back. Keys sent to a closed pop up button go nowhere.
fn choose_option(menu: &El, wanted: &str) -> R<String> {
    let name = el_name(menu);
    let now = || menu.str_attr("AXValue").unwrap_or_default().trim().to_string();
    if now().eq_ignore_ascii_case(wanted.trim()) {
        return Ok(format!("\"{}\" is already chosen in \"{name}\". [verified: value]", now()));
    }
    let pid = menu.pid();
    record_last_target_pid(pid);
    let press = || {
        let _ = menu.perform("AXPress");
    };
    let click = || {
        if let Some((x, y)) = menu.frame().map(|r| r.center()) {
            input::click_to_pid(pid, x, y, "left", 1);
        }
    };
    let listed = || open_items(menu, pid);
    // Press first: it opens the menu whether or not the window is in front. A
    // posted click covers a dropdown that ignores the press.
    press();
    let items = match super::excel::wait(500, listed) {
        Ok(items) => items,
        Err(_) => {
            crate::interrupt::check_interrupt()?;
            click();
            super::excel::wait(900, listed).map_err(|_| {
                let role = |e: Option<El>| e.map_or_else(|| "nothing".into(), |e| e.role());
                let over = menu.frame().and_then(|r| {
                    let (x, y) = r.center();
                    ax::element_at(x, y).ok()
                });
                format!(
                    "[FAILED: not_chosen] the dropdown did not open; nothing was chosen (focus: {}, on top: {} of {})",
                    role(focused_el(pid)),
                    over.as_ref().map_or_else(|| "nothing".into(), |e| e.role()),
                    if over.is_some_and(|e| e.pid() == pid) { "this app" } else { "another app" },
                )
            })?
        }
    };
    let names: Vec<String> = items.iter().map(|(n, _)| n.clone()).collect();
    let Some(at) = match_option(wanted, &names) else {
        let _ = input::shortcut_to_pid(pid, "escape");
        let listed = names.iter().take(30).cloned().collect::<Vec<_>>().join(", ");
        return Err(format!("[FAILED] no single option matches \"{wanted}\". The options are: {listed}").into());
    };
    items[at].1.perform("AXPress")?;
    let chosen = names[at].trim();
    super::excel::wait(900, || (now() == chosen).then_some(()))
        .map_err(|_| format!("[FAILED: no_effect] pressed \"{chosen}\" but \"{name}\" still reads \"{}\"", now()))?;
    Ok(format!("Chose \"{chosen}\" in \"{name}\". [verified: value]"))
}

fn field_has_focus(f: &El, pid: i32) -> bool {
    focused_el(pid).is_some_and(|g| super::excel::editor_matches(f, &g))
}

fn checked_return(pid: i32, field: &El, background: bool) -> R<()> {
    crate::interrupt::check_interrupt()?;
    if !field_has_focus(field, pid) || (!background && sys::front_pid() != Some(pid)) {
        return Err("focus changed, Return withheld".into());
    }
    let pre = ActionEffectSnapshot::capture(pid, field.frame().map(|r|r.center()).unwrap_or_default(), Some(field));
    if !field_has_focus(field,pid) {return Err("editor lost focus before Return".into());}
    // In a file box AXConfirm only drops the field's focus; the key is what acts.
    if ax::keys_pid(pid) == pid && field.actions().iter().any(|act|act=="AXConfirm") {
        field.perform("AXConfirm")?;
    } else {
        input::shortcut_to_pid(pid,"return")?;
    }
    if ActionEffectVerifier::probe_delta(&pre, Duration::from_millis(140))?.is_none() {
        return Err("[FAILED: no_effect] commit unconfirmed, check target before retry".into());
    }
    Ok(())
}

/// Clicks to focus the field and waits until it has keyboard focus (never types into the wrong place).
fn focus_field(x: i32, y: i32, field: Option<&El>, pid: i32) -> R<()> {
    if let Some(f) = field.filter(|f| ax::in_the_way(f, x, y)) {
        let _ = f.set_bool("AXFocused", true);
        return super::excel::wait(250, || field_has_focus(f, pid).then_some(()))
            .map_err(|_| format!("something is in front of the field at ({x},{y}), so nothing was typed"));
    }
    input::click(x, y, "left", 1);
    let Some(f) = field else {
        std::thread::sleep(Duration::from_millis(20));
        return Ok(());
    };
    if field_has_focus(f, pid) {
        return Ok(());
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(5));
        if field_has_focus(f, pid) {
            std::thread::sleep(Duration::from_millis(5));
            return Ok(());
        }
    }
    let _ = f.set_bool("AXFocused", true);
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_millis(80) {
        std::thread::sleep(Duration::from_millis(5));
        if field_has_focus(f, pid) {
            return Ok(());
        }
    }
    Err(format!("the field at ({x},{y}) did not take keyboard focus, so nothing was typed (is a dialog or another window in front?)"))
}

const CLEAR_SETTLE_NATIVE: Duration = Duration::from_millis(35);
const CLEAR_SETTLE_WEB: Duration = Duration::from_millis(45);

#[derive(Debug, Clone, Copy)]
struct ReadbackTiming {
    initial_wait: Duration,
    poll_interval: Duration,
    stable_window: Duration,
    max_wait: Duration,
}

impl ReadbackTiming {
    const fn for_target(web: bool) -> Self {
        if web {
            Self {
                initial_wait: Duration::from_millis(35),
                poll_interval: Duration::from_millis(10),
                stable_window: Duration::from_millis(120),
                max_wait: Duration::from_millis(450),
            }
        } else {
            Self {
                initial_wait: Duration::from_millis(15),
                poll_interval: Duration::from_millis(10),
                stable_window: Duration::from_millis(50),
                max_wait: Duration::from_millis(180),
            }
        }
    }
}

/// Polls AXValue readback until it matches `exp`, or stabilizes across consecutive reads for at
/// least `timing.stable_window`, or hits `timing.max_wait`. Whenever the observed value changes
/// (for example while Chrome's input queue is still draining trailing chunks), the stability
/// timer resets so we never retry prematurely on in-flight text.
fn poll_readback_with_clock<F, S>(
    exp: &crate::tools::Expect,
    timing: ReadbackTiming,
    mut read: F,
    mut sleep_and_elapsed: S,
) -> Option<crate::tools::FieldState>
where
    F: FnMut() -> Option<crate::tools::FieldState>,
    S: FnMut(Duration) -> Duration,
{
    let mut elapsed = sleep_and_elapsed(timing.initial_wait);
    let mut f = read();
    if f.as_ref().map(|x| exp.ok_field(x)).unwrap_or(false) {
        return f;
    }
    let mut last_val: Option<String> = f.as_ref().map(|x| x.value.clone());
    let mut last_change_at = elapsed;
    let mut consecutive_same: usize = 0;

    while elapsed < timing.max_wait {
        if consecutive_same >= 2 && elapsed.saturating_sub(last_change_at) >= timing.stable_window {
            break;
        }
        elapsed = sleep_and_elapsed(timing.poll_interval);
        f = read();
        if f.as_ref().map(|x| exp.ok_field(x)).unwrap_or(false) {
            return f;
        }
        let cur_val = f.as_ref().map(|x| x.value.clone());
        if cur_val != last_val {
            last_val = cur_val;
            last_change_at = elapsed;
            consecutive_same = 0;
        } else {
            consecutive_same += 1;
        }
    }
    f
}

fn poll_readback_until_settled<F>(
    exp: &crate::tools::Expect,
    timing: ReadbackTiming,
    read: F,
) -> Option<crate::tools::FieldState>
where
    F: FnMut() -> Option<crate::tools::FieldState>,
{
    let t0 = Instant::now();
    poll_readback_with_clock(exp, timing, read, |d| {
        std::thread::sleep(d);
        t0.elapsed()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryDecision {
    Matched,
    DoNotRetryUnreadable,
    DoNotRetryWebEmpty,
    DoNotRetryAppendWithoutBaseline,
    RetryAfterVerifiedClear,
}

fn decide_after_attempt0(
    observed: Option<&crate::tools::FieldState>,
    exp: &crate::tools::Expect,
    web: bool,
    clear: bool,
    before: Option<&str>,
) -> RetryDecision {
    let Some(st) = observed else {
        return RetryDecision::DoNotRetryUnreadable;
    };
    if exp.ok_field(st) {
        return RetryDecision::Matched;
    }
    if web && st.value.is_empty() && !exp.text().is_empty() && before.map_or(true, str::is_empty) {
        return RetryDecision::DoNotRetryWebEmpty;
    }
    if !clear && before != Some("") {
        return RetryDecision::DoNotRetryAppendWithoutBaseline;
    }
    RetryDecision::RetryAfterVerifiedClear
}

/// Selecting all and typing again is safe only when the caller asked to replace
/// the field, or it is a plain empty one, so nothing of anyone's can be lost.
fn may_retype(clear: bool, rich: bool, before: Option<&str>) -> bool {
    clear || (!rich && before == Some(""))
}

/// Whether an unconfirmed attempt may have put text in the field. Saying it did
/// nothing gets the same words typed twice.
fn landed(before: Option<&str>, after: Option<&str>, rich: bool) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => before != after || (rich && after.is_empty()),
        _ => true,
    }
}

const UNREAD: &str = "[unverified: the text was sent but the editor could not be read back exactly. Do NOT type it again: look first and fix only what is wrong. Return was not pressed.]";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClearOutcome {
    VerifiedEmpty,
    Unreadable,
    StillNonEmpty(String),
}

/// Runs `select_all_delete` with a safe settle delay (>= 35ms) and verifies `AXValue` is empty,
/// retrying `Cmd+A` + `Backspace` once if the field is still non-empty.
fn clear_and_verify_empty_with<C, RF, S>(
    settle: Duration,
    mut do_clear: C,
    mut read: RF,
    mut sleep: S,
) -> ClearOutcome
where
    C: FnMut(),
    RF: FnMut() -> Option<crate::tools::FieldState>,
    S: FnMut(Duration),
{
    let mut last_val = String::new();
    for _ in 0..2 {
        do_clear();
        sleep(settle);
        match read() {
            Some(st) if st.value.is_empty() => return ClearOutcome::VerifiedEmpty,
            None => return ClearOutcome::Unreadable,
            Some(st) => {
                last_val = st.value;
            }
        }
    }
    ClearOutcome::StillNonEmpty(last_val)
}

/// Guard determining whether it is safe to type after clearing. On any retry (`is_retry`),
/// the field MUST be confirmed empty so we never double-type on top of partial text.
fn can_type_after_clear(outcome: &ClearOutcome, is_retry: bool) -> bool {
    if is_retry {
        matches!(outcome, ClearOutcome::VerifiedEmpty)
    } else {
        !matches!(outcome, ClearOutcome::StillNonEmpty(_))
    }
}

/// Types `text` into the field at `t`, reads it back and retries once if it did not stick.
/// What a word typed at a check box asks of it.
fn state_word(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "on" | "yes" | "true" | "1" | "check" | "checked" => Some(true),
        "off" | "no" | "false" | "0" | "uncheck" | "unchecked" => Some(false),
        _ => None,
    }
}

/// Puts a check box, switch or radio button in the wanted state, pressing only if it is not there.
fn set_state(el: &El, on: bool, listed_as: Option<&str>) -> R<String> {
    let name = Some(el_name(el)).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| listed_as.unwrap_or_default().to_string());
    let word = if on { "on" } else { "off" };
    // 2 is the half ticked state: neither.
    let now = || el.f64_attr("AXValue");
    let wanted = f64::from(u8::from(on));
    if now() == Some(wanted) {
        return Ok(format!("\"{name}\" is already {word}. [verified: value]"));
    }
    if !on && el.role() == "AXRadioButton" {
        return Err("[FAILED] a radio button cannot be switched off. Turn on another one in its group.".into());
    }
    record_last_target_pid(el.pid());
    el.perform("AXPress")?;
    super::excel::wait(900, || (now() == Some(wanted)).then_some(()))
        .map_err(|_| format!("[FAILED: no_effect] pressed \"{name}\" and it is still not {word}"))?;
    Ok(format!("\"{name}\" is now {word}. [verified: value]"))
}

fn type_into(t: &Target, text: &str, clear: bool, caret: &str, enter: bool, bg: bool) -> R<String> {
    use crate::tools::{readback_line, Expect};
    // A dropdown takes a choice, not keys.
    let target = t.el.clone().or_else(|| ax::element_at(t.pt.0, t.pt.1).ok());
    if let Some(menu) = target.as_ref().filter(|e| e.role() == "AXPopUpButton") {
        return choose_option(menu, text);
    }
    // A box, switch or radio button takes a state, not keys.
    if let Some((el, on)) = target.as_ref().filter(|e| matches!(e.role().as_str(), "AXCheckBox" | "AXRadioButton" | "AXSwitch")).zip(state_word(text)) {
        return set_state(el, on, t.label_name.as_deref());
    }
    // A date or time field has nothing to write into: its spinners take keys.
    if let Some(parts) = target.as_ref().and_then(|el| date_spinners(el, text)) {
        return type_date(&parts, text, enter, bg);
    }
    // Verify live AX role and live AXPosition/AXSize BEFORE any click or write so stale
    // labels or misdirected coordinates can never click a bookmark, tab, or button.
    let (x, y, start) = if let Some(el) = &t.el {
        let live_role = el.role();
        let live_frame = el.frame();
        let (lx, ly) = resolve_live_type_point(t.pt, t.label_idx, &live_role, live_frame)?;
        let mut title = el_name(el);
        if title.trim().is_empty() {
            if let Some(n) = &t.label_name {
                title = n.clone();
            }
        }
        let value_settable = el.settable("AXValue");
        let editable_attr = el.bool_attr("AXEditable") == Some(true)
            || (live_role == "AXStaticText" && field_of(el).is_some());
        validate_type_target_role(&live_role, &title, t.label_idx, (lx, ly), value_settable, editable_attr)?;
        (lx, ly, Some(el.clone()))
    } else {
        let (lx, ly) = t.pt;
        let probed = ax::element_at(lx, ly).ok();
        if let Some(el) = &probed {
            let live_role = el.role();
            let mut title = el_name(el);
            if title.trim().is_empty() {
                if let Some(n) = &t.label_name {
                    title = n.clone();
                }
            }
            let value_settable = el.settable("AXValue");
            let editable_attr = el.bool_attr("AXEditable") == Some(true)
                || (live_role == "AXStaticText" && field_of(el).is_some());
            validate_type_target_role(&live_role, &title, t.label_idx, (lx, ly), value_settable, editable_attr)?;
        }
        (lx, ly, probed)
    };
    let field = start.as_ref().and_then(field_of);
    let pid = start.as_ref().map(|e| e.pid()).filter(|p| *p > 0).or_else(sys::front_pid).unwrap_or(0);
    record_last_target_pid(pid);
    let web = start.as_ref().map(in_web).unwrap_or(false)
        || (pid > 0 && sys::windows_cg_only().iter().any(|w| w.pid == pid && (sys::is_browser(w) || is_electron_like(&w.app))));
    let before = field.as_ref().and_then(|f| field_state(f)).map(|s| s.value);
    if let Some(f) = field.as_ref().filter(|f| finder_name(f, pid)) {
        return rename_in_finder(pid, f, text, clear, caret);
    }
    // A mail body or any other multi-line web editor with something in it:
    // formatting, a signature and the quoted thread live there, and its value is
    // only a flat copy. An empty box has nothing to lose, so its value is set.
    let rich = web && field.as_ref().is_some_and(|f| f.role() == "AXTextArea"
        && !(before.as_deref() == Some("") && bare(f, 3)));
    let exp = Expect::new(text, clear, caret);
    // what the whole field should hold (used when a retry has to retype everything)
    let desired = match (&before, clear, caret) {
        (_, true, _) | (None, _, _) => text.to_string(),
        (Some(b), false, "start") => format!("{text}{b}"),
        (Some(b), false, _) => format!("{b}{text}"),
    };
    let mut notes: Vec<String> = Vec::new();
    let read = |f: Option<&El>| -> Option<crate::tools::FieldState> {
        f.and_then(field_state).or_else(|| focused_el(pid).filter(|g| is_texty(&g.role())).and_then(|g| field_state(&g)))
    };
    if let Some(f) = &field {
        if super::excel::name_box(f) && enter { return super::excel::select(f,text); }
        if before.as_deref() == Some(desired.as_str()) && !enter {
            return Err("[FAILED: no_effect] field already has requested value. No input sent.".into());
        }
    }
    let mut dirty = false; // the field may already hold part of an attempt

    // Background means no global keyboard, clipboard or pointer fallback.
    if bg {
        let f = field.as_ref().ok_or("background field unreadable; no typing attempted")?;
        // A web page only notices a value written into a field that was really
        // clicked: written cold, the readback passes and the page hears nothing.
        if ax::in_web_page(f) {
            if let Some((cx,cy)) = f.frame().map(|r| r.center()) {
                // Focus first: that puts away a popup the last field left
                // over this one, which would otherwise take the click.
                let _ = f.set_bool("AXFocused", true);
                let open = || (!ax::in_the_way(f, cx, cy)).then_some(());
                let _ = super::excel::wait(150, || f.bool_attr("AXFocused").filter(|on| *on).and_then(|_| open()));
                if open().is_some() {
                    input::click_to_pid(pid, cx, cy, "left", 1);
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
        if rich && !clear {
            clear_of(Some(f), x, y)?;
            input::click_to_pid(pid, x, y, "left", 1);
            std::thread::sleep(Duration::from_millis(40));
            match caret {
                "start" => input::shortcut_to_pid(pid, "cmd+up")?,
                "end" => input::shortcut_to_pid(pid, "cmd+down")?,
                _ => {}
            }
            input::type_to_pid(pid, text)?;
            let typed = super::excel::wait(180, || field_state(f).filter(|s| exp.ok_field(s) && before.as_deref() != Some(s.value.as_str())));
            let Ok(state) = typed else {
                let now = field_state(f).map(|s| s.value);
                // Unchanged words mean the keys never arrived. Say so, or the form goes out empty.
                if before.as_deref().is_some_and(|b| !b.is_empty()) && now == before {
                    return Err("[FAILED: no_effect] the keys did not reach this editor and nothing was typed. Return was not pressed.".into());
                }
                return Ok(UNREAD.into());
            };
            if enter { checked_return(pid, f, true)?; }
            let (line,_) = readback_line(Some(&state),&exp);
            return Ok(format!("{line} [verified: target readback via background keys]"));
        }
        if enter || f.role()=="AXComboBox" { super::excel::focus_editor(f)?; }
        // A value set from outside can show without counting: a SwiftUI field
        // displays it while the app never hears of it, and Return does not
        // commit it. So a native field is written through its selection, which
        // is an edit, and the value is set only where that does not take.
        // A text area that holds something keeps its formatting untouched, and a
        // password field cannot be read back to be rebuilt.
        let editable = !web
            && (f.role() != "AXTextArea" || clear || before.as_deref() == Some(""))
            && !field_state(f).is_some_and(|s| s.password);
        let how = if editable && {
            let _ = super::excel::focus_editor(f);
            replace_selection(f, &desired)
                && super::excel::wait(90, || f.str_attr("AXValue").filter(|v| *v == desired)).is_ok()
        } {
            "AXSelectedText".to_string()
        } else {
            ax::background(Some(f), x, y, &BgAct::SetText { text, clear, at_start: caret=="start", enter:false })?
        };
        let state = super::excel::wait(if web {180} else {90}, || field_state(f).filter(|s| {
            if s.password { exp.ok_field(s) && before.as_ref()!=Some(&s.value) }
            else { s.value==desired }
        })).map_err(|_| "[FAILED: no_effect] exact background field readback failed. No keyboard fallback.")?;
        if enter { checked_return(pid, f, true)?; }
        let (line,_) = readback_line(Some(&state),&exp);
        return Ok(format!("{line} [verified: target readback via {how}]"));
    }

    // 2. web page with a DevTools port: Input.insertText (behaves like real typing for React inputs)
    if web {
        if let Some(f) = &field {
            let _ = f.set_bool("AXFocused", true);
            let t_focus = Instant::now();
            while t_focus.elapsed() < Duration::from_millis(40) {
                if f.bool_attr("AXFocused") == Some(true) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if !field_has_focus(f, pid) { return Err("web editor focus unconfirmed".into()); }
            let (tx, cl) = if dirty { (desired.as_str(), true) } else { (text, clear) };
            if let Some(v) = crate::cdp::insert_text(&window_title_of(f), tx, cl, caret) {
                std::thread::sleep(Duration::from_millis(20));
                let st = read(Some(f)).unwrap_or(crate::tools::FieldState { name: el_name(f), kind: "text field".into(), value: v, password: false });
                if exp.ok_field(&st) {
                    if enter {
                        ax::require_trust()?;
                        checked_return(pid, f, false)?;
                    }
                    let (line, _) = readback_line(Some(&st), &exp);
                    return Ok(format!("{line}\n(typed through Chrome DevTools{})", if notes.is_empty() { String::new() } else { format!("; {}", notes.join("; ")) }));
                }
                dirty = true;
                notes.push(format!("DevTools typing left {:?}", st.value));
            }
        }
    }

    // 3. real keyboard, focus verified first: target-aware chunked UTF-16 bursts on attempt 0;
    // stabilize readback before deciding failure; mandatory verified-empty clear before any retry.
    ax::require_trust()?;
    let intended = field.as_ref().ok_or("target field unreadable; keyboard withheld")?;
    let timing = ReadbackTiming::for_target(web);
    let clear_settle = if web { CLEAR_SETTLE_WEB } else { CLEAR_SETTLE_NATIVE };
    let mut last = None;
    let mut aborted_retry = false;
    for attempt in 0..2 {
        let retype = attempt > 0 || dirty;
        if retype && !may_retype(clear, rich, before.as_deref()) { break; }
        // On retry, avoid clicking back into the middle of partial text if the field already has focus.
        let already_focused = retype && field.as_ref().map(|f| field_has_focus(f, pid)).unwrap_or(false);
        if !already_focused {
            focus_field(x, y, field.as_ref(), pid)?;
        }
        if !field_has_focus(intended,pid) || sys::front_pid()!=Some(pid) { return Err("keyboard target lost focus".into()); }
        let (tx, cl) = if retype { (desired.as_str(), true) } else { (text, clear) };
        if cl {
            let outcome = clear_and_verify_empty_with(
                clear_settle,
                input::select_all_delete,
                || read(field.as_ref()),
                std::thread::sleep,
            );
            if !can_type_after_clear(&outcome, retype) {
                aborted_retry = true;
                match outcome {
                    ClearOutcome::StillNonEmpty(rem) => {
                        notes.push(format!(
                            "aborted {} without double-typing: field could not be confirmed empty after clear (still contains {:?})",
                            if attempt > 0 { "retry" } else { "clear+type" },
                            rem
                        ));
                        if let Some(cur) = read(field.as_ref()) {
                            last = Some(cur);
                        }
                    }
                    ClearOutcome::Unreadable => {
                        notes.push("aborted retry without double-typing: field AXValue unreadable after clear".into());
                    }
                    ClearOutcome::VerifiedEmpty => {}
                }
                break;
            }
        } else {
            match caret {
                "start" => input::key(input::K_UP, input::COMMAND),
                "end" => input::key(input::K_DOWN, input::COMMAND),
                _ => {}
            }
        }
        if !field_has_focus(intended,pid) || sys::front_pid()!=Some(pid) { return Err("keyboard target lost focus after clear".into()); }
        if attempt == 0 {
            if input::should_use_pasteboard_type(tx) {
                if let Ok(redacted) = input::type_via_pasteboard_targeted(tx, if pid > 0 { Some(pid) } else { None }, bg, web) {
                    notes.push(format!("pasteboard {redacted}"));
                } else {
                    input::type_text_for_web(tx, web);
                }
            } else {
                input::type_text_for_web(tx, web);
            }
        } else {
            input::type_text_paced(tx, if web { 6 } else { 3 });
        }
        let f = poll_readback_until_settled(&exp, timing, || read(field.as_ref()));
        last = f;
        if attempt == 0 {
            match decide_after_attempt0(last.as_ref(), &exp, web, clear, before.as_deref()) {
                RetryDecision::Matched | RetryDecision::DoNotRetryUnreadable | RetryDecision::DoNotRetryAppendWithoutBaseline => {
                    break;
                }
                RetryDecision::DoNotRetryWebEmpty => {
                    notes.push("web field AXValue remained empty after typing (likely contenteditable); skipped retry to avoid double-typing".into());
                    break;
                }
                RetryDecision::RetryAfterVerifiedClear => {
                    notes.push(format!(
                        "keyboard attempt left {:?}; verifying clear before slower retry",
                        last.as_ref().map(|f| f.value.clone()).unwrap_or_default()
                    ));
                }
            }
        }
    }
    if aborted_retry || !last.as_ref().is_some_and(|f|exp.ok_field(f)) {
        let after = last.as_ref().map(|f| f.value.clone()).or_else(|| read(field.as_ref()).map(|f| f.value));
        if !aborted_retry && !clear && (dirty || landed(before.as_deref(), after.as_deref(), rich)) {
            return Ok(UNREAD.into());
        }
        return Err("[FAILED: no_effect] keyboard field readback did not match. Return withheld.".into());
    }
    if enter { checked_return(pid, intended, false)?; }
    let (line, _) = readback_line(last.as_ref(), &exp);
    let how = format!("typed with the keyboard at ({x},{y}){}", if notes.is_empty() { String::new() } else { format!("; {}", notes.join("; ")) });
    Ok(format!("{line}\n({how})"))
}

/// A successful AX call only means the application received the request.
/// Compare two real reads of the same control. A missing read is no evidence.
// Menu items often cease to exist as soon as AXPress succeeds. Keep the
// actual parent popup and its old value, never another window's selection.
struct PopupChoice {
    popup: El,
    before: String,
    requested: String,
}
impl PopupChoice {
    fn read(item: &El) -> Option<Self> {
        let requested = item.str_attr("AXTitle").filter(|v| !v.is_empty())?;
        let menu = item.parent()?;
        if menu.role() != "AXMenu" {return None}
        let popup = menu.parent()?;
        if popup.role() != "AXPopUpButton" || popup.pid() != item.pid() {return None}
        let before = popup.str_attr("AXValue")?;
        Some(Self {popup, before, requested})
    }
    fn applied(&self) -> bool {
        popup_changed(&self.before,&self.requested,self.popup.str_attr("AXValue").as_deref())
    }
    // AppKit dismisses the menu before dispatching its selection to the
    // popup. Poll only its original owner and never perform AXPress again.
    fn settle(&self) -> R<Option<u64>>{
        if self.requested==self.before{return Ok(None)}
        let begin=Instant::now();
        loop {
            crate::interrupt::check_interrupt()?;
            if self.applied(){return Ok(Some(begin.elapsed().as_millis() as u64))}
            if begin.elapsed()>=Duration::from_millis(320){return Ok(None)}
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}
fn popup_changed(before:&str, requested:&str, after:Option<&str>)->bool{
    !requested.is_empty() && requested != before && after==Some(requested)
}
#[derive(Default)]
struct ControlState {
    expanded: Option<bool>,
    menu: Option<bool>,
    choice: Option<PopupChoice>,
    value: Option<String>,
    title: Option<String>,
    enabled: Option<bool>,
    selected: Option<bool>,
}
fn changed<T: PartialEq>(before:&Option<T>, after:&Option<T>) -> bool {
    matches!((before,after),(Some(a),Some(b)) if a!=b)
}
impl ControlState {
    fn read(el:&El) -> Self {
        let role=el.role();
        let mut out=Self::default();
        if matches!(role.as_str(),"AXPopUpButton"|"AXMenuButton"|"AXDisclosureTriangle") {
            out.expanded=el.bool_attr("AXExpanded");
        }
        if matches!(role.as_str(),"AXPopUpButton"|"AXMenuButton") {
            out.menu=el.attr("AXChildren").and_then(|items|unsafe{
                let list=items.get();
                if !super::ffi::is_type(list,super::ffi::cf_array_type_id()){return None}
                Some(super::ffi::array_items(list).into_iter().take(10).filter_map(|v|El::retained(v))
                    .any(|e|e.role()=="AXMenu" && e.pid()==el.pid()))
            });
        }
        if role=="AXMenuItem"{out.choice=PopupChoice::read(el)}
        if matches!(role.as_str(),"AXCheckBox"|"AXRadioButton"|"AXSwitch"|"AXDisclosureTriangle"|"AXPopUpButton"|"AXSlider") {
            out.value=el.attr("AXValue").and_then(|v|unsafe {
                super::ffi::to_string(v.get()).or_else(||super::ffi::to_f64(v.get()).map(|x|x.to_string()))
            });
        }
        if matches!(role.as_str(),"AXButton"|"AXMenuItem"|"AXPopUpButton"|"AXMenuButton"|"AXLink"){
            out.title=el.str_attr("AXTitle");
            out.enabled=el.bool_attr("AXEnabled");
        }
        if matches!(role.as_str(),"AXCell"|"AXRow"|"AXOutlineRow"|"AXTab"|"AXRadioButton") {
            out.selected=el.bool_attr("AXSelected");
        }
        out
    }
    fn difference(&self, other:&Self) -> Option<&'static str>{
        if changed(&self.value,&other.value){Some("AXValue")}
        else if changed(&self.title,&other.title){Some("AXTitle")}
        else if changed(&self.enabled,&other.enabled){Some("AXEnabled")}
        else if changed(&self.selected,&other.selected){Some("AXSelected")}
        else if changed(&self.expanded,&other.expanded){Some("AXExpanded")}
        else if changed(&self.menu,&other.menu){Some("AXMenu")}
        else if self.choice.as_ref().is_some_and(PopupChoice::applied){Some("popup AXValue")}
        else{None}
    }
}

struct ClickState {
    title: Option<String>,
    windows: Option<Vec<String>>,
    focus: Option<El>,
    control: ControlState,
}
/// One window's BGRA pixels kept in memory only, with exact dimensions & origin
/// for fast tiled window-wide effect verification (`AF-01`).
struct WindowPicture {
    bgra: crate::vision_ring::AlignedBgra,
    width: usize,
    height: usize,
    origin: (i32, i32),
}

fn picture_of(window: &El) -> Option<WindowPicture> {
    let (id, frame) = (window.window_id()?, window.frame()?);
    let (bgra, w, h, _) = super::ffi::capture_window_bgra_in_memory(
        id,
        frame.w().max(1) as usize,
        frame.h().max(1) as usize,
    )?;
    Some(WindowPicture {
        bgra,
        width: w as usize,
        height: h as usize,
        origin: (frame.left, frame.top),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowDeltaWitness {
    NoChange,
    /// Localized display/readout change elsewhere in the window (e.g. Calculator keypad).
    OffButtonDisplay { dirty_tiles: usize, changed_px: usize },
    /// General visual change across the window.
    PictureChanged { dirty_tiles: usize, changed_px: usize },
}

/// Fast tiled RGBA/BGRA witness across the entire target window (`AF-01`).
/// Distinguishes real off-button display updates (e.g. Calculator/calendar readouts)
/// from tiny 2-6 pixel caret blinks without triggering false `[FAILED: no_effect]`.
fn window_wide_delta_witness(
    was: &[u8],
    now: &[u8],
    width: usize,
    height: usize,
    origin: (i32, i32),
    click_pt: (i32, i32),
) -> WindowDeltaWitness {
    if width == 0 || height == 0 {
        return WindowDeltaWitness::NoChange;
    }
    if was.len() != now.len() || was.len() != width.saturating_mul(height).saturating_mul(4) {
        return WindowDeltaWitness::PictureChanged { dirty_tiles: 1, changed_px: 64 };
    }
    let full = crate::pilot::region_diff::DirtyRect { x0: 0, y0: 0, x1: width, y1: height };
    let Ok(summary) = crate::pilot::region_diff::diff_region_rgba(was, now, width, height, 32, 2, full) else {
        return WindowDeltaWitness::NoChange;
    };
    if summary.dirty_tiles == 0 {
        return WindowDeltaWitness::NoChange;
    }
    let Some(bbox) = summary.bbox else {
        return WindowDeltaWitness::NoChange;
    };
    let bx0 = bbox.x0.min(width);
    let by0 = bbox.y0.min(height);
    let bx1 = bbox.x1.min(width);
    let by1 = bbox.y1.min(height);
    let local_cx = click_pt.0.saturating_sub(origin.0);
    let local_cy = click_pt.1.saturating_sub(origin.1);
    let mut total_changed = 0usize;
    let mut off_click_changed = 0usize;
    for y in by0..by1 {
        let row = y * width * 4;
        for x in bx0..bx1 {
            let off = row + x * 4;
            if was[off] != now[off] || was[off + 1] != now[off + 1] || was[off + 2] != now[off + 2] {
                total_changed += 1;
                if (x as i32 - local_cx).abs() > 24 || (y as i32 - local_cy).abs() > 24 {
                    off_click_changed += 1;
                }
            }
        }
    }
    if off_click_changed >= 12 {
        WindowDeltaWitness::OffButtonDisplay {
            dirty_tiles: summary.dirty_tiles,
            changed_px: off_click_changed,
        }
    } else if total_changed >= 64 {
        WindowDeltaWitness::PictureChanged {
            dirty_tiles: summary.dirty_tiles,
            changed_px: total_changed,
        }
    } else {
        WindowDeltaWitness::NoChange
    }
}

/// Enough of a window was drawn over to be more than a blinking caret.
fn redrawn_click(was: &WindowPicture, now: &WindowPicture, click_pt: (i32, i32)) -> WindowDeltaWitness {
    if was.width != now.width || was.height != now.height {
        return WindowDeltaWitness::PictureChanged { dirty_tiles: 1, changed_px: 64 };
    }
    window_wide_delta_witness(
        was.bgra.as_slice(),
        now.bgra.as_slice(),
        was.width,
        was.height,
        was.origin,
        click_pt,
    )
}

fn redrawn(was: &WindowPicture, now: &WindowPicture) -> bool {
    redrawn_click(was, now, was.origin) != WindowDeltaWitness::NoChange
}

fn click_state(pid: i32, target: Option<&El>) -> ClickState {
    let app = El::app(pid);
    let windows = app.attr("AXWindows").and_then(|list|unsafe {
        super::ffi::array_items(list.get()).into_iter().map(|item|
            El::retained(item)?.str_attr("AXTitle")).collect::<Option<Vec<_>>>()
    });
    let title = app.el_attr("AXFocusedWindow").and_then(|w| w.str_attr("AXTitle"));
    let control=target.map(ControlState::read).unwrap_or_default();
    ClickState { title, windows, focus: focused_el(pid), control }
}

fn describe_el(e: &El) -> String {
    let kind = e.str_attr("AXRoleDescription").unwrap_or_else(|| e.role());
    let n = el_name(e);
    let v = if is_texty(&e.role()) && e.str_attr("AXSubrole").as_deref() != Some("AXSecureTextField") { e.str_attr("AXValue").filter(|v| !v.is_empty()).map(|v| format!(" containing {:?}", v.chars().take(80).collect::<String>())).unwrap_or_default() } else { String::new() };
    if n.is_empty() { format!("{kind}{v}") } else { format!("{kind} {n:?}{v}") }
}

// ------------------------------------------------------------------ Wave 9 [W9-02]: Closed-Loop Action Verification & Auto-Retry

#[derive(Clone)]
pub(crate) struct ActionEffectSnapshot {
    pub pid: i32,
    pub pid_epoch: u64,
    pub vision_seq: u64,
    pub action_started_ms: u64,
    pub rect: Rect,
    pub front_pid: Option<i32>,
    pub focus: Option<El>,
}

impl ActionEffectSnapshot {
    pub fn capture(pid: i32, pt: (i32, i32), target: Option<&El>) -> Self {
        let base_rect = target
            .and_then(|e| e.frame())
            .unwrap_or(Rect {
                left: pt.0.saturating_sub(8),
                top: pt.1.saturating_sub(8),
                right: pt.0.saturating_add(8),
                bottom: pt.1.saturating_add(8),
            });
        // Pad target rect by 32px so focus rings, caret blinks, and menu popovers intersect.
        let rect = Rect {
            left: base_rect.left.saturating_sub(32),
            top: base_rect.top.saturating_sub(32),
            right: base_rect.right.saturating_add(32),
            bottom: base_rect.bottom.saturating_add(32),
        };
        Self::capture_rect(pid, rect)
    }

    pub fn capture_rect(pid: i32, rect: Rect) -> Self {
        crate::vision_ring::global_ring().touch_activity();
        let vision_seq = crate::vision_ring::global_ring()
            .latest_meta()
            .map(|m| m.seq)
            .unwrap_or(0);
        let front_pid = sys::front_pid();
        let focus = if pid > 0 { focused_el(pid) } else { None };
        Self {
            pid,
            pid_epoch: if pid > 0 { ax::pid_epoch(pid) } else { 0 },
            vision_seq,
            action_started_ms: super::look::now_ocr_epoch_ms(),
            rect,
            front_pid,
            focus,
        }
    }
}

pub(crate) use crate::action_receipt::{format_delta_receipt, ActionDeltaReceipt};

pub(crate) struct ActionEffectVerifier;

impl ActionEffectVerifier {
    /// Computes rich inline delta telemetry (`seq`, `dirty_tiles`, logical `dirty_bbox`, fresh OCR snippet)
    /// from `VisionRing` using shared `action_receipt`, rejecting stale pre-action OCR (`[W15-01]`)
    /// and running `< 25ms` fast dirty-bbox micro-OCR on tight 1..=16 tile changes (`[W15-03]`).
    pub fn collect_vision_receipt_in(
        ring: &crate::vision_ring::VisionRing,
        since_seq: u64,
        sig: &'static str,
        ms: u64,
    ) -> ActionDeltaReceipt {
        Self::collect_vision_receipt_since_ts(ring, since_seq, sig, ms, 0, false)
    }

    pub fn collect_vision_receipt_since_ts(
        ring: &crate::vision_ring::VisionRing,
        since_seq: u64,
        sig: &'static str,
        ms: u64,
        min_ocr_ts_ms: u64,
        allow_micro_ocr: bool,
    ) -> ActionDeltaReceipt {
        crate::action_receipt::collect_vision_receipt_with(
            ring,
            since_seq,
            sig,
            ms,
            |ox, oy, w| ax::vision_frame_backing_scale(ox, oy, w),
            |dirty_tiles, bb, scale| {
                if let Some(fresh) = super::look::cached_ocr_snippet_in_bbox(bb, 96, min_ocr_ts_ms) {
                    return Some(fresh);
                }
                if allow_micro_ocr && (1..=16).contains(&dirty_tiles) {
                    return super::look::micro_ocr_dirty_bbox(ring, bb, scale, 25);
                }
                None
            },
        )
    }

    /// Polls for UI delta and returns an inline `ActionDeltaReceipt` with `seq`, `dirty_tiles`,
    /// logical `dirty_bbox`, and fresh changed-region text.
    pub fn probe_delta_receipt(
        snap: &ActionEffectSnapshot,
        max_wait: Duration,
    ) -> R<Option<ActionDeltaReceipt>> {
        if let Some((sig, ms)) = Self::probe_delta(snap, max_wait)? {
            return Ok(Some(Self::collect_vision_receipt_since_ts(
                crate::vision_ring::global_ring(),
                snap.vision_seq,
                sig,
                ms,
                snap.action_started_ms,
                true,
            )));
        }
        Ok(None)
    }

    /// Polls `(pid_epoch, VisionRing dirty tiles, focus delta)` in 8ms increments up to `max_wait`,
    /// returning immediately on the first observed UI effect or settling early via `AdaptiveIdleGate`
    /// (`AF-17`) once live screen + AX signals prove full stasis.
    pub fn probe_delta(snap: &ActionEffectSnapshot, max_wait: Duration) -> R<Option<(&'static str, u64)>> {
        let t0 = Instant::now();
        let mut cfg = crate::pilot::idle_gate::IdleGateConfig::shortcut_settle();
        cfg.min_wait_ms = 90;
        cfg.quiet_window_ms = 50;
        cfg.max_wait_ms = max_wait.as_millis().min(u64::MAX as u128) as u64;
        let mut idle_gate = crate::pilot::idle_gate::AdaptiveIdleGate::new(cfg);
        idle_gate.begin(0);
        loop {
            crate::interrupt::check_interrupt()?;
            // Wave 11 [W11-01]: Check cheap lock-free in-memory signals BEFORE synchronous AX IPC.
            // Epoch bumps can be cache invalidations or unrelated notifications.
            // They are never sufficient evidence without a target change.
            let cur_epoch = if snap.pid > 0 { ax::pid_epoch(snap.pid) } else { 0 };
            let ax_bumped = snap.pid > 0 && cur_epoch > snap.pid_epoch;
            let vision_dirty = ax::rect_has_vision_dirty_tiles_strict(&snap.rect, snap.vision_seq);
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            if ax_bumped && vision_dirty && snap.front_pid==Some(snap.pid) && sys::front_pid()==Some(snap.pid) {
                return Ok(Some(("ax+vision", elapsed_ms)));
            }
            if vision_dirty && snap.front_pid==Some(snap.pid) && sys::front_pid()==Some(snap.pid) {
                return Ok(Some(("vision", elapsed_ms)));
            }
            let focus_changed = {
                let now_front = sys::front_pid();
                if now_front == Some(snap.pid) && now_front != snap.front_pid {
                    true
                } else if snap.pid > 0 {
                    let now_focus = focused_el(snap.pid);
                    match (&snap.focus, &now_focus) {
                        (Some(a), Some(b)) => !a.same(b),
                        (None, Some(_)) => true,
                        _ => false,
                    }
                } else {
                    false
                }
            };
            if focus_changed {
                return Ok(Some(("focus", t0.elapsed().as_millis() as u64)));
            }
            if let Some((meta, pixels)) = crate::vision_ring::global_ring().latest_arc_if_fresh(500) {
                let tiles = crate::pilot::idle_gate::hash_bgra_tiles_8x8(
                    pixels.as_slice(),
                    meta.width as usize,
                    meta.height as usize,
                );
                if matches!(
                    idle_gate.observe(elapsed_ms, &tiles, cur_epoch, ax_bumped),
                    crate::pilot::idle_gate::SettleDecision::Ready { .. }
                ) {
                    return Ok(None);
                }
            }
            if t0.elapsed() >= max_wait {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    /// Runs a closed-loop probe with at most 1 automatic recovery callback on silent no-op.
    pub fn verify_or_retry_once<P, F>(
        probe: &mut P,
        retry_action: &mut F,
    ) -> R<(bool, bool, &'static str, u64)>
    where
        P: FnMut() -> R<Option<(&'static str, u64)>>,
        F: FnMut() -> R<()>,
    {
        if let Some((sig, ms)) = probe()? {
            crate::agent::record_action_verify(true, false, ms);
            return Ok((true, false, sig, ms));
        }
        // At most 1 automatic retry on silent no-op
        crate::interrupt::check_interrupt()?;
        retry_action()?;
        if let Some((sig, ms)) = probe()? {
            crate::agent::record_action_verify(true, true, ms);
            return Ok((true, true, sig, ms));
        }
        crate::agent::record_action_verify(false, true, 0);
        Ok((false, true, "none", 0))
    }
}

/// Wave 11 [W11-01]: Restricts automatic click retry strictly to unfocused-window recovery.
/// Never retries multi-clicks (`clicks > 1`), non-left buttons, toggles/checkboxes, or destructive/commit labels.
pub(crate) fn click_retry_allowed(
    clicks: u32,
    button: &str,
    label: Option<&str>,
    role: Option<&str>,
    target_unfocused: bool,
) -> bool {
    if !target_unfocused || clicks != 1 || button != "left" {
        return false;
    }
    // Wave 13 [W13-01]: Fail-closed on completely opaque/unlabeled coordinate targets (Canvas/Electron/WebViews).
    if label.is_none() && role.is_none() {
        return false;
    }
    if let Some(r) = role {
        if matches!(
            r,
            "AXCheckBox" | "AXRadioButton" | "AXSwitch" | "AXToggle" | "AXMenuItem"
        ) {
            return false;
        }
    }
    if let Some(lbl) = label {
        if crate::safety_gate::classify_ui_action(lbl).is_some() {
            return false;
        }
        let lower = lbl.to_ascii_lowercase();
        for kw in ["toggle", "checkbox", "switch", "mute", "submit", "confirm", "buy"] {
            if lower.contains(kw) {
                return false;
            }
        }
    }
    true
}


fn format_click_count_word(clicks: u32) -> String {
    match clicks {
        1 => "Single".to_string(),
        2 => "Double".to_string(),
        3 => "Triple".to_string(),
        n => format!("{n}x"),
    }
}

fn target_activity(target: &Target, phase: &str, detail: &str) {
    crate::pilot::sight::acted(crate::pilot::sight::Area::around(target.pt.0 as f64, target.pt.1 as f64));
    let el = target.el.as_ref();
    let rect = el.and_then(|e| e.frame()).map(|r| [r.left, r.top, r.w(), r.h()]);
    let mut event = json!({"phase":phase, "detail":detail,
        "point":[target.pt.0,target.pt.1], "rect":rect});
    if crate::pilot::socket::follows_actions() {
        if let Some(e) = el {
            if e.str_attr("AXSubrole").as_deref() == Some("AXSecureTextField") {
                event["private"] = json!(true);
            } else if let Some(id) = e.el_attr("AXWindow").and_then(|w| w.window_id()) {
                event["window"] = json!(id);
                event["pid"] = json!(e.pid());
            }
        }
    }
    crate::pilot::emit(event);
}

fn click(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    crate::interrupt::check_interrupt()?;
    let _auto = crate::interrupt::global().enter_automation();
    let t = resolve(ctx, a, "loc", "label")?;
    let (x, y) = t.pt;
    target_activity(&t,"click","Click");
    let callout = match t.label_name.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(nm) => format!("Click: {nm}"),
        None => format!("Click ({x}, {y})"),
    };
    ov.notify_target_callout(
        crate::overlay::ActionKind::Click,
        (x, y),
        callout.clone(),
        format!("Click ({x},{y})"),
        callout,
        28.0,
        Some("ACTIVE".into()),
    );
    let button = arg_str(a, "button").unwrap_or_else(|| "left".into());
    if !matches!(button.as_str(), "left" | "right" | "middle") {
        return Err(format!("Invalid button '{button}'"));
    }
    let clicks = arg_i64(a, "clicks").unwrap_or(1).clamp(0, 20) as u32;
    let window_handle = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok());
    let handle_pid = window_handle.and_then(sys::visible_window).map(|w|w.pid);
    let target = if ax::trusted() {
        t.el.clone().or_else(|| match handle_pid.filter(|p| *p > 0) {
            Some(hp) => ax::element_in_window_at(hp, window_handle, x, y).ok(),
            None => ax::element_at(x, y).ok(),
        })
    } else {
        None
    };
    if let Some(id)=window_handle {
        // The window list says where an event to this app lands. A file dialog
        // sheet or open Chrome dropdown popup is a sibling same-PID window on top.
        let lands = handle_pid
            .and_then(|p| sys::window_under(p, x, y))
            .is_some_and(|(under, _)| under == id || handle_pid.is_some_and(|p| sys::same_pid_popup_under(p, id, x, y)));
        // An open menu is its own window on top, and its items report no window.
        let matches = lands
            || target.as_ref().is_some_and(|el| {
                Some(el.pid()) == handle_pid
                    && (matches!(el.role().as_str(), "AXMenuItem" | "AXPopover" | "AXMenu")
                        || inside_window(el, id))
            });
        if !matches{
            // Say what is there, so the next move can deal with it in one try.
            let there=holds(target.as_ref());
            return Err(format!("Target does not match the selected window.{there} No click sent.").into())
        }
    }
    let pid = handle_pid.filter(|p| *p > 0).or_else(|| target.as_ref().map(|e| e.pid()).filter(|p| *p > 0)).or_else(sys::front_pid).unwrap_or(0);
    if bg && window_handle.is_none() && t.label_idx.is_none() && stray(pid) {
        return Err(THEIRS.into());
    }
    record_last_target_pid(pid);
    let target_role = target.as_ref().map(|e| e.role());
    if std::env::var_os("PILOT_TRACE").is_some() {
        eprintln!("click ({x},{y}) pid {pid} window {window_handle:?} role {target_role:?} web {:?} bg {bg}", target.as_ref().map(ax::in_web_page));
    }
    let target_label = t
        .label_name
        .clone()
        .or_else(|| target.as_ref().and_then(|e| e.str_attr("AXTitle").or_else(|| e.str_attr("AXDescription"))).filter(|s| !s.trim().is_empty()));

    // Wave 11 [W11-02]: Zero-schema-change Click(clicks=0) Visual Teaching Mode routing.
    // Draws a pulsing ring + instructional callout WITHOUT moving the mouse or stealing focus.
    if clicks == 0 {
        let teach_note = arg_str(a, "note");
        let annotate = arg_bool(a, "annotate", false);
        if annotate || teach_note.is_some() || crate::overlay_draw::global_teach().is_enabled() {
            let (rx, ry, rw, rh) = target
                .as_ref()
                .and_then(|e| e.frame())
                .map(|r| (r.left, r.top, r.w().max(24), r.h().max(24)))
                .unwrap_or((x - 28, y - 18, 56, 36));
            let label = teach_note
                .or_else(|| target_label.clone().map(|nm| format!("Click '{nm}'")))
                .unwrap_or_else(|| format!("Target ({x}, {y})"));
            let focused_win = sys::focused_window_light();
            let step = crate::overlay_draw::TeachStep {
                x: rx,
                y: ry,
                w: rw,
                h: rh,
                label: label.clone(),
                step_num: 1,
                total_steps: 1,
                target_ref: t.label_idx.map(|i| format!("#{i}")),
                anchor_pid: focused_win.as_ref().map(|w| w.pid),
                anchor_window_id: focused_win.as_ref().map(|w| w.id),
                anchor_win_origin: focused_win.as_ref().map(|w| (w.rect.left, w.rect.top)),
                anchor_snapshot_gen: Some(ax::snapshot_cache_gen()),
                anchor_ax_name: target_label.clone(),
                anchor_state: "tracked".into(),
                expected_app: arg_str(a, "expected_app")
                    .or_else(|| focused_win.as_ref().map(|w| w.app.clone()).filter(|s| !s.trim().is_empty())),
                coach_hint: None,
            };
            let st = crate::overlay_draw::global_teach().start_steps(vec![step]);
            ov.notify_teach(st.current_step.clone());
            return Ok(format!(
                "Visual Teaching Mode: highlighted '{label}' at ({x},{y}) without clicking or stealing focus."
            ));
        }
        ax::require_trust()?;
        input::move_for_action((x, y))?;
        return Ok(format!("Moved the mouse pointer to ({x},{y})."));
    }

    // Wave 11 [W11-02] + Wave 19 [W19-03]: Pre-action SafetyGate confirmation + pulsing target highlight.
    if let Some(ref lbl) = target_label {
        if let Some(reason) = crate::safety_gate::classify_ui_action(lbl) {
            let (tx, ty) = t.pt;
            crate::safety_gate::global_gate().check_blocking(
                "Click",
                lbl,
                reason,
                crate::interrupt::global(),
                |info| {
                    if info.is_some() {
                        ov.notify_annotation(crate::overlay::AnnotationSpec {
                            shape: "rect".into(),
                            x: (tx.saturating_sub(28)) as f64,
                            y: (ty.saturating_sub(18)) as f64,
                            w: 56.0,
                            h: 36.0,
                            x2: 0.0,
                            y2: 0.0,
                            radius: 0.0,
                            text: Some(format!("REVIEW: {}", lbl.chars().take(32).collect::<String>())),
                            color: Some("#FF5870".into()),
                            ttl_ms: Some(15_000),
                            tag: Some("safety_gate".into()),
                            clear_tag: None,
            replace_tag: true,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
                        });
                    } else {
                        ov.notify_annotation(crate::overlay::AnnotationSpec {
                            shape: "clear".into(),
                            x: 0.0,
                            y: 0.0,
                            w: 0.0,
                            h: 0.0,
                            x2: 0.0,
                            y2: 0.0,
                            radius: 0.0,
                            text: None,
                            color: None,
                            ttl_ms: None,
                            tag: None,
                            clear_tag: Some("safety_gate".into()),
            replace_tag: true,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
                        });
                    }
                    ov.notify_safety_gate(info);
                },
            )?;
        }
    }

    // Take the baseline after any human review, not before a potentially long pause.
    crate::pilot::availability::require_desktop()?;
    crate::interrupt::check_interrupt()?;
    let before = (pid>0).then(||click_state(pid, target.as_ref()));
    let before_popup_wins = if pid > 0 { sys::pid_window_bounds(pid) } else { Vec::new() };
    // A keypad's button changes a readout elsewhere in the window, not itself.
    let aimed = (pid>0).then(|| {
        window_handle
            .and_then(sys::visible_window)
            .filter(|w| w.pid == pid)
            .and_then(|w| sys::resolve_ax_window_for(&w))
            .or_else(|| target.as_ref().and_then(|e| e.el_attr("AXWindow")))
            .or_else(|| El::app(pid).el_attr("AXFocusedWindow"))
    }).flatten();
    let said = aimed.as_ref().and_then(ax::words_of);
    // Always capture an in-memory window baseline so keypad/calendar clicks that
    // update a display elsewhere in the window are verified by the tiled witness
    // instead of firing false `[FAILED: no_effect]` (`AF-01`).
    let drawn = aimed.as_ref().and_then(picture_of);
    let control_delta=||before.as_ref()?.control.difference(&ControlState::read(target.as_ref()?));
    let closing=if clicks==1 && button=="left" && handle_pid==Some(pid) && target.as_ref()
        .and_then(|e|e.str_attr("AXSubrole")).as_deref()==Some("AXCloseButton"){window_handle}else{None};
    let after = |msg: String, already_verified: bool| -> R<String> {
        ax::invalidate_snapshot_cache();
        sys::invalidate_windows_cache();
        if let Some(choice)=before.as_ref().and_then(|state|state.control.choice.as_ref()){
            if let Some(ms)=choice.settle()?{
                return Ok(format!("{msg} [verified: popup AXValue after {ms}ms]"));
            }
            // A menu disappearing does not prove the requested item took effect.
            return Err("[FAILED: no_effect] the popup did not confirm the selected item. Do not replay blindly.".into());
        }
        if let Some(id)=closing {
            // A single-window app can exit before the second AX read. Require
            // both process termination and disappearance of the exact window.
            let start=Instant::now();
            loop {
                crate::interrupt::check_interrupt()?;
                if ax::is_pid_exited(pid) && sys::visible_window(id).is_none(){
                    return Ok(format!("{msg} [verified: window closed, app exited]"));
                }
                if start.elapsed()>=Duration::from_millis(245) || !ax::is_pid_exited(pid) &&
                    before.as_ref().is_some_and(|b|changed(&b.windows,&click_state(pid,None).windows)){break}
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        if already_verified {return Ok(msg);}
        if let Some(before) = &before {
            let started = Instant::now();
            let until = started + CLICK_SETTLE;
            let mut looks = CLICK_WORDS.into_iter().map(|after| started + after).peekable();
            let reworded = || said.is_some_and(|(was, _)| aimed.as_ref().and_then(ax::words_of).is_some_and(|(now, _)| now != was));
            let mut idle_gate = crate::pilot::idle_gate::AdaptiveIdleGate::new(
                crate::pilot::idle_gate::IdleGateConfig::click_settle(),
            );
            idle_gate.begin(0);
            if let Some(was) = drawn.as_ref() {
                let base_tiles = crate::pilot::idle_gate::hash_bgra_tiles_8x8(&was.bgra, was.width, was.height);
                let ax_h = if pid > 0 { ax::pid_epoch(pid) } else { 0 };
                let _ = idle_gate.observe(0, &base_tiles, ax_h, false);
            }
            loop {
                let now = click_state(pid,target.as_ref());
                if let Some(attr)=before.control.difference(&now.control){
                    return Ok(format!("{msg} [verified: {attr}]"));
                }
                if changed(&before.windows,&now.windows) || changed(&before.title,&now.title)
                    || matches!((&before.focus,&now.focus),(Some(old),Some(new)) if !old.same(new)) {
                    return Ok(format!("{msg} [verified: target state]"));
                }
                if pid > 0 && popup_window_bounds_changed(&before_popup_wins, &sys::pid_window_bounds(pid)) {
                    return Ok(format!("{msg} [verified: popup menu changed]"));
                }
                let elapsed_ms = started.elapsed().as_millis() as u64;
                // Early, so a key on a keypad is not held up.
                let ending = Instant::now() >= until;
                if looks.next_if(|at| Instant::now() >= *at).is_some() || ending {
                    if reworded() {
                        return Ok(format!("{msg} [verified: the window's words changed]"));
                    }
                }
                // Adaptive 8x8 tile-hash settle gate (`AF-17`): verify window redraws as soon
                // as tiles stabilize (50-90 ms) instead of blocking the full 500 ms ceiling.
                if elapsed_ms >= 35 || ending {
                    if let Some((was, now_pic)) = drawn.as_ref().and_then(|was| aimed.as_ref().and_then(picture_of).map(|n| (was, n))) {
                        let tiles = crate::pilot::idle_gate::hash_bgra_tiles_8x8(&now_pic.bgra, now_pic.width, now_pic.height);
                        let ax_h = if pid > 0 { ax::pid_epoch(pid) } else { 0 };
                        let settled = ending
                            || matches!(
                                idle_gate.observe(elapsed_ms, &tiles, ax_h, false),
                                crate::pilot::idle_gate::SettleDecision::Ready { .. }
                            );
                        if settled {
                            match redrawn_click(was, &now_pic, (x, y)) {
                                WindowDeltaWitness::OffButtonDisplay { dirty_tiles, changed_px } => {
                                    return Ok(format!("{msg} [verified: window display changed ({dirty_tiles} tiles, {changed_px} px, {elapsed_ms}ms)]"));
                                }
                                WindowDeltaWitness::PictureChanged { .. } => {
                                    return Ok(format!("{msg} [verified: the window's picture changed ({elapsed_ms}ms)]"));
                                }
                                WindowDeltaWitness::NoChange => {
                                    if ending || elapsed_ms >= 140 {
                                        if reworded() {
                                            return Ok(format!("{msg} [verified: the window's words changed]"));
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    } else if ending {
                        break;
                    }
                }
                crate::interrupt::check_interrupt()?;
                std::thread::sleep(Duration::from_millis(25));
                ax::invalidate_snapshot_cache();
                sys::invalidate_windows_cache();
            }
        }
        // A system prompt or another app's window on top of the spot is the
        // usual reason, and only the name of it tells the model what to do.
        let there=holds(ax::element_at(x,y).ok().as_ref().filter(|el|el.pid()!=pid).or(target.as_ref()));
        Err(format!("{NOTHING_CHANGED}, focus, control or pixels.{there} Do not replay blindly."))
    };
    let click_word = format_click_count_word(clicks);
    let mut why = String::new();
    // Outside the Pilot app a named window is clicked without the pointer. In
    // the app it has just been raised, so the owner sees the pointer do it.
    if (bg || (window_handle.is_some() && !crate::pilot::guides::desktop())) && button != "middle" {
        let verify_bg = true;
        let pre_bg = if verify_bg {
            Some(ActionEffectSnapshot::capture(pid, (x, y), target.as_ref()))
        } else {
            None
        };
        let bg_pid = if pid > 0 { Some(pid) } else { None };
        if button == "left" {
            if let Some(start) = &target {
                let by_point = t.label_idx.is_none().then_some((x, y));
                if let Some(how) = ax::panel_click(start, by_point, clicks)? {
                    return after(format!("{click_word} left clicked in the file dialog at ({x},{y}) in the background ({how}; mouse and focus untouched)."), true);
                }
            }
        }
        match ax::background_click_multi(t.el.as_ref(), bg_pid, x, y, button == "right", clicks) {
            Ok(how) => {
                // Asking a busy app what changed only waits on it again, once per
                // question. The report that follows reads it when it is ready.
                if how == ax::BUSY_PRESS {
                    return after(format!("{click_word} {button} pressed at ({x},{y}) in the background ({how}; mouse and focus untouched)."), true);
                }
                // The click read the selection back; its redraw can be too small to see.
                if how == "AXSelected" {
                    crate::agent::record_action_verify(true, false, 0);
                    return after(format!("{click_word} {button} clicked {} at ({x},{y}) in the background (selected it; mouse and focus untouched). [verified: AXSelected]", target.as_ref().map(describe_el).unwrap_or_default()), true);
                }
                // No display poll for an exact state change on an occluded control.
                if let Some(attr)=control_delta() {
                    crate::agent::record_action_verify(true,false,0);
                    return after(format!("Target changed via {how} [verified: {attr}]"),true);
                }
                let vtag = if let Some(snap_val) = pre_bg {
                    if let Some(rcpt) = ActionEffectVerifier::probe_delta_receipt(&snap_val, Duration::from_millis(52))? {
                        crate::agent::record_action_verify(true, false, rcpt.ms);
                        format_delta_receipt(&rcpt)
                    } else {
                        crate::agent::record_action_verify(false, false, 52);
                        String::new()
                    }
                } else {
                    String::new()
                };
                // Opening is one action however many clicks asked for it.
                let did = if how == "AXOpen" { how.clone() } else { format!("{how} x{clicks}") };
                return after(format!("{click_word} {button} clicked {} at ({x},{y}) in the background ({did}; mouse and focus untouched).{vtag}", target.as_ref().map(describe_el).unwrap_or_default()), !vtag.is_empty());
            }
            Err(e) => {
                crate::interrupt::check_interrupt()?;
                crate::pilot::availability::require_desktop()?;
                if before.as_ref().is_some_and(|s|s.control.choice.is_some()) || closing.is_some(){
                    return after("Checked after an inconclusive AX request.".to_owned(),false);
                }
                if let Some(attr)=control_delta() {
                    return after(format!("Target changed after AX request [verified: {attr}]"),true);
                }
                if pid > 0 {
                    // Fallback: CGEventPostToPid delivers clicks directly to target PID/window without moving real cursor or stealing focus
                    clear_of(t.label_idx.and(t.el.as_ref()), x, y)?;
                    input::click_to_pid_window(pid, window_handle, x, y, &button, clicks);
                    // A field that already had the caret changes nothing when clicked.
                    if let Some(field) = target.as_ref().filter(|t| matches!(t.role().as_str(), "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox")) {
                        std::thread::sleep(Duration::from_millis(40));
                        if El::app(pid).el_attr("AXFocusedUIElement").is_some_and(|f| f.same(field)) {
                            return Ok(format!("{click_word} {button} clicked {} at ({x},{y}) behind the owner's work [verified: has the caret].", describe_el(field)));
                        }
                    }
                    let vtag = if let Some(snap_val) = pre_bg {
                        if let Some(rcpt) = ActionEffectVerifier::probe_delta_receipt(&snap_val, Duration::from_millis(52))? {
                            crate::agent::record_action_verify(true, false, rcpt.ms);
                            format_delta_receipt(&rcpt)
                        } else {
                            crate::agent::record_action_verify(false, false, 52);
                            String::new()
                        }
                    } else {
                        String::new()
                    };
                    return after(format!("{click_word} {button} clicked {} at ({x},{y}) in the background (CGEventPostToPid pid={pid} x{clicks}; AX fallback: {e}; mouse and focus untouched).{vtag}", target.as_ref().map(describe_el).unwrap_or_default()), !vtag.is_empty());
                }
                why = e;
            }
        }
    }
    ax::require_trust()?;
    if bg {return Err("background click unavailable, pointer untouched".into());}
    let verify_enabled = true;
    let pre_snap = if verify_enabled {
        Some(ActionEffectSnapshot::capture(pid, (x, y), target.as_ref()))
    } else {
        None
    };
    let was_unfocused = pid > 0 && sys::front_pid() != Some(pid);
    clear_of(t.label_idx.and(t.el.as_ref()), x, y)?;
    input::move_for_action((x, y))?;
    crate::interrupt::check_interrupt()?;
    input::click(x, y, &button, clicks);
    let mut verified_ok = false;
    let verify_tag = if let Some(snap_val) = pre_snap {
        if let Some(rcpt) = ActionEffectVerifier::probe_delta_receipt(&snap_val, Duration::from_millis(52))? {
            crate::agent::record_action_verify(true, false, rcpt.ms);
            verified_ok = true;
            format_delta_receipt(&rcpt)
        } else if let Some(attr)=control_delta() {
            verified_ok=true;
            crate::agent::record_action_verify(true,false,52);
            format!(" [verified: {attr}]")
        } else if click_retry_allowed(
            clicks,
            &button,
            target_label.as_deref(),
            target_role.as_deref(),
            was_unfocused && (pid > 0 && sys::front_pid() != Some(pid)),
        ) {
            // Wave 11 [W11-01]: Auto-retry restricted strictly to unfocused-window recovery.
            crate::interrupt::check_interrupt()?;
            let _ = El::app(pid).set_bool("AXFrontmost", true);
            std::thread::sleep(Duration::from_millis(20));
            let (rx, ry) = target
                .as_ref()
                .and_then(|e| e.frame())
                .map(|r| r.center())
                .or_else(|| resolve(ctx, a, "loc", "label").ok().map(|nt| nt.pt))
                .unwrap_or((x, y));
            let retry_snap = ActionEffectSnapshot::capture(pid, (rx, ry), target.as_ref());
            input::move_for_action((rx, ry))?;
            crate::interrupt::check_interrupt()?;
            input::click(rx, ry, &button, clicks);
            if let Some(rcpt) = ActionEffectVerifier::probe_delta_receipt(&retry_snap, Duration::from_millis(64))? {
                crate::agent::record_action_verify(true, true, rcpt.ms);
                verified_ok = true;
                format!(" [retried: 1x ->{}]", format_delta_receipt(&rcpt).trim_start_matches(" [verified:").trim_end_matches(']'))
            } else {
                crate::agent::record_action_verify(false, true, 64);
                String::new()
            }
        } else {
            crate::agent::record_action_verify(false, false, 52);
            String::new()
        }
    } else {
        String::new()
    };
    let word = click_word;
    let note = if why.is_empty() { String::new() } else { format!(" (background action unavailable: {why}; used the real mouse)") };
    after(format!("{word} {button} clicked {} at ({x},{y}).{note}{verify_tag}", target.as_ref().map(describe_el).unwrap_or_default()), verified_ok)
}

/// Whether an element sits inside a window. A file dialog is a sheet with a
/// window number of its own, yet reports the window behind it as its AXWindow,
/// so what contains the element is asked too.
fn inside_window(el: &El, id: u32) -> bool {
    [el.el_attr("AXWindow"), el.el_attr("AXTopLevelUIElement")].into_iter().flatten().any(|w| w.window_id() == Some(id))
        || std::iter::successors(Some(el.clone()), |e| e.parent()).take(24).any(|e| e.window_id() == Some(id))
}

fn type_tool(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    crate::interrupt::check_interrupt()?;
    let _auto = crate::interrupt::global().enter_automation();
    let text = arg_str(a, "text").ok_or("text is required")?;
    if a.get("loc").is_none_or(Value::is_null) && arg_i64(a, "label").is_none() {
        return type_focused(a, &text, bg, ov);
    }
    let mut t = resolve_opts(ctx, a, "loc", "label", false)?;
    if let Some(wid)=arg_i64(a,"window_handle") {
        let win=u32::try_from(wid).ok().and_then(sys::visible_window).ok_or("Target window unavailable. No text sent.")?;
        if t.el.is_none(){t.el=ax::element_at_pid(win.pid,t.pt.0,t.pt.1).ok();}
        let Some(el)=t.el.as_ref().filter(|e|e.pid()==win.pid) else{return Err("The control belongs to a different process".into());};
        if !inside_window(el,win.id){
            return Err("Label belongs to a different window. Text withheld.".into());
        }
    }
    target_activity(&t,"typing","Type");
    let callout = "Typing".to_string();
    ov.notify_target_callout(
        crate::overlay::ActionKind::Type,
        t.pt,
        "Typing...".into(),
        format!("Type ({},{})", t.pt.0, t.pt.1),
        callout,
        24.0,
        Some("ACTIVE".into()),
    );
    let caret = arg_str(a, "caret_position").unwrap_or_else(|| "idle".into());
    let clear = arg_bool(a, "clear", false);
    let press_enter = arg_bool(a, "press_enter", false);
    if press_enter {
        let front_app = sys::focused_window_light().map(|w| w.app).unwrap_or_default();
        let focused_lbl = t.el.as_ref().map(describe_el).unwrap_or_default();
        if let Some(reason) = crate::safety_gate::classify_type_enter_action(&focused_lbl, &front_app) {
            crate::safety_gate::global_gate().check_blocking(
                "Type(enter)",
                &focused_lbl,
                reason,
                crate::interrupt::global(),
                |info| ov.notify_safety_gate(info),
            )?;
        }
    }
    if bg && t.label_idx.is_none() && arg_i64(a, "window_handle").is_none() {
        let at = t.el.as_ref().map(El::pid).or_else(|| ax::element_at(t.pt.0, t.pt.1).ok().map(|e| e.pid()));
        if stray(at.unwrap_or(0)) {
            return Err(THEIRS.into());
        }
    }
    let t0 = Instant::now();
    let res = type_into(&t, &text, clear, &caret, press_enter, bg);
    crate::agent::record_action_verify(res.is_ok(), false, t0.elapsed().as_millis() as u64);
    ax::invalidate_snapshot_cache();
    crate::interrupt::check_interrupt()?;
    res
}

/// Puts `text` in place of everything in a field, the way typing over it does.
fn replace_selection(field: &El, text: &str) -> bool {
    if !(field.settable("AXSelectedTextRange") && field.settable("AXSelectedText")) {
        return false;
    }
    let Some(old) = field.str_attr("AXValue") else { return false };
    let all = super::text::cf_range(0, old.encode_utf16().count());
    !all.get().is_null() && field.set("AXSelectedTextRange", all.get()).is_ok() && field.set_str("AXSelectedText", text).is_ok()
}

/// No target named: the keys go to whatever has the focus, as a person's would.
/// Writes into the field that has focus inside one app, wherever that app's
/// window is. No keyboard, clipboard or front window involved. False means the
/// field did not change, so keys are still safe to send.
fn insert_focused(pid: i32, text: &str) -> bool {
    let Some(field) = El::app(pid).el_attr("AXFocusedUIElement") else { return false };
    if !matches!(field.role().as_str(), "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") { return false }
    let read = || field.str_attr("AXValue").unwrap_or_default();
    let before = read();
    let changed = || {
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_millis(250) {
            if read() != before { return true }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    if field.settable("AXSelectedText") && field.set_str("AXSelectedText", text).is_ok() && changed() { return true }
    field.settable("AXValue") && field.set_str("AXValue", &format!("{before}{text}")).is_ok() && changed()
}

fn type_focused(a: &Value, text: &str, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let window = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok()).and_then(sys::visible_window);
    // With its own keys, the focus that counts is in the app it was working in.
    let worked = || Some(crate::client::last_pid(&LAST_TARGET_PID)).filter(|p| *p > 0 && !ax::is_pid_exited(*p));
    let pid = match &window {
        Some(w) => w.pid,
        None if bg => worked().ok_or("Name the window to type into. No text sent.")?,
        None => sys::front_pid().ok_or("Nothing has the keyboard. No text sent.")?,
    };
    let press_enter = arg_bool(a, "press_enter", false);
    let enter = press_enter || text.ends_with('\n');
    if enter {
        let front_app = sys::focused_window_light().map(|w| w.app).unwrap_or_default();
        if let Some(reason) = crate::safety_gate::classify_type_enter_action("", &front_app) {
            crate::safety_gate::global_gate().check_blocking("Type(enter)", "", reason, crate::interrupt::global(), |info| ov.notify_safety_gate(info))?;
        }
    }
    ov.notify(crate::overlay::OverlayEvent::simple(crate::overlay::ActionKind::Type, None, None, "Typing".into(), "Type".into()));
    let body = text.trim_end_matches('\n');
    let mut focused = focused_el(pid);
    // An open date picker holds the keyboard and takes no digits. Closing it
    // hands the keyboard back to the field.
    let picker = |f: &El| f.role() == "AXDateTimeArea" && date_parts(f).is_none();
    let a_date = date_segments(body, &["year".into(), "month".into(), "day".into()]).is_some();
    if a_date && focused.as_ref().is_some_and(picker) {
        if bg { input::shortcut_to_pid(pid, "escape")?; } else { input::shortcut("escape")?; }
        let _ = super::excel::wait(400, || focused_el(pid).filter(|f| date_parts(f).is_some()));
        focused = focused_el(pid);
    }
    // A date or time field has nothing to write into: its spinners take keys.
    let date = focused.as_ref().and_then(|f| date_spinners(f, body))
        .filter(|parts| date_segments(body, &parts.iter().map(el_name).collect::<Vec<_>>()).is_some());
    if let Some(parts) = date {
        return type_date(&parts, body, enter, bg);
    }
    // Replacing what is there needs the field itself, as naming it would.
    if arg_bool(a, "clear", false) {
        let target = focused.as_ref().filter(|f| is_texty(&f.role()))
            .and_then(|f| Some(Target { pt: f.frame()?.center(), el: Some(f.clone()), label_idx: None, label_name: None }))
            .ok_or("Nothing with the keyboard can be cleared. Name the field with loc or label. No text sent.")?;
        let done = type_into(&target, body, true, "idle", enter, bg);
        ax::invalidate_snapshot_cache();
        return done;
    }
    // Only a text field takes a whole string from one key event.
    let field = focused.filter(|f| matches!(f.role().as_str(), "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox"));
    if bg {
        // A page behind another window drops posted keys. Filling its field after
        // a real click arrives, so that is how a web field is typed into.
        if let Some(f) = field.as_ref().filter(|f| !body.is_empty() && ax::in_web_page(f)) {
            if let Some(pt) = f.frame().map(|r| r.center()) {
                let target = Target { pt, el: Some(f.clone()), label_idx: None, label_name: None };
                let done = type_into(&target, body, false, "idle", enter, true);
                ax::invalidate_snapshot_cache();
                return done;
            }
        }
        let read = || field.as_ref().and_then(|f| f.str_attr("AXValue"));
        let before = read();
        if field.is_none() {
            input::press_to_pid(pid, text)?;
        } else if !body.is_empty() && insert_focused(pid, body) {
            input::type_to_pid(pid, &text[body.len()..])?;
        } else {
            input::type_to_pid(pid, text)?;
        }
        // Keys sent to a window behind another can be dropped without a sound.
        // Say so instead of claiming it, unless Return is meant to empty the field.
        if !body.is_empty() && before.is_some() {
            let asked = Instant::now();
            while read() == before && asked.elapsed() < Duration::from_millis(400) {
                std::thread::sleep(Duration::from_millis(15));
            }
            if std::env::var_os("PILOT_TRACE").is_some() {
                eprintln!("typed pid {pid} role {:?} web {:?} len {:?} -> {:?}", field.as_ref().map(El::role), field.as_ref().map(ax::in_web_page), before.as_ref().map(String::len), read().map(|v| v.len()));
            }
            if read() == before && !text.ends_with('\n') {
                return Err("[FAILED: unverified] typed, but the field still reads the same, so it may not have arrived. Look before typing it again.".into());
            }
        } else if std::env::var_os("PILOT_TRACE").is_some() {
            eprintln!("typed pid {pid} with no readable field");
        }
    } else {
        if sys::front_pid() != Some(pid) {
            return Err("keyboard target lost focus".into());
        }
        if field.is_some() { input::type_text(text) } else { input::press_text(text) }
    }
    // A trailing new line has already gone as Return.
    if press_enter && !text.ends_with('\n') {
        if bg { input::shortcut_to_pid(pid, "return")?; } else { input::shortcut("return")?; }
    }
    ax::invalidate_snapshot_cache();
    crate::interrupt::check_interrupt()?;
    Ok(format!("Typed {}", input::redact_payload_receipt(text)))
}

fn scroll(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    crate::interrupt::check_interrupt()?;
    let _auto = crate::interrupt::global().enter_automation();
    let at = if a.get("loc").map(|v| !v.is_null()).unwrap_or(false) || arg_i64(a, "label").is_some() { Some(resolve(ctx, a, "loc", "label")?) } else { None };
    let ty = arg_str(a, "type").unwrap_or_else(|| "vertical".into());
    let dir = arg_str(a, "direction").unwrap_or_else(|| "down".into());
    if let Some(t) = at.as_ref() {
        ov.notify_target_callout(
            crate::overlay::ActionKind::Scroll,
            t.pt,
            format!("Scroll {dir}"),
            format!("Scroll {dir}"),
            format!("Scroll {dir}"),
            22.0,
            Some("ACTIVE".into()),
        );
    } else {
        ov.notify(crate::overlay::OverlayEvent::simple(crate::overlay::ActionKind::Scroll, None, None, format!("Scroll {dir}"), "Scroll".into()));
    }
    let n = arg_i64(a, "wheel_times").unwrap_or(1).clamp(1, 1000) as i32;
    let (horiz, amt) = match (ty.as_str(), dir.as_str()) {
        ("vertical", "up") => (false, n),
        ("vertical", "down") => (false, -n),
        ("horizontal", "left") => (true, n),
        ("horizontal", "right") => (true, -n),
        _ => return Err(format!("Invalid direction '{dir}' for {ty} scroll")),
    };
    let window_handle = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok());
    let handle_win = window_handle.and_then(sys::visible_window);
    let handle_pid = handle_win.as_ref().map(|w| w.pid).filter(|p| *p > 0);
    let (x, y) = at
        .as_ref()
        .map(|t| t.pt)
        .or_else(|| handle_win.as_ref().map(|w| w.rect.center()))
        .unwrap_or_else(sys::cursor);
    crate::pilot::sight::acted(crate::pilot::sight::Area::around(x as f64, y as f64));
    let target = at.as_ref().and_then(|t| t.el.clone()).or_else(|| {
        if let Some(hp) = handle_pid {
            ax::element_in_window_at(hp, window_handle, x, y).ok()
        } else {
            ax::element_at(x, y).ok()
        }
    });
    let pid = handle_pid
        .or_else(|| target.as_ref().map(|e| e.pid()).filter(|p| *p > 0))
        .ok_or("no scroll target")?;
    let bars=||target.as_ref().map(|el|ax::ancestors(el.clone(),8).iter()
        .filter_map(|e|e.el_attr(if horiz {"AXHorizontalScrollBar"}else{"AXVerticalScrollBar"}))
        .filter_map(|b|b.f64_attr("AXValue")).collect::<Vec<_>>()).unwrap_or_default();
    let before=bars();
    let pre=ActionEffectSnapshot::capture(pid,(x,y),target.as_ref());
    // Screen changes only count for an unoccluded window in front. Any background
    // scroll (including a window occluded by a sibling window of the same app)
    // or non-frontmost app compares the target window's own backing pixels.
    let behind = if should_verify_scroll_window_backing(bg, sys::front_pid(), pid) {
        handle_win
            .as_ref()
            .and_then(sys::resolve_ax_window_for)
            .or_else(|| target.as_ref().and_then(|e| e.el_attr("AXWindow")))
    } else {
        None
    };
    let was=behind.as_ref().and_then(picture_of);
    let verify=|| -> R<String> {
        if !before.is_empty() && super::excel::wait(64,||{
            let now=bars();
            (now.len()==before.len() && now!=before).then_some(())
        }).is_ok(){return Ok(format!("Scrolled {ty} {dir} [verified: scrollbar]"));}
        if let (Some(window),Some(was))=(&behind,&was) {
            if super::excel::wait(600,||picture_of(window).filter(|now|redrawn(was,now)).map(drop)).is_ok(){
                return Ok(format!("Scrolled {ty} {dir} [verified: window behind]"));
            }
        }
        let delta=ActionEffectVerifier::probe_delta_receipt(&pre,Duration::from_millis(100))?
            .ok_or("[FAILED: no_effect] no observed scroll on target")?;
        Ok(format!("Scroll {ty} {dir} {}",format_delta_receipt(&delta)))
    };
    if bg {
        if at.is_none() && window_handle.is_none() {
            return Err("background scroll requires an explicit target".into());
        }
        let wheel_amt = if horiz { -amt } else { amt };
        match ax::background(target.as_ref(), x, y, &BgAct::Scroll { horiz, amount: amt }) {
            Ok(_) => {
                ax::invalidate_snapshot_cache();
                match verify() {
                    Ok(ok) => return Ok(ok),
                    Err(first_err) => {
                        if input::scroll_to_pid_window(pid, window_handle, x, y, horiz, wheel_amt) {
                            ax::invalidate_snapshot_cache();
                            return verify();
                        }
                        return Err(first_err);
                    }
                }
            }
            Err(why) => {
                if !input::scroll_to_pid_window(pid, window_handle, x, y, horiz, wheel_amt) {
                    return Err(why);
                }
                ax::invalidate_snapshot_cache();
                return verify();
            }
        }
    }
    ax::require_trust()?;
    if let Some(t) = &at {
        input::move_for_action(t.pt)?;
        std::thread::sleep(Duration::from_millis(5));
    }
    crate::interrupt::check_interrupt()?;
    input::scroll(horiz, if horiz { -amt } else { amt });
    ax::invalidate_snapshot_cache();
    verify()
}

/// The points a drag passes through: the whole "path" when one is given.
fn drag_points(a: &Value, start: (i32, i32), end: (i32, i32)) -> Vec<(i32, i32)> {
    let path: Vec<_> = parse_list(a.get("path")).unwrap_or_default().iter().filter_map(|p| parse_point(Some(p))).collect();
    if path.len() > 2 { path } else { vec![start, end] }
}

fn move_tool(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    crate::interrupt::check_interrupt()?;
    let _auto = crate::interrupt::global().enter_automation();
    let dur = arg_f64(a, "duration").unwrap_or(0.0).clamp(0.0, 10.0);
    // `AF-06`: Continuous cubic Bezier + tablet-pressure stroke engine on `Move`
    // (`curve` SVG path M/L/Q/C/Z or `strokes` batch, zero new MCP tool names).
    if let Some((plans, roi)) = crate::pilot::stroke::plans_from_move_args(a, dur)? {
        ax::require_trust()?;
        let see_roi = arg_bool(a, "see_roi", false);
        let mut total_arc = 0.0f64;
        let mut total_ms = 0.0f64;
        let mut total_samples = 0usize;
        if bg {
            let pid = arg_i64(a, "window_handle")
                .and_then(|h| u32::try_from(h).ok())
                .and_then(sys::visible_window)
                .map(|w| w.pid)
                .unwrap_or_else(|| crate::client::last_pid(&LAST_TARGET_PID));
            for plan in &plans {
                let pts: Vec<(i32, i32)> = plan
                    .samples
                    .iter()
                    .map(|s| (s.x.round() as i32, s.y.round() as i32))
                    .collect();
                input::drag_to_pid(pid, &pts, plan.total_duration_ms / 1000.0)?;
                total_arc += plan.arc_length_px;
                total_ms += plan.total_duration_ms;
                total_samples += plan.samples.len();
            }
        } else {
            for plan in &plans {
                if let Some(first) = plan.samples.first() {
                    ov.notify_target_callout(
                        crate::overlay::ActionKind::Click,
                        (first.x.round() as i32, first.y.round() as i32),
                        format!("Stroke ({:.0}px)", plan.arc_length_px),
                        "Move Stroke".into(),
                        "Bezier stroke".into(),
                        20.0,
                        Some("ACTIVE".into()),
                    );
                }
                input::stroke_plan_interruptible(plan)?;
                total_arc += plan.arc_length_px;
                total_ms += plan.total_duration_ms;
                total_samples += plan.samples.len();
            }
        }
        ax::invalidate_snapshot_cache();
        let roi_tag = if see_roi {
            format!(" roi=[{},{},{},{}] see_roi=true", roi[0], roi[1], roi[2], roi[3])
        } else {
            format!(" roi=[{},{},{},{}]", roi[0], roi[1], roi[2], roi[3])
        };
        return Ok(format!(
            "Executed {} pressure-sensitive Bezier stroke(s) ({total_samples} samples, {:.1} px, {:.0} ms).{roi_tag}",
            plans.len(),
            total_arc,
            total_ms
        ));
    }
    let t = resolve(ctx, a, "loc", "label")?;
    let (x, y) = t.pt;
    ax::require_trust()?;
    let from = parse_point(a.get("from_loc"));
    let is_drag = arg_bool(a, "drag", false) || from.is_some();
    let callout = if is_drag {
        format!("Drag -> ({x}, {y})")
    } else if dur > 0.0 || input::current_glide_mode() != input::CursorGlideMode::Warp {
        format!("Glide -> ({x}, {y})")
    } else {
        format!("Move -> ({x}, {y})")
    };
    ov.notify_target_callout(
        crate::overlay::ActionKind::Click,
        (x, y),
        callout.clone(),
        format!("Move ({x},{y})"),
        callout,
        24.0,
        Some("ACTIVE".into()),
    );
    if bg {
        if !is_drag {
            return Ok(format!("Pointing at ({x},{y}); the owner's pointer did not move."));
        }
        let start = from.ok_or("a background drag needs from_loc")?;
        let pid = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok()).and_then(sys::visible_window).map(|w| w.pid)
            .unwrap_or_else(|| crate::client::last_pid(&LAST_TARGET_PID));
        input::drag_to_pid(pid, &drag_points(a, start, (x, y)), dur)?;
        ax::invalidate_snapshot_cache();
        return Ok(format!("Dragged from ({},{}) to ({x},{y}) without moving the owner's pointer.", start.0, start.1));
    }
    if is_drag {
        let start = from.unwrap_or_else(sys::cursor);
        input::drag_path_interruptible(&drag_points(a, start, (x, y)), dur)?;
        ax::invalidate_snapshot_cache();
        return Ok(format!("Dragged from ({},{}) to ({x},{y}).", start.0, start.1));
    }
    if dur > 0.0 {
        input::smooth_move_interruptible((x, y), dur)?;
    } else {
        input::move_for_action((x, y))?;
    }
    Ok(format!("Moved the mouse pointer to ({x},{y})."))
}

pub(crate) fn should_verify_scroll_window_backing(
    bg: bool,
    front_pid: Option<i32>,
    target_pid: i32,
) -> bool {
    bg || front_pid != Some(target_pid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MultiSelectDispatch {
    BackgroundOnly,
    ForegroundHid,
}

pub(crate) fn select_multi_select_dispatch(bg: bool) -> MultiSelectDispatch {
    if bg {
        MultiSelectDispatch::BackgroundOnly
    } else {
        MultiSelectDispatch::ForegroundHid
    }
}

fn multi_select(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    ov.notify(crate::overlay::OverlayEvent::simple(crate::overlay::ActionKind::Click, None, None, "MultiSelect".into(), "MultiSelect".into()));
    let add = arg_bool(a, "press_ctrl", true);
    let window_handle = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok());
    let handle_pid = window_handle.and_then(sys::visible_window).map(|w| w.pid).filter(|p| *p > 0);
    let mut targets = Vec::new();
    if let Some(l) = parse_list(a.get("labels")) {
        for v in l {
            let i = v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).ok_or("labels must be integers")?;
            targets.push(labelled(ctx, i)?);
        }
    } else if let Some(l) = parse_list(a.get("locs")) {
        for v in l {
            targets.push(Target { pt: parse_point(Some(&v)).ok_or("each loc must be [x, y]")?, el: None, label_idx: None, label_name: None });
        }
    } else {
        return Err("Either locs or labels must be provided.".into());
    }
    let pts: Vec<String> = targets.iter().map(|t| format!("({},{})", t.pt.0, t.pt.1)).collect();
    if select_multi_select_dispatch(bg) == MultiSelectDispatch::BackgroundOnly {
        ax::require_trust()?;
        let resolved: Vec<Option<El>> = targets
            .iter()
            .map(|t| {
                t.el.clone().or_else(|| match handle_pid {
                    Some(hp) => ax::element_in_window_at(hp, window_handle, t.pt.0, t.pt.1).ok(),
                    None => ax::element_at(t.pt.0, t.pt.1).ok(),
                })
            })
            .collect();
        // Rows of one table/outline: set the table's AXSelectedRows directly.
        if resolved.iter().all(Option::is_some) {
            let els: Vec<El> = resolved.iter().filter_map(|e| e.clone()).collect();
            let rows: Vec<El> = els.iter().filter_map(|e| if e.role() == "AXRow" { Some(e.clone()) } else { e.parent().filter(|p| p.role() == "AXRow") }).collect();
            if rows.len() == els.len() {
                if let Some(table) = rows[0].parent() {
                    if rows.iter().all(|r| r.parent().map(|p| p.same(&table)).unwrap_or(false)) && table.settable("AXSelectedRows") {
                        let mut all: Vec<El> = if add { table.els_attr("AXSelectedRows") } else { vec![] };
                        for r in rows {
                            if !all.iter().any(|x| x.same(&r)) {
                                all.push(r);
                            }
                        }
                        let raw: Vec<_> = all.iter().map(|e| e.0).collect();
                        let arr = super::ffi::cfarray(&raw);
                        if table.set("AXSelectedRows", arr.get()).is_ok() {
                            ax::invalidate_snapshot_cache();
                            return Ok(format!("Multi-selected elements in the background (AXSelectedRows) at:\n{}", pts.join("\n")));
                        }
                    }
                }
            }
        }
        // Non-row background targets (e.g., Electron buttons/tabs): use AXPress/AXPick
        // or CGEventPostToPid stamped to window_handle; NEVER fall through to foreground HID.
        let last = targets.len().saturating_sub(1);
        for (idx, (t, el)) in targets.iter().zip(resolved.iter()).enumerate() {
            crate::interrupt::check_interrupt()?;
            if let Err(why) = ax::background(el.as_ref(), t.pt.0, t.pt.1, &BgAct::Click { right: false }) {
                let target_pid = handle_pid.or_else(|| el.as_ref().map(|e| e.pid()).filter(|p| *p > 0));
                match target_pid {
                    Some(tp) if input::click_to_pid_window(tp, window_handle, t.pt.0, t.pt.1, "left", 1) => {}
                    _ => {
                        return Err(format!(
                            "background multi_select unavailable at ({},{}) ({why}); pointer untouched",
                            t.pt.0, t.pt.1
                        ));
                    }
                }
            }
            if idx < last {
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        ax::invalidate_snapshot_cache();
        return Ok(format!("Multi-selected elements in the background at:\n{}", pts.join("\n")));
    }
    ax::require_trust()?;
    let last = targets.len().saturating_sub(1);
    for (idx, t) in targets.iter().enumerate() {
        input::click_flags(t.pt.0, t.pt.1, "left", 1, if add { input::COMMAND } else { 0 });
        if idx < last {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    ax::invalidate_snapshot_cache();
    Ok(format!("Multi-selected elements at:\n{}", pts.join("\n")))
}

fn multi_edit(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    ov.notify(crate::overlay::OverlayEvent::simple(crate::overlay::ActionKind::Type, None, None, "MultiEdit".into(), "MultiEdit".into()));
    let mut items: Vec<(Target, String)> = Vec::new();
    if let Some(l) = parse_list(a.get("labels")) {
        for v in l {
            let arr = v.as_array().ok_or("labels must be [[label, text], ...]")?;
            let i = arr.first().and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).ok_or("bad label")?;
            let text = arr.get(1).map(|t| t.as_str().map(|s| s.to_string()).unwrap_or_else(|| t.to_string())).unwrap_or_default();
            items.push((labelled(ctx, i)?, text));
        }
    } else if let Some(l) = parse_list(a.get("locs")) {
        for v in l {
            let arr = v.as_array().ok_or("locs must be [[x, y, text], ...]")?;
            let x = arr.first().and_then(|x| x.as_f64()).ok_or("bad x")? as i32;
            let y = arr.get(1).and_then(|x| x.as_f64()).ok_or("bad y")? as i32;
            let text = arr.get(2).map(|t| t.as_str().map(|s| s.to_string()).unwrap_or_else(|| t.to_string())).unwrap_or_default();
            items.push((Target { pt: (x, y), el: None, label_idx: None, label_name: None }, text));
        }
    } else {
        return Err("Either locs or labels must be provided.".into());
    }
    let mut out = Vec::new();
    let mut warn = 0;
    for (i, (t, text)) in items.iter().enumerate() {
        crate::interrupt::check_interrupt()?;
        let r = match type_into(t,text,true,"idle",false,bg) {
            Ok(receipt)=>receipt,
            Err(reason)=>{warn+=1;format!("WARNING: field unconfirmed: {reason}")}
        };
        out.push(format!("{}. ({},{}) {}", i + 1, t.pt.0, t.pt.1, r.replace('\n', "\n   ")));
    }
    ax::invalidate_snapshot_cache();
    let head = if warn > 0 { format!("Multi-edited {} fields; {warn} need attention (see WARNING).", items.len()) } else { format!("Multi-edited {} fields; every field verified.", items.len()) };
    let report=format!("{head}\n{}",out.join("\n"));
    if warn>0 {Err(report)}else{Ok(report)}
}

// ---------------------------------------------------------------- WaitFor

async fn wait_for(st: &Arc<AppState>, a: &Value) -> R<String> {
    let cond = arg_str(a, "condition").ok_or("condition is required")?;
    let text = arg_str(a, "text");
    let wname = arg_str(a, "window_name");
    let timeout = arg_f64(a, "timeout").unwrap_or(10.0).clamp(0.0, 300.0);
    let timeout_dur = Duration::from_secs_f64(timeout);
    let mut poll = AdaptivePoll::from_interval_secs(arg_f64(a, "interval"));
    let use_dom = arg_bool(a, "use_dom", false);
    if cond == "visual_change" {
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
        let timeout_ms = arg_i64(a, "timeout_ms")
            .map(|v| v.clamp(50, 60_000) as u64)
            .unwrap_or_else(|| (timeout * 1000.0).clamp(50.0, 60_000.0) as u64);
        let min_dirty = arg_i64(a, "min_dirty_tiles").unwrap_or(1).clamp(1, 256) as u32;
        let ring = crate::vision_ring::global_ring();
        let since_seq = ring.latest_meta().map(|m| m.seq).unwrap_or(0);
        let t0 = Instant::now();
        return match ring.wait_for_change(since_seq, roi, min_dirty, timeout_ms).await {
            Some((seq, dirty, bbox)) => Ok(format!(
                "Condition 'visual_change' satisfied in {}ms (seq={seq}, dirty={dirty}/256, bbox={bbox:?}).",
                t0.elapsed().as_millis()
            )),
            None => Err(format!("Timed out after {timeout_ms}ms waiting for 'visual_change'")),
        };
    }
    let valid = ["text_exists", "active_window", "element_exists", "element_enabled", "focused_element", "visual_change"];
    if !valid.contains(&cond.as_str()) {
        return Err(format!("Unknown condition '{cond}'. Use one of: {}", valid.join(", ")));
    }
    let start = Instant::now();
    loop {
        let (c, t, w) = (cond.clone(), text.clone(), wname.clone());
        let ok = st.worker.run(move |_| check_condition(&c, t.as_deref(), w.as_deref(), use_dom)).await?;
        if ok {
            return Ok(format!("Condition '{cond}' satisfied after {:.2}s.", start.elapsed().as_secs_f64()));
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout_dur {
            return Err(format!("Timed out after {timeout}s waiting for condition '{cond}'"));
        }
        tokio::time::sleep(poll.next_delay(timeout_dur.saturating_sub(elapsed))).await;
    }
}

fn check_condition(cond: &str, text: Option<&str>, wname: Option<&str>, use_dom: bool) -> R<bool> {
    match cond {
        "active_window" => {
            let n = wname.or(text).ok_or("window_name is required for active_window")?;
            // Fast path 1: lightweight CoreGraphics metadata first (<0.5ms, always fresh, zero AX tree walk).
            if let Some(pid) = sys::front_pid() {
                let cg = sys::windows_cg_only();
                if let Some(w) = cg.iter().find(|w| w.pid == pid) {
                    if fuzzy_score(&w.name(), n) >= 600 || fuzzy_score(&w.app, n) >= 600 {
                        return Ok(true);
                    }
                }
            }
            // Fast path 2: lightweight frontmost-app AXFocusedWindow metadata (single attribute, no tree walk).
            let fw = sys::focused_window_light();
            Ok(fw.map(|w| fuzzy_score(&w.name(), n) >= 600 || fuzzy_score(&w.app, n) >= 600).unwrap_or(false))
        }
        "focused_element" => {
            ax::require_trust()?;
            let n = text.ok_or("text is required for focused_element")?.to_lowercase();
            // Lightweight window metadata pre-check when window_name is specified (zero AX tree walk).
            if let Some(nm) = wname {
                let matches_win = sys::focused_window_light()
                    .map(|w| fuzzy_score(&w.name(), nm) >= 600 || fuzzy_score(&w.app, nm) >= 600)
                    .unwrap_or(false);
                if !matches_win {
                    return Ok(false);
                }
            }
            let Some(f) = El::system().el_attr("AXFocusedUIElement") else { return Ok(false) };
            let name = [f.str_attr("AXTitle"), f.str_attr("AXDescription"), f.str_attr("AXValue"), f.str_attr("AXPlaceholderValue")]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            Ok(name.contains(&n))
        }
        _ => {
            ax::require_trust()?;
            let n = text.ok_or("text is required for this condition")?;
            // Lightweight fresh window metadata lookup first (avoids 350ms stale cache and 40-app AX scan).
            let Some(mut w) = (match wname {
                Some(nm) => sys::find_window_light(nm),
                None => sys::focused_window_light(),
            }) else {
                return Ok(false);
            };
            // Fast path: check lightweight window title/app metadata before walking the full AX tree
            // (ax::tree_of root node carries w.name(), so title matches satisfy text_exists/element_exists).
            if !use_dom && matches!(cond, "text_exists" | "element_exists") {
                if w.name().to_lowercase().contains(&n.to_lowercase()) {
                    return Ok(true);
                }
            }
            // Lazily resolve AXUIElement for ONLY this single window's PID before walking the tree.
            if w.el.is_none() {
                w.el = sys::resolve_ax_window_for(&w);
            }
            let tree = if use_dom {
                dom_tree(&w, w.rect).map(|t| t.0)
            } else {
                w.el.as_ref().map(|e| ax::tree_of_with_role(e, "window", &w.name(), Some("AXWindow"), &mut Walk::new(w.rect, false, 4.0)))
            };
            let Some(tree) = tree else { return Ok(false) };
            match cond {
                "text_exists" => {
                    let mut s = String::new();
                    ax::all_text(&tree, &mut s);
                    Ok(s.to_lowercase().contains(&n.to_lowercase()))
                }
                "element_exists" => Ok(ax::find_by_name(&tree, n).is_some()),
                "element_enabled" => Ok(ax::find_by_name(&tree, n).map(|e| e.action.is_some()).unwrap_or(false)),
                _ => Ok(false),
            }
        }
    }
}

// ---------------------------------------------------------------- Clipboard

async fn clipboard(a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_default();
    match mode.as_str() {
        "get" => {
            if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
                return Err(crate::privacy::PrivacyGuard::redact_message(&sensitive_app, "Clipboard read"));
            }
            if crate::privacy::is_system_clipboard_concealed() {
                crate::privacy::PrivacyGuard::record_privacy_redacted_audit("ConcealedClipboard", "clipboard read");
                return Err("[PRIVACY REDACTED] Clipboard contains concealed/transient password-manager data (org.nspasteboard.ConcealedType); Clipboard read blocked by zero-retention PrivacyGuard".into());
            }
            let (s, e, code) = run_cmd("/usr/bin/pbpaste", &[], None, 10.0).await?;
            if code != 0 {
                return Err(format!("pbpaste failed: {e}"));
            }
            Ok(if s.is_empty() { "Clipboard is empty or contains non-text data.".into() } else { format!("Clipboard content:\n{s}") })
        }
        "set" => {
            let Some(text) = arg_str(a, "text") else { return Ok("Error: text parameter required for set mode.".into()) };
            let (_, e, code) = run_cmd("/usr/bin/pbcopy", &[], Some(text.as_bytes()), 10.0).await?;
            if code != 0 {
                return Err(format!("pbcopy failed: {e}"));
            }
            if arg_bool(a, "echo", false) {
                let short: String = text.chars().take(100).collect();
                Ok(format!("Clipboard set to: {short}{}", if text.chars().count() > 100 { "..." } else { "" }))
            } else {
                Ok(format!("Clipboard updated {}.", input::redact_payload_receipt(&text)))
            }
        }
        _ => Ok("Error: mode must be either \"get\" or \"set\".".into()),
    }
}

// ---------------------------------------------------------------- App

fn installed_apps() -> Vec<(String, std::path::PathBuf)> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(Instant, Vec<(String, std::path::PathBuf)>)>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((ts, ref cached)) = *g {
            if ts.elapsed() < Duration::from_secs(30) {
                return cached.clone();
            }
        }
    }
    let home = crate::tools::home_dir();
    let mut dirs = vec![
        std::path::PathBuf::from("/Applications"),
        "/Applications/Utilities".into(),
        "/System/Applications".into(),
        "/System/Applications/Utilities".into(),
        home.join("Applications"),
    ];
    dirs.push("/System/Library/CoreServices/Finder.app/..".into());
    let mut out = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(stem) = n.strip_suffix(".app") {
                if d.ends_with("..") && stem != "Finder" {
                    continue;
                }
                out.push((stem.to_string(), e.path()));
            }
        }
    }
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), out.clone()));
    }
    out
}

/// The final evidence is a live, nonempty window owned by the PID returned by
/// Launch Services. The UI label alone is not an identity.
fn background_application(target: String, label: String) -> R<String> {
    extern "C" {
        fn pilot_background_application(file:*const std::ffi::c_char,launch:bool)->i32;
    }
    let file = std::ffi::CString::new(target).map_err(|_|"invalid application path")?;
    let visible=|pid| sys::windows_cg_only().into_iter().find(|w|w.pid==pid && !w.rect.empty());
    let describe=|what:&str,w:Win| {
        record_last_target_pid(w.pid);
        if may_show() { let _ = El::app(w.pid).set_bool("AXFrontmost", true); }
        format!("{what} {label}. window_handle={} pid={} bounds=[{},{},{},{}] ready=true",
            w.id,w.pid,w.rect.left,w.rect.top,w.rect.w(),w.rect.h())
    };
    // No activation, no second window and no asynchronous reopen for an app that is already ready.
    let running=unsafe{pilot_background_application(file.as_ptr(),false)};
    if running<0 {return Err("invalid application bundle".into());}
    if running>0 {
        if let Some(w)=visible(running){return Ok(describe("Already open:",w));}
    }
    crate::interrupt::check_interrupt()?;
    let pid=unsafe{pilot_background_application(file.as_ptr(),true)};
    if pid<=0 {return Err(format!("[FAILED: launch] {label} returned status {pid}. Inspect before retrying."));}
    // A cold start on a busy machine takes longer to show a window than a
    // running app takes to reopen one. Either way this returns as it appears.
    let deadline=Instant::now()+Duration::from_secs(if running==0 {12} else {4});
    loop {
        crate::interrupt::check_interrupt()?;
        if let Some(w)=visible(pid) {
            ax::invalidate_snapshot_cache();
            sys::invalidate_windows_cache();
            return Ok(describe("Opened",w));
        }
        if Instant::now()>=deadline {return Err(format!("[FAILED: no_effect] {label} has no visible window"));}
        std::thread::sleep(Duration::from_millis(8));
    }
}

/// Resolve a spoken application name only against an unambiguous installed
/// bundle. The provider cannot pass a path, arguments or an arbitrary URL.
pub(crate) fn pilot_installed_label(name:&str)->Option<String>{
    let key=|s:&str| s.chars().filter(|c|c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let needle=key(name.trim_end_matches(" app"));
    if needle.len()<2 || needle.len()>65 || name.contains(['/',':','\\']){return None}
    let mut found=None;
    for (stem,_) in installed_apps(){
        let short=stem.strip_suffix(" Creator Studio").unwrap_or(&stem);
        if key(short)==needle || key(&stem)==needle{
            if found.is_some(){return None}
            found=Some(stem)
        }
    }
    found
}
async fn app(st: &Arc<AppState>, a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_else(|| "launch".into());
    let name = arg_str(a, "name");
    match mode.as_str() {
        "launch" => {
            let n = name.ok_or("name is required for launch mode")?;
            if let Some(spec)=a.get("pilot_grid") {
                if n!="Microsoft Excel" || !bg_mode(st,a) {return Err("pilot_grid requires Microsoft Excel and background=true".into());}
                let grid=crate::grid::Grid::parse(spec)?;
                let ov=overlay_for(st,a);
                let _new_book = crate::presence::lock_target("excel:new").await;
                let cold = super::excel::pid()==0;
                if cold {
                    let (_,_,code)=run_cmd("/usr/bin/open",&["-g","-a","Microsoft Excel"],None,8.0).await?;
                    if code!=0{return Err("Excel launch failed".into());}
                }
                let pid=blocking(move||super::excel::wait(4500,||Some(super::excel::pid()).filter(|p|*p>0))).await?;
                let exports=st.cfg.dir.join("exports");
                let lane=crate::presence::lock_target(&format!("mac:pid:{pid}")).await;
                return blocking(move||{
                    let _lane=lane;
                    super::excel::paint_new(pid,cold,grid,&ov,&exports)
                }).await;
            }
            let apps = blocking(|| Ok(installed_apps())).await?;
            let best = apps.iter().map(|(nm, p)| (fuzzy_score(nm, &n), nm, p)).filter(|x| x.0 >= 300).max_by_key(|x| x.0);
            let (label, target) = match best {
                Some((_, nm, p)) => (nm.clone(), p.to_string_lossy().to_string()),
                None => (n.clone(), n.clone()),
            };
            let bg = bg_mode(st, a);
            if bg {
                if best.is_none() || (a["pilot_exact"]==true && !n.eq_ignore_ascii_case(&label)) {
                    return Err(format!("No installed application named {n}"));
                }
                let lease=crate::presence::lock_target(&format!("mac:bundle:{label}")).await;
                return blocking(move||{let _guard=lease; background_application(target,label)}).await;
            }
            let launch_args=vec!["-a",target.as_str()];
            let (_, e, code) = run_cmd("/usr/bin/open", &launch_args, None, 20.0).await?;
            if code != 0 {
                return Err(format!("Application '{n}' not found in /Applications ({})", e.trim()));
            }
            let lbl_poll = label.clone();
            let t_poll = Instant::now();
            let mut launched_win: Option<Win> = None;
            while t_poll.elapsed() < Duration::from_millis(10_000) {
                let l2 = lbl_poll.clone();
                let found = tokio::task::spawn_blocking(move || {
                    sys::windows_cg_only()
                        .into_iter()
                        .find(|w| fuzzy_score(&w.app, &l2) >= 600 && !w.rect.empty())
                })
                .await
                .unwrap_or(None);
                if let Some(w) = found {
                    launched_win = Some(w);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            ax::invalidate_snapshot_cache();
            sys::invalidate_windows_cache();
            if let Some(w) = launched_win {
                record_last_target_pid(w.pid);
                Ok(format!(
                    "Launched {label}. window_handle={} pid={} title={:?} bounds=[{},{},{},{}] ready=true",
                    w.id,
                    w.pid,
                    w.title,
                    w.rect.left,
                    w.rect.top,
                    w.rect.w(),
                    w.rect.h()
                ))
            } else {
                Err(format!("[FAILED: no_effect] {label} launch acknowledged but no application window appeared"))
            }
        }
        "launch_executable" => {
            let exe = arg_str(a, "executable").ok_or("executable is required for launch_executable mode")?;
            let args: Vec<String> = match a.get("args") {
                Some(Value::Array(v)) => v.iter().map(|x| x.as_str().map(|s| s.to_string()).unwrap_or_else(|| x.to_string())).collect(),
                Some(Value::String(s)) => serde_json::from_str::<Vec<String>>(s).unwrap_or_else(|_| s.split_whitespace().map(|x| x.to_string()).collect()),
                _ => vec![],
            };
            if exe.trim_end_matches('/').ends_with(".app") {
                let mut oa = vec!["-a".to_string(), exe.clone()];
                if bg_mode(st,a) {oa.insert(0,"-g".into());}
                if !args.is_empty() {
                    oa.push("--args".into());
                    oa.extend(args.iter().cloned());
                }
                let refs: Vec<&str> = oa.iter().map(|s| s.as_str()).collect();
                let (_, e, code) = run_cmd("/usr/bin/open", &refs, None, 20.0).await?;
                if code != 0 {
                    return Err(format!("Failed to launch {exe}: {e}"));
                }
                ax::invalidate_snapshot_cache();
                sys::invalidate_windows_cache();
                return Ok(format!("Launched {exe} with args {:?}.", args));
            }
            let mut c = std::process::Command::new(&exe);
            c.args(&args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            if let Some(cwd) = arg_str(a, "cwd") {
                c.current_dir(cwd);
            }
            let child = c.spawn().map_err(|e| format!("Failed to launch {exe}: {e}"))?;
            ax::invalidate_snapshot_cache();
            sys::invalidate_windows_cache();
            Ok(format!("Launched {exe} (pid {}) with args {:?}.", child.id(), args))
        }
        "switch" => {
            let n = name.ok_or("name is required for switch mode")?;
            let n2 = n.clone();
            // Switching to an app that is starting, or running with no window,
            // means opening it. A window title that matches nothing is left to fail.
            let wanted = n.clone();
            st.worker.run(move |_| -> R<()> {
                if sys::find_window(&sys::windows(), &wanted).is_some() { return Ok(()); }
                if let Some(label) = pilot_installed_label(&wanted) {
                    if let Some((_, path)) = installed_apps().into_iter().find(|(nm, _)| *nm == label) {
                        background_application(path.to_string_lossy().into_owned(), label)?;
                    }
                }
                Ok(())
            }).await?;
            // While the owner is using the computer the window stays where it
            // is. Actions reach it there, so this is not a failure.
            if bg_mode(st,a) && !may_show() {
                return st.worker.run(move |_| -> R<String> {
                    let w = sys::find_window(&sys::windows(), &n2).ok_or_else(|| format!("Application {n2} not found."))?;
                    record_last_target_pid(w.pid);
                    Ok(format!("{} is ready behind the owner's work. window_handle={}. Act on it by window_handle; nothing needs to come forward.", w.name(), w.id))
                }).await;
            }
            let r = st
                .worker
                .run(move |_| -> R<String> {
                    let w = sys::find_window(&sys::windows(), &n2).ok_or_else(|| format!("Application {n2} not found."))?;
                    if ax::trusted() {
                        let already_front = sys::front_pid() == Some(w.pid) && w.status != "Minimized";
                        let app = El::app(w.pid);
                        if !already_front {
                            let _ = app.set_bool("AXFrontmost", true);
                        }
                        if let Some(we) = &w.el {
                            if w.status == "Minimized" {
                                let _ = we.set_bool("AXMinimized", false);
                            }
                            let _ = we.perform("AXRaise");
                            let _ = we.set_bool("AXMain", true);
                        }
                        ax::invalidate_snapshot_cache();
                        sys::invalidate_windows_cache();
                        if already_front {
                            return Ok(format!("Switched to {} window.", w.name()));
                        }
                        let t0 = Instant::now();
                        while t0.elapsed() < Duration::from_millis(150) {
                            if sys::front_pid() == Some(w.pid) {
                                return Ok(format!("Switched to {} window.", w.name()));
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        if sys::front_pid() == Some(w.pid) {
                            return Ok(format!("Switched to {} window.", w.name()));
                        }
                    }
                    Err(w.app.clone())
                })
                .await;
            match r {
                Ok(s) => Ok(s),
                Err(app_name) if !app_name.starts_with("Application ") && !app_name.contains("timed out") => {
                    let (_, e, code) = run_cmd("/usr/bin/open", &["-a", &app_name], None, 10.0).await?;
                    ax::invalidate_snapshot_cache();
                    sys::invalidate_windows_cache();
                    if code == 0 {
                        Ok(format!("Switched to {app_name} (activated with open -a)."))
                    } else {
                        Err(format!("Failed to switch to {app_name}: {e}"))
                    }
                }
                Err(e) => Err(e),
            }
        }
        "resize" => {
            let pair = |k: &str| a.get(k).and_then(|v| v.as_array()).map(|v| (v.first().and_then(|x| x.as_f64()).unwrap_or(0.0), v.get(1).and_then(|x| x.as_f64()).unwrap_or(0.0)));
            let loc = pair("window_loc");
            let size = pair("window_size");
            if loc.is_none() && size.is_none() {
                return Err("window_loc or window_size is required for resize mode".into());
            }
            let handle = arg_i64(a, "window_handle").and_then(|h| u32::try_from(h).ok());
            st.worker
                .run(move |_| -> R<String> {
                    ax::require_trust()?;
                    let wins = sys::windows();
                    // A named window is that one, whatever has come to the front since.
                    let w = match (handle, &name) {
                        (Some(id), _) => wins.iter().find(|w| w.id == id).cloned().ok_or_else(|| format!("Window {id} not found."))?,
                        (None, Some(n)) => sys::find_window(&wins, n).ok_or_else(|| format!("Application {n} not found."))?,
                        (None, None) => sys::focused_window(&wins).ok_or("No active window found")?,
                    };
                    let we = w.el.as_ref().ok_or("window is not accessible")?;
                    let prev_r = we.frame().unwrap_or(w.rect);
                    crate::action_journal::global_journal().record(
                        "App.resize",
                        &w.name(),
                        crate::action_journal::ReversibleOp::WindowMove {
                            hwnd_or_id: if w.id > 0 { w.id as i64 } else { w.pid as i64 },
                            prev_rect: [prev_r.left, prev_r.top, prev_r.w(), prev_r.h()],
                            title: Some(w.title.clone()),
                        },
                    );
                    if w.status == "Minimized" {
                        let _ = we.set_bool("AXMinimized", false);
                    }
                    place_window(&El::app(w.pid), we, loc, size)?;
                    let r = we.frame().unwrap_or(w.rect);
                    ax::invalidate_snapshot_cache();
                    sys::invalidate_windows_cache();
                    Ok(format!("{} resized to {}x{} at ({},{}).", w.name(), r.w(), r.h(), r.left, r.top))
                })
                .await
        }
        _ => Err(format!("Unknown mode '{mode}'")),
    }
}

/// Whether a window is where it was asked to be, give or take the few points an
/// app rounds to.
fn in_place(now: Rect, loc: Option<(f64, f64)>, size: Option<(f64, f64)>) -> bool {
    let near = |is: i32, asked: f64| (f64::from(is) - asked).abs() <= 4.0;
    loc.is_none_or(|(x, y)| near(now.left, x) && near(now.top, y))
        && size.is_none_or(|(wide, tall)| near(now.w(), wide) && near(now.h(), tall))
}

/// Put a window where it was asked to be. A window still sliding from the last
/// move drops the next one, and apps slide every move while the accessibility
/// setting Pilot turns on to read Chrome is set. So set it aside for the move,
/// look where the window ended up, and ask again while it is still moving.
fn place_window(app: &El, window: &El, loc: Option<(f64, f64)>, size: Option<(f64, f64)>) -> Result<(), String> {
    let sliding = app.bool_attr("AXEnhancedUserInterface") == Some(true);
    if sliding {
        let _ = app.set_bool("AXEnhancedUserInterface", false);
    }
    let asked = (|| -> Result<(), String> {
        let mut before = None;
        for _ in 0..8 {
            // Size, corner, size: a window cannot grow past a screen edge from
            // where it was, and may clamp its size to where it is going.
            if let Some((wide, tall)) = size {
                window.set_size("AXSize", wide, tall)?;
            }
            if let Some((x, y)) = loc {
                window.set_point("AXPosition", x, y)?;
            }
            if let Some((wide, tall)) = size {
                window.set_size("AXSize", wide, tall)?;
            }
            std::thread::sleep(Duration::from_millis(40));
            let now = window.frame();
            // Two looks the same means the app will not go any further.
            if now.is_none_or(|now| in_place(now, loc, size)) || now == before {
                break;
            }
            before = now;
        }
        Ok(())
    })();
    if sliding {
        let _ = app.set_bool("AXEnhancedUserInterface", true);
    }
    asked
}

// ---------------------------------------------------------------- Registry (-> defaults)

async fn registry(a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_default();
    let path = arg_str(a, "path").ok_or("path is required")?;
    let name = arg_str(a, "name");
    let value = arg_str(a, "value");
    let ty = arg_str(a, "type").unwrap_or_else(|| "String".into());
    let p = path.trim();
    if p.starts_with("HK") || p.contains('\\') || p.contains(":\\") {
        return Err(format!(
            "The Windows registry is not available on macOS. Use a `defaults` domain as path instead (e.g. path=\"com.apple.dock\", name=\"autohide\"), or run `defaults read/write` with the PowerShell tool. Got path: {p}"
        ));
    }
    let def = "/usr/bin/defaults";
    let ok_or = |r: (String, String, i32)| -> R<String> {
        if r.2 == 0 {
            Ok(r.0)
        } else {
            Err(format!("defaults failed: {}", if r.1.is_empty() { r.0 } else { r.1 }))
        }
    };
    match mode.as_str() {
        "get" => {
            let Some(n) = name else { return Ok("Error: name parameter is required for get mode.".into()) };
            let out = ok_or(run_cmd(def, &["read", p, &n], None, 15.0).await?)?;
            Ok(format!("defaults value [{p}] {n} = {out}"))
        }
        "set" => {
            let Some(n) = name else { return Ok("Error: name parameter is required for set mode.".into()) };
            let Some(v) = value else { return Ok("Error: value parameter is required for set mode.".into()) };
            let flag = match ty.as_str() {
                "DWord" | "QWord" => "-int",
                "Binary" => "-data",
                "MultiString" => "-array",
                "ExpandString" | "String" => "-string",
                other if other.eq_ignore_ascii_case("bool") || other.eq_ignore_ascii_case("boolean") => "-bool",
                _ => "-string",
            };
            let mut args = vec!["write".to_string(), p.to_string(), n.clone(), flag.to_string()];
            if flag == "-array" {
                args.extend(v.split('\n').map(|s| s.to_string()));
            } else if flag == "-data" {
                args.push(v.chars().filter(|c| c.is_ascii_hexdigit()).collect());
            } else {
                args.push(v.clone());
            }
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            ok_or(run_cmd(def, &refs, None, 15.0).await?)?;
            Ok(format!("defaults value [{p}] {n} set to {v} ({flag})"))
        }
        "delete" => {
            match &name {
                Some(n) => ok_or(run_cmd(def, &["delete", p, n], None, 15.0).await?)?,
                None => ok_or(run_cmd(def, &["delete", p], None, 15.0).await?)?,
            };
            Ok(match name {
                Some(n) => format!("defaults value [{p}] {n} deleted"),
                None => format!("defaults domain [{p}] deleted"),
            })
        }
        "list" => {
            let out = ok_or(run_cmd(def, &["read", p], None, 15.0).await?)?;
            Ok(format!("defaults domain: {p} (macOS has no registry; this is `defaults read {p}`)\n{}", truncate_chars(&out, 60_000)))
        }
        _ => Ok("Error: mode must be \"get\", \"set\", \"delete\", or \"list\".".into()),
    }
}

// ---------------------------------------------------------------- Notification

async fn notification(a: &Value, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let action = arg_str(a, "action").unwrap_or_default().to_ascii_lowercase();
    let use_ui=crate::pilot::guides::desktop();
    if use_ui && !matches!(action.as_str(),"clear_card"|"clear_annotations") {
        let win=a["anchor_window_id"].as_u64().or_else(||a["window_handle"].as_u64()).and_then(|v|u32::try_from(v).ok());
        crate::pilot::guides::inspect(move||crate::pilot::guides::visible(win)).await?;
    }
    if action == "clear_card" {
        if use_ui{crate::pilot::guides::paint(vec![crate::pilot::guides::bubble(None)]).await?;}
        else{ov.notify_hud_card(None);}
        return Ok("HUD card dismissed.".into());
    }
    if action == "clear_annotations" {
        let clear_tag = arg_str(a, "tag").or_else(|| arg_str(a, "clear_tag"));
        if use_ui{
            crate::pilot::guides::paint(vec![json!({"shape":"clear","clear_tag":clear_tag})]).await?;
            return Ok("Guide cleared.".into())
        }
        ov.notify_annotation(crate::overlay::AnnotationSpec {
            shape: "clear".into(),
            x: 0.0, y: 0.0, w: 0.0, h: 0.0, x2: 0.0, y2: 0.0, radius: 0.0,
            text: None, color: None, ttl_ms: None,
            tag: None, clear_tag, replace_tag: false,
            dim_background: false, anchor_track: false, anchor_window_id: None, anchor_origin: None,
        });
        return Ok("Overlay annotations cleared.".into());
    }
    if action == "annotate" {
        let shape = arg_str(a, "shape").unwrap_or_else(|| "callout".into()).to_ascii_lowercase();
        let x = a.get("x").and_then(|v| v.as_f64()).unwrap_or(100.0);
        let y = a.get("y").and_then(|v| v.as_f64()).unwrap_or(100.0);
        let w = a.get("w").and_then(|v| v.as_f64()).unwrap_or(120.0);
        let h = a.get("h").and_then(|v| v.as_f64()).unwrap_or(60.0);
        let x2 = a.get("x2").and_then(|v| v.as_f64()).unwrap_or(x + 100.0);
        let y2 = a.get("y2").and_then(|v| v.as_f64()).unwrap_or(y);
        let radius = a.get("radius").and_then(|v| v.as_f64()).unwrap_or(28.0);
        let label = arg_str(a, "label").or_else(|| arg_str(a, "message")).or_else(|| arg_str(a, "title"));
        let color = arg_str(a, "color").or_else(|| arg_str(a, "accent"));
        let tag = arg_str(a, "tag");
        let ttl_ms = Some(arg_i64(a, "ttl_ms").unwrap_or(4500).clamp(500, 60000) as u64);
        let win=a["anchor_window_id"].as_u64().or_else(||a["window_handle"].as_u64()).and_then(|n|u32::try_from(n).ok());
        let mark=crate::overlay::AnnotationSpec {
            shape: shape.clone(),
            x, y, w, h, x2, y2, radius,
            text: label,
            color,
            ttl_ms,
            tag,
            clear_tag: None,
            replace_tag: true,
            dim_background: false,
            anchor_track: win.is_some(),
            anchor_window_id: win,
            anchor_origin: None,
        };
        if use_ui {
            let mut guide=json!(mark);
            guide["title"]=a["title"].clone();
            if let Some(v)=a.get("anchor_origin"){guide["anchor_origin"]=v.clone();}
            crate::pilot::guides::paint(vec![guide]).await?;
        }else{ov.notify_annotation(mark)}
        return Ok(format!("Guide drawn at ({x:.0},{y:.0})."));
    }
    let title = arg_str(a, "title").ok_or("title is required")?;
    let msg = arg_str(a, "message").ok_or("message is required")?;
    if action == "card" || (use_ui && a["app_id"].as_str().is_some_and(|s|matches!(s.to_ascii_lowercase().as_str(),"pilot"|"circuitpaw pilot"|"com.circuitpaw.pilot"))) {
        let anchor = a.get("anchor").and_then(|v| v.as_array()).and_then(|arr| {
            Some((arr.first()?.as_i64()? as i32, arr.get(1)?.as_i64()? as i32))
        });
        let accent = arg_str(a, "accent");
        let bg_color = arg_str(a, "bg_color");
        let text_color = arg_str(a, "text_color");
        let ttl_ms = arg_i64(a, "ttl_ms").unwrap_or(6000).clamp(1000, 60000) as u64;
        let card=crate::overlay_draw::HudCardSpec {
            title: title.clone(),
            body: msg.clone(),
            anchor,
            accent,
            ttl_ms,
            bg_color,
            text_color,
        };
        if use_ui{crate::pilot::guides::paint(vec![crate::pilot::guides::bubble(Some(&card))]).await?;}
        else{ov.notify_hud_card(Some(card))}
        return Ok(format!("Bubble drawn for {ttl_ms} ms."));
    }
    let _ = arg_str(a, "app_id").ok_or("app_id is required")?;
    ov.notify_rich(crate::overlay::RichOverlayEvent {
        base: crate::overlay::OverlayEvent::simple(
            crate::overlay::ActionKind::Success,
            None,
            None,
            title.clone(),
            msg.clone(),
        ),
        ring_radius: None,
        callout: Some(format!("{title}: {msg}")),
        status_badge: Some("NOTICE".into()),
    });
    // [W18-01] Wire echo-suppression speaking ducking whenever local notification/TTS audio plays
    // (bounded 300..=5000ms; Tier-0 Abort remains unconditionally armed for full-duplex barge-in).
    let duck_ms = (400u64.saturating_add((msg.len() as u64).saturating_mul(18))).clamp(300, 5000);
    crate::voice::global_voice().voice_speaking_duck(duck_ms);
    let (_, e, code) = run_cmd(
        "/usr/bin/osascript",
        &["-e", "on run argv", "-e", "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run", &title, &msg],
        None,
        15.0,
    )
    .await?;
    if code != 0 {
        return Err(format!("osascript failed: {e}"));
    }
    Ok(format!("Notification sent: \"{title}\" - {msg}"))
}

// ---------------------------------------------------------------- Scrape

async fn scrape(st: &Arc<AppState>, a: &Value) -> R<String> {
    let url = arg_str(a, "url").ok_or("url is required")?;
    if arg_bool(a, "use_dom", false) {
        let txt = st
            .worker
            .run(|_| -> Option<String> {
                let wins = sys::windows();
                let w = sys::focused_window(&wins).filter(sys::is_browser)?;
                let (tree, _, _, _) = dom_tree(&w, w.rect)?;
                let mut s = String::new();
                ax::all_text(&tree, &mut s);
                Some(s)
            })
            .await;
        return match txt {
            Some(t) if !t.trim().is_empty() => Ok(format!("URL: {url}\nContent:\n{t}")),
            _ => Ok(format!("No DOM information found. Please open {url} in browser first.")),
        };
    }
    crate::scrape::fetch_url(&url, a).await
}

// ---------------------------------------------------------------- Process

fn ps_list() -> R<Vec<(u32, String, f64, u64)>> {
    let o = std::process::Command::new("/bin/ps").args(["-axo", "pid=,pcpu=,rss=,comm="]).output().map_err(|e| format!("ps failed: {e}"))?;
    let s = String::from_utf8_lossy(&o.stdout);
    Ok(s.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let cpu = it.next()?.parse().unwrap_or(0.0);
            let rss: u64 = it.next()?.parse().unwrap_or(0);
            let comm: String = it.collect::<Vec<_>>().join(" ");
            let name = comm.rsplit('/').next().unwrap_or(&comm).to_string();
            Some((pid, name, cpu, rss * 1024))
        })
        .collect())
}

fn process(a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_default();
    let name = arg_str(a, "name").map(|s| s.to_lowercase());
    let pid = arg_i64(a, "pid").map(|p| p as u32);
    match mode.as_str() {
        "list" => {
            let mut rows: Vec<_> = ps_list()?
                .into_iter()
                .filter(|(p, n, _, _)| name.as_ref().map(|f| n.to_lowercase().contains(f)).unwrap_or(true) && pid.map(|x| x == *p).unwrap_or(true))
                .collect();
            let sort_by = arg_str(a, "sort_by").unwrap_or_else(|| "memory".into());
            match sort_by.as_str() {
                "cpu" => rows.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal)),
                "name" => rows.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase())),
                _ => rows.sort_by(|a, b| b.3.cmp(&a.3)),
            }
            let limit = arg_i64(a, "limit").unwrap_or(20).max(1) as usize;
            let total = rows.len();
            let t = table(&["PID", "Name", "CPU%", "Memory"], &rows.iter().take(limit).map(|r| vec![r.0.to_string(), r.1.clone(), format!("{:.1}", r.2), human(r.3)]).collect::<Vec<_>>());
            Ok(format!("Processes ({} of {total}, sorted by {sort_by}):\n{t}", total.min(limit)))
        }
        "kill" => {
            let force = arg_bool(a, "force", false);
            let me = std::process::id();
            let targets: Vec<_> = ps_list()?
                .into_iter()
                .filter(|(p, n, _, _)| *p != me && (pid.map(|x| x == *p).unwrap_or(false) || name.as_ref().map(|f| n.to_lowercase() == *f || n.to_lowercase() == format!("{f}.app")).unwrap_or(false)))
                .collect();
            if targets.is_empty() {
                return Err("No matching process found (provide pid or exact name)".into());
            }
            let mut done = Vec::new();
            for (p, n, _, _) in &targets {
                let ok = std::process::Command::new("/bin/kill").args([if force { "-KILL" } else { "-TERM" }, &p.to_string()]).output().map(|o| o.status.success()).unwrap_or(false);
                done.push(format!("{} {n} (PID {p})", if ok { "Terminated" } else { "Failed to terminate" }));
            }
            Ok(done.join("\n"))
        }
        _ => Ok("Error: mode must be either \"list\" or \"kill\".".into()),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_in_place_only_where_it_was_asked_to_be() {
        let now = Rect { left: 0, top: 30, right: 1280, bottom: 1320 };
        assert!(in_place(now, Some((0.0, 30.0)), Some((1280.0, 1290.0))));
        assert!(in_place(now, Some((2.0, 30.0)), None) && in_place(now, None, None));
        assert!(!in_place(now, Some((1280.0, 30.0)), Some((1280.0, 1290.0))), "still on the other side");
        assert!(!in_place(now, Some((0.0, 30.0)), Some((2560.0, 1290.0))), "not grown yet");
    }

    #[test]
    fn a_media_file_is_handed_over_as_the_block_a_model_takes_in() {
        let dir = std::env::temp_dir().join(format!("pilot-native-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let at = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"1234").expect("file");
            path.to_string_lossy().into_owned()
        };
        let sound = super::native_media(&at("beep.wav")).expect("sound");
        assert_eq!((sound[1]["type"].as_str(), sound[1]["mimeType"].as_str()), (Some("audio"), Some("audio/wav")));
        let film = super::native_media(&at("clip.mp4")).expect("video");
        assert_eq!(film[1]["resource"]["mimeType"], "video/mp4");
        assert!(super::native_media(&at("notes.txt")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn typing_over_a_file_name_keeps_its_extension() {
        let name = |text, clear, caret| new_file_name("draft.txt", "draft", "", text, clear, caret);
        assert_eq!(name("invoice", false, "idle"), "invoice.txt");
        assert_eq!(name("invoice.txt", false, "idle"), "invoice.txt", "not invoice.txt.txt");
        assert_eq!(name("notes.md", false, "idle"), "notes.md", "a new extension was asked for");
        assert_eq!(name("final", true, "idle"), "final", "clear replaces the whole name");
        assert_eq!(name("old ", false, "start"), "old draft.txt");
        assert_eq!(name(" v2", false, "end"), "draft v2.txt");
        assert_eq!(new_file_name("Archive", "Archive", "", "Old", false, "idle"), "Old", "a folder has no extension");
        assert_eq!(new_file_name("draft", "draft", ".txt", "invoice.txt", false, "idle"), "invoice", "the list hides .txt");
    }

    #[test]
    fn a_dropdown_choice_is_never_a_guess_between_two() {
        let names: Vec<String> = ["Choose", "Shipping", "Shipping and returns", "Support", "New York"].iter().map(|s| s.to_string()).collect();
        assert_eq!(match_option("shipping", &names), Some(1), "an exact name wins over a longer one");
        assert_eq!(match_option(" Supp ", &names), Some(3));
        assert_eq!(match_option("york", &names), Some(4));
        assert_eq!(match_option("S", &names), None, "three options start with it");
        assert_eq!(match_option("Billing", &names), None);
        assert_eq!(match_option("", &names), None);
    }


    #[test]
    fn confirm_changes_on_the_same_control_without_inventing_missing_reads(){
        let before=ControlState{title:Some("Save draft".into()),enabled:Some(true),..Default::default()};
        let mut after=ControlState{title:Some("Saved".into()),enabled:Some(false),..Default::default()};
        assert_eq!(before.difference(&after),Some("AXTitle"));
        after.title=None;
        assert_eq!(before.difference(&after),Some("AXEnabled"));
        assert_eq!(before.difference(&before),None);
        assert_eq!(before.difference(&ControlState::default()),None);
        assert_eq!(ControlState::default().difference(&before),None);
    }
    #[test]
    fn popup_verification_rejects_missing_reads_noops_and_other_choices(){
        assert!(popup_changed("Old","New",Some("New")));
        assert!(!popup_changed("Old","Old",Some("Old")));
        assert!(!popup_changed("Old","New",Some("Other")));
        assert!(!popup_changed("Old","New",None));
        let closed=ControlState{menu:Some(false),..Default::default()};
        let open=ControlState{menu:Some(true),..Default::default()};
        assert_eq!(closed.difference(&open),Some("AXMenu"));
        assert_eq!(closed.difference(&closed),None);
        assert_eq!(ControlState::default().difference(&open),None);
        assert_eq!(open.difference(&ControlState::default()),None);
    }
    use crate::tools::{Expect, FieldState};
    use std::collections::VecDeque;

    fn fs(val: &str) -> FieldState {
        FieldState {
            name: "Chat input".into(),
            kind: "text area".into(),
            value: val.into(),
            password: false,
        }
    }

    #[test]
    fn test_poll_readback_waits_for_inflight_apple_support_text() {
        let intended = "Yes, please connect me with an Apple Advisor.";
        let exp = Expect::new(intended, false, "idle");
        let timing = ReadbackTiming::for_target(true);
        // Simulate Chrome AXValue lagging while trailing chunk "sor." is still in flight:
        // stays at "...Advi" past old 80ms cutoff, grows to "...Advis" at 95ms, completes at 135ms.
        let mut snapshots: VecDeque<Option<FieldState>> = VecDeque::from([
            Some(fs("Yes, please connect me with an Apple Advi")), // 35ms (initial_wait)
            Some(fs("Yes, please connect me with an Apple Advi")), // 45ms
            Some(fs("Yes, please connect me with an Apple Advi")), // 55ms
            Some(fs("Yes, please connect me with an Apple Advi")), // 65ms
            Some(fs("Yes, please connect me with an Apple Advi")), // 75ms
            Some(fs("Yes, please connect me with an Apple Advi")), // 85ms
            Some(fs("Yes, please connect me with an Apple Advis")), // 95ms (grew -> resets stability timer)
            Some(fs("Yes, please connect me with an Apple Advis")), // 105ms
            Some(fs("Yes, please connect me with an Apple Adviso")), // 115ms (grew -> resets stability timer)
            Some(fs("Yes, please connect me with an Apple Advisor.")), // 125ms (complete!)
        ]);
        let mut elapsed = Duration::ZERO;
        let result = poll_readback_with_clock(
            &exp,
            timing,
            || snapshots.pop_front().unwrap_or_else(|| Some(fs(intended))),
            |d| {
                elapsed += d;
                elapsed
            },
        );
        let got = result.expect("field should be readable");
        assert_eq!(got.value, intended);
        assert_eq!(
            decide_after_attempt0(Some(&got), &exp, true, false, Some("")),
            RetryDecision::Matched,
            "in-flight text that finishes draining must NOT trigger retry"
        );
    }

    #[test]
    fn a_field_with_something_in_it_is_never_cleared_to_retype() {
        assert!(may_retype(true, true, Some("Dear Sam")));
        assert!(may_retype(false, false, Some("")));
        assert!(!may_retype(false, false, Some("Regards, Sam")));
        assert!(!may_retype(false, false, None));
        assert!(!may_retype(false, true, Some("")));
        assert!(landed(Some("Regards"), Some("HiRegards"), true));
        assert!(landed(Some(""), Some(""), true));
        assert!(!landed(Some("abc"), Some("abc"), false));
    }

    #[test]
    fn test_poll_readback_stabilizes_for_full_window_before_declaring_partial() {
        let intended = "Yes, please connect me with an Apple Advisor.";
        let partial = "Yes, please connect me with an Apple Advi";
        let exp = Expect::new(intended, true, "idle");

        // Web target must wait at least 120ms of consecutive stability after initial_wait (35ms).
        let mut web_elapsed = Duration::ZERO;
        let web_res = poll_readback_with_clock(
            &exp,
            ReadbackTiming::for_target(true),
            || Some(fs(partial)),
            |d| {
                web_elapsed += d;
                web_elapsed
            },
        );
        assert_eq!(web_res.as_ref().map(|s| s.value.as_str()), Some(partial));
        assert!(
            web_elapsed >= Duration::from_millis(35 + 120),
            "web readback gave up too early at {web_elapsed:?}"
        );
        assert_eq!(
            decide_after_attempt0(web_res.as_ref(), &exp, true, true, Some("")),
            RetryDecision::RetryAfterVerifiedClear
        );

        // Native target must wait at least 50ms of consecutive stability after initial_wait (15ms).
        let mut nat_elapsed = Duration::ZERO;
        let nat_res = poll_readback_with_clock(
            &exp,
            ReadbackTiming::for_target(false),
            || Some(fs(partial)),
            |d| {
                nat_elapsed += d;
                nat_elapsed
            },
        );
        assert_eq!(nat_res.as_ref().map(|s| s.value.as_str()), Some(partial));
        assert!(
            nat_elapsed >= Duration::from_millis(15 + 50),
            "native readback gave up too early at {nat_elapsed:?}"
        );
    }

    #[test]
    fn test_unreadable_and_web_empty_contenteditable_never_trigger_retry() {
        let intended = "Yes, please connect me with an Apple Advisor.";
        let exp_clear = Expect::new(intended, true, "idle");
        let exp_append = Expect::new(intended, false, "idle");

        // 1. AXValue returns None (unreadable contenteditable): must NOT retry.
        assert_eq!(
            decide_after_attempt0(None, &exp_clear, true, true, None),
            RetryDecision::DoNotRetryUnreadable
        );
        assert_eq!(
            decide_after_attempt0(None, &exp_append, true, false, None),
            RetryDecision::DoNotRetryUnreadable
        );

        // 2. Web contenteditable returns Some("") even after typing: must NOT blindly retry.
        let empty = fs("");
        assert_eq!(
            decide_after_attempt0(Some(&empty), &exp_clear, true, true, Some("")),
            RetryDecision::DoNotRetryWebEmpty
        );
        assert_eq!(
            decide_after_attempt0(Some(&empty), &exp_append, true, false, None),
            RetryDecision::DoNotRetryWebEmpty
        );

        // 3. Native app returning Some("") genuinely missed input: retry with verified clear is allowed.
        assert_eq!(
            decide_after_attempt0(Some(&empty), &exp_clear, false, true, Some("")),
            RetryDecision::RetryAfterVerifiedClear
        );

        // 4. clear=false without a known pre-edit baseline on native: do not clear+retype blindly.
        let partial = fs("existing partial");
        assert_eq!(
            decide_after_attempt0(Some(&partial), &exp_append, false, false, None),
            RetryDecision::DoNotRetryAppendWithoutBaseline
        );
    }

    #[test]
    fn test_verified_empty_guard_before_retry_blocks_double_typing() {
        // Case 1: Clears cleanly on first Cmd+A + Backspace.
        let mut clears = 0usize;
        let mut slept = Vec::new();
        let outcome1 = clear_and_verify_empty_with(
            CLEAR_SETTLE_WEB,
            || clears += 1,
            || Some(fs("")),
            |d| slept.push(d),
        );
        assert_eq!(outcome1, ClearOutcome::VerifiedEmpty);
        assert_eq!(clears, 1);
        assert_eq!(slept, vec![CLEAR_SETTLE_WEB]);
        assert!(CLEAR_SETTLE_NATIVE >= Duration::from_millis(35));
        assert!(CLEAR_SETTLE_WEB >= Duration::from_millis(35));
        assert!(can_type_after_clear(&outcome1, true));

        // Case 2: Still non-empty after 1st clear, succeeds on 2nd Cmd+A + Backspace.
        let mut clears2 = 0usize;
        let mut reads2 = VecDeque::from([
            Some(fs("Yes, please connect me with an Apple Advi")),
            Some(fs("")),
        ]);
        let outcome2 = clear_and_verify_empty_with(
            CLEAR_SETTLE_WEB,
            || clears2 += 1,
            || reads2.pop_front().unwrap_or(None),
            |_| {},
        );
        assert_eq!(outcome2, ClearOutcome::VerifiedEmpty);
        assert_eq!(clears2, 2);
        assert!(can_type_after_clear(&outcome2, true));

        // Case 3: Field refuses to clear (still holds partial text after 2 clears) -> MUST block retry!
        let mut clears3 = 0usize;
        let stuck = "Yes, please connect me with an Apple Advi";
        let outcome3 = clear_and_verify_empty_with(
            CLEAR_SETTLE_WEB,
            || clears3 += 1,
            || Some(fs(stuck)),
            |_| {},
        );
        assert_eq!(outcome3, ClearOutcome::StillNonEmpty(stuck.into()));
        assert_eq!(clears3, 2);
        assert!(
            !can_type_after_clear(&outcome3, true),
            "retry MUST NOT type on top of non-empty field"
        );
        assert!(
            !can_type_after_clear(&outcome3, false),
            "clear=true MUST NOT type on top of un-cleared field"
        );

        // Case 4: Unreadable AXValue after clear on retry -> MUST block retry (cannot confirm empty).
        let outcome4 = clear_and_verify_empty_with(CLEAR_SETTLE_WEB, || {}, || None, |_| {});
        assert_eq!(outcome4, ClearOutcome::Unreadable);
        assert!(!can_type_after_clear(&outcome4, true));
        assert!(can_type_after_clear(&outcome4, false));
    }

    #[test]
    fn test_type_refuses_non_editable_roles_including_bookmark_button() {
        // Exact p-2inszshg regression: label #30 resolved to AXButton "Facebook Marketplace" at (1922,130).
        let err = validate_type_target_role(
            "AXButton",
            "Facebook Marketplace",
            Some(30),
            (1922, 130),
            false,
            false,
        )
        .expect_err("AXButton bookmark MUST be refused");
        assert!(err.contains("Refused to Type into non-editable label #30"), "got: {err}");
        assert!(err.contains("AXButton"), "got: {err}");
        assert!(err.contains("Facebook Marketplace"), "got: {err}");

        // Even if AXValue were somehow reported settable, hard-refused chrome roles are still rejected.
        for role in [
            "AXButton",
            "AXLink",
            "AXTab",
            "AXRadioButton",
            "AXMenuItem",
            "AXMenuBarItem",
            "AXToolbar",
            "AXCheckBox",
        ] {
            let e = validate_type_target_role(role, "Chrome Control", Some(5), (100, 40), true, true)
                .expect_err(&format!("{role} must be hard-refused"));
            assert!(e.contains(role), "error should name role {role}: {e}");
        }

        // Bare AXStaticText without AXEditable/AXValue settable must also be refused.
        let st_err = validate_type_target_role("AXStaticText", "Chat with Support", None, (500, 200), false, false)
            .expect_err("non-editable AXStaticText must be refused");
        assert!(st_err.contains("AXStaticText"), "got: {st_err}");
    }

    #[test]
    fn test_type_allows_editable_and_container_roles() {
        for role in [
            "AXTextField",
            "AXTextArea",
            "AXSearchField",
            "AXComboBox",
            "AXSecureTextField",
            "AXWebArea",
            "AXGroup",
        ] {
            assert!(
                validate_type_target_role(role, "Continue the conversation", Some(30), (1281, 1294), false, false).is_ok(),
                "{role} should be allowed for Type"
            );
        }
        // AXStaticText with editable_attr=true (e.g. AXEditable or inside AXTextArea) is allowed.
        assert!(validate_type_target_role("AXStaticText", "Continue the conversation", None, (1281, 1294), false, true).is_ok());
        // Custom role with settable AXValue is allowed.
        assert!(validate_type_target_role("AXUnknown", "Custom Input", Some(12), (400, 400), true, false).is_ok());
    }

    #[test]
    fn test_resolve_for_type_prefers_loc_and_never_matches_text_payload() {
        let ctx = Ctx {
            labels: Arc::new(vec![Label { scope: 0, standing: Default::default(), kind: String::new(),
                pt: (1922, 130),
                rect: None,
                el: None,
                name: "Facebook Marketplace".into(),
            }]),
            labels_dirty: false,
        };
        // Explicit loc MUST win over text payload, even when text matches a bookmark label!
        let args = json!({
            "loc": [1281, 1294],
            "text": "Facebook Marketplace"
        });
        let target = resolve_opts(&ctx, &args, "loc", "label", false).expect("loc should resolve");
        assert_eq!(target.pt, (1281, 1294));
        assert_eq!(target.label_idx, None);

        // Without loc or label, Type must NOT fall back to fuzzy-matching its text payload against labels.
        let no_loc = json!({ "text": "Facebook Marketplace" });
        assert!(resolve_opts(&ctx, &no_loc, "loc", "label", false).is_err());

        // Click (allow_text_lookup=true) still supports text lookup when loc/label are omitted.
        let click_target = resolve_opts(&ctx, &no_loc, "loc", "label", true).expect("Click text lookup should still work");
        assert_eq!(click_target.pt, (1922, 130));
        assert_eq!(click_target.label_idx, Some(0));
    }

    #[test]
    fn a_state_word_is_told_from_text_to_type() {
        assert_eq!((state_word(" On "), state_word("no"), state_word("checked")), (Some(true), Some(false), Some(true)));
        assert_eq!((state_word("Tuesday"), state_word("")), (None, None));
    }

    #[test]
    fn test_resolve_live_type_point_prefers_live_frame_and_rejects_stale_label() {
        // Live AXPosition/AXSize overrides stale cached label coordinates.
        let moved = Rect { left: 1200, top: 1260, right: 1362, bottom: 1328 };
        let pt = resolve_live_type_point((1922, 130), Some(30), "AXTextArea", Some(moved))
            .expect("live frame should succeed");
        assert_eq!(pt, moved.center());

        // Stale/vanished label (empty live role + no live frame) must be refused instead of clicking stale coords.
        let stale_err = resolve_live_type_point((1922, 130), Some(30), "", None)
            .expect_err("stale vanished label must be refused");
        assert!(stale_err.contains("stale label #30"), "got: {stale_err}");
    }
}


#[cfg(test)]
mod privacy_enforcement_tests {
    use super::*;

    #[test]
    fn test_privacy_guard_blocks_screenshot_snapshot_and_zero_retention_tmp_fallback() {
        let guard = crate::privacy::global();
        guard.set_test_frontmost_override(Some("1Password"));

        // 1. capture_image (used by Screenshot & Snapshot vision) must refuse capture with [PRIVACY REDACTED]
        let cap_res = capture_image(
            Rect { left: 0, top: 0, right: 200, bottom: 200 },
            false,
            None,
            None,
            800,
            None,
            None,
            false,
        );
        let cap_err = cap_res.expect_err("capture_image must be blocked when 1Password is frontmost");
        assert!(cap_err.contains("[PRIVACY REDACTED]"), "got: {cap_err}");
        assert!(cap_err.contains("1Password"), "got: {cap_err}");

        // 2. snapshot (both pixel capture and AX tree scraping) must return [PRIVACY REDACTED] with 0 labels
        let mut ctx = Ctx { labels: Arc::new(Vec::new()), labels_dirty: false };
        let o = SnapOpts {
            use_vision: true,
            use_ui_tree: true,
            use_dom: false,
            text_only: false,
            sharp: false,
            display: None,
            region: None,
            window_handle: None,
            status_pid: None,
            max_w: 800,
            wref: None,
            href: None,
        };
        let snap_blocks = snapshot(&mut ctx, &o).expect("snapshot returns clean redacted text block");
        assert_eq!(snap_blocks.len(), 1, "must not attach screenshot image block when redacted");
        let txt = snap_blocks[0]["text"].as_str().unwrap_or("");
        assert!(txt.contains("[PRIVACY REDACTED]"), "got: {txt}");
        assert!(txt.contains("AX tree"), "got: {txt}");

        // 3. Screenshot mode (use_ui_tree = false) must also be redacted
        let o_shot = SnapOpts {
            use_vision: true,
            use_ui_tree: false,
            use_dom: false,
            text_only: false,
            sharp: false,
            display: None,
            region: None,
            window_handle: None,
            status_pid: None,
            max_w: 800,
            wref: None,
            href: None,
        };
        let shot_blocks = snapshot(&mut ctx, &o_shot).expect("screenshot returns clean redacted text block");
        assert_eq!(shot_blocks.len(), 1);
        assert!(shot_blocks[0]["text"].as_str().unwrap_or("").contains("[PRIVACY REDACTED]"));

        // 4. Look capture path must also be blocked with [PRIVACY REDACTED]
        let look_err = crate::mac::look::capture_screen_or_region_for_test()
            .expect_err("Look must be blocked when 1Password is frontmost");
        assert!(look_err.contains("[PRIVACY REDACTED]"), "got: {look_err}");

        // 5. Clean up test override and verify zero_retention blocks /tmp screencapture fallback
        guard.set_test_frontmost_override(None);
        let prev_zr = guard.is_zero_retention();
        guard.set_zero_retention(true);
        let tmp_err = check_tmp_screencapture_allowed()
            .expect_err("zero_retention must block /tmp screencapture fallback");
        assert!(tmp_err.contains("zero_retention"), "got: {tmp_err}");
        guard.set_zero_retention(prev_zr);
    }

    #[test]
    fn test_w9_action_effect_verifier_epoch_retry_and_abort() {
        crate::interrupt::global().resume();
        // 1. A cache invalidation is only a wakeup, never proof of a click
        let pid = 888_123;
        let pre = ActionEffectSnapshot {
            pid,
            pid_epoch: ax::pid_epoch(pid),
            vision_seq: 0,
            action_started_ms: 0,
            rect: Rect { left: 0, top: 0, right: 100, bottom: 100 },
            front_pid: sys::front_pid(),
            focus: None,
        };
        ax::bump_pid_epoch(pid);
        let hit = ActionEffectVerifier::probe_delta(&pre, Duration::from_millis(20))
            .expect("probe ok");
        assert!(hit.is_none(), "notification alone is not a UI effect");

        // 2. Single-retry recovery on simulated silent no-op (strictly <= 1 retry)
        let mut probe_calls = 0usize;
        let mut retry_calls = 0usize;
        let (ok, retried, sig, _ms) = ActionEffectVerifier::verify_or_retry_once(
            &mut || {
                probe_calls += 1;
                if probe_calls == 1 {
                    Ok(None)
                } else {
                    Ok(Some(("vision", 9)))
                }
            },
            &mut || {
                retry_calls += 1;
                Ok(())
            },
        )
        .expect("retry recovery ok");
        assert!(ok && retried && sig == "vision" && retry_calls == 1);

        // 3. Immediate abort when AbortFlag triggers
        crate::interrupt::global().trigger_abort(crate::interrupt::AbortReason::Manual);
        let aborted = ActionEffectVerifier::probe_delta(&pre, Duration::from_millis(20));
        crate::interrupt::global().resume();
        assert!(aborted.is_err(), "probe_delta must abort immediately on AbortFlag");
    }

    #[test]
    fn test_w11_click_retry_allowed_blocks_destructive_toggles_and_multiclick() {
        // Must NEVER retry destructive/commit labels, toggles, checkboxes, or clicks > 1
        assert!(!click_retry_allowed(1, "left", Some("Send"), Some("AXButton"), true));
        assert!(!click_retry_allowed(1, "left", Some("Delete Message"), Some("AXButton"), true));
        assert!(!click_retry_allowed(1, "left", Some("Toggle Dark Mode"), Some("AXButton"), true));
        assert!(!click_retry_allowed(1, "left", Some("Remember me"), Some("AXCheckBox"), true));
        assert!(!click_retry_allowed(2, "left", Some("Open"), Some("AXButton"), true));
        assert!(!click_retry_allowed(1, "right", Some("Open"), Some("AXButton"), true));
        // Focused window must NOT blindly retry
        assert!(!click_retry_allowed(1, "left", Some("Open"), Some("AXButton"), false));
        // Unfocused benign single left click IS eligible for unfocused-window recovery
        assert!(click_retry_allowed(1, "left", Some("Open"), Some("AXButton"), true));
    }

    #[test]
    fn test_w11_stream_diff_dirty_crop_and_full_fallback() {
        let (bw, bh) = (640u32, 320u32);
        let bgra = vec![90u8; (bw * bh * 4) as usize];
        // Single dirty tile at (tx=4, ty=4) -> < 25% tiles -> tight dirty crop
        let mut small_mask = [0u64; 4];
        let bit = (4 * 16 + 4) as usize;
        small_mask[bit >> 6] |= 1u64 << (bit & 63);
        let (crop_jpg, is_cropped, lx, ly, lw, lh, _scale, dirty) =
            build_stream_diff_image(&bgra, bw, bh, 0, 0, 2.0, Some(small_mask), 1280)
                .expect("dirty crop build");
        assert!(is_cropped, "single dirty tile (<25%) must produce dirty_crop");
        assert_eq!(dirty, 1);
        assert!(crop_jpg.len() >= 2 && crop_jpg[0] == 0xFF && crop_jpg[1] == 0xD8);
        assert!(lx > 0 && ly > 0, "crop logical origin must reflect tile offset");
        assert!(lw < 320 && lh < 160, "crop size must be strictly smaller than full logical frame");

        // >= 25% dirty tiles (full mask) -> fallback to full frame
        let (_full_jpg, is_cropped2, lx2, ly2, lw2, lh2, _s2, dirty2) =
            build_stream_diff_image(&bgra, bw, bh, 0, 0, 2.0, Some([u64::MAX; 4]), 1280)
                .expect("full frame fallback");
        assert!(!is_cropped2, ">=25% dirty tiles must fall back to full_frame");
        assert_eq!(dirty2, 256);
        assert_eq!((lx2, ly2, lw2, lh2), (0, 0, 320, 160));
    }


    #[test]
    fn test_w13_unlabeled_click_retry_fail_closed_and_inline_delta_receipt() {
        // Unlabeled/opaque coordinate targets (Canvas/Electron/WebViews) must fail closed on retry
        assert!(!click_retry_allowed(1, "left", None, None, true));
        assert!(click_retry_allowed(1, "left", Some("Search"), Some("AXButton"), true));

        // Inline delta receipt reports seq, dirty_tiles, and logical bbox for a single-tile update
        let ring = crate::vision_ring::VisionRing::new(4, 8);
        let f1 = vec![20u8; 320 * 160 * 4];
        let m1 = ring.push_frame(0, 0, 320, 160, f1);
        let mut f2 = vec![20u8; 320 * 160 * 4];
        // Dirty pixel inside tile (2, 1) -> x=42, y=12
        let off = (12 * 320 + 42) * 4;
        f2[off] = 240;
        f2[off + 1] = 240;
        f2[off + 2] = 240;
        let m2 = ring.push_frame(0, 0, 320, 160, f2);
        let rcpt = ActionEffectVerifier::collect_vision_receipt_in(&ring, m1.seq, "vision", 18);
        assert_eq!(rcpt.seq, m2.seq);
        assert_eq!(rcpt.dirty_tiles, 1);
        assert!(rcpt.dirty_bbox.is_some());
        let formatted = format_delta_receipt(&rcpt);
        assert!(formatted.contains(&format!("seq={}", m2.seq)), "got: {formatted}");
        assert!(formatted.contains("dirty=1/256"), "got: {formatted}");
        assert!(formatted.contains("bbox=("), "got: {formatted}");
    }
}

#[cfg(test)]
mod w27_snap_opts_tests {
    use super::*;

    #[test]
    fn test_w27_snap_opts_parses_region_and_rejects_invalid() {
        let o = SnapOpts::from(&json!({"region": [10, 20, 300, 200]}), 1280, false);
        assert_eq!(o.region, Some([10, 20, 300, 200]));
        let o_zero = SnapOpts::from(&json!({"region": [10, 20, 0, 200]}), 1280, false);
        assert_eq!(o_zero.region, None);
        let o_neg = SnapOpts::from(&json!({"region": [10, 20, -5, 200]}), 1280, false);
        assert_eq!(o_neg.region, None);
    }
}

#[cfg(test)]
mod w29_crop_ring_tests {
    #[test]
    fn test_w29_01_cropped_screenshot_guards_vision_ring_and_disjoint_region() {
        let src = include_str!("tools.rs");
        assert!(src.contains("if !is_cropped {"));
        assert!(src.contains("does not intersect display bounds"));
    }

    #[test]
    fn test_w37_click_count_word_and_snapshot_window_handle_parsing() {
        assert_eq!(super::format_click_count_word(1), "Single");
        assert_eq!(super::format_click_count_word(2), "Double");
        assert_eq!(super::format_click_count_word(3), "Triple");
        assert_eq!(super::format_click_count_word(5), "5x");
        assert_eq!(super::format_click_count_word(10), "10x");

        let opts = super::SnapOpts::from(&serde_json::json!({"window_handle": 9712, "use_vision": true, "use_ui_tree": true}), 1280, true);
        assert_eq!(opts.window_handle, Some(9712));
        assert!(opts.use_vision);
        assert!(opts.use_ui_tree);
    }
}

#[cfg(test)]
mod theirs_tests {
    use super::followed_them;

    #[test]
    fn unaimed_input_stays_out_of_an_app_they_moved_to() {
        // They asked about app 7, then went to work in app 9.
        assert!(followed_them(9, true, Some(9), 7));
        // Working together in the app they asked about is fine.
        assert!(!followed_them(7, true, Some(7), 7));
        // Behind their work, or while they are away, nothing is in the way.
        assert!(!followed_them(7, true, Some(9), 7));
        assert!(!followed_them(9, false, Some(9), 7));
    }
}

#[cfg(test)]
mod date_tests {
    use super::date_segments;

    fn words(all: &[&str]) -> Vec<String> { all.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn a_date_is_split_into_the_parts_the_field_shows() {
        let us = words(&["month", "day", "year"]);
        assert_eq!(date_segments("2027-03-02", &us), Some(words(&["03", "02", "2027"])));
        assert_eq!(date_segments("2027-03-02", &words(&["day", "month", "year"])), Some(words(&["02", "03", "2027"])));
        assert_eq!(date_segments("04/15/2029", &us), Some(words(&["04", "15", "2029"])));
        assert_eq!(date_segments("04152029", &us), Some(words(&["04", "15", "2029"])));
        assert_eq!(date_segments("3:45 PM", &words(&["hour", "minute", "AM/PM"])), Some(words(&["3", "45", "PM"])));
        assert_eq!(date_segments("March", &us), None);
    }
}

#[cfg(test)]
mod window_delta_witness_tests {
    use super::{window_wide_delta_witness, WindowDeltaWitness};

    #[test]
    fn catches_calculator_off_button_display_update_and_rejects_tiny_caret() {
        let w = 256usize;
        let h = 256usize;
        let before = vec![24u8; w * h * 4];

        // 1. Tiny 4-pixel caret blink near click -> rejected as NoChange
        let mut caret = before.clone();
        for y in 180..184 {
            let off = (y * w + 120) * 4;
            caret[off] = 250;
        }
        assert_eq!(
            window_wide_delta_witness(&before, &caret, w, h, (100, 100), (220, 280)),
            WindowDeltaWitness::NoChange
        );

        // 2. Keypad click at (220, 280) updates a 24-pixel digit in top display (160, 120)
        let mut calc = before.clone();
        for y in 20..26 {
            for x in 150..158 {
                let off = (y * w + x) * 4;
                calc[off] = 240;
                calc[off + 1] = 240;
                calc[off + 2] = 240;
            }
        }
        let res = window_wide_delta_witness(&before, &calc, w, h, (100, 100), (220, 280));
        assert!(
            matches!(res, WindowDeltaWitness::OffButtonDisplay { dirty_tiles, changed_px } if dirty_tiles >= 1 && changed_px >= 12),
            "expected OffButtonDisplay witness, got {res:?}"
        );
    }

    #[test]
    fn background_multi_select_never_falls_through_to_foreground_hid() {
        assert_eq!(
            super::select_multi_select_dispatch(true),
            super::MultiSelectDispatch::BackgroundOnly
        );
        assert_eq!(
            super::select_multi_select_dispatch(false),
            super::MultiSelectDispatch::ForegroundHid
        );
        // Same-app sibling-occluded background scrolls must still compare window backing pixels.
        assert!(super::should_verify_scroll_window_backing(true, Some(42), 42));
        assert!(super::should_verify_scroll_window_backing(false, Some(99), 42));
        assert!(!super::should_verify_scroll_window_backing(false, Some(42), 42));
    }

    #[test]
    fn test_v0961_dropdown_addressed_window_prefers_top_same_pid_popup() {
        let popup = (902, (120, 240));
        let main = (101, (0, 0));
        assert_eq!(super::super::input::choose_addressed_window(Some(popup), Some(main)), Some(popup));
        assert_eq!(super::super::input::choose_addressed_window(None, Some(main)), Some(main));
        assert_eq!(super::super::input::choose_addressed_window(None, None), None);
    }

    #[test]
    fn test_v0961_dropdown_skip_raise_and_web_leaf_and_popup_delta() {
        assert!(super::should_skip_raise_for_popup(true, true));
        assert!(!super::should_skip_raise_for_popup(true, false));
        assert!(!super::should_skip_raise_for_popup(false, true));

        for role in ["AXPopUpButton", "AXMenuButton", "AXMenuItem", "AXComboBox", "AXStaticText", "AXImage"] {
            assert!(super::super::ax::is_web_dropdown_or_leaf(role, true), "{role} in web must single-click");
            assert!(!super::super::ax::is_web_dropdown_or_leaf(role, false), "{role} outside web unchanged");
        }
        assert!(!super::super::ax::is_web_dropdown_or_leaf("AXButton", true));

        let before = vec![(101u32, 0, 0, 1280, 800)];
        let after_open = vec![(101u32, 0, 0, 1280, 800), (902u32, 120, 240, 320, 460)];
        assert!(super::popup_window_bounds_changed(&before, &after_open));
        assert!(!super::popup_window_bounds_changed(&before, &before));

        // Same-PID popup overlay (layer > 0) must NOT trip clear_of/under_a_sibling;
        // an ordinary overlapping sibling window (layer == 0) MUST still block.
        assert!(!super::super::sys::blocks_as_sibling(902, 101, 101));
        assert!(!super::super::sys::blocks_as_sibling(902, 101, 3));
        assert!(super::super::sys::blocks_as_sibling(202, 101, 0));
        assert!(!super::super::sys::blocks_as_sibling(101, 101, 0));
    }
}
