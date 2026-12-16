//! Native cross-platform terminal engine behind the existing `PowerShell` tool (frozen tool surface).
//! Features:
//! - `shell`: auto | zsh | bash | sh | pwsh | powershell | cmd (auto = OS native default)
//! - Enhanced one-shot commands: `cwd`, `env`, `timeout` (process-tree kill), stdout/stderr separation,
//!   exit code, duration, and `head`/`tail`/`grep` output paging
//! - Persistent named PTY sessions (`session` + `action`: start | run | read | send | list | close):
//!   preserves cwd, env vars, interactive REPLs (python/node/shell), `ctrl-c`, password-prompt detection,
//!   idle timeout (15m), max 8 sessions
//! - Detached background jobs (`detach: true`, `action`: job_status | job_list | job_cancel, `job_id`)

use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::util::truncate_chars;

const MAX_SESSIONS: usize = 8;
const SESSION_IDLE_TTL: Duration = Duration::from_secs(900);
const MAX_BUF_BYTES: usize = 256 * 1024;

struct PtyBuf {
    data: Vec<u8>,
    eof: bool,
}

struct PtySession {
    name: String,
    shell_name: String,
    child: Child,
    stdin: ChildStdin,
    buf: Arc<(Mutex<PtyBuf>, Condvar)>,
    read_pos: usize,
    last_used: Instant,
    created_at: Instant,
}

struct BgJob {
    id: String,
    shell_name: String,
    command: String,
    pid: u32,
    started: Instant,
    finished: Option<Instant>,
    exit_code: Option<i32>,
    cancelled: bool,
    output: Arc<Mutex<Vec<u8>>>,
}

static SESSIONS: OnceLock<Mutex<HashMap<String, PtySession>>> = OnceLock::new();
static JOBS: OnceLock<Mutex<HashMap<String, Arc<Mutex<BgJob>>>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, PtySession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn jobs() -> &'static Mutex<HashMap<String, Arc<Mutex<BgJob>>>> {
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// macOS always has zsh. Many Linux systems do not, so take what is there.
#[cfg(not(windows))]
fn unix_shell() -> (&'static str, &'static str) {
    static FOUND: std::sync::OnceLock<(&str, &str)> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        [("zsh", "/bin/zsh"), ("zsh", "/usr/bin/zsh"), ("bash", "/bin/bash"), ("bash", "/usr/bin/bash")]
            .into_iter()
            .find(|(_, path)| std::path::Path::new(path).exists())
            .unwrap_or(("sh", "/bin/sh"))
    })
}

fn resolve_shell(requested: Option<&str>) -> (&'static str, &'static str, Vec<&'static str>) {
    let req = requested.unwrap_or("auto").trim().to_ascii_lowercase();
    #[cfg(not(windows))]
    {
        match req.as_str() {
            "bash" => ("bash", "/bin/bash", vec!["-lc"]),
            "sh" => ("sh", "/bin/sh", vec!["-c"]),
            "pwsh" => ("pwsh", "pwsh", vec!["-NoProfile", "-Command"]),
            "zsh" => ("zsh", "/bin/zsh", vec!["-lc"]),
            _ => {
                let (name, path) = unix_shell();
                (name, path, vec![if name == "sh" { "-c" } else { "-lc" }])
            }
        }
    }
    #[cfg(windows)]
    {
        match req.as_str() {
            "cmd" => ("cmd", "cmd.exe", vec!["/C"]),
            "pwsh" => ("pwsh", "pwsh.exe", vec!["-NoProfile", "-Command"]),
            "bash" => ("bash", "bash.exe", vec!["-lc"]),
            _ => ("powershell", "powershell.exe", vec!["-NoProfile", "-Command"]),
        }
    }
}

fn resolve_interactive_shell(requested: Option<&str>) -> (&'static str, &'static str) {
    let req = requested.unwrap_or("auto").trim().to_ascii_lowercase();
    #[cfg(not(windows))]
    {
        match req.as_str() {
            "bash" => ("bash", "/bin/bash"),
            "sh" => ("sh", "/bin/sh"),
            "pwsh" => ("pwsh", "pwsh"),
            "zsh" => ("zsh", "/bin/zsh"),
            _ => unix_shell(),
        }
    }
    #[cfg(windows)]
    {
        match req.as_str() {
            "cmd" => ("cmd", "cmd.exe"),
            "pwsh" => ("pwsh", "pwsh.exe"),
            _ => ("powershell", "powershell.exe"),
        }
    }
}

fn has_paging_opts(a: &Value) -> bool {
    a.get("grep").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty())
        || a.get("head").and_then(|v| v.as_u64()).is_some()
        || a.get("tail").and_then(|v| v.as_u64()).is_some()
}

fn apply_paging(text: &str, a: &Value) -> String {
    if !has_paging_opts(a) {
        return truncate_chars(text, 16_000);
    }
    let mut lines: Vec<&str> = text.lines().collect();
    if let Some(pat) = a.get("grep").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        let low = pat.to_ascii_lowercase();
        lines.retain(|l| l.to_ascii_lowercase().contains(&low));
    }
    if let Some(h) = a.get("head").and_then(|v| v.as_u64()) {
        lines.truncate(h as usize);
    }
    if let Some(t) = a.get("tail").and_then(|v| v.as_u64()) {
        let n = t as usize;
        if lines.len() > n {
            lines = lines.split_off(lines.len() - n);
        }
    }
    truncate_chars(&lines.join("\n"), 16_000)
}

fn detect_password_prompt(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("password:") || low.contains("[sudo] password") || low.contains("enter passphrase")
}

fn evict_idle_sessions(map: &mut HashMap<String, PtySession>) {
    let now = Instant::now();
    let expired: Vec<String> = map
        .iter()
        .filter(|(_, s)| now.duration_since(s.last_used) > SESSION_IDLE_TTL)
        .map(|(k, _)| k.clone())
        .collect();
    for k in expired {
        if let Some(mut s) = map.remove(&k) {
            let _ = s.child.kill();
            let _ = s.child.wait();
        }
    }
}

/// Main entry point for the upgraded `PowerShell` (native terminal) tool (without overlay handle).
pub async fn run_terminal(a: &Value) -> Result<String, String> {
    run_terminal_with_overlay(a, None).await
}

/// Main entry point for `PowerShell` with live `OverlayHandle` wiring for `SafetyGate` pills.
pub async fn run_terminal_with_overlay(
    a: &Value,
    overlay: Option<&crate::overlay::OverlayHandle>,
) -> Result<String, String> {
    let action = a
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let session = a
        .get("session")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let detach = a.get("detach").and_then(|v| v.as_bool()).unwrap_or(false);

    // Wave 13 [W13-02]: Pre-action SafetyGate check for destructive shell commands with live desktop pill.
    if let Some(cmd_str) = a.get("command").and_then(|v| v.as_str()) {
        if let Some(reason) = crate::safety_gate::classify_shell_command(cmd_str) {
            let preview = truncate_chars(cmd_str.trim(), 56);
            crate::safety_gate::global_gate()
                .check_async(
                    "PowerShell",
                    &preview,
                    reason,
                    crate::interrupt::global(),
                    |info| {
                        if let Some(ov) = overlay {
                            ov.notify_safety_gate(info);
                        }
                    },
                )
                .await?;
        }
    }

    // 1. Background job management
    match action.as_str() {
        "job_list" => return Ok(job_list()),
        "job_status" => {
            let jid = a.get("job_id").and_then(|v| v.as_str()).ok_or("job_status requires 'job_id'")?;
            return job_status(jid, a);
        }
        "job_cancel" => {
            let jid = a.get("job_id").and_then(|v| v.as_str()).ok_or("job_cancel requires 'job_id'")?;
            return job_cancel(jid);
        }
        "list" if session.is_none() && a.get("command").is_none() => return Ok(session_list()),
        _ => {}
    }

    if detach {
        let a_c = a.clone();
        return tokio::task::spawn_blocking(move || start_bg_job(&a_c))
            .await
            .map_err(|e| format!("job spawn: {e}"))?;
    }

    // 2. Persistent PTY session operations
    if let Some(sname) = session {
        let a_c = a.clone();
        let act = if action.is_empty() {
            if a.get("command").is_some() { "run".to_string() } else { "read".to_string() }
        } else {
            action
        };
        return tokio::task::spawn_blocking(move || run_session_op(&sname, &act, &a_c))
            .await
            .map_err(|e| format!("session op: {e}"))?;
    }

    // 3. Fast pre-warmed shell pool for simple stateless single-line commands (or explicit fast=true)
    let want_fast = a.get("fast").and_then(|v| v.as_bool());
    let cmd_opt = a.get("command").and_then(|v| v.as_str());
    let has_env_or_shell = a.get("env").is_some() || a.get("shell").is_some();
    #[cfg(windows)]
    let has_custom = has_env_or_shell || a.get("cwd").is_some();
    #[cfg(not(windows))]
    let has_custom = has_env_or_shell;
    if let Some(cmd_s) = cmd_opt {
        let safe_auto = !has_custom
            && !cmd_s.contains('\n')
            && !cmd_s.contains("exit ")
            && cmd_s.trim() != "exit"
            && !cmd_s.contains("exec ");
        if want_fast == Some(true) || (want_fast.is_none() && safe_auto) {
            let to = a.get("timeout").and_then(|v| v.as_u64()).unwrap_or(30).clamp(1, 600);
            match run_warm_shell(cmd_s, to, a).await {
                Ok(res) => return Ok(res),
                Err((true, e)) => return Err(e), // already started executing: never re-run!
                Err((false, _)) => {}
            }
        }
    }

    // 4. One-shot command with cwd, env, process-group timeout, stdout/stderr separation, and paging
    run_oneshot(a).await
}

