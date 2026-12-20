//! Live Efficiency, Model-Switch Reason & Multi-Monitor/Lane Meter (`UF-10`).
//!
//! Piggybacks a compact `<= 68`-char plain-English footer onto `goal_progress`
//! packets (zero extra wire chatter), rendering local-free savings, KV cache
//! hit %, model escalation reasons, active lane count, and display label inside
//! `GoalTimelinePanel`.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnEfficiency {
    pub model_display: String,
    pub is_local_free: bool,
    pub switch_reason: Option<String>,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub saved_tokens: u64,
    pub local_free_turns: u32,
    pub total_turns: u32,
    pub active_lanes: u8,
    pub display_label: Option<String>,
}

impl TurnEfficiency {
    pub fn cache_hit_pct(&self) -> u8 {
        if self.input_tokens == 0 {
            return 0;
        }
        let clamped = self.cached_tokens.min(self.input_tokens);
        ((clamped * 100) / self.input_tokens) as u8
    }

    pub fn format_k(n: u64) -> String {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        } else if n >= 1_000 {
            format!("{:.1}k", n as f64 / 1_000.0)
        } else {
            n.to_string()
        }
    }

    /// Formats a single compact `<= 68`-char plain-English footer line for `GoalTimelinePanel`.
    pub fn hud_footer_line(&self) -> String {
        if self.model_display.trim().is_empty() && self.saved_tokens == 0 && self.active_lanes <= 1
        {
            return String::new();
        }
        let model = if self.model_display.trim().is_empty() {
            "Pilot"
        } else {
            self.model_display.trim()
        };
        let head = if let Some(ref why) = self.switch_reason {
            format!("{model} ({why})")
        } else if self.is_local_free {
            format!("{model} (local free)")
        } else {
            model.to_owned()
        };

        let mut parts = vec![head];
        if !self.is_local_free && self.input_tokens > 0 {
            parts.push(format!(
                "{} in {}% cached",
                Self::format_k(self.input_tokens),
                self.cache_hit_pct()
            ));
        } else if self.saved_tokens > 0 {
            parts.push(format!("saved {}", Self::format_k(self.saved_tokens)));
        }
        if self.active_lanes > 1 {
            parts.push(format!("{} lanes", self.active_lanes));
        }
        if let Some(ref disp) = self.display_label {
            if !disp.trim().is_empty() {
                parts.push(disp.trim().to_owned());
            }
        }

        let joined = parts.join(" | ");
        if joined.chars().count() <= 68 {
            joined
        } else {
            let mut clipped: String = joined.chars().take(65).collect();
            clipped.push_str("...");
            clipped
        }
    }

    pub fn to_packet_value(&self) -> Value {
        json!({
            "footer": self.hud_footer_line(),
            "model_display": self.model_display,
            "is_local_free": self.is_local_free,
            "switch_reason": self.switch_reason,
            "input_tokens": self.input_tokens,
            "cached_tokens": self.cached_tokens,
            "output_tokens": self.output_tokens,
            "cache_hit_pct": self.cache_hit_pct(),
            "saved_tokens": self.saved_tokens,
            "local_free_turns": self.local_free_turns,
            "total_turns": self.total_turns,
            "savings_pill": super::local_models::format_local_savings_pill(
                &self.model_display,
                self.local_free_turns,
                self.total_turns,
                self.saved_tokens,
            ),
            "active_lanes": self.active_lanes,
            "display_label": self.display_label,
        })
    }
}

/// Maps internal model IDs to friendly spoken labels (aligned with `companion/Payer.swift`).
pub fn friendly_model_name(raw_id: &str) -> String {
    let low = raw_id.to_ascii_lowercase();
    if low.contains("holo-pilot-4b") {
        return "Holo-Pilot-4B".into();
    }
    if low.contains("holo4-35b") {
        return "Holo4 35B".into();
    }
    if low.contains("holo-3.1-4b") {
        return "Holo 4B".into();
    }
    if low.contains("sonnet") {
        return "Claude Sonnet".into();
    }
    if low.contains("opus") {
        return "Claude Opus".into();
    }
    if low.contains("gemini") {
        return "Gemini".into();
    }
    raw_id.chars().take(24).collect()
}

pub fn global_efficiency() -> &'static Mutex<TurnEfficiency> {
    static EFF: OnceLock<Mutex<TurnEfficiency>> = OnceLock::new();
    EFF.get_or_init(|| Mutex::new(TurnEfficiency::default()))
}

