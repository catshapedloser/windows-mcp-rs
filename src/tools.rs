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
    call_on(st, name, args, None).await
}

/// Hard per-call limit so a hung target app, browser or network can never wedge the server.
fn tool_timeout(name: &str, a: &Value) -> Duration {
    match name {
        "PowerShell" => {
            let t = a.get("timeout").and_then(|v| v.as_f64()).unwrap_or(30.0).clamp(5.0, 600.0);
            Duration::from_secs_f64(t + 15.0)
        }
        "Look" => {
            let r = a.get("record_seconds").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 60.0);
            Duration::from_secs_f64(r + 35.0)
        }
        "Wait" => {
            let d = a.get("duration").and_then(|v| v.as_f64()).unwrap_or(1.0).clamp(0.0, 120.0);
            Duration::from_secs_f64(d + 15.0)
        }
        "WaitFor" => {
            let s = a.get("timeout").and_then(|v| v.as_f64()).unwrap_or(10.0).clamp(0.0, 300.0);
            Duration::from_secs_f64(s + 15.0)
        }
        "Browser" => Duration::from_secs(40),
        "Batch" => Duration::from_secs(180),
        _ => Duration::from_secs(45),
    }
}

/// `computer`: in hub mode, the computer a ReportProblem is about (recorded on the hub).
pub async fn call_on(st: &Arc<AppState>, name: &str, args: Value, computer: Option<&str>) -> Value {
    let t0 = std::time::Instant::now();
    let args_sum = truncate_chars(&args.to_string(), 180);
    // The user's Pause/Stop (overlay bar or /ui) halts every tool except ReportProblem.
    if name != "ReportProblem" {
        let cur = st.control.state();
        if cur != crate::control::RunState::Running {
            let tag = if cur == crate::control::RunState::Paused { "paused" } else { "stopped" };
            let msg = st.control.refusal_message(cur);
            st.control.record(name, args_sum, tag, 0, msg.clone(), true);
            return json!({"content": [{"type": "text", "text": msg}], "isError": true});
        }
    }
    #[cfg(windows)]
    let ov_theme = args.get("overlay_theme").and_then(|v| v.as_str()).map(String::from);
    #[cfg(windows)]
    let ov_on = args.get("overlay").and_then(|v| v.as_bool()).unwrap_or(true);
    #[cfg(windows)]
    if ov_on && matches!(name, "Snapshot" | "Look" | "Screenshot") {
        st.overlay.notify(crate::overlay::OverlayEvent {
            kind: crate::overlay::ActionKind::Scan,
            target_hwnd: crate::desktop::foreground(),
            point: None,
            caption: format!("Scanning ({name})..."),
            step: format!("{name} running"),
            next_step: None,
            highlight_rect: None,
            theme_override: ov_theme.clone(),
        });
    }
    let res = if name == "ReportProblem" {
        let host = computer.map(String::from).unwrap_or_else(|| {
            st.hub.as_ref().map(|h| h.cfg.name.clone()).or_else(|| st.node.as_ref().map(|n| n.name.clone())).unwrap_or_else(crate::hub::host_name)
        });
        report_problem(st, &args, &host).map(Out::Text)
    } else {
        let lim = tool_timeout(name, &args);
        match tokio::time::timeout(lim, dispatch(st, name, &args)).await {
            Ok(r) => r,
            Err(_) => Err(format!("timed out after {}s (target application, browser, or network did not respond)", lim.as_secs())),
        }
    };
    {
        let (is_err, preview) = match &res {
            Ok(Out::Text(t)) => (false, truncate_chars(t, 280)),
            Ok(Out::Json(j)) => (false, truncate_chars(&j.to_string(), 280)),
            Ok(Out::Content(c)) => {
                let first = c.first().and_then(|b| b.get("text")).and_then(|v| v.as_str()).unwrap_or("[media]");
                (false, truncate_chars(first, 280))
            }
            Err(e) => (true, truncate_chars(e, 280)),
        };
        st.control.record(name, args_sum, if is_err { "error" } else { "ok" }, t0.elapsed().as_millis() as u64, preview, is_err);
        #[cfg(windows)]
        if ov_on && is_err {
            st.overlay.notify(crate::overlay::OverlayEvent {
                kind: crate::overlay::ActionKind::Error,
                target_hwnd: None,
                point: None,
                caption: format!("{name} failed"),
                step: format!("{name} error"),
                next_step: None,
                highlight_rect: None,
                theme_override: ov_theme,
            });
        }
    }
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
        Err(e) => {
            let hint = next_best_action_hint(name, &e);
            let txt = match hint {
                Some(h) => format!("Error executing tool {name}: {e}\n[Next best action: {h}]"),
                None => format!("Error executing tool {name}: {e}"),
            };
            json!({"content": [{"type": "text", "text": txt}], "isError": true})
        }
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

pub fn resolve_path(p: &str) -> std::path::PathBuf {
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
    if let Some(res) = crate::fs_extra::try_run_extra(a) { return res; }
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
                crate::undo::record_before_write(&path, "FileSystem.write");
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

// ---------------------------------------------------------------- verify-after-act (Type / MultiEdit)

/// What a text field should contain after typing.
pub enum Expect {
    /// clear=true: the field must equal the text
    Exact(String),
    /// caret_position=start
    Starts(String),
    /// caret_position=end
    Ends(String),
    /// caret_position=idle: the text must be somewhere in the field
    Contains(String),
}

impl Expect {
    pub fn new(text: &str, clear: bool, caret: &str) -> Expect {
        let t = text.replace('\r', "");
        if clear {
            Expect::Exact(t)
        } else if caret == "start" {
            Expect::Starts(t)
        } else if caret == "end" {
            Expect::Ends(t)
        } else {
            Expect::Contains(t)
        }
    }
    pub fn ok(&self, v: &str) -> bool {
        // single-line fields drop newlines; compare without them as well
        let flat = |s: &str| s.replace(['\n', '\r'], "");
        let m = |v: &str, t: &str| match self {
            Expect::Exact(_) => v == t || v.trim_end() == t.trim_end(),
            Expect::Starts(_) => v.starts_with(t),
            Expect::Ends(_) => v.ends_with(t) || v.trim_end().ends_with(t.trim_end()),
            Expect::Contains(_) => v.contains(t),
        };
        let t = self.text();
        m(v, t) || m(&flat(v), &flat(t))
    }
    /// Password fields read back as bullets: compare the length only.
    pub fn ok_field(&self, f: &FieldState) -> bool {
        if f.password {
            let n = f.value.chars().count();
            let want = self.text().chars().count();
            return if matches!(self, Expect::Exact(_)) { n == want } else { n >= want };
        }
        self.ok(&f.value)
    }
    pub fn text(&self) -> &str {
        match self {
            Expect::Exact(t) | Expect::Starts(t) | Expect::Ends(t) | Expect::Contains(t) => t,
        }
    }
}

/// A text field read back after typing.
pub struct FieldState {
    pub name: String,
    pub kind: String,
    pub value: String,
    pub password: bool,
}

fn quote_val(s: &str) -> String {
    let n = s.chars().count();
    if n > 400 {
        let head: String = s.chars().take(200).collect();
        let tail: String = s.chars().skip(n - 150).collect();
        format!("{:?} ... {:?} ({n} characters)", head, tail)
    } else {
        format!("{s:?}")
    }
}

/// One line for the tool result, e.g. `Typed into "Email" (text field). Field now contains: "a@b.c"`,
/// plus a loud WARNING when the read-back differs from what was intended.
pub fn readback_line(f: Option<&FieldState>, exp: &Expect) -> (String, bool) {
    let Some(f) = f else {
        return ("Could not read the field back to verify it (take a Snapshot to check).".into(), true);
    };
    let what = match (f.name.trim().is_empty(), f.kind.trim().is_empty()) {
        (false, false) => format!("{:?} ({})", f.name.trim(), f.kind),
        (false, true) => format!("{:?}", f.name.trim()),
        (true, false) => format!("the {}", f.kind),
        (true, true) => "the field".into(),
    };
    let ok = exp.ok(&f.value);
    if f.password {
        let n = f.value.chars().count();
        let want = exp.text().chars().count();
        let ok = match exp {
            Expect::Exact(_) => n == want,
            _ => n >= want,
        };
        let mut s = format!("Typed into {what}. Field now contains {n} characters (password field, not shown).");
        if !ok {
            s.push_str(&format!("\nWARNING: the password field has {n} characters but you typed {want}; fix it before submitting."));
        }
        return (s, ok);
    }
    let mut s = format!("Typed into {what}. Field now contains: {}", quote_val(&f.value));
    if !ok {
        let how = match exp {
            Expect::Exact(_) => "",
            Expect::Starts(_) => " at the start",
            Expect::Ends(_) => " at the end",
            Expect::Contains(_) => "",
        };
        s.push_str(&format!(
            "\nWARNING: field contains {} but you typed {}{how}; fix it before submitting.",
            quote_val(&f.value),
            quote_val(exp.text())
        ));
    }
    (s, ok)
}

// ---------------------------------------------------------------- ReportProblem

pub fn report_problem_tool() -> Value {
    json!({
        "name": "ReportProblem",
        "title": "Report Problem",
        "description": "Report a problem with this connector so it gets fixed. Call it WHENEVER a tool misbehaves (error, timeout, wrong element, typing that did not stick), returns something that looks wrong or incomplete, or you had to work around the connector (retries, another tool, guessing coordinates). Give a one-line summary plus what you expected and what actually happened; it takes a moment and does not interrupt the task. action=\"list\" returns recent open problems (for maintainers); action=\"resolve\" with id marks one fixed.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "summary": {"type": "string", "description": "One line: what went wrong (required for action=report)."},
                "details": {"type": "string", "description": "Steps, arguments used, error text, workaround."},
                "tool": {"type": "string", "description": "The tool that misbehaved, e.g. Type."},
                "expected": {"type": "string"},
                "actual": {"type": "string"},
                "severity": {"type": "string", "enum": ["low", "medium", "high", "critical"], "default": "medium"},
                "action": {"type": "string", "enum": ["report", "list", "resolve"], "default": "report"},
                "id": {"type": "string", "description": "Problem id for action=resolve."},
                "limit": {"type": "integer", "default": 20, "description": "action=list: how many recent problems."}
            },
            "additionalProperties": false
        },
        "annotations": {"title": "Report Problem", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false},
        "outputSchema": {"properties": {"result": {"type": "string"}}, "required": ["result"], "type": "object", "x-fastmcp-wrap-result": true},
        "_meta": {"fastmcp": {"tags": []}}
    })
}

