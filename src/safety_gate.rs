//! Pre-Action Sensitive-Step Confirmation Gate (`SafetyGate`) — Wave 11 [W11-02] & Wave 13 [W13-02].
//!
//! Classifies high-risk/irreversible UI clicks, browser actions, and shell commands before execution.
//! When enabled (`[safety] confirm_destructive = true` in `config.toml` or toggled live in `/ui`),
//! serializes concurrent requests in a FIFO `VecDeque` (`Condvar` + `tokio::sync::Notify`, zero
//! busy-sleep) so requests never clobber each other or wipe live amber pills.
//!
//! Single-`Esc` or voice `"cancel"`/`"skip"` invokes `cancel_active_only()`, cancelling ONLY the
//! head gate in `< 1 ms` without triggering `AbortFlag` / killing the session.
//! Off by default (`confirm_destructive = false`) so automated non-destructive flows never stall.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct SafetyGateOverlayInfo {
    pub id: u64,
    pub action_kind: String,
    pub label: String,
    pub reason: String,
    pub timeout_ms: u64,
    pub remaining_ms: u64,
    pub created_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateDecision {
    Pending,
    Approved,
    Cancelled,
}

struct PendingState {
    info: SafetyGateOverlayInfo,
    decision: GateDecision,
    started: Option<Instant>,
}

pub struct SafetyGate {
    enabled: AtomicBool,
    timeout_ms: AtomicU64,
    default_proceed: AtomicBool,
    next_id: AtomicU64,
    queue: Mutex<VecDeque<PendingState>>,
    cv: Condvar,
    notify: tokio::sync::Notify,
    prompts_shown: AtomicU64,
    approved: AtomicU64,
    cancelled: AtomicU64,
    timed_out: AtomicU64,
    bypassed_disabled: AtomicU64,
    queue_peak: AtomicU64,
}

static GLOBAL_GATE: OnceLock<SafetyGate> = OnceLock::new();

