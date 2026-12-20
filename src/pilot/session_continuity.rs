//! Seamless Cross-Device Session Continuity Card ("Continue on Mac / Windows / Duo", `UF-26`).
//!
//! Rust Hub companion to `phone/Shared/RemoteQuickControl.swift::SessionContinuityBroker`.
//! Guarantees:
//! 1) Monotonic `lease_epoch` single-owner execution prevents duplicate step runs across nodes.
//! 2) Target-node online precheck happens BEFORE pausing source so the user is never stranded.
//! 3) Zero-secret, zero-path, zero-tailnet, and IPv4+IPv6 SSRF-safe scrubbing (`<= 4_096 B`).
//! 4) Preserves `committing` countdown barriers and tags OS-specific steps for re-grounding.
//! 5) Atomic `5_000 ms` timeout rollback (`reclaim_if_timed_out`) rejects late split-brain ACKs.
//! 6) Strict Pip trans palette (`pilotSky` / `pilotViolet`, zero yellow/amber/orange).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

pub const MAX_BUNDLE_BYTES: usize = 4_096;
pub const ACK_TIMEOUT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceOs {
    #[serde(rename = "macOS")]
    MacOs,
    #[serde(rename = "Windows")]
    Windows,
    #[serde(rename = "iOS")]
    IosDuo,
}

impl DeviceOs {
    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" | "win32" => Self::Windows,
            "ios" | "ios_duo" | "iphone" | "duo" => Self::IosDuo,
            _ => Self::MacOs,
        }
    }

    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
            Self::IosDuo => "iOS",
        }
    }
}

