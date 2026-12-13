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
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::util::truncate_chars;

const MAX_SESSIONS: usize = 8;
const SESSION_IDLE_TTL: Duration = Duration::from_secs(900);
const MAX_BUF_BYTES: usize = 256 * 1024;

struct PtySession {
    name: String,
    shell_name: String,
    child: Child,
    stdin: ChildStdin,
    buf: Arc<Mutex<Vec<u8>>>,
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

fn resolve_shell(requested: Option<&str>) -> (&'static str, &'static str, Vec<&'static str>) {
    let req = requested.unwrap_or("auto").trim().to_ascii_lowercase();
    #[cfg(not(windows))]
    {
        match req.as_str() {
            "bash" => ("bash", "/bin/bash", vec!["-lc"]),
            "sh" => ("sh", "/bin/sh", vec!["-c"]),
            "pwsh" => ("pwsh", "pwsh", vec!["-NoProfile", "-Command"]),
            _ => ("zsh", "/bin/zsh", vec!["-lc"]),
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
            _ => ("zsh", "/bin/zsh"),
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

fn apply_paging(text: &str, a: &Value) -> String {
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

/// Main entry point for the upgraded `PowerShell` (native terminal) tool.
pub async fn run_terminal(a: &Value) -> Result<String, String> {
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
    let buf = Arc::new(Mutex::new(Vec::<u8>::with_capacity(8192)));
    let buf_c = buf.clone();

    std::thread::spawn(move || {
        let mut rdr = stdout;
        let mut chunk = [0u8; 4096];
        while let Ok(n) = rdr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut g) = buf_c.lock() {
                g.extend_from_slice(&chunk[..n]);
                if g.len() > MAX_BUF_BYTES {
                    let drop_n = g.len() - MAX_BUF_BYTES;
                    g.drain(0..drop_n);
                }
            }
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
    if let Ok(g) = sess.buf.lock() {
        if sess.read_pos > g.len() {
            sess.read_pos = 0;
        }
        let slice = &g[sess.read_pos..];
        let s = String::from_utf8_lossy(slice).to_string();
        sess.read_pos = g.len();
        s
    } else {
        String::new()
    }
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
                std::thread::sleep(Duration::from_millis(25));
                let chunk = drain_new(s);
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
                if detect_password_prompt(&acc) || Instant::now() >= deadline {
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
// Pre-warmed persistent shell pool (sub-15ms execution on Windows & macOS)
// ---------------------------------------------------------------------------

struct WarmShell {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
    shell_name: String,
}

const MAX_WARM_SHELLS: usize = 4;

fn warm_pool() -> &'static tokio::sync::Mutex<Vec<WarmShell>> {
    static POOL: OnceLock<tokio::sync::Mutex<Vec<WarmShell>>> = OnceLock::new();
    POOL.get_or_init(|| tokio::sync::Mutex::new(Vec::new()))
}

async fn spawn_warm_shell() -> Result<WarmShell, String> {
    #[cfg(windows)]
    let (shell_name, bin, args): (&str, &str, Vec<&str>) = (
        "powershell",
        "powershell.exe",
        vec!["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "-"],
    );
    #[cfg(not(windows))]
    let (shell_name, bin, args): (&str, &str, Vec<&str>) = (
        "zsh",
        "/bin/zsh",
        vec!["--no-rcs"],
    );

    let mut cmd = tokio::process::Command::new(bin);
    for a in &args {
        cmd.arg(a);
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            libc_setpgid_self();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("warm shell spawn: {e}"))?;
    let stdin = child.stdin.take().ok_or("warm shell stdin missing")?;
    let stdout = tokio::io::BufReader::new(child.stdout.take().ok_or("warm shell stdout missing")?);
    Ok(WarmShell {
        child,
        stdin,
        stdout,
        shell_name: shell_name.to_string(),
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

static WARM_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WARM_SPAWNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn warm_pool_stats() -> (usize, u64, u64) {
    let idle = warm_pool().try_lock().map(|p| p.len()).unwrap_or(0);
    (
        idle,
        WARM_HITS.load(std::sync::atomic::Ordering::Relaxed),
        WARM_SPAWNS.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Returns Err((already_started, msg)) so callers never double-execute side-effect commands.
async fn run_warm_shell(cmd_str: &str, timeout_secs: u64, a: &Value) -> Result<String, (bool, String)> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let t0 = Instant::now();
    let nonce = format!(
        "{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let marker = format!("__WMCP_DONE_{nonce}_");

    let ws = {
        let mut pool = warm_pool().lock().await;
        let mut live = None;
        while let Some(mut cand) = pool.pop() {
            if matches!(cand.child.try_wait(), Ok(None)) {
                live = Some(cand);
                break;
            }
        }
        live
    };
    let mut ws = match ws {
        Some(w) => {
            WARM_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            w
        }
        None => {
            WARM_SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            spawn_warm_shell().await.map_err(|e| (false, e))?
        }
    };

    #[cfg(windows)]
    let payload = build_windows_warm_payload(cmd_str, a.get("cwd").and_then(|v| v.as_str()), &marker);
    #[cfg(not(windows))]
    let payload = {
        let cwd_prefix = a
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|c| format!("cd -- '{}' && ", c.replace('\'', "'\"'\"'")))
            .unwrap_or_default();
        format!("( {cwd_prefix}{{\n{cmd_str}\n}} ) 2>&1; printf '\\n{marker}%d__\\n' $?\n")
    };

    let fut = async {
        ws.stdin.write_all(payload.as_bytes()).await.map_err(|e| (false, format!("warm write: {e}")))?;
        ws.stdin.flush().await.map_err(|e| (false, format!("warm flush: {e}")))?;
        let mut out = String::new();
        let mut buf: Vec<u8> = Vec::with_capacity(4096);
        let mut exit_code: i32 = 0;
        loop {
            buf.clear();
            let n = ws.stdout.read_until(b'\n', &mut buf).await.map_err(|e| (true, format!("warm read: {e}")))?;
            if n == 0 {
                return Err((true, "warm shell exited before completion marker".into()));
            }
            let line = String::from_utf8_lossy(&buf);
            if let Some(pos) = line.find(&marker) {
                let before = &line[..pos];
                if !before.is_empty() {
                    out.push_str(before);
                }
                let rest = &line[pos + marker.len()..];
                if let Some(end) = rest.find("__") {
                    exit_code = rest[..end].trim().parse::<i32>().unwrap_or(0);
                }
                break;
            }
            if out.len() < 256 * 1024 {
                out.push_str(&line);
            }
        }
        Ok::<(String, i32), (bool, String)>((out, exit_code))
    };

    let res = tokio::time::timeout(Duration::from_secs(timeout_secs), fut).await;
    match res {
        Ok(Ok((out, code))) => {
            let shell_name = ws.shell_name.clone();
            {
                let mut pool = warm_pool().lock().await;
                if pool.len() < MAX_WARM_SHELLS {
                    pool.push(ws);
                } else {
                    if let Some(pid) = ws.child.id() { kill_process_tree(pid); }
                    let _ = ws.child.kill().await;
                }
            }
            let trimmed = out.trim_end_matches(&['\r', '\n'][..]);
            let paged = apply_paging(trimmed, a);
            let final_out = crate::util::smart_truncate(&paged, 16000);
            let ms = t0.elapsed().as_millis();
            Ok(format!("[shell={shell_name} | warm=true | exit={code} | {ms}ms]\n{final_out}"))
        }
        Ok(Err(e)) => {
            if let Some(pid) = ws.child.id() { kill_process_tree(pid); }
            let _ = ws.child.kill().await;
            Err(e)
        }
        Err(_) => {
            if let Some(pid) = ws.child.id() { kill_process_tree(pid); }
            let _ = ws.child.kill().await;
            Err((true, format!("warm shell command timed out after {timeout_secs}s")))
        }
    }
}
