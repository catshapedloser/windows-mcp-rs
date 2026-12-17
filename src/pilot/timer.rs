//! Timers and reminders said in one plain sentence. Reading them needs no model
//! and no tokens; the companion keeps the time and rings.

use super::arithmetic;
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Set { seconds: u32, what: String },
    Cancel,
    CancelAll,
    Left,
}

const LONGEST: u64 = 24 * 60 * 60;

impl Ask {
    /// What the companion is told. `beside` leaves a running job's line alone.
    pub(super) fn event(&self, id: u64, beside: bool) -> Value {
        let (ask, seconds, what) = match self {
            Self::Set { seconds, what } => ("set", *seconds, what.as_str()),
            Self::Cancel => ("cancel", 0, ""),
            Self::CancelAll => ("cancel_all", 0, ""),
            Self::Left => ("left", 0, ""),
        };
        json!({"phase": "timer", "route": "local", "id": id, "ask": ask, "seconds": seconds, "what": what, "beside": beside})
    }
}

/// The timer a whole sentence asks for. `line` is lowercase without punctuation.
/// Anything not clearly a timer is `None`, so it goes to the model.
pub(super) fn read(line: &str) -> Option<Ask> {
    let mut line = line.trim();
    for lead in ["hey pilot ", "pilot ", "please ", "can you ", "could you ", "please "] {
        line = line.strip_prefix(lead).unwrap_or(line);
    }
    line = line.strip_suffix(" please").unwrap_or(line);
    match line {
        "cancel the timer" | "cancel my timer" | "cancel timer" | "cancel the reminder" | "cancel my reminder" => {
            return Some(Ask::Cancel)
        }
        "cancel all timers" | "cancel my timers" => return Some(Ask::CancelAll),
        "how long is left on the timer" | "how long is left on my timer" | "how much time is left on the timer"
        | "how much time is left on my timer" | "how long on the timer" | "how long left on the timer" => {
            return Some(Ask::Left)
        }
        _ => {}
    }
    if let Some(rest) = line.strip_prefix("remind me ") {
        return reminder(rest);
    }
    let words: Vec<&str> = line.split(' ').collect();
    let length = match words.as_slice() {
        ["set" | "start", "a" | "the", "timer", "for", rest @ ..] => duration(rest),
        ["set" | "start", "timer", "for", rest @ ..] | ["timer", "for", rest @ ..] => duration(rest),
        ["set" | "start", "a" | "an", rest @ .., "timer"] => duration(rest),
        [rest @ .., "timer"] => duration(rest),
        _ => None,
    };
    length.map(|seconds| Ask::Set { seconds, what: String::new() })
}

/// "in five minutes to call the shop", or "to call the shop in five minutes".
fn reminder(rest: &str) -> Option<Ask> {
    let set = |seconds, what: &str| {
        (what.chars().count() <= 120).then(|| Ask::Set { seconds, what: what.to_owned() })
    };
    if let Some(after) = rest.strip_prefix("in ") {
        let words: Vec<&str> = after.split(' ').collect();
        return match words.iter().position(|&word| word == "to") {
            Some(at) => set(duration(&words[..at])?, &words[at + 1..].join(" ")),
            None => set(duration(&words)?, ""),
        };
    }
    let (what, when) = rest.strip_prefix("to ")?.rsplit_once(" in ")?;
    set(duration(&when.split(' ').collect::<Vec<_>>())?, what)
}

fn unit(word: &str) -> Option<u64> {
    match word {
        "second" | "seconds" | "sec" | "secs" => Some(1),
        "minute" | "minutes" | "min" | "mins" => Some(60),
        "hour" | "hours" | "hr" | "hrs" => Some(3600),
        _ => None,
    }
}

/// One count: "10", "ten", "twenty five", "a".
fn count(words: &[&str]) -> Option<u64> {
    let spoken = |word: &str| arithmetic::small(word).and_then(|n| u64::try_from(n).ok());
    match words {
        ["a" | "an"] => Some(1),
        [one] => one.parse().ok().or_else(|| spoken(one)),
        [tens, ones] => {
            let (tens, ones) = (spoken(tens)?, spoken(ones)?);
            (tens >= 20 && tens % 10 == 0 && (1..10).contains(&ones)).then_some(tens + ones)
        }
        _ => None,
    }
}

/// Seconds in "an hour and 10 minutes", between one second and one day.
fn duration(words: &[&str]) -> Option<u32> {
    match words {
        ["half", "an", "hour"] => return Some(1800),
        ["an", "hour", "and", "a", "half"] => return Some(5400),
        _ => {}
    }
    let mut total: u64 = 0;
    let mut rest = words;
    while !rest.is_empty() {
        if total > 0 && rest[0] == "and" {
            rest = &rest[1..];
        }
        let at = rest.iter().position(|word| unit(word).is_some())?;
        total = total.checked_add(count(&rest[..at])?.checked_mul(unit(rest[at])?)?)?;
        rest = &rest[at + 1..];
    }
    (1..=LONGEST).contains(&total).then_some(total as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(seconds: u32, what: &str) -> Option<Ask> {
        Some(Ask::Set { seconds, what: what.into() })
    }

    #[test]
    fn a_timer_in_plain_words() {
        assert_eq!(read("set a timer for 10 minutes"), set(600, ""));
        assert_eq!(read("hey pilot set a 10 minute timer"), set(600, ""));
        assert_eq!(read("start a timer for twenty five seconds please"), set(25, ""));
        assert_eq!(read("timer for an hour and a half"), set(5400, ""));
        assert_eq!(read("5 minute timer"), set(300, ""));
        assert_eq!(read("set a timer for 1 hour and 10 minutes"), set(4200, ""));
        assert_eq!(read("remind me in five minutes to check the oven"), set(300, "check the oven"));
        assert_eq!(read("remind me to call the shop in half an hour"), set(1800, "call the shop"));
        assert_eq!(read("cancel the timer"), Some(Ask::Cancel));
        assert_eq!(read("cancel all timers"), Some(Ask::CancelAll));
        assert_eq!(read("how much time is left on the timer"), Some(Ask::Left));
    }

    #[test]
    fn anything_less_plain_goes_to_the_model() {
        for line in [
            "remind me to check the items in the box",
            "remind me to call the shop tomorrow",
            "set a timer for 1 5 hours",
            "set a timer for 90 days",
            "set a timer for 0 seconds",
            "set a timer on the oven for 10 minutes",
            "what does this timer do",
            "open the timer",
            "cancel the order",
            "how long is left",
            "timer",
        ] {
            assert_eq!(read(line), None, "{line}");
        }
    }
}
