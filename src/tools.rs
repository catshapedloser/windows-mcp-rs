//! Tool result wrapping and the cross-platform tools (names and input schemas identical to stock windows-mcp).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::util::*;
use crate::AppState;

#[cfg(windows)]
use crate::tools_win::dispatch;
#[cfg(target_os = "macos")]
use crate::mac::tools::dispatch;
#[cfg(target_os = "linux")]
use crate::linux::tools::dispatch;

pub type R<T> = Result<T, String>;

pub enum Out {
    Text(String),
    Json(Value),
    Content(Vec<Value>),
}

/// `[W31-01]` / `[W33-01]` Mutating tool/step check subject to central `GuardrailRule` enforcement.
/// Pure read-only `FileSystem` modes (`info`/`read`/`list`/`search`) and read-only `Browser` actions
/// are exempted so high-throughput read pipelines never pay guardrail scope-resolution overhead.
pub(crate) fn is_guardrail_enforced_step(name: &str, args: &Value) -> bool {
    match name {
        "FileSystem" => {
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            !matches!(
                mode.as_deref(),
                Some("info" | "read" | "list" | "search")
            )
        }
        "Browser" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            !matches!(
                action.as_deref(),
                Some(
                    "read"
                        | "smart_read"
                        | "list_tabs"
                        | "tabs"
                        | "get_url"
                        | "console"
                        | "network"
                        | "dom"
                        | "ax_tree"
                        | "screenshot"
                        | "proof_screenshot"
                        | "status"
                )
            )
        }
        "Clipboard" => {
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            matches!(mode.as_deref(), Some("set"))
        }
        "Registry" => {
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            matches!(mode.as_deref(), Some("write" | "delete" | "set"))
        }
        "Process" => {
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            matches!(mode.as_deref(), Some("kill"))
        }
        "Click"
        | "Type"
        | "Shortcut"
        | "PowerShell"
        | "App"
        | "MultiEdit"
        | "MultiSelect"
        | "Scroll"
        | "Move" => true,
        _ => false,
    }
}

