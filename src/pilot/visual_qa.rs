//! 3D / Game-Dev Multi-Angle Viewport Orbit Planner & `<= 5.0 ms` Frame-Budget /
//! `dt`-Invariance Telemetry Verifier (`AF-13`, Roadmap Gauntlets #1 & #3).
//!
//! Pure-std deterministic orbit sweep generator (Blender MMB, Roblox Studio RMB,
//! Unity Alt+LMB) and quantitative frame-budget gate blocking Assessor approval
//! on frozen single-angle cameras (`angles < 6`), `p95 > 5.0 ms`, `> 16.67 ms`
//! hitches, or `dt`-invariance drift `> 2%`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrbitAppProfile {
    Blender,
    RobloxStudio,
    UnityEditor,
}

impl OrbitAppProfile {
    pub fn from_app_name(app: &str) -> Option<Self> {
        let low = app.to_ascii_lowercase();
        if low.contains("blender") {
            Some(Self::Blender)
        } else if low.contains("roblox") {
            Some(Self::RobloxStudio)
        } else if low.contains("unity") {
            Some(Self::UnityEditor)
        } else {
            None
        }
    }

    pub const fn drag_chord(self) -> &'static str {
        match self {
            Self::Blender => "middle_drag",
            Self::RobloxStudio => "right_drag",
            Self::UnityEditor => "alt_left_drag",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraPose {
    pub label: String,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub drag_dx: i32,
    pub drag_dy: i32,
}

/// Generates a 7-pose multi-angle 360-degree sweep covering 4 cardinal yaws,
/// overhead pitch-up (ceilings/skylines), pitch-down (grounding/floors), and
/// character 3/4 + side profile checks.
pub fn build_multi_angle_sweep(
    viewport_w: i32,
    viewport_h: i32,
    px_per_90deg: i32,
) -> Vec<CameraPose> {
    let step_x = px_per_90deg.clamp(60, (viewport_w / 2).max(60));
    let step_y = (px_per_90deg / 2).clamp(40, (viewport_h / 3).max(40));
    vec![
        CameraPose { label: "front_0".into(), yaw_deg: 0.0, pitch_deg: 0.0, drag_dx: 0, drag_dy: 0 },
        CameraPose { label: "three_quarter_45".into(), yaw_deg: 45.0, pitch_deg: 10.0, drag_dx: step_x / 2, drag_dy: -step_y / 4 },
        CameraPose { label: "right_90".into(), yaw_deg: 90.0, pitch_deg: 0.0, drag_dx: step_x / 2, drag_dy: step_y / 4 },
        CameraPose { label: "back_180".into(), yaw_deg: 180.0, pitch_deg: 0.0, drag_dx: step_x, drag_dy: 0 },
        CameraPose { label: "left_270".into(), yaw_deg: 270.0, pitch_deg: 0.0, drag_dx: step_x, drag_dy: 0 },
        CameraPose { label: "pitch_up_ceiling".into(), yaw_deg: 0.0, pitch_deg: 45.0, drag_dx: step_x, drag_dy: step_y },
        CameraPose { label: "pitch_down_ground".into(), yaw_deg: 0.0, pitch_deg: -45.0, drag_dx: 0, drag_dy: -2 * step_y },
    ]
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct BudgetConfig {
    pub max_p95_ms: f64,
    pub max_hitches_gt_16ms: usize,
    pub max_dt_drift_pct: f64,
    pub min_required_angles: usize,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_p95_ms: 5.0,
            max_hitches_gt_16ms: 0,
            max_dt_drift_pct: 2.0,
            min_required_angles: 6,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameBudgetReport {
    pub sample_count: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub hitches_gt_16ms: usize,
    pub dt_drift_pct: f64,
    pub angles_verified: usize,
    pub passed: bool,
    pub failures: Vec<String>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Grades frame-time telemetry (ms), `dt`-invariance across two tick rates (e.g.
/// 60 Hz vs 240 Hz), and verified camera angles against strict quality budgets.
pub fn assess_frame_budget(
    frame_times_ms: &[f64],
    result_at_60hz: f64,
    result_at_240hz: f64,
    angles_verified: usize,
    cfg: BudgetConfig,
) -> FrameBudgetReport {
    let mut failures = Vec::new();
    let mut sorted: Vec<f64> = frame_times_ms
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    sorted.sort_by(|a, b| a.total_cmp(b));

    if sorted.is_empty() {
        failures.push("no valid frame-time samples recorded".into());
    }
    let p50_ms = percentile(&sorted, 0.50);
    let p95_ms = percentile(&sorted, 0.95);
    let p99_ms = percentile(&sorted, 0.99);
    let hitches_gt_16ms = sorted.iter().filter(|&&ms| ms > 16.667).count();

    let denom = result_at_60hz.abs().max(result_at_240hz.abs()).max(1e-9);
    let dt_drift_pct = if !result_at_60hz.is_finite() || !result_at_240hz.is_finite() {
        100.0
    } else {
        100.0 * (result_at_60hz - result_at_240hz).abs() / denom
    };

    if p95_ms > cfg.max_p95_ms {
        failures.push(format!(
            "p95 frame time {:.2} ms exceeds {:.2} ms budget",
            p95_ms, cfg.max_p95_ms
        ));
    }
    if hitches_gt_16ms > cfg.max_hitches_gt_16ms {
        failures.push(format!(
            "{} hitch(es) > 16.67 ms (max allowed {})",
            hitches_gt_16ms, cfg.max_hitches_gt_16ms
        ));
    }
    if dt_drift_pct > cfg.max_dt_drift_pct {
        failures.push(format!(
            "dt-invariance drift {:.2}% exceeds {:.2}% cap",
            dt_drift_pct, cfg.max_dt_drift_pct
        ));
    }
    if angles_verified < cfg.min_required_angles {
        failures.push(format!(
            "only {} camera angles verified (need >= {})",
            angles_verified, cfg.min_required_angles
        ));
    }

    FrameBudgetReport {
        sample_count: sorted.len(),
        p50_ms,
        p95_ms,
        p99_ms,
        hitches_gt_16ms,
        dt_drift_pct,
        angles_verified,
        passed: failures.is_empty(),
        failures,
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct FrameTelemetryInput {
    #[serde(default)]
    pub app: Option<String>,
    pub frame_times_ms: Vec<f64>,
    #[serde(default)]
    pub result_at_60hz: f64,
    #[serde(default)]
    pub result_at_240hz: f64,
    #[serde(default)]
    pub angles_verified: usize,
    #[serde(default)]
    pub max_p95_ms: Option<f64>,
    #[serde(default)]
    pub max_hitches_gt_16ms: Option<usize>,
    #[serde(default)]
    pub max_dt_drift_pct: Option<f64>,
    #[serde(default)]
    pub min_required_angles: Option<usize>,
}

/// Parses a JSON frame-budget telemetry bundle and grades it against `BudgetConfig`.
pub fn audit_frame_budget_json(raw: &str) -> Result<FrameBudgetReport, String> {
    let input: FrameTelemetryInput =
        serde_json::from_str(raw).map_err(|e| format!("invalid frame telemetry JSON: {e}"))?;
    let mut cfg = BudgetConfig::default();
    if let Some(v) = input.max_p95_ms {
        cfg.max_p95_ms = v;
    }
    if let Some(v) = input.max_hitches_gt_16ms {
        cfg.max_hitches_gt_16ms = v;
    }
    if let Some(v) = input.max_dt_drift_pct {
        cfg.max_dt_drift_pct = v;
    }
    if let Some(v) = input.min_required_angles {
        cfg.min_required_angles = v;
    }
    let mut report = assess_frame_budget(
        &input.frame_times_ms,
        input.result_at_60hz,
        input.result_at_240hz,
        input.angles_verified,
        cfg,
    );
    if report.angles_verified < cfg.min_required_angles {
        let sweep = build_multi_angle_sweep(1280, 720, 240);
        let chord = input
            .app
            .as_deref()
            .and_then(OrbitAppProfile::from_app_name)
            .map(OrbitAppProfile::drag_chord)
            .unwrap_or("orbit_drag");
        if let Some(last) = report.failures.last_mut() {
            last.push_str(&format!(
                "; recommended {}-pose {} sweep ({})",
                sweep.len(),
                chord,
                sweep
                    .iter()
                    .map(|p| format!("{}({:.0},{:.0})", p.label, p.yaw_deg, p.pitch_deg))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_covers_360_cardinals_overhead_ground_and_character_profile() {
        let sweep = build_multi_angle_sweep(1280, 720, 240);
        assert_eq!(sweep.len(), 7);
        assert_eq!(OrbitAppProfile::Blender.drag_chord(), "middle_drag");
        assert_eq!(OrbitAppProfile::RobloxStudio.drag_chord(), "right_drag");
        assert_eq!(OrbitAppProfile::UnityEditor.drag_chord(), "alt_left_drag");
        assert!(sweep.iter().any(|p| p.yaw_deg == 0.0));
        assert!(sweep.iter().any(|p| p.yaw_deg == 45.0));
        assert!(sweep.iter().any(|p| p.yaw_deg == 90.0));
        assert!(sweep.iter().any(|p| p.yaw_deg == 180.0));
        assert!(sweep.iter().any(|p| p.yaw_deg == 270.0));
        assert!(sweep.iter().any(|p| p.pitch_deg > 30.0));
        assert!(sweep.iter().any(|p| p.pitch_deg < -30.0));
    }

    #[test]
    fn budget_assessor_passes_healthy_200fps_sweep_and_blocks_hitches_or_dt_drift() {
        let mut healthy = vec![2.4, 2.6, 2.8, 3.1, 3.3, 3.5, 3.7, 3.9, 4.1, 4.4];
        for _ in 0..90 {
            healthy.push(3.2);
        }
        let ok = assess_frame_budget(&healthy, 120.0, 120.8, 7, BudgetConfig::default());
        assert!(ok.passed, "expected pass, got {:?}", ok.failures);
        assert!(ok.p95_ms <= 5.0 && ok.hitches_gt_16ms == 0);

        let mut regressed = healthy.clone();
        regressed.push(24.5);
        let bad = assess_frame_budget(&regressed, 100.0, 114.0, 1, BudgetConfig::default());
        assert!(!bad.passed);
        assert_eq!(bad.hitches_gt_16ms, 1);
        assert!(bad.failures.iter().any(|f| f.contains("hitch")));
        assert!(bad.failures.iter().any(|f| f.contains("dt-invariance")));
        assert!(bad.failures.iter().any(|f| f.contains("camera angles")));
    }

    #[test]
    fn audit_frame_budget_json_parses_and_enforces_gates() {
        let good = r#"{"frame_times_ms":[2.1,2.5,3.0,3.4,3.8,4.1],"result_at_60hz":100.0,"result_at_240hz":100.5,"angles_verified":7}"#;
        let rep_ok = audit_frame_budget_json(good).unwrap();
        assert!(rep_ok.passed);

        let bad = r#"{"frame_times_ms":[2.1,22.0,3.0],"result_at_60hz":100.0,"result_at_240hz":125.0,"angles_verified":1}"#;
        let rep_bad = audit_frame_budget_json(bad).unwrap();
        assert!(!rep_bad.passed);
        assert_eq!(rep_bad.failures.len(), 4);
    }
}
