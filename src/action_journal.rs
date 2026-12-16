//! Cross-platform 32-entry in-RAM Action Journal for zero-LLM 1-step rewind (`[W15-02]`).
//!
//! Records reversible desktop/browser/file/window mutations in a bounded LIFO ring so
//! `Undo(action="rewind_last")` / `SiteMemory(action="rewind_last")` / voice `"undo that"`
//! can execute the exact inverse operation cleanly without an LLM round-trip.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

pub const MAX_JOURNAL_ENTRIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ReversibleOp {
    TextReplace {
        before: String,
        after: String,
    },
    BrowserNav {
        prev_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<String>,
    },
    FileTrash {
        orig_path: String,
        trash_path: String,
    },
    WindowMove {
        hwnd_or_id: i64,
        prev_rect: [i32; 4],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// `[W27-03]` / `[W29-02]` Non-undoable DVR observation row (`Click`, `Shortcut`, `PowerShell`, `Batch` steps)
    /// captured in the bounded 64-entry timeline while skipped by `rewind_last()`.
    /// Stores secret-redacted executable `args` (capped at 1024 bytes) for `compile_macro_draft()`.
    Observed {
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<serde_json::Value>,
    },
}

impl ReversibleOp {
    #[inline]
    pub fn is_undoable(&self) -> bool {
        !matches!(self, ReversibleOp::Observed { .. })
    }
}

/// `[W31-01]` Redacts secret-like strings and inline bearer/token prefixes for DVR `Observed.summary`.
pub fn redact_summary_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if crate::macro_runner::looks_like_secret_value(trimmed) {
        return "[REDACTED]".to_string();
    }
    let low = trimmed.to_ascii_lowercase();
    for marker in [
        "bearer ",
        "sk-",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "sk_live_",
        "sk_test_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "akia",
        "password=",
        "passwd=",
        "token=",
        "api_key=",
        "apikey=",
        "secret=",
        "authorization:",
        "authorization: basic ",
        "aiza",
        "access_token=",
        "refresh_token=",
        "client_secret=",
        "session=",
    ] {
        if low.contains(marker) {
            return "[REDACTED]".to_string();
        }
    }
    // `[W35-01]` Detect `Basic <base64>=12+` auth headers without false-positiving on English `"basic plan"`.
    if has_basic_auth_credential(trimmed) || has_jwt_like_token(trimmed) {
        return "[REDACTED]".to_string();
    }
    trimmed.to_string()
}

fn has_basic_auth_credential(raw: &str) -> bool {
    let low = raw.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let needle = b"basic ";
    let mut pos = 0usize;
    while let Some(rel) = low[pos..].find("basic ") {
        let idx = pos + rel;
        let boundary_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if boundary_ok {
            let rest_raw = raw[idx + needle.len()..].trim_start();
            let tok = rest_raw.split_whitespace().next().unwrap_or("");
            if tok.len() >= 12
                && tok
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
            {
                let has_digit_or_sym = tok
                    .bytes()
                    .any(|b| b.is_ascii_digit() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
                let has_upper = tok.bytes().any(|b| b.is_ascii_uppercase());
                let has_lower = tok.bytes().any(|b| b.is_ascii_lowercase());
                use base64::Engine as _;
                let decodes_user_pass = base64::engine::general_purpose::STANDARD
                    .decode(tok)
                    .ok()
                    .and_then(|v| String::from_utf8(v).ok())
                    .map(|dec| dec.contains(':'))
                    .unwrap_or(false);
                if has_digit_or_sym || (has_upper && has_lower) || decodes_user_pass {
                    return true;
                }
            }
        }
        pos = idx + needle.len();
    }
    false
}

fn has_jwt_like_token(s: &str) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = s[pos..].find("eyJ") {
        let idx = pos + rel;
        let rest = &s[idx..];
        if let Some(dot1) = rest.find('.') {
            if dot1 >= 8 && rest[..dot1].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                let after1 = &rest[dot1 + 1..];
                let seg2_len = after1
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
                    .count();
                if seg2_len >= 3 {
                    return true;
                }
            }
        }
        pos = idx + 3;
    }
    false
}

fn percent_decode_ascii_key(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    if val.is_ascii() {
                        out.push(val as char);
                        i += 3;
                        continue;
                    }
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// `[W33-01]` / `[W35-01]` Redacts authority userinfo (`scheme://user:pass@host`) and sensitive
/// OAuth/API/session query and fragment parameter values in URLs (including `token[]` / percent-encoded keys)
/// while preserving scheme, host, path, and non-sensitive query parameters.
pub fn redact_url_secrets(url: &str) -> String {
    fn is_sensitive_param_key(k: &str) -> bool {
        let decoded = percent_decode_ascii_key(k.trim())
            .to_ascii_lowercase()
            .replace(['-', '.'], "_");
        let norm = if let Some(pos) = decoded.find('[') {
            if decoded.ends_with(']') {
                &decoded[..pos]
            } else {
                decoded.as_str()
            }
        } else {
            decoded.as_str()
        };
        matches!(
            norm,
            "token"
                | "access_token"
                | "refresh_token"
                | "id_token"
                | "code"
                | "api_key"
                | "apikey"
                | "key"
                | "secret"
                | "client_secret"
                | "auth"
                | "authorization"
                | "session"
                | "session_id"
                | "password"
                | "passwd"
                | "sig"
                | "signature"
        ) || norm.ends_with("_token")
            || norm.ends_with("_secret")
            || norm.ends_with("_key")
    }
    fn redact_authority_userinfo(base: &str) -> String {
        if let Some(scheme_end) = base.find("://") {
            let auth_start = scheme_end + 3;
            let rest = &base[auth_start..];
            let auth_end = rest.find('/').unwrap_or(rest.len());
            let authority = &rest[..auth_end];
            if let Some(at_pos) = authority.rfind('@') {
                let host_part = &authority[at_pos + 1..];
                let path_part = &rest[auth_end..];
                return format!("{}[REDACTED]@{host_part}{path_part}", &base[..auth_start]);
            }
        }
        base.to_string()
    }
    fn redact_kv_segment(seg: &str) -> String {
        if !seg.contains('=') {
            return if crate::macro_runner::looks_like_secret_value(seg)
                || redact_summary_str(seg) == "[REDACTED]"
            {
                "[REDACTED]".to_string()
            } else {
                seg.to_string()
            };
        }
        seg.split('&')
            .map(|pair| {
                if let Some((k, v)) = pair.split_once('=') {
                    if is_sensitive_param_key(k)
                        || crate::macro_runner::looks_like_secret_value(v)
                        || redact_summary_str(v) == "[REDACTED]"
                    {
                        format!("{k}=[REDACTED]")
                    } else {
                        pair.to_string()
                    }
                } else {
                    pair.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("&")
    }
    let (before_frag, frag_opt) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url, None),
    };
    let mut out = match before_frag.split_once('?') {
        Some((base, query)) => format!("{}?{}", redact_authority_userinfo(base), redact_kv_segment(query)),
        None => redact_authority_userinfo(before_frag),
    };
    if let Some(frag) = frag_opt {
        out.push('#');
        out.push_str(&redact_kv_segment(frag));
    }
    out
}

/// `[W31-01]` Builds a truncated, secret-redacted `Observed.summary` strictly from already-redacted args.
pub fn build_redacted_observed_summary(tool: &str, redacted_args: Option<&serde_json::Value>) -> String {
    let raw = redacted_args
        .and_then(|a| {
            a.get("label")
                .or_else(|| a.get("target_ref"))
                .or_else(|| a.get("shortcut"))
                .or_else(|| a.get("command"))
                .or_else(|| a.get("name"))
                .or_else(|| a.get("text"))
        })
        .and_then(|v| v.as_str())
        .map(redact_summary_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| tool.to_string());
    raw.chars().take(80).collect()
}

/// `[W31-01]` Volatile-zeroizes heap bytes of a `String` before clearing.
pub(crate) fn zeroize_string(s: &mut String) {
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

/// `[W31-01]` Recursively volatile-zeroizes all string values inside a `serde_json::Value`.
pub(crate) fn zeroize_json_value(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => zeroize_string(s),
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                zeroize_json_value(item);
            }
            arr.clear();
        }
        serde_json::Value::Object(map) => {
            for (_, val) in map.iter_mut() {
                zeroize_json_value(val);
            }
            map.clear();
        }
        _ => {}
    }
}

