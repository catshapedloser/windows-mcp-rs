//! A short lived reference to the last verified app interaction or the exact
//! editor currently receiving a draft. It contains
//! no transcript, pixels, input queue or executable instructions. A new request
//! consumes it even if that request is handled locally.
use super::intent::has;
use super::{normalized, private_text};
use crate::pilot::{
    arithmetic::proof::{Correction, Expression},
    dangerous, task_outcome,
};

pub(super) const REVISE: &str =
    "Use Calculator to recalculate the prior expression with this correction. ";
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(in crate::pilot) struct Anchor {
    pub window: (u32, i32),
    pub fingerprint: u64,
    pub since: Instant,
    pub target: Target,
}

#[derive(Clone)]
pub(in crate::pilot) enum Target {
    Calculator,
    Calculation(Expression),
    TextEdit(crate::mac::text::Binding),
}
impl Target {
    fn link(&self, raw: &str) -> Option<String> {
        if matches!(self, Self::TextEdit(_)) {
            return super::note::Request::revise(raw).then(|| raw.to_owned());
        }
        let s = normalized(raw);
        let mark = task_outcome::target_mark(&s);
        let instruction = crate::pilot::language::direction(&s);
        // "Replace" normally means an overwrite. Only normalize the
        // arithmetic meaning after both values have been resolved against
        // one verified expression. The rest still passes every ordinary
        // intent check and the same window must still be on screen.
        if let Self::Calculation(expression) = self {
            if !mark && instruction.starts_with("replace ") {
                let lower=raw.to_ascii_lowercase();
                let (_,tail)=lower.split_once("replace ")?;
                let (old,new)=tail.split_once(" with ")?;
                if old.contains(" with ") || new.contains(" with ") || dangerous(tail) || private_text(raw){return None}
                let line=format!("Change {old} to {new}");
                if !Correction::new(expression,&line)?.has_named_source(){return None}
                return self.link(&line)
            }
        }
        if s.is_empty()
            || s.len() > 600
            || dangerous(&s)
            || private_text(raw)
            || (!mark
                && instruction.split_whitespace().any(|w| {
                    matches!(
                        w,
                        "how" | "why" | "would" | "could" | "what" | "tell" | "teach" | "explain"
                    )
                }))
            || s.split_whitespace().any(|w| {
                matches!(
                    w,
                    "not"
                        | "don't"
                        | "dont"
                        | "never"
                        | "wait"
                        | "stop"
                        | "pause"
                        | "cancel"
                        | "unless"
                        | "example"
                        | "without"
                        | "if"
                        | "open"
                        | "launch"
                        | "email"
                        | "folder"
                        | "file"
                        | "draft"
                        | "reminder"
                        | "list"
                        | "calendar"
                        | "document"
                        | "note"
                        | "word"
                        | "excel"
                        | "numbers"
                        | "sheet"
                        | "browser"
                        | "pages"
                        | "safari"
                        | "messages"
                        | "textedit"
                        | "send"
                        | "write"
                        | "no"
                        | "maybe"
                        | "later"
                )
            })
        {
            return None;
        }
        let s = instruction;
        match self {
            Self::TextEdit(_) => None,
            Self::Calculator | Self::Calculation(_) => {
                if let Self::Calculation(expression) = self {
                    let change = [
                        "make that ",
                        "make it ",
                        "change that to ",
                        "switch that to ",
                        "correct that to ",
                        "redo that with ",
                        "recalculate with ",
                    ]
                    .iter()
                    .any(|p| s.starts_with(p))
                        || (s.starts_with("change ") && has(s, "to"))
                        || (s.starts_with("use ") && (has(s, "instead") || has(s,"rather than")));
                    if change && !mark && Correction::new(expression, raw).is_some() {
                        return Some(format!("{REVISE}{}", raw.trim()));
                    }
                }
                // A read-only annotation on the bound app need not consume
                // the operator's last result. Keep the spoken prompt intact.
                if mark && has(s,"calculator") {return Some(raw.trim().to_owned())}
                if has(s, "instead") || has(s, "calculator") {
                    return None;
                }
                let operation = [
                    "divide", "multiply", "double", "halve", "triple", "split", "subtract", "add",
                    "increase", "decrease", "square", "take", "plus", "minus", "times",
                ]
                .into_iter()
                .any(|v| s == v || s.strip_prefix(v).is_some_and(|r| r.starts_with(' ')));
                let references = [
                    "it",
                    "that",
                    "the result",
                    "the total",
                    "the amount",
                    "same display",
                    "the value",
                    "the number",
                    "this",
                    "the subtotal",
                ]
                .into_iter()
                .any(|v| has(s, v));
                let digits = s.bytes().any(|v| v.is_ascii_digit())
                    || [
                        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
                        "ten", "hundred", "half",
                    ]
                    .into_iter()
                    .any(|v| has(s, v));
                if !(operation && (references || digits)) && !task_outcome::target_mark(s) {
                    return None;
                }
                // Keep the actual follow-up intact. The model still chooses
                // every target from a fresh AX view of the original window.
                let text = format!("Use Calculator on the current display. {}", raw.trim());
                if task_outcome::calculate_in_app(&normalized(&text))
                    || task_outcome::target_mark(s)
                {
                    Some(text)
                } else {
                    None
                }
            }
        }
    }
}

#[derive(Clone, Default)]
pub(in crate::pilot) struct Recent(Arc<Mutex<Last>>);
#[derive(Default)]
struct Last {
    turn: u64,
    phone: bool,
    stage: Stage,
}