async fn run_oneshot(a: &Value) -> Result<String, String> {
    let cmd_str = a
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or("command required (or specify session/action)")?;
    let (shell_name, bin, base_args) = resolve_shell(a.get("shell").and_then(|v| v.as_str()));
    let timeout_secs = a.get("timeout").and_then(|v| v.as_u64()).unwrap_or(30).clamp(1, 600);
    let cwd = a.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
    let env_map: Vec<(String, String)> = a
        .get("env")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let t0 = Instant::now();
    let mut cmd = tokio::process::Command::new(bin);
    for ba in &base_args {
        cmd.arg(ba);
    }
    cmd.arg(cmd_str)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(ref dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in &env_map {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        // Put child in its own process group so timeout kills the entire process tree
        unsafe {
            cmd.pre_exec(|| {
                libc_setpgid_self();
                Ok(())
            });
        }
    }

    let child = cmd.spawn().map_err(|e| format!("spawn {shell_name}: {e}"))?;
    let pid = child.id();

    match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let dt = t0.elapsed().as_millis();
            let code = out.status.code().unwrap_or(-1);
            let stdout_raw = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr_raw = String::from_utf8_lossy(&out.stderr).to_string();
            let stdout = apply_paging(&stdout_raw, a);
            let stderr = apply_paging(&stderr_raw, a);
            let mut resp = format!("[shell={shell_name} | exit={code} | {dt}ms]\n");
            if !stdout.is_empty() {
                resp.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !stdout.is_empty() {
                    resp.push_str("\n--- stderr ---\n");
                }
                resp.push_str(&stderr);
            }
            if stdout.is_empty() && stderr.is_empty() {
                resp.push_str("(no output)");
            }
            Ok(resp)
        }
        Ok(Err(e)) => Err(format!("[shell={shell_name}] wait failed: {e}")),
        Err(_) => {
            if let Some(p) = pid {
                kill_process_tree(p);
            }
            Err(format!(
                "[shell={shell_name} | TIMEOUT after {timeout_secs}s] Killed process tree (pid={:?}).",
                pid
            ))
        }
    }
}

#[cfg(unix)]
fn libc_setpgid_self() {
    extern "C" {
        fn setpgid(pid: i32, pgid: i32) -> i32;
    }
    unsafe {
        let _ = setpgid(0, 0);
    }
}

fn kill_process_tree(pid: u32) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe {
            // Negative PID kills the entire process group
            let _ = kill(-(pid as i32), 9);
            let _ = kill(pid as i32, 9);
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
    }
}

fn spawn_pty_session(name: &str, a: &Value) -> Result<PtySession, String> {
    let (shell_name, shell_bin) = resolve_interactive_shell(a.get("shell").and_then(|v| v.as_str()));
    let cwd = a.get("cwd").and_then(|v| v.as_str()).map(str::to_string);

    #[cfg(not(windows))]
    let mut cmd = {
        // Real POSIX PTY bridge via stdlib Python3 pty.openpty() — supports interactive REPLs, ctrl-c, zsh/bash
        let py_bridge = r#"
import os, pty, select, signal, sys, termios, fcntl, struct
signal.signal(signal.SIGTERM, lambda s, f: sys.exit(0))
shell = sys.argv[1]
master, slave = pty.openpty()
try:
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
    attrs = termios.tcgetattr(slave)
    attrs[3] &= ~termios.ECHO
    termios.tcsetattr(slave, termios.TCSANOW, attrs)
except Exception:
    pass
pid = os.fork()
if pid == 0:
    os.setsid()
    os.dup2(slave, 0); os.dup2(slave, 1); os.dup2(slave, 2)
    os.close(master); os.close(slave)
    os.environ["TERM"] = "dumb"
    os.environ["PS1"] = ""
    os.environ["PROMPT"] = ""
    os.execv(shell, [shell, "--no-zle"] if "zsh" in shell else [shell])
os.close(slave)
stdin_fd = sys.stdin.fileno()
stdout_fd = sys.stdout.fileno()
try:
    while True:
        r, _, _ = select.select([master, stdin_fd], [], [], 0.2)
        if master in r:
            try:
                data = os.read(master, 4096)
                if not data: break
                os.write(stdout_fd, data)
            except OSError:
                break
        if stdin_fd in r:
            data = os.read(stdin_fd, 4096)
            if not data: break
            os.write(master, data)
finally:
    try: os.killpg(pid, signal.SIGKILL)
    except Exception: pass
    try: os.waitpid(pid, os.WNOHANG)
    except Exception: pass
    try: os.close(master)
    except Exception: pass
"#;
        let mut c = Command::new("python3");
        c.args(["-u", "-c", py_bridge, shell_bin]);
        c
    };

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new(shell_bin);
        if shell_name == "powershell" || shell_name == "pwsh" {
            c.args(["-NoLogo", "-NoProfile", "-NoExit"]);
        }
        c
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(ref dir) = cwd {
        cmd.current_dir(dir);
    }
    if let Some(env_obj) = a.get("env").and_then(|v| v.as_object()) {
        for (k, v) in env_obj {
            if let Some(sv) = v.as_str() {
                cmd.env(k, sv);
            }
        }
    }

    let mut child = cmd.spawn().map_err(|e| format!("spawn pty {shell_name}: {e}"))?;
    let stdin = child.stdin.take().ok_or("no stdin on pty session")?;
    let stdout = child.stdout.take().ok_or("no stdout on pty session")?;
    let buf = Arc::new((
        Mutex::new(PtyBuf {
            data: Vec::with_capacity(8192),
            eof: false,
        }),
        Condvar::new(),
    ));
    let buf_c = buf.clone();

    std::thread::spawn(move || {
        let mut rdr = stdout;
        let mut chunk = [0u8; 4096];
        while let Ok(n) = rdr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let (lock, cvar) = &*buf_c;
            if let Ok(mut g) = lock.lock() {
                g.data.extend_from_slice(&chunk[..n]);
                if g.data.len() > MAX_BUF_BYTES {
                    let drop_n = g.data.len() - MAX_BUF_BYTES;
                    g.data.drain(0..drop_n);
                }
                cvar.notify_all();
            }
        }
        let (lock, cvar) = &*buf_c;
        if let Ok(mut g) = lock.lock() {
            g.eof = true;
            cvar.notify_all();
        }
    });

    // Brief warmup so shell banner settles
    std::thread::sleep(Duration::from_millis(120));
    Ok(PtySession {
        name: name.to_string(),
        shell_name: shell_name.to_string(),
        child,
        stdin,
        buf,
        read_pos: 0,
        last_used: Instant::now(),
        created_at: Instant::now(),
    })
}

fn drain_new(sess: &mut PtySession) -> String {
    let (lock, _) = &*sess.buf;
    if let Ok(g) = lock.lock() {
        if sess.read_pos > g.data.len() {
            sess.read_pos = 0;
        }
        let slice = &g.data[sess.read_pos..];
        let s = String::from_utf8_lossy(slice).to_string();
        sess.read_pos = g.data.len();
        s
    } else {
        String::new()
    }
}

