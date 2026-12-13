//! Local private profile vault + template substitution + log redaction.
//! Designed for autonomous private workflows (job applications, personal admin):
//! - Stores named profiles in `<cfg.dir>/profiles/<name>.json` with owner-only `0600` permissions on Unix.
//! - Expands `{{profile.<field>}}` inside `Batch` step args right before execution so PII/resume paths
//!   live locally on disk and never have to be repeated in prompts or echoed in `/ui` history.
//! - Redacts sensitive fields (`password`, `secret`, `token`, `ssn`, `api_key`, `phone`, `email`, `address`,
//!   and `profile_set` payloads) before recording to `AgentControl` history / SSE `/ui/events`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

static VAULT_LOCK: Mutex<()> = Mutex::new(());
static SENSITIVE_VALUES: std::sync::OnceLock<Mutex<Vec<String>>> = std::sync::OnceLock::new();

fn register_sensitive(key: &str, val: &str) {
    if is_sensitive_key(key) && val.len() >= 4 {
        let store = SENSITIVE_VALUES.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut g) = store.lock() {
            if !g.iter().any(|x| x == val) && g.len() < 256 {
                g.push(val.to_string());
            }
        }
    }
}

fn sanitize_name(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if out.is_empty() {
        "default".into()
    } else {
        out
    }
}

pub fn profiles_dir(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join("profiles")
}

fn profile_path(cfg_dir: &Path, name: &str) -> PathBuf {
    profiles_dir(cfg_dir).join(format!("{}.json", sanitize_name(name)))
}

/// Windows: drop inherited ACEs and grant only the current user (the equivalent of 0600/0700).
#[cfg(windows)]
fn restrict_to_current_user(path: &Path) {
    if let Ok(user) = std::env::var("USERNAME") {
        // directories pass (OI)(CI) so new files inherit it; on a plain file that flag would leave an empty ACL
        let grant = if path.is_dir() { format!("{user}:(OI)(CI)F") } else { format!("{user}:F") };
        let _ = std::process::Command::new("icacls")
            .arg(path)
            .args(["/inheritance:r", "/grant:r"])
            .arg(grant)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn write_private_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        #[cfg(windows)]
        restrict_to_current_user(parent);
    }
    let tmp = path.with_extension(format!("tmp.{}", crate::util::rand_token(6)));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(content.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, content).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(windows)]
    restrict_to_current_user(&tmp);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {}: {e}", path.display())
    })
}

pub fn save_profile(cfg_dir: &Path, name: &str, data: &Value) -> Result<String, String> {
    let _g = VAULT_LOCK.lock().ok();
    let obj = data
        .as_object()
        .ok_or("profile_set requires 'value' to be a JSON object of field -> string/value")?;
    let p = profile_path(cfg_dir, name);
    for (k, v) in obj {
        if let Some(sv) = v.as_str() {
            register_sensitive(k, sv);
        }
    }
    let s = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    write_private_file(&p, &s)?;
    Ok(format!(
        "Saved private profile '{}' ({} fields, owner-only file permissions, values redacted from logs).",
        sanitize_name(name),
        obj.len()
    ))
}

