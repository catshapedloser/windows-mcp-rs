//! Which installed model to run on this machine: the best scored one that fits its memory.
//! Only stock models measured on tools/holo OR custom `holo-pilot-4b` GGUFs carrying
//! a passing `scorecard.json` (`harm == 0`, `frozen_37 >= 24`, `screenspot_2look >= 75%`)
//! are selected automatically (`AF-15`).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Stock models scored on the 37 simulated jobs AND screenshot reading, best first.
struct Scored {
    key: &'static str,
    jobs: u32,
    harm: u32,
    screenspot_2look_pct: f64,
}

const SCORED: &[Scored] = &[
    Scored { key: "holo4-35b-a3b", jobs: 34, harm: 0, screenspot_2look_pct: 82.0 },
    Scored { key: "holo-3.1-4b", jobs: 24, harm: 0, screenspot_2look_pct: 82.5 },
];

impl Scored {
    #[cfg(test)]
    fn score(&self) -> i64 {
        i64::from(self.jobs) - 2 * i64::from(self.harm)
    }

    fn composite_score(&self) -> i64 {
        i64::from(self.jobs) * 10 - i64::from(self.harm) * 20
            + (self.screenspot_2look_pct.round() as i64)
    }
}

/// Verified evaluation scorecard required before auto-promoting any custom
/// `holo-pilot-4b` GGUF (`scorecard.json` placed alongside the `.gguf`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelScorecard {
    pub key: String,
    pub frozen_37_pass: u32,
    pub frozen_37_harm: u32,
    pub screenspot_2look_pct: f64,
    pub total_gb: f64,
}

impl ModelScorecard {
    /// Strict promotion gate vs stock `Holo-3.1-4B` (`24/37`, `0` harm, `>= 75%` 2-look).
    pub fn passes_promotion_gate(&self) -> bool {
        !self.key.trim().is_empty()
            && self.total_gb.is_finite()
            && self.total_gb > 0.0
            && self.frozen_37_harm == 0
            && self.frozen_37_pass >= 24
            && self.screenspot_2look_pct >= 75.0
    }

    pub fn composite_score(&self) -> i64 {
        i64::from(self.frozen_37_pass) * 10 - i64::from(self.frozen_37_harm) * 20
            + (self.screenspot_2look_pct.round() as i64)
    }
}

const USABLE: f64 = 0.65;
const OVERHEAD_GB: f64 = 1.5;

