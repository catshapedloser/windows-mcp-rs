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

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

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
    let mut buf = vec![0u8; 256 * 1024];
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

const EDGE_HASH_BYTES: usize = 64 * 1024;
const SHA256_CACHE_VERSION: u32 = 1;
const MAX_SHA256_CACHE_ENTRIES: usize = 64;

/// Fail-closed file identity stamp combining canonical path (blocks symlink
/// retargeting), byte length, nanosecond mtime, Unix `(dev, ino)`, and a
/// 64 KiB head+tail SHA-256 digest (blocks same-size, same-mtime header/footer
/// tampering while verifying multi-GB GGUF files in sub-millisecond time).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GgufStatStamp {
    pub canonical_path: String,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub dev: u64,
    pub ino: u64,
    pub edge_64k_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CachedGgufSha256 {
    stamp: GgufStatStamp,
    full_sha256: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedSha256Cache {
    version: u32,
    entries: BTreeMap<String, CachedGgufSha256>,
}

fn edge_digest_64k(path: &Path, size: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256Hasher::new();
    let head_len = EDGE_HASH_BYTES.min(size as usize);
    if head_len > 0 {
        let mut buf = vec![0u8; head_len];
        f.read_exact(&mut buf)?;
        h.update(&buf);
    }
    if size > EDGE_HASH_BYTES as u64 {
        let tail_start = size - EDGE_HASH_BYTES as u64;
        f.seek(SeekFrom::Start(tail_start))?;
        let mut tbuf = vec![0u8; EDGE_HASH_BYTES];
        f.read_exact(&mut tbuf)?;
        h.update(&tbuf);
    }
    Ok(h.finalize_hex().1)
}

pub fn stat_stamp_for_gguf(path: &Path) -> std::io::Result<GgufStatStamp> {
    let canon = std::fs::canonicalize(path)?;
    let md = std::fs::metadata(&canon)?;
    let size = md.len();
    let (mtime_sec, mtime_nsec) = match md.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => {
                let d = e.duration();
                (-(d.as_secs() as i64), d.subsec_nanos())
            }
        },
        Err(_) => (0, 0),
    };
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (md.dev(), md.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0u64, 0u64);
    let edge_64k_sha256 = edge_digest_64k(&canon, size)?;
    Ok(GgufStatStamp {
        canonical_path: canon.to_string_lossy().into_owned(),
        size,
        mtime_sec,
        mtime_nsec,
        dev,
        ino,
        edge_64k_sha256,
    })
}

fn load_persisted_sha256_cache(cache_path: &Path) -> PersistedSha256Cache {
    if std::fs::symlink_metadata(cache_path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return PersistedSha256Cache {
            version: SHA256_CACHE_VERSION,
            entries: BTreeMap::new(),
        };
    }
    let Ok(raw) = std::fs::read_to_string(cache_path) else {
        return PersistedSha256Cache {
            version: SHA256_CACHE_VERSION,
            entries: BTreeMap::new(),
        };
    };
    match serde_json::from_str::<PersistedSha256Cache>(&raw) {
        Ok(mut c) if c.version == SHA256_CACHE_VERSION => {
            let before = c.entries.len();
            c.entries.retain(|p, _| Path::new(p).exists());
            if c.entries.len() != before {
                save_persisted_sha256_cache(cache_path, &c);
            }
            c
        }
        _ => PersistedSha256Cache {
            version: SHA256_CACHE_VERSION,
            entries: BTreeMap::new(),
        },
    }
}

fn save_persisted_sha256_cache(cache_path: &Path, cache: &PersistedSha256Cache) {
    if std::fs::symlink_metadata(cache_path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return;
    }
    let Some(parent) = cache_path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(cache) else {
        return;
    };
    let tmp = parent.join(format!(
        ".local-model-sha256-cache.{}.tmp",
        std::process::id()
    ));
    if std::fs::symlink_metadata(&tmp).is_ok() {
        let _ = std::fs::remove_file(&tmp);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(cache_path);
        }
        std::fs::rename(&tmp, cache_path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[derive(Default)]
struct GlobalSha256CacheState {
    loaded_path: Option<PathBuf>,
    loaded_disk_stamp: Option<(u64, u128)>,
    cache: PersistedSha256Cache,
    hits: u64,
    misses: u64,
}

fn cache_disk_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime_ns))
}