/// `[W31-01]` Extracts the action label used for `GuardrailRule` deny/confirm matching.
pub(crate) fn extract_guardrail_label<'a>(tool: &'a str, args: &'a Value) -> &'a str {
    args.get("label")
        .or_else(|| args.get("target_ref"))
        .or_else(|| args.get("shortcut"))
        .or_else(|| args.get("command"))
        .or_else(|| args.get("text"))
        .or_else(|| args.get("path"))
        .or_else(|| args.get("name"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(tool)
}

/// `[W31-01]` Resolves `GuardrailRule` scope from explicit `expected_app`/`url`/`name`
/// with live frontmost-app fallback when omitted.
pub fn resolve_guardrail_scope(step_opt: Option<&Value>, args: &Value) -> Option<String> {
    let explicit = step_opt
        .and_then(|s| s.get("expected_app"))
        .or_else(|| args.get("expected_app"))
        .or_else(|| args.get("url"))
        .or_else(|| args.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if explicit.is_some() {
        return explicit;
    }
    crate::agent::current_frontmost_app_opt()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub async fn call(st: &Arc<AppState>, name: &str, args: Value) -> Value {
    call_on(st, name, args, None).await
}

/// Hard per-call limit so a hung target app, browser or network can never wedge the server.
fn tool_timeout(name: &str, a: &Value) -> Duration {
    match name {
        "PowerShell" => {
            let t = a.get("timeout").and_then(|v| v.as_f64()).unwrap_or(30.0).clamp(5.0, 600.0);
            Duration::from_secs_f64(t + 15.0)
        }
        "Look" => {
            let r = a.get("record_seconds").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 60.0);
            Duration::from_secs_f64(r + 35.0)
        }
        "Wait" => {
            let d = a.get("duration").and_then(|v| v.as_f64()).unwrap_or(1.0).clamp(0.0, 120.0);
            Duration::from_secs_f64(d + 15.0)
        }
        "WaitFor" => {
            let s = a.get("timeout").and_then(|v| v.as_f64()).unwrap_or(10.0).clamp(0.0, 300.0);
            Duration::from_secs_f64(s + 15.0)
        }
        "Browser" => Duration::from_secs(40),
        "Batch" => Duration::from_secs(180),
        _ => Duration::from_secs(45),
    }
}

/// `computer`: in hub mode, the computer a ReportProblem is about (recorded on the hub).
/// `[W27-01]` Returns true only when `delta_roi: true` can safely inject a cropped `region`
/// without conflicting with `file`/`url`/`window`/`region` on `Look` or `action`/`region` on `Screenshot`.
pub(crate) fn should_apply_delta_roi(name: &str, args: &Value) -> bool {
    if !args.get("delta_roi").and_then(|v| v.as_bool()).unwrap_or(false) {
        return false;
    }
    if args.get("region").is_some() {
        return false;
    }
    match name {
        "Look" => {
            args.get("file").is_none()
                && args.get("url").is_none()
                && args.get("window").is_none()
        }
        "Screenshot" => args.get("action").is_none(),
        _ => false,
    }
}

fn needs_live_frames(name:&str,args:&Value)->bool {
    // Pixels from the front app cannot prove an edit in a background
    // window. Do not request a whole-display stream just to run a scoped
    // accessibility action. Require target state, focus or field evidence.
    #[cfg(target_os="macos")]
    if args["background"]==true || (name=="Click" && args["window_handle"].is_u64()
        && args["button"].as_str()!=Some("middle")) {
        return false;
    }
    let _=args;
    matches!(name,"Click"|"Shortcut"|"Scroll"|"Move"|"Type"|"MultiEdit"|"MultiSelect")
}

pub async fn call_on(st: &Arc<AppState>, name: &str, args: Value, computer: Option<&str>) -> Value {
    #[cfg(target_os = "macos")]
    if crate::pilot::sight::wanted(name, &args) {
        let since = std::time::Instant::now();
        let mut reply = Box::pin(call_quietly(st, name, args, computer)).await;
        crate::pilot::sight::show(since, &mut reply).await;
        return reply;
    }
    call_quietly(st, name, args, computer).await
}

async fn call_quietly(st: &Arc<AppState>, name: &str, args: Value, computer: Option<&str>) -> Value {
    #[cfg(target_os = "macos")]
    let said = if computer.is_none() { crate::pilot::hold::unseen(name, &args) } else { None };
    #[cfg(target_os = "macos")]
    if let Some(line) = &said {
        crate::pilot::hold::show_unseen(line, "running", true);
    }
    let reply = execute_tool(st,name,args,computer,Presentation::Standalone).await;
    #[cfg(target_os = "macos")]
    if let Some(line) = &said {
        crate::pilot::hold::show_unseen(line, "ran", reply["isError"] == false);
    }
    reply
}

// Local AX evidence belongs to the ongoing read. Preserve the same access,
// cancellation, timeout and audit checks as a normal Snapshot, without
// posting a separate 'Done' or a full desktop sweep over the selected app.
#[cfg(target_os="macos")]
pub(crate) async fn window_outline(st:&Arc<AppState>,window:u32)->Value {
    outline(st,window,Presentation::Evidence).await
}
/// The same read while waiting for an action to show. It repeats several times
/// a second, so a successful one stays out of the control record.
#[cfg(target_os="macos")]
pub(crate) async fn poll_outline(st:&Arc<AppState>,window:u32)->Value {
    outline(st,window,Presentation::Poll).await
}
#[cfg(target_os="macos")]
async fn outline(st:&Arc<AppState>,window:u32,presentation:Presentation)->Value {
    execute_tool(st,"Snapshot",json!({
        "window_handle":window, "use_vision":false, "use_ui_tree":true,
        "use_annotation":false,"overlay":false
    }),None,presentation).await
}
#[derive(Clone,Copy,PartialEq)]
enum Presentation {
    Standalone,
    #[cfg(target_os="macos")]
    Evidence,
    #[cfg(target_os="macos")]
    Poll,
}
async fn execute_tool(st: &Arc<AppState>, name:&str, args:Value, computer:Option<&str>, presentation:Presentation)->Value {
    let t0 = std::time::Instant::now();
    #[cfg(target_os="macos")]
    let mut args=args;
    #[cfg(target_os="macos")]
    if let Err(message)=crate::live_view::number_the_window(name,&mut args).await {
        return json!({"content":[{"type":"text","text":message}],"isError":true});
    }
    #[cfg(target_os="macos")]
    let asked=crate::live_view::take(&mut args);
    let args_sum = truncate_chars(&crate::action_journal::redact_observed_args(&args).unwrap_or(Value::Null).to_string(), 180);
    #[cfg(target_os="macos")]
    if let Err(message)=crate::pilot::availability::check_tool(st,name,&args) {
        st.control.record(name,args_sum,"unavailable",0,message.clone(),true);
        return json!({"content":[{"type":"text","text":message}],"isError":true});
    }
    // Hold the feeder while an action is in flight, including gaps inside a UI Batch.
    let _vision = (needs_live_frames(name,&args) ||
        (name=="Batch" && args["steps"].as_array().is_some_and(|s|s.iter().any(|x|
            needs_live_frames(x["tool"].as_str().unwrap_or(""), &x["args"])))))
        .then(||crate::vision_ring::global_ring().acquire_live());
    // The user's Pause/Stop (overlay bar or /ui) halts every tool except ReportProblem.
    if name != "ReportProblem" {
        let cur = st.control.state();
        if cur != crate::control::RunState::Running {
            let tag = if cur == crate::control::RunState::Paused { "paused" } else { "stopped" };
            let msg = st.control.refusal_message(cur);
            st.control.record(name, args_sum, tag, 0, msg.clone(), true);
            return json!({"content": [{"type": "text", "text": msg}], "isError": true});
        }
    }
    // Nanosecond local voice barge-in onset fence: halt active Batch immediately (< 1 ms)
    // before powerd/game_shield/live_view IPC or any cloud round trip.
    if name == "Batch" && crate::pilot::zero_gap::is_voice_barge_in_active() {
        let ep = crate::pilot::zero_gap::current_voice_barge_in_epoch();
        let m = crate::pilot::zero_gap::global_metrics();
        m.fence_checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        m.fence_aborts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let is_chunk_act = args.get("chunk_act").and_then(|v| v.as_bool()).unwrap_or(false);
        if is_chunk_act {
            m.rtc_stale_drops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Ok(mut tree) = crate::pilot::speculative_probe::global_speculative_probe().lock() {
            let _ = tree.pivot_and_discard_all();
        }
        let prefix = if is_chunk_act { "[ZERO-GAP CHUNK ABORT] " } else { "" };
        let msg = format!(
            "[1] FAIL Batch (0ms): {prefix}[ZERO-GAP VOICE BARGE-IN ABORT] Spoken interruption latched before Batch (voice_epoch={ep})"
        );
        st.control.record(name, args_sum, "voice_barge_in", 0, msg.clone(), true);
        return json!({"content": [{"type": "text", "text": msg}], "isError": true});
    }
    // `AF-43`: Gaming-safe fullscreen-game guard blocks foreground mouse/keyboard/focus-steal
    // while keeping silent background tools and strict background=true UI actions allowed.
    if let crate::pilot::game_shield::GameGuardVerdict::BlockedByFullscreenGame {
        reason,
        retry_background_only,
    } = crate::pilot::game_shield::check_live_tool_dispatch(name, &args)
    {
        let hint = if retry_background_only {
            "Retry with background=true and an explicit window target, or wait until the fullscreen game exits."
        } else {
            "Wait until the fullscreen game exits, or pass allow_during_game=true only if explicitly requested."
        };
        let msg = format!("Blocked {name} by fullscreen game shield ({reason}). {hint}");
        st.control
            .record(name, args_sum, "game_shield", 0, msg.clone(), true);
        return json!({"content": [{"type": "text", "text": msg}], "isError": true});
    }
    let ov_theme = args.get("overlay_theme").and_then(|v| v.as_str()).map(String::from);
    let ov_on = args.get("overlay").and_then(|v| v.as_bool()).unwrap_or(true);
    if ov_on && matches!(name, "Snapshot" | "Look" | "Screenshot") {
        #[cfg(windows)]
        let target_hwnd = crate::desktop::foreground();
        #[cfg(not(windows))]
        let target_hwnd = None;
        st.overlay.notify(crate::overlay::OverlayEvent {
            kind: crate::overlay::ActionKind::Scan,
            target_hwnd,
            point: None,
            caption: format!("Scanning ({name})..."),
            step: format!("{name} running"),
            next_step: None,
            highlight_rect: None,
            theme_override: ov_theme.clone(),
        });
    }
    // `[W25-03]` Capture pre-action VisionRing & ActionJournal seqs for DVR telemetry,
    // and apply `delta_roi: true` cropped capture on `Look`/`Screenshot` when dirty bbox < 40%.
    let pre_vision_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq);
    let pre_journal_seq = crate::action_journal::global_journal().peek_last().map(|e| e.seq);
    let mut effective_args = args;
    let mut delta_roi_tag: Option<String> = None;
    if should_apply_delta_roi(name, &effective_args) {
        if let Some((roi, tiles)) = crate::vision_ring::global_ring().fresh_delta_roi(24, 0.40) {
            if let Some(obj) = effective_args.as_object_mut() {
                obj.insert("region".into(), json!([roi[0], roi[1], roi[2], roi[3]]));
            }
            delta_roi_tag = Some(format!(
                "[delta_roi: {},{},{},{} tiles={}]",
                roi[0], roi[1], roi[2], roi[3], tiles
            ));
        }
    }
    // `[W31-01]` Central GuardrailRule enforcement across standalone + Batch mutating tools
    // with live frontmost-app fallback, forced Confirm mode, and real overlay callback.
    let already_checked_guardrails = effective_args
        .as_object_mut()
        .and_then(|o| o.remove("_guardrail_checked"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut guardrail_err: Option<String> = None;
    let mut _tool_gr_speed_restore: Option<(crate::control::SpeedProfile, u64)> = None;
    if !already_checked_guardrails && crate::safety_gate::global_gate().has_guardrail_rules() && is_guardrail_enforced_step(name, &effective_args) {
        let gr_scope = resolve_guardrail_scope(None, &effective_args);
        let gr_label = extract_guardrail_label(name, &effective_args);
        let gr_verdict = crate::safety_gate::global_gate()
            .evaluate_guardrails(gr_scope.as_deref(), gr_label);
        if let Some(deny_msg) = gr_verdict.denied_reason {
            guardrail_err = Some(deny_msg);
        } else {
            if let Some(cap) = gr_verdict.max_speed_profile {
                let cur = st.control.speed_profile();
                if (cap as u8) < (cur as u8) {
                    st.control.set_speed_profile(cap);
                    _tool_gr_speed_restore = Some((cur, st.control.speed_profile_gen()));
                }
            }
            if let Some(confirm_reason) = gr_verdict.require_confirm_reason {
                let ov = st.overlay.clone();
                if let Err(e) = crate::safety_gate::global_gate()
                    .check_async(name, gr_label, &confirm_reason, crate::interrupt::global(), move |info| {
                        ov.notify_safety_gate(info);
                    })
                    .await
                {
                    guardrail_err = Some(e);
                }
            }
        }
    }
    let call=crate::pilot::call_name(name,&effective_args);
    if presentation==Presentation::Standalone {crate::awake::stay();crate::pilot::activity(name,&effective_args);}
    #[cfg(unix)]
    let folder_report=crate::pilot::reviews::handles(name,&effective_args);
    #[cfg(not(unix))]
    let folder_report=false;
    // Looks at the screen before the action when the caller said what to expect.
    // Skip pre-action capture when guardrail or Batch step-0 Zero-Gap fence already aborts.
    let skip_begin_for_abort = guardrail_err.is_some()
        || (name == "Batch"
            && (crate::pilot::zero_gap::is_voice_barge_in_active()
                || {
                    let needs_front = effective_args.get("expected_app").is_some()
                        || effective_args
                            .get("steps")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|s| s.get("expected_app"))
                            .is_some();
                    let front = if needs_front {
                        crate::agent::current_frontmost_app_uncached_opt()
                    } else {
                        None
                    };
                    crate::pilot::zero_gap::batch_step0_will_abort(
                        &effective_args,
                        front.as_deref(),
                    )
                }));
    #[cfg(not(target_os="macos"))]
    let acts=presentation==Presentation::Standalone && !skip_begin_for_abort && matches!(name,"Click"|"Type"|"Scroll"|"Move"|"Shortcut"|"App"|"MultiEdit"|"MultiSelect"|"Batch");
    #[cfg(not(target_os="macos"))]
    if acts {crate::reel::screen::begin().await;}
    #[cfg(target_os="macos")]
    let wish=if presentation==Presentation::Standalone && !skip_begin_for_abort {crate::live_view::begin(st,name,&effective_args,asked).await} else {None};
    let res = if let Some(err) = guardrail_err {
        Err(err)
    } else if folder_report {
        #[cfg(unix)]
        { crate::pilot::reviews::run(name,&effective_args).await }
        #[cfg(not(unix))]
        { unreachable!() }
    } else if name=="WaitFor" && crate::pilot::availability::owns_condition(&effective_args) {
        crate::pilot::availability::wait(st,&effective_args).await
    } else if name=="WaitFor" && crate::pilot::inbox::owns_condition(&effective_args) {
        crate::pilot::inbox::next(&effective_args).await
    } else if name=="Wait" && effective_args["duration"].as_f64().is_some_and(|d|d>0.) {
        let duration=Duration::from_secs_f64(effective_args["duration"].as_f64().unwrap().min(3600.));
        let seen=st.control.current_steer_gen();
        let in_batch=crate::action_journal::ACTIVE_BATCH_ID.try_with(Option::is_some).unwrap_or(false);
        tokio::select! {
            biased;
            err=crate::interrupt::global().cancelled()=>Err(err),
            _=st.control.wait_for_steer_since(seen), if in_batch=>Err("[STEER_INTERRUPT] wait ended on a change of direction".into()),
            _=tokio::time::sleep(duration)=>Ok(Out::Text(format!("Waited for {} seconds.",duration.as_secs_f64()))),
        }
    } else if name == "ReportProblem" {
        let host = computer.map(String::from).unwrap_or_else(|| {
            st.hub.as_ref().map(|h| h.cfg.name.clone()).or_else(|| st.node.as_ref().map(|n| n.name.clone())).unwrap_or_else(crate::hub::host_name)
        });
        report_problem(st, &effective_args, &host).map(Out::Text)
    } else {
        let lim = tool_timeout(name, &effective_args);
        let out = match tokio::time::timeout(lim, dispatch(st, name, &effective_args)).await {
            Ok(r) => r,
            Err(_) => Err(format!("timed out after {}s (target application, browser, or network did not respond)", lim.as_secs())),
        };
        // `[W35-01]` Invalidate 150ms frontmost-app cache immediately after focus-changing tools.
        let focus_mutating = matches!(name, "App" | "Shortcut" | "Click")
            || (name == "Browser"
                && matches!(
                    effective_args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_deref(),
                    Some("navigate" | "goto" | "open" | "new_tab" | "close" | "switch_tab" | "focus" | "activate")
                ));
        if focus_mutating {
            crate::agent::invalidate_frontmost_app_cache();
        }
        out
    };
    if presentation==Presentation::Standalone && !matches!(name,"WaitFor"|"Wait") && !crate::interrupt::global().is_aborted() {
        // `tool` tells the companion this is one call ending, not the request.
        crate::pilot::emit(json!({"phase":if res.is_ok(){"complete"}else{"failed"},"tool":true,"detail":name,"call":call,"elapsed_us":t0.elapsed().as_micros()}));
    }
    if let Some((prev, applied_gen)) = _tool_gr_speed_restore {
        if st.control.speed_profile_gen() == applied_gen {
            st.control.set_speed_profile(prev);
        }
    }
    if name != "Batch" {
        let after_vision_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq);
        let dirty_tiles = match pre_vision_seq {
            Some(pseq) => crate::vision_ring::global_ring()
                .accumulated_tile_mask_since(pseq)
                .map(|(_, mask)| crate::vision_ring::tile_mask_count(&mask))
                .unwrap_or(0),
            None => 0,
        };
        let sg_mode = Some(crate::safety_gate::global_gate().mode_str().to_string());
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        let latest_seq = crate::action_journal::global_journal().peek_last().map(|e| e.seq);
        if let Some(seq) = latest_seq.filter(|s| Some(*s) != pre_journal_seq) {
            crate::action_journal::global_journal().annotate_telemetry(
                seq,
                pre_vision_seq,
                after_vision_seq,
                dirty_tiles,
                elapsed_ms,
                sg_mode,
            );
        } else if res.is_ok()
            && matches!(name, "Click" | "Shortcut" | "PowerShell" | "Scroll" | "Move" | "App" | "Type")
        {
            let redacted_args = crate::action_journal::redact_observed_args(&effective_args);
            let summary = crate::action_journal::build_redacted_observed_summary(name, redacted_args.as_ref());
            let app = effective_args
                .get("expected_app")
                .or_else(|| effective_args.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or(std::env::consts::OS);
            let obs = crate::action_journal::global_journal().record(
                name,
                app,
                crate::action_journal::ReversibleOp::Observed {
                    summary,
                    args: redacted_args,
                },
            );
            crate::action_journal::global_journal().annotate_telemetry(
                obs.seq,
                pre_vision_seq,
                after_vision_seq,
                dirty_tiles,
                elapsed_ms,
                sg_mode,
            );
        }
    }
    {
        let (is_err, preview) = match &res {
            Ok(Out::Text(t)) => (false, truncate_chars(t, 280)),
            Ok(Out::Json(j)) => (false, truncate_chars(&j.to_string(), 280)),
            Ok(Out::Content(c)) => {
                let first = c.first().and_then(|b| b.get("text")).and_then(|v| v.as_str()).unwrap_or("[media]");
                (false, truncate_chars(first, 280))
            }
            Err(e) => (true, truncate_chars(e, 280)),
        };
        let preview=if folder_report || name=="WaitFor" && crate::pilot::inbox::owns_condition(&effective_args) { "Private instruction".to_owned() }else{preview};
        #[cfg(target_os="macos")]
        let quiet=presentation==Presentation::Poll && !is_err;
        #[cfg(not(target_os="macos"))]
        let quiet=false;
        if !quiet {
            st.control.record(name, args_sum, if is_err { "error" } else { "ok" }, t0.elapsed().as_millis() as u64, preview, is_err);
        }
        if ov_on && is_err {
            st.overlay.notify(crate::overlay::OverlayEvent {
                kind: crate::overlay::ActionKind::Error,
                target_hwnd: None,
                point: None,
                caption: format!("{name} failed"),
                step: format!("{name} error"),
                next_step: None,
                highlight_rect: None,
                theme_override: ov_theme,
            });
        }
    }
    // Pilot's own screen reads must not consume a direction meant for the caller.
    let steer_note = if presentation==Presentation::Standalone && name != "ReportProblem" && name!="WaitFor" && (name=="Batch" || !crate::interrupt::global().is_automating()) {
        let dirs = st.control.drain_steer();
        crate::control::AgentControl::format_steer_notes(&dirs)
    } else {
        None
    };
    // `[W23-02]` Inject active human focus region hint into direct Snapshot/Look/Screenshot calls
    // (deduplicated) so standalone vision calls receive the same focus guidance as Batch.
    let focus_hint = if matches!(name, "Snapshot" | "Look" | "Screenshot") {
        st.control.steer_region_hint()
    } else {
        None
    };
    // Read after the control record, so screen text does not land in it. A failed
    // action reports too: that is when the caller most needs a fresh view.
    #[cfg(target_os="macos")]
    let now=match wish {
        Some(wish) if matches!(&res,Ok(Out::Text(done)) if wish.nothing_to_see(done))=>None,
        // Instant pre-execution Zero-Gap / SafetyGate / Batch pre-flight aborts never touched the UI:
        // return immediately (<5ms) instead of waiting 700ms for a post-action live_view settle.
        Some(_)
            if matches!(
                &res,
                Err(e) if e.contains("[ZERO-GAP FENCE ABORT]")
                    || e.contains("[SAFETY GATE TARGET MISMATCH]")
                    || e.starts_with("Batch pre-flight failed before step 1")
            ) =>
        {
            None
        }
        // "Nothing changed here" is not a failed action: the effect can be in another window.
        Some(wish)=>crate::live_view::report(st,if res.as_ref().is_err_and(|e|!e.starts_with("[FAILED: no_effect]")){wish.unproved()}else{wish}).await,
        None=>None,
    };
    // The target's own pixels can stay put while the window answers elsewhere.
    #[cfg(target_os="macos")]
    let res=match res {
        Err(e) if e.starts_with("[FAILED: no_effect]") && now.as_ref().is_some_and(|r|r.changed || r.met)=>
            Ok(Out::Text("Done. The target itself looks the same, but its window changed (below).".into())),
        // A menu or dock item opens a window in another app, which the click's own check cannot see.
        Err(e) if e.starts_with(crate::mac::tools::NOTHING_CHANGED) && now.as_ref().is_some_and(|r|r.opened)=>
            Ok(Out::Text("Clicked. Nothing changed in that window, but a new one is in front (below): check it is the one you meant.".into())),
        // The shortcut's own look was too early or too narrow; this one saw it land.
        Ok(Out::Text(t)) if t.ends_with(crate::mac::tools::UNSEEN_KEYS) && now.as_ref().is_some_and(|r|r.changed || r.opened)=>
            Ok(Out::Text(t.replace(crate::mac::tools::UNSEEN_KEYS," Sent; what changed is below."))),
        other=>other,
    };
    #[cfg(target_os="macos")]
    let now=match now {
        Some(r)=>Some(r.text),
        // A look is also told what came and went before it, and is kept as the
        // view the next action is compared with.
        None if name=="Snapshot" && presentation==Presentation::Standalone && res.is_ok()=>{
            let whole=["diff","use_dom"].iter().all(|k|effective_args[*k]!=true && effective_args[*k]!="true");
            let outline=match &res {
                Ok(Out::Text(text))=>Some(text.as_str()),
                Ok(Out::Content(blocks))=>blocks.first().and_then(|b|b["text"].as_str()),
                _=>None,
            };
            if let (Some(window),Some(text),true)=(crate::live_view::handle(&effective_args),outline,whole) {
                crate::live_view::kept(window,text).await;
            }
            crate::live_view::looked().await
        },
        None=>None,
    };
    #[cfg(not(target_os="macos"))]
    let now:Option<String>=if acts {crate::reel::screen::told().await} else {None};
    let wrap = crate::mcp::wraps_result(name);
    let mut reply = match res {
        Ok(Out::Text(mut t)) => {
            if name == "Snapshot"
                && effective_args
                    .get("compact")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            {
                let (compacted, _, _) = crate::pilot::ax_compact::compact_ax_outline(&t);
                t = compacted;
            }
            if let Some(ref dr) = delta_roi_tag {
                if !t.contains("[delta_roi:") {
                    if !t.is_empty() {
                        t.push_str("\n");
                    }
                    t.push_str(dr);
                }
            }
            if let Some(ref fh) = focus_hint {
                if !t.contains("[Human Focus Region:") {
                    if !t.is_empty() {
                        t.push_str("\n\n");
                    }
                    t.push_str(fh);
                }
            }
            if let Some(note) = steer_note {
                if !t.is_empty() {
                    t.push_str("\n\n");
                }
                t.push_str(&note);
            }
            let mut v = json!({"content": [{"type": "text", "text": t}], "isError": false});
            if wrap {
                v["structuredContent"] = json!({"result": t});
                v["_meta"] = json!({"fastmcp": {"wrap_result": true}});
            }
            v
        }
        Ok(Out::Json(j)) => {
            let t = serde_json::to_string(&j).unwrap_or_default();
            let mut blocks = vec![json!({"type": "text", "text": t})];
            if let Some(ref fh) = focus_hint {
                if !blocks[0]["text"].as_str().unwrap_or("").contains("[Human Focus Region:") {
                    blocks.push(json!({"type": "text", "text": fh}));
                }
            }
            if let Some(note) = steer_note {
                blocks.push(json!({"type": "text", "text": note}));
            }
            let mut v = json!({"content": blocks, "isError": false});
            if wrap {
                v["structuredContent"] = json!({"result": j});
                v["_meta"] = json!({"fastmcp": {"wrap_result": true}});
            }
            v
        }
        Ok(Out::Content(mut c)) => {
            if let Some(ref dr) = delta_roi_tag {
                let already = c.iter().any(|b| {
                    b.get("text")
                        .and_then(|v| v.as_str())
                        .map(|s| s.contains("[delta_roi:"))
                        .unwrap_or(false)
                });
                if !already {
                    c.push(json!({"type": "text", "text": dr}));
                }
            }
            if let Some(ref fh) = focus_hint {
                let already = c.iter().any(|b| {
                    b.get("text")
                        .and_then(|v| v.as_str())
                        .map(|s| s.contains("[Human Focus Region:"))
                        .unwrap_or(false)
                });
                if !already {
                    c.push(json!({"type": "text", "text": fh}));
                }
            }
            if let Some(note) = steer_note {
                c.push(json!({"type": "text", "text": note}));
            }
            json!({"content": c, "isError": false})
        }
        Err(e) => {
            let window_delta_ambiguous = e.contains("[window_delta_ambiguous]");
            let typed = classify_tool_error(name, &e, window_delta_ambiguous);
            let mut txt = match typed {
                Some(ref h) => format!(
                    "Error executing tool {name}: {e}\n[Next best action: {}]\n[ErrorHint: {}]",
                    h.next_action,
                    h.to_compact_json()
                ),
                None => format!("Error executing tool {name}: {e}"),
            };
            if let Some(note) = steer_note {
                txt.push_str("\n\n");
                txt.push_str(&note);
            }
            json!({"content": [{"type": "text", "text": txt}], "isError": true})
        }
    };
    if let Some(now)=now {
        // Some clients show the structured copy instead of the content blocks.
        if let Some(text)=reply["structuredContent"]["result"].as_str().map(|t|format!("{t}\n\n{now}")) {
            reply["structuredContent"]["result"]=json!(text);
        }
        if let Some(content)=reply["content"].as_array_mut() {
            content.push(json!({"type":"text","text":now}));
        }
    }
    reply
}

/// Runs synchronous Win32 work off the async runtime threads, with a hard timeout, so a call
/// that blocks inside another process (e.g. clipboard delayed rendering) can never stall the server.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    let batch_id = crate::action_journal::global_journal().active_batch_id();
    let caller=crate::client::current();
    let wrapped = move || crate::client::scope(caller,||crate::action_journal::with_sync_batch_id(batch_id, f));
    match tokio::time::timeout(Duration::from_secs(60), tokio::task::spawn_blocking(wrapped)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("Operation timed out after 60s".into()),
    }
}

pub fn fmt_num(d: f64) -> String {
    if d.fract() == 0.0 { format!("{}", d as i64) } else { format!("{d}") }
}

pub fn parse_list(v: Option<&Value>) -> Option<Vec<Value>> {
    match v? {
        Value::Array(a) => Some(a.clone()),
        Value::String(s) => serde_json::from_str::<Value>(s).ok().and_then(|v| v.as_array().cloned()),
        _ => None,
    }
}

// ---------------------------------------------------------------- FileSystem

/// The user's home folder (USERPROFILE on Windows, HOME elsewhere).
pub fn home_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    let k = "USERPROFILE";
    #[cfg(not(windows))]
    let k = "HOME";
    std::path::PathBuf::from(std::env::var(k).unwrap_or_default())
}

#[cfg(not(windows))]
fn desktop_dir() -> std::path::PathBuf {
    home_dir().join("Desktop")
}

#[cfg(windows)]
fn desktop_dir() -> std::path::PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return s.into();
            }
        }
    }
    home_dir().join("Desktop")
}