/// Records the latest model / efficiency snapshot for `goal_progress` HUD packets.
#[allow(dead_code)]
pub fn record_turn_efficiency(
    raw_model: &str,
    is_local_free: bool,
    switch_reason: Option<String>,
    input_tokens: u64,
    cached_tokens: u64,
    saved_tokens: u64,
    display_label: Option<String>,
) {
    if let Ok(mut eff) = global_efficiency().lock() {
        eff.model_display = friendly_model_name(raw_model);
        eff.is_local_free = is_local_free;
        eff.switch_reason = switch_reason;
        eff.input_tokens = input_tokens;
        eff.cached_tokens = cached_tokens;
        eff.saved_tokens = eff.saved_tokens.saturating_add(saved_tokens);
        eff.total_turns = eff.total_turns.saturating_add(1);
        if is_local_free {
            eff.local_free_turns = eff.local_free_turns.saturating_add(1);
        }
        if display_label.is_some() {
            eff.display_label = display_label;
        }
    }
}

/// Returns `(local_free_turns, total_turns, saved_tokens)` for `UF-15` savings pills.
pub fn local_savings_counters() -> (u32, u32, u64) {
    global_efficiency()
        .lock()
        .map(|e| (e.local_free_turns, e.total_turns, e.saved_tokens))
        .unwrap_or((0, 0, 0))
}

/// Updates the active model display and escalation reason on model pick or provider reroute.
#[allow(dead_code)]
pub fn record_model_turn(raw_model: &str, is_local_free: bool, switch_reason: Option<String>) {
    if let Ok(mut eff) = global_efficiency().lock() {
        eff.model_display = friendly_model_name(raw_model);
        eff.is_local_free = is_local_free;
        eff.switch_reason = switch_reason;
    }
}

/// Updates live turn token totals and cumulative cache/local savings.
#[allow(dead_code)]
pub fn record_token_usage(input_tokens: u64, cached_tokens: u64, output_tokens: u64) {
    if let Ok(mut eff) = global_efficiency().lock() {
        eff.input_tokens = input_tokens;
        eff.cached_tokens = cached_tokens;
        eff.output_tokens = output_tokens;
        if eff.is_local_free {
            eff.saved_tokens = eff.saved_tokens.saturating_add(input_tokens.saturating_add(output_tokens));
        } else if cached_tokens > 0 {
            eff.saved_tokens = eff.saved_tokens.saturating_add(cached_tokens);
        }
    }
}

pub fn snapshot_for_goal_packet(active_lanes: u8) -> Value {
    let mut snap = global_efficiency()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if active_lanes > 0 {
        snap.active_lanes = active_lanes;
    }
    snap.to_packet_value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_local_free_and_cloud_step_up_cleanly_within_68_chars() {
        let local = TurnEfficiency {
            model_display: friendly_model_name("Holo-Pilot-4B-v2-Q4_K_M.gguf"),
            is_local_free: true,
            switch_reason: None,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 26,
            saved_tokens: 34_200,
            local_free_turns: 9,
            total_turns: 10,
            active_lanes: 2,
            display_label: Some("Display 2".into()),
        };
        let line_local = local.hud_footer_line();
        assert_eq!(
            line_local,
            "Holo-Pilot-4B (local free) | saved 34.2k | 2 lanes | Display 2"
        );
        assert!(line_local.chars().count() <= 68);
        assert_eq!(
            local.to_packet_value()["savings_pill"],
            "Holo-Pilot-4B | 9/10 free (90%) | 34.2k tok saved"
        );

        let cloud = TurnEfficiency {
            model_display: friendly_model_name("claude-opus-4-6"),
            is_local_free: false,
            switch_reason: Some("hard step".into()),
            input_tokens: 18_400,
            cached_tokens: 14_352,
            output_tokens: 140,
            saved_tokens: 22_000,
            local_free_turns: 4,
            total_turns: 10,
            active_lanes: 1,
            display_label: Some("Main".into()),
        };
        let line_cloud = cloud.hud_footer_line();
        assert_eq!(
            line_cloud,
            "Claude Opus (hard step) | 18.4k in 78% cached | Main"
        );
        assert!(line_cloud.chars().count() <= 68);
    }

    #[test]
    fn guards_zero_division_over_100_cache_and_long_display_names() {
        let weird = TurnEfficiency {
            model_display: "SuperLongModelIdentifierNameThatWouldOverflowTheCard".into(),
            is_local_free: false,
            switch_reason: Some("escalated after repeated timeout".into()),
            input_tokens: 500,
            cached_tokens: 999,
            output_tokens: 0,
            saved_tokens: 0,
            local_free_turns: 0,
            total_turns: 0,
            active_lanes: 4,
            display_label: Some("Studio Display Left Side".into()),
        };
        assert_eq!(weird.cache_hit_pct(), 100);
        assert!(weird.hud_footer_line().chars().count() <= 68);

        let zero = TurnEfficiency::default();
        assert_eq!(zero.cache_hit_pct(), 0);
        assert!(zero.hud_footer_line().is_empty());
    }
}