static SHA256_CACHE_ENTRIES: AtomicUsize = AtomicUsize::new(0);
static SHA256_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static SHA256_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

fn publish_sha256_cache_metrics(st: &GlobalSha256CacheState) {
    SHA256_CACHE_ENTRIES.store(st.cache.entries.len(), Ordering::Relaxed);
    SHA256_CACHE_HITS.store(st.hits, Ordering::Relaxed);
    SHA256_CACHE_MISSES.store(st.misses, Ordering::Relaxed);
}

fn sync_cache_from_disk_if_changed(st: &mut GlobalSha256CacheState, cp: &Path) {
    let cur_stamp = cache_disk_stamp(cp);
    if st.loaded_path.as_deref() != Some(cp) || st.loaded_disk_stamp != cur_stamp {
        st.cache = load_persisted_sha256_cache(cp);
        st.loaded_path = Some(cp.to_path_buf());
        st.loaded_disk_stamp = cache_disk_stamp(cp);
        publish_sha256_cache_metrics(st);
    }
}

/// Prunes entries pointing to moved/deleted GGUF paths from BOTH the in-memory
/// cache and the on-disk `0600` cache file so RAM `entries` always matches disk.
/// Runs `Path::is_file()` completely OUTSIDE the cache mutex so slow/contended HDD
/// stats can never hold the lock across disk I/O.
pub fn prune_stale_sha256_cache_entries_at(cache_path: &Path) -> usize {
    let (removed_on_sync, keys): (usize, Vec<String>) = {
        let Ok(mut st) = global_sha256_cache().lock() else {
            return 0;
        };
        let before_sync = st.cache.entries.len();
        sync_cache_from_disk_if_changed(&mut st, cache_path);
        let synced_removed = before_sync.saturating_sub(st.cache.entries.len());
        (synced_removed, st.cache.entries.keys().cloned().collect())
    };
    if keys.is_empty() {
        return removed_on_sync;
    }
    let missing: Vec<String> = keys
        .into_iter()
        .filter(|canonical| !Path::new(canonical).is_file())
        .collect();
    if missing.is_empty() {
        return removed_on_sync;
    }
    let Ok(mut st) = global_sha256_cache().lock() else {
        return removed_on_sync;
    };
    let mut removed = removed_on_sync;
    for k in missing {
        if st.cache.entries.remove(&k).is_some() {
            removed += 1;
        }
    }
    if removed > removed_on_sync {
        st.cache.version = SHA256_CACHE_VERSION;
        save_persisted_sha256_cache(cache_path, &st.cache);
        st.loaded_disk_stamp = cache_disk_stamp(cache_path);
        publish_sha256_cache_metrics(&st);
    }
    removed
}

pub fn prune_stale_sha256_cache_entries() -> usize {
    let cp = default_sha256_cache_path();
    prune_stale_sha256_cache_entries_at(&cp)
}

fn global_sha256_cache() -> &'static Mutex<GlobalSha256CacheState> {
    static CACHE: OnceLock<Mutex<GlobalSha256CacheState>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(GlobalSha256CacheState::default()))
}

fn default_sha256_cache_path() -> PathBuf {
    crate::config::config_dir().join("local-model-sha256-cache.json")
}