/// Strictly Pip trans palette (`pilotSky` / `pilotViolet`). Zero yellow/amber/orange.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaletteToken {
    #[serde(rename = "pilotSky")]
    PilotSky,
    #[serde(rename = "pilotViolet")]
    PilotViolet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FleetNodeInfo {
    pub node_id: String,
    pub os: DeviceOs,
    pub online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuityStep {
    pub step_id: String,
    pub label: String,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub committing: bool,
    #[serde(default)]
    pub native_os_only: Option<DeviceOs>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTransfer {
    pub target_node: String,
    pub proposed_epoch: u64,
    pub started_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveGoalSession {
    pub goal_id: String,
    pub owner_node: String,
    pub owner_os: DeviceOs,
    pub lease_epoch: u64,
    pub sealed_milestones: Vec<String>,
    pub active_constraints: Vec<String>,
    pub active_urls: Vec<String>,
    pub steps: Vec<ContinuityStep>,
    pub pending_transfer: Option<PendingTransfer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ContinuityBundle {
    pub goal_id: String,
    pub from_node: String,
    pub to_node: String,
    pub lease_epoch: u64,
    pub completed_count: usize,
    pub pending_steps: Vec<ContinuityStep>,
    pub steps_needing_reground: Vec<String>,
    pub sealed_milestones: Vec<String>,
    pub active_constraints: Vec<String>,
    pub safe_urls: Vec<String>,
    pub has_committing_pending: bool,
    pub palette: PaletteToken,
    pub approx_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum HandoffError {
    NoActiveSession,
    TargetNodeOffline,
    SameNodeNoOp,
    TransferAlreadyPending,
    NoPendingStepsLeft,
    StaleLeaseEpoch,
    NotTargetNode,
    BundleTooLarge,
}

fn contains_sk_secret(low: &str) -> bool {
    let b = low.as_bytes();
    for i in 0..b.len().saturating_sub(2) {
        if &b[i..i + 3] == b"sk-" && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            return true;
        }
    }
    false
}

pub fn redact_line(raw: &str, max_chars: usize) -> String {
    let mut out_words = Vec::new();
    for tok in raw.split_whitespace() {
        let low = tok.to_ascii_lowercase();
        if low.contains("/users/")
            || low.contains("\\users\\")
            || low.contains("/home/")
            || low.starts_with("~/")
        {
            out_words.push("<path>".to_string());
            continue;
        }
        if low.contains(".ts.net") {
            out_words.push("<host>".to_string());
            continue;
        }
        if let Some(at) = tok.find('@') {
            if at > 0 && tok[at + 1..].contains('.') {
                out_words.push("<email>".to_string());
                continue;
            }
        }
        if contains_sk_secret(&low)
            || low.contains("ya29.")
            || low.contains("aizasy")
            || low.contains("ghp_")
            || low.contains("gho_")
            || low.contains("oauth_client_secret")
            || low.contains("access_token")
            || low.contains("api_key")
            || low.contains("secret=")
            || low.contains("secret:")
            || low.contains("password=")
            || low.contains("token=")
        {
            out_words.push("<redacted>".to_string());
            continue;
        }
        let clean: String = tok
            .chars()
            .filter(|c| c.is_ascii() && !c.is_ascii_control())
            .collect();
        if !clean.is_empty() {
            out_words.push(clean);
        }
    }
    let joined = out_words.join(" ");
    joined.chars().take(max_chars).collect()
}

fn is_blocked_ipv4_addr(ip: std::net::Ipv4Addr) -> bool {
    let oct = ip.octets();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_private()
        || oct[0] == 0
        || (oct[0] == 100 && (oct[1] & 0xC0) == 64)
}

fn is_blocked_ipv6_literal(authority: &str) -> bool {
    let Some(rest) = authority.strip_prefix('[') else {
        return false;
    };
    let Some(end) = rest.find(']') else {
        return true;
    };
    let raw_ip = &rest[..end];
    let ip_no_zone = raw_ip.split('%').next().unwrap_or(raw_ip);
    let Ok(ip) = ip_no_zone.parse::<std::net::Ipv6Addr>() else {
        return true;
    };
    let seg0 = ip.segments()[0];
    if ip.is_loopback()
        || ip.is_unspecified()
        || (seg0 & 0xffc0) == 0xfe80
        || (seg0 & 0xfe00) == 0xfc00
    {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4_addr(v4);
    }
    let s = ip.segments();
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        let v4 = std::net::Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        if is_blocked_ipv4_addr(v4) {
            return true;
        }
    }
    false
}

fn is_blocked_numeric_loopback(host: &str) -> bool {
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return is_blocked_ipv4_addr(ip);
    }
    if let Ok(n) = host.parse::<u32>() {
        return (n >> 24) == 127 || n == 0 || (n >> 16) == 0xA9FE;
    }
    if let Some(hex) = host.strip_prefix("0x") {
        if let Ok(n) = u32::from_str_radix(hex, 16) {
            return (n >> 24) == 127 || n == 0 || (n >> 16) == 0xA9FE;
        }
    }
    let parts: Vec<&str> = host.split('.').collect();
    if (2..=4).contains(&parts.len()) {
        let first = parts[0];
        let parsed = if let Some(h) = first.strip_prefix("0x") {
            u32::from_str_radix(h, 16).ok()
        } else if first.starts_with('0') && first.len() > 1 {
            u32::from_str_radix(first, 8).ok()
        } else {
            first.parse::<u32>().ok()
        };
        if matches!(parsed, Some(127) | Some(0)) {
            return true;
        }
    }
    false
}

pub fn is_safe_public_http_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() || t.len() > 512 || t.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    let low = t.to_ascii_lowercase();
    let rest = if let Some(r) = low.strip_prefix("https://") {
        r
    } else if let Some(r) = low.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    if auth.is_empty() || auth.contains('@') {
        return false;
    }
    if auth.starts_with('[') && is_blocked_ipv6_literal(auth) {
        return false;
    }
    let host = if auth.starts_with('[') {
        auth.split(']').next().unwrap_or("")
    } else {
        auth.split(':').next().unwrap_or("")
    };
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host == "0.0.0.0"
        || host.starts_with("127.")
        || host.starts_with("169.254.")
        || host.starts_with("[::")
        || host.starts_with("[0:0:0:0:0:0:0:1")
        || host.ends_with(".ts.net")
        || is_blocked_numeric_loopback(host)
    {
        return false;
    }
    host.contains('.') && !host.starts_with('.') && !host.ends_with('.')
}

impl ActiveGoalSession {
    /// Initiates a zero-duplicate handoff bundle to an online target node.
    /// Source stays frozen on `pending_transfer` until target ACKs or `ACK_TIMEOUT_MS` expires.
    pub fn initiate_handoff(
        &mut self,
        target: &FleetNodeInfo,
        now_ms: u64,
    ) -> Result<ContinuityBundle, HandoffError> {
        let target_id = super::goal_recipes::sanitize_id(&target.node_id);
        let owner_norm = super::goal_recipes::sanitize_id(&self.owner_node);
        if target_id.is_empty() || target_id == owner_norm {
            return Err(HandoffError::SameNodeNoOp);
        }
        if !target.online {
            return Err(HandoffError::TargetNodeOffline);
        }
        if let Some(ref pt) = self.pending_transfer {
            if now_ms >= pt.started_ms && now_ms.saturating_sub(pt.started_ms) < ACK_TIMEOUT_MS {
                return Err(HandoffError::TransferAlreadyPending);
            }
        }

        let completed_count = self.steps.iter().filter(|s| s.completed).count();
        let pending_steps: Vec<ContinuityStep> = self
            .steps
            .iter()
            .filter(|s| !s.completed)
            .map(|s| ContinuityStep {
                step_id: s.step_id.clone(),
                label: redact_line(&s.label, 72),
                completed: false,
                committing: s.committing,
                native_os_only: s.native_os_only,
            })
            .collect();
        if pending_steps.is_empty() {
            return Err(HandoffError::NoPendingStepsLeft);
        }

        let steps_needing_reground: Vec<String> = pending_steps
            .iter()
            .filter(|s| s.native_os_only.is_some_and(|os| os != target.os))
            .map(|s| s.step_id.clone())
            .collect();
        let has_committing_pending = pending_steps.iter().any(|s| s.committing);

        let sealed_milestones: Vec<String> = self
            .sealed_milestones
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(|m| redact_line(m, 96))
            .collect();
        let active_constraints: Vec<String> = self
            .active_constraints
            .iter()
            .take(8)
            .map(|c| redact_line(c, 96))
            .collect();
        let safe_urls: Vec<String> = self
            .active_urls
            .iter()
            .filter(|u| is_safe_public_http_url(u))
            .take(4)
            .cloned()
            .collect();

        let proposed_epoch = self.lease_epoch.saturating_add(1);
        let approx_bytes = 128
            + self.goal_id.len()
            + pending_steps
                .iter()
                .map(|s| s.step_id.len() + s.label.len() + 24)
                .sum::<usize>()
            + sealed_milestones.iter().map(|m| m.len() + 4).sum::<usize>()
            + active_constraints.iter().map(|c| c.len() + 4).sum::<usize>()
            + safe_urls.iter().map(|u| u.len() + 4).sum::<usize>();
        if approx_bytes > MAX_BUNDLE_BYTES {
            return Err(HandoffError::BundleTooLarge);
        }

        self.pending_transfer = Some(PendingTransfer {
            target_node: target_id.clone(),
            proposed_epoch,
            started_ms: now_ms,
        });

        Ok(ContinuityBundle {
            goal_id: self.goal_id.clone(),
            from_node: self.owner_node.clone(),
            to_node: target_id,
            lease_epoch: proposed_epoch,
            completed_count,
            pending_steps,
            steps_needing_reground,
            sealed_milestones,
            active_constraints,
            safe_urls,
            has_committing_pending,
            palette: if has_committing_pending {
                PaletteToken::PilotViolet
            } else {
                PaletteToken::PilotSky
            },
            approx_bytes,
        })
    }

    pub fn commit_target_ack(
        &mut self,
        acking_node: &str,
        acked_epoch: u64,
        new_os: DeviceOs,
    ) -> Result<(), HandoffError> {
        let Some(pt) = self.pending_transfer.as_ref() else {
            return Err(HandoffError::StaleLeaseEpoch);
        };
        let clean_acking = super::goal_recipes::sanitize_id(acking_node);
        if pt.target_node != clean_acking {
            return Err(HandoffError::NotTargetNode);
        }
        if pt.proposed_epoch != acked_epoch {
            return Err(HandoffError::StaleLeaseEpoch);
        }
        self.owner_node = clean_acking;
        self.owner_os = new_os;
        self.lease_epoch = acked_epoch;
        self.pending_transfer = None;
        Ok(())
    }

    pub fn reclaim_if_timed_out(&mut self, now_ms: u64) -> bool {
        if let Some(ref pt) = self.pending_transfer {
            if now_ms < pt.started_ms || now_ms.saturating_sub(pt.started_ms) >= ACK_TIMEOUT_MS {
                self.pending_transfer = None;
                return true;
            }
        }
        false
    }

    pub fn can_node_execute(&self, node_id: &str, epoch: u64) -> bool {
        self.pending_transfer.is_none()
            && super::goal_recipes::sanitize_id(&self.owner_node)
                == super::goal_recipes::sanitize_id(node_id)
            && self.lease_epoch == epoch
    }

    /// Wire JSON matching `phone/Shared/RemoteQuickControl.swift::RemoteSessionContinuity`.
    pub fn card_json(&self, available_targets: &[String]) -> Value {
        let completed_count = self.steps.iter().filter(|s| s.completed).count();
        let pending_steps: Vec<&ContinuityStep> =
            self.steps.iter().filter(|s| !s.completed).collect();
        let has_committing = pending_steps.iter().any(|s| s.committing);
        let steps_needing_reground: Vec<String> = pending_steps
            .iter()
            .filter(|s| s.native_os_only.is_some_and(|os| os != self.owner_os))
            .map(|s| s.step_id.clone())
            .take(8)
            .collect();
        let safe_urls: Vec<String> = self
            .active_urls
            .iter()
            .filter(|u| is_safe_public_http_url(u))
            .take(4)
            .cloned()
            .collect();
        let targets: Vec<String> = available_targets
            .iter()
            .map(|t| super::goal_recipes::sanitize_id(t))
            .filter(|t| !t.is_empty() && *t != super::goal_recipes::sanitize_id(&self.owner_node))
            .take(6)
            .collect();
        let palette = if has_committing {
            PaletteToken::PilotViolet
        } else {
            PaletteToken::PilotSky
        };
        json!({
            "goal_id": self.goal_id,
            "owner_node": super::goal_recipes::sanitize_id(&self.owner_node),
            "owner_os": self.owner_os.as_wire_str(),
            "lease_epoch": self.lease_epoch,
            "completed_count": completed_count,
            "pending_count": pending_steps.len(),
            "steps_needing_reground": steps_needing_reground,
            "has_committing_pending": has_committing,
            "palette": palette,
            "pending_transfer_target": self.pending_transfer.as_ref().map(|pt| pt.target_node.clone()),
            "safe_urls": safe_urls,
            "available_targets": targets,
        })
    }
}

#[derive(Default)]
pub struct ContinuityHubState {
    pub active: Option<ActiveGoalSession>,
    pub handoffs_initiated: u64,
    pub handoffs_committed: u64,
    pub handoffs_reclaimed: u64,
}

pub fn global_session_continuity() -> &'static Mutex<ContinuityHubState> {
    static STATE: OnceLock<Mutex<ContinuityHubState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(ContinuityHubState::default()))
}