static PROBLEMS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Appends to / reads `<config dir>/problems.jsonl`. `computer` is the computer the problem was seen on.
pub fn report_problem(st: &AppState, a: &Value, computer: &str) -> R<String> {
    let path = st.cfg.dir.join("problems.jsonl");
    let action = arg_str(a, "action").unwrap_or_else(|| "report".into());
    let _g = PROBLEMS_LOCK.lock().unwrap();
    let read_all = || -> Vec<Value> {
        std::fs::read_to_string(&path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect()
    };
    let append = |v: &Value| -> R<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        writeln!(f, "{}", serde_json::to_string(v).unwrap_or_default()).map_err(|e| e.to_string())
    };
    let host = st.hub.as_ref().map(|h| h.cfg.name.clone()).or_else(|| st.node.as_ref().map(|n| n.name.clone())).unwrap_or_else(crate::hub::host_name);
    match action.as_str() {
        "report" => {
            let summary = arg_str(a, "summary").filter(|s| !s.trim().is_empty()).ok_or("summary is required")?;
            let id = format!("p-{}", &crate::util::rand_token(6).to_lowercase().replace(['-', '_'], "x"));
            let sev = arg_str(a, "severity").unwrap_or_else(|| "medium".into());
            let mut rec = json!({
                "id": id,
                "ts": chrono::Local::now().to_rfc3339(),
                "status": "open",
                "computer": computer,
                "recorded_on": host,
                "server_version": env!("CARGO_PKG_VERSION"),
                "os": crate::hub::local_os(),
                "severity": sev,
                "summary": summary,
            });
            for k in ["details", "tool", "expected", "actual"] {
                if let Some(v) = arg_str(a, k).filter(|s| !s.is_empty()) {
                    rec[k] = json!(v.chars().take(20000).collect::<String>());
                }
            }
            append(&rec)?;
            eprintln!("problem reported: {id} [{sev}] on {computer}: {summary}");
            Ok(format!("Recorded problem {id} (computer: {computer}, severity: {sev}). Thank you; carry on with the task."))
        }
        "resolve" => {
            let id = arg_str(a, "id").ok_or("id is required for action=resolve")?;
            if !read_all().iter().any(|r| r["id"] == id.as_str()) {
                return Err(format!("no problem with id {id}"));
            }
            append(&json!({"id": id, "status": "resolved", "ts": chrono::Local::now().to_rfc3339()}))?;
            Ok(format!("Marked {id} resolved."))
        }
        "list" => {
            let all = read_all();
            let resolved: std::collections::HashSet<String> =
                all.iter().filter(|r| r["status"] == "resolved").filter_map(|r| r["id"].as_str().map(String::from)).collect();
            let open: Vec<&Value> = all.iter().filter(|r| r["status"] == "open" && !resolved.contains(r["id"].as_str().unwrap_or(""))).collect();
            let limit = arg_i64(a, "limit").unwrap_or(20).clamp(1, 500) as usize;
            let recent: Vec<&Value> = open.iter().rev().take(limit).copied().collect();
            if recent.is_empty() {
                return Ok(format!("No open problems recorded on {host}."));
            }
            let lines: Vec<String> = recent.iter().map(|r| serde_json::to_string(r).unwrap_or_default()).collect();
            Ok(format!("{} open problem(s) on {host} (newest first, showing {}):\n{}", open.len(), recent.len(), lines.join("\n")))
        }
        o => Err(format!("unknown action {o:?}; use report, list or resolve")),
    }
}