/// Event-driven wait for new PTY output using Condvar (zero polling sleep).
/// Returns `(new_text, eof)`.
fn wait_drain_new(sess: &mut PtySession, deadline: Instant) -> (String, bool) {
    let (lock, cvar) = &*sess.buf;
    let Ok(mut g) = lock.lock() else {
        return (String::new(), true);
    };
    let read_pos = sess.read_pos;
    if g.data.len() == read_pos && !g.eof {
        let now = Instant::now();
        if now < deadline {
            let rem = deadline.saturating_duration_since(now);
            let res = cvar.wait_timeout_while(g, rem, |st| st.data.len() == read_pos && !st.eof);
            g = match res {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
    if sess.read_pos > g.data.len() {
        sess.read_pos = 0;
    }
    let slice = &g.data[sess.read_pos..];
    let s = String::from_utf8_lossy(slice).to_string();
    sess.read_pos = g.data.len();
    (s, g.eof)
}

fn run_session_op(name: &str, action: &str, a: &Value) -> Result<String, String> {
    let mut map = sessions().lock().map_err(|_| "session lock poisoned")?;
    evict_idle_sessions(&mut map);

    match action {
        "list" => {
            if map.is_empty() {
                return Ok("No active persistent terminal sessions.".into());
            }
            let lines: Vec<String> = map
                .values()
                .map(|s| {
                    format!(
                        "- {} (shell={}, age={}s, idle={}s)",
                        s.name,
                        s.shell_name,
                        s.created_at.elapsed().as_secs(),
                        s.last_used.elapsed().as_secs()
                    )
                })
                .collect();
            Ok(format!("Active terminal sessions ({}):\n{}", map.len(), lines.join("\n")))
        }
        "close" => {
            if let Some(mut s) = map.remove(name) {
                let _ = s.child.kill();
                let _ = s.child.wait();
                Ok(format!("Closed terminal session '{name}'."))
            } else {
                Ok(format!("No active terminal session '{name}'."))
            }
        }
        "start" => {
            if map.contains_key(name) {
                return Ok(format!("Terminal session '{name}' is already running."));
            }
            if map.len() >= MAX_SESSIONS {
                return Err(format!("Max {MAX_SESSIONS} concurrent terminal sessions reached; close one first."));
            }
            let mut s = spawn_pty_session(name, a)?;
            let sh = s.shell_name.clone();
            let _ = drain_new(&mut s);
            map.insert(name.to_string(), s);
            Ok(format!("[shell={sh} | session={name}] Started persistent PTY session."))
        }
        "read" => {
            let s = map.get_mut(name).ok_or_else(|| format!("Session '{name}' not found (use action='start' or 'run')"))?;
            s.last_used = Instant::now();
            let out = drain_new(s);
            let mut resp = format!("[shell={} | session={name} | read]\n{}", s.shell_name, apply_paging(&out, a));
            if detect_password_prompt(&out) {
                resp.push_str("\n[PROMPT DETECTED: password/sudo prompt — ask user, never guess]");
            }
            Ok(resp)
        }
        "send" => {
            let s = map.get_mut(name).ok_or_else(|| format!("Session '{name}' not found"))?;
            s.last_used = Instant::now();
            let raw = a
                .get("input")
                .or_else(|| a.get("command"))
                .and_then(|v| v.as_str())
                .ok_or("send requires 'input' (or 'command')")?;
            let bytes: Vec<u8> = match raw.to_ascii_lowercase().as_str() {
                "ctrl-c" | "ctrl+c" | "^c" => vec![0x03],
                "ctrl-d" | "ctrl+d" | "^d" => vec![0x04],
                "enter" => b"\n".to_vec(),
                _ => {
                    let mut b = raw.as_bytes().to_vec();
                    if a.get("newline").and_then(|v| v.as_bool()).unwrap_or(true) {
                        b.push(b'\n');
                    }
                    b
                }
            };
            s.stdin.write_all(&bytes).map_err(|e| format!("pty write: {e}"))?;
            s.stdin.flush().ok();
            let wait_ms = a.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(250).min(5000);
            std::thread::sleep(Duration::from_millis(wait_ms));
            let out = drain_new(s);
            let mut resp = format!("[shell={} | session={name} | send]\n{}", s.shell_name, apply_paging(&out, a));
            if detect_password_prompt(&out) {
                resp.push_str("\n[PROMPT DETECTED: password/sudo prompt — ask user, never guess]");
            }
            Ok(resp)
        }
        "run" => {
            if !map.contains_key(name) {
                if map.len() >= MAX_SESSIONS {
                    return Err(format!("Max {MAX_SESSIONS} concurrent terminal sessions reached."));
                }
                let mut ns = spawn_pty_session(name, a)?;
                let _ = drain_new(&mut ns);
                map.insert(name.to_string(), ns);
            }
            let s = map.get_mut(name).unwrap();
            s.last_used = Instant::now();
            let cmd_str = a.get("command").and_then(|v| v.as_str()).ok_or("run requires 'command'")?;
            let timeout_ms = a.get("timeout").and_then(|v| v.as_u64()).unwrap_or(15).clamp(1, 120) * 1000;
            let t0 = Instant::now();
            let _ = drain_new(s);

            // Use a unique sentinel so we know immediately when the command finishes + its exit code!
            let marker = format!("__WMCP_DONE_{}__", crate::util::rand_token(6));
            #[cfg(not(windows))]
            let line = format!("{cmd_str}\nprintf '\\n{marker}:%d\\n' $?\n");
            #[cfg(windows)]
            let line = format!("{cmd_str}\r\nWrite-Output \"{marker}:$LASTEXITCODE\"\r\n");

            s.stdin.write_all(line.as_bytes()).map_err(|e| format!("pty write: {e}"))?;
            s.stdin.flush().ok();

            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            let mut acc = String::new();
            let mut exit_code: Option<i32> = None;

            loop {
                let (chunk, eof) = wait_drain_new(s, deadline);
                if !chunk.is_empty() {
                    acc.push_str(&chunk);
                }
                if let Some(pos) = acc.find(&marker) {
                    let after = &acc[pos + marker.len()..];
                    if let Some(nl) = after.find('\n') {
                        let code_str = after[..nl].trim().trim_start_matches(':').trim();
                        exit_code = code_str.parse::<i32>().ok().or(Some(0));
                        acc.truncate(pos);
                        break;
                    }
                }
                if eof || detect_password_prompt(&acc) || Instant::now() >= deadline {
                    break;
                }
            }

            // Strip echoed command line from PTY output for cleanliness
            let cleaned = acc.replace('\r', "");
            let dt = t0.elapsed().as_millis();
            let code_s = exit_code.map(|c| c.to_string()).unwrap_or_else(|| "running/interactive".into());
            let mut resp = format!(
                "[shell={} | session={name} | exit={code_s} | {dt}ms]\n{}",
                s.shell_name,
                apply_paging(cleaned.trim(), a)
            );
            if detect_password_prompt(&cleaned) {
                resp.push_str("\n[PROMPT DETECTED: password/sudo prompt — ask user, never guess]");
            }
            Ok(resp)
        }
        other => Err(format!(
            "Unknown session action '{other}'. Supported: start, run, read, send, list, close"
        )),
    }
}

fn session_list() -> String {
    let Ok(mut map) = sessions().lock() else {
        return "Session lock unavailable.".into();
    };
    evict_idle_sessions(&mut map);
    if map.is_empty() {
        return "No active persistent terminal sessions.".into();
    }
    let lines: Vec<String> = map
        .values()
        .map(|s| format!("- {} (shell={}, age={}s)", s.name, s.shell_name, s.created_at.elapsed().as_secs()))
        .collect();
    format!("Active terminal sessions ({}):\n{}", map.len(), lines.join("\n"))
}

fn start_bg_job(a: &Value) -> Result<String, String> {
    let cmd_str = a.get("command").and_then(|v| v.as_str()).ok_or("detach requires 'command'")?;
    let (shell_name, bin, base_args) = resolve_shell(a.get("shell").and_then(|v| v.as_str()));
    let mut cmd = Command::new(bin);
    for ba in &base_args {
        cmd.arg(ba);
    }
    cmd.arg(cmd_str)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = a.get("cwd").and_then(|v| v.as_str()) {
        cmd.current_dir(dir);
    }
    if let Some(env_obj) = a.get("env").and_then(|v| v.as_object()) {
        for (k, v) in env_obj {
            if let Some(sv) = v.as_str() {
                cmd.env(k, sv);
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc_setpgid_self();
                Ok(())
            });
        }
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn bg job: {e}"))?;
    let pid = child.id();
    let jid = format!("job_{}", crate::util::rand_token(6));
    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let job = Arc::new(Mutex::new(BgJob {
        id: jid.clone(),
        shell_name: shell_name.to_string(),
        command: truncate_chars(cmd_str, 120),
        pid,
        started: Instant::now(),
        finished: None,
        exit_code: None,
        cancelled: false,
        output: output.clone(),
    }));

    if let Ok(mut map) = jobs().lock() {
        // Evict finished jobs older than 30 minutes or when map exceeds 64 entries
        let now = Instant::now();
        map.retain(|_, j| {
            if let Ok(g) = j.lock() {
                if let Some(fin) = g.finished {
                    return now.duration_since(fin) < Duration::from_secs(1800);
                }
            }
            true
        });
        if map.len() >= 64 {
            let old_key = map.iter().find_map(|(k, j)| {
                j.lock().ok().and_then(|g| g.finished.map(|_| k.clone()))
            });
            if let Some(k) = old_key { map.remove(&k); }
        }
        map.insert(jid.clone(), job.clone());
    }

    let out1 = output.clone();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut b) {
                if n == 0 { break; }
                if let Ok(mut g) = out1.lock() {
                    g.extend_from_slice(&b[..n]);
                    if g.len() > MAX_BUF_BYTES { let d = g.len() - MAX_BUF_BYTES; g.drain(0..d); }
                }
            }
        });
    }
    let out2 = output.clone();
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut b) {
                if n == 0 { break; }
                if let Ok(mut g) = out2.lock() {
                    g.extend_from_slice(&b[..n]);
                    if g.len() > MAX_BUF_BYTES { let d = g.len() - MAX_BUF_BYTES; g.drain(0..d); }
                }
            }
        });
    }
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
        if let Ok(mut j) = job.lock() {
            j.finished = Some(Instant::now());
            j.exit_code = Some(code);
        }
    });

    Ok(format!(
        "[shell={shell_name} | job_id={jid} | pid={pid}] Detached background job started. Poll with action='job_status', job_id='{jid}' or cancel with action='job_cancel'."
    ))
}

