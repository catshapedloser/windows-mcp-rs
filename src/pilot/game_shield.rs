//! Fullscreen-Game / Exclusive-DirectX Detector & Zero-Intrusive Background Guard (`AF-43`).
//!
//! Protects Windows gaming desktops during fullscreen or borderless DirectX/Vulkan games:
//! 1) Detects `QUNS_RUNNING_D3D_FULL_SCREEN (3)`, `QUNS_BUSY (2)`, `QUNS_PRESENTATION_MODE (4)`,
//!    and borderless fullscreen known game processes/window classes covering the monitor rect
//!    without false-triggering on maximized browsers or IDEs.
//! 2) Strictly blocks foreground mouse/keyboard/focus-steal/overlay flashes while keeping silent
//!    background tools (`PowerShell` hidden, `FileSystem`, `Browser` CDP, `Snapshot`, `Scrape`)
//!    100% available, with `3_000 ms` exit hysteresis across loading-screen transitions.
//! 3) Wire JSON matches `phone/Shared/RemoteQuickControl.swift::RemoteGameShieldStatus`
//!    strictly in Pip `pilotSky` (zero prohibited colors, zero modal alerts).

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

pub const GAME_EXIT_HYSTERESIS_MS: u64 = 3_000;

/// Mirrors Win32 `QUERY_USER_NOTIFICATION_STATE` (`SHQueryUserNotificationState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WinNotificationState {
    NotPresent,           // 1
    Busy,                 // 2 (fullscreen app / screensaver)
    RunningD3dFullScreen, // 3 (exclusive DirectX game)
    PresentationMode,     // 4
    AcceptsNotifications, // 5 (normal desktop)
    QuietTime,            // 6
    App,                  // 7
}

