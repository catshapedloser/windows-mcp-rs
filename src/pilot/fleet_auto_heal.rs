//! Live Fleet Auto-Heal & 1-Click Reconnect Drawer (`UF-27`).
//!
//! Complements `src/pilot/fleet_health.rs` (`UF-04`/`UF-18`) and matches
//! `phone/Shared/RemoteQuickControl.swift::FleetAutoHealManager` field-for-field:
//! - Classifies 6 peer states: `online_healthy`, `online_version_drift`,
//!   `http_502_daemon_stopped`, `http_401_auth_mismatch`, `offline_timeout`,
//!   and `unjoined_tailnet_host`.
//! - Generates zero-secret copyable OS-specific restart/update/join/reauth
//!   commands (never embeds tokens, secrets, tailnet hostnames, or home paths).
//! - Enforces exponential auto-probe backoff (`30s -> 60s -> 120s -> 300s`),
//!   a `2_000 ms` debounced 1-click manual `Reconnect Now` reset, and a bounded
//!   `<= 64`-peer LRU table.
//! - Uses strict Pip trans Liquid Glass palette tokens only
//!   (`pilotSky`, `pilotViolet`, `pilotRose`).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub const BACKOFF_SCHEDULE_MS: &[u64] = &[30_000, 60_000, 120_000, 300_000];
pub const MANUAL_RECONNECT_DEBOUNCE_MS: u64 = 2_000;
pub const MAX_HEADLINE_CHARS: usize = 68;
pub const MAX_CTA_CHARS: usize = 28;
pub const MAX_TRACKED_PEERS: usize = 64;
const MAX_REPAIR_CMD_CHARS: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PeerOs {
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "windows")]
    Windows,
    #[serde(rename = "linux")]
    Linux,
}