fn job_status(jid: &str, a: &Value) -> Result<String, String> {
    let map = jobs().lock().map_err(|_| "jobs lock poisoned")?;
    let job = map.get(jid).ok_or_else(|| format!("Job '{jid}' not found"))?.clone();
    drop(map);
    let j = job.lock().map_err(|_| "job lock poisoned")?;
    let dur_ms = j
        .finished
        .unwrap_or_else(Instant::now)
        .duration_since(j.started)
        .as_millis();
    let state = if j.cancelled {
        "cancelled"
    } else if j.finished.is_some() {
        "done"
    } else {
        "running"
    };
    let code_s = j.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "-".into());
    let raw = j
        .output
        .lock()
        .map(|g| String::from_utf8_lossy(&g).to_string())
        .unwrap_or_default();
    let paged = apply_paging(&raw, a);
    Ok(format!(
        "[shell={} | job_id={jid} | state={state} | exit={code_s} | {dur_ms}ms]\n{}",
        j.shell_name,
        if paged.is_empty() { "(no output yet)".into() } else { paged }
    ))
}

fn job_cancel(jid: &str) -> Result<String, String> {
    let map = jobs().lock().map_err(|_| "jobs lock poisoned")?;
    let job = map.get(jid).ok_or_else(|| format!("Job '{jid}' not found"))?.clone();
    drop(map);
    let mut j = job.lock().map_err(|_| "job lock poisoned")?;
    if j.finished.is_none() {
        kill_process_tree(j.pid);
        j.cancelled = true;
        j.finished = Some(Instant::now());
    }
    Ok(format!("[job_id={jid} | pid={}] Cancelled background job process tree.", j.pid))
}

fn job_list() -> String {
    let Ok(map) = jobs().lock() else {
        return "Jobs lock unavailable.".into();
    };
    if map.is_empty() {
        return "No background jobs recorded.".into();
    }
    let mut lines = vec![format!("Background jobs ({}):", map.len())];
    for job in map.values() {
        if let Ok(j) = job.lock() {
            let state = if j.cancelled { "cancelled" } else if j.finished.is_some() { "done" } else { "running" };
            let dur = j.finished.unwrap_or_else(Instant::now).duration_since(j.started).as_millis();
            lines.push(format!("- {} [{}] exit={:?} {}ms: {}", j.id, state, j.exit_code, dur, j.command));
        }
    }
    lines.join("\n")
}


// ---------------------------------------------------------------------------
// Adaptive concurrent pre-warmed persistent shell pool:
// - Scales on demand up to 8 parallel workers (`MAX_WARM_SHELLS`)
// - Evicts excess idle workers above 2 (`RESTING_WARM_SHELLS`) after 60s idle
// - Zero-allocation raw `&[u8]` byte-slice sentinel matching (single UTF-8 conversion at end)
// - Per-worker `last_cwd` tracking + CWD-affinity pop to skip redundant `cd` overhead
// ---------------------------------------------------------------------------

const MAX_WARM_SHELLS: usize = 8;
const RESTING_WARM_SHELLS: usize = 2;
const WARM_IDLE_EVICT_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorkerCwd {
    Default,
    Dir(String),
    Unknown,
}

struct WarmShell {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
    shell_name: String,
    last_used: Instant,
    last_cwd: WorkerCwd,
}

