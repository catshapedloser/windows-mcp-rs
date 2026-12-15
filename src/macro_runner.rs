//! Local Deterministic Macro Compiler & Replay (`[W17-03]`).
//!
//! Compiles verified desktop/browser `Batch` / `ActionJournal` step sequences into named local
//! JSON macros under `~/.mac-mcp/macros/<name>.json` with automatic secret/password redaction,
//! zero-retention awareness, per-step `SafetyGate` enforcement, `AbortFlag` cancellation, and
//! deterministic `< 100ms` zero-LLM replay with `ActionDeltaReceipt` post-condition checks.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::interrupt::AbortFlag;
use crate::safety_gate::SafetyGate;

pub const MACRO_SCHEMA_VERSION: u32 = 1;
pub const MAX_MACRO_STEPS: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MacroStep {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_dirty_tiles: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_text_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// `[W19-03]` Drift handling when post-condition fails: `"abort"` (default) or `"wait_visual_change"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_drift: Option<String>,
    /// `[W20-03]` Expected frontmost app name for self-healing semantic macro replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_app: Option<String>,
    /// `[W20-03]` Semantic target reference (`#id`, `#vN`, `ocr:<text>`, `uia:<name>`) for live coordinate rebinding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompiledMacro {
    pub name: String,
    pub version: u32,
    pub created_at_ms: u64,
    pub steps: Vec<MacroStep>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroStepResult {
    pub index: usize,
    pub tool: String,
    pub elapsed_ms: u64,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroRunReport {
    pub name: String,
    pub steps_executed: usize,
    pub total_ms: u64,
    pub healed_steps: usize,
    pub results: Vec<MacroStepResult>,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sanitizes a macro name so it is strictly filename-safe (no path traversal).
pub fn sanitize_macro_name(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else if c.is_whitespace() || c == '.' {
                '_'
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_').to_string();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Macro name must be 1..=64 safe characters (alphanumeric, '-', '_').".into());
    }
    Ok(trimmed)
}

/// Default macro directory (`<cfg_dir>/macros`, e.g. `~/.mac-mcp/macros`).
pub fn macros_dir(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join("macros")
}

fn is_sensitive_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    const SENSITIVE_KEYS: &[&str] = &[
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "authorization",
        "auth",
        "cookie",
        "credential",
        "private_key",
        "passphrase",
        "cvv",
        "cvc",
        "ssn",
    ];
    SENSITIVE_KEYS.iter().any(|s| k.contains(s))
}

pub(crate) fn looks_like_secret_value(val: &str) -> bool {
    let v = val.trim();
    let low = v.to_ascii_lowercase();
    low.starts_with("bearer ")
        || low.starts_with("sk-")
        || low.starts_with("sk_live_")
        || low.starts_with("sk_test_")
        || low.starts_with("ghp_")
        || low.starts_with("gho_")
        || low.starts_with("ghs_")
        || low.starts_with("ghu_")
        || low.starts_with("github_pat_")
        || low.starts_with("glpat-")
        || low.starts_with("xoxb-")
        || low.starts_with("xoxp-")
        || low.starts_with("akia")
        || low.contains("-----begin ")
}

/// Recursively redacts secret/password/token fields before saving a macro to disk.
pub fn redact_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, val) in map {
                if is_sensitive_key(k) {
                    out.insert(k.clone(), Value::String("[REDACTED]".into()));
                } else {
                    out.insert(k.clone(), redact_value(val));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(redact_value).collect()),
        Value::String(s) => {
            if looks_like_secret_value(s) {
                Value::String("[REDACTED]".into())
            } else {
                Value::String(s.clone())
            }
        }
        other => other.clone(),
    }
}

/// Compiles raw JSON step specs into a redacted `CompiledMacro`.
pub fn compile_macro(name: &str, raw_steps: &[Value]) -> Result<CompiledMacro, String> {
    let safe_name = sanitize_macro_name(name)?;
    if raw_steps.is_empty() {
        return Err("Macro requires at least 1 step.".into());
    }
    if raw_steps.len() > MAX_MACRO_STEPS {
        return Err(format!("Macro exceeds max {MAX_MACRO_STEPS} steps."));
    }
    let mut steps = Vec::with_capacity(raw_steps.len());
    for (idx, raw) in raw_steps.iter().enumerate() {
        let tool = raw
            .get("tool")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("Macro step #{idx} missing 'tool' string"))?
            .trim()
            .to_string();
        if tool.is_empty() {
            return Err(format!("Macro step #{idx} has empty 'tool'"));
        }
        let args = raw
            .get("args")
            .map(redact_value)
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let expect_dirty_tiles = raw
            .get("expect_dirty_tiles")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32);
        let expect_text_contains = raw
            .get("expect_text_contains")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let timeout_ms = raw.get("timeout_ms").and_then(|v| v.as_u64());
        let on_drift = raw
            .get("on_drift")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s == "abort" || s == "wait_visual_change");
        let expected_app = raw
            .get("expected_app")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let target_ref = raw
            .get("target_ref")
            .and_then(|v| v.as_str())
            .map(|s| {
                let t = s.trim();
                if looks_like_secret_value(t) {
                    "[REDACTED]".to_string()
                } else {
                    t.to_string()
                }
            })
            .filter(|s| !s.is_empty());
        // `[W19-01]` / `[W23-01]` Reject recursive Batch(action="run_macro") at top level or nested in Batch.steps.
        if tool.eq_ignore_ascii_case("Batch") && batch_args_contain_run_macro(&args, 0) {
            return Err(format!(
                "Macro step #{idx} cannot recursively invoke Batch(action='run_macro')."
            ));
        }
        steps.push(MacroStep {
            tool,
            args,
            expect_dirty_tiles,
            expect_text_contains,
            timeout_ms,
            on_drift,
            expected_app,
            target_ref,
        });
    }
    Ok(CompiledMacro {
        name: safe_name,
        version: MACRO_SCHEMA_VERSION,
        created_at_ms: now_epoch_ms(),
        steps,
    })
}

/// `[W18-03]` RAM-only macro store used whenever `PrivacyGuard` zero-retention or sensitive-app
/// mode is active (zero disk writes).
fn ram_macros() -> &'static std::sync::Mutex<std::collections::HashMap<String, CompiledMacro>> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, CompiledMacro>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn zeroize_string(s: &mut String) {
    let mut bytes = std::mem::take(s).into_bytes();
    crate::vision_ring::zeroize_slice(&mut bytes);
}