pub fn resolve_path(p: &str) -> std::path::PathBuf {
    let expanded = if let Some(rest) = p.strip_prefix('~') {
        format!("{}{}", home_dir().display(), rest)
    } else {
        p.to_string()
    };
    let pb = std::path::PathBuf::from(expanded);
    if pb.is_absolute() { pb } else { desktop_dir().join(pb) }
}

pub fn human(n: u64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"];
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1024.0 && i < 4 {
        f /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{f:.1} {}", u[i]) }
}

fn mtime(m: &std::fs::Metadata) -> String {
    m.modified().ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

#[cfg(not(windows))]
fn is_hidden(e: &std::fs::DirEntry) -> bool {
    e.file_name().to_string_lossy().starts_with('.')
}

#[cfg(windows)]
fn is_hidden(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    e.file_name().to_string_lossy().starts_with('.') || e.metadata().map(|m| m.file_attributes() & 2 != 0).unwrap_or(false)
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let t = dst.join(e.file_name());
        if e.file_type()?.is_dir() { copy_dir(&e.path(), &t)?; } else { std::fs::copy(e.path(), t)?; }
    }
    Ok(())
}

const FILE_TRASH_TTL_SECS: u64 = 3600;
const FILE_TRASH_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// `[W19-01]` Private per-user trash directory (`<cfg_dir>/trash`, `0o700` on Unix).
pub fn file_trash_dir(cfg_dir: &std::path::Path) -> std::path::PathBuf {
    cfg_dir.join("trash")
}

/// `[W19-01]` Prunes entries older than 1 hour and trims oldest entries until total size <= 64 MB.
pub fn prune_file_trash(trash_dir: &std::path::Path) -> usize {
    let Ok(rd) = std::fs::read_dir(trash_dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut kept: Vec<(std::path::PathBuf, std::time::SystemTime, u64)> = Vec::new();
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let p = entry.path();
        // `[W21-01]` Use `symlink_metadata` so dangling/stray symlinks in trash are also cleaned.
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            if std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(now);
        let expired = now
            .duration_since(mtime)
            .map(|d| d.as_secs() > FILE_TRASH_TTL_SECS)
            .unwrap_or(false);
        if expired {
            if std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        } else {
            kept.push((p, mtime, meta.len()));
        }
    }
    kept.sort_by_key(|(_, mtime, _)| *mtime);
    let mut total: u64 = kept.iter().map(|(_, _, sz)| *sz).sum();
    for (p, _, sz) in kept {
        if total <= FILE_TRASH_MAX_BYTES {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(sz);
            removed += 1;
        }
    }
    removed
}

/// `[W19-01]` Purges all staged files from `<cfg_dir>/trash` (called by `PrivacyGuard::wipe_all_memory`).
pub fn purge_file_trash(cfg_dir: &std::path::Path) -> usize {
    let dir = file_trash_dir(cfg_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let p = entry.path();
        if let Ok(meta) = std::fs::symlink_metadata(&p) {
            if (meta.is_file() || meta.file_type().is_symlink()) && std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// `[W19-01]` Deletes a regular file: bypasses trash staging when `PrivacyGuard::is_zero_retention()`
/// is active; otherwise stages in `0o700` `<cfg_dir>/trash` with `0o600` file perms, TTL/size cap,
/// and `ActionJournal::FileTrash` recording.
pub fn delete_file_with_trash(path: &std::path::Path, cfg_dir: &std::path::Path) -> R<bool> {
    delete_file_with_trash_opts(path, cfg_dir, crate::privacy::global().is_zero_retention())
}

pub fn delete_file_with_trash_opts(
    path: &std::path::Path,
    cfg_dir: &std::path::Path,
    zero_retention: bool,
) -> R<bool> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
    // `[W21-01]` Never stage symlinks into trash or call `set_permissions` on them (which follows links).
    if zero_retention || meta.file_type().is_symlink() {
        std::fs::remove_file(path).map_err(|e| format!("Failed to delete {}: {e}", path.display()))?;
        return Ok(false);
    }
    let trash_dir = file_trash_dir(cfg_dir);
    let mut staged = false;
    if std::fs::create_dir_all(&trash_dir).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&trash_dir, std::fs::Permissions::from_mode(0o700));
        }
        let _ = prune_file_trash(&trash_dir);
        if let Ok(canon_trash) = std::fs::canonicalize(&trash_dir) {
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
            let safe_fname: String = fname
                .chars()
                .map(|c| if c == '/' || c == '\\' || c == '\0' { '_' } else { c })
                .collect();
            static TRASH_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let seq = TRASH_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let dest = canon_trash.join(format!("{ts}_{seq}_{safe_fname}"));
            if dest.parent() == Some(canon_trash.as_path()) {
                let moved = match std::fs::rename(path, &dest) {
                    Ok(()) => true,
                    Err(e) if is_cross_device_err(&e) && meta.len() <= FILE_TRASH_MAX_BYTES => {
                        // `[W21-01]` / `[W23-01]` Cross-device (EXDEV) fallback: copy to unique 0o600 temp,
                        // rename to unique dest, unlink source; clean up dest if unlink fails so no orphan leaks.
                        let tmp = canon_trash.join(format!(".tmp_{ts}_{}_{seq}", std::process::id()));
                        let renamed = copy_file_0600(path, &tmp)
                            .and_then(|_| std::fs::rename(&tmp, &dest));
                        match renamed {
                            Ok(()) => {
                                if std::fs::remove_file(path).is_ok() {
                                    true
                                } else {
                                    let _ = std::fs::remove_file(&dest);
                                    false
                                }
                            }
                            Err(_) => {
                                let _ = std::fs::remove_file(&tmp);
                                false
                            }
                        }
                    }
                    Err(_) => false,
                };
                if moved {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
                    }
                    crate::action_journal::global_journal().record(
                        "FileSystem.delete",
                        "FileSystem",
                        crate::action_journal::ReversibleOp::FileTrash {
                            orig_path: path.to_string_lossy().into_owned(),
                            trash_path: dest.to_string_lossy().into_owned(),
                        },
                    );
                    staged = true;
                }
            }
        }
    }
    if !staged {
        std::fs::remove_file(path).map_err(|e| format!("Failed to delete {}: {e}", path.display()))?;
    }
    Ok(staged)
}

