//! Deterministic Local GBNF Action Grammar & 4-Frame Lossless AX Delta Encoder (`AF-42`).
//!
//! 1) Strict request-mode GBNF selector: attaches `PILOT_INTERACT_GBNF` or
//!    `PILOT_ANNOTATIONS_GBNF` ONLY on structured local `llama-server` turns (NEVER on
//!    free-form user chat), forbidding destructive `early:` calls, `App{"mode":"quit"}`,
//!    and `<think>` tag leaks at logit decode time, backed by a defense-in-depth validator.
//! 2) 4-Frame Cyclic Lossless AX Delta Encoder (`BASE_WINDOW = 4`, `RING_CAPACITY = 5`)
//!    with ID-shift normalization bridged directly with `ax_compact::compact_ax_outline`:
//!    matches incoming AX outlines against the best of the last 4 cached frames (100%
//!    lossless reconstruction across alt-tab bounces & shifted `[id:N]` / `#N` labels),
//!    wiping cleanly on `privacy_blanked` or `POST /ui/privacy-wipe`.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// Stores 4 referenceable base frames PLUS the newly encoded frame (`4 + 1 = 5`) so
/// pushing the new frame NEVER evicts the base frame it just delta-referenced.
pub const BASE_WINDOW: usize = 4;
pub const RING_CAPACITY: usize = BASE_WINDOW + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTurnMode {
    StructuredInteract,
    StructuredAnnotations,
    FreeFormChat,
}

/// Pure-ASCII GBNF grammar covering the frozen 25-tool Pilot surface on structured local
/// turns: forbids destructive `early:` mutations, `App{"mode":"quit"}`, recursive `Batch`,
/// and `<think>` token leaks while covering valid safe & structured Pilot calls.
pub const PILOT_INTERACT_GBNF: &str = r#"root ::= ws (stop-call | early-safe | app-safe | action-line | say-line) ws
stop-call ::= "STOP"
early-safe ::= "early:" ws ("Snapshot" | "WaitFor" | "ReadOnlyCheck") ws args
app-safe ::= "App" ws "{\"mode\":\"" ("launch" | "switch" | "list") "\"" [^<>\r\n]{0,280} "}"
action-line ::= ("Browser" | "Click" | "Clipboard" | "Computers" | "DisplayInventory" | "FileSystem" | "Look" | "Move" | "MultiEdit" | "MultiSelect" | "Notification" | "PowerShell" | "Process" | "Registry" | "ReportProblem" | "Scrape" | "Screenshot" | "Scroll" | "Shortcut" | "SiteMemory" | "Snapshot" | "Type" | "Wait" | "WaitFor" | "Countdown" | "Done" | "Refuse") ws args
say-line ::= "say:" ws safe-text
args ::= "{" [^<>\r\n]{0,320} "}"
safe-text ::= [^<>\r\n]{1,200}
ws ::= [ \t]*
"#;

pub const PILOT_ANNOTATIONS_GBNF: &str = r#"root ::= ws "[" ws (item (ws "," ws item)*)? ws "]" ws
item ::= "{\"stamp\":\"" ("ok" | "wait" | "warn" | "hold") "\",\"motion\":\"" ("steady" | "pulse" | "done") "\"}"
ws ::= [ \t]*
"#;

/// Selects GBNF grammar strictly for structured local inference turns; returns `None`
/// for `FreeFormChat` so conversational answers are never constrained.
pub fn select_local_gbnf(mode: LocalTurnMode) -> Option<&'static str> {
    match mode {
        LocalTurnMode::StructuredInteract => Some(PILOT_INTERACT_GBNF),
        LocalTurnMode::StructuredAnnotations => Some(PILOT_ANNOTATIONS_GBNF),
        LocalTurnMode::FreeFormChat => None,
    }
}

/// Attaches `"grammar"` to a local `llama-server` chat/completion request body ONLY for
/// structured turns; leaves `FreeFormChat` bodies untouched.
pub fn attach_local_gbnf_if_structured(body: &mut Value, mode: LocalTurnMode) -> bool {
    let Some(grammar) = select_local_gbnf(mode) else {
        return false;
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("grammar".into(), Value::String(grammar.to_owned()));
        return true;
    }
    false
}

