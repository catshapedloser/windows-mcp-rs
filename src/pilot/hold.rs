//! The countdown before something that is hard to take back. The owner can
//! let it run out, say go, or say anything else to keep it from happening.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::watch;

/// What the owner has done since the countdown started.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Voice {
    Quiet,
    /// Words are still arriving, so the clock waits.
    Talking,
    Go,
    Stay,
}

static VOICE: LazyLock<watch::Sender<Voice>> = LazyLock::new(|| watch::channel(Voice::Quiet).0);
static COUNTING: AtomicBool = AtomicBool::new(false);

/// Words that never finish must not leave it half decided.
const TALKING_LIMIT: Duration = Duration::from_secs(20);

pub(super) fn pending() -> bool {
    COUNTING.load(Ordering::SeqCst)
}

/// Every word agrees, and at least one of them means yes.
fn agrees(text: &str) -> bool {
    const YES: &[&str] = &[
        "yes", "yeah", "yep", "sure", "go", "send", "delete", "submit", "post", "do", "confirm",
        "confirmed", "proceed",
    ];
    const ALSO: &[&str] = &["ok", "okay", "ahead", "it", "that", "now", "please"];
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .filter(|w| !w.is_empty())
        .collect();
    !words.is_empty()
        && words.len() <= 6
        && words.iter().any(|w| YES.contains(w))
        && words.iter().all(|w| YES.contains(w) || ALSO.contains(w))
}

/// Words from the owner while a countdown is on. True means they were the
/// answer and go no further; anything else is also a new direction.
pub(super) fn hear(text: &str, finished: bool) -> bool {
    if !pending() || text.trim().is_empty() {
        return false;
    }
    let said = if !finished {
        Voice::Talking
    } else if agrees(text) {
        Voice::Go
    } else {
        Voice::Stay
    };
    VOICE.send_replace(said);
    said == Voice::Go
}

/// Counts `ticks` down, telling `show` what is left. True means go ahead.
pub(super) async fn count(
    ticks: u64,
    tick: Duration,
    stopped: impl Fn() -> bool,
    mut show: impl FnMut(u64),
) -> bool {
    let mut voice = VOICE.subscribe();
    VOICE.send_replace(Voice::Quiet);
    voice.mark_unchanged();
    COUNTING.store(true, Ordering::SeqCst);
    let mut left = ticks;
    let go = loop {
        if stopped() {
            break false;
        }
        let said = *voice.borrow_and_update();
        match said {
            Voice::Go => break true,
            Voice::Stay => break false,
            Voice::Talking => {
                match tokio::time::timeout(TALKING_LIMIT, voice.changed()).await {
                    Ok(Ok(())) => continue,
                    _ => break false,
                }
            }
            Voice::Quiet => {}
        }
        if left == 0 {
            break true;
        }
        show(left);
        tokio::select! {
            _ = tokio::time::sleep(tick) => left -= 1,
            _ = voice.changed() => voice.mark_changed(),
        }
    };
    COUNTING.store(false, Ordering::SeqCst);
    go
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_agreement_releases() {
        for yes in ["Send.", "yes, send it", "Go ahead.", "Okay, do it now", "delete it"] {
            assert!(agrees(yes), "{yes}");
        }
        for no in ["Wait.", "okay", "don't send it", "no", "send it to Sam instead", "hold on", ""] {
            assert!(!agrees(no), "{no}");
        }
    }

    #[tokio::test]
    async fn runs_out_goes_and_other_words_stay() {
        let ms = Duration::from_millis(20);
        let mut shown = Vec::new();
        assert!(count(3, ms, || false, |n| shown.push(n)).await);
        assert_eq!(shown, [3, 2, 1]);

        let waiting = tokio::spawn(count(500, ms, || false, |_| {}));
        tokio::time::sleep(ms * 3).await;
        assert!(pending());
        assert!(!hear("wait, change", false));
        assert!(!hear("wait, change the subject", true));
        assert!(!waiting.await.unwrap());

        let sending = tokio::spawn(count(500, ms, || false, |_| {}));
        tokio::time::sleep(ms * 3).await;
        assert!(hear("send it", true));
        assert!(sending.await.unwrap());
        assert!(!pending());
        assert!(!hear("send it", true), "nothing is waiting for an answer");
    }
}
