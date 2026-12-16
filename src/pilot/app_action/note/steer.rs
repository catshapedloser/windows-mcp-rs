//! Short spoken corrections only become edits when a verified Pilot
//! document is still bound to the same operator. This module cannot
//! open a document or choose a replacement value.
use super::any;
use crate::pilot::{arithmetic, language};

fn count(word: &str) -> bool {
    word.parse::<u16>()
        .ok()
        .is_some_and(|n| (1..=500).contains(&n))
        || arithmetic::small(word).is_some_and(|v| v > 0)
}
fn form(word: &str) -> bool {
    matches!(
        word,
        "word"
            | "words"
            | "paragraph"
            | "paragraphs"
            | "sentence"
            | "sentences"
            | "line"
            | "lines"
            | "bullet"
            | "bullets"
            | "items"
            | "entries"
            | "rows"
            | "headings"
            | "steps"
    )
}
/// A reminder can be content in the open note or an independent task.
/// Only keep it in the editor when the sentence establishes that scope.
pub(super) fn in_document(s: &str) -> bool {
    let s = language::direction(s);
    if any(
        s,
        &[
            "reminders",
            "schedule",
            "alarm",
            "set a reminder",
            "notify",
            "ping me",
            "remind me",
            "remind us",
            "calendar",
        ],
    ) {
        return false;
    }
    any(
        s,
        &[
            "in the draft",
            "to the draft",
            "in this document",
            "in the note",
            "in this note",
            "the last sentence",
            "in the text",
            "on the last line",
            "as a bullet",
            "at the end",
            "under the heading",
            "in textedit",
        ],
    ) || s.starts_with("mention ")
        || s.starts_with("write a reminder ")
        || (s.starts_with("add ")
            && s.contains(" and a reminder ")
            && !s.starts_with("add a reminder "))
}

/// Noun phrases and fragments are common when interrupting. A bare number
/// or a question is never an instruction to replace the current document.
pub(super) fn fragment(s: &str) -> bool {
    let line = language::direction(s);
    if any(
        line,
        &[
            "what",
            "who",
            "where",
            "how",
            "when",
            "why",
            "unless",
            "if",
            "explain",
            "example",
            "only asking",
            "in chat",
            "as a reply here",
            "in the chat",
            "question",
            "do nothing",
            "don't touch",
            "read only",
            "not yet",
            "maybe",
        ],
    ) {
        return false;
    }
    let line = line.strip_prefix("try again ").unwrap_or(line);
    let head = line
        .strip_prefix("only ")
        .or_else(|| line.strip_prefix("just "))
        .unwrap_or(line);
    let mut parts = head.split_whitespace();
    let first = parts.next().unwrap_or_default();
    let second = parts.next().unwrap_or_default();
    let third = parts.next().unwrap_or_default();
    if count(first) && form(second) {
        return true;
    }
    if matches!(first, "under" | "exactly" | "about" | "around" | "limit")
        && count(second)
        && form(third)
    {
        return true;
    }
    if matches!(first, "the" | "keep") && matches!(second, "first" | "last") && count(third) {
        return s.starts_with("just ")
            || s.starts_with("only ")
            || s.contains(" just ")
            || s.contains(" only ")
            || first == "keep"
            || parts.next().is_some_and(form);
    }
    if matches!(first, "first" | "last") && count(second) && form(third) {
        return true;
    }
    if matches!(
        first,
        "shorter"
            | "longer"
            | "friendlier"
            | "clearer"
            | "tighter"
            | "warmer"
            | "punchier"
            | "simpler"
    ) || (matches!(first, "more" | "less")
        && matches!(
            second,
            "formal"
                | "casual"
                | "polished"
                | "technical"
                | "direct"
                | "detailed"
                | "urgent"
                | "specific"
                | "wordy"
        ))
    {
        return !any(
            line,
            &[
                "about me",
                "my settings",
                "my account",
                "screen",
                "time",
                "money",
                "volume",
                "brightness",
                "price",
            ],
        );
    }
    matches!(first, "edit" | "use" | "in")
        && any(
            line,
            &[
                "same document",
                "same draft",
                "same note",
                "this draft",
                "this document",
                "same textedit document",
                "same textedit draft",
                "that draft",
                "the textedit document",
                "the open draft",
                "that same document",
            ],
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn informal_limits_keep_an_implicit_document_target() {
        for s in [
            "actually just three lines keep the total",
            "just the first six for west please",
            "two paragraphs please",
            "only the last 2 rows",
            "less formal more direct",
            "try again edit the same textedit document directly",
            "shorter please",
            "under 80 words",
        ] {
            assert!(fragment(s), "{s}");
        }
        for s in [
            "three",
            "just 15",
            "first six",
            "more time",
            "how many lines",
            "what are the first two",
            "just the first calendar event",
            "shorter if possible later",
            "two lines in chat",
            "why three lines",
            "edit my account",
            "maybe the first 2",
            "less time",
            "just open the menu",
        ] {
            assert!(!fragment(s), "{s}");
        }
    }
}
