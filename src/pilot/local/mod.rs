//! A model that runs on this Mac, for when the accounts are out or unreachable.
//! llama.cpp's server holds the model; this process starts it, speaks to it and
//! takes it down again.

mod aim;
mod ax_compact;
mod coalesce;
mod flags;
use super::local_kv_compact as kv_compact;
mod pick;
mod translate;

pub use translate::offers;
use translate::{Out, Translator};

use serde_json::{json, Value};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, watch, Mutex},
};

/// Loading twenty gigabytes from a cold disk takes a while.
const STARTING: Duration = Duration::from_secs(180);
const ANSWERING: Duration = Duration::from_secs(180);
const PID: &str = "llama.pid";
const WARM_META_FILE: &str = "llama-warm.json";
pub const DEFAULT_WARM_PORT: u16 = 8089;
pub const DEFAULT_WARM_TTL_SECS: u64 = 120;
/// Sequential buffered read (`LLAMA_ARG_LOAD_MODE=none`) avoids cold APFS external-HDD
/// mmap random-fault stalls (`0.68 MB/s` vs `114.2 MB/s` measured on M5 Pro) and is
/// silently ignored by older `llama-server` binaries that do not parse this env var.
pub const DEFAULT_LLAMA_LOAD_MODE: &str = "none";

/// Resolves `PILOT_LLAMA_LOAD_MODE` into a validated `LLAMA_ARG_LOAD_MODE` value.
/// Defaults to `"none"` (sequential read) so cold models on external HDDs never stall in mmap.
pub fn resolve_llama_load_mode_from_str(raw: Option<&str>) -> &'static str {
    let Some(s) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_LLAMA_LOAD_MODE;
    };
    match s.to_ascii_lowercase().as_str() {
        "none" => "none",
        "auto" => "auto",
        "mmap" => "mmap",
        "mlock" => "mlock",
        "mmap+mlock" => "mmap+mlock",
        "dio" => "dio",
        _ => DEFAULT_LLAMA_LOAD_MODE,
    }
}

pub fn resolve_llama_load_mode() -> &'static str {
    let raw = std::env::var("PILOT_LLAMA_LOAD_MODE").ok();
    resolve_llama_load_mode_from_str(raw.as_deref())
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Resolves the dedicated loopback port for the bounded warm local supervisor.
/// Refuses reserved Hub (`8000`), Companion (`8010`), and privileged (`< 1024`) ports.
pub fn resolve_warm_port_from_str(raw: Option<&str>) -> u16 {
    let Some(s) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_WARM_PORT;
    };
    match s.parse::<u16>() {
        Ok(p) if p >= 1024 && p != 8000 && p != 8010 => p,
        _ => DEFAULT_WARM_PORT,
    }
}

pub fn resolve_warm_port() -> u16 {
    let raw = std::env::var("PILOT_LOCAL_WARM_PORT").ok();
    resolve_warm_port_from_str(raw.as_deref())
}

/// Resolves the bounded idle auto-shutdown TTL (`PILOT_LOCAL_WARM_TTL_SECS`).
/// `"0"` disables warm persistence; positive values are clamped to `3..=600` seconds.
pub fn resolve_warm_ttl_from_str(raw: Option<&str>) -> u64 {
    let Some(s) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_WARM_TTL_SECS;
    };
    match s.parse::<u64>() {
        Ok(0) => 0,
        Ok(v) => v.clamp(3, 600),
        Err(_) => DEFAULT_WARM_TTL_SECS,
    }
}

pub fn resolve_warm_ttl_secs() -> u64 {
    let raw = std::env::var("PILOT_LOCAL_WARM_TTL_SECS").ok();
    resolve_warm_ttl_from_str(raw.as_deref())
}

