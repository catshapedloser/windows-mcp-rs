//! `[NS-03]` / `[FF-03]` Unified 3-Tier Targeting Cascade & Per-App `SiteMemory` Tier Learning.
//!
//! Automatically resolves UI targets across any program (including games, Blender, DAWs, Unity/Unreal,
//! HTML5 canvas, and legacy apps with sparse or empty Accessibility trees):
//! - **Tier 1 (`ax_cdp`)**: Native AX / UIA / AT-SPI / CDP DOM (`<15ms` fast path).
//! - **Tier 2 (`ocr_som`)**: Cropped local OCR + deterministic Set-of-Marks (`som:<id>`) grid (`<50ms`).
//! - **Tier 2.5 (`pointer_grounder`)**: Optional localhost / `wss://` pointer grounding lane.
//! - **Tier 3 (`self_heal`)**: Hardened confidence-gated (`>= 0.60`, 15s TTL) token + OCR recovery.
//!
//! Per-app `AppTargetingProfile` is cached in `SiteMemory` (`site_memory_targeting.json`) and
//! stays strictly RAM-only whenever `PrivacyGuard::zero_retention()` is active.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Number of consecutive empty Tier 1 (AX/CDP) lookups before promoting an app to Tier 2 (`ocr_som`).
pub const AX_EMPTY_PROMOTE_THRESHOLD: u8 = 2;
/// Periodic re-probe interval so promoted apps can return to Tier 1 if they gain AX support.
pub const AX_REPROBE_EVERY_CALLS: u16 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetingTier {
    AxCdp,
    OcrSom,
    PointerGrounder,
    SelfHeal,
}

