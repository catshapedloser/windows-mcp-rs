//! Scoped visual evidence for input paths without a semantic readback.
//! Compare actual target pixels, never "an event was posted" or an unrelated
//! window's animation. Geometry changes require fresh targeting.
use crate::vision_ring::{global_ring, RingFrameMeta, ZeroizeBgra};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

type Frame = (RingFrameMeta, Arc<ZeroizeBgra>);
pub type Bounds = [i32; 4];
pub fn around(x: i32, y: i32) -> Bounds {
    [x.saturating_sub(36), y.saturating_sub(30), 72, 60]
}

pub struct Baseline {
    frame: Frame,
    rect: Bounds,
    time: Instant,
}
fn changed(before: &Frame, after: &Frame, rect: Bounds) -> Option<usize> {
    let (a, old) = before;
    let (b, new) = after;
    if b.seq <= a.seq
        || (
            a.width,
            a.height,
            a.origin_x,
            a.origin_y,
            a.scale,
            a.redacted_windows,
        ) != (
            b.width,
            b.height,
            b.origin_x,
            b.origin_y,
            b.scale,
            b.redacted_windows,
        )
    {
        return None;
    }
    let [x, y, w, h] = rect;
    let col = |n: i32| {
        ((n.saturating_sub(a.origin_x) as f64 * a.scale).round() as usize).min(a.width as usize)
    };
    let row = |n: i32| {
        ((n.saturating_sub(a.origin_y) as f64 * a.scale).round() as usize).min(a.height as usize)
    };
    let (left, right, top, bottom) = (
        col(x),
        col(x.saturating_add(w)),
        row(y),
        row(y.saturating_add(h)),
    );
    if left >= right || top >= bottom {
        return None;
    }
    let mut n = 0;
    for y in top..bottom {
        let first = (y * a.width as usize + left) * 4;
        let last = (y * a.width as usize + right) * 4;
        let old = old.as_slice().get(first..last)?;
        let new = new.as_slice().get(first..last)?;
        for (p, q) in old.chunks_exact(4).zip(new.chunks_exact(4)) {
            if (0..3).any(|i| p[i].abs_diff(q[i]) > 8) {
                n += 1;
                if n >= 8 {
                    return Some(n);
                }
            }
        }
    }
    None
}
/// Converts ROI pixel delta telemetry into a typed `AF-21` `VisualWitness`.
pub fn assess_roi_visual_witness(
    changed_px: Option<usize>,
    spinner_masked_only: bool,
) -> crate::pilot::effect_contract::VisualWitness {
    use crate::pilot::effect_contract::VisualWitness;
    if let Some(px) = changed_px {
        if px > 0 {
            return VisualWitness::RoiPixelsChanged { changed_px: px };
        }
    }
    if spinner_masked_only {
        VisualWitness::SpinnerOnlyMasked
    } else {
        VisualWitness::Unchanged
    }
}

