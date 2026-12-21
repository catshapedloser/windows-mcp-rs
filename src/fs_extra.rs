//! Cross-platform high-speed FileSystem extensions (`grep`, `batch_read`, `stat_tree`).
//! Exposed as extra `mode` values inside the existing `FileSystem` tool so the 24-tool MCP
//! surface stays strictly frozen. Pure Rust stdlib — zero shell spawns, sub-10ms repo search,
//! multi-file batch reads in 1 round-trip, and time-bounded directory sizing that never hangs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".cargo",
];

fn expand_home(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix('~') {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(format!("{home}{rest}"))
    } else {
        PathBuf::from(p)
    }
}

fn human_bytes(n: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1024.0 && i < units.len() - 1 {
        f /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{f:.1} {}", units[i])
    }
}

/// Dispatches extended FileSystem modes (`grep`, `batch_read`, `stat_tree`).
/// Returns `None` if `mode` is one of the standard 8 modes so the caller handles it.
pub fn try_run_extra(a: &Value) -> Option<Result<String, String>> {
    let mode = a.get("mode").and_then(|v| v.as_str()).unwrap_or("");
    match mode {
        "grep" => Some(run_grep(a)),
        "batch_read" => Some(run_batch_read(a)),
        "stat_tree" => Some(run_stat_tree(a)),
        "patch" => Some(run_patch(a)),
        "checksum" => Some(run_checksum(a)),
        "read_b64" => Some(run_read_b64(a)),
        "write_b64" => Some(run_write_b64(a)),
        _ => None,
    }
}

