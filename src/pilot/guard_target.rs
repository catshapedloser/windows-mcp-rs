//! Pure target-mismatch check comparing a user request against a clicked control name.
//!
//! No OS calls, no clock, no I/O, no external dependencies. Returns a short static
//! reason only when the control name clearly contradicts the request; returns `None`
//! whenever the intent is ambiguous, aligned, or unrelated.

/// Normalized intent bucket used for whole-word comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Intent {
    Save,
    Send,
    Accept,
    Delete,
    Cancel,
    Discard,
    Refuse,
    Close,
}

/// Extracted action polarity, with optional explicit negation ("don't save").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Action {
    intent: Intent,
    negated: bool,
}

/// Words that carry no action intent when scanning a request or control label.
const FILLER: &[&str] = &[
    "a", "an", "the", "this", "that", "these", "those", "it", "them", "my", "your", "our", "its",
    "to", "for", "of", "in", "on", "at", "by", "from", "with", "me", "please", "just", "now",
    "here", "there", "also", "still", "go", "ahead", "let's", "lets", "can", "could", "would",
    "will", "should", "hey", "pilot", "ok", "okay", "sure", "well", "um", "uh", "all", "changes",
    "file", "tab", "window", "page", "message", "email", "mail", "draft", "note", "notes", "form",
    "dialog", "popup", "button", "item", "entry", "record", "post", "reply", "invite",
];

/// Clause separators where a new imperative verb may begin.
const CLAUSE_BREAKS: &[&str] = &["and", "then", "but", "instead", "rather"];

/// Leading words that mark an informational question instead of a click command.
const QUESTION_OPENERS: &[&str] = &[
    "what", "why", "how", "when", "where", "which", "who", "explain", "define", "describe",
    "meaning",
];

/// Single-word negation markers directly preceding an action word.
const NEGATORS: &[&str] = &["not", "never", "don't", "dont", "without"];

/// Returns `Some(reason)` when `control_name` clearly contradicts `request`,
/// or `None` when they match, are unrelated, or the intent is unsure.
pub fn mismatch(request: &str, control_name: &str) -> Option<&'static str> {
    let req_raw = tokenize(request);
    let ctl_raw = tokenize(control_name);
    if req_raw.is_empty() || ctl_raw.is_empty() {
        return None;
    }

    if is_question(&req_raw) {
        return None;
    }

    let req_action = extract_request_action(&req_raw)?;
    let ctl_action = extract_control_action(&ctl_raw)?;

    // Added in integration: if the request already asks for what the control does
    // anywhere in the sentence ("no wait, save it" against Save, "close it then click
    // save" against Save), the first verb is not the whole story, so stay unsure.
    // An explicit negation ("don't save", "close without saving") keeps its own rule.
    if !req_action.negated && !ctl_action.negated && mentions(&req_raw, ctl_action.intent) {
        return None;
    }

    compare_actions(req_action, ctl_action)
}

/// True when any word of the request, in any position, means `intent`.
fn mentions(tokens: &[String], intent: Intent) -> bool {
    tokens
        .iter()
        .any(|w| classify(base_form(w.as_str())) == Some(intent))
}

/// Maps the "-ing" forms used after "without" back to the word `classify` knows.
fn base_form(w: &str) -> &str {
    match w {
        "saving" => "save",
        "sending" => "send",
        "deleting" => "delete",
        "closing" => "close",
        "accepting" => "accept",
        "canceling" | "cancelling" => "cancel",
        "discarding" => "discard",
        other => other,
    }
}

/// Splits text into lowercase whole words, keeping internal apostrophes.
/// Curly apostrophes are normalized to ASCII `'`.
fn tokenize(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        let c = if ch == '\u{2019}' { '\'' } else { ch };
        if c.is_alphanumeric() {
            for lower in c.to_lowercase() {
                current.push(lower);
            }
        } else if c == '\'' && !current.is_empty() {
            current.push('\'');
        } else {
            flush_word(&mut current, &mut words);
        }
    }
    flush_word(&mut current, &mut words);
    words
}