impl WinNotificationState {
    pub fn from_quns_code(code: u32) -> Self {
        match code {
            1 => Self::NotPresent,
            2 => Self::Busy,
            3 => Self::RunningD3dFullScreen,
            4 => Self::PresentationMode,
            5 => Self::AcceptsNotifications,
            6 => Self::QuietTime,
            7 => Self::App,
            _ => Self::AcceptsNotifications,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WinRect {
    pub fn covers(&self, monitor: &WinRect) -> bool {
        self.left <= monitor.left
            && self.top <= monitor.top
            && self.right >= monitor.right
            && self.bottom >= monitor.bottom
            && self.right > self.left
            && self.bottom > self.top
    }
}

#[derive(Clone, Debug)]
pub struct WinForegroundSample<'a> {
    pub now_ms: u64,
    pub quns: WinNotificationState,
    pub fg_process_exe: &'a str,
    pub fg_window_class: &'a str,
    pub fg_rect: WinRect,
    pub monitor_rect: WinRect,
}

#[derive(Clone, Debug)]
pub struct ToolDispatchRequest<'a> {
    pub tool_name: &'a str,
    pub background: bool,
    pub allow_fallback_to_sendinput: bool,
    pub allow_during_game: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum GameGuardVerdict {
    AllowNormal,
    AllowSilentBackgroundOnly {
        suppress_win_overlay: bool,
        forbid_sendinput_fallback: bool,
        force_hidden_console: bool,
    },
    BlockedByFullscreenGame {
        reason: &'static str,
        retry_background_only: bool,
    },
}

const KNOWN_GAME_EXE_EXACT: &[&str] = &[
    "cod.exe",
    "cod22-cod.exe",
    "modernwarfare.exe",
    "blackops6.exe",
    "cs2.exe",
    "valorant-win64-shipping.exe",
    "robloxplayerbeta.exe",
    "eldenring.exe",
    "cyberpunk2077.exe",
    "fortniteclient-win64-shipping.exe",
    "apex_legends.exe",
    "r5apex.exe",
    "overwatch.exe",
    "minecraft.windows.exe",
];

const KNOWN_GAME_WINDOW_CLASSES: &[&str] = &[
    "unrealwindow",
    "unitywndclass",
    "riotwindowclass",
    "iw8",
    "cod",
    "sdl_app",
];

const ALWAYS_SILENT_BG_TOOLS: &[&str] = &[
    "PowerShell",
    "FileSystem",
    "Browser",
    "Scrape",
    "Snapshot",
    "Screenshot",
    "Look",
    "Computers",
    "SiteMemory",
    "ReportProblem",
    "Wait",
    "WaitFor",
    "DisplayInventory",
    "Process",
    "Registry",
    "Clipboard",
];

fn normalize_exe_basename(raw: &str) -> String {
    let base = raw.rsplit(['\\', '/']).next().unwrap_or(raw);
    base.trim().to_ascii_lowercase()
}

fn is_known_game_process_or_class(exe: &str, class_name: &str) -> bool {
    let base = normalize_exe_basename(exe);
    if KNOWN_GAME_EXE_EXACT.contains(&base.as_str()) {
        return true;
    }
    let cls = class_name.trim().to_ascii_lowercase();
    KNOWN_GAME_WINDOW_CLASSES.contains(&cls.as_str())
}

pub struct WindowsGameShield {
    active: bool,
    last_game_active_ms: Option<u64>,
    active_reason: &'static str,
    blocked_fg_calls: u64,
    allowed_bg_calls: u64,
}

impl Default for WindowsGameShield {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsGameShield {
    pub const fn new() -> Self {
        Self {
            active: false,
            last_game_active_ms: None,
            active_reason: "none",
            blocked_fg_calls: 0,
            allowed_bg_calls: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_shield_active(&mut self, sample: &WinForegroundSample<'_>) -> bool {
        let live_reason = match sample.quns {
            WinNotificationState::RunningD3dFullScreen => Some("quns_d3d_fullscreen"),
            WinNotificationState::Busy => Some("quns_busy_fullscreen"),
            WinNotificationState::PresentationMode => Some("quns_presentation_mode"),
            _ => {
                if sample.fg_rect.covers(&sample.monitor_rect)
                    && is_known_game_process_or_class(
                        sample.fg_process_exe,
                        sample.fg_window_class,
                    )
                {
                    Some("borderless_fullscreen_game")
                } else {
                    None
                }
            }
        };

        if let Some(why) = live_reason {
            self.active = true;
            self.last_game_active_ms = Some(sample.now_ms);
            self.active_reason = why;
            return true;
        }

        if let Some(seen) = self.last_game_active_ms {
            if sample.now_ms >= seen && sample.now_ms.saturating_sub(seen) < GAME_EXIT_HYSTERESIS_MS
            {
                self.active = true;
                self.active_reason = "game_exit_hysteresis";
                return true;
            }
            self.last_game_active_ms = None;
        }
        self.active = false;
        self.active_reason = "none";
        false
    }

    pub fn evaluate_tool_given_active(&mut self, req: &ToolDispatchRequest<'_>) -> GameGuardVerdict {
        if !self.active {
            return GameGuardVerdict::AllowNormal;
        }
        if req.allow_during_game {
            return GameGuardVerdict::AllowNormal;
        }
        if ALWAYS_SILENT_BG_TOOLS.contains(&req.tool_name) {
            self.allowed_bg_calls = self.allowed_bg_calls.saturating_add(1);
            return GameGuardVerdict::AllowSilentBackgroundOnly {
                suppress_win_overlay: true,
                forbid_sendinput_fallback: true,
                force_hidden_console: true,
            };
        }
        if req.background
            && matches!(
                req.tool_name,
                "Click" | "Type" | "Scroll" | "MultiSelect" | "MultiEdit"
            )
        {
            self.allowed_bg_calls = self.allowed_bg_calls.saturating_add(1);
            return GameGuardVerdict::AllowSilentBackgroundOnly {
                suppress_win_overlay: true,
                forbid_sendinput_fallback: true,
                force_hidden_console: true,
            };
        }
        self.blocked_fg_calls = self.blocked_fg_calls.saturating_add(1);
        GameGuardVerdict::BlockedByFullscreenGame {
            reason: self.active_reason,
            retry_background_only: matches!(
                req.tool_name,
                "Click" | "Type" | "Scroll" | "MultiSelect" | "MultiEdit"
            ),
        }
    }

    pub fn evaluate_tool(
        &mut self,
        sample: &WinForegroundSample<'_>,
        req: &ToolDispatchRequest<'_>,
    ) -> GameGuardVerdict {
        if !self.is_shield_active(sample) {
            return GameGuardVerdict::AllowNormal;
        }
        self.evaluate_tool_given_active(req)
    }

    pub fn evaluate_batch(
        &mut self,
        sample: &WinForegroundSample<'_>,
        steps: &[ToolDispatchRequest<'_>],
    ) -> GameGuardVerdict {
        if !self.is_shield_active(sample) {
            return GameGuardVerdict::AllowNormal;
        }
        for step in steps {
            let v = self.evaluate_tool_given_active(step);
            if matches!(v, GameGuardVerdict::BlockedByFullscreenGame { .. }) {
                return v;
            }
        }
        GameGuardVerdict::AllowSilentBackgroundOnly {
            suppress_win_overlay: true,
            forbid_sendinput_fallback: true,
            force_hidden_console: true,
        }
    }

    /// Wire JSON matching `phone/Shared/RemoteQuickControl.swift::GameShieldParser`.
    pub fn wire_status_json(&self, peer_node: &str, peer_display_name: &str) -> Value {
        let clean_node = super::goal_recipes::sanitize_id(peer_node);
        let safe_node = if clean_node.is_empty() {
            "local-node".to_owned()
        } else {
            clean_node
        };
        let safe_display = super::session_continuity::redact_line(peer_display_name, 28);
        json!({
            "game_shield_active": self.active,
            "active": self.active,
            "reason": self.active_reason,
            "peer_node": safe_node,
            "peer_display_name": if safe_display.is_empty() { "Local Node".to_owned() } else { safe_display },
            "blocked_fg_calls": self.blocked_fg_calls,
            "allowed_bg_calls": self.allowed_bg_calls,
            "palette": "pilotSky",
        })
    }
}

pub fn global_game_shield() -> &'static Mutex<WindowsGameShield> {
    static SHIELD: OnceLock<Mutex<WindowsGameShield>> = OnceLock::new();
    SHIELD.get_or_init(|| Mutex::new(WindowsGameShield::new()))
}

pub fn update_global_game_shield(sample: &WinForegroundSample<'_>) -> bool {
    global_game_shield()
        .lock()
        .map(|mut s| s.is_shield_active(sample))
        .unwrap_or(false)
}

pub fn is_global_game_shield_active() -> bool {
    global_game_shield()
        .lock()
        .map(|s| s.is_active())
        .unwrap_or(false)
}

/// Cross-platform foreground-input fence called at tool dispatch (`src/tools.rs`):
/// when the fullscreen game shield is active, allows silent background tools and strict
/// `background=true` UI actions, while blocking foreground mouse/keyboard/focus-steal tools.
pub fn check_live_tool_dispatch(tool_name: &str, args: &Value) -> GameGuardVerdict {
    if tool_name == "Batch" {
        return GameGuardVerdict::AllowNormal;
    }
    let background = args
        .get("background")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let allow_during_game = args
        .get("allow_during_game")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let req = ToolDispatchRequest {
        tool_name,
        background,
        allow_fallback_to_sendinput: !background,
        allow_during_game,
    };
    global_game_shield()
        .lock()
        .map(|mut s| s.evaluate_tool_given_active(&req))
        .unwrap_or(GameGuardVerdict::AllowNormal)
}

pub fn global_game_shield_wire_json(computer_name: &str) -> Value {
    global_game_shield()
        .lock()
        .map(|s| s.wire_status_json(computer_name, computer_name))
        .unwrap_or_else(|_| json!({"game_shield_active": false, "active": false, "palette": "pilotSky"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_fullscreen_games_without_false_triggering_chrome_or_blocking_silent_bg() {
        let mut shield = WindowsGameShield::new();
        let mon = WinRect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };

        let chrome = WinForegroundSample {
            now_ms: 1_000,
            quns: WinNotificationState::AcceptsNotifications,
            fg_process_exe: r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            fg_window_class: "Chrome_WidgetWin_1",
            fg_rect: mon,
            monitor_rect: mon,
        };
        assert_eq!(
            shield.evaluate_tool(
                &chrome,
                &ToolDispatchRequest {
                    tool_name: "Click",
                    background: false,
                    allow_fallback_to_sendinput: true,
                    allow_during_game: false,
                }
            ),
            GameGuardVerdict::AllowNormal
        );

        let cod = WinForegroundSample {
            now_ms: 2_000,
            quns: WinNotificationState::AcceptsNotifications,
            fg_process_exe: r"C:\Games\Call of Duty\_retail_\cod.exe",
            fg_window_class: "CoD",
            fg_rect: mon,
            monitor_rect: mon,
        };
        assert_eq!(
            shield.evaluate_tool(
                &cod,
                &ToolDispatchRequest {
                    tool_name: "Click",
                    background: false,
                    allow_fallback_to_sendinput: true,
                    allow_during_game: false,
                }
            ),
            GameGuardVerdict::BlockedByFullscreenGame {
                reason: "borderless_fullscreen_game",
                retry_background_only: true,
            }
        );
        assert_eq!(
            shield.evaluate_tool(
                &cod,
                &ToolDispatchRequest {
                    tool_name: "App",
                    background: false,
                    allow_fallback_to_sendinput: false,
                    allow_during_game: false,
                }
            ),
            GameGuardVerdict::BlockedByFullscreenGame {
                reason: "borderless_fullscreen_game",
                retry_background_only: false,
            }
        );
        for tool in ["PowerShell", "FileSystem", "Browser", "Snapshot"] {
            assert_eq!(
                shield.evaluate_tool(
                    &cod,
                    &ToolDispatchRequest {
                        tool_name: tool,
                        background: true,
                        allow_fallback_to_sendinput: false,
                        allow_during_game: false,
                    }
                ),
                GameGuardVerdict::AllowSilentBackgroundOnly {
                    suppress_win_overlay: true,
                    forbid_sendinput_fallback: true,
                    force_hidden_console: true,
                }
            );
        }

        let silent_batch = [
            ToolDispatchRequest {
                tool_name: "PowerShell",
                background: true,
                allow_fallback_to_sendinput: false,
                allow_during_game: false,
            },
            ToolDispatchRequest {
                tool_name: "Browser",
                background: true,
                allow_fallback_to_sendinput: false,
                allow_during_game: false,
            },
        ];
        assert!(matches!(
            shield.evaluate_batch(&cod, &silent_batch),
            GameGuardVerdict::AllowSilentBackgroundOnly { .. }
        ));
        let mixed_batch = [
            silent_batch[0].clone(),
            ToolDispatchRequest {
                tool_name: "Move",
                background: true,
                allow_fallback_to_sendinput: false,
                allow_during_game: false,
            },
        ];
        assert!(matches!(
            shield.evaluate_batch(&cod, &mixed_batch),
            GameGuardVerdict::BlockedByFullscreenGame { .. }
        ));

        let wire = shield.wire_status_json("Gaming-PC", "Gaming PC");
        assert_eq!(wire["game_shield_active"], true);
        assert_eq!(wire["palette"], "pilotSky");
        assert_eq!(wire["peer_node"], "gaming-pc");

        let alt_tab = WinForegroundSample {
            now_ms: 4_000,
            quns: WinNotificationState::AcceptsNotifications,
            fg_process_exe: "explorer.exe",
            fg_window_class: "Progman",
            fg_rect: WinRect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            monitor_rect: mon,
        };
        assert!(matches!(
            shield.evaluate_tool(
                &alt_tab,
                &ToolDispatchRequest {
                    tool_name: "Click",
                    background: false,
                    allow_fallback_to_sendinput: true,
                    allow_during_game: false,
                }
            ),
            GameGuardVerdict::BlockedByFullscreenGame {
                reason: "game_exit_hysteresis",
                ..
            }
        ));
        let exited = WinForegroundSample {
            now_ms: 5_001,
            ..alt_tab
        };
        assert_eq!(
            shield.evaluate_tool(
                &exited,
                &ToolDispatchRequest {
                    tool_name: "Click",
                    background: false,
                    allow_fallback_to_sendinput: true,
                    allow_during_game: false,
                }
            ),
            GameGuardVerdict::AllowNormal
        );
    }
}