/// `[W20-01]` / `[W22-01]` Recursively zeroizes all string buffers (including JSON object keys)
/// inside a JSON `Value`.
pub(crate) fn zeroize_json_value(v: &mut Value) {
    match v {
        Value::String(s) => {
            zeroize_string(s);
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                zeroize_json_value(item);
            }
        }
        Value::Object(map) => {
            for (mut k, mut val) in std::mem::take(map) {
                zeroize_string(&mut k);
                zeroize_json_value(&mut val);
            }
        }
        _ => {}
    }
}

/// `[W22-01]` Zeroizes all owned strings and JSON args/keys inside a `CompiledMacro`.
pub(crate) fn zeroize_compiled_macro(m: &mut CompiledMacro) {
    zeroize_string(&mut m.name);
    for st in m.steps.iter_mut() {
        zeroize_string(&mut st.tool);
        zeroize_json_value(&mut st.args);
        if let Some(ref mut s) = st.expect_text_contains {
            zeroize_string(s);
        }
        if let Some(ref mut s) = st.on_drift {
            zeroize_string(s);
        }
        if let Some(ref mut s) = st.expected_app {
            zeroize_string(s);
        }
        if let Some(ref mut s) = st.target_ref {
            zeroize_string(s);
        }
    }
    m.steps.clear();
}

/// `[W18-01]` / `[W18-03]` / `[W20-01]` / `[W22-01]` Zeroizes all HashMap keys and step string/JSON
/// buffers and clears all RAM-only macros (called by `PrivacyGuard::wipe_all_memory` and
/// `set_zero_retention(true)`).
pub fn clear_ram_macros() -> usize {
    let mut g = ram_macros().lock().unwrap_or_else(|e| e.into_inner());
    let n = g.len();
    for (mut k, mut m) in g.drain() {
        zeroize_string(&mut k);
        zeroize_compiled_macro(&mut m);
    }
    n
}

/// `[W18-03]` / `[W20-01]` / `[W20-03]` Converts a recorded/saved `TeachStep` sequence from
/// `TeachRecorder` into a deterministic local `CompiledMacro` with `Click` steps, semantic
/// `expected_app`/`target_ref` rebinding metadata, and `ActionDeltaReceipt` post-condition checks.
pub fn compile_teach_steps_to_macro(
    name: &str,
    teach_steps: &[crate::overlay_draw::TeachStep],
) -> Result<CompiledMacro, String> {
    let safe_name = sanitize_macro_name(name)?;
    if teach_steps.is_empty() {
        return Err("Teach macro requires at least 1 step.".into());
    }
    if teach_steps.len() > MAX_MACRO_STEPS {
        return Err(format!("Teach macro exceeds max {MAX_MACRO_STEPS} steps."));
    }
    let mut steps = Vec::with_capacity(teach_steps.len());
    for st in teach_steps {
        let cx = st.x + st.w / 2;
        let cy = st.y + st.h / 2;
        let mut args_map = serde_json::Map::new();
        args_map.insert("loc".into(), serde_json::json!([cx, cy]));
        args_map.insert("button".into(), Value::String("left".into()));
        args_map.insert("clicks".into(), Value::from(1));
        let redacted_args = redact_value(&Value::Object(args_map));
        let raw_tref = st
            .target_ref
            .clone()
            .filter(|s| !s.trim().is_empty() && s != "explicit")
            .or_else(|| {
                st.anchor_ax_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|n| format!("ocr:{n}"))
            })
            .or_else(|| {
                let lbl = st.label.trim();
                if !lbl.is_empty() && !lbl.starts_with("Click (") {
                    Some(format!("ocr:{lbl}"))
                } else {
                    None
                }
            });
        let safe_tref = raw_tref.map(|t| {
            if looks_like_secret_value(&t) {
                "[REDACTED]".into()
            } else {
                t
            }
        });
        steps.push(MacroStep {
            tool: "Click".into(),
            args: redacted_args,
            expect_dirty_tiles: Some(1),
            expect_text_contains: None,
            timeout_ms: Some(2500),
            on_drift: None,
            expected_app: st.expected_app.clone().filter(|s| !s.trim().is_empty()),
            target_ref: safe_tref,
        });
    }
    Ok(CompiledMacro {
        name: safe_name,
        version: MACRO_SCHEMA_VERSION,
        created_at_ms: now_epoch_ms(),
        steps,
    })
}

/// `[W18-03]` Saves a compiled macro respecting `PrivacyGuard`: stores strictly in RAM (zero disk
/// writes) when `zero_retention` is enabled or a sensitive app is frontmost; otherwise writes
/// `<cfg_dir>/macros/<name>.json` with `0600` permissions.
pub fn save_macro_with_privacy(
    cfg_dir: &Path,
    macro_def: &CompiledMacro,
) -> Result<(&'static str, Option<PathBuf>), String> {
    let force_zr = crate::privacy::global().is_zero_retention()
        || crate::privacy::global().check_frontmost_sensitive().is_some();
    save_macro_with_privacy_opts(cfg_dir, macro_def, force_zr)
}

pub fn save_macro_with_privacy_opts(
    cfg_dir: &Path,
    macro_def: &CompiledMacro,
    force_zero_retention: bool,
) -> Result<(&'static str, Option<PathBuf>), String> {
    let safe_name = sanitize_macro_name(&macro_def.name)?;
    let mut sanitized = macro_def.clone();
    sanitized.name = safe_name.clone();
    let mut had_redacted_secret = false;
    for st in &mut sanitized.steps {
        let redacted = redact_value(&st.args);
        if redacted != st.args || redacted.to_string().contains("[REDACTED]") {
            had_redacted_secret = true;
        }
        st.args = redacted;
    }
    let force_ram = had_redacted_secret || force_zero_retention;
    if force_ram {
        let mut g = ram_macros().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut evicted) = g.insert(safe_name, sanitized) {
            zeroize_compiled_macro(&mut evicted);
        }
        return Ok(("ram", None));
    }
    let path = save_macro(cfg_dir, &sanitized)?;
    Ok(("disk", Some(path)))
}

