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

fn looks_like_secret_value(val: &str) -> bool {
    let v = val.trim();
    let low = v.to_ascii_lowercase();
    low.starts_with("bearer ")
        || low.starts_with("sk-")
        || low.starts_with("ghp_")
        || low.starts_with("gho_")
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
        steps.push(MacroStep {
            tool,
            args,
            expect_dirty_tiles,
            expect_text_contains,
            timeout_ms,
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

/// `[W18-01]` / `[W18-03]` Clears all RAM-only macros (called by `PrivacyGuard::wipe_all_memory`
/// and `set_zero_retention(true)` / `toggle_zero_retention()`).
pub fn clear_ram_macros() -> usize {
    let mut g = ram_macros().lock().unwrap_or_else(|e| e.into_inner());
    let n = g.len();
    g.clear();
    n
}

/// `[W18-03]` Converts a recorded/saved `TeachStep` sequence from `TeachRecorder` into a
/// deterministic local `CompiledMacro` with `Click` steps + `ActionDeltaReceipt` post-condition checks.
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
        if let Some(ref tref) = st.target_ref {
            args_map.insert("target_ref".into(), Value::String(tref.clone()));
        }
        if let Some(ref ax) = st.anchor_ax_name {
            args_map.insert("label".into(), Value::String(ax.clone()));
        } else if !st.label.trim().is_empty() {
            args_map.insert("label".into(), Value::String(st.label.clone()));
        }
        if let Some(ref app) = st.expected_app {
            args_map.insert("expected_app".into(), Value::String(app.clone()));
        }
        let redacted_args = redact_value(&Value::Object(args_map));
        steps.push(MacroStep {
            tool: "Click".into(),
            args: redacted_args,
            expect_dirty_tiles: Some(1),
            expect_text_contains: None,
            timeout_ms: Some(2500),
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
    let safe_name = sanitize_macro_name(&macro_def.name)?;
    let mut sanitized = macro_def.clone();
    sanitized.name = safe_name.clone();
    for st in &mut sanitized.steps {
        st.args = redact_value(&st.args);
    }
    let force_ram = crate::privacy::global().is_zero_retention()
        || crate::privacy::global().check_frontmost_sensitive().is_some();
    if force_ram {
        let mut g = ram_macros().lock().unwrap_or_else(|e| e.into_inner());
        g.insert(safe_name, sanitized);
        return Ok(("ram", None));
    }
    let path = save_macro(cfg_dir, &sanitized)?;
    Ok(("disk", Some(path)))
}

/// `[W18-03]` Loads a compiled macro from RAM store first, then `<cfg_dir>/macros/<name>.json`.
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
    load_macro(cfg_dir, &safe_name)
}

/// Saves a compiled macro to `<cfg_dir>/macros/<name>.json` with 0600 permissions on Unix.
pub fn save_macro(cfg_dir: &Path, macro_def: &CompiledMacro) -> Result<PathBuf, String> {
    let safe_name = sanitize_macro_name(&macro_def.name)?;
    let dir = macros_dir(cfg_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create macros dir: {e}"))?;
    let mut sanitized = macro_def.clone();
    sanitized.name = safe_name.clone();
    for st in &mut sanitized.steps {
        st.args = redact_value(&st.args);
    }
    let path = dir.join(format!("{safe_name}.json"));
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("Failed to serialize macro: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("Failed to write macro '{}': {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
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
            let sc = step.args.get("shortcut").and_then(|v| v.as_str()).unwrap_or("");
            let app = step.args.get("app").and_then(|v| v.as_str()).unwrap_or("");
            crate::safety_gate::classify_shortcut_action(sc, app)
                .map(|r| (r, sc.chars().take(56).collect()))
        }
        "click" => {
            let lbl = step
                .args
                .get("label")
                .or_else(|| step.args.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            crate::safety_gate::classify_ui_action(lbl)
                .map(|r| (r, lbl.chars().take(56).collect()))
        }
        _ => None,
    }
}

/// Deterministically replays a `CompiledMacro` with `AbortFlag`, `SafetyGate`, and post-condition verification.
pub async fn run_macro_with_executor<F, Fut>(
    macro_def: &CompiledMacro,
    abort: &AbortFlag,
    gate: &SafetyGate,
    mut exec: F,
) -> Result<MacroRunReport, String>
where
    F: FnMut(&MacroStep) -> Fut,
    Fut: std::future::Future<Output = Result<(String, u32), String>>,
{
    let total_t0 = Instant::now();
    let mut results = Vec::with_capacity(macro_def.steps.len());

    for (idx, step) in macro_def.steps.iter().enumerate() {
        if abort.is_aborted() {
            return Err(format!(
                "Macro '{}' aborted before step #{} ({})",
                macro_def.name, idx, step.tool
            ));
        }
        if let Some((reason, preview)) = classify_macro_step(step) {
            let action_kind = format!("Macro.{}.{}", macro_def.name, step.tool);
            gate.check_async(&action_kind, &preview, reason, abort, |_| {})
                .await?;
        }
        let step_t0 = Instant::now();
        let (out, dirty_tiles) = exec(step)
            .await
            .map_err(|e| format!("Macro '{}' failed at step #{} ({}): {e}", macro_def.name, idx, step.tool))?;

        if let Some(min_dirty) = step.expect_dirty_tiles {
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
        results.push(MacroStepResult {
            index: idx,
            tool: step.tool.clone(),
            elapsed_ms: step_t0.elapsed().as_millis() as u64,
            output: out,
        });
    }

    Ok(MacroRunReport {
        name: macro_def.name.clone(),
        steps_executed: results.len(),
        total_ms: total_t0.elapsed().as_millis() as u64,
        results,
    })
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
            },
        ];
        let compiled = compile_teach_steps_to_macro("Demo Flow", &steps).expect("compile");
        assert_eq!(compiled.name, "demo_flow");
        assert_eq!(compiled.steps.len(), 2);
        assert_eq!(compiled.steps[0].tool, "Click");
        assert_eq!(compiled.steps[0].expect_dirty_tiles, Some(1));
        assert_eq!(compiled.steps[0].args["expected_app"], "Safari");
        assert_eq!(compiled.steps[1].args["target_ref"], "ocr:Confirm");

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
