//! Pre-Action Sensitive-Step Confirmation Gate (`SafetyGate`) — Wave 11 [W11-02].
//!
//! Classifies high-risk/irreversible UI clicks, browser submits, and shell commands before execution.
//! When enabled (`[safety] confirm_destructive = true` in `config.toml` or toggled live in `/ui`),
//! emits a non-focus-stealing amber countdown pill via `overlay.sock` + `/ui` review banner and waits
//! up to `confirm_timeout_ms` (default 3500ms) while polling `AbortFlag` (Double-Esc / Tier-0 voice
//! `"stop"`/`"cancel"`) and explicit Allow/Cancel decisions every 10ms.
//!
//! Off by default (`confirm_destructive = false`) so automated non-destructive flows never stall.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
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
    started: Instant,
}

pub struct SafetyGate {
    enabled: AtomicBool,
    timeout_ms: AtomicU64,
    default_proceed: AtomicBool,
    next_id: AtomicU64,
    pending: Mutex<Option<PendingState>>,
    prompts_shown: AtomicU64,
    approved: AtomicU64,
    cancelled: AtomicU64,
    timed_out: AtomicU64,
    bypassed_disabled: AtomicU64,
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
            pending: Mutex::new(None),
            prompts_shown: AtomicU64::new(0),
            approved: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            timed_out: AtomicU64::new(0),
            bypassed_disabled: AtomicU64::new(0),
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

    pub fn pending(&self) -> Option<SafetyGateOverlayInfo> {
        let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().map(|p| {
            let mut info = p.info.clone();
            let elapsed = p.started.elapsed().as_millis() as u64;
            info.remaining_ms = info.timeout_ms.saturating_sub(elapsed);
            info
        })
    }

    /// Approves the active pending gate (matching `id` if provided). Returns true if a pending gate was resolved.
    pub fn approve(&self, id: Option<u64>) -> bool {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut p) = *g {
            if id.map(|want| want == p.info.id).unwrap_or(true) && p.decision == GateDecision::Pending {
                p.decision = GateDecision::Approved;
                return true;
            }
        }
        false
    }

    /// Cancels the active pending gate (matching `id` if provided). Returns true if a pending gate was resolved.
    pub fn cancel(&self, id: Option<u64>) -> bool {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut p) = *g {
            if id.map(|want| want == p.info.id).unwrap_or(true) && p.decision == GateDecision::Pending {
                p.decision = GateDecision::Cancelled;
                return true;
            }
        }
        false
    }

    /// Blocking gate check (used from macOS worker thread `Click`).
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
        self.prompts_shown.fetch_add(1, Ordering::Relaxed);
        {
            let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            *g = Some(PendingState {
                info: info.clone(),
                decision: GateDecision::Pending,
                started: Instant::now(),
            });
        }
        on_overlay(Some(info.clone()));

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let outcome = loop {
            if abort_flag.is_aborted() {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                break Err(format!(
                    "[SAFETY GATE CANCELLED] Aborted {action_kind} '{label}' ({reason}) via Esc/voice interrupt."
                ));
            }
            let dec = {
                let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                g.as_ref()
                    .filter(|p| p.info.id == id)
                    .map(|p| p.decision)
                    .unwrap_or(GateDecision::Cancelled)
            };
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
            if Instant::now() >= deadline {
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
            std::thread::sleep(Duration::from_millis(10));
        };

        {
            let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if g.as_ref().map(|p| p.info.id == id).unwrap_or(false) {
                *g = None;
            }
        }
        on_overlay(None);
        outcome
    }

    /// Async gate check (used from `PowerShell` / `Browser`).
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
        self.prompts_shown.fetch_add(1, Ordering::Relaxed);
        {
            let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            *g = Some(PendingState {
                info: info.clone(),
                decision: GateDecision::Pending,
                started: Instant::now(),
            });
        }
        on_overlay(Some(info.clone()));

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let outcome = loop {
            if abort_flag.is_aborted() {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                break Err(format!(
                    "[SAFETY GATE CANCELLED] Aborted {action_kind} '{label}' ({reason}) via Esc/voice interrupt."
                ));
            }
            let dec = {
                let g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                g.as_ref()
                    .filter(|p| p.info.id == id)
                    .map(|p| p.decision)
                    .unwrap_or(GateDecision::Cancelled)
            };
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
            if Instant::now() >= deadline {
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
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        {
            let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if g.as_ref().map(|p| p.info.id == id).unwrap_or(false) {
                *g = None;
            }
        }
        on_overlay(None);
        outcome
    }

    pub fn status_json(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.is_enabled(),
            "confirm_timeout_ms": self.timeout_ms(),
            "default_on_timeout": self.default_on_timeout(),
            "pending": self.pending(),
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

/// Classifies destructive shell commands before `PowerShell` execution.
pub fn classify_shell_command(cmd: &str) -> Option<&'static str> {
    let lower = cmd.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    const PATTERNS: &[(&str, &str)] = &[
        ("rm -rf", "shell:rm_rf"),
        ("rm -fr", "shell:rm_rf"),
        ("git push --force", "shell:git_push_force"),
        ("git push -f", "shell:git_push_force"),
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
        assert_eq!(classify_shell_command("git push --force origin main"), Some("shell:git_push_force"));
        assert_eq!(classify_shell_command("psql -c 'DROP TABLE users;'"), Some("shell:drop_table"));
        assert_eq!(classify_shell_command("diskutil eraseDisk APFS Test disk4"), Some("shell:diskutil_erase"));
        assert_eq!(classify_shell_command("ls -la && git status"), None);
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

        // Explicit cancel path
        let g3 = Arc::clone(&gate);
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            assert!(g3.cancel(None));
        });
        let res2 = gate.check_blocking("Click", "Delete", "destructive:delete", &flag, |_| {});
        h2.join().unwrap();
        assert!(res2.is_err());
        assert!(res2.unwrap_err().contains("User cancelled"));
    }

    #[test]
    fn test_w11_safety_gate_timeout_defaults() {
        let gate = SafetyGate::new();
        gate.set_enabled(true);
        gate.set_timeout_ms(60);
        let flag = crate::interrupt::AbortFlag::new();

        // Default on timeout = cancel
        let res = gate.check_blocking("Click", "Erase", "destructive:erase", &flag, |_| {});
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("TIMED OUT"));

        // Default on timeout = proceed
        gate.set_default_on_timeout("proceed");
        let res2 = gate.check_blocking("Click", "Erase", "destructive:erase", &flag, |_| {});
        assert!(res2.is_ok());
    }
}
