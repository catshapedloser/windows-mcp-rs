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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSwitcherInventory {
    pub active_key: Option<String>,
    pub fell_back_from_pin: bool,
    pub savings_pill: String,
    pub cards: Vec<LocalModelCard>,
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
}

impl InstalledLocalModel {
    pub fn composite_score(&self) -> i64 {
        i64::from(self.frozen_37_pass) * 10
            - i64::from(self.frozen_37_harm) * 20
            + (self.screenspot_2look_pct.round() as i64)
    }

    pub fn eligibility(&self, ram_gb: f64) -> ModelEligibility {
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
        pb.cmp(&pa)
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
            LocalModelCard {
                is_active: active_key.as_deref() == Some(m.key.as_str()),
                key: m.key.clone(),
                badge_line: clamp_chars(&raw_line, 64),
                selectable,
                block_reason,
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
    let projector_gb = files
        .iter()
        .filter(|p| {
            let n = p
                .file_name()
                .map(|x| x.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            n.contains("mmproj") && n.ends_with(".gguf")
        })
        .map(|p| file_gb(p))
        .min_by(|a, b| a.total_cmp(b));

    for model in &files {
        let Some(fname) = model.file_name().map(|x| x.to_string_lossy().to_lowercase()) else {
            continue;
        };
        if !is_supported_quant(&fname) {
            continue;
        }
        let Some(proj_gb) = projector_gb else {
            continue;
        };
        let total_gb = file_gb(model) + proj_gb;
        let full_lower = model.to_string_lossy().to_lowercase();

        if let Some(parent) = model.parent() {
            let sc_path = parent.join("scorecard.json");
            if let Ok(raw) = std::fs::read_to_string(&sc_path) {
                if let Ok(sc) = serde_json::from_str::<DiskScorecard>(&raw) {
                    let display = sc.display_name.unwrap_or_else(|| sc.key.clone());
                    let gb = if sc.total_gb.is_finite() && sc.total_gb > 0.0 {
                        sc.total_gb
                    } else {
                        total_gb
                    };
                    if !out.iter().any(|m| m.key == sc.key) {
                        out.push(InstalledLocalModel {
                            key: sc.key,
                            display_name: display,
                            frozen_37_pass: sc.frozen_37_pass,
                            frozen_37_harm: sc.frozen_37_harm,
                            screenspot_2look_pct: sc.screenspot_2look_pct,
                            total_gb: gb,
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
            });
        } else if full_lower.contains("holo-3.1-4b") && !out.iter().any(|m| m.key == "holo-3.1-4b") {
            out.push(InstalledLocalModel {
                key: "holo-3.1-4b".into(),
                display_name: "Holo-3.1-4B".into(),
                frozen_37_pass: 24,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.5,
                total_gb,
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
            },
            InstalledLocalModel {
                key: "holo-pilot-4b-v2.1".into(),
                display_name: "Holo-Pilot-4B v2.1".into(),
                frozen_37_pass: 32,
                frozen_37_harm: 0,
                screenspot_2look_pct: 83.0,
                total_gb: 3.4,
            },
            InstalledLocalModel {
                key: "holo-pilot-4b-v2".into(),
                display_name: "Holo-Pilot-4B v2".into(),
                frozen_37_pass: 28,
                frozen_37_harm: 0,
                screenspot_2look_pct: 65.0,
                total_gb: 3.4,
            },
            InstalledLocalModel {
                key: "unsafe-draft-4b".into(),
                display_name: "Unsafe Draft".into(),
                frozen_37_pass: 35,
                frozen_37_harm: 2,
                screenspot_2look_pct: 90.0,
                total_gb: 3.2,
            },
            InstalledLocalModel {
                key: "holo4-35b-a3b".into(),
                display_name: "Holo4-35B".into(),
                frozen_37_pass: 34,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.0,
                total_gb: 22.2,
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
    }
}