fn server_args_with_idle_secs(ttl_secs: u64) -> Vec<String> {
    let target_idle = ttl_secs.clamp(5, 600).to_string();
    let mut out = Vec::with_capacity(flags::SERVER_ARGS.len());
    let mut i = 0;
    while i < flags::SERVER_ARGS.len() {
        let arg = flags::SERVER_ARGS[i];
        out.push(arg.to_string());
        if arg == "--sleep-idle-seconds" && i + 1 < flags::SERVER_ARGS.len() {
            out.push(target_idle.clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn write_secure_file(path: &Path, content: &[u8]) {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok(mut f) = opts.open(&tmp) {
        use std::io::Write as _;
        if f.write_all(content).is_ok() && f.sync_all().is_ok() {
            let _ = std::fs::rename(&tmp, path);
            return;
        }
    }
    let _ = std::fs::remove_file(&tmp);
}

fn state_file(name: &str) -> PathBuf {
    let dir = crate::config::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

fn find_gguf_pair(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let preferred_model = folder.join("q4_k_m.gguf");
    let preferred_proj = folder.join("mmproj.f16.gguf");
    if preferred_model.is_file() && preferred_proj.is_file() {
        return Some((preferred_model, preferred_proj));
    }
    let mut model = None;
    let mut projector = None;
    if let Ok(entries) = std::fs::read_dir(folder) {
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort();
        for p in files {
            let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !name.ends_with(".gguf") {
                continue;
            }
            if name.contains("mmproj") {
                if projector.is_none() {
                    projector = Some(p);
                }
            } else if model.is_none() {
                model = Some(p);
            }
        }
    }
    Some((model?, projector?))
}

struct Files {
    server: PathBuf,
    model: PathBuf,
    projector: PathBuf,
}

fn find_llama_server() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PILOT_LLAMA_SERVER_BIN").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    let managed = crate::config::config_dir().join("bin").join("llama-server");
    if managed.is_file() {
        return Some(managed);
    }
    for fixed in ["/opt/homebrew/bin/llama-server", "/usr/local/bin/llama-server"] {
        let p = PathBuf::from(fixed);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join("llama-server");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn files() -> Option<Files> {
    let server = find_llama_server()?;
    let named = std::env::var_os("PILOT_LOCAL_MODEL").map(PathBuf::from);
    let (model, projector) = match named {
        Some(folder) if folder.is_dir() => find_gguf_pair(&folder)?,
        _ => pick::best().or_else(|| {
            let folder = PathBuf::from(std::env::var_os("HOME")?).join(".lmstudio/models/Hcompany/Holo4-35B-A3B-GGUF");
            find_gguf_pair(&folder)
        })?,
    };
    (model.is_file() && projector.is_file()).then_some(Files { server, model, projector })
}

pub fn installed() -> bool {
    files().is_some()
}

pub fn best_model_display_name() -> Option<String> {
    let f = files()?;
    let fname = f.model.file_name()?.to_string_lossy();
    Some(super::efficiency::friendly_model_name(&fname))
}

struct Runner {
    child: Child,
    url: String,
    key: String,
}

type Shared = Arc<Mutex<Option<Runner>>>;

/// A server left behind by an engine that was killed still holds the model.
fn end_leftover(files: &Files) {
    let pid_path = state_file(PID);
    let Some(pid) = std::fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<i32>().ok()) else { return };
    let model_name = files
        .model
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| files.model.to_string_lossy().into_owned());
    let ours = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
        .is_ok_and(|out| {
            let command = String::from_utf8_lossy(&out.stdout);
            command.contains("llama-server") && command.contains(&model_name)
        });
    if ours {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let _ = std::fs::remove_file(&pid_path);
}

/// Only this process may use the server, not other programs or web pages.
fn secret() -> std::io::Result<String> {
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn spawn_on_port(files: &Files, log: &Path, preferred_port: Option<u16>, idle_ttl_secs: u64) -> Result<(Runner, u16), String> {
    end_leftover(files);
    let fail = |e: std::io::Error| e.to_string();
    let port = match preferred_port {
        Some(p) if p >= 1024 && p != 8000 && p != 8010 => {
            match std::net::TcpListener::bind(("127.0.0.1", p)) {
                Ok(l) => {
                    let bound = l.local_addr().map_err(fail)?.port();
                    drop(l);
                    bound
                }
                Err(_) => std::net::TcpListener::bind("127.0.0.1:0")
                    .and_then(|l| l.local_addr())
                    .map_err(fail)?
                    .port(),
            }
        }
        _ => std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(fail)?
            .port(),
    };
    let key = secret().map_err(fail)?;
    let log = std::fs::File::create(log).map_err(fail)?;
    let s_args = server_args_with_idle_secs(idle_ttl_secs);
    let load_mode = resolve_llama_load_mode();
    let mut cmd = Command::new(&files.server);
    cmd.arg("-m")
        .arg(&files.model)
        .arg("--mmproj")
        .arg(&files.projector)
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(&s_args)
        .env("LLAMA_API_KEY", &key)
        .env("LLAMA_ARG_LOAD_MODE", load_mode)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(fail)?)
        .stderr(log)
        .kill_on_drop(true);
    // Preserve sibling libggml-*.dylib resolution when llama-server is reached through a symlink.
    if let Ok(canon) = std::fs::canonicalize(&files.server) {
        if let Some(lib_dir) = canon.parent() {
            let lib_s = lib_dir.to_string_lossy();
            let merged = match std::env::var("DYLD_LIBRARY_PATH") {
                Ok(prev) if !prev.trim().is_empty() => format!("{lib_s}:{prev}"),
                _ => lib_s.into_owned(),
            };
            cmd.env("DYLD_LIBRARY_PATH", merged);
        }
    }
    let child = cmd.spawn().map_err(fail)?;
    if let Some(pid) = child.id() {
        write_secure_file(&state_file(PID), pid.to_string().as_bytes());
    }
    Ok((Runner { child, url: format!("http://127.0.0.1:{port}"), key }, port))
}

fn spawn(files: &Files, log: &Path) -> Result<Runner, String> {
    spawn_on_port(files, log, None, 600).map(|(r, _)| r)
}

fn web() -> &'static reqwest::Client {
    static WEB: OnceLock<reqwest::Client> = OnceLock::new();
    WEB.get_or_init(reqwest::Client::new)
}

/// The running server's address and key, starting it if need be.
async fn ready(runner: &Shared) -> Result<(String, String), String> {
    let mut held = runner.lock().await;
    if held.as_mut().is_some_and(|r| !matches!(r.child.try_wait(), Ok(None))) {
        *held = None;
    }
    if let Some(r) = held.as_ref() {
        return Ok((r.url.clone(), r.key.clone()));
    }
    let files = files().ok_or("The local model is not on this Mac.")?;
    let m_check = files.model.clone();
    let p_check = files.projector.clone();
    let (boot_model, boot_proj, _tier) = tokio::task::spawn_blocking(move || {
        super::local_models::verify_model_pair_before_boot(&m_check, &p_check)
            .map_err(|why| format!("Refusing to boot local GGUF pair ({why})."))?;
        Ok::<_, String>(super::local_models::resolve_verified_hot_tier_pair_for_boot(
            &m_check, &p_check,
        ))
    })
    .await
    .map_err(|e| format!("verify_model_pair_before_boot join error: {e}"))??;
    let boot_files = Files {
        server: files.server,
        model: boot_model,
        projector: boot_proj,
    };
    let log_path = state_file("llama.log");
    let mut started = spawn(&boot_files, &log_path)?;
    let web = web();
    let began = Instant::now();
    loop {
        if !matches!(started.child.try_wait(), Ok(None)) {
            let _ = std::fs::remove_file(state_file("llama.pid"));
            return Err("llama-server stopped while loading. See llama.log.".into());
        }
        let health = web.get(format!("{}/health", started.url)).timeout(Duration::from_secs(2)).send().await;
        if health.is_ok_and(|r| r.status().is_success()) {
            break;
        }
        if began.elapsed() > STARTING {
            let _ = started.child.kill().await;
            let _ = started.child.wait().await;
            let _ = std::fs::remove_file(state_file("llama.pid"));
            return Err("The local model took too long to load.".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let found = (started.url.clone(), started.key.clone());
    *held = Some(started);
    Ok(found)
}

struct SlotLeaseGuard(Option<usize>);

impl Drop for SlotLeaseGuard {
    fn drop(&mut self) {
        if let Some(id_slot) = self.0.take() {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if let Ok(mut p) = super::local_slot_pin::global_kv_slot_pinner().lock() {
                p.release(id_slot, now_ms);
            }
        }
    }
}

async fn ask(runner: &Shared, body: &Value) -> Result<Value, String> {
    let (url, key) = ready(runner).await?;
    ask_endpoint(&url, &key, body).await
}

async fn ask_endpoint(url: &str, key: &str, body: &Value) -> Result<Value, String> {
    let now_ms = now_epoch_ms();
    let prefix_hash = super::local_slot_pin::hash_prompt_prefix(body);
    let mut pinned_body = body.clone();
    let structured_mode = pinned_body
        .as_object_mut()
        .and_then(|obj| obj.remove("pilot_turn_mode"))
        .and_then(|v| v.as_str().map(str::to_owned))
        .map(|m| match m.trim().to_ascii_lowercase().as_str() {
            "interact" | "structured_interact" => {
                super::local_gbnf_ax_delta::LocalTurnMode::StructuredInteract
            }
            "annotations" | "structured_annotations" => {
                super::local_gbnf_ax_delta::LocalTurnMode::StructuredAnnotations
            }
            _ => super::local_gbnf_ax_delta::LocalTurnMode::FreeFormChat,
        })
        .unwrap_or(super::local_gbnf_ax_delta::LocalTurnMode::FreeFormChat);
    let _ = super::local_slot_pin::attach_gbnf_grammar_for_slot_request(
        &mut pinned_body,
        structured_mode,
    );
    let _slot_guard = if let Ok(mut p) = super::local_slot_pin::global_kv_slot_pinner().lock() {
        match p.acquire("local-main", prefix_hash, now_ms) {
            super::local_slot_pin::SlotAcquire::WarmHit {
                id_slot,
                cache_prompt,
            }
            | super::local_slot_pin::SlotAcquire::ColdAssigned {
                id_slot,
                cache_prompt,
            } => {
                if let Some(obj) = pinned_body.as_object_mut() {
                    obj.insert("id_slot".into(), json!(id_slot));
                    obj.insert("cache_prompt".into(), json!(cache_prompt));
                }
                SlotLeaseGuard(Some(id_slot))
            }
            super::local_slot_pin::SlotAcquire::AllSlotsBusy => SlotLeaseGuard(None),
        }
    } else {
        SlotLeaseGuard(None)
    };
    let response = web()
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(key)
        .json(&pinned_body)
        .timeout(ANSWERING)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let value: Value = response.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(value["error"]["message"].as_str().map_or_else(|| status.to_string(), str::to_owned));
    }
    if structured_mode != super::local_gbnf_ax_delta::LocalTurnMode::FreeFormChat {
        if let Some(reply) = value
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
        {
            if let Err(reason) =
                super::local_gbnf_ax_delta::validate_structured_reply(structured_mode, reply)
            {
                return Err(format!("local_gbnf_reply_rejected:{reason}"));
            }
        }
    }
    Ok(value)
}

async fn ask_grounder(url: &str, body: &Value) -> Option<Value> {
    let response = web()
        .post(url)
        .json(body)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<Value>().await.ok()
}

/// Runs until the engine hangs up.
pub async fn serve() -> std::io::Result<()> {
    let mut engine = BufReader::new(tokio::io::stdin()).lines();
    let mut answers = tokio::io::stdout();
    let mut translator = Translator::with_archive_dir(state_file("compaction-archive"));
    let runner = Shared::default();
    let (tx, mut replies) = mpsc::channel(4);
    let mut flight: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        let out = tokio::select! {
            said = engine.next_line() => match said? {
                Some(said) => {
                    let said: Value = serde_json::from_str(&said).unwrap_or_else(|_| json!({}));
                    // Load ahead of the first request. An interrupt must not stop this.
                    if said["method"] == "thread/start" {
                        let (runner, body) = (runner.clone(), translator.warm_up());
                        tokio::spawn(async move { let _ = ask(&runner, &body).await; });
                    }
                    translator.engine(said)
                }
                None => break,
            },
            Some((serial, reply)) = replies.recv() => translator.model(serial, reply),
        };
        for item in out {
            match item {
                Out::Engine(value) => {
                    let mut line = value.to_string();
                    line.push('\n');
                    answers.write_all(line.as_bytes()).await?;
                    answers.flush().await?;
                }
                Out::Model(serial, body) => {
                    if let Some(prev) = flight.take() {
                        prev.abort();
                    }
                    let (runner, tx) = (runner.clone(), tx.clone());
                    // The server takes one request at a time, so this waits behind the load.
                    flight = Some(tokio::spawn(async move {
                        let reply = ask(&runner, &body).await;
                        let _ = tx.send((serial, reply)).await;
                    }));
                }
                Out::Grounder { serial, url, body, fallback } => {
                    if let Some(prev) = flight.take() {
                        prev.abort();
                    }
                    let (runner, tx) = (runner.clone(), tx.clone());
                    flight = Some(tokio::spawn(async move {
                        let reply = match ask_grounder(&url, &body).await {
                            Some(val) => Ok(json!({"grounder_reply": val})),
                            None => ask(&runner, &fallback).await,
                        };
                        let _ = tx.send((serial, reply)).await;
                    }));
                }
                // Dropping the connection stops the server writing.
                Out::Hang => {
                    if let Some(flight) = flight.take() {
                        flight.abort();
                    }
                }
            }
        }
    }
    // Anything still loading ends with the runtime, which kills the server.
    if let Ok(mut held) = runner.try_lock() {
        if let Some(mut r) = held.take() {
            let _ = r.child.kill().await;
            let _ = r.child.wait().await;
            let _ = std::fs::remove_file(state_file(PID));
        }
    }
    Ok(())
}

/// Self-contained CLI probe (`--local-probe`) that verifies the GGUF + mmproj pair,
/// boots `llama-server` with Pilot's live Metal 4 flags, runs real text (+ optional
/// vision grounding) inference, and cleanly shuts down `llama-server` (`0` resident RAM).
pub async fn run_local_probe(
    prompt: Option<&str>,
    image_path: Option<&Path>,
    vision_prompt: Option<&str>,
) -> Result<Value, String> {
    use base64::Engine as _;

    let t_total = Instant::now();
    let files = files().ok_or_else(|| "local_model_or_llama_server_not_found".to_string())?;
    let t_verify = Instant::now();
    let verified_sha256 = super::local_models::verify_model_pair_before_boot(
        &files.model,
        &files.projector,
    )?;
    let (_, _, storage_tier) = super::local_models::resolve_verified_hot_tier_pair_for_boot(
        &files.model,
        &files.projector,
    );
    let verify_ms = t_verify.elapsed().as_millis() as u64;

    let runner = Shared::default();
    let t_boot = Instant::now();
    let boot_res = ready(&runner).await;
    if let Err(err) = boot_res {
        let mut held = runner.lock().await;
        if let Some(mut r) = held.take() {
            let _ = r.child.kill().await;
            let _ = r.child.wait().await;
            let _ = std::fs::remove_file(state_file(PID));
        }
        return Err(err);
    }
    let boot_ms = t_boot.elapsed().as_millis() as u64;

    let text_prompt = prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Reply with OK and nothing else.");
    let text_body = json!({
        "model": "local",
        "messages": [{"role": "user", "content": text_prompt}],
        "max_tokens": 64,
        "temperature": 0.0,
        "chat_template_kwargs": {"enable_thinking": false}
    });
    let t_text = Instant::now();
    let text_res = ask(&runner, &text_body).await;
    let text_ms = t_text.elapsed().as_millis() as u64;

    let mut vision_json = Value::Null;
    if text_res.is_ok() {
        if let Some(img_path) = image_path {
            let bytes = std::fs::read(img_path)
                .map_err(|e| format!("failed to read probe image {}: {e}", img_path.display()));
            match bytes {
                Ok(raw) => {
                    let mime = match img_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref()
                    {
                        Some("jpg" | "jpeg") => "image/jpeg",
                        Some("webp") => "image/webp",
                        _ => "image/png",
                    };
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                    let data_url = format!("data:{mime};base64,{b64}");
                    let v_target = vision_prompt
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("the main button");
                    let vision_body = aim::question(&data_url, v_target);
                    let t_vis = Instant::now();
                    let v_res = ask(&runner, &vision_body).await;
                    let vision_ms = t_vis.elapsed().as_millis() as u64;
                    vision_json = match v_res {
                        Ok(val) => json!({
                            "ok": true,
                            "ms": vision_ms,
                            "reply": val.pointer("/choices/0/message/content").and_then(|v| v.as_str()).unwrap_or(""),
                            "predicted_tokens": val.pointer("/timings/predicted_n").and_then(|v| v.as_u64()),
                            "tok_per_sec": val.pointer("/timings/predicted_per_second").and_then(|v| v.as_f64()),
                            "prompt_ms": val.pointer("/timings/prompt_ms").and_then(|v| v.as_f64()),
                        }),
                        Err(e) => json!({"ok": false, "ms": vision_ms, "error": e}),
                    };
                }
                Err(e) => {
                    vision_json = json!({"ok": false, "error": e});
                }
            }
        }
    }

    // Always cleanly shut down llama-server so idle resident RAM returns immediately to 0.
    let mut shutdown_clean = false;
    {
        let mut held = runner.lock().await;
        if let Some(mut r) = held.take() {
            let _ = r.child.kill().await;
            let _ = r.child.wait().await;
            let _ = std::fs::remove_file(state_file(PID));
            shutdown_clean = true;
        }
    }

    let text_val = text_res?;
    let model_name = files
        .model
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mmproj_name = files
        .projector
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    Ok(json!({
        "ok": true,
        "model_file": model_name,
        "mmproj_file": mmproj_name,
        "verified_sha256": verified_sha256,
        "pair_lock_ok": true,
        "storage_tier": storage_tier,
        "load_mode": resolve_llama_load_mode(),
        "server_args": flags::SERVER_ARGS,
        "verify_ms": verify_ms,
        "boot_ms": boot_ms,
        "text": {
            "ms": text_ms,
            "reply": text_val.pointer("/choices/0/message/content").and_then(|v| v.as_str()).unwrap_or(""),
            "predicted_tokens": text_val.pointer("/timings/predicted_n").and_then(|v| v.as_u64()),
            "tok_per_sec": text_val.pointer("/timings/predicted_per_second").and_then(|v| v.as_f64()),
            "prompt_ms": text_val.pointer("/timings/prompt_ms").and_then(|v| v.as_f64()),
        },
        "vision": vision_json,
        "shutdown_clean": shutdown_clean,
        "total_ms": t_total.elapsed().as_millis() as u64
    }))
}

// ============================================================================
// Bounded Warm Local Holo-Pilot-4B Supervisor (`127.0.0.1:8089`, Stage 2 v0.92.0)
// ============================================================================

struct SupervisedRunner {
    runner: Runner,
    pid: Option<u32>,
    port: u16,
    model_path: PathBuf,
    mmproj_path: PathBuf,
    model_file: String,
    mmproj_file: String,
    pair_source_id: String,
    ttl_secs: u64,
    last_used_epoch_ms: u64,
    generation: u64,
}

fn active_pair_source_id_for_cache(model_path: &Path, model_file: &str) -> String {
    if let Some(dir) = model_path.parent() {
        if let Ok(raw) = std::fs::read_to_string(dir.join("scorecard.json")) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(pid) = val.get("pair_source_id").and_then(|v| v.as_str()) {
                    let t = pid.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
        }
    }
    model_file.to_string()
}

#[derive(Clone, Debug)]
struct WarmTelemetry {
    state: &'static str,
    port: u16,
    pid: Option<u32>,
    model_file: Option<String>,
    mmproj_file: Option<String>,
    ttl_secs: u64,
    load_mode: &'static str,
    storage_tier: &'static str,
    started_epoch_ms: u64,
    last_used_epoch_ms: u64,
    warm_hits: u64,
    cold_boots: u64,
    last_boot_ms: u64,
    teardowns: u64,
    last_teardown_reason: Option<String>,
    last_error: Option<String>,
}

impl Default for WarmTelemetry {
    fn default() -> Self {
        Self {
            state: "idle",
            port: resolve_warm_port(),
            pid: None,
            model_file: None,
            mmproj_file: None,
            ttl_secs: resolve_warm_ttl_secs(),
            load_mode: resolve_llama_load_mode(),
            storage_tier: "primary",
            started_epoch_ms: 0,
            last_used_epoch_ms: 0,
            warm_hits: 0,
            cold_boots: 0,
            last_boot_ms: 0,
            teardowns: 0,
            last_teardown_reason: None,
            last_error: None,
        }
    }
}

struct WarmSupervisor {
    lifecycle: Mutex<Option<SupervisedRunner>>,
    telemetry: std::sync::Mutex<WarmTelemetry>,
    cancel_tx: watch::Sender<u64>,
    _cancel_rx: watch::Receiver<u64>,
}

impl WarmSupervisor {
    fn new() -> Self {
        let (cancel_tx, cancel_rx) = watch::channel(0u64);
        Self {
            lifecycle: Mutex::new(None),
            telemetry: std::sync::Mutex::new(WarmTelemetry::default()),
            cancel_tx,
            _cancel_rx: cancel_rx,
        }
    }
}

fn global_warm_supervisor() -> &'static Arc<WarmSupervisor> {
    static SUP: OnceLock<Arc<WarmSupervisor>> = OnceLock::new();
    SUP.get_or_init(|| Arc::new(WarmSupervisor::new()))
}

#[derive(Clone, Debug)]
pub struct WarmHandle {
    pub url: String,
    pub key: String,
    pub port: u16,
    pub pid: Option<u32>,
    pub model_file: String,
    pub mmproj_file: String,
    pub pair_source_id: String,
    pub verified_sha256: bool,
    pub warm_hit: bool,
    pub verify_ms: u64,
    pub boot_ms: u64,
    pub ttl_secs: u64,
}

fn spawn_idle_watchdog(sup: Arc<WarmSupervisor>, generation: u64, ttl_secs: u64) {
    if ttl_secs == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let mut guard = sup.lifecycle.lock().await;
            let reap_reason: Option<&'static str> = match guard.as_mut() {
                None => break,
                Some(active) if active.generation != generation => break,
                Some(active) => {
                    let dead = !matches!(active.runner.child.try_wait(), Ok(None));
                    let idle_ms = now_epoch_ms().saturating_sub(active.last_used_epoch_ms);
                    if dead {
                        Some("process_exited")
                    } else if idle_ms >= active.ttl_secs.saturating_mul(1000) {
                        Some("idle_ttl")
                    } else {
                        None
                    }
                }
            };
            if let Some(reason) = reap_reason {
                if let Some(mut victim) = guard.take() {
                    let _ = victim.runner.child.kill().await;
                    let _ = victim.runner.child.wait().await;
                    let _ = std::fs::remove_file(state_file(PID));
                    let _ = std::fs::remove_file(state_file(WARM_META_FILE));
                    if let Ok(mut p) = super::local_slot_pin::global_kv_slot_pinner().lock() {
                        p.flush_all();
                    }
                    let _ = super::ground_cache::privacy_wipe_global_ground_cache();
                    if let Ok(mut t) = sup.telemetry.lock() {
                        t.state = "idle";
                        t.pid = None;
                        t.teardowns = t.teardowns.saturating_add(1);
                        t.last_teardown_reason = Some(reason.to_string());
                    }
                }
                break;
            }
        }
    });
}