struct ActiveGuard<'a>(&'a AtomicUsize);
impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Finds the first occurrence of `needle` in `haystack` using raw byte-slice scanning
/// (zero UTF-8 decoding, zero heap allocation).
#[inline]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let last_idx = haystack.len() - needle.len();
    let mut i = 0;
    while i <= last_idx {
        let Some(off) = haystack[i..=last_idx].iter().position(|&b| b == first) else {
            return None;
        };
        let pos = i + off;
        if &haystack[pos..pos + needle.len()] == needle {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

/// Parses an ASCII base-10 signed integer from a byte slice, trimming ASCII whitespace.
#[inline]
fn parse_ascii_i32(bytes: &[u8]) -> Option<i32> {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    std::str::from_utf8(&bytes[start..end]).ok()?.parse::<i32>().ok()
}

/// Zero-allocation byte-slice sentinel matcher for warm-shell stdout lines.
/// Checks prefix match first (common fast path), then falls back to subslice scan
/// for inline sentinels (including lines containing arbitrary non-UTF8 bytes).
/// Returns `Some((bytes_before_marker, exit_code))` if the sentinel is present.
#[inline]
fn parse_warm_sentinel_line<'a>(line: &'a [u8], marker: &[u8]) -> Option<(&'a [u8], i32)> {
    let pos = if line.starts_with(marker) {
        0
    } else {
        find_subslice(line, marker)?
    };
    let rest = &line[pos + marker.len()..];
    let exit_code = find_subslice(rest, b"__")
        .and_then(|end| parse_ascii_i32(&rest[..end]))
        .unwrap_or(0);
    Some((&line[..pos], exit_code))
}

#[cfg(not(windows))]
fn build_unix_warm_payload(cmd_str: &str, cd_target: Option<&str>, marker: &str) -> String {
    match cd_target {
        Some(c) => {
            let esc = c.replace('\'', "'\"'\"'");
            format!(
                "{{ cd -- '{esc}' && ( {{\n{cmd_str}\n}} ); }} 2>&1; printf '\\n{marker}%d__\\n' $?\n"
            )
        }
        None => format!("( {{\n{cmd_str}\n}} ) 2>&1; printf '\\n{marker}%d__\\n' $?\n"),
    }
}

fn default_shell_cwd() -> Option<String> {
    std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

struct WarmShellPool {
    max_workers: usize,
    resting_workers: usize,
    idle_evict_ttl: Duration,
    default_cwd: Option<String>,
    permits: Arc<tokio::sync::Semaphore>,
    idle: Mutex<Vec<WarmShell>>,
    reaper_scheduled: AtomicBool,
    active: AtomicUsize,
    hits: AtomicU64,
    spawns: AtomicU64,
    timeouts: AtomicU64,
    evictions: AtomicU64,
    cd_skips: AtomicU64,
    seq: AtomicU64,
}

impl WarmShellPool {
    fn new(max_workers: usize) -> Arc<Self> {
        Self::with_eviction(max_workers, RESTING_WARM_SHELLS, WARM_IDLE_EVICT_TTL)
    }

    fn with_eviction(
        max_workers: usize,
        resting_workers: usize,
        idle_evict_ttl: Duration,
    ) -> Arc<Self> {
        let cap = max_workers.max(1);
        let resting = resting_workers.min(cap);
        Arc::new(Self {
            max_workers: cap,
            resting_workers: resting,
            idle_evict_ttl,
            default_cwd: default_shell_cwd(),
            permits: Arc::new(tokio::sync::Semaphore::new(cap)),
            idle: Mutex::new(Vec::with_capacity(cap)),
            reaper_scheduled: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            hits: AtomicU64::new(0),
            spawns: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            cd_skips: AtomicU64::new(0),
            seq: AtomicU64::new(1),
        })
    }

    fn stats(&self) -> (usize, u64, u64) {
        let idle = self.idle.try_lock().map(|p| p.len()).unwrap_or(0);
        (
            idle,
            self.hits.load(Ordering::Relaxed),
            self.spawns.load(Ordering::Relaxed),
        )
    }

    /// Evicts excess idle workers above `resting_workers` whose `last_used` age >= `idle_evict_ttl`.
    /// Returns `(evicted_workers, next_check_delay)`.
    fn collect_expired_idle(&self, now: Instant) -> (Vec<WarmShell>, Option<Duration>) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let mut evicted = Vec::new();
        while idle.len() > self.resting_workers {
            let age = now.saturating_duration_since(idle[0].last_used);
            if age >= self.idle_evict_ttl {
                evicted.push(idle.remove(0));
            } else {
                let wait = self.idle_evict_ttl.saturating_sub(age);
                return (evicted, Some(wait));
            }
        }
        (evicted, None)
    }

    /// Schedules at most one lightweight background reaper task when idle workers exceed `resting_workers`.
    /// Uses a `Weak` reference so the reaper never extends pool lifetime.
    fn maybe_schedule_reaper(self: &Arc<Self>) {
        if self
            .reaper_scheduled
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(pool) = weak.upgrade() else {
                    break;
                };
                let (evicted, next_wait) = pool.collect_expired_idle(Instant::now());
                if !evicted.is_empty() {
                    pool.evictions
                        .fetch_add(evicted.len() as u64, Ordering::Relaxed);
                    for w in evicted {
                        kill_and_reap(w).await;
                    }
                }
                match next_wait {
                    Some(dur) => {
                        drop(pool);
                        tokio::time::sleep(dur).await;
                    }
                    None => {
                        pool.reaper_scheduled.store(false, Ordering::Release);
                        let still_excess = pool
                            .idle
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .len()
                            > pool.resting_workers;
                        if still_excess
                            && pool
                                .reaper_scheduled
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                        {
                            continue;
                        }
                        break;
                    }
                }
            }
        });
    }

    /// Pops a live idle worker, preferring the most recently used worker whose `last_cwd`
    /// already matches `desired_cwd` to maximize redundant-`cd` skips.
    fn pop_live_idle(&self, desired_cwd: &WorkerCwd) -> Option<WarmShell> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        // First pass: remove any dead workers from the back while searching for a CWD match.
        let mut i = idle.len();
        while i > 0 {
            i -= 1;
            if !matches!(idle[i].child.try_wait(), Ok(None)) {
                idle.remove(i);
                continue;
            }
            if &idle[i].last_cwd == desired_cwd {
                return Some(idle.remove(i));
            }
        }
        // Fallback: pop the hottest (most recently used) live worker.
        while let Some(mut cand) = idle.pop() {
            if matches!(cand.child.try_wait(), Ok(None)) {
                return Some(cand);
            }
        }
        None
    }

    fn return_idle(self: &Arc<Self>, mut ws: WarmShell) -> Option<WarmShell> {
        ws.last_used = Instant::now();
        let (overflow, needs_reaper) = {
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            if idle.len() < self.max_workers {
                idle.push(ws);
                (None, idle.len() > self.resting_workers)
            } else {
                (Some(ws), idle.len() > self.resting_workers)
            }
        };
        if needs_reaper {
            self.maybe_schedule_reaper();
        }
        overflow
    }

    /// Asynchronously replaces a killed worker in the background when a slot is free,
    /// without stalling other active workers or exceeding `max_workers`.
    fn spawn_replacement_if_needed(self: &Arc<Self>) {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(_permit) = pool.permits.clone().try_acquire_owned() else {
                return;
            };
            {
                let idle = pool.idle.lock().unwrap_or_else(|e| e.into_inner());
                if idle.len() >= pool.max_workers {
                    return;
                }
            }
            if let Ok(ws) = spawn_warm_shell().await {
                pool.spawns.fetch_add(1, Ordering::Relaxed);
                if let Some(overflow) = pool.return_idle(ws) {
                    kill_and_reap(overflow).await;
                }
            }
            // `_permit` drops after the replacement worker is placed in `idle`.
        });
    }

    /// Resolves the requested working directory into a `WorkerCwd` target.
    fn resolve_desired_cwd(&self, raw_cwd: Option<&str>) -> WorkerCwd {
        match raw_cwd.map(str::trim).filter(|s| !s.is_empty()) {
            Some(c) => {
                if self.default_cwd.as_deref() == Some(c) {
                    WorkerCwd::Default
                } else {
                    WorkerCwd::Dir(c.to_string())
                }
            }
            None => WorkerCwd::Default,
        }
    }

    /// Determines whether `cd` is needed for `ws` to execute in `desired_cwd`,
    /// returning `(payload, emitted_cd)`.
    fn build_payload_for_worker(
        &self,
        ws: &WarmShell,
        cmd_str: &str,
        raw_cwd: Option<&str>,
        desired_cwd: &WorkerCwd,
        marker: &str,
    ) -> (String, bool) {
        #[cfg(windows)]
        {
            let _ = (ws, desired_cwd);
            let emitted_cd = raw_cwd.map(str::trim).is_some_and(|s| !s.is_empty());
            if !emitted_cd {
                self.cd_skips.fetch_add(1, Ordering::Relaxed);
            }
            (build_windows_warm_payload(cmd_str, raw_cwd, marker), emitted_cd)
        }
        #[cfg(not(windows))]
        {
            let _ = raw_cwd;
            if &ws.last_cwd == desired_cwd {
                self.cd_skips.fetch_add(1, Ordering::Relaxed);
                (build_unix_warm_payload(cmd_str, None, marker), false)
            } else {
                let cd_target = match desired_cwd {
                    WorkerCwd::Dir(d) => Some(d.as_str()),
                    WorkerCwd::Default => self.default_cwd.as_deref(),
                    WorkerCwd::Unknown => None,
                };
                if cd_target.is_none() {
                    self.cd_skips.fetch_add(1, Ordering::Relaxed);
                }
                (
                    build_unix_warm_payload(cmd_str, cd_target, marker),
                    cd_target.is_some(),
                )
            }
        }
    }

    /// Runs `cmd_str` on an exclusive warm worker from the concurrent pool.
    /// Returns `Err((already_started, msg))` so callers never double-execute side-effect commands.
    async fn run_with_timeout(
        self: &Arc<Self>,
        cmd_str: &str,
        timeout: Duration,
        a: &Value,
    ) -> Result<String, (bool, String)> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let t0 = Instant::now();
        let deadline = tokio::time::Instant::now() + timeout;

        // Bound concurrency strictly at `max_workers` (8); waiting callers stay within `timeout`.
        let permit = tokio::time::timeout_at(deadline, self.permits.clone().acquire_owned())
            .await
            .map_err(|_| {
                (
                    false,
                    format!(
                        "warm shell pool busy (timed out waiting for worker after {}ms)",
                        timeout.as_millis()
                    ),
                )
            })?
            .map_err(|_| (false, "warm shell pool closed".to_string()))?;

        self.active.fetch_add(1, Ordering::Relaxed);
        let _active_guard = ActiveGuard(&self.active);

        // Monotonic per-process sequence guarantees collision-free sentinel markers under concurrency.
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let marker = format!("__WMCP_DONE_{}_{}_", std::process::id(), seq);
        let raw_cwd = a.get("cwd").and_then(|v| v.as_str());
        let desired_cwd = self.resolve_desired_cwd(raw_cwd);

        let mut from_idle = false;
        let mut ws = match self.pop_live_idle(&desired_cwd) {
            Some(w) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                from_idle = true;
                w
            }
            None => {
                self.spawns.fetch_add(1, Ordering::Relaxed);
                tokio::time::timeout_at(deadline, spawn_warm_shell())
                    .await
                    .map_err(|_| {
                        (
                            false,
                            format!(
                                "warm shell spawn timed out after {}ms",
                                timeout.as_millis()
                            ),
                        )
                    })?
                    .map_err(|e| (false, e))?
            }
        };

        let (payload, mut emitted_cd) =
            self.build_payload_for_worker(&ws, cmd_str, raw_cwd, &desired_cwd, &marker);

        // Write payload; if a popped idle worker closed its pipe before execution started,
        // transparently replace it once without ever double-executing a started command.
        let write_res = tokio::time::timeout_at(deadline, async {
            ws.stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(|e| format!("warm write: {e}"))?;
            ws.stdin
                .flush()
                .await
                .map_err(|e| format!("warm flush: {e}"))?;
            Ok::<(), String>(())
        })
        .await;

        let write_ok = match write_res {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) if from_idle => {
                kill_and_reap(ws).await;
                self.spawns.fetch_add(1, Ordering::Relaxed);
                ws = tokio::time::timeout_at(deadline, spawn_warm_shell())
                    .await
                    .map_err(|_| {
                        (
                            false,
                            format!(
                                "warm shell spawn timed out after {}ms",
                                timeout.as_millis()
                            ),
                        )
                    })?
                    .map_err(|se| (false, se))?;
                // Recompute payload for the fresh worker (which starts at WorkerCwd::Default).
                let (retry_payload, retry_emitted_cd) =
                    self.build_payload_for_worker(&ws, cmd_str, raw_cwd, &desired_cwd, &marker);
                emitted_cd = retry_emitted_cd;
                tokio::time::timeout_at(deadline, async {
                    ws.stdin
                        .write_all(retry_payload.as_bytes())
                        .await
                        .map_err(|we| (false, format!("warm write: {we}")))?;
                    ws.stdin
                        .flush()
                        .await
                        .map_err(|fe| (false, format!("warm flush: {fe}")))?;
                    Ok::<(), (bool, String)>(())
                })
                .await
                .map_err(|_| (false, format!("warm write timed out ({e})")))?
            }
            Ok(Err(e)) => Err((false, e)),
            Err(_) => Err((
                false,
                format!("warm write timed out after {}ms", timeout.as_millis()),
            )),
        };

        if let Err(e) = write_ok {
            kill_and_reap(ws).await;
            drop(_active_guard);
            drop(permit);
            self.spawn_replacement_if_needed();
            return Err(e);
        }

        let marker_bytes = marker.as_bytes();
        let read_fut = async {
            let mut out_bytes: Vec<u8> = Vec::with_capacity(4096);
            let mut buf: Vec<u8> = Vec::with_capacity(4096);
            let exit_code: i32 = loop {
                buf.clear();
                // Event-driven async pipe read (epoll/kqueue/IOCP) — zero polling sleep.
                let n = ws
                    .stdout
                    .read_until(b'\n', &mut buf)
                    .await
                    .map_err(|e| (true, format!("warm read: {e}")))?;
                if n == 0 {
                    return Err((true, "warm shell exited before completion marker".into()));
                }
                // Zero-allocation byte-slice sentinel matching (no per-line UTF-8 decoding).
                if let Some((before, code)) = parse_warm_sentinel_line(&buf, marker_bytes) {
                    if !before.is_empty() && out_bytes.len() < MAX_BUF_BYTES {
                        let take = before.len().min(MAX_BUF_BYTES - out_bytes.len());
                        out_bytes.extend_from_slice(&before[..take]);
                    }
                    break code;
                }
                if out_bytes.len() < MAX_BUF_BYTES {
                    let take = buf.len().min(MAX_BUF_BYTES - out_bytes.len());
                    out_bytes.extend_from_slice(&buf[..take]);
                }
            };
            // Trim trailing CR/LF in-place on raw bytes before single UTF-8 conversion.
            while matches!(out_bytes.last(), Some(b'\n' | b'\r')) {
                out_bytes.pop();
            }
            // Single zero-copy UTF-8 conversion for valid UTF-8, lossy fallback for binary output.
            let out = match String::from_utf8(out_bytes) {
                Ok(s) => s,
                Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
            };
            Ok::<(String, i32), (bool, String)>((out, exit_code))
        };

        let res = tokio::time::timeout_at(deadline, read_fut).await;
        match res {
            Ok(Ok((out, code))) => {
                #[cfg(not(windows))]
                if emitted_cd {
                    ws.last_cwd = if code == 0 {
                        desired_cwd
                    } else {
                        WorkerCwd::Unknown
                    };
                }
                #[cfg(windows)]
                let _ = emitted_cd;

                let shell_name = ws.shell_name.clone();
                // Push worker back to idle BEFORE releasing permit so waiting tasks immediately hit warm=true.
                let overflow = self.return_idle(ws);
                drop(_active_guard);
                drop(permit);
                if let Some(extra) = overflow {
                    kill_and_reap(extra).await;
                }
                let final_out = if has_paging_opts(a) {
                    let paged = apply_paging(&out, a);
                    crate::util::smart_truncate(&paged, 16000)
                } else {
                    crate::util::smart_truncate(&out, 16000)
                };
                let ms = t0.elapsed().as_millis();
                Ok(format!(
                    "[shell={shell_name} | warm=true | exit={code} | {ms}ms]\n{final_out}"
                ))
            }
            Ok(Err(e)) => {
                // Kill & reap ONLY this worker outside any pool lock, then free the slot.
                kill_and_reap(ws).await;
                drop(_active_guard);
                drop(permit);
                self.spawn_replacement_if_needed();
                Err(e)
            }
            Err(_) => {
                self.timeouts.fetch_add(1, Ordering::Relaxed);
                // Kill & reap ONLY the timed-out worker without stalling other pool workers.
                kill_and_reap(ws).await;
                drop(_active_guard);
                drop(permit);
                self.spawn_replacement_if_needed();
                let secs = timeout.as_secs();
                let label = if secs > 0 {
                    format!("{secs}s")
                } else {
                    format!("{}ms", timeout.as_millis())
                };
                Err((true, format!("warm shell command timed out after {label}")))
            }
        }
    }
}

