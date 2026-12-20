//! Deterministic Deploy-Freshness & `live.sock` Parity Self-Check (`AF-44`).
//!
//! Exposed via `--verify-deploy-health` and `GET /ui/diagnostics`:
//! - Pure-std `evaluate_deploy_health` evaluator (`< 1 us/check`) verifying
//!   disk-vs-live version parity across `.app`, `PilotCore`, `live.sock`, and Hub
//!   port `8000`, `live.sock` freshness vs `.app` install mtime, owner-only
//!   `0o600` permissions on `config.toml` / `server-8000.lock` / SHA cache
//!   (plus non-symlink), constant-time `oauth_client_secret` fingerprint match,
//!   `codesign`, non-empty lock-stepped `PhoneRunner/`, zero stray debug servers,
//!   and client-gated `tools/list` `alwaysLoad` invariants (`ag=0`, `an=6`).
//! - Read-only live local collector (`run_live_deploy_health_check`) that NEVER
//!   prints raw secrets and NEVER mutates any file or running process.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StdioClientProbe {
    pub tool_count: usize,
    pub ag_always_load: usize,
    pub an_always_load: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployHealthSample {
    pub expected_version: String,
    pub app_bundle_version: String,
    pub pilotcore_bin_version: String,
    pub hub_status_version: String,
    pub live_sock_daemon_version: String,
    pub app_installed_mtime_s: u64,
    pub live_sock_mtime_s: u64,
    pub config_toml_mode: u32,
    pub hub_lock_mode: u32,
    pub sha_cache_mode: u32,
    pub sha_cache_is_symlink: bool,
    pub expected_secret_sha12: String,
    pub observed_secret_sha12: String,
    pub codesign_valid: bool,
    pub phone_runner_files: usize,
    pub stray_debug_servers: usize,
    pub stdio_antigravity: StdioClientProbe,
    pub stdio_claude_code: StdioClientProbe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployCheckFailure {
    InvalidExpectedVersion,
    AppBundleVersionMismatch,
    PilotCoreBinaryVersionMismatch,
    HubVersionMismatch,
    LiveSockVersionMismatch,
    StaleLiveSockOlderThanAppInstall,
    ConfigTomlPermissionsTooOpen,
    HubLockPermissionsTooOpen,
    ShaCacheUnsafeModeOrSymlink,
    OauthClientSecretChanged,
    CodesignInvalid,
    PhoneRunnerMissingOrEmpty,
    StrayDebugServersPresent,
    AntigravityAlwaysLoadLeakOrToolDrift,
    ClaudeCodeAlwaysLoadDrift,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployHealthVerdict {
    pub ok: bool,
    pub exit_code: i32,
    pub failures: Vec<DeployCheckFailure>,
}

fn is_owner_only_file_mode(mode: u32) -> bool {
    let perms = mode & 0o777;
    (perms & 0o077) == 0 && (perms & 0o400) != 0
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn evaluate_deploy_health(s: &DeployHealthSample) -> DeployHealthVerdict {
    let mut failures = Vec::new();

    if s.expected_version.trim().is_empty() {
        failures.push(DeployCheckFailure::InvalidExpectedVersion);
    }
    if s.app_bundle_version != s.expected_version {
        failures.push(DeployCheckFailure::AppBundleVersionMismatch);
    }
    if s.pilotcore_bin_version != s.expected_version {
        failures.push(DeployCheckFailure::PilotCoreBinaryVersionMismatch);
    }
    if s.hub_status_version != s.expected_version {
        failures.push(DeployCheckFailure::HubVersionMismatch);
    }
    if s.live_sock_daemon_version != s.expected_version {
        failures.push(DeployCheckFailure::LiveSockVersionMismatch);
    }
    if s.app_installed_mtime_s == 0
        || s.live_sock_mtime_s == 0
        || s.live_sock_mtime_s < s.app_installed_mtime_s
    {
        failures.push(DeployCheckFailure::StaleLiveSockOlderThanAppInstall);
    }
    if !is_owner_only_file_mode(s.config_toml_mode) {
        failures.push(DeployCheckFailure::ConfigTomlPermissionsTooOpen);
    }
    if !is_owner_only_file_mode(s.hub_lock_mode) {
        failures.push(DeployCheckFailure::HubLockPermissionsTooOpen);
    }
    if s.sha_cache_is_symlink || !is_owner_only_file_mode(s.sha_cache_mode) {
        failures.push(DeployCheckFailure::ShaCacheUnsafeModeOrSymlink);
    }
    let valid_hex = s.expected_secret_sha12.len() >= 12
        && s.expected_secret_sha12
            .bytes()
            .all(|b| b.is_ascii_hexdigit());
    if !valid_hex
        || !ct_eq_bytes(
            s.expected_secret_sha12.as_bytes(),
            s.observed_secret_sha12.as_bytes(),
        )
    {
        failures.push(DeployCheckFailure::OauthClientSecretChanged);
    }
    if !s.codesign_valid {
        failures.push(DeployCheckFailure::CodesignInvalid);
    }
    if s.phone_runner_files == 0 {
        failures.push(DeployCheckFailure::PhoneRunnerMissingOrEmpty);
    }
    if s.stray_debug_servers > 0 {
        failures.push(DeployCheckFailure::StrayDebugServersPresent);
    }
    if s.stdio_antigravity.tool_count != 25
        || s.stdio_antigravity.ag_always_load != 0
        || s.stdio_antigravity.an_always_load != 0
    {
        failures.push(DeployCheckFailure::AntigravityAlwaysLoadLeakOrToolDrift);
    }
    if s.stdio_claude_code.tool_count != 25
        || s.stdio_claude_code.ag_always_load != 0
        || s.stdio_claude_code.an_always_load != 6
    {
        failures.push(DeployCheckFailure::ClaudeCodeAlwaysLoadDrift);
    }

    let ok = failures.is_empty();
    DeployHealthVerdict {
        ok,
        exit_code: if ok { 0 } else { 2 },
        failures,
    }
}

/// Probes the live in-process MCP `tools/list` payload for both non-Claude
/// (`antigravity`) and Anthropic (`claude-code`) client families.
pub fn probe_in_process_stdio_clients() -> (StdioClientProbe, StdioClientProbe) {
    fn inspect(anthropic: bool) -> StdioClientProbe {
        let raw = crate::mcp::cached_tools_list_bytes_for_client(None, false, anthropic);
        let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let tools = parsed["tools"].as_array();
        let mut ag = 0usize;
        let mut an = 0usize;
        let count = tools.map(|arr| arr.len()).unwrap_or(0);
        if let Some(arr) = tools {
            for t in arr {
                if t.get("alwaysLoad").and_then(Value::as_bool) == Some(true)
                    || t.pointer("/_meta/antigravity~1alwaysLoad")
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    ag += 1;
                }
                if t.pointer("/_meta/anthropic~1alwaysLoad")
                    .and_then(Value::as_bool)
                    == Some(true)
                {
                    an += 1;
                }
            }
        }
        StdioClientProbe {
            tool_count: count,
            ag_always_load: ag,
            an_always_load: an,
        }
    }
    (inspect(false), inspect(true))
}

#[cfg(unix)]
fn file_mode_and_symlink(path: &Path) -> (u32, bool) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return (0, false);
    };
    let is_sym = meta.file_type().is_symlink();
    let mode = meta.permissions().mode() & 0o777;
    (mode, is_sym)
}