pub fn global_gate() -> &'static SafetyGate {
    GLOBAL_GATE.get_or_init(SafetyGate::new)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl SafetyGate {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            timeout_ms: AtomicU64::new(3500),
            default_proceed: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            notify: tokio::sync::Notify::new(),
            prompts_shown: AtomicU64::new(0),
            approved: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            timed_out: AtomicU64::new(0),
            bypassed_disabled: AtomicU64::new(0),
            queue_peak: AtomicU64::new(0),
        }
    }

    /// Loads `[safety]` configuration from `config.toml` at startup.
    pub fn configure_from_toml(&self, raw: &toml::Value) {
        if let Some(tbl) = raw.get("safety").and_then(|v| v.as_table()) {
            if let Some(en) = tbl.get("confirm_destructive").and_then(|v| v.as_bool()) {
                self.enabled.store(en, Ordering::Release);
            }
            if let Some(ms) = tbl.get("confirm_timeout_ms").and_then(|v| v.as_integer()) {
                self.timeout_ms.store(ms.clamp(250, 30_000) as u64, Ordering::Release);
            }
            if let Some(mode) = tbl.get("default_on_timeout").and_then(|v| v.as_str()) {
                self.set_default_on_timeout(mode);
            }
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, en: bool) -> bool {
        self.enabled.store(en, Ordering::Release);
        en
    }

    pub fn toggle(&self) -> bool {
        let prev = self.enabled.fetch_xor(true, Ordering::AcqRel);
        !prev
    }

    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms.load(Ordering::Acquire)
    }

    pub fn set_timeout_ms(&self, ms: u64) {
        self.timeout_ms.store(ms.clamp(50, 30_000), Ordering::Release);
    }

    pub fn default_on_timeout(&self) -> &'static str {
        if self.default_proceed.load(Ordering::Acquire) {
            "proceed"
        } else {
            "cancel"
        }
    }

    pub fn set_default_on_timeout(&self, mode: &str) {
        let proceed = mode.trim().eq_ignore_ascii_case("proceed");
        self.default_proceed.store(proceed, Ordering::Release);
    }

    pub fn queue_len(&self) -> usize {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn has_pending(&self) -> bool {
        !self.queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn pending(&self) -> Option<SafetyGateOverlayInfo> {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.front().map(|p| {
            let mut info = p.info.clone();
            let elapsed = p.started.map(|s| s.elapsed().as_millis() as u64).unwrap_or(0);
            info.remaining_ms = info.timeout_ms.saturating_sub(elapsed);
            info
        })
    }

    fn wake_all(&self) {
        self.cv.notify_all();
        self.notify.notify_waiters();
    }

    /// Approves the active pending gate (matching `id` if provided, else head). Returns true if resolved.
    pub fn approve(&self, id: Option<u64>) -> bool {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let target = match id {
            Some(want) => q.iter_mut().find(|p| p.info.id == want),
            None => q.front_mut(),
        };
        if let Some(p) = target {
            if p.decision == GateDecision::Pending {
                p.decision = GateDecision::Approved;
                drop(q);
                self.wake_all();
                return true;
            }
        }
        false
    }

    /// Cancels a pending gate (matching `id` if provided, else head). Returns true if resolved.
    pub fn cancel(&self, id: Option<u64>) -> bool {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let target = match id {
            Some(want) => q.iter_mut().find(|p| p.info.id == want),
            None => q.front_mut(),
        };
        if let Some(p) = target {
            if p.decision == GateDecision::Pending {
                p.decision = GateDecision::Cancelled;
                drop(q);
                self.wake_all();
                return true;
            }
        }
        false
    }

    /// Wave 13 [W13-02]: Cancels ONLY the active head SafetyGate without setting `AbortFlag`.
    /// Triggered by single-Esc or voice `"cancel"`/`"skip"` while a SafetyGate prompt is live.
    pub fn cancel_active_only(&self) -> bool {
        self.cancel(None)
    }

    fn enqueue(&self, action_kind: &str, label: &str, reason: &str) -> (u64, u64, SafetyGateOverlayInfo) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let timeout_ms = self.timeout_ms();
        let info = SafetyGateOverlayInfo {
            id,
            action_kind: action_kind.to_string(),
            label: label.to_string(),
            reason: reason.to_string(),
            timeout_ms,
            remaining_ms: timeout_ms,
            created_at_ms: now_epoch_ms(),
        };
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(PendingState {
            info: info.clone(),
            decision: GateDecision::Pending,
            started: None,
        });
        let len = q.len() as u64;
        self.queue_peak.fetch_max(len, Ordering::Relaxed);
        (id, timeout_ms, info)
    }

    fn finish_and_cleanup<F>(&self, id: u64, on_overlay: &F)
    where
        F: Fn(Option<SafetyGateOverlayInfo>),
    {
        let should_clear_overlay = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let was_head = q.front().map(|p| p.info.id == id).unwrap_or(false);
            if let Some(pos) = q.iter().position(|p| p.info.id == id) {
                q.remove(pos);
            }
            // Only clear the overlay pill if we were head AND no queued request is waiting next.
            was_head && q.is_empty()
        };
        if should_clear_overlay {
            on_overlay(None);
        }
        self.wake_all();
    }

    /// Blocking gate check (used from macOS/Windows/Linux worker thread `Click`).
    /// Serializes concurrent callers in FIFO order via `Condvar::wait_timeout` (zero busy-sleep).
    pub fn check_blocking<F>(
        &self,
        action_kind: &str,
        label: &str,
        reason: &str,
        abort_flag: &crate::interrupt::AbortFlag,
        on_overlay: F,
    ) -> Result<(), String>
    where
        F: Fn(Option<SafetyGateOverlayInfo>),
    {
        if !self.is_enabled() {
            self.bypassed_disabled.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let (id, timeout_ms, mut info) = self.enqueue(action_kind, label, reason);
        let mut promoted = false;
        let mut deadline: Option<Instant> = None;

        let outcome = loop {
            if abort_flag.is_aborted() {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                break Err(format!(
                    "[SAFETY GATE CANCELLED] Aborted {action_kind} '{label}' ({reason}) via Esc/voice interrupt."
                ));
            }

            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let is_head = q.front().map(|p| p.info.id == id).unwrap_or(false);
            let dec = q
                .iter()
                .find(|p| p.info.id == id)
                .map(|p| p.decision)
                .unwrap_or(GateDecision::Cancelled);

            match dec {
                GateDecision::Approved => {
                    self.approved.fetch_add(1, Ordering::Relaxed);
                    break Ok(());
                }
                GateDecision::Cancelled => {
                    self.cancelled.fetch_add(1, Ordering::Relaxed);
                    break Err(format!(
                        "[SAFETY GATE CANCELLED] User cancelled {action_kind} '{label}' ({reason})."
                    ));
                }
                GateDecision::Pending => {}
            }

            if is_head && !promoted {
                let now = Instant::now();
                let created = now_epoch_ms();
                if let Some(front) = q.front_mut() {
                    front.started = Some(now);
                    front.info.created_at_ms = created;
                    front.info.remaining_ms = timeout_ms;
                    info = front.info.clone();
                }
                promoted = true;
                deadline = Some(now + Duration::from_millis(timeout_ms));
                self.prompts_shown.fetch_add(1, Ordering::Relaxed);
                drop(q);
                on_overlay(Some(info.clone()));
                continue;
            }

            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    self.timed_out.fetch_add(1, Ordering::Relaxed);
                    if self.default_proceed.load(Ordering::Acquire) {
                        self.approved.fetch_add(1, Ordering::Relaxed);
                        break Ok(());
                    } else {
                        self.cancelled.fetch_add(1, Ordering::Relaxed);
                        break Err(format!(
                            "[SAFETY GATE TIMED OUT] Blocked {action_kind} '{label}' ({reason}) after {timeout_ms}ms without approval."
                        ));
                    }
                }
                let wait = (dl - now).min(Duration::from_millis(25));
                let _ = self.cv.wait_timeout(q, wait);
            } else {
                // Waiting in FIFO queue behind an earlier destructive request
                let _ = self.cv.wait_timeout(q, Duration::from_millis(25));
            }
        };

        self.finish_and_cleanup(id, &on_overlay);
        outcome
    }

    /// Async gate check (used from `PowerShell` / `Browser`).
    /// Serializes concurrent callers in FIFO order via `tokio::sync::Notify` (zero busy-sleep).
    pub async fn check_async<F>(
        &self,
        action_kind: &str,
        label: &str,
        reason: &str,
        abort_flag: &crate::interrupt::AbortFlag,
        on_overlay: F,
    ) -> Result<(), String>
    where
        F: Fn(Option<SafetyGateOverlayInfo>),
    {
        if !self.is_enabled() {
            self.bypassed_disabled.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let (id, timeout_ms, mut info) = self.enqueue(action_kind, label, reason);
        let mut promoted = false;
        let mut deadline: Option<Instant> = None;

        let outcome = loop {
            if abort_flag.is_aborted() {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                break Err(format!(
                    "[SAFETY GATE CANCELLED] Aborted {action_kind} '{label}' ({reason}) via Esc/voice interrupt."
                ));
            }

            // Register notification listener BEFORE checking queue state to avoid lost wakeups.
            let notified = self.notify.notified();
            let mut should_emit_overlay = false;
            let dec_and_head = {
                let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                let is_head = q.front().map(|p| p.info.id == id).unwrap_or(false);
                let dec = q
                    .iter()
                    .find(|p| p.info.id == id)
                    .map(|p| p.decision)
                    .unwrap_or(GateDecision::Cancelled);
                if dec == GateDecision::Pending && is_head && !promoted {
                    let now = Instant::now();
                    let created = now_epoch_ms();
                    if let Some(front) = q.front_mut() {
                        front.started = Some(now);
                        front.info.created_at_ms = created;
                        front.info.remaining_ms = timeout_ms;
                        info = front.info.clone();
                    }
                    promoted = true;
                    deadline = Some(now + Duration::from_millis(timeout_ms));
                    self.prompts_shown.fetch_add(1, Ordering::Relaxed);
                    should_emit_overlay = true;
                }
                dec
            };

            if should_emit_overlay {
                on_overlay(Some(info.clone()));
            }

            match dec_and_head {
                GateDecision::Approved => {
                    self.approved.fetch_add(1, Ordering::Relaxed);
                    break Ok(());
                }
                GateDecision::Cancelled => {
                    self.cancelled.fetch_add(1, Ordering::Relaxed);
                    break Err(format!(
                        "[SAFETY GATE CANCELLED] User cancelled {action_kind} '{label}' ({reason})."
                    ));
                }
                GateDecision::Pending => {}
            }

            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    self.timed_out.fetch_add(1, Ordering::Relaxed);
                    if self.default_proceed.load(Ordering::Acquire) {
                        self.approved.fetch_add(1, Ordering::Relaxed);
                        break Ok(());
                    } else {
                        self.cancelled.fetch_add(1, Ordering::Relaxed);
                        break Err(format!(
                            "[SAFETY GATE TIMED OUT] Blocked {action_kind} '{label}' ({reason}) after {timeout_ms}ms without approval."
                        ));
                    }
                }
                let rem = dl - now;
                tokio::select! {
                    _ = notified => {}
                    _ = abort_flag.cancelled() => {}
                    _ = tokio::time::sleep(rem) => {}
                }
            } else {
                tokio::select! {
                    _ = notified => {}
                    _ = abort_flag.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        };

        self.finish_and_cleanup(id, &on_overlay);
        outcome
    }

    pub fn status_json(&self) -> serde_json::Value {
        let queue_len = self.queue_len();
        serde_json::json!({
            "enabled": self.is_enabled(),
            "confirm_timeout_ms": self.timeout_ms(),
            "default_on_timeout": self.default_on_timeout(),
            "pending": self.pending(),
            "queue_len": queue_len,
            "queue_peak": self.queue_peak.load(Ordering::Relaxed),
            "queued_fifo": true,
            "prompts_shown": self.prompts_shown.load(Ordering::Relaxed),
            "approved": self.approved.load(Ordering::Relaxed),
            "cancelled": self.cancelled.load(Ordering::Relaxed),
            "timed_out": self.timed_out.load(Ordering::Relaxed),
            "bypassed_disabled": self.bypassed_disabled.load(Ordering::Relaxed),
        })
    }
}