impl TargetingTier {
    pub fn as_str(self) -> &'static str {
        match self {
            TargetingTier::AxCdp => "ax_cdp",
            TargetingTier::OcrSom => "ocr_som",
            TargetingTier::PointerGrounder => "pointer_grounder",
            TargetingTier::SelfHeal => "self_heal",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppTargetingProfile {
    pub preferred_tier: TargetingTier,
    pub ax_empty_streak: u8,
    pub avg_resolve_ms: u32,
    pub probes_since_ax_recheck: u16,
    pub last_updated_ms: u64,
}

impl Default for AppTargetingProfile {
    fn default() -> Self {
        Self {
            preferred_tier: TargetingTier::AxCdp,
            ax_empty_streak: 0,
            avg_resolve_ms: 0,
            probes_since_ax_recheck: 0,
            last_updated_ms: now_ms(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SomMark {
    pub id: String,
    pub col: u32,
    pub row: u32,
    pub rect: [i32; 4],
    pub center: [i32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CascadeResolution {
    pub point: [i32; 2],
    pub tier: TargetingTier,
    pub target_ref: String,
    pub elapsed_ms: u32,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn normalize_app_key(app: &str) -> String {
    app.trim().to_ascii_lowercase()
}

/// Deterministic Set-of-Marks (`som:<id>`) grid covering `[0..width, 0..height]`.
pub fn build_som_grid(width: i32, height: i32, cols: u32, rows: u32) -> Vec<SomMark> {
    let w = width.max(1);
    let h = height.max(1);
    let c = cols.clamp(2, 16);
    let r = rows.clamp(2, 12);
    let cell_w = (w as f64) / (c as f64);
    let cell_h = (h as f64) / (r as f64);
    let mut out = Vec::with_capacity((c * r) as usize);
    let mut idx = 1u32;
    for row in 0..r {
        for col in 0..c {
            let x = (col as f64 * cell_w).round() as i32;
            let y = (row as f64 * cell_h).round() as i32;
            let cw = cell_w.round().max(1.0) as i32;
            let ch = cell_h.round().max(1.0) as i32;
            let cx = x + cw / 2;
            let cy = y + ch / 2;
            out.push(SomMark {
                id: format!("som:{idx}"),
                col,
                row,
                rect: [x, y, cw, ch],
                center: [cx, cy],
            });
            idx += 1;
        }
    }
    out
}

/// Resolves a deterministic `som:<id>` target ref (default 8×6 grid) into screen coordinates.
pub fn resolve_som_ref(raw_ref: &str, width: i32, height: i32, cols: u32, rows: u32) -> Option<[i32; 2]> {
    let trimmed = raw_ref.trim();
    let num_str = trimmed
        .strip_prefix("som:")
        .or_else(|| trimmed.strip_prefix("SOM:"))?;
    let id: usize = num_str.trim().parse().ok()?;
    if id == 0 {
        return None;
    }
    let grid = build_som_grid(width, height, cols, rows);
    grid.get(id - 1).map(|m| m.center)
}

/// Validates an optional `[FF-03]` pointer grounder endpoint URL (localhost HTTP or `wss://` / `https://`).
pub fn is_allowed_pointer_grounder_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("");
    let is_local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    match parsed.scheme() {
        "wss" | "https" => true,
        "ws" | "http" => is_local,
        _ => false,
    }
}

pub struct SiteMemoryTargetingStore {
    profiles: Mutex<HashMap<String, AppTargetingProfile>>,
}

impl SiteMemoryTargetingStore {
    pub fn new() -> Self {
        Self {
            profiles: Mutex::new(HashMap::new()),
        }
    }

    fn store_path(cfg_dir: &Path) -> PathBuf {
        cfg_dir.join("site_memory_targeting.json")
    }

    /// Loads persisted profiles from disk unless `zero_retention` is enabled.
    pub fn load_from_dir(&self, cfg_dir: &Path) {
        if crate::privacy::global().is_zero_retention() {
            return;
        }
        let path = Self::store_path(cfg_dir);
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, AppTargetingProfile>>(&raw) {
                if let Ok(mut g) = self.profiles.lock() {
                    for (k, v) in map {
                        g.entry(k).or_insert(v);
                    }
                }
            }
        }
    }

    /// Persists profiles to disk, or skips disk write cleanly when `zero_retention=true`.
    pub fn save_to_dir(&self, cfg_dir: &Path) -> bool {
        if crate::privacy::global().is_zero_retention() {
            return false;
        }
        let snap = {
            let g = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
            g.clone()
        };
        let path = Self::store_path(cfg_dir);
        if let Ok(json) = serde_json::to_string_pretty(&snap) {
            return std::fs::write(path, json).is_ok();
        }
        false
    }

    pub fn profile_for(&self, app: &str) -> AppTargetingProfile {
        let key = normalize_app_key(app);
        if key.is_empty() {
            return AppTargetingProfile::default();
        }
        let g = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&key).cloned().unwrap_or_default()
    }

    /// Returns which starting tier to try first for `app` (skipping Tier 1 when promoted,
    /// except for periodic background re-probe every `AX_REPROBE_EVERY_CALLS`).
    pub fn choose_starting_tier(&self, app: &str) -> TargetingTier {
        let key = normalize_app_key(app);
        if key.is_empty() {
            return TargetingTier::AxCdp;
        }
        let mut g = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
        let p = g.entry(key).or_default();
        if p.preferred_tier == TargetingTier::OcrSom {
            p.probes_since_ax_recheck = p.probes_since_ax_recheck.saturating_add(1);
            if p.probes_since_ax_recheck >= AX_REPROBE_EVERY_CALLS {
                p.probes_since_ax_recheck = 0;
                return TargetingTier::AxCdp;
            }
            return TargetingTier::OcrSom;
        }
        p.preferred_tier
    }

    /// Records the outcome of a Tier 1 AX/CDP lookup and updates `preferred_tier`.
    pub fn record_tier1_outcome(&self, app: &str, ax_node_count: usize, elapsed_ms: u32, cfg_dir: Option<&Path>) -> AppTargetingProfile {
        let key = normalize_app_key(app);
        if key.is_empty() {
            return AppTargetingProfile::default();
        }
        let updated = {
            let mut g = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
            let p = g.entry(key).or_default();
            if ax_node_count < 3 {
                p.ax_empty_streak = p.ax_empty_streak.saturating_add(1);
                if p.ax_empty_streak >= AX_EMPTY_PROMOTE_THRESHOLD {
                    p.preferred_tier = TargetingTier::OcrSom;
                }
            } else {
                p.ax_empty_streak = 0;
                p.preferred_tier = TargetingTier::AxCdp;
            }
            p.avg_resolve_ms = if p.avg_resolve_ms == 0 {
                elapsed_ms
            } else {
                (p.avg_resolve_ms * 3 + elapsed_ms) / 4
            };
            p.last_updated_ms = now_ms();
            p.clone()
        };
        if let Some(dir) = cfg_dir {
            let _ = self.save_to_dir(dir);
        }
        updated
    }

    /// Records a successful Tier 2 (`ocr_som`) resolution latency.
    pub fn record_tier2_success(&self, app: &str, elapsed_ms: u32, cfg_dir: Option<&Path>) {
        let key = normalize_app_key(app);
        if key.is_empty() {
            return;
        }
        {
            let mut g = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
            let p = g.entry(key).or_default();
            p.avg_resolve_ms = if p.avg_resolve_ms == 0 {
                elapsed_ms
            } else {
                (p.avg_resolve_ms * 3 + elapsed_ms) / 4
            };
            p.last_updated_ms = now_ms();
        }
        if let Some(dir) = cfg_dir {
            let _ = self.save_to_dir(dir);
        }
    }

    pub fn snapshot(&self) -> HashMap<String, AppTargetingProfile> {
        self.profiles.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.profiles.lock() {
            g.clear();
        }
    }
}

pub fn global_targeting() -> &'static SiteMemoryTargetingStore {
    static STORE: OnceLock<SiteMemoryTargetingStore> = OnceLock::new();
    STORE.get_or_init(SiteMemoryTargetingStore::new)
}

/// Runs the 3-tier targeting cascade using caller-supplied tier resolvers, updating `SiteMemory`
/// automatically and returning the winning `CascadeResolution`.
pub fn resolve_target_cascade<F1, F2, F3>(
    store: &SiteMemoryTargetingStore,
    app: &str,
    raw_ref: &str,
    cfg_dir: Option<&Path>,
    mut tier1_ax_cdp: F1,
    mut tier2_ocr_som: F2,
    mut tier3_self_heal: F3,
) -> Option<CascadeResolution>
where
    F1: FnMut(&str) -> (usize, Option<([i32; 2], String)>),
    F2: FnMut(&str) -> Option<([i32; 2], String)>,
    F3: FnMut(&str) -> Option<([i32; 2], String)>,
{
    let t0 = std::time::Instant::now();
    // Direct `som:<id>` targets bypass Tier 1 immediately.
    let trimmed = raw_ref.trim();
    let start_tier = if trimmed.starts_with("som:") || trimmed.starts_with("SOM:") {
        TargetingTier::OcrSom
    } else {
        store.choose_starting_tier(app)
    };

    if start_tier == TargetingTier::AxCdp {
        let t1 = std::time::Instant::now();
        let (node_count, hit) = tier1_ax_cdp(trimmed);
        let ms1 = t1.elapsed().as_millis() as u32;
        store.record_tier1_outcome(app, node_count, ms1, cfg_dir);
        if let Some((pt, r)) = hit {
            return Some(CascadeResolution {
                point: pt,
                tier: TargetingTier::AxCdp,
                target_ref: r,
                elapsed_ms: t0.elapsed().as_millis() as u32,
            });
        }
    }

    // Tier 2: Local OCR + Set-of-Marks (<50ms fallback)
    let t2 = std::time::Instant::now();
    if let Some((pt, r)) = tier2_ocr_som(trimmed) {
        let ms2 = t2.elapsed().as_millis() as u32;
        store.record_tier2_success(app, ms2, cfg_dir);
        return Some(CascadeResolution {
            point: pt,
            tier: TargetingTier::OcrSom,
            target_ref: r,
            elapsed_ms: t0.elapsed().as_millis() as u32,
        });
    }

    // Tier 3: Hardened confidence-gated self-heal
    if let Some((pt, r)) = tier3_self_heal(trimmed) {
        return Some(CascadeResolution {
            point: pt,
            tier: TargetingTier::SelfHeal,
            target_ref: r,
            elapsed_ms: t0.elapsed().as_millis() as u32,
        });
    }

    None
}


/// `[FF-03]` / `[NS-03]` Full 3-tier + opt-in Tier 2.5 (`pointer_grounder`) targeting cascade.
/// Strictly runs Tier 2.5 after Tier 1 (`ax_cdp`) & Tier 2 (`ocr_som`) miss and before Tier 3 (`self_heal`).
pub fn resolve_target_cascade_with_grounder<F1, F2, FG, F3>(
    store: &SiteMemoryTargetingStore,
    app: &str,
    raw_ref: &str,
    cfg_dir: Option<&Path>,
    mut tier1_ax_cdp: F1,
    mut tier2_ocr_som: F2,
    mut tier25_grounder: FG,
    mut tier3_self_heal: F3,
) -> Option<CascadeResolution>
where
    F1: FnMut(&str) -> (usize, Option<([i32; 2], String)>),
    F2: FnMut(&str) -> Option<([i32; 2], String)>,
    FG: FnMut(&str) -> Option<([i32; 2], String)>,
    F3: FnMut(&str) -> Option<([i32; 2], String)>,
{
    let t0 = std::time::Instant::now();
    let trimmed = raw_ref.trim();
    let start_tier = if trimmed.starts_with("som:") || trimmed.starts_with("SOM:") {
        TargetingTier::OcrSom
    } else {
        store.choose_starting_tier(app)
    };

    if start_tier == TargetingTier::AxCdp {
        let t1 = std::time::Instant::now();
        let (node_count, hit) = tier1_ax_cdp(trimmed);
        let ms1 = t1.elapsed().as_millis() as u32;
        store.record_tier1_outcome(app, node_count, ms1, cfg_dir);
        if let Some((pt, r)) = hit {
            return Some(CascadeResolution {
                point: pt,
                tier: TargetingTier::AxCdp,
                target_ref: r,
                elapsed_ms: t0.elapsed().as_millis() as u32,
            });
        }
    }

    let t2 = std::time::Instant::now();
    if let Some((pt, r)) = tier2_ocr_som(trimmed) {
        let ms2 = t2.elapsed().as_millis() as u32;
        store.record_tier2_success(app, ms2, cfg_dir);
        return Some(CascadeResolution {
            point: pt,
            tier: TargetingTier::OcrSom,
            target_ref: r,
            elapsed_ms: t0.elapsed().as_millis() as u32,
        });
    }

    // Tier 2.5: Opt-in pointer grounder (zero overhead when MCP_GROUNDER_URL is unset)
    if let Some((pt, r)) = tier25_grounder(trimmed) {
        return Some(CascadeResolution {
            point: pt,
            tier: TargetingTier::PointerGrounder,
            target_ref: r,
            elapsed_ms: t0.elapsed().as_millis() as u32,
        });
    }

    // Tier 3: Hardened confidence-gated self-heal
    if let Some((pt, r)) = tier3_self_heal(trimmed) {
        return Some(CascadeResolution {
            point: pt,
            tier: TargetingTier::SelfHeal,
            target_ref: r,
            elapsed_ms: t0.elapsed().as_millis() as u32,
        });
    }

    None
}