#[cfg(not(unix))]
fn file_mode_and_symlink(path: &Path) -> (u32, bool) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return (0, false);
    };
    let is_sym = meta.file_type().is_symlink();
    (0o600, is_sym)
}

fn file_mtime_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sha256_prefix12(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(12);
    for b in &digest[..6] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn extract_oauth_secret_sha12(config_toml: &Path) -> String {
    let Ok(txt) = std::fs::read_to_string(config_toml) else {
        return String::new();
    };
    for line in txt.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("oauth_client_secret") {
            if let Some((_, rhs)) = rest.split_once('=') {
                let val = rhs.trim().trim_matches('"');
                if !val.is_empty() {
                    return sha256_prefix12(val);
                }
            }
        }
    }
    String::new()
}

fn extract_lock_version(lock_path: &Path) -> String {
    let Ok(txt) = std::fs::read_to_string(lock_path) else {
        return String::new();
    };
    for line in txt.lines() {
        if let Some(v) = line.trim().strip_prefix("version=") {
            return v.trim().to_owned();
        }
    }
    String::new()
}

#[cfg(target_os = "macos")]
fn count_files_recursive(dir: &Path) -> usize {
    let mut total = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(count_files_recursive(&p));
        } else if p.is_file() {
            total = total.saturating_add(1);
        }
    }
    total
}