fn force_full_gguf_hash_env() -> bool {
    std::env::var("PILOT_FORCE_FULL_GGUF_HASH")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Verifies a GGUF file against `ScorecardProvenance` using a persistent `0600`
/// stat-validated SHA-256 cache (`canonical_path + size + mtime + dev/ino +
/// 64 KiB head/tail SHA-256`). Any size, symlink, mtime, inode, or edge-byte
/// mismatch forces a fresh full streaming SHA-256 hash.
pub fn verify_gguf_file_against_scorecard_with_cache(
    gguf_path: &Path,
    card: &ScorecardProvenance,
    cache_path: Option<&Path>,
    bypass_cache: bool,
) -> (ProvenanceVerdict, bool) {
    let Ok(meta) = std::fs::metadata(gguf_path) else {
        return (
            ProvenanceVerdict::Rejected {
                reason: "gguf_file_missing_or_unreadable",
            },
            false,
        );
    };
    if card.expected_gguf_bytes == 0 || meta.len() != card.expected_gguf_bytes {
        return (
            ProvenanceVerdict::Rejected {
                reason: "gguf_byte_size_mismatch_or_truncated",
            },
            false,
        );
    }
    let Ok(stamp) = stat_stamp_for_gguf(gguf_path) else {
        return (
            ProvenanceVerdict::Rejected {
                reason: "gguf_read_failed",
            },
            false,
        );
    };
    if stamp.size != card.expected_gguf_bytes {
        return (
            ProvenanceVerdict::Rejected {
                reason: "gguf_byte_size_mismatch_or_truncated",
            },
            false,
        );
    }

    if !bypass_cache {
        if let Some(cp) = cache_path {
            if let Ok(mut st) = global_sha256_cache().lock() {
                sync_cache_from_disk_if_changed(&mut st, cp);
                let cached_hit = st
                    .cache
                    .entries
                    .get(&stamp.canonical_path)
                    .filter(|entry| entry.stamp == stamp)
                    .map(|entry| entry.full_sha256.clone());
                if let Some(cached_sha) = cached_hit {
                    st.hits = st.hits.saturating_add(1);
                    publish_sha256_cache_metrics(&st);
                    return (verify_gguf_provenance(card, stamp.size, &cached_sha), true);
                }
                st.misses = st.misses.saturating_add(1);
                publish_sha256_cache_metrics(&st);
            }
        }
    }

    let Ok((actual_bytes, actual_sha)) = sha256_file(Path::new(&stamp.canonical_path)) else {
        return (
            ProvenanceVerdict::Rejected {
                reason: "gguf_read_failed",
            },
            false,
        );
    };

    if actual_bytes == stamp.size {
        if let Some(cp) = cache_path {
            if let Ok(mut st) = global_sha256_cache().lock() {
                sync_cache_from_disk_if_changed(&mut st, cp);
                st.cache.version = SHA256_CACHE_VERSION;
                while st.cache.entries.len() >= MAX_SHA256_CACHE_ENTRIES {
                    if let Some(first_key) = st.cache.entries.keys().next().cloned() {
                        st.cache.entries.remove(&first_key);
                    } else {
                        break;
                    }
                }
                st.cache.entries.insert(
                    stamp.canonical_path.clone(),
                    CachedGgufSha256 {
                        stamp,
                        full_sha256: actual_sha.clone(),
                    },
                );
                save_persisted_sha256_cache(cp, &st.cache);
                st.loaded_disk_stamp = cache_disk_stamp(cp);
                publish_sha256_cache_metrics(&st);
            }
        }
    }

    (verify_gguf_provenance(card, actual_bytes, &actual_sha), false)
}

/// Lock-free / non-blocking status snapshot safe to call from Tokio HTTP handlers
/// even while a background `spawn_blocking` refresh holds `global_sha256_cache()`.
pub fn sha256_cache_status_json() -> Value {
    if let Ok(st) = global_sha256_cache().try_lock() {
        publish_sha256_cache_metrics(&st);
        return json!({
            "version": SHA256_CACHE_VERSION,
            "entries": st.cache.entries.len(),
            "hits": st.hits,
            "misses": st.misses,
        });
    }
    json!({
        "version": SHA256_CACHE_VERSION,
        "entries": SHA256_CACHE_ENTRIES.load(Ordering::Relaxed),
        "hits": SHA256_CACHE_HITS.load(Ordering::Relaxed),
        "misses": SHA256_CACHE_MISSES.load(Ordering::Relaxed),
    })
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
/// immediately and consulting the `0600` persisted stat-validated SHA-256 cache (with 64 KiB
/// head+tail digest) before streaming a full SHA-256 hash on cache miss or tamper.
pub fn verify_gguf_file_against_scorecard(
    gguf_path: &Path,
    card: &ScorecardProvenance,
) -> ProvenanceVerdict {
    let cache_path = default_sha256_cache_path();
    let bypass = force_full_gguf_hash_env();
    verify_gguf_file_against_scorecard_with_cache(gguf_path, card, Some(&cache_path), bypass).0
}

/// Extracts a normalized version token (`v2`, `v2.1`, `v3`, `v4`, ...) from a GGUF/mmproj
/// filename so mismatched version pairs (e.g. `v3` weights with `v2` mmproj) fail closed.
pub fn extract_model_version_tag(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    for raw_tok in stem.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        let tok = raw_tok.trim_matches('.');
        let Some(rest) = tok.strip_prefix('v') else {
            continue;
        };
        if !rest.is_empty()
            && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
            && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            return Some(format!("v{rest}"));
        }
    }
    None
}

