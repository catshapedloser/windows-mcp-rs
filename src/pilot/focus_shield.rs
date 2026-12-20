//! Zero-Interruption Quiet Focus & Screen-Share Co-Pilot Shield (`UF-24`).
//!
//! Evaluates live screen-share banners, macOS Focus / Do-Not-Disturb, and active
//! typing bursts in RAM without ever retaining meeting or window titles.
//! Guarantees:
//! 1) Structurally zero-leak snapshot: only allowlisted mode, reason tag, counters,
//!    Pip trans palette (`pilotSky` / `pilotViolet`, zero yellow/amber/orange), and
//!    unconditional `allow_committing_alert == true` + `allow_instant_stop == true`.
//! 2) 5,000 ms anti-flap screen-share exit hysteresis with backward clock-skew guard.
//! 3) Wire JSON matches `phone/Shared/RemoteQuickControl.swift::RemoteFocusShield`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

pub const SHARE_EXIT_HYSTERESIS_MS: u64 = 5_000;
pub const TYPING_BURST_HOLD_MS: u64 = 1_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShieldMode {
    Normal,
    TypingQuiet,
    FocusShielded,
    ScreenShareShielded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaletteToken {
    PilotSky,
    PilotViolet,
}

#[derive(Clone, Debug, Default)]
pub struct FocusObservation<'a> {
    pub now_ms: u64,
    pub system_screen_capture_active: bool,
    /// Inspected strictly in RAM; never stored or emitted.
    pub visible_titles: &'a [&'a str],
    pub macos_focus_active: bool,
    pub ms_since_user_keystroke: Option<u64>,
    pub manual_shield: Option<bool>,
    pub callout_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FocusShieldDirective {
    pub mode: ShieldMode,
    pub reason_tag: &'static str,
    pub suppress_overlay_callouts: bool,
    pub blank_sensitive_captures: bool,
    pub force_voice_quiet: bool,
    pub hud_compact_dot_only: bool,
    pub allow_committing_alert: bool,
    pub allow_instant_stop: bool,
    pub palette: PaletteToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FocusShieldSnapshot {
    pub mode: ShieldMode,
    pub reason_tag: &'static str,
    pub suppressed_overlays_total: u64,
    pub palette: PaletteToken,
    pub in_exit_hysteresis: bool,
    pub allow_committing_alert: bool,
    pub allow_instant_stop: bool,
}

/// Strict screen-share banner detector avoiding false positives on normal browser
/// tabs like "How to zoom a photo", "Meeting notes", or "How Window sharing works".
fn title_indicates_active_screen_share(title: &str) -> bool {
    let low = title.trim().to_ascii_lowercase();
    if matches!(low.as_str(), "window sharing" | "screensharingagent") {
        return true;
    }
    const EXACT_PHRASES: &[&str] = &[
        "you are screen sharing",
        "is sharing your screen",
        "is sharing a window",
        "is sharing this tab",
        "zoom workplace - screen share",
        "zoom share controls",
        "discord screen share",
        "quicktime player - screen recording",
        "obs studio (recording)",
        "obs studio (streaming)",
        "slack huddle - sharing",
        "teams - sharing",
    ];
    EXACT_PHRASES.iter().any(|m| low.contains(m))
}

pub struct FocusShieldArbiter {
    mode: ShieldMode,
    reason_tag: &'static str,
    last_share_seen_ms: Option<u64>,
    suppressed_overlays_total: u64,
    in_exit_hysteresis: bool,
}

impl Default for FocusShieldArbiter {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusShieldArbiter {
    pub const fn new() -> Self {
        Self {
            mode: ShieldMode::Normal,
            reason_tag: "normal",
            last_share_seen_ms: None,
            suppressed_overlays_total: 0,
            in_exit_hysteresis: false,
        }
    }

    pub fn evaluate(&mut self, obs: &FocusObservation<'_>) -> FocusShieldDirective {
        self.evaluate_with_game_shield(obs, false)
    }

    pub fn evaluate_with_game_shield(
        &mut self,
        obs: &FocusObservation<'_>,
        game_shield_active: bool,
    ) -> FocusShieldDirective {
        self.in_exit_hysteresis = false;

        if let Some(force_on) = obs.manual_shield {
            if force_on {
                self.mode = ShieldMode::ScreenShareShielded;
                self.reason_tag = "manual_shield";
                if obs.callout_pending {
                    self.suppressed_overlays_total =
                        self.suppressed_overlays_total.saturating_add(1);
                }
                return self.directive();
            } else {
                self.last_share_seen_ms = None;
                self.mode = ShieldMode::Normal;
                self.reason_tag = "manual_normal";
                return self.directive();
            }
        }

        let live_share = obs.system_screen_capture_active
            || obs
                .visible_titles
                .iter()
                .any(|t| title_indicates_active_screen_share(t));

        if live_share {
            self.last_share_seen_ms = Some(obs.now_ms);
            self.mode = ShieldMode::ScreenShareShielded;
            self.reason_tag = "screen_share";
            if obs.callout_pending {
                self.suppressed_overlays_total = self.suppressed_overlays_total.saturating_add(1);
            }
            return self.directive();
        }

        if let Some(seen) = self.last_share_seen_ms {
            if obs.now_ms >= seen && obs.now_ms.saturating_sub(seen) < SHARE_EXIT_HYSTERESIS_MS {
                self.in_exit_hysteresis = true;
                self.mode = ShieldMode::ScreenShareShielded;
                self.reason_tag = "screen_share_cooldown";
                if obs.callout_pending {
                    self.suppressed_overlays_total =
                        self.suppressed_overlays_total.saturating_add(1);
                }
                return self.directive();
            }
            self.last_share_seen_ms = None;
        }

        if game_shield_active {
            self.mode = ShieldMode::FocusShielded;
            self.reason_tag = "fullscreen_game";
            if obs.callout_pending {
                self.suppressed_overlays_total = self.suppressed_overlays_total.saturating_add(1);
            }
            return self.directive();
        }

        if obs.macos_focus_active {
            self.mode = ShieldMode::FocusShielded;
            self.reason_tag = "macos_focus";
            if obs.callout_pending {
                self.suppressed_overlays_total = self.suppressed_overlays_total.saturating_add(1);
            }
            return self.directive();
        }

        if obs
            .ms_since_user_keystroke
            .is_some_and(|gap| gap < TYPING_BURST_HOLD_MS)
        {
            self.mode = ShieldMode::TypingQuiet;
            self.reason_tag = "typing_burst";
            return self.directive();
        }

        self.mode = ShieldMode::Normal;
        self.reason_tag = "normal";
        self.directive()
    }

    pub fn directive(&self) -> FocusShieldDirective {
        match self.mode {
            ShieldMode::Normal => FocusShieldDirective {
                mode: ShieldMode::Normal,
                reason_tag: self.reason_tag,
                suppress_overlay_callouts: false,
                blank_sensitive_captures: false,
                force_voice_quiet: false,
                hud_compact_dot_only: false,
                allow_committing_alert: true,
                allow_instant_stop: true,
                palette: PaletteToken::PilotSky,
            },
            ShieldMode::TypingQuiet => FocusShieldDirective {
                mode: ShieldMode::TypingQuiet,
                reason_tag: self.reason_tag,
                suppress_overlay_callouts: false,
                blank_sensitive_captures: false,
                force_voice_quiet: true,
                hud_compact_dot_only: false,
                allow_committing_alert: true,
                allow_instant_stop: true,
                palette: PaletteToken::PilotSky,
            },
            ShieldMode::FocusShielded => FocusShieldDirective {
                mode: ShieldMode::FocusShielded,
                reason_tag: self.reason_tag,
                suppress_overlay_callouts: true,
                blank_sensitive_captures: false,
                force_voice_quiet: true,
                hud_compact_dot_only: true,
                allow_committing_alert: true,
                allow_instant_stop: true,
                palette: PaletteToken::PilotViolet,
            },
            ShieldMode::ScreenShareShielded => FocusShieldDirective {
                mode: ShieldMode::ScreenShareShielded,
                reason_tag: self.reason_tag,
                suppress_overlay_callouts: true,
                blank_sensitive_captures: true,
                force_voice_quiet: true,
                hud_compact_dot_only: true,
                allow_committing_alert: true,
                allow_instant_stop: true,
                palette: PaletteToken::PilotViolet,
            },
        }
    }

    pub fn snapshot(&self) -> FocusShieldSnapshot {
        FocusShieldSnapshot {
            mode: self.mode,
            reason_tag: self.reason_tag,
            suppressed_overlays_total: self.suppressed_overlays_total,
            palette: match self.mode {
                ShieldMode::Normal | ShieldMode::TypingQuiet => PaletteToken::PilotSky,
                ShieldMode::FocusShielded | ShieldMode::ScreenShareShielded => {
                    PaletteToken::PilotViolet
                }
            },
            in_exit_hysteresis: self.in_exit_hysteresis,
            allow_committing_alert: true,
            allow_instant_stop: true,
        }
    }
}

pub fn global_focus_shield() -> &'static Mutex<FocusShieldArbiter> {
    static ARBITER: OnceLock<Mutex<FocusShieldArbiter>> = OnceLock::new();
    ARBITER.get_or_init(|| Mutex::new(FocusShieldArbiter::new()))
}

pub fn evaluate_global_focus_shield(obs: &FocusObservation<'_>) -> FocusShieldDirective {
    let game_active = super::game_shield::is_global_game_shield_active();
    global_focus_shield()
        .lock()
        .map(|mut a| a.evaluate_with_game_shield(obs, game_active))
        .unwrap_or_else(|_| FocusShieldArbiter::new().directive())
}

pub fn global_focus_shield_snapshot() -> FocusShieldSnapshot {
    global_focus_shield()
        .lock()
        .map(|a| a.snapshot())
        .unwrap_or_else(|_| FocusShieldArbiter::new().snapshot())
}

pub fn global_focus_quiet_active() -> bool {
    global_focus_shield_snapshot().mode != ShieldMode::Normal
}

pub fn focus_shield_status_json() -> Value {
    let snap = global_focus_shield_snapshot();
    serde_json::to_value(snap).unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_share_hysteresis_false_positives_wire_schema_and_safety_wall() {
        let mut arb = FocusShieldArbiter::new();

        let d0 = arb.evaluate(&FocusObservation {
            now_ms: 1_000,
            visible_titles: &[
                "How to zoom a photo - Chrome",
                "Weekly Meeting Notes",
                "How Window sharing works on macOS - Safari",
            ],
            callout_pending: true,
            ..Default::default()
        });
        assert_eq!(d0.mode, ShieldMode::Normal);
        assert!(!d0.suppress_overlay_callouts);
        assert!(!d0.blank_sensitive_captures);
        assert_eq!(arb.snapshot().suppressed_overlays_total, 0);

        let d1_poll = arb.evaluate(&FocusObservation {
            now_ms: 1_900,
            visible_titles: &["meet.google.com is sharing your screen", "1Password"],
            callout_pending: false,
            ..Default::default()
        });
        assert_eq!(d1_poll.mode, ShieldMode::ScreenShareShielded);
        assert_eq!(arb.snapshot().suppressed_overlays_total, 0);

        let d1 = arb.evaluate(&FocusObservation {
            now_ms: 2_000,
            visible_titles: &["meet.google.com is sharing your screen", "1Password"],
            callout_pending: true,
            ..Default::default()
        });
        assert_eq!(arb.snapshot().suppressed_overlays_total, 1);
        assert_eq!(d1.mode, ShieldMode::ScreenShareShielded);
        assert!(d1.suppress_overlay_callouts);
        assert!(d1.blank_sensitive_captures);
        assert!(d1.force_voice_quiet);
        assert!(d1.hud_compact_dot_only);
        assert!(d1.allow_committing_alert && d1.allow_instant_stop);
        assert_eq!(d1.palette, PaletteToken::PilotViolet);

        // Wire JSON matches RemoteFocusShield and retains ZERO meeting/window titles
        let snap_json = serde_json::to_value(arb.snapshot()).unwrap();
        let serialized = snap_json.to_string();
        assert_eq!(snap_json["mode"], "screen_share_shielded");
        assert_eq!(snap_json["reason_tag"], "screen_share");
        assert_eq!(snap_json["palette"], "pilotViolet");
        assert_eq!(snap_json["allow_committing_alert"], true);
        assert_eq!(snap_json["allow_instant_stop"], true);
        assert!(!serialized.contains("meet.google.com"));
        assert!(!serialized.contains("1Password"));

        let d2 = arb.evaluate(&FocusObservation {
            now_ms: 5_500,
            visible_titles: &["Finder"],
            ..Default::default()
        });
        assert_eq!(d2.mode, ShieldMode::ScreenShareShielded);
        assert!(arb.snapshot().in_exit_hysteresis);

        let d3 = arb.evaluate(&FocusObservation {
            now_ms: 7_001,
            visible_titles: &["Finder"],
            ms_since_user_keystroke: Some(400),
            ..Default::default()
        });
        assert_eq!(d3.mode, ShieldMode::TypingQuiet);
        assert!(d3.force_voice_quiet);
        assert!(!d3.suppress_overlay_callouts);

        // Backward clock regression never panics and drops hysteresis cleanly
        let _ = arb.evaluate(&FocusObservation {
            now_ms: 10_000,
            system_screen_capture_active: true,
            ..Default::default()
        });
        let d4 = arb.evaluate(&FocusObservation {
            now_ms: 1_000,
            ..Default::default()
        });
        assert_eq!(d4.mode, ShieldMode::Normal);

        // macOS Focus shields overlays + voice chatter without forcing sensitive blanking
        let d5 = arb.evaluate(&FocusObservation {
            now_ms: 12_000,
            macos_focus_active: true,
            ..Default::default()
        });
        assert_eq!(d5.mode, ShieldMode::FocusShielded);
        assert!(d5.suppress_overlay_callouts);
        assert!(!d5.blank_sensitive_captures);
        assert!(d5.allow_committing_alert && d5.allow_instant_stop);

        // AF-43 fullscreen game shield forces quiet overlay + voice suppression with instant Stop intact
        let d6 = arb.evaluate_with_game_shield(
            &FocusObservation {
                now_ms: 14_000,
                callout_pending: true,
                ..Default::default()
            },
            true,
        );
        assert_eq!(d6.mode, ShieldMode::FocusShielded);
        assert_eq!(d6.reason_tag, "fullscreen_game");
        assert!(d6.suppress_overlay_callouts && d6.force_voice_quiet);
        assert!(d6.allow_committing_alert && d6.allow_instant_stop);
    }
}
