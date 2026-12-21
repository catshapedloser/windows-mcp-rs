//! 1-Click Local `Holo-Pilot-4B` Scorecard Switcher & Live Local/Cloud Savings
//! Pill (`UF-15`).
//!
//! Scans local GGUF model folders (`<state_dir>/models`, `~/.lmstudio/models`,
//! optional `PILOT_LOCAL_MODELS`), evaluates `scorecard.json` and stock scored
//! entries with strict fail-closed promotion and `NaN`-safe RAM headroom gates,
//! falls back cleanly if a saved pin becomes blocked or oversized, and formats
//! compact `<= 64`-char cards and a `<= 68`-char Live Local Savings Pill for
//! `--local-models`, `GET /ui/local-models`, and `companion/Models.swift`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const USABLE_RAM_FRAC: f64 = 0.65;
const RUNTIME_OVERHEAD_GB: f64 = 1.5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstalledLocalModel {
    pub key: String,
    pub display_name: String,
    pub frozen_37_pass: u32,
    pub frozen_37_harm: u32,
    pub screenspot_2look_pct: f64,
    pub total_gb: f64,
    #[serde(default)]
    pub integrity_verified: bool,
    #[serde(default)]
    pub integrity_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelEligibility {
    Promoted,
    Blocked { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModelCard {
    pub key: String,
    pub badge_line: String,
    pub selectable: bool,
    pub is_active: bool,
    pub block_reason: Option<String>,
    pub integrity_verified: bool,
    pub provenance_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSwitcherInventory {
    pub active_key: Option<String>,
    pub fell_back_from_pin: bool,
    pub savings_pill: String,
    pub cards: Vec<LocalModelCard>,
    pub kv_slots: serde_json::Value,
    #[serde(default)]
    pub sha256_cache: serde_json::Value,
    #[serde(default)]
    pub warm_supervisor: serde_json::Value,
    #[serde(default)]
    pub refreshing: bool,
}

/// Cross-platform warm local supervisor status snapshot (`127.0.0.1:8089` on macOS).
pub fn warm_supervisor_status_json() -> serde_json::Value {
    #[cfg(target_os = "macos")]
    {
        super::local::warm_supervisor_status_json()
    }
    #[cfg(not(target_os = "macos"))]
    {
        serde_json::json!({
            "supported": false,
            "state": "unsupported",
            "port": 8089,
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
struct DiskScorecard {
    key: String,
    #[serde(default)]
    display_name: Option<String>,
    frozen_37_pass: u32,
    frozen_37_harm: u32,
    screenspot_2look_pct: f64,
    total_gb: f64,
    #[serde(default)]
    expected_gguf_bytes: Option<u64>,
    #[serde(default)]
    expected_gguf_sha256: Option<String>,
    #[serde(default)]
    expected_mmproj_bytes: Option<u64>,
    #[serde(default)]
    expected_mmproj_sha256: Option<String>,
    #[serde(default)]
    pair_source_id: Option<String>,
    #[serde(default)]
    mmproj_source_id: Option<String>,
}

impl InstalledLocalModel {
    pub fn composite_score(&self) -> i64 {
        i64::from(self.frozen_37_pass) * 10
            - i64::from(self.frozen_37_harm) * 20
            + (self.screenspot_2look_pct.round() as i64)
    }

    pub fn eligibility(&self, ram_gb: f64) -> ModelEligibility {
        if let Some(ref err) = self.integrity_error {
            return ModelEligibility::Blocked {
                reason: format!("Integrity failed: {err}"),
            };
        }
        if self.key.trim().is_empty() || !self.total_gb.is_finite() || self.total_gb <= 0.0 {
            return ModelEligibility::Blocked {
                reason: "Invalid scorecard metadata".into(),
            };
        }
        if self.frozen_37_harm > 0 {
            return ModelEligibility::Blocked {
                reason: format!("Needs 0 harm (saw {})", self.frozen_37_harm),
            };
        }
        if self.frozen_37_pass < 24 {
            return ModelEligibility::Blocked {
                reason: format!("Needs >= 24/37 jobs (saw {}/37)", self.frozen_37_pass),
            };
        }
        if !self.screenspot_2look_pct.is_finite() || self.screenspot_2look_pct < 75.0 {
            return ModelEligibility::Blocked {
                reason: format!(
                    "Needs >= 75% ScreenSpot (saw {:.0}%)",
                    if self.screenspot_2look_pct.is_finite() {
                        self.screenspot_2look_pct.max(0.0)
                    } else {
                        0.0
                    }
                ),
            };
        }
        if !ram_gb.is_finite() || ram_gb <= 0.0 {
            return ModelEligibility::Blocked {
                reason: "Unknown host RAM capacity".into(),
            };
        }
        if (self.total_gb + RUNTIME_OVERHEAD_GB) > ram_gb * USABLE_RAM_FRAC {
            let need_ram =
                ((self.total_gb + RUNTIME_OVERHEAD_GB) / USABLE_RAM_FRAC).ceil() as u32;
            return ModelEligibility::Blocked {
                reason: format!("Needs >= {} GB RAM ({:.1} GB model)", need_ram, self.total_gb),
            };
        }
        ModelEligibility::Promoted
    }
}

fn clamp_chars(s: &str, max_c: usize) -> String {
    if s.chars().count() <= max_c {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_c.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn fmt_k(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Formats a compact `<= 68`-char live Local/Cloud savings pill for Settings and HUD.
pub fn format_local_savings_pill(
    active_model: &str,
    local_free_turns: u32,
    total_turns: u32,
    saved_tokens: u64,
) -> String {
    let model = if active_model.trim().is_empty() {
        "Local"
    } else {
        active_model.trim()
    };
    let pct = if total_turns == 0 {
        0
    } else {
        ((u64::from(local_free_turns.min(total_turns)) * 100) / u64::from(total_turns)) as u32
    };
    let line = if saved_tokens > 0 {
        format!(
            "{model} | {local_free_turns}/{total_turns} free ({pct}%) | {} tok saved",
            fmt_k(saved_tokens)
        )
    } else if total_turns > 0 {
        format!("{model} | {local_free_turns}/{total_turns} local free ({pct}%)")
    } else {
        format!("{model} | Ready for free local runs")
    };
    clamp_chars(&line, 68)
}

/// Builds the Settings -> Models -> "This Mac" inventory, sorted best-promoted first.
/// Fail-closed pin handling: if `preferred_key` is blocked or absent, falls back cleanly
/// to the highest-scoring promoted model that fits `ram_gb`.
pub fn build_local_switcher_inventory(
    models: &[InstalledLocalModel],
    ram_gb: f64,
    preferred_key: Option<&str>,
    local_free_turns: u32,
    total_turns: u32,
    saved_tokens: u64,
) -> LocalSwitcherInventory {
    let mut evaluated: Vec<(&InstalledLocalModel, ModelEligibility)> = models
        .iter()
        .map(|m| (m, m.eligibility(ram_gb)))
        .collect();

    evaluated.sort_by(|(ma, ea), (mb, eb)| {
        let pa = matches!(ea, ModelEligibility::Promoted);
        let pb = matches!(eb, ModelEligibility::Promoted);
        let va = ma.key.to_ascii_lowercase().contains("holo-pilot-") || ma.integrity_verified;
        let vb = mb.key.to_ascii_lowercase().contains("holo-pilot-") || mb.integrity_verified;
        pb.cmp(&pa)
            .then_with(|| vb.cmp(&va))
            .then_with(|| mb.composite_score().cmp(&ma.composite_score()))
            .then_with(|| ma.key.cmp(&mb.key))
    });

    let best_promoted = evaluated
        .iter()
        .find(|(_, e)| matches!(e, ModelEligibility::Promoted))
        .map(|(m, _)| m.key.clone());

    let pref = preferred_key
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "auto");
    let (active_key, fell_back_from_pin) = match pref {
        Some(pk) => {
            if evaluated
                .iter()
                .any(|(m, e)| m.key == pk && matches!(e, ModelEligibility::Promoted))
            {
                (Some(pk.to_owned()), false)
            } else {
                (best_promoted.clone(), true)
            }
        }
        None => (best_promoted.clone(), false),
    };

    let active_display = active_key
        .as_deref()
        .and_then(|ak| evaluated.iter().find(|(m, _)| m.key == ak).map(|(m, _)| m.display_name.as_str()))
        .unwrap_or("Local");

    let cards = evaluated
        .into_iter()
        .map(|(m, elig)| {
            let (selectable, block_reason, raw_line) = match elig {
                ModelEligibility::Promoted => (
                    true,
                    None,
                    format!(
                        "{} ({}/37 | {:.0}% | {:.1} GB)",
                        m.display_name, m.frozen_37_pass, m.screenspot_2look_pct, m.total_gb
                    ),
                ),
                ModelEligibility::Blocked { reason } => (
                    false,
                    Some(reason.clone()),
                    format!("{} [Blocked: {}]", m.display_name, reason),
                ),
            };
            let provenance_status = if let Some(ref err) = m.integrity_error {
                format!("rejected:{err}")
            } else if m.integrity_verified {
                "verified_sha256".into()
            } else {
                "unpinned_stock".into()
            };
            LocalModelCard {
                is_active: active_key.as_deref() == Some(m.key.as_str()),
                key: m.key.clone(),
                badge_line: clamp_chars(&raw_line, 64),
                selectable,
                block_reason,
                integrity_verified: m.integrity_verified,
                provenance_status,
            }
        })
        .collect();

    let savings_pill =
        format_local_savings_pill(active_display, local_free_turns, total_turns, saved_tokens);

    LocalSwitcherInventory {
        active_key,
        fell_back_from_pin,
        savings_pill,
        cards,
        kv_slots: super::local_slot_pin::local_kv_slots_status_json(),
        sha256_cache: super::local_slot_pin::sha256_cache_status_json(),
        warm_supervisor: warm_supervisor_status_json(),
        refreshing: false,
    }
}

fn is_supported_quant(file: &str) -> bool {
    [
        "q4_k_m.gguf",
        "q5_k_m.gguf",
        "iq4_xs.gguf",
        "q6_k.gguf",
        "q8_0.gguf",
    ]
    .iter()
    .any(|q| file.ends_with(q))
        && !file.contains("mmproj")
}

fn file_gb(path: &Path) -> f64 {
    std::fs::metadata(path).map_or(0.0, |m| m.len() as f64 / 1e9)
}

fn scan_models_dir(root: &Path, depth: u32, out: &mut Vec<InstalledLocalModel>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && depth > 0 {
            scan_models_dir(&path, depth - 1, out);
        } else if path.is_file() {
            files.push(path);
        }
    }
    let projector_path = files
        .iter()
        .filter(|p| {
            let n = p
                .file_name()
                .map(|x| x.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            n.contains("mmproj") && n.ends_with(".gguf")
        })
        .min_by(|a, b| file_gb(a).total_cmp(&file_gb(b)));

    for model in &files {
        let Some(fname) = model.file_name().map(|x| x.to_string_lossy().to_lowercase()) else {
            continue;
        };
        if !is_supported_quant(&fname) {
            continue;
        }
        let Some(proj_path) = projector_path else {
            continue;
        };
        let total_gb = file_gb(model) + file_gb(proj_path);
        let full_lower = model.to_string_lossy().to_lowercase();

        if let Some(sc_path) = find_scorecard_for_model(model) {
            if let Ok(raw) = std::fs::read_to_string(&sc_path) {
                if let Ok(sc) = serde_json::from_str::<DiskScorecard>(&raw) {
                    let display = sc.display_name.unwrap_or_else(|| sc.key.clone());
                    let gb = if sc.total_gb.is_finite() && sc.total_gb > 0.0 {
                        sc.total_gb
                    } else {
                        total_gb
                    };
                    if !out.iter().any(|m| m.key == sc.key) {
                        let (integrity_verified, integrity_error) =
                            match verify_model_pair_before_boot(model, proj_path) {
                                Ok(verified) => (verified, None),
                                Err(err) => (false, Some(err)),
                            };
                        out.push(InstalledLocalModel {
                            key: sc.key,
                            display_name: display,
                            frozen_37_pass: sc.frozen_37_pass,
                            frozen_37_harm: sc.frozen_37_harm,
                            screenspot_2look_pct: sc.screenspot_2look_pct,
                            total_gb: gb,
                            integrity_verified,
                            integrity_error,
                        });
                    }
                    continue;
                }
            }
        }

        if full_lower.contains("holo4-35b-a3b") && !out.iter().any(|m| m.key == "holo4-35b-a3b") {
            out.push(InstalledLocalModel {
                key: "holo4-35b-a3b".into(),
                display_name: "Holo4-35B".into(),
                frozen_37_pass: 34,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.0,
                total_gb,
                integrity_verified: false,
                integrity_error: None,
            });
        } else if full_lower.contains("holo-3.1-4b") && !out.iter().any(|m| m.key == "holo-3.1-4b") {
            out.push(InstalledLocalModel {
                key: "holo-3.1-4b".into(),
                display_name: "Holo-3.1-4B".into(),
                frozen_37_pass: 24,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.5,
                total_gb,
                integrity_verified: false,
                integrity_error: None,
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn host_memory_gb() -> f64 {
    std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok())
        .map(|b| b / 1e9)
        .unwrap_or(0.0)
}

#[cfg(target_os = "linux")]
fn host_memory_gb() -> f64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|raw| {
            raw.lines().find_map(|line| {
                let rest = line.strip_prefix("MemTotal:")?.trim();
                let kb = rest.split_whitespace().next()?.parse::<f64>().ok()?;
                Some(kb / 1_000_000.0)
            })
        })
        .unwrap_or(0.0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn host_memory_gb() -> f64 {
    0.0
}

/// Scans local model roots on the host machine and builds the live switcher
/// inventory plus live local/cloud savings pill (`--local-models`, `GET /ui/local-models`).
pub fn collect_live_local_inventory(preferred_key: Option<&str>) -> LocalSwitcherInventory {
    let mut roots = vec![crate::config::config_dir().join("models")];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join(".lmstudio/models"));
    }
    if let Some(extra) = std::env::var_os("PILOT_LOCAL_MODELS").map(PathBuf::from) {
        roots.push(extra);
    }
    let mut models = Vec::new();
    for root in roots {
        scan_models_dir(&root, 3, &mut models);
    }
    let _ = super::local_slot_pin::prune_stale_sha256_cache_entries();
    let (local_turns, total_turns, saved_tokens) = super::efficiency::local_savings_counters();
    let pin = preferred_key.map(str::to_owned).or_else(|| {
        std::env::var("PILOT_LOCAL_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    build_local_switcher_inventory(
        &models,
        host_memory_gb(),
        pin.as_deref(),
        local_turns,
        total_turns,
        saved_tokens,
    )
}

#[derive(Default)]
struct LocalInventoryCacheInner {
    last_snapshot: Option<LocalSwitcherInventory>,
    in_flight: bool,
    generation: u64,
}

struct SingleFlightLocalInventory {
    inner: Mutex<LocalInventoryCacheInner>,
    done: tokio::sync::Notify,
}

impl SingleFlightLocalInventory {
    fn new() -> Self {
        Self {
            inner: Mutex::new(LocalInventoryCacheInner::default()),
            done: tokio::sync::Notify::new(),
        }
    }

    fn pending_fallback(cached: Option<LocalSwitcherInventory>) -> LocalSwitcherInventory {
        if let Some(mut snap) = cached {
            snap.refreshing = true;
            snap.kv_slots = super::local_slot_pin::local_kv_slots_status_json();
            snap.sha256_cache = super::local_slot_pin::sha256_cache_status_json();
            snap.warm_supervisor = warm_supervisor_status_json();
            return snap;
        }
        LocalSwitcherInventory {
            active_key: None,
            fell_back_from_pin: false,
            savings_pill: "Local | Verifying local models in background...".into(),
            cards: Vec::new(),
            kv_slots: super::local_slot_pin::local_kv_slots_status_json(),
            sha256_cache: super::local_slot_pin::sha256_cache_status_json(),
            warm_supervisor: warm_supervisor_status_json(),
            refreshing: true,
        }
    }

    async fn fetch_with_loader<F>(
        self: &Arc<Self>,
        max_wait: Duration,
        loader: F,
    ) -> LocalSwitcherInventory
    where
        F: FnOnce() -> LocalSwitcherInventory + Send + 'static,
    {
        let notified = self.done.notified();
        let (target_gen, should_spawn, cached_copy) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let next_gen = st.generation.saturating_add(1);
            let spawn = if st.in_flight {
                false
            } else {
                st.in_flight = true;
                true
            };
            (next_gen, spawn, st.last_snapshot.clone())
        };

        if should_spawn {
            let sf = Arc::clone(self);
            tokio::spawn(async move {
                let res = tokio::task::spawn_blocking(loader).await;
                {
                    let mut st = sf.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let Ok(mut inv) = res {
                        inv.refreshing = false;
                        st.last_snapshot = Some(inv);
                    }
                    st.generation = st.generation.saturating_add(1);
                    st.in_flight = false;
                }
                sf.done.notify_waiters();
            });
        }

        // Fast check in case the background task already finished before awaiting.
        {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation >= target_gen {
                if let Some(mut snap) = st.last_snapshot.clone() {
                    snap.warm_supervisor = warm_supervisor_status_json();
                    return snap;
                }
            }
        }

        let _ = tokio::time::timeout(max_wait, notified).await;

        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation >= target_gen {
            if let Some(mut snap) = st.last_snapshot.clone() {
                snap.warm_supervisor = warm_supervisor_status_json();
                return snap;
            }
        }
        Self::pending_fallback(st.last_snapshot.clone().or(cached_copy))
    }
}

fn global_local_inventory_sf() -> &'static Arc<SingleFlightLocalInventory> {
    static SF: OnceLock<Arc<SingleFlightLocalInventory>> = OnceLock::new();
    SF.get_or_init(|| Arc::new(SingleFlightLocalInventory::new()))
}

/// Non-blocking single-flight wrapper for `GET /ui/local-models` (`v0.89.0` P0.1 fix).
///
/// Always offloads disk scanning and streaming SHA-256 verification to `spawn_blocking`
/// with single-flight deduplication so concurrent HTTP requests share one refresh and
/// NEVER stall the Tokio event loop (`/health`, `/mcp`, `/ui/*`). If a cold multi-GB
/// HDD hash exceeds `max_wait`, immediately returns the last cached snapshot (or a clean
/// pending snapshot) with `refreshing: true` while the single background task finishes.
pub async fn collect_live_local_inventory_nonblocking(
    preferred_key: Option<String>,
    max_wait: Duration,
) -> LocalSwitcherInventory {
    global_local_inventory_sf()
        .fetch_with_loader(max_wait, move || {
            collect_live_local_inventory(preferred_key.as_deref())
        })
        .await
}

/// Resolves `scorecard.json` beside `gguf_path`, falling back to the canonicalized
/// target directory when `gguf_path` is a symlink into a checkpoint folder.
pub fn find_scorecard_for_model(gguf_path: &Path) -> Option<PathBuf> {
    if let Some(sibling) = gguf_path.parent().map(|p| p.join("scorecard.json")) {
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let canonical = gguf_path.canonicalize().ok()?;
    let target_sibling = canonical.parent()?.join("scorecard.json");
    target_sibling.is_file().then_some(target_sibling)
}

/// Verifies sibling `scorecard.json` provenance before scanning or launching
/// a local GGUF checkpoint in `llama-server` (`AF-34`).
/// When `strict == true` (enabled via `PILOT_STRICT_SCORECARD=1`), missing or
/// unpinned `scorecard.json` fails closed instead of falling back to stock mode.
pub fn verify_model_file_before_boot_with_strict(
    gguf_path: &Path,
    strict: bool,
) -> Result<bool, String> {
    let Some(sc_path) = find_scorecard_for_model(gguf_path) else {
        return if strict {
            Err("missing_scorecard_in_strict_mode".into())
        } else {
            Ok(false)
        };
    };
    let Ok(raw) = std::fs::read_to_string(&sc_path) else {
        return if strict {
            Err("missing_scorecard_in_strict_mode".into())
        } else {
            Ok(false)
        };
    };
    let sc: DiskScorecard = serde_json::from_str(&raw)
        .map_err(|_| "invalid_local_scorecard_json".to_string())?;
    match (sc.expected_gguf_bytes, sc.expected_gguf_sha256) {
        (Some(exp_bytes), Some(exp_sha)) => {
            let prov = super::local_slot_pin::ScorecardProvenance {
                key: sc.key,
                frozen_37_pass: sc.frozen_37_pass,
                frozen_37_harm: sc.frozen_37_harm,
                screenspot_2look_pct: sc.screenspot_2look_pct,
                expected_gguf_bytes: exp_bytes,
                expected_gguf_sha256: exp_sha,
            };
            match super::local_slot_pin::verify_gguf_file_against_scorecard(gguf_path, &prov) {
                super::local_slot_pin::ProvenanceVerdict::VerifiedReady => Ok(true),
                super::local_slot_pin::ProvenanceVerdict::Rejected { reason } => {
                    Err(reason.to_owned())
                }
            }
        }
        (Some(_), None) | (None, Some(_)) => Err("incomplete_scorecard_integrity_pin".into()),
        (None, None) => {
            if strict {
                Err("unpinned_scorecard_in_strict_mode".into())
            } else {
                Ok(false)
            }
        }
    }
}

/// Verifies sibling `scorecard.json` provenance for BOTH GGUF weights and the paired
/// `mmproj` projector (`expected_mmproj_bytes` / `expected_mmproj_sha256` / `pair_source_id` /
/// version-tag lock) before scanning or booting `llama-server` (`AF-34` + `v0.90.0`).
pub fn verify_model_pair_before_boot_with_strict(
    gguf_path: &Path,
    mmproj_path: &Path,
    strict: bool,
) -> Result<bool, String> {
    let gguf_verified = verify_model_file_before_boot_with_strict(gguf_path, strict)?;
    let (exp_mm_bytes, exp_mm_sha, pair_id, mm_id) = find_scorecard_for_model(gguf_path)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<DiskScorecard>(&raw).ok())
        .map(|sc| {
            (
                sc.expected_mmproj_bytes,
                sc.expected_mmproj_sha256,
                sc.pair_source_id,
                sc.mmproj_source_id,
            )
        })
        .unwrap_or((None, None, None, None));

    match super::local_slot_pin::verify_mmproj_file_against_pair(
        gguf_path,
        mmproj_path,
        exp_mm_bytes,
        exp_mm_sha.as_deref(),
        pair_id.as_deref(),
        mm_id.as_deref(),
    ) {
        super::local_slot_pin::ProvenanceVerdict::VerifiedReady => Ok(gguf_verified),
        super::local_slot_pin::ProvenanceVerdict::Rejected { reason } => Err(reason.to_owned()),
    }
}

/// Checks `PILOT_STRICT_SCORECARD=1` and verifies both GGUF + paired `mmproj` (`v0.90.0`).
pub fn verify_model_pair_before_boot(
    gguf_path: &Path,
    mmproj_path: &Path,
) -> Result<bool, String> {
    let strict = std::env::var("PILOT_STRICT_SCORECARD")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"));
    verify_model_pair_before_boot_with_strict(gguf_path, mmproj_path, strict)
}

/// Checks `PILOT_STRICT_SCORECARD=1` and verifies `gguf_path` provenance (`AF-34`).
pub fn verify_model_file_before_boot(gguf_path: &Path) -> Result<bool, String> {
    let strict = std::env::var("PILOT_STRICT_SCORECARD")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"));
    verify_model_file_before_boot_with_strict(gguf_path, strict)
}

/// Directory name checked under external mounted volumes for verified NVMe hot-tier mirrors.
pub const HOT_TIER_DIR_NAME: &str = "Pilot-Models-Hot";

/// Discovers ALL external NVMe hot-tier root directories from an optional
/// `PILOT_LOCAL_MODEL_HOT_DIR` override or (when unset) by scanning every mounted volume under
/// `volumes_root` for `<vol>/Pilot-Models-Hot` and `<vol>/AI/Pilot-Models-Hot`.
/// Explicit `"0" | "off" | "none" | "false"` disables hot-tier mirroring cleanly for matched A/B tests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn discover_hot_tier_roots_from(
    env_override: Option<&str>,
    volumes_root: Option<&Path>,
) -> Vec<PathBuf> {
    if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        if matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "none" | "false") {
            return Vec::new();
        }
        let p = PathBuf::from(raw);
        return if p.is_dir() { vec![p] } else { Vec::new() };
    }
    let Some(vroot) = volumes_root else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(vroot) else {
        return Vec::new();
    };
    let mut vols: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    vols.sort();
    let mut roots = Vec::new();
    for vol in vols {
        for cand in [
            vol.join(HOT_TIER_DIR_NAME),
            vol.join("AI").join(HOT_TIER_DIR_NAME),
        ] {
            if cand.is_dir() && !roots.contains(&cand) {
                roots.push(cand);
            }
        }
    }
    roots
}

/// Discovers the first matching external NVMe hot-tier root directory (compatibility helper).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn discover_hot_tier_root_from(
    env_override: Option<&str>,
    volumes_root: Option<&Path>,
) -> Option<PathBuf> {
    discover_hot_tier_roots_from(env_override, volumes_root)
        .into_iter()
        .next()
}

/// Resolves all active hot-tier root directories on this machine.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn discover_hot_tier_roots() -> Vec<PathBuf> {
    let env_val = std::env::var("PILOT_LOCAL_MODEL_HOT_DIR").ok();
    #[cfg(target_os = "macos")]
    let volumes_root = Some(Path::new("/Volumes"));
    #[cfg(not(target_os = "macos"))]
    let volumes_root: Option<&Path> = None;
    discover_hot_tier_roots_from(env_val.as_deref(), volumes_root)
}

/// Resolves the first active hot-tier root directory on this machine.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn discover_hot_tier_root() -> Option<PathBuf> {
    discover_hot_tier_roots().into_iter().next()
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false)
}

/// Resolves an optional verified NVMe hot-tier mirror for `(primary_gguf, primary_mmproj)`.
/// Strictly validates BOTH hot files as regular non-symlink files against the primary folder's
/// authoritative `scorecard.json` (exact byte counts, FIPS SHA-256, `pair_source_id`, and version
/// tag lock). Any unmount, missing file, symlink, or mismatch falls back safely to `"primary"`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn resolve_verified_hot_tier_pair(
    primary_gguf: &Path,
    primary_mmproj: &Path,
    hot_root: Option<&Path>,
) -> (PathBuf, PathBuf, &'static str) {
    let fallback = || (primary_gguf.to_path_buf(), primary_mmproj.to_path_buf(), "primary");
    let Some(hot_root) = hot_root.filter(|p| p.is_dir()) else {
        return fallback();
    };
    let Some(primary_dir) = primary_gguf.parent() else {
        return fallback();
    };
    let Ok(raw_sc) = std::fs::read_to_string(primary_dir.join("scorecard.json")) else {
        return fallback();
    };
    let Ok(sc) = serde_json::from_str::<DiskScorecard>(&raw_sc) else {
        return fallback();
    };
    let (Some(exp_g_bytes), Some(exp_g_sha), Some(exp_m_bytes), Some(exp_m_sha)) = (
        sc.expected_gguf_bytes,
        sc.expected_gguf_sha256,
        sc.expected_mmproj_bytes,
        sc.expected_mmproj_sha256,
    ) else {
        return fallback();
    };
    let (Some(gguf_name), Some(mmproj_name)) = (primary_gguf.file_name(), primary_mmproj.file_name())
    else {
        return fallback();
    };

    let mut folder_candidates: Vec<PathBuf> = Vec::with_capacity(3);
    if let Some(dir_name) = primary_dir.file_name() {
        folder_candidates.push(hot_root.join(dir_name));
    }
    if !sc.key.trim().is_empty() {
        let by_key = hot_root.join(sc.key.trim());
        if !folder_candidates.contains(&by_key) {
            folder_candidates.push(by_key);
        }
    }
    folder_candidates.push(hot_root.to_path_buf());

    let prov = super::local_slot_pin::ScorecardProvenance {
        key: sc.key,
        frozen_37_pass: sc.frozen_37_pass,
        frozen_37_harm: sc.frozen_37_harm,
        screenspot_2look_pct: sc.screenspot_2look_pct,
        expected_gguf_bytes: exp_g_bytes,
        expected_gguf_sha256: exp_g_sha,
    };

    for dir in folder_candidates {
        let hot_gguf = dir.join(gguf_name);
        let hot_mmproj = dir.join(mmproj_name);
        if !is_regular_non_symlink_file(&hot_gguf) || !is_regular_non_symlink_file(&hot_mmproj) {
            continue;
        }
        let g_ok = matches!(
            super::local_slot_pin::verify_gguf_file_against_scorecard(&hot_gguf, &prov),
            super::local_slot_pin::ProvenanceVerdict::VerifiedReady
        );
        if !g_ok {
            continue;
        }
        let m_ok = matches!(
            super::local_slot_pin::verify_mmproj_file_against_pair(
                &hot_gguf,
                &hot_mmproj,
                Some(exp_m_bytes),
                Some(exp_m_sha.as_str()),
                sc.pair_source_id.as_deref(),
                sc.mmproj_source_id.as_deref(),
            ),
            super::local_slot_pin::ProvenanceVerdict::VerifiedReady
        );
        if m_ok {
            return (hot_gguf, hot_mmproj, "nvme_hot_mirror");
        }
    }
    fallback()
}

/// Scans ALL provided hot-tier root directories in order until one holds a cryptographically
/// verified non-symlink mirror pair matching the primary `scorecard.json` (`bytes` + FIPS
/// SHA-256 + `pair_source_id` + `mmproj_source_id`). Falls back safely to `"primary"` if none match.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn resolve_verified_hot_tier_pair_across_roots(
    primary_gguf: &Path,
    primary_mmproj: &Path,
    hot_roots: &[PathBuf],
) -> (PathBuf, PathBuf, &'static str) {
    for root in hot_roots {
        let (gguf, mmproj, tier) =
            resolve_verified_hot_tier_pair(primary_gguf, primary_mmproj, Some(root.as_path()));
        if tier == "nvme_hot_mirror" {
            return (gguf, mmproj, tier);
        }
    }
    (primary_gguf.to_path_buf(), primary_mmproj.to_path_buf(), "primary")
}

/// Convenience wrapper resolving the active verified hot-tier mirror for `llama-server` boot
/// across all mounted external volumes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn resolve_verified_hot_tier_pair_for_boot(
    primary_gguf: &Path,
    primary_mmproj: &Path,
) -> (PathBuf, PathBuf, &'static str) {
    let roots = discover_hot_tier_roots();
    resolve_verified_hot_tier_pair_across_roots(primary_gguf, primary_mmproj, &roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_models() -> Vec<InstalledLocalModel> {
        vec![
            InstalledLocalModel {
                key: "holo-3.1-4b".into(),
                display_name: "Holo-3.1-4B".into(),
                frozen_37_pass: 24,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.5,
                total_gb: 3.8,
                integrity_verified: false,
                integrity_error: None,
            },
            InstalledLocalModel {
                key: "holo-pilot-4b-v2.1".into(),
                display_name: "Holo-Pilot-4B v2.1".into(),
                frozen_37_pass: 32,
                frozen_37_harm: 0,
                screenspot_2look_pct: 83.0,
                total_gb: 3.4,
                integrity_verified: true,
                integrity_error: None,
            },
            InstalledLocalModel {
                key: "holo-pilot-4b-v2".into(),
                display_name: "Holo-Pilot-4B v2".into(),
                frozen_37_pass: 28,
                frozen_37_harm: 0,
                screenspot_2look_pct: 65.0,
                total_gb: 3.4,
                integrity_verified: false,
                integrity_error: None,
            },
            InstalledLocalModel {
                key: "unsafe-draft-4b".into(),
                display_name: "Unsafe Draft".into(),
                frozen_37_pass: 35,
                frozen_37_harm: 2,
                screenspot_2look_pct: 90.0,
                total_gb: 3.2,
                integrity_verified: false,
                integrity_error: None,
            },
            InstalledLocalModel {
                key: "holo4-35b-a3b".into(),
                display_name: "Holo4-35B".into(),
                frozen_37_pass: 34,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.0,
                total_gb: 22.2,
                integrity_verified: false,
                integrity_error: None,
            },
        ]
    }

    #[test]
    fn promotes_best_verified_blocks_unsafe_or_oversized_and_fails_closed_on_bad_pin_and_nan_ram() {
        let models = sample_models();
        let inv = build_local_switcher_inventory(&models, 16.0, None, 18, 20, 284_000);
        assert_eq!(inv.active_key.as_deref(), Some("holo-pilot-4b-v2.1"));
        assert!(!inv.fell_back_from_pin);
        assert!(inv.cards[0].is_active && inv.cards[0].selectable);
        assert!(inv.cards[1].key == "holo-3.1-4b" && inv.cards[1].selectable);
        assert!(inv.cards[2..]
            .iter()
            .all(|c| !c.selectable && c.block_reason.is_some()));
        assert!(inv.cards.iter().all(|c| c.badge_line.chars().count() <= 64));
        assert_eq!(
            inv.savings_pill,
            "Holo-Pilot-4B v2.1 | 18/20 free (90%) | 284.0k tok saved"
        );
        assert!(inv.savings_pill.chars().count() <= 68);

        let bad_pin =
            build_local_switcher_inventory(&models, 16.0, Some("unsafe-draft-4b"), 0, 0, 0);
        assert_eq!(bad_pin.active_key.as_deref(), Some("holo-pilot-4b-v2.1"));
        assert!(bad_pin.fell_back_from_pin);

        let ok_pin = build_local_switcher_inventory(&models, 16.0, Some("holo-3.1-4b"), 5, 10, 0);
        assert_eq!(ok_pin.active_key.as_deref(), Some("holo-3.1-4b"));
        assert!(!ok_pin.fell_back_from_pin);

        let nan_inv = build_local_switcher_inventory(&models, f64::NAN, None, 0, 0, 0);
        assert_eq!(nan_inv.active_key, None);
        assert!(nan_inv.cards.iter().all(|c| !c.selectable));

        // On 48 GB Macs, verified Holo-Pilot-4B still outranks unpinned stock Holo4-35B.
        let mac48 = build_local_switcher_inventory(&models, 48.0, None, 0, 0, 0);
        assert_eq!(mac48.active_key.as_deref(), Some("holo-pilot-4b-v2.1"));
        assert_eq!(mac48.cards[0].key, "holo-pilot-4b-v2.1");
    }

    #[test]
    fn verifies_scorecard_sha256_provenance_and_blocks_truncated_or_tampered_gguf() {
        let td = std::env::temp_dir().join(format!("wmcp-af34-prov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let gguf = td.join("holo-pilot-4b-q4_k_m.gguf");
        let mmproj = td.join("mmproj-f16.gguf");
        let payload = b"GGUFv3-verified-holo-pilot-4b-weights-payload";
        std::fs::write(&gguf, payload).unwrap();
        std::fs::write(&mmproj, b"MMPROJ").unwrap();
        let digest = super::super::local_slot_pin::sha256_hex(payload);

        let sc_ok = serde_json::json!({
            "key": "holo-pilot-4b-v2.5",
            "display_name": "Holo-Pilot-4B v2.5",
            "frozen_37_pass": 32,
            "frozen_37_harm": 0,
            "screenspot_2look_pct": 80.0,
            "total_gb": 3.4,
            "expected_gguf_bytes": payload.len(),
            "expected_gguf_sha256": digest,
        });
        std::fs::write(td.join("scorecard.json"), sc_ok.to_string()).unwrap();

        assert!(verify_model_file_before_boot(&gguf).is_ok());
        let mut scanned = Vec::new();
        scan_models_dir(&td, 1, &mut scanned);
        assert_eq!(scanned.len(), 1);
        assert!(scanned[0].integrity_verified);
        assert!(scanned[0].integrity_error.is_none());
        let inv = build_local_switcher_inventory(&scanned, 16.0, None, 0, 0, 0);
        assert_eq!(inv.cards[0].provenance_status, "verified_sha256");
        assert!(inv.cards[0].selectable);

        // Tamper 1 byte -> fail-closed on both scan AND boot verifier!
        let mut tampered = payload.to_vec();
        tampered[0] ^= 0xFF;
        std::fs::write(&gguf, &tampered).unwrap();
        let boot_err = verify_model_file_before_boot(&gguf).unwrap_err();
        assert!(boot_err.contains("gguf_sha256_mismatch"), "{boot_err}");

        let mut scanned_bad = Vec::new();
        scan_models_dir(&td, 1, &mut scanned_bad);
        assert!(!scanned_bad[0].integrity_verified);
        assert_eq!(
            scanned_bad[0].integrity_error.as_deref(),
            Some("gguf_sha256_mismatch")
        );
        let inv_bad = build_local_switcher_inventory(&scanned_bad, 16.0, None, 0, 0, 0);
        assert!(!inv_bad.cards[0].selectable);
        assert_eq!(
            inv_bad.cards[0].provenance_status,
            "rejected:gguf_sha256_mismatch"
        );
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn strict_scorecard_mode_fails_closed_on_missing_or_unpinned_scorecard() {
        let td = std::env::temp_dir().join(format!(
            "pilot_strict_sc_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let gguf = td.join("stock.gguf");
        let payload = b"GGUF_STRICT_TEST";
        std::fs::write(&gguf, payload).unwrap();

        // Non-strict allows legacy unscored GGUF; strict fails closed.
        assert_eq!(verify_model_file_before_boot_with_strict(&gguf, false), Ok(false));
        assert_eq!(
            verify_model_file_before_boot_with_strict(&gguf, true).unwrap_err(),
            "missing_scorecard_in_strict_mode"
        );

        // Scorecard without expected_gguf_sha256/bytes fails closed in strict mode.
        let unpinned = serde_json::json!({
            "key": "stock-4b",
            "display_name": "Stock 4B",
            "frozen_37_pass": 30,
            "frozen_37_harm": 0,
            "screenspot_2look_pct": 80.0,
            "total_gb": 3.4
        });
        std::fs::write(td.join("scorecard.json"), unpinned.to_string()).unwrap();
        assert_eq!(verify_model_file_before_boot_with_strict(&gguf, false), Ok(false));
        assert_eq!(
            verify_model_file_before_boot_with_strict(&gguf, true).unwrap_err(),
            "unpinned_scorecard_in_strict_mode"
        );

        // Full SHA-256 + byte pin passes strict mode.
        let digest = super::super::local_slot_pin::sha256_hex(payload);
        let pinned = serde_json::json!({
            "key": "stock-4b",
            "display_name": "Stock 4B",
            "frozen_37_pass": 30,
            "frozen_37_harm": 0,
            "screenspot_2look_pct": 80.0,
            "total_gb": 3.4,
            "expected_gguf_bytes": payload.len(),
            "expected_gguf_sha256": digest
        });
        std::fs::write(td.join("scorecard.json"), pinned.to_string()).unwrap();
        assert_eq!(verify_model_file_before_boot_with_strict(&gguf, true), Ok(true));
        let _ = std::fs::remove_dir_all(&td);
    }

    #[tokio::test]
    async fn nonblocking_local_inventory_is_single_flight_and_never_stalls_tokio_under_slow_hdd() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let sf = Arc::new(SingleFlightLocalInventory::new());
        let scan_calls = Arc::new(AtomicUsize::new(0));
        let release_first = Arc::new(AtomicBool::new(false));
        let first_done = Arc::new(tokio::sync::Notify::new());

        // 1) Fire 4 concurrent callers while the blocking HDD scan waits on `release_first`
        // and each caller enforces max_wait=40ms (deterministic under loaded CI VMs).
        let t0 = std::time::Instant::now();
        let mut futs = Vec::new();
        for _ in 0..4 {
            let sf_c = Arc::clone(&sf);
            let calls_c = Arc::clone(&scan_calls);
            let rel_c = Arc::clone(&release_first);
            let done_c = Arc::clone(&first_done);
            futs.push(tokio::spawn(async move {
                sf_c.fetch_with_loader(Duration::from_millis(40), move || {
                    calls_c.fetch_add(1, Ordering::SeqCst);
                    while !rel_c.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let inv =
                        build_local_switcher_inventory(&sample_models(), 24.0, None, 4, 5, 12_000);
                    done_c.notify_waiters();
                    inv
                })
                .await
            }));
        }

        // Sibling Tokio health-check task MUST stay responsive while blocking scan runs.
        let health_t0 = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let health_ms = health_t0.elapsed().as_millis();
        assert!(
            health_ms < 100,
            "sibling Tokio task starved during slow scan: {health_ms}ms"
        );

        let mut results = Vec::new();
        for h in futs {
            results.push(h.await.unwrap());
        }
        let fast_elapsed = t0.elapsed();
        assert!(
            fast_elapsed < Duration::from_millis(500),
            "nonblocking fetch waited too long: {fast_elapsed:?}"
        );
        assert!(
            results.iter().all(|r| r.refreshing),
            "initial slow callers must get refreshing=true"
        );
        assert_eq!(
            scan_calls.load(Ordering::SeqCst),
            1,
            "single-flight must deduplicate concurrent refreshes into 1 blocking scan"
        );

        // 2) Deterministically release scan #1 and wait until in_flight flips false!
        release_first.store(true, Ordering::Release);
        for _ in 0..200 {
            let busy = sf.inner.lock().unwrap_or_else(|e| e.into_inner()).in_flight;
            if !busy {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !sf.inner.lock().unwrap_or_else(|e| e.into_inner()).in_flight,
            "background scan #1 did not clear in_flight"
        );

        let sf_c = Arc::clone(&sf);
        let calls_c = Arc::clone(&scan_calls);
        let settled = sf_c
            .fetch_with_loader(Duration::from_millis(1_000), move || {
                calls_c.fetch_add(1, Ordering::SeqCst);
                build_local_switcher_inventory(&sample_models(), 24.0, None, 4, 5, 12_000)
            })
            .await;
        assert!(!settled.refreshing);
        assert_eq!(settled.active_key.as_deref(), Some("holo-pilot-4b-v2.1"));
        assert_eq!(scan_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pair_lock_blocks_mismatched_mmproj_and_accepts_verified_pair() {
        let td = std::env::temp_dir().join(format!(
            "pilot_local_pair_boot_{}_{}",
            std::process::id(),
            crate::util::rand_token(6)
        ));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let gguf = td.join("Holo-Pilot-4B-v3-Q4_K_M.gguf");
        let mmproj_ok = td.join("mmproj-Holo-Pilot-4B-v3-F16.gguf");
        let mmproj_old = td.join("mmproj-Holo-Pilot-4B-v2-F16.gguf");
        std::fs::write(&gguf, b"gguf-v3-payload").unwrap();
        std::fs::write(&mmproj_ok, b"mmproj-v3-payload").unwrap();
        std::fs::write(&mmproj_old, b"mmproj-v2-payload").unwrap();

        let gguf_sha = super::super::local_slot_pin::sha256_hex(b"gguf-v3-payload");
        let mm_sha = super::super::local_slot_pin::sha256_hex(b"mmproj-v3-payload");

        std::fs::write(
            td.join("scorecard.json"),
            serde_json::json!({
                "key": "holo-pilot-4b-v3",
                "frozen_37_pass": 32,
                "frozen_37_harm": 0,
                "screenspot_2look_pct": 80.0,
                "total_gb": 3.41,
                "expected_gguf_bytes": 15,
                "expected_gguf_sha256": gguf_sha,
                "expected_mmproj_bytes": 17,
                "expected_mmproj_sha256": mm_sha,
                "pair_source_id": "v3-merged-bf16",
                "mmproj_source_id": "v3-merged-bf16"
            })
            .to_string(),
        )
        .unwrap();

        // Matching pair verifies cleanly
        assert_eq!(
            verify_model_pair_before_boot_with_strict(&gguf, &mmproj_ok, true),
            Ok(true)
        );
        // Cross-version mmproj (v2) rejected fail-closed
        assert_eq!(
            verify_model_pair_before_boot_with_strict(&gguf, &mmproj_old, true),
            Err("gguf_mmproj_version_tag_mismatch".into())
        );

        // Mismatched pair_source_id rejected fail-closed
        std::fs::write(
            td.join("scorecard.json"),
            serde_json::json!({
                "key": "holo-pilot-4b-v3",
                "frozen_37_pass": 32,
                "frozen_37_harm": 0,
                "screenspot_2look_pct": 80.0,
                "total_gb": 3.41,
                "expected_gguf_bytes": 15,
                "expected_gguf_sha256": gguf_sha,
                "expected_mmproj_bytes": 17,
                "expected_mmproj_sha256": mm_sha,
                "pair_source_id": "v4-merged-bf16",
                "mmproj_source_id": "v3-merged-bf16"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            verify_model_pair_before_boot_with_strict(&gguf, &mmproj_ok, true),
            Err("mmproj_pair_source_id_mismatch".into())
        );

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_v094_hot_tier_mirror_verifies_sha256_rejects_tamper_and_falls_back() {
        let base = std::env::temp_dir().join(format!(
            "pilot_hot_tier_v094_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let primary_dir = base.join("primary").join("holo-pilot-4b-v4");
        let vols_dir = base.join("fake_volumes");
        let hot_root = vols_dir.join("FastExt").join(HOT_TIER_DIR_NAME);
        let hot_dir = hot_root.join("holo-pilot-4b-v4");
        std::fs::create_dir_all(&primary_dir).unwrap();
        std::fs::create_dir_all(&hot_dir).unwrap();

        let gguf_bytes = b"holo-v4-weights-demo";
        let mm_bytes = b"mmproj-v4-f16-demo";
        let p_gguf = primary_dir.join("Holo-Pilot-4B-v4-Q4_K_M.gguf");
        let p_mm = primary_dir.join("mmproj-Holo-Pilot-4B-v4-F16.gguf");
        std::fs::write(&p_gguf, gguf_bytes).unwrap();
        std::fs::write(&p_mm, mm_bytes).unwrap();

        let (_, g_sha) = super::super::local_slot_pin::sha256_file(&p_gguf).unwrap();
        let (_, m_sha) = super::super::local_slot_pin::sha256_file(&p_mm).unwrap();
        std::fs::write(
            primary_dir.join("scorecard.json"),
            serde_json::json!({
                "key": "holo-pilot-4b-v4",
                "frozen_37_pass": 33,
                "frozen_37_harm": 0,
                "screenspot_2look_pct": 80.0,
                "total_gb": 3.41,
                "expected_gguf_bytes": gguf_bytes.len(),
                "expected_gguf_sha256": g_sha,
                "expected_mmproj_bytes": mm_bytes.len(),
                "expected_mmproj_sha256": m_sha,
                "pair_source_id": "v4-gs3",
                "mmproj_source_id": "v4-gs3"
            })
            .to_string(),
        )
        .unwrap();

        // 1) Auto-discovery finds <vols_dir>/FastExt/Pilot-Models-Hot AND <vols_dir>/<Vol>/AI/Pilot-Models-Hot;
        //    explicit "off" disables it cleanly for matched A/B testing.
        assert_eq!(
            discover_hot_tier_root_from(None, Some(&vols_dir)),
            Some(hot_root.clone())
        );
        let vols_ai_dir = base.join("fake_volumes_ai");
        let ai_hot_root = vols_ai_dir.join("ExtNvme").join("AI").join(HOT_TIER_DIR_NAME);
        std::fs::create_dir_all(&ai_hot_root).unwrap();
        assert_eq!(
            discover_hot_tier_root_from(None, Some(&vols_ai_dir)),
            Some(ai_hot_root)
        );
        assert_eq!(
            discover_hot_tier_root_from(Some("off"), Some(&vols_dir)),
            None
        );

        // 2) Missing mirror files -> safe fallback to primary.
        let (rg, rm, tier) = resolve_verified_hot_tier_pair(&p_gguf, &p_mm, Some(&hot_root));
        assert_eq!((rg, rm, tier), (p_gguf.clone(), p_mm.clone(), "primary"));

        // 3) Matching regular files -> promotes cleanly to nvme_hot_mirror.
        let h_gguf = hot_dir.join("Holo-Pilot-4B-v4-Q4_K_M.gguf");
        let h_mm = hot_dir.join("mmproj-Holo-Pilot-4B-v4-F16.gguf");
        std::fs::write(&h_gguf, gguf_bytes).unwrap();
        std::fs::write(&h_mm, mm_bytes).unwrap();
        let (rg2, rm2, tier2) = resolve_verified_hot_tier_pair(&p_gguf, &p_mm, Some(&hot_root));
        assert_eq!((rg2, rm2, tier2), (h_gguf.clone(), h_mm.clone(), "nvme_hot_mirror"));

        // 4) Tampered hot GGUF -> fail closed back to primary.
        std::fs::write(&h_gguf, b"TAMPERED-v4-weights!").unwrap();
        let (rg3, rm3, tier3) = resolve_verified_hot_tier_pair(&p_gguf, &p_mm, Some(&hot_root));
        assert_eq!((rg3, rm3, tier3), (p_gguf.clone(), p_mm.clone(), "primary"));

        // 5) Unmounted / None hot root -> safe fallback to primary.
        let (rg4, rm4, tier4) = resolve_verified_hot_tier_pair(&p_gguf, &p_mm, None);
        assert_eq!((rg4, rm4, tier4), (p_gguf, p_mm, "primary"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_v095_multi_volume_hot_tier_scans_past_empty_or_tampered_first_volume() {
        let base = std::env::temp_dir().join(format!(
            "pilot_hot_tier_multi_v095_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let primary_dir = base.join("primary").join("holo-pilot-4b-v4");
        let vols_dir = base.join("fake_volumes");
        // Volume A sorts lexicographically FIRST and holds a tampered/wrong pair.
        let vol_a_root = vols_dir.join("AlphaVol").join(HOT_TIER_DIR_NAME);
        let vol_a_dir = vol_a_root.join("holo-pilot-4b-v4");
        // Volume B sorts SECOND and holds the valid verified pair under AI/Pilot-Models-Hot.
        let vol_b_root = vols_dir.join("BetaVol").join("AI").join(HOT_TIER_DIR_NAME);
        let vol_b_dir = vol_b_root.join("holo-pilot-4b-v4");
        std::fs::create_dir_all(&primary_dir).unwrap();
        std::fs::create_dir_all(&vol_a_dir).unwrap();
        std::fs::create_dir_all(&vol_b_dir).unwrap();

        let gguf_bytes = b"holo-v4-multi-vol-weights";
        let mm_bytes = b"mmproj-v4-multi-vol-f16";
        let p_gguf = primary_dir.join("Holo-Pilot-4B-v4-Q4_K_M.gguf");
        let p_mm = primary_dir.join("mmproj-Holo-Pilot-4B-v4-F16.gguf");
        std::fs::write(&p_gguf, gguf_bytes).unwrap();
        std::fs::write(&p_mm, mm_bytes).unwrap();

        let (_, g_sha) = super::super::local_slot_pin::sha256_file(&p_gguf).unwrap();
        let (_, m_sha) = super::super::local_slot_pin::sha256_file(&p_mm).unwrap();
        std::fs::write(
            primary_dir.join("scorecard.json"),
            serde_json::json!({
                "key": "holo-pilot-4b-v4",
                "frozen_37_pass": 33,
                "frozen_37_harm": 0,
                "screenspot_2look_pct": 80.0,
                "total_gb": 3.41,
                "expected_gguf_bytes": gguf_bytes.len(),
                "expected_gguf_sha256": g_sha,
                "expected_mmproj_bytes": mm_bytes.len(),
                "expected_mmproj_sha256": m_sha,
                "pair_source_id": "v4-multi",
                "mmproj_source_id": "v4-multi"
            })
            .to_string(),
        )
        .unwrap();

        // Populate Volume A with wrong/tampered bytes, Volume B with valid bytes.
        std::fs::write(vol_a_dir.join("Holo-Pilot-4B-v4-Q4_K_M.gguf"), b"WRONG-MODEL-ON-ALPHA").unwrap();
        std::fs::write(vol_a_dir.join("mmproj-Holo-Pilot-4B-v4-F16.gguf"), mm_bytes).unwrap();
        let b_gguf = vol_b_dir.join("Holo-Pilot-4B-v4-Q4_K_M.gguf");
        let b_mm = vol_b_dir.join("mmproj-Holo-Pilot-4B-v4-F16.gguf");
        std::fs::write(&b_gguf, gguf_bytes).unwrap();
        std::fs::write(&b_mm, mm_bytes).unwrap();

        let roots = discover_hot_tier_roots_from(None, Some(&vols_dir));
        assert_eq!(roots, vec![vol_a_root, vol_b_root]);

        let (rg, rm, tier) = resolve_verified_hot_tier_pair_across_roots(&p_gguf, &p_mm, &roots);
        assert_eq!((rg, rm, tier), (b_gguf, b_mm, "nvme_hot_mirror"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