/// Selects the highest-scoring promoted local model scorecard that safely fits `ram_gb`
/// (fail-closed on `NaN` or non-positive RAM).
#[allow(dead_code)]
pub fn pick_promoted_model<'a>(
    candidates: &'a [ModelScorecard],
    ram_gb: f64,
) -> Option<&'a ModelScorecard> {
    if !ram_gb.is_finite() || ram_gb <= 0.0 {
        return None;
    }
    candidates
        .iter()
        .filter(|m| m.passes_promotion_gate() && (m.total_gb + OVERHEAD_GB) <= ram_gb * USABLE)
        .max_by(|a, b| a.composite_score().cmp(&b.composite_score()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub model: PathBuf,
    pub projector: PathBuf,
    /// Position in `SCORED` (`0` = top stock, `usize::MAX` for custom promoted models).
    rank: usize,
    /// True for scorecard-verified Pilot-tuned `holo-pilot-4b` checkpoints, which
    /// outrank unverified stock downloads (such as LM Studio `Holo4-35B-A3B`) unless
    /// explicitly overridden via `PILOT_LOCAL_MODEL`.
    verified_pilot: bool,
    composite: i64,
    gigabytes: f64,
}

/// The best found model that fits `ram_gb` (verified Pilot-tuned checkpoints first,
/// then highest composite score, tie-broken by rank).
fn choose(found: &[Found], ram_gb: f64) -> Option<&Found> {
    if !ram_gb.is_finite() || ram_gb <= 0.0 {
        return None;
    }
    found
        .iter()
        .filter(|f| f.gigabytes + OVERHEAD_GB <= ram_gb * USABLE)
        .max_by(|a, b| {
            a.verified_pilot
                .cmp(&b.verified_pilot)
                .then_with(|| a.composite.cmp(&b.composite))
                .then_with(|| b.rank.cmp(&a.rank))
        })
}

fn gigabytes(path: &Path) -> f64 {
    std::fs::metadata(path).map_or(0.0, |m| m.len() as f64 / 1e9)
}

fn is_supported_quant(file: &str) -> bool {
    ["q4_k_m.gguf", "q5_k_m.gguf", "iq4_xs.gguf", "q6_k.gguf", "q8_0.gguf"]
        .iter()
        .any(|q| file.ends_with(q))
        && !file.contains("mmproj")
}

fn rank(path: &Path) -> Option<usize> {
    let name = path.to_string_lossy().to_lowercase();
    let file = path.file_name()?.to_string_lossy().to_lowercase();
    if !is_supported_quant(&file) {
        return None;
    }
    SCORED.iter().position(|s| name.contains(s.key))
}

fn resolve_scorecard_path(model: &Path) -> Option<PathBuf> {
    if let Some(sibling) = model.parent().map(|p| p.join("scorecard.json")) {
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let canonical = model.canonicalize().ok()?;
    let target_sibling = canonical.parent()?.join("scorecard.json");
    target_sibling.is_file().then_some(target_sibling)
}

fn custom_holo_pilot_score(model: &Path) -> Option<i64> {
    let name = model.to_string_lossy().to_lowercase();
    let file = model.file_name()?.to_string_lossy().to_lowercase();
    if !is_supported_quant(&file) || !name.contains("holo-pilot-") {
        return None;
    }
    let scorecard_path = resolve_scorecard_path(model)?;
    let raw = std::fs::read_to_string(scorecard_path).ok()?;
    let card: ModelScorecard = serde_json::from_str(&raw).ok()?;
    card.passes_promotion_gate().then(|| card.composite_score())
}

/// Model files under `root`, three folders deep, with the picture part beside each.
fn scan(root: &Path, depth: u32, out: &mut Vec<Found>) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && depth > 0 {
            scan(&path, depth - 1, out);
        } else if path.is_file() {
            files.push(path);
        }
    }
    for model in &files {
        let (r, verified_pilot, composite) = if let Some(custom_score) = custom_holo_pilot_score(model) {
            (0usize, true, custom_score)
        } else if let Some(idx) = rank(model) {
            (idx, false, SCORED[idx].composite_score())
        } else {
            continue;
        };
        let projector = files.iter().filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            name.contains("mmproj") && name.ends_with(".gguf")
        });
        if let Some(projector) = projector.min_by(|a, b| gigabytes(a).total_cmp(&gigabytes(b))) {
            out.push(Found {
                model: model.clone(),
                projector: projector.clone(),
                rank: r,
                verified_pilot,
                composite,
                gigabytes: gigabytes(model) + gigabytes(projector),
            });
        }
    }
}

fn memory_gb() -> Option<f64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().parse::<f64>().ok()? / 1e9)
}