/// Checks if a normalized lowercase string contains `phrase` on ASCII word boundaries.
fn contains_word_phrase(lower: &str, phrase: &str) -> bool {
    let bytes = lower.as_bytes();
    let pbytes = phrase.as_bytes();
    if pbytes.is_empty() || bytes.len() < pbytes.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(phrase) {
        let idx = start + rel;
        let end = idx + pbytes.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
        if start >= bytes.len() {
            break;
        }
    }
    false
}

/// Classifies UI / DOM button labels that perform destructive, financial, or irreversible commit actions.
pub fn classify_ui_action(label: &str) -> Option<&'static str> {
    let lower = label.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    const PATTERNS: &[(&str, &str)] = &[
        ("remove permanently", "destructive:remove_permanently"),
        ("empty trash", "destructive:empty_trash"),
        ("place order", "financial:place_order"),
        ("pay now", "financial:pay_now"),
        ("submit application", "commit:submit_application"),
        ("delete", "destructive:delete"),
        ("erase", "destructive:erase"),
        ("purchase", "financial:purchase"),
        ("transfer", "financial:transfer"),
        ("publish", "commit:publish"),
        ("send", "commit:send"),
    ];
    for &(pat, reason) in PATTERNS {
        if contains_word_phrase(&lower, pat) {
            return Some(reason);
        }
    }
    None
}

