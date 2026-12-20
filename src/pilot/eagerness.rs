//! Voice end-of-phrase eagerness table (Wave 17, Item 87).
//!
//! Pure library (not wired into runtime), kept as a plain const table so it
//! ports 1:1 to Swift without drift. Scales the five voice end-of-phrase waits:
//! - Medium (today's baseline): 6.0 s trailing off, 2.0 s incomplete, 0.7 s fast ear,
//!   1.3 s after punctuation, 1.8 s otherwise.
//! - High: snappier on complete phrases, clamped so trailing-off speech never drops
//!   below 5.0 s (and fast ear never drops below 0.45 s).
//! - Low: more patient on every bucket, clamped so no wait ever exceeds 8.0 s.

#![allow(dead_code)]

/// Owner-configurable voice responsiveness level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Eagerness {
    Low,
    #[default]
    Medium,
    High,
}

/// Which end-of-phrase bucket the current partial utterance falls into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhraseKind {
    /// Incomplete sentence whose prosody or wording is trailing off (e.g. "and then...").
    TrailingOff,
    /// Incomplete clause without trailing-off pause.
    Incomplete,
    /// Fast-ear early launch bucket.
    FastEar,
    /// Utterance ends with terminal punctuation (., ?, !).
    AfterPunctuation,
    /// All other utterances.
    Default,
}

/// Plain millisecond wait table for one `Eagerness` level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhraseWaits {
    pub trailing_off_ms: u64,
    pub incomplete_ms: u64,
    pub fast_ear_ms: u64,
    pub after_punctuation_ms: u64,
    pub default_ms: u64,
}

impl PhraseWaits {
    pub const fn get(self, kind: PhraseKind) -> u64 {
        match kind {
            PhraseKind::TrailingOff => self.trailing_off_ms,
            PhraseKind::Incomplete => self.incomplete_ms,
            PhraseKind::FastEar => self.fast_ear_ms,
            PhraseKind::AfterPunctuation => self.after_punctuation_ms,
            PhraseKind::Default => self.default_ms,
        }
    }
}

/// Hard safety bounds enforced across the table.
pub const HIGH_TRAILING_OFF_FLOOR_MS: u64 = 5_000;
pub const HIGH_FAST_EAR_FLOOR_MS: u64 = 450;
pub const LOW_MAX_WAIT_MS: u64 = 8_000;

/// Plain const table indexed by `[Low, Medium, High]` for direct Swift porting.
pub const EAGERNESS_TABLE: [(Eagerness, PhraseWaits); 3] = [
    (
        Eagerness::Low,
        PhraseWaits {
            // 6000 * 1.35 = 8100 -> clamped to 8000 ms (never waits past 8 s).
            trailing_off_ms: 8_000,
            // 2000 * 1.35 = 2700 ms.
            incomplete_ms: 2_700,
            // 700 * 1.35 = 945 -> 950 ms.
            fast_ear_ms: 950,
            // 1300 * 1.35 = 1755 -> 1750 ms.
            after_punctuation_ms: 1_750,
            // 1800 * 1.35 = 2430 -> 2450 ms.
            default_ms: 2_450,
        },
    ),
    (
        Eagerness::Medium,
        PhraseWaits {
            trailing_off_ms: 6_000,
            incomplete_ms: 2_000,
            fast_ear_ms: 700,
            after_punctuation_ms: 1_300,
            default_ms: 1_800,
        },
    ),
    (
        Eagerness::High,
        PhraseWaits {
            // 6000 * 0.70 = 4200 -> clamped up to 5000 ms (never cuts a trailing-off sentence).
            trailing_off_ms: 5_000,
            // 2000 * 0.75 = 1500 ms.
            incomplete_ms: 1_500,
            // 700 * 0.70 = 490 -> 500 ms (above 450 ms floor).
            fast_ear_ms: 500,
            // 1300 * 0.70 = 910 -> 900 ms.
            after_punctuation_ms: 900,
            // 1800 * 0.70 = 1260 -> 1250 ms.
            default_ms: 1_250,
        },
    ),
];

/// Returns the plain wait table row for `level`.
pub const fn waits(level: Eagerness) -> PhraseWaits {
    match level {
        Eagerness::Low => EAGERNESS_TABLE[0].1,
        Eagerness::Medium => EAGERNESS_TABLE[1].1,
        Eagerness::High => EAGERNESS_TABLE[2].1,
    }
}

/// Convenience lookup for one `(Eagerness, PhraseKind)` cell in milliseconds.
pub const fn wait_ms(level: Eagerness, kind: PhraseKind) -> u64 {
    waits(level).get(kind)
}

/// Clamps an adaptive endpointing soft-hold recommendation from `AF-36`
/// strictly between `HIGH_FAST_EAR_FLOOR_MS` (450 ms) and 1200 ms.
pub const fn clamped_adaptive_hold_ms(suggested_ms: u64) -> u64 {
    if suggested_ms < HIGH_FAST_EAR_FLOOR_MS {
        HIGH_FAST_EAR_FLOOR_MS
    } else if suggested_ms > 1_200 {
        1_200
    } else {
        suggested_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_KINDS: [PhraseKind; 5] = [
        PhraseKind::TrailingOff,
        PhraseKind::Incomplete,
        PhraseKind::FastEar,
        PhraseKind::AfterPunctuation,
        PhraseKind::Default,
    ];

    #[test]
    fn medium_matches_current_shipping_baseline() {
        let m = waits(Eagerness::Medium);
        assert_eq!(m.trailing_off_ms, 6_000);
        assert_eq!(m.incomplete_ms, 2_000);
        assert_eq!(m.fast_ear_ms, 700);
        assert_eq!(m.after_punctuation_ms, 1_300);
        assert_eq!(m.default_ms, 1_800);
    }

    #[test]
    fn high_never_cuts_trailing_off_and_respects_fast_ear_floor() {
        let h = waits(Eagerness::High);
        assert!(h.trailing_off_ms >= HIGH_TRAILING_OFF_FLOOR_MS);
        assert!(h.fast_ear_ms >= HIGH_FAST_EAR_FLOOR_MS);
        assert_eq!(h.trailing_off_ms, 5_000);
        assert_eq!(h.after_punctuation_ms, 900);
        assert_eq!(h.default_ms, 1_250);
    }

    #[test]
    fn low_never_waits_past_eight_seconds() {
        for kind in ALL_KINDS {
            let ms = wait_ms(Eagerness::Low, kind);
            assert!(ms <= LOW_MAX_WAIT_MS, "{kind:?} exceeded 8 s: {ms} ms");
        }
        assert_eq!(wait_ms(Eagerness::Low, PhraseKind::TrailingOff), 8_000);
    }

    #[test]
    fn table_is_strictly_monotonic_from_high_to_medium_to_low() {
        for kind in ALL_KINDS {
            let hi = wait_ms(Eagerness::High, kind);
            let med = wait_ms(Eagerness::Medium, kind);
            let lo = wait_ms(Eagerness::Low, kind);
            assert!(hi < med && med < lo, "{kind:?}: expected {hi} < {med} < {lo}");
        }
    }
}
