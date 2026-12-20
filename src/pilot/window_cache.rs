//! Per-Window-Handle AX & `AXManualAccessibility` Warm Cache (`AF-39`).
//!
//! Eliminates repeated `AXManualAccessibility` / `AXEnhancedUserInterface` IPC
//! round trips and bounds lookups on multi-step background Electron/Chromium
//! workflows while preserving strict fail-closed safety:
//! - Bounded `<= 32`-entry LRU cap
//! - Split `2 s` window-bounds TTL and `30 s` manual-AX armed TTL
//! - Immediate eviction on recycled-`wid` `observed_pid` mismatch (zero cross-app leaks)
//! - Complete eviction on backward clock skew or entries `>= 30 s` old
//! - Full wipe hook for `POST /ui/privacy-wipe` and `ax::invalidate_snapshot_cache`

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_CACHED_WINDOWS: usize = 32;
pub const BOUNDS_TTL_MS: u64 = 2_000;
pub const MANUAL_AX_TTL_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedWindowAx {
    pub pid: i32,
    pub bounds: WindowRect,
    pub bounds_verified_ms: u64,
    pub web_area_token: Option<u64>,
    pub web_area_gen: u64,
    pub is_electron_or_chromium: bool,
    pub last_hit_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheLookup {
    FullWarmHit {
        bounds: WindowRect,
        manual_ax_warm: bool,
        web_area_token: Option<u64>,
        web_area_gen: u64,
    },
    BoundsStaleManualAxWarm {
        manual_ax_warm: bool,
        web_area_token: Option<u64>,
    },
    MissCold,
    MissPidMismatchEvicted,
    InvalidHandle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WarmCacheStats {
    pub cached_windows: usize,
    pub cached_electron_windows: usize,
    pub armed_pids: usize,
    pub full_hits: u64,
    pub partial_hits: u64,
    pub misses: u64,
    pub pid_mismatch_evictions: u64,
    pub lru_evictions: u64,
    pub privacy_wipes: u64,
}

pub struct WindowAxWarmCache {
    windows: HashMap<u32, CachedWindowAx>,
    manual_ax_armed_by_pid: HashMap<i32, u64>,
    generation: u64,
    stats: WarmCacheStats,
}

impl Default for WindowAxWarmCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowAxWarmCache {
    pub fn new() -> Self {
        Self {
            windows: HashMap::with_capacity(MAX_CACHED_WINDOWS),
            manual_ax_armed_by_pid: HashMap::with_capacity(16),
            generation: 1,
            stats: WarmCacheStats::default(),
        }
    }

    pub fn is_manual_ax_warm(&self, pid: i32, now_ms: u64) -> bool {
        if pid <= 0 {
            return false;
        }
        self.manual_ax_armed_by_pid
            .get(&pid)
            .is_some_and(|&armed_ms| {
                now_ms >= armed_ms && now_ms.saturating_sub(armed_ms) < MANUAL_AX_TTL_MS
            })
    }

    pub fn mark_manual_ax_armed(&mut self, pid: i32, now_ms: u64) {
        if pid <= 0 {
            return;
        }
        if self.manual_ax_armed_by_pid.len() >= MAX_CACHED_WINDOWS
            && !self.manual_ax_armed_by_pid.contains_key(&pid)
        {
            if let Some((&oldest_pid, _)) = self
                .manual_ax_armed_by_pid
                .iter()
                .min_by_key(|&(_, &ts)| ts)
            {
                self.manual_ax_armed_by_pid.remove(&oldest_pid);
            }
        }
        self.manual_ax_armed_by_pid.insert(pid, now_ms);
    }

    pub fn upsert_window(
        &mut self,
        wid: u32,
        pid: i32,
        bounds: WindowRect,
        web_area_token: Option<u64>,
        is_electron_or_chromium: bool,
        now_ms: u64,
    ) -> bool {
        if wid == 0 || pid <= 0 || bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return false;
        }
        if self.windows.len() >= MAX_CACHED_WINDOWS && !self.windows.contains_key(&wid) {
            if let Some((&victim_wid, _)) = self.windows.iter().min_by_key(|&(_, e)| e.last_hit_ms)
            {
                self.windows.remove(&victim_wid);
                self.stats.lru_evictions = self.stats.lru_evictions.saturating_add(1);
            }
        }
        self.generation = self.generation.saturating_add(1);
        self.windows.insert(
            wid,
            CachedWindowAx {
                pid,
                bounds,
                bounds_verified_ms: now_ms,
                web_area_token,
                web_area_gen: self.generation,
                is_electron_or_chromium,
                last_hit_ms: now_ms,
            },
        );
        true
    }

    /// Looks up a cached window while enforcing strict `observed_pid` ownership so
    /// a recycled CGWindowID can never route background input to the wrong process.
    pub fn lookup(&mut self, wid: u32, observed_pid: i32, now_ms: u64) -> CacheLookup {
        if wid == 0 || observed_pid <= 0 {
            return CacheLookup::InvalidHandle;
        }
        let manual_ax_warm = self.is_manual_ax_warm(observed_pid, now_ms);
        let Some(&entry) = self.windows.get(&wid) else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            return CacheLookup::MissCold;
        };
        if entry.pid != observed_pid {
            self.windows.remove(&wid);
            self.stats.pid_mismatch_evictions = self.stats.pid_mismatch_evictions.saturating_add(1);
            self.stats.misses = self.stats.misses.saturating_add(1);
            return CacheLookup::MissPidMismatchEvicted;
        }
        if now_ms < entry.bounds_verified_ms
            || now_ms.saturating_sub(entry.bounds_verified_ms) >= MANUAL_AX_TTL_MS
        {
            self.windows.remove(&wid);
            self.stats.misses = self.stats.misses.saturating_add(1);
            return CacheLookup::MissCold;
        }
        let bounds_fresh = now_ms.saturating_sub(entry.bounds_verified_ms) < BOUNDS_TTL_MS;
        if let Some(mut_e) = self.windows.get_mut(&wid) {
            mut_e.last_hit_ms = now_ms;
        }
        if bounds_fresh {
            self.stats.full_hits = self.stats.full_hits.saturating_add(1);
            CacheLookup::FullWarmHit {
                bounds: entry.bounds,
                manual_ax_warm,
                web_area_token: entry.web_area_token,
                web_area_gen: entry.web_area_gen,
            }
        } else {
            self.stats.partial_hits = self.stats.partial_hits.saturating_add(1);
            CacheLookup::BoundsStaleManualAxWarm {
                manual_ax_warm,
                web_area_token: entry.web_area_token,
            }
        }
    }

    pub fn invalidate_pid(&mut self, pid: i32) -> usize {
        let before = self.windows.len();
        self.windows.retain(|_, e| e.pid != pid);
        self.manual_ax_armed_by_pid.remove(&pid);
        before - self.windows.len()
    }

    pub fn privacy_wipe_all(&mut self) -> usize {
        let count = self.windows.len() + self.manual_ax_armed_by_pid.len();
        self.windows.clear();
        self.manual_ax_armed_by_pid.clear();
        self.generation = self.generation.saturating_add(1);
        self.stats.privacy_wipes = self.stats.privacy_wipes.saturating_add(1);
        count
    }

    pub fn stats(&self) -> WarmCacheStats {
        let cached_electron_windows = self
            .windows
            .values()
            .filter(|e| e.is_electron_or_chromium)
            .count();
        WarmCacheStats {
            cached_windows: self.windows.len(),
            cached_electron_windows,
            armed_pids: self.manual_ax_armed_by_pid.len(),
            ..self.stats
        }
    }
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn global_window_cache() -> &'static Mutex<WindowAxWarmCache> {
    static CACHE: OnceLock<Mutex<WindowAxWarmCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(WindowAxWarmCache::new()))
}

