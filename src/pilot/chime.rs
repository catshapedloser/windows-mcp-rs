//! Proactive chime-in state machine (Wave 17, Item 86).
//!
//! Pure library (not wired into runtime): watches for a specific screen change
//! (a control appearing or disappearing, a progress word changing, or a window
//! title changing) and fires at most ONE proactive chime per watch unless the
//! owner explicitly re-arms it. Includes debounce (so a flicker never fires)
//! and cooldown (so Pilot cannot nag).

#![allow(dead_code)]

/// Named states of the proactive chime-in state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChimeState {
    /// No active watch.
    Idle,
    /// Actively observing frames for the configured trigger.
    Watching,
    /// Trigger confirmed and chime emitted (hard limit: 1 per watch).
    Fired,
    /// Cooldown window active after firing; re-arming is blocked until expired.
    Cooling,
}

/// Named transitions emitted by every state machine operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChimeTransition {
    /// Idle -> Watching.
    Arm,
    /// Watching -> Fired (condition held continuously through debounce_ms).
    ConfirmTrigger,
    /// Fired -> Cooling (chime delivered, enter anti-nag cooldown).
    BeginCooldown,
    /// Cooling -> Idle (cooldown elapsed; stays Idle until explicitly re-armed).
    CooldownExpired,
    /// Idle -> Watching via explicit owner re-arm after a prior watch completed.
    ReArm,
    /// Any active state -> Idle via explicit cancel.
    Cancel,
    /// No state change occurred.
    Stay,
}

/// What the chime watcher is listening for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchTrigger {
    /// Fires when a control whose name contains `name` (case-insensitive) appears.
    ControlAppears(String),
    /// Fires when a control whose name contains `name` (case-insensitive) disappears.
    ControlDisappears(String),
    /// Fires when the observed progress word changes from `baseline` to a different non-empty word.
    ProgressWordChanges { baseline: String },
    /// Fires when the window title changes from `baseline` to a different non-empty title.
    WindowTitleChanges { baseline: String },
}

/// Snapshot of the watched screen fed into `ChimeMachine::observe`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchSample {
    pub window_title: String,
    pub control_names: Vec<String>,
    pub progress_word: Option<String>,
}

/// Timing knobs for debounce and cooldown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChimeConfig {
    /// Condition must remain continuously true for at least this long to fire.
    pub debounce_ms: u64,
    /// Minimum quiet period after firing before a new watch may be armed.
    pub cooldown_ms: u64,
}

impl Default for ChimeConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 250,
            cooldown_ms: 5_000,
        }
    }
}

/// Outcome of a single `observe` / `arm` / `re_arm` / `cancel` step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChimeStep {
    pub from: ChimeState,
    pub to: ChimeState,
    pub transition: ChimeTransition,
    pub should_chime: bool,
    pub detail: Option<String>,
}

/// Explicit proactive chime-in state machine.
#[derive(Clone, Debug)]
pub struct ChimeMachine {
    cfg: ChimeConfig,
    state: ChimeState,
    trigger: Option<WatchTrigger>,
    /// Timestamp when the trigger condition first became true continuously.
    pending_since_ms: Option<u64>,
    /// Timestamp when cooldown ends.
    cooling_until_ms: Option<u64>,
    /// Total chimes emitted across the current armed watch (hard cap: 1).
    chimes_this_watch: u32,
    /// Whether this machine has previously fired a watch (distinguishes Arm vs ReArm).
    has_fired_before: bool,
}

impl ChimeMachine {
    pub fn new(cfg: ChimeConfig) -> Self {
        Self {
            cfg,
            state: ChimeState::Idle,
            trigger: None,
            pending_since_ms: None,
            cooling_until_ms: None,
            chimes_this_watch: 0,
            has_fired_before: false,
        }
    }

    pub fn state(&self) -> ChimeState {
        self.state
    }

    pub fn chimes_this_watch(&self) -> u32 {
        self.chimes_this_watch
    }