/// Fast runtime defense-in-depth validator mirroring `PILOT_INTERACT_GBNF` /
/// `PILOT_ANNOTATIONS_GBNF` (protects even if an older `llama-server` ignores `grammar`).
pub fn validate_structured_reply(mode: LocalTurnMode, reply: &str) -> Result<(), &'static str> {
    let trimmed = reply.trim();
    if trimmed.contains("<think>") || trimmed.contains("</think>") {
        return Err("think_tag_leak_blocked");
    }
    match mode {
        LocalTurnMode::FreeFormChat => Ok(()),
        LocalTurnMode::StructuredAnnotations => {
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                Ok(())
            } else {
                Err("invalid_annotations_json")
            }
        }
        LocalTurnMode::StructuredInteract => {
            if let Some(rest) = trimmed.strip_prefix("early:") {
                let verb = rest.trim().split_whitespace().next().unwrap_or("");
                if !matches!(verb, "Snapshot" | "WaitFor" | "ReadOnlyCheck") {
                    return Err("destructive_early_call_forbidden");
                }
            }
            if trimmed.starts_with("App") {
                let compact_low: String = trimmed
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                if compact_low.contains("\"mode\":\"quit\"") || compact_low.contains("mode:quit") {
                    return Err("app_quit_forbidden_in_interact");
                }
            }
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxOutlineLine {
    /// Transient per-frame label ID (e.g. `[id:14]` or `#14` -> `14`).
    pub label_id: u32,
    /// Stable semantic payload without transient ID (e.g. `btn "Save" @120,40`).
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AxDeltaOp {
    /// Reuse `body` from `base_frame_id` at index `base_idx` with updated `label_id`.
    Reuse { base_idx: u16, label_id: u32 },
    /// Literal new or modified line.
    Literal(AxOutlineLine),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodedAxFrame {
    Keyframe {
        frame_id: u64,
        app: String,
        lines: Vec<AxOutlineLine>,
    },
    Delta {
        frame_id: u64,
        base_frame_id: u64,
        app: String,
        ops: Vec<AxDeltaOp>,
    },
}

impl EncodedAxFrame {
    pub fn approx_wire_bytes(&self) -> usize {
        match self {
            Self::Keyframe { app, lines, .. } => {
                32 + app.len() + lines.iter().map(|l| l.body.len() + 10).sum::<usize>()
            }
            Self::Delta { app, ops, .. } => {
                36 + app.len()
                    + ops
                        .iter()
                        .map(|op| match op {
                            AxDeltaOp::Reuse { .. } => 8,
                            AxDeltaOp::Literal(l) => l.body.len() + 12,
                        })
                        .sum::<usize>()
            }
        }
    }
}

/// Parses compacted AX outline text (from `ax_compact::compact_ax_outline`) into
/// `(label_id, stable_body)` pairs so shifting `[id:N]` or `#N` tags reuse cached bodies.
pub fn parse_compacted_ax_lines(compacted: &str) -> Vec<AxOutlineLine> {
    let mut out = Vec::new();
    for line in compacted.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let mut label_id = 0u32;
        let mut kept_tokens = Vec::new();
        for tok in t.split_whitespace() {
            if label_id == 0 {
                if let Some(num_str) = tok.strip_prefix("[id:").and_then(|s| s.strip_suffix(']')) {
                    if let Ok(n) = num_str.parse::<u32>() {
                        label_id = n;
                        continue;
                    }
                }
                if let Some(num_str) = tok.strip_prefix('#') {
                    if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                        if let Ok(n) = num_str.parse::<u32>() {
                            label_id = n;
                            continue;
                        }
                    }
                }
            }
            kept_tokens.push(tok);
        }
        out.push(AxOutlineLine {
            label_id,
            body: kept_tokens.join(" "),
        });
    }
    out
}

struct RingEntry {
    frame_id: u64,
    app: String,
    lines: Vec<AxOutlineLine>,
    body_index: HashMap<String, u16>,
}

pub struct AxFourFrameDeltaCodec {
    ring: VecDeque<RingEntry>,
    next_frame_id: u64,
    last_app: String,
    frames_encoded: u64,
    delta_frames: u64,
    keyframe_frames: u64,
    bytes_raw_total: u64,
    bytes_encoded_total: u64,
    privacy_wipes: u64,
}

impl Default for AxFourFrameDeltaCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl AxFourFrameDeltaCodec {
    pub fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(RING_CAPACITY),
            next_frame_id: 1,
            last_app: String::new(),
            frames_encoded: 0,
            delta_frames: 0,
            keyframe_frames: 0,
            bytes_raw_total: 0,
            bytes_encoded_total: 0,
            privacy_wipes: 0,
        }
    }

    pub fn reset_privacy_wipe(&mut self) -> usize {
        let cleared = self.ring.len();
        self.ring.clear();
        self.last_app.clear();
        self.privacy_wipes = self.privacy_wipes.saturating_add(1);
        cleared
    }

    /// Runs `ax_compact::compact_ax_outline` first, then applies 4-frame lossless delta coding.
    pub fn encode_compacted_ax(
        &mut self,
        app: &str,
        raw_ax: &str,
        privacy_blanked: bool,
    ) -> EncodedAxFrame {
        if privacy_blanked {
            return self.encode(app, Vec::new(), true);
        }
        let (compacted, _, _) = super::ax_compact::compact_ax_outline(raw_ax);
        let parsed = parse_compacted_ax_lines(&compacted);
        self.encode(app, parsed, false)
    }

    pub fn encode(
        &mut self,
        app: &str,
        lines: Vec<AxOutlineLine>,
        privacy_blanked: bool,
    ) -> EncodedAxFrame {
        if privacy_blanked {
            let _ = self.reset_privacy_wipe();
            let fid = self.next_frame_id;
            self.next_frame_id = self.next_frame_id.saturating_add(1);
            return EncodedAxFrame::Keyframe {
                frame_id: fid,
                app: String::new(),
                lines: Vec::new(),
            };
        }

        let fid = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.saturating_add(1);

        let keyframe_bytes =
            32 + app.len() + lines.iter().map(|l| l.body.len() + 10).sum::<usize>();
        let mut best_delta: Option<(usize, u64, Vec<AxDeltaOp>)> = None;

        for entry in self.ring.iter().rev().take(BASE_WINDOW) {
            if entry.app != app {
                continue;
            }
            let mut ops = Vec::with_capacity(lines.len());
            let mut bytes = 36 + app.len();
            for line in &lines {
                if let Some(&base_idx) = entry.body_index.get(&line.body) {
                    ops.push(AxDeltaOp::Reuse {
                        base_idx,
                        label_id: line.label_id,
                    });
                    bytes += 8;
                } else {
                    bytes += line.body.len() + 12;
                    ops.push(AxDeltaOp::Literal(line.clone()));
                }
            }
            if bytes < keyframe_bytes
                && best_delta
                    .as_ref()
                    .is_none_or(|(best_b, _, _)| bytes < *best_b)
            {
                best_delta = Some((bytes, entry.frame_id, ops));
            }
        }

        let out = if let Some((_, base_frame_id, ops)) = best_delta {
            self.delta_frames = self.delta_frames.saturating_add(1);
            EncodedAxFrame::Delta {
                frame_id: fid,
                base_frame_id,
                app: app.to_owned(),
                ops,
            }
        } else {
            self.keyframe_frames = self.keyframe_frames.saturating_add(1);
            EncodedAxFrame::Keyframe {
                frame_id: fid,
                app: app.to_owned(),
                lines: lines.clone(),
            }
        };

        self.frames_encoded = self.frames_encoded.saturating_add(1);
        self.bytes_raw_total = self.bytes_raw_total.saturating_add(keyframe_bytes as u64);
        self.bytes_encoded_total = self
            .bytes_encoded_total
            .saturating_add(out.approx_wire_bytes() as u64);

        let mut body_index = HashMap::with_capacity(lines.len());
        for (idx, line) in lines.iter().enumerate() {
            if let Ok(u16_idx) = u16::try_from(idx) {
                body_index.entry(line.body.clone()).or_insert(u16_idx);
            }
        }
        if self.ring.len() >= RING_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back(RingEntry {
            frame_id: fid,
            app: app.to_owned(),
            lines,
            body_index,
        });
        self.last_app = app.to_owned();
        out
    }

    pub fn decode_verify(&self, frame: &EncodedAxFrame) -> Result<Vec<AxOutlineLine>, &'static str> {
        match frame {
            EncodedAxFrame::Keyframe { lines, .. } => Ok(lines.clone()),
            EncodedAxFrame::Delta {
                base_frame_id, ops, ..
            } => {
                let Some(base) = self.ring.iter().find(|e| e.frame_id == *base_frame_id) else {
                    return Err("base_frame_evicted");
                };
                let mut out = Vec::with_capacity(ops.len());
                for op in ops {
                    match op {
                        AxDeltaOp::Reuse { base_idx, label_id } => {
                            let Some(orig) = base.lines.get(*base_idx as usize) else {
                                return Err("base_idx_oob");
                            };
                            out.push(AxOutlineLine {
                                label_id: *label_id,
                                body: orig.body.clone(),
                            });
                        }
                        AxDeltaOp::Literal(l) => out.push(l.clone()),
                    }
                }
                Ok(out)
            }
        }
    }

    pub fn status_json(&self) -> Value {
        let savings_pct = if self.bytes_raw_total == 0 {
            0.0
        } else {
            100.0
                * (self
                    .bytes_raw_total
                    .saturating_sub(self.bytes_encoded_total) as f64)
                / (self.bytes_raw_total as f64)
        };
        json!({
            "base_window": BASE_WINDOW,
            "ring_len": self.ring.len(),
            "frames_encoded": self.frames_encoded,
            "delta_frames": self.delta_frames,
            "keyframe_frames": self.keyframe_frames,
            "wire_savings_pct": (savings_pct * 10.0).round() / 10.0,
            "privacy_wipes": self.privacy_wipes,
            "interact_gbnf_bytes": PILOT_INTERACT_GBNF.len(),
            "annotations_gbnf_bytes": PILOT_ANNOTATIONS_GBNF.len(),
        })
    }
}

