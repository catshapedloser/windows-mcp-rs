//! Adaptive Zero-Alloc 8x8 Tile-Hash Settle & Spinner-Mask Gate (`AF-17`).
//!
//! Replaces fixed `400-500 ms` `SHORTCUT_SETTLE` / `CLICK_SETTLE` waits with a
//! deterministic zero-allocation 64-tile stability & periodic-oscillator detector:
//! - Static UI settles in `50-90 ms` (~5x faster than fixed 400-500 ms sleeps).
//! - Non-cyclic localized updates (1-tile status toasts/buttons) reset stasis
//!   cleanly and wait for real settling before declaring `Ready`.
//! - Blinking text carets / loading spinners confined to `<= 2` periodic tiles
//!   are detected via a 4-frame per-tile cycle history and automatically masked
//!   via a 64-bit bitmask so Pilot never hangs until `max_wait_ms`.
//! - Real whole-window transitions (`> 2` changing tiles) hold until painting
//!   genuinely finishes (or `max_wait_ms` ceiling is reached).

#![forbid(unsafe_code)]

pub const TILES: usize = 64;
const HIST: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleReason {
    FullStasis,
    OscillatorMasked { masked_tiles: usize },
    MaxWaitTimeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleDecision {
    Wait { changed_tiles: usize, elapsed_ms: u64 },
    Ready { reason: SettleReason, wait_ms: u64 },
}

#[derive(Clone, Copy, Debug)]
pub struct IdleGateConfig {
    pub min_wait_ms: u64,
    pub quiet_window_ms: u64,
    pub max_wait_ms: u64,
    pub max_oscillator_tiles: usize,
}

impl Default for IdleGateConfig {
    fn default() -> Self {
        Self {
            min_wait_ms: 40,
            quiet_window_ms: 50,
            max_wait_ms: 500,
            max_oscillator_tiles: 2,
        }
    }
}

impl IdleGateConfig {
    #[allow(dead_code)]
    pub const fn click_settle() -> Self {
        Self {
            min_wait_ms: 40,
            quiet_window_ms: 50,
            max_wait_ms: 500,
            max_oscillator_tiles: 2,
        }
    }

    #[allow(dead_code)]
    pub const fn shortcut_settle() -> Self {
        Self {
            min_wait_ms: 35,
            quiet_window_ms: 45,
            max_wait_ms: 400,
            max_oscillator_tiles: 2,
        }
    }
}

/// Zero-allocation stack-resident 8x8 tile-hash settle gate.
pub struct AdaptiveIdleGate {
    cfg: IdleGateConfig,
    start_ms: u64,
    last_major_change_ms: u64,
    has_prev: bool,
    prev_tiles: [u64; TILES],
    prev_ax: u64,
    hist: [[u64; HIST]; TILES],
    hist_len: [u8; TILES],
    hist_pos: [u8; TILES],
    osc_mask: u64,
}

impl AdaptiveIdleGate {
    pub const fn new(cfg: IdleGateConfig) -> Self {
        Self {
            cfg,
            start_ms: 0,
            last_major_change_ms: 0,
            has_prev: false,
            prev_tiles: [0; TILES],
            prev_ax: 0,
            hist: [[0; HIST]; TILES],
            hist_len: [0; TILES],
            hist_pos: [0; TILES],
            osc_mask: 0,
        }
    }

    pub fn begin(&mut self, start_ms: u64) {
        self.start_ms = start_ms;
        self.last_major_change_ms = start_ms;
        self.has_prev = false;
        self.osc_mask = 0;
        self.hist_len = [0; TILES];
        self.hist_pos = [0; TILES];
    }

    /// Zero-allocation tile-hash observation step.
    pub fn observe(
        &mut self,
        ts_ms: u64,
        tiles: &[u64; TILES],
        ax_hash: u64,
        ax_busy: bool,
    ) -> SettleDecision {
        let elapsed = ts_ms.saturating_sub(self.start_ms);
        if elapsed >= self.cfg.max_wait_ms {
            return SettleDecision::Ready {
                reason: SettleReason::MaxWaitTimeout,
                wait_ms: elapsed,
            };
        }
        if !self.has_prev {
            self.has_prev = true;
            self.prev_tiles = *tiles;
            self.prev_ax = ax_hash;
            for i in 0..TILES {
                self.hist[i][0] = tiles[i];
                self.hist_len[i] = 1;
                self.hist_pos[i] = 1;
            }
            return SettleDecision::Wait {
                changed_tiles: TILES,
                elapsed_ms: elapsed,
            };
        }

        let ax_changed = ax_hash != self.prev_ax;
        self.prev_ax = ax_hash;

        let mut changed_mask = 0u64;
        let mut newly_cyclic_mask = 0u64;
        for i in 0..TILES {
            let cur = tiles[i];
            if cur != self.prev_tiles[i] {
                changed_mask |= 1u64 << i;
                let len = self.hist_len[i] as usize;
                for k in 0..len {
                    if self.hist[i][k] == cur {
                        newly_cyclic_mask |= 1u64 << i;
                        break;
                    }
                }
                let pos = self.hist_pos[i] as usize;
                self.hist[i][pos] = cur;
                self.hist_pos[i] = ((pos + 1) % HIST) as u8;
                if self.hist_len[i] < HIST as u8 {
                    self.hist_len[i] += 1;
                }
                self.prev_tiles[i] = cur;
            }
        }

        let changed_total = changed_mask.count_ones() as usize;
        if newly_cyclic_mask != 0 && changed_total <= self.cfg.max_oscillator_tiles {
            let candidate = self.osc_mask | newly_cyclic_mask;
            if (candidate.count_ones() as usize) <= self.cfg.max_oscillator_tiles {
                self.osc_mask = candidate;
            }
        }

        let unmasked_changed = (changed_mask & !self.osc_mask).count_ones() as usize;
        if unmasked_changed > 0 || ax_changed || ax_busy {
            self.last_major_change_ms = ts_ms;
        }

        if ax_busy {
            return SettleDecision::Wait {
                changed_tiles: changed_total,
                elapsed_ms: elapsed,
            };
        }

        let quiet_for = ts_ms.saturating_sub(self.last_major_change_ms);
        if elapsed >= self.cfg.min_wait_ms
            && quiet_for >= self.cfg.quiet_window_ms
            && unmasked_changed == 0
        {
            let masked = self.osc_mask.count_ones() as usize;
            let reason = if masked > 0 {
                SettleReason::OscillatorMasked {
                    masked_tiles: masked,
                }
            } else {
                SettleReason::FullStasis
            };
            return SettleDecision::Ready {
                reason,
                wait_ms: elapsed,
            };
        }

        SettleDecision::Wait {
            changed_tiles: unmasked_changed.max(changed_total),
            elapsed_ms: elapsed,
        }
    }
}

/// Computes a zero-allocation 8x8 tile FNV-1a digest over a BGRA pixel buffer.
/// Samples up to 8x8 pixels per tile so even 4K frames hash in microseconds.
#[allow(dead_code)]
pub fn hash_bgra_tiles_8x8(bgra: &[u8], width: usize, height: usize) -> [u64; TILES] {
    let mut out = [0xcbf2_9ce4_8422_2325u64; TILES];
    if width == 0 || height == 0 || bgra.len() < width.saturating_mul(height).saturating_mul(4) {
        return out;
    }
    for ty in 0..8usize {
        let y0 = (ty * height) / 8;
        let y1 = (((ty + 1) * height) / 8).max(y0 + 1).min(height);
        let y_step = ((y1 - y0) / 8).max(1);
        for tx in 0..8usize {
            let x0 = (tx * width) / 8;
            let x1 = (((tx + 1) * width) / 8).max(x0 + 1).min(width);
            let x_step = ((x1 - x0) / 8).max(1);
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            let mut y = y0;
            while y < y1 {
                let row = y * width;
                let mut x = x0;
                while x < x1 {
                    let off = (row + x) * 4;
                    let px = u32::from_le_bytes([
                        bgra[off] & 0xFC,
                        bgra[off + 1] & 0xFC,
                        bgra[off + 2] & 0xFC,
                        0,
                    ]);
                    h ^= u64::from(px);
                    h = h.wrapping_mul(0x0000_0100_0000_01B3);
                    x += x_step;
                }
                y += y_step;
            }
            out[ty * 8 + tx] = h;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_click_settles_fast_and_non_cyclic_toast_still_waits() {
        let mut gate = AdaptiveIdleGate::new(IdleGateConfig::click_settle());
        gate.begin(0);
        let static_tiles = [42u64; TILES];
        assert!(matches!(
            gate.observe(0, &static_tiles, 1, false),
            SettleDecision::Wait { .. }
        ));
        assert!(matches!(
            gate.observe(30, &static_tiles, 1, false),
            SettleDecision::Wait { .. }
        ));
        assert_eq!(
            gate.observe(60, &static_tiles, 1, false),
            SettleDecision::Ready {
                reason: SettleReason::FullStasis,
                wait_ms: 60
            }
        );

        // Non-cyclic single-tile toast update must NOT prematurely declare Ready!
        gate.begin(0);
        let mut frame = [42u64; TILES];
        let _ = gate.observe(0, &frame, 1, false);
        frame[5] = 101;
        assert!(matches!(
            gate.observe(50, &frame, 1, false),
            SettleDecision::Wait {
                changed_tiles: 1,
                ..
            }
        ));
        frame[5] = 102;
        assert!(matches!(
            gate.observe(70, &frame, 1, false),
            SettleDecision::Wait {
                changed_tiles: 1,
                ..
            }
        ));
        assert_eq!(
            gate.observe(120, &frame, 1, false),
            SettleDecision::Ready {
                reason: SettleReason::FullStasis,
                wait_ms: 120
            }
        );
    }

    #[test]
    fn blinking_caret_is_masked_and_page_transition_holds_until_done() {
        let mut gate = AdaptiveIdleGate::new(IdleGateConfig::click_settle());
        gate.begin(0);
        let mut t_on = [42u64; TILES];
        let mut t_off = [42u64; TILES];
        t_on[12] = 100;
        t_off[12] = 200;
        let _ = gate.observe(0, &t_on, 1, false);
        assert!(matches!(
            gate.observe(25, &t_off, 1, false),
            SettleDecision::Wait { .. }
        ));
        // Repeats 100 at t=50 -> masked as localized oscillator; quiet since t=25 -> Ready at t=75!
        let _ = gate.observe(50, &t_on, 1, false);
        assert_eq!(
            gate.observe(75, &t_off, 1, false),
            SettleDecision::Ready {
                reason: SettleReason::OscillatorMasked { masked_tiles: 1 },
                wait_ms: 75
            }
        );

        // Multi-tile page transition holds cleanly until repaint finishes.
        gate.begin(0);
        let mut frame = [1u64; TILES];
        let _ = gate.observe(0, &frame, 1, false);
        for step in 1..=4u64 {
            for i in 0..20 {
                frame[i] = step * 100 + i as u64;
            }
            assert!(matches!(
                gate.observe(step * 30, &frame, step, false),
                SettleDecision::Wait { .. }
            ));
        }
        assert_eq!(
            gate.observe(175, &frame, 4, false),
            SettleDecision::Ready {
                reason: SettleReason::FullStasis,
                wait_ms: 175
            }
        );
    }

    #[test]
    fn hash_bgra_tiles_8x8_isolates_single_tile_mutation() {
        let (w, h) = (64usize, 64usize);
        let base = vec![120u8; w * h * 4];
        let mut mutated = base.clone();
        // Mutate pixel inside tile (tx=3, ty=2) -> tile index 2*8 + 3 = 19.
        let off = (18 * w + 26) * 4;
        mutated[off] = 240;
        mutated[off + 1] = 20;
        let h0 = hash_bgra_tiles_8x8(&base, w, h);
        let h1 = hash_bgra_tiles_8x8(&mutated, w, h);
        let changed: Vec<usize> = (0..TILES).filter(|&i| h0[i] != h1[i]).collect();
        assert_eq!(changed, vec![19]);
    }
}
