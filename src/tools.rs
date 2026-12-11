//! Tool result wrapping and the cross-platform tools (names and input schemas identical to stock windows-mcp).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::util::*;
use crate::AppState;

#[cfg(windows)]
use crate::tools_win::dispatch;
#[cfg(target_os = "macos")]
use crate::mac::tools::dispatch;

pub type R<T> = Result<T, String>;

pub enum Out {
    Text(String),
    Json(Value),
    Content(Vec<Value>),
}

pub async fn call(st: &Arc<AppState>, name: &str, args: Value) -> Value {
    let res = dispatch(st, name, &args).await;
    let wrap = crate::mcp::wraps_result(name);
    match res {
        Ok(Out::Text(t)) => {
            let mut v = json!({"content": [{"type": "text", "text": t}], "isError": false});
            if wrap {
                v["structuredContent"] = json!({"result": t});
                v["_meta"] = json!({"fastmcp": {"wrap_result": true}});
            }
            v
        }
        Ok(Out::Json(j)) => {
            let t = serde_json::to_string(&j).unwrap_or_default();
            let mut v = json!({"content": [{"type": "text", "text": t}], "isError": false});
            if wrap {
                v["structuredContent"] = json!({"result": j});
                v["_meta"] = json!({"fastmcp": {"wrap_result": true}});
            }
            v
        }
        Ok(Out::Content(c)) => json!({"content": c, "isError": false}),
        Err(e) => json!({"content": [{"type": "text", "text": format!("Error executing tool {name}: {e}")}], "isError": true}),
    }
}

/// Runs synchronous Win32 work off the async runtime threads, with a hard timeout, so a call
/// that blocks inside another process (e.g. clipboard delayed rendering) can never stall the server.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    match tokio::time::timeout(Duration::from_secs(60), tokio::task::spawn_blocking(f)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("Operation timed out after 60s".into()),
    }
}

pub fn fmt_num(d: f64) -> String {
    if d.fract() == 0.0 { format!("{}", d as i64) } else { format!("{d}") }
}

pub fn parse_list(v: Option<&Value>) -> Option<Vec<Value>> {
    match v? {
        Value::Array(a) => Some(a.clone()),
        Value::String(s) => serde_json::from_str::<Value>(s).ok().and_then(|v| v.as_array().cloned()),
        _ => None,
    }
}

// ---------------------------------------------------------------- FileSystem

/// The user's home folder (USERPROFILE on Windows, HOME elsewhere).
pub fn home_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    let k = "USERPROFILE";
    #[cfg(not(windows))]
    let k = "HOME";
    std::path::PathBuf::from(std::env::var(k).unwrap_or_default())
}

#[cfg(not(windows))]
fn desktop_dir() -> std::path::PathBuf {
    home_dir().join("Desktop")
}

#[cfg(windows)]
fn desktop_dir() -> std::path::PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return s.into();
            }
        }
    }
    home_dir().join("Desktop")
}

fn resolve_path(p: &str) -> std::path::PathBuf {
    let expanded = if let Some(rest) = p.strip_prefix('~') {
        format!("{}{}", home_dir().display(), rest)
    } else {
        p.to_string()
    };
    let pb = std::path::PathBuf::from(expanded);
    if pb.is_absolute() { pb } else { desktop_dir().join(pb) }
}

