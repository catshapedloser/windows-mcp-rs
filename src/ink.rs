//! Freehand drawing on the screen. A model describes each stroke as SVG path
//! data, which it already writes well. The display only has to understand
//! absolute move, line, cubic and close, so everything else is turned into
//! those here.
use serde_json::{json, Value};

const MAX_STROKES: usize = 200;
/// The display takes one message of about 54 KB for a whole drawing.
const MAX_PATH_BYTES: usize = 40_000;

/// The strokes of one drawing and the box around them, `[x, y, w, h]`.
pub fn strokes(shape: &Value) -> Result<(Value, [f64; 4]), String> {
    let list: Vec<&Value> = match shape["strokes"].as_array() {
        Some(list) => list.iter().collect(),
        None => vec![shape],
    };
    if list.is_empty() || list.len() > MAX_STROKES {
        return Err(format!("A drawing needs 1 to {MAX_STROKES} strokes"));
    }
    let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    let mut out = Vec::with_capacity(list.len());
    let mut bytes = 0;
    for (index, stroke) in list.iter().enumerate() {
        // A bare string is a stroke in the default pen.
        let data = stroke.as_str().or_else(|| stroke["d"].as_str()).unwrap_or_default();
        let path = normalize(data, &mut bounds).map_err(|e| format!("stroke {index}: {e}"))?;
        bytes += path.len();
        if bytes > MAX_PATH_BYTES {
            return Err("The drawing is too detailed for one call. Send it in two calls with the same tag.".into());
        }
        let mut item = json!({"d": path, "width": stroke["width"].as_f64().or_else(|| shape["width"].as_f64()).unwrap_or(4.0).clamp(1.0, 40.0)});
        for key in ["color", "fill"] {
            if let Some(v) = stroke[key].as_str().or_else(|| shape[key].as_str()) {
                item[key] = json!(v);
            }
        }
        out.push(item);
    }
    let [left, top, right, bottom] = bounds;
    Ok((Value::Array(out), [left, top, (right - left).max(1.0), (bottom - top).max(1.0)]))
}

/// Scales strokes that `strokes` already made so their box, `from`, is `side`
/// long on its longer edge around `centre`. Returns the new box.
pub fn fit(strokes: &mut Value, from: [f64; 4], centre: (f64, f64), side: f64) -> [f64; 4] {
    use std::fmt::Write;
    let scale = side / from[2].max(from[3]).max(1.0);
    let (w, h) = (from[2] * scale, from[3] * scale);
    let to = [centre.0 - w / 2.0, centre.1 - h / 2.0];
    let stop = |c: char| matches!(c, 'M' | 'L' | 'C' | 'Z' | ' ');
    for stroke in strokes.as_array_mut().into_iter().flatten() {
        let Some(mut rest) = stroke["d"].as_str() else { continue };
        let mut out = String::with_capacity(rest.len());
        // Numbers alternate x and y within one command.
        let mut axis = 0;
        while let Some(c) = rest.chars().next() {
            if stop(c) {
                if c != ' ' {
                    axis = 0;
                }
                out.push(c);
                rest = &rest[1..];
                continue;
            }
            let end = rest.find(stop).unwrap_or(rest.len());
            let value: f64 = rest[..end].parse().unwrap_or(from[axis]);
            let _ = write!(out, "{}", (((value - from[axis]) * scale + to[axis]) * 10.0).round() / 10.0);
            axis ^= 1;
            rest = &rest[end..];
        }
        stroke["d"] = json!(out);
    }
    [to[0], to[1], w, h]
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn skip(&mut self) {
        while self.data.get(self.at).is_some_and(|c| c.is_ascii_whitespace() || *c == b',') {
            self.at += 1;
        }
    }
    fn command(&mut self) -> Option<u8> {
        self.skip();
        let c = *self.data.get(self.at)?;
        c.is_ascii_alphabetic().then(|| {
            self.at += 1;
            c
        })
    }
    fn more(&mut self) -> bool {
        self.skip();
        self.data.get(self.at).is_some_and(|c| !c.is_ascii_alphabetic())
    }
    fn number(&mut self) -> Result<f64, String> {
        self.skip();
        let start = self.at;
        let (mut dot, mut exp) = (false, false);
        while let Some(&c) = self.data.get(self.at) {
            let sign = matches!(c, b'+' | b'-') && (self.at == start || matches!(self.data[self.at - 1], b'e' | b'E'));
            if c.is_ascii_digit() || sign {
            } else if c == b'.' && !dot && !exp {
                dot = true;
            } else if matches!(c, b'e' | b'E') && !exp && self.at > start {
                exp = true;
            } else {
                break;
            }
            self.at += 1;
        }
        std::str::from_utf8(&self.data[start..self.at])
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && v.abs() <= 100_000.0)
            .ok_or_else(|| format!("expected a number at character {start}"))
    }
    /// Arc flags are single digits and are often written with nothing between.
    fn flag(&mut self) -> Result<bool, String> {
        self.skip();
        let v = match self.data.get(self.at) {
            Some(b'0') => false,
            Some(b'1') => true,
            _ => return Err(format!("expected 0 or 1 at character {}", self.at)),
        };
        self.at += 1;
        Ok(v)
    }
}

