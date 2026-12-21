//! Speculative Parallel Read-Only Pre-Execution Tree (`AF-45`).
//!
//! Plans and tracks bounded strictly read-only probes (`SnapshotWindow`,
//! `LookRegion`, `BrowserSmartRead`, `FileStatOrPeek`) during live voice /
//! multimodal streaming and pre-flight `Batch` planning above `prewarm_cache.rs`:
//! - Structural zero-side-effect wall: mutating/committing verbs (`Click`,
//!   `Type`, `Shortcut`, `PowerShell`, `App`, `Move`, `Delete`, `Send`, `Batch`,
//!   etc.) and sensitive/SSRF/traversal targets are rejected fail-closed.
//! - O(1) barge-in / mutation generation invalidation (`bump_generation()`):
//!   superseded completions are hard-dropped (`DiscardedStaleGeneration`).
//! - Hard privacy blank wall: `set_privacy_blanked(true)` immediately wipes all
//!   branches and blocks scheduling/completion until unblanked.
//! - Bounded fan-out (`<= 4` branches, `<= 128 KB` total RAM, `450 ms` deadline).

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

pub const MAX_PARALLEL_PROBES: usize = 4;
pub const MAX_TOTAL_RESULT_BYTES: usize = 128 * 1024;
pub const PROBE_DEADLINE_MS: u64 = 450;

/// Strictly read-only probe verbs (zero mutating variants exist by type construction).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadOnlyProbeVerb {
    SnapshotWindow,
    LookRegion,
    BrowserSmartRead,
    FileStatOrPeek,
}

