//! Multi-Hour Goal Mode Memory Compactor & KV-Prefix-Stable Milestone Digest (`AF-28`).
//!
//! Solves context blowup and KV-cache thrashing across 50-500+ step autonomous Goal Mode
//! runs via a 3-Zone Append-Only KV Layout:
//! - Zone 0 (Immutable Pinned Prefix): goal title + user constraints. Never edited
//!   byte-for-byte across the entire session (100% KV-cache prefix preservation).
//! - Zone 1 (Append-Only Sealed Milestones): once a contiguous chunk of `chunk_size`
//!   (e.g., 10) steps is 100% completed with non-empty verified receipts, it seals once
//!   into an immutable milestone block `M1`, `M2`, ... appended after Zone 0. Earlier
//!   milestones never mutate when later milestones seal.
//! - Zone 2 (Live Working Window): active, incomplete, or unverified steps remain live
//!   verbatim (fail-closed: a step with `completed == true` but empty receipt is never
//!   folded into a verified milestone), plus `done_step_ids` preventing step repeats.

#![forbid(unsafe_code)]

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalStepRecord {
    pub seq: usize,
    pub step_id: String,
    pub title: String,
    pub completed: bool,
    pub receipt: Option<String>,
    pub artifact_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedMilestone {
    pub milestone_idx: usize,
    pub start_seq: usize,
    pub end_seq: usize,
    pub chunk_fingerprint: u64,
    pub rendered_block: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactedGoalContext {
    pub zone0_pinned_prefix: String,
    pub zone1_sealed_milestones: String,
    pub zone2_live_window: String,
    pub sealed_step_count: usize,
    pub live_step_count: usize,
    pub done_step_ids: Vec<String>,
    pub full_prompt: String,
}

fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    fnv1a_update(0xcbf29ce484222325u64, bytes)
}

fn is_verified_complete(s: &GoalStepRecord) -> bool {
    s.completed && s.receipt.as_deref().is_some_and(|r| !r.trim().is_empty())
}

fn is_safe_artifact_path(p: &str) -> bool {
    if p.is_empty() || p.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let low = p.to_ascii_lowercase();
    !(p.contains("..")
        || p.contains('\\')
        || low.contains("%2e%2e")
        || low.contains("%2e.")
        || low.contains(".%2e")
        || low.contains("%252e")
        || low.contains("%5c")
        || low.contains("%255c"))
}

fn clamp_one_line(s: &str, max_c: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_c {
        flat
    } else {
        let mut out: String = flat.chars().take(max_c.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

pub struct GoalMilestoneCompactor {
    chunk_size: usize,
    zone0_pinned_prefix: String,
    zone0_hash: u64,
    sealed: Vec<SealedMilestone>,
    sealed_up_to_len: usize,
}

impl GoalMilestoneCompactor {
    pub fn new(goal_title: &str, pinned_constraints: &[&str], chunk_size: usize) -> Self {
        let mut z0 = format!(
            "[GOAL] {}\n[CONSTRAINTS]\n",
            clamp_one_line(goal_title, 120)
        );
        for c in pinned_constraints {
            let clean = clamp_one_line(c, 120);
            if !clean.is_empty() {
                z0.push_str("- ");
                z0.push_str(&clean);
                z0.push('\n');
            }
        }
        let zone0_hash = fnv1a_64(z0.as_bytes());
        Self {
            chunk_size: chunk_size.clamp(4, 32),
            zone0_pinned_prefix: z0,
            zone0_hash,
            sealed: Vec::new(),
            sealed_up_to_len: 0,
        }
    }

    pub fn zone0_hash(&self) -> u64 {
        self.zone0_hash
    }

    pub fn sealed_milestones(&self) -> &[SealedMilestone] {
        &self.sealed
    }

    /// Fingerprints every verified field in a sealed chunk (`step_id`, verified state,
    /// `title`, `receipt`, and `artifact_path`) so TimeScrub Undo or receipt changes
    /// always invalidate stale milestones cleanly.
    fn chunk_fingerprint(chunk: &[GoalStepRecord]) -> u64 {
        let mut h = 0xcbf29ce484222325u64;
        for s in chunk {
            h = fnv1a_update(h, s.step_id.as_bytes());
            h = fnv1a_update(h, &[0xff, u8::from(is_verified_complete(s))]);
            h = fnv1a_update(h, s.title.as_bytes());
            h = fnv1a_update(h, &[0xff]);
            if let Some(rcpt) = s.receipt.as_deref() {
                h = fnv1a_update(h, rcpt.trim().as_bytes());
            }
            h = fnv1a_update(h, &[0xff]);
            if let Some(art) = s.artifact_path.as_deref() {
                h = fnv1a_update(h, art.trim().as_bytes());
            }
            h = fnv1a_update(h, &[0xfe]);
        }
        h
    }

    /// Seals any newly-completed contiguous verified chunks of `chunk_size` steps
    /// strictly append-only (never mutating Zone 0 or earlier milestones).
    /// If TimeScrub Undo rewound or mutated an already-sealed step, cleanly
    /// truncates back to the exact valid prefix so digests never lie.
    pub fn compact(&mut self, steps: &[GoalStepRecord]) -> CompactedGoalContext {
        let mut valid_milestones = 0usize;
        for (idx, m) in self.sealed.iter().enumerate() {
            let start = idx * self.chunk_size;
            let end = start + self.chunk_size;
            if end > steps.len() {
                break;
            }
            let chunk = &steps[start..end];
            if chunk.iter().all(is_verified_complete)
                && Self::chunk_fingerprint(chunk) == m.chunk_fingerprint
            {
                valid_milestones += 1;
            } else {
                break;
            }
        }
        if valid_milestones < self.sealed.len() {
            self.sealed.truncate(valid_milestones);
            self.sealed_up_to_len = valid_milestones * self.chunk_size;
        }

        while self.sealed_up_to_len + self.chunk_size <= steps.len() {
            let chunk = &steps[self.sealed_up_to_len..self.sealed_up_to_len + self.chunk_size];
            if !chunk.iter().all(is_verified_complete) {
                break;
            }
            let m_idx = self.sealed.len() + 1;
            let start_seq = chunk.first().map_or(0, |s| s.seq);
            let end_seq = chunk.last().map_or(0, |s| s.seq);
            let ids: Vec<&str> = chunk.iter().map(|s| s.step_id.as_str()).collect();
            let artifacts: Vec<String> = chunk
                .iter()
                .filter_map(|s| s.artifact_path.as_deref())
                .map(|p| clamp_one_line(p, 80))
                .filter(|p| is_safe_artifact_path(p))
                .collect();
            let art_part = if artifacts.is_empty() {
                String::new()
            } else {
                format!(" | artifacts: {}", artifacts.join(", "))
            };
            let first_t = clamp_one_line(&chunk[0].title, 40);
            let last_t = clamp_one_line(&chunk[chunk.len() - 1].title, 40);
            let rendered_block = format!(
                "[MILESTONE M{m_idx} steps {start_seq}..={end_seq}] {}/{} verified ({first_t} -> {last_t}){art_part} | done_ids: {}\n",
                chunk.len(),
                chunk.len(),
                ids.join(",")
            );
            self.sealed.push(SealedMilestone {
                milestone_idx: m_idx,
                start_seq,
                end_seq,
                chunk_fingerprint: Self::chunk_fingerprint(chunk),
                rendered_block,
            });
            self.sealed_up_to_len += self.chunk_size;
        }

        let mut zone1 = String::new();
        for m in &self.sealed {
            zone1.push_str(&m.rendered_block);
        }

        let live_slice = &steps[self.sealed_up_to_len.min(steps.len())..];
        let mut zone2 = String::from("[LIVE_WINDOW]\n");
        for s in live_slice {
            let status = if is_verified_complete(s) {
                "DONE"
            } else if s.completed {
                "UNVERIFIED_RECEIPT_MISSING"
            } else {
                "PENDING"
            };
            let rcpt = s
                .receipt
                .as_deref()
                .map(|r| clamp_one_line(r, 90))
                .unwrap_or_else(|| "-".into());
            zone2.push_str(&format!(
                "#{:03} [{}] {} ({}) rcpt={}\n",
                s.seq,
                status,
                s.step_id,
                clamp_one_line(&s.title, 56),
                rcpt
            ));
        }

        let done_step_ids: Vec<String> = steps
            .iter()
            .filter(|s| is_verified_complete(s))
            .map(|s| s.step_id.clone())
            .collect();

        let full_prompt = format!("{}{}{}", self.zone0_pinned_prefix, zone1, zone2);
        CompactedGoalContext {
            zone0_pinned_prefix: self.zone0_pinned_prefix.clone(),
            zone1_sealed_milestones: zone1,
            zone2_live_window: zone2,
            sealed_step_count: self.sealed_up_to_len,
            live_step_count: live_slice.len(),
            done_step_ids,
            full_prompt,
        }
    }

    /// Appends mid-run user constraints strictly inside Zone 2 (`UF-22`) while
    /// keeping `zone0_pinned_prefix + zone1_sealed_milestones` 100% byte-identical.
    pub fn render_prompt_with_constraints(
        &self,
        compacted: &CompactedGoalContext,
        mid_run_constraints: &[String],
    ) -> String {
        let mut out = format!(
            "{}{}",
            compacted.zone0_pinned_prefix, compacted.zone1_sealed_milestones
        );
        let clean: Vec<String> = mid_run_constraints
            .iter()
            .map(|c| clamp_one_line(c, 160))
            .filter(|c| !c.is_empty())
            .collect();
        if !clean.is_empty() {
            out.push_str("[MID_RUN_CONSTRAINTS]\n");
            for c in clean {
                out.push_str("- ");
                out.push_str(&c);
                out.push('\n');
            }
        }
        out.push_str(&compacted.zone2_live_window);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_steps(n: usize, missing_receipt_at: Option<usize>) -> Vec<GoalStepRecord> {
        (0..n)
            .map(|i| GoalStepRecord {
                seq: i + 1,
                step_id: format!("s{}", i + 1),
                title: format!("Process quarterly ledger batch item {i} and cross-check totals"),
                completed: true,
                receipt: if missing_receipt_at == Some(i) {
                    Some("   ".into())
                } else {
                    Some(format!(
                        "verified row {i} checksum=0x{:04x} matched ledger and saved cleanly",
                        i * 17
                    ))
                },
                artifact_path: if i % 10 == 9 {
                    Some(format!("/tmp/pilot_out/batch_{}.csv", i / 10 + 1))
                } else {
                    None
                },
            })
            .collect()
    }

    #[test]
    fn preserves_byte_exact_kv_prefix_across_100_steps_and_refuses_unverified_sealing() {
        let mut comp = GoalMilestoneCompactor::new(
            "Audit 100 quarterly invoices and export verified summary",
            &[
                "Never send email without 5s countdown",
                "Keep all receipts on disk",
            ],
            10,
        );
        assert_ne!(comp.zone0_hash(), 0);

        let steps_14 = make_steps(14, None);
        let c14 = comp.compact(&steps_14);
        assert_eq!(c14.sealed_step_count, 10);
        assert_eq!(c14.live_step_count, 4);
        let m1_bytes_initial = comp.sealed_milestones()[0].rendered_block.clone();
        let prefix_14 = format!("{}{}", c14.zone0_pinned_prefix, c14.zone1_sealed_milestones);

        let steps_100 = make_steps(100, None);
        let c100 = comp.compact(&steps_100);
        assert_eq!(c100.sealed_step_count, 100);
        assert_eq!(c100.live_step_count, 0);
        assert!(c100.full_prompt.starts_with(&prefix_14));
        assert_eq!(comp.sealed_milestones()[0].rendered_block, m1_bytes_initial);
        assert!(c100
            .full_prompt
            .contains("Never send email without 5s countdown"));
        assert!(c100.full_prompt.contains("/tmp/pilot_out/batch_10.csv"));

        let raw_bytes: usize = steps_100
            .iter()
            .map(|s| s.title.len() + s.receipt.as_deref().unwrap_or("").len() + 32)
            .sum();
        let saved_pct =
            100.0 * (raw_bytes.saturating_sub(c100.full_prompt.len())) as f64 / raw_bytes as f64;
        assert!(
            saved_pct >= 75.0,
            "expected >= 75% compaction on 100 steps, got {saved_pct:.1}%"
        );

        let mut rewound = steps_100;
        rewound[24].completed = false;
        rewound[24].receipt = None;
        let c_undo = comp.compact(&rewound);
        assert_eq!(c_undo.sealed_step_count, 20);
        assert_eq!(c_undo.live_step_count, 80);
        assert!(c_undo.full_prompt.starts_with(&prefix_14));

        let mut comp_bad = GoalMilestoneCompactor::new("Audit", &["No fake done"], 10);
        let bad_steps = make_steps(12, Some(6));
        let c_bad = comp_bad.compact(&bad_steps);
        assert_eq!(c_bad.sealed_step_count, 0);
        assert_eq!(c_bad.live_step_count, 12);
        assert!(c_bad
            .zone2_live_window
            .contains("UNVERIFIED_RECEIPT_MISSING"));
    }

    #[test]
    fn detects_modified_receipt_and_strips_traversal_artifacts_on_compact() {
        let mut comp = GoalMilestoneCompactor::new("Verify artifacts", &["Stay safe"], 10);
        let mut steps = make_steps(20, None);
        steps[4].artifact_path = Some("/tmp/pilot_out/%2e%2e/secret.txt".into());
        steps[5].artifact_path = Some("/tmp/pilot_out/%2E./secret2.txt".into());
        steps[6].artifact_path = Some("/tmp/pilot_out/.%2e/secret3.txt".into());
        steps[7].artifact_path = Some("/tmp/pilot_out/%252e%252e/secret4.txt".into());
        steps[8].artifact_path = Some("/tmp/pilot_out\\win\\escape.txt".into());
        steps[9].artifact_path = Some("/tmp/pilot_out/../etc/passwd".into());
        steps[10].artifact_path = Some("/tmp/pilot_out/%5cwin/escape2.txt".into());
        let c1 = comp.compact(&steps);
        assert_eq!(c1.sealed_step_count, 20);
        assert!(!c1.full_prompt.contains("../etc/passwd"));
        assert!(!c1.full_prompt.contains("secret.txt"));
        assert!(!c1.full_prompt.contains("secret2.txt"));
        assert!(!c1.full_prompt.contains("secret3.txt"));
        assert!(!c1.full_prompt.contains("secret4.txt"));
        assert!(!c1.full_prompt.contains("escape.txt"));
        assert!(!c1.full_prompt.contains("escape2.txt"));

        // Modifying a receipt in chunk 2 re-seals M2 cleanly while keeping M1 intact.
        let m1_before = comp.sealed_milestones()[0].rendered_block.clone();
        let m2_fp_before = comp.sealed_milestones()[1].chunk_fingerprint;
        steps[15].receipt = Some("retried checksum=0x9999".into());
        steps[19].artifact_path = Some("/tmp/pilot_out/batch_2_v2.csv".into());
        let c2 = comp.compact(&steps);
        assert_eq!(c2.sealed_step_count, 20);
        assert_eq!(comp.sealed_milestones()[0].rendered_block, m1_before);
        assert_ne!(comp.sealed_milestones()[1].chunk_fingerprint, m2_fp_before);
        assert!(c2.full_prompt.contains("/tmp/pilot_out/batch_2_v2.csv"));
    }
}
