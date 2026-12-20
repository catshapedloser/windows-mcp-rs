//! Variable-Order N-Gram Next-Step Anticipator & Strictly-Free Pre-Aim Cache (`AF-18`).
//!
//! Pairs with `src/pilot/routes.rs` and `src/pilot/moves.rs` to warm step `k+1`
//! read-only AX outlines / anchors while step `k` is still decoding:
//! - Variable-order (`1..=3`) longest-match-first n-gram prediction with exponential
//!   recency decay and miss rejection penalty.
//! - Strict higher-order ownership: once an exact higher-order context has suffered
//!   misses or holds enough ambiguous observations, the predictor refuses contaminated
//!   backoff to lower-order n-grams from unrelated branches.
//! - Sticky irreversibility invariant: once a target has ever been observed as
//!   `Committing`, `needs_countdown_on_confirm` stays `true` permanently and the
//!   anticipator NEVER permits speculative mutations (strictly read-only `PrefetchFree`).

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StepKey {
    pub app: String,
    pub role: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AnticipateAction {
    /// Strictly read-only prefetch hint (never executes speculative clicks or types).
    PrefetchFree {
        next: StepKey,
        confidence: f64,
        order: usize,
        needs_countdown_on_confirm: bool,
    },
    /// Confidence too low, ambiguous, or higher-order context contaminated by misses.
    NoPrefetch,
}

#[derive(Clone, Copy, Debug)]
pub struct AnticipatorCfg {
    pub max_order: usize,
    pub prefetch_threshold: f64,
    pub min_weight: f64,
    pub half_life_s: f64,
    pub session_gap_s: u64,
    pub miss_penalty: f64,
}

impl Default for AnticipatorCfg {
    fn default() -> Self {
        Self {
            max_order: 3,
            prefetch_threshold: 0.72,
            min_weight: 2.0,
            half_life_s: 86_400.0,
            session_gap_s: 300,
            miss_penalty: 0.45,
        }
    }
}

#[derive(Clone, Debug)]
struct EdgeStat {
    weight: f64,
    last_s: u64,
    sticky_committing: bool,
    misses: u32,
}

pub struct StepAnticipator {
    cfg: AnticipatorCfg,
    ctx: VecDeque<StepKey>,
    last_ts_s: Option<u64>,
    table: HashMap<Vec<StepKey>, HashMap<StepKey, EdgeStat>>,
}

impl StepAnticipator {
    pub fn new(cfg: AnticipatorCfg) -> Self {
        Self {
            cfg,
            ctx: VecDeque::with_capacity(cfg.max_order + 1),
            last_ts_s: None,
            table: HashMap::new(),
        }
    }

    pub fn observe(&mut self, key: StepKey, safety: SafetyClass, now_s: u64) {
        if let Some(prev) = self.last_ts_s {
            if now_s.saturating_sub(prev) > self.cfg.session_gap_s {
                self.ctx.clear();
            }
        }
        let max_k = self.ctx.len().min(self.cfg.max_order);
        for order in 1..=max_k {
            let start = self.ctx.len() - order;
            let gram: Vec<StepKey> = self.ctx.iter().skip(start).cloned().collect();
            let entry = self
                .table
                .entry(gram)
                .or_default()
                .entry(key.clone())
                .or_insert(EdgeStat {
                    weight: 0.0,
                    last_s: now_s,
                    sticky_committing: safety == SafetyClass::Committing,
                    misses: 0,
                });
            let decayed = decay(entry.weight, entry.last_s, now_s, self.cfg.half_life_s);
            entry.weight = decayed + 1.0;
            entry.last_s = now_s;
            if safety == SafetyClass::Committing {
                entry.sticky_committing = true;
            }
        }
        if self.ctx.len() == self.cfg.max_order {
            self.ctx.pop_front();
        }
        self.ctx.push_back(key);
        self.last_ts_s = Some(now_s);
    }

    pub fn penalize_miss(&mut self, predicted: &StepKey, now_s: u64) {
        let max_k = self.ctx.len().min(self.cfg.max_order);
        for order in 1..=max_k {
            let start = self.ctx.len() - order;
            let gram: Vec<StepKey> = self.ctx.iter().skip(start).cloned().collect();
            if let Some(map) = self.table.get_mut(&gram) {
                if let Some(st) = map.get_mut(predicted) {
                    let decayed = decay(st.weight, st.last_s, now_s, self.cfg.half_life_s);
                    st.weight = (decayed * (1.0 - self.cfg.miss_penalty)).max(0.0);
                    st.misses = st.misses.saturating_add(1);
                    st.last_s = now_s;
                }
            }
        }
    }

    /// Predicts next step from highest matching order down to 1 with strict
    /// higher-order ownership and sticky committing preservation.
    pub fn predict(&self, now_s: u64) -> AnticipateAction {
        let max_k = self.ctx.len().min(self.cfg.max_order);
        for order in (1..=max_k).rev() {
            let start = self.ctx.len() - order;
            let gram: Vec<StepKey> = self.ctx.iter().skip(start).cloned().collect();
            let Some(nexts) = self.table.get(&gram) else {
                continue;
            };
            let mut total = 0.0;
            let mut has_misses = false;
            let mut best: Option<(&StepKey, f64, bool)> = None;
            for (k, st) in nexts {
                if st.misses > 0 {
                    has_misses = true;
                }
                let w = decay(st.weight, st.last_s, now_s, self.cfg.half_life_s);
                total += w;
                if best.is_none() || w > best.unwrap().1 {
                    best = Some((k, w, st.sticky_committing));
                }
            }
            if total < self.cfg.min_weight {
                if has_misses {
                    return AnticipateAction::NoPrefetch;
                }
                continue;
            }
            if let Some((k, w, sticky_commit)) = best {
                let conf = w / total;
                if conf >= self.cfg.prefetch_threshold {
                    return AnticipateAction::PrefetchFree {
                        next: k.clone(),
                        confidence: conf,
                        order,
                        needs_countdown_on_confirm: sticky_commit,
                    };
                }
                return AnticipateAction::NoPrefetch;
            }
        }
        AnticipateAction::NoPrefetch
    }
}

fn decay(w: f64, last_s: u64, now_s: u64, half_life_s: f64) -> f64 {
    if w <= 0.0 || now_s <= last_s || half_life_s <= 0.0 {
        return w;
    }
    let dt = (now_s - last_s) as f64;
    w * (0.5_f64).powf(dt / half_life_s)
}

pub fn global_anticipator() -> &'static Mutex<StepAnticipator> {
    static ANT: OnceLock<Mutex<StepAnticipator>> = OnceLock::new();
    ANT.get_or_init(|| Mutex::new(StepAnticipator::new(AnticipatorCfg::default())))
}