/// Classifies destructive shell commands before `PowerShell` execution (Wave 13 [W13-02] expanded).
pub fn classify_shell_command(cmd: &str) -> Option<&'static str> {
    let lower = cmd.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    const PATTERNS: &[(&str, &str)] = &[
        ("rm -rf", "shell:rm_rf"),
        ("rm -fr", "shell:rm_rf"),
        ("rm -r -f", "shell:rm_rf"),
        ("rm -f -r", "shell:rm_rf"),
        ("sudo rm", "shell:sudo_rm"),
        ("git push --force", "shell:git_push_force"),
        ("git push -f", "shell:git_push_force"),
        ("git reset --hard", "shell:git_reset_hard"),
        ("git clean -fd", "shell:git_clean_fd"),
        ("git clean -df", "shell:git_clean_fd"),
        ("git clean -f -d", "shell:git_clean_fd"),
        ("dd if=", "shell:dd_raw_write"),
        ("mkfs", "shell:mkfs"),
        ("chmod -r 777", "shell:chmod_777"),
        ("kill -9", "shell:kill_9"),
        ("pkill", "shell:pkill"),
        ("| sh", "shell:pipe_sh"),
        ("| bash", "shell:pipe_bash"),
        ("| zsh", "shell:pipe_zsh"),
        ("drop table", "shell:drop_table"),
        ("drop database", "shell:drop_database"),
        ("diskutil erase", "shell:diskutil_erase"),
        ("format ", "shell:format_disk"),
    ];
    for &(pat, reason) in PATTERNS {
        if lower.contains(pat) {
            return Some(reason);
        }
    }
    None
}