/// Additive changes to the stock tool list: guidance that makes select-all/copy/paste shortcuts
/// unnecessary (the Gemini app stops a run with a consent pop-up on those), and Snapshot full_values.
pub fn patch_tool_list(tools: &mut [Value]) {
    const NO_CLIPBOARD: &str = " Never needed for select-all/copy/paste/cut: use Type with clear=true to replace a field's whole text, Type to insert text, and Snapshot (full_values=true) or Scrape to read text.";
    for t in tools.iter_mut() {
        let name = t["name"].as_str().unwrap_or("").to_string();
        let add = match name.as_str() {
            "Shortcut" => " Not for select-all/copy/paste/cut (cmd/ctrl+A, C, V, X): use Type clear=true to replace text, Snapshot/Scrape to read text, Type to insert text.".to_string(),
            "Type" => " clear=true replaces the field's entire contents (the server selects all and deletes by itself), so never press cmd/ctrl+A first; caret_position='start'/'end' inserts at the start/end. The result reads the field back (Field now contains: ...) and starts with WARNING if it does not match what you typed.".to_string(),
            "Clipboard" => format!(" Prefer not to use it: the user's app may ask for permission.{NO_CLIPBOARD}"),
            "MultiEdit" => " Each field's whole contents are replaced and read back.".to_string(),
            "Snapshot" => " full_values=true shows text field values whole and exact (otherwise cut at 200 characters): read text this way instead of copying it.".to_string(),
            "Batch" => " Do not put select-all/copy/paste/cut shortcuts in steps: use Type clear=true, Snapshot full_values=true or Scrape.".to_string(),
            "Look" => " Reading what is on screen or in a file this way replaces select-all/copy/paste.".to_string(),
            "Browser" => " Use form_fill / fill instead of select-all/copy/paste/cut shortcuts.".to_string(),
            _ => String::new(),
        };
        if !add.is_empty() {
            if let Some(d) = t["description"].as_str() {
                t["description"] = Value::String(format!("{d}{add}"));
            }
        }
        if name == "Snapshot" {
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                p.insert("full_values".into(), json!({"type": "boolean", "default": false, "description": "Show text field values in full and exactly (escaped) instead of cut at 200 characters."}));
            }
        }
    }
}

