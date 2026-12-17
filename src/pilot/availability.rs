//! Decide where an action may run before reserving a target. A sleeping
//! machine runs no code. The lid is information, not a proxy for login state.
use crate::tools::{Out, R};
use serde_json::{json, Value};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Console {
    Ready,
    Locked,
    Inactive,
    Unknown,
}
impl Console {
    fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Locked => "locked",
            Self::Inactive => "inactive",
            Self::Unknown => "unknown",
        }
    }
    fn policy(self) -> R<()> {
        match self {
            Self::Ready => Ok(()),
            other => Err(format!("[DESKTOP_UNAVAILABLE] Desktop {}. No input queued. Use background tools or WaitFor(condition=pilot_desktop), then inspect the target again.", other.name())),
        }
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn pilot_console_state() -> i32;
    fn pilot_lid_state() -> i32;
}

pub fn current() -> Console {
    #[cfg(target_os = "macos")]
    match unsafe { pilot_console_state() } {
        1 => Console::Ready,
        2 => Console::Locked,
        3 => Console::Inactive,
        _ => Console::Unknown,
    }
    #[cfg(not(target_os = "macos"))]
    {
        Console::Unknown
    }
}

fn lid() -> Option<bool> {
    #[cfg(target_os = "macos")]
    match unsafe { pilot_lid_state() } {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn status(state: Console) -> Value {
    let known = cfg!(target_os = "macos");
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut response = json!({
        "os":std::env::consts::OS,"awake":true,"lid_closed":lid(),
        "console":state.name(),"desktop":known.then_some(state==Console::Ready),
        "background":["files","local_compute","dedicated_browser"],
        "browser_port":9223, "input_queued":false,
    });
    #[cfg(target_os = "macos")]
    {
        response["accessibility"] = json!(crate::mac::ax::trusted());
        response["capture_permission"] =
            json!(unsafe { crate::mac::ffi::CGPreflightScreenCaptureAccess() });
        response["screen_access"] = json!(crate::mac::ffi::screen_access().name());
    }
    response
}

pub fn owns_condition(a: &Value) -> bool {
    matches!(
        a["condition"].as_str(),
        Some("pilot_status" | "pilot_desktop")
    )
}

/// Do not replay intent after wake. The caller receives current evidence
/// and must select its target again. Stop and changes of direction win.
pub async fn wait(st: &crate::AppState, a: &Value) -> R<Out> {
    if a["condition"] == "pilot_status" {
        return Ok(Out::Json(status(current())));
    }
    if !cfg!(target_os = "macos") {
        return Err("Desktop availability is unknown on this OS".into());
    }
    let guard = crate::interrupt::global();
    let steering = st.control.current_steer_gen();
    let seconds = a["timeout"].as_f64().unwrap_or(10.).clamp(0., 300.);
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        guard.check()?;
        if st.control.state() != crate::control::RunState::Running {
            return Err("Desktop wait stopped".into());
        }
        let state = current();
        if state == Console::Ready {
            return Ok(Out::Json(status(state)));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "Timed out. Desktop {}. No input queued.",
                state.name()
            ));
        }
        tokio::select! {
            biased;
            err=guard.cancelled()=>return Err(err),
            _=st.control.wait_for_steer_since(steering)=>return Err("[STEER_INTERRUPT] Desktop wait cancelled".into()),
            _=tokio::time::sleep_until(deadline)=>return Err(format!("Timed out. Desktop {}. No input queued.",state.name())),
            _=tokio::time::sleep(Duration::from_millis(150))=>{}
        }
    }
}