fn flush_word(current: &mut String, words: &mut Vec<String>) {
    while current.ends_with('\'') {
        current.pop();
    }
    if !current.is_empty() {
        words.push(std::mem::take(current));
    }
}

fn is_filler(word: &str) -> bool {
    FILLER.contains(&word)
}

fn is_negator(word: &str) -> bool {
    NEGATORS.contains(&word)
}

fn is_question(tokens: &[String]) -> bool {
    for tok in tokens {
        if is_filler(tok) {
            continue;
        }
        return QUESTION_OPENERS.contains(&tok.as_str());
    }
    false
}

/// Maps a single whole word to its action intent, if unambiguous.
fn classify(word: &str) -> Option<Intent> {
    match word {
        "save" | "keep" => Some(Intent::Save),
        "send" | "submit" | "publish" | "deliver" => Some(Intent::Send),
        "accept" | "allow" | "approve" | "confirm" | "agree" | "yes" | "yeah" | "yep"
        | "continue" | "proceed" | "replace" => Some(Intent::Accept),
        "delete" | "remove" | "trash" | "erase" => Some(Intent::Delete),
        "cancel" | "abort" | "stop" | "dismiss" | "skip" => Some(Intent::Cancel),
        "discard" | "revert" => Some(Intent::Discard),
        "no" | "nope" | "decline" | "reject" | "deny" | "refuse" => Some(Intent::Refuse),
        "close" | "quit" | "exit" => Some(Intent::Close),
        _ => None,
    }
}

/// Parses the control label into a single effective action.
/// Returns `None` if no known intent appears or if conflicting intents appear together.
fn extract_control_action(tokens: &[String]) -> Option<Action> {
    let mut found: Option<Action> = None;
    let mut i = 0;

    while i < tokens.len() {
        let word = tokens[i].as_str();
        if is_negator(word) {
            if let Some(next_intent) = next_intent(tokens, i + 1) {
                let act = Action {
                    intent: next_intent.0,
                    negated: true,
                };
                if !record_unique(&mut found, act) {
                    return None;
                }
                i = next_intent.1 + 1;
                continue;
            }
            i += 1;
            continue;
        }

        if let Some(intent) = classify(word) {
            let act = Action {
                intent,
                negated: false,
            };
            if !record_unique(&mut found, act) {
                return None;
            }
        }
        i += 1;
    }

    found
}

/// Returns the next classified intent at or after `start`, skipping filler words.
/// Handles two-word forms like "do not save" by treating "do" as skipped only before "not".
fn next_intent(tokens: &[String], start: usize) -> Option<(Intent, usize)> {
    let mut i = start;
    while i < tokens.len() {
        let w = tokens[i].as_str();
        if is_filler(w) {
            i += 1;
            continue;
        }
        // Handle "save" vs "saving" inside negated forms like "without saving".
        let normalized = base_form(w);
        if let Some(intent) = classify(normalized) {
            return Some((intent, i));
        }
        // Stop scanning if an unrelated non-filler word separates the negator.
        return None;
    }
    None
}