pub fn seed_global_session(session: ActiveGoalSession) {
    if let Ok(mut st) = global_session_continuity().lock() {
        st.active = Some(session);
    }
}

pub fn initiate_global_handoff(
    target: &FleetNodeInfo,
    now_ms: u64,
) -> Result<ContinuityBundle, HandoffError> {
    let mut st = global_session_continuity()
        .lock()
        .map_err(|_| HandoffError::NoActiveSession)?;
    let Some(ref mut sess) = st.active else {
        return Err(HandoffError::NoActiveSession);
    };
    let bundle = sess.initiate_handoff(target, now_ms)?;
    st.handoffs_initiated = st.handoffs_initiated.saturating_add(1);
    Ok(bundle)
}

pub fn commit_global_ack(
    acking_node: &str,
    acked_epoch: u64,
    new_os: DeviceOs,
) -> Result<(), HandoffError> {
    let mut st = global_session_continuity()
        .lock()
        .map_err(|_| HandoffError::NoActiveSession)?;
    let Some(ref mut sess) = st.active else {
        return Err(HandoffError::NoActiveSession);
    };
    sess.commit_target_ack(acking_node, acked_epoch, new_os)?;
    st.handoffs_committed = st.handoffs_committed.saturating_add(1);
    Ok(())
}