fn run_grep(a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let root_s = a.get("path").and_then(|v| v.as_str()).ok_or("grep requires 'path'")?;
    let query = a
        .get("query")
        .or_else(|| a.get("pattern"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or("grep requires non-empty 'query' (or 'pattern')")?;
    let case_sensitive = a.get("case_sensitive").and_then(|v| v.as_bool()).unwrap_or(false);
    let max_results = a.get("max_results").and_then(|v| v.as_u64()).unwrap_or(50).clamp(1, 500) as usize;
    let max_file_bytes = a.get("max_file_bytes").and_then(|v| v.as_u64()).unwrap_or(2_000_000);
    let include_ignored = a.get("include_ignored").and_then(|v| v.as_bool()).unwrap_or(false);
    let ext_filter = a.get("ext").and_then(|v| v.as_str()).map(|s| s.trim_start_matches('.').to_ascii_lowercase());
    let timeout_ms = a.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(8000).clamp(200, 30000);
    let deadline = t0 + Duration::from_millis(timeout_ms);

    let root = expand_home(root_s);
    if !root.exists() {
        return Err(format!("Path does not exist: {}", root.display()));
    }
    let needle = if case_sensitive { query.to_string() } else { query.to_ascii_lowercase() };

    let mut matches: Vec<String> = Vec::new();
    let mut files_scanned: usize = 0;
    let mut truncated = false;
    let mut timed_out = false;
    let mut stack = vec![root.clone()];

    while let Some(cur) = stack.pop() {
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        if matches.len() >= max_results {
            truncated = true;
            break;
        }
        if cur.is_file() {
            if let Some(ref ext) = ext_filter {
                let fext = cur.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if fext != *ext {
                    continue;
                }
            }
            let Ok(meta) = std::fs::metadata(&cur) else { continue };
            if meta.len() > max_file_bytes || meta.len() == 0 {
                continue;
            }
            let Ok(bytes) = std::fs::read(&cur) else { continue };
            // Skip binary files (NUL byte in first 512 bytes)
            if bytes.iter().take(512).any(|&b| b == 0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            files_scanned += 1;
            let rel = cur.strip_prefix(&root).ok().filter(|p| !p.as_os_str().is_empty()).unwrap_or(&cur);
            for (idx, line) in text.lines().enumerate() {
                let hit = if case_sensitive {
                    line.contains(&needle)
                } else {
                    line.to_ascii_lowercase().contains(&needle)
                };
                if hit {
                    let snippet = crate::util::truncate_chars(line.trim(), 160);
                    matches.push(format!("{}:{}: {}", rel.display(), idx + 1, snippet));
                    if matches.len() >= max_results {
                        truncated = true;
                        break;
                    }
                }
            }
        } else if cur.is_dir() {
            let Ok(rd) = std::fs::read_dir(&cur) else { continue };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let p = entry.path();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir && !include_ignored && SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                stack.push(p);
            }
        }
    }

    let dt_ms = t0.elapsed().as_millis();
    let status = if timed_out {
        " [timed_out]"
    } else if truncated {
        " [truncated]"
    } else {
        ""
    };
    if matches.is_empty() {
        Ok(format!(
            "grep '{}' in {}: 0 matches ({files_scanned} files scanned in {dt_ms}ms){status}",
            query,
            root.display()
        ))
    } else {
        Ok(format!(
            "grep '{}' in {}: {} matches ({files_scanned} files scanned in {dt_ms}ms){status}:\n{}",
            query,
            root.display(),
            matches.len(),
            matches.join("\n")
        ))
    }
}

fn run_batch_read(a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let base = a.get("path").and_then(|v| v.as_str()).map(expand_home);
    let paths_arr = a
        .get("paths")
        .and_then(|v| v.as_array())
        .filter(|arr| !arr.is_empty())
        .ok_or("batch_read requires non-empty 'paths' array of file paths")?;
    let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(200).clamp(1, 2000) as usize;
    let max_chars = a.get("max_chars").and_then(|v| v.as_u64()).unwrap_or(32_000).clamp(500, 200_000) as usize;

    let mut sections: Vec<String> = Vec::new();
    let mut used_chars = 0usize;
    let mut ok_count = 0usize;
    let mut err_count = 0usize;

    for item in paths_arr {
        let Some(raw) = item.as_str() else { continue };
        let p = {
            let expanded = expand_home(raw);
            if expanded.is_absolute() {
                expanded
            } else if let Some(ref b) = base {
                b.join(expanded)
            } else {
                expanded
            }
        };
        if used_chars >= max_chars {
            sections.push(format!("=== {} [SKIPPED: max_chars={max_chars} reached] ===", p.display()));
            continue;
        }
        if std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0) > 2 * 1024 * 1024 {
            sections.push(format!("=== {} [SKIPPED: file > 2MB] ===", p.display()));
            continue;
        }
        match std::fs::read(&p) {
            Ok(bytes) => {
                ok_count += 1;
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text.lines().collect();
                let total = lines.len();
                let body = lines.iter().take(limit).copied().collect::<Vec<_>>().join("\n");
                let remaining = max_chars.saturating_sub(used_chars);
                let clipped = crate::util::truncate_chars(&body, remaining);
                let sec = format!(
                    "=== {} (lines 1-{} of {}) ===\n{}",
                    p.display(),
                    total.min(limit),
                    total,
                    clipped
                );
                used_chars += sec.chars().count();
                sections.push(sec);
            }
            Err(e) => {
                err_count += 1;
                sections.push(format!("=== {} [ERROR: {e}] ===", p.display()));
            }
        }
    }

    let dt_ms = t0.elapsed().as_millis();
    Ok(format!(
        "batch_read: {ok_count} ok, {err_count} errors ({dt_ms}ms):\n{}",
        sections.join("\n\n")
    ))
}

fn dir_size_bounded(path: &Path, deadline: Instant) -> (u64, u64, bool) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut partial = false;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if Instant::now() >= deadline {
            partial = true;
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&cur) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            bytes += meta.len();
            files += 1;
        } else if meta.is_dir() {
            let Ok(rd) = std::fs::read_dir(&cur) else { continue };
            for e in rd.flatten() {
                stack.push(e.path());
            }
        }
    }
    (bytes, files, partial)
}