/// `[W29-02]` Secret-redacts tool arguments and caps serialized size at 1024 bytes for DVR storage.
pub fn redact_observed_args(raw: &serde_json::Value) -> Option<serde_json::Value> {
    if !raw.is_object() {
        return None;
    }
    let redacted = crate::macro_runner::redact_value(raw);
    let serialized = serde_json::to_string(&redacted).ok()?;
    if serialized.len() <= 1024 {
        return Some(redacted);
    }
    // Trim oversized string fields while preserving essential targeting keys.
    if let serde_json::Value::Object(map) = redacted {
        let mut slim = serde_json::Map::new();
        for (k, v) in map {
            let v_slim = match v {
                serde_json::Value::String(s) if s.len() > 160 => {
                    let t: String = s.chars().take(160).collect();
                    serde_json::Value::String(t)
                }
                other => other,
            };
            slim.insert(k, v_slim);
            if serde_json::to_string(&slim).map(|s| s.len()).unwrap_or(usize::MAX) > 1024 {
                break;
            }
        }
        return Some(serde_json::Value::Object(slim));
    }
    None
}

/// `[W32-03]` / `[W34-03]` Structured receipt from multi-step or batch-scoped transactional rollback.
#[derive(Debug, Clone, Serialize)]
pub struct RollbackReport {
    pub requested_steps: usize,
    pub rewound_steps: usize,
    pub skipped_irreversible: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<u64>,
    pub details: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActionJournalEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub tool: String,
    pub target_app: String,
    pub reversible_op: ReversibleOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_vision_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_vision_seq: Option<u64>,
    #[serde(default)]
    pub dirty_tiles: u32,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_gate_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<u64>,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

tokio::task_local! {
    /// `[W36-01]` Task-local active `batch_id` isolating concurrent async `Batch` tasks.
    pub static ACTIVE_BATCH_ID: Option<u64>;
}

thread_local! {
    /// `[W36-01]` Thread-local bridge for synchronous / `spawn_blocking` tool dispatchers.
    static SYNC_BATCH_ID: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// `[W36-01]` Runs a synchronous closure with `SYNC_BATCH_ID` set on the current thread (restored on exit).
pub fn with_sync_batch_id<R>(id: Option<u64>, f: impl FnOnce() -> R) -> R {
    struct ResetGuard(Option<u64>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            SYNC_BATCH_ID.with(|c| c.set(self.0));
        }
    }
    let prev = SYNC_BATCH_ID.with(|c| {
        let old = c.get();
        c.set(id);
        old
    });
    let _g = ResetGuard(prev);
    f()
}

pub struct ActionJournal {
    next_seq: AtomicU64,
    next_batch_id: AtomicU64,
    recorded_total: AtomicU64,
    rewound_total: AtomicU64,
    entries: Mutex<VecDeque<ActionJournalEntry>>,
    safety_audit: Mutex<VecDeque<serde_json::Value>>,
}

impl ActionJournal {
    pub fn new() -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            next_batch_id: AtomicU64::new(1),
            recorded_total: AtomicU64::new(0),
            rewound_total: AtomicU64::new(0),
            entries: Mutex::new(VecDeque::with_capacity(MAX_JOURNAL_ENTRIES)),
            safety_audit: Mutex::new(VecDeque::with_capacity(MAX_JOURNAL_ENTRIES)),
        }
    }

    /// `[W34-03]` Allocates a monotonic `batch_id` (`>= 1`) for a transactional `Batch` run.
    pub fn alloc_batch_id(&self) -> u64 {
        self.next_batch_id.fetch_add(1, Ordering::Relaxed)
    }

    /// `[W36-01]` Sets the thread-local active `batch_id` (returning previous value for RAII restore).
    /// Async callers should prefer `ACTIVE_BATCH_ID.scope(Some(bid), ...)`.
    pub fn set_active_batch_id(&self, id: Option<u64>) -> Option<u64> {
        SYNC_BATCH_ID.with(|c| {
            let prev = c.get();
            c.set(id);
            prev
        })
    }

    /// `[W36-01]` Reads task-local `ACTIVE_BATCH_ID` first, then thread-local `SYNC_BATCH_ID` (never process-global).
    pub fn active_batch_id(&self) -> Option<u64> {
        ACTIVE_BATCH_ID
            .try_with(|v| *v)
            .ok()
            .flatten()
            .or_else(|| SYNC_BATCH_ID.with(|c| c.get()))
    }

    /// `[W34-03]` Returns the most recent `batch_id` that has at least one undoable entry in the journal.
    pub fn latest_undoable_batch_id(&self) -> Option<u64> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.iter()
            .rev()
            .find(|e| e.reversible_op.is_undoable() && e.batch_id.is_some())
            .and_then(|e| e.batch_id)
    }

    /// `[W26-03]` Records a safety-rail audit entry (e.g. `[safety:outbound_comms]`) without
    /// polluting the LIFO reversible-op rewind stack.
    pub fn record_safety_audit(&self, tool: &str, target: &str, reason: &str, tag: &str) {
        let mut g = self.safety_audit.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_JOURNAL_ENTRIES {
            g.pop_front();
        }
        g.push_back(serde_json::json!({
            "timestamp_ms": now_epoch_ms(),
            "tool": tool,
            "target": target,
            "reason": reason,
            "tag": tag,
        }));
    }

    pub fn safety_audit_snapshot(&self, limit: usize) -> Vec<serde_json::Value> {
        let g = self.safety_audit.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().rev().take(limit).cloned().collect()
    }

    /// Records a reversible action in the bounded 64-entry LIFO journal (auto-tagged with active `batch_id`).
    pub fn record(&self, tool: &str, target_app: &str, reversible_op: ReversibleOp) -> ActionJournalEntry {
        self.record_with_batch_id(tool, target_app, reversible_op, self.active_batch_id())
    }

    /// `[W34-03]` Records a journal entry tagged with an explicit `batch_id`.
    pub fn record_with_batch_id(
        &self,
        tool: &str,
        target_app: &str,
        reversible_op: ReversibleOp,
        batch_id: Option<u64>,
    ) -> ActionJournalEntry {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let entry = ActionJournalEntry {
            seq,
            timestamp_ms: now_epoch_ms(),
            tool: tool.to_string(),
            target_app: target_app.to_string(),
            reversible_op,
            before_vision_seq: None,
            after_vision_seq: None,
            dirty_tiles: 0,
            elapsed_ms: 0,
            safety_gate_mode: None,
            batch_id,
        };
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_JOURNAL_ENTRIES {
            g.pop_front();
        }
        g.push_back(entry.clone());
        self.recorded_total.fetch_add(1, Ordering::Relaxed);
        entry
    }

    /// Peeks at the most recent reversible action without removing it (LIFO).
    pub fn peek_last(&self) -> Option<ActionJournalEntry> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.back().cloned()
    }

    /// Pops the most recent reversible action (LIFO).
    pub fn pop_last(&self) -> Option<ActionJournalEntry> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.pop_back()
    }

    /// `[W27-03]` Peeks at the most recent undoable (non-`Observed`) entry.
    pub fn peek_last_undoable(&self) -> Option<ActionJournalEntry> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().rev().find(|e| e.reversible_op.is_undoable()).cloned()
    }

    /// `[W27-03]` Pops the most recent undoable (non-`Observed`) entry, leaving `Observed` DVR rows intact.
    pub fn pop_last_undoable(&self) -> Option<ActionJournalEntry> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let idx = g.iter().rposition(|e| e.reversible_op.is_undoable())?;
        g.remove(idx)
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for entry in g.iter_mut() {
            zeroize_string(&mut entry.tool);
            zeroize_string(&mut entry.target_app);
            if let Some(ref mut mode) = entry.safety_gate_mode {
                zeroize_string(mode);
            }
            entry.safety_gate_mode = None;
            match &mut entry.reversible_op {
                ReversibleOp::Observed { summary, args } => {
                    zeroize_string(summary);
                    if let Some(ref mut v) = args {
                        zeroize_json_value(v);
                    }
                    *args = None;
                }
                ReversibleOp::TextReplace { before, after } => {
                    zeroize_string(before);
                    zeroize_string(after);
                }
                ReversibleOp::BrowserNav { prev_url, tab_id, .. } => {
                    zeroize_string(prev_url);
                    if let Some(ref mut tid) = tab_id {
                        zeroize_string(tid);
                    }
                    *tab_id = None;
                }
                ReversibleOp::FileTrash { orig_path, trash_path } => {
                    zeroize_string(orig_path);
                    zeroize_string(trash_path);
                }
                ReversibleOp::WindowMove { title, .. } => {
                    if let Some(ref mut t) = title {
                        zeroize_string(t);
                    }
                    *title = None;
                }
            }
        }
        g.clear();
        let mut sa = self.safety_audit.lock().unwrap_or_else(|e| e.into_inner());
        for item in sa.iter_mut() {
            zeroize_json_value(item);
        }
        sa.clear();
    }

    /// `[W25-03]` Attaches per-action visual-delta, latency, and SafetyGate mode telemetry
    /// onto the most recent journal entry matching `seq`.
    pub fn annotate_telemetry(
        &self,
        seq: u64,
        before_vision_seq: Option<u64>,
        after_vision_seq: Option<u64>,
        dirty_tiles: u32,
        elapsed_ms: u64,
        safety_gate_mode: Option<String>,
    ) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = g.iter_mut().rev().find(|e| e.seq == seq) {
            entry.before_vision_seq = before_vision_seq;
            entry.after_vision_seq = after_vision_seq;
            entry.dirty_tiles = dirty_tiles;
            entry.elapsed_ms = elapsed_ms;
            entry.safety_gate_mode = safety_gate_mode;
        }
    }

    /// `[W25-03]` / `[W27-03]` Returns a compact structured DVR execution timeline for `Batch(action="replay_audit")`.
    pub fn replay_audit_json(&self, limit: usize) -> serde_json::Value {
        let items: Vec<serde_json::Value> = self
            .snapshot(limit.clamp(1, MAX_JOURNAL_ENTRIES))
            .into_iter()
            .map(|e| {
                let (op_kind, summary) = match &e.reversible_op {
                    ReversibleOp::TextReplace { .. } => ("text_replace", None),
                    ReversibleOp::BrowserNav { .. } => ("browser_nav", None),
                    ReversibleOp::FileTrash { .. } => ("file_trash", None),
                    ReversibleOp::WindowMove { .. } => ("window_move", None),
                    ReversibleOp::Observed { summary, .. } => ("observed", Some(summary.as_str())),
                };
                let mut row = serde_json::json!({
                    "seq": e.seq,
                    "timestamp_ms": e.timestamp_ms,
                    "tool": e.tool,
                    "app": e.target_app,
                    "op": op_kind,
                    "elapsed_ms": e.elapsed_ms,
                    "before_vision_seq": e.before_vision_seq,
                    "after_vision_seq": e.after_vision_seq,
                    "dirty_tiles": e.dirty_tiles,
                    "undoable": e.reversible_op.is_undoable(),
                    "safety_gate_mode": e.safety_gate_mode,
                });
                if let Some(s) = summary {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert("summary".into(), serde_json::json!(s));
                    }
                }
                row
            })
            .collect();
        serde_json::json!({
            "ok": true,
            "action": "replay_audit",
            "count": items.len(),
            "recorded_total": self.recorded_total.load(Ordering::Relaxed),
            "rewound_total": self.rewound_total.load(Ordering::Relaxed),
            "timeline": items,
            "safety_audit": self.safety_audit_snapshot(limit.clamp(1, MAX_JOURNAL_ENTRIES)),
        })
    }

    /// `[W27-03]` Compiles recent DVR timeline entries (oldest-to-newest) into a ready-to-save
    /// deterministic `macro_draft` step array for `Batch(action="replay_audit", export_macro=true)`.
    pub fn compile_macro_draft(&self, limit: usize) -> Vec<serde_json::Value> {
        let mut entries = self.snapshot(limit.clamp(1, MAX_JOURNAL_ENTRIES));
        entries.reverse(); // chronological order
        entries
            .into_iter()
            .map(|e| {
                let mut step = serde_json::Map::new();
                step.insert("tool".into(), serde_json::json!(e.tool));
                let app = e.target_app.trim();
                if !app.is_empty() && !matches!(app.to_ascii_lowercase().as_str(), "macos" | "windows" | "linux" | "unknown") {
                    step.insert("expected_app".into(), serde_json::json!(app));
                }
                let raw_args = match &e.reversible_op {
                    ReversibleOp::TextReplace { after, .. } => serde_json::json!({"text": redact_summary_str(after)}),
                    ReversibleOp::BrowserNav { prev_url, .. } => serde_json::json!({"action": "navigate", "url": redact_url_secrets(prev_url)}),
                    ReversibleOp::FileTrash { orig_path, .. } => serde_json::json!({"mode": "delete", "path": orig_path}),
                    ReversibleOp::WindowMove { title, prev_rect, .. } => serde_json::json!({
                        "title": title,
                        "prev_rect": prev_rect,
                    }),
                    ReversibleOp::Observed { summary, args } => args
                        .clone()
                        .filter(|v| v.as_object().map(|m| !m.is_empty()).unwrap_or(false))
                        .unwrap_or_else(|| serde_json::json!({"summary": redact_summary_str(summary)})),
                };
                let args = crate::macro_runner::redact_value(&raw_args);
                step.insert("args".into(), args);
                if e.dirty_tiles > 0 {
                    step.insert(
                        "wait_visual_change".into(),
                        serde_json::json!({
                            "min_dirty_tiles": e.dirty_tiles.min(4).max(1),
                            "timeout_ms": (e.elapsed_ms.max(400) * 2).clamp(800, 5000),
                        }),
                    );
                }
                step.insert("dvr_seq".into(), serde_json::json!(e.seq));
                step.insert("undoable".into(), serde_json::json!(e.reversible_op.is_undoable()));
                serde_json::Value::Object(step)
            })
            .collect()
    }

    /// Returns up to `limit` most recent entries (newest first).
    pub fn snapshot(&self, limit: usize) -> Vec<ActionJournalEntry> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().rev().take(limit).cloned().collect()
    }

    /// Rewinds the most recent entry using a caller-supplied executor callback.
    /// If the executor fails, pushes the entry back so state is not lost.
    pub fn rewind_last_with<F>(&self, exec: F) -> Result<String, String>
    where
        F: FnOnce(&ActionJournalEntry) -> Result<String, String>,
    {
        let Some(entry) = self.pop_last_undoable() else {
            return Err("ActionJournal is empty: no recent reversible action to rewind.".into());
        };
        match exec(&entry) {
            Ok(msg) => {
                self.rewound_total.fetch_add(1, Ordering::Relaxed);
                Ok(msg)
            }
            Err(e) => {
                let mut g = self.entries.lock().unwrap_or_else(|err| err.into_inner());
                if g.len() >= MAX_JOURNAL_ENTRIES {
                    g.pop_front();
                }
                g.push_back(entry);
                Err(e)
            }
        }
    }

    /// `[W22-01]` Atomically pops and rewinds the most recent entry ONLY if its `seq` still matches
    /// `expected_seq`, closing the peek-to-pop TOCTOU race under concurrent actions.
    /// If the executor fails, pushes the entry back so state is not lost.
    pub fn rewind_if_seq_matches_with<F>(&self, expected_seq: u64, exec: F) -> Result<String, String>
    where
        F: FnOnce(&ActionJournalEntry) -> Result<String, String>,
    {
        let entry = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            match g.iter().rposition(|e| e.reversible_op.is_undoable()) {
                Some(idx) if g[idx].seq == expected_seq => g.remove(idx).unwrap(),
                Some(idx) => {
                    return Err(format!(
                        "ActionJournal head changed concurrently (expected seq {expected_seq}, found seq {})",
                        g[idx].seq
                    ));
                }
                None => {
                    return Err("ActionJournal is empty: no recent reversible action to rewind.".into());
                }
            }
        };
        match exec(&entry) {
            Ok(msg) => {
                self.rewound_total.fetch_add(1, Ordering::Relaxed);
                Ok(msg)
            }
            Err(e) => {
                let mut g = self.entries.lock().unwrap_or_else(|err| err.into_inner());
                if g.len() >= MAX_JOURNAL_ENTRIES {
                    g.pop_front();
                }
                g.push_back(entry);
                Err(e)
            }
        }
    }

    /// `[W22-01]` / `[W36-01]` Executes the guarded OS-native inverse operation (`PrivacyGuard` + `AbortFlag`)
    /// ONLY if the head entry still has `seq == expected_seq`.
    pub fn rewind_if_seq_matches(&self, expected_seq: u64) -> Result<String, String> {
        self.rewind_if_seq_matches_with(expected_seq, Self::execute_guarded_native)
    }

    /// `[W36-01]` Executes the guarded OS-native inverse operation (`PrivacyGuard` + `AbortFlag`)
    /// for the most recent journal entry.
    pub fn rewind_last_native(&self) -> Result<String, String> {
        self.rewind_last_with(Self::execute_guarded_native)
    }

    /// `[W32-03]` / `[W34-01]` Atomically rewinds up to `steps` (`1..=20`) recent reversible journal entries
    /// in reverse chronological order, preserving skipped irreversible `Observed` entries in their original
    /// chronological order (both on completion and on failure/abort).
    pub fn rewind_n_with<F>(&self, steps: usize, mut exec: F) -> RollbackReport
    where
        F: FnMut(&ActionJournalEntry) -> Result<String, String>,
    {
        let target = steps.clamp(1, 20);
        let mut rewound_steps = 0usize;
        let mut skipped_irreversible = 0usize;
        let mut details: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut preserved_observed: Vec<ActionJournalEntry> = Vec::new();

        for _ in 0..MAX_JOURNAL_ENTRIES {
            if rewound_steps >= target {
                break;
            }
            let next_entry = {
                let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                g.pop_back()
            };
            let Some(entry) = next_entry else {
                break;
            };
            if !entry.reversible_op.is_undoable() {
                skipped_irreversible += 1;
                preserved_observed.push(entry);
                continue;
            }
            match exec(&entry) {
                Ok(msg) => {
                    self.rewound_total.fetch_add(1, Ordering::Relaxed);
                    rewound_steps += 1;
                    details.push(format!("#{}: {} ({})", entry.seq, entry.tool, msg));
                }
                Err(err) => {
                    // Restore failed entry so state is not silently dropped on failure.
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() >= MAX_JOURNAL_ENTRIES {
                        g.pop_front();
                    }
                    g.push_back(entry);
                    errors.push(err);
                    break;
                }
            }
        }

        // `[W34-01]` Restore all skipped `Observed` entries in original chronological order.
        if !preserved_observed.is_empty() {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            for obs in preserved_observed.into_iter().rev() {
                if g.len() >= MAX_JOURNAL_ENTRIES {
                    g.pop_front();
                }
                g.push_back(obs);
            }
        }

        RollbackReport {
            requested_steps: target,
            rewound_steps,
            skipped_irreversible,
            batch_id: None,
            details,
            errors,
        }
    }

    /// `[W34-03]` Batch-scoped transactional rollback: rewinds all reversible entries belonging
    /// strictly to `batch_id` in reverse chronological order, preserving all `Observed` entries
    /// and all entries from other batches or user actions in exact chronological order.
    pub fn rewind_batch_with<F>(&self, batch_id: u64, mut exec: F) -> RollbackReport
    where
        F: FnMut(&ActionJournalEntry) -> Result<String, String>,
    {
        let mut rewound_steps = 0usize;
        let mut skipped_irreversible = 0usize;
        let mut details: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();

        // Snapshot matching undoable seqs (newest first) without removing unrelated entries.
        let (target_seqs, obs_in_batch) = {
            let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let mut seqs = Vec::new();
            let mut obs = 0usize;
            for e in g.iter().rev() {
                if e.batch_id == Some(batch_id) {
                    if e.reversible_op.is_undoable() {
                        seqs.push(e.seq);
                    } else {
                        obs += 1;
                    }
                }
            }
            (seqs, obs)
        };
        skipped_irreversible += obs_in_batch;
        let requested_steps = target_seqs.len();

        for seq in target_seqs {
            let removed = {
                let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pos) = g.iter().rposition(|e| e.seq == seq && e.batch_id == Some(batch_id)) {
                    Some((pos, g.remove(pos).unwrap()))
                } else {
                    None
                }
            };
            let Some((orig_pos, entry)) = removed else {
                continue;
            };
            match exec(&entry) {
                Ok(msg) => {
                    self.rewound_total.fetch_add(1, Ordering::Relaxed);
                    rewound_steps += 1;
                    details.push(format!("#{}: {} ({})", entry.seq, entry.tool, msg));
                }
                Err(err) => {
                    let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let insert_at = orig_pos.min(g.len());
                    g.insert(insert_at, entry);
                    errors.push(err);
                    break;
                }
            }
        }

        RollbackReport {
            requested_steps,
            rewound_steps,
            skipped_irreversible,
            batch_id: Some(batch_id),
            details,
            errors,
        }
    }

    fn execute_guarded_native(entry: &ActionJournalEntry) -> Result<String, String> {
        if crate::interrupt::global().is_aborted() {
            return Err("Rollback aborted by user interrupt.".to_string());
        }
        if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
            return Err(crate::privacy::PrivacyGuard::redact_message(
                &app,
                "rollback_last",
            ));
        }
        execute_inverse_native(entry)
    }

    /// `[W32-03]` / `[W34-01]` Rewinds up to `steps` (`1..=20`) recent reversible actions using
    /// native OS inverse ops gated by `PrivacyGuard` and `AbortFlag`.
    pub fn rewind_n_native(&self, steps: usize) -> RollbackReport {
        self.rewind_n_with(steps, Self::execute_guarded_native)
    }

    /// `[W34-03]` Rewinds all reversible entries belonging to `batch_id` using guarded native OS inverse ops.
    pub fn rewind_batch_native(&self, batch_id: u64) -> RollbackReport {
        self.rewind_batch_with(batch_id, Self::execute_guarded_native)
    }

    pub fn status_json(&self) -> serde_json::Value {
        let recent = self.snapshot(5);
        serde_json::json!({
            "capacity": MAX_JOURNAL_ENTRIES,
            "len": self.len(),
            "recorded_total": self.recorded_total.load(Ordering::Relaxed),
            "rewound_total": self.rewound_total.load(Ordering::Relaxed),
            "recent": recent,
        })
    }
}