fn is_cross_device_err(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(18) // EXDEV
    }
    #[cfg(windows)]
    {
        e.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = e;
        false
    }
}

fn copy_file_0600(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    let mut reader = std::fs::File::open(src)?;
    #[cfg(unix)]
    let mut writer = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)?
    };
    #[cfg(not(unix))]
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    Ok(())
}

pub fn filesystem(a: &Value) -> R<String> {
    if let Some(res) = crate::fs_extra::try_run_extra(a) { return res; }
    let mode = arg_str(a, "mode").unwrap_or_default();
    let path = resolve_path(&arg_str(a, "path").ok_or("path is required")?);
    let recursive = arg_bool(a, "recursive", false);
    let overwrite = arg_bool(a, "overwrite", false);
    let show_hidden = arg_bool(a, "show_hidden", false);
    let pd = path.display();
    match mode.as_str() {
        "read" if a.get("pilot_table").is_some() => {
            if a.get("offset").is_some() || a.get("limit").is_some(){return Err("Cannot total a partial table".into())}
            let spec=&a["pilot_table"];
            let status=spec["status"].as_str().ok_or("Which status should be included?")?;
            crate::pilot::report::read(&path,status,spec["draft"]==true).map(|v|v.to_string())
        }
        "read" => fs_read_buffered(&path, arg_i64(a, "offset"), arg_i64(a, "limit")),
        "write" => {
            let Some(content) = arg_str(a, "content") else { return Ok("Error: content parameter is required for write mode.".into()) };
            if let Some(p) = path.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            if arg_bool(a, "append", false) {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
                f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
                Ok(format!("Appended {} characters to {pd}", content.chars().count()))
            } else {
                let pending_undo = crate::undo::capture_before_write(&path, "FileSystem.write");
                std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
                if let Some(p) = pending_undo {
                    p.commit();
                }
                Ok(format!("Wrote {} characters to {pd}", content.chars().count()))
            }
        }
        "copy" | "move" => {
            let Some(dest) = arg_str(a, "destination") else { return Ok(format!("Error: destination parameter is required for {mode} mode.")) };
            let mut dest = resolve_path(&dest);
            if dest.is_dir() && !path.is_dir() {
                dest = dest.join(path.file_name().unwrap_or_default());
            }
            if dest.exists() && !overwrite {
                return Err(format!("Destination {} already exists (set overwrite=True)", dest.display()));
            }
            if dest.exists() && overwrite {
                if dest.is_dir() { let _ = std::fs::remove_dir_all(&dest); } else { let _ = std::fs::remove_file(&dest); }
            }
            if mode == "copy" {
                if path.is_dir() { copy_dir(&path, &dest).map_err(|e| e.to_string())?; } else { std::fs::copy(&path, &dest).map_err(|e| e.to_string())?; }
                Ok(format!("Copied {pd} to {}", dest.display()))
            } else {
                if std::fs::rename(&path, &dest).is_err() {
                    if path.is_dir() { copy_dir(&path, &dest).map_err(|e| e.to_string())?; std::fs::remove_dir_all(&path).map_err(|e| e.to_string())?; }
                    else { std::fs::copy(&path, &dest).map_err(|e| e.to_string())?; std::fs::remove_file(&path).map_err(|e| e.to_string())?; }
                }
                Ok(format!("Moved {pd} to {}", dest.display()))
            }
        }
        "delete" => {
            // `[W19-01]` Private 0o700 `<cfg_dir>/trash` staging with zero-retention bypass,
            // 1-hour TTL, and 64 MB cap so ActionJournal can safely restore non-sensitive files.
            if path.is_dir() {
                if recursive { std::fs::remove_dir_all(&path) } else { std::fs::remove_dir(&path) }.map_err(|e| format!("Failed to delete {pd}: {e} (set recursive=True for non-empty directories)"))?;
                Ok(format!("Deleted directory {pd}"))
            } else {
                let cfg_dir = crate::config::config_dir();
                delete_file_with_trash(&path, &cfg_dir)?;
                Ok(format!("Deleted file {pd}"))
            }
        }
        "list" => {
            let pat = arg_str(a, "pattern");
            fs_list_fast(&path, pat.as_deref(), recursive, show_hidden)
        }
        "search" => {
            let Some(p) = arg_str(a, "pattern") else { return Ok("Error: pattern parameter is required for search mode.".into()) };
            fs_search_fast(&path, &p)
        }
        "info" => {
            let m = std::fs::metadata(&path).map_err(|e| format!("Failed to stat {pd}: {e}"))?;
            let ct = |t: std::io::Result<std::time::SystemTime>| t.ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
            Ok(format!(
                "Path: {pd}\nType: {}\nSize: {} ({} bytes)\nCreated: {}\nModified: {}\nAccessed: {}\nRead-only: {}",
                if m.is_dir() { "Directory" } else { "File" },
                human(m.len()),
                m.len(),
                ct(m.created()),
                ct(m.modified()),
                ct(m.accessed()),
                m.permissions().readonly()
            ))
        }
        _ => Ok(format!("Error: Unknown mode \"{mode}\". Use: read, write, copy, move, delete, list, search, info.")),
    }
}


const FS_PRUNED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".cargo",
    ".hg",
    ".svn",
];

const MAX_LIST_ITEMS: usize = 2000;
const MAX_SEARCH_HITS: usize = 500;

fn should_prune_dir(dir_name: &str, pattern: Option<&str>) -> bool {
    if !FS_PRUNED_DIRS.contains(&dir_name) {
        return false;
    }
    if let Some(p) = pattern {
        if p == dir_name || p.split(['/', '\\']).any(|seg| seg == dir_name) {
            return false;
        }
    }
    true
}

enum FastNameMatcher {
    Any,
    Exact(String),
    Suffix(String),
    Prefix(String),
    Glob(glob::Pattern),
}

impl FastNameMatcher {
    fn compile(pat: &str) -> Result<Self, String> {
        if pat == "*" || pat == "**" {
            return Ok(Self::Any);
        }
        let has_meta = |s: &str| s.bytes().any(|b| matches!(b, b'*' | b'?' | b'[' | b']'));
        if !has_meta(pat) {
            return Ok(Self::Exact(pat.to_string()));
        }
        if let Some(rest) = pat.strip_prefix('*') {
            if !rest.is_empty() && !has_meta(rest) {
                return Ok(Self::Suffix(rest.to_string()));
            }
        }
        if let Some(rest) = pat.strip_suffix('*') {
            if !rest.is_empty() && !has_meta(rest) {
                return Ok(Self::Prefix(rest.to_string()));
            }
        }
        glob::Pattern::new(pat).map(Self::Glob).map_err(|e| e.to_string())
    }

    #[inline]
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(s) => name == s,
            Self::Suffix(s) => name.ends_with(s.as_str()),
            Self::Prefix(s) => name.starts_with(s.as_str()),
            Self::Glob(g) => g.matches(name),
        }
    }
}

enum SearchMatcher {
    Name(FastNameMatcher),
    Path {
        pat: glob::Pattern,
        root_fallback: Option<glob::Pattern>,
        opts: glob::MatchOptions,
    },
}

impl SearchMatcher {
    fn compile(raw: &str) -> Result<Self, String> {
        let norm = raw.replace('\\', "/");
        let trimmed = norm.strip_prefix("./").unwrap_or(&norm);
        if let Some(rest) = trimmed.strip_prefix("**/") {
            if !rest.contains('/') && !rest.contains("**") {
                return Ok(Self::Name(FastNameMatcher::compile(rest)?));
            }
        }
        if !trimmed.contains('/') && !trimmed.contains("**") {
            return Ok(Self::Name(FastNameMatcher::compile(trimmed)?));
        }
        let pat = glob::Pattern::new(trimmed).map_err(|e| e.to_string())?;
        let root_fallback = trimmed
            .strip_prefix("**/")
            .and_then(|rest| glob::Pattern::new(rest).ok());
        let opts = glob::MatchOptions {
            case_sensitive: true,
            require_literal_separator: true,
            require_literal_leading_dot: false,
        };
        Ok(Self::Path { pat, root_fallback, opts })
    }

    #[inline]
    fn matches(&self, name: &str, rel_path: &std::path::Path) -> bool {
        match self {
            Self::Name(m) => m.matches(name),
            Self::Path { pat, root_fallback, opts } => {
                let rel_s = rel_path.to_string_lossy();
                #[cfg(windows)]
                let rel_norm: std::borrow::Cow<'_, str> = if rel_s.contains('\\') {
                    std::borrow::Cow::Owned(rel_s.replace('\\', "/"))
                } else {
                    rel_s
                };
                #[cfg(not(windows))]
                let rel_norm = rel_s;
                pat.matches_with(&rel_norm, *opts)
                    || root_fallback
                        .as_ref()
                        .map(|fb| fb.matches_with(&rel_norm, *opts))
                        .unwrap_or(false)
            }
        }
    }
}

