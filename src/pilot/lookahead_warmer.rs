//! Bounded `LookaheadWarmer` (`max_ahead = 1`, `ActionClass::Free` only) paired with `RTC`
//! (`Stage 6 v0.96.0`, adapted from `gke-labs/env-rl` Apache-2.0 without K8s/gVisor).
//!
//! Pre-stages strictly read-only / zero-side-effect preparation for Task `N+1` (async `202` local
//! model warm, loopback Chrome tab/helper readiness, background AX snapshot prefetch, or read-only
//! fixture staging) while Task `N` executes inside Pilot's `Batch(chunk_act=true)` + `RTC` loop.
//!
//! Hard invariants enforced fail-closed:
//! 1. `MAX_LOOKAHEAD_DEPTH == 1` (never overlaps two concurrent lookahead tasks).
//! 2. Strictly `ActionClass::Free` (mutating/committing tools are rejected before scheduling).
//! 3. Epoch-locked with `RTC`, `VoiceBargeIn`, and `ground_fence_epoch` (focus hijack).
//! 4. Instant `cancel_lookahead()` on `VoiceBargeIn`, `POST /ui/privacy-wipe`, focus hijack, or
//!    elevated macOS/host memory pressure (`0` leaked slots/buffers).

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

use super::live_stream::ActionClass;
use super::zero_gap::{
    classify_step_risk, current_ground_fence_epoch, current_voice_barge_in_epoch,
    is_voice_barge_in_active, RiskClass,
};

/// Hard depth cap: at most ONE Task `N+1` lookahead slot may be staged at a time.
pub const MAX_LOOKAHEAD_DEPTH: usize = 1;

/// Strictly `ActionClass::Free` lookahead pre-warm operations allowed for Task `N+1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LookaheadKind {
    WarmLocalModelAsync,
    PrewarmChromeTab { url: String },
    WarmAppSnapshot { app: String },
    StageReadOnlyFixture { fixture_id: String },
}

impl LookaheadKind {
    /// Compile-time invariant: every lookahead variant is strictly `ActionClass::Free`.
    pub const fn class(&self) -> ActionClass {
        ActionClass::Free
    }

    pub const fn tag(&self) -> &'static str {
        match self {
            Self::WarmLocalModelAsync => "warm_local_model_async",
            Self::PrewarmChromeTab { .. } => "prewarm_chrome_tab",
            Self::WarmAppSnapshot { .. } => "warm_app_snapshot",
            Self::StageReadOnlyFixture { .. } => "stage_read_only_fixture",
        }
    }
}

/// Rejects loopback, link-local, metadata, and private RFC1918 targets to prevent SSRF.
pub fn is_safe_prewarm_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") {
        return false;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !v4.is_loopback()
                    && !v4.is_private()
                    && !v4.is_link_local()
                    && !v4.is_unspecified()
                    && !v4.is_multicast()
            }
            std::net::IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    return !mapped.is_loopback()
                        && !mapped.is_private()
                        && !mapped.is_link_local()
                        && !mapped.is_unspecified()
                        && !mapped.is_multicast();
                }
                !v6.is_loopback()
                    && !v6.is_unspecified()
                    && !v6.is_multicast()
                    && (v6.segments()[0] & 0xfe00) != 0xfc00
                    && (v6.segments()[0] & 0xffc0) != 0xfe80
            }
        };
    }
    true
}