impl PeerOs {
    pub fn parse_str(raw: &str) -> Self {
        let low = raw.trim().to_ascii_lowercase();
        if low.contains("win") {
            Self::Windows
        } else if low.contains("lin") {
            Self::Linux
        } else {
            Self::MacOs
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaletteToken {
    #[serde(rename = "pilotSky")]
    PilotSky,
    #[serde(rename = "pilotViolet")]
    PilotViolet,
    #[serde(rename = "pilotRose")]
    PilotRose,
}

impl PaletteToken {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PilotSky => "pilotSky",
            Self::PilotViolet => "pilotViolet",
            Self::PilotRose => "pilotRose",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerProbeState {
    OnlineHealthy,
    OnlineVersionDrift,
    #[serde(rename = "http_502_daemon_stopped")]
    Http502DaemonStopped,
    #[serde(rename = "http_401_auth_mismatch")]
    Http401AuthMismatch,
    OfflineTimeout,
    UnjoinedTailnetHost,
}

impl PeerProbeState {
    pub fn infer(grade: &str, http_status: Option<u16>, probe_state: Option<&str>) -> Self {
        if let Some(raw) = probe_state {
            match raw.trim().to_ascii_lowercase().as_str() {
                "online_healthy" => return Self::OnlineHealthy,
                "online_version_drift" => return Self::OnlineVersionDrift,
                "http_502_daemon_stopped" => return Self::Http502DaemonStopped,
                "http_401_auth_mismatch" => return Self::Http401AuthMismatch,
                "offline_timeout" => return Self::OfflineTimeout,
                "unjoined_tailnet_host" => return Self::UnjoinedTailnetHost,
                _ => {}
            }
        }
        if let Some(code) = http_status {
            if code == 502 || code == 503 {
                return Self::Http502DaemonStopped;
            }
            if code == 401 || code == 403 {
                return Self::Http401AuthMismatch;
            }
            if code == 0 {
                return Self::OfflineTimeout;
            }
        }
        match grade.trim().to_ascii_lowercase().as_str() {
            "healthy" | "online" | "online_healthy" => Self::OnlineHealthy,
            "version_drift" | "online_version_drift" | "degraded" => Self::OnlineVersionDrift,
            "daemon_stopped" | "http_502_daemon_stopped" | "stopped" => {
                Self::Http502DaemonStopped
            }
            "auth_rejected" | "http_401_auth_mismatch" | "unauthorized" => {
                Self::Http401AuthMismatch
            }
            "unjoined" | "unjoined_tailnet_host" | "not_joined" => Self::UnjoinedTailnetHost,
            _ => Self::OfflineTimeout,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PeerObservation<'a> {
    pub node_id: &'a str,
    pub display_name: &'a str,
    pub os: PeerOs,
    pub state: PeerProbeState,
    pub local_version: Option<&'a str>,
    pub hub_version: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealActionKind {
    NoneReady,
    ReconnectNow,
    CopyRestartCommand,
    CopyUpdateCommand,
    CopyJoinCommand,
    CopyReauthCommand,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetHealCard {
    pub node_id: String,
    pub headline: String,
    pub cta_label: String,
    pub action: HealActionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_command: Option<String>,
    pub palette: PaletteToken,
    pub next_auto_probe_in_ms: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct PeerBackoffState {
    consecutive_failures: u32,
    last_probe_ms: u64,
    last_manual_click_ms: Option<u64>,
}

fn clamp_ascii(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn sanitize_node_id(raw: &str) -> String {
    let cleaned = super::goal_recipes::sanitize_id(raw);
    if cleaned.is_empty() {
        clamp_ascii(raw, 32)
    } else {
        cleaned.chars().take(32).collect()
    }
}

/// Verifies a repair command is pure ASCII, bounded, and strictly free of
/// secrets, bearer tokens, tailnet hostnames, or local user paths.
pub fn is_safe_repair_command(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_REPAIR_CMD_CHARS {
        return false;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii() && (0x20..0x7f).contains(&b))
    {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    for forbidden in [
        ".ts.net",
        "/users/",
        "c:\\users\\",
        "oauth_client_secret",
        "secret=",
        "token=",
        "authorization:",
        "bearer ",
        "sk-",
        "ghp_",
        "aiza",
    ] {
        if low.contains(forbidden) {
            return false;
        }
    }
    true
}

/// Zero-secret OS repair command matching Swift `FleetAutoHealManager.copyCommand`.
pub fn copy_cmd_for(os: PeerOs, action: HealActionKind) -> Option<String> {
    let cmd = match (os, action) {
        (_, HealActionKind::NoneReady | HealActionKind::ReconnectNow) => return None,
        (PeerOs::MacOs, HealActionKind::CopyRestartCommand) => {
            "launchctl kickstart -k gui/$(id -u)/com.windowsmcp.server"
        }
        (PeerOs::Windows, HealActionKind::CopyRestartCommand) => {
            "Start-ScheduledTask -TaskName 'WindowsMCP-Server'"
        }
        (PeerOs::Linux, HealActionKind::CopyRestartCommand) => {
            "systemctl --user restart linux-mcp-rs"
        }
        (PeerOs::MacOs, HealActionKind::CopyUpdateCommand) => {
            "bash ~/.mac-mcp/install-mac.sh --update"
        }
        (PeerOs::Windows, HealActionKind::CopyUpdateCommand) => {
            "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\update-windows.ps1\""
        }
        (PeerOs::Linux, HealActionKind::CopyUpdateCommand) => {
            "bash ~/.linux-mcp/install-linux.sh --update"
        }
        (PeerOs::MacOs, HealActionKind::CopyJoinCommand) => {
            "bash ~/.mac-mcp/install-mac.sh --join <hub-tailscale-url>"
        }
        (PeerOs::Windows, HealActionKind::CopyJoinCommand) => {
            "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\install-windows.ps1\" -Join <hub-tailscale-url>"
        }
        (PeerOs::Linux, HealActionKind::CopyJoinCommand) => {
            "bash ~/.linux-mcp/install-linux.sh --join <hub-tailscale-url>"
        }
        (PeerOs::MacOs, HealActionKind::CopyReauthCommand) => {
            "bash ~/.mac-mcp/install-mac.sh --reauth"
        }
        (PeerOs::Windows, HealActionKind::CopyReauthCommand) => {
            "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\update-windows.ps1\" -Reauth"
        }
        (PeerOs::Linux, HealActionKind::CopyReauthCommand) => {
            "bash ~/.linux-mcp/install-linux.sh --reauth"
        }
    };
    debug_assert!(is_safe_repair_command(cmd));
    Some(cmd.to_owned())
}

pub struct FleetAutoHealManager {
    peers: HashMap<String, PeerBackoffState>,
    latest_cards: HashMap<String, FleetHealCard>,
    pub manual_reconnects_accepted: u64,
    pub manual_reconnects_debounced: u64,
}

impl Default for FleetAutoHealManager {
    fn default() -> Self {
        Self::new()
    }
}

impl FleetAutoHealManager {
    pub fn new() -> Self {
        Self {
            peers: HashMap::new(),
            latest_cards: HashMap::new(),
            manual_reconnects_accepted: 0,
            manual_reconnects_debounced: 0,
        }
    }

    pub fn tracked_peer_count(&self) -> usize {
        self.peers.len()
    }

    pub fn should_auto_probe(&self, node_id: &str, now_ms: u64) -> bool {
        let key = sanitize_node_id(node_id);
        let Some(st) = self.peers.get(&key) else {
            return true;
        };
        if st.consecutive_failures == 0 {
            return true;
        }
        let idx = (st.consecutive_failures.saturating_sub(1) as usize)
            .min(BACKOFF_SCHEDULE_MS.len() - 1);
        let wait = BACKOFF_SCHEDULE_MS[idx];
        now_ms < st.last_probe_ms || now_ms.saturating_sub(st.last_probe_ms) >= wait
    }

    fn ensure_peer_slot(&mut self, key: &str) {
        if self.peers.len() >= MAX_TRACKED_PEERS && !self.peers.contains_key(key) {
            if let Some(oldest) = self
                .peers
                .iter()
                .min_by_key(|(_, st)| st.last_probe_ms)
                .map(|(k, _)| k.clone())
            {
                self.peers.remove(&oldest);
                self.latest_cards.remove(&oldest);
            }
        }
    }

    /// 1-click manual "Reconnect Now" resets backoff safely with 2s anti-spam debounce.
    pub fn request_manual_reconnect(&mut self, node_id: &str, now_ms: u64) -> bool {
        let key = sanitize_node_id(node_id);
        if key.is_empty() {
            return false;
        }
        self.ensure_peer_slot(&key);
        let st = self.peers.entry(key).or_default();
        if let Some(prev) = st.last_manual_click_ms {
            if now_ms >= prev && now_ms.saturating_sub(prev) < MANUAL_RECONNECT_DEBOUNCE_MS {
                self.manual_reconnects_debounced =
                    self.manual_reconnects_debounced.saturating_add(1);
                return false;
            }
        }
        st.last_manual_click_ms = Some(now_ms);
        st.consecutive_failures = 0;
        st.last_probe_ms = 0;
        self.manual_reconnects_accepted = self.manual_reconnects_accepted.saturating_add(1);
        true
    }

    pub fn diagnose(&mut self, obs: &PeerObservation<'_>, now_ms: u64) -> FleetHealCard {
        let safe_id = sanitize_node_id(obs.node_id);
        self.ensure_peer_slot(&safe_id);
        let st = self.peers.entry(safe_id.clone()).or_default();
        let healthy = matches!(
            obs.state,
            PeerProbeState::OnlineHealthy | PeerProbeState::OnlineVersionDrift
        );
        if healthy {
            st.consecutive_failures = 0;
            st.last_probe_ms = now_ms;
        } else {
            st.consecutive_failures = st.consecutive_failures.saturating_add(1);
            st.last_probe_ms = now_ms;
        }

        let next_auto_probe_in_ms = if st.consecutive_failures == 0 {
            BACKOFF_SCHEDULE_MS[0]
        } else {
            let idx = (st.consecutive_failures.saturating_sub(1) as usize)
                .min(BACKOFF_SCHEDULE_MS.len() - 1);
            BACKOFF_SCHEDULE_MS[idx]
        };

        let raw_name = clamp_ascii(obs.display_name, 22);
        let name = if raw_name.is_empty() {
            safe_id.clone()
        } else {
            raw_name
        };
        let raw_loc = clamp_ascii(obs.local_version.unwrap_or("older"), 14);
        let loc_ver = if raw_loc.is_empty() {
            "older".to_owned()
        } else {
            raw_loc
        };
        let raw_hub = clamp_ascii(obs.hub_version, 14);
        let hub_ver = if raw_hub.is_empty() {
            "newer".to_owned()
        } else {
            raw_hub
        };

        let (headline, cta, action, palette) = match obs.state {
            PeerProbeState::OnlineHealthy => (
                format!("{name} is online and ready"),
                "Ready",
                HealActionKind::NoneReady,
                PaletteToken::PilotSky,
            ),
            PeerProbeState::OnlineVersionDrift => (
                format!("{name} is on {loc_ver} (Hub is {hub_ver})"),
                "Copy Update",
                HealActionKind::CopyUpdateCommand,
                PaletteToken::PilotViolet,
            ),
            PeerProbeState::Http502DaemonStopped => (
                format!("{name} is awake but Pilot helper stopped (502)"),
                "Copy Restart",
                HealActionKind::CopyRestartCommand,
                PaletteToken::PilotRose,
            ),
            PeerProbeState::Http401AuthMismatch => (
                format!("{name} needs fresh Hub pairing (401)"),
                "Copy Re-Pair",
                HealActionKind::CopyReauthCommand,
                PaletteToken::PilotRose,
            ),
            PeerProbeState::OfflineTimeout => (
                format!("{name} looks asleep or offline right now"),
                "Reconnect Now",
                HealActionKind::ReconnectNow,
                PaletteToken::PilotViolet,
            ),
            PeerProbeState::UnjoinedTailnetHost => (
                format!("{name} is on Tailscale but not joined to Hub yet"),
                "Copy Join Command",
                HealActionKind::CopyJoinCommand,
                PaletteToken::PilotSky,
            ),
        };

        let card = FleetHealCard {
            node_id: safe_id.clone(),
            headline: clamp_ascii(&headline, MAX_HEADLINE_CHARS),
            cta_label: clamp_ascii(cta, MAX_CTA_CHARS),
            action,
            copy_command: copy_cmd_for(obs.os, action),
            palette,
            next_auto_probe_in_ms,
        };
        self.latest_cards.insert(safe_id, card.clone());
        card
    }

    pub fn cards_sorted(&self) -> Vec<FleetHealCard> {
        let mut cards: Vec<FleetHealCard> = self.latest_cards.values().cloned().collect();
        cards.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        cards
    }

    pub fn clear(&mut self) {
        self.peers.clear();
        self.latest_cards.clear();
    }
}

static GLOBAL_FLEET_HEAL: OnceLock<Mutex<FleetAutoHealManager>> = OnceLock::new();

pub fn global_fleet_heal() -> &'static Mutex<FleetAutoHealManager> {
    GLOBAL_FLEET_HEAL.get_or_init(|| Mutex::new(FleetAutoHealManager::new()))
}

pub fn diagnose_global_peer(obs: &PeerObservation<'_>, now_ms: u64) -> FleetHealCard {
    if let Ok(mut mgr) = global_fleet_heal().lock() {
        return mgr.diagnose(obs, now_ms);
    }
    FleetAutoHealManager::new().diagnose(obs, now_ms)
}

pub fn request_global_manual_reconnect(node_id: &str, now_ms: u64) -> (bool, bool) {
    if let Ok(mut mgr) = global_fleet_heal().lock() {
        let accepted = mgr.request_manual_reconnect(node_id, now_ms);
        let ready = mgr.should_auto_probe(node_id, now_ms);
        return (accepted, ready);
    }
    (false, false)
}

pub fn clear_global_fleet_heal() {
    if let Ok(mut mgr) = global_fleet_heal().lock() {
        mgr.clear();
    }
}

/// Synchronizes Hub fleet health rows into `FleetHealCard` wire records
/// without leaking any raw URLs, secrets, or tailnet domains.
pub fn sync_global_from_fleet_rows(rows: &[Value], hub_version: &str, now_ms: u64) -> Vec<FleetHealCard> {
    if rows.is_empty() {
        return global_fleet_heal()
            .lock()
            .map(|m| m.cards_sorted())
            .unwrap_or_default();
    }
    if let Ok(mut mgr) = global_fleet_heal().lock() {
        for row in rows.iter().take(MAX_TRACKED_PEERS) {
            let name = row["name"].as_str().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let os = PeerOs::parse_str(row["os"].as_str().unwrap_or("macos"));
            let grade = row["grade"].as_str().unwrap_or("host_offline");
            let http_status = row["http_status"].as_u64().map(|n| n as u16);
            let probe_state = row["probe_state"].as_str();
            let state = PeerProbeState::infer(grade, http_status, probe_state);
            let local_version = row["version"].as_str();
            let obs = PeerObservation {
                node_id: name,
                display_name: name,
                os,
                state,
                local_version,
                hub_version,
            };
            let _ = mgr.diagnose(&obs, now_ms);
        }
        return mgr.cards_sorted();
    }
    Vec::new()
}

pub fn fleet_auto_heal_cards_json() -> Vec<Value> {
    let cards = global_fleet_heal()
        .lock()
        .map(|m| m.cards_sorted())
        .unwrap_or_default();
    cards
        .into_iter()
        .filter_map(|c| serde_json::to_value(c).ok())
        .collect()
}

pub fn fleet_auto_heal_status_json() -> Value {
    if let Ok(mgr) = global_fleet_heal().lock() {
        let cards = mgr.cards_sorted();
        let needs_attention = cards
            .iter()
            .filter(|c| c.action != HealActionKind::NoneReady)
            .count();
        return json!({
            "tracked_peers": mgr.tracked_peer_count(),
            "max_tracked_peers": MAX_TRACKED_PEERS,
            "needs_attention": needs_attention,
            "manual_reconnects_accepted": mgr.manual_reconnects_accepted,
            "manual_reconnects_debounced": mgr.manual_reconnects_debounced,
            "backoff_schedule_ms": BACKOFF_SCHEDULE_MS,
            "manual_debounce_ms": MANUAL_RECONNECT_DEBOUNCE_MS,
            "cards": cards,
        });
    }
    json!({
        "tracked_peers": 0,
        "max_tracked_peers": MAX_TRACKED_PEERS,
        "needs_attention": 0,
        "cards": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_heal_taxonomy_backoff_manual_reset_and_zero_secrets() {
        let mut mgr = FleetAutoHealManager::new();

        let mbp = PeerObservation {
            node_id: "laptop-mac",
            display_name: "Mac Laptop",
            os: PeerOs::MacOs,
            state: PeerProbeState::Http502DaemonStopped,
            local_version: Some("0.84.0"),
            hub_version: "0.88.0",
        };
        let c1 = mgr.diagnose(&mbp, 1_000);
        assert_eq!(c1.action, HealActionKind::CopyRestartCommand);
        assert_eq!(c1.palette, PaletteToken::PilotRose);
        assert_eq!(c1.next_auto_probe_in_ms, 30_000);
        assert!(!mgr.should_auto_probe("laptop-mac", 20_000));
        assert!(mgr.should_auto_probe("laptop-mac", 31_000));

        let c2 = mgr.diagnose(&mbp, 31_000);
        assert_eq!(c2.next_auto_probe_in_ms, 60_000);
        let c3 = mgr.diagnose(&mbp, 91_000);
        assert_eq!(c3.next_auto_probe_in_ms, 120_000);
        let c4 = mgr.diagnose(&mbp, 211_000);
        assert_eq!(c4.next_auto_probe_in_ms, 300_000);
        let c5 = mgr.diagnose(&mbp, 511_000);
        assert_eq!(c5.next_auto_probe_in_ms, 300_000);

        // Manual Reconnect Now resets backoff immediately + 2s debounce
        assert!(mgr.request_manual_reconnect("laptop-mac", 512_000));
        assert!(mgr.should_auto_probe("laptop-mac", 512_001));
        assert!(!mgr.request_manual_reconnect("laptop-mac", 513_000));
        assert!(mgr.request_manual_reconnect("laptop-mac", 514_000));

        // Unjoined Windows host -> CopyJoinCommand matching Swift wire format
        let rig = PeerObservation {
            node_id: "win-workstation",
            display_name: "Gaming PC",
            os: PeerOs::Windows,
            state: PeerProbeState::UnjoinedTailnetHost,
            local_version: None,
            hub_version: "0.88.0",
        };
        let cj = mgr.diagnose(&rig, 515_000);
        assert_eq!(cj.action, HealActionKind::CopyJoinCommand);
        assert_eq!(cj.palette, PaletteToken::PilotSky);
        let cmd = cj.copy_command.as_deref().unwrap();
        assert!(is_safe_repair_command(cmd));
        assert!(cmd.contains("install-windows.ps1"));

        // Version drift + 401 auth mismatch + offline timeout
        let drift = mgr.diagnose(
            &PeerObservation {
                node_id: "linux-box",
                display_name: "Linux Box",
                os: PeerOs::Linux,
                state: PeerProbeState::OnlineVersionDrift,
                local_version: Some("0.85.0"),
                hub_version: "0.88.0",
            },
            516_000,
        );
        assert_eq!(drift.action, HealActionKind::CopyUpdateCommand);
        assert_eq!(drift.palette, PaletteToken::PilotViolet);

        let auth = mgr.diagnose(
            &PeerObservation {
                node_id: "win-laptop",
                display_name: "Windows Laptop",
                os: PeerOs::Windows,
                state: PeerProbeState::Http401AuthMismatch,
                local_version: Some("0.88.0"),
                hub_version: "0.88.0",
            },
            517_000,
        );
        assert_eq!(auth.action, HealActionKind::CopyReauthCommand);
        assert_eq!(auth.palette, PaletteToken::PilotRose);

        let off = mgr.diagnose(
            &PeerObservation {
                node_id: "sleep-node",
                display_name: "Studio Mac",
                os: PeerOs::MacOs,
                state: PeerProbeState::OfflineTimeout,
                local_version: None,
                hub_version: "0.88.0",
            },
            518_000,
        );
        assert_eq!(off.action, HealActionKind::ReconnectNow);
        assert_eq!(off.copy_command, None);
        assert_eq!(off.palette, PaletteToken::PilotViolet);

        // Verify all generated repair commands pass zero-secret safety check
        for os in [PeerOs::MacOs, PeerOs::Windows, PeerOs::Linux] {
            for act in [
                HealActionKind::CopyRestartCommand,
                HealActionKind::CopyUpdateCommand,
                HealActionKind::CopyJoinCommand,
                HealActionKind::CopyReauthCommand,
            ] {
                let c = copy_cmd_for(os, act).expect("repair command");
                assert!(is_safe_repair_command(&c), "unsafe command: {c}");
            }
        }
        assert!(!is_safe_repair_command("curl https://node.example.ts.net/api"));
        assert!(!is_safe_repair_command("cat /Users/alex/.mac-mcp/config.toml"));
        assert!(!is_safe_repair_command("run --token=abc123"));
    }

    #[test]
    fn tracked_peers_lru_respects_64_peer_cap() {
        let mut mgr = FleetAutoHealManager::new();
        for i in 0..80u64 {
            let id = format!("peer-{i:02}");
            let _ = mgr.diagnose(
                &PeerObservation {
                    node_id: &id,
                    display_name: &id,
                    os: PeerOs::Linux,
                    state: PeerProbeState::OnlineHealthy,
                    local_version: Some("0.88.0"),
                    hub_version: "0.88.0",
                },
                1_000 + i,
            );
        }
        assert_eq!(mgr.tracked_peer_count(), MAX_TRACKED_PEERS);
        assert_eq!(mgr.cards_sorted().len(), MAX_TRACKED_PEERS);
    }

    #[test]
    fn wire_json_matches_swift_remote_fleet_heal_card_fields() {
        let mut mgr = FleetAutoHealManager::new();
        let card = mgr.diagnose(
            &PeerObservation {
                node_id: "macbook",
                display_name: "MacBook Pro",
                os: PeerOs::MacOs,
                state: PeerProbeState::Http502DaemonStopped,
                local_version: Some("0.87.0"),
                hub_version: "0.88.0",
            },
            4_000,
        );
        let v = serde_json::to_value(&card).unwrap();
        assert_eq!(v["node_id"], "macbook");
        assert_eq!(v["action"], "copy_restart_command");
        assert_eq!(v["palette"], "pilotRose");
        assert_eq!(v["cta_label"], "Copy Restart");
        assert_eq!(v["next_auto_probe_in_ms"], 30_000);
        assert!(v["copy_command"]
            .as_str()
            .unwrap()
            .contains("com.windowsmcp.server"));
        assert_eq!(card.palette.as_str(), "pilotRose");
    }
}