pub fn penalize_miss_global(predicted: &StepKey, now_s: u64) {
    if let Ok(mut ant) = global_anticipator().lock() {
        ant.penalize_miss(predicted, now_s);
    }
}

/// Predicts the next strictly read-only step from the global n-gram anticipator
/// and populates `AF-27` `SpeculativePrewarmCache` while preserving sticky
/// `needs_countdown_on_confirm` and guarding against generation races.
pub fn predict_and_prewarm_global(
    window_sig: &str,
    ring_seq: u64,
    anchor_pt: Option<(i32, i32)>,
    compact_outline: &str,
    now_ms: u64,
) -> AnticipateAction {
    let captured_gen = super::prewarm_cache::global_prewarm_cache()
        .lock()
        .map(|c| c.generation())
        .unwrap_or(0);
    let action = global_anticipator()
        .lock()
        .map(|ant| ant.predict(now_ms / 1000))
        .unwrap_or(AnticipateAction::NoPrefetch);
    if let AnticipateAction::PrefetchFree {
        ref next,
        needs_countdown_on_confirm,
        ..
    } = action
    {
        let _ = super::prewarm_cache::warm_predicted_next(
            super::prewarm_cache::PrewarmKey {
                app: next.app.clone(),
                role: next.role.clone(),
                name: next.name.clone(),
            },
            window_sig.to_owned(),
            ring_seq,
            captured_gen,
            needs_countdown_on_confirm,
            anchor_pt,
            compact_outline.to_owned(),
            now_ms,
        );
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sk(name: &str) -> StepKey {
        StepKey {
            app: "BillingApp".into(),
            role: "button".into(),
            name: name.into(),
        }
    }

    #[test]
    fn higher_order_context_disambiguates_sticky_committing_and_refuses_contaminated_backoff() {
        let mut ant = StepAnticipator::new(AnticipatorCfg::default());
        let mut t = 1_000u64;
        for run in 0..3 {
            ant.observe(sk("Invoices"), SafetyClass::Undoable, t);
            ant.observe(sk("Export"), SafetyClass::Undoable, t + 1);
            let sc = if run == 0 {
                SafetyClass::Committing
            } else {
                SafetyClass::Undoable
            };
            ant.observe(sk("ConfirmSend"), sc, t + 2);
            t += 500;
        }
        for _ in 0..3 {
            ant.observe(sk("Settings"), SafetyClass::Undoable, t);
            ant.observe(sk("Export"), SafetyClass::Undoable, t + 1);
            ant.observe(sk("SaveLocal"), SafetyClass::Undoable, t + 2);
            t += 500;
        }

        ant.observe(sk("Invoices"), SafetyClass::Undoable, t);
        ant.observe(sk("Export"), SafetyClass::Undoable, t + 1);
        match ant.predict(t + 2) {
            AnticipateAction::PrefetchFree {
                next,
                confidence,
                order,
                needs_countdown_on_confirm,
            } => {
                assert_eq!(next, sk("ConfirmSend"));
                assert_eq!(order, 2);
                assert!(confidence > 0.95);
                assert!(needs_countdown_on_confirm);
            }
            other => panic!("expected PrefetchFree(ConfirmSend), got {other:?}"),
        }

        t += 500;
        ant.observe(sk("Settings"), SafetyClass::Undoable, t);
        ant.observe(sk("Export"), SafetyClass::Undoable, t + 1);
        match ant.predict(t + 2) {
            AnticipateAction::PrefetchFree {
                next,
                order,
                needs_countdown_on_confirm,
                ..
            } => {
                assert_eq!(next, sk("SaveLocal"));
                assert_eq!(order, 2);
                assert!(!needs_countdown_on_confirm);
            }
            other => panic!("expected PrefetchFree(SaveLocal), got {other:?}"),
        }

        // Repeated misses on [Settings, Export] -> SaveLocal must NOT contaminate backoff into ConfirmSend!
        for _ in 0..3 {
            ant.penalize_miss(&sk("SaveLocal"), t + 3);
        }
        assert_eq!(ant.predict(t + 4), AnticipateAction::NoPrefetch);
    }
}