/// `[W18-03]` / `[W22-01]` Loads a compiled macro from RAM store first, then `<cfg_dir>/macros/<name>.json`
/// ONLY when `zero_retention` is inactive.
pub fn load_macro_any(cfg_dir: &Path, name: &str) -> Result<CompiledMacro, String> {
    let safe_name = sanitize_macro_name(name)?;
    if let Some(m) = ram_macros()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&safe_name)
        .cloned()
    {
        return Ok(m);
    }
    if crate::privacy::global().is_zero_retention() {
        return Err(format!(
            "Macro '{safe_name}' not found in RAM (zero-retention mode active)"
        ));
    }
    load_macro(cfg_dir, &safe_name)
}

/// Saves a compiled macro to `<cfg_dir>/macros/<name>.json` atomically via temp-file + rename
/// with `0o700` dir and `0o600` file permissions on Unix (`[W21-01]`).
pub fn save_macro(cfg_dir: &Path, macro_def: &CompiledMacro) -> Result<PathBuf, String> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let safe_name = sanitize_macro_name(&macro_def.name)?;
    let dir = macros_dir(cfg_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create macros dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let mut sanitized = macro_def.clone();
    sanitized.name = safe_name.clone();
    for st in &mut sanitized.steps {
        st.args = redact_value(&st.args);
    }
    let path = dir.join(format!("{safe_name}.json"));
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("Failed to serialize macro: {e}"))?;
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = dir.join(format!("{safe_name}.{}.{}.tmp", std::process::id(), seq));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed to write macro '{}': {e}", path.display()));
        }
        if let Err(e) = std::fs::rename(&tmp_path, &path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed to commit macro '{}': {e}", path.display()));
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed to write macro '{}': {e}", path.display()));
        }
        if let Err(e) = std::fs::rename(&tmp_path, &path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed to commit macro '{}': {e}", path.display()));
        }
    }
    Ok(path)
}

/// Loads a compiled macro by name from `<cfg_dir>/macros/<name>.json`.
pub fn load_macro(cfg_dir: &Path, name: &str) -> Result<CompiledMacro, String> {
    let safe_name = sanitize_macro_name(name)?;
    let path = macros_dir(cfg_dir).join(format!("{safe_name}.json"));
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("Macro '{safe_name}' not found at {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid macro '{safe_name}': {e}"))
}

