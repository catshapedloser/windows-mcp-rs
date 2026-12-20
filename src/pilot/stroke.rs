//! Continuous Cubic Bezier & Tablet-Pressure Fine-Motor Stroke Engine (`AF-06`).
//!
//! Plans 120 Hz sub-pixel stylus trajectories with arc-length lookup,
//! minimum-jerk velocity modulation, continuous pressure/tilt curves (for macOS
//! CoreGraphics `kCGMouseEventPressure` + `kCGTabletEventPointPressure`),
//! SVG `M/L/Q/C/Z` parsing, multi-stroke batches, and tight post-stroke ROI
//! bounding boxes. Zero new MCP tool names: wired directly into `Move`.

#![forbid(unsafe_code)]

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    pub fn dist(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Line(Pt, Pt),
    Cubic(Pt, Pt, Pt, Pt),
}

impl Segment {
    pub fn eval(self, t: f64) -> Pt {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Line(a, b) => a.lerp(b, t),
            Self::Cubic(p0, p1, p2, p3) => {
                let u = 1.0 - t;
                let u2 = u * u;
                let t2 = t * t;
                let w0 = u2 * u;
                let w1 = 3.0 * u2 * t;
                let w2 = 3.0 * u * t2;
                let w3 = t2 * t;
                Pt {
                    x: w0 * p0.x + w1 * p1.x + w2 * p2.x + w3 * p3.x,
                    y: w0 * p0.y + w1 * p1.y + w2 * p2.y + w3 * p3.y,
                }
            }
        }
    }

    pub fn tangent(self, t: f64) -> Pt {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Line(a, b) => Pt::new(b.x - a.x, b.y - a.y),
            Self::Cubic(p0, p1, p2, p3) => {
                let u = 1.0 - t;
                let dx = 3.0 * u * u * (p1.x - p0.x)
                    + 6.0 * u * t * (p2.x - p1.x)
                    + 3.0 * t * t * (p3.x - p2.x);
                let dy = 3.0 * u * u * (p1.y - p0.y)
                    + 6.0 * u * t * (p2.y - p1.y)
                    + 3.0 * t * t * (p3.y - p2.y);
                Pt::new(dx, dy)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PressureProfile {
    Flat(f32),
    /// Smooth bell taper: light entry, peak mid-stroke, feathered exit.
    Taper { min: f32, max: f32, edge_frac: f32 },
    /// Heavy initial press that feathers out toward stroke tail (inking / shading).
    PressRelease { start: f32, end: f32 },
}

impl PressureProfile {
    pub fn from_value(v: Option<&Value>) -> Self {
        let Some(v) = v else {
            return Self::Taper {
                min: 0.15,
                max: 0.90,
                edge_frac: 0.20,
            };
        };
        if let Some(p) = v.as_f64() {
            return Self::Flat((p as f32).clamp(0.05, 1.0));
        }
        if let Some(s) = v.as_str() {
            return match s.trim().to_ascii_lowercase().as_str() {
                "flat" => Self::Flat(0.85),
                "press_release" | "press-release" | "ink" => Self::PressRelease {
                    start: 0.92,
                    end: 0.12,
                },
                _ => Self::Taper {
                    min: 0.15,
                    max: 0.90,
                    edge_frac: 0.20,
                },
            };
        }
        if let Some(obj) = v.as_object() {
            let kind = obj
                .get("kind")
                .or_else(|| obj.get("mode"))
                .and_then(Value::as_str)
                .unwrap_or("taper")
                .to_ascii_lowercase();
            let f = |k: &str, default: f32| -> f32 {
                obj.get(k)
                    .and_then(Value::as_f64)
                    .map(|n| n as f32)
                    .unwrap_or(default)
                    .clamp(0.05, 1.0)
            };
            return match kind.as_str() {
                "flat" => Self::Flat(f("value", f("max", 0.85))),
                "press_release" | "press-release" => Self::PressRelease {
                    start: f("start", 0.92),
                    end: f("end", 0.12),
                },
                _ => Self::Taper {
                    min: f("min", 0.15),
                    max: f("max", 0.90),
                    edge_frac: obj
                        .get("edge_frac")
                        .and_then(Value::as_f64)
                        .map(|n| n as f32)
                        .unwrap_or(0.20)
                        .clamp(0.05, 0.45),
                },
            };
        }
        Self::Taper {
            min: 0.15,
            max: 0.90,
            edge_frac: 0.20,
        }
    }

    pub fn sample(self, s_norm: f64) -> f32 {
        let s = s_norm.clamp(0.0, 1.0) as f32;
        let raw = match self {
            Self::Flat(p) => p,
            Self::Taper { min, max, edge_frac } => {
                let e = edge_frac.clamp(0.05, 0.45);
                let ramp = if s < e {
                    let u = s / e;
                    u * u * (3.0 - 2.0 * u)
                } else if s > 1.0 - e {
                    let u = (1.0 - s) / e;
                    u * u * (3.0 - 2.0 * u)
                } else {
                    1.0
                };
                min + (max - min) * ramp
            }
            Self::PressRelease { start, end } => {
                let eased = 1.0 - (1.0 - s) * (1.0 - s);
                start + (end - start) * eased
            }
        };
        raw.clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotorSample {
    pub x: f64,
    pub y: f64,
    pub pressure: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub dt_us: u32,
}

#[derive(Clone, Debug)]
pub struct StrokePlan {
    pub samples: Vec<MotorSample>,
    pub arc_length_px: f64,
    pub total_duration_ms: f64,
    /// `[x, y, w, h]` integer ROI padded for automatic post-stroke visual diff crop.
    pub roi: [i32; 4],
}

/// Parses SVG path commands (`M`, `L`, `C`, `Q`, `Z` absolute) into segments.
pub fn parse_svg_path(d: &str) -> Result<Vec<Segment>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in d.chars() {
        if matches!(ch, 'M' | 'L' | 'C' | 'Q' | 'Z' | 'z') {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            tokens.push(ch.to_string());
        } else if ch.is_whitespace() || ch == ',' {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    let mut segs = Vec::new();
    let mut idx = 0usize;
    let mut pen = Pt::new(0.0, 0.0);
    let mut start = pen;
    let mut has_start = false;

    let next_f64 = |tokens: &[String], i: &mut usize| -> Result<f64, String> {
        let s = tokens.get(*i).ok_or("unexpected end of SVG path")?;
        *i += 1;
        let v = s.parse::<f64>().map_err(|_| format!("invalid float '{s}'"))?;
        if !v.is_finite() {
            return Err(format!("non-finite float '{s}'"));
        }
        Ok(v)
    };

    while idx < tokens.len() {
        let cmd = tokens[idx].as_str();
        idx += 1;
        match cmd {
            "M" => {
                let x = next_f64(&tokens, &mut idx)?;
                let y = next_f64(&tokens, &mut idx)?;
                pen = Pt::new(x, y);
                start = pen;
                has_start = true;
            }
            "L" => {
                if !has_start {
                    return Err("L before M".into());
                }
                let x = next_f64(&tokens, &mut idx)?;
                let y = next_f64(&tokens, &mut idx)?;
                let to = Pt::new(x, y);
                segs.push(Segment::Line(pen, to));
                pen = to;
            }
            "Q" => {
                if !has_start {
                    return Err("Q before M".into());
                }
                let qx = next_f64(&tokens, &mut idx)?;
                let qy = next_f64(&tokens, &mut idx)?;
                let ex = next_f64(&tokens, &mut idx)?;
                let ey = next_f64(&tokens, &mut idx)?;
                let q = Pt::new(qx, qy);
                let e = Pt::new(ex, ey);
                let c1 = Pt::new(
                    pen.x + (2.0 / 3.0) * (q.x - pen.x),
                    pen.y + (2.0 / 3.0) * (q.y - pen.y),
                );
                let c2 = Pt::new(
                    e.x + (2.0 / 3.0) * (q.x - e.x),
                    e.y + (2.0 / 3.0) * (q.y - e.y),
                );
                segs.push(Segment::Cubic(pen, c1, c2, e));
                pen = e;
            }
            "C" => {
                if !has_start {
                    return Err("C before M".into());
                }
                let x1 = next_f64(&tokens, &mut idx)?;
                let y1 = next_f64(&tokens, &mut idx)?;
                let x2 = next_f64(&tokens, &mut idx)?;
                let y2 = next_f64(&tokens, &mut idx)?;
                let x3 = next_f64(&tokens, &mut idx)?;
                let y3 = next_f64(&tokens, &mut idx)?;
                let to = Pt::new(x3, y3);
                segs.push(Segment::Cubic(pen, Pt::new(x1, y1), Pt::new(x2, y2), to));
                pen = to;
            }
            "Z" | "z" => {
                if has_start && pen.dist(start) > 1e-4 {
                    segs.push(Segment::Line(pen, start));
                    pen = start;
                }
            }
            other => return Err(format!("unsupported SVG command '{other}'")),
        }
    }
    if segs.is_empty() {
        return Err("path contains no drawable segments".into());
    }
    Ok(segs)
}

#[inline]
fn minimum_jerk(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * u * (10.0 + u * (-15.0 + 6.0 * u))
}

/// Plans a 120 Hz sub-pixel stylus stroke with arc-length lookup, minimum-jerk
/// velocity, continuous pressure profile, tangent-aligned tilt, and tight ROI.
pub fn plan_stroke(
    segments: &[Segment],
    duration_s: f64,
    hz: f64,
    profile: PressureProfile,
    roi_pad_px: i32,
) -> Result<StrokePlan, String> {
    if segments.is_empty() {
        return Err("empty segment list".into());
    }
    const SUBS: usize = 32;
    let mut lut: Vec<(f64, usize, f64, Pt)> = Vec::with_capacity(segments.len() * SUBS + 1);
    let mut total_len = 0.0;
    let first_pt = segments[0].eval(0.0);
    lut.push((0.0, 0, 0.0, first_pt));
    let mut prev = first_pt;
    for (si, seg) in segments.iter().enumerate() {
        for k in 1..=SUBS {
            let t = k as f64 / SUBS as f64;
            let p = seg.eval(t);
            total_len += prev.dist(p);
            lut.push((total_len, si, t, p));
            prev = p;
        }
    }
    let eff_hz = hz.clamp(60.0, 240.0);
    let eff_dur = duration_s.max(total_len / 1800.0).clamp(0.08, 10.0);
    let steps = ((eff_dur * eff_hz).round() as usize).clamp(4, 2400);
    let dt_us = ((eff_dur * 1_000_000.0) / steps as f64).round().max(1_000.0) as u32;

    let mut samples = Vec::with_capacity(steps + 1);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    let mut cursor = 0usize;
    for i in 0..=steps {
        let u = i as f64 / steps as f64;
        let s_norm = minimum_jerk(u);
        let target_s = s_norm * total_len;
        while cursor + 1 < lut.len() && lut[cursor + 1].0 < target_s {
            cursor += 1;
        }
        let (pt, si, t_val) = if cursor + 1 >= lut.len() || total_len <= 1e-6 {
            let last = lut[lut.len() - 1];
            (last.3, last.1, last.2)
        } else {
            let a = lut[cursor];
            let b = lut[cursor + 1];
            let span = (b.0 - a.0).max(1e-9);
            let frac = ((target_s - a.0) / span).clamp(0.0, 1.0);
            let t = if a.1 == b.1 { a.2 + (b.2 - a.2) * frac } else { b.2 * frac };
            let p = segments[b.1].eval(t);
            (p, b.1, t)
        };
        let tan = segments[si].tangent(t_val);
        let tmag = tan.x.hypot(tan.y).max(1e-6);
        let tilt_x = (-0.25 * (tan.x / tmag)) as f32;
        let tilt_y = (-0.25 * (tan.y / tmag)) as f32;
        let pressure = profile.sample(s_norm);

        min_x = min_x.min(pt.x);
        min_y = min_y.min(pt.y);
        max_x = max_x.max(pt.x);
        max_y = max_y.max(pt.y);

        samples.push(MotorSample {
            x: pt.x,
            y: pt.y,
            pressure,
            tilt_x,
            tilt_y,
            dt_us,
        });
    }

    let pad = roi_pad_px.max(4);
    let rx = (min_x.floor() as i32) - pad;
    let ry = (min_y.floor() as i32) - pad;
    let rw = ((max_x.ceil() as i32) + pad - rx).max(16);
    let rh = ((max_y.ceil() as i32) + pad - ry).max(16);

    Ok(StrokePlan {
        samples,
        arc_length_px: total_len,
        total_duration_ms: eff_dur * 1000.0,
        roi: [rx, ry, rw, rh],
    })
}

/// Parses either a single `curve` or a `strokes` batch array from `Move` args
/// into planned `StrokePlan`s plus their combined `[x, y, w, h]` ROI.
pub fn plans_from_move_args(args: &Value, default_duration_s: f64) -> Result<Option<(Vec<StrokePlan>, [i32; 4])>, String> {
    let mut plans = Vec::new();
    if let Some(arr) = args.get("strokes").and_then(Value::as_array) {
        if arr.is_empty() {
            return Err("strokes array must not be empty".into());
        }
        if arr.len() > 64 {
            return Err("strokes batch capped at 64 strokes per call".into());
        }
        for (idx, item) in arr.iter().enumerate() {
            let curve = item
                .get("curve")
                .or_else(|| item.get("d"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("strokes[{idx}] missing 'curve' SVG path"))?;
            let segs = parse_svg_path(curve)?;
            let dur = item
                .get("duration")
                .and_then(Value::as_f64)
                .unwrap_or(default_duration_s)
                .clamp(0.0, 10.0);
            let prof = PressureProfile::from_value(item.get("pressure").or_else(|| args.get("pressure")));
            plans.push(plan_stroke(&segs, dur, 120.0, prof, 12)?);
        }
    } else if let Some(curve) = args.get("curve").and_then(Value::as_str) {
        let segs = parse_svg_path(curve)?;
        let prof = PressureProfile::from_value(args.get("pressure"));
        plans.push(plan_stroke(&segs, default_duration_s, 120.0, prof, 12)?);
    } else {
        return Ok(None);
    }

    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for p in &plans {
        min_x = min_x.min(p.roi[0]);
        min_y = min_y.min(p.roi[1]);
        max_x = max_x.max(p.roi[0].saturating_add(p.roi[2]));
        max_y = max_y.max(p.roi[1].saturating_add(p.roi[3]));
    }
    let combined = [min_x, min_y, (max_x - min_x).max(16), (max_y - min_y).max(16)];
    Ok(Some((plans, combined)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cubic_curve_subpixel_accuracy_and_pressure_taper() {
        let d = "M 100 300 C 140 120, 260 120, 300 280 Q 380 340, 460 260";
        let segs = parse_svg_path(d).expect("valid svg path");
        assert_eq!(segs.len(), 2);

        let plan = plan_stroke(
            &segs,
            0.35,
            120.0,
            PressureProfile::Taper {
                min: 0.15,
                max: 0.92,
                edge_frac: 0.20,
            },
            12,
        )
        .expect("plan stroke");

        assert!(plan.samples.len() >= 40);
        assert!(plan.arc_length_px > 420.0);

        let mut dense = Vec::new();
        for seg in &segs {
            for i in 0..=1000 {
                dense.push(seg.eval(i as f64 / 1000.0));
            }
        }
        let max_err = plan
            .samples
            .iter()
            .map(|s| {
                let sp = Pt::new(s.x, s.y);
                dense.iter().map(|&dp| sp.dist(dp)).fold(f64::INFINITY, f64::min)
            })
            .fold(0.0, f64::max);
        assert!(max_err < 0.5, "sub-pixel accuracy violated: {max_err}px");

        let p0 = plan.samples.first().unwrap().pressure;
        let pmid = plan.samples[plan.samples.len() / 2].pressure;
        let pend = plan.samples.last().unwrap().pressure;
        assert!((p0 - 0.15).abs() < 0.02);
        assert!((pmid - 0.92).abs() < 0.02);
        assert!((pend - 0.15).abs() < 0.02);
        assert!(plan.roi[0] <= 88 && plan.roi[2] >= 380);
    }

    #[test]
    fn move_args_parse_single_curve_and_multi_stroke_batch() {
        let batch = json!({
            "strokes": [
                {"curve": "M 100 100 L 200 100 Z", "pressure": "flat"},
                {"curve": "M 200 100 Q 250 150, 300 100", "pressure": "press_release", "duration": 0.2}
            ]
        });
        let (plans, combined) = plans_from_move_args(&batch, 0.25).unwrap().unwrap();
        assert_eq!(plans.len(), 2);
        assert!(combined[0] <= 88);
        assert!(combined[2] >= 220);
        assert!(plans_from_move_args(&json!({"loc": [10, 20]}), 0.0).unwrap().is_none());
    }
}