/// Validates a candidate `(tool, args)` step or hint and returns a strictly `ActionClass::Free`
/// `LookaheadKind`, rejecting all mutating or committing actions fail-closed.
pub fn classify_lookahead_action(tool: &str, args: &Value) -> Result<LookaheadKind, &'static str> {
    let t = tool.trim();
    if t.eq_ignore_ascii_case("warm_local_model")
        || t.eq_ignore_ascii_case("warm_local_model_async")
    {
        return Ok(LookaheadKind::WarmLocalModelAsync);
    }
    if t.eq_ignore_ascii_case("prewarm_chrome_tab") {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .ok_or("invalid_prewarm_url")?;
        if !is_safe_prewarm_url(url) {
            return Err("blocked_private_prewarm_url");
        }
        return Ok(LookaheadKind::PrewarmChromeTab {
            url: url.to_string(),
        });
    }
    if t.eq_ignore_ascii_case("warm_app_snapshot") {
        let app = args
            .get("app")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("missing_app_name")?;
        return Ok(LookaheadKind::WarmAppSnapshot {
            app: app.to_string(),
        });
    }
    if t.eq_ignore_ascii_case("stage_read_only_fixture") {
        let fid = args
            .get("fixture_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("missing_fixture_id")?;
        return Ok(LookaheadKind::StageReadOnlyFixture {
            fixture_id: fid.to_string(),
        });
    }

    // Standard MCP tool check: MUST be strictly ReadOnly under zero_gap::classify_step_risk.
    if classify_step_risk(t, args) != RiskClass::ReadOnly {
        return Err("non_free_action_forbidden_in_lookahead");
    }
    match t {
        "Snapshot" | "Look" => {
            let app = args
                .get("app")
                .or_else(|| args.get("window"))
                .and_then(|v| v.as_str())
                .unwrap_or("active")
                .trim();
            Ok(LookaheadKind::WarmAppSnapshot {
                app: if app.is_empty() {
                    "active".to_string()
                } else {
                    app.to_string()
                },
            })
        }
        "FileSystem" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("readonly_fixture")
                .trim();
            Ok(LookaheadKind::StageReadOnlyFixture {
                fixture_id: path.to_string(),
            })
        }
        _ => Err("non_free_action_forbidden_in_lookahead"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LookaheadVerdict {
    Scheduled {
        epoch: u64,
        task_id: String,
        kind: &'static str,
    },
    AlreadyStaged {
        epoch: u64,
        task_id: String,
    },
    RejectedNonFree {
        reason: &'static str,
    },
    RejectedDepthCap {
        max_ahead: usize,
        active_task_id: String,
    },
    RejectedVoiceBargeIn,
    DeferredMemoryPressure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumedLookahead {
    pub task_id: String,
    pub kind: LookaheadKind,
    pub epoch: u64,
    pub warm_ready: bool,
    pub overlap_ms: u64,
}

#[derive(Clone, Debug)]
struct StagedLookahead {
    task_id: String,
    kind: LookaheadKind,
    epoch: u64,
    rtc_epoch: u64,
    voice_epoch: u64,
    focus_epoch: u64,
    scheduled_at_ms: u64,
    warm_ready: bool,
    warm_elapsed_ms: u64,
}

pub struct LookaheadWarmer {
    lookahead_epoch: u64,
    active: Option<StagedLookahead>,
    scheduled_total: u64,
    consumed_hits: u64,
    cancelled_total: u64,
    stale_drops: u64,
    rejected_non_free: u64,
    rejected_depth_cap: u64,
    deferred_memory_pressure: u64,
    saved_overlap_ms: u64,
    privacy_wipes: u64,
    last_cancel_reason: Option<String>,
}

impl Default for LookaheadWarmer {
    fn default() -> Self {
        Self::new()
    }
}

impl LookaheadWarmer {
    pub fn new() -> Self {
        Self {
            lookahead_epoch: 0,
            active: None,
            scheduled_total: 0,
            consumed_hits: 0,
            cancelled_total: 0,
            stale_drops: 0,
            rejected_non_free: 0,
            rejected_depth_cap: 0,
            deferred_memory_pressure: 0,
            saved_overlap_ms: 0,
            privacy_wipes: 0,
            last_cancel_reason: None,
        }
    }

    pub fn active_count(&self) -> usize {
        usize::from(self.active.is_some())
    }

    pub fn lookahead_epoch(&self) -> u64 {
        self.lookahead_epoch
    }

    pub fn schedule(
        &mut self,
        task_id: &str,
        kind: LookaheadKind,
        rtc_epoch: u64,
        now_ms: u64,
        memory_pressure_high: bool,
    ) -> LookaheadVerdict {
        debug_assert_eq!(kind.class(), ActionClass::Free);
        let tid = task_id.trim();
        if tid.is_empty() {
            self.rejected_non_free = self.rejected_non_free.saturating_add(1);
            return LookaheadVerdict::RejectedNonFree {
                reason: "empty_task_id",
            };
        }
        if is_voice_barge_in_active() {
            let _ = self.cancel("voice_barge_in", false);
            return LookaheadVerdict::RejectedVoiceBargeIn;
        }
        if memory_pressure_high {
            let _ = self.cancel("memory_pressure", false);
            self.deferred_memory_pressure = self.deferred_memory_pressure.saturating_add(1);
            return LookaheadVerdict::DeferredMemoryPressure;
        }
        if let Some(ref cur) = self.active {
            if cur.task_id == tid {
                return LookaheadVerdict::AlreadyStaged {
                    epoch: cur.epoch,
                    task_id: cur.task_id.clone(),
                };
            }
            self.rejected_depth_cap = self.rejected_depth_cap.saturating_add(1);
            return LookaheadVerdict::RejectedDepthCap {
                max_ahead: MAX_LOOKAHEAD_DEPTH,
                active_task_id: cur.task_id.clone(),
            };
        }
        self.lookahead_epoch = self.lookahead_epoch.saturating_add(1);
        let epoch = self.lookahead_epoch;
        let kind_tag = kind.tag();
        self.active = Some(StagedLookahead {
            task_id: tid.to_string(),
            kind,
            epoch,
            rtc_epoch,
            voice_epoch: current_voice_barge_in_epoch(),
            focus_epoch: current_ground_fence_epoch(),
            scheduled_at_ms: now_ms,
            warm_ready: false,
            warm_elapsed_ms: 0,
        });
        self.scheduled_total = self.scheduled_total.saturating_add(1);
        LookaheadVerdict::Scheduled {
            epoch,
            task_id: tid.to_string(),
            kind: kind_tag,
        }
    }

    pub fn schedule_checked_action(
        &mut self,
        task_id: &str,
        tool: &str,
        args: &Value,
        rtc_epoch: u64,
        now_ms: u64,
        memory_pressure_high: bool,
    ) -> LookaheadVerdict {
        match classify_lookahead_action(tool, args) {
            Ok(kind) => self.schedule(task_id, kind, rtc_epoch, now_ms, memory_pressure_high),
            Err(reason) => {
                self.rejected_non_free = self.rejected_non_free.saturating_add(1);
                LookaheadVerdict::RejectedNonFree { reason }
            }
        }
    }

    pub fn mark_ready(&mut self, task_id: &str, epoch: u64, elapsed_ms: u64) -> bool {
        let Some(ref mut cur) = self.active else {
            return false;
        };
        if cur.task_id != task_id.trim() || cur.epoch != epoch {
            return false;
        }
        if is_voice_barge_in_active()
            || cur.voice_epoch != current_voice_barge_in_epoch()
            || cur.focus_epoch != current_ground_fence_epoch()
        {
            self.active = None;
            self.stale_drops = self.stale_drops.saturating_add(1);
            return false;
        }
        cur.warm_ready = true;
        cur.warm_elapsed_ms = elapsed_ms;
        true
    }

    pub fn consume_for_task(
        &mut self,
        task_id: &str,
        live_rtc_epoch: u64,
        now_ms: u64,
    ) -> Option<ConsumedLookahead> {
        let cur = self.active.as_ref()?;
        if cur.task_id != task_id.trim() {
            return None;
        }
        let slot = self.active.take()?;
        if is_voice_barge_in_active()
            || slot.rtc_epoch != live_rtc_epoch
            || slot.voice_epoch != current_voice_barge_in_epoch()
            || slot.focus_epoch != current_ground_fence_epoch()
        {
            self.stale_drops = self.stale_drops.saturating_add(1);
            return None;
        }
        let overlap_ms = now_ms
            .saturating_sub(slot.scheduled_at_ms)
            .max(slot.warm_elapsed_ms);
        self.consumed_hits = self.consumed_hits.saturating_add(1);
        self.saved_overlap_ms = self.saved_overlap_ms.saturating_add(overlap_ms);
        Some(ConsumedLookahead {
            task_id: slot.task_id,
            kind: slot.kind,
            epoch: slot.epoch,
            warm_ready: slot.warm_ready,
            overlap_ms,
        })
    }

    /// Instant fail-closed cancellation: drops any staged Task `N+1` slot immediately (`0` leaked
    /// buffers/slots) and bumps `lookahead_epoch`.
    pub fn cancel(&mut self, reason: &str, is_privacy_wipe: bool) -> usize {
        self.lookahead_epoch = self.lookahead_epoch.saturating_add(1);
        let dropped = usize::from(self.active.take().is_some());
        if dropped > 0 {
            self.cancelled_total = self.cancelled_total.saturating_add(1);
            self.last_cancel_reason = Some(reason.to_string());
        }
        if is_privacy_wipe {
            self.privacy_wipes = self.privacy_wipes.saturating_add(1);
        }
        dropped
    }

    pub fn status_json(&self) -> Value {
        json!({
            "max_ahead": MAX_LOOKAHEAD_DEPTH,
            "active_count": self.active_count(),
            "active_task_id": self.active.as_ref().map(|s| s.task_id.as_str()),
            "active_kind": self.active.as_ref().map(|s| s.kind.tag()),
            "active_warm_ready": self.active.as_ref().map(|s| s.warm_ready).unwrap_or(false),
            "lookahead_epoch": self.lookahead_epoch,
            "scheduled_total": self.scheduled_total,
            "consumed_hits": self.consumed_hits,
            "cancelled_total": self.cancelled_total,
            "stale_drops": self.stale_drops,
            "rejected_non_free": self.rejected_non_free,
            "rejected_depth_cap": self.rejected_depth_cap,
            "deferred_memory_pressure": self.deferred_memory_pressure,
            "saved_overlap_ms": self.saved_overlap_ms,
            "privacy_wipes": self.privacy_wipes,
            "last_cancel_reason": self.last_cancel_reason,
        })
    }
}

pub fn global_lookahead_warmer() -> &'static Mutex<LookaheadWarmer> {
    static WARMER: OnceLock<Mutex<LookaheadWarmer>> = OnceLock::new();
    WARMER.get_or_init(|| Mutex::new(LookaheadWarmer::new()))
}

pub fn cancel_global_lookahead(reason: &str) -> usize {
    global_lookahead_warmer()
        .lock()
        .map(|mut w| w.cancel(reason, false))
        .unwrap_or(0)
}

pub fn privacy_wipe_global_lookahead() -> usize {
    global_lookahead_warmer()
        .lock()
        .map(|mut w| w.cancel("privacy_wipe", true))
        .unwrap_or(0)
}

pub fn lookahead_warmer_status_json() -> Value {
    global_lookahead_warmer()
        .lock()
        .map(|w| w.status_json())
        .unwrap_or_else(|_| json!({"max_ahead": MAX_LOOKAHEAD_DEPTH, "active_count": 0}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::zero_gap::{
        bump_ground_fence_epoch, clear_voice_barge_in_fence, trip_voice_barge_in_fence,
    };

    #[test]
    fn test_v096_lookahead_warmer_enforces_max_ahead_1_free_only_and_overlap_consume() {
        clear_voice_barge_in_fence();
        let mut w = LookaheadWarmer::new();

        // 1. Mutating / committing actions MUST be rejected fail-closed.
        assert_eq!(
            w.schedule_checked_action(
                "task_n_plus_1",
                "Click",
                &json!({"text": "Send"}),
                10,
                1_000,
                false,
            ),
            LookaheadVerdict::RejectedNonFree {
                reason: "non_free_action_forbidden_in_lookahead"
            }
        );
        assert_eq!(
            w.schedule_checked_action(
                "task_n_plus_1",
                "FileSystem",
                &json!({"mode": "write", "path": "/tmp/x"}),
                10,
                1_000,
                false,
            ),
            LookaheadVerdict::RejectedNonFree {
                reason: "non_free_action_forbidden_in_lookahead"
            }
        );
        assert_eq!(w.active_count(), 0);

        // 2. ActionClass::Free Task N+1 warm succeeds at depth 1.
        let v1 = w.schedule_checked_action(
            "task_n_plus_1",
            "warm_local_model_async",
            &json!({}),
            10,
            1_000,
            false,
        );
        let ep = match v1 {
            LookaheadVerdict::Scheduled { epoch, task_id, kind } => {
                assert_eq!(task_id, "task_n_plus_1");
                assert_eq!(kind, "warm_local_model_async");
                epoch
            }
            other => panic!("expected Scheduled, got {other:?}"),
        };
        assert_eq!(w.active_count(), 1);

        // 3. Depth cap (max_ahead == 1) rejects a 2nd distinct concurrent task.
        assert_eq!(
            w.schedule_checked_action(
                "task_n_plus_2",
                "warm_app_snapshot",
                &json!({"app": "Safari"}),
                10,
                1_050,
                false,
            ),
            LookaheadVerdict::RejectedDepthCap {
                max_ahead: 1,
                active_task_id: "task_n_plus_1".into(),
            }
        );

        // 4. Mark ready & consume on matching RTC epoch records overlap savings cleanly.
        assert!(w.mark_ready("task_n_plus_1", ep, 1_150));
        let consumed = w
            .consume_for_task("task_n_plus_1", 10, 2_250)
            .expect("should consume staged task");
        assert!(consumed.warm_ready);
        assert_eq!(consumed.overlap_ms, 1_250);
        assert_eq!(w.active_count(), 0);

        let st = w.status_json();
        assert_eq!(st["max_ahead"], 1);
        assert_eq!(st["consumed_hits"], 1);
        assert_eq!(st["saved_overlap_ms"], 1_250);
        assert_eq!(st["rejected_non_free"], 2);
        assert_eq!(st["rejected_depth_cap"], 1);
    }

    #[test]
    fn test_v096_lookahead_warmer_cancels_on_voice_focus_privacy_and_memory_pressure() {
        clear_voice_barge_in_fence();
        let mut w = LookaheadWarmer::new();

        // Memory pressure defers and drops any staged work.
        let _ = w.schedule(
            "t1",
            LookaheadKind::WarmAppSnapshot {
                app: "Notes".into(),
            },
            5,
            100,
            false,
        );
        assert_eq!(w.active_count(), 1);
        assert_eq!(
            w.schedule(
                "t2",
                LookaheadKind::WarmLocalModelAsync,
                5,
                120,
                true,
            ),
            LookaheadVerdict::DeferredMemoryPressure
        );
        assert_eq!(w.active_count(), 0);

        // Focus hijack invalidates staged slot fail-closed on consume.
        let _ = w.schedule(
            "t3",
            LookaheadKind::PrewarmChromeTab {
                url: "http://127.0.0.1:8080/t1".into(),
            },
            6,
            200,
            false,
        );
        let _ = bump_ground_fence_epoch();
        assert!(w.consume_for_task("t3", 6, 300).is_none());
        assert_eq!(w.active_count(), 0);

        // Voice barge-in blocks scheduling and global cancel clears active slot to 0.
        let _ = global_lookahead_warmer().lock().unwrap().schedule(
            "t_global",
            LookaheadKind::WarmLocalModelAsync,
            7,
            400,
            false,
        );
        assert_eq!(global_lookahead_warmer().lock().unwrap().active_count(), 1);
        let _ = trip_voice_barge_in_fence("unit_test_lookahead");
        assert_eq!(global_lookahead_warmer().lock().unwrap().active_count(), 0);
        assert_eq!(
            w.schedule("t4", LookaheadKind::WarmLocalModelAsync, 7, 450, false),
            LookaheadVerdict::RejectedVoiceBargeIn
        );
        clear_voice_barge_in_fence();

        // Privacy wipe flushes to 0 and increments privacy_wipes.
        let _ = global_lookahead_warmer().lock().unwrap().schedule(
            "t_wipe",
            LookaheadKind::WarmLocalModelAsync,
            8,
            500,
            false,
        );
        assert_eq!(privacy_wipe_global_lookahead(), 1);
        assert_eq!(global_lookahead_warmer().lock().unwrap().active_count(), 0);
    }

    #[test]
    fn test_v096_is_safe_prewarm_url_blocks_ssrf_targets() {
        assert!(is_safe_prewarm_url("https://example.com/docs"));
        for bad in [
            "http://localhost/admin",
            "http://127.0.0.1:8080/health",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/",
            "http://192.168.1.10/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "file:///etc/passwd",
        ] {
            assert!(!is_safe_prewarm_url(bad), "must block SSRF URL: {bad}");
        }
    }
}
