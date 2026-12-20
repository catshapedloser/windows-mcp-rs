//! Zero-Latency Speculative Pre-Warm Cache (`AF-27`).
//!
//! Connects `AF-18` `anticipator.rs::AnticipateAction::PrefetchFree` to a bounded
//! read-only AX/DOM/anchor prefetch cache with strict generation, window-signature,
//! `VisionRing` frame-drift, TTL, and hard privacy invalidation.
//!
//! Invariants:
//! 1) Zero stale hits: requires exact `(app, window_sig, generation_id)`, bounded
//!    `VisionRing` frame drift (`<= max_frame_drift`), and unexpired TTL (`<= 2_500 ms`).
//! 2) O(1) mutation/input invalidation: any user input, barge-in, stop/pause, or
//!    mutating step calls `bump_generation()`, instantly invalidating older entries
//!    and rejecting slow in-flight async prefetches from older generations.
//! 3) Hard privacy flush: `set_privacy_blanked(true)` wipes every cached byte immediately
//!    and blocks all inserts and lookups until unblanked.
//! 4) Eviction-proof sticky `needs_countdown_on_confirm`: once a target is marked
//!    committing, neither cache eviction nor re-insertion can downgrade its countdown flag.
//! 5) Bounded LRU RAM cap (`<= 32` entries and `<= 256 KB` payload bytes by default).

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PrewarmKey {
    pub app: String,
    pub role: String,
    pub name: String,
}

