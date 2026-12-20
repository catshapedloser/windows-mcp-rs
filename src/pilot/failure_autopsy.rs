//! Plain-English Failure Autopsy & One-Click Self-Repair Card (`UF-23`).
//!
//! Converts raw internal error codes, tool failures, and safety pauses into
//! bounded, pure-ASCII plain-English diagnostic cards using Pip's trans Liquid
//! Glass palette (`pilotSky`, `pilotViolet`, `pilotRose`) with zero amber/yellow
//! and zero secret/path/host leakage. Wire JSON matches
//! `phone/Shared/RemoteQuickControl.swift::RemoteFailureAutopsy` field-for-field.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

pub const MAX_HEADLINE_CHARS: usize = 68;
pub const MAX_ACTION_LABEL_CHARS: usize = 28;
pub const MAX_DEBUG_CHARS: usize = 220;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccentToken {
    PilotSky,
    PilotViolet,
    PilotRose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutopsyCategory {
    CommittingSafetyPause,
    LocalModelIntegrityBlocked,
    PermissionMissing,
    ClientToolDisabled,
    SpreadsheetOrContractDefect,
    ScrollContainerLocked,
    WindowOccludedOrMoved,
    BrowserConnectionLost,
    ProviderRateLimitOrAuth,
    UnknownFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafeRecoveryAction {
    InspectAndResume,
    OpenLocalModels,
    RunReadyCheck,
    OpenClientToolCheck,
    UndoAndRetry,
    RetryScrollFallback,
    RetryWithWindowHandle,
    ReconnectBrowser,
    SwitchProvider,
    CopyRedactedDebug,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureContext<'a> {
    pub error_code: &'a str,
    pub raw_message: &'a str,
    pub committing_step: bool,
    pub tool_name: Option<&'a str>,
    pub step_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureAutopsyCard {
    pub category: AutopsyCategory,
    pub headline: String,
    pub action: SafeRecoveryAction,
    pub action_label: String,
    pub accent: AccentToken,
    pub auto_repair_allowed: bool,
    pub redacted_debug: String,
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

/// Strips ANSI CSI escapes and ASCII control chars so UI cards and clipboard
/// debug notes stay single-line, pure ASCII, and injection-proof.
fn sanitize_control_and_ansi(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                if (0x40..=0x7E).contains(&b) {
                    break;
                }
            }
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if ch.is_ascii_control() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if ch.is_ascii() {
            out.push(ch);
        } else {
            out.push('?');
        }
        i += len;
    }
    out.trim().to_string()
}

const SECRET_KEY_NEEDLES: &[&str] = &[
    "\"oauth_client_secret\":",
    "\"oauth_client_secret\"=",
    "oauth_client_secret:",
    "oauth_client_secret=",
    "\"client_secret\":",
    "client_secret:",
    "client_secret=",
    "\"access_token\":",
    "access_token:",
    "access_token=",
    "\"refresh_token\":",
    "refresh_token:",
    "refresh_token=",
    "\"api_key\":",
    "api_key:",
    "api_key=",
    "\"apikey\":",
    "apikey:",
    "apikey=",
    "\"authorization\":",
    "authorization:",
    "authorization=",
    "\"password\":",
    "password:",
    "password=",
    "\"secret\":",
    "secret:",
    "secret=",
    "\"token\":",
    "token:",
    "token=",
    "\"key\":",
    "key:",
    "key=",
];

fn contains_sk_secret(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    for i in 0..=(bytes.len() - 3) {
        if &bytes[i..i + 3] == b"sk-" {
            if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() {
                return true;
            }
        }
    }
    false
}

fn has_embedded_secret_prefix(lower: &str) -> bool {
    if contains_sk_secret(lower) {
        return true;
    }
    for pat in ["ya29.", "aiza", "ghp_", "gho_", "xoxb-", "xoxp-"] {
        if lower.contains(pat) {
            return true;
        }
    }
    false
}

fn redact_token(tok: &str) -> String {
    let trimmed = tok.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
        )
    });
    let lower = trimmed.to_ascii_lowercase();

    if lower.contains("/users/")
        || lower.contains("\\users\\")
        || lower.contains("/home/")
        || lower.starts_with("~/")
    {
        return "<path>".to_string();
    }

    if lower.contains(".ts.net") {
        return "<host>".to_string();
    }
    if let Some(at) = trimmed.find('@') {
        if at > 0 && trimmed[at + 1..].contains('.') {
            return "<email>".to_string();
        }
    }

    if lower.as_bytes().iter().any(|&b| b == b'=' || b == b':') {
        for needle in SECRET_KEY_NEEDLES {
            if let Some(pos) = lower.find(needle) {
                let end = (pos + needle.len()).min(trimmed.len());
                return format!("{}<redacted>", &trimmed[..end]);
            }
        }
    }

    if has_embedded_secret_prefix(&lower) {
        return "<redacted>".to_string();
    }

    tok.to_string()
}