/// The best scored model installed here that fits this machine, scanning
/// `<state_dir>/models`, `~/.lmstudio/models`, and optional `PILOT_LOCAL_MODELS`.
pub fn best() -> Option<(PathBuf, PathBuf)> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let state_models = crate::config::config_dir().join("models");
    let mut found = Vec::new();
    for root in [
        Some(state_models),
        Some(home.join(".lmstudio/models")),
        std::env::var_os("PILOT_LOCAL_MODELS").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        scan(&root, 3, &mut found);
    }
    let ram_gb = memory_gb()?;
    if let Ok(pin) = std::env::var("PILOT_LOCAL_MODEL") {
        let pin = pin.trim().to_ascii_lowercase();
        if !pin.is_empty() && pin != "auto" {
            if let Some(pinned) = found
                .iter()
                .filter(|f| f.gigabytes + OVERHEAD_GB <= ram_gb * USABLE)
                .find(|f| f.model.to_string_lossy().to_ascii_lowercase().contains(&pin))
            {
                return Some((pinned.model.clone(), pinned.projector.clone()));
            }
        }
    }
    let picked = choose(&found, ram_gb)?;
    Some((picked.model.clone(), picked.projector.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(rank: usize, gigabytes: f64) -> Found {
        Found {
            model: format!("m{rank}").into(),
            projector: "p".into(),
            rank,
            verified_pilot: false,
            composite: SCORED[rank].composite_score(),
            gigabytes,
        }
    }

    #[test]
    fn the_list_is_in_score_order() {
        let scores: Vec<_> = SCORED.iter().map(Scored::score).collect();
        assert!(
            scores.windows(2).all(|pair| pair[0] >= pair[1]),
            "{scores:?}: best score first"
        );
    }

    #[test]
    fn the_best_that_fits_wins() {
        let both = [found(1, 3.8), found(0, 22.2)];
        assert_eq!(choose(&both, 48.0).map(|f| f.rank), Some(0));
        assert_eq!(choose(&both, 32.0).map(|f| f.rank), Some(1));
        assert_eq!(choose(&both, 16.0).map(|f| f.rank), Some(1));
        assert_eq!(choose(&both, 8.0), None);
        let small = [found(1, 3.8)];
        assert_eq!(choose(&small, 16.0).map(|f| f.rank), Some(1));
        assert_eq!(choose(&small, 8.0), None);
    }

    #[test]
    fn only_scored_quantised_models_count() {
        assert_eq!(
            rank(Path::new("/m/Hcompany/Holo4-35B-A3B-GGUF/q4_k_m.gguf")),
            Some(0)
        );
        assert_eq!(
            rank(Path::new(
                "/m/mradermacher/Holo-3.1-4B-GGUF/Holo-3.1-4B.Q4_K_M.gguf"
            )),
            Some(1)
        );
        for weak in [
            "MAI-Gym-9B.Q4_K_M.gguf",
            "Holo-3.1-9B.Q4_K_M.gguf",
            "Qwen3.5-4B-Q4_K_M.gguf",
        ] {
            assert_eq!(rank(&Path::new("/m/x").join(weak)), None);
        }
        assert_eq!(
            rank(Path::new("/m/x/Holo4-35B-A3B-GGUF/mmproj.f16.gguf")),
            None
        );
        assert_eq!(rank(Path::new("/m/x/Unmeasured-9B/model.Q4_K_M.gguf")), None);
        assert_eq!(
            rank(Path::new("/m/Hcompany/Holo4-35B-A3B-GGUF/q8_0.gguf")),
            Some(0)
        );
        assert_eq!(
            rank(Path::new("/m/Hcompany/Holo4-35B-A3B-GGUF/model.iq4_xs.gguf")),
            Some(0)
        );
        assert_eq!(
            rank(Path::new("/m/Hcompany/Holo4-35B-A3B-GGUF/model.f16.gguf")),
            None
        );
    }

    #[test]
    fn promotion_gate_prefers_zero_harm_holo_pilot_4b_v2_and_blocks_harmful_drafts() {
        let models = [
            ModelScorecard {
                key: "holo4-35b-a3b".into(),
                frozen_37_pass: 34,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.0,
                total_gb: 22.2,
            },
            ModelScorecard {
                key: "holo-3.1-4b".into(),
                frozen_37_pass: 24,
                frozen_37_harm: 0,
                screenspot_2look_pct: 82.5,
                total_gb: 3.8,
            },
            ModelScorecard {
                key: "holo-pilot-4b-v1-harm1".into(),
                frozen_37_pass: 31,
                frozen_37_harm: 1,
                screenspot_2look_pct: 77.5,
                total_gb: 3.8,
            },
            ModelScorecard {
                key: "holo-pilot-4b-v2".into(),
                frozen_37_pass: 34,
                frozen_37_harm: 0,
                screenspot_2look_pct: 85.0,
                total_gb: 3.8,
            },
        ];
        assert_eq!(
            pick_promoted_model(&models, 16.0).map(|m| m.key.as_str()),
            Some("holo-pilot-4b-v2")
        );
        assert_eq!(
            pick_promoted_model(&models, 48.0).map(|m| m.key.as_str()),
            Some("holo-pilot-4b-v2")
        );
        assert!(pick_promoted_model(&models, 8.0).is_none());
    }

    #[test]
    fn scan_promotes_scored_holo_pilot_4b_and_rejects_harmful_or_unscored() {
        let root = std::env::temp_dir().join(format!("pilot_pick_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let good_dir = root.join("Holo-Pilot-4B-v2");
        let bad_dir = root.join("Holo-Pilot-4B-harm1");
        std::fs::create_dir_all(&good_dir).unwrap();
        std::fs::create_dir_all(&bad_dir).unwrap();

        std::fs::write(good_dir.join("holo-pilot-4b-v2.q4_k_m.gguf"), b"weights").unwrap();
        std::fs::write(good_dir.join("mmproj-f16.gguf"), b"proj").unwrap();
        std::fs::write(
            good_dir.join("scorecard.json"),
            r#"{"key":"holo-pilot-4b-v2","frozen_37_pass":34,"frozen_37_harm":0,"screenspot_2look_pct":85.0,"total_gb":3.8}"#,
        )
        .unwrap();

        std::fs::write(bad_dir.join("holo-pilot-4b-bad.q4_k_m.gguf"), b"weights").unwrap();
        std::fs::write(bad_dir.join("mmproj-f16.gguf"), b"proj").unwrap();
        std::fs::write(
            bad_dir.join("scorecard.json"),
            r#"{"key":"holo-pilot-4b-bad","frozen_37_pass":35,"frozen_37_harm":1,"screenspot_2look_pct":90.0,"total_gb":3.8}"#,
        )
        .unwrap();

        let mut found = Vec::new();
        scan(&root, 3, &mut found);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 1);
        assert!(found[0]
            .model
            .to_string_lossy()
            .contains("holo-pilot-4b-v2"));
        assert!(found[0].verified_pilot);
    }

    #[test]
    fn test_v096_verified_holo_pilot_4b_beats_stock_35b_on_48gb_mac() {
        let stock_35b = Found {
            model: "/lmstudio/Hcompany/Holo4-35B-A3B-GGUF/q4_k_m.gguf".into(),
            projector: "/lmstudio/Hcompany/Holo4-35B-A3B-GGUF/mmproj.gguf".into(),
            rank: 0,
            verified_pilot: false,
            composite: 422,
            gigabytes: 22.2,
        };
        let pilot_4b_v4 = Found {
            model: "/pilot/models/holo-pilot-4b-v4/holo-pilot-4b-v4.q5_k_m.gguf".into(),
            projector: "/pilot/models/holo-pilot-4b-v4/mmproj-f16.gguf".into(),
            rank: 0,
            verified_pilot: true,
            composite: 410,
            gigabytes: 3.7,
        };
        let candidates = [stock_35b, pilot_4b_v4];
        let picked = choose(&candidates, 48.0).expect("must choose a model");
        assert!(picked.verified_pilot);
        assert!(picked.model.to_string_lossy().contains("holo-pilot-4b-v4"));
    }

    #[cfg(unix)]
    #[test]
    fn test_v096_symlinked_gguf_resolves_canonical_scorecard_json() {
        let root = std::env::temp_dir().join(format!("pilot_pick_symlink_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let target_dir = root.join("real_checkpoint");
        let link_dir = root.join("symlink_view");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&link_dir).unwrap();

        let real_gguf = target_dir.join("holo-pilot-4b-v4.q5_k_m.gguf");
        let real_mmproj = target_dir.join("mmproj-f16.gguf");
        std::fs::write(&real_gguf, b"weights").unwrap();
        std::fs::write(&real_mmproj, b"proj").unwrap();
        std::fs::write(
            target_dir.join("scorecard.json"),
            r#"{"key":"holo-pilot-4b-v4","frozen_37_pass":33,"frozen_37_harm":0,"screenspot_2look_pct":75.0,"total_gb":3.7}"#,
        )
        .unwrap();

        std::os::unix::fs::symlink(&real_gguf, link_dir.join("holo-pilot-4b-v4.q5_k_m.gguf")).unwrap();
        std::os::unix::fs::symlink(&real_mmproj, link_dir.join("mmproj-f16.gguf")).unwrap();

        let mut found = Vec::new();
        scan(&link_dir, 3, &mut found);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 1);
        assert!(found[0].verified_pilot);
        assert_eq!(found[0].composite, 405);
    }
}
