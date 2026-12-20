//! Cross-Device Fleet Health, Live TCC & Version-Drift Classifier (`UF-04`).
//!
//! Pure-std deterministic classifier and GUI-spoke selector shared across
//! `/hub/status`, `Hub::computers()`, and Companion Fleet Health pills.

#![forbid(unsafe_code)]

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
}