pub fn load_profile(cfg_dir: &Path, name: &str) -> Option<BTreeMap<String, String>> {
    let _g = VAULT_LOCK.lock().ok();
    let s = std::fs::read_to_string(profile_path(cfg_dir, name)).ok()?;
    let v: Value = serde_json::from_str(&s).ok()?;
    let obj = v.as_object()?;
    let mut out = BTreeMap::new();
    for (k, val) in obj {
        let str_val = match val {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        register_sensitive(k, &str_val);
        out.insert(k.clone(), str_val);
    }
    Some(out)
}

pub fn describe_profile(cfg_dir: &Path, name: &str) -> Result<String, String> {
    let Some(map) = load_profile(cfg_dir, name) else {
        return Ok(format!("No private profile found for '{}'.", sanitize_name(name)));
    };
    let keys: Vec<String> = map
        .iter()
        .map(|(k, v)| {
            let masked = if is_sensitive_key(k) {
                format!("[REDACTED {} chars]", v.len())
            } else {
                crate::util::truncate_chars(v, 48)
            };
            format!("- {k}: {masked}")
        })
        .collect();
    Ok(format!(
        "Private profile '{}' ({} fields, sensitive values masked):\n{}",
        sanitize_name(name),
        map.len(),
        keys.join("\n")
    ))
}

pub fn list_profiles(cfg_dir: &Path) -> String {
    let _g = VAULT_LOCK.lock().ok();
    let dir = profiles_dir(cfg_dir);
    let mut names = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let n = ent.file_name().to_string_lossy().to_string();
            if let Some(stem) = n.strip_suffix(".json") {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    if names.is_empty() {
        format!("No private profiles stored yet (dir={}).", dir.display())
    } else {
        format!("Private profiles ({}): {}", names.len(), names.join(", "))
    }
}

pub fn delete_profile(cfg_dir: &Path, name: &str) -> Result<String, String> {
    let _g = VAULT_LOCK.lock().ok();
    let p = profile_path(cfg_dir, name);
    if p.exists() {
        std::fs::remove_file(&p).map_err(|e| format!("delete {}: {e}", p.display()))?;
        Ok(format!("Deleted private profile '{}'.", sanitize_name(name)))
    } else {
        Ok(format!("No private profile '{}' to delete.", sanitize_name(name)))
    }
}

/// Recursively expands `{{profile.<key>}}` inside any JSON string values in `v`.
pub fn expand_templates(v: &Value, profile: &BTreeMap<String, String>) -> Value {
    if profile.is_empty() {
        return v.clone();
    }
    match v {
        Value::String(s) => {
            if !s.contains("{{profile.") {
                return Value::String(s.clone());
            }
            let mut out = s.clone();
            for (k, val) in profile {
                let needle = format!("{{{{profile.{k}}}}}");
                if out.contains(&needle) {
                    out = out.replace(&needle, val);
                }
            }
            Value::String(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(|x| expand_templates(x, profile)).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                out.insert(k.clone(), expand_templates(val, profile));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn is_sensitive_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.contains("pass")
        || l.contains("secret")
        || l.contains("token")
        || l.contains("ssn")
        || l.contains("api_key")
        || l.contains("phone")
        || l.contains("email")
        || l.contains("address")
        || l.contains("dob")
        || l.contains("salary")
}

/// Redacts sensitive values before recording tool args/results into `/ui` history and SSE streams.
pub fn redact_for_log(_tool: &str, text: &str) -> String {
    if text.contains("profile_set") {
        return "[REDACTED private profile_set payload]".into();
    }
    // Redact JSON key-value pairs for sensitive keys in serialized args/results
    let mut out = text.to_string();
    if let Some(store) = SENSITIVE_VALUES.get() {
        if let Ok(g) = store.lock() {
            for sv in g.iter() {
                if out.contains(sv.as_str()) {
                    out = out.replace(sv.as_str(), "[REDACTED]");
                }
            }
        }
    }
    for key in [
        "password",
        "secret",
        "token",
        "ssn",
        "api_key",
        "phone",
        "email",
        "address",
        "salary",
    ] {
        // Simple case-insensitive scan for `"key":"value"` patterns
        let lower = out.to_ascii_lowercase();
        let needle = format!("\"{key}\"");
        if lower.contains(&needle) {
            let mut rebuilt = String::with_capacity(out.len());
            let bytes = out.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if lower.as_bytes()[i..].starts_with(needle.as_bytes()) {
                    let key_end = i + needle.len();
                    rebuilt.push_str(&out[i..key_end]);
                    i = key_end;
                    // Skip optional whitespace and colon
                    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b':') {
                        rebuilt.push(bytes[i] as char);
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b'"' {
                        i += 1;
                        while i < bytes.len() {
                            let ch = out[i..].chars().next().unwrap_or('\0');
                            i += ch.len_utf8();
                            if ch == '\\' && i < bytes.len() {
                                if let Some(esc) = out[i..].chars().next() {
                                    i += esc.len_utf8();
                                }
                                continue;
                            }
                            if ch == '"' {
                                break;
                            }
                        }
                        rebuilt.push_str("\"[REDACTED]\"");
                    }
                } else {
                    let ch = out[i..].chars().next().unwrap();
                    rebuilt.push(ch);
                    i += ch.len_utf8();
                }
            }
            out = rebuilt;
        }
    }
    out
}