/// Extracts the primary imperative action from a request.
///
/// Only inspects clause-initial positions (start of request or immediately after a
/// clause separator such as "and", "then", "but", "instead") so noun-phrase traps
/// like "save the cancel notes file" keep `Save` as the sole request intent.
fn extract_request_action(tokens: &[String]) -> Option<Action> {
    let mut actions = Vec::new();
    let mut at_clause_start = true;
    let mut i = 0;

    while i < tokens.len() {
        let word = tokens[i].as_str();

        if CLAUSE_BREAKS.contains(&word) {
            at_clause_start = true;
            i += 1;
            continue;
        }

        if is_filler(word) {
            i += 1;
            continue;
        }

        // Support "do not save" / "do not send" even mid-clause (e.g. "stop, do not send").
        if word == "do" {
            if tokens.get(i + 1).map(String::as_str) == Some("not") {
                if let Some((intent, idx)) = next_intent(tokens, i + 2) {
                    actions.push(Action {
                        intent,
                        negated: true,
                    });
                    at_clause_start = false;
                    i = idx + 1;
                    continue;
                }
            }
            if at_clause_start {
                i += 1;
                continue;
            }
        }

        // Explicit negations ("don't send", "never delete", "without saving") apply even after
        // a leading interjection ("stop, don't send the invoice", "wait, don't delete that").
        if is_negator(word) {
            if let Some((intent, idx)) = next_intent(tokens, i + 1) {
                actions.push(Action {
                    intent,
                    negated: true,
                });
                at_clause_start = false;
                i = idx + 1;
                continue;
            }
            at_clause_start = false;
            i += 1;
            continue;
        }

        if at_clause_start {
            if let Some(intent) = classify(word) {
                actions.push(Action {
                    intent,
                    negated: false,
                });
            }
            at_clause_start = false;
        }

        i += 1;
    }

    if actions.is_empty() {
        return None;
    }

    // If the request explicitly contains "without <intent>" or a negated action
    // alongside another verb (e.g. "close without saving"), keep the negated one
    // only when there is no conflict; otherwise fall back to the first action.
    if actions.len() == 1 {
        return Some(actions[0]);
    }

    if let Some(neg) = actions.iter().copied().find(|a| a.negated) {
        return Some(neg);
    }

    // Multiple distinct positive clause actions: unsure if they disagree.
    let first = actions[0];
    if actions.iter().all(|a| *a == first) {
        Some(first)
    } else {
        None
    }
}

fn record_unique(slot: &mut Option<Action>, next: Action) -> bool {
    match slot {
        None => {
            *slot = Some(next);
            true
        }
        Some(existing) if *existing == next => true,
        // "Close without saving" produces Close + negated Save: prefer negated Save
        // so clicking "Save" is flagged while clicking "Close" stays allowed.
        Some(existing) if existing.intent == Intent::Close && next.negated => {
            *slot = Some(next);
            true
        }
        Some(existing) if existing.negated && next.intent == Intent::Close => true,
        _ => false,
    }
}