pub fn global_ax_delta_codec() -> &'static Mutex<AxFourFrameDeltaCodec> {
    static CODEC: OnceLock<Mutex<AxFourFrameDeltaCodec>> = OnceLock::new();
    CODEC.get_or_init(|| Mutex::new(AxFourFrameDeltaCodec::new()))
}

pub fn privacy_wipe_global_ax_delta_codec() -> usize {
    global_ax_delta_codec()
        .lock()
        .map(|mut c| c.reset_privacy_wipe())
        .unwrap_or(0)
}

pub fn local_gbnf_ax_delta_status_json() -> Value {
    global_ax_delta_codec()
        .lock()
        .map(|c| c.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_outline(prefix: &str, count: usize, id_shift: u32) -> Vec<AxOutlineLine> {
        (0..count)
            .map(|i| AxOutlineLine {
                label_id: id_shift + i as u32 + 1,
                body: format!(
                    "{prefix}_button \"Action Item {i}\" @{},{}",
                    40 + (i % 5) * 80,
                    60 + i * 24
                ),
            })
            .collect()
    }

    #[test]
    fn selects_gbnf_strictly_for_structured_turns_and_encodes_lossless_4frame_ax_delta() {
        assert!(select_local_gbnf(LocalTurnMode::StructuredInteract).is_some());
        assert!(select_local_gbnf(LocalTurnMode::StructuredAnnotations).is_some());
        assert!(select_local_gbnf(LocalTurnMode::FreeFormChat).is_none());

        let mut body_chat = json!({"model": "holo4"});
        assert!(!attach_local_gbnf_if_structured(
            &mut body_chat,
            LocalTurnMode::FreeFormChat
        ));
        assert!(body_chat.get("grammar").is_none());

        let mut body_act = json!({"model": "holo4"});
        assert!(attach_local_gbnf_if_structured(
            &mut body_act,
            LocalTurnMode::StructuredInteract
        ));
        assert!(body_act["grammar"].as_str().unwrap().contains("early-safe"));

        assert!(
            validate_structured_reply(LocalTurnMode::StructuredInteract, "early: Snapshot {}")
                .is_ok()
        );
        assert_eq!(
            validate_structured_reply(
                LocalTurnMode::StructuredInteract,
                "early: Click {\"label\":4}"
            ),
            Err("destructive_early_call_forbidden")
        );
        assert_eq!(
            validate_structured_reply(
                LocalTurnMode::StructuredInteract,
                "App {\"mode\": \"Quit\"}"
            ),
            Err("app_quit_forbidden_in_interact")
        );
        assert_eq!(
            validate_structured_reply(
                LocalTurnMode::StructuredInteract,
                "<think>oops</think>Done {}"
            ),
            Err("think_tag_leak_blocked")
        );

        let mut codec = AxFourFrameDeltaCodec::new();
        let a1 = make_outline("excel", 40, 0);
        let f1 = codec.encode("Excel", a1.clone(), false);
        assert!(matches!(f1, EncodedAxFrame::Keyframe { .. }));
        assert_eq!(codec.decode_verify(&f1).unwrap(), a1);

        let _ = codec.encode("Safari", make_outline("safari", 35, 0), false);
        let _ = codec.encode("Notes", make_outline("notes", 20, 0), false);
        let _ = codec.encode("Finder", make_outline("finder", 25, 0), false);

        let mut a2 = make_outline("excel", 40, 100);
        a2.push(AxOutlineLine {
            label_id: 999,
            body: "excel_toast \"Saved Q4.xlsx\" @500,40".into(),
        });
        let raw_bytes =
            32 + "Excel".len() + a2.iter().map(|l| l.body.len() + 10).sum::<usize>();
        let f5 = codec.encode("Excel", a2.clone(), false);
        assert!(matches!(
            f5,
            EncodedAxFrame::Delta {
                base_frame_id: 1,
                ..
            }
        ));
        assert_eq!(codec.decode_verify(&f5).unwrap(), a2);
        let savings = 1.0 - (f5.approx_wire_bytes() as f64 / raw_bytes as f64);
        assert!(savings >= 0.65);

        // Bridges directly with ax_compact::compact_ax_outline
        let raw_ax1 = "AXGroup\nAXButton #1 \"Compose\" enabled=true\nAXTextField #2 \"Search\" enabled=true\nAXButton #3 \"Send\" enabled=true\nAXStaticText #4 \"Inbox\" enabled=true\n";
        let raw_ax2 = "AXGroup\nAXButton #11 \"Compose\" enabled=true\nAXTextField #12 \"Search\" enabled=true\nAXButton #13 \"Send\" enabled=true\nAXStaticText #14 \"Inbox\" enabled=true\n";
        let m1 = codec.encode_compacted_ax("Mail", raw_ax1, false);
        assert!(matches!(m1, EncodedAxFrame::Keyframe { .. }));
        let m2 = codec.encode_compacted_ax("Mail", raw_ax2, false);
        assert!(matches!(m2, EncodedAxFrame::Delta { .. }));
        let dec2 = codec.decode_verify(&m2).unwrap();
        assert_eq!(dec2[0].label_id, 11);
        assert!(dec2[0].body.contains("Compose"));

        let fp = codec.encode("1Password", make_outline("vault", 10, 0), true);
        assert!(matches!(fp, EncodedAxFrame::Keyframe { ref lines, .. } if lines.is_empty()));
        let f4 = codec.encode("Excel", a2, false);
        assert!(matches!(f4, EncodedAxFrame::Keyframe { .. }));
    }
}
