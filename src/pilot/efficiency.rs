//! Live Efficiency, Model-Switch Reason, Multi-Monitor/Lane Meter (`UF-10`),
//! and Private `0600` Weekly Efficiency Ledger & Redacted Markdown Receipt Export (`UF-19`).
//!
//! Piggybacks a compact `<= 68`-char plain-English footer and 7-day savings summary
//! onto `goal_progress` packets (zero extra wire chatter), persists strictly rolling
//! 7-day numeric counters (`0` prompt text, atomic `0600`), and exports pure-ASCII
//! secret/path/IP/email-redacted Markdown run receipts.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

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
    let src = if is_local_free {
        SavingSource::LocalHolo
    } else {
        SavingSource::DomDelta
    };
    record_weekly_saving(src, true, saved_tokens, 0);
}

/// Returns `(local_free_turns, total_turns, saved_tokens)` for `UF-15` savings pills.
pub fn local_savings_counters() -> (u32, u32, u64) {
    global_efficiency()
        .lock()
        .map(|e| (e.local_free_turns, e.total_turns, e.saved_tokens))
        .unwrap_or((0, 0, 0))
}

/// Updates the active model display and escalation reason on model pick or provider reroute.
pub fn record_model_turn(raw_model: &str, is_local_free: bool, switch_reason: Option<String>) {
    if let Ok(mut eff) = global_efficiency().lock() {
        eff.model_display = friendly_model_name(raw_model);
        eff.is_local_free = is_local_free;
        eff.switch_reason = switch_reason;
    }
}

/// Updates live turn token totals and cumulative cache/local savings.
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
    let mut val = snap.to_packet_value();
    let weekly = global_weekly_summary();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("weekly_badge".into(), json!(weekly.badge_line));
        obj.insert("weekly_tokens_saved".into(), json!(weekly.total_tokens_saved));
        obj.insert("weekly_local_free_pct".into(), json!(weekly.local_free_pct));
    }
    val
}

// ---------------------------------------------------------------------------
// UF-19: Private 0600 Weekly Local-vs-Cloud Efficiency Ledger & Redacted Export
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyEfficiencyBucket {
    pub day_index: u64,
    pub local_free_turns: u32,
    pub total_turns: u32,
    pub zero_token_replays: u32,
    pub tokens_saved_local: u64,
    pub tokens_saved_dom_diff: u64,
    pub tokens_saved_video: u64,
    pub tokens_saved_replay: u64,
    pub wall_ms_saved: u64,
}