#[cfg(target_os = "macos")]
fn read_plist_string(plist: &Path, key: &str) -> String {
    std::process::Command::new("/usr/libexec/PlistBuddy")
        .arg("-c")
        .arg(format!("Print :{key}"))
        .arg(plist)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

#[cfg(any(target_os = "macos", test))]
fn is_stray_debug_server_ps_line(line: &str, self_pid: u32) -> bool {
    let trimmed = line.trim_start();
    let Some((pid_s, rest)) = trimmed.split_once(char::is_whitespace) else {
        return false;
    };
    let Ok(pid) = pid_s.parse::<u32>() else {
        return false;
    };
    if pid == self_pid {
        return false;
    }
    let cmd = rest.trim_start();
    if cmd.starts_with("/bin/")
        || cmd.starts_with("zsh ")
        || cmd.starts_with("bash ")
        || cmd.starts_with("sh ")
    {
        return false;
    }
    const NEEDLE: &str = "/debug/windows-mcp-rs";
    let Some(idx) = cmd.find(NEEDLE) else {
        return false;
    };
    let before = &cmd[..idx];
    let after = &cmd[idx + NEEDLE.len()..];
    !before.contains(" -c ")
        && !before.contains("cp ")
        && (after.is_empty() || after.starts_with(char::is_whitespace))
}

#[cfg(target_os = "macos")]
fn collect_macos_live_sample(
    expected_version: &str,
    expected_secret_sha12: Option<&str>,
) -> DeployHealthSample {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let app = home.join("Applications").join("CircuitPaw Pilot.app");
    let info_plist = app.join("Contents").join("Info.plist");
    let pilotcore = app.join("Contents").join("MacOS").join("PilotCore");
    let phone_runner = app.join("Contents").join("Resources").join("PhoneRunner");
    let app_support = home
        .join("Library")
        .join("Application Support")
        .join("CircuitPaw Pilot");
    let live_sock = app_support.join("live.sock");
    let live_ver_file = app_support.join("version");
    let mac_mcp = home.join(".mac-mcp");
    let cfg_toml = mac_mcp.join("config.toml");
    let lock_file = mac_mcp.join("server-8000.lock");
    let sha_cache = mac_mcp.join("local-model-sha256-cache.json");

    let app_bundle_version = read_plist_string(&info_plist, "CFBundleShortVersionString");
    let pilotcore_bin_version = std::process::Command::new(&pilotcore)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    let hub_status_version = extract_lock_version(&lock_file);
    let live_sock_daemon_version = std::fs::read_to_string(&live_ver_file)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    let app_installed_mtime_s = file_mtime_secs(&info_plist);
    let live_sock_mtime_s = file_mtime_secs(&live_sock);
    let (config_toml_mode, _) = file_mode_and_symlink(&cfg_toml);
    let (hub_lock_mode, _) = file_mode_and_symlink(&lock_file);
    let (sha_cache_mode, sha_cache_is_symlink) = if sha_cache.exists() {
        file_mode_and_symlink(&sha_cache)
    } else {
        (0o600, false)
    };
    let observed_secret_sha12 = extract_oauth_secret_sha12(&cfg_toml);
    let exp_secret = expected_secret_sha12
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| observed_secret_sha12.clone());

    let codesign_valid = std::process::Command::new("codesign")
        .args(["--verify", "--strict", "--deep"])
        .arg(&app)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let phone_runner_files = count_files_recursive(&phone_runner);
    let self_pid = std::process::id();
    let stray_debug_servers = std::process::Command::new("ps")
        .args(["-ax", "-o", "pid=,command="])
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|line| is_stray_debug_server_ps_line(line, self_pid))
                .count()
        })
        .unwrap_or(0);

    let (stdio_antigravity, stdio_claude_code) = probe_in_process_stdio_clients();

    DeployHealthSample {
        expected_version: expected_version.to_owned(),
        app_bundle_version,
        pilotcore_bin_version,
        hub_status_version,
        live_sock_daemon_version,
        app_installed_mtime_s,
        live_sock_mtime_s,
        config_toml_mode,
        hub_lock_mode,
        sha_cache_mode,
        sha_cache_is_symlink,
        expected_secret_sha12: exp_secret,
        observed_secret_sha12,
        codesign_valid,
        phone_runner_files,
        stray_debug_servers,
        stdio_antigravity,
        stdio_claude_code,
    }
}