fn fs_read_buffered(path: &std::path::Path, offset_arg: Option<i64>, limit_arg: Option<i64>) -> R<String> {
    use std::io::{BufRead, BufReader};
    let pd = path.display();
    if offset_arg.is_none() && limit_arg.is_none() {
        let bytes = std::fs::read(path).map_err(|e| format!("Failed to read {pd}: {e}"))?;
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).to_string());
        let body = text.lines().collect::<Vec<_>>().join("\n");
        return Ok(format!("File: {pd}\n{body}"));
    }

    let file = std::fs::File::open(path).map_err(|e| format!("Failed to read {pd}: {e}"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let off = offset_arg.map(|o| (o.max(1) - 1) as usize).unwrap_or(0);
    let lim = limit_arg.map(|l| l.max(0) as usize);

    // Skip `off` lines by scanning raw buffer bytes for '\n' (zero per-line heap allocation).
    let mut skipped_newlines = 0usize;
    let mut saw_trailing_bytes = false;
    while skipped_newlines < off {
        let buf = reader.fill_buf().map_err(|e| format!("Failed to read {pd}: {e}"))?;
        if buf.is_empty() {
            break;
        }
        let mut consumed = 0usize;
        for (i, &b) in buf.iter().enumerate() {
            if b == b'\n' {
                skipped_newlines += 1;
                saw_trailing_bytes = false;
                if skipped_newlines == off {
                    consumed = i + 1;
                    break;
                }
            } else {
                saw_trailing_bytes = true;
            }
        }
        if consumed == 0 {
            consumed = buf.len();
        }
        reader.consume(consumed);
    }

    if skipped_newlines < off {
        let total = skipped_newlines + usize::from(saw_trailing_bytes);
        let range = format!(" (lines {}-{} of {})", off + 1, total, total);
        return Ok(format!("File: {pd}{range}\n"));
    }

    let mut body = String::new();
    let mut line_buf = Vec::with_capacity(256);
    let mut lines_read = 0usize;
    let mut hit_eof = false;

    while lim.map(|l| lines_read < l).unwrap_or(true) {
        line_buf.clear();
        let n = reader
            .read_until(b'\n', &mut line_buf)
            .map_err(|e| format!("Failed to read {pd}: {e}"))?;
        if n == 0 {
            hit_eof = true;
            break;
        }
        if line_buf.last() == Some(&b'\n') {
            line_buf.pop();
            if line_buf.last() == Some(&b'\r') {
                line_buf.pop();
            }
        }
        if lines_read > 0 {
            body.push('\n');
        }
        match std::str::from_utf8(&line_buf) {
            Ok(s) => body.push_str(s),
            Err(_) => body.push_str(&String::from_utf8_lossy(&line_buf)),
        }
        lines_read += 1;
    }

    let has_more = if hit_eof {
        false
    } else {
        !reader
            .fill_buf()
            .map_err(|e| format!("Failed to read {pd}: {e}"))?
            .is_empty()
    };

    let end = off + lines_read;
    let range = if has_more {
        format!(" (lines {}-{}, more available)", off + 1, end)
    } else if off > 0 {
        format!(" (lines {}-{} of {})", off + 1, end, end)
    } else {
        String::new()
    };
    Ok(format!("File: {pd}{range}\n{body}"))
}

struct WalkQueue {
    dirs: Vec<std::path::PathBuf>,
    active: usize,
    done: bool,
}

fn walk_subdirs_parallel<F>(
    initial_subdirs: Vec<std::path::PathBuf>,
    already_found: usize,
    max_items: usize,
    visit_dir: F,
) -> Vec<String>
where
    F: Fn(&std::path::Path, &std::sync::atomic::AtomicUsize, &mut Vec<String>, &mut Vec<std::path::PathBuf>) + Sync,
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};

    if initial_subdirs.is_empty() || already_found >= max_items {
        return Vec::new();
    }

    let found = AtomicUsize::new(already_found);

    // Single-threaded fast path when only one top-level subdir exists (no thread spawn overhead).
    if initial_subdirs.len() == 1 {
        let mut stack = initial_subdirs;
        let mut out = Vec::new();
        let mut child_buf = Vec::new();
        while let Some(dir) = stack.pop() {
            if found.load(Ordering::Relaxed) >= max_items {
                break;
            }
            child_buf.clear();
            visit_dir(&dir, &found, &mut out, &mut child_buf);
            stack.append(&mut child_buf);
        }
        return out;
    }

    let workers = initial_subdirs
        .len()
        .min(std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4))
        .max(1);

    let shared = Mutex::new(WalkQueue {
        dirs: initial_subdirs,
        active: 0,
        done: false,
    });
    let cvar = Condvar::new();
    let results: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::with_capacity(workers));

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let mut local_out = Vec::new();
                let mut child_buf = Vec::new();
                loop {
                    let dir = {
                        let mut st = shared.lock().unwrap();
                        loop {
                            if st.done || found.load(Ordering::Relaxed) >= max_items {
                                st.done = true;
                                cvar.notify_all();
                                break None;
                            }
                            if let Some(d) = st.dirs.pop() {
                                st.active += 1;
                                break Some(d);
                            }
                            if st.active == 0 {
                                st.done = true;
                                cvar.notify_all();
                                break None;
                            }
                            st = cvar.wait(st).unwrap();
                        }
                    };
                    let Some(dir) = dir else { break };
                    child_buf.clear();
                    visit_dir(&dir, &found, &mut local_out, &mut child_buf);

                    let mut st = shared.lock().unwrap();
                    st.active -= 1;
                    if found.load(Ordering::Relaxed) >= max_items {
                        st.dirs.clear();
                        st.done = true;
                        cvar.notify_all();
                    } else if !child_buf.is_empty() {
                        st.dirs.append(&mut child_buf);
                        cvar.notify_all();
                    } else if st.dirs.is_empty() && st.active == 0 {
                        st.done = true;
                        cvar.notify_all();
                    }
                }
                if !local_out.is_empty() {
                    results.lock().unwrap().push(local_out);
                }
            });
        }
    });

    let mut merged = Vec::new();
    for mut chunk in results.into_inner().unwrap() {
        merged.append(&mut chunk);
    }
    merged
}

fn format_list_row(root: &std::path::Path, e: &std::fs::DirEntry, is_dir: bool, nm: &str) -> String {
    let m = e.metadata().ok();
    let rel = e
        .path()
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| nm.to_string());
    format!(
        "{} {:<50} {:>10}  {}",
        if is_dir { "[DIR] " } else { "[FILE]" },
        rel,
        if is_dir {
            String::new()
        } else {
            human(m.as_ref().map(|m| m.len()).unwrap_or(0))
        },
        m.as_ref().map(mtime).unwrap_or_default()
    )
}

fn fs_list_fast(root: &std::path::Path, pattern: Option<&str>, recursive: bool, show_hidden: bool) -> R<String> {
    use std::sync::atomic::Ordering;

    let matcher = pattern.and_then(|p| FastNameMatcher::compile(p).ok());
    let rd = std::fs::read_dir(root).map_err(|e| format!("Failed to list {}: {e}", root.display()))?;

    let mut rows = Vec::new();
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        if !show_hidden && is_hidden(&e) {
            continue;
        }
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let nm = e.file_name().to_string_lossy().to_string();
        if recursive && is_dir && !should_prune_dir(&nm, pattern) {
            subdirs.push(e.path());
        }
        if matcher.as_ref().map(|m| !m.matches(&nm)).unwrap_or(false) {
            continue;
        }
        rows.push(format_list_row(root, &e, is_dir, &nm));
        if rows.len() >= MAX_LIST_ITEMS {
            break;
        }
    }

    if recursive && !subdirs.is_empty() && rows.len() < MAX_LIST_ITEMS {
        let extra = walk_subdirs_parallel(subdirs, rows.len(), MAX_LIST_ITEMS, |dir, found, out, children| {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                if found.load(Ordering::Relaxed) >= MAX_LIST_ITEMS {
                    break;
                }
                if !show_hidden && is_hidden(&e) {
                    continue;
                }
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let nm = e.file_name().to_string_lossy().to_string();
                if is_dir && !should_prune_dir(&nm, pattern) {
                    children.push(e.path());
                }
                if matcher.as_ref().map(|m| !m.matches(&nm)).unwrap_or(false) {
                    continue;
                }
                if found.fetch_add(1, Ordering::Relaxed) < MAX_LIST_ITEMS {
                    out.push(format_list_row(root, &e, is_dir, &nm));
                } else {
                    break;
                }
            }
        });
        rows.extend(extra);
    }

    rows.sort();
    rows.truncate(MAX_LIST_ITEMS);
    Ok(format!(
        "Contents of {} ({} items):\n{}",
        root.display(),
        rows.len(),
        rows.join("\n")
    ))
}

fn fs_search_fast(root: &std::path::Path, pattern: &str) -> R<String> {
    use std::sync::atomic::Ordering;

    let matcher = SearchMatcher::compile(pattern)?;
    let Ok(rd) = std::fs::read_dir(root) else {
        return Ok(format!("Found 0 matches for '{pattern}' in {}:\n", root.display()));
    };

    let mut hits = Vec::new();
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let nm = e.file_name().to_string_lossy().to_string();
        let entry_path = e.path();
        let rel = entry_path.strip_prefix(root).unwrap_or(&entry_path);
        if matcher.matches(&nm, rel) {
            hits.push(entry_path.display().to_string());
            if hits.len() >= MAX_SEARCH_HITS {
                break;
            }
        }
        if is_dir && !should_prune_dir(&nm, Some(pattern)) {
            subdirs.push(entry_path);
        }
    }

    if !subdirs.is_empty() && hits.len() < MAX_SEARCH_HITS {
        let extra = walk_subdirs_parallel(subdirs, hits.len(), MAX_SEARCH_HITS, |dir, found, out, children| {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                if found.load(Ordering::Relaxed) >= MAX_SEARCH_HITS {
                    break;
                }
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let nm = e.file_name().to_string_lossy().to_string();
                let entry_path = e.path();
                let rel = entry_path.strip_prefix(root).unwrap_or(&entry_path);
                if matcher.matches(&nm, rel) {
                    if found.fetch_add(1, Ordering::Relaxed) < MAX_SEARCH_HITS {
                        out.push(entry_path.display().to_string());
                    } else {
                        break;
                    }
                }
                if is_dir && !should_prune_dir(&nm, Some(pattern)) {
                    children.push(entry_path);
                }
            }
        });
        hits.extend(extra);
    }

    hits.sort();
    hits.truncate(MAX_SEARCH_HITS);
    Ok(format!(
        "Found {} matches for '{pattern}' in {}:\n{}",
        hits.len(),
        root.display(),
        hits.join("\n")
    ))
}

// ---------------------------------------------------------------- verify-after-act (Type / MultiEdit)

/// What a text field should contain after typing.
pub enum Expect {
    /// clear=true: the field must equal the text
    Exact(String),
    /// caret_position=start
    Starts(String),
    /// caret_position=end
    Ends(String),
    /// caret_position=idle: the text must be somewhere in the field
    Contains(String),
}

impl Expect {
    pub fn new(text: &str, clear: bool, caret: &str) -> Expect {
        let t = text.replace('\r', "");
        if clear {
            Expect::Exact(t)
        } else if caret == "start" {
            Expect::Starts(t)
        } else if caret == "end" {
            Expect::Ends(t)
        } else {
            Expect::Contains(t)
        }
    }
    pub fn ok(&self, v: &str) -> bool {
        // single-line fields drop newlines; compare without them as well
        let flat = |s: &str| s.replace(['\n', '\r'], "");
        let m = |v: &str, t: &str| match self {
            Expect::Exact(_) => v == t || v.trim_end() == t.trim_end(),
            Expect::Starts(_) => v.starts_with(t),
            Expect::Ends(_) => v.ends_with(t) || v.trim_end().ends_with(t.trim_end()),
            Expect::Contains(_) => v.contains(t),
        };
        let t = self.text();
        // Rich editors respace lines: compare a multi-line text by its characters.
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace() && *c != '\u{200b}').collect::<String>();
        m(v, t) || m(&flat(v), &flat(t)) || (t.contains('\n') && m(&squash(v), &squash(t)))
    }
    /// Password fields read back as bullets: compare the length only.
    pub fn ok_field(&self, f: &FieldState) -> bool {
        if f.password {
            let n = f.value.chars().count();
            let want = self.text().chars().count();
            return if matches!(self, Expect::Exact(_)) { n == want } else { n >= want };
        }
        self.ok(&f.value)
    }
    pub fn text(&self) -> &str {
        match self {
            Expect::Exact(t) | Expect::Starts(t) | Expect::Ends(t) | Expect::Contains(t) => t,
        }
    }
}

/// A text field read back after typing.
pub struct FieldState {
    pub name: String,
    pub kind: String,
    pub value: String,
    pub password: bool,
}

fn quote_val(s: &str) -> String {
    let n = s.chars().count();
    if n > 400 {
        let head: String = s.chars().take(200).collect();
        let tail: String = s.chars().skip(n - 150).collect();
        format!("{:?} ... {:?} ({n} characters)", head, tail)
    } else {
        format!("{s:?}")
    }
}

