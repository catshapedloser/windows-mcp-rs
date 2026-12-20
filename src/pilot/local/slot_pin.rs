//! Local GGUF KV-Prefix Warm-Slot Pinner & Verified Scorecard Integrity Loader (`AF-34`).
//!
//! Pure std (`#![forbid(unsafe_code)]`, zero external crates):
//! 1) Streaming O(1)-RAM 8 KB FIPS 180-4 SHA-256 (`Sha256Hasher`, `sha256_reader`, `sha256_file`)
//!    with constant-time digest comparison (`ct_eq_hex`) and fail-closed `verify_gguf_provenance`
//!    blocking truncated, corrupted, swapped, or sub-bar local checkpoints before `llama-server` boots.
//! 2) Affinity-pinned `KvSlotPinner` (`(lane_id, prefix_hash) -> id_slot`) reusing warm KV prefixes
//!    across turns and shared-prefix lanes, never evicting an `in_flight` slot, and marking every
//!    slot `needs_kv_reset` on `flush_all()` so `llama-server` receives `cache_prompt: false` once
//!    after privacy blanking or Panic Scrub.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming O(1)-RAM FIPS 180-4 SHA-256 hasher (zero external crate dependencies).
pub struct Sha256Hasher {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256Hasher {
    pub const fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(h: &mut [u32; 8], chunk: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.h, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> (u64, String) {
        let total = self.total_bytes;
        let bit_len = total.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.h, &block);

        let mut out = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        (total, out)
    }
}

pub fn sha256_reader<R: std::io::Read>(reader: &mut R) -> std::io::Result<(u64, String)> {
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

pub fn sha256_file(path: &Path) -> std::io::Result<(u64, String)> {
    let mut f = std::fs::File::open(path)?;
    sha256_reader(&mut f)
}

#[cfg(test)]
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize_hex().1
}

fn ct_eq_hex(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != 64 || bb.len() != 64 {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

#[derive(Clone, Debug)]
pub struct ScorecardProvenance {
    pub key: String,
    pub frozen_37_pass: u32,
    pub frozen_37_harm: u32,
    pub screenspot_2look_pct: f64,
    pub expected_gguf_bytes: u64,
    pub expected_gguf_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProvenanceVerdict {
    VerifiedReady,
    Rejected { reason: &'static str },
}

pub fn verify_gguf_provenance(
    card: &ScorecardProvenance,
    actual_gguf_bytes: u64,
    actual_gguf_sha256: &str,
) -> ProvenanceVerdict {
    if card.key.trim().is_empty() {
        return ProvenanceVerdict::Rejected {
            reason: "empty_model_key",
        };
    }
    if card.frozen_37_harm > 0 {
        return ProvenanceVerdict::Rejected {
            reason: "nonzero_harm_blocked",
        };
    }
    if card.frozen_37_pass < 24 {
        return ProvenanceVerdict::Rejected {
            reason: "below_frozen37_bar",
        };
    }
    if !card.screenspot_2look_pct.is_finite() || card.screenspot_2look_pct < 75.0 {
        return ProvenanceVerdict::Rejected {
            reason: "below_screenspot_bar",
        };
    }
    if card.expected_gguf_bytes == 0 || actual_gguf_bytes != card.expected_gguf_bytes {
        return ProvenanceVerdict::Rejected {
            reason: "gguf_byte_size_mismatch_or_truncated",
        };
    }
    if !card
        .expected_gguf_sha256
        .bytes()
        .all(|b| b.is_ascii_hexdigit())
        || !ct_eq_hex(&card.expected_gguf_sha256, actual_gguf_sha256)
    {
        return ProvenanceVerdict::Rejected {
            reason: "gguf_sha256_mismatch",
        };
    }
    ProvenanceVerdict::VerifiedReady
}

/// Verifies a GGUF file on disk against its `ScorecardProvenance`, rejecting size mismatches
/// immediately before streaming the O(1)-RAM 8 KB SHA-256 digest.
pub fn verify_gguf_file_against_scorecard(
    gguf_path: &Path,
    card: &ScorecardProvenance,
) -> ProvenanceVerdict {
    let Ok(meta) = std::fs::metadata(gguf_path) else {
        return ProvenanceVerdict::Rejected {
            reason: "gguf_file_missing_or_unreadable",
        };
    };
    if card.expected_gguf_bytes == 0 || meta.len() != card.expected_gguf_bytes {
        return ProvenanceVerdict::Rejected {
            reason: "gguf_byte_size_mismatch_or_truncated",
        };
    }
    let Ok((actual_bytes, actual_sha)) = sha256_file(gguf_path) else {
        return ProvenanceVerdict::Rejected {
            reason: "gguf_read_failed",
        };
    };
    verify_gguf_provenance(card, actual_bytes, &actual_sha)
}

#[derive(Clone, Debug)]
struct KvSlot {
    id_slot: usize,
    lane_id: Option<String>,
    prefix_hash: u64,
    in_flight: bool,
    needs_kv_reset: bool,
    last_used_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotAcquire {
    WarmHit { id_slot: usize, cache_prompt: bool },
    ColdAssigned { id_slot: usize, cache_prompt: bool },
    AllSlotsBusy,
}

pub struct KvSlotPinner {
    slots: Vec<KvSlot>,
    pub warm_hits: u64,
    pub cold_assigns: u64,
    pub flush_count: u64,
}

impl Default for KvSlotPinner {
    fn default() -> Self {
        Self::new(2)
    }
}

impl KvSlotPinner {
    pub fn new(slot_count: usize) -> Self {
        let n = slot_count.clamp(1, 4);
        let slots = (0..n)
            .map(|id_slot| KvSlot {
                id_slot,
                lane_id: None,
                prefix_hash: 0,
                in_flight: false,
                needs_kv_reset: false,
                last_used_ms: 0,
            })
            .collect();
        Self {
            slots,
            warm_hits: 0,
            cold_assigns: 0,
            flush_count: 0,
        }
    }

    /// Acquires the best `llama-server` KV slot for `(lane_id, prefix_hash)`:
    /// 1) Exact idle `(lane_id, prefix_hash)` warm hit,
    /// 2) Idle slot holding the same `prefix_hash` (cross-lane shared system prompt reuse),
    /// 3) Oldest idle slot (never evicts an active `in_flight` slot; emits `cache_prompt: false`
    ///    once per slot after `flush_all()` so `llama-server` drops sensitive KV tensors).
    pub fn acquire(&mut self, lane_id: &str, prefix_hash: u64, now_ms: u64) -> SlotAcquire {
        if let Some(s) = self.slots.iter_mut().find(|s| {
            !s.in_flight
                && !s.needs_kv_reset
                && s.lane_id.as_deref() == Some(lane_id)
                && s.prefix_hash == prefix_hash
                && prefix_hash != 0
        }) {
            s.in_flight = true;
            s.last_used_ms = now_ms;
            self.warm_hits = self.warm_hits.saturating_add(1);
            return SlotAcquire::WarmHit {
                id_slot: s.id_slot,
                cache_prompt: true,
            };
        }
        if prefix_hash != 0 {
            if let Some(s) = self
                .slots
                .iter_mut()
                .find(|s| !s.in_flight && !s.needs_kv_reset && s.prefix_hash == prefix_hash)
            {
                s.lane_id = Some(lane_id.to_owned());
                s.in_flight = true;
                s.last_used_ms = now_ms;
                self.warm_hits = self.warm_hits.saturating_add(1);
                return SlotAcquire::WarmHit {
                    id_slot: s.id_slot,
                    cache_prompt: true,
                };
            }
        }
        if let Some(s) = self
            .slots
            .iter_mut()
            .filter(|s| !s.in_flight)
            .min_by_key(|s| s.last_used_ms)
        {
            let cache_prompt = !s.needs_kv_reset;
            s.needs_kv_reset = false;
            s.lane_id = Some(lane_id.to_owned());
            s.prefix_hash = prefix_hash;
            s.in_flight = true;
            s.last_used_ms = now_ms;
            self.cold_assigns = self.cold_assigns.saturating_add(1);
            return SlotAcquire::ColdAssigned {
                id_slot: s.id_slot,
                cache_prompt,
            };
        }
        SlotAcquire::AllSlotsBusy
    }

    pub fn release(&mut self, id_slot: usize, now_ms: u64) {
        if let Some(s) = self.slots.get_mut(id_slot) {
            s.in_flight = false;
            s.last_used_ms = now_ms;
        }
    }

    /// Wipes all cached prefix affinities and sets `needs_kv_reset` so each slot sends
    /// `cache_prompt: false` once on its next turn to drop sensitive KV tensors.
    pub fn flush_all(&mut self) -> usize {
        self.flush_count = self.flush_count.saturating_add(1);
        for s in &mut self.slots {
            s.lane_id = None;
            s.prefix_hash = 0;
            s.needs_kv_reset = true;
            s.last_used_ms = 0;
        }
        self.slots.len()
    }

    pub fn status_json(&self) -> Value {
        let in_flight = self.slots.iter().filter(|s| s.in_flight).count();
        let warm_slots = self
            .slots
            .iter()
            .filter(|s| s.prefix_hash != 0 && !s.needs_kv_reset)
            .count();
        let pending_kv_resets = self.slots.iter().filter(|s| s.needs_kv_reset).count();
        json!({
            "slot_count": self.slots.len(),
            "in_flight": in_flight,
            "warm_slots": warm_slots,
            "pending_kv_resets": pending_kv_resets,
            "warm_hits": self.warm_hits,
            "cold_assigns": self.cold_assigns,
            "flush_count": self.flush_count,
        })
    }
}

/// Computes a stable 64-bit FNV-1a hash over the system prompt / leading message prefix
/// of a `llama-server` chat request body for deterministic KV-slot affinity pinning.
pub fn hash_prompt_prefix(body: &Value) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    if let Some(msgs) = body.get("messages").and_then(|v| v.as_array()) {
        for m in msgs.iter().take(2) {
            let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role == "system" || role == "developer" {
                feed(&mut h, role.as_bytes());
                feed(&mut h, b":");
                if let Some(c) = m.get("content").and_then(|v| v.as_str()) {
                    feed(&mut h, c.as_bytes());
                } else if let Some(c) = m.get("content") {
                    feed(&mut h, c.to_string().as_bytes());
                }
            }
        }
    }
    if h == 0xcbf2_9ce4_8422_2325 {
        if let Some(model) = body.get("model").and_then(|v| v.as_str()) {
            feed(&mut h, model.as_bytes());
        } else {
            return 0;
        }
    }
    h
}

pub fn global_kv_slot_pinner() -> &'static Mutex<KvSlotPinner> {
    static PINNER: OnceLock<Mutex<KvSlotPinner>> = OnceLock::new();
    PINNER.get_or_init(|| Mutex::new(KvSlotPinner::default()))
}

pub fn flush_global_kv_slots() -> usize {
    global_kv_slot_pinner()
        .lock()
        .map(|mut p| p.flush_all())
        .unwrap_or(0)
}

pub fn local_kv_slots_status_json() -> Value {
    global_kv_slot_pinner()
        .lock()
        .map(|p| p.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_fips180_sha256_provenance_and_pins_warm_kv_slots_without_evicting_active_lanes() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut cursor =
            std::io::Cursor::new(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        let (n_bytes, stream_hex) = sha256_reader(&mut cursor).unwrap();
        assert_eq!(n_bytes, 56);
        assert_eq!(
            stream_hex,
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        let fake_gguf = b"GGUFv3-holo-pilot-4b-v2.5-weights";
        let digest = sha256_hex(fake_gguf);
        let card = ScorecardProvenance {
            key: "holo-pilot-4b-v2.5".into(),
            frozen_37_pass: 32,
            frozen_37_harm: 0,
            screenspot_2look_pct: 80.0,
            expected_gguf_bytes: fake_gguf.len() as u64,
            expected_gguf_sha256: digest.clone(),
        };
        assert_eq!(
            verify_gguf_provenance(&card, fake_gguf.len() as u64, &digest),
            ProvenanceVerdict::VerifiedReady
        );
        assert_eq!(
            verify_gguf_provenance(&card, fake_gguf.len() as u64 - 1, &digest),
            ProvenanceVerdict::Rejected {
                reason: "gguf_byte_size_mismatch_or_truncated"
            }
        );
        let bad_digest = sha256_hex(b"GGUFv3-tampered-weights-same-len!");
        assert_eq!(
            verify_gguf_provenance(&card, fake_gguf.len() as u64, &bad_digest),
            ProvenanceVerdict::Rejected {
                reason: "gguf_sha256_mismatch"
            }
        );

        let mut pinner = KvSlotPinner::new(2);
        let p_sys = hash_prompt_prefix(&json!({
            "messages": [{"role": "system", "content": "You are Pilot."}]
        }));
        assert_ne!(p_sys, 0);
        assert_eq!(
            pinner.acquire("lane-a", p_sys, 100),
            SlotAcquire::ColdAssigned {
                id_slot: 0,
                cache_prompt: true
            }
        );
        pinner.release(0, 150);
        assert_eq!(
            pinner.acquire("lane-a", p_sys, 200),
            SlotAcquire::WarmHit {
                id_slot: 0,
                cache_prompt: true
            }
        );
        assert_eq!(
            pinner.acquire("lane-b", 0xBEEF, 210),
            SlotAcquire::ColdAssigned {
                id_slot: 1,
                cache_prompt: true
            }
        );
        assert_eq!(pinner.acquire("lane-c", p_sys, 220), SlotAcquire::AllSlotsBusy);

        pinner.release(0, 230);
        assert_eq!(
            pinner.acquire("lane-c", p_sys, 240),
            SlotAcquire::WarmHit {
                id_slot: 0,
                cache_prompt: true
            }
        );

        pinner.release(0, 250);
        assert_eq!(pinner.flush_all(), 2);
        assert_eq!(
            pinner.acquire("lane-a", p_sys, 260),
            SlotAcquire::ColdAssigned {
                id_slot: 0,
                cache_prompt: false
            }
        );
        pinner.release(0, 270);
        assert_eq!(
            pinner.acquire("lane-a", p_sys, 280),
            SlotAcquire::WarmHit {
                id_slot: 0,
                cache_prompt: true
            }
        );
    }
}
