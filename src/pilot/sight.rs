//! What the owner sees where the model just acted, cut down to that patch, so
//! it can check its own work for a few hundred tokens instead of a screenshot.
use base64::Engine;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Instant;

/// Screen points, from the top left of the main display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Wide enough to read, small enough to stay cheap.
const WIDEST: f64 = 640.0;

static ACTED: Mutex<Option<(Instant, Area)>> = Mutex::new(None);

impl Area {
    pub(crate) fn around(x: f64, y: f64) -> Self {
        Area { x: x - 210.0, y: y - 140.0, w: 420.0, h: 280.0 }
    }

    pub(crate) fn padded(self, by: f64) -> Self {
        Area { x: self.x - by, y: self.y - by, w: self.w + by * 2.0, h: self.h + by * 2.0 }
    }

    fn touches(&self, x: f64, y: f64, w: f64, h: f64) -> bool {
        x < self.x + self.w && self.x < x + w && y < self.y + self.h && self.y < y + h
    }
}

/// A tool says where it just worked.
pub(crate) fn acted(area: Area) {
    *ACTED.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), area));
}

/// Asked for with `see`. A drawing comes with its picture unless told not to,
/// because the model cannot otherwise know how it came out.
pub(crate) fn wanted(name: &str, args: &Value) -> bool {
    match &args["see"] {
        Value::Bool(see) => *see,
        Value::String(see) => see == "true",
        _ => {
            name == "Batch"
                && args["action"] == "annotate"
                && args["shapes"].as_array().is_some_and(|all| all.iter().any(|s| s["kind"] == "draw"))
        }
    }
}

/// Adds the picture of what `reply`'s call touched, if it touched anything.
/// A failed action gets one too: that is when seeing matters most.
pub(crate) async fn show(since: Instant, reply: &mut Value) {
    let area = ACTED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .filter(|(at, _)| *at >= since)
        .map(|(_, area)| area);
    let Some(area) = area else { return };
    // What was just done may still be settling on screen.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let blocks = crate::client::scoped_blocking(move || picture(area)).await.unwrap_or_default();
    if let Some(content) = reply["content"].as_array_mut() {
        content.extend(blocks);
    }
}

fn picture(area: Area) -> Vec<Value> {
    use crate::mac::ffi::{capture_region_jpeg_in_memory, CGPoint, CGRect, CGSize};
    let note = |text: String| vec![json!({"type":"text","text":text})];
    let privacy = crate::privacy::global();
    let private = crate::mac::sys::windows_cg_only().iter().any(|w| {
        area.touches(w.rect.left.into(), w.rect.top.into(), w.rect.w().into(), w.rect.h().into())
            && (privacy.is_sensitive_app(&w.app) || privacy.is_sensitive_app(&w.title))
    });
    if private {
        return note("No picture: a private window is there.".into());
    }
    let region = CGRect {
        origin: CGPoint { x: area.x, y: area.y },
        size: CGSize { width: area.w, height: area.h },
    };
    let wide = area.w.min(WIDEST).max(1.0) as u32;
    let Some((jpeg, _)) = capture_region_jpeg_in_memory(region, None, wide, 0.6) else {
        return note("No picture: the screen could not be captured.".into());
    };
    vec![
        json!({"type":"text","text":format!("Picture of screen points x {:.0} to {:.0}, y {:.0} to {:.0}.", area.x, area.x + area.w, area.y, area.y + area.h)}),
        json!({"type":"image","data":base64::engine::general_purpose::STANDARD.encode(jpeg),"mimeType":"image/jpeg"}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_drawings_are_shown_without_being_asked() {
        let draw = json!({"action":"annotate","shapes":[{"kind":"draw"}]});
        let note = json!({"action":"annotate","shapes":[{"kind":"callout"}]});
        assert!(wanted("Batch", &draw));
        assert!(!wanted("Batch", &note));
        assert!(!wanted("Click", &json!({"loc":[1,2]})));
        assert!(wanted("Click", &json!({"loc":[1,2],"see":true})));
        assert!(!wanted("Batch", &json!({"action":"annotate","see":false,"shapes":[{"kind":"draw"}]})));
    }
}