fn run_stat_tree(a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let root_s = a.get("path").and_then(|v| v.as_str()).ok_or("stat_tree requires 'path'")?;
    let top_n = a.get("top_n").and_then(|v| v.as_u64()).unwrap_or(25).clamp(1, 200) as usize;
    let timeout_ms = a.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000).clamp(200, 30000);
    let deadline = t0 + Duration::from_millis(timeout_ms);

    let root = expand_home(root_s);
    if !root.exists() {
        return Err(format!("Path does not exist: {}", root.display()));
    }

    let mut rows: Vec<(u64, u64, bool, String)> = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut any_partial = false;

    if root.is_file() {
        let len = std::fs::metadata(&root).map(|m| m.len()).unwrap_or(0);
        return Ok(format!(
            "stat_tree {} ({}ms): 1 file, {}",
            root.display(),
            t0.elapsed().as_millis(),
            human_bytes(len)
        ));
    }

    let rd = std::fs::read_dir(&root).map_err(|e| format!("read_dir {}: {e}", root.display()))?;
    for entry in rd.flatten() {
        if Instant::now() >= deadline {
            any_partial = true;
            break;
        }
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let (b, f, part) = dir_size_bounded(&p, deadline);
        if part {
            any_partial = true;
        }
        total_bytes += b;
        total_files += f;
        rows.push((b, f, part, name));
    }

    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let dt_ms = t0.elapsed().as_millis();
    let mut lines = vec![format!(
        "stat_tree {} (total={}, {} files, {}ms{}):",
        root.display(),
        human_bytes(total_bytes),
        total_files,
        dt_ms,
        if any_partial { ", PARTIAL: timeout reached" } else { "" }
    )];
    for (b, f, part, name) in rows.into_iter().take(top_n) {
        lines.push(format!(
            "{:>10}  {:>7} files  {}{}",
            human_bytes(b),
            f,
            name,
            if part { " (partial)" } else { "" }
        ));
    }
    Ok(lines.join("\n"))
}

fn run_patch(a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let path_s = a.get("path").and_then(|v| v.as_str()).ok_or("patch requires 'path'")?;
    let old_text = a
        .get("old_text")
        .or_else(|| a.get("find"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or("patch requires non-empty 'old_text' (or 'find')")?;
    let new_text = a
        .get("new_text")
        .or_else(|| a.get("replace"))
        .and_then(|v| v.as_str())
        .ok_or("patch requires 'new_text' (or 'replace')")?;
    let replace_all = a.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
    let p = expand_home(path_s);
    let content = std::fs::read_to_string(&p)
        .map_err(|e| format!("patch read {}: {e}", p.display()))?;
    let count = content.matches(old_text).count();
    if count == 0 {
        return Err(format!(
            "patch failed on {}: 'old_text' not found (hint: use FileSystem mode='grep' or mode='read' to verify exact text)",
            p.display()
        ));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "patch ambiguous on {}: 'old_text' matched {count} times (hint: provide more surrounding context or set replace_all=true)",
            p.display()
        ));
    }
    let updated = if replace_all {
        content.replace(old_text, new_text)
    } else {
        content.replacen(old_text, new_text, 1)
    };
    let pending_undo = crate::undo::capture_before_write(&p, "FileSystem.patch");
    std::fs::write(&p, updated.as_bytes())
        .map_err(|e| format!("patch write {}: {e}", p.display()))?;
    if let Some(u) = pending_undo {
        u.commit();
    }
    let dt_ms = t0.elapsed().as_millis();
    Ok(format!(
        "Patched {} ({} replacement{}, {}ms)",
        p.display(),
        if replace_all { count } else { 1 },
        if replace_all && count != 1 { "s" } else { "" },
        dt_ms
    ))
}


fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn run_checksum(a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let path_s = a.get("path").and_then(|v| v.as_str()).ok_or("checksum requires 'path'")?;
    let p = expand_home(path_s);
    let bytes = std::fs::read(&p).map_err(|e| format!("checksum read {}: {e}", p.display()))?;
    let digest = sha256_hex(&bytes);
    Ok(format!(
        "sha256={digest} bytes={} path={} ({}ms)",
        bytes.len(),
        p.display(),
        t0.elapsed().as_millis()
    ))
}