    /// Arms a new watch from `Idle` (or from `Cooling` once cooldown has elapsed).
    /// Refuses to arm if still inside `Cooling` or already `Watching`/`Fired`.
    pub fn arm(&mut self, trigger: WatchTrigger, now_ms: u64) -> ChimeStep {
        let from = self.state;
        if self.state == ChimeState::Cooling {
            if self.cooling_until_ms.is_some_and(|until| now_ms >= until) {
                self.state = ChimeState::Idle;
                self.cooling_until_ms = None;
            } else {
                return ChimeStep {
                    from,
                    to: self.state,
                    transition: ChimeTransition::Stay,
                    should_chime: false,
                    detail: Some("cooldown active".into()),
                };
            }
        }
        if self.state != ChimeState::Idle {
            return ChimeStep {
                from,
                to: self.state,
                transition: ChimeTransition::Stay,
                should_chime: false,
                detail: Some("watch already active".into()),
            };
        }

        let transition = if self.has_fired_before {
            ChimeTransition::ReArm
        } else {
            ChimeTransition::Arm
        };
        self.state = ChimeState::Watching;
        self.trigger = Some(trigger);
        self.pending_since_ms = None;
        self.chimes_this_watch = 0;
        ChimeStep {
            from,
            to: self.state,
            transition,
            should_chime: false,
            detail: None,
        }
    }

    /// Explicit alias for `arm` when the owner asks to watch again after a prior chime.
    pub fn re_arm(&mut self, trigger: WatchTrigger, now_ms: u64) -> ChimeStep {
        self.arm(trigger, now_ms)
    }

    /// Cancels any active watch or fired state and returns to `Idle`.
    pub fn cancel(&mut self) -> ChimeStep {
        let from = self.state;
        if from == ChimeState::Idle {
            return ChimeStep {
                from,
                to: ChimeState::Idle,
                transition: ChimeTransition::Stay,
                should_chime: false,
                detail: None,
            };
        }
        self.state = ChimeState::Idle;
        self.trigger = None;
        self.pending_since_ms = None;
        self.cooling_until_ms = None;
        ChimeStep {
            from,
            to: ChimeState::Idle,
            transition: ChimeTransition::Cancel,
            should_chime: false,
            detail: None,
        }
    }

    /// Acknowledges a `Fired` chime and transitions `Fired -> Cooling`.
    pub fn acknowledge_chime(&mut self, now_ms: u64) -> ChimeStep {
        let from = self.state;
        if from != ChimeState::Fired {
            return ChimeStep {
                from,
                to: self.state,
                transition: ChimeTransition::Stay,
                should_chime: false,
                detail: None,
            };
        }
        self.state = ChimeState::Cooling;
        self.cooling_until_ms = Some(now_ms.saturating_add(self.cfg.cooldown_ms));
        self.trigger = None;
        self.pending_since_ms = None;
        ChimeStep {
            from,
            to: ChimeState::Cooling,
            transition: ChimeTransition::BeginCooldown,
            should_chime: false,
            detail: None,
        }
    }

    /// Feeds one screen sample at `now_ms` into the state machine.
    pub fn observe(&mut self, sample: &WatchSample, now_ms: u64) -> ChimeStep {
        let from = self.state;
        match self.state {
            ChimeState::Idle => ChimeStep {
                from,
                to: ChimeState::Idle,
                transition: ChimeTransition::Stay,
                should_chime: false,
                detail: None,
            },
            ChimeState::Fired => {
                // Hard limit: never fire a second time while in Fired; auto-move to Cooling.
                self.acknowledge_chime(now_ms)
            }
            ChimeState::Cooling => {
                if self.cooling_until_ms.is_some_and(|until| now_ms >= until) {
                    self.state = ChimeState::Idle;
                    self.cooling_until_ms = None;
                    ChimeStep {
                        from,
                        to: ChimeState::Idle,
                        transition: ChimeTransition::CooldownExpired,
                        should_chime: false,
                        detail: None,
                    }
                } else {
                    ChimeStep {
                        from,
                        to: ChimeState::Cooling,
                        transition: ChimeTransition::Stay,
                        should_chime: false,
                        detail: None,
                    }
                }
            }
            ChimeState::Watching => {
                // Hard cap guard: one chime per watch, period.
                if self.chimes_this_watch >= 1 {
                    return ChimeStep {
                        from,
                        to: self.state,
                        transition: ChimeTransition::Stay,
                        should_chime: false,
                        detail: None,
                    };
                }
                let matched_detail = self.trigger.as_ref().and_then(|t| eval_trigger(t, sample));
                match matched_detail {
                    None => {
                        // Condition dropped before debounce finished: reset debounce timer.
                        self.pending_since_ms = None;
                        ChimeStep {
                            from,
                            to: ChimeState::Watching,
                            transition: ChimeTransition::Stay,
                            should_chime: false,
                            detail: None,
                        }
                    }
                    Some(detail) => {
                        let since = *self.pending_since_ms.get_or_insert(now_ms);
                        if now_ms.saturating_sub(since) >= self.cfg.debounce_ms {
                            self.state = ChimeState::Fired;
                            self.chimes_this_watch = 1;
                            self.has_fired_before = true;
                            self.pending_since_ms = None;
                            ChimeStep {
                                from,
                                to: ChimeState::Fired,
                                transition: ChimeTransition::ConfirmTrigger,
                                should_chime: true,
                                detail: Some(detail),
                            }
                        } else {
                            ChimeStep {
                                from,
                                to: ChimeState::Watching,
                                transition: ChimeTransition::Stay,
                                should_chime: false,
                                detail: None,
                            }
                        }
                    }
                }
            }
        }
    }