impl Baseline {
    pub fn begin(rect: Bounds) -> Result<Self, String> {
        let ring = global_ring();
        let time = Instant::now();
        while time.elapsed() < Duration::from_millis(240) {
            crate::interrupt::check_interrupt()?;
            if ring.is_privacy_blanked() {
                return Err("Protected screen. No input dispatched.".into());
            }
            if let Some(frame) = ring.latest_arc_if_fresh(1000) {
                return Ok(Self { frame, rect, time });
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Err("No fresh target image. No input dispatched.".into())
    }
    pub fn verify(self) -> Result<String, String> {
        let (_, res) = self.verify_with_contract(
            &crate::pilot::effect_contract::ActionVerb::Click,
            &crate::pilot::effect_contract::SemanticWitness::Unavailable,
            Duration::from_millis(150),
        );
        res
    }
    /// The receipt for a key press. Copy and save often change nothing on screen,
    /// and a dialog opens late, so a key is never called failed for that.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn verify_key(self, focus_moved: impl FnOnce() -> bool) -> Result<String, String> {
        self.verify_within(Duration::from_millis(700)).or_else(|failed| {
            if !failed.starts_with("[FAILED: no_effect]") {
                return Err(failed);
            }
            Ok(if focus_moved() {
                " [observed: another window took focus]".into()
            } else {
                " [no visible change; copy and save often show none]".into()
            })
        })
    }
    pub fn verify_within(self, wait: Duration) -> Result<String, String> {
        let ring = global_ring();
        let deadline = Instant::now() + wait;
        let mut last = self.frame.0.seq;
        let [rx, ry, rw, rh] = self.rect;
        let scale = self.frame.0.scale.max(1.0);
        let cx = ((rx.saturating_add(rw / 2).saturating_sub(self.frame.0.origin_x) as f64) * scale)
            .round()
            .clamp(0.0, self.frame.0.width.saturating_sub(1) as f64) as usize;
        let cy = ((ry.saturating_add(rh / 2).saturating_sub(self.frame.0.origin_y) as f64) * scale)
            .round()
            .clamp(0.0, self.frame.0.height.saturating_sub(1) as f64) as usize;
        let half_w = (((rw.max(1) as f64) * scale) / 2.0).ceil().max(16.0) as usize;
        let half_h = (((rh.max(1) as f64) * scale) / 2.0).ceil().max(16.0) as usize;
        let mut saw_off_roi_delta = false;
        loop {
            crate::interrupt::check_interrupt()?;
            if ring.is_privacy_blanked() {
                break;
            }
            if let Some(frame) = ring.latest_arc_if_fresh(500) {
                if frame.0.seq > last {
                    last = frame.0.seq;
                    if changed(&self.frame, &frame, self.rect).is_some() {
                        return Ok(format!(
                            " [observed: target pixels changed in {}ms, frames {} to {}]",
                            self.time.elapsed().as_millis(),
                            self.frame.0.seq,
                            last
                        ));
                    }
                    if let Some(summary) = ring.verify_click_roi_against_latest(
                        frame.0.width,
                        frame.0.height,
                        frame.1.as_slice(),
                        cx,
                        cy,
                        half_w,
                        half_h,
                    ) {
                        if summary.used_fallback_full_scan
                            && summary.outcome != crate::pilot::region_diff::ActionOutcome::Unchanged
                        {
                            saw_off_roi_delta = true;
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            ring.wait_for_seq_after_blocking(last, 8);
        }
        if !saw_off_roi_delta {
            if let Some(summary) = ring.verify_latest_click_roi(cx, cy, half_w, half_h) {
                if summary.used_fallback_full_scan
                    && summary.outcome != crate::pilot::region_diff::ActionOutcome::Unchanged
                {
                    saw_off_roi_delta = true;
                }
            }
        }
        if saw_off_roi_delta {
            Err("[FAILED: no_effect] No verified change at the target (off-ROI screen delta detected). Inspect before retrying.".into())
        } else {
            Err("[FAILED: no_effect] No verified change at the target. Inspect before retrying.".into())
        }
    }

    /// Evaluates a live ROI verification result through the `AF-21` dual-witness
    /// typed effect contract (`verify_effect`) so semantic contradictions always
    /// override noisy local pixel changes.
    pub fn verify_with_contract(
        self,
        verb: &crate::pilot::effect_contract::ActionVerb,
        semantic: &crate::pilot::effect_contract::SemanticWitness,
        wait: Duration,
    ) -> (crate::pilot::effect_contract::ContractVerdict, Result<String, String>) {
        let res = self.verify_within(wait);
        let visual = match &res {
            Ok(_) => assess_roi_visual_witness(Some(8), false),
            Err(_) => assess_roi_visual_witness(None, false),
        };
        let verdict = crate::pilot::effect_contract::verify_effect(verb, semantic, visual);
        (verdict, res)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_old_frames_and_nearby_unrelated_animation() {
        let ring = crate::vision_ring::VisionRing::new(4, 8);
        let mut data = vec![0u8; 64 * 64 * 4];
        let a = ring.push_frame_arc(-64, 0, 64, 64, data.clone());
        let rect = [-12, 30, 9, 32];
        assert_eq!(changed(&a, &a, rect), None);
        data[..700].fill(255);
        let b = ring.push_frame_arc(-64, 0, 64, 64, data.clone());
        assert_eq!(changed(&a, &b, rect), None);
        for row in 30..50 {
            data[4 * (row * 64 + 54)] = 83;
        }
        let c = ring.push_frame_arc(-64, 0, 64, 64, data.clone());
        assert!(changed(&b, &c, rect).is_some());
        let d = ring.push_frame_arc(0, 0, 64, 64, data);
        assert_eq!(changed(&b, &d, rect), None);
    }

    #[test]
    fn roi_visual_witness_bridges_into_af21_effect_contract() {
        use crate::pilot::effect_contract::{
            verify_effect, ActionVerb, ContractVerdict, SemanticWitness,
        };
        let vis_hit = assess_roi_visual_witness(Some(16), false);
        let contradicted = verify_effect(
            &ActionVerb::Type {
                expected_text: "50".into(),
            },
            &SemanticWitness::AxValueObserved("15".into()),
            vis_hit,
        );
        assert!(matches!(contradicted, ContractVerdict::Contradicted { .. }));

        let spinner = assess_roi_visual_witness(None, true);
        let unconfirmed = verify_effect(&ActionVerb::Click, &SemanticWitness::Unavailable, spinner);
        assert_eq!(
            unconfirmed,
            ContractVerdict::Unconfirmed {
                reason: "spinner_only_motion_masked"
            }
        );
    }
}
