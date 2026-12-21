//! Live Privacy Shield Activity Counter & Instant Zero-Retention Panic Scrub Pill (`UF-20`).
//!
//! Guarantees:
//! 1) Structurally zero-leak status projection: never stores or exposes sensitive app
//!    or window titles that triggered blanking (only numeric counts and scrub sequence).
//! 2) Strict Pip trans Liquid Glass palette tokens (`pilotSky` | `pilotViolet` | `pilotRose`,
//!    zero yellow/amber/orange, zero modal approval dialogs).
//! 3) Compact `<= 64`-char live status badge and `<= 68`-char scrub receipt line.
//! 4) Panic Scrub clears ephemeral RAM buffers (vision ring, prewarm cache, voice buffers,
//!    steer queue, OCR cache) while preserving durable SQLite Goal Mode checkpoints by
//!    default unless `include_checkpoints == true`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WipeCounters {
    pub vision_frames_wiped: usize,
    pub prewarm_entries_wiped: usize,
    pub voice_buffers_wiped: usize,
    pub steer_entries_wiped: usize,
    pub ocr_cache_cleared: bool,
    #[serde(default)]
    pub kv_slots_flushed: usize,
    #[serde(default)]
    pub window_cache_wiped: usize,
    #[serde(default)]
    pub live_compactor_entries_wiped: usize,
    #[serde(default)]
    pub ax_delta_frames_wiped: usize,
    #[serde(default)]
    pub speculative_probes_wiped: usize,
    #[serde(default)]
    pub ground_cache_wiped: usize,
    #[serde(default)]
    pub lookahead_entries_wiped: usize,
    pub checkpoints_wiped: usize,
}