pub fn human(n: u64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"];
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1024.0 && i < 4 {
        f /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{f:.1} {}", u[i]) }
}

fn mtime(m: &std::fs::Metadata) -> String {
    m.modified().ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

#[cfg(not(windows))]
fn is_hidden(e: &std::fs::DirEntry) -> bool {
    e.file_name().to_string_lossy().starts_with('.')
}

#[cfg(windows)]
fn is_hidden(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    e.file_name().to_string_lossy().starts_with('.') || e.metadata().map(|m| m.file_attributes() & 2 != 0).unwrap_or(false)
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let t = dst.join(e.file_name());
        if e.file_type()?.is_dir() { copy_dir(&e.path(), &t)?; } else { std::fs::copy(e.path(), t)?; }
    }
    Ok(())
}

pub fn filesystem(a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_default();
    let path = resolve_path(&arg_str(a, "path").ok_or("path is required")?);
    let recursive = arg_bool(a, "recursive", false);
    let overwrite = arg_bool(a, "overwrite", false);
    let show_hidden = arg_bool(a, "show_hidden", false);
    let pd = path.display();
    match mode.as_str() {
        "read" => {
            let bytes = std::fs::read(&path).map_err(|e| format!("Failed to read {pd}: {e}"))?;
            let text = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).to_string());
            let lines: Vec<&str> = text.lines().collect();
            let off = arg_i64(a, "offset").map(|o| (o.max(1) - 1) as usize).unwrap_or(0);
            let lim = arg_i64(a, "limit").map(|l| l.max(0) as usize).unwrap_or(lines.len());
            let end = (off + lim).min(lines.len());
            let body = if off < lines.len() { lines[off..end].join("\n") } else { String::new() };
            let range = if off > 0 || end < lines.len() { format!(" (lines {}-{} of {})", off + 1, end, lines.len()) } else { String::new() };
            Ok(format!("File: {pd}{range}\n{body}"))
        }
        "write" => {
            let Some(content) = arg_str(a, "content") else { return Ok("Error: content parameter is required for write mode.".into()) };
            if let Some(p) = path.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            if arg_bool(a, "append", false) {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
                f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
                Ok(format!("Appended {} characters to {pd}", content.chars().count()))
            } else {
                std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
                Ok(format!("Wrote {} characters to {pd}", content.chars().count()))
            }
        }
        "copy" | "move" => {
            let Some(dest) = arg_str(a, "destination") else { return Ok(format!("Error: destination parameter is required for {mode} mode.")) };
            let mut dest = resolve_path(&dest);
            if dest.is_dir() && !path.is_dir() {
                dest = dest.join(path.file_name().unwrap_or_default());
            }
            if dest.exists() && !overwrite {
                return Err(format!("Destination {} already exists (set overwrite=True)", dest.display()));
            }
            if dest.exists() && overwrite {
                if dest.is_dir() { let _ = std::fs::remove_dir_all(&dest); } else { let _ = std::fs::remove_file(&dest); }
            }
            if mode == "copy" {
                if path.is_dir() { copy_dir(&path, &dest).map_err(|e| e.to_string())?; } else { std::fs::copy(&path, &dest).map_err(|e| e.to_string())?; }
                Ok(format!("Copied {pd} to {}", dest.display()))
            } else {
                if std::fs::rename(&path, &dest).is_err() {
                    if path.is_dir() { copy_dir(&path, &dest).map_err(|e| e.to_string())?; std::fs::remove_dir_all(&path).map_err(|e| e.to_string())?; }
                    else { std::fs::copy(&path, &dest).map_err(|e| e.to_string())?; std::fs::remove_file(&path).map_err(|e| e.to_string())?; }
                }
                Ok(format!("Moved {pd} to {}", dest.display()))
            }
        }
        "delete" => {
            if path.is_dir() {
                if recursive { std::fs::remove_dir_all(&path) } else { std::fs::remove_dir(&path) }.map_err(|e| format!("Failed to delete {pd}: {e} (set recursive=True for non-empty directories)"))?;
                Ok(format!("Deleted directory {pd}"))
            } else {
                std::fs::remove_file(&path).map_err(|e| format!("Failed to delete {pd}: {e}"))?;
                Ok(format!("Deleted file {pd}"))
            }
        }
        "list" => {
            let pat = arg_str(a, "pattern").and_then(|p| glob::Pattern::new(&p).ok());
            let mut rows = Vec::new();
            let mut stack = vec![path.clone()];
            while let Some(dir) = stack.pop() {
                let rd = std::fs::read_dir(&dir).map_err(|e| format!("Failed to list {}: {e}", dir.display()))?;
                for e in rd.flatten() {
                    if !show_hidden && is_hidden(&e) {
                        continue;
                    }
                    let ft = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    if recursive && ft {
                        stack.push(e.path());
                    }
                    let nm = e.file_name().to_string_lossy().to_string();
                    if pat.as_ref().map(|p| !p.matches(&nm)).unwrap_or(false) {
                        continue;
                    }
                    let m = e.metadata().ok();
                    let rel = e.path().strip_prefix(&path).map(|p| p.display().to_string()).unwrap_or(nm);
                    rows.push(format!("{} {:<50} {:>10}  {}", if ft { "[DIR] " } else { "[FILE]" }, rel, if ft { String::new() } else { human(m.as_ref().map(|m| m.len()).unwrap_or(0)) }, m.as_ref().map(mtime).unwrap_or_default()));
                    if rows.len() >= 2000 {
                        break;
                    }
                }
            }
            rows.sort();
            Ok(format!("Contents of {pd} ({} items):\n{}", rows.len(), rows.join("\n")))
        }
        "search" => {
            let Some(p) = arg_str(a, "pattern") else { return Ok("Error: pattern parameter is required for search mode.".into()) };
            let full = if p.contains("**") || !recursive && p.contains('/') { path.join(&p) } else if recursive || true { path.join("**").join(&p) } else { path.join(&p) };
            let mut hits = Vec::new();
            for e in glob::glob(&full.to_string_lossy()).map_err(|e| e.to_string())?.flatten() {
                hits.push(e.display().to_string());
                if hits.len() >= 500 {
                    break;
                }
            }
            Ok(format!("Found {} matches for '{p}' in {pd}:\n{}", hits.len(), hits.join("\n")))
        }
        "info" => {
            let m = std::fs::metadata(&path).map_err(|e| format!("Failed to stat {pd}: {e}"))?;
            let ct = |t: std::io::Result<std::time::SystemTime>| t.ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
            Ok(format!(
                "Path: {pd}\nType: {}\nSize: {} ({} bytes)\nCreated: {}\nModified: {}\nAccessed: {}\nRead-only: {}",
                if m.is_dir() { "Directory" } else { "File" },
                human(m.len()),
                m.len(),
                ct(m.created()),
                ct(m.modified()),
                ct(m.accessed()),
                m.permissions().readonly()
            ))
        }
        _ => Ok(format!("Error: Unknown mode \"{mode}\". Use: read, write, copy, move, delete, list, search, info.")),
    }
}
