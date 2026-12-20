//! A second, closer look before a click on something seen only in a picture. The
//! first answer says roughly where; a picture of that part alone, with twice the
//! pixels on it, says exactly where. Measured with tools/holo on ScreenSpot-Pro:
//! 34.5% of hard targets hit with one look, 62.5% with two.

use serde_json::{json, Value};

/// The part of `seen` half as wide and tall around `point`, kept inside it.
/// Both are left, top, width, height in screen points.
pub fn closer(seen: [f64; 4], point: (f64, f64)) -> [f64; 4] {
    let [left, top, width, height] = seen;
    let (w, h) = ((width / 2.0).round(), (height / 2.0).round());
    let within = |at: f64, side: f64, from: f64, span: f64| (at - side / 2.0).round().clamp(from, from + (span - side).max(0.0));
    [within(point.0, w, left, width), within(point.1, h, top, height), w, h]
}

/// The question, in the words the model's maker publishes for finding one thing.
pub fn question(picture: &str, what: &str) -> Value {
    let axis = |name| json!({"type": "integer", "minimum": 0, "maximum": 1000, "description": name});
    let schema = json!({"type": "object", "properties": {"x": axis("X coordinate as integer in [0, 1000]"),
        "y": axis("Y coordinate as integer in [0, 1000]")}, "required": ["x", "y"]});
    let ask = format!("Localize an element on the GUI image according to the provided target and output a click position.\n \
        * You must output a valid JSON following the format: {schema}\n Your target is:\n{what}");
    json!({"model": super::translate::MODEL, "messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": picture}}, {"type": "text", "text": ask}]}],
        "temperature": 0, "max_tokens": 100, "cache_prompt": false,
        "response_format": {"type": "json_schema", "json_schema": {"name": "point", "schema": schema}},
        "chat_template_kwargs": {"enable_thinking": false}})
}

/// The screen point in `area` that a reply names, if it names one.
pub fn answer(reply: &Value, area: [f64; 4]) -> Option<(i64, i64)> {
    let said: Value = serde_json::from_str(reply["choices"][0]["message"]["content"].as_str()?).ok()?;
    let at = |key: &str| said[key].as_f64().filter(|v| (0.0..=1000.0).contains(v));
    let [left, top, width, height] = area;
    Some(((left + at("x")? / 1000.0 * width).round() as i64, (top + at("y")? / 1000.0 * height).round() as i64))
}