fn current_frontmost_app_name() -> String {
    #[cfg(target_os = "macos")]
    {
        let wins = crate::mac::sys::windows();
        crate::mac::sys::focused_window(&wins)
            .map(|w| w.name().to_string())
            .unwrap_or_default()
    }
    #[cfg(target_os = "windows")]
    {
        let wins = crate::desktop::windows();
        let fg = crate::desktop::foreground();
        wins.into_iter()
            .find(|w| Some(w.hwnd) == fg)
            .map(|w| w.title)
            .unwrap_or_default()
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::tools::active_window_app_name()
    }
}

/// Validates that `front_app` matches `target_app` before sending `Cmd+Z`/`Ctrl+Z` (`[W17-02]`).
pub(crate) fn check_front_app_matches(target_app: &str, front_app: &str) -> Result<(), String> {
    let tgt = target_app.trim().to_ascii_lowercase();
    if tgt.is_empty() || matches!(tgt.as_str(), "macos" | "windows" | "linux" | "unknown") {
        return Ok(());
    }
    let cur = front_app.trim().to_ascii_lowercase();
    if cur.is_empty() || (!cur.contains(&tgt) && !tgt.contains(&cur)) {
        return Err(format!(
            "Refused TextReplace undo: frontmost app '{}' does not match recorded target '{}'. Focus '{}' first.",
            front_app.trim(),
            target_app.trim(),
            target_app.trim()
        ));
    }
    Ok(())
}