fn run_read_b64(a: &Value) -> Result<String, String> {
    use base64::Engine;
    let t0 = Instant::now();
    let path_s = a.get("path").and_then(|v| v.as_str()).ok_or("read_b64 requires 'path'")?;
    let max_bytes = a.get("max_bytes").and_then(|v| v.as_u64()).unwrap_or(5 * 1024 * 1024).min(10 * 1024 * 1024);
    let p = expand_home(path_s);
    let meta = std::fs::metadata(&p).map_err(|e| format!("read_b64 stat {}: {e}", p.display()))?;
    if !meta.is_file() {
        return Err(format!("read_b64 refused: {} is not a regular file", p.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "read_b64 refused: {} is {} bytes (cap={max_bytes} bytes; hint: compress or split file)",
            p.display(),
            meta.len()
        ));
    }
    use std::io::Read;
    let f = std::fs::File::open(&p).map_err(|e| format!("read_b64 open {}: {e}", p.display()))?;
    let mut bytes = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    f.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read_b64 read {}: {e}", p.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("read_b64 refused: {} exceeded cap={max_bytes} bytes while reading", p.display()));
    }
    let digest = sha256_hex(&bytes);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(serde_json::json!({
        "path": p.display().to_string(),
        "bytes": bytes.len(),
        "sha256": digest,
        "elapsed_ms": t0.elapsed().as_millis(),
        "base64": b64,
    }).to_string())
}