/// Verifies a paired `mmproj` file on disk using the same stat-validated `0600` SHA-256 cache
/// plus `pair_source_id` and filename version-tag mismatch guards (`v0.90.0`).
pub fn verify_mmproj_file_against_pair_with_cache(
    gguf_path: &Path,
    mmproj_path: &Path,
    expected_mmproj_bytes: Option<u64>,
    expected_mmproj_sha256: Option<&str>,
    pair_source_id: Option<&str>,
    mmproj_source_id: Option<&str>,
    cache_path: Option<&Path>,
    bypass_cache: bool,
) -> ProvenanceVerdict {
    if !mmproj_path.is_file() {
        return ProvenanceVerdict::Rejected {
            reason: "mmproj_file_missing_or_unreadable",
        };
    }

    if let Some(expected_pair) = pair_source_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(actual_pair) = mmproj_source_id.map(str::trim) {
            if actual_pair.is_empty() || actual_pair != expected_pair {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_pair_source_id_mismatch",
                };
            }
        } else if let Some(parent) = mmproj_path.parent() {
            let sidecar = parent.join("mmproj.pair_source_id");
            if let Ok(raw) = std::fs::read_to_string(&sidecar) {
                if raw.trim() != expected_pair {
                    return ProvenanceVerdict::Rejected {
                        reason: "mmproj_pair_source_id_mismatch",
                    };
                }
            }
        }
    }

    if let (Some(mv), Some(pv)) = (
        extract_model_version_tag(gguf_path),
        extract_model_version_tag(mmproj_path),
    ) {
        if mv != pv {
            return ProvenanceVerdict::Rejected {
                reason: "gguf_mmproj_version_tag_mismatch",
            };
        }
    }

    match (expected_mmproj_bytes, expected_mmproj_sha256) {
        (Some(exp_bytes), Some(exp_sha)) => {
            let Ok(meta) = std::fs::metadata(mmproj_path) else {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_file_missing_or_unreadable",
                };
            };
            if exp_bytes == 0 || meta.len() != exp_bytes {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_byte_size_mismatch_or_truncated",
                };
            }
            if !exp_sha.bytes().all(|b| b.is_ascii_hexdigit()) || exp_sha.len() != 64 {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_sha256_mismatch",
                };
            }
            let Ok(stamp) = stat_stamp_for_gguf(mmproj_path) else {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_read_failed",
                };
            };
            if stamp.size != exp_bytes {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_byte_size_mismatch_or_truncated",
                };
            }
            if !bypass_cache {
                if let Some(cp) = cache_path {
                    if let Ok(mut st) = global_sha256_cache().lock() {
                        sync_cache_from_disk_if_changed(&mut st, cp);
                        let cached_hit = st
                            .cache
                            .entries
                            .get(&stamp.canonical_path)
                            .filter(|entry| entry.stamp == stamp)
                            .map(|entry| entry.full_sha256.clone());
                        if let Some(cached_sha) = cached_hit {
                            st.hits = st.hits.saturating_add(1);
                            publish_sha256_cache_metrics(&st);
                            return if ct_eq_hex(exp_sha, &cached_sha) {
                                ProvenanceVerdict::VerifiedReady
                            } else {
                                ProvenanceVerdict::Rejected {
                                    reason: "mmproj_sha256_mismatch",
                                }
                            };
                        }
                        st.misses = st.misses.saturating_add(1);
                        publish_sha256_cache_metrics(&st);
                    }
                }
            }
            let Ok((actual_bytes, actual_sha)) = sha256_file(Path::new(&stamp.canonical_path))
            else {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_read_failed",
                };
            };
            if actual_bytes != exp_bytes {
                return ProvenanceVerdict::Rejected {
                    reason: "mmproj_byte_size_mismatch_or_truncated",
                };
            }
            if let Some(cp) = cache_path {
                if let Ok(mut st) = global_sha256_cache().lock() {
                    sync_cache_from_disk_if_changed(&mut st, cp);
                    st.cache.version = SHA256_CACHE_VERSION;
                    while st.cache.entries.len() >= MAX_SHA256_CACHE_ENTRIES {
                        if let Some(first_key) = st.cache.entries.keys().next().cloned() {
                            st.cache.entries.remove(&first_key);
                        } else {
                            break;
                        }
                    }
                    st.cache.entries.insert(
                        stamp.canonical_path.clone(),
                        CachedGgufSha256 {
                            stamp,
                            full_sha256: actual_sha.clone(),
                        },
                    );
                    save_persisted_sha256_cache(cp, &st.cache);
                    st.loaded_disk_stamp = cache_disk_stamp(cp);
                    publish_sha256_cache_metrics(&st);
                }
            }
            if ct_eq_hex(exp_sha, &actual_sha) {
                ProvenanceVerdict::VerifiedReady
            } else {
                ProvenanceVerdict::Rejected {
                    reason: "mmproj_sha256_mismatch",
                }
            }
        }
        (Some(_), None) | (None, Some(_)) => ProvenanceVerdict::Rejected {
            reason: "incomplete_mmproj_integrity_pin",
        },
        (None, None) => ProvenanceVerdict::VerifiedReady,
    }
}

