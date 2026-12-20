//! Continuous Live Audio+Screen Session Rolling Compactor (`AF-41`).
//!
//! Keeps 30-120 minute Gemini Live / OpenAI Realtime / Local Holo4 sessions strictly
//! inside prompt token budgets with append-only Zone 1 verified digests (preserving
//! 100% byte-identical KV prefix across compactions), hard privacy-blank drops, and
//! deterministic `kv_epoch` rebases synced to `local_slot_pin` (`AF-34`).

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

pub const KEEP_HOT_TURNS: usize = 4;
pub const MAX_SEALED_SEGMENTS: usize = 24;
pub const MAX_DIGEST_CHARS: usize = 240;
pub const MAX_PINNED_CONSTRAINTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveProviderLane {
    LocalHolo4,
    GeminiLive,
    OpenAiRealtime,
}

impl From<super::live_stream::LiveProvider> for LiveProviderLane {
    fn from(p: super::live_stream::LiveProvider) -> Self {
        match p {
            super::live_stream::LiveProvider::LocalHolo4 => Self::LocalHolo4,
            super::live_stream::LiveProvider::GeminiLive => Self::GeminiLive,
            super::live_stream::LiveProvider::OpenAiRealtime => Self::OpenAiRealtime,
        }
    }
}

impl LiveProviderLane {
    pub const fn max_prompt_tokens(self) -> usize {
        match self {
            Self::LocalHolo4 => 6_000,
            Self::GeminiLive => 24_000,
            Self::OpenAiRealtime => 24_000,
        }
    }