impl DailyEfficiencyBucket {
    pub fn total_tokens_saved(&self) -> u64 {
        self.tokens_saved_local
            .saturating_add(self.tokens_saved_dom_diff)
            .saturating_add(self.tokens_saved_video)
            .saturating_add(self.tokens_saved_replay)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavingSource {
    LocalHolo,
    DomDelta,
    VideoCadence,
    ZeroTokenReplay,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklySummary {
    pub days_tracked: usize,
    pub local_free_turns: u32,
    pub total_turns: u32,
    pub local_free_pct: u8,
    pub zero_token_replays: u32,
    pub total_tokens_saved: u64,
    pub wall_s_saved: u64,
    pub badge_line: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyEfficiencyLedger {
    buckets: Vec<DailyEfficiencyBucket>,
}

fn current_day_index() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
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

impl WeeklyEfficiencyLedger {
    pub fn record(
        &mut self,
        day_index: u64,
        source: SavingSource,
        is_turn: bool,
        tokens_saved: u64,
        wall_ms_saved: u64,
    ) {
        let bucket = if let Some(b) = self.buckets.iter_mut().find(|b| b.day_index == day_index) {
            b
        } else {
            self.buckets.push(DailyEfficiencyBucket {
                day_index,
                ..Default::default()
            });
            self.buckets.sort_by_key(|b| b.day_index);
            let max_day = self.buckets.last().map_or(day_index, |b| b.day_index);
            let min_keep = max_day.saturating_sub(6);
            self.buckets.retain(|b| b.day_index >= min_keep);
            self.buckets
                .iter_mut()
                .find(|b| b.day_index == day_index)
                .unwrap()
        };

        if is_turn {
            bucket.total_turns = bucket.total_turns.saturating_add(1);
            if matches!(
                source,
                SavingSource::LocalHolo | SavingSource::ZeroTokenReplay
            ) {
                bucket.local_free_turns = bucket.local_free_turns.saturating_add(1);
            }
        }
        match source {
            SavingSource::LocalHolo => {
                bucket.tokens_saved_local = bucket.tokens_saved_local.saturating_add(tokens_saved);
            }
            SavingSource::DomDelta => {
                bucket.tokens_saved_dom_diff =
                    bucket.tokens_saved_dom_diff.saturating_add(tokens_saved);
            }
            SavingSource::VideoCadence => {
                bucket.tokens_saved_video = bucket.tokens_saved_video.saturating_add(tokens_saved);
            }
            SavingSource::ZeroTokenReplay => {
                bucket.zero_token_replays = bucket.zero_token_replays.saturating_add(1);
                bucket.tokens_saved_replay =
                    bucket.tokens_saved_replay.saturating_add(tokens_saved);
            }
        }
        bucket.wall_ms_saved = bucket.wall_ms_saved.saturating_add(wall_ms_saved);
    }

    pub fn summarize(&self) -> WeeklySummary {
        let mut local_free_turns = 0u32;
        let mut total_turns = 0u32;
        let mut zero_token_replays = 0u32;
        let mut total_tokens_saved = 0u64;
        let mut wall_ms = 0u64;
        for b in &self.buckets {
            local_free_turns = local_free_turns.saturating_add(b.local_free_turns);
            total_turns = total_turns.saturating_add(b.total_turns);
            zero_token_replays = zero_token_replays.saturating_add(b.zero_token_replays);
            total_tokens_saved = total_tokens_saved.saturating_add(b.total_tokens_saved());
            wall_ms = wall_ms.saturating_add(b.wall_ms_saved);
        }
        let local_free_pct = if total_turns == 0 {
            0
        } else {
            ((u64::from(local_free_turns.min(total_turns)) * 100) / u64::from(total_turns)) as u8
        };
        let wall_s_saved = wall_ms / 1_000;
        let badge = format!(
            "7d: {} tok saved | {}% free | {}s saved",
            TurnEfficiency::format_k(total_tokens_saved),
            local_free_pct,
            wall_s_saved
        );
        WeeklySummary {
            days_tracked: self.buckets.len(),
            local_free_turns,
            total_turns,
            local_free_pct,
            zero_token_replays,
            total_tokens_saved,
            wall_s_saved,
            badge_line: clamp_chars(&badge, 68),
        }
    }

    /// Atomically persists numeric-only rolling 7-day counters with mode `0600` on Unix.
    pub fn save_0600(&self, path: &Path) -> Result<(), String> {
        use std::io::Write;
        static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let base_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("efficiency-ledger.json");
        let tmp_name = format!("{base_name}.{}.{seq}.tmp", std::process::id());
        let tmp = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
            _ => PathBuf::from(tmp_name),
        };
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp).map_err(|e| e.to_string())?;
        file.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut ledger: Self = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        ledger.buckets.sort_by_key(|b| b.day_index);
        if let Some(max_day) = ledger.buckets.last().map(|b| b.day_index) {
            let min_keep = max_day.saturating_sub(6);
            ledger.buckets.retain(|b| b.day_index >= min_keep);
        }
        Ok(ledger)
    }
}

pub fn global_weekly_ledger() -> &'static Mutex<WeeklyEfficiencyLedger> {
    static LEDGER: OnceLock<Mutex<WeeklyEfficiencyLedger>> = OnceLock::new();
    LEDGER.get_or_init(|| Mutex::new(WeeklyEfficiencyLedger::default()))
}

pub fn record_weekly_saving(
    source: SavingSource,
    is_turn: bool,
    tokens_saved: u64,
    wall_ms_saved: u64,
) {
    if let Ok(mut ledger) = global_weekly_ledger().lock() {
        ledger.record(
            current_day_index(),
            source,
            is_turn,
            tokens_saved,
            wall_ms_saved,
        );
    }
}

pub fn global_weekly_summary() -> WeeklySummary {
    global_weekly_ledger()
        .lock()
        .map(|l| l.summarize())
        .unwrap_or_else(|_| WeeklyEfficiencyLedger::default().summarize())
}

pub fn weekly_summary_json() -> Value {
    serde_json::to_value(global_weekly_summary()).unwrap_or_else(|_| json!({}))
}

pub fn persist_global_weekly_ledger(dir: &Path) -> Result<(), String> {
    let snapshot = global_weekly_ledger()
        .lock()
        .map(|l| l.clone())
        .map_err(|_| "weekly ledger lock poisoned".to_string())?;
    snapshot.save_0600(&dir.join("efficiency-ledger.json"))
}

fn contains_sk_secret(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"sk-" && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            return true;
        }
        i += 1;
    }
    false
}