impl WipeCounters {
    pub fn total_ephemeral_items(&self) -> usize {
        self.vision_frames_wiped
            .saturating_add(self.prewarm_entries_wiped)
            .saturating_add(self.voice_buffers_wiped)
            .saturating_add(self.steer_entries_wiped)
            .saturating_add(usize::from(self.ocr_cache_cleared))
            .saturating_add(self.kv_slots_flushed)
            .saturating_add(self.window_cache_wiped)
            .saturating_add(self.live_compactor_entries_wiped)
            .saturating_add(self.ax_delta_frames_wiped)
            .saturating_add(self.speculative_probes_wiped)
            .saturating_add(self.ground_cache_wiped)
            .saturating_add(self.lookahead_entries_wiped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyShieldSnapshot {
    pub zero_retention: bool,
    pub currently_blanking: bool,
    pub redacted_frames_total: u64,
    pub redacted_windows_total: u64,
    pub concealed_clipboards_blocked: u64,
    pub scrub_count: u64,
    pub palette: String,
    pub badge_line: String,
    pub last_scrub_line: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanicScrubReceipt {
    pub scrub_seq: u64,
    pub wiped_at_ms: u64,
    pub preserved_goal_checkpoints: bool,
    pub counters: WipeCounters,
    pub summary_line: String,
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

pub struct PrivacyShieldLedger {
    zero_retention: bool,
    currently_blanking: bool,
    redacted_frames_total: u64,
    redacted_windows_total: u64,
    concealed_clipboards_blocked: u64,
    scrub_count: u64,
    last_scrub_line: Option<String>,
}

impl PrivacyShieldLedger {
    pub fn new(zero_retention: bool) -> Self {
        Self {
            zero_retention,
            currently_blanking: false,
            redacted_frames_total: 0,
            redacted_windows_total: 0,
            concealed_clipboards_blocked: 0,
            scrub_count: 0,
            last_scrub_line: None,
        }
    }

    pub fn set_zero_retention(&mut self, on: bool) {
        self.zero_retention = on;
    }

    pub fn record_blanked_frame(&mut self, sensitive_windows: usize) {
        if sensitive_windows > 0 {
            self.currently_blanking = true;
            self.redacted_frames_total = self.redacted_frames_total.saturating_add(1);
            self.redacted_windows_total = self
                .redacted_windows_total
                .saturating_add(sensitive_windows as u64);
        } else {
            self.currently_blanking = false;
        }
    }

    pub fn set_currently_blanking(&mut self, blanking: bool) {
        self.currently_blanking = blanking;
    }

    pub fn record_concealed_clipboard_block(&mut self) {
        self.concealed_clipboards_blocked = self.concealed_clipboards_blocked.saturating_add(1);
    }

    /// Executes Panic Scrub accounting. Strictly preserves durable Goal Mode checkpoints
    /// unless `include_checkpoints == true`.
    pub fn record_panic_scrub(
        &mut self,
        mut counters: WipeCounters,
        include_checkpoints: bool,
        now_ms: u64,
    ) -> PanicScrubReceipt {
        if !include_checkpoints {
            counters.checkpoints_wiped = 0;
        }
        self.scrub_count = self.scrub_count.saturating_add(1);
        let items = counters.total_ephemeral_items();
        let ckpt_note = if include_checkpoints && counters.checkpoints_wiped > 0 {
            format!(" + {} checkpoints", counters.checkpoints_wiped)
        } else {
            " (goals kept)".into()
        };
        let raw = format!(
            "Scrub #{}: cleared {} RAM items{}",
            self.scrub_count, items, ckpt_note
        );
        let summary_line = clamp_chars(&raw, 68);
        self.last_scrub_line = Some(summary_line.clone());
        PanicScrubReceipt {
            scrub_seq: self.scrub_count,
            wiped_at_ms: now_ms,
            preserved_goal_checkpoints: !include_checkpoints,
            counters,
            summary_line,
        }
    }

    /// Structurally zero-leak status projection (never stores or emits sensitive app names).
    pub fn snapshot(&self) -> PrivacyShieldSnapshot {
        let palette = if !self.zero_retention {
            "pilotRose"
        } else if self.currently_blanking {
            "pilotViolet"
        } else {
            "pilotSky"
        };
        let head = if !self.zero_retention {
            "Shield Paused"
        } else if self.currently_blanking {
            "Shield Blanking"
        } else {
            "Shield Active"
        };
        let raw = if self.concealed_clipboards_blocked > 0 {
            format!(
                "{head} | {}f blanked | {} clip | {} scrubs",
                self.redacted_frames_total, self.concealed_clipboards_blocked, self.scrub_count
            )
        } else {
            format!(
                "{head} | {}f blanked | {} scrubs",
                self.redacted_frames_total, self.scrub_count
            )
        };
        PrivacyShieldSnapshot {
            zero_retention: self.zero_retention,
            currently_blanking: self.currently_blanking,
            redacted_frames_total: self.redacted_frames_total,
            redacted_windows_total: self.redacted_windows_total,
            concealed_clipboards_blocked: self.concealed_clipboards_blocked,
            scrub_count: self.scrub_count,
            palette: palette.to_owned(),
            badge_line: clamp_chars(&raw, 64),
            last_scrub_line: self.last_scrub_line.clone(),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn global_privacy_shield() -> &'static Mutex<PrivacyShieldLedger> {
    static SHIELD: OnceLock<Mutex<PrivacyShieldLedger>> = OnceLock::new();
    SHIELD.get_or_init(|| {
        Mutex::new(PrivacyShieldLedger::new(
            crate::privacy::global().is_zero_retention(),
        ))
    })
}

pub fn record_blanked_frame_global(sensitive_windows: usize) {
    if let Ok(mut s) = global_privacy_shield().lock() {
        s.record_blanked_frame(sensitive_windows);
    }
}

pub fn record_concealed_clipboard_block_global() {
    if let Ok(mut s) = global_privacy_shield().lock() {
        s.record_concealed_clipboard_block();
    }
}

pub fn sync_zero_retention_global(on: bool) {
    if let Ok(mut s) = global_privacy_shield().lock() {
        s.set_zero_retention(on);
    }
}

pub fn privacy_shield_snapshot_live() -> PrivacyShieldSnapshot {
    let zr = crate::privacy::global().is_zero_retention();
    let share_shielded = super::focus_shield::global_focus_shield_snapshot().mode
        == super::focus_shield::ShieldMode::ScreenShareShielded;
    let blanking = crate::privacy::global().check_frontmost_sensitive().is_some() || share_shielded;
    if let Ok(mut s) = global_privacy_shield().lock() {
        s.set_zero_retention(zr);
        s.set_currently_blanking(blanking);
        return s.snapshot();
    }
    PrivacyShieldLedger::new(zr).snapshot()
}

pub fn privacy_shield_snapshot_json() -> Value {
    serde_json::to_value(privacy_shield_snapshot_live()).unwrap_or_else(|_| json!({}))
}

/// Executes a live Panic Scrub across ephemeral RAM buffers (vision ring, prewarm cache,
/// voice buffers, steer queue, OCR cache), preserving durable Goal Mode checkpoints by
/// default unless `include_checkpoints == true`.
pub fn execute_panic_scrub(
    control: &crate::control::AgentControl,
    cfg_dir: &Path,
    include_checkpoints: bool,
) -> (PanicScrubReceipt, PrivacyShieldSnapshot) {
    let prewarm_entries_wiped = super::prewarm_cache::global_prewarm_cache()
        .lock()
        .map(|mut c| {
            let n = c.entry_count();
            let _ = c.clear();
            n
        })
        .unwrap_or(0);
    let kv_slots_flushed = super::local_slot_pin::flush_global_kv_slots();
    let window_cache_wiped = super::window_cache::privacy_wipe_global_window_cache();
    let live_compactor_entries_wiped = super::live_compactor::panic_wipe_global_live_compactor();
    let ax_delta_frames_wiped = super::local_gbnf_ax_delta::privacy_wipe_global_ax_delta_codec();
    let speculative_probes_wiped = super::speculative_probe::privacy_wipe_global_speculative_probes();
    let ground_cache_wiped = super::ground_cache::privacy_wipe_global_ground_cache();
    let lookahead_entries_wiped = super::lookahead_warmer::privacy_wipe_global_lookahead();
    let _ = super::zero_gap::bump_ground_fence_epoch();
    let rep = crate::privacy::global().wipe_ephemeral_memory_in(
        control,
        cfg_dir,
        include_checkpoints,
    );
    let counters = WipeCounters {
        vision_frames_wiped: rep.vision_frames_wiped,
        prewarm_entries_wiped,
        voice_buffers_wiped: rep.voice_buffers_wiped,
        steer_entries_wiped: rep.steer_entries_wiped,
        ocr_cache_cleared: rep.ocr_cache_cleared,
        kv_slots_flushed,
        window_cache_wiped,
        live_compactor_entries_wiped,
        ax_delta_frames_wiped,
        speculative_probes_wiped,
        ground_cache_wiped,
        lookahead_entries_wiped,
        checkpoints_wiped: rep.checkpoints_wiped,
    };
    let ts = now_ms();
    let (receipt, snap) = if let Ok(mut s) = global_privacy_shield().lock() {
        s.set_zero_retention(crate::privacy::global().is_zero_retention());
        s.set_currently_blanking(crate::privacy::global().check_frontmost_sensitive().is_some());
        let r = s.record_panic_scrub(counters, include_checkpoints, ts);
        let sn = s.snapshot();
        (r, sn)
    } else {
        let mut fallback = PrivacyShieldLedger::new(crate::privacy::global().is_zero_retention());
        let r = fallback.record_panic_scrub(counters, include_checkpoints, ts);
        let sn = fallback.snapshot();
        (r, sn)
    };
    (receipt, snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_redactions_uses_trans_palette_only_and_preserves_checkpoints_by_default() {
        let mut shield = PrivacyShieldLedger::new(true);
        let s0 = shield.snapshot();
        assert_eq!(s0.palette, "pilotSky");
        assert!(s0.badge_line.chars().count() <= 64);

        shield.record_blanked_frame(2);
        shield.record_concealed_clipboard_block();
        let s1 = shield.snapshot();
        assert_eq!(s1.palette, "pilotViolet");
        assert_eq!(s1.redacted_frames_total, 1);
        assert_eq!(s1.redacted_windows_total, 2);
        assert_eq!(s1.concealed_clipboards_blocked, 1);
        assert!(s1.badge_line.chars().count() <= 64);

        let r1 = shield.record_panic_scrub(
            WipeCounters {
                vision_frames_wiped: 48,
                prewarm_entries_wiped: 6,
                voice_buffers_wiped: 3,
                steer_entries_wiped: 2,
                ocr_cache_cleared: true,
                kv_slots_flushed: 0,
                window_cache_wiped: 0,
                live_compactor_entries_wiped: 0,
                ax_delta_frames_wiped: 0,
                speculative_probes_wiped: 0,
                ground_cache_wiped: 0,
                lookahead_entries_wiped: 0,
                checkpoints_wiped: 5,
            },
            false,
            10_000,
        );
        assert!(r1.preserved_goal_checkpoints);
        assert_eq!(r1.counters.checkpoints_wiped, 0);
        assert_eq!(r1.counters.total_ephemeral_items(), 60);
        assert!(r1.summary_line.contains("(goals kept)"));
        assert!(r1.summary_line.chars().count() <= 68);

        let r2 = shield.record_panic_scrub(
            WipeCounters {
                vision_frames_wiped: 2,
                prewarm_entries_wiped: 0,
                voice_buffers_wiped: 0,
                steer_entries_wiped: 0,
                ocr_cache_cleared: false,
                kv_slots_flushed: 0,
                window_cache_wiped: 0,
                live_compactor_entries_wiped: 0,
                ax_delta_frames_wiped: 0,
                speculative_probes_wiped: 0,
                ground_cache_wiped: 0,
                lookahead_entries_wiped: 0,
                checkpoints_wiped: 3,
            },
            true,
            11_000,
        );
        assert!(!r2.preserved_goal_checkpoints);
        assert_eq!(r2.counters.checkpoints_wiped, 3);
        assert!(r2.summary_line.contains("+ 3 checkpoints"));

        shield.set_zero_retention(false);
        assert_eq!(shield.snapshot().palette, "pilotRose");
    }
}
