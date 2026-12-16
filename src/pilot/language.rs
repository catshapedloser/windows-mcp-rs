//! One interpretation of a conversational lead-in across typed and spoken
//! requests. Callers supply normalized text for matching only. The model
//! receives the untouched instruction. Never strip a negation, a condition,
//! a third-party quote, an interruption or a request for an explanation.
// Before an utterance ends, a question can still turn into a
// conditional (e.g. "would you open Pages if ..."). Only recognize
// imperative requests here. The final can still use polite phrasing.
pub(super) fn partial(s: &str) -> &str {
    s.trim_start_matches("hey pilot ")
        .trim_start_matches("pilot ")
        .trim_start_matches("please ")
}
fn head(mut line: &str, follow_up: bool) -> &str {
    // Every iteration consumes a complete word and the following space.
    loop {
        let next = [
            "hey pilot ",
            "pilot ",
            "ok pilot ",
            "okay pilot ",
            "please ",
            "can you ",
            "could you ",
            "would you ",
            "will you ",
            "i need you to ",
            "i want you to ",
            "i would like you to ",
            "i'd like you to ",
            "just ",
            "now ",
            "go ahead and ",
        ]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .or_else(|| {
            follow_up
                .then(|| {
                    ["and then ", "and ", "then ", "actually ", "instead "]
                        .iter()
                        .find_map(|p| line.strip_prefix(p))
                })
                .flatten()
        });
        match next {
            Some(rest) => line = rest,
            None => return line,
        }
    }
}
pub(super) fn request(s: &str) -> &str {
    head(s, false)
}
pub(super) fn direction(s: &str) -> &str {
    head(s, true)
}

/// Accept a negative tail only as a restriction on an otherwise
/// unambiguous pointer request. Never erase a leading negation.
#[cfg(target_os = "macos")]
pub(super) fn without_input(s: &str) -> &str {
    for head in [
        " without ",
        " but don't ",
        " but do not ",
        " don't ",
        " do not ",
    ] {
        let Some((rest, limit)) = s.rsplit_once(head) else {
            continue;
        };
        // A descriptive restriction ("without leaving this page") may
        // qualify a pointer request. The caller must restrict the entire
        // operation to inspection and marking. Never use this tail to
        // authorize a target, and never discard a second instruction.
        if head == " without " && graphical_consequence(limit) {
            return rest;
        }
        let mut words = limit.split_whitespace();
        if !matches!(
            words.next(),
            Some(
                "click"
                    | "clicking"
                    | "press"
                    | "pressing"
                    | "tap"
                    | "tapping"
                    | "changing"
                    | "change"
                    | "touch"
                    | "touching"
                    | "selecting"
                    | "select"
                    | "activating"
                    | "activate"
            )
        ) {
            continue;
        }
        if words.all(|w| {
            matches!(
                w,
                "anything"
                    | "it"
                    | "on"
                    | "that"
                    | "the"
                    | "button"
                    | "control"
                    | "key"
                    | "any"
                    | "buttons"
                    | "please"
                    | "yet"
            )
        }) {
            return rest;
        }
    }
    s
}

#[cfg(target_os = "macos")]
fn graphical_consequence(tail: &str) -> bool {
    const MOTION: &[&str] = &[
        "stopping",
        "ending",
        "leaving",
        "closing",
        "hiding",
        "switching",
        "changing",
        "starting",
        "pausing",
        "resetting",
        "editing",
        "interrupting",
        "losing",
        "moving",
        "restarting",
        "scrolling",
        "dismissing",
        "opening",
    ];
    const BOUNDARY: &[&str] = &[
        "then",
        "and",
        "or",
        "actually",
        "instead",
        "but",
        "never",
        "not",
        "don't",
        "only",
        "without",
        "click",
        "press",
        "tap",
        "type",
        "write",
        "check",
        "ask",
        "asking",
        "permission",
        "approval",
        "password",
        "private",
        "secret",
        "sign",
        "command",
        "access",
        "confirm",
        "credit",
    ];
    let mut words = tail.split_whitespace();
    words.next().is_some_and(|w| MOTION.contains(&w))
        && words
            .enumerate()
            .all(|(i, w)| i < 9 && !BOUNDARY.contains(&w))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_lead_in_is_independent_of_order_or_input_source() {
        for s in [
            "could you make the title smaller",
            "please can you make the title smaller",
            "then would you please just make the title smaller",
            "pilOt now i'd like you to make the title smaller",
        ] {
            assert_eq!(
                direction(&crate::pilot::normalized(s)),
                "make the title smaller"
            )
        }
    }
    #[test]
    fn never_turn_a_quote_or_condition_into_an_order() {
        for s in [
            "how could you open excel",
            "could you not open excel",
            "i said please open excel",
            "if i ask you to open excel",
            "could you tell me how to open excel",
            "please wait and open excel",
            "do not open excel",
            "she said open excel",
        ] {
            assert_ne!(direction(s), "open excel");
        }
        assert_eq!(request("instead use numbers"), "instead use numbers");
    }
}