/// Optional external parser/grounding side-route (NOCA #4, e.g. Omniparser A/B
/// benchmark against Holo4). Strictly OFF by default (zero overhead when unset).
pub fn grounder_url() -> Option<String> {
    std::env::var("PILOT_GROUNDER_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
}

/// Builds an Omniparser-compatible JSON request (`{"image": "<base64>"}`) from
/// a data URL or raw base64 payload, attaching the optional target description.
pub fn grounder_request(picture: &str, what: &str) -> Value {
    let raw_b64 = picture
        .split_once("base64,")
        .map_or(picture, |(_, b64)| b64)
        .trim();
    json!({
        "image": raw_b64,
        "target": what.trim(),
    })
}

/// Parses either a direct normalized point (`{"x": .., "y": ..}` in `[0,1]` or
/// `[0,1000]`) or an Omniparser `{"boxes": [{"label": ..., "bbox": [x0,y0,x1,y1], "confidence": ...}]}`
/// reply and maps the best matching center point into screen `area`.
pub fn parse_grounder_reply(reply: &Value, what: &str, area: [f64; 4]) -> Option<(i64, i64)> {
    let [left, top, width, height] = area;
    let map_norm = |nx: f64, ny: f64| -> Option<(i64, i64)> {
        if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
            return None;
        }
        Some(((left + nx * width).round() as i64, (top + ny * height).round() as i64))
    };

    if let (Some(x), Some(y)) = (reply["x"].as_f64(), reply["y"].as_f64()) {
        let (nx, ny) = if x <= 1.0 && y <= 1.0 {
            (x, y)
        } else if x <= 1000.0 && y <= 1000.0 {
            (x / 1000.0, y / 1000.0)
        } else {
            return None;
        };
        return map_norm(nx, ny);
    }

    let wanted = what.trim().to_ascii_lowercase();
    let boxes = reply["boxes"].as_array().or_else(|| reply["elements"].as_array())?;
    let mut best: Option<(f64, (i64, i64))> = None;
    for entry in boxes {
        let label = entry["label"]
            .as_str()
            .or_else(|| entry["content"].as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !wanted.is_empty() && !label.contains(&wanted) && !wanted.contains(label.as_str()) {
            continue;
        }
        let Some(b) = entry["bbox"].as_array().filter(|a| a.len() == 4) else {
            continue;
        };
        let (Some(x0), Some(y0), Some(x1), Some(y1)) = (b[0].as_f64(), b[1].as_f64(), b[2].as_f64(), b[3].as_f64()) else {
            continue;
        };
        let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        let (nx, ny) = if cx <= 1.0 && cy <= 1.0 {
            (cx, cy)
        } else if cx <= 1000.0 && cy <= 1000.0 {
            (cx / 1000.0, cy / 1000.0)
        } else {
            continue;
        };
        let Some(pt) = map_norm(nx, ny) else { continue };
        let score = entry["confidence"].as_f64().unwrap_or(1.0)
            + if label == wanted && !wanted.is_empty() { 1.0 } else { 0.0 };
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, pt));
        }
    }
    best.map(|(_, pt)| pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closer_part_stays_inside_what_was_seen() {
        let seen = [1728.0, 0.0, 1920.0, 1080.0];
        assert_eq!(closer(seen, (2688.0, 540.0)), [2208.0, 270.0, 960.0, 540.0]);
        assert_eq!(closer(seen, (1730.0, 1079.0)), [1728.0, 540.0, 960.0, 540.0], "a corner");
        assert_eq!(closer(seen, (3648.0, 0.0)), [2688.0, 0.0, 960.0, 540.0], "the far corner");
    }

    #[test]
    fn an_answer_outside_the_grid_or_not_json_is_no_answer() {
        let said = |text: &str| json!({"choices": [{"message": {"content": text}}]});
        let area = [100.0, 200.0, 800.0, 400.0];
        assert_eq!(answer(&said(r#"{"x": 500, "y": 250}"#), area), Some((500, 300)));
        assert_eq!(answer(&said(r#"{"x": 1500, "y": 250}"#), area), None);
        assert_eq!(answer(&said("the button on the left"), area), None);
    }

    #[test]
    fn closer_look_skips_prompt_cache() {
        let q = question("data:image/jpeg;base64,AAAA", "Save button");
        assert_eq!(q["cache_prompt"], false);
    }

    #[test]
    fn optional_grounder_side_route_formats_omniparser_payload_and_parses_boxes() {
        let req = grounder_request("data:image/png;base64,iVBORw0KGgo=", "Export");
        assert_eq!(req["image"], "iVBORw0KGgo=");
        assert_eq!(req["target"], "Export");

        let area = [100.0, 200.0, 1000.0, 500.0];
        let boxes_reply = json!({
            "boxes": [
                {"label": "Cancel", "bbox": [0.1, 0.1, 0.2, 0.2], "confidence": 0.99},
                {"label": "Export", "bbox": [0.4, 0.5, 0.6, 0.7], "confidence": 0.85}
            ]
        });
        assert_eq!(parse_grounder_reply(&boxes_reply, "Export", area), Some((600, 500)));
        assert_eq!(parse_grounder_reply(&json!({"x": 0.25, "y": 0.5}), "any", area), Some((350, 450)));
        assert_eq!(parse_grounder_reply(&boxes_reply, "MissingButton", area), None);
    }
}