impl ReadOnlyProbeVerb {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SnapshotWindow => "snapshot_window",
            Self::LookRegion => "look_region",
            Self::BrowserSmartRead => "browser_smart_read",
            Self::FileStatOrPeek => "file_stat_or_peek",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProbeKey {
    pub verb: ReadOnlyProbeVerb,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateProbe {
    pub raw_verb: String,
    pub target: String,
    pub confidence_pct: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledBranch {
    pub branch_id: u64,
    pub generation_id: u64,
    pub key: ProbeKey,
    pub deadline_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeSubmitOutcome {
    StoredInTree { total_bytes: usize },
    DiscardedStaleGeneration,
    DiscardedExpiredDeadline,
    DiscardedPrivacyBlanked,
    DiscardedBudgetExceeded,
    UnknownBranch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedProbeHit {
    pub key: ProbeKey,
    pub generation_id: u64,
    pub payload: String,
}

pub fn parse_strict_readonly_verb(raw: &str) -> Option<ReadOnlyProbeVerb> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "snapshot" | "snapshot_window" => Some(ReadOnlyProbeVerb::SnapshotWindow),
        "look" | "look_region" => Some(ReadOnlyProbeVerb::LookRegion),
        "browser_read" | "browser_smart_read" | "smart_read" => {
            Some(ReadOnlyProbeVerb::BrowserSmartRead)
        }
        "file_read" | "file_peek" | "file_stat" => Some(ReadOnlyProbeVerb::FileStatOrPeek),
        // Click, Type, Scroll, Delete, Send, Write, PowerShell, Shortcut, App, Batch -> None
        _ => None,
    }
}

pub fn sanitize_target(verb: ReadOnlyProbeVerb, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if [
        "1password",
        "keychain",
        "bitwarden",
        "keepass",
        "bank",
        "password",
        ".ssh",
        "id_rsa",
        "config.toml",
        ".env",
        "credentials",
        "cookies",
        "oauth_client_secret",
    ]
    .iter()
    .any(|s| low.contains(s))
    {
        return None;
    }
    if verb == ReadOnlyProbeVerb::FileStatOrPeek {
        if trimmed.contains("..")
            || low.contains("%2e")
            || low.contains("%2f")
            || low.contains("%5c")
            || trimmed.starts_with('~')
            || trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || trimmed.contains(':')
        {
            return None;
        }
        return Some(trimmed.to_string());
    }
    if verb == ReadOnlyProbeVerb::BrowserSmartRead {
        if low.contains("://") {
            // Reuse full IPv4 + IPv6 SSRF and tailnet guard from duo_handoff.
            if !super::duo_handoff::is_valid_http_url(trimmed) || low.contains(".ts.net") {
                return None;
            }
        } else if low.starts_with("file:")
            || low.starts_with("javascript:")
            || low.starts_with("data:")
            || low.contains("127.")
            || low.contains("localhost")
            || low.contains("169.254.")
            || low.contains("[::")
            || low.contains(".ts.net")
        {
            return None;
        }
    }
    Some(low)
}

pub struct SpeculativeProbeTree {
    generation_id: u64,
    privacy_blanked: bool,
    next_branch_id: u64,
    active_keys: HashSet<ProbeKey>,
    scheduled: HashMap<u64, ScheduledBranch>,
    completed: HashMap<ProbeKey, CompletedProbeHit>,
    total_bytes: usize,
    pub total_scheduled: u64,
    pub total_hits_consumed: u64,
    pub batch_prefences_run: u64,
    pub rejected_mutating_or_unsafe: u64,
    pub discarded_stale_completions: u64,
}

impl Default for SpeculativeProbeTree {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeculativeProbeTree {
    pub fn new() -> Self {
        Self {
            generation_id: 1,
            privacy_blanked: false,
            next_branch_id: 1,
            active_keys: HashSet::new(),
            scheduled: HashMap::new(),
            completed: HashMap::new(),
            total_bytes: 0,
            total_scheduled: 0,
            total_hits_consumed: 0,
            batch_prefences_run: 0,
            rejected_mutating_or_unsafe: 0,
            discarded_stale_completions: 0,
        }
    }

    pub fn generation_id(&self) -> u64 {
        self.generation_id
    }

    pub fn is_privacy_blanked(&self) -> bool {
        self.privacy_blanked
    }

    /// O(1) invalidation on barge-in, user input, or mutating batch execution.
    pub fn bump_generation(&mut self) -> u64 {
        self.generation_id = self.generation_id.saturating_add(1);
        self.active_keys.clear();
        self.scheduled.clear();
        self.completed.clear();
        self.total_bytes = 0;
        self.generation_id
    }

    pub fn set_privacy_blanked(&mut self, blanked: bool) -> usize {
        self.privacy_blanked = blanked;
        if blanked {
            let wiped = self.scheduled.len().saturating_add(self.completed.len());
            self.bump_generation();
            wiped
        } else {
            0
        }
    }

    pub fn panic_wipe(&mut self) -> usize {
        let wiped = self.scheduled.len().saturating_add(self.completed.len());
        self.bump_generation();
        wiped
    }

    /// Atomic mid-sentence pivot: wipes all speculative read-only branches, bumps generation,
    /// and returns `(wiped_branches, new_generation_id)` with 0 possible side-effect leaks.
    pub fn pivot_and_discard_all(&mut self) -> (usize, u64) {
        let wiped = self.panic_wipe();
        (wiped, self.generation_id)
    }

    pub fn rejected_mutating_or_unsafe(&self) -> u64 {
        self.rejected_mutating_or_unsafe
    }

    /// Plans up to `MAX_PARALLEL_PROBES` (4) strictly read-only speculative branches,
    /// deduplicating identical probes across rapid ASR partial revisions.
    pub fn plan_fanout(
        &mut self,
        candidates: &[CandidateProbe],
        now_ms: u64,
    ) -> Vec<ScheduledBranch> {
        if self.privacy_blanked {
            return Vec::new();
        }
        let mut ranked: Vec<&CandidateProbe> = candidates.iter().collect();
        ranked.sort_by(|a, b| b.confidence_pct.cmp(&a.confidence_pct));

        let mut newly_scheduled = Vec::new();
        for cand in ranked {
            if self.active_keys.len() >= MAX_PARALLEL_PROBES {
                break;
            }
            let Some(verb) = parse_strict_readonly_verb(&cand.raw_verb) else {
                self.rejected_mutating_or_unsafe =
                    self.rejected_mutating_or_unsafe.saturating_add(1);
                continue;
            };
            let Some(target) = sanitize_target(verb, &cand.target) else {
                self.rejected_mutating_or_unsafe =
                    self.rejected_mutating_or_unsafe.saturating_add(1);
                continue;
            };
            let key = ProbeKey { verb, target };
            if !self.active_keys.insert(key.clone()) {
                continue;
            }
            let branch_id = self.next_branch_id;
            self.next_branch_id = self.next_branch_id.saturating_add(1);
            let branch = ScheduledBranch {
                branch_id,
                generation_id: self.generation_id,
                key,
                deadline_ms: now_ms.saturating_add(PROBE_DEADLINE_MS),
            };
            self.scheduled.insert(branch_id, branch.clone());
            self.total_scheduled = self.total_scheduled.saturating_add(1);
            newly_scheduled.push(branch);
        }
        newly_scheduled
    }

    pub fn complete_branch(
        &mut self,
        branch_id: u64,
        branch_gen: u64,
        payload: String,
        now_ms: u64,
    ) -> ProbeSubmitOutcome {
        if self.privacy_blanked {
            self.discarded_stale_completions =
                self.discarded_stale_completions.saturating_add(1);
            return ProbeSubmitOutcome::DiscardedPrivacyBlanked;
        }
        if branch_gen != self.generation_id {
            self.discarded_stale_completions =
                self.discarded_stale_completions.saturating_add(1);
            return ProbeSubmitOutcome::DiscardedStaleGeneration;
        }
        let Some(branch) = self.scheduled.remove(&branch_id) else {
            return ProbeSubmitOutcome::UnknownBranch;
        };
        if now_ms > branch.deadline_ms {
            self.discarded_stale_completions =
                self.discarded_stale_completions.saturating_add(1);
            return ProbeSubmitOutcome::DiscardedExpiredDeadline;
        }
        let add_bytes = payload.len();
        if self.total_bytes.saturating_add(add_bytes) > MAX_TOTAL_RESULT_BYTES {
            return ProbeSubmitOutcome::DiscardedBudgetExceeded;
        }
        self.total_bytes += add_bytes;
        self.completed.insert(
            branch.key.clone(),
            CompletedProbeHit {
                key: branch.key,
                generation_id: branch_gen,
                payload,
            },
        );
        ProbeSubmitOutcome::StoredInTree {
            total_bytes: self.total_bytes,
        }
    }

    pub fn take_hit(&mut self, verb: ReadOnlyProbeVerb, target: &str) -> Option<CompletedProbeHit> {
        if self.privacy_blanked {
            return None;
        }
        let norm = if verb == ReadOnlyProbeVerb::FileStatOrPeek {
            target.trim().to_string()
        } else {
            target.trim().to_ascii_lowercase()
        };
        let key = ProbeKey { verb, target: norm };
        let hit = self.completed.remove(&key)?;
        self.total_bytes = self.total_bytes.saturating_sub(hit.payload.len());
        self.total_hits_consumed = self.total_hits_consumed.saturating_add(1);
        Some(hit)
    }

    /// Extracts strictly read-only independent prefix probes from a validated `Batch`
    /// step array and hard-fences immediately at the first mutating/committing step.
    pub fn plan_readonly_batch_prefix(&mut self, steps: &[Value], now_ms: u64) -> Vec<ScheduledBranch> {
        self.batch_prefences_run = self.batch_prefences_run.saturating_add(1);
        let mut candidates = Vec::new();
        let mut hit_mutating_fence = false;
        for step in steps {
            let tool = step.get("tool").and_then(Value::as_str).unwrap_or("").trim();
            let args = step.get("args").unwrap_or(&Value::Null);
            let mapped = match tool {
                "Snapshot" => {
                    let target = args
                        .get("app")
                        .and_then(Value::as_str)
                        .or_else(|| args.get("window").and_then(Value::as_str))
                        .unwrap_or("active");
                    Some(("snapshot_window", target.to_owned()))
                }
                "Look" => {
                    let target = args
                        .get("app")
                        .and_then(Value::as_str)
                        .or_else(|| args.get("query").and_then(Value::as_str))
                        .unwrap_or("screen");
                    Some(("look_region", target.to_owned()))
                }
                "Browser" => {
                    let action = args
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(action.as_str(), "read" | "smart_read" | "tabs" | "title") {
                        let target = args
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("active-tab");
                        Some(("browser_smart_read", target.to_owned()))
                    } else {
                        None
                    }
                }
                "FileSystem" => {
                    let action = args
                        .get("mode")
                        .or_else(|| args.get("action"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(action.as_str(), "read" | "stat" | "list" | "info") {
                        let target = args.get("path").and_then(Value::as_str).unwrap_or("");
                        Some(("file_peek", target.to_owned()))
                    } else {
                        None
                    }
                }
                _ => None,
            };

            if let Some((verb, target)) = mapped {
                candidates.push(CandidateProbe {
                    raw_verb: verb.to_owned(),
                    target,
                    confidence_pct: 90,
                });
            } else {
                // Hard fence: stop speculative pre-planning at the first mutating/committing step.
                hit_mutating_fence = true;
                self.rejected_mutating_or_unsafe =
                    self.rejected_mutating_or_unsafe.saturating_add(1);
                break;
            }
        }
        if hit_mutating_fence && candidates.is_empty() {
            self.bump_generation();
            return Vec::new();
        }
        self.plan_fanout(&candidates, now_ms)
    }
}

static GLOBAL_SPECULATIVE_PROBE: OnceLock<Mutex<SpeculativeProbeTree>> = OnceLock::new();

pub fn global_speculative_probe() -> &'static Mutex<SpeculativeProbeTree> {
    GLOBAL_SPECULATIVE_PROBE.get_or_init(|| Mutex::new(SpeculativeProbeTree::new()))
}

pub fn sync_global_privacy_blanked(blanked: bool) {
    if let Ok(mut tree) = global_speculative_probe().lock() {
        let _ = tree.set_privacy_blanked(blanked);
    }
}

pub fn fence_global_batch_readonly_prefix(steps: &[Value]) -> usize {
    let now_ms = super::window_cache::now_epoch_ms();
    if let Ok(mut tree) = global_speculative_probe().lock() {
        return tree.plan_readonly_batch_prefix(steps, now_ms).len();
    }
    0
}

pub fn invalidate_global_speculative_probes() -> u64 {
    if let Ok(mut tree) = global_speculative_probe().lock() {
        return tree.bump_generation();
    }
    0
}

pub fn privacy_wipe_global_speculative_probes() -> usize {
    if let Ok(mut tree) = global_speculative_probe().lock() {
        return tree.panic_wipe();
    }
    0
}

pub fn speculative_probe_status_json() -> Value {
    if let Ok(tree) = global_speculative_probe().lock() {
        return json!({
            "generation_id": tree.generation_id(),
            "privacy_blanked": tree.is_privacy_blanked(),
            "active_branches": tree.scheduled.len(),
            "completed_hits_cached": tree.completed.len(),
            "total_bytes": tree.total_bytes,
            "max_parallel_probes": MAX_PARALLEL_PROBES,
            "max_total_bytes": MAX_TOTAL_RESULT_BYTES,
            "probe_deadline_ms": PROBE_DEADLINE_MS,
            "total_scheduled": tree.total_scheduled,
            "total_hits_consumed": tree.total_hits_consumed,
            "batch_prefences_run": tree.batch_prefences_run,
            "rejected_mutating_or_unsafe": tree.rejected_mutating_or_unsafe,
            "discarded_stale_completions": tree.discarded_stale_completions,
        });
    }
    json!({"generation_id": 0, "active_branches": 0})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mutations_ssrf_traversal_and_enforces_barge_in_privacy_invariants() {
        let mut tree = SpeculativeProbeTree::new();

        let planned = tree.plan_fanout(
            &[
                CandidateProbe {
                    raw_verb: "click".into(),
                    target: "Submit".into(),
                    confidence_pct: 99,
                },
                CandidateProbe {
                    raw_verb: "powershell".into(),
                    target: "rm -rf".into(),
                    confidence_pct: 99,
                },
                CandidateProbe {
                    raw_verb: "snapshot".into(),
                    target: "1Password".into(),
                    confidence_pct: 95,
                },
                CandidateProbe {
                    raw_verb: "file_peek".into(),
                    target: "../secret.txt".into(),
                    confidence_pct: 95,
                },
                CandidateProbe {
                    raw_verb: "file_peek".into(),
                    target: "%2e%2e/config.toml".into(),
                    confidence_pct: 95,
                },
                CandidateProbe {
                    raw_verb: "browser_read".into(),
                    target: "http://[0:0:0:0:0:0:0:1]/admin".into(),
                    confidence_pct: 95,
                },
                CandidateProbe {
                    raw_verb: "browser_read".into(),
                    target: "https://peer.example.ts.net/hub/status".into(),
                    confidence_pct: 95,
                },
                CandidateProbe {
                    raw_verb: "snapshot".into(),
                    target: "Excel".into(),
                    confidence_pct: 92,
                },
                CandidateProbe {
                    raw_verb: "browser_read".into(),
                    target: "https://docs.example.com/q4".into(),
                    confidence_pct: 88,
                },
                CandidateProbe {
                    raw_verb: "file_peek".into(),
                    target: "reports/q4.csv".into(),
                    confidence_pct: 82,
                },
                CandidateProbe {
                    raw_verb: "look".into(),
                    target: "toolbar".into(),
                    confidence_pct: 75,
                },
                CandidateProbe {
                    raw_verb: "snapshot".into(),
                    target: "Safari".into(),
                    confidence_pct: 50,
                },
            ],
            10_000,
        );
        assert_eq!(planned.len(), MAX_PARALLEL_PROBES);
        assert_eq!(tree.rejected_mutating_or_unsafe, 7);

        // Partial ASR duplicate ("excel" vs "Excel") is deduplicated
        let dup = tree.plan_fanout(
            &[CandidateProbe {
                raw_verb: "snapshot".into(),
                target: "excel".into(),
                confidence_pct: 95,
            }],
            10_050,
        );
        assert!(dup.is_empty());

        let b0 = &planned[0];
        let b1 = &planned[1];
        assert!(matches!(
            tree.complete_branch(b0.branch_id, b0.generation_id, "ax:excel:ok".into(), 10_120),
            ProbeSubmitOutcome::StoredInTree { .. }
        ));
        // Expired deadline discarded
        assert_eq!(
            tree.complete_branch(b1.branch_id, b1.generation_id, "late".into(), 10_600),
            ProbeSubmitOutcome::DiscardedExpiredDeadline
        );
        let hit = tree
            .take_hit(ReadOnlyProbeVerb::SnapshotWindow, "Excel")
            .expect("hit");
        assert_eq!(hit.payload, "ax:excel:ok");

        // O(1) barge-in invalidation drops stale completions
        let b2 = &planned[2];
        let g2 = tree.bump_generation();
        assert_eq!(g2, 2);
        assert_eq!(
            tree.complete_branch(b2.branch_id, b2.generation_id, "stale".into(), 10_150),
            ProbeSubmitOutcome::DiscardedStaleGeneration
        );

        // Hard privacy blank wall wipes and blocks
        let p2 = tree.plan_fanout(
            &[CandidateProbe {
                raw_verb: "snapshot".into(),
                target: "Notes".into(),
                confidence_pct: 90,
            }],
            20_000,
        );
        assert_eq!(p2.len(), 1);
        let wiped = tree.set_privacy_blanked(true);
        assert_eq!(wiped, 1);
        assert!(tree
            .plan_fanout(
                &[CandidateProbe {
                    raw_verb: "snapshot".into(),
                    target: "Notes".into(),
                    confidence_pct: 90,
                }],
                20_010,
            )
            .is_empty());
        assert_eq!(
            tree.complete_branch(p2[0].branch_id, p2[0].generation_id, "x".into(), 20_020),
            ProbeSubmitOutcome::DiscardedPrivacyBlanked
        );
    }

    #[test]
    fn batch_prefix_fences_at_first_mutating_step() {
        let mut tree = SpeculativeProbeTree::new();
        let steps = vec![
            json!({"tool": "Snapshot", "args": {"app": "Finder"}}),
            json!({"tool": "Browser", "args": {"action": "read", "url": "https://docs.example.com"}}),
            json!({"tool": "Click", "args": {"x": 100, "y": 200}}),
            json!({"tool": "Snapshot", "args": {"app": "Notes"}}),
        ];
        let branches = tree.plan_readonly_batch_prefix(&steps, 1_000);
        assert_eq!(branches.len(), 2);
        assert_eq!(branches[0].key.verb, ReadOnlyProbeVerb::SnapshotWindow);
        assert_eq!(branches[1].key.verb, ReadOnlyProbeVerb::BrowserSmartRead);
        assert_eq!(tree.rejected_mutating_or_unsafe, 1);

        // Mutating-first batch bumps generation and schedules 0 probes
        let mut_steps = vec![json!({"tool": "Type", "args": {"text": "hi"}})];
        let b2 = tree.plan_readonly_batch_prefix(&mut_steps, 2_000);
        assert!(b2.is_empty());
        assert_eq!(tree.generation_id(), 2);
    }
}