// Remote steps are decided by their own machine, even when this hub is locked.
// A mixed local batch is held before the first change. Check again per step.
#[cfg(any(target_os = "macos", test))]
fn needs_desktop(tool: &str, a: &Value, remote: &impl Fn(&str) -> bool) -> bool {
    match tool {
        "Click" | "Type" | "App" | "Snapshot" | "Screenshot" | "Scroll" | "Move" | "Shortcut"
        | "Clipboard" | "MultiEdit" | "MultiSelect" | "Notification" | "Scrape" => true,
        "WaitFor" => {
            !owns_condition(a)
                && !super::inbox::owns_condition(a)
                && a["condition"] != "pilot_report"
        }
        "Look" => {
            let external = ["file", "url"]
                .iter()
                .any(|k| a[*k].as_str().is_some_and(|v| !v.trim().is_empty()));
            !external || a["action"].is_string()
        }
        "Browser" => matches!(
            a["action"]
                .as_str()
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref(),
            Some("launch_signed_in" | "enable_signed_in_cdp" | "activate" | "focus" | "switch_tab")
        ),
        "Batch" => {
            if a["rewind_last"] == true
                || a["action"]
                    .as_str()
                    .is_some_and(|s| !matches!(s, "save_macro" | "list_macros"))
            {
                return true;
            }
            a["steps"].as_array().is_some_and(|steps| {
                steps.iter().any(|s| {
                    let args = &s["args"];
                    if s.get("computer")
                        .or_else(|| args.get("computer"))
                        .and_then(Value::as_str)
                        .is_some_and(remote)
                    {
                        return false;
                    }
                    needs_desktop(s["tool"].as_str().unwrap_or(""), args, remote)
                })
            })
        }
        _ => false,
    }
}

#[cfg(target_os = "macos")]
pub fn check_tool(st: &crate::AppState, name: &str, a: &Value) -> R<()> {
    let remote = |comp: &str| {
        !comp.trim().is_empty()
            && st
                .hub
                .as_ref()
                .is_some_and(|h| matches!(h.resolve(Some(comp)), Ok(crate::hub::Target::Remote(_))))
    };
    if needs_desktop(name, a, &remote) {
        require_desktop()
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub fn require_desktop() -> R<()> {
    current().policy()
}

#[cfg(target_os = "macos")]
static DESKTOP_EPOCH: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "macos")]
pub fn epoch() -> u64 {
    DESKTOP_EPOCH.load(Ordering::Acquire)
}

/// The monitor only observes while this engine is running. Clearing ephemeral
/// UI handles must not delete user files, jobs or saved drafts.
#[cfg(target_os = "macos")]
pub fn monitor(st: &std::sync::Arc<crate::AppState>) {
    let weak = std::sync::Arc::downgrade(st);
    tokio::spawn(async move {
        let mut previous = None;
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let Some(st) = weak.upgrade() else { return };
            let now = current();
            if previous == Some(now) {
                continue;
            }
            previous = Some(now);
            DESKTOP_EPOCH.fetch_add(1, Ordering::AcqRel);
            crate::mac::ffi::wake_capture();
            if now != Console::Ready {
                crate::client::invalidate_desktop();
                st.worker.forget_desktop();
                st.snap_diff.clear();
                crate::mac::look::clear_ocr_cache();
                crate::mac::look::clear_micro_ocr_cache();
                crate::ax_diff::global_ax_diff_cache().clear();
                crate::vision_ring::global_ring().clear_and_zeroize();
            }
            super::emit(
                json!({"phase":"availability","console":now.name(),"desktop":now==Console::Ready}),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lock_keeps_headless_work_and_rejects_mixed_batch() {
        let file = json!({"tool":"FileSystem","args":{"mode":"read"}});
        let browser = json!({"tool":"Browser","args":{"action":"form_inspect","port":9223}});
        let ui = json!({"tool":"Click","args":{"background":true}});
        let remote = |name: &str| name == "other";
        let mut batch = json!({"steps":[file,browser]});
        assert!(!needs_desktop("Batch", &batch, &remote));
        batch["steps"].as_array_mut().unwrap().push(ui);
        assert!(needs_desktop("Batch", &batch, &remote));
        batch["steps"][2]["computer"] = json!("other");
        assert!(!needs_desktop("Batch", &batch, &remote));
        batch["steps"][2]["computer"] = json!("unknown");
        assert!(needs_desktop("Batch", &batch, &remote));
        assert!(needs_desktop("Look", &json!({"window":"Parts"}), &remote));
        assert!(!needs_desktop(
            "Look",
            &json!({"file":"document.png"}),
            &remote
        ));
        assert!(needs_desktop(
            "Look",
            &json!({"file":"a","action":"record_start"}),
            &remote
        ));
        assert!(!needs_desktop(
            "WaitFor",
            &json!({"condition":"pilot_stream"}),
            &remote
        ));
        assert!(needs_desktop(
            "Browser",
            &json!({"action":"launch_signed_in"}),
            &remote
        ));
        for state in [Console::Locked, Console::Inactive, Console::Unknown] {
            assert!(state.policy().is_err());
        }
        assert!(Console::Ready.policy().is_ok());
    }
}