/// One line for the tool result, e.g. `Typed into "Email" (text field). Field now contains: "a@b.c"`,
/// plus a loud WARNING when the read-back differs from what was intended.
pub fn readback_line(f: Option<&FieldState>, exp: &Expect) -> (String, bool) {
    let Some(f) = f else {
        return ("Could not read the field back to verify it (take a Snapshot to check).".into(), true);
    };
    let what = match (f.name.trim().is_empty(), f.kind.trim().is_empty()) {
        (false, false) => format!("{:?} ({})", f.name.trim(), f.kind),
        (false, true) => format!("{:?}", f.name.trim()),
        (true, false) => format!("the {}", f.kind),
        (true, true) => "the field".into(),
    };
    let ok = exp.ok(&f.value);
    if f.password {
        let n = f.value.chars().count();
        let want = exp.text().chars().count();
        let ok = match exp {
            Expect::Exact(_) => n == want,
            _ => n >= want,
        };
        let mut s = format!("Typed into {what}. Field now contains {n} characters (password field, not shown).");
        if !ok {
            s.push_str(&format!("\nWARNING: the password field has {n} characters but you typed {want}; fix it before submitting."));
        }
        return (s, ok);
    }
    let mut s = format!("Typed into {what}. Field now contains: {}", quote_val(&f.value));
    if !ok {
        let how = match exp {
            Expect::Exact(_) => "",
            Expect::Starts(_) => " at the start",
            Expect::Ends(_) => " at the end",
            Expect::Contains(_) => "",
        };
        s.push_str(&format!(
            "\nWARNING: field contains {} but you typed {}{how}; fix it before submitting.",
            quote_val(&f.value),
            quote_val(exp.text())
        ));
    }
    (s, ok)
}

// ---------------------------------------------------------------- ReportProblem

pub fn report_problem_tool() -> Value {
    json!({
        "name": "ReportProblem",
        "title": "Report Problem",
        "description": "Report a problem with this connector so it gets fixed. Call it WHENEVER a tool misbehaves (error, timeout, wrong element, typing that did not stick), returns something that looks wrong or incomplete, or you had to work around the connector (retries, another tool, guessing coordinates). Give a one-line summary plus what you expected and what actually happened; it takes a moment and does not interrupt the task. action=\"list\" returns recent open problems (for maintainers); action=\"resolve\" with id marks one fixed.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "summary": {"type": "string", "description": "One line: what went wrong (required for action=report)."},
                "details": {"type": "string", "description": "Steps, arguments used, error text, workaround."},
                "tool": {"type": "string", "description": "The tool that misbehaved, e.g. Type."},
                "expected": {"type": "string"},
                "actual": {"type": "string"},
                "severity": {"type": "string", "enum": ["low", "medium", "high", "critical"], "default": "medium"},
                "action": {"type": "string", "enum": ["report", "list", "resolve"], "default": "report"},
                "id": {"type": "string", "description": "Problem id for action=resolve."},
                "limit": {"type": "integer", "default": 20, "description": "action=list: how many recent problems."}
            },
            "additionalProperties": false
        },
        "annotations": {"title": "Report Problem", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false},
        "outputSchema": {"properties": {"result": {"type": "string"}}, "required": ["result"], "type": "object", "x-fastmcp-wrap-result": true},
        "_meta": {"fastmcp": {"tags": []}}
    })
}

static PROBLEMS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Appends to / reads `<config dir>/problems.jsonl`. `computer` is the computer the problem was seen on.
pub fn report_problem(st: &AppState, a: &Value, computer: &str) -> R<String> {
    let path = st.cfg.dir.join("problems.jsonl");
    let action = arg_str(a, "action").unwrap_or_else(|| "report".into());
    let _g = PROBLEMS_LOCK.lock().unwrap();
    let read_all = || -> Vec<Value> {
        std::fs::read_to_string(&path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect()
    };
    let append = |v: &Value| -> R<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        writeln!(f, "{}", serde_json::to_string(v).unwrap_or_default()).map_err(|e| e.to_string())
    };
    let host = st.hub.as_ref().map(|h| h.cfg.name.clone()).or_else(|| st.node.as_ref().map(|n| n.name.clone())).unwrap_or_else(crate::hub::host_name);
    match action.as_str() {
        "report" => {
            let summary = arg_str(a, "summary").filter(|s| !s.trim().is_empty()).ok_or("summary is required")?;
            let id = format!("p-{}", &crate::util::rand_token(6).to_lowercase().replace(['-', '_'], "x"));
            let sev = arg_str(a, "severity").unwrap_or_else(|| "medium".into());
            let mut rec = json!({
                "id": id,
                "ts": chrono::Local::now().to_rfc3339(),
                "status": "open",
                "computer": computer,
                "recorded_on": host,
                "server_version": env!("CARGO_PKG_VERSION"),
                "os": crate::hub::local_os(),
                "severity": sev,
                "summary": summary,
            });
            for k in ["details", "tool", "expected", "actual"] {
                if let Some(v) = arg_str(a, k).filter(|s| !s.is_empty()) {
                    rec[k] = json!(v.chars().take(20000).collect::<String>());
                }
            }
            append(&rec)?;
            eprintln!("problem reported: {id} [{sev}] on {computer}: {summary}");
            Ok(format!("Recorded problem {id} (computer: {computer}, severity: {sev}). Thank you; carry on with the task."))
        }
        "resolve" => {
            let id = arg_str(a, "id").ok_or("id is required for action=resolve")?;
            if !read_all().iter().any(|r| r["id"] == id.as_str()) {
                return Err(format!("no problem with id {id}"));
            }
            append(&json!({"id": id, "status": "resolved", "ts": chrono::Local::now().to_rfc3339()}))?;
            Ok(format!("Marked {id} resolved."))
        }
        "list" => {
            let all = read_all();
            let resolved: std::collections::HashSet<String> =
                all.iter().filter(|r| r["status"] == "resolved").filter_map(|r| r["id"].as_str().map(String::from)).collect();
            let open: Vec<&Value> = all.iter().filter(|r| r["status"] == "open" && !resolved.contains(r["id"].as_str().unwrap_or(""))).collect();
            let limit = arg_i64(a, "limit").unwrap_or(20).clamp(1, 500) as usize;
            let recent: Vec<&Value> = open.iter().rev().take(limit).copied().collect();
            if recent.is_empty() {
                return Ok(format!("No open problems recorded on {host}."));
            }
            let lines: Vec<String> = recent.iter().map(|r| serde_json::to_string(r).unwrap_or_default()).collect();
            Ok(format!("{} open problem(s) on {host} (newest first, showing {}):\n{}", open.len(), recent.len(), lines.join("\n")))
        }
        o => Err(format!("unknown action {o:?}; use report, list or resolve")),
    }
}

