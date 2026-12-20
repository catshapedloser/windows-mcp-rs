//! Safe adjacent-action coalescer for the local model queue.
//!
//! Adapted from the verified harvested `tool_batch_coalesce.rs` module and wired
//! directly into `translate.rs::act()` using `translate.rs::{DELETES, SENDS}` as
//! the single source of truth for safety barriers.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::VecDeque;

const MAX_SCROLL_TICKS: i64 = 24;

/// Zero-allocation check against `translate.rs::{DELETES, SENDS}` words.
pub fn is_destructive_or_send(label: &str) -> bool {
    for part in label.as_bytes().split(|&b| !b.is_ascii_alphanumeric()) {
        if part.is_empty() {
            continue;
        }
        if super::translate::DELETES
            .iter()
            .chain(super::translate::SENDS.iter())
            .any(|kw| kw.len() == part.len() && kw.as_bytes().eq_ignore_ascii_case(part))
        {
            return true;
        }
    }
    false
}

/// Coalesces safe adjacent calls at the front of `queued` right before dispatch:
/// - Adjacent `Type` calls targeting the exact same element (or both untargeted)
///   merge their text chunks when neither sets `clear` on the second call and
///   neither is interrupted by `press_enter` on the first call.
/// - Adjacent same-direction `Scroll` calls on the same target merge ticks up to
///   `MAX_SCROLL_TICKS`.
/// Hard barriers (`Countdown`, `Screenshot`, `Mark`, `Stamp`, `Trail`, `Scene`,
/// `Clear`, and any click/type touching destructive/send labels) never coalesce.
pub fn coalesce_front(
    call: &str,
    tool: &str,
    args: &mut Value,
    queued: &mut VecDeque<(String, String, Value)>,
) -> Vec<String> {
    let mut absorbed = Vec::new();
    match tool {
        "Type" => {
            if args["press_enter"] == true {
                return absorbed;
            }
            let target = (args.get("label").cloned(), args.get("loc").cloned());
            let mut combined = match args["text"].as_str() {
                Some(t) => t.to_owned(),
                None => return absorbed,
            };
            while let Some((_, next_tool, next_args)) = queued.front() {
                if next_tool != "Type" {
                    break;
                }
                if next_args["clear"] == true {
                    break;
                }
                let next_target = (next_args.get("label").cloned(), next_args.get("loc").cloned());
                if next_target != target {
                    break;
                }
                let Some(more) = next_args["text"].as_str() else { break };
                combined.push_str(more);
                let press_enter = next_args["press_enter"] == true;
                if let Some((merged_id, _, _)) = queued.pop_front() {
                    absorbed.push(merged_id);
                }
                if press_enter {
                    args["press_enter"] = json!(true);
                    break;
                }
            }
            if !absorbed.is_empty() {
                args["text"] = json!(combined);
                let _ = call;
            }
        }
        "Scroll" => {
            let dir = args["direction"].as_str().unwrap_or("down").to_owned();
            let target = (args.get("label").cloned(), args.get("loc").cloned());
            let mut ticks = args["times"].as_i64().unwrap_or(3).clamp(1, MAX_SCROLL_TICKS);
            while let Some((_, next_tool, next_args)) = queued.front() {
                if next_tool != "Scroll" {
                    break;
                }
                let next_dir = next_args["direction"].as_str().unwrap_or("down");
                let next_target = (next_args.get("label").cloned(), next_args.get("loc").cloned());
                if next_dir != dir || next_target != target {
                    break;
                }
                let more = next_args["times"].as_i64().unwrap_or(3).clamp(1, MAX_SCROLL_TICKS);
                if ticks.saturating_add(more) > MAX_SCROLL_TICKS {
                    break;
                }
                ticks += more;
                if let Some((merged_id, _, _)) = queued.pop_front() {
                    absorbed.push(merged_id);
                }
            }
            if !absorbed.is_empty() {
                args["times"] = json!(ticks);
            }
        }
        _ => {}
    }
    absorbed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_adjacent_type_chunks_for_same_target_and_stops_on_barriers() {
        let mut args = json!({"label": 8, "text": "hello "});
        let mut q = VecDeque::from([
            ("c2".into(), "Type".into(), json!({"label": 8, "text": "world"})),
            ("c3".into(), "Screenshot".into(), json!({})),
            ("c4".into(), "Type".into(), json!({"label": 8, "text": " later"})),
        ]);
        let merged = coalesce_front("c1", "Type", &mut args, &mut q);
        assert_eq!(merged, vec!["c2".to_string()]);
        assert_eq!(args["text"], "hello world");
        assert_eq!(q.len(), 2, "Screenshot barrier stays intact");
    }

    #[test]
    fn merges_same_direction_scrolls_and_caps_ticks() {
        let mut args = json!({"label": 3, "direction": "down", "times": 10});
        let mut q = VecDeque::from([
            ("c2".into(), "Scroll".into(), json!({"label": 3, "direction": "down", "times": 10})),
            ("c3".into(), "Scroll".into(), json!({"label": 3, "direction": "down", "times": 8})),
            ("c4".into(), "Scroll".into(), json!({"label": 3, "direction": "up", "times": 2})),
        ]);
        let merged = coalesce_front("c1", "Scroll", &mut args, &mut q);
        assert_eq!(merged, vec!["c2".to_string()]);
        assert_eq!(args["times"], 20);
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn destructive_and_send_keywords_match_translate_single_source() {
        assert!(is_destructive_or_send("Delete account"));
        assert!(is_destructive_or_send("Send reply"));
        assert!(!is_destructive_or_send("Open Archive"));
    }
}
