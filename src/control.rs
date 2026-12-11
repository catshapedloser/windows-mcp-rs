//! Shared live runtime control state (Running / Paused / Stopped), theme selector,
//! rolling activity history, sparkline buckets, and SSE broadcast channel.
//! Platform-independent so Windows and macOS hosts share the exact same control plane.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::broadcast;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RunState {
    Running = 0,
    Paused = 1,
    Stopped = 2,
}

impl RunState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => RunState::Paused,
            2 => RunState::Stopped,
            _ => RunState::Running,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Running => "running",
            RunState::Paused => "paused",
            RunState::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionRecord {
    pub id: u64,
    pub ts_ms: u64,
    pub computer: String,
    pub tool: String,
    pub args_summary: String,
    pub status: String,
    pub duration_ms: u64,
    pub result_preview: String,
    pub is_error: bool,
}

pub struct AgentControl {
    state: AtomicU8,
    step_count: AtomicU64,
    started: Instant,
    computer: String,
    theme: Mutex<String>,
    history: Mutex<VecDeque<ActionRecord>>,
    /// Rolling 24 buckets of action counts (each bucket = 2s window) for the overlay sparkline.
    spark_ts: Mutex<VecDeque<Instant>>,
    tx: broadcast::Sender<ActionRecord>,
}

impl AgentControl {
    pub fn new(initial_theme: &str) -> Arc<Self> {
        let computer = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Windows-PC".into());
        let (tx, _) = broadcast::channel(256);
        Arc::new(Self {
            state: AtomicU8::new(RunState::Running as u8),
            step_count: AtomicU64::new(0),
            started: Instant::now(),
            computer,
            theme: Mutex::new(initial_theme.to_string()),
            history: Mutex::new(VecDeque::with_capacity(512)),
            spark_ts: Mutex::new(VecDeque::with_capacity(128)),
            tx,
        })
    }

    pub fn state(&self) -> RunState {
        RunState::from_u8(self.state.load(Ordering::Relaxed))
    }

    pub fn set_state(&self, s: RunState) {
        self.state.store(s as u8, Ordering::Relaxed);
    }

    pub fn toggle_pause(&self) -> RunState {
        let cur = self.state();
        let next = if cur == RunState::Paused {
            RunState::Running
        } else {
            RunState::Paused
        };
        self.set_state(next);
        next
    }

    pub fn theme(&self) -> String {
        self.theme.lock().unwrap().clone()
    }

    pub fn set_theme(&self, name: &str) {
        *self.theme.lock().unwrap() = name.to_string();
    }

    pub fn computer(&self) -> &str {
        &self.computer
    }

    pub fn step_count(&self) -> u64 {
        self.step_count.load(Ordering::Relaxed)
    }

    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ActionRecord> {
        self.tx.subscribe()
    }

    pub fn record(
        &self,
        tool: &str,
        args_summary: String,
        status: &str,
        duration_ms: u64,
        result_preview: String,
        is_error: bool,
    ) -> ActionRecord {
        let id = self.step_count.fetch_add(1, Ordering::Relaxed) + 1;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let safe_args = crate::vault::redact_for_log(tool, &args_summary);
        let safe_res = crate::vault::redact_for_log(tool, &result_preview);
        let rec = ActionRecord {
            id,
            ts_ms,
            computer: self.computer.clone(),
            tool: tool.to_string(),
            args_summary: safe_args,
            status: status.to_string(),
            duration_ms,
            result_preview: safe_res,
            is_error,
        };
        {
            let mut h = self.history.lock().unwrap();
            if h.len() >= 500 {
                h.pop_front();
            }
            h.push_back(rec.clone());
        }
        {
            let mut sp = self.spark_ts.lock().unwrap();
            let now = Instant::now();
            sp.push_back(now);
            while sp.front().map(|t| now.duration_since(*t).as_secs() > 48).unwrap_or(false) {
                sp.pop_front();
            }
        }
        let _ = self.tx.send(rec.clone());
        rec
    }

    pub fn recent(&self, limit: usize) -> Vec<ActionRecord> {
        let h = self.history.lock().unwrap();
        h.iter().rev().take(limit).cloned().collect()
    }

    /// Returns 24 buckets (oldest -> newest, 2s each) normalized to 0.0..=1.0 for the status bar sparkline.
    pub fn sparkline_buckets(&self) -> [f32; 24] {
        let mut counts = [0u32; 24];
        let now = Instant::now();
        let sp = self.spark_ts.lock().unwrap();
        for t in sp.iter() {
            let age = now.duration_since(*t).as_secs_f32();
            if age >= 0.0 && age < 48.0 {
                let idx = 23usize.saturating_sub((age / 2.0) as usize);
                counts[idx] = counts[idx].saturating_add(1);
            }
        }
        let max_c = counts.iter().copied().max().unwrap_or(1).max(1) as f32;
        let mut out = [0.0f32; 24];
        for i in 0..24 {
            out[i] = (counts[i] as f32 / max_c).clamp(0.0, 1.0);
        }
        out
    }
}
