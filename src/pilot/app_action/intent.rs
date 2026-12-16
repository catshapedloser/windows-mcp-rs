//! Grant an edit only when the request names the action and its target.
//! The window and the agent both supply data. Neither grants new authority.
use super::{normalized, private_text, Action, Change, Control, Kind, Result, Step, BLOCKED};
use crate::pilot::dangerous;

pub(super) fn has(text: &str, phrase: &str) -> bool {
    !phrase.is_empty()
        && text.match_indices(phrase).any(|(i, _)| {
            let end = i + phrase.len();
            (i == 0 || text.as_bytes()[i - 1] == b' ')
                && (end == text.len() || text.as_bytes()[end] == b' ')
        })
}
pub(super) fn any(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| has(text, p))
}
fn one(text: &str, phrases: &str) -> bool {
    phrases.split('|').any(|p| has(text, p))
}
fn literal(haystack: &str, needle: &str) -> bool {
    // ASCII punctuation inside a value such as an order number is meaningful.
    // Don't accept an extracted prefix, decimal component, or embedded number.
    let edge = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '@' | '/' | '$' | '-');
    let needle = needle.to_lowercase();
    haystack.match_indices(&needle).any(|(i, _)| {
        let after = &haystack[i + needle.len()..];
        let before = &haystack[..i];
        !before.chars().next_back().is_some_and(edge)
            && !after.chars().next().is_some_and(edge)
            && !(before.ends_with(['.', ','])
                && before
                    .chars()
                    .rev()
                    .nth(1)
                    .is_some_and(|c| c.is_ascii_digit()))
            && !(after.starts_with(['.', ','])
                && after.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
    })
}
pub(super) fn permitted_label(raw: &str) -> bool {
    let name = normalized(raw);
    !name.is_empty() && !private_text(raw) && !matches!(name.as_str(),"to"|"from"|"cc"|"bcc"|"user") &&
        !one(&name,concat!(
            "address|search or enter website name|url|terminal|command|script|key|pin|password|username|recipient|",
            "account|amount to pay|verification|credit|consent|terms|authorization|permission|prompt|sign|billing|",
            "transfer|security|agree|sensitive|signature|subscribe|payment|token|passcode|authentication|card number|",
            "email|mailbox|send to|reply to|share with|confirm purchase|approve|license|allow|trust|privacy|cc|bcc"
        ))
}

