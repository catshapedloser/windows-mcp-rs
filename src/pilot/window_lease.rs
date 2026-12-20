//! Deterministic Parallel-Lane Window, Clipboard, CDP-Tab & File Lease Scheduler (`AF-29`).
//!
//! Upgrades single-`window_id` leases in `src/pilot/aside.rs` with:
//! 1) Atomic all-or-nothing multi-resource acquisition (`Window`, `Clipboard`, `CdpTab`,
//!    cross-OS normalized `FilePath`) in canonical `BTreeMap` order (deadlock-free).
//! 2) Strictly monotonic Kleppmann fencing tokens (`fence_token: u64`) + `verify_fence`
//!    so a lane paused past TTL can never clobber a newer owner's shared resource.
//! 3) Cross-OS case/slash normalization rejecting `..`, encoded traversal, and control
//!    characters, plus `30 s` default TTL auto-reclaim and instant `release_lane`.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceKey {
    Clipboard,
    Window(u32),
    CdpTab(String),
    FilePath(String),
}

impl ResourceKey {
    pub fn file_path(raw: &str) -> Result<Self, &'static str> {
        let t = raw.trim();
        if t.is_empty() || t.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("invalid_file_path_lease_key");
        }
        let low = t.to_ascii_lowercase();
        if t.split(|c| c == '/' || c == '\\').any(|seg| seg == "..")
            || low.contains("%2e%2e")
            || low.contains("%2e.")
            || low.contains(".%2e")
            || low.contains("%252e")
            || low.contains("%5c")
            || low.contains("%255c")
        {
            return Err("path_traversal_in_lease_key");
        }
        let norm = t
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if norm.is_empty() {
            return Err("invalid_file_path_lease_key");
        }
        Ok(Self::FilePath(norm))
    }

    pub fn cdp_tab(raw: &str) -> Result<Self, &'static str> {
        let t = raw.trim();
        if t.is_empty() || t.len() > 128 || t.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("invalid_cdp_tab_lease_key");
        }
        Ok(Self::CdpTab(t.to_owned()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LeaseEntry {
    lane_id: String,
    fence_token: u64,
    acquired_ms: u64,
    expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcquireOutcome {
    Granted {
        fence_token: u64,
        resources_locked: usize,
    },
    Conflict {
        contested: ResourceKey,
        held_by_lane: String,
        retry_after_ms: u64,
    },
    InvalidRequest {
        reason: &'static str,
    },
}

pub struct LaneLeaseScheduler {
    ttl_ms: u64,
    next_fence: u64,
    leases: BTreeMap<ResourceKey, LeaseEntry>,
    grants_total: u64,
    conflicts_total: u64,
}

impl Default for LaneLeaseScheduler {
    fn default() -> Self {
        Self::new(30_000)
    }
}

impl LaneLeaseScheduler {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms: ttl_ms.clamp(1_000, 120_000),
            next_fence: 1,
            leases: BTreeMap::new(),
            grants_total: 0,
            conflicts_total: 0,
        }
    }

    pub fn active_lease_count(&mut self, now_ms: u64) -> usize {
        self.reap_expired(now_ms);
        self.leases.len()
    }

    fn reap_expired(&mut self, now_ms: u64) {
        self.leases.retain(|_, e| now_ms < e.expires_at_ms);
    }

    /// Atomically acquires all requested resources in deterministic canonical order.
    /// Either every resource is granted under one fresh monotonic `fence_token`,
    /// or zero new leases are mutated (`Conflict` / `InvalidRequest`).
    pub fn try_acquire_all(
        &mut self,
        lane_id: &str,
        resources: &[ResourceKey],
        now_ms: u64,
    ) -> AcquireOutcome {
        self.reap_expired(now_ms);
        let lane = lane_id.trim();
        if lane.is_empty() {
            return AcquireOutcome::InvalidRequest {
                reason: "empty_lane_id",
            };
        }
        if resources.is_empty() {
            return AcquireOutcome::InvalidRequest {
                reason: "empty_resource_list",
            };
        }
        let mut sorted: Vec<ResourceKey> = resources.to_vec();
        sorted.sort();
        sorted.dedup();

        // Phase 1: verify zero conflicts across all requested resources before mutating.
        for r in &sorted {
            if let Some(existing) = self.leases.get(r) {
                if existing.lane_id != lane {
                    self.conflicts_total = self.conflicts_total.saturating_add(1);
                    return AcquireOutcome::Conflict {
                        contested: r.clone(),
                        held_by_lane: existing.lane_id.clone(),
                        retry_after_ms: existing.expires_at_ms.saturating_sub(now_ms),
                    };
                }
            }
        }

        // Phase 2: commit atomically with a strictly monotonic fencing token.
        let token = self.next_fence;
        self.next_fence = self.next_fence.saturating_add(1);
        let expires = now_ms.saturating_add(self.ttl_ms);
        for r in &sorted {
            self.leases.insert(
                r.clone(),
                LeaseEntry {
                    lane_id: lane.to_owned(),
                    fence_token: token,
                    acquired_ms: now_ms,
                    expires_at_ms: expires,
                },
            );
        }
        self.grants_total = self.grants_total.saturating_add(1);
        AcquireOutcome::Granted {
            fence_token: token,
            resources_locked: sorted.len(),
        }
    }

    /// Verifies that `lane_id` still holds an unexpired lease with exact `fence_token`
    /// right before mutating a shared resource.
    pub fn verify_fence(
        &mut self,
        resource: &ResourceKey,
        lane_id: &str,
        fence_token: u64,
        now_ms: u64,
    ) -> bool {
        self.reap_expired(now_ms);
        self.leases.get(resource).is_some_and(|e| {
            e.lane_id == lane_id.trim()
                && e.fence_token == fence_token
                && now_ms >= e.acquired_ms
                && now_ms < e.expires_at_ms
        })
    }

    /// Immediately releases all leases owned by `lane_id`.
    pub fn release_lane(&mut self, lane_id: &str) -> usize {
        let lane = lane_id.trim();
        let before = self.leases.len();
        self.leases.retain(|_, e| e.lane_id != lane);
        before.saturating_sub(self.leases.len())
    }

    pub fn clear(&mut self) {
        self.leases.clear();
    }

    pub fn status_json(&mut self, now_ms: u64) -> Value {
        self.reap_expired(now_ms);
        let mut windows = 0usize;
        let mut clipboard_locked = false;
        let mut cdp_tabs = 0usize;
        let mut files = 0usize;
        for key in self.leases.keys() {
            match key {
                ResourceKey::Clipboard => clipboard_locked = true,
                ResourceKey::Window(_) => windows += 1,
                ResourceKey::CdpTab(_) => cdp_tabs += 1,
                ResourceKey::FilePath(_) => files += 1,
            }
        }
        json!({
            "ttl_ms": self.ttl_ms,
            "next_fence_token": self.next_fence,
            "active_leases": self.leases.len(),
            "clipboard_locked": clipboard_locked,
            "window_leases": windows,
            "cdp_tab_leases": cdp_tabs,
            "file_leases": files,
            "grants_total": self.grants_total,
            "conflicts_total": self.conflicts_total,
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn global_lease_scheduler() -> &'static Mutex<LaneLeaseScheduler> {
    static SCHED: OnceLock<Mutex<LaneLeaseScheduler>> = OnceLock::new();
    SCHED.get_or_init(|| Mutex::new(LaneLeaseScheduler::default()))
}

pub fn try_acquire_global(lane_id: &str, resources: &[ResourceKey]) -> AcquireOutcome {
    global_lease_scheduler()
        .lock()
        .map(|mut s| s.try_acquire_all(lane_id, resources, now_ms()))
        .unwrap_or(AcquireOutcome::InvalidRequest {
            reason: "scheduler_lock_poisoned",
        })
}

pub fn verify_fence_global(resource: &ResourceKey, lane_id: &str, fence_token: u64) -> bool {
    global_lease_scheduler()
        .lock()
        .map(|mut s| s.verify_fence(resource, lane_id, fence_token, now_ms()))
        .unwrap_or(false)
}

pub fn release_lane_global(lane_id: &str) -> usize {
    global_lease_scheduler()
        .lock()
        .map(|mut s| s.release_lane(lane_id))
        .unwrap_or(0)
}

pub fn lane_leases_status_json() -> Value {
    global_lease_scheduler()
        .lock()
        .map(|mut s| s.status_json(now_ms()))
        .unwrap_or_else(|_| json!({"error": "scheduler_lock_poisoned"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_canonical_acquire_prevents_deadlock_and_fencing_blocks_stale_lane_clobber() {
        let mut sched = LaneLeaseScheduler::new(30_000);
        let f_out = ResourceKey::file_path("/tmp/pilot_out/Report.CSV/").unwrap();
        let f_same_case = ResourceKey::file_path("/TMP/PILOT_OUT/report.csv").unwrap();
        assert_eq!(f_out, f_same_case);
        assert!(ResourceKey::file_path("/tmp/pilot_out/../etc/passwd").is_err());
        assert!(ResourceKey::file_path("/tmp/pilot_out/%2e%2e/etc/passwd").is_err());
        assert!(ResourceKey::file_path("/tmp/pilot_out/%252e%252e/x").is_err());
        assert!(ResourceKey::file_path("bad\x00path").is_err());

        assert_eq!(
            sched.try_acquire_all("   ", &[ResourceKey::Clipboard], 500),
            AcquireOutcome::InvalidRequest {
                reason: "empty_lane_id"
            }
        );
        assert_eq!(
            sched.try_acquire_all("lane-a", &[], 500),
            AcquireOutcome::InvalidRequest {
                reason: "empty_resource_list"
            }
        );

        let tok_a = match sched.try_acquire_all(
            "lane-a",
            &[
                ResourceKey::Window(10),
                ResourceKey::Clipboard,
                f_out.clone(),
            ],
            1_000,
        ) {
            AcquireOutcome::Granted {
                fence_token,
                resources_locked,
            } => {
                assert_eq!(resources_locked, 3);
                fence_token
            }
            other => panic!("expected grant, got {other:?}"),
        };

        // All-or-nothing conflict: Window(20) must not stay dangling-locked by lane-b.
        assert!(matches!(
            sched.try_acquire_all(
                "lane-b",
                &[ResourceKey::Window(20), ResourceKey::Clipboard],
                2_000,
            ),
            AcquireOutcome::Conflict {
                contested: ResourceKey::Clipboard,
                ref held_by_lane,
                ..
            } if held_by_lane == "lane-a"
        ));
        assert_eq!(sched.active_lease_count(2_000), 3);

        assert!(matches!(
            sched.try_acquire_all("lane-c", &[ResourceKey::Window(20)], 2_100),
            AcquireOutcome::Granted {
                resources_locked: 1,
                ..
            }
        ));

        // Post-TTL acquire grants a strictly higher token; stale lane-a fails verify_fence.
        let tok_b = match sched.try_acquire_all(
            "lane-b",
            &[ResourceKey::Clipboard, f_same_case],
            32_000,
        ) {
            AcquireOutcome::Granted { fence_token, .. } => fence_token,
            other => panic!("expected post-TTL grant, got {other:?}"),
        };
        assert!(tok_b > tok_a);
        assert!(!sched.verify_fence(&ResourceKey::Clipboard, "lane-a", tok_a, 32_100));
        assert!(sched.verify_fence(&ResourceKey::Clipboard, "lane-b", tok_b, 32_100));

        assert_eq!(sched.release_lane("lane-b"), 2);
        assert_eq!(sched.active_lease_count(32_200), 0);
    }

    #[test]
    fn tracks_cdp_tab_leases_and_exposes_structured_status_json() {
        let mut sched = LaneLeaseScheduler::new(15_000);
        let tab = ResourceKey::cdp_tab("tab-inbox-1").unwrap();
        assert!(ResourceKey::cdp_tab("").is_err());
        let g = sched.try_acquire_all("lane-cdp", &[tab.clone(), ResourceKey::Clipboard], 1_000);
        assert!(matches!(
            g,
            AcquireOutcome::Granted {
                resources_locked: 2,
                ..
            }
        ));
        let st = sched.status_json(1_500);
        assert_eq!(st["active_leases"], 2);
        assert_eq!(st["clipboard_locked"], true);
        assert_eq!(st["cdp_tab_leases"], 1);
        assert_eq!(st["grants_total"], 1);
        assert_eq!(st["conflicts_total"], 0);
    }
}