fn warm_pool() -> &'static Arc<WarmShellPool> {
    static POOL: OnceLock<Arc<WarmShellPool>> = OnceLock::new();
    POOL.get_or_init(|| WarmShellPool::new(MAX_WARM_SHELLS))
}

async fn kill_and_reap(mut ws: WarmShell) {
    if let Some(pid) = ws.child.id() {
        #[cfg(windows)]
        let _ = tokio::task::spawn_blocking(move || kill_process_tree(pid)).await;
        #[cfg(not(windows))]
        kill_process_tree(pid);
    }
    let _ = ws.child.kill().await;
    let _ = ws.child.wait().await;
}

async fn spawn_warm_shell() -> Result<WarmShell, String> {
    #[cfg(windows)]
    let (shell_name, bin, args): (&str, &str, Vec<&str>) = (
        "powershell",
        "powershell.exe",
        vec!["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "-"],
    );
    #[cfg(not(windows))]
    let (shell_name, bin) = unix_shell();
    #[cfg(not(windows))]
    let args: Vec<&str> = match shell_name {
        "zsh" => vec!["--no-rcs"],
        "bash" => vec!["--norc", "--noprofile"],
        _ => vec![],
    };

    let mut cmd = tokio::process::Command::new(bin);
    for a in &args {
        cmd.arg(a);
    }
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("warm shell spawn: {e}"))?;
    let stdin = child.stdin.take().ok_or("warm shell stdin missing")?;
    let stdout = tokio::io::BufReader::new(child.stdout.take().ok_or("warm shell stdout missing")?);
    Ok(WarmShell {
        child,
        stdin,
        stdout,
        shell_name: shell_name.to_string(),
        last_used: Instant::now(),
        last_cwd: WorkerCwd::Default,
    })
}