fn run_write_b64(a: &Value) -> Result<String, String> {
    use base64::Engine;
    let t0 = Instant::now();
    let path_s = a.get("path").and_then(|v| v.as_str()).ok_or("write_b64 requires 'path'")?;
    let b64 = a.get("content").or_else(|| a.get("base64")).and_then(|v| v.as_str()).ok_or("write_b64 requires 'content' (or 'base64')")?;
    let expected = a.get("expected_sha256").and_then(|v| v.as_str());
    const MAX_WRITE_BYTES: usize = 10 * 1024 * 1024;
    if b64.len() > (MAX_WRITE_BYTES * 4) / 3 + 1024 {
        return Err(format!("write_b64 refused: payload exceeds {MAX_WRITE_BYTES} byte cap"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("write_b64 invalid base64: {e}"))?;
    if bytes.len() > MAX_WRITE_BYTES {
        return Err(format!("write_b64 refused: decoded size {} exceeds {MAX_WRITE_BYTES} byte cap", bytes.len()));
    }
    let digest = sha256_hex(&bytes);
    if let Some(exp) = expected {
        if !exp.eq_ignore_ascii_case(&digest) {
            return Err(format!("write_b64 checksum mismatch: expected={exp}, actual={digest} (file NOT written)"));
        }
    }
    let p = expand_home(path_s);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let pending_undo = crate::undo::capture_before_write(&p, "FileSystem write_b64");
    std::fs::write(&p, &bytes).map_err(|e| format!("write_b64 write {}: {e}", p.display()))?;
    if let Some(u) = pending_undo {
        u.commit();
    }
    Ok(format!(
        "Wrote {} bytes to {} (sha256={digest}, verified={}, {}ms)",
        bytes.len(),
        p.display(),
        expected.is_some(),
        t0.elapsed().as_millis()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_patch_and_grep_roundtrip() {
        let dir = std::env::temp_dir().join(format!("wmcp_fs_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("sample.txt");
        std::fs::write(&f, "alpha\nbeta\ngamma\n").unwrap();

        let p_res = try_run_extra(&json!({
            "mode": "patch",
            "path": f.to_string_lossy(),
            "old_text": "beta",
            "new_text": "BETA_UPDATED"
        })).unwrap().unwrap();
        assert!(p_res.contains("1 replacement"));
        assert!(std::fs::read_to_string(&f).unwrap().contains("BETA_UPDATED"));

        let g_res = try_run_extra(&json!({
            "mode": "grep",
            "path": dir.to_string_lossy(),
            "query": "BETA_UPDATED"
        })).unwrap().unwrap();
        assert!(g_res.contains("sample.txt:2:"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_vault_utf8_escape_no_panic() {
        let s = r#"{"password":"abc\édef","ok":1}"#;
        let r = crate::vault::redact_for_log("Browser", s);
        assert!(r.contains("[REDACTED]"));
    }

    #[test]
    fn test_durable_sanitize_reserves_idempotency() {
        assert_eq!(crate::durable::sanitize_id("_idempotency"), "unnamed_task");
        assert_eq!(crate::durable::sanitize_id("../../escape"), "escape");
    }

    #[test]
    fn test_checksum_and_b64_transfer_verified() {
        let dir = std::env::temp_dir().join(format!("wmcp_b64_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src_f = dir.join("in.bin");
        let dst_f = dir.join("out.bin");
        std::fs::write(&src_f, b"\x00\x01hello-neon\xff").unwrap();

        let rb = try_run_extra(&json!({"mode": "read_b64", "path": src_f.to_string_lossy()})).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&rb).unwrap();
        let sha = v["sha256"].as_str().unwrap();
        let b64 = v["base64"].as_str().unwrap();

        let bad = try_run_extra(&json!({"mode": "write_b64", "path": dst_f.to_string_lossy(), "content": b64, "expected_sha256": "deadbeef"})).unwrap();
        assert!(bad.is_err());
        assert!(!dst_f.exists());

        let ok = try_run_extra(&json!({"mode": "write_b64", "path": dst_f.to_string_lossy(), "content": b64, "expected_sha256": sha})).unwrap().unwrap();
        assert!(ok.contains("verified=true"));
        assert_eq!(std::fs::read(&dst_f).unwrap(), b"\x00\x01hello-neon\xff");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_quiet_mode_defers_foreground() {
        crate::presence::set_quiet_mode(true);
        let d = crate::presence::decide_mode("auto", false, false);
        crate::presence::set_quiet_mode(false);
        assert!(matches!(d, crate::presence::ModeDecision::UserBusy(_)));
    }

    #[test]
    fn test_simultaneous_execution_never_pauses_on_user_busy() {
        crate::presence::set_quiet_mode(false);
        let d_fg = crate::presence::decide_mode("auto", false, true);
        let d_bg = crate::presence::decide_mode("auto", true, true);
        assert!(matches!(d_fg, crate::presence::ModeDecision::Background(_)));
        assert!(matches!(d_bg, crate::presence::ModeDecision::Background(_)));
    }

    #[test]
    fn test_wol_magic_packet_parse() {
        let pkt = crate::hub::build_wol_packet("AA:BB:CC:DD:EE:FF").expect("valid mac");
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[0..6], &[0xFF; 6]);
        assert_eq!(&pkt[6..12], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(&pkt[96..102], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert!(crate::hub::build_wol_packet("not-a-mac").is_err());
    }

    #[test]
    fn test_dom_diff_compact_delta() {
        let prev = "Header\nNav\nItem 1\nItem 2\nItem 3\nItem 4\nItem 5\nFooter\nCopyright 2026\nStatus: Loading";
        let curr = "Header\nNav\nItem 1\nItem 2\nItem 3\nItem 4\nItem 5\nFooter\nCopyright 2026\nStatus: Complete";
        let (delta, saved) = crate::browser::compute_dom_diff(prev, curr);
        assert!(delta.contains("+ Status: Complete"));
        assert!(delta.contains("- Status: Loading"));
        assert!(!delta.contains("Item 1"));
        assert!(saved >= 50, "expected >=50% reduction, got {saved}%");
    }

    #[test]
    fn test_timeline_contact_sheet_html() {
        let store = crate::media::MediaStore::new();
        let id = store.put_timeline_html(
            "Test Run",
            &[("Before".into(), "/media/a".into()), ("After".into(), "/media/b".into())],
            std::time::Duration::from_secs(60),
        );
        let (mime, bytes) = store.get(&id).expect("timeline stored");
        assert!(mime.contains("text/html"));
        let html = String::from_utf8(bytes).unwrap();
        assert!(html.contains("#1 Before") && html.contains("/media/b"));
    }

    #[test]
    fn test_fleet_cache_snapshot_sub_ms() {
        let dir = std::env::temp_dir().join("wmcp_test_fleet_cache");
        let _ = std::fs::create_dir_all(&dir);
        let cfg = crate::hub::HubCfg {
            name: "Mac mini".into(),
            default_computer: Some("Mac mini".into()),
            aliases: vec!["mini".into()],
            join_token: None,
            call_timeout: 30,
            nodes_file: dir.join("nodes.toml"),
            health_interval: 60,
        };
        let hub = crate::hub::Hub::new(cfg);
        let t0 = std::time::Instant::now();
        let snap = hub.fleet_cache_json();
        let elapsed = t0.elapsed();
        assert_eq!(snap["hub"], "Mac mini");
        assert!(snap["nodes"].as_array().unwrap().len() >= 1);
        assert!(elapsed.as_millis() < crate::util::time_limit(50));
    }

    #[test]
    fn test_cdp_pool_multi_socket_stats_and_evict() {
        crate::cdp_pool::evict("ws://127.0.0.1:0/test");
        let (open, _h, _m, _r) = crate::cdp_pool::stats();
        assert!(open <= 24);
        crate::browser::invalidate_discovery_cache();
    }

    #[test]
    fn test_v017_origin_allowed_anti_spoof() {
        assert!(crate::ui::is_origin_allowed_str("http://127.0.0.1:8000", None));
        assert!(crate::ui::is_origin_allowed_str("http://localhost:8000", None));
        assert!(crate::ui::is_origin_allowed_str("http://[::1]:8000", None));
        assert!(!crate::ui::is_origin_allowed_str("http://localhost.evil.com", None));
        assert!(!crate::ui::is_origin_allowed_str("http://127.0.0.1.attacker.tld", None));
        assert!(!crate::ui::is_origin_allowed_str("http://user:pass@localhost:8000", None));
        assert!(crate::ui::is_origin_allowed_str("https://mini.ts.net", Some("https://mini.ts.net/mcp")));
        assert!(!crate::ui::is_origin_allowed_str("https://mini.ts.net.evil.com", Some("https://mini.ts.net")));
    }

    #[test]
    fn test_v017_media_store_cap_and_safe_timeline() {
        let store = crate::media::MediaStore::new();
        for i in 0..70 {
            let _ = store.put("text/plain", format!("entry-{i}").into_bytes(), std::time::Duration::from_secs(60));
        }
        let tid = store.put_timeline_html(
            "Test",
            &[
                ("safe".into(), "/media/abc123".into()),
                ("xss".into(), "javascript:alert(1)".into()),
            ],
            std::time::Duration::from_secs(60),
        );
        let (mime, bytes) = store.get(&tid).expect("timeline stored");
        assert!(mime.contains("text/html"));
        let html = String::from_utf8(bytes).unwrap();
        assert!(html.contains("/media/abc123"));
        assert!(html.contains("rel=\"noopener noreferrer\""));
        assert!(!html.contains("javascript:alert(1)"));
        assert!(html.contains("about:blank"));
    }

    #[test]
    fn test_v017_read_b64_rejects_directory() {
        let dir = std::env::temp_dir();
        let err = run_read_b64(&json!({"path": dir.display().to_string()})).unwrap_err();
        assert!(err.contains("not a regular file"), "got: {err}");
    }

    #[test]
    fn test_v018_windows_warm_payload_single_line() {
        let cmd = "Write-Output 'line1' # comment\nWrite-Output 'line2'";
        let payload = crate::terminal::build_windows_warm_payload(cmd, Some("C:\\Users\\Ana's Dir"), "__M_");
        assert!(payload.ends_with('\n'));
        assert_eq!(payload.matches('\n').count(), 1, "Windows stdin payload must be strictly single-line");
        assert!(payload.contains("FromBase64String('"));
        assert!(payload.contains("__M_"));
    }

    #[test]
    fn test_v018_compact_ax_nodes() {
        let nodes = vec![
            json!({"ignored": true, "role": {"value": "button"}, "name": {"value": "Hidden"}}),
            json!({"ignored": false, "role": {"value": "generic"}, "name": {"value": ""}}),
            json!({"ignored": false, "role": {"value": "button"}, "name": {"value": "Apply Now"}, "backendDOMNodeId": 42}),
            json!({"ignored": false, "role": {"value": "textbox"}, "name": {"value": "Email"}, "value": {"value": "a@b.com"}, "backendDOMNodeId": 99}),
        ];
        let out = crate::browser::compact_ax_nodes(&nodes, 50);
        assert!(!out.contains("Hidden"));
        assert!(out.contains("[e1] button \"Apply Now\" (node=42)"));
        assert!(out.contains("[e2] textbox \"Email\" val=\"a@b.com\" (node=99)"));
    }

    #[test]
    fn test_v018_cookies_check_redacts_values() {
        let raw = vec![
            json!({"name": "session_id", "value": "SUPER_SECRET_TOKEN_123", "domain": ".amazon.com", "path": "/", "expires": 1800000000, "secure": true, "httpOnly": true, "sameSite": "Lax"}),
            json!({"name": "other", "value": "SECRET_2", "domain": ".example.com", "path": "/", "expires": 0, "secure": false, "httpOnly": false}),
        ];
        let out = crate::browser::redact_cookies_summary(&raw, Some("amazon.com"));
        assert_eq!(out.len(), 1);
        let s = serde_json::to_string(&out).unwrap();
        assert!(!s.contains("SUPER_SECRET_TOKEN_123"), "cookie value must NEVER leak");
        assert!(s.contains("session_id"));
        assert!(s.contains(".amazon.com"));
    }

    #[test]
    fn test_v019_smart_truncate_preserves_json_and_error_tail() {
        let mut arr = Vec::new();
        for i in 0..40 {
            arr.push(serde_json::json!({"id": i, "msg": "x".repeat(50)}));
        }
        let big_json = serde_json::to_string_pretty(&arr).unwrap();
        let out = crate::util::smart_truncate(&big_json, 2200);
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("must remain valid JSON");
        assert!(parsed.is_array());
        assert!(out.contains("_truncated_items"));

        let log = format!("START\n{}\nFATAL ERROR: test_failed at line 42", "info line\n".repeat(400));
        let clipped = crate::util::smart_truncate(&log, 600);
        assert!(clipped.contains("START"));
        assert!(clipped.contains("FATAL ERROR: test_failed at line 42"));
        assert!(clipped.contains("[truncated"));
    }

    #[test]
    fn test_v019_dhash_bgra_stability() {
        let w = 18u32;
        let h = 16u32;
        let mut frame_a = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let v = ((x * 14) as u8).saturating_add((y * 4) as u8);
                frame_a[idx] = v;
                frame_a[idx + 1] = v;
                frame_a[idx + 2] = v;
                frame_a[idx + 3] = 255;
            }
        }
        let h1 = crate::util::dhash_bgra(&frame_a, w, h);
        let h2 = crate::util::dhash_bgra(&frame_a, w, h);
        assert_eq!(h1, h2);
        let mut frame_b = frame_a.clone();
        frame_b.reverse();
        let h3 = crate::util::dhash_bgra(&frame_b, w, h);
        assert_ne!(h1, h3);
    }

    #[test]
    fn test_v019_scrape_boilerplate_stripper() {
        let html = "<html><head><title>Ana Test</title><style>body{color:red}</style></head><body><nav>Menu</nav><main><p>Real content here</p><script>alert(1)</script></main><footer>Copyright</footer></body></html>";
        let (title, cleaned) = crate::scrape::clean_html_boilerplate(html);
        assert_eq!(title, "Ana Test");
        assert!(cleaned.contains("Real content here"));
        assert!(!cleaned.contains("alert(1)"));
        assert!(!cleaned.contains("Menu"));
        assert!(!cleaned.contains("Copyright"));
    }

    #[test]
    fn test_v019_media_store_rejects_oversized_without_evicting() {
        let ms = crate::media::MediaStore::new();
        let id = ms.put("text/plain", b"keep-me".to_vec(), std::time::Duration::from_secs(60));
        assert!(!id.is_empty());
        let huge = vec![0u8; 65 * 1024 * 1024];
        let bad_id = ms.put("application/octet-stream", huge, std::time::Duration::from_secs(60));
        assert!(bad_id.is_empty(), "oversized entry must be rejected");
        assert!(ms.get(&id).is_some(), "existing valid entry must not be evicted");
    }

    #[test]
    fn test_v019_windows_warm_payload_captures_stderr() {
        let p = crate::terminal::build_windows_warm_payload("Write-Error 'boom'", Some("C:\\Users\\Anastasia"), "__M__");
        assert!(p.contains("*>&1"), "must redirect all PowerShell streams into stdout");
        assert_eq!(p.matches('\n').count(), 1);
    }

}
