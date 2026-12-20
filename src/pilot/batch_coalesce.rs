//! Safe Multi-Step Batch Coalescer (`AF-25`).
//!
//! Fuses adjacent safe, reversible GUI steps into fewer OS dispatch/settle
//! rounds while preserving:
//! 1. Ordered 1-to-1 `covered_call_ids: Vec<String>` attribution for MCP `Batch`.
//! 2. Strict ASCII word-boundary `BARRIER_WORDS` checks (so `"Reply to Sender"`
//!    is never falsely blocked by `"send"`, while `"Send Email"` ALWAYS acts as
//!    a hard barrier).
//! 3. Strict `FieldKind::ChatOrCompose` non-Return-fuse safety (only
//!    `FieldKind::SearchOrAddress` may fuse a trailing `Return`/`Enter`).

#![forbid(unsafe_code)]

use serde_json::{json, Value};

const BARRIER_WORDS: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "discard",
    "trash",
    "empty",
    "pay",
    "buy",
    "purchase",
    "order",
    "checkout",
    "transfer",
    "wire",
    "approve",
    "overwrite",
    "unsubscribe",
    "deactivate",
    "send",
    "post",
    "publish",
    "submit",
    "confirm",
];

fn has_barrier_word(label: &str) -> bool {
    label
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| !w.is_empty() && BARRIER_WORDS.contains(&w))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Control,
    SearchOrAddress,
    ChatOrCompose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchStepKind {
    Move {
        x: i32,
        y: i32,
    },
    Click {
        target_id: u32,
        x: i32,
        y: i32,
        label: String,
        field: FieldKind,
    },
    Type {
        text: String,
    },
    Key {
        key: String,
    },
    Scroll {
        dy: i32,
    },
    Screenshot,
    HoldCountdown {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedCall {
    pub call_id: String,
    pub kind: BatchStepKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoalescedStep {
    FocusAndType {
        target_id: u32,
        x: i32,
        y: i32,
        text: String,
        press_return: bool,
        covered_call_ids: Vec<String>,
    },
    MergedScroll {
        dy: i32,
        covered_call_ids: Vec<String>,
    },
    Single {
        call_id: String,
        kind: BatchStepKind,
        barrier_after: bool,
    },
}

fn is_hard_barrier(step: &BatchStepKind) -> bool {
    match step {
        BatchStepKind::Screenshot | BatchStepKind::HoldCountdown { .. } => true,
        BatchStepKind::Click { label, .. } => has_barrier_word(label),
        BatchStepKind::Key { key } => {
            let k = key.to_ascii_lowercase();
            k == "return" || k == "enter" || k.contains("delete") || k.contains("backspace")
        }
        _ => false,
    }
}

/// Coalesces adjacent safe reversible calls into fewer OS dispatch rounds while
/// guaranteeing 1-to-1 ordered `covered_call_ids` attribution and strict barriers.
pub fn coalesce_calls(calls: &[QueuedCall]) -> Vec<CoalescedStep> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < calls.len() {
        if is_hard_barrier(&calls[i].kind) {
            out.push(CoalescedStep::Single {
                call_id: calls[i].call_id.clone(),
                kind: calls[i].kind.clone(),
                barrier_after: true,
            });
            i += 1;
            continue;
        }

        // Fuse redundant Move immediately before non-barrier Click at same point (<= 4 px).
        let mut absorbed_move_id: Option<String> = None;
        if let (
            BatchStepKind::Move { x: mx, y: my },
            Some(QueuedCall {
                kind: BatchStepKind::Click { x: cx, y: cy, .. },
                ..
            }),
        ) = (&calls[i].kind, calls.get(i + 1))
        {
            if (*mx - *cx).abs() <= 4
                && (*my - *cy).abs() <= 4
                && !is_hard_barrier(&calls[i + 1].kind)
            {
                absorbed_move_id = Some(calls[i].call_id.clone());
                i += 1;
            }
        }

        // Fuse Click(SearchOrAddress | ChatOrCompose) + adjacent Type(s)
        // (+ Return ONLY for SearchOrAddress, NEVER for ChatOrCompose).
        if let BatchStepKind::Click {
            target_id,
            x,
            y,
            field,
            ..
        } = &calls[i].kind
        {
            if matches!(
                field,
                FieldKind::SearchOrAddress | FieldKind::ChatOrCompose
            ) {
                if let Some(QueuedCall {
                    kind: BatchStepKind::Type { text },
                    ..
                }) = calls.get(i + 1)
                {
                    let mut ids = Vec::new();
                    if let Some(mid) = absorbed_move_id.take() {
                        ids.push(mid);
                    }
                    ids.push(calls[i].call_id.clone());
                    ids.push(calls[i + 1].call_id.clone());
                    let mut combined = text.clone();
                    let mut step = 2usize;
                    while let Some(QueuedCall {
                        call_id,
                        kind: BatchStepKind::Type { text: more },
                    }) = calls.get(i + step)
                    {
                        combined.push_str(more);
                        ids.push(call_id.clone());
                        step += 1;
                    }
                    let mut press_return = false;
                    if *field == FieldKind::SearchOrAddress {
                        if let Some(QueuedCall {
                            call_id,
                            kind: BatchStepKind::Key { key },
                        }) = calls.get(i + step)
                        {
                            if key.eq_ignore_ascii_case("return")
                                || key.eq_ignore_ascii_case("enter")
                            {
                                press_return = true;
                                ids.push(call_id.clone());
                                step += 1;
                            }
                        }
                    }
                    out.push(CoalescedStep::FocusAndType {
                        target_id: *target_id,
                        x: *x,
                        y: *y,
                        text: combined,
                        press_return,
                        covered_call_ids: ids,
                    });
                    i += step;
                    continue;
                }
            }
        }

        // Fuse consecutive same-direction Scrolls (capped at +-24 ticks).
        if let BatchStepKind::Scroll { dy } = calls[i].kind {
            if dy != 0 {
                let mut total = dy;
                let mut ids = vec![calls[i].call_id.clone()];
                let mut step = 1usize;
                while let Some(QueuedCall {
                    call_id,
                    kind: BatchStepKind::Scroll { dy: next_dy },
                }) = calls.get(i + step)
                {
                    if next_dy.signum() == dy.signum() && (total + next_dy).abs() <= 24 {
                        total += next_dy;
                        ids.push(call_id.clone());
                        step += 1;
                    } else {
                        break;
                    }
                }
                if ids.len() > 1 {
                    out.push(CoalescedStep::MergedScroll {
                        dy: total,
                        covered_call_ids: ids,
                    });
                    i += step;
                    continue;
                }
            }
        }

        if let Some(mid) = absorbed_move_id {
            out.push(CoalescedStep::Single {
                call_id: mid,
                kind: calls[i - 1].kind.clone(),
                barrier_after: false,
            });
        }
        out.push(CoalescedStep::Single {
            call_id: calls[i].call_id.clone(),
            kind: calls[i].kind.clone(),
            barrier_after: false,
        });
        i += 1;
    }
    out
}

fn json_step_to_queued(idx: usize, step: &Value) -> Option<QueuedCall> {
    // Fail closed if the step carries ANY routing, DAG, conditional, lock,
    // window-targeting, or error-policy metadata so coalescing NEVER drops it.
    let obj = step.as_object()?;
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "tool" | "args" | "id"))
    {
        return None;
    }
    let tool = obj.get("tool")?.as_str()?;
    let args = obj.get("args").unwrap_or(&Value::Null);
    if let Some(aobj) = args.as_object() {
        if aobj.keys().any(|k| {
            matches!(
                k.as_str(),
                "computer" | "window_handle" | "target_window" | "window"
            )
        }) {
            return None;
        }
    }
    let call_id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("step_{idx}"));

    let loc_xy = |a: &Value| -> Option<(i32, i32)> {
        let arr = a.get("loc")?.as_array()?;
        if arr.len() < 2 {
            return None;
        }
        Some((arr[0].as_i64()? as i32, arr[1].as_i64()? as i32))
    };

    let kind = match tool {
        "Move" => {
            if args.get("drag").and_then(|v| v.as_bool()).unwrap_or(false) {
                return None;
            }
            let (x, y) = loc_xy(args)?;
            BatchStepKind::Move { x, y }
        }
        "Click" => {
            if args.get("button").and_then(|v| v.as_str()).is_some_and(|b| b != "left")
                || args.get("clicks").and_then(|v| v.as_u64()).is_some_and(|c| c != 1)
            {
                return None;
            }
            let (x, y) = loc_xy(args)?;
            let target_id = args.get("label").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let label = args
                .get("target_name")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let field = match args.get("field_kind").and_then(|v| v.as_str()) {
                Some("search" | "address") => FieldKind::SearchOrAddress,
                Some("chat" | "compose") => FieldKind::ChatOrCompose,
                _ => FieldKind::Control,
            };
            BatchStepKind::Click {
                target_id,
                x,
                y,
                label,
                field,
            }
        }
        "Type" => {
            if args.get("loc").is_some()
                || args.get("label").is_some()
                || args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false)
                || args.get("press_enter").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                return None;
            }
            let text = args.get("text")?.as_str()?.to_owned();
            BatchStepKind::Type { text }
        }
        "Shortcut" => {
            let key = args.get("shortcut")?.as_str()?.to_owned();
            BatchStepKind::Key { key }
        }
        "Scroll" => {
            if args.get("loc").is_some()
                || args.get("type").and_then(|v| v.as_str()).is_some_and(|t| t != "vertical")
            {
                return None;
            }
            let dir = args.get("direction").and_then(|v| v.as_str()).unwrap_or("down");
            let ticks = args.get("wheel_times").and_then(|v| v.as_i64()).unwrap_or(3) as i32;
            let dy = match dir {
                "down" => ticks.abs(),
                "up" => -ticks.abs(),
                _ => return None,
            };
            BatchStepKind::Scroll { dy }
        }
        "Screenshot" | "Snapshot" | "Look" => BatchStepKind::Screenshot,
        "Hold" => BatchStepKind::HoldCountdown {
            reason: args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("countdown")
                .to_owned(),
        },
        _ => return None,
    };
    Some(QueuedCall { call_id, kind })
}