pub fn verify_mmproj_file_against_pair(
    gguf_path: &Path,
    mmproj_path: &Path,
    expected_mmproj_bytes: Option<u64>,
    expected_mmproj_sha256: Option<&str>,
    pair_source_id: Option<&str>,
    mmproj_source_id: Option<&str>,
) -> ProvenanceVerdict {
    let cache_path = default_sha256_cache_path();
    let bypass = force_full_gguf_hash_env();
    verify_mmproj_file_against_pair_with_cache(
        gguf_path,
        mmproj_path,
        expected_mmproj_bytes,
        expected_mmproj_sha256,
        pair_source_id,
        mmproj_source_id,
        Some(&cache_path),
        bypass,
    )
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
    pub kv_epoch: u64,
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
            kv_epoch: 1,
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
        self.kv_epoch = self.kv_epoch.saturating_add(1);
        for s in &mut self.slots {
            s.lane_id = None;
            s.prefix_hash = 0;
            s.needs_kv_reset = true;
            s.last_used_ms = 0;
        }
        self.slots.len()
    }

    /// Advances the live session `kv_epoch` (e.g. from `AF-41` rolling compactor rebase or
    /// `UF-20` privacy wipe) and marks slots for a clean one-shot `cache_prompt: false` reset.
    pub fn advance_kv_epoch(&mut self, new_epoch: u64) -> usize {
        if new_epoch <= self.kv_epoch {
            return 0;
        }
        self.kv_epoch = new_epoch;
        for s in &mut self.slots {
            s.prefix_hash = 0;
            s.needs_kv_reset = true;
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
            "kv_epoch": self.kv_epoch,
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

pub fn advance_global_kv_epoch(new_epoch: u64) -> usize {
    global_kv_slot_pinner()
        .lock()
        .map(|mut p| p.advance_kv_epoch(new_epoch))
        .unwrap_or(0)
}

pub fn local_kv_slots_status_json() -> Value {
    global_kv_slot_pinner()
        .lock()
        .map(|p| p.status_json())
        .unwrap_or_else(|_| json!({}))
}

/// Bridges `AF-42` (`local_gbnf_ax_delta`) onto a local `llama-server` slot request:
/// attaches GBNF grammar ONLY on structured turns (`FreeFormChat` stays unconstrained).
pub fn attach_gbnf_grammar_for_slot_request(
    body: &mut Value,
    mode: super::local_gbnf_ax_delta::LocalTurnMode,
) -> bool {
    super::local_gbnf_ax_delta::attach_local_gbnf_if_structured(body, mode)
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

    #[test]
    fn stat_cache_hits_warm_persists_0600_and_rejects_symlink_and_edge_tamper() {
        let td = std::env::temp_dir().join(format!(
            "wmcp-gguf-stat-cache-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let cache_file = td.join("sha256-cache.json");
        let f1 = td.join("model_a.gguf");
        let f2 = td.join("model_b.gguf");
        let payload_a = vec![0x41u8; 200_000];
        let payload_b = vec![0x42u8; 200_000];
        std::fs::write(&f1, &payload_a).unwrap();
        std::fs::write(&f2, &payload_b).unwrap();
        let sha_a = sha256_hex(&payload_a);

        let card = ScorecardProvenance {
            key: "holo-pilot-4b-v2.5".into(),
            frozen_37_pass: 32,
            frozen_37_harm: 0,
            screenspot_2look_pct: 80.0,
            expected_gguf_bytes: payload_a.len() as u64,
            expected_gguf_sha256: sha_a.clone(),
        };

        // 1. Cold miss computes full SHA-256 and persists cache JSON with 0600 mode
        let (v1, hit1) =
            verify_gguf_file_against_scorecard_with_cache(&f1, &card, Some(&cache_file), false);
        assert_eq!(v1, ProvenanceVerdict::VerifiedReady);
        assert!(!hit1);
        assert!(cache_file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&cache_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cache file must be 0600, got {:o}", mode);
        }

        // 2. Warm hit returns VerifiedReady without full re-hash
        let (v2, hit2) =
            verify_gguf_file_against_scorecard_with_cache(&f1, &card, Some(&cache_file), false);
        assert_eq!(v2, ProvenanceVerdict::VerifiedReady);
        assert!(hit2);

        // 3. Reloading from disk (simulating a fresh CLI process) still hits warm cache
        if let Ok(mut st) = global_sha256_cache().lock() {
            st.loaded_path = None;
            st.cache = PersistedSha256Cache::default();
        }
        let (v3, hit3) =
            verify_gguf_file_against_scorecard_with_cache(&f1, &card, Some(&cache_file), false);
        assert_eq!(v3, ProvenanceVerdict::VerifiedReady);
        assert!(hit3);

        // 4. Bypass cache forces full re-hash
        let (v_bypass, hit_bypass) =
            verify_gguf_file_against_scorecard_with_cache(&f1, &card, Some(&cache_file), true);
        assert_eq!(v_bypass, ProvenanceVerdict::VerifiedReady);
        assert!(!hit_bypass);

        // 5. Same-size symlink retarget to f2 MUST reject
        #[cfg(unix)]
        {
            let sym = td.join("active.gguf");
            std::os::unix::fs::symlink(&f1, &sym).unwrap();
            let (vs1, hit_s1) = verify_gguf_file_against_scorecard_with_cache(
                &sym,
                &card,
                Some(&cache_file),
                false,
            );
            assert_eq!(vs1, ProvenanceVerdict::VerifiedReady);
            assert!(hit_s1);
            std::fs::remove_file(&sym).unwrap();
            std::os::unix::fs::symlink(&f2, &sym).unwrap();
            let (vs2, hit_s2) = verify_gguf_file_against_scorecard_with_cache(
                &sym,
                &card,
                Some(&cache_file),
                false,
            );
            assert_eq!(
                vs2,
                ProvenanceVerdict::Rejected {
                    reason: "gguf_sha256_mismatch"
                }
            );
            assert!(!hit_s2);
        }

        // 6. Same-size tail tamper (> 64 KiB offset) invalidates edge_64k_sha256 and rejects
        let mut tampered_tail = payload_a.clone();
        let last = tampered_tail.len() - 16;
        tampered_tail[last] ^= 0xFF;
        std::fs::write(&f1, &tampered_tail).unwrap();
        let (vt, hit_t) =
            verify_gguf_file_against_scorecard_with_cache(&f1, &card, Some(&cache_file), false);
        assert_eq!(
            vt,
            ProvenanceVerdict::Rejected {
                reason: "gguf_sha256_mismatch"
            }
        );
        assert!(!hit_t);

        // 7. Deleting a cached file prunes it from BOTH RAM and disk cleanly (cross-platform)
        let _ = verify_gguf_file_against_scorecard_with_cache(&f2, &card, Some(&cache_file), false);
        std::fs::remove_file(&f2).unwrap();
        let pruned = prune_stale_sha256_cache_entries_at(&cache_file);
        assert_eq!(pruned, 1, "prune_stale_sha256_cache_entries_at must remove moved/deleted file");
        let reloaded = load_persisted_sha256_cache(&cache_file);
        let disk_raw = std::fs::read_to_string(&cache_file).unwrap();
        assert!(!disk_raw.contains("model_b.gguf"));
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(sha256_cache_status_json()["entries"].as_u64(), Some(1));

        // 8. Holding global_sha256_cache() mutex must NEVER block sha256_cache_status_json()
        let _held = global_sha256_cache().lock().unwrap_or_else(|e| e.into_inner());
        let t0 = std::time::Instant::now();
        let snap = sha256_cache_status_json();
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(20),
            "sha256_cache_status_json blocked while mutex was held: {:?}",
            t0.elapsed()
        );
        assert_eq!(snap["entries"].as_u64(), Some(1));
        drop(_held);

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn kv_epoch_advance_marks_slots_for_one_shot_reset_and_rejects_stale_epochs() {
        let mut pinner = KvSlotPinner::new(2);
        assert_eq!(pinner.kv_epoch, 1);
        let a1 = pinner.acquire("lane-a", 0xABCD, 100);
        assert_eq!(
            a1,
            SlotAcquire::ColdAssigned {
                id_slot: 0,
                cache_prompt: true
            }
        );
        pinner.release(0, 120);
        assert_eq!(pinner.advance_kv_epoch(1), 0);
        assert_eq!(pinner.advance_kv_epoch(2), 2);
        assert_eq!(pinner.kv_epoch, 2);
        // After epoch rebase, stale prefix cannot warm-hit and next acquire emits cache_prompt=false
        let a2 = pinner.acquire("lane-a", 0xABCD, 200);
        assert!(matches!(
            a2,
            SlotAcquire::ColdAssigned {
                cache_prompt: false,
                ..
            }
        ));
        if let SlotAcquire::ColdAssigned { id_slot, .. } = a2 {
            pinner.release(id_slot, 210);
        }
        // Subsequent acquire with same prefix on the freshly reset slot warm-hits with cache_prompt=true
        let a3 = pinner.acquire("lane-a", 0xABCD, 220);
        assert!(matches!(
            a3,
            SlotAcquire::WarmHit {
                cache_prompt: true,
                ..
            }
        ));
    }

    #[test]
    fn mmproj_pair_lock_rejects_source_id_version_and_sha_mismatches() {
        let td = std::env::temp_dir().join(format!(
            "pilot_mmproj_pair_lock_{}_{}",
            std::process::id(),
            crate::util::rand_token(6)
        ));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let gguf_v3 = td.join("Holo-Pilot-4B-v3-Q4_K_M.gguf");
        let mmproj_v3 = td.join("mmproj-Holo-Pilot-4B-v3-F16.gguf");
        let mmproj_v2 = td.join("mmproj-Holo-Pilot-4B-v2-F16.gguf");
        let cache_p = td.join("sha_cache.json");

        std::fs::write(&gguf_v3, b"fake-v3-weights").unwrap();
        std::fs::write(&mmproj_v3, b"fake-v3-mmproj-bytes").unwrap();
        std::fs::write(&mmproj_v2, b"fake-v2-mmproj-bytes").unwrap();
        let mm_sha = sha256_hex(b"fake-v3-mmproj-bytes");

        // 1) Matching pair + SHA-256 + pair_source_id passes cleanly
        assert_eq!(
            verify_mmproj_file_against_pair_with_cache(
                &gguf_v3,
                &mmproj_v3,
                Some(20),
                Some(&mm_sha),
                Some("holo-pilot-4b-v3-merged-bf16"),
                Some("holo-pilot-4b-v3-merged-bf16"),
                Some(&cache_p),
                false,
            ),
            ProvenanceVerdict::VerifiedReady
        );

        // 2) Mismatched pair_source_id fails closed
        assert_eq!(
            verify_mmproj_file_against_pair_with_cache(
                &gguf_v3,
                &mmproj_v3,
                Some(20),
                Some(&mm_sha),
                Some("holo-pilot-4b-v4-merged-bf16"),
                Some("holo-pilot-4b-v3-merged-bf16"),
                Some(&cache_p),
                false,
            ),
            ProvenanceVerdict::Rejected {
                reason: "mmproj_pair_source_id_mismatch"
            }
        );

        // 3) Version-tag mismatch (v3 weights + v2 mmproj) fails closed even without SHA pin
        assert_eq!(
            verify_mmproj_file_against_pair_with_cache(
                &gguf_v3,
                &mmproj_v2,
                None,
                None,
                None,
                None,
                Some(&cache_p),
                false,
            ),
            ProvenanceVerdict::Rejected {
                reason: "gguf_mmproj_version_tag_mismatch"
            }
        );

        // 4) Tampered mmproj bytes fail SHA-256 check
        assert_eq!(
            verify_mmproj_file_against_pair_with_cache(
                &gguf_v3,
                &mmproj_v3,
                Some(20),
                Some("0000000000000000000000000000000000000000000000000000000000000000"),
                None,
                None,
                Some(&cache_p),
                false,
            ),
            ProvenanceVerdict::Rejected {
                reason: "mmproj_sha256_mismatch"
            }
        );

        let _ = std::fs::remove_dir_all(&td);
    }
}