/// `[W21-01]` Validates `trash_path` canonicalizes inside `trash_root`, refuses to overwrite
/// any existing file or broken symlink at `orig_path`, and supports cross-device copy+unlink restore.

/// `[W23-01]` Atomic exclusive (`O_CREAT|O_EXCL`, `0o600` on Unix) file copy so cross-device
/// `FileTrash` restore can never follow a concurrently created symlink or widen permissions.
pub(crate) fn copy_file_0600_exclusive(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    let mut src_f = std::fs::File::open(src)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut dst_f = opts.open(dst)?;
    if let Err(e) = std::io::copy(&mut src_f, &mut dst_f) {
        let _ = std::fs::remove_file(dst);
        return Err(e);
    }
    Ok(())
}

pub fn restore_file_trash_in(
    orig_path: &str,
    trash_path: &str,
    trash_root: &std::path::Path,
) -> Result<(), String> {
    let canon_root = std::fs::canonicalize(trash_root)
        .map_err(|e| format!("Refused FileTrash restore: trash root '{}' unavailable: {e}", trash_root.display()))?;
    let canon_src = std::fs::canonicalize(trash_path)
        .map_err(|e| format!("Refused FileTrash restore: staged file '{trash_path}' unavailable: {e}"))?;
    if !canon_src.starts_with(&canon_root) || canon_src == canon_root {
        return Err(format!(
            "Refused FileTrash restore: '{trash_path}' is outside trash root '{}'.",
            canon_root.display()
        ));
    }
    if std::fs::symlink_metadata(orig_path).is_ok() {
        return Err(format!(
            "Refused FileTrash restore: destination '{orig_path}' already exists (or is a symlink)."
        ));
    }
    if let Err(e) = std::fs::rename(&canon_src, orig_path) {
        let cross_dev = {
            #[cfg(unix)]
            { e.raw_os_error() == Some(18) }
            #[cfg(windows)]
            { e.raw_os_error() == Some(17) }
            #[cfg(not(any(unix, windows)))]
            { false }
        };
        if cross_dev {
            copy_file_0600_exclusive(&canon_src, std::path::Path::new(orig_path))
                .map_err(|ce| format!("Failed cross-device exclusive restore '{orig_path}': {ce}"))?;
            let _ = std::fs::remove_file(&canon_src);
        } else {
            return Err(format!("Failed to restore '{orig_path}' from '{trash_path}': {e}"));
        }
    }
    Ok(())
}

