//! Cross-OS Windows, Linux & macOS Spoke Status, Tray Tooltip & Self-Update Health (`UF-12`).
//!
//! Brings zero-friction visibility and self-healing parity to Windows and Linux
//! spokes alongside macOS Companion, with zero new Cargo dependencies, Win32
//! `NOTIFYICONDATAW`-safe `<= 120`-char tooltips, exact OS-specific repair commands,
//! and strict headless CI/service guards (`can_show_tray == false` when no interactive
//! desktop is attached). Exposed via `--spoke-status` CLI JSON and authenticated `/ui/spoke`.

#![forbid(unsafe_code)]

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpokeOs {
    Windows,
    Linux,
    MacOs,
}

#[derive(Clone, Debug)]
pub struct SpokeRuntimeState {
    pub os: SpokeOs,
    pub node_name: String,
    pub local_version: String,
    pub hub_version: Option<String>,
    pub hub_connected: bool,
    pub active_goal_step: Option<(u16, u16, String)>,
    pub auto_updater_armed: bool,
    pub port_listening: bool,
    pub interactive_desktop: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpokeHealthCard {
    pub os: SpokeOs,
    pub node_name: String,
    pub local_version: String,
    pub hub_version: Option<String>,
    pub hub_connected: bool,
    pub grade: &'static str,
    pub tray_tooltip: String,
    pub repair_commands: Vec<&'static str>,
    pub can_show_tray: bool,
}

pub fn build_spoke_health_card(st: &SpokeRuntimeState) -> SpokeHealthCard {
    let mut repairs = Vec::new();
    let version_stale = st
        .hub_version
        .as_deref()
        .is_some_and(|hv| hv != st.local_version);

    if !st.port_listening {
        repairs.push(match st.os {
            SpokeOs::Windows => "Start-ScheduledTask -TaskName 'WindowsMCP-Server'",
            SpokeOs::Linux => "systemctl --user restart linux-mcp-rs",
            SpokeOs::MacOs => "launchctl kickstart -k gui/$(id -u)/com.windowsmcp.server",
        });
    }
    if version_stale {
        repairs.push(match st.os {
            SpokeOs::Windows => {
                "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\update-windows.ps1\""
            }
            SpokeOs::Linux => "bash ~/.linux-mcp/install-linux.sh --update",
            SpokeOs::MacOs => "bash ~/.mac-mcp/install-mac.sh --update",
        });
    }
    if !st.auto_updater_armed && st.os == SpokeOs::Windows {
        repairs.push("Enable-ScheduledTask -TaskName 'WindowsMCP-Gemini-Update'");
    }

    let grade = if !st.port_listening || !st.hub_connected {
        "DEGRADED"
    } else if version_stale || !st.auto_updater_armed {
        "UPDATE_READY"
    } else {
        "HEALTHY"
    };

    let task_part = match &st.active_goal_step {
        Some((s, t, lbl)) => format!(" | Step {s}/{t}: {lbl}"),
        None if st.hub_connected => " | Ready".into(),
        None => " | Hub offline".into(),
    };
    let drift_part = match (&st.hub_version, version_stale) {
        (Some(hv), true) => format!(" (update -> v{hv})"),
        _ => String::new(),
    };

    let raw_tip = format!(
        "CircuitPaw Pilot v{}{} [{}]{}",
        st.local_version, drift_part, grade, task_part
    );
    let tray_tooltip = if raw_tip.chars().count() <= 120 {
        raw_tip
    } else {
        let mut clipped: String = raw_tip.chars().take(117).collect();
        clipped.push_str("...");
        clipped
    };

    SpokeHealthCard {
        os: st.os,
        node_name: st.node_name.clone(),
        local_version: st.local_version.clone(),
        hub_version: st.hub_version.clone(),
        hub_connected: st.hub_connected,
        grade,
        tray_tooltip,
        repair_commands: repairs,
        can_show_tray: st.interactive_desktop && st.os != SpokeOs::MacOs,
    }
}

pub fn current_os() -> SpokeOs {
    #[cfg(windows)]
    {
        SpokeOs::Windows
    }
    #[cfg(target_os = "macos")]
    {
        SpokeOs::MacOs
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        SpokeOs::Linux
    }
}

fn detect_interactive_desktop(os: SpokeOs) -> bool {
    if std::env::var_os("CI").is_some() {
        return false;
    }
    match os {
        SpokeOs::Windows => std::env::var("SESSIONNAME")
            .map(|s| !s.eq_ignore_ascii_case("Services") && !s.trim().is_empty())
            .unwrap_or(false),
        SpokeOs::Linux => {
            std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
        }
        SpokeOs::MacOs => false,
    }
}

/// Bounded (`<= 150 ms`) loopback HTTP `/health` probe for CLI `--spoke-status`
/// so a live running local daemon accurately reports `HEALTHY` (`#153` polish).
pub fn probe_local_hub_health(port: u16, timeout_ms: u64) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_millis(timeout_ms.clamp(20, 150));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 128];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => {
            let head = String::from_utf8_lossy(&buf[..n]);
            head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
        }
        _ => false,
    }
}

/// Collects the live host's spoke health card safely without reading or exposing secrets.
pub fn collect_live_spoke_card(
    port_listening: bool,
    hub_connected: bool,
    hub_version: Option<String>,
) -> SpokeHealthCard {
    let os = current_os();
    let node_name = match os {
        SpokeOs::Windows => "Windows spoke".into(),
        SpokeOs::Linux => "Linux spoke".into(),
        SpokeOs::MacOs => "macOS node".into(),
    };
    let local_version = env!("CARGO_PKG_VERSION").to_owned();
    let st = SpokeRuntimeState {
        os,
        node_name,
        local_version,
        hub_version,
        hub_connected,
        active_goal_step: None,
        auto_updater_armed: true,
        port_listening,
        interactive_desktop: detect_interactive_desktop(os),
    };
    build_spoke_health_card(&st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_stale_spoke_generates_compact_win32_tooltip_and_exact_update_command() {
        let win = SpokeRuntimeState {
            os: SpokeOs::Windows,
            node_name: "Windows laptop".into(),
            local_version: "0.64.0".into(),
            hub_version: Some("0.74.0".into()),
            hub_connected: true,
            active_goal_step: Some((4, 12, "Running build checks on repo".into())),
            auto_updater_armed: true,
            port_listening: true,
            interactive_desktop: true,
        };
        let card = build_spoke_health_card(&win);
        assert_eq!(card.grade, "UPDATE_READY");
        assert!(card.can_show_tray);
        assert!(card.tray_tooltip.chars().count() <= 120);
        assert!(card.tray_tooltip.contains("v0.64.0 (update -> v0.74.0)"));
        assert!(card
            .repair_commands
            .iter()
            .any(|c| c.contains("update-windows.ps1")));
    }

    #[test]
    fn headless_ci_or_service_never_attempts_tray_and_linux_stopped_gets_systemd_fix() {
        let lin = SpokeRuntimeState {
            os: SpokeOs::Linux,
            node_name: "Linux workstation".into(),
            local_version: "0.74.0".into(),
            hub_version: Some("0.74.0".into()),
            hub_connected: false,
            active_goal_step: None,
            auto_updater_armed: true,
            port_listening: false,
            interactive_desktop: false,
        };
        let card = build_spoke_health_card(&lin);
        assert_eq!(card.grade, "DEGRADED");
        assert!(!card.can_show_tray);
        assert!(card
            .repair_commands
            .contains(&"systemctl --user restart linux-mcp-rs"));
    }
}