#[cfg(any(target_os = "macos", test))]
pub fn is_global_manual_ax_warm(pid: i32) -> bool {
    let now = now_epoch_ms();
    global_window_cache()
        .lock()
        .map(|c| c.is_manual_ax_warm(pid, now))
        .unwrap_or(false)
}

#[cfg(any(target_os = "macos", test))]
pub fn mark_global_manual_ax_armed(pid: i32) {
    let now = now_epoch_ms();
    if let Ok(mut c) = global_window_cache().lock() {
        c.mark_manual_ax_armed(pid, now);
    }
}

#[cfg(any(target_os = "macos", test))]
pub fn upsert_global_window(
    wid: u32,
    pid: i32,
    bounds: WindowRect,
    web_area_token: Option<u64>,
    is_electron_or_chromium: bool,
) -> bool {
    let now = now_epoch_ms();
    global_window_cache()
        .lock()
        .map(|mut c| {
            c.upsert_window(
                wid,
                pid,
                bounds,
                web_area_token,
                is_electron_or_chromium,
                now,
            )
        })
        .unwrap_or(false)
}

#[cfg(any(target_os = "macos", test))]
pub fn lookup_global_window(wid: u32, observed_pid: i32) -> CacheLookup {
    let now = now_epoch_ms();
    global_window_cache()
        .lock()
        .map(|mut c| c.lookup(wid, observed_pid, now))
        .unwrap_or(CacheLookup::MissCold)
}

#[cfg(any(target_os = "macos", test))]
pub fn invalidate_global_pid(pid: i32) -> usize {
    global_window_cache()
        .lock()
        .map(|mut c| c.invalidate_pid(pid))
        .unwrap_or(0)
}