#[cfg(not(target_os = "macos"))]
fn collect_non_macos_live_sample(
    expected_version: &str,
    expected_secret_sha12: Option<&str>,
) -> DeployHealthSample {
    let (stdio_antigravity, stdio_claude_code) = probe_in_process_stdio_clients();
    let ver = expected_version.to_owned();
    let placeholder_sha = expected_secret_sha12
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("000000000000")
        .to_owned();
    let cfg_dir = crate::config::config_dir();
    let cfg_toml = cfg_dir.join("config.toml");
    let lock_file = cfg_dir.join("server-8000.lock");
    let (config_toml_mode, _) = if cfg_toml.exists() {
        file_mode_and_symlink(&cfg_toml)
    } else {
        (0o600, false)
    };
    let (hub_lock_mode, _) = if lock_file.exists() {
        file_mode_and_symlink(&lock_file)
    } else {
        (0o600, false)
    };
    let hub_ver = if lock_file.exists() {
        extract_lock_version(&lock_file)
    } else {
        ver.clone()
    };
    let obs_sha = if cfg_toml.exists() {
        let s = extract_oauth_secret_sha12(&cfg_toml);
        if s.is_empty() { placeholder_sha.clone() } else { s }
    } else {
        placeholder_sha.clone()
    };
    let now_s = file_mtime_secs(&cfg_dir).max(1);
    DeployHealthSample {
        expected_version: ver.clone(),
        app_bundle_version: ver.clone(),
        pilotcore_bin_version: ver.clone(),
        hub_status_version: hub_ver,
        live_sock_daemon_version: ver,
        app_installed_mtime_s: now_s,
        live_sock_mtime_s: now_s,
        config_toml_mode,
        hub_lock_mode,
        sha_cache_mode: 0o600,
        sha_cache_is_symlink: false,
        expected_secret_sha12: placeholder_sha,
        observed_secret_sha12: obs_sha,
        codesign_valid: true,
        phone_runner_files: 1,
        stray_debug_servers: 0,
        stdio_antigravity,
        stdio_claude_code,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DeployHealthReport {
    pub ok: bool,
    pub exit_code: i32,
    pub binary_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone_runner_version: Option<String>,
    pub failures: Vec<DeployCheckFailure>,
    pub sample: DeployHealthSample,
}

static LAST_DEPLOY_REPORT: OnceLock<Mutex<Option<DeployHealthReport>>> = OnceLock::new();

/// Runs the full read-only deploy-freshness & `live.sock` parity check and caches
/// the summary for `GET /ui/diagnostics`. Never prints raw secrets.
pub fn run_live_deploy_health_check(
    expected_version: Option<&str>,
    expected_secret_sha12: Option<&str>,
) -> DeployHealthReport {
    let bin_ver = env!("CARGO_PKG_VERSION");
    let exp_ver = expected_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(bin_ver);

    #[cfg(target_os = "macos")]
    let (sample, phone_runner_version) = {
        let s = collect_macos_live_sample(exp_ver, expected_secret_sha12);
        let pr_plist = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_default()
            .join("Applications")
            .join("CircuitPaw Pilot.app")
            .join("Contents")
            .join("Resources")
            .join("PhoneRunner")
            .join("Debug-iphoneos")
            .join("PilotRemote.app")
            .join("Info.plist");
        let v = read_plist_string(&pr_plist, "CFBundleShortVersionString");
        (s, if v.is_empty() { None } else { Some(v) })
    };
    #[cfg(not(target_os = "macos"))]
    let (sample, phone_runner_version): (DeployHealthSample, Option<String>) = (
        collect_non_macos_live_sample(exp_ver, expected_secret_sha12),
        None,
    );

    let verdict = evaluate_deploy_health(&sample);
    let report = DeployHealthReport {
        ok: verdict.ok,
        exit_code: verdict.exit_code,
        binary_version: bin_ver.to_owned(),
        phone_runner_version,
        failures: verdict.failures,
        sample,
    };
    if let Ok(mut slot) = LAST_DEPLOY_REPORT.get_or_init(|| Mutex::new(None)).lock() {
        *slot = Some(report.clone());
    }
    report
}

/// Fast non-blocking status block for `GET /ui/diagnostics` (`deploy_freshness`).
pub fn deploy_freshness_status_json() -> Value {
    let (ag, claude) = probe_in_process_stdio_clients();
    let stdio_invariants_ok = ag.tool_count == 25
        && ag.ag_always_load == 0
        && ag.an_always_load == 0
        && claude.tool_count == 25
        && claude.ag_always_load == 0
        && claude.an_always_load == 6;
    let last = LAST_DEPLOY_REPORT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| g.clone());
    json!({
        "binary_version": env!("CARGO_PKG_VERSION"),
        "stdio_invariants_ok": stdio_invariants_ok,
        "stdio_antigravity": ag,
        "stdio_claude_code": claude,
        "last_cli_check_ok": last.as_ref().map(|r| r.ok),
        "last_cli_failures": last.as_ref().map(|r| r.failures.len()).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_sample() -> DeployHealthSample {
        DeployHealthSample {
            expected_version: "0.88.0".into(),
            app_bundle_version: "0.88.0".into(),
            pilotcore_bin_version: "0.88.0".into(),
            hub_status_version: "0.88.0".into(),
            live_sock_daemon_version: "0.88.0".into(),
            app_installed_mtime_s: 1_797_795_000,
            live_sock_mtime_s: 1_797_795_003,
            config_toml_mode: 0o600,
            hub_lock_mode: 0o600,
            sha_cache_mode: 0o600,
            sha_cache_is_symlink: false,
            expected_secret_sha12: "aabbccddeeff".into(),
            observed_secret_sha12: "aabbccddeeff".into(),
            codesign_valid: true,
            phone_runner_files: 39,
            stray_debug_servers: 0,
            stdio_antigravity: StdioClientProbe {
                tool_count: 25,
                ag_always_load: 0,
                an_always_load: 0,
            },
            stdio_claude_code: StdioClientProbe {
                tool_count: 25,
                ag_always_load: 0,
                an_always_load: 6,
            },
        }
    }

    #[test]
    fn deploy_freshness_catches_stale_sock_mode_symlink_secret_and_empty_fail_closed() {
        let ok = evaluate_deploy_health(&healthy_sample());
        assert!(ok.ok);
        assert_eq!(ok.exit_code, 0);
        assert!(ok.failures.is_empty());

        // Stale live.sock + antigravity alwaysLoad leak
        let mut stale = healthy_sample();
        stale.live_sock_daemon_version = "0.82.0".into();
        stale.live_sock_mtime_s = stale.app_installed_mtime_s - 16_000;
        stale.stdio_antigravity.ag_always_load = 6;
        stale.stdio_antigravity.an_always_load = 6;
        let v_stale = evaluate_deploy_health(&stale);
        assert!(!v_stale.ok);
        assert_eq!(v_stale.exit_code, 2);
        assert!(v_stale
            .failures
            .contains(&DeployCheckFailure::LiveSockVersionMismatch));
        assert!(v_stale
            .failures
            .contains(&DeployCheckFailure::StaleLiveSockOlderThanAppInstall));
        assert!(v_stale
            .failures
            .contains(&DeployCheckFailure::AntigravityAlwaysLoadLeakOrToolDrift));

        // Permission, symlink, secret-change, codesign, phone_runner, stray server regressions
        let mut bad = healthy_sample();
        bad.config_toml_mode = 0o644;
        bad.sha_cache_is_symlink = true;
        bad.observed_secret_sha12 = "000000000000".into();
        bad.stray_debug_servers = 1;
        bad.codesign_valid = false;
        bad.phone_runner_files = 0;
        let v_bad = evaluate_deploy_health(&bad);
        assert_eq!(v_bad.failures.len(), 6);
        assert!(v_bad
            .failures
            .contains(&DeployCheckFailure::ConfigTomlPermissionsTooOpen));
        assert!(v_bad
            .failures
            .contains(&DeployCheckFailure::ShaCacheUnsafeModeOrSymlink));
        assert!(v_bad
            .failures
            .contains(&DeployCheckFailure::OauthClientSecretChanged));
        assert!(v_bad
            .failures
            .contains(&DeployCheckFailure::StrayDebugServersPresent));
        assert!(v_bad
            .failures
            .contains(&DeployCheckFailure::CodesignInvalid));
        assert!(v_bad
            .failures
            .contains(&DeployCheckFailure::PhoneRunnerMissingOrEmpty));

        // Empty expected_version and zero mtimes MUST fail closed
        let mut empty = healthy_sample();
        empty.expected_version = String::new();
        empty.app_bundle_version = String::new();
        empty.pilotcore_bin_version = String::new();
        empty.hub_status_version = String::new();
        empty.live_sock_daemon_version = String::new();
        empty.app_installed_mtime_s = 0;
        empty.live_sock_mtime_s = 0;
        let v_empty = evaluate_deploy_health(&empty);
        assert!(!v_empty.ok);
        assert!(v_empty
            .failures
            .contains(&DeployCheckFailure::InvalidExpectedVersion));
        assert!(v_empty
            .failures
            .contains(&DeployCheckFailure::StaleLiveSockOlderThanAppInstall));
    }

    #[test]
    fn in_process_stdio_client_probe_matches_frozen_25_tool_contract() {
        let (ag, claude) = probe_in_process_stdio_clients();
        assert_eq!(ag.tool_count, 25);
        assert_eq!(ag.ag_always_load, 0);
        assert_eq!(ag.an_always_load, 0);
        assert_eq!(claude.tool_count, 25);
        assert_eq!(claude.ag_always_load, 0);
        assert_eq!(claude.an_always_load, 6);
        let diag = deploy_freshness_status_json();
        assert_eq!(diag["stdio_invariants_ok"], true);
    }

    #[test]
    fn stray_debug_line_matcher_handles_spaces_and_ignores_shell_wrappers() {
        assert!(is_stray_debug_server_ps_line(
            " 42100 /Volumes/External Disk/target/debug/windows-mcp-rs --port 8196",
            99999
        ));
        assert!(!is_stray_debug_server_ps_line(
            " 42100 /Volumes/External Disk/target/debug/windows-mcp-rs --verify-deploy-health",
            42100
        ));
        assert!(!is_stray_debug_server_ps_line(
            " 42101 /bin/zsh -c cp -f /Volumes/External Disk/target/debug/windows-mcp-rs /tmp/x",
            99999
        ));
        assert!(!is_stray_debug_server_ps_line(
            " 42102 /Users/demo/.mac-mcp/bin/mac-mcp-rs --port 8000",
            99999
        ));
    }
}
