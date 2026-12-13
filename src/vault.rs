//! Local private profile vault + template substitution + log redaction.
//! Designed for autonomous private workflows (job applications, personal admin):
//! - Stores named profiles in `<cfg.dir>/profiles/<name>.json` with owner-only `0600` permissions on Unix.
//! - Keeps parsed profiles hot in an in-memory `Arc<RwLock<...>>` cache (`HotJsonCache`), reloaded only
//!   when `(mtime, len)` changes, and updated via atomic write-and-swap without blocking concurrent readers.
//! - Expands `{{profile.<field>}}` inside `Batch` step args in a single pass with zero disk reads so
//!   PII/resume paths live locally on disk and never have to be repeated in prompts or echoed in `/ui` history.
//! - Redacts sensitive fields (`password`, `secret`, `token`, `ssn`, `api_key`, `phone`, `email`, `address`,
//!   and `profile_set` payloads) before recording to `AgentControl` history / SSE `/ui/events`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use crate::durable::HotJsonCache;

static SENSITIVE_VALUES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn profile_cache() -> &'static HotJsonCache<BTreeMap<String, String>> {
    static CACHE: OnceLock<HotJsonCache<BTreeMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(HotJsonCache::new)
}

pub(crate) fn empty_profile_arc() -> Arc<BTreeMap<String, String>> {
    static EMPTY: OnceLock<Arc<BTreeMap<String, String>>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(BTreeMap::new())))
}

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

fn json_obj_to_profile(obj: &serde_json::Map<String, Value>) -> BTreeMap<String, String> {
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
    out
}

fn parse_profile_str(s: &str) -> Option<BTreeMap<String, String>> {
    let v: Value = serde_json::from_str(s).ok()?;
    let obj = v.as_object()?;
    Some(json_obj_to_profile(obj))
}

pub fn save_profile(cfg_dir: &Path, name: &str, data: &Value) -> Result<String, String> {
    let obj = data
        .as_object()
        .ok_or("profile_set requires 'value' to be a JSON object of field -> string/value")?;
    let p = profile_path(cfg_dir, name);
    let field_count = obj.len();
    let map = json_obj_to_profile(obj);
    let s = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    profile_cache().write_and_swap(&p, map, |path, _| write_private_file(path, &s))?;
    Ok(format!(
        "Saved private profile '{}' ({} fields, owner-only file permissions, values redacted from logs).",
        sanitize_name(name),
        field_count
    ))
}

pub(crate) fn load_profile_arc(cfg_dir: &Path, name: &str) -> Option<Arc<BTreeMap<String, String>>> {
    profile_cache().get_or_load(&profile_path(cfg_dir, name), parse_profile_str)
}

pub fn load_profile(cfg_dir: &Path, name: &str) -> Option<BTreeMap<String, String>> {
    load_profile_arc(cfg_dir, name).map(|a| (*a).clone())
}

pub fn describe_profile(cfg_dir: &Path, name: &str) -> Result<String, String> {
    let Some(map) = load_profile_arc(cfg_dir, name) else {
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
    let p = profile_path(cfg_dir, name);
    let clean = sanitize_name(name);
    profile_cache().delete_and_evict(&p, |path| {
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| format!("delete {}: {e}", path.display()))?;
            Ok(format!("Deleted private profile '{clean}'."))
        } else {
            Ok(format!("No private profile '{clean}' to delete."))
        }
    })
}

fn expand_profile_str(s: &str, profile: &BTreeMap<String, String>) -> String {
    const PREFIX: &str = "{{profile.";
    let Some(first) = s.find(PREFIX) else {
        return s.to_string();
    };
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    let mut pos = first;
    loop {
        out.push_str(&s[cursor..pos]);
        let key_start = pos + PREFIX.len();
        if let Some(rel_end) = s[key_start..].find("}}") {
            let key_end = key_start + rel_end;
            let key = &s[key_start..key_end];
            if let Some(val) = profile.get(key) {
                out.push_str(val);
            } else {
                out.push_str(&s[pos..key_end + 2]);
            }
            cursor = key_end + 2;
        } else {
            out.push_str(&s[pos..]);
            return out;
        }
        match s[cursor..].find(PREFIX) {
            Some(rel_next) => pos = cursor + rel_next,
            None => {
                out.push_str(&s[cursor..]);
                return out;
            }
        }
    }
}

/// Recursively expands `{{profile.<key>}}` inside any JSON string values in `v` in a single pass.
pub fn expand_templates(v: &Value, profile: &BTreeMap<String, String>) -> Value {
    if profile.is_empty() {
        return v.clone();
    }
    match v {
        Value::String(s) => Value::String(expand_profile_str(s, profile)),
        Value::Array(arr) => Value::Array(arr.iter().map(|x| expand_templates(x, profile)).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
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

#[cfg(test)]
mod vault_cache_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_profile_cache_hit_write_invalidation_and_fast_expand() {
        let td = std::env::temp_dir().join(format!("wmcp_vault_cache_{}", crate::util::rand_token(8)));
        std::fs::create_dir_all(&td).unwrap();

        // Save populates hot cache via atomic write-and-swap
        save_profile(
            &td,
            "default",
            &json!({"first": "Ana", "city": "Kingsland", "role": "IT Specialist"}),
        )
        .unwrap();

        let ppath = profile_path(&td, "default");
        let reads_before = profile_cache().disk_read_count_for(&ppath);
        let p1 = load_profile_arc(&td, "default").unwrap();
        let p2 = load_profile_arc(&td, "default").unwrap();
        assert!(Arc::ptr_eq(&p1, &p2));
        assert_eq!(profile_cache().disk_read_count_for(&ppath), reads_before);
        assert_eq!(p1.get("first").map(String::as_str), Some("Ana"));

        // Single-pass template expansion
        let expanded = expand_templates(
            &json!({
                "greeting": "Hi {{profile.first}} from {{profile.city}} ({{profile.unknown}})",
                "unclosed": "keep {{profile.first",
                "nested": ["{{profile.role}}", 42]
            }),
            &p1,
        );
        assert_eq!(
            expanded["greeting"],
            json!("Hi Ana from Kingsland ({{profile.unknown}})")
        );
        assert_eq!(expanded["unclosed"], json!("keep {{profile.first"));
        assert_eq!(expanded["nested"][0], json!("IT Specialist"));
        assert_eq!(expanded["nested"][1], json!(42));

        // Write invalidation via save_profile (atomic write-and-swap, zero extra disk read on next load)
        save_profile(&td, "default", &json!({"first": "Anastasia", "city": "Kingsland"})).unwrap();
        let p3 = load_profile_arc(&td, "default").unwrap();
        assert_eq!(p3.get("first").map(String::as_str), Some("Anastasia"));
        assert_eq!(profile_cache().disk_read_count_for(&ppath), reads_before);

        // External disk edit triggers mtime/len reload
        let path = profile_path(&td, "default");
        std::fs::write(&path, r#"{"first":"ExternalEdit","city":"Savannah","extra":"yes"}"#).unwrap();
        let p4 = load_profile_arc(&td, "default").unwrap();
        assert_eq!(p4.get("first").map(String::as_str), Some("ExternalEdit"));
        assert_eq!(p4.get("extra").map(String::as_str), Some("yes"));
        assert_eq!(profile_cache().disk_read_count_for(&ppath), reads_before + 1);

        // Delete evicts cache
        delete_profile(&td, "default").unwrap();
        assert!(load_profile_arc(&td, "default").is_none());

        let _ = std::fs::remove_dir_all(&td);
    }
}
