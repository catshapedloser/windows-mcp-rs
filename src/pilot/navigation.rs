//! One vocabulary for live navigation. Routing and outcome checks must agree
//! even when the instruction names the app before the action. This module
//! classifies user language only. No control may be pressed without the
//! live app, visible label, current window, and a fresh permission check.
use super::language::direction;

const BUTTONS: &[&str] = &[
    "back",
    "forward",
    "next",
    "previous",
    "next page",
    "previous page",
    "zoom in",
    "zoom out",
    "show sidebar",
    "hide sidebar",
    "actual size",
    "show details",
    "hide details",
    "expand",
    "collapse",
    "find",
    "preview",
    "sort",
    "filter",
    "zoom to fit",
    "fit to window",
    "show inspector",
    "hide inspector",
    "thumbnails",
    "table of contents",
];

pub(super) fn button(name: &str) -> bool {
    BUTTONS.contains(&name)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Request<'a> {
    pub app: Option<&'a str>,
    pub label: &'static str,
    pub tail: &'a str,
}

impl Request<'_> {
    pub(super) fn steps(self) -> usize {
        let mut words = self.tail.split_whitespace();
        match (words.next(), words.next()) {
            (Some("twice"), _) => 2,
            (Some(n), Some("steps" | "levels" | "times")) => match n {
                "two" => 2,
                "three" => 3,
                "four" => 4,
                "five" => 5,
                n => n
                    .parse::<usize>()
                    .ok()
                    .filter(|v| (1..=5).contains(v))
                    .unwrap_or(0),
            },
            (Some("double" | "triple" | "again"), _) => 0,
            _ => 1,
        }
    }
}

fn verb(word: &str) -> bool {
    matches!(
        word,
        "zoom"
            | "hide"
            | "show"
            | "expand"
            | "collapse"
            | "fit"
            | "click"
            | "tap"
            | "press"
            | "navigate"
            | "go"
    )
}

fn app_name(s: &str) -> bool {
    (2..=70).contains(&s.len())
        && s.split_whitespace().count() <= 6
        && !s.split_whitespace().any(|x| {
            matches!(
                x,
                "when"
                    | "if"
                    | "now"
                    | "then"
                    | "so"
                    | "never"
                    | "not"
                    | "don't"
                    | "please"
                    | "can"
                    | "could"
                    | "and"
                    | "or"
                    | "later"
                    | "only"
                    | "might"
                    | "instead"
                    | "why"
                    | "how"
                    | "what"
                    | "which"
                    | "should"
            ) || verb(x)
        })
}

fn separate(s: &str) -> Option<(Option<&str>, &str)> {
    let s = direction(s);
    if let Some(named) = ["in ", "on ", "using ", "inside "]
        .iter()
        .find_map(|k| s.strip_prefix(k))
    {
        for (i, _) in named.match_indices(' ').take(6) {
            let (app, rest) = named.split_at(i);
            let rest = rest.trim_start();
            if rest.split(' ').next().is_some_and(verb) {
                return app_name(app).then_some((Some(app), rest));
            }
        }
        return None;
    }
    Some((None, s))
}

pub(super) fn request(line: &str) -> Option<Request<'_>> {
    let (prefix, action) = separate(line)?;
    let action = action.strip_suffix(" please").unwrap_or(action);
    // Nouns like Preview and Find are valid button names but not sufficient
    // evidence of a command to navigate. Require a directional verb.
    let head = action.split(' ').next()?;
    if !matches!(
        head,
        "zoom" | "hide" | "show" | "expand" | "collapse" | "fit"
    ) {
        return None;
    }
    let label = *BUTTONS
        .iter()
        .filter(|&&l| action == l || action.strip_prefix(l).is_some_and(|v| v.starts_with(' ')))
        .max_by_key(|l| l.len())?;
    let mut tail = action[label.len()..].trim_start();
    for qualifier in ["one step", "one level", "once", "a step"] {
        if tail == qualifier {
            tail = "";
            break;
        }
        if let Some(suffix) = tail
            .strip_prefix(qualifier)
            .and_then(|s| s.strip_prefix(' '))
        {
            tail = suffix;
            break;
        }
    }
    let mut app = prefix;
    if app.is_none() {
        if let Some(name) = tail
            .strip_prefix("in ")
            .or_else(|| tail.strip_prefix("on "))
            .filter(|s| app_name(s))
        {
            app = Some(name);
            tail = ""
        }
    }
    Some(Request { app, label, tail })
}

// This deliberately requires evidence for a wider set of requests than can
// be handled locally. An unmatched edit must never earn a successful score.
pub(super) fn needs_press(line: &str) -> bool {
    let Some((_, action)) = separate(line) else {
        return false;
    };
    matches!(action.split(' ').next(), Some("tap" | "press" | "click")) || request(line).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_vocabulary_and_app_names_are_independent() {
        for (s, app, label) in [
            ("zoom in once in viewer", "viewer", "zoom in"),
            ("please show sidebar in notes", "notes", "show sidebar"),
            (
                "in page viewer zoom out one step",
                "page viewer",
                "zoom out",
            ),
            ("on mail hide details", "mail", "hide details"),
            ("in journal expand", "journal", "expand"),
        ] {
            let r = request(s).unwrap();
            assert_eq!(r.app, Some(app));
            assert_eq!(r.label, label);
            assert!(r.tail.is_empty() && needs_press(s));
        }
        let x = request("in viewer zoom out one step so i can see the margins").unwrap();
        assert_eq!(x.tail, "so i can see the margins");
        assert!(needs_press("in notes tap the next button"));
        for (count, tail) in [
            (1, "once"),
            (1, "one level for me"),
            (2, "twice"),
            (3, "three steps"),
            (0, "20 times"),
        ] {
            assert_eq!(
                request(&format!("in reader zoom in {tail}"))
                    .unwrap()
                    .steps(),
                count
            );
        }
    }
    #[test]
    fn no_broadening_of_mentions_into_orders() {
        for s in [
            "open zoom in the browser",
            "what is zoom in preview",
            "pressing keys",
            "how to zoom out in a viewer",
            "summarize the zoom in feature",
            "show me how to zoom in",
            "in notes why zoom in",
            "in notes do not click next",
            "tell me how to press play",
            "find the missing folder",
            "when i say zoom in",
            "preview the first one",
        ] {
            assert!(!needs_press(s), "{s}");
        }
        for s in [
            "in notes expand if asked",
            "zoom in twice",
            "zoom out in notes and hide inspector",
            "zoom out in the app if ready",
        ] {
            let r = request(s).unwrap();
            assert!(!r.tail.is_empty() || r.app.is_none(), "{s}");
        }
    }
}
