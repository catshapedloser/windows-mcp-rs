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
    sync::{mpsc, Mutex},
};

/// Loading twenty gigabytes from a cold disk takes a while.
const STARTING: Duration = Duration::from_secs(180);
const ANSWERING: Duration = Duration::from_secs(180);
const PID: &str = "llama.pid";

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
    let ours = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
        .is_ok_and(|out| {
            let command = String::from_utf8_lossy(&out.stdout);
            command.contains("llama-server") && command.contains(&*files.model.to_string_lossy())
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

fn spawn(files: &Files, log: &Path) -> Result<Runner, String> {
    end_leftover(files);
    let fail = |e: std::io::Error| e.to_string();
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(fail)?.port();
    let key = secret().map_err(fail)?;
    let log = std::fs::File::create(log).map_err(fail)?;
    let mut cmd = Command::new(&files.server);
    cmd.arg("-m")
        .arg(&files.model)
        .arg("--mmproj")
        .arg(&files.projector)
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(flags::SERVER_ARGS)
        .env("LLAMA_API_KEY", &key)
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
        let _ = std::fs::write(state_file(PID), pid.to_string());
    }
    Ok(Runner { child, url: format!("http://127.0.0.1:{port}"), key })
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
    super::local_models::verify_model_pair_before_boot(&files.model, &files.projector)
        .map_err(|why| format!("Refusing to boot local GGUF pair ({why})."))?;
    let log_path = state_file("llama.log");
    let mut started = spawn(&files, &log_path)?;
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
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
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