fn is_secret_token(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    contains_sk_secret(tok)
        || tok.contains("AIza")
        || tok.contains("ghp_")
        || tok.contains("gho_")
        || tok.contains("xoxb-")
        || tok.contains("xoxp-")
        || low.contains("token=")
        || low.contains("secret=")
        || low.contains("api_key=")
        || low.contains("apikey=")
        || low.contains("password=")
        || low.contains(".ts.net")
}

fn is_email_token(tok: &str) -> bool {
    let t = tok.trim_matches(|c: char| {
        matches!(c, '<' | '>' | '"' | '\'' | ',' | '.' | ';' | ')' | '(')
    });
    let t = t
        .strip_prefix("mailto:")
        .or_else(|| t.strip_prefix("MAILTO:"))
        .unwrap_or(t);
    let mut parts = t.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    parts.next().is_none()
        && !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn is_tailscale_or_ipv4(tok: &str) -> bool {
    let mut t = tok.trim_matches(|c: char| {
        matches!(c, '"' | '\'' | ',' | ';' | ')' | '(' | ':' | '<' | '>')
    });
    if t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://") {
        t = &t[8..];
    } else if t.len() >= 7 && t[..7].eq_ignore_ascii_case("http://") {
        t = &t[7..];
    }
    let host_port = t.split(|c: char| matches!(c, '/' | '?' | '#')).next().unwrap_or(t);
    let base = host_port.split(':').next().unwrap_or(host_port);
    let parts: Vec<&str> = base.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok())
}

/// Redacts all `/Users/<name>`, `/home/<name>`, and `C:\Users\<name>` occurrences inside a token
/// (including `file:///Users/name/...`, colon/semicolon-joined lists, or `path=...` assignments).
fn redact_home_path(tok: &str) -> Option<String> {
    let mut cur = tok.to_owned();
    let mut changed = false;
    for _ in 0..16 {
        let mut step_changed = false;
        for marker in ["/Users/", "/home/"] {
            if let Some(pos) = cur.find(marker) {
                let prefix = &cur[..pos];
                let after = &cur[pos + marker.len()..];
                let next = if let Some(delim) =
                    after.find(|c: char| matches!(c, '/' | ':' | ';' | ',' | '"' | '\'' | ')' | ']'))
                {
                    format!("{prefix}~{}", &after[delim..])
                } else {
                    format!("{prefix}~")
                };
                cur = next;
                changed = true;
                step_changed = true;
                break;
            }
        }
        if step_changed {
            continue;
        }
        let low = cur.to_ascii_lowercase();
        if let Some(pos) = low.find("c:\\users\\") {
            let prefix = &cur[..pos];
            let after = &cur[pos + 9..];
            let next = if let Some(delim) = after
                .find(|c: char| matches!(c, '\\' | '/' | ';' | ',' | '"' | '\'' | ')' | ']'))
            {
                format!("{prefix}~{}", &after[delim..])
            } else {
                format!("{prefix}~")
            };
            cur = next;
            changed = true;
            continue;
        }
        break;
    }
    changed.then_some(cur)
}

/// Fail-closed redactor for shareable pure-ASCII Markdown goal receipts (`UF-19`).
pub fn redact_for_receipt(raw: &str) -> String {
    let words: Vec<&str> = raw.split_whitespace().collect();
    let mut out = Vec::with_capacity(words.len());
    let mut redact_next = false;
    for w in words {
        if redact_next {
            out.push("<redacted>".to_owned());
            redact_next = false;
            continue;
        }
        if w.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | '['))
            .eq_ignore_ascii_case("bearer")
        {
            out.push("Bearer".to_owned());
            redact_next = true;
            continue;
        }
        if is_secret_token(w) {
            out.push("<redacted>".to_owned());
        } else if is_email_token(w) {
            out.push("<email>".to_owned());
        } else if is_tailscale_or_ipv4(w) {
            out.push("<ip>".to_owned());
        } else if let Some(clean_path) = redact_home_path(w) {
            let ascii: String = clean_path
                .chars()
                .filter(|c| c.is_ascii() && !c.is_ascii_control())
                .collect();
            out.push(ascii);
        } else {
            let ascii: String = w
                .chars()
                .filter(|c| c.is_ascii() && !c.is_ascii_control())
                .collect();
            out.push(ascii);
        }
    }
    out.join(" ")
}