fn next_best_action_hint(tool: &str, err: &str) -> Option<&'static str> {
    let e = err.to_ascii_lowercase();
    if e.contains("timed out") || e.contains("timeout") {
        return Some(match tool {
            "PowerShell" => "Retry with a larger `timeout`, or pass `background: true` and poll `action: \"status\"`.",
            "Browser" => "Run `Browser(action=\"smart_wait\")` or `Browser(action=\"tabs\")` to verify the tab is responsive.",
            _ => "Retry with a narrower scope or check target app responsiveness with `Process` or `Computers`.",
        });
    }
    if e.contains("cdp") || e.contains("remote debugging") || e.contains("no browser tabs") {
        return Some("Run `Browser(action=\"configure_autonomy\")` once or verify Chrome/Edge is open with remote debugging enabled.");
    }
    if e.contains("no such file") || e.contains("cannot find the path") || e.contains("not found") {
        if tool == "FileSystem" {
            return Some("Use `FileSystem(mode=\"list\")` or `FileSystem(mode=\"search\")` on the parent directory to verify exact paths.");
        }
    }
    if e.contains("label") && matches!(tool, "Click" | "Type" | "Move" | "Scroll") {
        return Some("Run `Snapshot()` to refresh element labels before targeting by label ID.");
    }
    None
}