/// Additive changes to the stock tool list: guidance that makes select-all/copy/paste shortcuts
/// unnecessary (the Gemini app stops a run with a consent pop-up on those), and Snapshot full_values.
pub fn patch_tool_list(tools: &mut [Value]) {
    // `[W39-01]` Shared clipboard/select-all rules hoisted into MCP server `instructions` to cut schema token bloat.
    for t in tools.iter_mut() {
        let name = t["name"].as_str().unwrap_or("").to_string();
        let add = match name.as_str() {
            "Type" => " Supports clear=true (auto-replaces field), caret_position='start'/'end', and automatic readback.".to_string() + if cfg!(target_os = "macos") { " On a drop down, text picks that option; on a check box, switch or radio button, text is on or off." } else { "" },
            "Clipboard" => " Prefer Type/Snapshot over Clipboard where possible.".to_string(),
            "MultiEdit" => " Replaces and reads back each field.".to_string() + if cfg!(target_os = "macos") { " One call fills a whole form: text fields, drop downs (the option's name), check boxes and radio buttons (on/off), dates." } else { "" },
            "Snapshot" => " Set full_values=true for untruncated field values. Looking for something? find=\"word, word\" returns only those lines, far shorter than a full read.".to_string() + if cfg!(target_os = "macos") { " On a busy desktop the windows behind the front one show only their top and bottom; window_handle= or find= gets the rest." } else { "" },
            _ => String::new(),
        };
        if !add.is_empty() {
            if let Some(d) = t["description"].as_str() {
                t["description"] = Value::String(format!("{d}{add}"));
            }
        }
        if name == "Screenshot" {
            if let Some(d) = t["description"].as_str() {
                let more = if cfg!(target_os = "macos") { "Action results already name words that showed and vanished. action='replay' shows those moments as frames." } else { "Action results say when something showed and went. action='replay' shows those moments as frames; action='watch' with seconds keeps looking that long first." };
                t["description"] = Value::String(format!("{d} {more}"));
            }
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                let what = if cfg!(target_os = "macos") { "replay: frames of what happened in the window since your previous action" } else { "replay: frames of what happened on screen since your previous action. watch: look for seconds, then the same frames" };
                if cfg!(target_os = "macos") {
                    p.insert("action".into(), json!({"type": "string", "description": what}));
                    p.insert("pilot_marks".into(), json!({"type": "boolean", "description": "Also show Pilot's own pill, bubbles and countdown. They are left out by default so they never cover the app."}));
                }
                else { p.entry("action").or_insert_with(|| json!({"type": "string", "description": what})); }
                p.insert("overlay_ref".into(), json!({"type": "string", "description": "Optional PNG reference path for 2-pass Chamfer silhouette alignment score."}));
            }
        }
        if name == "Batch" {
            if let Some(d) = t["description"].as_str() {
                t["description"] = Value::String(format!("{d} action='annotate' draws on the owner's screen itself, over whatever is there, with no app and no file: freehand art, circles, arrows, boxes and labels. action='annotate_clear' erases it."));
            }
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                p.insert("action".into(), json!({"type": "string", "description": "annotate or annotate_clear to mark the screen instead of running steps"}));
                p.insert("shapes".into(), json!({"type": "array", "items": {"type": "object"}, "description": "For annotate. Each is {kind: draw|circle|rect|arrow|text|callout}. To mark a control, give target_ref (its name, or '#N' from the last Snapshot) instead of coordinates and the mark is placed on it. Otherwise use screen coordinates. draw takes strokes: [{d: SVG path data, color: '#rrggbb', width, fill}], drawn stroke by stroke in order. circle takes x, y, radius; rect takes x, y, w, h; arrow takes x, y, x2, y2; text and callout take x, y, label. Optional tag to erase it later. A callout or text with no x, y or target_ref goes where the owner is looking: use that to get their attention, with ttl_ms 0. size is small, medium, large or full. On a draw it scales the whole picture to that share of the owner's screen, centred where they look or at x, y, so draw it in any units; leave size out when marking something on screen. On words it sets how big they are; by default they grow with the screen, larger when pointing at nothing."}));
                p.insert("tag".into(), json!({"type": "string", "description": "With annotate_clear: erase only marks with this tag"}));
                p.insert("ttl_ms".into(), json!({"type": "integer", "description": "With annotate: how long marks stay, in ms (a shape's own ttl_ms wins). Default: as long as the call's words take to read, 5000 for bare shapes, 600000 for drawings. 0 keeps them up until annotate_clear or the owner presses Stop: use it when the owner has to read or act on a mark."}));
                p.insert("transaction_files".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Optional disk-persisted rollback guard (AF-11): snapshot these file paths + FNV-1a hashes before steps run and auto-restore byte-for-byte on batch error or failed verify_cmd."}));
                p.insert("verify_cmd".into(), json!({"type": "string", "description": "Optional post-batch verification command paired with transaction_files; non-zero exit triggers automatic byte-for-byte rollback."}));
            }
            if let Some(required) = t.pointer_mut("/inputSchema/required").and_then(|r| r.as_array_mut()) {
                required.retain(|r| r != "steps");
            }
        }
        if name == "Move" {
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                p.insert("curve".into(), json!({"type": "string", "description": "Optional SVG path (M/L/Q/C/Z) for 120 Hz sub-pixel Bezier drawing stroke."}));
                p.insert("pressure".into(), json!({"description": "Optional stylus pressure profile: 'taper', 'flat', 'press_release', float [0..1], or {kind,min,max}."}));
                p.insert("strokes".into(), json!({"type": "array", "items": {"type": "object"}, "description": "Optional multi-stroke batch [{curve, pressure, duration}] executed sequentially."}));
                p.insert("see_roi".into(), json!({"type": "boolean", "description": "Return tight stroke ROI bounding box and local visual delta summary."}));
            }
        }
        if name == "Snapshot" {
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                p.insert("full_values".into(), json!({"type": "boolean", "default": false, "description": "Show text field values in full and exactly (escaped) instead of cut at 200 characters."}));
                p.insert("find".into(), json!({"type": "string", "description": "Only the UI tree lines saying these words (commas between several), each under its window with what is inside it. Ignores diff."}));
            }
        }
        if cfg!(target_os = "macos") && matches!(name.as_str(), "Click" | "Type" | "Scroll" | "Batch") {
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                p.insert("see".into(), json!({"type": "boolean", "description": "Also return a small picture of where you acted, a few hundred tokens, instead of taking a Screenshot. Drawings return one unless false."}));
            }
        }
        // Explicit MCP tool annotations so clients do not default missing hints to destructiveHint/openWorldHint = true.
        match name.as_str() {
            "Browser" => {
                t["annotations"] = json!({"title": "Browser", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false});
            }
            "Batch" => {
                t["annotations"] = json!({"title": "Batch", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false});
            }
            "SiteMemory" => {
                t["annotations"] = json!({"title": "SiteMemory", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false});
            }
            "App" | "Notification" | "Move" => {
                if let Some(ann) = t.get_mut("annotations").and_then(|a| a.as_object_mut()) {
                    ann.insert("destructiveHint".into(), Value::Bool(false));
                }
            }
            "Look" => {
                if let Some(ann) = t.get_mut("annotations").and_then(|a| a.as_object_mut()) {
                    ann.insert("openWorldHint".into(), Value::Bool(false));
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureClass {
    DesktopUnavailable,
    Timeout,
    BrowserOffline,
    CdpDisconnected,
    PathNotFound,
    StaleLabelRef,
    NoEffectConfirmed,
    NoEffectAmbiguous,
    NoScrollableArea,
    BackgroundFieldUnreadable,
    ModalDialogIntercept,
    Unknown,
}

impl FailureClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DesktopUnavailable => "desktop_unavailable",
            Self::Timeout => "timeout",
            Self::BrowserOffline => "browser_offline",
            Self::CdpDisconnected => "cdp_disconnected",
            Self::PathNotFound => "path_not_found",
            Self::StaleLabelRef => "stale_label_ref",
            Self::NoEffectConfirmed => "no_effect_confirmed",
            Self::NoEffectAmbiguous => "no_effect_ambiguous",
            Self::NoScrollableArea => "no_scrollable_area",
            Self::BackgroundFieldUnreadable => "background_field_unreadable",
            Self::ModalDialogIntercept => "modal_dialog_intercept",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackChannel {
    SameRetryWithScope,
    SnapshotRescan,
    WindowDeltaVerify,
    BrowserCdp,
    ForegroundGui,
    KeyScrollOrDrag,
    FileSystemOrCli,
    WaitBackground,
    None,
}

impl FallbackChannel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SameRetryWithScope => "same_tool_scoped",
            Self::SnapshotRescan => "snapshot_rescan",
            Self::WindowDeltaVerify => "window_delta_verify",
            Self::BrowserCdp => "browser_cdp",
            Self::ForegroundGui => "foreground_gui",
            Self::KeyScrollOrDrag => "key_scroll_or_drag",
            Self::FileSystemOrCli => "filesystem_or_cli",
            Self::WaitBackground => "wait_background",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedErrorHint {
    pub failure_class: FailureClass,
    pub retryable: bool,
    pub effect_ambiguous: bool,
    pub suggested_channel: FallbackChannel,
    pub next_action: &'static str,
}

impl TypedErrorHint {
    pub fn to_compact_json(&self) -> String {
        format!(
            "{{\"failure_class\":\"{}\",\"retryable\":{},\"effect_ambiguous\":{},\"suggested_channel\":\"{}\",\"next_action\":\"{}\"}}",
            self.failure_class.as_str(),
            self.retryable,
            self.effect_ambiguous,
            self.suggested_channel.as_str(),
            self.next_action.replace('"', "\\\"")
        )
    }
}

/// Structured error classifier + hybrid channel advisor (`AF-01`).
pub fn classify_tool_error(tool: &str, err: &str, window_delta_changed: bool) -> Option<TypedErrorHint> {
    let e = err.to_ascii_lowercase();

    if e.contains("[desktop_unavailable]") || e.contains("no input queued") {
        return Some(TypedErrorHint {
            failure_class: FailureClass::DesktopUnavailable,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::WaitBackground,
            next_action: "Continue background CDP/CLI work; inspect desktop after unlock. Never replay unconfirmed input.",
        });
    }

    if e.contains("dedicated browser is offline") || (tool == "Browser" && e.contains("offline on 127.0.0.1")) {
        return Some(TypedErrorHint {
            failure_class: FailureClass::BrowserOffline,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::BrowserCdp,
            next_action: "Call Browser(action='launch_signed_in') once before retrying Browser actions.",
        });
    }

    if e.contains("cdp") || e.contains("remote debugging") || e.contains("no browser tabs") {
        return Some(TypedErrorHint {
            failure_class: FailureClass::CdpDisconnected,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::BrowserCdp,
            next_action: "Call Browser(action='configure_autonomy') or Browser(action='tabs').",
        });
    }

    if e.contains("no scrollable area") || e.contains("no observed scroll") {
        return Some(TypedErrorHint {
            failure_class: FailureClass::NoScrollableArea,
            retryable: false,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::KeyScrollOrDrag,
            next_action: "Stop repeating Scroll at this point; send PageDown/Space, target a scroll container from Snapshot, or use Browser(action='click') which auto-scrolls.",
        });
    }

    if e.contains("background field unreadable") || e.contains("exact background field readback failed") {
        return Some(TypedErrorHint {
            failure_class: FailureClass::BackgroundFieldUnreadable,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::BrowserCdp,
            next_action: "Use Browser(action='fill'/'form_fill') for web inputs or retry Type with background=false after focusing the field.",
        });
    }

    if e.contains("go to folder") || e.contains("save panel") || (e.contains("sheet") && e.contains("file format")) {
        return Some(TypedErrorHint {
            failure_class: FailureClass::ModalDialogIntercept,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::FileSystemOrCli,
            next_action: "Write or move the file directly via FileSystem/PowerShell, or refresh Snapshot scoped to the modal sheet before clicking.",
        });
    }

    if e.contains("shifted id") || e.contains("stale") || (e.contains("label") && matches!(tool, "Click" | "Type" | "Move" | "Scroll")) {
        return Some(TypedErrorHint {
            failure_class: FailureClass::StaleLabelRef,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::SnapshotRescan,
            next_action: "Refresh Snapshot(diff=auto) or target by anchor role+name; avoid parallel mutating calls on volatile label IDs.",
        });
    }

    if e.contains("[failed: no_effect]") || e.contains("no change in target window") {
        if window_delta_changed {
            return Some(TypedErrorHint {
                failure_class: FailureClass::NoEffectAmbiguous,
                retryable: false,
                effect_ambiguous: true,
                suggested_channel: FallbackChannel::WindowDeltaVerify,
                next_action: "Pixels changed elsewhere in the target window; inspect Snapshot(diff=auto) before replaying so you do not double-click.",
            });
        }
        let is_web = e.contains("webarea") || e.contains("chrome") || e.contains("safari");
        return Some(TypedErrorHint {
            failure_class: FailureClass::NoEffectConfirmed,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: if is_web {
                FallbackChannel::BrowserCdp
            } else {
                FallbackChannel::SnapshotRescan
            },
            next_action: if is_web {
                "Do not replay blindly; switch to Browser(action='click'/'form_fill') via CDP or re-resolve target with Snapshot."
            } else {
                "Do not replay blindly; check obscuring window/modal with Snapshot(diff=auto) and switch channel if native AX ignores input."
            },
        });
    }

    if e.contains("timed out") || e.contains("timeout") {
        return Some(TypedErrorHint {
            failure_class: FailureClass::Timeout,
            retryable: true,
            effect_ambiguous: true,
            suggested_channel: FallbackChannel::SameRetryWithScope,
            next_action: match tool {
                "PowerShell" => "Retry with a larger timeout, or pass background=true and poll action='status'.",
                "Browser" => "Run Browser(action='smart_wait') or Browser(action='tabs') to verify tab responsiveness.",
                _ => "Retry with a larger timeout or narrower scope; check target health before replaying mutations.",
            },
        });
    }

    if tool == "FileSystem"
        && (e.contains("no such file") || e.contains("cannot find the path") || e.contains("not found"))
    {
        return Some(TypedErrorHint {
            failure_class: FailureClass::PathNotFound,
            retryable: true,
            effect_ambiguous: false,
            suggested_channel: FallbackChannel::FileSystemOrCli,
            next_action: "Use FileSystem(mode='list') or FileSystem(mode='search') on the parent directory.",
        });
    }

    None
}

fn next_best_action_hint(tool: &str, err: &str) -> Option<&'static str> {
    classify_tool_error(tool, err, err.contains("[window_delta_ambiguous]")).map(|h| h.next_action)
}

#[cfg(test)]
mod typed_error_hint_tests {
    use super::*;

    #[test]
    fn real_corpus_ten_of_ten_coverage_and_zero_unknown_false_positives() {
        let cases: &[(&str, &str, bool, FailureClass)] = &[
            ("Click", "[FAILED: no_effect] no change in target window, focus, control or pixels. WebArea of Google Chrome.", false, FailureClass::NoEffectConfirmed),
            ("Browser", "Dedicated browser is offline on 127.0.0.1:9223.", false, FailureClass::BrowserOffline),
            ("Scroll", "no scrollable area here Now: same elements after 425 ms.", false, FailureClass::NoScrollableArea),
            ("Scroll", "no scrollable area here Now: same elements after 511 ms.", false, FailureClass::NoScrollableArea),
            ("Scroll", "no scrollable area here", false, FailureClass::NoScrollableArea),
            ("Scroll", "no scrollable area here Now: same elements after 473 ms.", false, FailureClass::NoScrollableArea),
            ("Click", "[FAILED: no_effect] Calculator button clicks report no_effect while display changed", true, FailureClass::NoEffectAmbiguous),
            ("Type", "background field unreadable; no typing attempted", false, FailureClass::BackgroundFieldUnreadable),
            ("Type", "Parallel Type/Click calls used shifted ids across fields", false, FailureClass::StaleLabelRef),
            ("Shortcut", "Save panel Go to Folder sheet stayed open and Close hit File Format popup", false, FailureClass::ModalDialogIntercept),
        ];
        for (tool, err, delta, expected) in cases {
            let hint = classify_tool_error(tool, err, *delta).expect("expected typed hint");
            assert_eq!(hint.failure_class, *expected);
            assert!(hint.to_compact_json().contains(expected.as_str()));
        }
        for (tool, err) in [
            ("Click", "unexpected internal mutex poison"),
            ("PowerShell", "exit status 1: syntax error near token"),
            ("App", "permission denied by policy"),
            ("Move", "invalid coordinate NaN"),
            ("Snapshot", "display disconnected mid-capture"),
        ] {
            assert_eq!(classify_tool_error(tool, err, false), None);
        }
    }
}

#[cfg(all(test,target_os="macos"))]
mod scope_tests {
    use super::*;

    #[test]
    fn background_control_never_arms_a_display_capture(){
        for tool in ["Click","Shortcut","Scroll","Move","Type","MultiEdit","MultiSelect"] {
            assert!(!needs_live_frames(tool,&json!({"background":true,"window_handle":17})));
            assert!(!needs_live_frames(tool,&json!({"background":true})));
            assert!(needs_live_frames(tool,&json!({})));
        }
        assert!(!needs_live_frames("Click",&json!({"window_handle":17,"label":3})));
        assert!(!needs_live_frames("Snapshot",&json!({"window_handle":17,"use_vision":false})));
    }
}

#[cfg(test)]
mod fs_turbo_tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("wmcp_fs_test_{tag}_{}_{}", std::process::id(), nanos));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_offset_limit_edge_cases_and_crlf() {
        let dir = temp_dir("read_edges");
        let file = dir.join("sample.txt");
        std::fs::write(&file, "line1\r\nline2\r\nline3\nline4\nline5").unwrap();

        // Middle slice stops early without reading rest of file
        let mid = filesystem(&json!({
            "mode": "read",
            "path": file.to_string_lossy(),
            "offset": 2,
            "limit": 2
        }))
        .unwrap();
        assert!(mid.contains("(lines 2-3, more available)"), "got: {mid}");
        assert!(mid.ends_with("\nline2\nline3"), "got: {mid}");

        // Tail slice reaches EOF and reports exact total
        let tail = filesystem(&json!({
            "mode": "read",
            "path": file.to_string_lossy(),
            "offset": 4,
            "limit": 10
        }))
        .unwrap();
        assert!(tail.contains("(lines 4-5 of 5)"), "got: {tail}");
        assert!(tail.ends_with("\nline4\nline5"), "got: {tail}");

        // Offset past EOF returns empty body and accurate total
        let past = filesystem(&json!({
            "mode": "read",
            "path": file.to_string_lossy(),
            "offset": 20,
            "limit": 5
        }))
        .unwrap();
        assert!(past.contains("(lines 20-5 of 5)"), "got: {past}");
        assert!(past.ends_with(")\n"), "got: {past}");

        // Full read without offset/limit
        let full = filesystem(&json!({
            "mode": "read",
            "path": file.to_string_lossy()
        }))
        .unwrap();
        assert!(full.ends_with("\nline1\nline2\nline3\nline4\nline5"), "got: {full}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_large_file_buffered_offset_limit() {
        let dir = temp_dir("read_large");
        let file = dir.join("big.log");
        {
            let f = std::fs::File::create(&file).unwrap();
            let mut w = std::io::BufWriter::with_capacity(64 * 1024, f);
            for i in 1..=150_000u32 {
                writeln!(w, "entry-{i:06} payload-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx").unwrap();
            }
            w.flush().unwrap();
        }

        // Reading near the start should stop immediately without scanning the whole file
        let head = filesystem(&json!({
            "mode": "read",
            "path": file.to_string_lossy(),
            "offset": 10,
            "limit": 3
        }))
        .unwrap();
        assert!(head.contains("(lines 10-12, more available)"), "got: {head}");
        assert!(head.contains("entry-000010"));
        assert!(head.contains("entry-000012"));
        assert!(!head.contains("entry-000013"));

        // Reading deep offset should skip via raw buffer scan and return exact lines
        let deep = filesystem(&json!({
            "mode": "read",
            "path": file.to_string_lossy(),
            "offset": 100_000,
            "limit": 2
        }))
        .unwrap();
        assert!(deep.contains("(lines 100000-100001, more available)"), "got: {deep}");
        assert!(deep.contains("entry-100000"));
        assert!(deep.contains("entry-100001"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_prunes_heavy_dirs_unless_explicitly_targeted() {
        let dir = temp_dir("search_prune");
        for rel in [
            "src/main.rs",
            "src/sub/lib.rs",
            "tests/basic.rs",
            "target/debug/generated.rs",
            "node_modules/pkg/index.rs",
            ".git/hooks/pre.rs",
        ] {
            let full = dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, "// stub\n").unwrap();
        }

        // Default search prunes target, node_modules, .git
        let res = filesystem(&json!({
            "mode": "search",
            "path": dir.to_string_lossy(),
            "pattern": "*.rs"
        }))
        .unwrap();
        assert!(res.contains("Found 3 matches"), "got: {res}");
        assert!(res.contains("main.rs"));
        assert!(res.contains("lib.rs"));
        assert!(res.contains("basic.rs"));
        assert!(!res.contains("generated.rs"));
        assert!(!res.contains("node_modules"));
        assert!(!res.contains(".git"));

        // Path glob works with pre-compiled matcher
        let path_glob = filesystem(&json!({
            "mode": "search",
            "path": dir.to_string_lossy(),
            "pattern": "src/**/*.rs"
        }))
        .unwrap();
        assert!(path_glob.contains("Found 2 matches"), "got: {path_glob}");
        assert!(path_glob.contains("main.rs"));
        assert!(path_glob.contains("lib.rs"));

        // Explicitly targeting target/ via path works
        let target_path = filesystem(&json!({
            "mode": "search",
            "path": dir.join("target").to_string_lossy(),
            "pattern": "*.rs"
        }))
        .unwrap();
        assert!(target_path.contains("Found 1 matches"), "got: {target_path}");
        assert!(target_path.contains("generated.rs"));

        // Explicitly targeting target/ via pattern works
        let target_pat = filesystem(&json!({
            "mode": "search",
            "path": dir.to_string_lossy(),
            "pattern": "target/**/*.rs"
        }))
        .unwrap();
        assert!(target_pat.contains("Found 1 matches"), "got: {target_pat}");
        assert!(target_pat.contains("generated.rs"));

        // Explicitly targeting .git via pattern works
        let git_pat = filesystem(&json!({
            "mode": "search",
            "path": dir.to_string_lossy(),
            "pattern": ".git/hooks/*.rs"
        }))
        .unwrap();
        assert!(git_pat.contains("Found 1 matches"), "got: {git_pat}");
        assert!(git_pat.contains("pre.rs"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_recursive_prunes_heavy_dirs_and_matches_glob() {
        let dir = temp_dir("list_prune");
        for rel in [
            "src/a.rs",
            "src/b.txt",
            "docs/c.rs",
            "target/debug/skip.rs",
            "node_modules/pkg/skip2.rs",
        ] {
            let full = dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, "x").unwrap();
        }

        let res = filesystem(&json!({
            "mode": "list",
            "path": dir.to_string_lossy(),
            "recursive": true,
            "pattern": "*.rs"
        }))
        .unwrap();
        assert!(res.contains("(2 items)"), "got: {res}");
        assert!(res.contains("a.rs"));
        assert!(res.contains("c.rs"));
        assert!(!res.contains("skip.rs"));
        assert!(!res.contains("skip2.rs"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}


#[cfg(test)]
mod w19_file_trash_tests {
    use super::*;

    #[test]
    fn test_w19_file_trash_zero_retention_and_purge() {
        let base = std::env::temp_dir().join(format!("wmcp-w19-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // 1. Under zero_retention=true, delete bypasses trash staging completely
        let f1 = base.join("secret.txt");
        std::fs::write(&f1, "top-secret").unwrap();
        let staged1 = delete_file_with_trash_opts(&f1, &base, true).unwrap();
        assert!(!staged1, "zero_retention must skip trash staging");
        assert!(!f1.exists());
        assert!(!file_trash_dir(&base).exists());

        // 2. Under zero_retention=false, delete stages in <cfg_dir>/trash and purge empties it
        let f2 = base.join("normal.txt");
        std::fs::write(&f2, "hello").unwrap();
        let staged2 = delete_file_with_trash_opts(&f2, &base, false).unwrap();
        assert!(staged2, "non-zero-retention should stage in private trash dir");
        assert!(!f2.exists());
        let purged = purge_file_trash(&base);
        assert_eq!(purged, 1, "purge_file_trash must remove staged trash file");
        let _ = std::fs::remove_dir_all(&base);
    }


    #[test]
    fn test_w23_same_ms_file_trash_deletes_use_distinct_seq_names() {
        let root = std::env::temp_dir().join(format!("wmcp_w23_trash_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let trash = root.join("trash");
        std::fs::create_dir_all(&root).unwrap();
        let f1 = root.join("dup.txt");
        std::fs::write(&f1, b"first").unwrap();
        assert!(delete_file_with_trash_opts(&f1, &trash, false).unwrap());
        std::fs::write(&f1, b"second").unwrap();
        assert!(delete_file_with_trash_opts(&f1, &trash, false).unwrap());

        let count = std::fs::read_dir(file_trash_dir(&trash)).unwrap().count();
        assert_eq!(count, 2, "two same-ms deletes of identical filename must produce 2 distinct staged files");
        let _ = std::fs::remove_dir_all(&root);
    }

}

#[cfg(test)]
mod w27_delta_roi_tests {
    use super::*;

    #[test]
    fn test_w27_should_apply_delta_roi_precedence() {
        assert!(should_apply_delta_roi("Screenshot", &json!({"delta_roi": true})));
        assert!(!should_apply_delta_roi("Screenshot", &json!({"delta_roi": true, "action": "stream_diff"})));
        assert!(!should_apply_delta_roi("Screenshot", &json!({"delta_roi": true, "region": [0, 0, 100, 100]})));
        assert!(should_apply_delta_roi("Look", &json!({"delta_roi": true, "question": "what changed?"})));
        assert!(!should_apply_delta_roi("Look", &json!({"delta_roi": true, "file": "/tmp/a.png"})));
        assert!(!should_apply_delta_roi("Look", &json!({"delta_roi": true, "url": "https://example.com/a.png"})));
        assert!(!should_apply_delta_roi("Look", &json!({"delta_roi": true, "window": "Safari"})));
        assert!(!should_apply_delta_roi("Click", &json!({"delta_roi": true})));
    }
    #[test]
    fn test_w35_01_guardrail_enforced_step_cookies_clipboard_registry_process() {
        assert!(is_guardrail_enforced_step("Browser", &json!({"action": "cookies_list"})));
        assert!(!is_guardrail_enforced_step("Browser", &json!({"action": "read"})));
        assert!(is_guardrail_enforced_step("Clipboard", &json!({"mode": "set", "text": "hi"})));
        assert!(!is_guardrail_enforced_step("Clipboard", &json!({"mode": "get"})));
        assert!(is_guardrail_enforced_step("Registry", &json!({"mode": "write"})));
        assert!(is_guardrail_enforced_step("Registry", &json!({"mode": "delete"})));
        assert!(!is_guardrail_enforced_step("Registry", &json!({"mode": "read"})));
        assert!(is_guardrail_enforced_step("Process", &json!({"mode": "kill", "pid": 123})));
        assert!(!is_guardrail_enforced_step("Process", &json!({"mode": "list"})));
        assert!(!is_guardrail_enforced_step("FileSystem", &json!({"mode": "info", "path": "/tmp"})));
    }

}

/// A plain look from an agent: when it saw this screen moments ago, send only
/// what changed. Asking for a window, a find, a page, exact values or
/// `diff=false` gets what was asked for. Pilot's own reads never come through here.
pub(crate) fn plain_look(name: &str, args: &mut Value) {
    let given = |key: &str| args.get(key).is_some_and(|v| !v.is_null());
    let set = |key: &str| args[key] == true || args[key] == "true";
    if name == "Snapshot"
        && args.is_object()
        && !["diff", "find", "window_handle", "display"].iter().any(|k| given(k))
        && !set("full_values")
        && !set("use_dom")
    {
        args["diff"] = json!("auto");
    }
}

#[cfg(test)]
mod plain_look_tests {
    use super::*;

    #[test]
    fn only_an_unqualified_look_is_shortened() {
        for plain in [json!({}), json!({"use_vision": false, "diff": null, "use_dom": false})] {
            let mut args = plain;
            plain_look("Snapshot", &mut args);
            assert_eq!(args["diff"], "auto");
        }
        for asked in [
            json!({"diff": false}),
            json!({"find": "Save"}),
            json!({"window_handle": 12}),
            json!({"full_values": true}),
            json!({"use_dom": "true"}),
            json!({"display": [0]}),
        ] {
            let mut args = asked.clone();
            plain_look("Snapshot", &mut args);
            assert_eq!(args, asked);
        }
        let mut other = json!({});
        plain_look("Screenshot", &mut other);
        assert_eq!(other, json!({}));
    }

    #[test]
    fn what_changed_is_sent_only_when_it_loses_nothing() {
        let window = |extra: &str| {
            let mut s = String::from("Focused window: Order form\n");
            for i in 0..30 {
                s.push_str(&format!("[id:{i}] text field \"Row {i}\"\n"));
            }
            s + extra
        };
        let seen = crate::agent::SnapshotDiffState::new();
        let first = window("button \"Send\"");
        assert_eq!(seen.since_last_look(&first), first);
        assert!(seen.since_last_look(&first).contains("Nothing has changed"));
        // A read Pilot makes for itself does not move what the agent has seen.
        seen.update_and_diff("some other window", false);
        let next = window("button \"Sent\"");
        let told = seen.since_last_look(&next);
        assert!(told.contains("+ button \"Sent\"") && told.contains("- button \"Send\""), "{told}");
        assert!(told.len() * 2 <= next.len());
        // The same lines in another order are listed again, not called unchanged.
        let mut lines: Vec<&str> = next.lines().collect();
        lines.swap(1, 2);
        let moved = lines.join("\n");
        assert_eq!(seen.since_last_look(&moved), moved);
        // A different screen is listed whole.
        let other = "Focused window: Mail\nbutton \"Reply\"\n".to_string();
        assert_eq!(seen.since_last_look(&other), other);
    }
}
