//! One llama-server at a time, started only when the owner is away, and what
//! it costs in memory.

use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::process::{Child, Command};

#[path = "../../../src/pilot/local/flags.rs"]
mod flags;

const SERVER: &str = "/opt/homebrew/bin/llama-server";
/// The owner counts as away after this long without a key or the mouse.
const AWAY: u64 = 120;
/// Free memory, percent, needed before loading twenty gigabytes.
const ROOM: u64 = 55;

#[derive(Clone)]
pub struct Config {
    pub model: PathBuf,
    pub projector: PathBuf,
    /// Added after the shipping flags, so a later flag wins.
    pub extra: Vec<String>,
    /// Run even while the owner is at the Mac.
    pub now: bool,
}

struct Running {
    child: Child,
    url: String,
    key: String,
}

pub struct Server {
    config: Config,
    running: Option<Running>,
    web: reqwest::Client,
    pub peak_gb: f64,
    pub free_before: u64,
    pub free_loaded: u64,
}

fn output(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program).args(args).output().map_or_else(|_| String::new(), |o| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub fn idle_seconds() -> u64 {
    output("/usr/sbin/ioreg", &["-c", "IOHIDSystem"])
        .lines()
        .find(|l| l.contains("HIDIdleTime"))
        .and_then(|l| l.rsplit(' ').next()?.parse::<u64>().ok())
        .map_or(0, |ns| ns / 1_000_000_000)
}

fn free_percent() -> u64 {
    output("/usr/bin/memory_pressure", &["-Q"])
        .rsplit_once(':')
        .and_then(|(_, v)| v.trim().trim_end_matches('%').parse().ok())
        .unwrap_or(0)
}

fn footprint_gb(pid: u32) -> f64 {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let got = unsafe { libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) };
    if got == 0 {
        info.ri_phys_footprint as f64 / 1e9
    } else {
        0.0
    }
}

impl Server {
    pub fn new(config: Config) -> Self {
        Server { config, running: None, web: reqwest::Client::new(), peak_gb: 0.0, free_before: 0, free_loaded: 0 }
    }

    /// Waits until the owner is away, giving the memory back if they stay.
    pub async fn wait_until_quiet(&mut self) {
        if self.config.now {
            return;
        }
        let mut waited = 0;
        while idle_seconds() < AWAY {
            if waited == 0 {
                eprintln!("waiting: the owner is at the Mac");
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            waited += 10;
            if waited >= 90 {
                self.stop().await;
            }
        }
    }

    async fn start(&mut self) -> Result<(), String> {
        if !output("/usr/bin/pgrep", &["-x", "llama-server"]).trim().is_empty() {
            return Err("another llama-server is running; one at a time".into());
        }
        self.free_before = free_percent();
        if self.free_before < ROOM {
            return Err(format!("only {}% memory free, need {ROOM}%", self.free_before));
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        let key = format!("eval-{}-{port}", std::process::id());
        let log = std::fs::File::create("runs/llama.log").map_err(|e| e.to_string())?;
        let child = Command::new(SERVER)
            .arg("-m")
            .arg(&self.config.model)
            .arg("--mmproj")
            .arg(&self.config.projector)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .args(flags::SERVER_ARGS)
            .args(&self.config.extra)
            .env("LLAMA_API_KEY", &key)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut running = Running { child, url: format!("http://127.0.0.1:{port}"), key };
        for _ in 0..600 {
            if !matches!(running.child.try_wait(), Ok(None)) {
                return Err("llama-server stopped while loading, see runs/llama.log".into());
            }
            let health = self.web.get(format!("{}/health", running.url)).timeout(Duration::from_secs(2)).send().await;
            if health.is_ok_and(|r| r.status().is_success()) {
                self.free_loaded = free_percent();
                self.running = Some(running);
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err("llama-server did not load in three minutes".into())
    }

    /// Sends one chat request, starting the server if need be.
    pub async fn ask(&mut self, body: &Value) -> Result<Value, String> {
        if self.running.is_none() {
            self.start().await?;
        }
        let running = self.running.as_ref().ok_or("no server")?;
        let response = self.web.post(format!("{}/v1/chat/completions", running.url))
            .bearer_auth(&running.key).json(body).timeout(Duration::from_secs(180)).send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let value: Value = response.json().await.map_err(|e| e.to_string())?;
        if let Some(pid) = running.child.id() {
            self.peak_gb = self.peak_gb.max(footprint_gb(pid));
        }
        if !status.is_success() {
            return Err(value["error"]["message"].as_str().map_or_else(|| status.to_string(), str::to_owned));
        }
        Ok(value)
    }

    pub async fn stop(&mut self) {
        if let Some(mut running) = self.running.take() {
            let _ = running.child.kill().await;
        }
    }
}
