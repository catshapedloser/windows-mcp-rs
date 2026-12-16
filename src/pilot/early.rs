//! Start on a request while it is still being spoken. Whole sentences go to
//! the model as soon as more words follow them; the final sends only the rest,
//! so nothing already under way is asked for twice.

#[derive(Debug, PartialEq)]
pub(super) enum Rest {
    /// Nothing went early: send the final as it is.
    All,
    /// The early words were the whole request.
    Nothing,
    More(String),
}

#[derive(Default)]
pub(super) struct Early {
    sent: Option<(u64, String)>,
}

/// The recognizer's words without case or punctuation, for comparing revisions.
fn plain(words: &[&str]) -> String {
    words
        .join(" ")
        .to_lowercase()
        .replace(|c: char| !c.is_alphanumeric() && !c.is_whitespace(), "")
}

/// The whole sentences at the front of `text`: at least five words ending in
/// a stop, with two or more words already spoken after them.
fn sentences(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let end = (5..=words.len().checked_sub(2)?)
        .rev()
        .find(|&n| words[n - 1].ends_with(['.', '?', '!']))?;
    Some(words[..end].join(" "))
}

impl Early {
    /// The words to start on now. Once per utterance.
    pub fn partial(&mut self, id: u64, text: &str) -> Option<String> {
        if self.sent.as_ref().is_some_and(|(sent, _)| *sent == id) {
            return None;
        }
        let start = sentences(text)?;
        self.sent = Some((id, start.clone()));
        Some(start)
    }

    /// The model never got them.
    pub fn forget(&mut self) {
        self.sent = None;
    }

    /// What the final still has to say.
    pub fn rest(&mut self, id: u64, full: &str) -> Rest {
        let Some((sent, start)) = self.sent.take() else {
            return Rest::All;
        };
        if sent != id {
            return Rest::All;
        }
        let words: Vec<&str> = full.split_whitespace().collect();
        let heard: Vec<&str> = start.split_whitespace().collect();
        if words.len() >= heard.len() && plain(&words[..heard.len()]) == plain(&heard) {
            match words[heard.len()..].join(" ") {
                rest if rest.is_empty() => Rest::Nothing,
                rest => Rest::More(rest),
            }
        } else {
            // The recognizer changed its mind about the start.
            Rest::More(format!("I was misheard at first. My whole request is: {full}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_sentences_with_more_to_come_start_early() {
        let mut early = Early::default();
        assert_eq!(early.partial(1, "Open the board."), None, "nothing follows yet");
        assert_eq!(early.partial(1, "Sure. Thanks so much for that"), None, "too short to act on");
        assert_eq!(early.partial(1, "Go to my ticket board and"), None);
        assert_eq!(
            early.partial(1, "Go to my ticket board. Then tell me"),
            Some("Go to my ticket board.".into())
        );
        assert_eq!(early.partial(1, "Go to my ticket board. Then tell me. What is new"), None);
    }

    #[test]
    fn the_final_sends_only_what_is_new() {
        let start = "Send Sam the monthly report.";
        let heard = |full: &str| {
            let mut early = Early::default();
            early.partial(7, &format!("{start} And also"));
            early.rest(7, full)
        };
        assert_eq!(heard("send Sam the monthly report"), Rest::Nothing);
        assert_eq!(
            heard("Send Sam the monthly report, and close mail."),
            Rest::More("and close mail.".into())
        );
        assert!(matches!(heard("Send Pam the monthly report."), Rest::More(t) if t.contains("Pam")));
        assert_eq!(Early::default().rest(7, "anything"), Rest::All);
        let mut early = Early::default();
        early.partial(7, &format!("{start} And also"));
        assert_eq!(early.rest(8, "a new request"), Rest::All, "another utterance");
    }
}
