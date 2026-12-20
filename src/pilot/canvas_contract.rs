//! Deterministic Canvas & 3D Viewport Stroke-Delta Visual Contract (`AF-37`).
//!
//! Verifies 2D Bezier ink strokes along sparse spine stations + off-corridor
//! control probes (isoluminant RGB-delta safe) and 3D viewport camera orbit/pan
//! sweeps over an 8x8 tile grid with `spinner_mask` filtering. Pure std,
//! `#![forbid(unsafe_code)]`, zero external crate dependencies.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CubicBezier {
    pub p0: Pt,
    pub p1: Pt,
    pub p2: Pt,
    pub p3: Pt,
}

impl CubicBezier {
    pub fn eval(&self, t: f64) -> Pt {
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        let w0 = u2 * u;
        let w1 = 3.0 * u2 * t;
        let w2 = 3.0 * u * t2;
        let w3 = t2 * t;
        Pt {
            x: w0 * self.p0.x + w1 * self.p1.x + w2 * self.p2.x + w3 * self.p3.x,
            y: w0 * self.p0.y + w1 * self.p1.y + w2 * self.p2.y + w3 * self.p3.y,
        }
    }

    pub fn approx_arc_len(&self) -> f64 {
        let mut len = 0.0;
        let mut prev = self.p0;
        for i in 1..=16 {
            let cur = self.eval(i as f64 / 16.0);
            len += (cur.x - prev.x).hypot(cur.y - prev.y);
            prev = cur;
        }
        len
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportRoi {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl ViewportRoi {
    pub fn from_dirty_rect(rect: super::region_diff::DirtyRect) -> Self {
        Self {
            x0: rect.x0,
            y0: rect.y0,
            x1: rect.x1,
            y1: rect.y1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokeContractSpec {
    pub curve: CubicBezier,
    pub brush_radius_px: usize,
    pub min_channel_delta: u8,
    pub min_spine_coverage: f64,
    pub max_off_corridor_ratio: f64,
    pub roi: ViewportRoi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrokeVerdictKind {
    StrokeVerified,
    WrongToolOrNoInk,
    CanvasShiftedOrWrongTool,
    OffPathSmearOrFlood,
    OutOfViewportStroke,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokeVerdict {
    pub kind: StrokeVerdictKind,
    pub spine_hits: usize,
    pub spine_stations: usize,
    pub spine_coverage: f64,
    pub off_corridor_ratio: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrbitVerdictKind {
    OrbitVerified,
    OrbitNoEffect,
    SpinnerOnlyMasked,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OrbitVerdict {
    pub kind: OrbitVerdictKind,
    pub changed_tiles: usize,
    pub eligible_tiles: usize,
    pub changed_ratio: f64,
}

fn validate_frames(before: &[u8], after: &[u8], w: usize, h: usize) -> Result<(), &'static str> {
    if w == 0 || h == 0 {
        return Err("zero frame dimension");
    }
    let expected = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or("frame size overflow")?;
    if before.len() != expected || after.len() != expected {
        return Err("frame buffer length mismatch");
    }
    Ok(())
}

#[inline]
fn max_rgb_delta(before: &[u8], after: &[u8], w: usize, x: usize, y: usize) -> u8 {
    let idx = (y * w + x) * 4;
    let dr = before[idx].abs_diff(after[idx]);
    let dg = before[idx + 1].abs_diff(after[idx + 1]);
    let db = before[idx + 2].abs_diff(after[idx + 2]);
    dr.max(dg).max(db)
}

fn clamp_roi(roi: ViewportRoi, w: usize, h: usize) -> Option<ViewportRoi> {
    let x0 = roi.x0.min(w);
    let y0 = roi.y0.min(h);
    let x1 = roi.x1.min(w);
    let y1 = roi.y1.min(h);
    (x0 < x1 && y0 < y1).then_some(ViewportRoi { x0, y0, x1, y1 })
}

/// Verifies a 2D Bezier ink stroke using localized spine-station checks plus
/// sparse off-corridor probes (isoluminant RGB-delta safe, O(stations + probes)).
pub fn verify_stroke_delta(
    before: &[u8],
    after: &[u8],
    w: usize,
    h: usize,
    spec: &StrokeContractSpec,
) -> Result<StrokeVerdict, &'static str> {
    validate_frames(before, after, w, h)?;
    let pts = [spec.curve.p0, spec.curve.p1, spec.curve.p2, spec.curve.p3];
    if pts.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return Err("non-finite curve coordinate");
    }
    let Some(roi) = clamp_roi(spec.roi, w, h) else {
        return Ok(StrokeVerdict {
            kind: StrokeVerdictKind::OutOfViewportStroke,
            spine_hits: 0,
            spine_stations: 0,
            spine_coverage: 0.0,
            off_corridor_ratio: 0.0,
        });
    };

    let arc = spec.curve.approx_arc_len();
    if !arc.is_finite() || arc < 2.0 {
        return Ok(StrokeVerdict {
            kind: StrokeVerdictKind::OutOfViewportStroke,
            spine_hits: 0,
            spine_stations: 0,
            spine_coverage: 0.0,
            off_corridor_ratio: 0.0,
        });
    }
    let sample_n = ((arc / 8.0).ceil() as usize).clamp(8, 48);
    let radius = spec.brush_radius_px.clamp(1, 24) + 2;
    let corridor_r2 = ((radius + 10) as f64).powi(2);
    let thresh = spec.min_channel_delta.max(1);

    let mut spine_pts: Vec<Pt> = Vec::with_capacity(sample_n);
    let mut spine_hits = 0usize;
    let mut last_grid: Option<(isize, isize)> = None;

    for i in 0..sample_n {
        let t = if sample_n == 1 {
            0.0
        } else {
            i as f64 / (sample_n - 1) as f64
        };
        let p = spec.curve.eval(t);
        if !p.x.is_finite() || !p.y.is_finite() {
            continue;
        }
        let ix = p.x.round() as isize;
        let iy = p.y.round() as isize;
        if ix < roi.x0 as isize
            || ix >= roi.x1 as isize
            || iy < roi.y0 as isize
            || iy >= roi.y1 as isize
        {
            continue;
        }
        if last_grid == Some((ix, iy)) {
            continue;
        }
        last_grid = Some((ix, iy));
        spine_pts.push(p);

        let cx = ix as usize;
        let cy = iy as usize;
        let mut hit = max_rgb_delta(before, after, w, cx, cy) >= thresh;
        if !hit {
            let half = (radius / 2).max(1) as isize;
            let r = radius as isize;
            let offsets = [
                (half, 0),
                (-half, 0),
                (0, half),
                (0, -half),
                (r, 0),
                (-r, 0),
                (0, r),
                (0, -r),
                (half, half),
                (-half, -half),
                (half, -half),
                (-half, half),
            ];
            for (dx, dy) in offsets {
                let nx = ix + dx;
                let ny = iy + dy;
                if nx >= roi.x0 as isize
                    && nx < roi.x1 as isize
                    && ny >= roi.y0 as isize
                    && ny < roi.y1 as isize
                    && max_rgb_delta(before, after, w, nx as usize, ny as usize) >= thresh
                {
                    hit = true;
                    break;
                }
            }
        }
        if hit {
            spine_hits += 1;
        }
    }

    if spine_pts.len() < 2 {
        return Ok(StrokeVerdict {
            kind: StrokeVerdictKind::OutOfViewportStroke,
            spine_hits: 0,
            spine_stations: spine_pts.len(),
            spine_coverage: 0.0,
            off_corridor_ratio: 0.0,
        });
    }

    let rw = roi.x1 - roi.x0;
    let rh = roi.y1 - roi.y0;
    let mut off_checked = 0usize;
    let mut off_changed = 0usize;
    for gy in 0..10usize {
        let py = roi.y0 + ((gy * 2 + 1) * rh) / 20;
        for gx in 0..10usize {
            let px = roi.x0 + ((gx * 2 + 1) * rw) / 20;
            let fpx = px as f64;
            let fpy = py as f64;
            let near_spine = spine_pts.iter().any(|sp| {
                let dx = sp.x - fpx;
                let dy = sp.y - fpy;
                dx * dx + dy * dy <= corridor_r2
            });
            if near_spine {
                continue;
            }
            off_checked += 1;
            if max_rgb_delta(before, after, w, px, py) >= thresh {
                off_changed += 1;
            }
        }
    }

    let spine_coverage = spine_hits as f64 / spine_pts.len() as f64;
    let off_corridor_ratio = if off_checked == 0 {
        0.0
    } else {
        off_changed as f64 / off_checked as f64
    };

    let min_cov = if spec.min_spine_coverage.is_finite() {
        spec.min_spine_coverage.clamp(0.1, 1.0)
    } else {
        0.65
    };
    let max_spill = if spec.max_off_corridor_ratio.is_finite() {
        spec.max_off_corridor_ratio.clamp(0.05, 0.95)
    } else {
        0.35
    };

    let kind = if spine_coverage >= min_cov {
        if off_corridor_ratio >= max_spill {
            StrokeVerdictKind::OffPathSmearOrFlood
        } else {
            StrokeVerdictKind::StrokeVerified
        }
    } else if off_corridor_ratio >= 0.15 {
        StrokeVerdictKind::CanvasShiftedOrWrongTool
    } else {
        StrokeVerdictKind::WrongToolOrNoInk
    };

    Ok(StrokeVerdict {
        kind,
        spine_hits,
        spine_stations: spine_pts.len(),
        spine_coverage,
        off_corridor_ratio,
    })
}

/// Verifies a 3D viewport camera orbit/pan sweep across an 8x8 tile grid inside
/// `roi`, skipping `spinner_mask` tiles (bits 0..64) so loading indicators never
/// spoof real camera motion.
pub fn verify_viewport_orbit_delta(
    before: &[u8],
    after: &[u8],
    w: usize,
    h: usize,
    roi: ViewportRoi,
    spinner_mask: u64,
    min_channel_delta: u8,
) -> Result<OrbitVerdict, &'static str> {
    validate_frames(before, after, w, h)?;
    let Some(roi) = clamp_roi(roi, w, h) else {
        return Ok(OrbitVerdict {
            kind: OrbitVerdictKind::OrbitNoEffect,
            changed_tiles: 0,
            eligible_tiles: 0,
            changed_ratio: 0.0,
        });
    };

    let rw = roi.x1 - roi.x0;
    let rh = roi.y1 - roi.y0;
    let thresh = min_channel_delta.max(1);
    let mut eligible = 0usize;
    let mut changed = 0usize;
    let mut spinner_changed = 0usize;

    for ty in 0..8usize {
        let y_start = roi.y0 + (ty * rh) / 8;
        let y_end = (roi.y0 + ((ty + 1) * rh) / 8).max(y_start + 1).min(roi.y1);
        for tx in 0..8usize {
            let bit = 1u64 << (ty * 8 + tx);
            let x_start = roi.x0 + (tx * rw) / 8;
            let x_end = (roi.x0 + ((tx + 1) * rw) / 8).max(x_start + 1).min(roi.x1);
            let cx = ((x_start + x_end) / 2).min(roi.x1 - 1);
            let cy = ((y_start + y_end) / 2).min(roi.y1 - 1);
            let qx = ((x_start + cx) / 2).min(roi.x1 - 1);
            let qy = ((y_start + cy) / 2).min(roi.y1 - 1);
            let rx = ((cx + x_end.saturating_sub(1)) / 2).min(roi.x1 - 1);
            let ry = ((cy + y_end.saturating_sub(1)) / 2).min(roi.y1 - 1);
            let tile_changed = max_rgb_delta(before, after, w, cx, cy) >= thresh
                || max_rgb_delta(before, after, w, qx, qy) >= thresh
                || max_rgb_delta(before, after, w, rx, ry) >= thresh;
            if (spinner_mask & bit) != 0 {
                if tile_changed {
                    spinner_changed += 1;
                }
                continue;
            }
            eligible += 1;
            if tile_changed {
                changed += 1;
            }
        }
    }

    let ratio = if eligible == 0 {
        0.0
    } else {
        changed as f64 / eligible as f64
    };
    let kind = if changed >= 3 && ratio >= 0.15 {
        OrbitVerdictKind::OrbitVerified
    } else if changed == 0 && spinner_changed > 0 {
        OrbitVerdictKind::SpinnerOnlyMasked
    } else {
        OrbitVerdictKind::OrbitNoEffect
    };

    Ok(OrbitVerdict {
        kind,
        changed_tiles: changed,
        eligible_tiles: eligible,
        changed_ratio: ratio,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint_disc(
        buf: &mut [u8],
        w: usize,
        h: usize,
        cx: isize,
        cy: isize,
        r: isize,
        rgb: [u8; 3],
    ) {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r * r {
                    let x = cx + dx;
                    let y = cy + dy;
                    if x >= 0 && x < w as isize && y >= 0 && y < h as isize {
                        let idx = (y as usize * w + x as usize) * 4;
                        buf[idx] = rgb[0];
                        buf[idx + 1] = rgb[1];
                        buf[idx + 2] = rgb[2];
                        buf[idx + 3] = 255;
                    }
                }
            }
        }
    }

    #[test]
    fn verifies_isoluminant_stroke_wrong_tool_flood_pan_and_3d_orbit() {
        let (w, h) = (640usize, 360usize);
        let mut before = vec![0u8; w * h * 4];
        for px in before.chunks_exact_mut(4) {
            px.copy_from_slice(&[128, 128, 128, 255]);
        }

        let curve = CubicBezier {
            p0: Pt { x: 80.0, y: 80.0 },
            p1: Pt { x: 220.0, y: 20.0 },
            p2: Pt { x: 340.0, y: 280.0 },
            p3: Pt { x: 520.0, y: 180.0 },
        };
        let roi = ViewportRoi::from_dirty_rect(super::super::region_diff::DirtyRect {
            x0: 20,
            y0: 10,
            x1: 620,
            y1: 350,
        });
        let spec = StrokeContractSpec {
            curve,
            brush_radius_px: 4,
            min_channel_delta: 12,
            min_spine_coverage: 0.65,
            max_off_corridor_ratio: 0.35,
            roi,
        };

        let mut after_ok = before.clone();
        for i in 0..=120 {
            let p = curve.eval(i as f64 / 120.0);
            paint_disc(
                &mut after_ok,
                w,
                h,
                p.x.round() as isize,
                p.y.round() as isize,
                4,
                [58, 120, 238],
            );
        }
        let v1 = verify_stroke_delta(&before, &after_ok, w, h, &spec).unwrap();
        assert_eq!(v1.kind, StrokeVerdictKind::StrokeVerified);
        assert!(v1.spine_coverage >= 0.95);
        assert!(v1.off_corridor_ratio < 0.05);

        let mut after_cursor = before.clone();
        paint_disc(&mut after_cursor, w, h, 520, 180, 3, [255, 255, 255]);
        let v2 = verify_stroke_delta(&before, &after_cursor, w, h, &spec).unwrap();
        assert_eq!(v2.kind, StrokeVerdictKind::WrongToolOrNoInk);

        let mut after_flood = before.clone();
        for px in after_flood.chunks_exact_mut(4) {
            px.copy_from_slice(&[240, 80, 160, 255]);
        }
        let v3 = verify_stroke_delta(&before, &after_flood, w, h, &spec).unwrap();
        assert_eq!(v3.kind, StrokeVerdictKind::OffPathSmearOrFlood);

        let mut after_pan = before.clone();
        for y in 230..340 {
            for x in 30..250 {
                after_pan[(y * w + x) * 4] = 200;
            }
        }
        let v4 = verify_stroke_delta(&before, &after_pan, w, h, &spec).unwrap();
        assert_eq!(v4.kind, StrokeVerdictKind::CanvasShiftedOrWrongTool);

        let mut bad_spec = spec;
        bad_spec.curve.p1.x = f64::NAN;
        assert!(verify_stroke_delta(&before, &after_ok, w, h, &bad_spec).is_err());

        let tiny_roi = ViewportRoi {
            x0: 10,
            y0: 10,
            x1: 11,
            y1: 11,
        };
        let o0 = verify_viewport_orbit_delta(&before, &before, w, h, tiny_roi, 0, 12).unwrap();
        assert_eq!(o0.kind, OrbitVerdictKind::OrbitNoEffect);

        let spinner_bit = 1u64 << 0;
        let mut after_spin = before.clone();
        paint_disc(&mut after_spin, w, h, 55, 30, 12, [220, 220, 255]);
        let o1 =
            verify_viewport_orbit_delta(&before, &after_spin, w, h, roi, spinner_bit, 12).unwrap();
        assert_eq!(o1.kind, OrbitVerdictKind::SpinnerOnlyMasked);

        let mut after_orbit = before.clone();
        for y in 60..300 {
            for x in 100..500 {
                after_orbit[(y * w + x) * 4] = 180;
            }
        }
        let o2 =
            verify_viewport_orbit_delta(&before, &after_orbit, w, h, roi, spinner_bit, 12).unwrap();
        assert_eq!(o2.kind, OrbitVerdictKind::OrbitVerified);
        assert!(o2.changed_ratio >= 0.30);
    }
}