fn execute_inverse_native(entry: &ActionJournalEntry) -> Result<String, String> {
    match &entry.reversible_op {
        ReversibleOp::TextReplace { before, after } => {
            let front = current_frontmost_app_name();
            check_front_app_matches(&entry.target_app, &front)?;
            #[cfg(target_os = "macos")]
            {
                crate::mac::input::shortcut("cmd+z")?;
            }
            #[cfg(target_os = "windows")]
            {
                crate::input::shortcut("ctrl+z")?;
            }
            #[cfg(target_os = "linux")]
            {
                crate::linux::input::shortcut(&["ctrl".to_string(), "z".to_string()])?;
            }
            Ok(format!(
                "Rewound #{} ({} in {}): sent native undo for text replacement ({} -> {} chars).",
                entry.seq,
                entry.tool,
                entry.target_app,
                after.chars().count(),
                before.chars().count()
            ))
        }
        ReversibleOp::BrowserNav { prev_url, port, tab_id } => {
            if let Ok(cdp_msg) = crate::browser::rewind_browser_nav_cdp(prev_url, *port, tab_id.as_deref()) {
                return Ok(format!(
                    "Rewound #{} ({} in {}): {cdp_msg}.",
                    entry.seq, entry.tool, entry.target_app
                ));
            }
            // `[W34-01]` Never send synthetic browser-back shortcuts unless frontmost app matches & is not sensitive.
            if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                return Err(crate::privacy::PrivacyGuard::redact_message(
                    &app,
                    "BrowserNav rollback",
                ));
            }
            let front = current_frontmost_app_name();
            check_front_app_matches(&entry.target_app, &front)?;
            #[cfg(target_os = "macos")]
            {
                crate::mac::input::shortcut("cmd+[")?;
            }
            #[cfg(target_os = "windows")]
            {
                crate::input::shortcut("alt+left")?;
            }
            #[cfg(target_os = "linux")]
            {
                crate::linux::input::shortcut(&["alt".to_string(), "left".to_string()])?;
            }
            Ok(format!(
                "Rewound #{} ({} in {}): navigated back toward '{}'.",
                entry.seq, entry.tool, entry.target_app, prev_url
            ))
        }
        ReversibleOp::FileTrash {
            orig_path,
            trash_path,
        } => {
            let trash_root = crate::tools::file_trash_dir(&crate::config::config_dir());
            restore_file_trash_in(orig_path, trash_path, &trash_root)?;
            Ok(format!(
                "Rewound #{} ({}): restored '{}' from '{}'.",
                entry.seq, entry.tool, orig_path, trash_path
            ))
        }
        ReversibleOp::WindowMove {
            hwnd_or_id,
            prev_rect,
            #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
            title,
        } => {
            let [x, y, w, h] = *prev_rect;
            #[cfg(target_os = "macos")]
            {
                let wins = crate::mac::sys::windows();
                // `[W19-01]` Match by exact CGWindowID first, falling back to title+app or pid only if needed.
                let target = wins
                    .iter()
                    .find(|win| win.id > 0 && win.id as i64 == *hwnd_or_id)
                    .or_else(|| {
                        title.as_deref().filter(|t| !t.is_empty()).and_then(|t| {
                            wins.iter().find(|win| win.title == t || win.name() == t)
                        })
                    })
                    .or_else(|| wins.iter().find(|win| win.pid as i64 == *hwnd_or_id))
                    .ok_or_else(|| format!("Window id={} not found for WindowMove rewind", hwnd_or_id))?;
                let we = target
                    .el
                    .as_ref()
                    .ok_or("Window AX element unavailable for WindowMove rewind")?;
                we.set_point("AXPosition", x as f64, y as f64)?;
                if w > 0 && h > 0 {
                    we.set_size("AXSize", w as f64, h as f64)?;
                }
                crate::mac::ax::invalidate_snapshot_cache();
                crate::mac::sys::invalidate_windows_cache();
            }
            #[cfg(target_os = "windows")]
            {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
                let hwnd = HWND(*hwnd_or_id as *mut core::ffi::c_void);
                unsafe {
                    SetWindowPos(hwnd, None, x, y, w.max(64), h.max(64), SWP_NOZORDER | SWP_NOACTIVATE)
                        .map_err(|e| format!("SetWindowPos failed for hwnd={hwnd_or_id}: {e}"))?;
                }
            }
            #[cfg(target_os = "linux")]
            {
                let arg = format!("0,{x},{y},{w},{h}");
                let status = std::process::Command::new("wmctrl")
                    .args(["-i", "-r", &format!("0x{:x}", hwnd_or_id), "-e", &arg])
                    .status()
                    .map_err(|e| format!("wmctrl failed for window {hwnd_or_id}: {e}"))?;
                if !status.success() {
                    return Err(format!("wmctrl exited with status {status}"));
                }
            }
            Ok(format!(
                "Rewound #{} ({} in {}): window {} restored to [{x}, {y}, {w}, {h}].",
                entry.seq, entry.tool, entry.target_app, hwnd_or_id
            ))
        }
        ReversibleOp::Observed { summary, .. } => Err(format!(
            "Journal entry #{} ({}) is an observed DVR row ('{}') and is not directly undoable.",
            entry.seq, entry.tool, summary
        )),
    }
}

