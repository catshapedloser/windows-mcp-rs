//! Verify a requested zoom against the text the owner application actually
//! exposes. A ripple, a scroll, another window, or a resize proves nothing.
use super::{ax::Rect, normalized, View};

#[derive(Clone, Default)]
pub(super) struct Layout {
    pub(super) window: Rect,
    // One frame per visible string in View::words, never sent to an agent.
    pub(super) frames: Vec<Rect>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Zoom {
    In,
    Out,
    Fit,
}
impl Zoom {
    pub(super) fn for_button(name: &str) -> Option<Self> {
        match normalized(name).as_str() {
            "zoom in" => Some(Self::In),
            "zoom out" => Some(Self::Out),
            "actual size" | "zoom to fit" | "fit to window" => Some(Self::Fit),
            _ => None,
        }
    }
    pub(super) fn verified(self, before: &View, after: &View) -> bool {
        if before.window != after.window
            || before.pid != after.pid
            || before.app != after.app
            || before.title != after.title
            || before.layout.window != after.layout.window
            || before.layout.window.empty()
        {
            return false;
        }
        // Require two distinct, unchanged labels with compatible scale. Ignore
        // fixed-size UI chrome. Heights are rounded to whole screen points.
        let mut ratios = Vec::<f64>::new();
        for (word, b) in before.words.iter().zip(&before.layout.frames) {
            if word.chars().count() < 3
                || b.w() < 10
                || b.h() < 5
                || before.words.iter().filter(|w| *w == word).count() != 1
            {
                continue;
            }
            let mut found = after
                .words
                .iter()
                .zip(&after.layout.frames)
                .filter(|(t, _)| *t == word);
            let Some((_, a)) = found.next() else { continue };
            if found.next().is_some() || a.w() < 10 || a.h() < 5 {
                continue;
            }
            let scale = f64::from(a.w()) / f64::from(b.w());
            let height = f64::from(a.h()) / f64::from(b.h());
            let larger = scale >= 1.04 && a.h() > b.h();
            let smaller = scale <= 0.96 && a.h() < b.h();
            if !(larger && self != Self::Out || smaller && self != Self::In)
                || (scale - height).abs() > 0.05 * scale + 2. / f64::from(b.h())
            {
                continue;
            }
            if ratios
                .iter()
                .any(|old| (*old - scale).abs() <= scale * 0.06)
            {
                return true;
            }
            ratios.push(scale);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(w: i32, h: i32) -> Rect {
        Rect {
            left: 20,
            top: 26,
            right: 20 + w,
            bottom: 26 + h,
        }
    }
    fn page(k: i32) -> View {
        View {
            window: 144,
            pid: 81,
            app: "Viewer".into(),
            title: "Brief".into(),
            key: "view".into(),
            words: vec!["Title".into(), "Report".into(), "Details".into()],
            layout: Layout {
                window: frame(600, 750),
                frames: vec![frame(50, 20), frame(90 * k, 15 * k), frame(45 * k, 13 * k)],
            },
            display: None,
            controls: Vec::new(),
        }
    }
    #[test]
    fn zoom_needs_a_matched_pair_in_the_expected_direction() {
        let original = page(2);
        let larger = page(3);
        let smaller = page(1);
        assert!(Zoom::In.verified(&original, &larger));
        assert!(Zoom::Out.verified(&original, &smaller));
        assert!(Zoom::Fit.verified(&original, &smaller));
        assert!(!Zoom::In.verified(&original, &smaller));
        assert!(!Zoom::Out.verified(&original, &larger));
        assert!(!Zoom::Fit.verified(&original, &original));
    }
    #[test]
    fn moving_text_a_reflow_or_changed_title_never_proves_zoom() {
        let old = page(2);
        for change in 0..9 {
            let mut now = page(3);
            match change {
                0 => now.window += 1,
                1 => now.title.push('x'),
                2 => now.layout.window.right += 24,
                3 => now.words[1] = "Changed".into(),
                4 => now.words[2] = "Report".into(),
                5 => now.layout.frames[1].bottom = old.layout.frames[1].bottom,
                6 => now.layout.frames[2] = frame(180, 52),
                7 => now.layout.frames.clear(),
                _ => {
                    now = old.clone();
                    for r in &mut now.layout.frames {
                        r.top += 22;
                        r.bottom += 22
                    }
                }
            }
            assert!(!Zoom::In.verified(&old, &now), "{change}");
        }
    }
}