/// Cross-platform deterministic invariant check for `AF-39` (`WindowAxWarmCache`).
pub fn verify_window_cache_invariants() -> bool {
    let mut cache = WindowAxWarmCache::new();
    let rect = WindowRect {
        left: 10,
        top: 20,
        right: 810,
        bottom: 620,
    };
    if !cache.upsert_window(50713, 4242, rect, Some(0xBEEF), true, 1_000) {
        return false;
    }
    cache.mark_manual_ax_armed(4242, 1_000);
    let warm = matches!(
        cache.lookup(50713, 4242, 2_000),
        CacheLookup::FullWarmHit {
            bounds,
            manual_ax_warm: true,
            web_area_token: Some(0xBEEF),
            web_area_gen,
        } if bounds.left == 10 && bounds.top == 20 && bounds.right == 810 && bounds.bottom == 620 && web_area_gen > 1
    );
    let stale_bounds = matches!(
        cache.lookup(50713, 4242, 3_500),
        CacheLookup::BoundsStaleManualAxWarm {
            manual_ax_warm: true,
            ..
        }
    );
    let recycled_evicted = cache.lookup(50713, 9999, 3_600) == CacheLookup::MissPidMismatchEvicted;
    let _ = cache.upsert_window(50714, 4242, rect, None, true, 3_700);
    let pid_inv = cache.invalidate_pid(4242) == 1 && !cache.is_manual_ax_warm(4242, 3_800);
    let wiped = cache.privacy_wipe_all() == 0 && cache.stats().privacy_wipes == 1;
    warm && stale_bounds && recycled_evicted && pid_inv && wiped
}

pub fn privacy_wipe_global_window_cache() -> usize {
    global_window_cache()
        .lock()
        .map(|mut c| c.privacy_wipe_all())
        .unwrap_or(0)
}

pub fn window_cache_status_json() -> Value {
    global_window_cache()
        .lock()
        .ok()
        .and_then(|c| serde_json::to_value(c.stats()).ok())
        .unwrap_or_else(|| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_recycling_split_ttl_lru_clock_skew_and_privacy_wipe() {
        let mut cache = WindowAxWarmCache::new();
        let rect = WindowRect {
            left: 100,
            top: 80,
            right: 1100,
            bottom: 880,
        };

        assert!(!cache.upsert_window(0, 500, rect, None, true, 1_000));
        assert!(!cache.upsert_window(50713, 0, rect, None, true, 1_000));
        assert_eq!(cache.lookup(0, 500, 1_000), CacheLookup::InvalidHandle);

        assert!(cache.upsert_window(50713, 4242, rect, Some(0xBEEF), true, 1_000));
        cache.mark_manual_ax_armed(4242, 1_000);
        assert!(matches!(
            cache.lookup(50713, 4242, 2_500),
            CacheLookup::FullWarmHit {
                manual_ax_warm: true,
                web_area_token: Some(0xBEEF),
                ..
            }
        ));

        assert_eq!(
            cache.lookup(50713, 4242, 3_500),
            CacheLookup::BoundsStaleManualAxWarm {
                manual_ax_warm: true,
                web_area_token: Some(0xBEEF),
            }
        );

        assert!(cache.upsert_window(60000, 4242, rect, Some(0xDEAD), true, 1_000));
        assert_eq!(cache.lookup(60000, 4242, 35_000), CacheLookup::MissCold);
        assert!(cache.upsert_window(60001, 4242, rect, Some(0xFEED), true, 5_000));
        assert_eq!(cache.lookup(60001, 4242, 4_000), CacheLookup::MissCold);

        assert_eq!(
            cache.lookup(50713, 9999, 3_600),
            CacheLookup::MissPidMismatchEvicted
        );
        assert_eq!(cache.lookup(50713, 4242, 3_650), CacheLookup::MissCold);
        assert_eq!(cache.stats().pid_mismatch_evictions, 1);

        assert!(cache.upsert_window(101, 1000, rect, Some(1), true, 5_000));
        assert!(cache.upsert_window(202, 2000, rect, Some(2), false, 5_000));
        cache.mark_manual_ax_armed(1000, 5_000);
        cache.mark_manual_ax_armed(2000, 5_000);
        assert_eq!(cache.invalidate_pid(1000), 1);
        assert!(!cache.is_manual_ax_warm(1000, 5_100));
        assert!(cache.is_manual_ax_warm(2000, 5_100));

        for i in 1..=45u32 {
            assert!(cache.upsert_window(
                1000 + i,
                3000 + i as i32,
                rect,
                None,
                false,
                6_000 + u64::from(i),
            ));
        }
        assert!(cache.stats().cached_windows <= MAX_CACHED_WINDOWS);
        assert!(cache.stats().lru_evictions > 0);

        let wiped = cache.privacy_wipe_all();
        assert!(wiped > 0);
        assert_eq!(cache.stats().cached_windows, 0);
        assert_eq!(cache.stats().armed_pids, 0);
    }
}