/// Safely coalesces an MCP `Batch` JSON `steps` array when opted in (`coalesce: true`),
/// returning `(coalesced_steps, steps_saved)` while preserving 1-to-1 `covered_call_ids`
/// and leaving unsupported or barrier steps untouched.
pub fn coalesce_batch_json_steps(steps: &[Value]) -> (Vec<Value>, usize) {
    if steps.len() < 2 {
        return (steps.to_vec(), 0);
    }
    let mut queued = Vec::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        let Some(q) = json_step_to_queued(idx, step) else {
            return (steps.to_vec(), 0);
        };
        queued.push(q);
    }
    let plan = coalesce_calls(&queued);
    if plan.len() >= steps.len() {
        return (steps.to_vec(), 0);
    }
    let mut out = Vec::with_capacity(plan.len());
    let mut by_id: std::collections::HashMap<String, Value> = queued
        .iter()
        .zip(steps.iter())
        .map(|(q, v)| (q.call_id.clone(), v.clone()))
        .collect();

    for item in plan {
        match item {
            CoalescedStep::FocusAndType {
                target_id,
                x,
                y,
                text,
                press_return,
                covered_call_ids,
            } => {
                let mut args = json!({
                    "loc": [x, y],
                    "text": text,
                    "press_enter": press_return,
                });
                if target_id > 0 {
                    args["label"] = json!(target_id);
                }
                for cid in &covered_call_ids {
                    if let Some(orig) = by_id.get(cid) {
                        if let Some(nm) = orig.get("args").and_then(|a| a.get("target_name")).and_then(|v| v.as_str()) {
                            args["target_name"] = json!(nm);
                            break;
                        }
                        if let Some(nm) = orig.get("args").and_then(|a| a.get("name")).and_then(|v| v.as_str()) {
                            args["name"] = json!(nm);
                            break;
                        }
                    }
                }
                out.push(json!({
                    "tool": "Type",
                    "args": args,
                    "covered_call_ids": covered_call_ids,
                }));
            }
            CoalescedStep::MergedScroll {
                dy,
                covered_call_ids,
            } => {
                let dir = if dy >= 0 { "down" } else { "up" };
                out.push(json!({
                    "tool": "Scroll",
                    "args": {
                        "direction": dir,
                        "type": "vertical",
                        "wheel_times": dy.unsigned_abs(),
                    },
                    "covered_call_ids": covered_call_ids,
                }));
            }
            CoalescedStep::Single {
                call_id,
                kind: _,
                barrier_after: _,
            } => {
                if let Some(orig) = by_id.remove(&call_id) {
                    out.push(orig);
                }
            }
        }
    }
    let saved = steps.len().saturating_sub(out.len());
    (out, saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_preserving_call_ids_and_word_boundary_barriers() {
        let calls = vec![
            QueuedCall {
                call_id: "c1".into(),
                kind: BatchStepKind::Move { x: 120, y: 40 },
            },
            QueuedCall {
                call_id: "c2".into(),
                kind: BatchStepKind::Click {
                    target_id: 3,
                    x: 121,
                    y: 41,
                    label: "Search".into(),
                    field: FieldKind::SearchOrAddress,
                },
            },
            QueuedCall {
                call_id: "c3".into(),
                kind: BatchStepKind::Type {
                    text: "Q4 ".into(),
                },
            },
            QueuedCall {
                call_id: "c4".into(),
                kind: BatchStepKind::Type {
                    text: "report".into(),
                },
            },
            QueuedCall {
                call_id: "c5".into(),
                kind: BatchStepKind::Key {
                    key: "Return".into(),
                },
            },
            QueuedCall {
                call_id: "c6".into(),
                kind: BatchStepKind::Click {
                    target_id: 9,
                    x: 300,
                    y: 500,
                    label: "Reply to Sender".into(),
                    field: FieldKind::ChatOrCompose,
                },
            },
            QueuedCall {
                call_id: "c7".into(),
                kind: BatchStepKind::Type {
                    text: "Looks good".into(),
                },
            },
            QueuedCall {
                call_id: "c8".into(),
                kind: BatchStepKind::Key {
                    key: "Return".into(),
                },
            },
            QueuedCall {
                call_id: "c9".into(),
                kind: BatchStepKind::Click {
                    target_id: 12,
                    x: 400,
                    y: 500,
                    label: "Send Email".into(),
                    field: FieldKind::Control,
                },
            },
        ];

        let plan = coalesce_calls(&calls);
        assert_eq!(plan.len(), 4);
        assert_eq!(
            plan[0],
            CoalescedStep::FocusAndType {
                target_id: 3,
                x: 121,
                y: 41,
                text: "Q4 report".into(),
                press_return: true,
                covered_call_ids: vec![
                    "c1".into(),
                    "c2".into(),
                    "c3".into(),
                    "c4".into(),
                    "c5".into()
                ],
            }
        );
        assert_eq!(
            plan[1],
            CoalescedStep::FocusAndType {
                target_id: 9,
                x: 300,
                y: 500,
                text: "Looks good".into(),
                press_return: false,
                covered_call_ids: vec!["c6".into(), "c7".into()],
            }
        );
        assert!(matches!(
            plan[2],
            CoalescedStep::Single {
                ref call_id,
                barrier_after: true,
                ..
            } if call_id == "c8"
        ));
        assert!(matches!(
            plan[3],
            CoalescedStep::Single {
                ref call_id,
                barrier_after: true,
                ..
            } if call_id == "c9"
        ));
    }

    #[test]
    fn json_batch_coalescer_fuses_scrolls_and_search_type_while_blocking_commit_barriers() {
        let steps = vec![
            json!({"id": "s1", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
            json!({"id": "s2", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 4}}),
            json!({"id": "s3", "tool": "Click", "args": {"loc": [400, 500], "name": "Send Email"}}),
        ];
        let (out, saved) = coalesce_batch_json_steps(&steps);
        assert_eq!(saved, 1);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["tool"], "Scroll");
        assert_eq!(out[0]["args"]["wheel_times"], 7);
        assert_eq!(out[0]["covered_call_ids"], json!(["s1", "s2"]));
        assert_eq!(out[1]["id"], "s3");

        // Preserves `name` / `target_name` on fused FocusAndType steps.
        let search_steps = vec![
            json!({"id": "a1", "tool": "Click", "args": {"loc": [100, 50], "field_kind": "search", "target_name": "Search Bar"}}),
            json!({"id": "a2", "tool": "Type", "args": {"text": "quarterly"}}),
        ];
        let (merged_search, saved_search) = coalesce_batch_json_steps(&search_steps);
        assert_eq!(saved_search, 1);
        assert_eq!(merged_search[0]["args"]["target_name"], "Search Bar");
    }

    #[test]
    fn json_batch_coalescer_bails_out_on_cross_computer_and_dag_metadata_steps() {
        let cases: &[(&str, Vec<Value>)] = &[
            (
                "cross_computer_top_level",
                vec![
                    json!({"id": "w1", "computer": "windows", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                    json!({"id": "m1", "computer": "macbook", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                ],
            ),
            (
                "args_computer",
                vec![
                    json!({"id": "a1", "tool": "Scroll", "args": {"computer": "windows", "direction": "down", "wheel_times": 3}}),
                    json!({"id": "a2", "tool": "Scroll", "args": {"computer": "macbook", "direction": "down", "wheel_times": 3}}),
                ],
            ),
            (
                "depends_on_and_save_as",
                vec![
                    json!({"id": "d1", "save_as": "s1", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                    json!({"id": "d2", "depends_on": ["s1"], "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                ],
            ),
            (
                "on_error_and_lock",
                vec![
                    json!({"id": "e1", "on_error": "continue", "lock": "ui", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                    json!({"id": "e2", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                ],
            ),
            (
                "target_window_when_if_timeout",
                vec![
                    json!({"id": "t1", "target_window": "Mail", "when": "always", "if": "ok", "timeout": 5000, "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                    json!({"id": "t2", "tool": "Scroll", "args": {"direction": "down", "wheel_times": 3}}),
                ],
            ),
        ];
        for (name, steps) in cases {
            let (out, saved) = coalesce_batch_json_steps(steps);
            assert_eq!(saved, 0, "case {name} must NOT fuse steps with routing/DAG metadata");
            assert_eq!(out, *steps, "case {name} must preserve steps verbatim");
        }
    }
}
