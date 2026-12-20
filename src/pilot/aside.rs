//! A second job, asked for while the first is still working. It runs on its own
//! model lane and stays behind: it never brings a window forward.

use super::codex::Sink;
use serde_json::Value;

/// Ways of asking for both at once, matched as whole words.
const ALONGSIDE: &[&str] = &[
    "in the background",
    "in background",
    "in the terminal",
    "meanwhile",
    "in the meantime",
    "at the same time",
    "in parallel",
    "on the side",
    "while you do that",
    "while you are doing that",
    "while youre doing that",
    "while you work",
    "while that runs",
    "while thats running",
    "while that is running",
];

pub fn asked(text: &str) -> bool {
    let plain: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let said = format!(" {} ", plain.split_whitespace().collect::<Vec<_>>().join(" "));
    ALONGSIDE.iter().any(|phrase| said.contains(&format!(" {phrase} ")))
}

/// Told to the model on the second lane with every turn.
pub const NOTE: &str = "This is a second job. Another of the owner's jobs is still working on screen, so stay behind it: use the shell, files and background app actions, open apps with `open -g`, and never bring a window forward, move the real pointer or type into the app in front.";

/// Marks everything the second lane says, so the app can show it beside the
/// main job without touching that job's status.
pub(super) fn tagged(main: Sink) -> Sink {
    let (lane, mut said) = tokio::sync::mpsc::channel::<(u64, Value)>(32);
    tokio::spawn(async move {
        while let Some((to, mut packet)) = said.recv().await {
            if let Some(fields) = packet.as_object_mut() {
                fields.insert("lane".into(), "side".into());
            }
            if main.send((to, packet)).await.is_err() {
                break;
            }
        }
    });
    lane
}

/// Per-window lease table preventing concurrent background lanes from mutating
/// the same window handle at the same instant. Stale leases auto-expire after 30 s.
#[derive(Default)]
struct WindowLeases {
    owners: std::collections::HashMap<u32, (String, std::time::Instant)>,
}

#[allow(dead_code)]
impl WindowLeases {
    const TTL: std::time::Duration = std::time::Duration::from_secs(30);

    fn try_acquire(&mut self, window_id: u32, lane_id: &str, now: std::time::Instant) -> Result<(), String> {
        self.owners.retain(|_, (_, at)| now.duration_since(*at) < Self::TTL);
        if let Some((owner, _)) = self.owners.get(&window_id) {
            if owner != lane_id {
                return Err(format!(
                    "Window {window_id} is leased by another active lane; wait or use a different window."
                ));
            }
        }
        self.owners.insert(window_id, (lane_id.to_owned(), now));
        Ok(())
    }

    fn release_lane(&mut self, lane_id: &str) {
        self.owners.retain(|_, (owner, _)| owner != lane_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_that_ask_for_both_start_a_second_job() {
        for said in [
            "In the background, check how full my disk is",
            "Meanwhile draft a reply to Sam",
            "and while you're doing that look up the part number",
            "run it in the terminal",
            "open my calendar at the same time",
        ] {
            assert!(asked(said), "{said}");
        }
        for said in [
            "change the background color to blue",
            "actually open Notes instead",
            "wait, use the other window",
            "what time is it",
        ] {
            assert!(!asked(said), "{said}");
        }
    }

    #[tokio::test]
    async fn the_second_lane_says_which_lane_it_is() {
        let (main, mut heard) = tokio::sync::mpsc::channel(4);
        tagged(main).send((7, serde_json::json!({"phase":"codex_text"}))).await.unwrap();
        let (to, packet) = heard.recv().await.unwrap();
        assert_eq!((to, packet["lane"].as_str()), (7, Some("side")));
    }

    #[test]
    fn window_leases_prevent_cross_lane_collisions_and_release_cleanly() {
        let mut table = WindowLeases::default();
        let now = std::time::Instant::now();
        assert!(table.try_acquire(101, "lane-main", now).is_ok());
        assert!(table.try_acquire(101, "lane-main", now).is_ok(), "re-entrant same lane");
        assert!(table.try_acquire(101, "lane-side-1", now).is_err(), "other lane blocked");
        assert!(table.try_acquire(202, "lane-side-1", now).is_ok(), "different window allowed");
        table.release_lane("lane-main");
        assert!(table.try_acquire(101, "lane-side-1", now).is_ok(), "released window available");
        let later = now + WindowLeases::TTL + std::time::Duration::from_secs(1);
        assert!(table.try_acquire(101, "lane-side-2", later).is_ok(), "expired lease auto-released");
    }
}