#[derive(Clone)]
pub(super) struct Intent {
    words: String,
    source: String,
    literal: String,
    fill: bool,
    pub(super) draft: bool,
}
impl Intent {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 6000 || private_text(raw) {
            return None;
        }
        let mut words = normalized(raw);
        if dangerous(&words) {
            return None;
        }
        for phrase in [
            "do not send",
            "don't send",
            "without sending",
            "never send",
            "do not submit",
            "don't submit",
            "without submitting",
        ] {
            words = words.replace(phrase, " ")
        }
        let words = normalized(&words);
        let lead = words.trim_start_matches("please ");
        if ["how ","why ","what ","which ","is ","where ","explain ","show me how ","tell me how ","draft instructions ",
            "can i ","should i ","if ","when ","imagine ","would it ","help me understand ","did ","does ","could i ","check whether ","check if "]
            .iter().any(|p|lead.starts_with(p)) ||
            one(&words,concat!(
            "not|don't|never|unless|if|without|instead of|ask first|ask me|before you|do nothing|instructions|example|tutorial|",
            "password|login|sign in|sign up|admin|permissions|terminal|console|shell|run command|website address|payment|",
            "pay|buy|transfer|refund|delete|remove|reset|erase|publish|subscribe|unsubscribe|approve|confirm order|",
            "approve request|checkout|send|submit|share|post|invite|account|recovery|keys|simulate|pretend|preview only|",
            "dry run|show me how|how to|how do|can i|wait until|after i|before i|stop|cancel|maybe|whether"
        )){return None}
        let fill = one(&words, "fill|populate|enter|type|set|put|append");
        let drafting = words
            .replace("save as draft", " ")
            .replace("save draft", " ");
        let draft = one(&drafting, "draft|write|compose|summarize");
        let operate = one(
            &words,
            "click|press|mark|uncheck|tick|untick|select|check box|checkbox",
        ) || has(&words, "check")
            && (fill || draft || lead.starts_with("in ") || has(&words, "form"));
        let refers = one(
            &words,
            "form|window|field|button|checkbox|check box|in|on|into|this app|this screen",
        );
        if !refers
            || !(fill || operate || draft && one(&words, "fill in|in this|into|field|form|window"))
        {
            return None;
        }
        Some(Self {
            words,
            source: raw.into(),
            literal: raw.to_lowercase(),
            fill,
            draft,
        })
    }
    pub(super) fn names(&self, caption: &str) -> bool {
        let title = normalized(caption);
        title.len()>=3 && !one(&title,"untitled|private|incognito|settings|new tab")
            && "in|into|on|using|use|open|within|from|in the|on the|inside|inside the|for|fill|fill the|fill in|fill out|fill in the|fill out the|go to"
            .split('|').any(|start|has(&self.words,&format!("{start} {title}")))
    }
    pub(super) fn front(&self) -> bool {
        one(&self.words,"this form|current form|this app|this window|the active window|this screen|current window|this dialog")
    }
    // A short label such as "Note" has to be the target of an instruction.
    // Merely seeing prose on screen does not authorize entering data there.
    fn authors(&self, name: &str) -> bool {
        self.draft && has(&self.words,name) &&
            one(name,"reply|message|note|notes|body|comment|comments|summary|description|details|draft|response|subject|text|content")
    }
    pub(super) fn assignment(&self, label: &str) -> Option<String> {
        // Exact assignments only. Preserve the user's original capitalization.
        if !label.is_ascii() {
            return None;
        }
        let line = self.source.to_ascii_lowercase();
        let mut result = None;
        for verb in ["set", "fill in", "enter", "type", "put"] {
            let anchor = format!("{verb} {label} ");
            for (i, _) in line.match_indices(&anchor) {
                if i > 0 && line.as_bytes()[i - 1].is_ascii_alphanumeric() {
                    continue;
                }
                let at = i + anchor.len();
                let extra = ["to ", "with ", "= "]
                    .into_iter()
                    .find(|s| line[at..].starts_with(s))
                    .map_or(0, str::len);
                let tail = self.source[at + extra..].trim_start();
                let value = if tail.starts_with(['"', '“']) {
                    let quoted = &tail[tail.chars().next()?.len_utf8()..];
                    quoted.split_once(['"', '”'])?.0
                } else {
                    let token = tail
                        .split([',', ';', ' ', '\n'])
                        .next()?
                        .trim_end_matches('.');
                    if token.is_empty()
                        || !token
                            .chars()
                            .all(|c| c.is_alphanumeric() || "._-".contains(c))
                    {
                        continue;
                    }
                    let next = tail[token.len()..].trim_start();
                    if !next.is_empty()
                        && !next.starts_with([',', ';', '.'])
                        && !next.starts_with("and ")
                        && !next.starts_with("then ")
                    {
                        continue;
                    }
                    token
                };
                if result.replace(value.to_owned()).is_some() {
                    return None;
                }
            }
        }
        result
    }
    pub(super) fn append(&self, name: &str) -> bool {
        has(&self.words, "append") && has(&self.words, name)
    }
    // Pick the named row before any data leaves the Mac. The other rows
    // must not contribute a plausible but unrelated amount to a draft.
    pub(super) fn labels(
        &self,
        lines: Vec<(String, Option<crate::mac::ax::Rect>)>,
    ) -> Result<Vec<String>> {
        if !self.draft {
            return Ok(vec![]);
        }
        let row = has(&self.words, "row");
        let anchors = lines
            .iter()
            .filter(|(s, r)| {
                r.is_some()
                    && s.len() >= 2
                    && s.len() <= 50
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                    && s.chars().any(|c| c.is_ascii_digit())
                    && has(&self.words, &normalized(s))
            })
            .collect::<Vec<_>>();
        if anchors.len() == 1 {
            let reference = anchors[0].1.unwrap();
            let mut aligned = lines
                .iter()
                .filter_map(|(s, frame)| {
                    let r = frame.as_ref()?;
                    let tolerance = 6.min(reference.h().min(r.h()).max(2) / 2);
                    (reference.center().1.abs_diff(r.center().1) <= tolerance as u32)
                        .then_some((r.left, s))
                })
                .collect::<Vec<_>>();
            if aligned.len() > 1 {
                aligned.sort_by_key(|p| p.0);
                return Ok(aligned.into_iter().map(|(_, text)| text.clone()).collect());
            }
        }
        if row {
            return Err("I couldn’t match one visible row to this request. No changes made.");
        }
        if !one(
            &self.words,
            "using|based on|read|visible|from this|on screen|shown|selected|these details",
        ) {
            return Ok(vec![]);
        }
        Ok(lines.into_iter().map(|(s, _)| s).collect())
    }
    pub(super) fn grounded(&self, text: &str, labels: &[String]) -> bool {
        // Compare numeric tokens, including decimal parts. Commas used as
        // grouping separators are optional. Never infer a missing total.
        fn digits(value: &str) -> Vec<String> {
            value
                .replace(',', "")
                .split(|c: char| !c.is_ascii_digit() && c != '.')
                .map(|x| x.trim_matches('.'))
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        }
        let supplied = digits(&self.source);
        let numbers = digits(text);
        let mut known = supplied;
        for line in labels {
            known.extend(digits(line))
        }
        if has(&self.words, "total") && has(&self.words, "row") {
            let prices = labels
                .iter()
                .filter(|s| s.trim_start().starts_with(['$', '£', '€']))
                .flat_map(|s| digits(s))
                .collect::<Vec<_>>();
            if prices.len() == 1 && !numbers.contains(&prices[0]) {
                return false;
            }
        }
        numbers.iter().all(|n| known.contains(n))
    }
    pub(super) fn toggle(&self, name: &str) -> Option<bool> {
        let direct = |verbs: &str| {
            verbs.split('|').any(|verb| {
                ["", "the ", "the box ", "the checkbox ", "the box for "]
                    .iter()
                    .any(|extra| has(&self.words, &format!("{verb} {extra}{name}")))
            })
        };
        match (direct("check|tick|mark|select"), direct("uncheck|untick")) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }
    fn press(&self, name: &str) -> bool {
        matches!(
            name,
            "save draft"
                | "save as draft"
                | "save note"
                | "save locally"
                | "save copy"
                | "search"
                | "find"
                | "filter"
                | "sort"
                | "preview"
                | "next page"
                | "previous page"
                | "show details"
                | "expand"
                | "collapse"
        ) && (["click", "press", "click on", "click the", "press the"]
            .iter()
            .any(|v| has(&self.words, &format!("{v} {name}")))
            || (name.starts_with("save ") && has(&self.words, name)))
    }
    pub(super) fn requested(&self, field: &Control) -> bool {
        let name = normalized(&field.name);
        match field.kind {
            Kind::Toggle => self.toggle(&name).is_some(),
            Kind::Button => self.press(&name),
            Kind::Text => has(&self.words, &name) && (self.fill || self.authors(&name)),
        }
    }
    pub(super) fn validate(&self, step: &Step, field: &Control) -> Result<Change> {
        let name = normalized(&field.name);
        if !permitted_label(&field.name) || !self.requested(field) {
            return Err(BLOCKED);
        }
        match (field.kind, step.action) {
            (Kind::Text, Action::Write | Action::Append) => {
                let original = field.value.as_deref().ok_or(BLOCKED)?;
                let content = &step.value;
                if content.trim().is_empty()
                    || content.len() > 3000
                    || content.chars().any(|c| c.is_control() && c != '\n')
                    || private_text(content)
                {
                    return Err(BLOCKED);
                }
                if !(self.authors(&name) || (self.fill && literal(&self.literal, content))) {
                    return Err(BLOCKED);
                }
                let append = step.action == Action::Append;
                if append && !has(&self.words, "append") {
                    return Err(BLOCKED);
                }
                if !append && !original.is_empty() && original != content {
                    return Err("That field already has text. I left it alone.");
                }
                let result = if append {
                    format!("{original}{content}")
                } else {
                    content.clone()
                };
                if result.len() > 6000 {
                    return Err(BLOCKED);
                }
                Ok(Change::Text(result))
            }
            (Kind::Toggle, Action::Check | Action::Uncheck)
                if step.value.is_empty()
                    && self.toggle(&name) == Some(step.action == Action::Check) =>
            {
                Ok(Change::Toggle(step.action == Action::Check))
            }
            (Kind::Button, Action::Press) if step.value.is_empty() => Ok(Change::Button),
            _ => Err(BLOCKED),
        }
    }
}