    /// Combines proactive watch-trigger observation with `UF-21` adaptive voice pacing so
    /// fired chimes choose between `SilentChimeOnly`, `TerseSpoken`, and never-silenced
    /// `UrgentSpokenAlert` for committing countdowns, errors, or ambiguities.
    pub fn observe_with_pacing(
        &mut self,
        sample: &WatchSample,
        ctx: &super::voice_pacing::PacingContext,
        arbiter: &mut super::voice_pacing::VoicePacingArbiter,
    ) -> (ChimeStep, Option<super::voice_pacing::PacingDirective>) {
        let step = self.observe(sample, ctx.now_ms);
        let urgent = ctx.safety == super::voice_pacing::SafetyClass::Committing
            || ctx.outcome_failed
            || ctx.ambiguous;
        if step.should_chime || urgent {
            let mut enriched = ctx.clone();
            if enriched.draft_message.trim().is_empty() {
                if let Some(ref detail) = step.detail {
                    enriched.draft_message = detail.clone();
                }
            }
            let dir = arbiter.decide(&enriched);
            (step, Some(dir))
        } else {
            (step, None)
        }
    }
}

fn has_control(names: &[String], needle: &str) -> bool {
    let want = needle.trim().to_ascii_lowercase();
    if want.is_empty() {
        return false;
    }
    names.iter().any(|n| n.to_ascii_lowercase().contains(&want))
}

