//! KV-safe 5-section structured context compactor with lossless 0600 archiving
//! and complete tool-call/result pair preservation.
//!
//! Replaces per-step in-place prefix mutations (`keep_newest_picture`, `make_room`)
//! that invalidated `llama-server` KV cache prefixes on every multi-screenshot turn.
//! While under text AND ~20 MB screenshot budgets, earlier messages remain 100%
//! byte-identical (zero KV churn). When a budget trips, raw middle exchanges are
//! archived to a `0600` JSONL file first (when configured), the original user task
//! and latest complete (assistant tool_calls + tool replies [+ trailing screenshot])
//! exchange are preserved intact, and the middle is replaced by a deterministic
//! 5-section handoff (`Goal`, `Completed`, `CurrentState`, `OpenRisks`, `NextStep`).

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Default text character budget before rolling a compaction epoch.
pub const DEFAULT_MAX_TEXT_BYTES: usize = 32_000;
/// Default accumulated screenshot byte budget (~20 MB) before rolling an epoch.
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactConfig {
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
    pub archive_dir: Option<PathBuf>,
}

impl Default for CompactConfig {
    fn default() -> Self {
        Self {
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
            max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
            archive_dir: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactContext<'a> {
    pub turn_id: &'a str,
    pub original_task: &'a str,
    pub completed_facts: &'a [String],
    pub current_state: &'a str,
    pub open_risks: &'a [String],
    pub next_step: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionReport {
    pub compacted: bool,
    pub archived_count: usize,
    pub kept_count: usize,
    pub epoch: u64,
    pub kv_prefix_preserved: bool,
    pub archive_path: Option<PathBuf>,
}

/// Counts text bytes in one OpenAI-style chat message.
pub fn message_text_bytes(message: &Value) -> usize {
    match &message["content"] {
        Value::String(said) => said.len(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .map(str::len)
            .sum(),
        _ => 0,
    }
}

/// Estimates raw image payload bytes carried by `image_url` entries in one message.
pub fn message_image_bytes(message: &Value) -> usize {
    let Some(parts) = message["content"].as_array() else {
        return 0;
    };
    parts
        .iter()
        .filter(|part| part["type"] == "image_url")
        .filter_map(|part| part["image_url"]["url"].as_str())
        .map(|url| {
            if let Some((_, b64)) = url.split_once("base64,") {
                (b64.len() * 3) / 4
            } else {
                url.len()
            }
        })
        .sum()
}

/// Finds the start index of the latest complete exchange tail in `messages`
/// (where `messages[0]` is the immutable original user task).
/// Guarantees an `assistant` message with `tool_calls` is NEVER separated from
/// its matching `role="tool"` results (or trailing screenshot/steer `user` part).
fn latest_complete_tail_start(messages: &[Value]) -> usize {
    if messages.len() <= 1 {
        return messages.len();
    }
    let mut idx = messages.len() - 1;
    // Include trailing user-role screenshots/steers attached right after tool results.
    while idx > 1 && messages[idx]["role"] == "user" {
        if messages[idx - 1]["role"] == "tool" || messages[idx - 1]["role"] == "user" {
            idx -= 1;
        } else {
            break;
        }
    }
    // Walk back across every contiguous tool result to its issuing assistant message.
    while idx > 1 && messages[idx]["role"] == "tool" {
        idx -= 1;
    }
    if idx > 1 && messages[idx]["role"] == "assistant" {
        return idx;
    }
    // Never slice inside an assistant/tool pair: if idx landed on 1 (only 1 exchange
    // after head), keep from 1 so middle is empty.
    idx.max(1)
}

fn build_five_section_summary(epoch_next: u64, ctx: &CompactContext<'_>) -> String {
    let completed = if ctx.completed_facts.is_empty() {
        "- (none recorded)".to_owned()
    } else {
        ctx.completed_facts
            .iter()
            .rev()
            .take(16)
            .rev()
            .map(|s| format!("- {s}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let risks = if ctx.open_risks.is_empty() {
        "- (none)".to_owned()
    } else {
        ctx.open_risks
            .iter()
            .map(|s| format!("- {s}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let state = if ctx.current_state.trim().is_empty() {
        "latest screen view attached below"
    } else {
        ctx.current_state.trim()
    };
    let next = if ctx.next_step.trim().is_empty() {
        "continue from latest state"
    } else {
        ctx.next_step.trim()
    };
    format!(
        "[COMPACTED EPOCH {epoch_next}]\n1. Goal: {}\n2. Completed:\n{completed}\n3. CurrentState: {state}\n4. OpenRisks:\n{risks}\n5. NextStep: {next}",
        ctx.original_task
    )
}

fn archive_middle_jsonl(
    dir: &Path,
    turn_id: &str,
    epoch: u64,
    middle: &[Value],
) -> Option<PathBuf> {
    if std::fs::create_dir_all(dir).is_err() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let safe_id: String = turn_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    let filename = if safe_id.is_empty() {
        "turn-archive.jsonl".to_owned()
    } else {
        format!("{safe_id}.jsonl")
    };
    let path = dir.join(filename);
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path).ok()?;
    let record = json!({
        "epoch": epoch,
        "turn_id": turn_id,
        "archived_count": middle.len(),
        "messages": middle,
    });
    let line = serde_json::to_string(&record).ok()?;
    writeln!(file, "{line}").ok()?;
    Some(path)
}

/// Compacts `messages` (where `messages[0]` is the original user request) ONLY when
/// total text bytes exceed `cfg.max_text_bytes` OR total image bytes exceed
/// `cfg.max_image_bytes`. Leaves earlier messages completely untouched otherwise so
/// KV cache prefixes stay 100% valid across turns.
pub fn compact_if_needed(
    messages: &mut Vec<Value>,
    epoch: &mut u64,
    cfg: &CompactConfig,
    ctx: &CompactContext<'_>,
) -> CompactionReport {
    let total_text: usize = messages.iter().map(message_text_bytes).sum();
    let total_images: usize = messages.iter().map(message_image_bytes).sum();
    if total_text <= cfg.max_text_bytes && total_images <= cfg.max_image_bytes {
        return CompactionReport {
            compacted: false,
            archived_count: 0,
            kept_count: messages.len(),
            epoch: *epoch,
            kv_prefix_preserved: true,
            archive_path: None,
        };
    }

    if messages.len() <= 2 {
        return CompactionReport {
            compacted: false,
            archived_count: 0,
            kept_count: messages.len(),
            epoch: *epoch,
            kv_prefix_preserved: true,
            archive_path: None,
        };
    }

    let tail_start = latest_complete_tail_start(messages);
    if tail_start <= 1 {
        return CompactionReport {
            compacted: false,
            archived_count: 0,
            kept_count: messages.len(),
            epoch: *epoch,
            kv_prefix_preserved: true,
            archive_path: None,
        };
    }

    let head = messages[0].clone();
    let middle = messages[1..tail_start].to_vec();
    let tail = messages[tail_start..].to_vec();
    let next_epoch = *epoch + 1;

    let summary = json!({
        "role": "user",
        "content": build_five_section_summary(next_epoch, ctx),
    });

    let mut rebuilt = Vec::with_capacity(2 + tail.len());
    rebuilt.push(head);
    rebuilt.push(summary);
    rebuilt.extend(tail);

    // Defensive protocol check BEFORE archiving to disk so a rejected compaction
    // can never append phantom/duplicate JSONL archive records.
    if !tool_pairs_valid(&rebuilt) {
        return CompactionReport {
            compacted: false,
            archived_count: 0,
            kept_count: messages.len(),
            epoch: *epoch,
            kv_prefix_preserved: true,
            archive_path: None,
        };
    }

    let archive_path = cfg
        .archive_dir
        .as_deref()
        .and_then(|dir| archive_middle_jsonl(dir, ctx.turn_id, next_epoch, &middle));

    let archived_count = middle.len();
    *epoch = next_epoch;
    *messages = rebuilt;
    CompactionReport {
        compacted: true,
        archived_count,
        kept_count: messages.len(),
        epoch: *epoch,
        kv_prefix_preserved: false,
        archive_path,
    }
}

/// Validates OpenAI / llama.cpp chat protocol invariant: every `assistant`
/// `tool_calls[*].id` has a matching `role="tool"` `tool_call_id` before the next
/// non-tool message, and no orphan `role="tool"` message exists.
pub fn tool_pairs_valid(messages: &[Value]) -> bool {
    let mut expected: Vec<String> = Vec::new();
    for msg in messages {
        match msg["role"].as_str() {
            Some("assistant") => {
                if !expected.is_empty() {
                    return false;
                }
                if let Some(calls) = msg["tool_calls"].as_array() {
                    for call in calls {
                        if let Some(id) = call["id"].as_str() {
                            expected.push(id.to_owned());
                        }
                    }
                }
            }
            Some("tool") => {
                let Some(id) = msg["tool_call_id"].as_str() else {
                    return false;
                };
                if let Some(pos) = expected.iter().position(|x| x == id) {
                    expected.remove(pos);
                } else {
                    return false;
                }
            }
            _ => {
                if !expected.is_empty() {
                    return false;
                }
            }
        }
    }
    expected.is_empty()
}

/// Measures byte-level KV-prefix preservation across a chronological sequence of
/// prompt snapshots (`snapshots[i]` = serialized messages sent on turn `i`).
/// Returns `(total_prompt_bytes, total_cached_prefix_bytes, total_recomputed_bytes)`.
#[allow(dead_code)]
pub fn measure_prefix_reuse(snapshots: &[Vec<Value>]) -> (usize, usize, usize) {
    let mut prev_serialized: Vec<String> = Vec::new();
    let mut total_bytes = 0usize;
    let mut cached_bytes = 0usize;
    let mut recomputed_bytes = 0usize;
    for snap in snapshots {
        let cur: Vec<String> = snap.iter().map(|m| m.to_string()).collect();
        let snap_bytes: usize = cur.iter().map(String::len).sum();
        let mut shared = 0usize;
        for (a, b) in prev_serialized.iter().zip(cur.iter()) {
            if a == b {
                shared += a.len();
            } else {
                break;
            }
        }
        total_bytes += snap_bytes;
        cached_bytes += shared;
        recomputed_bytes += snap_bytes.saturating_sub(shared);
        prev_serialized = cur;
    }
    (total_bytes, cached_bytes, recomputed_bytes)
}

/// Measures realistic VLM token KV-prefix reuse across a chronological sequence
/// of prompt snapshots (`text_bytes / 4 + image_count * tokens_per_image`).
/// Returns `(total_tokens, total_cached_prefix_tokens, total_recomputed_tokens)`.
#[allow(dead_code)]
pub fn measure_token_kv_reuse(
    snapshots: &[Vec<Value>],
    tokens_per_image: usize,
) -> (usize, usize, usize) {
    let msg_tokens = |m: &Value| -> usize {
        let text_toks = message_text_bytes(m).div_ceil(4);
        let img_count = m["content"]
            .as_array()
            .map(|parts| parts.iter().filter(|p| p["type"] == "image_url").count())
            .unwrap_or(0);
        text_toks + img_count * tokens_per_image
    };
    let mut prev_serialized: Vec<(String, usize)> = Vec::new();
    let mut total_toks = 0usize;
    let mut cached_toks = 0usize;
    let mut recomputed_toks = 0usize;
    for snap in snapshots {
        let cur: Vec<(String, usize)> = snap
            .iter()
            .map(|m| (m.to_string(), msg_tokens(m)))
            .collect();
        let snap_toks: usize = cur.iter().map(|(_, t)| *t).sum();
        let mut shared = 0usize;
        for ((a, tok), (b, _)) in prev_serialized.iter().zip(cur.iter()) {
            if a == b {
                shared += *tok;
            } else {
                break;
            }
        }
        total_toks += snap_toks;
        cached_toks += shared;
        recomputed_toks += snap_toks.saturating_sub(shared);
        prev_serialized = cur;
    }
    (total_toks, cached_toks, recomputed_toks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_calls(ids: &[&str]) -> Value {
        let calls: Vec<Value> = ids
            .iter()
            .map(|id| json!({"id": id, "type": "function", "function": {"name": "Click", "arguments": "{}"}}))
            .collect();
        json!({"role": "assistant", "content": "", "tool_calls": calls})
    }

    fn tool_reply(id: &str, text: &str) -> Value {
        json!({"role": "tool", "tool_call_id": id, "content": text})
    }

    fn user_screenshot(payload_b64_len: usize) -> Value {
        let b64 = "A".repeat(payload_b64_len);
        json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}]})
    }

    #[test]
    fn preserves_kv_prefix_until_threshold_then_archives_0600_and_keeps_tool_pairs() {
        let td = std::env::temp_dir().join(format!("wmcp-kv-compact-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let cfg = CompactConfig {
            max_text_bytes: 4_000,
            max_image_bytes: 20 * 1024 * 1024,
            archive_dir: Some(td.clone()),
        };
        let mut epoch = 0u64;
        let mut messages = vec![json!({"role": "user", "content": "Rename 6 files and save"})];
        let facts = vec!["Renamed photo-001".to_owned(), "Renamed photo-002".to_owned()];
        let ctx = CompactContext {
            turn_id: "local-turn-7",
            original_task: "Rename 6 files and save",
            completed_facts: &facts,
            current_state: "Finder open on Photos",
            open_risks: &[],
            next_step: "Rename photo-003",
        };

        // Turn 1: ~12 MB decoded screenshot -> under 20 MB -> NO mutation, 100% KV preserved.
        messages.push(assistant_calls(&["c1"]));
        messages.push(tool_reply("c1", "Screenshot taken."));
        messages.push(user_screenshot(16 * 1024 * 1024)); // 16M b64 ~= 12 MB decoded
        let r1 = compact_if_needed(&mut messages, &mut epoch, &cfg, &ctx);
        assert!(!r1.compacted && r1.kv_prefix_preserved);
        assert!(tool_pairs_valid(&messages));

        // Turn 2: 2-call batch + ~10 MB decoded screenshot -> crosses 20 MB -> epoch 1 rolls.
        messages.push(assistant_calls(&["c2", "c3"]));
        messages.push(tool_reply("c2", "Clicked row"));
        messages.push(tool_reply("c3", "Screenshot taken"));
        messages.push(user_screenshot(14 * 1024 * 1024)); // +10.5 MB -> ~22.5 MB total
        let r2 = compact_if_needed(&mut messages, &mut epoch, &cfg, &ctx);

        assert!(r2.compacted);
        assert_eq!(r2.epoch, 1);
        assert_eq!(r2.archived_count, 3); // Turn 1 assistant + tool + screenshot
        assert!(tool_pairs_valid(&messages), "latest multi-call pair must stay intact");
        assert_eq!(messages[0]["content"], "Rename 6 files and save");
        let summary = messages[1]["content"].as_str().unwrap();
        assert!(summary.contains("[COMPACTED EPOCH 1]"));
        assert!(summary.contains("1. Goal: Rename 6 files and save"));
        assert!(summary.contains("2. Completed:"));
        assert!(summary.contains("3. CurrentState: Finder open on Photos"));
        assert!(summary.contains("4. OpenRisks:"));
        assert!(summary.contains("5. NextStep: Rename photo-003"));

        let archived = r2.archive_path.expect("archive written");
        assert!(archived.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&archived).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "archive must be 0600");
        }
        let raw = std::fs::read_to_string(&archived).unwrap();
        assert!(raw.contains("\"archived_count\":3"));
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn kv_prefix_reuse_beats_in_place_picture_mutation() {
        let mut append_snaps: Vec<Vec<Value>> = Vec::new();
        let mut mutate_snaps: Vec<Vec<Value>> = Vec::new();
        let mut append_msgs = vec![json!({"role": "user", "content": "Inspect 6 tabs"})];
        let mut mutate_msgs = append_msgs.clone();
        let cfg = CompactConfig::default();
        let mut epoch = 0;
        let ctx = CompactContext {
            turn_id: "bench",
            original_task: "Inspect 6 tabs",
            ..Default::default()
        };

        // Realistic multi-turn trajectory: Screenshot followed by 3 AX/action turns,
        // repeated across 3 visual checkpoints (12 turns total, well under 20 MB).
        for wave in 0..3 {
            let sid = format!("shot_{wave}");
            let a = assistant_calls(&[&sid]);
            let t = tool_reply(&sid, "Screenshot captured.");
            let img = user_screenshot(4_000);
            append_msgs.extend([a.clone(), t.clone(), img.clone()]);
            let r = compact_if_needed(&mut append_msgs, &mut epoch, &cfg, &ctx);
            assert!(!r.compacted && r.kv_prefix_preserved);
            append_snaps.push(append_msgs.clone());

            mutate_msgs.extend([a, t, img]);
            let mut seen = false;
            for m in mutate_msgs.iter_mut().rev() {
                if let Some(parts) = m.get_mut("content").and_then(Value::as_array_mut) {
                    for p in parts.iter_mut().rev() {
                        if p["type"] == "image_url" {
                            if seen {
                                *p = json!({"type": "text", "text": "[an earlier picture]"});
                            }
                            seen = true;
                        }
                    }
                }
            }
            mutate_snaps.push(mutate_msgs.clone());

            for step in 0..3 {
                let cid = format!("act_{wave}_{step}");
                let aa = assistant_calls(&[&cid]);
                let tt = tool_reply(&cid, &"window button textfield outline ".repeat(80));
                append_msgs.extend([aa.clone(), tt.clone()]);
                let r = compact_if_needed(&mut append_msgs, &mut epoch, &cfg, &ctx);
                assert!(!r.compacted && r.kv_prefix_preserved);
                append_snaps.push(append_msgs.clone());

                mutate_msgs.extend([aa, tt]);
                mutate_snaps.push(mutate_msgs.clone());
            }
        }

        let (_, append_cached_t, append_recomp_t) = measure_token_kv_reuse(&append_snaps, 512);
        let (_, mutate_cached_t, mutate_recomp_t) = measure_token_kv_reuse(&mutate_snaps, 512);
        assert!(
            append_cached_t > mutate_cached_t,
            "append-only must retain larger VLM token KV prefix: append={append_cached_t} vs mutate={mutate_cached_t}"
        );
        assert!(
            append_recomp_t * 100 < mutate_recomp_t * 80,
            "append-only must cut VLM token recompute by >20%: append={append_recomp_t} vs mutate={mutate_recomp_t}"
        );
    }

    #[test]
    fn rejected_compaction_writes_zero_phantom_archive_records() {
        let td = std::env::temp_dir().join(format!("wmcp-kv-phantom-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let cfg = CompactConfig {
            max_text_bytes: 100,
            max_image_bytes: 1024,
            archive_dir: Some(td.clone()),
        };
        let mut epoch = 0u64;
        // Trailing assistant call c2 is missing its tool reply -> tool_pairs_valid(&rebuilt) is false.
        let mut messages = vec![
            json!({"role": "user", "content": "Original task"}),
            assistant_calls(&["c1"]),
            tool_reply("c1", &"x".repeat(200)),
            assistant_calls(&["c2"]),
        ];
        let ctx = CompactContext {
            turn_id: "phantom-check",
            original_task: "Original task",
            ..Default::default()
        };
        let report = compact_if_needed(&mut messages, &mut epoch, &cfg, &ctx);
        assert!(!report.compacted);
        assert!(report.archive_path.is_none());
        assert_eq!(epoch, 0);
        let entries = std::fs::read_dir(&td).unwrap().count();
        assert_eq!(entries, 0, "rejected compaction must not write phantom archive files");
        let _ = std::fs::remove_dir_all(&td);
    }
}