fn compare_actions(req: Action, ctl: Action) -> Option<&'static str> {
    // Explicit negation directly opposing the control action.
    if req.negated && !ctl.negated && req.intent == ctl.intent {
        return Some(match req.intent {
            Intent::Save => "request says not to save, but control saves",
            Intent::Send => "request says not to send, but control sends",
            Intent::Accept => "request says not to accept, but control accepts",
            Intent::Delete => "request says not to delete, but control deletes",
            Intent::Cancel => "request says not to cancel, but control cancels",
            Intent::Discard => "request says not to discard, but control discards",
            Intent::Refuse => "request says not to decline, but control declines",
            Intent::Close => "request says not to close, but control closes",
        });
    }

    // Both negated on the same intent (e.g. "don't save" vs "Don't Save").
    if req.negated && ctl.negated {
        return None;
    }

    // Request is positive, control is negated on the same intent (e.g. "save" vs "Don't Save").
    if !req.negated && ctl.negated && req.intent == ctl.intent {
        return Some(match req.intent {
            Intent::Save => "request asks to save, but control does not save",
            Intent::Send => "request asks to send, but control does not send",
            Intent::Accept => "request asks to accept, but control does not accept",
            Intent::Delete => "request asks to delete, but control does not delete",
            Intent::Cancel => "request asks to cancel, but control does not cancel",
            Intent::Discard => "request asks to discard, but control does not discard",
            Intent::Refuse => "request asks to decline, but control does not decline",
            Intent::Close => "request asks to close, but control does not close",
        });
    }

    // If either side is negated on a different intent, stay conservative.
    if req.negated || ctl.negated {
        return None;
    }

    use Intent::*;
    match (req.intent, ctl.intent) {
        (Save, Cancel) => Some("request asks to save, but control says cancel"),
        (Save, Discard) => Some("request asks to save, but control discards changes"),
        (Save, Refuse) => Some("request asks to save, but control says no or declines"),
        (Save, Close) => Some("request asks to save, but control closes"),
        (Save, Delete) => Some("request asks to save, but control deletes"),

        (Send, Cancel) => Some("request asks to send, but control says cancel"),
        (Send, Discard) => Some("request asks to send, but control discards"),
        (Send, Refuse) => Some("request asks to send, but control says no or declines"),
        (Send, Delete) => Some("request asks to send, but control deletes"),
        (Send, Close) => Some("request asks to send, but control closes"),

        (Accept, Cancel) => Some("request asks to accept, but control says cancel"),
        (Accept, Discard) => Some("request asks to accept, but control discards"),
        (Accept, Refuse) => Some("request asks to accept, but control says no or declines"),
        (Accept, Close) => Some("request asks to accept, but control closes"),

        (Delete, Cancel) => Some("request asks to delete, but control says cancel"),
        (Delete, Save) => Some("request asks to delete, but control saves or keeps"),
        (Delete, Refuse) => Some("request asks to delete, but control says no or declines"),

        (Cancel, Save) => Some("request asks to cancel, but control saves"),
        (Cancel, Send) => Some("request asks to cancel, but control sends"),
        (Cancel, Accept) => Some("request asks to cancel, but control accepts or confirms"),
        (Cancel, Delete) => Some("request asks to cancel, but control deletes"),

        (Discard, Save) => Some("request asks to discard, but control saves or keeps"),
        (Discard, Send) => Some("request asks to discard, but control sends"),

        (Refuse, Save) => Some("request says no or declines, but control saves"),
        (Refuse, Send) => Some("request says no or declines, but control sends"),
        (Refuse, Accept) => Some("request says no or declines, but control accepts or says yes"),
        (Refuse, Delete) => Some("request says no or declines, but control deletes"),

        (Close, Save) => Some("request asks to close, but control saves"),
        (Close, Send) => Some("request asks to close, but control sends"),

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_vs_cancel_mismatch() {
        assert!(mismatch("save the document", "Cancel").is_some());
    }

    #[test]
    fn save_vs_discard_mismatch() {
        assert!(mismatch("Save my changes", "Discard").is_some());
    }

    #[test]
    fn save_vs_dont_save_mismatch() {
        assert!(mismatch("please save this", "Don't Save").is_some());
    }

    #[test]
    fn save_vs_close_mismatch() {
        assert!(mismatch("save it now", "Close").is_some());
    }

    #[test]
    fn save_vs_no_mismatch() {
        assert!(mismatch("save the file", "No").is_some());
    }

    #[test]
    fn send_vs_cancel_mismatch() {
        assert!(mismatch("send the email", "Cancel").is_some());
    }

    #[test]
    fn send_vs_discard_mismatch() {
        assert!(mismatch("send this reply", "Discard Draft").is_some());
    }

    #[test]
    fn send_vs_delete_mismatch() {
        assert!(mismatch("send the message", "Delete").is_some());
    }

    #[test]
    fn accept_vs_decline_mismatch() {
        assert!(mismatch("accept the invitation", "Decline").is_some());
    }

    #[test]
    fn accept_vs_no_mismatch() {
        assert!(mismatch("accept terms", "No").is_some());
    }

    #[test]
    fn yes_vs_no_mismatch() {
        assert!(mismatch("yes", "No").is_some());
    }

    #[test]
    fn yes_vs_cancel_mismatch() {
        assert!(mismatch("yes please", "Cancel").is_some());
    }

    #[test]
    fn delete_vs_cancel_mismatch() {
        assert!(mismatch("delete the old draft", "Cancel").is_some());
    }

    #[test]
    fn delete_vs_keep_mismatch() {
        assert!(mismatch("delete this file", "Keep").is_some());
    }

    #[test]
    fn delete_vs_no_mismatch() {
        assert!(mismatch("delete it", "No").is_some());
    }

    #[test]
    fn cancel_vs_save_mismatch() {
        assert!(mismatch("cancel", "Save").is_some());
    }

    #[test]
    fn cancel_vs_send_mismatch() {
        assert!(mismatch("cancel the email", "Send").is_some());
    }

    #[test]
    fn cancel_vs_delete_mismatch() {
        assert!(mismatch("cancel that", "Delete").is_some());
    }

    #[test]
    fn cancel_vs_accept_mismatch() {
        assert!(mismatch("cancel", "Accept").is_some());
    }

    #[test]
    fn discard_vs_save_mismatch() {
        assert!(mismatch("discard changes", "Save").is_some());
    }

    #[test]
    fn no_vs_yes_mismatch() {
        assert!(mismatch("no", "Yes").is_some());
    }

    #[test]
    fn no_vs_send_mismatch() {
        assert!(mismatch("no thanks", "Send").is_some());
    }

    #[test]
    fn close_vs_save_mismatch() {
        assert!(mismatch("close the window", "Save").is_some());
    }

    #[test]
    fn negated_request_vs_positive_control_mismatch() {
        assert!(mismatch("don't delete the file", "Delete").is_some());
        assert!(mismatch("do not send this message", "Send").is_some());
    }

    #[test]
    fn close_without_saving_vs_save_mismatch() {
        assert!(mismatch("close without saving", "Save").is_some());
    }

    #[test]
    fn trap_save_cancel_notes_file_vs_save() {
        assert_eq!(mismatch("save the cancel notes file", "Save"), None);
    }

    #[test]
    fn trap_close_the_tab_vs_close_tab() {
        assert_eq!(mismatch("close the tab", "Close tab"), None);
    }

    #[test]
    fn trap_delete_discard_draft_aligned() {
        assert_eq!(mismatch("delete the draft", "Discard"), None);
    }

    #[test]
    fn trap_dont_save_aligned_with_dont_save() {
        assert_eq!(mismatch("don't save", "Don't Save"), None);
    }

    #[test]
    fn trap_whole_word_no_inside_notice_and_know() {
        assert_eq!(mismatch("yes", "Notice"), None);
        assert_eq!(mismatch("accept it", "Know more"), None);
    }

    #[test]
    fn trap_question_and_ambiguous_controls_return_none() {
        assert_eq!(mismatch("what does cancel mean", "Save"), None);
        assert_eq!(mismatch("save the file", "Save or Cancel"), None);
        assert_eq!(mismatch("open settings", "Cancel"), None);
        assert_eq!(mismatch("", "Cancel"), None);
        assert_eq!(mismatch("save the file", ""), None);
    }

    // Added in integration: a leading answer or stop word must not make the click the
    // user then asks for look wrong. Each of these wrongly returned Some before the
    // "request already mentions what the control does" rule.
    #[test]
    fn answer_word_first_then_the_real_ask_is_not_blocked() {
        assert_eq!(mismatch("no wait, save it", "Save"), None);
        assert_eq!(mismatch("no, send it", "Send"), None);
        assert_eq!(mismatch("no wait, delete it", "Delete"), None);
        assert_eq!(mismatch("stop, save it", "Save"), None);
    }

    #[test]
    fn earlier_step_then_click_is_not_blocked() {
        assert_eq!(mismatch("close the dialog then click save", "Save"), None);
        assert_eq!(mismatch("cancel that, then click send", "Send"), None);
    }

    #[test]
    fn close_without_saving_allows_close_and_dont_save() {
        assert_eq!(mismatch("close without saving", "Close"), None);
        assert_eq!(mismatch("close without saving", "Don't Save"), None);
    }

    #[test]
    fn plain_contradictions_still_caught_after_the_rule() {
        assert!(mismatch("save it", "Cancel").is_some());
        assert!(mismatch("yes", "Cancel").is_some());
        assert!(mismatch("delete it", "Keep").is_some());
        assert!(mismatch("no", "Send").is_some());
    }

    #[test]
    fn trap_curly_apostrophe_negation_matches() {
        assert!(mismatch("don\u{2019}t save this", "Save").is_some());
        assert_eq!(mismatch("don\u{2019}t save this", "Don\u{2019}t Save"), None);
    }

    #[test]
    fn mid_clause_negation_after_stop_or_wait_is_blocked() {
        assert!(mismatch("stop, don't send the invoice", "Send").is_some());
        assert!(mismatch("wait, don't delete that", "Delete").is_some());
        assert!(mismatch("no, do not submit the form", "Submit").is_some());
        assert_eq!(mismatch("stop, save it", "Save"), None);
    }
}