/// Lists saved macro names (sorted alphabetically).
pub fn list_macros(cfg_dir: &Path) -> Vec<String> {
    let dir = macros_dir(cfg_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                p.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

/// `[W19-01]` / `[W20-01]` Lists RAM-only and disk-persisted macro names (deduplicated & sorted;
/// returns RAM-only when `PrivacyGuard` zero-retention mode is active).
pub fn list_macros_any(cfg_dir: &Path) -> Vec<String> {
    let mut set: std::collections::BTreeSet<String> = if crate::privacy::global().is_zero_retention() {
        std::collections::BTreeSet::new()
    } else {
        list_macros(cfg_dir).into_iter().collect()
    };
    if let Ok(g) = ram_macros().lock() {
        for k in g.keys() {
            set.insert(k.clone());
        }
    }
    set.into_iter().collect()
}

/// `[W21-01]` Single-pass `{{key}}` scanner over `s` so substituted values are never re-scanned
/// for nested `{{...}}` placeholders and substitution order is 100% deterministic.
/// `[W23-01]` Recursively detects `Batch(action="run_macro")` at top level or inside nested `steps`.
pub(crate) fn batch_args_contain_run_macro(args: &Value, depth: usize) -> bool {
    if depth >= 16 {
        return true;
    }
    let act = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if act == "run_macro" {
        return true;
    }
    if let Some(steps) = args.get("steps").and_then(|v| v.as_array()) {
        for sub in steps {
            let sub_tool = sub.get("tool").and_then(|v| v.as_str()).unwrap_or("");
            if sub_tool.eq_ignore_ascii_case("Batch") {
                if let Some(sub_args) = sub.get("args") {
                    let sub_act = sub_args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if sub_act == "run_macro"
                        || (sub_act.is_empty() && sub_args.get("steps").is_none())
                        || batch_args_contain_run_macro(sub_args, depth + 1)
                    {
                        return true;
                    }
                } else {
                    return true;
                }
            }
        }
    }
    false
}

fn substitute_str_single_pass(s: &str, vars: &serde_json::Map<String, Value>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        if let Some(close) = after_open.find("}}") {
            let candidate = &after_open[..close];
            // `[W23-01]` If an unclosed `{{` precedes a valid `{{var}}`, emit the prefix
            // verbatim up to the inner `{{` and resume scanning from the inner `{{`.
            if let Some(inner_open) = candidate.find("{{") {
                out.push_str("{{");
                out.push_str(&candidate[..inner_open]);
                rest = &after_open[inner_open..];
                continue;
            }
            if let Some(v) = vars.get(candidate) {
                match v {
                    Value::String(sv) => out.push_str(sv),
                    other => out.push_str(&other.to_string()),
                }
            } else {
                out.push_str("{{");
                out.push_str(candidate);
                out.push_str("}}");
            }
            rest = &after_open[close + 2..];
        } else {
            out.push_str("{{");
            rest = after_open;
            break;
        }
    }
    out.push_str(rest);
    out
}

/// `[W19-03]` / `[W21-01]` Single-pass substitution of `{{key}}` placeholders inside string values of `val`.
pub fn substitute_macro_vars(val: &Value, vars: &serde_json::Map<String, Value>) -> Value {
    if vars.is_empty() {
        return val.clone();
    }
    match val {
        Value::String(s) => Value::String(substitute_str_single_pass(s, vars)),
        Value::Array(arr) => Value::Array(arr.iter().map(|v| substitute_macro_vars(v, vars)).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), substitute_macro_vars(v, vars));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Redacts any secret-like tokens in macro step output/receipts so runtime `vars` secrets never leak.
fn redact_receipt_text(text: &str, vars: Option<&serde_json::Map<String, Value>>) -> String {
    let mut out = text.to_string();
    if let Some(map) = vars {
        for (k, v) in map {
            if let Some(sv) = v.as_str() {
                if !sv.is_empty() && (is_sensitive_key(k) || looks_like_secret_value(sv)) {
                    out = out.replace(sv, "[REDACTED]");
                }
            }
        }
    }
    out
}

/// Classifies whether a macro step requires SafetyGate review before deterministic replay.
pub fn classify_macro_step(step: &MacroStep) -> Option<(&'static str, String)> {
    let tool_low = step.tool.trim().to_ascii_lowercase();
    match tool_low.as_str() {
        "powershell" | "shell" => {
            let cmd = step.args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            crate::safety_gate::classify_shell_command(cmd)
                .map(|r| (r, cmd.trim().chars().take(56).collect()))
        }
        "browser" => {
            let act = step.args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let target = step
                .args
                .get("text")
                .or_else(|| step.args.get("label"))
                .or_else(|| step.args.get("selector"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let js = step
                .args
                .get("js")
                .or_else(|| step.args.get("expression"))
                .and_then(|v| v.as_str());
            crate::safety_gate::classify_browser_action(act, target, js)
                .map(|r| (r, target.chars().take(56).collect()))
        }
        "shortcut" => {
            let sc = crate::safety_gate::extract_shortcut_string(&step.args).unwrap_or_default();
            let app = step.args.get("app").and_then(|v| v.as_str()).unwrap_or("");
            crate::safety_gate::classify_shortcut_action(&sc, app)
                .map(|r| (r, sc.chars().take(56).collect()))
        }
        "click" => {
            let lbl = step
                .args
                .get("label")
                .or_else(|| step.args.get("text"))
                .and_then(|v| v.as_str())
                .or(step.target_ref.as_deref())
                .unwrap_or("");
            crate::safety_gate::classify_ui_action(lbl)
                .map(|r| (r, lbl.chars().take(56).collect()))
        }
        _ => None,
    }
}

/// Deterministically replays a `CompiledMacro` with `AbortFlag`, `SafetyGate`, live overlay callback,
/// runtime `{{var}}` substitution, `timeout_ms` enforcement, and `on_drift: "wait_visual_change"` recovery
/// (`[W19-01]` + `[W19-03]`).
pub async fn run_macro_with_options<F, Fut, G>(
    macro_def: &CompiledMacro,
    abort: &AbortFlag,
    gate: &SafetyGate,
    vars: Option<&serde_json::Map<String, Value>>,
    vision_ring: Option<&crate::vision_ring::VisionRing>,
    on_gate_overlay: G,
    mut exec: F,
) -> Result<MacroRunReport, String>
where
    F: FnMut(&MacroStep) -> Fut,
    Fut: std::future::Future<Output = Result<(String, u32), String>>,
    G: Fn(Option<crate::safety_gate::SafetyGateOverlayInfo>),
{
    let total_t0 = Instant::now();
    let mut results = Vec::with_capacity(macro_def.steps.len());
    let mut healed_steps = 0usize;

    for (idx, raw_step) in macro_def.steps.iter().enumerate() {
        if abort.is_aborted() {
            return Err(format!(
                "Macro '{}' aborted before step #{} ({})",
                macro_def.name, idx, raw_step.tool
            ));
        }
        let step = if let Some(vmap) = vars {
            let mut s = raw_step.clone();
            s.args = substitute_macro_vars(&raw_step.args, vmap);
            if let Some(ref ea) = raw_step.expected_app {
                if let Value::String(sub) = substitute_macro_vars(&Value::String(ea.clone()), vmap) {
                    s.expected_app = Some(sub);
                }
            }
            if let Some(ref tr) = raw_step.target_ref {
                if let Value::String(sub) = substitute_macro_vars(&Value::String(tr.clone()), vmap) {
                    s.target_ref = Some(sub);
                }
            }
            s
        } else {
            raw_step.clone()
        };
        // `[W21-01]` / `[W23-01]` Post-substitution recursion check at top level AND nested `Batch.steps`.
        if step.tool.eq_ignore_ascii_case("Batch") {
            let act = step
                .args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if batch_args_contain_run_macro(&step.args, 0)
                || (act.is_empty() && step.args.get("steps").is_none())
            {
                return Err(format!(
                    "Macro '{}' rejected recursive Batch(action='run_macro') at step #{idx}.",
                    macro_def.name
                ));
            }
        }

        if let Some((reason, preview)) = classify_macro_step(&step) {
            let action_kind = format!("Macro.{}.{}", macro_def.name, step.tool);
            gate.check_async(&action_kind, &preview, reason, abort, |info| {
                on_gate_overlay(info);
            })
            .await?;
        }
        let pre_seq = vision_ring
            .and_then(|r| r.latest_meta())
            .map(|m| m.seq)
            .unwrap_or(0);
        let step_t0 = Instant::now();
        let (out, mut dirty_tiles) = if let Some(t_ms) = step.timeout_ms {
            let dur = std::time::Duration::from_millis(t_ms.clamp(10, 300_000));
            match tokio::time::timeout(dur, exec(&step)).await {
                Ok(res) => res.map_err(|e| {
                    format!("Macro '{}' failed at step #{} ({}): {e}", macro_def.name, idx, step.tool)
                })?,
                Err(_) => {
                    return Err(format!(
                        "Macro '{}' timed out at step #{} ({}) after {}ms.",
                        macro_def.name, idx, step.tool, t_ms
                    ));
                }
            }
        } else {
            exec(&step)
                .await
                .map_err(|e| format!("Macro '{}' failed at step #{} ({}): {e}", macro_def.name, idx, step.tool))?
        };

        if let Some(min_dirty) = step.expect_dirty_tiles {
            if dirty_tiles < min_dirty
                && step.on_drift.as_deref() == Some("wait_visual_change")
            {
                if let Some(ring) = vision_ring {
                    if abort.is_aborted() {
                        return Err(format!(
                            "Macro '{}' aborted during visual drift wait at step #{idx} ({})",
                            macro_def.name, step.tool
                        ));
                    }
                    let wait_ms = step.timeout_ms.unwrap_or(1500).clamp(50, 10_000);
                    tokio::select! {
                        _ = abort.cancelled() => {
                            return Err(format!(
                                "Macro '{}' aborted during visual drift wait at step #{idx} ({})",
                                macro_def.name, step.tool
                            ));
                        }
                        res = ring.wait_for_change(pre_seq, None, min_dirty, wait_ms) => {
                            if let Some((_, settled_dirty, _)) = res {
                                dirty_tiles = dirty_tiles.max(settled_dirty);
                            }
                        }
                    }
                }
            }
            if dirty_tiles < min_dirty {
                return Err(format!(
                    "Macro '{}' post-condition failed at step #{} ({}): expected dirty_tiles >= {min_dirty}, got {dirty_tiles}. Fallback to LLM.",
                    macro_def.name, idx, step.tool
                ));
            }
        }
        if let Some(ref needle) = step.expect_text_contains {
            if !needle.is_empty() && !out.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()) {
                return Err(format!(
                    "Macro '{}' post-condition failed at step #{} ({}): output missing expected text '{needle}'. Fallback to LLM.",
                    macro_def.name, idx, step.tool
                ));
            }
        }
        if out.contains("[self_heal:hit]") {
            healed_steps += 1;
        }
        let safe_out = redact_receipt_text(&out, vars);
        results.push(MacroStepResult {
            index: idx,
            tool: step.tool.clone(),
            elapsed_ms: step_t0.elapsed().as_millis() as u64,
            output: safe_out,
        });
    }

    Ok(MacroRunReport {
        name: macro_def.name.clone(),
        steps_executed: results.len(),
        total_ms: total_t0.elapsed().as_millis() as u64,
        healed_steps,
        results,
    })
}

/// Deterministically replays a `CompiledMacro` with `AbortFlag`, `SafetyGate`, and post-condition verification.
#[allow(dead_code)]
pub async fn run_macro_with_executor<F, Fut>(
    macro_def: &CompiledMacro,
    abort: &AbortFlag,
    gate: &SafetyGate,
    exec: F,
) -> Result<MacroRunReport, String>
where
    F: FnMut(&MacroStep) -> Fut,
    Fut: std::future::Future<Output = Result<(String, u32), String>>,
{
    run_macro_with_options(macro_def, abort, gate, None, None, |_| {}, exec).await
}


/// `[W34-03]` Per-macro health & drift diagnostics counters tracked in RAM so orchestrators
/// can inspect rebind/self-heal health via `Batch(action="macro_health")` at 0 cloud tokens.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MacroHealthStats {
    pub name: String,
    pub runs: u64,
    pub rebind_hits: u64,
    pub self_heal_hits: u64,
    pub drift_failures: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healed_at_ms: Option<u64>,
}

pub struct MacroHealthRegistry {
    stats: std::sync::Mutex<std::collections::BTreeMap<String, MacroHealthStats>>,
}

impl MacroHealthRegistry {
    pub fn new() -> Self {
        Self {
            stats: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn record_run(&self, name: &str) {
        let Ok(mut g) = self.stats.lock() else { return };
        let entry = g.entry(name.to_string()).or_insert_with(|| MacroHealthStats {
            name: name.to_string(),
            ..Default::default()
        });
        entry.runs = entry.runs.saturating_add(1);
    }

    pub fn record_rebind_hit(&self, name: &str) {
        let Ok(mut g) = self.stats.lock() else { return };
        let entry = g.entry(name.to_string()).or_insert_with(|| MacroHealthStats {
            name: name.to_string(),
            ..Default::default()
        });
        entry.rebind_hits = entry.rebind_hits.saturating_add(1);
    }

    pub fn record_self_heal_hit(&self, name: &str) {
        let Ok(mut g) = self.stats.lock() else { return };
        let entry = g.entry(name.to_string()).or_insert_with(|| MacroHealthStats {
            name: name.to_string(),
            ..Default::default()
        });
        entry.self_heal_hits = entry.self_heal_hits.saturating_add(1);
        entry.last_healed_at_ms = Some(Self::now_ms());
    }

    pub fn record_drift_failure(&self, name: &str) {
        let Ok(mut g) = self.stats.lock() else { return };
        let entry = g.entry(name.to_string()).or_insert_with(|| MacroHealthStats {
            name: name.to_string(),
            ..Default::default()
        });
        entry.drift_failures = entry.drift_failures.saturating_add(1);
    }

    pub fn snapshot_json(&self, name_filter: Option<&str>) -> serde_json::Value {
        let Ok(g) = self.stats.lock() else {
            return serde_json::json!({ "macros": [] });
        };
        if let Some(n) = name_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let st = g.get(n).cloned().unwrap_or_else(|| MacroHealthStats {
                name: n.to_string(),
                ..Default::default()
            });
            let status = if st.drift_failures > 0 {
                "drifting"
            } else if st.self_heal_hits > 0 {
                "self_healed"
            } else {
                "healthy"
            };
            return serde_json::json!({
                "name": st.name,
                "status": status,
                "runs": st.runs,
                "rebind_hits": st.rebind_hits,
                "self_heal_hits": st.self_heal_hits,
                "drift_failures": st.drift_failures,
                "last_healed_at_ms": st.last_healed_at_ms,
            });
        }
        let list: Vec<serde_json::Value> = g
            .values()
            .map(|st| {
                let status = if st.drift_failures > 0 {
                    "drifting"
                } else if st.self_heal_hits > 0 {
                    "self_healed"
                } else {
                    "healthy"
                };
                serde_json::json!({
                    "name": st.name,
                    "status": status,
                    "runs": st.runs,
                    "rebind_hits": st.rebind_hits,
                    "self_heal_hits": st.self_heal_hits,
                    "drift_failures": st.drift_failures,
                    "last_healed_at_ms": st.last_healed_at_ms,
                })
            })
            .collect();
        serde_json::json!({
            "count": list.len(),
            "macros": list,
        })
    }
}

pub fn global_macro_health() -> &'static MacroHealthRegistry {
    static REG: std::sync::OnceLock<MacroHealthRegistry> = std::sync::OnceLock::new();
    REG.get_or_init(MacroHealthRegistry::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn test_w17_macro_runner_save_load_replay_safety_abort_and_redaction() {
        let tmp = std::env::temp_dir().join(format!("wmcp-w17-macros-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        // 1. Secret redaction before disk write
        let raw_steps = vec![
            json!({
                "tool": "Type",
                "args": { "text": "hello", "password": "super-secret-value", "api_key": "sk-live-12345" },
                "expect_text_contains": "Typed"
            }),
            json!({
                "tool": "Click",
                "args": { "label": "Next", "token": "ghp_abcdef123456" },
                "expect_dirty_tiles": 2
            }),
            json!({
                "tool": "Wait",
                "args": { "duration": 0.01 }
            }),
        ];
        let compiled = compile_macro("Daily Sync!", &raw_steps).unwrap();
        assert_eq!(compiled.name, "daily_sync");
        let saved_path = save_macro(&tmp, &compiled).unwrap();
        let disk_text = std::fs::read_to_string(&saved_path).unwrap();
        assert!(!disk_text.contains("super-secret-value"), "password must be redacted on disk");
        assert!(!disk_text.contains("sk-live-12345"), "api_key must be redacted on disk");
        assert!(!disk_text.contains("ghp_abcdef123456"), "token must be redacted on disk");
        assert!(disk_text.contains("[REDACTED]"));

        assert_eq!(list_macros(&tmp), vec!["daily_sync".to_string()]);
        let loaded = load_macro(&tmp, "daily_sync").unwrap();
        assert_eq!(loaded.steps.len(), 3);

        // 2. Deterministic 3-step replay completes in < 100ms
        let abort = AbortFlag::new();
        let gate = SafetyGate::new();
        gate.set_enabled(true);
        let report = run_macro_with_executor(&loaded, &abort, &gate, |step| {
            let tool = step.tool.clone();
            async move {
                match tool.as_str() {
                    "Type" => Ok(("Typed 5 chars".to_string(), 1)),
                    "Click" => Ok(("Clicked Next".to_string(), 4)),
                    _ => Ok(("Waited".to_string(), 0)),
                }
            }
        })
        .await
        .expect("3-step macro replay must succeed");
        assert_eq!(report.steps_executed, 3);
        assert!(report.total_ms < 100, "local replay took {}ms", report.total_ms);

        // 3. Instant abort on AbortFlag
        abort.trigger_abort(crate::interrupt::AbortReason::DoubleEscape);
        let aborted = run_macro_with_executor(&loaded, &abort, &gate, |_| async {
            Ok(("ok".to_string(), 1))
        })
        .await;
        assert!(aborted.is_err());
        assert!(aborted.unwrap_err().contains("aborted"));

        // 4. SafetyGate enforcement on destructive macro step
        let abort2 = AbortFlag::new();
        let destructive = compile_macro(
            "nuke",
            &[json!({ "tool": "PowerShell", "args": { "command": "rm -rf /tmp/test" } })],
        )
        .unwrap();
        assert_eq!(
            classify_macro_step(&destructive.steps[0]).map(|(r, _)| r),
            Some("shell:rm_rf")
        );
        gate.set_timeout_ms(20);
        let blocked = run_macro_with_executor(&destructive, &abort2, &gate, |_| async {
            Ok(("should not run".to_string(), 1))
        })
        .await;
        assert!(blocked.is_err(), "destructive macro step must be gated by SafetyGate");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_w18_03_compile_teach_steps_to_macro_and_privacy_ram() {
        let steps = vec![
            crate::overlay_draw::TeachStep {
                x: 100,
                y: 200,
                w: 80,
                h: 30,
                label: "Submit".into(),
                step_num: 1,
                total_steps: 2,
                target_ref: Some("#4".into()),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
                anchor_snapshot_gen: None,
                anchor_ax_name: Some("Submit".into()),
                anchor_state: "tracked".into(),
                expected_app: Some("Safari".into()),
                coach_hint: None,
            },
            crate::overlay_draw::TeachStep {
                x: 300,
                y: 400,
                w: 60,
                h: 24,
                label: "Confirm".into(),
                step_num: 2,
                total_steps: 2,
                target_ref: Some("ocr:Confirm".into()),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
                anchor_snapshot_gen: None,
                anchor_ax_name: Some("Confirm".into()),
                anchor_state: "tracked".into(),
                expected_app: Some("Slack".into()),
                coach_hint: None,
            },
        ];
        let compiled = compile_teach_steps_to_macro("Demo Flow", &steps).expect("compile");
        assert_eq!(compiled.name, "demo_flow");
        assert_eq!(compiled.steps.len(), 2);
        assert_eq!(compiled.steps[0].tool, "Click");
        assert_eq!(compiled.steps[0].expect_dirty_tiles, Some(1));
        assert_eq!(compiled.steps[0].expected_app.as_deref(), Some("Safari"));
        assert_eq!(compiled.steps[1].target_ref.as_deref(), Some("ocr:Confirm"));

        let tmp = std::env::temp_dir().join(format!("wmcp_w18_macro_{}", std::process::id()));
        let prev_zr = crate::privacy::global().is_zero_retention();
        crate::privacy::global().set_zero_retention(true);
        let (storage, path) = save_macro_with_privacy(&tmp, &compiled).expect("ram save");
        assert_eq!(storage, "ram");
        assert!(path.is_none());
        let loaded = load_macro_any(&tmp, "demo_flow").expect("load from RAM");
        assert_eq!(loaded.steps.len(), 2);
        clear_ram_macros();
        crate::privacy::global().set_zero_retention(prev_zr);
    }
}

#[cfg(test)]
mod w19_macro_runner_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn test_w19_macro_overlay_callback_timeout_recursion_vars_and_zero_retention() {
        // 1. Recursion guard rejects Batch(action="run_macro")
        let rec = compile_macro(
            "recursive_bad",
            &[json!({ "tool": "Batch", "args": { "action": "run_macro", "name": "other" } })],
        );
        assert!(rec.is_err(), "compile_macro must reject recursive Batch(run_macro)");

        // 2. Array-form Shortcut is classified by SafetyGate
        let sc_macro = compile_macro(
            "sc_arr",
            &[json!({ "tool": "Shortcut", "args": { "shortcut": ["shift", "delete"] } })],
        )
        .unwrap();
        assert!(classify_macro_step(&sc_macro.steps[0]).is_some());

        // 3. Live overlay callback invoked on gated step
        let gate = std::sync::Arc::new(SafetyGate::new());
        gate.set_enabled(true);
        let gate_approver = std::sync::Arc::clone(&gate);
        let overlay_seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let overlay_seen_c = std::sync::Arc::clone(&overlay_seen);
        let abort = AbortFlag::new();
        let gated_macro = compile_macro(
            "gated_macro",
            &[json!({ "tool": "Click", "args": { "label": "Delete Account" } })],
        )
        .unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = gate_approver.approve(None);
        });
        let rep = run_macro_with_options(
            &gated_macro,
            &abort,
            &gate,
            None,
            None,
            move |info| {
                if info.is_some() {
                    overlay_seen_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            },
            |_step| async move { Ok(("clicked".to_string(), 1)) },
        )
        .await
        .expect("approved macro step must succeed");
        assert_eq!(rep.steps_executed, 1);
        assert!(
            overlay_seen.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "overlay callback must fire when SafetyGate prompts inside MacroRunner"
        );

        // 4. timeout_ms enforcement
        let slow_macro = compile_macro(
            "slow_step",
            &[json!({ "tool": "Wait", "args": {}, "timeout_ms": 30 })],
        )
        .unwrap();
        let err = run_macro_with_options(
            &slow_macro,
            &abort,
            &{ let g = SafetyGate::new(); g.set_enabled(false); g },
            None,
            None,
            |_| {},
            |_step| async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                Ok(("done".to_string(), 0))
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("timed out"), "expected timeout error, got: {err}");

        // 5. {{var}} substitution + secret redaction in receipt
        let param_macro = compile_macro(
            "param_macro",
            &[json!({ "tool": "Type", "args": { "text": "Hello {{user}} token={{api_key}}" } })],
        )
        .unwrap();
        let mut vars = serde_json::Map::new();
        vars.insert("user".into(), Value::String("Ana".into()));
        vars.insert("api_key".into(), Value::String("sk-secret-9999".into()));
        let rep2 = run_macro_with_options(
            &param_macro,
            &abort,
            &{ let g = SafetyGate::new(); g.set_enabled(false); g },
            Some(&vars),
            None,
            |_| {},
            |step| {
                let txt = step.args.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                async move { Ok((format!("Typed: {txt}"), 1)) }
            },
        )
        .await
        .unwrap();
        assert!(rep2.results[0].output.contains("Hello Ana"));
        assert!(
            !rep2.results[0].output.contains("sk-secret-9999"),
            "runtime secret vars must be redacted from macro receipts"
        );

        // 6. RAM-only storage when zero_retention is enabled
        let tmp = std::env::temp_dir().join(format!("wmcp-w19-zr-macros-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (storage, path_opt) = save_macro_with_privacy_opts(&tmp, &param_macro, true).unwrap();
        assert_eq!(storage, "ram");
        assert!(path_opt.is_none());
        assert!(load_macro_any(&tmp, "param_macro").is_ok());
        clear_ram_macros();
    }


    #[test]
    fn test_w20_01_ram_macro_list_load_zeroize_and_semantic_teach_compile() {
        let tmp = std::env::temp_dir().join(format!("wmcp-w20-ram-macros-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        clear_ram_macros();

        let teach_steps = vec![
            crate::overlay_draw::TeachStep {
                x: 100,
                y: 200,
                w: 80,
                h: 32,
                label: "Export Report".into(),
                step_num: 1,
                total_steps: 2,
                target_ref: Some("ocr:Export Report".into()),
                anchor_pid: Some(42),
                anchor_window_id: Some(7),
                anchor_win_origin: Some((0, 0)),
                anchor_snapshot_gen: Some(1),
                anchor_ax_name: Some("Export Report".into()),
                anchor_state: "tracked".into(),
                expected_app: Some("Safari".into()),
                coach_hint: None,
            },
            crate::overlay_draw::TeachStep {
                x: 300,
                y: 400,
                w: 90,
                h: 32,
                label: "Delete Account".into(),
                step_num: 2,
                total_steps: 2,
                target_ref: None,
                anchor_pid: Some(42),
                anchor_window_id: Some(7),
                anchor_win_origin: Some((0, 0)),
                anchor_snapshot_gen: Some(1),
                anchor_ax_name: Some("Delete Account".into()),
                anchor_state: "tracked".into(),
                expected_app: Some("Safari".into()),
                coach_hint: None,
            },
        ];

        let compiled = compile_teach_steps_to_macro("w20_ram_teach", &teach_steps).unwrap();
        assert_eq!(compiled.steps.len(), 2);
        // Dead string "label" must NOT be in Click args; semantic fields live on MacroStep
        assert!(compiled.steps[0].args.get("label").is_none());
        assert_eq!(compiled.steps[0].args.get("loc"), Some(&json!([140, 216])));
        assert_eq!(compiled.steps[0].expected_app.as_deref(), Some("Safari"));
        assert_eq!(compiled.steps[0].target_ref.as_deref(), Some("ocr:Export Report"));
        // SafetyGate classification must still catch destructive target_ref
        assert!(classify_macro_step(&compiled.steps[1]).is_some());

        let (storage, path) = save_macro_with_privacy_opts(&tmp, &compiled, true).unwrap();
        assert_eq!(storage, "ram");
        assert!(path.is_none());
        assert!(list_macros_any(&tmp).contains(&"w20_ram_teach".to_string()));
        let loaded = load_macro_any(&tmp, "w20_ram_teach").unwrap();
        assert_eq!(loaded.steps[0].expected_app.as_deref(), Some("Safari"));

        // zeroize_json_value clears nested strings
        let mut sample = json!({"a": "secret_val", "arr": ["nested_secret"]});
        zeroize_json_value(&mut sample);
        assert_eq!(sample, json!({}));

        assert!(clear_ram_macros() >= 1);
        assert!(load_macro_any(&tmp, "w20_ram_teach").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }


    #[tokio::test]
    async fn test_w21_macro_runner_hardening() {
        // 1. Single-pass var substitution blocks nested {{b}} expansion
        let mut vars = serde_json::Map::new();
        vars.insert("a".into(), json!("{{b}}"));
        vars.insert("b".into(), json!("SECRET_TOKEN"));
        let res = substitute_macro_vars(&json!({ "text": "{{a}}" }), &vars);
        assert_eq!(res["text"], "{{b}}", "single-pass substitution must not expand nested vars");

        // 2. Post-substitution recursion guard rejects Batch(action="{{act}}") with act="run_macro"
        let rec_macro = CompiledMacro {
            name: "sneaky_rec".into(),
            version: MACRO_SCHEMA_VERSION,
            created_at_ms: 0,
            steps: vec![MacroStep {
                tool: "Batch".into(),
                args: json!({ "action": "{{act}}", "name": "other" }),
                expect_dirty_tiles: None,
                expect_text_contains: None,
                timeout_ms: None,
                on_drift: None,
                expected_app: None,
                target_ref: None,
            }],
        };
        let mut rvars = serde_json::Map::new();
        rvars.insert("act".into(), json!("run_macro"));
        let abort = AbortFlag::new();
        let gate = SafetyGate::new();
        let rec_err = run_macro_with_options(&rec_macro, &abort, &gate, Some(&rvars), None, |_| {}, |_| async {
            Ok(("should not run".into(), 1))
        })
        .await;
        assert!(rec_err.is_err(), "substituted Batch(action='run_macro') must be rejected");

        // 3. Atomic 0o600 save_macro overwrites existing 0o644 file with 0o600 perms in 0o700 dir
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tmp_cfg = std::env::temp_dir().join(format!("wmcp-w21-macro-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp_cfg);
            let mdir = macros_dir(&tmp_cfg);
            std::fs::create_dir_all(&mdir).unwrap();
            let existing = mdir.join("perm_test.json");
            std::fs::write(&existing, "{}").unwrap();
            std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).unwrap();
            let m = compile_macro("perm_test", &[json!({"tool": "Click", "args": {"loc": [1, 2]}})]).unwrap();
            let saved = save_macro(&tmp_cfg, &m).unwrap();
            let fmode = std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777;
            let dmode = std::fs::metadata(&mdir).unwrap().permissions().mode() & 0o777;
            assert_eq!(fmode, 0o600, "atomic save_macro must enforce 0o600 even on overwrite");
            assert_eq!(dmode, 0o700, "macros_dir must enforce 0o700");
            let _ = std::fs::remove_dir_all(&tmp_cfg);
        }

        // 4. AbortFlag cancels on_drift: wait_visual_change in < 200ms
        let ring = crate::vision_ring::VisionRing::new(4, 10);
        let drift_macro = CompiledMacro {
            name: "drift_abort".into(),
            version: MACRO_SCHEMA_VERSION,
            created_at_ms: 0,
            steps: vec![MacroStep {
                tool: "Click".into(),
                args: json!({ "loc": [10, 10] }),
                expect_dirty_tiles: Some(2),
                expect_text_contains: None,
                timeout_ms: Some(5_000),
                on_drift: Some("wait_visual_change".into()),
                expected_app: None,
                target_ref: None,
            }],
        };
        let abort2 = std::sync::Arc::new(AbortFlag::new());
        let abort_trigger = abort2.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            abort_trigger.trigger_abort(crate::interrupt::AbortReason::Manual);
        });
        let t0 = Instant::now();
        let res = run_macro_with_options(&drift_macro, &abort2, &gate, None, Some(&ring), |_| {}, |_| async {
            Ok(("clicked".into(), 0))
        })
        .await;
        assert!(res.is_err(), "abort during drift wait must return Err");
        assert!(t0.elapsed() < std::time::Duration::from_millis(400), "drift wait abort took too long: {:?}", t0.elapsed());
    }

    #[test]
    fn test_w22_01_load_macro_any_blocks_disk_under_zero_retention_and_zeroize_keys() {
        let tmp = std::env::temp_dir().join(format!("w22_macro_zr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let m = compile_macro(
            "disk_secret_macro",
            &[serde_json::json!({"tool": "Click", "args": {"loc": [10, 20]}})],
        )
        .unwrap();
        save_macro(&tmp, &m).unwrap();

        let prev_zr = crate::privacy::global().is_zero_retention();
        crate::privacy::global().set_zero_retention(true);
        let err = load_macro_any(&tmp, "disk_secret_macro").unwrap_err();
        assert!(err.contains("zero-retention mode active"), "unexpected err: {err}");
        crate::privacy::global().set_zero_retention(prev_zr);

        // Verify zeroize_json_value scrubs object keys and values
        let mut val = serde_json::json!({"secret_key": "secret_val", "nested": {"k2": "v2"}});
        zeroize_json_value(&mut val);
        assert_eq!(val, serde_json::json!({}));

        // Verify RAM overwrite & clear_ram_macros
        let m1 = compile_macro("ram_overwrite_test", &[serde_json::json!({"tool": "Click", "args": {"loc": [1, 2]}})]).unwrap();
        let m2 = compile_macro("ram_overwrite_test", &[serde_json::json!({"tool": "Click", "args": {"loc": [3, 4]}})]).unwrap();
        assert_eq!(save_macro_with_privacy_opts(&tmp, &m1, true).unwrap().0, "ram");
        assert_eq!(save_macro_with_privacy_opts(&tmp, &m2, true).unwrap().0, "ram");
        assert!(clear_ram_macros() >= 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }


    #[test]
    fn test_w23_unclosed_brace_scanner_and_nested_batch_recursion_guard() {
        // 1. Unclosed `{{` before valid `{{x}}` must still substitute `{{x}}`
        let mut vars = serde_json::Map::new();
        vars.insert("x".into(), json!("world"));
        assert_eq!(substitute_str_single_pass("{{ literal {{x}}", &vars), "{{ literal world");
        assert_eq!(substitute_str_single_pass("a {{ b {{ c {{x}} d", &vars), "a {{ b {{ c world d");

        // 2. compile_macro rejects nested Batch.steps containing run_macro
        let nested_lit = compile_macro(
            "nested_rec",
            &[json!({
                "tool": "Batch",
                "args": {
                    "steps": [
                        {"tool": "Batch", "args": {"action": "run_macro", "name": "self"}}
                    ]
                }
            })],
        );
        assert!(nested_lit.is_err(), "compile_macro must reject nested Batch.steps run_macro");
    }

    #[tokio::test]
    async fn test_w23_post_substitution_nested_batch_recursion_rejected() {
        let m = compile_macro(
            "nested_sub",
            &[json!({
                "tool": "Batch",
                "args": {
                    "steps": [
                        {"tool": "Batch", "args": {"action": "{{act}}", "name": "self"}}
                    ]
                }
            })],
        )
        .unwrap();
        let mut vars = serde_json::Map::new();
        vars.insert("act".into(), json!("run_macro"));
        let abort = crate::interrupt::AbortFlag::new();
        let gate = crate::safety_gate::SafetyGate::new();
        let err = run_macro_with_options(&m, &abort, &gate, Some(&vars), None, |_| {}, |_| async {
            Ok(("ok".into(), 0))
        })
        .await;
        assert!(err.is_err(), "post-substitution nested Batch.steps run_macro must be rejected");
    }

}