impl PrewarmKey {
    /// Deterministic 64-bit FNV-1a canonical key fingerprint so sticky committing
    /// tracking stores zero plaintext app or element names after memory wipes.
    pub fn canonical_hash(&self) -> u64 {
        fn update(mut h: u64, bytes: &[u8]) -> u64 {
            for &b in bytes {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100000001b3);
            }
            h
        }
        let mut h = 0xcbf29ce484222325u64;
        h = update(h, self.app.trim().to_ascii_lowercase().as_bytes());
        h = update(h, &[0xff]);
        h = update(h, self.role.trim().to_ascii_lowercase().as_bytes());
        h = update(h, &[0xff]);
        h = update(h, self.name.trim().to_ascii_lowercase().as_bytes());
        h
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarmPayload {
    pub window_sig: String,
    pub ring_seq: u64,
    pub generation_id: u64,
    pub expires_at_ms: u64,
    pub needs_countdown_on_confirm: bool,
    pub anchor_pt: Option<(i32, i32)>,
    pub compact_outline: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrewarmLookup {
    Hit {
        anchor_pt: Option<(i32, i32)>,
        compact_outline: String,
        needs_countdown_on_confirm: bool,
        age_ms: u64,
    },
    Miss {
        reason: &'static str,
    },
}

struct StoredWarm {
    payload: WarmPayload,
    stored_at_ms: u64,
    last_used_seq: u64,
    bytes: usize,
}

pub struct SpeculativePrewarmCache {
    max_entries: usize,
    max_bytes: usize,
    ttl_ms: u64,
    max_frame_drift: u64,
    generation_id: u64,
    privacy_blanked: bool,
    lru_seq: u64,
    total_bytes: usize,
    entries: HashMap<PrewarmKey, StoredWarm>,
    sticky_committing_hashes: HashSet<u64>,
    pub hits: u64,
    pub misses: u64,
}

impl Default for SpeculativePrewarmCache {
    fn default() -> Self {
        Self::new(32, 262_144, 2_500, 2)
    }
}

impl SpeculativePrewarmCache {
    pub fn new(max_entries: usize, max_bytes: usize, ttl_ms: u64, max_frame_drift: u64) -> Self {
        Self {
            max_entries: max_entries.clamp(4, 64),
            max_bytes: max_bytes.max(4096),
            ttl_ms: ttl_ms.clamp(250, 5_000),
            max_frame_drift,
            generation_id: 1,
            privacy_blanked: false,
            lru_seq: 0,
            total_bytes: 0,
            entries: HashMap::new(),
            sticky_committing_hashes: HashSet::new(),
            hits: 0,
            misses: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation_id
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn is_privacy_blanked(&self) -> bool {
        self.privacy_blanked
    }

    /// O(1) invalidation called on any human input, barge-in, stop/pause, or mutating action.
    pub fn bump_generation(&mut self) -> u64 {
        self.generation_id = self.generation_id.saturating_add(1);
        self.generation_id
    }

    /// Immediately wipes all cached outlines and bumps generation without
    /// permanently locking the cache (used by explicit memory wipes).
    pub fn clear(&mut self) -> u64 {
        self.entries.clear();
        self.total_bytes = 0;
        self.bump_generation()
    }

    /// Hard privacy invariant: wipes all cached screen/AX outlines immediately when blanked.
    pub fn set_privacy_blanked(&mut self, blanked: bool) {
        let was_blanked = self.privacy_blanked;
        self.privacy_blanked = blanked;
        if blanked {
            self.entries.clear();
            self.total_bytes = 0;
            if !was_blanked {
                self.bump_generation();
            }
        }
    }

    fn evict_one_lru(&mut self) -> bool {
        let Some(oldest_k) = self
            .entries
            .iter()
            .min_by_key(|(_, v)| v.last_used_seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        if let Some(removed) = self.entries.remove(&oldest_k) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            true
        } else {
            false
        }
    }

    /// Stores a strictly read-only `PrefetchFree` result only if `captured_generation`
    /// still matches `self.generation_id` (preventing slow async prefetches from poisoning
    /// a newer generation after human input or mutation).
    #[allow(clippy::too_many_arguments)]
    pub fn insert_prefetched(
        &mut self,
        key: PrewarmKey,
        window_sig: String,
        ring_seq: u64,
        captured_generation: u64,
        needs_countdown_on_confirm: bool,
        anchor_pt: Option<(i32, i32)>,
        compact_outline: String,
        now_ms: u64,
    ) -> bool {
        if self.privacy_blanked || captured_generation != self.generation_id {
            return false;
        }
        let bytes = compact_outline.len()
            + window_sig.len()
            + key.app.len()
            + key.role.len()
            + key.name.len();
        if bytes > self.max_bytes {
            return false;
        }
        let key_hash = key.canonical_hash();
        if needs_countdown_on_confirm && self.sticky_committing_hashes.len() < 256 {
            self.sticky_committing_hashes.insert(key_hash);
        }
        let sticky_countdown =
            needs_countdown_on_confirm || self.sticky_committing_hashes.contains(&key_hash);

        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            if !self.evict_one_lru() {
                break;
            }
        }
        self.lru_seq = self.lru_seq.saturating_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(
            key,
            StoredWarm {
                payload: WarmPayload {
                    window_sig,
                    ring_seq,
                    generation_id: captured_generation,
                    expires_at_ms: now_ms.saturating_add(self.ttl_ms),
                    needs_countdown_on_confirm: sticky_countdown,
                    anchor_pt,
                    compact_outline,
                },
                stored_at_ms: now_ms,
                last_used_seq: self.lru_seq,
                bytes,
            },
        );
        true
    }

    pub fn lookup(
        &mut self,
        key: &PrewarmKey,
        live_window_sig: &str,
        live_ring_seq: u64,
        now_ms: u64,
    ) -> PrewarmLookup {
        if self.privacy_blanked {
            self.misses += 1;
            return PrewarmLookup::Miss {
                reason: "privacy_blanked",
            };
        }
        let reason = match self.entries.get(key) {
            None => Some("not_cached"),
            Some(e) if e.payload.generation_id != self.generation_id => {
                Some("generation_invalidated")
            }
            Some(e) if now_ms > e.payload.expires_at_ms => Some("ttl_expired"),
            Some(e) if e.payload.window_sig != live_window_sig => Some("window_sig_changed"),
            Some(e)
                if live_ring_seq < e.payload.ring_seq
                    || live_ring_seq - e.payload.ring_seq > self.max_frame_drift =>
            {
                Some("vision_ring_drifted")
            }
            Some(_) => None,
        };
        if let Some(r) = reason {
            if r != "not_cached" {
                if let Some(stale) = self.entries.remove(key) {
                    self.total_bytes = self.total_bytes.saturating_sub(stale.bytes);
                }
            }
            self.misses += 1;
            return PrewarmLookup::Miss { reason: r };
        }
        self.lru_seq = self.lru_seq.saturating_add(1);
        let e = self.entries.get_mut(key).unwrap();
        e.last_used_seq = self.lru_seq;
        self.hits += 1;
        PrewarmLookup::Hit {
            anchor_pt: e.payload.anchor_pt,
            compact_outline: e.payload.compact_outline.clone(),
            needs_countdown_on_confirm: e.payload.needs_countdown_on_confirm,
            age_ms: now_ms.saturating_sub(e.stored_at_ms),
        }
    }

    pub fn status_json(&self) -> Value {
        json!({
            "generation_id": self.generation_id,
            "entries": self.entries.len(),
            "max_entries": self.max_entries,
            "total_bytes": self.total_bytes,
            "max_bytes": self.max_bytes,
            "ttl_ms": self.ttl_ms,
            "max_frame_drift": self.max_frame_drift,
            "privacy_blanked": self.privacy_blanked,
            "sticky_committing_count": self.sticky_committing_hashes.len(),
            "hits": self.hits,
            "misses": self.misses,
        })
    }
}

pub fn global_prewarm_cache() -> &'static Mutex<SpeculativePrewarmCache> {
    static CACHE: OnceLock<Mutex<SpeculativePrewarmCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(SpeculativePrewarmCache::default()))
}

pub fn invalidate_on_mutation() -> u64 {
    global_prewarm_cache()
        .lock()
        .map(|mut c| c.bump_generation())
        .unwrap_or(0)
}

pub fn wipe_all_cached() -> u64 {
    global_prewarm_cache()
        .lock()
        .map(|mut c| c.clear())
        .unwrap_or(0)
}

pub fn sync_privacy_blanked(blanked: bool) {
    if let Ok(mut c) = global_prewarm_cache().lock() {
        if blanked || c.is_privacy_blanked() {
            c.set_privacy_blanked(blanked);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn warm_predicted_next(
    key: PrewarmKey,
    window_sig: String,
    ring_seq: u64,
    captured_generation: u64,
    needs_countdown_on_confirm: bool,
    anchor_pt: Option<(i32, i32)>,
    compact_outline: String,
    now_ms: u64,
) -> bool {
    global_prewarm_cache()
        .lock()
        .map(|mut c| {
            c.insert_prefetched(
                key,
                window_sig,
                ring_seq,
                captured_generation,
                needs_countdown_on_confirm,
                anchor_pt,
                compact_outline,
                now_ms,
            )
        })
        .unwrap_or(false)
}

pub fn lookup_warm(
    key: &PrewarmKey,
    live_window_sig: &str,
    live_ring_seq: u64,
    now_ms: u64,
) -> PrewarmLookup {
    global_prewarm_cache()
        .lock()
        .map(|mut c| c.lookup(key, live_window_sig, live_ring_seq, now_ms))
        .unwrap_or(PrewarmLookup::Miss {
            reason: "lock_poisoned",
        })
}

pub fn prewarm_cache_status_json() -> Value {
    global_prewarm_cache()
        .lock()
        .map(|c| c.status_json())
        .unwrap_or_else(|_| json!({"error": "lock_poisoned"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_generation_window_ring_ttl_privacy_and_sticky_countdown_invariants() {
        let mut cache = SpeculativePrewarmCache::new(16, 65_536, 2_000, 1);
        let key = PrewarmKey {
            app: "Mail".into(),
            role: "Button".into(),
            name: "Send".into(),
        };
        let g1 = cache.generation();

        assert!(cache.insert_prefetched(
            key.clone(),
            "mail:compose:v1".into(),
            100,
            g1,
            true,
            Some((420, 180)),
            "btn #1 \"Send\"".into(),
            10_000,
        ));

        // Fresh matching hit preserves sticky countdown.
        assert_eq!(
            cache.lookup(&key, "mail:compose:v1", 101, 10_250),
            PrewarmLookup::Hit {
                anchor_pt: Some((420, 180)),
                compact_outline: "btn #1 \"Send\"".into(),
                needs_countdown_on_confirm: true,
                age_ms: 250,
            }
        );

        // Window signature change causes instant miss and eviction.
        assert_eq!(
            cache.lookup(&key, "mail:inbox:v2", 101, 10_400),
            PrewarmLookup::Miss {
                reason: "window_sig_changed"
            }
        );
        assert_eq!(cache.entry_count(), 0);
        assert_eq!(cache.total_bytes(), 0);

        // Even after eviction and re-insertion with false, eviction-proof sticky countdown stays true.
        assert!(cache.insert_prefetched(
            key.clone(),
            "mail:compose:v2".into(),
            102,
            g1,
            false,
            Some((420, 180)),
            "btn #1 \"Send\"".into(),
            10_450,
        ));
        assert!(matches!(
            cache.lookup(&key, "mail:compose:v2", 102, 10_500),
            PrewarmLookup::Hit {
                needs_countdown_on_confirm: true,
                ..
            }
        ));

        // Generation bump invalidates in O(1) and rejects late async prefetches from older gen.
        let g2 = cache.bump_generation();
        assert_eq!(
            cache.lookup(&key, "mail:compose:v2", 102, 10_550),
            PrewarmLookup::Miss {
                reason: "generation_invalidated"
            }
        );
        assert!(!cache.insert_prefetched(
            key.clone(),
            "w1".into(),
            200,
            g1,
            false,
            None,
            "stale async".into(),
            20_000,
        ));
        assert!(cache.insert_prefetched(
            key.clone(),
            "w1".into(),
            200,
            g2,
            false,
            None,
            "fresh".into(),
            20_010,
        ));

        // Privacy blank wipes all cached entries immediately and blocks inserts and lookups.
        cache.set_privacy_blanked(true);
        let g3 = cache.generation();
        assert!(cache.is_privacy_blanked());
        assert_eq!(cache.total_bytes(), 0);
        assert_eq!(cache.entry_count(), 0);
        assert!(!cache.insert_prefetched(
            key.clone(),
            "w1".into(),
            300,
            g3,
            false,
            None,
            "secret".into(),
            30_010,
        ));
        assert_eq!(
            cache.lookup(&key, "w1", 300, 30_020),
            PrewarmLookup::Miss {
                reason: "privacy_blanked"
            }
        );

        // Unblanking restores normal operation while explicit clear wipes bytes & bumps gen.
        cache.set_privacy_blanked(false);
        let g4 = cache.generation();
        assert!(cache.insert_prefetched(
            key.clone(),
            "w1".into(),
            301,
            g4,
            false,
            None,
            "ok".into(),
            30_030,
        ));
        let g5 = cache.clear();
        assert!(g5 > g4);
        assert_eq!(cache.entry_count(), 0);
        assert_eq!(cache.total_bytes(), 0);
        assert!(!cache.is_privacy_blanked());

        // Even after wipe/clear removes all plaintext entries, hashed sticky committing
        // fingerprint preserves needs_countdown_on_confirm on re-insertion!
        assert!(cache.insert_prefetched(
            key.clone(),
            "w1".into(),
            302,
            g5,
            false,
            None,
            "after-wipe".into(),
            30_040,
        ));
        assert!(matches!(
            cache.lookup(&key, "w1", 302, 30_050),
            PrewarmLookup::Hit {
                needs_countdown_on_confirm: true,
                ..
            }
        ));
    }

    #[test]
    fn enforces_lru_caps_ring_drift_and_ttl_expiry() {
        let mut cache = SpeculativePrewarmCache::new(4, 4096, 1_000, 2);
        let g = cache.generation();
        for i in 0..6usize {
            let k = PrewarmKey {
                app: "Notes".into(),
                role: "Button".into(),
                name: format!("Item{i}"),
            };
            assert!(cache.insert_prefetched(
                k,
                "notes:main".into(),
                50,
                g,
                false,
                Some((10 * i as i32, 20)),
                format!("btn #{i}"),
                1_000 + i as u64,
            ));
        }
        assert_eq!(cache.entry_count(), 4);
        let k0 = PrewarmKey {
            app: "Notes".into(),
            role: "Button".into(),
            name: "Item0".into(),
        };
        assert_eq!(
            cache.lookup(&k0, "notes:main", 50, 1_200),
            PrewarmLookup::Miss {
                reason: "not_cached"
            }
        );

        let k5 = PrewarmKey {
            app: "Notes".into(),
            role: "Button".into(),
            name: "Item5".into(),
        };
        assert_eq!(
            cache.lookup(&k5, "notes:main", 55, 1_200),
            PrewarmLookup::Miss {
                reason: "vision_ring_drifted"
            }
        );

        let k4 = PrewarmKey {
            app: "Notes".into(),
            role: "Button".into(),
            name: "Item4".into(),
        };
        assert_eq!(
            cache.lookup(&k4, "notes:main", 51, 3_500),
            PrewarmLookup::Miss {
                reason: "ttl_expired"
            }
        );
    }
}