#[derive(Default)]
struct Pen {
    out: String,
    at: (f64, f64),
    start: (f64, f64),
}
impl Pen {
    fn put(&mut self, command: char, points: &[(f64, f64)], bounds: &mut [f64; 4]) {
        use std::fmt::Write;
        self.out.push(command);
        for (index, &(x, y)) in points.iter().enumerate() {
            bounds[0] = bounds[0].min(x);
            bounds[1] = bounds[1].min(y);
            bounds[2] = bounds[2].max(x);
            bounds[3] = bounds[3].max(y);
            if index > 0 {
                self.out.push(' ');
            }
            let tidy = |v: f64| (v * 10.0).round() / 10.0;
            let _ = write!(self.out, "{} {}", tidy(x), tidy(y));
        }
        if let Some(&end) = points.last() {
            self.at = end;
        }
    }
}

fn normalize(data: &str, bounds: &mut [f64; 4]) -> Result<String, String> {
    let mut read = Reader { data: data.as_bytes(), at: 0 };
    let mut pen = Pen::default();
    // The last control point, which S and T mirror.
    let mut cubic: Option<(f64, f64)> = None;
    let mut quad: Option<(f64, f64)> = None;
    while let Some(letter) = read.command() {
        let relative = letter.is_ascii_lowercase();
        let mut kind = letter.to_ascii_uppercase();
        if pen.out.is_empty() && kind != b'M' {
            return Err("path data must start with M".into());
        }
        if kind == b'Z' {
            pen.out.push('Z');
            pen.at = pen.start;
            (cubic, quad) = (None, None);
            continue;
        }
        loop {
            let origin = if relative { pen.at } else { (0.0, 0.0) };
            let point = |read: &mut Reader| -> Result<(f64, f64), String> {
                Ok((read.number()? + origin.0, read.number()? + origin.1))
            };
            let (mut next_cubic, mut next_quad) = (None, None);
            match kind {
                b'M' => {
                    let p = point(&mut read)?;
                    pen.put('M', &[p], bounds);
                    pen.start = p;
                    // Extra pairs after a move are lines.
                    kind = b'L';
                }
                b'L' => {
                    let p = point(&mut read)?;
                    pen.put('L', &[p], bounds);
                }
                b'H' | b'V' => {
                    let v = read.number()?;
                    let mut p = pen.at;
                    if kind == b'H' {
                        p.0 = v + origin.0;
                    } else {
                        p.1 = v + origin.1;
                    }
                    pen.put('L', &[p], bounds);
                }
                b'C' | b'S' => {
                    let first = if kind == b'C' {
                        point(&mut read)?
                    } else {
                        cubic.map_or(pen.at, |c| mirror(c, pen.at))
                    };
                    let second = point(&mut read)?;
                    let end = point(&mut read)?;
                    pen.put('C', &[first, second, end], bounds);
                    next_cubic = Some(second);
                }
                b'Q' | b'T' => {
                    let control = if kind == b'Q' {
                        point(&mut read)?
                    } else {
                        quad.map_or(pen.at, |c| mirror(c, pen.at))
                    };
                    let end = point(&mut read)?;
                    let toward = |from: (f64, f64)| {
                        (from.0 + (control.0 - from.0) * 2.0 / 3.0, from.1 + (control.1 - from.1) * 2.0 / 3.0)
                    };
                    let (first, second) = (toward(pen.at), toward(end));
                    pen.put('C', &[first, second, end], bounds);
                    next_quad = Some(control);
                }
                b'A' => {
                    let (rx, ry, turn) = (read.number()?, read.number()?, read.number()?);
                    let (large, sweep) = (read.flag()?, read.flag()?);
                    let end = point(&mut read)?;
                    arc(&mut pen, bounds, (rx, ry), turn.to_radians(), large, sweep, end);
                }
                _ => return Err(format!("unsupported command {}", letter as char)),
            }
            (cubic, quad) = (next_cubic, next_quad);
            if !read.more() {
                break;
            }
        }
    }
    read.skip();
    if read.at < read.data.len() || pen.out.is_empty() {
        return Err("path data is empty or has stray text".into());
    }
    Ok(pen.out)
}

fn mirror(point: (f64, f64), around: (f64, f64)) -> (f64, f64) {
    (2.0 * around.0 - point.0, 2.0 * around.1 - point.1)
}