/// Scrubs home paths, private tailnet hosts, emails, bearer tokens, API keys,
/// and query secrets anywhere inside a diagnostic string.
pub fn redact_debug_message(raw: &str) -> String {
    let clean = sanitize_control_and_ansi(raw);
    let words: Vec<&str> = clean.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut redact_next = false;
    for w in words {
        if redact_next {
            out.push("<redacted>".to_string());
            redact_next = false;
            continue;
        }
        let lower = w.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "bearer" | "authorization:" | "token:" | "secret:"
        ) {
            out.push(w.to_string());
            redact_next = true;
            continue;
        }
        out.push(redact_token(w));
    }
    clamp_chars(&out.join(" "), MAX_DEBUG_CHARS)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// Classifies a failure into a bounded plain-English card with strict safety
/// priority: committing pauses and local-model integrity blocks ALWAYS win over
/// retryable transport/UI errors and NEVER permit silent auto-repair.
pub fn diagnose_failure(ctx: &FailureContext<'_>) -> FailureAutopsyCard {
    let code_l = ctx.error_code.to_ascii_lowercase();
    let msg_l = ctx.raw_message.to_ascii_lowercase();
    let combined = format!("{code_l} {msg_l}");

    let (category, headline, action, action_label, accent, auto_repair_allowed) =
        if ctx.committing_step
            || contains_any(
                &combined,
                &[
                    "committing_drift",
                    "quarantinecommittingdrift",
                    "irreversible",
                    "committing_wall",
                    "haltforuser",
                ],
            )
        {
            (
                AutopsyCategory::CommittingSafetyPause,
                "Paused before a permanent step so you can check it first",
                SafeRecoveryAction::InspectAndResume,
                "Review Step",
                AccentToken::PilotViolet,
                false,
            )
        } else if contains_any(
            &combined,
            &[
                "gguf_sha256_mismatch",
                "scorecard",
                "provenance",
                "harm > 0",
                "integrity_failed",
            ],
        ) {
            (
                AutopsyCategory::LocalModelIntegrityBlocked,
                "Local model file did not match its safety check",
                SafeRecoveryAction::OpenLocalModels,
                "Pick Verified Model",
                AccentToken::PilotRose,
                false,
            )
        } else if contains_any(
            &combined,
            &[
                "ax_trust",
                "accessibility",
                "screen_recording",
                "tcc_denied",
                "permission denied",
            ],
        ) {
            (
                AutopsyCategory::PermissionMissing,
                "Mac needs Control or Screen permission to run this step",
                SafeRecoveryAction::RunReadyCheck,
                "Run Ready Check",
                AccentToken::PilotViolet,
                false,
            )
        } else if contains_any(
            &combined,
            &[
                "tool_disabled",
                "not enabled",
                "unknown tool",
                "tool not found",
            ],
        ) {
            (
                AutopsyCategory::ClientToolDisabled,
                "Some Pilot tools are turned off in your app settings",
                SafeRecoveryAction::OpenClientToolCheck,
                "Check Tool Toggles",
                AccentToken::PilotSky,
                false,
            )
        } else if contains_any(
            &combined,
            &[
                "formula_clobbered",
                "formulaclobbered",
                "formulaerrorcell",
                "#ref!",
                "#div/0!",
                "rowcountdrift",
                "wrongtoolornoink",
                "offpathsmear",
                "ax_value_mismatch",
            ],
        ) {
            (
                AutopsyCategory::SpreadsheetOrContractDefect,
                "Step changed the wrong spot or broke a formula",
                SafeRecoveryAction::UndoAndRetry,
                "Undo and Retry",
                AccentToken::PilotRose,
                false,
            )
        } else if (ctx
            .tool_name
            .is_some_and(|t| t.eq_ignore_ascii_case("scroll"))
            && combined.contains("no_effect"))
            || contains_any(
                &combined,
                &[
                    "no scrollable area",
                    "already at the end",
                    "no observed scroll",
                    "scroll_no_effect",
                    "not_scrollable",
                    "edge_stuck",
                ],
            )
        {
            (
                AutopsyCategory::ScrollContainerLocked,
                "The page scroll box did not move in the background",
                SafeRecoveryAction::RetryScrollFallback,
                "Scroll Inner Panel",
                AccentToken::PilotSky,
                true,
            )
        } else if contains_any(
            &combined,
            &[
                "no_effect",
                "occluded",
                "window behind",
                "focus_hijack",
                "no axpress",
                "target shifted",
            ],
        ) {
            (
                AutopsyCategory::WindowOccludedOrMoved,
                "The target window was covered or moved during the step",
                SafeRecoveryAction::RetryWithWindowHandle,
                "Retry in Background",
                AccentToken::PilotSky,
                true,
            )
        } else if contains_any(
            &combined,
            &[
                "cdp",
                "chrome",
                "websocket",
                "tab closed",
                "browser_disconnected",
            ],
        ) {
            (
                AutopsyCategory::BrowserConnectionLost,
                "Browser connection dropped before the step finished",
                SafeRecoveryAction::ReconnectBrowser,
                "Reconnect Browser",
                AccentToken::PilotSky,
                true,
            )
        } else if contains_any(
            &combined,
            &[
                "429",
                "502",
                "503",
                "rate limit",
                "quota",
                "oauth",
                "401",
                "provider_timeout",
                "timed out",
            ],
        ) {
            (
                AutopsyCategory::ProviderRateLimitOrAuth,
                "AI service paused or hit its usage limit",
                SafeRecoveryAction::SwitchProvider,
                "Switch Provider",
                AccentToken::PilotSky,
                true,
            )
        } else {
            (
                AutopsyCategory::UnknownFailure,
                "Step paused; retry it or copy a safe debug note",
                SafeRecoveryAction::CopyRedactedDebug,
                "Copy Safe Debug",
                AccentToken::PilotViolet,
                false,
            )
        };

    let tool_tag = ctx.tool_name.unwrap_or("step");
    let raw_note = format!(
        "step={} tool={} code={} msg={}",
        ctx.step_index, tool_tag, ctx.error_code, ctx.raw_message
    );

    FailureAutopsyCard {
        category,
        headline: clamp_chars(headline, MAX_HEADLINE_CHARS),
        action,
        action_label: clamp_chars(action_label, MAX_ACTION_LABEL_CHARS),
        accent,
        auto_repair_allowed,
        redacted_debug: redact_debug_message(&raw_note),
    }
}

