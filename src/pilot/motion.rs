//! A moving patch of a window must not use an entire observation budget.
//! Keep a short local history of where pixels changed, not what they said.
//! The SIMD diff and the retained frame live only inside the selected turn.
use super::{Frame, Outcome};
use crate::vision_ring::diff_bgra_simd;
use std::time::{Duration, Instant};

const HISTORY: Duration = Duration::from_secs(3);
type Mask = [u64; 4];
#[derive(Default)]
struct Activity {
    started: Option<Instant>,
    recent: Mask,
    older: Mask,
    last: Option<Instant>,
    repeats: u8,
}
impl Activity {
    fn delivered(&mut self, now: Instant) {
        self.last = Some(now)
    }
    fn evaluate(&mut self, now: Instant, mask: Mask, pixels: u64) -> bool {
        if pixels == 0 {
            return false;
        }
        let start = *self.started.get_or_insert(now);
        if now.duration_since(start) >= HISTORY {
            self.older = if now.duration_since(start) < 2 * HISTORY {
                self.recent
            } else {
                [0; 4]
            };
            self.recent = [0; 4];
            self.started = Some(now);
        }
        let mut new_tiles = 0;
        let mut new_row = false;
        for (i, word) in mask.into_iter().enumerate() {
            let prior = self.recent[i] | self.older[i];
            let new = word & !prior;
            new_tiles += new.count_ones();
            // A new row of content or a new region within a row can matter
            // even when an animated readout is changing continuously.
            for j in 0..4 {
                let row = 0xffff_u64 << (j * 16);
                if new & row != 0 && prior & row == 0 {
                    new_row = true
                }
            }
            self.recent[i] |= word;
        }
        let Some(last) = self.last else { return true };
        if new_row || new_tiles >= 3 || (new_tiles > 0 && pixels >= 24 && self.repeats == 0) {
            self.repeats = 0;
            return true;
        }
        // While awaiting an event, prioritize unseen areas. Still allow
        // updates inside an animated region. Never repeat an unchanged view.
        let interval = match self.repeats {
            0 => 1_500,
            1 => 3_000,
            _ => 6_000,
        };
        if now.duration_since(last) >= Duration::from_millis(interval) {
            self.repeats = self.repeats.saturating_add(1);
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(super) struct Motion {
    last: Option<Frame>,
    activity: Activity,
    deferred: bool,
    changed_at: Option<Instant>,
}
impl Motion {
    pub(super) fn inspect(&mut self, frame: Frame) -> Outcome<Option<&Frame>> {
        let old = self.last.replace(frame);
        let Some(latest) = self.last.as_ref() else {
            return Ok(None);
        };
        let Some(prev) = old.filter(|old| (old.width, old.height) == (latest.width, latest.height))
        else {
            self.activity = Activity::default();
            self.deferred = false;
            return Ok(Some(latest));
        };
        let diff = diff_bgra_simd(
            prev.pixels.as_slice(),
            latest.pixels.as_slice(),
            latest.width,
            latest.height,
            latest.width * 4,
            2,
        )
        .map_err(|_| "The window comparison failed.")?;
        if diff.changed_pixels != 0 {
            self.changed_at = Some(Instant::now())
        }
        let changed = self
            .activity
            .evaluate(Instant::now(), diff.tile_mask, diff.changed_pixels);
        self.deferred = !changed && (self.deferred || diff.changed_pixels != 0);
        Ok(changed.then_some(latest))
    }
    pub(super) fn pending(&self) -> bool {
        self.deferred
    }
    pub(super) fn settled(&mut self) -> Option<&Frame> {
        if self
            .changed_at
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(155))
            && std::mem::take(&mut self.deferred)
        {
            self.last.as_ref()
        } else {
            None
        }
    }
    pub(super) fn delivered(&mut self) {
        self.deferred = false;
        self.activity.delivered(Instant::now())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }
    #[test]
    fn repeated_motion_reserves_capacity_for_a_new_area() {
        {
            let base = Instant::now();
            let mut a = Activity::default();
            let region = [0, 0xff, 0, 0];
            let mut sent = 1;
            for i in 1..=120 {
                let t = at(base, 40 * i);
                if a.evaluate(t, region, 500) {
                    sent += 1;
                    a.delivered(t)
                }
            }
            assert!(sent <= 4, "{sent} frames before a new event");
            assert!(a.evaluate(at(base, 4840), [0, 0xff, 1, 0], 501));
            assert!(!a.evaluate(at(base, 4900), [0; 4], 0));
        }
    }
    #[test]
    fn motion_history_ages_and_idle_frames_are_never_emitted() {
        let base = Instant::now();
        let mut a = Activity::default();
        let region = [0, 0xff, 0, 0];
        assert!(a.evaluate(base, region, 500));
        a.delivered(base);
        assert!(!a.evaluate(at(base, 100), region, 500));
        assert!(!a.evaluate(at(base, 7500), [0; 4], 0));
        assert!(a.evaluate(at(base, 7800), region, 200));
        a.delivered(at(base, 7800));
        assert!(!a.evaluate(at(base, 7880), region, 200));
    }
}