/// An elliptical arc as cubics, following the centre conversion in the SVG
/// specification, appendix F.6.
fn arc(pen: &mut Pen, bounds: &mut [f64; 4], radii: (f64, f64), turn: f64, large: bool, sweep: bool, end: (f64, f64)) {
    let start = pen.at;
    let (mut rx, mut ry) = (radii.0.abs(), radii.1.abs());
    if rx < 1e-6 || ry < 1e-6 || start == end {
        return pen.put('L', &[end], bounds);
    }
    let (sin, cos) = turn.sin_cos();
    let (dx, dy) = ((start.0 - end.0) / 2.0, (start.1 - end.1) / 2.0);
    let (x, y) = (cos * dx + sin * dy, -sin * dx + cos * dy);
    let grow = (x / rx).powi(2) + (y / ry).powi(2);
    if grow > 1.0 {
        rx *= grow.sqrt();
        ry *= grow.sqrt();
    }
    let top = (rx * ry).powi(2) - (rx * y).powi(2) - (ry * x).powi(2);
    let under = (rx * y).powi(2) + (ry * x).powi(2);
    let lean = (top / under).max(0.0).sqrt() * if large == sweep { -1.0 } else { 1.0 };
    let (cx, cy) = (lean * rx * y / ry, -lean * ry * x / rx);
    let centre = (cos * cx - sin * cy + (start.0 + end.0) / 2.0, sin * cx + cos * cy + (start.1 + end.1) / 2.0);
    let angle = |ux: f64, uy: f64| uy.atan2(ux);
    let from = angle((x - cx) / rx, (y - cy) / ry);
    let mut span = angle((-x - cx) / rx, (-y - cy) / ry) - from;
    use std::f64::consts::{FRAC_PI_2, TAU};
    if sweep && span < 0.0 {
        span += TAU;
    } else if !sweep && span > 0.0 {
        span -= TAU;
    }
    let pieces = (span.abs() / FRAC_PI_2).ceil().max(1.0) as usize;
    let step = span / pieces as f64;
    let handle = 4.0 / 3.0 * (step / 4.0).tan();
    let on = |a: f64| {
        let (s, c) = a.sin_cos();
        (centre.0 + rx * c * cos - ry * s * sin, centre.1 + rx * c * sin + ry * s * cos)
    };
    let slope = |a: f64| {
        let (s, c) = a.sin_cos();
        (-rx * s * cos - ry * c * sin, -rx * s * sin + ry * c * cos)
    };
    for i in 0..pieces {
        let (a, b) = (from + step * i as f64, from + step * (i + 1) as f64);
        let (p, q, m, n) = (on(a), if i + 1 == pieces { end } else { on(b) }, slope(a), slope(b));
        pen.put('C', &[(p.0 + handle * m.0, p.1 + handle * m.1), (q.0 - handle * n.0, q.1 - handle * n.1), q], bounds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(d: &str) -> String {
        strokes(&json!({"d": d})).unwrap().0[0]["d"].as_str().unwrap().to_owned()
    }

    #[test]
    fn relative_and_short_commands_become_absolute() {
        assert_eq!(path("M10 10 l5 0 h5 v5 z"), "M10 10L15 10L20 10L20 15Z");
        assert_eq!(path("m1,1 2,2"), "M1 1L3 3");
        assert_eq!(path("M-1-1L.5.5"), "M-1 -1L0.5 0.5");
    }

    #[test]
    fn quadratic_and_smooth_curves_become_cubics() {
        assert_eq!(path("M0 0 Q30 30 60 0"), "M0 0C20 20 40 20 60 0");
        assert!(path("M0 0 C0 10 10 10 10 0 S20 -10 20 0").ends_with("C10 -10 20 -10 20 0"));
    }

    #[test]
    fn a_circle_from_two_arcs_stays_round() {
        let (items, bounds) = strokes(&json!({"d": "M100 50 A50 50 0 1 1 100 150 A50 50 0 1 1 100 50Z", "color": "#ff0000"})).unwrap();
        assert_eq!(items[0]["color"], "#ff0000");
        assert!((bounds[0] - 50.0).abs() < 1.0 && (bounds[2] - 100.0).abs() < 1.0, "{bounds:?}");
        assert!((bounds[1] - 50.0).abs() < 1.0 && (bounds[3] - 100.0).abs() < 1.0, "{bounds:?}");
    }

    #[test]
    fn each_stroke_keeps_its_own_pen_and_falls_back_to_the_shared_one() {
        let (items, _) = strokes(&json!({"color":"#111111","width":6,"strokes":["M0 0L1 1",{"d":"M2 2L3 3","width":2,"fill":"#222222"}]})).unwrap();
        assert_eq!((items[0]["color"].as_str(), items[0]["width"].as_f64()), (Some("#111111"), Some(6.0)));
        assert_eq!((items[1]["width"].as_f64(), items[1]["fill"].as_str()), (Some(2.0), Some("#222222")));
    }

    #[test]
    fn nonsense_is_an_error_not_a_partial_drawing() {
        for bad in ["", "L1 1", "M1", "M0 0 X5", "M0 0 L1 1 oops!"] {
            assert!(strokes(&json!({"d": bad})).is_err(), "{bad}");
        }
    }
}