fn eval_trigger(trigger: &WatchTrigger, sample: &WatchSample) -> Option<String> {
    match trigger {
        WatchTrigger::ControlAppears(name) => {
            has_control(&sample.control_names, name).then(|| format!("control appeared: {name}"))
        }
        WatchTrigger::ControlDisappears(name) => {
            (!has_control(&sample.control_names, name)).then(|| format!("control disappeared: {name}"))
        }
        WatchTrigger::ProgressWordChanges { baseline } => {
            let word = sample.progress_word.as_deref()?.trim();
            if !word.is_empty() && !word.eq_ignore_ascii_case(baseline.trim()) {
                Some(format!("progress changed: {word}"))
            } else {
                None
            }
        }
        WatchTrigger::WindowTitleChanges { baseline } => {
            let title = sample.window_title.trim();
            if !title.is_empty() && !title.eq_ignore_ascii_case(baseline.trim()) {
                Some(format!("window title changed: {title}"))
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_with_controls(names: &[&str]) -> WatchSample {
        WatchSample {
            window_title: "Build".into(),
            control_names: names.iter().map(|s| (*s).to_owned()).collect(),
            progress_word: None,
        }
    }

    #[test]
    fn flicker_does_not_fire() {
        let mut m = ChimeMachine::new(ChimeConfig { debounce_ms: 250, cooldown_ms: 5_000 });
        let arm = m.arm(WatchTrigger::ControlAppears("Continue".into()), 0);
        assert_eq!(arm.transition, ChimeTransition::Arm);
        assert_eq!(m.state(), ChimeState::Watching);

        // Appears for 100 ms, then vanishes at 150 ms: must NOT fire.
        let s1 = m.observe(&sample_with_controls(&["Continue"]), 100);
        assert!(!s1.should_chime && s1.to == ChimeState::Watching);
        let s2 = m.observe(&sample_with_controls(&["Loading"]), 150);
        assert!(!s2.should_chime && s2.to == ChimeState::Watching);

        // Flickers again briefly at 300 ms and drops at 450 ms: still must NOT fire.
        let s3 = m.observe(&sample_with_controls(&["Continue"]), 300);
        assert!(!s3.should_chime);
        let s4 = m.observe(&sample_with_controls(&["Loading"]), 450);
        assert!(!s4.should_chime);
        assert_eq!(m.state(), ChimeState::Watching);
        assert_eq!(m.chimes_this_watch(), 0);
    }

    #[test]
    fn slow_appear_fires_once_after_debounce() {
        let mut m = ChimeMachine::new(ChimeConfig { debounce_ms: 250, cooldown_ms: 5_000 });
        m.arm(WatchTrigger::ControlAppears("Ready".into()), 0);

        // Absent for 3 seconds.
        for t in (0..=3000).step_by(500) {
            let st = m.observe(&sample_with_controls(&["Working"]), t);
            assert!(!st.should_chime);
        }
        // Appears at 3200 ms; still debouncing at 3400 ms.
        assert!(!m.observe(&sample_with_controls(&["Ready"]), 3200).should_chime);
        assert!(!m.observe(&sample_with_controls(&["Ready"]), 3400).should_chime);

        // Held continuously at 3450 ms (250 ms elapsed): fires!
        let fired = m.observe(&sample_with_controls(&["Ready"]), 3450);
        assert!(fired.should_chime);
        assert_eq!(fired.from, ChimeState::Watching);
        assert_eq!(fired.to, ChimeState::Fired);
        assert_eq!(fired.transition, ChimeTransition::ConfirmTrigger);

        // Next observe transitions Fired -> Cooling and never chimes again.
        let cool = m.observe(&sample_with_controls(&["Ready"]), 3500);
        assert!(!cool.should_chime);
        assert_eq!(cool.to, ChimeState::Cooling);
        assert_eq!(cool.transition, ChimeTransition::BeginCooldown);
    }

    #[test]
    fn disappear_fires_once_and_never_nags_without_rearm() {
        let mut m = ChimeMachine::new(ChimeConfig { debounce_ms: 200, cooldown_ms: 1_000 });
        m.arm(WatchTrigger::ControlDisappears("Spinner".into()), 0);

        // Spinner still present.
        assert!(!m.observe(&sample_with_controls(&["Spinner"]), 100).should_chime);
        // Spinner disappears at 300 ms and stays gone at 500 ms.
        assert!(!m.observe(&sample_with_controls(&["Done"]), 300).should_chime);
        let fired = m.observe(&sample_with_controls(&["Done"]), 500);
        assert!(fired.should_chime);
        assert_eq!(fired.to, ChimeState::Fired);

        // Move through Cooling -> Idle without re-arming.
        assert_eq!(m.acknowledge_chime(500).transition, ChimeTransition::BeginCooldown);
        assert_eq!(m.observe(&sample_with_controls(&["Done"]), 1600).transition, ChimeTransition::CooldownExpired);
        assert_eq!(m.state(), ChimeState::Idle);

        // Even though Spinner is still gone, Idle never fires again unless re-armed.
        let idle_step = m.observe(&sample_with_controls(&["Done"]), 2000);
        assert!(!idle_step.should_chime);
        assert_eq!(idle_step.to, ChimeState::Idle);
    }

    #[test]
    fn progress_word_and_window_title_changes_fire() {
        let mut m = ChimeMachine::new(ChimeConfig { debounce_ms: 100, cooldown_ms: 500 });
        m.arm(WatchTrigger::ProgressWordChanges { baseline: "Building".into() }, 0);

        let building = WatchSample {
            window_title: "Xcode".into(),
            control_names: vec![],
            progress_word: Some("Building".into()),
        };
        let done = WatchSample {
            window_title: "Xcode".into(),
            control_names: vec![],
            progress_word: Some("Succeeded".into()),
        };
        assert!(!m.observe(&building, 50).should_chime);
        assert!(!m.observe(&done, 100).should_chime);
        assert!(m.observe(&done, 200).should_chime);

        // Finish cooldown and watch window title change.
        m.acknowledge_chime(200);
        assert_eq!(m.observe(&done, 700).transition, ChimeTransition::CooldownExpired);
        let re = m.re_arm(WatchTrigger::WindowTitleChanges { baseline: "Xcode".into() }, 700);
        assert_eq!(re.transition, ChimeTransition::ReArm);

        let renamed = WatchSample {
            window_title: "Xcode (Done)".into(),
            control_names: vec![],
            progress_word: None,
        };
        assert!(!m.observe(&renamed, 800).should_chime);
        let fired = m.observe(&renamed, 900);
        assert!(fired.should_chime);
        assert_eq!(fired.transition, ChimeTransition::ConfirmTrigger);
    }

    #[test]
    fn cooldown_blocks_rearm_until_expired_then_rearm_fires() {
        let mut m = ChimeMachine::new(ChimeConfig { debounce_ms: 100, cooldown_ms: 2_000 });
        m.arm(WatchTrigger::ControlAppears("Deploy".into()), 0);
        m.observe(&sample_with_controls(&["Deploy"]), 100);
        assert!(m.observe(&sample_with_controls(&["Deploy"]), 200).should_chime);
        m.acknowledge_chime(200);
        assert_eq!(m.state(), ChimeState::Cooling);

        // Attempt to re-arm during cooldown (at 1000 ms < 2200 ms): blocked.
        let blocked = m.re_arm(WatchTrigger::ControlAppears("Deploy".into()), 1000);
        assert_eq!(blocked.transition, ChimeTransition::Stay);
        assert_eq!(m.state(), ChimeState::Cooling);

        // Once cooldown has elapsed (at 2200 ms), re-arm succeeds and can fire once more.
        let rearmed = m.re_arm(WatchTrigger::ControlAppears("Deploy".into()), 2200);
        assert_eq!(rearmed.transition, ChimeTransition::ReArm);
        assert_eq!(m.state(), ChimeState::Watching);
        assert!(!m.observe(&sample_with_controls(&["Deploy"]), 2300).should_chime);
        assert!(m.observe(&sample_with_controls(&["Deploy"]), 2400).should_chime);
    }

    #[test]
    fn observe_with_pacing_applies_silent_chime_under_media_and_speaks_urgent_alerts() {
        use super::super::voice_pacing::{PacingContext, PacingDirective, SafetyClass, VoicePacingArbiter};

        let mut m = ChimeMachine::new(ChimeConfig { debounce_ms: 100, cooldown_ms: 1_000 });
        let mut arb = VoicePacingArbiter::default();
        m.arm(WatchTrigger::ControlAppears("Build Ready".into()), 0);

        let mut ctx = PacingContext {
            now_ms: 100,
            safety: SafetyClass::Free,
            outcome_failed: false,
            ambiguous: false,
            media_playing: true,
            focus_quiet_mode: false,
            gap_since_last_cmd_ms: 10_000,
            user_words_per_min: 120,
            is_goal_milestone: false,
            countdown_s: None,
            draft_message: String::new(),
        };
        let (s1, d1) = m.observe_with_pacing(&sample_with_controls(&["Build Ready"]), &ctx, &mut arb);
        assert!(!s1.should_chime && d1.is_none());

        ctx.now_ms = 250;
        let (s2, d2) = m.observe_with_pacing(&sample_with_controls(&["Build Ready"]), &ctx, &mut arb);
        assert!(s2.should_chime);
        assert_eq!(
            d2,
            Some(PacingDirective::SilentChimeOnly {
                reason: "media_playing_non_urgent"
            })
        );

        ctx.now_ms = 300;
        ctx.safety = SafetyClass::Committing;
        ctx.focus_quiet_mode = true;
        ctx.countdown_s = Some(5);
        ctx.draft_message = "Publishing release in 5 seconds. Say stop to cancel.".into();
        let (_, d3) = m.observe_with_pacing(&sample_with_controls(&["Build Ready"]), &ctx, &mut arb);
        assert!(matches!(
            d3,
            Some(PacingDirective::UrgentSpokenAlert { countdown_s: Some(5), .. })
        ));
    }
}