/// Renders a pure-ASCII, secret-scrubbed Markdown run receipt (`UF-19`).
pub fn render_redacted_receipt_md(
    goal_title: &str,
    status: &str,
    completed_steps: usize,
    total_steps: usize,
    duration_s: u64,
    artifacts: &[&str],
    weekly: &WeeklySummary,
) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# CircuitPaw Pilot Receipt: {}\n\n",
        redact_for_receipt(goal_title)
    ));
    md.push_str(&format!(
        "- Status: {} ({completed_steps}/{total_steps} steps in {duration_s}s)\n",
        redact_for_receipt(status)
    ));
    md.push_str(&format!("- 7-Day Savings: {}\n", weekly.badge_line));
    if !artifacts.is_empty() {
        md.push_str("- Artifacts:\n");
        for a in artifacts {
            md.push_str(&format!("  - `{}`\n", redact_for_receipt(a)));
        }
    }
    md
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

    #[test]
    fn weekly_ledger_rolls_7_days_persists_0600_and_redacts_secrets_paths_emails_ips() {
        let mut ledger = WeeklyEfficiencyLedger::default();
        ledger.record(100, SavingSource::LocalHolo, true, 50_000, 3_000);
        ledger.record(105, SavingSource::LocalHolo, true, 18_000, 2_200);
        ledger.record(106, SavingSource::DomDelta, false, 12_000, 800);
        ledger.record(107, SavingSource::ZeroTokenReplay, true, 42_000, 15_000);
        ledger.record(107, SavingSource::VideoCadence, false, 8_000, 0);

        let sum = ledger.summarize();
        assert_eq!(sum.days_tracked, 3);
        assert_eq!(sum.total_tokens_saved, 80_000);
        assert_eq!(sum.local_free_pct, 100);
        assert_eq!(sum.wall_s_saved, 18);
        assert!(sum.badge_line.chars().count() <= 68);

        let td = std::env::temp_dir().join(format!("wmcp-eff-ledger-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let p = td.join("efficiency-ledger.json");
        ledger.save_0600(&p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let reloaded = WeeklyEfficiencyLedger::load(&p).unwrap();
        assert_eq!(reloaded.summarize(), sum);
        let _ = std::fs::remove_dir_all(&td);

        let md = render_redacted_receipt_md(
            "Email alice@example.com with https://api.x.com?key=AIzaSy999 and Bearer mytok999 from workstation.tail123.ts.net 100.64.12.9 sk-secretkey",
            "succeeded",
            12,
            12,
            45,
            &[
                "file:///Users/alice/Documents/q4.pdf",
                "C:\\Users\\bob\\Desktop\\out.csv",
            ],
            &sum,
        );
        assert!(!md.contains("alice@example.com"));
        assert!(!md.contains("AIzaSy999"));
        assert!(!md.contains("mytok999"));
        assert!(!md.contains("sk-secretkey"));
        assert!(!md.contains("tail123.ts.net"));
        assert!(!md.contains("100.64.12.9"));
        assert!(!md.contains("/Users/alice/"));
        assert!(!md.contains("C:\\Users\\bob\\"));
        assert!(md.contains("<email>") && md.contains("<redacted>") && md.contains("<ip>"));
        assert!(md.contains("file://~/Documents/q4.pdf") && md.contains("~\\Desktop\\out.csv"));
        assert!(md.is_ascii());
    }

    #[test]
    fn redacts_multi_home_paths_http_ipv4_and_avoids_task_sk_false_positive() {
        let line = redact_for_receipt(
            "Run task-123 on http://100.64.0.1:8000/status with /Users/alice/a:/Users/bob/b key=sk-secret99",
        );
        assert!(line.contains("task-123"), "must not over-redact task-123: {line}");
        assert!(!line.contains("100.64.0.1"), "must redact http ipv4 URL: {line}");
        assert!(line.contains("<ip>"), "must replace http ipv4 URL with <ip>: {line}");
        assert!(!line.contains("alice") && !line.contains("bob"), "must redact all home paths: {line}");
        assert!(line.contains("~/a:~/b"), "expected ~/a:~/b in {line}");
        assert!(!line.contains("sk-secret99") && line.contains("<redacted>"));

        let win_multi = redact_for_receipt("C:\\Users\\alice\\a;C:\\Users\\bob\\b");
        assert_eq!(win_multi, "~\\a;~\\b");
    }
}
