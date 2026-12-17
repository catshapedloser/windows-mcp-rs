//! Notices a turn the provider has gone silent on, so words are never left
//! unanswered with nothing on screen.

use std::time::Duration;
use tokio::time::Instant;

/// A first move usually arrives within two seconds: past this, say so.
const SAY: Duration = Duration::from_secs(4);
const GIVE_UP: Duration = Duration::from_secs(40);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Listening,
    Told,
    Retried,
}

/// What to do about a silence that has run too long.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Overdue {
    Say,
    Retry,
    Fail,
}

pub(super) struct Quiet {
    heard: Instant,
    stage: Stage,
}

impl Quiet {
    pub fn new(now: Instant) -> Self {
        Self { heard: now, stage: Stage::Listening }
    }

    /// The owner asked something new: a fresh allowance.
    pub fn fresh(&mut self, now: Instant) {
        *self = Self::new(now);
    }

    /// The provider sent something, or was just sent something to answer.
    pub fn heard(&mut self, at: Instant) {
        if at <= self.heard {
            return;
        }
        self.heard = at;
        if self.stage == Stage::Told {
            self.stage = Stage::Listening;
        }
    }

    pub fn due(&self) -> Instant {
        self.heard + if self.stage == Stage::Listening { SAY } else { GIVE_UP }
    }

    /// Called when `due` passes.
    pub fn overdue(&mut self, now: Instant) -> Overdue {
        match self.stage {
            Stage::Listening => {
                self.stage = Stage::Told;
                Overdue::Say
            }
            Stage::Told => {
                self.stage = Stage::Retried;
                self.heard = now;
                Overdue::Retry
            }
            Stage::Retried => Overdue::Fail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_turn_is_said_then_retried_then_failed() {
        let t = Instant::now();
        let mut q = Quiet::new(t);
        assert_eq!(q.due(), t + SAY);
        assert_eq!(q.overdue(t + SAY), Overdue::Say);
        assert_eq!(q.due(), t + GIVE_UP);
        assert_eq!(q.overdue(t + GIVE_UP), Overdue::Retry);
        assert_eq!(q.due(), t + GIVE_UP + GIVE_UP);
        assert_eq!(q.overdue(t + GIVE_UP + GIVE_UP), Overdue::Fail);
    }

    #[test]
    fn a_reply_resets_the_clock_but_not_the_one_retry() {
        let t = Instant::now();
        let mut q = Quiet::new(t);
        q.overdue(t + SAY);
        q.heard(t + SAY);
        assert_eq!(q.due(), t + SAY + SAY);
        q.overdue(t + SAY + SAY);
        q.overdue(t + SAY + GIVE_UP);
        q.heard(t + GIVE_UP + GIVE_UP);
        assert_eq!(q.overdue(q.due()), Overdue::Fail);
        q.fresh(t + GIVE_UP + GIVE_UP);
        assert_eq!(q.overdue(q.due()), Overdue::Say);
    }
}
