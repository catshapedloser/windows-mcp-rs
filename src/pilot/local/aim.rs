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
}