pub fn reclaim_global_if_timed_out(now_ms: u64) -> bool {
    let Ok(mut st) = global_session_continuity().lock() else {
        return false;
    };
    let Some(ref mut sess) = st.active else {
        return false;
    };
    let reclaimed = sess.reclaim_if_timed_out(now_ms);
    if reclaimed {
        st.handoffs_reclaimed = st.handoffs_reclaimed.saturating_add(1);
    }
    reclaimed
}

pub fn session_continuity_card_json(available_targets: &[String]) -> Option<Value> {
    let st = global_session_continuity().lock().ok()?;
    st.active.as_ref().map(|s| s.card_json(available_targets))
}

pub fn session_continuity_status_json(available_targets: &[String]) -> Value {
    let Ok(st) = global_session_continuity().lock() else {
        return json!({"active": false});
    };
    let card = st.active.as_ref().map(|s| s.card_json(available_targets));
    json!({
        "active": card.is_some(),
        "card": card,
        "handoffs_initiated": st.handoffs_initiated,
        "handoffs_committed": st.handoffs_committed,
        "handoffs_reclaimed": st.handoffs_reclaimed,
        "max_bundle_bytes": MAX_BUNDLE_BYTES,
        "ack_timeout_ms": ACK_TIMEOUT_MS,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session() -> ActiveGoalSession {
        ActiveGoalSession {
            goal_id: "g-204".into(),
            owner_node: "mac-mini".into(),
            owner_os: DeviceOs::MacOs,
            lease_epoch: 3,
            sealed_milestones: vec![
                "M1: Exported /Users/alex/budget.csv using sk-live-secret123".into(),
            ],
            active_constraints: vec!["Keep formulas intact and finish task-123".into()],
            active_urls: vec![
                "https://docs.example.com/q4".into(),
                "http://127.0.0.1:8000/ui/privacy-wipe".into(),
                "http://0x7f000001:8000/hub/status".into(),
                "http://[0:0:0:0:0:0:0:1]/admin".into(),
                "http://[::ffff:a9fe:a9fe]/latest/meta-data".into(),
                "https://peer.example.ts.net/hub/status".into(),
                "javascript:alert(1)".into(),
            ],
            steps: vec![
                ContinuityStep {
                    step_id: "s1".into(),
                    label: "Open Q4 workbook".into(),
                    completed: true,
                    committing: false,
                    native_os_only: Some(DeviceOs::MacOs),
                },
                ContinuityStep {
                    step_id: "s2".into(),
                    label: "Open Finder folder".into(),
                    completed: false,
                    committing: false,
                    native_os_only: Some(DeviceOs::MacOs),
                },
                ContinuityStep {
                    step_id: "s3".into(),
                    label: "Send final PDF".into(),
                    completed: false,
                    committing: true,
                    native_os_only: None,
                },
            ],
            pending_transfer: None,
        }
    }

    #[test]
    fn enforces_lease_epoch_redaction_ssrf_reground_and_timeout_rollback() {
        let mut sess = sample_session();
        let offline_win = FleetNodeInfo {
            node_id: "windows-rig".into(),
            os: DeviceOs::Windows,
            online: false,
        };
        assert_eq!(
            sess.initiate_handoff(&offline_win, 1_000),
            Err(HandoffError::TargetNodeOffline)
        );
        assert!(sess.can_node_execute("mac-mini", 3));

        let online_win = FleetNodeInfo {
            node_id: "windows-rig".into(),
            os: DeviceOs::Windows,
            online: true,
        };
        let bundle = sess.initiate_handoff(&online_win, 1_000).unwrap();
        assert_eq!(bundle.lease_epoch, 4);
        assert_eq!(bundle.completed_count, 1);
        assert_eq!(bundle.pending_steps.len(), 2);
        assert_eq!(bundle.steps_needing_reground, vec!["s2"]);
        assert!(bundle.has_committing_pending);
        assert_eq!(bundle.palette, PaletteToken::PilotViolet);
        assert_eq!(bundle.safe_urls, vec!["https://docs.example.com/q4"]);
        assert!(!bundle.sealed_milestones[0].contains("/Users/"));
        assert!(!bundle.sealed_milestones[0].contains("sk-live-secret"));
        assert!(bundle.active_constraints[0].contains("task-123"));
        assert!(bundle.approx_bytes <= MAX_BUNDLE_BYTES);
        assert!(!sess.can_node_execute("mac-mini", 3));
        assert!(!sess.can_node_execute("windows-rig", 4));

        assert_eq!(
            sess.commit_target_ack("windows-rig", 3, DeviceOs::Windows),
            Err(HandoffError::StaleLeaseEpoch)
        );
        sess.commit_target_ack("windows-rig", 4, DeviceOs::Windows)
            .unwrap();
        assert!(!sess.can_node_execute("mac-mini", 3));
        assert!(sess.can_node_execute("windows-rig", 4));

        let card = sess.card_json(&["mac-mini".into(), "windows-rig".into()]);
        assert_eq!(card["owner_node"], "windows-rig");
        assert_eq!(card["owner_os"], "Windows");
        assert_eq!(card["palette"], "pilotViolet");
        assert_eq!(card["available_targets"], json!(["mac-mini"]));

        let duo = FleetNodeInfo {
            node_id: "iphone-duo".into(),
            os: DeviceOs::IosDuo,
            online: true,
        };
        let _ = sess.initiate_handoff(&duo, 10_000).unwrap();
        assert!(!sess.reclaim_if_timed_out(12_000));
        assert!(sess.reclaim_if_timed_out(15_001));
        assert!(sess.can_node_execute("windows-rig", 4));
        assert_eq!(
            sess.commit_target_ack("iphone-duo", 5, DeviceOs::IosDuo),
            Err(HandoffError::StaleLeaseEpoch)
        );
    }
}