    pub const fn zone2_seal_trigger_tokens(self) -> usize {
        match self {
            Self::LocalHolo4 => 1_200,
            Self::GeminiLive => 3_600,
            Self::OpenAiRealtime => 3_600,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveTurn {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub app: String,
    pub audio_transcript: String,
    pub screen_summary: String,
    pub verified_action: Option<String>,
    pub open_constraint: Option<String>,
    pub privacy_blanked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum IngestOutcome {
    AppendedHot,
    AppendedAndSealedSegment {
        segment_id: u64,
        kv_prefix_preserved: bool,
    },
    AppendedAndRebasedEpoch {
        new_kv_epoch: u64,
    },
    DroppedPrivacyBlanked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RenderedLiveContext {
    pub kv_epoch: u64,
    pub frozen_prefix: String,
    pub hot_tail: String,
    pub full_prompt: String,
    pub approx_tokens: usize,
    pub sealed_segments: usize,
    pub hot_turns: usize,
    pub privacy_dropped_turns: u64,
}

fn approx_tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

fn clean_ascii(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_space = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '.' | ',' | '-' | '_' | '/' | ':' | '=' | '(' | ')' | '[' | ']'
            )
        {
            out.push(ch);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
        if out.len() >= max_chars {
            break;
        }
    }
    out.trim().to_string()
}

fn format_hot_turn(t: &LiveTurn) -> String {
    let app = clean_ascii(&t.app, 28);
    let audio = clean_ascii(&t.audio_transcript, 140);
    let screen = clean_ascii(&t.screen_summary, 120);
    let mut line = format!("T{}(app={app}): say=\"{audio}\" view=\"{screen}\"", t.seq);
    if let Some(ref act) = t.verified_action {
        line.push_str(&format!(" ok=\"{}\"", clean_ascii(act, 64)));
    }
    if let Some(ref rule) = t.open_constraint {
        line.push_str(&format!(" rule=\"{}\"", clean_ascii(rule, 64)));
    }
    line
}

fn build_segment_digest(seg_id: u64, batch: &[LiveTurn]) -> String {
    let first_seq = batch.first().map(|t| t.seq).unwrap_or(0);
    let last_seq = batch.last().map(|t| t.seq).unwrap_or(0);
    let mut apps: Vec<String> = Vec::new();
    let mut actions: Vec<String> = Vec::new();
    let mut rules: Vec<String> = Vec::new();
    for t in batch {
        let a = clean_ascii(&t.app, 24);
        if !a.is_empty() && !apps.contains(&a) && apps.len() < 3 {
            apps.push(a);
        }
        if let Some(ref act) = t.verified_action {
            let ca = clean_ascii(act, 48);
            if !ca.is_empty() && actions.len() < 3 {
                actions.push(ca);
            }
        }
        if let Some(ref r) = t.open_constraint {
            let cr = clean_ascii(r, 48);
            if !cr.is_empty() && !rules.contains(&cr) && rules.len() < 2 {
                rules.push(cr);
            }
        }
    }
    let mut body = format!(
        "S{seg_id}[T{first_seq}..T{last_seq}] apps=[{}] done=[{}]",
        apps.join(","),
        actions.join(";")
    );
    if !rules.is_empty() {
        body.push_str(&format!(" rules=[{}]", rules.join(";")));
    }
    if body.len() > MAX_DIGEST_CHARS {
        body.truncate(MAX_DIGEST_CHARS);
    }
    body
}

pub struct LiveSessionCompactor {
    lane: LiveProviderLane,
    zone0_header: String,
    zone1_sealed: Vec<String>,
    zone2_hot: VecDeque<LiveTurn>,
    pinned_constraints: Vec<String>,
    zone2_tokens: usize,
    kv_epoch: u64,
    next_segment_id: u64,
    privacy_dropped_turns: u64,
    total_ingested_turns: u64,
    total_seals: u64,
    total_rebases: u64,
}

impl LiveSessionCompactor {
    pub fn new(lane: LiveProviderLane, system_header: &str) -> Self {
        Self {
            lane,
            zone0_header: clean_ascii(system_header, 1_200),
            zone1_sealed: Vec::with_capacity(MAX_SEALED_SEGMENTS),
            zone2_hot: VecDeque::with_capacity(32),
            pinned_constraints: Vec::with_capacity(MAX_PINNED_CONSTRAINTS),
            zone2_tokens: 0,
            kv_epoch: 1,
            next_segment_id: 1,
            privacy_dropped_turns: 0,
            total_ingested_turns: 0,
            total_seals: 0,
            total_rebases: 0,
        }
    }

    pub fn kv_epoch(&self) -> u64 {
        self.kv_epoch
    }

    /// Ingests one live audio+screen turn.
    /// - Hard privacy wall: `privacy_blanked == true` is dropped BEFORE entering Zone 2 or Zone 1.
    /// - Append-only sealing: seals oldest Zone 2 turns into Zone 1 digest, keeping
    ///   `Zone 0 + S1..S(k-1)` 100% byte-identical for KV-cache hits.
    pub fn ingest(&mut self, turn: LiveTurn) -> IngestOutcome {
        if turn.privacy_blanked {
            self.privacy_dropped_turns = self.privacy_dropped_turns.saturating_add(1);
            return IngestOutcome::DroppedPrivacyBlanked;
        }
        self.total_ingested_turns = self.total_ingested_turns.saturating_add(1);
        if let Some(ref rule) = turn.open_constraint {
            let cleaned = clean_ascii(rule, 64);
            if !cleaned.is_empty() && !self.pinned_constraints.contains(&cleaned) {
                if self.pinned_constraints.len() >= MAX_PINNED_CONSTRAINTS {
                    self.pinned_constraints.remove(0);
                }
                self.pinned_constraints.push(cleaned);
            }
        }
        let rendered_tok = approx_tokens(&format_hot_turn(&turn));
        self.zone2_hot.push_back(turn);
        self.zone2_tokens = self.zone2_tokens.saturating_add(rendered_tok);

        let need_seal = self.zone2_hot.len() > KEEP_HOT_TURNS + 4
            || (self.zone2_tokens >= self.lane.zone2_seal_trigger_tokens()
                && self.zone2_hot.len() > KEEP_HOT_TURNS);
        if !need_seal {
            return IngestOutcome::AppendedHot;
        }

        let seal_count = self.zone2_hot.len().saturating_sub(KEEP_HOT_TURNS);
        let mut batch = Vec::with_capacity(seal_count);
        for _ in 0..seal_count {
            if let Some(t) = self.zone2_hot.pop_front() {
                batch.push(t);
            }
        }
        self.zone2_tokens = self
            .zone2_hot
            .iter()
            .map(|t| approx_tokens(&format_hot_turn(t)))
            .sum();

        let seg_id = self.next_segment_id;
        self.next_segment_id = self.next_segment_id.saturating_add(1);
        let digest = build_segment_digest(seg_id, &batch);

        let projected_prefix_tok = approx_tokens(&self.zone0_header)
            + self
                .zone1_sealed
                .iter()
                .map(|s| approx_tokens(s))
                .sum::<usize>()
            + approx_tokens(&digest);
        if self.zone1_sealed.len() >= MAX_SEALED_SEGMENTS
            || projected_prefix_tok + self.zone2_tokens + 128 > self.lane.max_prompt_tokens()
        {
            let rules_carry = if self.pinned_constraints.is_empty() {
                String::new()
            } else {
                format!(" rules=[{}]", self.pinned_constraints.join(";"))
            };
            let ckpt = format!(
                "EPOCH_CHECKPOINT(prev_epoch={},sealed_up_to=S{}){}",
                self.kv_epoch,
                seg_id.saturating_sub(1),
                rules_carry
            );
            let mut keep_recent = self.zone1_sealed.len().min(6);
            loop {
                let start = self.zone1_sealed.len().saturating_sub(keep_recent);
                let tail_tok: usize = self.zone1_sealed[start..]
                    .iter()
                    .map(|s| approx_tokens(s))
                    .sum();
                let total = approx_tokens(&self.zone0_header)
                    + approx_tokens(&ckpt)
                    + tail_tok
                    + approx_tokens(&digest)
                    + self.zone2_tokens
                    + 64;
                if total <= self.lane.max_prompt_tokens() || keep_recent == 0 {
                    let mut rolled = Vec::with_capacity(keep_recent + 2);
                    rolled.push(ckpt);
                    rolled.extend_from_slice(&self.zone1_sealed[start..]);
                    rolled.push(digest);
                    self.zone1_sealed = rolled;
                    break;
                }
                keep_recent = keep_recent.saturating_sub(2);
            }
            self.kv_epoch = self.kv_epoch.saturating_add(1);
            self.total_rebases = self.total_rebases.saturating_add(1);
            return IngestOutcome::AppendedAndRebasedEpoch {
                new_kv_epoch: self.kv_epoch,
            };
        }

        self.zone1_sealed.push(digest);
        self.total_seals = self.total_seals.saturating_add(1);
        IngestOutcome::AppendedAndSealedSegment {
            segment_id: seg_id,
            kv_prefix_preserved: true,
        }
    }

    /// Integrates with `UF-20` `POST /ui/privacy-wipe`: scrubs all Zone 1 + Zone 2 memory
    /// and pinned session constraints, bumping `kv_epoch` so `AF-34` KV slots reset cleanly.
    pub fn panic_wipe(&mut self) -> usize {
        let cleared =
            self.zone1_sealed.len() + self.zone2_hot.len() + self.pinned_constraints.len();
        self.zone1_sealed.clear();
        self.zone2_hot.clear();
        self.pinned_constraints.clear();
        self.zone2_tokens = 0;
        self.kv_epoch = self.kv_epoch.saturating_add(1);
        cleared
    }

    pub fn render(&self) -> RenderedLiveContext {
        let mut frozen = String::with_capacity(512 + self.zone1_sealed.len() * 128);
        frozen.push_str("[ZONE0]\n");
        frozen.push_str(&self.zone0_header);
        frozen.push_str("\n[ZONE1_SEALED]\n");
        for seg in &self.zone1_sealed {
            frozen.push_str(seg);
            frozen.push('\n');
        }
        let mut hot = String::from("[ZONE2_HOT]\n");
        for t in &self.zone2_hot {
            hot.push_str(&format_hot_turn(t));
            hot.push('\n');
        }
        let mut full = String::with_capacity(frozen.len() + hot.len());
        full.push_str(&frozen);
        full.push_str(&hot);
        let tok = approx_tokens(&full);
        RenderedLiveContext {
            kv_epoch: self.kv_epoch,
            frozen_prefix: frozen,
            hot_tail: hot,
            full_prompt: full,
            approx_tokens: tok,
            sealed_segments: self.zone1_sealed.len(),
            hot_turns: self.zone2_hot.len(),
            privacy_dropped_turns: self.privacy_dropped_turns,
        }
    }

    pub fn status_json(&self) -> Value {
        let approx_prompt_tokens = approx_tokens(&self.zone0_header)
            + self
                .zone1_sealed
                .iter()
                .map(|s| approx_tokens(s))
                .sum::<usize>()
            + self.zone2_tokens;
        json!({
            "lane": self.lane,
            "kv_epoch": self.kv_epoch,
            "max_prompt_tokens": self.lane.max_prompt_tokens(),
            "approx_prompt_tokens": approx_prompt_tokens,
            "sealed_segments": self.zone1_sealed.len(),
            "hot_turns": self.zone2_hot.len(),
            "pinned_constraints": self.pinned_constraints.len(),
            "privacy_dropped_turns": self.privacy_dropped_turns,
            "total_ingested_turns": self.total_ingested_turns,
            "total_seals": self.total_seals,
            "total_rebases": self.total_rebases,
        })
    }
}

pub fn global_live_compactor() -> &'static Mutex<LiveSessionCompactor> {
    static COMP: OnceLock<Mutex<LiveSessionCompactor>> = OnceLock::new();
    COMP.get_or_init(|| {
        Mutex::new(LiveSessionCompactor::new(
            LiveProviderLane::LocalHolo4,
            "CircuitPaw Pilot Live Session: strict safety and zero retention",
        ))
    })
}

pub fn ingest_global_live_turn(turn: LiveTurn) -> IngestOutcome {
    let outcome = global_live_compactor()
        .lock()
        .map(|mut c| c.ingest(turn))
        .unwrap_or(IngestOutcome::DroppedPrivacyBlanked);
    if let IngestOutcome::AppendedAndRebasedEpoch { new_kv_epoch } = outcome {
        let _ = super::local_slot_pin::advance_global_kv_epoch(new_kv_epoch);
    }
    outcome
}

pub fn panic_wipe_global_live_compactor() -> usize {
    let (wiped, new_epoch) = global_live_compactor()
        .lock()
        .map(|mut c| {
            let n = c.panic_wipe();
            (n, c.kv_epoch())
        })
        .unwrap_or((0, 0));
    if new_epoch > 0 {
        let _ = super::local_slot_pin::advance_global_kv_epoch(new_epoch);
    }
    wiped
}

pub fn live_compactor_status_json() -> Value {
    global_live_compactor()
        .lock()
        .map(|c| c.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_turn(seq: u64, blanked: bool) -> LiveTurn {
        LiveTurn {
            seq,
            timestamp_ms: seq * 2_000,
            app: if blanked {
                "1Password".into()
            } else {
                "Excel".into()
            },
            audio_transcript: if blanked {
                "my secret password is hunter2".into()
            } else {
                format!("Check row {seq} total and verify formulas stay intact")
            },
            screen_summary: if blanked {
                "Vault Master Password Field".into()
            } else {
                format!("Budget.xlsx sheet1 row {seq} visible")
            },
            verified_action: Some(format!("verified_row_{seq}")),
            open_constraint: if seq == 2 {
                Some("keep formulas intact".into())
            } else {
                None
            },
            privacy_blanked: blanked,
        }
    }

    #[test]
    fn preserves_kv_prefix_drops_privacy_blanked_caps_2h_budget_and_wipes_cleanly() {
        let mut comp = LiveSessionCompactor::new(
            LiveProviderLane::LocalHolo4,
            "CircuitPaw Pilot Live Session: strict safety and zero retention",
        );

        assert_eq!(
            comp.ingest(mk_turn(1, true)),
            IngestOutcome::DroppedPrivacyBlanked
        );

        let mut prefix_after_s1 = String::new();
        let mut saw_s1 = false;
        let mut saw_s2 = false;
        for seq in 2..=25u64 {
            let res = comp.ingest(mk_turn(seq, false));
            if let IngestOutcome::AppendedAndSealedSegment {
                segment_id: 1,
                kv_prefix_preserved,
            } = res
            {
                assert!(kv_prefix_preserved);
                prefix_after_s1 = comp.render().frozen_prefix;
                saw_s1 = true;
            } else if let IngestOutcome::AppendedAndSealedSegment {
                segment_id: 2,
                kv_prefix_preserved,
            } = res
            {
                assert!(kv_prefix_preserved);
                let after_s2 = comp.render();
                assert!(
                    after_s2.frozen_prefix.starts_with(&prefix_after_s1),
                    "Zone 0 + S1 MUST remain 100% byte-identical on S2 append!"
                );
                assert!(after_s2.full_prompt.contains("keep formulas intact"));
                saw_s2 = true;
            }
        }
        assert!(saw_s1 && saw_s2);

        let mut rebased = false;
        for seq in 26..=320u64 {
            let blanked = seq % 29 == 0;
            if matches!(
                comp.ingest(mk_turn(seq, blanked)),
                IngestOutcome::AppendedAndRebasedEpoch { .. }
            ) {
                rebased = true;
            }
            let r = comp.render();
            assert!(r.approx_tokens <= LiveProviderLane::LocalHolo4.max_prompt_tokens());
            assert!(!r.full_prompt.contains("hunter2"));
            assert!(!r.full_prompt.contains("1Password"));
            assert!(!r.full_prompt.contains("Vault Master"));
        }
        assert!(rebased);
        assert!(comp.render().privacy_dropped_turns >= 10);
        assert!(comp.render().full_prompt.contains("keep formulas intact"));

        let prev_epoch = comp.render().kv_epoch;
        let wiped = comp.panic_wipe();
        assert!(wiped > 0);
        let after_wipe = comp.render();
        assert_eq!(after_wipe.sealed_segments, 0);
        assert_eq!(after_wipe.hot_turns, 0);
        assert_eq!(after_wipe.kv_epoch, prev_epoch + 1);
    }
}