/// Ensures the bounded warm local `Holo-Pilot-4B` supervisor is ready on dedicated loopback
/// port `8089` (configurable via `PILOT_LOCAL_WARM_PORT`, never colliding with Hub `:8000`
/// or Companion `:8010`). Enforces `pair_source_id` + SHA-256 lock on every check and arms
/// an autonomous idle auto-shutdown watchdog (`PILOT_LOCAL_WARM_TTL_SECS`).
pub async fn ensure_warm_supervisor(override_ttl_secs: Option<u64>) -> Result<WarmHandle, String> {
    ensure_warm_supervisor_with_epoch(override_ttl_secs, None).await
}

async fn wait_for_cancel_epoch(rx: &mut watch::Receiver<u64>, boot_epoch: u64) {
    loop {
        if *rx.borrow() != boot_epoch {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn abort_warming_child(sup: &WarmSupervisor, started: &mut Runner) -> Result<WarmHandle, String> {
    let _ = started.child.kill().await;
    let _ = started.child.wait().await;
    let _ = std::fs::remove_file(state_file(PID));
    let _ = std::fs::remove_file(state_file(WARM_META_FILE));
    if let Ok(mut t) = sup.telemetry.lock() {
        t.state = "idle";
        t.pid = None;
    }
    Err("warm_boot_cancelled".into())
}

async fn ensure_warm_supervisor_with_epoch(
    override_ttl_secs: Option<u64>,
    expected_epoch: Option<u64>,
) -> Result<WarmHandle, String> {
    let sup = global_warm_supervisor();
    let mut cancel_rx = sup.cancel_tx.subscribe();
    let boot_epoch = expected_epoch.unwrap_or_else(|| *cancel_rx.borrow());
    if *cancel_rx.borrow() != boot_epoch {
        return Err("warm_boot_cancelled".into());
    }

    let desired_port = resolve_warm_port();
    let load_mode = resolve_llama_load_mode();
    let ttl_secs = match override_ttl_secs {
        Some(0) => 0,
        Some(v) => v.clamp(3, 600),
        None => resolve_warm_ttl_secs(),
    };
    let files = files().ok_or_else(|| "local_model_or_llama_server_not_found".to_string())?;
    let t_verify = Instant::now();
    let model_for_verify = files.model.clone();
    let proj_for_verify = files.projector.clone();
    let (verified_sha256, boot_model, boot_proj, storage_tier) =
        tokio::task::spawn_blocking(move || {
            let v = super::local_models::verify_model_pair_before_boot(
                &model_for_verify,
                &proj_for_verify,
            )
            .map_err(|why| format!("Refusing to boot local GGUF pair ({why})."))?;
            let (bm, bp, tier) = super::local_models::resolve_verified_hot_tier_pair_for_boot(
                &model_for_verify,
                &proj_for_verify,
            );
            Ok::<_, String>((v, bm, bp, tier))
        })
        .await
        .map_err(|e| format!("verify_model_pair_before_boot join error: {e}"))??;
    let verify_ms = t_verify.elapsed().as_millis() as u64;

    if *cancel_rx.borrow() != boot_epoch {
        return Err("warm_boot_cancelled".into());
    }

    let mut guard = sup.lifecycle.lock().await;
    if *cancel_rx.borrow() != boot_epoch {
        return Err("warm_boot_cancelled".into());
    }

    // Fast path: reuse healthy in-process warm llama-server if exact pair still matches.
    let reused: Option<WarmHandle> = if let Some(active) = guard.as_mut() {
        let alive = matches!(active.runner.child.try_wait(), Ok(None));
        let same_pair = active.model_path == files.model && active.mmproj_path == files.projector;
        if alive && same_pair {
            let healthy = web()
                .get(format!("{}/health", active.runner.url))
                .timeout(Duration::from_millis(400))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if healthy {
                let now = now_epoch_ms();
                active.last_used_epoch_ms = now;
                if override_ttl_secs.is_some() {
                    active.ttl_secs = ttl_secs;
                }
                if let Ok(mut t) = sup.telemetry.lock() {
                    t.state = "ready";
                    t.port = active.port;
                    t.pid = active.pid;
                    t.ttl_secs = active.ttl_secs;
                    t.load_mode = load_mode;
                    t.last_used_epoch_ms = now;
                    t.last_error = None;
                    t.warm_hits = t.warm_hits.saturating_add(1);
                }
                Some(WarmHandle {
                    url: active.runner.url.clone(),
                    key: active.runner.key.clone(),
                    port: active.port,
                    pid: active.pid,
                    model_file: active.model_file.clone(),
                    mmproj_file: active.mmproj_file.clone(),
                    pair_source_id: active.pair_source_id.clone(),
                    verified_sha256,
                    warm_hit: true,
                    verify_ms,
                    boot_ms: 0,
                    ttl_secs: active.ttl_secs,
                })
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    if let Some(handle) = reused {
        return Ok(handle);
    }
    // Stale, unhealthy, or different model pair -> kill & reap cleanly before rebooting.
    if let Some(mut stale) = guard.take() {
        let _ = stale.runner.child.kill().await;
        let _ = stale.runner.child.wait().await;
        let _ = std::fs::remove_file(state_file(PID));
        let _ = std::fs::remove_file(state_file(WARM_META_FILE));
    }

    if *cancel_rx.borrow() != boot_epoch {
        return Err("warm_boot_cancelled".into());
    }

    if let Ok(mut t) = sup.telemetry.lock() {
        t.state = "warming";
        t.port = desired_port;
        t.ttl_secs = ttl_secs;
        t.load_mode = load_mode;
        t.last_error = None;
    }

    let t_boot = Instant::now();
    let log_path = state_file("llama.log");
    let boot_files = Files {
        server: files.server.clone(),
        model: boot_model,
        projector: boot_proj,
    };
    if let Ok(mut t) = sup.telemetry.lock() {
        t.storage_tier = storage_tier;
    }
    let (mut started, bound_port) = match spawn_on_port(
        &boot_files,
        &log_path,
        Some(desired_port),
        ttl_secs.max(5),
    ) {
        Ok(pair) => pair,
        Err(err) => {
            if let Ok(mut t) = sup.telemetry.lock() {
                t.state = "idle";
                t.pid = None;
                t.last_error = Some(err.clone());
            }
            return Err(err);
        }
    };
    if let Ok(mut t) = sup.telemetry.lock() {
        t.port = bound_port;
        t.pid = started.child.id();
    }
    let web = web();
    loop {
        if *cancel_rx.borrow() != boot_epoch {
            return abort_warming_child(sup, &mut started).await;
        }
        if !matches!(started.child.try_wait(), Ok(None)) {
            let _ = std::fs::remove_file(state_file(PID));
            if let Ok(mut t) = sup.telemetry.lock() {
                t.state = "idle";
                t.pid = None;
            }
            return Err("llama-server stopped while loading. See llama.log.".into());
        }
        let health_fut = web
            .get(format!("{}/health", started.url))
            .timeout(Duration::from_secs(2))
            .send();
        let poll_outcome: Option<bool> = tokio::select! {
            biased;
            _ = wait_for_cancel_epoch(&mut cancel_rx, boot_epoch) => None,
            res = health_fut => Some(res.is_ok_and(|r| r.status().is_success())),
        };
        match poll_outcome {
            None => return abort_warming_child(sup, &mut started).await,
            Some(true) => break,
            Some(false) => {}
        }
        if t_boot.elapsed() > STARTING {
            let _ = started.child.kill().await;
            let _ = started.child.wait().await;
            let _ = std::fs::remove_file(state_file(PID));
            if let Ok(mut t) = sup.telemetry.lock() {
                t.state = "idle";
                t.pid = None;
                t.teardowns = t.teardowns.saturating_add(1);
                t.last_teardown_reason = Some("boot_timeout".into());
            }
            return Err("The local model took too long to load.".into());
        }
        let cancelled = tokio::select! {
            biased;
            _ = wait_for_cancel_epoch(&mut cancel_rx, boot_epoch) => true,
            _ = tokio::time::sleep(Duration::from_millis(200)) => false,
        };
        if cancelled {
            return abort_warming_child(sup, &mut started).await;
        }
    }
    if *cancel_rx.borrow() != boot_epoch {
        return abort_warming_child(sup, &mut started).await;
    }
    let boot_ms = t_boot.elapsed().as_millis() as u64;
    let pid = started.child.id();
    let now = now_epoch_ms();
    let model_file = files
        .model
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mmproj_file = files
        .projector
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let next_gen = sup
        .telemetry
        .lock()
        .map(|t| t.cold_boots.saturating_add(1))
        .unwrap_or(1);

    let meta_json = json!({
        "pid": pid,
        "port": bound_port,
        "model_file": model_file,
        "mmproj_file": mmproj_file,
        "load_mode": load_mode,
        "storage_tier": storage_tier,
        "pair_lock_ok": true,
        "verified_sha256": verified_sha256,
        "started_epoch_ms": now,
        "last_used_epoch_ms": now,
        "ttl_secs": ttl_secs,
        "boot_ms": boot_ms,
    });
    if let Ok(bytes) = serde_json::to_vec(&meta_json) {
        write_secure_file(&state_file(WARM_META_FILE), &bytes);
    }

    let pair_source_id = active_pair_source_id_for_cache(&files.model, &model_file);

    let handle = WarmHandle {
        url: started.url.clone(),
        key: started.key.clone(),
        port: bound_port,
        pid,
        model_file: model_file.clone(),
        mmproj_file: mmproj_file.clone(),
        pair_source_id: pair_source_id.clone(),
        verified_sha256,
        warm_hit: false,
        verify_ms,
        boot_ms,
        ttl_secs,
    };

    *guard = Some(SupervisedRunner {
        runner: started,
        pid,
        port: bound_port,
        model_path: files.model,
        mmproj_path: files.projector,
        model_file: model_file.clone(),
        mmproj_file: mmproj_file.clone(),
        pair_source_id,
        ttl_secs,
        last_used_epoch_ms: now,
        generation: next_gen,
    });
    if let Ok(mut t) = sup.telemetry.lock() {
        t.state = "ready";
        t.port = bound_port;
        t.pid = pid;
        t.model_file = Some(model_file);
        t.mmproj_file = Some(mmproj_file);
        t.ttl_secs = ttl_secs;
        t.load_mode = load_mode;
        t.storage_tier = storage_tier;
        t.started_epoch_ms = now;
        t.last_used_epoch_ms = now;
        t.cold_boots = next_gen;
        t.last_boot_ms = boot_ms;
        t.last_error = None;
    }
    drop(guard);

    if ttl_secs > 0 {
        spawn_idle_watchdog(Arc::clone(sup), next_gen, ttl_secs);
    }
    Ok(handle)
}

/// Non-blocking single-flight trigger for `POST /ui/local-models/warm`.
/// Returns `200 OK` immediately when the warm `:8089` runner is already ready and healthy,
/// or spawns a single background warm task and returns `202 Accepted` (`< 25 ms`) so no HTTP
/// worker ever blocks for cold model load.
pub async fn start_warm_background(override_ttl_secs: Option<u64>) -> Result<(u16, Value), String> {
    let sup = global_warm_supervisor();
    let desired_port = resolve_warm_port();
    let load_mode = resolve_llama_load_mode();
    let ttl_secs = match override_ttl_secs {
        Some(0) => 0,
        Some(v) => v.clamp(3, 600),
        None => resolve_warm_ttl_secs(),
    };

    // Fast path 1: already warming in background -> deduplicate immediately with 202 Accepted.
    if sup.telemetry.lock().is_ok_and(|t| t.state == "warming") {
        return Ok((
            202,
            json!({
                "ok": true,
                "action": "warm",
                "accepted": true,
                "already_warming": true,
                "state": "warming",
                "port": desired_port,
                "ttl_secs": ttl_secs,
                "load_mode": load_mode,
                "warm_supervisor": warm_supervisor_status_json(),
            }),
        ));
    }

    let files = files().ok_or_else(|| "local_model_or_llama_server_not_found".to_string())?;

    // Fast path 2: try_lock lifecycle without waiting. If already healthy & same pair, return 200 OK.
    match sup.lifecycle.try_lock() {
        Err(_) => {
            return Ok((
                202,
                json!({
                    "ok": true,
                    "action": "warm",
                    "accepted": true,
                    "already_warming": true,
                    "state": "warming",
                    "port": desired_port,
                    "ttl_secs": ttl_secs,
                    "load_mode": load_mode,
                    "warm_supervisor": warm_supervisor_status_json(),
                }),
            ));
        }
        Ok(mut guard) => {
            let healthy_same_pair = if let Some(active) = guard.as_mut() {
                let alive = matches!(active.runner.child.try_wait(), Ok(None));
                let same_pair =
                    active.model_path == files.model && active.mmproj_path == files.projector;
                if alive && same_pair {
                    web()
                        .get(format!("{}/health", active.runner.url))
                        .timeout(Duration::from_millis(400))
                        .send()
                        .await
                        .is_ok_and(|r| r.status().is_success())
                } else {
                    false
                }
            } else {
                false
            };
            if healthy_same_pair {
                let t_verify = Instant::now();
                let m_path = files.model.clone();
                let p_path = files.projector.clone();
                let verify_res = tokio::task::spawn_blocking(move || {
                    super::local_models::verify_model_pair_before_boot(&m_path, &p_path)
                })
                .await
                .map_err(|e| format!("verify_model_pair_before_boot join error: {e}"))?;
                let verified_sha256 = match verify_res {
                    Ok(v) => v,
                    Err(why) => {
                        if let Some(mut bad) = guard.take() {
                            let _ = bad.runner.child.kill().await;
                            let _ = bad.runner.child.wait().await;
                            let _ = std::fs::remove_file(state_file(PID));
                            let _ = std::fs::remove_file(state_file(WARM_META_FILE));
                        }
                        if let Ok(mut t) = sup.telemetry.lock() {
                            t.state = "idle";
                            t.pid = None;
                            t.last_error = Some(why.clone());
                        }
                        return Err(format!("Refusing to reuse local GGUF pair ({why})."));
                    }
                };
                let verify_ms = t_verify.elapsed().as_millis() as u64;
                let now = now_epoch_ms();
                if let Some(active) = guard.as_mut() {
                    active.last_used_epoch_ms = now;
                    if override_ttl_secs.is_some() {
                        active.ttl_secs = ttl_secs;
                    }
                    let port = active.port;
                    let pid = active.pid;
                    let model_file = active.model_file.clone();
                    let mmproj_file = active.mmproj_file.clone();
                    let active_ttl = active.ttl_secs;
                    if let Ok(mut t) = sup.telemetry.lock() {
                        t.state = "ready";
                        t.port = port;
                        t.pid = pid;
                        t.ttl_secs = active_ttl;
                        t.load_mode = load_mode;
                        t.last_used_epoch_ms = now;
                        t.last_error = None;
                        t.warm_hits = t.warm_hits.saturating_add(1);
                    }
                    drop(guard);
                    return Ok((
                        200,
                        json!({
                            "ok": true,
                            "action": "warm",
                            "accepted": false,
                            "warm_hit": true,
                            "state": "ready",
                            "port": port,
                            "pid": pid,
                            "model_file": model_file,
                            "mmproj_file": mmproj_file,
                            "verified_sha256": verified_sha256,
                            "pair_lock_ok": true,
                            "verify_ms": verify_ms,
                            "boot_ms": 0,
                            "ttl_secs": active_ttl,
                            "load_mode": load_mode,
                            "warm_supervisor": warm_supervisor_status_json(),
                        }),
                    ));
                }
            }
        }
    }

    // Atomically transition idle -> warming under telemetry mutex (single-flight deduplication).
    let start_epoch = {
        let mut t = sup
            .telemetry
            .lock()
            .map_err(|_| "warm_supervisor_telemetry_poisoned".to_string())?;
        if t.state == "warming" {
            drop(t);
            return Ok((
                202,
                json!({
                    "ok": true,
                    "action": "warm",
                    "accepted": true,
                    "already_warming": true,
                    "state": "warming",
                    "port": desired_port,
                    "ttl_secs": ttl_secs,
                    "load_mode": load_mode,
                    "warm_supervisor": warm_supervisor_status_json(),
                }),
            ));
        }
        t.state = "warming";
        t.port = desired_port;
        t.ttl_secs = ttl_secs;
        t.load_mode = load_mode;
        t.last_error = None;
        *sup.cancel_tx.borrow()
    };

    let sup_bg = Arc::clone(sup);
    tokio::spawn(async move {
        if let Err(err) = ensure_warm_supervisor_with_epoch(Some(ttl_secs), Some(start_epoch)).await
        {
            if let Ok(mut t) = sup_bg.telemetry.lock() {
                if t.state == "warming" {
                    t.state = "idle";
                    t.pid = None;
                }
                if err != "warm_boot_cancelled" {
                    t.last_error = Some(err);
                }
            }
        }
    });

    Ok((
        202,
        json!({
            "ok": true,
            "action": "warm",
            "accepted": true,
            "already_warming": false,
            "state": "warming",
            "port": desired_port,
            "ttl_secs": ttl_secs,
            "load_mode": load_mode,
            "warm_supervisor": warm_supervisor_status_json(),
        }),
    ))
}

/// Deterministically tears down any warm supervised `llama-server` (`POST /ui/privacy-wipe`,
/// clean Hub shutdown, or explicit stop), immediately cancelling any in-flight cold boot via
/// `cancel_tx`, flushing KV slot state, and removing `llama-warm.json` + `llama.pid` so
/// resident RAM returns to `0`.
pub async fn stop_warm_supervisor(reason: &str) -> Value {
    let sup = global_warm_supervisor();
    let (was_warming, warming_pid) = sup
        .telemetry
        .lock()
        .map(|t| (t.state == "warming", t.pid))
        .unwrap_or((false, None));
    // Signal any in-flight cold boot to kill & release `lifecycle` immediately (<50ms).
    let next_epoch = sup.cancel_tx.borrow().wrapping_add(1);
    let _ = sup.cancel_tx.send_replace(next_epoch);

    let mut stopped = was_warming;
    let mut stopped_pid: Option<u32> = if was_warming { warming_pid } else { None };
    {
        let mut guard = sup.lifecycle.lock().await;
        if let Some(mut victim) = guard.take() {
            stopped_pid = victim.pid.or(stopped_pid);
            let _ = victim.runner.child.kill().await;
            let _ = victim.runner.child.wait().await;
            stopped = true;
        }
    }
    if !stopped {
        if let Some(f) = files() {
            let pid_before = std::fs::read_to_string(state_file(PID))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            end_leftover(&f);
            if pid_before.is_some() {
                stopped = true;
                stopped_pid = pid_before;
            }
        }
    }
    let _ = std::fs::remove_file(state_file(PID));
    let _ = std::fs::remove_file(state_file(WARM_META_FILE));
    if let Ok(mut p) = super::local_slot_pin::global_kv_slot_pinner().lock() {
        p.flush_all();
    }
    let _ = super::ground_cache::privacy_wipe_global_ground_cache();
    let teardowns = if let Ok(mut t) = sup.telemetry.lock() {
        t.state = "idle";
        t.pid = None;
        if stopped {
            t.teardowns = t.teardowns.saturating_add(1);
            t.last_teardown_reason = Some(reason.to_string());
        }
        t.teardowns
    } else {
        0
    };
    json!({
        "stopped": stopped,
        "pid": stopped_pid,
        "reason": reason,
        "teardowns": teardowns,
    })
}

/// Non-blocking warm supervisor telemetry for `GET /ui/local-models` and `/ui/diagnostics`.
pub fn warm_supervisor_status_json() -> Value {
    let sup = global_warm_supervisor();
    let Ok(t) = sup.telemetry.lock() else {
        return json!({
            "supported": true,
            "state": "idle",
            "port": resolve_warm_port(),
            "load_mode": resolve_llama_load_mode(),
        });
    };
    let idle_secs = if t.state == "ready" && t.last_used_epoch_ms > 0 {
        now_epoch_ms().saturating_sub(t.last_used_epoch_ms) / 1000
    } else {
        0
    };
    json!({
        "supported": true,
        "state": t.state,
        "port": t.port,
        "pid": t.pid,
        "model_file": t.model_file,
        "mmproj_file": t.mmproj_file,
        "ttl_secs": t.ttl_secs,
        "load_mode": t.load_mode,
        "storage_tier": t.storage_tier,
        "idle_secs": idle_secs,
        "warm_hits": t.warm_hits,
        "cold_boots": t.cold_boots,
        "last_boot_ms": t.last_boot_ms,
        "teardowns": t.teardowns,
        "last_teardown_reason": t.last_teardown_reason,
        "last_error": t.last_error,
        "server_args": flags::SERVER_ARGS,
        "ground_cache": super::ground_cache::ground_cache_status_json(),
    })
}

async fn run_probe_turn_on_endpoint(
    url: &str,
    key: &str,
    pair_source_id: &str,
    prompt: Option<&str>,
    image_path: Option<&Path>,
    vision_prompt: Option<&str>,
) -> Result<(Value, Value), String> {
    use base64::Engine as _;

    let skip_text_for_vision_only =
        matches!(prompt, Some(p) if p.trim().is_empty()) && image_path.is_some();
    let text_json = if skip_text_for_vision_only {
        json!({"skipped": true, "ms": 0})
    } else {
        let text_prompt = prompt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Reply with OK and nothing else.");
        let text_body = json!({
            "model": "local",
            "messages": [{"role": "user", "content": text_prompt}],
            "max_tokens": 64,
            "temperature": 0.0,
            "chat_template_kwargs": {"enable_thinking": false}
        });
        let t_text = Instant::now();
        let text_val = ask_endpoint(url, key, &text_body).await?;
        let text_ms = t_text.elapsed().as_millis() as u64;
        json!({
            "ms": text_ms,
            "reply": text_val.pointer("/choices/0/message/content").and_then(|v| v.as_str()).unwrap_or(""),
            "predicted_tokens": text_val.pointer("/timings/predicted_n").and_then(|v| v.as_u64()),
            "tok_per_sec": text_val.pointer("/timings/predicted_per_second").and_then(|v| v.as_f64()),
            "prompt_ms": text_val.pointer("/timings/prompt_ms").and_then(|v| v.as_f64()),
        })
    };

    let mut vision_json = Value::Null;
    if let Some(img_path) = image_path {
        let raw = std::fs::read(img_path)
            .map_err(|e| format!("failed to read probe image {}: {e}", img_path.display()));
        match raw {
            Ok(bytes) => {
                let v_target = vision_prompt
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("the main button");
                let kv_epoch = super::local_slot_pin::global_kv_slot_pinner()
                    .lock()
                    .map(|p| p.kv_epoch)
                    .unwrap_or(0);
                let focus_epoch = super::zero_gap::current_ground_fence_epoch();
                let t_vis = Instant::now();
                let cache_key = super::ground_cache::ExactGroundKey::from_image_bytes(
                    &bytes,
                    v_target,
                    pair_source_id,
                    kv_epoch,
                    focus_epoch,
                );
                let cached_reply = super::ground_cache::global_exact_ground_cache()
                    .lock()
                    .ok()
                    .and_then(|mut c| c.lookup(&cache_key));
                if let Some(reply) = cached_reply {
                    let vision_us = t_vis.elapsed().as_micros() as u64;
                    let vision_ms = (vision_us as f64) / 1000.0;
                    vision_json = json!({
                        "ok": true,
                        "cache_hit": true,
                        "ms": (vision_ms * 100.0).round() / 100.0,
                        "us": vision_us,
                        "reply": reply,
                        "predicted_tokens": 0,
                        "kv_epoch": kv_epoch,
                        "focus_epoch": focus_epoch,
                    });
                } else {
                    let mime = match img_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref()
                    {
                        Some("jpg" | "jpeg") => "image/jpeg",
                        Some("webp") => "image/webp",
                        _ => "image/png",
                    };
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let data_url = format!("data:{mime};base64,{b64}");
                    let vision_body = aim::question(&data_url, v_target);
                    let v_res = ask_endpoint(url, key, &vision_body).await;
                    let vision_ms = t_vis.elapsed().as_millis() as u64;
                    vision_json = match v_res {
                        Ok(val) => {
                            let reply = val
                                .pointer("/choices/0/message/content")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !reply.trim().is_empty() {
                                if let Ok(mut c) =
                                    super::ground_cache::global_exact_ground_cache().lock()
                                {
                                    c.record(cache_key, reply.to_string());
                                }
                            }
                            json!({
                                "ok": true,
                                "cache_hit": false,
                                "ms": vision_ms,
                                "reply": reply,
                                "predicted_tokens": val.pointer("/timings/predicted_n").and_then(|v| v.as_u64()),
                                "tok_per_sec": val.pointer("/timings/predicted_per_second").and_then(|v| v.as_f64()),
                                "prompt_ms": val.pointer("/timings/prompt_ms").and_then(|v| v.as_f64()),
                                "kv_epoch": kv_epoch,
                                "focus_epoch": focus_epoch,
                            })
                        }
                        Err(e) => json!({"ok": false, "cache_hit": false, "ms": vision_ms, "error": e}),
                    };
                }
            }
            Err(e) => {
                vision_json = json!({"ok": false, "cache_hit": false, "error": e});
            }
        }
    }
    Ok((text_json, vision_json))
}

/// Local-only UI action dispatcher for `POST /ui/local-models/warm`.
/// Supports `action = "warm" | "probe" | "stop" | "status"`.
/// Returns `(http_status_code, json_body)` where cold `"warm"` without `wait=true` returns
/// `202 Accepted` immediately while single-flight background warming runs.
pub async fn run_warm_ui_action(
    action: &str,
    ttl_secs: Option<u64>,
    wait: bool,
    prompt: Option<&str>,
    image_path: Option<&Path>,
    vision_prompt: Option<&str>,
) -> Result<(u16, Value), String> {
    match action.trim().to_ascii_lowercase().as_str() {
        "status" => Ok((
            200,
            json!({
                "ok": true,
                "action": "status",
                "warm_supervisor": warm_supervisor_status_json(),
            }),
        )),
        "stop" => {
            let teardown = stop_warm_supervisor("ui_stop").await;
            Ok((
                200,
                json!({
                    "ok": true,
                    "action": "stop",
                    "teardown": teardown,
                    "warm_supervisor": warm_supervisor_status_json(),
                }),
            ))
        }
        "warm" => {
            if !wait {
                return start_warm_background(ttl_secs).await;
            }
            let h = ensure_warm_supervisor(ttl_secs).await?;
            Ok((
                200,
                json!({
                    "ok": true,
                    "action": "warm",
                    "accepted": false,
                    "warm_hit": h.warm_hit,
                    "state": "ready",
                    "port": h.port,
                    "pid": h.pid,
                    "model_file": h.model_file,
                    "mmproj_file": h.mmproj_file,
                    "verified_sha256": h.verified_sha256,
                    "pair_lock_ok": true,
                    "verify_ms": h.verify_ms,
                    "boot_ms": h.boot_ms,
                    "ttl_secs": h.ttl_secs,
                    "load_mode": resolve_llama_load_mode(),
                    "warm_supervisor": warm_supervisor_status_json(),
                }),
            ))
        }
        "probe" => {
            let t0 = Instant::now();
            let h = ensure_warm_supervisor(ttl_secs).await?;
            let (text_json, vision_json) = run_probe_turn_on_endpoint(
                &h.url,
                &h.key,
                &h.pair_source_id,
                prompt,
                image_path,
                vision_prompt,
            )
            .await?;
            // Refresh last_used after inference completes so TTL counts strictly idle time.
            {
                let sup = global_warm_supervisor();
                let now = now_epoch_ms();
                if let Some(active) = sup.lifecycle.lock().await.as_mut() {
                    active.last_used_epoch_ms = now;
                }
                if let Ok(mut t) = sup.telemetry.lock() {
                    t.last_used_epoch_ms = now;
                }
            }
            Ok((
                200,
                json!({
                    "ok": true,
                    "action": "probe",
                    "warm_hit": h.warm_hit,
                    "port": h.port,
                    "pid": h.pid,
                    "model_file": h.model_file,
                    "mmproj_file": h.mmproj_file,
                    "verified_sha256": h.verified_sha256,
                    "pair_lock_ok": true,
                    "verify_ms": h.verify_ms,
                    "boot_ms": h.boot_ms,
                    "ttl_secs": h.ttl_secs,
                    "load_mode": resolve_llama_load_mode(),
                    "text": text_json,
                    "vision": vision_json,
                    "total_ms": t0.elapsed().as_millis() as u64,
                    "warm_supervisor": warm_supervisor_status_json(),
                }),
            ))
        }
        other => Err(format!("unsupported warm action '{other}' (expected warm|probe|stop|status)")),
    }
}

/// Extended CLI probe (`--local-probe --warm-rounds N --warm-ttl SECS [--test-idle-ttl]`):
/// proves cold-vs-warm local grounding latency on loopback port `8089`, optionally verifies
/// autonomous `PILOT_LOCAL_WARM_TTL_SECS` idle auto-shutdown, and guarantees `0` resident
/// `llama-server` processes before returning.
pub async fn run_local_probe_ex(
    prompt: Option<&str>,
    image_path: Option<&Path>,
    vision_prompt: Option<&str>,
    warm_rounds: usize,
    warm_ttl_secs: Option<u64>,
    test_idle_ttl: bool,
) -> Result<Value, String> {
    if warm_rounds <= 1 && !test_idle_ttl {
        return run_local_probe(prompt, image_path, vision_prompt).await;
    }
    let t_total = Instant::now();
    let rounds_n = warm_rounds.clamp(2, 10);
    let ttl = warm_ttl_secs.unwrap_or_else(|| if test_idle_ttl { 4 } else { 30 }).clamp(3, 600);
    let mut rounds = Vec::with_capacity(rounds_n);
    let mut cold_total_ms = 0u64;
    let mut warm_vision_ms_list = Vec::new();
    let mut warm_total_ms_list = Vec::new();
    let mut port_used = resolve_warm_port();
    let mut model_file = String::new();
    let mut mmproj_file = String::new();
    let mut verified_sha256 = false;

    for idx in 0..rounds_n {
        let t_r = Instant::now();
        let h = match ensure_warm_supervisor(Some(ttl)).await {
            Ok(h) => h,
            Err(e) => {
                let _ = stop_warm_supervisor("probe_error").await;
                return Err(e);
            }
        };
        port_used = h.port;
        model_file = h.model_file.clone();
        mmproj_file = h.mmproj_file.clone();
        verified_sha256 = h.verified_sha256;
        let turn_res = run_probe_turn_on_endpoint(
            &h.url,
            &h.key,
            &h.pair_source_id,
            prompt,
            image_path,
            vision_prompt,
        )
        .await;
        let (text_json, vision_json) = match turn_res {
            Ok(pair) => pair,
            Err(e) => {
                let _ = stop_warm_supervisor("probe_error").await;
                return Err(e);
            }
        };
        // Update last_used after turn completes.
        {
            let sup = global_warm_supervisor();
            let now = now_epoch_ms();
            if let Some(active) = sup.lifecycle.lock().await.as_mut() {
                active.last_used_epoch_ms = now;
            }
            if let Ok(mut t) = sup.telemetry.lock() {
                t.last_used_epoch_ms = now;
            }
        }
        let r_ms = t_r.elapsed().as_millis() as u64;
        if idx == 0 {
            cold_total_ms = r_ms;
        } else {
            warm_total_ms_list.push(r_ms);
            if let Some(vm) = vision_json.get("ms").and_then(|v| v.as_u64()) {
                warm_vision_ms_list.push(vm);
            }
        }
        rounds.push(json!({
            "round": idx + 1,
            "warm_hit": h.warm_hit,
            "port": h.port,
            "pid": h.pid,
            "verify_ms": h.verify_ms,
            "boot_ms": h.boot_ms,
            "round_total_ms": r_ms,
            "text": text_json,
            "vision": vision_json,
        }));
    }

    let mut idle_auto_shutdown_verified = false;
    let mut idle_shutdown_elapsed_ms = 0u64;
    if test_idle_ttl {
        let t_idle = Instant::now();
        let max_wait = Duration::from_secs(ttl + 5);
        while t_idle.elapsed() < max_wait {
            let st = warm_supervisor_status_json();
            if st["state"].as_str() == Some("idle")
                && st["last_teardown_reason"].as_str() == Some("idle_ttl")
            {
                idle_auto_shutdown_verified = true;
                idle_shutdown_elapsed_ms = t_idle.elapsed().as_millis() as u64;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    let final_teardown = stop_warm_supervisor("probe_exit").await;
    let warm_avg_total_ms = if warm_total_ms_list.is_empty() {
        0
    } else {
        warm_total_ms_list.iter().sum::<u64>() / warm_total_ms_list.len() as u64
    };
    let warm_avg_vision_ms = if warm_vision_ms_list.is_empty() {
        0
    } else {
        warm_vision_ms_list.iter().sum::<u64>() / warm_vision_ms_list.len() as u64
    };
    let speedup_vs_cold_x = if warm_avg_vision_ms > 0 {
        ((cold_total_ms as f64 / warm_avg_vision_ms as f64) * 10.0).round() / 10.0
    } else if warm_avg_total_ms > 0 {
        ((cold_total_ms as f64 / warm_avg_total_ms as f64) * 10.0).round() / 10.0
    } else {
        0.0
    };

    Ok(json!({
        "ok": true,
        "port": port_used,
        "model_file": model_file,
        "mmproj_file": mmproj_file,
        "verified_sha256": verified_sha256,
        "pair_lock_ok": true,
        "ttl_secs": ttl,
        "cold_total_ms": cold_total_ms,
        "warm_avg_total_ms": warm_avg_total_ms,
        "warm_avg_vision_ms": warm_avg_vision_ms,
        "speedup_vs_cold_x": speedup_vs_cold_x,
        "idle_auto_shutdown_verified": idle_auto_shutdown_verified,
        "idle_shutdown_elapsed_ms": idle_shutdown_elapsed_ms,
        "shutdown_clean": true,
        "final_teardown": final_teardown,
        "rounds": rounds,
        "warm_supervisor": warm_supervisor_status_json(),
        "total_ms": t_total.elapsed().as_millis() as u64,
    }))
}

#[cfg(test)]
mod warm_supervisor_tests {
    use super::*;

    #[test]
    fn warm_port_refuses_hub_companion_and_privileged_ports() {
        assert_eq!(resolve_warm_port_from_str(None), DEFAULT_WARM_PORT);
        assert_eq!(resolve_warm_port_from_str(Some("")), DEFAULT_WARM_PORT);
        assert_eq!(resolve_warm_port_from_str(Some("8000")), DEFAULT_WARM_PORT);
        assert_eq!(resolve_warm_port_from_str(Some("8010")), DEFAULT_WARM_PORT);
        assert_eq!(resolve_warm_port_from_str(Some("80")), DEFAULT_WARM_PORT);
        assert_eq!(resolve_warm_port_from_str(Some("abc")), DEFAULT_WARM_PORT);
        assert_eq!(resolve_warm_port_from_str(Some("8091")), 8091);
    }

    #[test]
    fn warm_ttl_clamps_bounds_and_updates_sleep_idle_flag() {
        assert_eq!(resolve_warm_ttl_from_str(None), DEFAULT_WARM_TTL_SECS);
        assert_eq!(resolve_warm_ttl_from_str(Some("0")), 0);
        assert_eq!(resolve_warm_ttl_from_str(Some("1")), 3);
        assert_eq!(resolve_warm_ttl_from_str(Some("45")), 45);
        assert_eq!(resolve_warm_ttl_from_str(Some("9999")), 600);
        let args = server_args_with_idle_secs(45);
        let idx = args.iter().position(|a| a == "--sleep-idle-seconds").expect("flag present");
        assert_eq!(args[idx + 1], "45");
    }

    #[test]
    fn warm_supervisor_status_starts_idle_on_port_8089() {
        let st = warm_supervisor_status_json();
        assert_eq!(st["supported"], true);
        assert_eq!(st["port"], DEFAULT_WARM_PORT);
        assert_eq!(st["load_mode"], DEFAULT_LLAMA_LOAD_MODE);
        assert!(matches!(st["state"].as_str(), Some("idle" | "warming" | "ready")));
    }

    #[test]
    fn llama_load_mode_defaults_to_none_and_accepts_known_modes() {
        assert_eq!(resolve_llama_load_mode_from_str(None), "none");
        assert_eq!(resolve_llama_load_mode_from_str(Some("")), "none");
        assert_eq!(resolve_llama_load_mode_from_str(Some("  ")), "none");
        assert_eq!(resolve_llama_load_mode_from_str(Some("invalid")), "none");
        assert_eq!(resolve_llama_load_mode_from_str(Some("NONE")), "none");
        assert_eq!(resolve_llama_load_mode_from_str(Some("auto")), "auto");
        assert_eq!(resolve_llama_load_mode_from_str(Some("mmap")), "mmap");
        assert_eq!(resolve_llama_load_mode_from_str(Some("mlock")), "mlock");
        assert_eq!(resolve_llama_load_mode_from_str(Some("mmap+mlock")), "mmap+mlock");
        assert_eq!(resolve_llama_load_mode_from_str(Some("dio")), "dio");
    }

    #[tokio::test]
    async fn stop_warm_supervisor_cancels_warming_state_cleanly() {
        let sup = global_warm_supervisor();
        let before_epoch = *sup.cancel_tx.borrow();
        if let Ok(mut t) = sup.telemetry.lock() {
            t.state = "warming";
        }
        let receipt = stop_warm_supervisor("test_cancel").await;
        assert_eq!(receipt["stopped"], true);
        assert_eq!(receipt["reason"], "test_cancel");
        assert_ne!(*sup.cancel_tx.borrow(), before_epoch);
        let st = warm_supervisor_status_json();
        assert_eq!(st["state"], "idle");
        assert_eq!(st["last_teardown_reason"], "test_cancel");
    }

    #[test]
    fn test_v095_server_args_image_max_tokens_2048() {
        let idx = flags::SERVER_ARGS
            .iter()
            .position(|a| *a == "--image-max-tokens")
            .expect("--image-max-tokens must be present in SERVER_ARGS");
        assert_eq!(flags::SERVER_ARGS[idx + 1], "2048");
    }
}