#[derive(Default)]
enum Stage {
    #[default]
    Empty,
    Editing(Anchor),
    Verified(Anchor),
}
impl Anchor {
    pub(super) fn draft(binding: crate::mac::text::Binding) -> Self {
        Self {
            window: binding.window(),
            fingerprint: binding.fingerprint(),
            since: Instant::now(),
            target: Target::TextEdit(binding),
        }
    }
}

impl Recent {
    pub fn begin(&self, turn: u64, phone: bool, raw: &str) -> Option<(String, Anchor)> {
        let mut last = self.0.lock().ok()?;
        let prior = std::mem::replace(
            &mut *last,
            Last {
                turn,
                phone,
                stage: Stage::Empty,
            },
        );
        if turn == 0 || turn <= prior.turn || prior.phone != phone {
            return None;
        }
        let a = match prior.stage {
            Stage::Empty => return None,
            Stage::Verified(a) | Stage::Editing(a) => a,
        };
        if a.since.elapsed() > Duration::from_secs(240) {
            return None;
        }
        a.target.link(raw).map(|s| (s, a))
    }
    // Once begin consumes this turn, a late editor read cannot restore
    // authority to a prior request or redirect a different origin.
    pub(super) fn editing(&self, turn: u64, binding: crate::mac::text::Binding) {
        if let Ok(mut last) = self.0.lock() {
            if turn > 0 && last.turn == turn && !matches!(last.stage, Stage::Verified(_)) {
                last.stage = Stage::Editing(Anchor::draft(binding));
            }
        }
    }
    pub fn confirm(&self, turn: u64, anchor: Option<Anchor>) {
        if let Ok(mut last) = self.0.lock() {
            if turn > 0 && last.turn == turn {
                last.stage = anchor.map_or(Stage::Empty, Stage::Verified)
            }
        }
    }
    pub fn clear(&self) {
        if let Ok(mut last) = self.0.lock() {
            *last = Last::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Anchor {
        Anchor {
            window: (9, 42),
            fingerprint: 5,
            since: Instant::now(),
            target: Target::Calculator,
        }
    }
    #[test]
    fn continuation_is_one_prompt_only() {
        let r = Recent::default();
        r.begin(3, true, "use calculator");
        r.confirm(3, Some(fixture()));
        assert!(r.begin(4, false, "Double that").is_none());
        r.confirm(3, Some(fixture()));
        assert!(r.begin(5, true, "Double that").is_none());
        r.confirm(5, Some(fixture()));
        assert!(r
            .begin(6, true, "Now add 7.25 and split it in half")
            .unwrap()
            .0
            .ends_with("7.25 and split it in half"));
        let mut old = fixture();
        old.since -= Duration::from_secs(300);
        r.confirm(6, Some(old));
        assert!(r.begin(7, true, "Double that").is_none());
    }
    #[test]
    fn corrections_require_a_verified_expression_and_matching_origin() {
        use crate::pilot::arithmetic::proof::Goal;
        let math = Goal::parse("8*27.5+34", None).unwrap().expression.unwrap();
        let calculation = Target::Calculation(math);
        for word in ["Actually make that 12 kits. Keep delivery the same and update the amount in Calculator.",
            "Make it twelve instead of eight. Leave the delivery alone.",
            "Use $17.50 rather than $27.50.","Please change the quantity to fifteen.","Now use $35.75 instead.","Could you make it 5 orders?"]{
            let line=calculation.link(word).expect(word);
            assert!(line.starts_with(REVISE) && line.ends_with(word));
            assert!(task_outcome::calculate_in_app(&normalized(&line)));
            assert!(Target::Calculator.link(word).is_none());
        }
        let annotation="Circle the Divide button in Calculator";
        assert_eq!(calculation.link(annotation).as_deref(),Some(annotation));
        assert!(calculation.link("Replace 8 units with 12.").unwrap().ends_with("Change 8 units to 12."));
        for word in [
            "Replace 8 with 12 and send it",
            "Replace my file with 12.",
            "Replace 8 with another file",
            "Never replace 8 with 12",
            "Replace 8 with 12 in Excel",
            "Never change that to 33",
            "Make that 14 in Excel",
            "Use Pages instead",
            "Make it 6 and send it",
            "Change it to 12 if shipping is free",
            "Make that 9 and 15",
            "Make it look nice",
            "Change the document to 4 columns",
        ] {
            assert!(calculation.link(word).is_none(), "{word}");
        }
        let r = Recent::default();
        r.begin(1, true, "open calculator");
        r.confirm(
            1,
            Some(Anchor {
                target: calculation,
                ..fixture()
            }),
        );
        assert!(r.begin(2, false, "Make that 14").is_none());
        assert!(r.begin(3, true, "Make that 14").is_none());
    }
    #[test]
    fn no_unrelated_or_negated_app_continuation() {
        assert!(Target::Calculator
            .link("Point to the percent button and tell me what it does.")
            .is_some());
        for line in [
            "Could you divide that equally between six volunteers?",
            "Would you please split that between four people?",
            "Please can you multiply that by three?",
        ] {
            assert!(Target::Calculator.link(line).is_some(), "{line}")
        }
        for line in [
            "Could you explain what would happen if we divide that by six",
            "How would you divide that by four?",
            "never add 30",
            "add 5 things to my list",
            "add that to Excel",
            "What is double that",
            "Please cancel",
            "write a story about 79 dollars",
            "add it to my calendar",
            "add three rows to a sheet",
            "show my email",
            "Try harder",
        ] {
            assert!(Target::Calculator.link(line).is_none(), "{line}")
        }
    }
}