/// Builds a strictly single-line PowerShell stdin payload using Base64 + [ScriptBlock]::Create
/// so multiline scripts, `#` comments, quotes, and `cwd` never trigger PowerShell's `>>` continuation hang.
pub(crate) fn build_windows_warm_payload(cmd_str: &str, cwd: Option<&str>, marker: &str) -> String {
    use base64::Engine;
    let script = match cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let esc = c.replace('\'', "''");
            format!("Push-Location -LiteralPath '{esc}'; try {{\n{cmd_str}\n}} finally {{ Pop-Location }}")
        }
        None => cmd_str.to_string(),
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(script.as_bytes());
    format!(
        "$LASTEXITCODE = 0; try {{ (& ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{b64}'))))) *>&1 }} catch {{ Write-Output $_.Exception.Message; $LASTEXITCODE = 1 }}; Write-Output (\"{marker}\" + $LASTEXITCODE + \"__\")\n"
    )
}

pub fn warm_pool_stats() -> (usize, u64, u64) {
    warm_pool().stats()
}

/// Returns Err((already_started, msg)) so callers never double-execute side-effect commands.
async fn run_warm_shell(cmd_str: &str, timeout_secs: u64, a: &Value) -> Result<String, (bool, String)> {
    warm_pool()
        .run_with_timeout(cmd_str, Duration::from_secs(timeout_secs), a)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn test_warm_shell_pool_concurrent_parallel_speedup() {
        let pool = WarmShellPool::new(MAX_WARM_SHELLS);
        let empty = json!({});

        // Pre-warm all 8 slots in parallel so wave 2 measures pure warm hits.
        let mut init_set = tokio::task::JoinSet::new();
        for i in 0..MAX_WARM_SHELLS {
            let p = Arc::clone(&pool);
            let a = empty.clone();
            init_set.spawn(async move {
                p.run_with_timeout(&format!("sleep 0.05; echo init_{i}"), Duration::from_secs(5), &a)
                    .await
            });
        }
        while let Some(res) = init_set.join_next().await {
            let out = res.unwrap().unwrap();
            assert!(out.contains("warm=true"), "expected warm=true, got: {out}");
        }

        // Wave 2: 8 parallel 250ms commands must execute simultaneously (~250-350ms, vs ~2000ms sequential).
        let t0 = Instant::now();
        let mut set = tokio::task::JoinSet::new();
        for i in 0..MAX_WARM_SHELLS {
            let p = Arc::clone(&pool);
            let a = empty.clone();
            set.spawn(async move {
                let res = p
                    .run_with_timeout(&format!("sleep 0.25; echo worker_{i}"), Duration::from_secs(5), &a)
                    .await;
                (i, res)
            });
        }
        let mut seen = [false; MAX_WARM_SHELLS];
        while let Some(joined) = set.join_next().await {
            let (i, res) = joined.unwrap();
            let out = res.unwrap();
            assert!(out.contains("warm=true"), "missing warm=true: {out}");
            assert!(out.contains(&format!("worker_{i}")), "missing worker_{i}: {out}");
            seen[i] = true;
        }
        let par_ms = t0.elapsed().as_millis();
        assert!(seen.iter().all(|&x| x));
        assert!(
            u128::from(par_ms) < crate::util::time_limit(750),
            "8 parallel 250ms warm commands took {par_ms}ms (expected <750ms for true 8-way parallelism)"
        );

        // Cap enforcement: 12 concurrent commands against an 8-worker pool must never exceed 8 spawns.
        let mut cap_set = tokio::task::JoinSet::new();
        for i in 0..12usize {
            let p = Arc::clone(&pool);
            let a = empty.clone();
            cap_set.spawn(async move {
                p.run_with_timeout(&format!("sleep 0.05; echo cap_{i}"), Duration::from_secs(5), &a)
                    .await
            });
        }
        while let Some(joined) = cap_set.join_next().await {
            let out = joined.unwrap().unwrap();
            assert!(out.contains("warm=true"), "expected warm=true: {out}");
        }
        let (idle, hits, spawns) = pool.stats();
        assert!(spawns <= MAX_WARM_SHELLS as u64, "pool exceeded max spawns: {spawns}");
        assert!(idle <= MAX_WARM_SHELLS, "idle exceeded cap: {idle}");
        assert!(hits >= 20, "expected >=20 warm hits across waves, got {hits}");
        let speedup = (MAX_WARM_SHELLS as f64 * 250.0) / (par_ms.max(1) as f64);
        eprintln!(
            "[bench] 8x parallel warm shell: {par_ms}ms vs ~2000ms sequential ({speedup:.2}x speedup, idle={idle}, hits={hits}, spawns={spawns})"
        );
    }

    #[tokio::test]
    async fn test_warm_shell_pool_adaptive_idle_eviction() {
        let pool = WarmShellPool::with_eviction(MAX_WARM_SHELLS, RESTING_WARM_SHELLS, Duration::from_millis(80));
        let empty = json!({});

        // Burst 6 parallel commands so 6 workers are spawned and placed in idle.
        let mut set = tokio::task::JoinSet::new();
        for i in 0..6usize {
            let p = Arc::clone(&pool);
            let a = empty.clone();
            set.spawn(async move {
                p.run_with_timeout(&format!("sleep 0.05; echo burst_{i}"), Duration::from_secs(5), &a)
                    .await
            });
        }
        while let Some(joined) = set.join_next().await {
            let out = joined.unwrap().unwrap();
            assert!(out.contains("warm=true"));
        }
        let (idle_before, _, spawns_before) = pool.stats();
        assert!(idle_before >= 4, "expected burst to grow idle pool, got {idle_before}");

        // Wait past eviction TTL; background reaper must trim idle back to RESTING_WARM_SHELLS (2).
        tokio::time::sleep(Duration::from_millis(220)).await;
        let (idle_after, _, _) = pool.stats();
        let evicted = pool.evictions.load(Ordering::Relaxed);
        assert_eq!(
            idle_after, RESTING_WARM_SHELLS,
            "expected idle pool to shrink to {RESTING_WARM_SHELLS} resting workers, got {idle_after}"
        );
        assert!(evicted >= 2, "expected excess idle workers to be evicted, got {evicted}");

        // Verify the 2 resting workers are still warm and serve hits without respawning.
        let out = pool
            .run_with_timeout("echo still_warm", Duration::from_secs(5), &empty)
            .await
            .unwrap();
        assert!(out.contains("warm=true"));
        assert!(out.contains("still_warm"));
        assert_eq!(pool.stats().2, spawns_before, "resting worker should be reused without respawn");
    }

    #[test]
    fn test_byte_slice_sentinel_parsing_and_non_utf8() {
        let marker = b"__WMCP_DONE_4242_7_";

        // 1. Standard prefix fast path
        let (before, code) = parse_warm_sentinel_line(b"__WMCP_DONE_4242_7_0__\n", marker)
            .expect("prefix sentinel must match");
        assert!(before.is_empty());
        assert_eq!(code, 0);

        // 2. Non-zero exit code with CRLF
        let (before, code) = parse_warm_sentinel_line(b"__WMCP_DONE_4242_7_127__\r\n", marker)
            .expect("CRLF sentinel must match");
        assert!(before.is_empty());
        assert_eq!(code, 127);

        // 3. Inline sentinel with preceding ASCII text
        let (before, code) = parse_warm_sentinel_line(b"partial output__WMCP_DONE_4242_7_42__\n", marker)
            .expect("inline sentinel must match");
        assert_eq!(before, b"partial output");
        assert_eq!(code, 42);

        // 4. Invalid non-UTF8 bytes before sentinel (must match without UTF-8 decoding!)
        let mut raw = vec![0xff, 0xfe, 0x80, 0xc3, 0x28, b'o', b'k'];
        raw.extend_from_slice(b"__WMCP_DONE_4242_7_9__\n");
        let (before, code) = parse_warm_sentinel_line(&raw, marker)
            .expect("sentinel after non-UTF8 bytes must match");
        assert_eq!(before, &[0xff, 0xfe, 0x80, 0xc3, 0x28, b'o', b'k']);
        assert_eq!(code, 9);

        // 5. Non-sentinel line with arbitrary binary bytes returns None
        assert!(parse_warm_sentinel_line(&[0xff, 0x00, 0xfe, b'_', b'_', b'\n'], marker).is_none());

        // 6. Microbenchmark: byte-slice sentinel scan vs legacy per-line UTF-8 lossy + str::find
        let lines: Vec<Vec<u8>> = (0..10_000)
            .map(|i| format!("line {i}: some typical shell stdout payload with paths /Users/anastasia/src/file_{i}.rs\n").into_bytes())
            .collect();
        let t_legacy = Instant::now();
        let marker_str = std::str::from_utf8(marker).unwrap();
        let mut legacy_hits = 0usize;
        for l in &lines {
            let s = String::from_utf8_lossy(l);
            if s.find(marker_str).is_some() {
                legacy_hits += 1;
            }
        }
        let legacy_us = t_legacy.elapsed().as_micros();

        let t_fast = Instant::now();
        let mut fast_hits = 0usize;
        for l in &lines {
            if parse_warm_sentinel_line(l, marker).is_some() {
                fast_hits += 1;
            }
        }
        let fast_us = t_fast.elapsed().as_micros();
        assert_eq!(legacy_hits, 0);
        assert_eq!(fast_hits, 0);
        eprintln!(
            "[bench] 10k-line sentinel scan: byte-slice={fast_us}us vs utf8-lossy={legacy_us}us"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_warm_shell_non_utf8_output_end_to_end() {
        let pool = WarmShellPool::new(2);
        let empty = json!({});
        let out = pool
            .run_with_timeout(
                r#"printf '\377\376binary_ok\200\n'"#,
                Duration::from_secs(5),
                &empty,
            )
            .await
            .expect("non-UTF8 stdout must not fail warm shell");
        assert!(out.contains("warm=true"), "got: {out}");
        assert!(out.contains("exit=0"), "got: {out}");
        assert!(out.contains("binary_ok"), "got: {out}");
        assert!(out.contains('\u{FFFD}'), "expected replacement char for invalid UTF-8: {out}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_warm_shell_last_cwd_skip_correctness() {
        let pool = WarmShellPool::new(1);
        let base = std::env::temp_dir().join(format!("wmcp_cwd_test_{}", std::process::id()));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let canon_a = std::fs::canonicalize(&dir_a).unwrap().to_string_lossy().into_owned();
        let canon_b = std::fs::canonicalize(&dir_b).unwrap().to_string_lossy().into_owned();
        let canon_default = std::fs::canonicalize(std::env::current_dir().unwrap())
            .unwrap()
            .to_string_lossy()
            .into_owned();

        // 1. Default cwd on fresh worker skips `cd`.
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({}))
            .await
            .unwrap();
        assert!(out.contains(&canon_default), "expected default cwd {canon_default}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 1);

        // 2. First call with dir_a emits `cd`.
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": canon_a}))
            .await
            .unwrap();
        assert!(out.contains(&canon_a), "expected {canon_a}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 1);

        // 3. Repeated call with dir_a skips `cd`!
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": canon_a}))
            .await
            .unwrap();
        assert!(out.contains(&canon_a), "expected {canon_a}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 2);

        // 4. Command that calls `cd /` inside subshell does NOT corrupt parent worker's `last_cwd`.
        let out = pool
            .run_with_timeout("cd / && pwd -P", Duration::from_secs(5), &json!({"cwd": canon_a}))
            .await
            .unwrap();
        assert!(out.lines().last().unwrap_or("").trim() == "/", "got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 3);

        // 5. Next call in dir_a still skips `cd` and runs in dir_a!
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": canon_a}))
            .await
            .unwrap();
        assert!(out.contains(&canon_a), "subshell cd leaked into parent worker! got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 4);

        // 6. Switch to dir_b emits `cd`, then second call in dir_b skips `cd`.
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": canon_b}))
            .await
            .unwrap();
        assert!(out.contains(&canon_b), "expected {canon_b}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 4);

        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": canon_b}))
            .await
            .unwrap();
        assert!(out.contains(&canon_b), "expected {canon_b}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 5);

        // 7. Switching back to default cwd emits `cd`, then second default call skips `cd`.
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({}))
            .await
            .unwrap();
        assert!(out.contains(&canon_default), "expected {canon_default}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 5);

        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({}))
            .await
            .unwrap();
        assert!(out.contains(&canon_default), "expected {canon_default}, got: {out}");
        assert_eq!(pool.cd_skips.load(Ordering::Relaxed), 6);

        // 8. Nonexistent cwd fails cleanly and does not poison subsequent valid cwd calls.
        let bad_dir = base.join("does_not_exist").to_string_lossy().into_owned();
        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": bad_dir}))
            .await
            .unwrap();
        assert!(!out.contains("exit=0"), "expected non-zero exit for nonexistent cwd, got: {out}");

        let out = pool
            .run_with_timeout("pwd -P", Duration::from_secs(5), &json!({"cwd": canon_a}))
            .await
            .unwrap();
        assert!(out.contains("exit=0"), "expected recovery after bad cwd, got: {out}");
        assert!(out.contains(&canon_a), "expected {canon_a}, got: {out}");

        // Microbenchmark: 50 consecutive same-cwd warm calls
        let t_same = Instant::now();
        for _ in 0..50 {
            let r = pool
                .run_with_timeout("echo ok", Duration::from_secs(5), &json!({"cwd": canon_a}))
                .await
                .unwrap();
            assert!(r.contains("ok"));
        }
        let avg_us = t_same.elapsed().as_micros() / 50;
        eprintln!(
            "[bench] 50x warm shell same-cwd (cd skipped): avg {avg_us}us/call (total cd_skips={})",
            pool.cd_skips.load(Ordering::Relaxed)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn test_warm_shell_pool_timeout_recovery_isolated() {
        let pool = WarmShellPool::new(MAX_WARM_SHELLS);
        let empty = json!({});

        // Launch 1 hanging task (300ms timeout) alongside 3 healthy fast tasks (150ms sleep).
        let t0 = Instant::now();
        let p_slow = Arc::clone(&pool);
        let a_slow = empty.clone();
        let slow_handle = tokio::spawn(async move {
            p_slow
                .run_with_timeout("sleep 5; echo should_timeout", Duration::from_millis(300), &a_slow)
                .await
        });

        let mut fast_set = tokio::task::JoinSet::new();
        for i in 0..3usize {
            let p = Arc::clone(&pool);
            let a = empty.clone();
            fast_set.spawn(async move {
                let res = p
                    .run_with_timeout(&format!("sleep 0.15; echo fast_{i}"), Duration::from_secs(5), &a)
                    .await;
                (i, t0.elapsed().as_millis(), res)
            });
        }

        while let Some(joined) = fast_set.join_next().await {
            let (i, elapsed_ms, res) = joined.unwrap();
            let out = res.expect("fast worker should not be affected by sibling timeout");
            assert!(out.contains("warm=true"));
            assert!(out.contains(&format!("fast_{i}")));
            assert!(
                elapsed_ms < crate::util::time_limit(700),
                "fast worker {i} was stalled ({elapsed_ms}ms) by timed-out sibling"
            );
        }

        let slow_res = slow_handle.await.unwrap();
        match slow_res {
            Err((true, msg)) => assert!(msg.contains("timed out"), "unexpected err: {msg}"),
            other => panic!("expected timeout Err((true, ...)), got: {other:?}"),
        }
        assert_eq!(pool.timeouts.load(Ordering::Relaxed), 1);

        // Give the background replacement worker a brief moment, then verify 4 slots work in parallel.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let mut recovery_set = tokio::task::JoinSet::new();
        for i in 0..4usize {
            let p = Arc::clone(&pool);
            let a = empty.clone();
            recovery_set.spawn(async move {
                p.run_with_timeout(&format!("echo recovered_{i}"), Duration::from_secs(5), &a)
                    .await
            });
        }
        while let Some(joined) = recovery_set.join_next().await {
            let out = joined.unwrap().expect("post-recovery worker should succeed");
            assert!(out.contains("warm=true"));
            assert!(out.contains("recovered_"));
        }
    }

    #[tokio::test]
    async fn test_warm_shell_pool_zero_poll_fast_sentinel() {
        let pool = WarmShellPool::new(2);
        let empty = json!({});

        // Warm up 1 worker
        let _ = pool
            .run_with_timeout("echo warmup", Duration::from_secs(5), &empty)
            .await
            .unwrap();

        // Warm hit should finish well under a 25ms poll interval (event-driven pipe read).
        let t0 = Instant::now();
        let out = pool
            .run_with_timeout("echo fast_sentinel", Duration::from_secs(5), &empty)
            .await
            .unwrap();
        let elapsed_ms = t0.elapsed().as_millis();
        assert!(out.contains("warm=true"));
        assert!(out.contains("fast_sentinel"));
        assert!(
            u128::from(elapsed_ms) < crate::util::time_limit(100),
            "warm sentinel read took {elapsed_ms}ms (expected fast event-driven completion)"
        );
    }
}