#[derive(Default)]
struct GlobalAutopsyState {
    diagnosed_total: u64,
    repairs_requested_total: u64,
    latest: Option<FailureAutopsyCard>,
}

fn global_autopsy_state() -> &'static Mutex<GlobalAutopsyState> {
    static STATE: OnceLock<Mutex<GlobalAutopsyState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(GlobalAutopsyState::default()))
}

pub fn record_global_autopsy(ctx: &FailureContext<'_>) -> FailureAutopsyCard {
    let card = diagnose_failure(ctx);
    if let Ok(mut st) = global_autopsy_state().lock() {
        st.diagnosed_total = st.diagnosed_total.saturating_add(1);
        st.latest = Some(card.clone());
    }
    card
}

pub fn record_global_repair_request() {
    if let Ok(mut st) = global_autopsy_state().lock() {
        st.repairs_requested_total = st.repairs_requested_total.saturating_add(1);
    }
}

pub fn clear_global_autopsy() {
    if let Ok(mut st) = global_autopsy_state().lock() {
        st.latest = None;
    }
}

pub fn latest_global_autopsy() -> Option<FailureAutopsyCard> {
    global_autopsy_state()
        .lock()
        .ok()
        .and_then(|st| st.latest.clone())
}

pub fn autopsy_status_json() -> Value {
    match global_autopsy_state().lock() {
        Ok(st) => json!({
            "diagnosed_total": st.diagnosed_total,
            "repairs_requested_total": st.repairs_requested_total,
            "latest": st.latest,
        }),
        Err(_) => json!({
            "diagnosed_total": 0,
            "repairs_requested_total": 0,
            "latest": Value::Null,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autopsy_priority_redaction_and_wire_schema_match_phone_contract() {
        // 1. Committing step MUST NEVER downgrade to auto-repair even with no_effect + 429
        let c1 = diagnose_failure(&FailureContext {
            error_code: "no_effect",
            raw_message: "429 retry on Send Payment button Bearer sk-live-secret123456",
            committing_step: true,
            tool_name: Some("Click"),
            step_index: 7,
        });
        assert_eq!(c1.category, AutopsyCategory::CommittingSafetyPause);
        assert!(!c1.auto_repair_allowed);
        assert_eq!(c1.accent, AccentToken::PilotViolet);
        assert!(!c1.redacted_debug.contains("sk-live-secret"));

        // Verify exact snake_case / camelCase JSON keys expected by RemoteFailureAutopsy.parsePreBuilt
        let v = serde_json::to_value(&c1).unwrap();
        assert_eq!(v["category"], "committing_safety_pause");
        assert_eq!(v["action"], "inspect_and_resume");
        assert_eq!(v["accent"], "pilotViolet");
        assert_eq!(v["auto_repair_allowed"], false);

        // 2. Electron scroll + path redaction (also covers word-boundary task-list non-secret)
        let c2 = diagnose_failure(&FailureContext {
            error_code: "FAILED",
            raw_message: "[FAILED: no_effect] task-list no observed scroll on /Users/alice/Desktop/secret.txt",
            committing_step: false,
            tool_name: Some("Scroll"),
            step_index: 3,
        });
        assert_eq!(c2.category, AutopsyCategory::ScrollContainerLocked);
        assert_eq!(c2.action, SafeRecoveryAction::RetryScrollFallback);
        assert!(c2.auto_repair_allowed);
        assert!(!c2.redacted_debug.contains("alice"));
        assert!(c2.redacted_debug.contains("<path>"));
        assert!(c2.redacted_debug.contains("task-list"));

        // 3. Tailnet host + API key query redaction
        let c3 = diagnose_failure(&FailureContext {
            error_code: "tool_disabled",
            raw_message: "Tool Click is not enabled on https://workstation.example.ts.net/?api_key=AIzaSySynthetic999",
            committing_step: false,
            tool_name: Some("Click"),
            step_index: 1,
        });
        assert_eq!(c3.category, AutopsyCategory::ClientToolDisabled);
        assert!(!c3.redacted_debug.contains("ts.net"));
        assert!(!c3.redacted_debug.contains("AIzaSy"));
        assert!(c3.redacted_debug.contains("<host>"));

        // 4. JSON-embedded credentials & email redaction
        let c4 = diagnose_failure(&FailureContext {
            error_code: "401",
            raw_message: "{\"error\":\"expired\",\"access_token\":\"ya29.a0SyntheticSecret\",\"user\":\"user@example.com\"}",
            committing_step: false,
            tool_name: Some("Ask"),
            step_index: 5,
        });
        assert_eq!(c4.category, AutopsyCategory::ProviderRateLimitOrAuth);
        assert!(!c4.redacted_debug.contains("ya29.a0SyntheticSecret"));
        assert!(!c4.redacted_debug.contains("user@example.com"));

        // 5. ANSI escapes + control chars + strict pure-ASCII bounds across all categories
        let samples = [
            ("committing_drift", "QuarantineCommittingDrift"),
            ("gguf_sha256_mismatch", "bad hash"),
            ("ax_trust_missing", "Accessibility denied"),
            ("tool_disabled", "not enabled"),
            ("formula_clobbered", "#REF! in B4"),
            ("scroll_fail", "edge_stuck on feed"),
            ("no_effect", "window behind occluded"),
            ("cdp", "websocket closed"),
            ("429", "rate limit exceeded"),
            (
                "weird_unknown",
                "\x1b[31mboom\x1b[0m\nsecret=myval oauth_client_secret=xyz123",
            ),
        ];
        for (code, msg) in samples {
            let card = diagnose_failure(&FailureContext {
                error_code: code,
                raw_message: msg,
                committing_step: false,
                tool_name: Some("Batch"),
                step_index: 2,
            });
            assert!(card.headline.chars().count() <= MAX_HEADLINE_CHARS);
            assert!(card.action_label.chars().count() <= MAX_ACTION_LABEL_CHARS);
            assert!(card.redacted_debug.chars().count() <= MAX_DEBUG_CHARS);
            assert!(!card.redacted_debug.contains('\n'));
            assert!(!card.redacted_debug.contains('\x1b'));
            assert!(!card.redacted_debug.contains("myval"));
            assert!(!card.redacted_debug.contains("xyz123"));
            assert!(card.headline.is_ascii());
            assert!(card.action_label.is_ascii());
        }
    }

    #[test]
    fn global_autopsy_ledger_records_and_clears() {
        clear_global_autopsy();
        assert!(latest_global_autopsy().is_none());
        let card = record_global_autopsy(&FailureContext {
            error_code: "no_effect",
            raw_message: "no observed scroll",
            committing_step: false,
            tool_name: Some("Scroll"),
            step_index: 4,
        });
        assert_eq!(latest_global_autopsy(), Some(card));
        record_global_repair_request();
        let st = autopsy_status_json();
        assert!(st["diagnosed_total"].as_u64().unwrap_or(0) >= 1);
        assert!(st["repairs_requested_total"].as_u64().unwrap_or(0) >= 1);
        assert_eq!(st["latest"]["category"], "scroll_container_locked");
        clear_global_autopsy();
        assert!(latest_global_autopsy().is_none());
    }
}
