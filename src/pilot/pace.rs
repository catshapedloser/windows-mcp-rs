//! When new words reach a model that is already working.
//!
//! Sending them at once makes the provider drop the step it is writing and
//! start over. A step that has only just begun costs nothing to restart. A long
//! one would be written again for every few words said, and never land. Those
//! words wait for the step to finish.

use std::time::{Duration, Instant};

/// How long a step can have run and still be cheap to restart.
pub(super) const FRESH: Duration = Duration::from_secs(3);

pub(super) struct Pace<T> {
    began: Instant,
    waiting: Option<T>,
    due: bool,
}

impl<T> Pace<T> {
    pub fn new(now: Instant) -> Self {
        Self { began: now, waiting: None, due: false }
    }

    /// The model was just given something, so it is starting a step.
    pub fn stepped(&mut self, now: Instant) {
        self.began = now;
    }

    /// Whether these words only take back what was just asked.
    pub fn takes_back(words: &str) -> bool {
        let said = words.trim().trim_end_matches(['.', '!']).to_ascii_lowercase();
        matches!(said.as_str(), "never mind" | "nevermind" | "cancel that" | "drop that" | "forget that" | "forget it")
    }

    /// Words that arrive now should wait.
    pub fn holds(&self, now: Instant) -> bool {
        now.duration_since(self.began) >= FRESH
    }

    pub fn waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// Keeps the words. `join` adds newer ones to those already waiting.
    pub fn hold(&mut self, words: T, join: impl FnOnce(T, T) -> T) {
        self.waiting = Some(match self.waiting.take() {
            Some(first) => join(first, words),
            None => words,
        });
    }

    /// Takes back the words still waiting, so they never run.
    pub fn drop_waiting(&mut self) -> bool {
        self.due = false;
        self.waiting.take().is_some()
    }

    /// The step the words were waiting on has finished.
    pub fn landed(&mut self, now: Instant) {
        self.began = now;
        self.due = self.waiting.is_some();
    }

    /// The words, once their step has finished or nothing is running.
    pub fn release(&mut self, idle: bool) -> Option<T> {
        if !self.due && !idle {
            return None;
        }
        self.due = false;
        self.waiting.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(a: String, b: String) -> String {
        format!("{a} {b}")
    }

    #[test]
    fn a_young_step_is_restarted_and_a_long_one_finishes_first() {
        let start = Instant::now();
        let mut pace = Pace::<String>::new(start);
        assert!(!pace.holds(start + Duration::from_secs(1)));
        assert!(pace.holds(start + Duration::from_secs(10)));
        pace.hold("open it".into(), join);
        pace.hold("in Safari".into(), join);
        assert_eq!(pace.release(false), None);
        pace.landed(start + Duration::from_secs(20));
        assert_eq!(pace.release(false).as_deref(), Some("open it in Safari"));
        assert_eq!(pace.release(false), None);
        assert!(!pace.holds(start + Duration::from_secs(21)));
    }

    #[test]
    fn words_left_when_the_turn_ends_are_not_lost() {
        let mut pace = Pace::<String>::new(Instant::now());
        pace.hold("and then quit".into(), join);
        assert_eq!(pace.release(true).as_deref(), Some("and then quit"));
    }

    #[test]
    fn words_taken_back_never_run() {
        let mut pace = Pace::<String>::new(Instant::now());
        assert!(!pace.drop_waiting());
        pace.hold("open it".into(), join);
        assert!(pace.drop_waiting());
        assert_eq!(pace.release(true), None);
    }

    #[test]
    fn a_finished_step_with_nothing_waiting_releases_nothing() {
        let mut pace = Pace::<String>::new(Instant::now());
        pace.landed(Instant::now());
        pace.hold("later".into(), join);
        assert_eq!(pace.release(false), None);
    }
}
