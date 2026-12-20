//! Cross-Device Fleet Health, Live TCC, Version-Drift Classifier (`UF-04`),
//! and Multi-Machine Fleet Job Handoff Drawer (`UF-18`).
//!
//! Pure-std deterministic classifier, live peer drawer builder, and fail-closed
//! job handoff target selector shared across `/hub/status`, `/ui/fleet`,
//! `/ui/diagnostics`, `Hub::computers()`, and Companion `DevicesPage`.

#![forbid(unsafe_code)]

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_start_matches('v');
        let core = s.split('-').next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        Some(Self { major, minor, patch })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeOs {
    MacOs,
    Windows,
    Linux,
}

impl NodeOs {
    pub fn parse(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.contains("win") {
            Self::Windows
        } else if lower.contains("linux") {
            Self::Linux
        } else {
            Self::MacOs
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReachState {
    Online,
    HttpError(u16),
    Timeout,
    Unauthorized,
}

impl ReachState {
    pub fn from_hub_status(state_word: &str, err: Option<&str>) -> Self {
        match state_word {
            "online" => Self::Online,
            "unauthorized" => Self::Unauthorized,
            _ => {
                if let Some(e) = err {
                    if let Some(rest) = e.strip_prefix("HTTP ") {
                        if let Ok(code) = rest.trim().parse::<u16>() {
                            return Self::HttpError(code);
                        }
                    }
                }
                Self::Timeout
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpokeTelemetry {
    pub name: String,
    pub os: NodeOs,
    pub reach: ReachState,
    pub version: Option<String>,
    pub latency_ms: Option<u64>,
    pub accessibility_granted: Option<bool>,
    pub screen_recording_granted: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthGrade {
    Healthy,
    VersionDrift,
    TccDegraded,
    DaemonStopped,
    HostOffline,
    AuthRejected,
}

impl HealthGrade {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::VersionDrift => "version_drift",
            Self::TccDegraded => "tcc_degraded",
            Self::DaemonStopped => "daemon_stopped",
            Self::HostOffline => "host_offline",
            Self::AuthRejected => "auth_rejected",
        }
    }

    /// Liquid Glass trans-palette semantic token (zero yellow/amber).
    pub const fn palette_token(self) -> &'static str {
        match self {
            Self::Healthy => "pilotSky",
            Self::VersionDrift => "pilotViolet",
            Self::TccDegraded | Self::DaemonStopped | Self::HostOffline | Self::AuthRejected => {
                "pilotRose"
            }
        }
    }

    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::Healthy => 1,
            Self::VersionDrift => 2,
            Self::TccDegraded => 3,
            Self::DaemonStopped => 4,
            Self::HostOffline => 5,
            Self::AuthRejected => 6,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PeerOs {
    MacOs,
    Windows,
    Linux,
    Ios,
}

impl PeerOs {
    pub fn parse(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.contains("ios") || lower.contains("iphone") || lower.contains("ipad") {
            Self::Ios
        } else if lower.contains("win") {
            Self::Windows
        } else if lower.contains("linux") {
            Self::Linux
        } else {
            Self::MacOs
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
            Self::Ios => "iOS",
        }
    }
}

impl From<NodeOs> for PeerOs {
    fn from(os: NodeOs) -> Self {
        match os {
            NodeOs::MacOs => Self::MacOs,
            NodeOs::Windows => Self::Windows,
            NodeOs::Linux => Self::Linux,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FleetPeerInput {
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    pub is_hub: bool,
    pub grade: HealthGrade,
    pub version: Option<String>,
    pub latency_ms: Option<u64>,
    pub active_jobs: u8,
    pub gui_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FleetPeerCard {
    pub id: String,
    pub name: String,
    pub os: &'static str,
    pub is_hub: bool,
    pub grade: &'static str,
    pub palette: &'static str,
    pub badge_line: String,
    pub can_accept_gui_job: bool,
    pub can_accept_bg_job: bool,
    pub repair_command: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FleetDrawerSnapshot {
    pub hub_version: String,
    pub online_count: usize,
    pub drift_count: usize,
    pub offline_count: usize,
    pub cards: Vec<FleetPeerCard>,
}

impl FleetDrawerSnapshot {
    pub fn to_json(&self) -> Value {
        let cards: Vec<Value> = self
            .cards
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "name": c.name,
                    "os": c.os,
                    "is_hub": c.is_hub,
                    "grade": c.grade,
                    "palette": c.palette,
                    "badge_line": c.badge_line,
                    "can_accept_gui_job": c.can_accept_gui_job,
                    "can_accept_bg_job": c.can_accept_bg_job,
                    "repair_command": c.repair_command,
                })
            })
            .collect();
        json!({
            "hub_version": self.hub_version,
            "online_count": self.online_count,
            "drift_count": self.drift_count,
            "offline_count": self.offline_count,
            "cards": cards,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffDecision {
    Dispatch {
        peer_id: String,
        fell_back_to_hub: bool,
        note: String,
    },
    BlockedWithRepair {
        peer_id: String,
        reason: &'static str,
        repair_command: Option<&'static str>,
    },
}

impl HandoffDecision {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Dispatch {
                peer_id,
                fell_back_to_hub,
                note,
            } => json!({
                "decision": "dispatch",
                "peer_id": peer_id,
                "fell_back_to_hub": fell_back_to_hub,
                "note": note,
            }),
            Self::BlockedWithRepair {
                peer_id,
                reason,
                repair_command,
            } => json!({
                "decision": "blocked_with_repair",
                "peer_id": peer_id,
                "reason": reason,
                "repair_command": repair_command,
            }),
        }
    }
}

pub fn repair_cmd_for(os: PeerOs, grade: HealthGrade) -> Option<&'static str> {
    match grade {
        HealthGrade::Healthy => None,
        HealthGrade::VersionDrift => Some(match os {
            PeerOs::MacOs => update_command_for(NodeOs::MacOs),
            PeerOs::Windows => update_command_for(NodeOs::Windows),
            PeerOs::Linux => update_command_for(NodeOs::Linux),
            PeerOs::Ios => "Update CircuitPaw Pilot from TestFlight / Xcode",
        }),
        HealthGrade::DaemonStopped => Some(match os {
            PeerOs::MacOs => update_command_for(NodeOs::MacOs),
            PeerOs::Windows => "Start-ScheduledTask -TaskName 'WindowsMCP-Server'",
            PeerOs::Linux => "systemctl --user restart linux-mcp-rs",
            PeerOs::Ios => "Open CircuitPaw Pilot on iPhone to reconnect",
        }),
        HealthGrade::TccDegraded => Some(match os {
            PeerOs::MacOs => "Grant Accessibility and Screen Recording in System Settings",
            _ => "Run --ready-check on target device",
        }),
        HealthGrade::HostOffline => Some(match os {
            PeerOs::Windows => "Wake Windows device (hourly auto-update runs on wake)",
            PeerOs::MacOs => "Wake Mac peer or check Tailscale connection",
            PeerOs::Linux => "Check Linux host power and Tailscale daemon",
            PeerOs::Ios => "Unlock iPhone with Tailscale connected",
        }),
        HealthGrade::AuthRejected => Some("Re-sync Tailscale/OAuth pairing from Hub settings"),
    }
}

fn clamp_chars(s: &str, max_c: usize) -> String {
    if s.chars().count() <= max_c {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_c.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn slug_peer_id(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-').to_owned();
    if trimmed.is_empty() {
        "peer".into()
    } else {
        trimmed
    }
}

/// Builds a deterministically sorted live peer health/update drawer snapshot (`UF-18`).
/// Sort order: Hub first -> Healthy -> VersionDrift -> TccDegraded -> DaemonStopped ->
/// HostOffline -> AuthRejected, then lower active_jobs, then name.
pub fn build_fleet_drawer(hub_version: &str, peers: &[FleetPeerInput]) -> FleetDrawerSnapshot {
    let mut sorted: Vec<&FleetPeerInput> = peers.iter().collect();
    sorted.sort_by(|a, b| {
        b.is_hub
            .cmp(&a.is_hub)
            .then_with(|| a.grade.sort_rank().cmp(&b.grade.sort_rank()))
            .then_with(|| a.active_jobs.cmp(&b.active_jobs))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut online_count = 0usize;
    let mut drift_count = 0usize;
    let mut offline_count = 0usize;

    let cards = sorted
        .into_iter()
        .map(|p| {
            let is_online = matches!(
                p.grade,
                HealthGrade::Healthy | HealthGrade::VersionDrift | HealthGrade::TccDegraded
            );
            if is_online {
                online_count += 1;
            } else {
                offline_count += 1;
            }
            if p.grade == HealthGrade::VersionDrift {
                drift_count += 1;
            }
            let ver = p.version.as_deref().filter(|v| !v.is_empty()).unwrap_or("?");
            let state_tag = match p.grade {
                HealthGrade::Healthy => {
                    if let Some(ms) = p.latency_ms {
                        format!("v{ver} | {ms}ms")
                    } else {
                        format!("v{ver} | Ready")
                    }
                }
                HealthGrade::VersionDrift => format!("v{ver} -> v{hub_version} update"),
                HealthGrade::TccDegraded => format!("v{ver} | TCC needed"),
                HealthGrade::DaemonStopped => format!("v{ver} | Daemon stopped"),
                HealthGrade::HostOffline => format!("v{ver} | Offline"),
                HealthGrade::AuthRejected => "Auth needed".into(),
            };
            let load = if p.active_jobs > 0 {
                format!(" | {} active", p.active_jobs)
            } else {
                String::new()
            };
            let raw = format!("{}: {state_tag}{load}", p.name);
            let can_accept_bg_job = is_online;
            let can_accept_gui_job =
                is_online && p.gui_ready && p.grade != HealthGrade::TccDegraded;
            FleetPeerCard {
                id: p.id.clone(),
                name: p.name.clone(),
                os: p.os.as_str(),
                is_hub: p.is_hub,
                grade: p.grade.as_str(),
                palette: p.grade.palette_token(),
                badge_line: clamp_chars(&raw, 64),
                can_accept_gui_job,
                can_accept_bg_job,
                repair_command: repair_cmd_for(p.os, p.grade),
            }
        })
        .collect();

    FleetDrawerSnapshot {
        hub_version: hub_version.to_owned(),
        online_count,
        drift_count,
        offline_count,
        cards,
    }
}

/// Fail-closed multi-machine job handoff router (`UF-18`).
/// Never silently redirects a targeted peer job to another machine unless
/// `allow_hub_fallback == true` and the Hub itself is eligible.
pub fn select_handoff_target(
    snapshot: &FleetDrawerSnapshot,
    requested_peer_id: Option<&str>,
    needs_gui: bool,
    allow_hub_fallback: bool,
) -> HandoffDecision {
    let eligible = |c: &FleetPeerCard| {
        if needs_gui {
            c.can_accept_gui_job
        } else {
            c.can_accept_bg_job
        }
    };

    if let Some(req_id) = requested_peer_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(card) = snapshot
            .cards
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(req_id) || c.name.eq_ignore_ascii_case(req_id))
        {
            if eligible(card) {
                return HandoffDecision::Dispatch {
                    peer_id: card.id.clone(),
                    fell_back_to_hub: false,
                    note: format!("dispatched to {}", card.name),
                };
            }
            if allow_hub_fallback {
                if let Some(hub) = snapshot.cards.iter().find(|c| c.is_hub && eligible(c)) {
                    return HandoffDecision::Dispatch {
                        peer_id: hub.id.clone(),
                        fell_back_to_hub: true,
                        note: format!("{} unavailable; fell back to {}", card.name, hub.name),
                    };
                }
            }
            return HandoffDecision::BlockedWithRepair {
                peer_id: card.id.clone(),
                reason: if needs_gui && card.can_accept_bg_job {
                    "target_peer_gui_unavailable"
                } else {
                    "target_peer_offline_or_stopped"
                },
                repair_command: card.repair_command,
            };
        }
        return HandoffDecision::BlockedWithRepair {
            peer_id: req_id.to_owned(),
            reason: "unknown_peer_id",
            repair_command: None,
        };
    }

    if let Some(best) = snapshot.cards.iter().find(|c| eligible(c)) {
        HandoffDecision::Dispatch {
            peer_id: best.id.clone(),
            fell_back_to_hub: false,
            note: format!("auto-selected {}", best.name),
        }
    } else {
        HandoffDecision::BlockedWithRepair {
            peer_id: "fleet".into(),
            reason: "no_eligible_peer_available",
            repair_command: snapshot.cards.first().and_then(|c| c.repair_command),
        }
    }
}

/// Converts a live `Hub::fleet_cache_json()` payload (or standalone local node
/// state when running without `[hub]`) into a `FleetDrawerSnapshot` using
/// `diagnose_spoke` so all six health states stay single-source-of-truth.
pub fn build_drawer_from_hub_cache(
    hub_version: &str,
    local_computer: &str,
    fleet_cache: Option<&Value>,
    local_tcc: (Option<bool>, Option<bool>),
) -> FleetDrawerSnapshot {
    let mut peers = Vec::new();
    if let Some(nodes) = fleet_cache
        .and_then(|v| v.get("nodes"))
        .and_then(|v| v.as_array())
    {
        for row in nodes {
            let name = row
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            let role = row.get("role").and_then(|v| v.as_str()).unwrap_or("spoke");
            let is_hub = role.eq_ignore_ascii_case("hub");
            let os_raw = row.get("os").and_then(|v| v.as_str()).unwrap_or("macOS");
            let peer_os = PeerOs::parse(os_raw);
            let node_os = NodeOs::parse(os_raw);
            let status_word = row.get("status").and_then(|v| v.as_str()).unwrap_or("offline");
            let err = row.get("error").and_then(|v| v.as_str());
            let version = row
                .get("version")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            let latency_ms = row.get("latency_ms").and_then(|v| v.as_u64());
            let (acc, scr) = if is_hub {
                local_tcc
            } else {
                (
                    row.get("accessibility").and_then(|v| v.as_bool()),
                    row.get("screen_recording").and_then(|v| v.as_bool()),
                )
            };
            let diag = diagnose_spoke(
                hub_version,
                &SpokeTelemetry {
                    name: name.clone(),
                    os: node_os,
                    reach: ReachState::from_hub_status(status_word, err),
                    version: version.clone(),
                    latency_ms,
                    accessibility_granted: acc,
                    screen_recording_granted: scr,
                },
            );
            let id = row
                .get("aliases")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| slug_peer_id(&name));
            peers.push(FleetPeerInput {
                id,
                name,
                os: peer_os,
                is_hub,
                grade: diag.grade,
                version,
                latency_ms,
                active_jobs: 0,
                gui_ready: diag.gui_ready,
            });
        }
    }
    if peers.is_empty() {
        let local_os = crate::hub::local_os();
        let diag = diagnose_spoke(
            hub_version,
            &SpokeTelemetry {
                name: local_computer.to_owned(),
                os: NodeOs::parse(local_os),
                reach: ReachState::Online,
                version: Some(hub_version.to_owned()),
                latency_ms: Some(0),
                accessibility_granted: local_tcc.0,
                screen_recording_granted: local_tcc.1,
            },
        );
        peers.push(FleetPeerInput {
            id: slug_peer_id(local_computer),
            name: local_computer.to_owned(),
            os: PeerOs::parse(local_os),
            is_hub: true,
            grade: diag.grade,
            version: Some(hub_version.to_owned()),
            latency_ms: Some(0),
            active_jobs: 0,
            gui_ready: diag.gui_ready,
        });
    }
    build_fleet_drawer(hub_version, &peers)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpokeDiagnosis {
    pub grade: HealthGrade,
    pub gui_ready: bool,
    pub badge_line: String,
    pub fix_hint: Option<&'static str>,
}

pub fn update_command_for(os: NodeOs) -> &'static str {
    match os {
        NodeOs::MacOs => "bash ~/.mac-mcp/install-mac.sh --update",
        NodeOs::Windows => {
            "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\update-windows.ps1\""
        }
        NodeOs::Linux => "bash ~/.linux-mcp/install-linux.sh --update",
    }
}

pub fn diagnose_spoke(hub_version: &str, spoke: &SpokeTelemetry) -> SpokeDiagnosis {
    let hub_v = SemVer::parse(hub_version);
    let sp_v = spoke.version.as_deref().and_then(SemVer::parse);
    let ver_str = spoke
        .version
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("unknown");

    match spoke.reach {
        ReachState::Unauthorized => SpokeDiagnosis {
            grade: HealthGrade::AuthRejected,
            gui_ready: false,
            badge_line: format!("{}: auth rejected (API key mismatch)", spoke.name),
            fix_hint: Some("Re-pair spoke API key with hub."),
        },
        ReachState::HttpError(502 | 503) => SpokeDiagnosis {
            grade: HealthGrade::DaemonStopped,
            gui_ready: false,
            badge_line: format!(
                "{}: daemon stopped (HTTP 502, last v{ver_str})",
                spoke.name
            ),
            fix_hint: Some(match spoke.os {
                NodeOs::MacOs => update_command_for(NodeOs::MacOs),
                NodeOs::Windows => update_command_for(NodeOs::Windows),
                NodeOs::Linux => "systemctl --user restart linux-mcp-rs",
            }),
        },
        ReachState::HttpError(code) => SpokeDiagnosis {
            grade: HealthGrade::HostOffline,
            gui_ready: false,
            badge_line: format!(
                "{}: unreachable (HTTP {code}, last v{ver_str})",
                spoke.name
            ),
            fix_hint: Some("Check spoke daemon logs and Tailscale serve route."),
        },
        ReachState::Timeout => SpokeDiagnosis {
            grade: HealthGrade::HostOffline,
            gui_ready: false,
            badge_line: format!("{}: offline (timeout, last v{ver_str})", spoke.name),
            fix_hint: Some("Wake device or send Wake-on-LAN; auto-updater runs on wake."),
        },
        ReachState::Online => {
            let lat = spoke
                .latency_ms
                .map(|m| format!("{m} ms"))
                .unwrap_or_else(|| "local".into());
            // macOS TCC readiness outranks version drift because missing Accessibility blocks GUI actions.
            if spoke.os == NodeOs::MacOs {
                let acc_bad = spoke.accessibility_granted == Some(false);
                let scr_bad = spoke.screen_recording_granted == Some(false);
                if acc_bad || scr_bad {
                    let missing = match (acc_bad, scr_bad) {
                        (true, true) => "Accessibility + Screen Recording",
                        (true, false) => "Accessibility",
                        (false, true) => "Screen Recording",
                        _ => "",
                    };
                    return SpokeDiagnosis {
                        grade: HealthGrade::TccDegraded,
                        gui_ready: false,
                        badge_line: format!(
                            "{}: online v{ver_str} ({lat}) [TCC MISSING: {missing}]",
                            spoke.name
                        ),
                        fix_hint: Some(
                            "Re-sign with preserved local signing authority or toggle TCC in System Settings.",
                        ),
                    };
                }
            }
            if let (Some(hv), Some(sv)) = (hub_v, sp_v) {
                if sv < hv {
                    return SpokeDiagnosis {
                        grade: HealthGrade::VersionDrift,
                        gui_ready: true,
                        badge_line: format!(
                            "{}: online v{ver_str} ({lat}) [VERSION DRIFT vs hub v{hub_version}]",
                            spoke.name
                        ),
                        fix_hint: Some(update_command_for(spoke.os)),
                    };
                }
            }
            SpokeDiagnosis {
                grade: HealthGrade::Healthy,
                gui_ready: true,
                badge_line: format!("{}: online v{ver_str} ({lat}) [OK]", spoke.name),
                fix_hint: None,
            }
        }
    }
}

/// Picks the healthiest GUI-ready node matching `need_os` (if specified), preferring
/// `Healthy > VersionDrift` and lower latency, never routing to `TccDegraded` or offline nodes.
pub fn pick_best_gui_spoke<'a>(
    hub_version: &str,
    spokes: &'a [SpokeTelemetry],
    need_os: Option<NodeOs>,
) -> Option<&'a str> {
    spokes
        .iter()
        .filter(|s| need_os.map_or(true, |o| s.os == o))
        .filter_map(|s| {
            let d = diagnose_spoke(hub_version, s);
            if !d.gui_ready {
                return None;
            }
            let tier = match d.grade {
                HealthGrade::Healthy => 0u8,
                HealthGrade::VersionDrift => 1u8,
                _ => 2u8,
            };
            Some((tier, s.latency_ms.unwrap_or(u64::MAX), s.name.as_str()))
        })
        .min_by_key(|&(tier, lat, _)| (tier, lat))
        .map(|(_, _, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_all_six_fleet_states_and_tcc_outranks_drift() {
        let hub_v = "0.70.0";
        let healthy = SpokeTelemetry {
            name: "Mac mini".into(),
            os: NodeOs::MacOs,
            reach: ReachState::Online,
            version: Some("0.70.0".into()),
            latency_ms: Some(0),
            accessibility_granted: Some(true),
            screen_recording_granted: Some(true),
        };
        let mbp_502 = SpokeTelemetry {
            name: "MacBook Pro".into(),
            os: NodeOs::MacOs,
            reach: ReachState::from_hub_status("offline", Some("HTTP 502")),
            version: Some("0.24.0".into()),
            latency_ms: None,
            accessibility_granted: None,
            screen_recording_granted: None,
        };
        let win_off = SpokeTelemetry {
            name: "Windows laptop".into(),
            os: NodeOs::Windows,
            reach: ReachState::from_hub_status("offline", Some("no answer")),
            version: Some("0.64.0".into()),
            latency_ms: None,
            accessibility_granted: None,
            screen_recording_granted: None,
        };
        let tcc_and_drift = SpokeTelemetry {
            name: "Mac Studio".into(),
            os: NodeOs::MacOs,
            reach: ReachState::Online,
            version: Some("0.65.0".into()),
            latency_ms: Some(2),
            accessibility_granted: Some(false),
            screen_recording_granted: Some(true),
        };
        let drift_only = SpokeTelemetry {
            name: "MacBook Air".into(),
            os: NodeOs::MacOs,
            reach: ReachState::Online,
            version: Some("0.68.0".into()),
            latency_ms: Some(8),
            accessibility_granted: Some(true),
            screen_recording_granted: Some(true),
        };
        let auth_bad = SpokeTelemetry {
            name: "Linux box".into(),
            os: NodeOs::Linux,
            reach: ReachState::from_hub_status("unauthorized", None),
            version: Some("0.69.0".into()),
            latency_ms: None,
            accessibility_granted: None,
            screen_recording_granted: None,
        };

        let d_ok = diagnose_spoke(hub_v, &healthy);
        assert_eq!(d_ok.grade, HealthGrade::Healthy);
        assert_eq!(d_ok.grade.palette_token(), "pilotSky");
        assert!(d_ok.gui_ready);

        let d_502 = diagnose_spoke(hub_v, &mbp_502);
        assert_eq!(d_502.grade, HealthGrade::DaemonStopped);
        assert_eq!(d_502.grade.palette_token(), "pilotRose");
        assert!(d_502.fix_hint.unwrap().contains("install-mac.sh --update"));

        let d_off = diagnose_spoke(hub_v, &win_off);
        assert_eq!(d_off.grade, HealthGrade::HostOffline);
        assert!(!d_off.gui_ready);

        let d_tcc = diagnose_spoke(hub_v, &tcc_and_drift);
        assert_eq!(d_tcc.grade, HealthGrade::TccDegraded);
        assert!(!d_tcc.gui_ready);
        assert!(d_tcc.badge_line.contains("TCC MISSING: Accessibility"));

        let d_drift = diagnose_spoke(hub_v, &drift_only);
        assert_eq!(d_drift.grade, HealthGrade::VersionDrift);
        assert_eq!(d_drift.grade.palette_token(), "pilotViolet");
        assert!(d_drift.gui_ready);

        let d_auth = diagnose_spoke(hub_v, &auth_bad);
        assert_eq!(d_auth.grade, HealthGrade::AuthRejected);
        assert!(!d_auth.gui_ready);
    }

    #[test]
    fn smart_spoke_selector_skips_degraded_and_prefers_healthy_low_latency() {
        let hub_v = "0.70.0";
        let spokes = vec![
            SpokeTelemetry {
                name: "Degraded Fast".into(),
                os: NodeOs::MacOs,
                reach: ReachState::Online,
                version: Some("0.70.0".into()),
                latency_ms: Some(1),
                accessibility_granted: Some(false),
                screen_recording_granted: Some(true),
            },
            SpokeTelemetry {
                name: "Drifted Fast".into(),
                os: NodeOs::MacOs,
                reach: ReachState::Online,
                version: Some("0.68.0".into()),
                latency_ms: Some(2),
                accessibility_granted: Some(true),
                screen_recording_granted: Some(true),
            },
            SpokeTelemetry {
                name: "Healthy Mac".into(),
                os: NodeOs::MacOs,
                reach: ReachState::Online,
                version: Some("0.70.0".into()),
                latency_ms: Some(7),
                accessibility_granted: Some(true),
                screen_recording_granted: Some(true),
            },
            SpokeTelemetry {
                name: "Offline Win".into(),
                os: NodeOs::Windows,
                reach: ReachState::Timeout,
                version: Some("0.64.0".into()),
                latency_ms: None,
                accessibility_granted: None,
                screen_recording_granted: None,
            },
        ];

        assert_eq!(
            pick_best_gui_spoke(hub_v, &spokes, Some(NodeOs::MacOs)),
            Some("Healthy Mac")
        );
        assert_eq!(
            pick_best_gui_spoke(hub_v, &spokes, Some(NodeOs::Windows)),
            None
        );
    }

    #[test]
    fn drawer_sorts_hub_first_enforces_palette_and_fails_closed_on_handoff() {
        let peers = vec![
            FleetPeerInput {
                id: "windows".into(),
                name: "Workstation Win".into(),
                os: PeerOs::Windows,
                is_hub: false,
                grade: HealthGrade::HostOffline,
                version: Some("0.64.0".into()),
                latency_ms: None,
                active_jobs: 0,
                gui_ready: false,
            },
            FleetPeerInput {
                id: "macbook".into(),
                name: "MacBook Pro".into(),
                os: PeerOs::MacOs,
                is_hub: false,
                grade: HealthGrade::DaemonStopped,
                version: Some("0.24.0".into()),
                latency_ms: None,
                active_jobs: 0,
                gui_ready: false,
            },
            FleetPeerInput {
                id: "mini".into(),
                name: "Mac mini".into(),
                os: PeerOs::MacOs,
                is_hub: true,
                grade: HealthGrade::Healthy,
                version: Some("0.79.0".into()),
                latency_ms: Some(1),
                active_jobs: 0,
                gui_ready: true,
            },
            FleetPeerInput {
                id: "linux-box".into(),
                name: "Build Linux".into(),
                os: PeerOs::Linux,
                is_hub: false,
                grade: HealthGrade::VersionDrift,
                version: Some("0.76.0".into()),
                latency_ms: Some(14),
                active_jobs: 1,
                gui_ready: false,
            },
        ];

        let snap = build_fleet_drawer("0.79.0", &peers);
        assert_eq!(snap.online_count, 2);
        assert_eq!(snap.drift_count, 1);
        assert_eq!(snap.offline_count, 2);
        assert_eq!(snap.cards[0].id, "mini");
        assert_eq!(snap.cards[1].id, "linux-box");
        assert!(snap
            .cards
            .iter()
            .all(|c| matches!(c.palette, "pilotSky" | "pilotViolet" | "pilotRose")));
        assert!(snap.cards.iter().all(|c| c.badge_line.chars().count() <= 64));

        // Targeting offline Windows without fallback fails closed with wake hint.
        let d_win = select_handoff_target(&snap, Some("windows"), true, false);
        assert!(matches!(
            d_win,
            HandoffDecision::BlockedWithRepair {
                ref peer_id,
                reason: "target_peer_offline_or_stopped",
                repair_command: Some(_)
            } if peer_id == "windows"
        ));

        // Targeting headless Linux for GUI job fails closed while background job succeeds.
        assert!(matches!(
            select_handoff_target(&snap, Some("linux-box"), true, false),
            HandoffDecision::BlockedWithRepair {
                reason: "target_peer_gui_unavailable",
                ..
            }
        ));
        assert!(matches!(
            select_handoff_target(&snap, Some("linux-box"), false, false),
            HandoffDecision::Dispatch {
                ref peer_id,
                fell_back_to_hub: false,
                ..
            } if peer_id == "linux-box"
        ));

        // Explicit fallback routes offline Windows cleanly to Hub.
        assert!(matches!(
            select_handoff_target(&snap, Some("windows"), true, true),
            HandoffDecision::Dispatch {
                ref peer_id,
                fell_back_to_hub: true,
                ..
            } if peer_id == "mini"
        ));

        // Unknown peer ID fails closed.
        assert!(matches!(
            select_handoff_target(&snap, Some("ghost-node"), false, true),
            HandoffDecision::BlockedWithRepair {
                reason: "unknown_peer_id",
                repair_command: None,
                ..
            }
        ));
    }

    #[test]
    fn hub_cache_json_converts_into_live_drawer_and_respects_local_tcc() {
        let cache = json!({
            "hub": "Mac mini",
            "nodes": [
                {
                    "name": "Mac mini",
                    "os": "macOS",
                    "role": "hub",
                    "status": "online",
                    "latency_ms": 0,
                    "version": "0.79.0",
                    "aliases": ["mini"]
                },
                {
                    "name": "MacBook Pro",
                    "os": "macOS",
                    "role": "spoke",
                    "status": "offline",
                    "error": "HTTP 502",
                    "version": "0.24.0",
                    "aliases": ["macbook"]
                }
            ]
        });
        let snap = build_drawer_from_hub_cache("0.79.0", "Mac mini", Some(&cache), (Some(true), Some(true)));
        assert_eq!(snap.online_count, 1);
        assert_eq!(snap.offline_count, 1);
        assert_eq!(snap.cards[0].id, "mini");
        assert_eq!(snap.cards[0].palette, "pilotSky");
        assert!(snap.cards[0].can_accept_gui_job);
        assert_eq!(snap.cards[1].id, "macbook");
        assert_eq!(snap.cards[1].palette, "pilotRose");
        assert_eq!(snap.cards[1].grade, "daemon_stopped");
        assert!(snap.cards[1].repair_command.unwrap().contains("install-mac.sh --update"));
    }
}