pub fn global_journal() -> &'static ActionJournal {
    static JOURNAL: OnceLock<ActionJournal> = OnceLock::new();
    JOURNAL.get_or_init(ActionJournal::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w15_action_journal_records_and_rewinds_lifo() {
        let j = ActionJournal::new();
        // Push MAX_JOURNAL_ENTRIES + 8 entries to verify bounded ring cap
        let total = (MAX_JOURNAL_ENTRIES as u64) + 8;
        for i in 1..=total {
            j.record(
                "Type",
                "Notes",
                ReversibleOp::TextReplace {
                    before: format!("old-{i}"),
                    after: format!("new-{i}"),
                },
            );
        }
        assert_eq!(j.len(), MAX_JOURNAL_ENTRIES);

        // Verify LIFO order: seq 40 first, then 39
        let mut seen = Vec::new();
        let msg1 = j
            .rewind_last_with(|e| {
                seen.push(e.seq);
                Ok(format!("ok-{}", e.seq))
            })
            .unwrap();
        assert_eq!(msg1, format!("ok-{total}"));

        let msg2 = j
            .rewind_last_with(|e| {
                seen.push(e.seq);
                Ok(format!("ok-{}", e.seq))
            })
            .unwrap();
        assert_eq!(msg2, format!("ok-{}", total - 1));
        assert_eq!(seen, vec![total, total - 1]);
        assert_eq!(j.len(), MAX_JOURNAL_ENTRIES - 2);

        // Failed rewind puts the entry back
        let err = j.rewind_last_with(|_| Err("boom".into()));
        assert!(err.is_err());
        assert_eq!(j.len(), MAX_JOURNAL_ENTRIES - 2);
        let popped = j.pop_last().unwrap();
        assert_eq!(popped.seq, total - 2);
    }

    #[test]
    fn test_w17_action_journal_4op_front_app_guard_and_file_trash_restore() {
        assert!(check_front_app_matches("Notes", "Notes").is_ok());
        assert!(check_front_app_matches("Notes", "Terminal").is_err());

        let tmp = std::env::temp_dir().join(format!("wmcp-w17-journal-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let orig = tmp.join("doc.txt");
        let trash_dir = crate::tools::file_trash_dir(&crate::config::config_dir());
        let _ = std::fs::create_dir_all(&trash_dir);
        let trash = trash_dir.join(format!("w17_test_{}_doc.txt.trashed", std::process::id()));
        std::fs::write(&trash, "hello world").unwrap();
        let _ = std::fs::remove_file(&orig);

        let j = ActionJournal::new();
        j.record(
            "FileSystem.delete",
            "FileSystem",
            ReversibleOp::FileTrash {
                orig_path: orig.to_string_lossy().into_owned(),
                trash_path: trash.to_string_lossy().into_owned(),
            },
        );
        let msg = j.rewind_last_native().expect("FileTrash restore must succeed");
        assert!(msg.contains("restored"));
        assert_eq!(std::fs::read_to_string(&orig).unwrap(), "hello world");
        assert!(!trash.exists());

        std::fs::write(&trash, "other").unwrap();
        j.record(
            "FileSystem.delete",
            "FileSystem",
            ReversibleOp::FileTrash {
                orig_path: orig.to_string_lossy().into_owned(),
                trash_path: trash.to_string_lossy().into_owned(),
            },
        );
        assert!(j.rewind_last_native().is_err(), "must refuse overwrite when orig exists");
        assert_eq!(j.len(), 1, "failed rewind must restore journal entry");
        let _ = std::fs::remove_file(&trash);
        let _ = std::fs::remove_dir_all(&tmp);

        j.clear();
        j.record("Browser.navigate", "Browser", ReversibleOp::BrowserNav { prev_url: "https://example.com".into(), port: Some(9223), tab_id: Some("tab-1".into()) });
        j.record("App.resize", "Safari", ReversibleOp::WindowMove { hwnd_or_id: 999_999_991, prev_rect: [10, 20, 800, 600], title: Some("Safari".into()) });
        assert_eq!(j.len(), 2);
        assert!(j.rewind_last_native().is_err());
        assert_eq!(j.len(), 2);
    }


    #[test]
    fn test_w21_file_trash_symlink_safety_and_restore_validation() {
        let base = std::env::temp_dir().join(format!("wmcp-w21-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cfg_dir = base.join("cfg");
        let work_dir = base.join("work");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let target = work_dir.join("external_target.txt");
            std::fs::write(&target, "keep perms").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
            let link = work_dir.join("sym.txt");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let staged = crate::tools::delete_file_with_trash_opts(&link, &cfg_dir, false).unwrap();
            assert!(!staged, "symlinks must be unlinked directly, not staged into trash");
            assert!(std::fs::symlink_metadata(&link).is_err(), "symlink should be removed");
            let tmode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(tmode, 0o644, "deleting a symlink must never chmod its target");

            // Broken symlink inside trash dir must be cleaned by purge_file_trash
            let tdir = crate::tools::file_trash_dir(&cfg_dir);
            std::fs::create_dir_all(&tdir).unwrap();
            let broken_in_trash = tdir.join("dangling_link");
            std::os::unix::fs::symlink(work_dir.join("nonexistent_xyz"), &broken_in_trash).unwrap();
            assert_eq!(crate::tools::purge_file_trash(&cfg_dir), 1, "purge_file_trash must remove broken symlinks");

            // restore_file_trash_in must reject path outside trash root and refuse to overwrite a broken symlink
            let staged_file = tdir.join("valid_staged.txt");
            std::fs::write(&staged_file, "hello").unwrap();
            let outside = work_dir.join("outside.txt");
            std::fs::write(&outside, "evil").unwrap();
            let dst = work_dir.join("restored.txt");
            assert!(
                restore_file_trash_in(dst.to_str().unwrap(), outside.to_str().unwrap(), &tdir).is_err(),
                "restore must reject trash_path outside trash_root"
            );
            std::os::unix::fs::symlink(work_dir.join("dangling_target"), &dst).unwrap();
            assert!(
                restore_file_trash_in(dst.to_str().unwrap(), staged_file.to_str().unwrap(), &tdir).is_err(),
                "restore must refuse to overwrite a broken symlink at orig_path"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_w22_01_rewind_if_seq_matches_detects_concurrent_push() {
        let j = ActionJournal::new();
        let e1 = j.record(
            "Type",
            "Notes",
            ReversibleOp::TextReplace {
                before: "a".into(),
                after: "b".into(),
            },
        );
        let e2 = j.record(
            "Type",
            "Notes",
            ReversibleOp::TextReplace {
                before: "b".into(),
                after: "c".into(),
            },
        );
        // Attempting to rewind e1.seq when e2 is now on top must fail without popping e2
        let err = j
            .rewind_if_seq_matches_with(e1.seq, |_| Ok("should_not_run".into()))
            .unwrap_err();
        assert!(err.contains("changed concurrently"), "unexpected err: {err}");
        assert_eq!(j.len(), 2);
        assert_eq!(j.peek_last().unwrap().seq, e2.seq);

        // Matching e2.seq succeeds and pops e2
        let ok = j
            .rewind_if_seq_matches_with(e2.seq, |e| Ok(format!("rewound #{}", e.seq)))
            .unwrap();
        assert_eq!(ok, format!("rewound #{}", e2.seq));
        assert_eq!(j.len(), 1);
        assert_eq!(j.peek_last().unwrap().seq, e1.seq);
    }


    #[test]
    fn test_w23_copy_file_0600_exclusive_refuses_existing() {
        let dir = std::env::temp_dir().join(format!("wmcp_w23_aj_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("src.txt");
        let dst = dir.join("dst.txt");
        std::fs::write(&src, b"secret-data").unwrap();
        let _ = std::fs::remove_file(&dst);

        copy_file_0600_exclusive(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"secret-data");
        // Second call must fail with AlreadyExists (create_new semantics)
        let err = copy_file_0600_exclusive(&src, &dst);
        assert!(err.is_err(), "copy_file_0600_exclusive must refuse overwriting existing file");

        let _ = std::fs::remove_dir_all(&dir);
    }


#[test]
    fn test_w25_journal_telemetry_and_replay_audit() {
        let j = ActionJournal::new();
        let e = j.record(
            "Type",
            "Notes",
            ReversibleOp::TextReplace {
                before: "".into(),
                after: "hello".into(),
            },
        );
        j.annotate_telemetry(e.seq, Some(10), Some(12), 7, 45, Some("countdown".into()));
        let audit = j.replay_audit_json(8);
        assert_eq!(audit["action"], "replay_audit");
        assert_eq!(audit["count"], 1);
        let row = &audit["timeline"][0];
        assert_eq!(row["seq"], e.seq);
        assert_eq!(row["elapsed_ms"], 45);
        assert_eq!(row["dirty_tiles"], 7);
        assert_eq!(row["before_vision_seq"], 10);
        assert_eq!(row["after_vision_seq"], 12);
        assert_eq!(row["safety_gate_mode"], "countdown");
        assert_eq!(row["undoable"], true);
    }
}

#[cfg(test)]
mod w27_dvr_macro_tests {
    use super::*;

    #[test]
    fn test_w27_observed_dvr_rows_skipped_by_rewind_and_macro_compiler() {
        let j = ActionJournal::new();
        let r1 = j.record(
            "Type",
            "Notes",
            ReversibleOp::TextReplace { before: "a".into(), after: "b".into() },
        );
        let r2 = j.record(
            "Click",
            "Notes",
            ReversibleOp::Observed { summary: "Save button".into(), args: Some(serde_json::json!({"label": "Save"})) },
        );
        j.annotate_telemetry(r2.seq, Some(10), Some(11), 5, 42, Some("countdown".into()));

        let audit = j.replay_audit_json(10);
        let timeline = audit["timeline"].as_array().unwrap();
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline[0]["op"], "observed");
        assert_eq!(timeline[0]["undoable"], false);
        assert_eq!(timeline[1]["undoable"], true);

        let draft = j.compile_macro_draft(10);
        assert_eq!(draft.len(), 2);
        assert_eq!(draft[0]["tool"], "Type");
        assert_eq!(draft[1]["tool"], "Click");
        assert_eq!(draft[1]["expected_app"], "Notes");
        assert!(draft[1].get("wait_visual_change").is_some());

        // Rewind must skip the Observed row and rewind the TextReplace entry!
        let rewound = j.rewind_last_with(|e| Ok(format!("rewound-{}", e.seq))).unwrap();
        assert_eq!(rewound, format!("rewound-{}", r1.seq));
        // Only the Observed row remains; a second rewind must return Err (no undoable entry).
        assert!(j.rewind_last_with(|_| Ok("nope".into())).is_err());
    }
}

#[cfg(test)]
mod w29_macro_draft_tests {
    use super::*;

    #[test]
    fn test_w29_02_compile_macro_draft_executable_and_secret_redacted() {
        let j = ActionJournal::new();
        let raw_click = serde_json::json!({"label": "Export", "api_key": "sk-secret-12345"});
        let redacted = redact_observed_args(&raw_click).expect("redacted object");
        assert_eq!(redacted["api_key"], "[REDACTED]");
        assert_eq!(redacted["label"], "Export");

        j.record(
            "Click",
            "Finder",
            ReversibleOp::Observed {
                summary: "Export".into(),
                args: Some(redacted),
            },
        );
        j.record(
            "Shortcut",
            "Finder",
            ReversibleOp::Observed {
                summary: "cmd+s".into(),
                args: redact_observed_args(&serde_json::json!({"shortcut": "cmd+s"})),
            },
        );

        let draft = j.compile_macro_draft(8);
        assert_eq!(draft.len(), 2);
        assert_eq!(draft[0]["args"]["label"], "Export");
        assert_eq!(draft[0]["args"]["api_key"], "[REDACTED]");
        assert_eq!(draft[1]["args"]["shortcut"], "cmd+s");

        // Must pass macro_runner::compile_macro!
        let compiled = crate::macro_runner::compile_macro("w29_test_dvr", &draft)
            .expect("compile_macro_draft output must be directly compilable");
        assert_eq!(compiled.steps.len(), 2);
    }


    #[test]
    fn test_w32_03_atomic_multi_step_rollback_skips_irreversible() {
        let j = ActionJournal::new();
        j.record(
            "Type",
            "Notes",
            ReversibleOp::TextReplace {
                before: "".into(),
                after: "hello".into(),
            },
        );
        j.record(
            "Click",
            "Notes",
            ReversibleOp::Observed {
                summary: "Click Save".into(),
                args: None,
            },
        );
        j.record(
            "Browser",
            "Chrome",
            ReversibleOp::BrowserNav {
                tab_id: None,
                port: Some(9223),
                prev_url: "https://example.com".into(),
            },
        );
        let mut rewound_tools = Vec::new();
        let report = j.rewind_n_with(2, |entry| {
            rewound_tools.push(entry.tool.clone());
            Ok("ok".into())
        });
        assert_eq!(report.requested_steps, 2);
        assert_eq!(report.rewound_steps, 2);
        assert_eq!(report.skipped_irreversible, 1);
        assert!(report.errors.is_empty());
        assert_eq!(rewound_tools, vec!["Browser".to_string(), "Type".to_string()]);
    }


    #[test]
    fn test_w34_01_rewind_n_preserves_observed_on_success_and_failure() {
        let j = ActionJournal::new();
        j.record("Type", "Notes", ReversibleOp::TextReplace { before: "a".into(), after: "ab".into() });
        j.record("Click", "Notes", ReversibleOp::Observed { summary: "click save".into(), args: None });
        j.record("Type", "Notes", ReversibleOp::TextReplace { before: "ab".into(), after: "abc".into() });
        j.record("Shortcut", "Notes", ReversibleOp::Observed { summary: "cmd+s".into(), args: None });

        let r1 = j.rewind_n_with(1, |e| Ok(format!("undid {}", e.seq)));
        assert_eq!(r1.rewound_steps, 1);
        assert_eq!(r1.skipped_irreversible, 1);
        assert!(r1.errors.is_empty());
        let snap1 = j.snapshot(10);
        assert_eq!(snap1.len(), 3, "Observed entry must be preserved after rewind");
        assert!(matches!(snap1[0].reversible_op, ReversibleOp::Observed { ref summary, .. } if summary == "cmd+s"));

        let r2 = j.rewind_n_with(2, |_e| Err("simulated focus mismatch".into()));
        assert_eq!(r2.rewound_steps, 0);
        assert_eq!(r2.skipped_irreversible, 2);
        assert_eq!(r2.errors.len(), 1);
        let snap2 = j.snapshot(10);
        assert_eq!(snap2.len(), 3, "Failed rewind must preserve all Observed entries and failed entry");
        assert!(matches!(snap2[0].reversible_op, ReversibleOp::Observed { ref summary, .. } if summary == "cmd+s"));
        assert!(matches!(snap2[1].reversible_op, ReversibleOp::Observed { ref summary, .. } if summary == "click save"));
        assert!(matches!(snap2[2].reversible_op, ReversibleOp::TextReplace { .. }));
    }

    #[test]
    fn test_w34_03_batch_scoped_transactional_rollback_isolation() {
        let j = ActionJournal::new();
        let user_act = j.record_with_batch_id(
            "Type",
            "Notes",
            ReversibleOp::TextReplace { before: "user0".into(), after: "user1".into() },
            None,
        );
        let b10 = j.alloc_batch_id();
        let e1 = j.record_with_batch_id(
            "Type",
            "Notes",
            ReversibleOp::TextReplace { before: "b1".into(), after: "b2".into() },
            Some(b10),
        );
        j.record_with_batch_id(
            "Click",
            "Notes",
            ReversibleOp::Observed { summary: "batch click".into(), args: None },
            Some(b10),
        );
        let e2 = j.record_with_batch_id(
            "Type",
            "Notes",
            ReversibleOp::TextReplace { before: "b2".into(), after: "b3".into() },
            Some(b10),
        );
        assert_eq!(j.latest_undoable_batch_id(), Some(b10));

        let mut rewound_seqs = Vec::new();
        let rep = j.rewind_batch_with(b10, |e| {
            rewound_seqs.push(e.seq);
            Ok("ok".into())
        });
        assert_eq!(rep.batch_id, Some(b10));
        assert_eq!(rep.rewound_steps, 2);
        assert_eq!(rep.skipped_irreversible, 1);
        assert!(rep.errors.is_empty());
        assert_eq!(rewound_seqs, vec![e2.seq, e1.seq]);

        let rem = j.snapshot(10);
        assert_eq!(rem.len(), 2);
        assert!(rem.iter().any(|e| e.seq == user_act.seq));
        assert!(rem.iter().any(|e| matches!(e.reversible_op, ReversibleOp::Observed { .. })));
    }

    #[test]
    fn test_w35_01_secret_scrubbing_basic_plan_no_false_positive_and_new_tokens() {
        assert_eq!(redact_summary_str("This is a basic plan"), "This is a basic plan");
        assert_eq!(redact_summary_str("basic overview for team"), "basic overview for team");
        assert_eq!(redact_summary_str("Authorization: Basic dXNlcjpwYXNzMTIz"), "[REDACTED]");
        assert_eq!(redact_summary_str("Basic dXNlcjpwYXNzMTIz"), "[REDACTED]");
        assert_eq!(redact_summary_str("github_pat_11ABCDEF0123456789"), "[REDACTED]");
        assert_eq!(redact_summary_str("sk_live_51Nabcdef123456"), "[REDACTED]");
        assert_eq!(redact_summary_str("sk_test_51Nabcdef123456"), "[REDACTED]");
        assert_eq!(redact_summary_str("ghs_abcdef1234567890"), "[REDACTED]");
        assert_eq!(redact_summary_str("ghu_abcdef1234567890"), "[REDACTED]");
        assert_eq!(redact_summary_str("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig"), "[REDACTED]");
        assert_eq!(redact_summary_str("eyj is just three letters"), "eyj is just three letters");
    }

    #[test]
    fn test_w35_01_redact_url_secrets_userinfo_and_array_keys() {
        let out = redact_url_secrets("https://alice:pw123@api.test/v?token[]=abc&api_key%5B0%5D=xyz&page=2#access_token=secret999");
        assert_eq!(
            out,
            "https://[REDACTED]@api.test/v?token[]=[REDACTED]&api_key%5B0%5D=[REDACTED]&page=2#access_token=[REDACTED]"
        );
    }


    #[test]
    fn test_w37_basic_auth_prose_and_hyphen_dot_url_secrets() {
        assert_eq!(redact_summary_str("basic authentication guide"), "basic authentication guide");
        assert_eq!(redact_summary_str("basic configuration steps"), "basic configuration steps");
        assert_eq!(redact_summary_str("basic troubleshooting"), "basic troubleshooting");
        assert_eq!(redact_summary_str("Authorization: Basic dXNlcjpwYXNzMTIz"), "[REDACTED]");
        let u = redact_url_secrets("https://example.invalid/api?api-key=SECRET1&x-api-key=SECRET2&auth.key=SECRET3&ok=1");
        assert!(!u.contains("SECRET1"), "got: {u}");
        assert!(!u.contains("SECRET2"), "got: {u}");
        assert!(!u.contains("SECRET3"), "got: {u}");
        assert!(u.contains("ok=1"), "got: {u}");
    }
}