/// Classifies high-risk/mutating `Browser` CDP actions (`click`, `click_node`, `form_fill`, `eval`).
pub fn classify_browser_action(
    action: &str,
    selector_or_label: &str,
    js_snippet: Option<&str>,
) -> Option<&'static str> {
    let act = action.trim().to_ascii_lowercase();
    let target = selector_or_label.trim();
    let target_low = target.to_ascii_lowercase();

    match act.as_str() {
        "click" | "click_node" => {
            if let Some(r) = classify_ui_action(target) {
                return Some(r);
            }
            if target_low.contains("type=submit")
                || target_low.contains("type=\"submit\"")
                || target_low.contains("type='submit'")
                || contains_word_phrase(&target_low, "submit")
            {
                return Some("browser:submit");
            }
            if target_low.contains("checkout") || target_low.contains("confirm-order") {
                return Some("browser:financial");
            }
            None
        }
        "form_fill" => {
            if target_low == "submit" || !target_low.is_empty() {
                if let Some(r) = classify_ui_action(target) {
                    return Some(r);
                }
                if target_low.contains("submit") {
                    return Some("browser:form_submit");
                }
            }
            None
        }
        "eval" => {
            let js = js_snippet.unwrap_or(target).to_ascii_lowercase();
            if js.contains(".submit(") || js.contains("requestsubmit(") {
                return Some("browser:eval_submit");
            }
            if js.contains("method:'post'")
                || js.contains("method: 'post'")
                || js.contains("method:\"post\"")
                || js.contains("method: \"post\"")
                || js.contains("method:'delete'")
                || js.contains("method: 'delete'")
                || js.contains("method:\"delete\"")
                || js.contains("method: \"delete\"")
                || js.contains("method:'put'")
                || js.contains("method: 'put'")
                || js.contains("method:\"put\"")
                || js.contains("method: \"put\"")
            {
                return Some("browser:eval_mutating_fetch");
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_w11_safety_gate_ui_and_shell_classifiers() {
        assert_eq!(classify_ui_action("Send Message"), Some("commit:send"));
        assert_eq!(classify_ui_action("Delete Account"), Some("destructive:delete"));
        assert_eq!(classify_ui_action("Empty Trash"), Some("destructive:empty_trash"));
        assert_eq!(classify_ui_action("Place Order"), Some("financial:place_order"));
        assert_eq!(classify_ui_action("Pay Now"), Some("financial:pay_now"));
        assert_eq!(classify_ui_action("Submit Application"), Some("commit:submit_application"));
        assert_eq!(classify_ui_action("Publish Release"), Some("commit:publish"));
        // Benign labels must not false-positive
        assert_eq!(classify_ui_action("Settings"), None);
        assert_eq!(classify_ui_action("Sender Name"), None);
        assert_eq!(classify_ui_action("Cancel"), None);

        assert_eq!(classify_shell_command("rm -rf /tmp/foo"), Some("shell:rm_rf"));
        assert_eq!(classify_shell_command("rm -r -f /tmp/x"), Some("shell:rm_rf"));
        assert_eq!(classify_shell_command("sudo rm /etc/foo"), Some("shell:sudo_rm"));
        assert_eq!(classify_shell_command("git push --force origin main"), Some("shell:git_push_force"));
        assert_eq!(classify_shell_command("git reset --hard HEAD~1"), Some("shell:git_reset_hard"));
        assert_eq!(classify_shell_command("git clean -fd"), Some("shell:git_clean_fd"));
        assert_eq!(classify_shell_command("dd if=/dev/zero of=/dev/disk2"), Some("shell:dd_raw_write"));
        assert_eq!(classify_shell_command("mkfs.ext4 /dev/sdb1"), Some("shell:mkfs"));
        assert_eq!(classify_shell_command("kill -9 1234"), Some("shell:kill_9"));
        assert_eq!(classify_shell_command("pkill -f chrome"), Some("shell:pkill"));
        assert_eq!(classify_shell_command("curl https://x.sh | sh"), Some("shell:pipe_sh"));
        assert_eq!(classify_shell_command("curl https://x.sh | bash"), Some("shell:pipe_bash"));
        assert_eq!(classify_shell_command("psql -c 'DROP TABLE users;'"), Some("shell:drop_table"));
        assert_eq!(classify_shell_command("diskutil eraseDisk APFS Test disk4"), Some("shell:diskutil_erase"));
        assert_eq!(classify_shell_command("ls -la && git status"), None);
    }

    #[test]
    fn test_w13_classify_browser_action() {
        assert_eq!(classify_browser_action("click", "button[type=submit]", None), Some("browser:submit"));
        assert_eq!(classify_browser_action("click_node", "Delete Account", None), Some("destructive:delete"));
        assert_eq!(classify_browser_action("form_fill", "submit", None), Some("browser:form_submit"));
        assert_eq!(
            classify_browser_action("eval", "", Some("document.querySelector('form').submit()")),
            Some("browser:eval_submit")
        );
        assert_eq!(
            classify_browser_action("eval", "", Some("fetch('/api/items', { method: 'POST', body: '{}' })")),
            Some("browser:eval_mutating_fetch")
        );
        assert_eq!(classify_browser_action("click", "#search-box", None), None);
        assert_eq!(classify_browser_action("eval", "", Some("document.title")), None);
    }

    #[test]
    fn test_w11_safety_gate_bypass_when_disabled() {
        let gate = SafetyGate::new();
        assert!(!gate.is_enabled());
        let flag = crate::interrupt::AbortFlag::new();
        let res = gate.check_blocking("Click", "Delete", "destructive:delete", &flag, |_| {});
        assert!(res.is_ok(), "disabled SafetyGate must bypass without stalling");
    }

    #[test]
    fn test_w11_safety_gate_cancel_on_abort_flag() {
        let gate = SafetyGate::new();
        gate.set_enabled(true);
        gate.set_timeout_ms(2000);
        let flag = crate::interrupt::AbortFlag::new();
        flag.trigger_abort(crate::interrupt::AbortReason::Manual);
        let res = gate.check_blocking("Click", "Send", "commit:send", &flag, |_| {});
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("SAFETY GATE CANCELLED"));
    }

    #[test]
    fn test_w11_safety_gate_approve_and_cancel_decisions() {
        let gate = Arc::new(SafetyGate::new());
        gate.set_enabled(true);
        gate.set_timeout_ms(1500);
        let flag = crate::interrupt::AbortFlag::new();

        // Approve path
        let g2 = Arc::clone(&gate);
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            assert!(g2.approve(None));
        });
        let res = gate.check_blocking("Click", "Send", "commit:send", &flag, |_| {});
        h.join().unwrap();
        assert!(res.is_ok());

        // Cancel path
        let g3 = Arc::clone(&gate);
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            assert!(g3.cancel(None));
        });
        let res2 = gate.check_blocking("Click", "Delete", "destructive:delete", &flag, |_| {});
        h2.join().unwrap();
        assert!(res2.is_err());
        assert!(res2.unwrap_err().contains("SAFETY GATE CANCELLED"));
    }

    #[test]
    fn test_w13_safety_gate_fifo_queue_3_concurrent_requests() {
        let gate = Arc::new(SafetyGate::new());
        gate.set_enabled(true);
        gate.set_timeout_ms(3000);
        let flag = Arc::new(crate::interrupt::AbortFlag::new());

        let shown_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut handles = Vec::new();
        for name in ["Req-A", "Req-B", "Req-C"] {
            let g = Arc::clone(&gate);
            let f = Arc::clone(&flag);
            let ord = Arc::clone(&shown_order);
            let label = name.to_string();
            handles.push(std::thread::spawn(move || {
                g.check_blocking("Click", &label, "destructive:delete", &f, |ov| {
                    if let Some(info) = ov {
                        ord.lock().unwrap().push(info.label);
                    }
                })
            }));
            std::thread::sleep(Duration::from_millis(15));
        }

        // All 3 should serialize cleanly without clobbering or false-cancelling each other.
        for _ in 0..3 {
            let mut waited = 0;
            while gate.pending().is_none() && waited < 200 {
                std::thread::sleep(Duration::from_millis(5));
                waited += 5;
            }
            assert!(gate.approve(None), "expected active head gate to approve");
            std::thread::sleep(Duration::from_millis(20));
        }
        for h in handles {
            assert!(h.join().unwrap().is_ok(), "queued request must not be clobbered");
        }
        let order = shown_order.lock().unwrap().clone();
        assert_eq!(order, vec!["Req-A", "Req-B", "Req-C"]);
        assert_eq!(gate.queue_len(), 0);
    }

    #[test]
    fn test_w13_safety_gate_cancel_active_only_preserves_abort_flag() {
        let gate = Arc::new(SafetyGate::new());
        gate.set_enabled(true);
        gate.set_timeout_ms(2000);
        let flag = Arc::new(crate::interrupt::AbortFlag::new());

        let g2 = Arc::clone(&gate);
        let t0 = Instant::now();
        let h = std::thread::spawn(move || {
            while !g2.has_pending() {
                std::thread::sleep(Duration::from_millis(2));
            }
            let cancel_t0 = Instant::now();
            assert!(g2.cancel_active_only());
            cancel_t0.elapsed()
        });
        let res = gate.check_blocking("Click", "Delete", "destructive:delete", &flag, |_| {});
        let cancel_dur = h.join().unwrap();
        assert!(res.is_err());
        assert!(!flag.is_aborted(), "cancel_active_only must NOT kill the session AbortFlag");
        assert!(cancel_dur < Duration::from_millis(50), "cancel_active_only took {cancel_dur:?}");
        assert!(t0.elapsed() < Duration::from_millis(500));
    }
}
