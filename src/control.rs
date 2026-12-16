//! Shared live runtime control state (Running / Paused / Stopped), theme selector,
//! rolling activity history, sparkline buckets, and SSE broadcast channel.
//! Platform-independent so Windows and macOS hosts share the exact same control plane.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SteerDirective {
    pub id: u64,
    pub ts_ms: u64,
    pub text: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<[i32; 4]>,
}

/// `[W21-03]` Two-way interactive on-screen steering focus region pinned by the human via HUD or overlay.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SteerRegion {
    pub rect: [i32; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub set_at_ms: u64,
    pub expires_at_ms: u64,
}

/// `[W22-03]` Customizable native on-screen caption pill style (`default`, `high_contrast`, `minimal`, or custom hex).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptionStyle {
    pub preset: String,
    pub bg_hex: String,
    pub fg_hex: String,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        Self::from_preset("default")
    }
}

impl CaptionStyle {
    pub fn from_preset(preset: &str) -> Self {
        match preset.trim().to_ascii_lowercase().as_str() {
            "high_contrast" | "high-contrast" | "hc" => Self {
                preset: "high_contrast".into(),
                bg_hex: "#000000".into(),
                fg_hex: "#FFFF00".into(),
            },
            "minimal" | "min" => Self {
                preset: "minimal".into(),
                bg_hex: "#18181B".into(),
                fg_hex: "#E4E4E7".into(),
            },
            _ => Self {
                preset: "default".into(),
                bg_hex: "#14111E".into(),
                fg_hex: "#F7F5FF".into(),
            },
        }
    }

    pub fn sanitize_hex(raw: &str) -> Option<String> {
        let s = raw.trim();
        let hex = s.strip_prefix('#').unwrap_or(s);
        if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            Some(format!("#{}", hex.to_ascii_uppercase()))
        } else {
            None
        }
    }
}

/// `[W22-03]` Unified dual-modality session stream entry merging voice partials/finals,
/// typed Companion HUD steers, compact agent action captions, and Coach Mode progress.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionStreamEntry {
    pub seq: u64,
    pub ts_ms: u64,
    pub modality: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<String>,
}

pub const MAX_SESSION_STREAM_ENTRIES: usize = 64;

/// `[W21-03]` Zero-token visual + foreground-app delta injected after zero-click human takeover quiescence.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HumanTakeoverDelta {
    pub pre_seq: u64,
    pub post_seq: u64,
    pub dirty_tiles: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty_bbox: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curr_app: Option<String>,
    pub paused_ms: u64,
}

/// `[W23-03]` Tri-OS portable Batch task checkpoint (RAM-only under `zero_retention`,
/// optionally persisted to `<cfg_dir>/checkpoints/<id>.json` otherwise) for cross-machine handoff.
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct PortableCheckpoint {
    pub id: String,
    pub source_os: String,
    pub source_computer: String,
    pub completed_step_index: usize,
    pub total_steps: usize,
    #[serde(default)]
    pub target_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_region: Option<SteerRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_delta: Option<HumanTakeoverDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guardrails_snapshot: Vec<crate::safety_gate::GuardrailRule>,
    /// `[W33-03]` Optional ephemeral clipboard payload (<=16 KB, never persisted to disk,
    /// volatile-zeroized on clear/drop) for privacy-safe `fleet_handoff(sync_clipboard=true)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_text: Option<String>,
    pub created_at_ms: u64,
    pub ram_only: bool,
}

pub(crate) fn volatile_zeroize_string(s: &mut String) {
    // SAFETY: volatile-zeroizing owned UTF-8 bytes before clearing string len to 0.
    unsafe {
        let bytes = s.as_bytes_mut();
        for b in bytes.iter_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

impl PortableCheckpoint {
    /// `[W35-01]` Volatile-zeroizes and clears ephemeral fields (e.g. `clipboard_text`) so they
    /// are never retained in RAM stores, written to disk, or serialized over HTTP/MCP.
    pub fn redact_ephemeral_fields(&mut self) {
        if let Some(ref mut s) = self.clipboard_text {
            volatile_zeroize_string(s);
        }
        self.clipboard_text = None;
    }
}

impl Drop for PortableCheckpoint {
    fn drop(&mut self) {
        self.redact_ephemeral_fields();
    }
}

/// `[W35-03]` One-shot zeroized clipboard envelope decoupled from `PortableCheckpoint`
/// (`<= 60s` TTL, never written to disk or `/ui/*`, volatile-zeroized on drop).
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct ClipboardEnvelope {
    pub text: String,
    pub expires_at_ms: u64,
}

impl ClipboardEnvelope {
    pub fn zeroize(&mut self) {
        volatile_zeroize_string(&mut self.text);
        self.expires_at_ms = 0;
    }
}

impl Drop for ClipboardEnvelope {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// `[W35-03]` Recorded target snapshot for pre-commit flight-plan drift guard & auto-rebind.
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct FlightPlanTargetSnapshot {
    pub step_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    pub preview_loc: [i32; 2],
}

/// `[W33-03]` / `[W35-01]` / `[W35-03]` Cached dry-run flight plan awaiting one-click HUD or MCP commit (60s TTL, RAM-only).
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct PendingFlightPlan {
    pub plan_id: String,
    pub steps: Vec<serde_json::Value>,
    pub guardrail_verdicts: Vec<serde_json::Value>,
    pub estimated_ms: u64,
    pub trajectory_tags: Vec<String>,
    #[serde(default)]
    pub has_denied_guardrail: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub batch_options: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preview_targets: Vec<FlightPlanTargetSnapshot>,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

impl HumanTakeoverDelta {
    pub fn format_compact(&self) -> String {
        let bbox_str = match self.dirty_bbox {
            Some([x, y, w, h]) => format!(" bbox={x},{y},{w},{h}"),
            None => String::new(),
        };
        let app_str = match (&self.prev_app, &self.curr_app) {
            (Some(a), Some(b)) if a != b => format!(" app={a}->{b}"),
            (_, Some(b)) => format!(" app={b}"),
            _ => String::new(),
        };
        format!(
            "[HumanTakeoverDelta: paused={}ms seq={}->{} dirty_tiles={}{}{}]",
            self.paused_ms, self.pre_seq, self.post_seq, self.dirty_tiles, bbox_str, app_str
        )
    }
}

pub struct AgentControl {
    state: AtomicU8,
    manual_pause: AtomicBool,
    state_changed_at: Mutex<Option<Instant>>,
    pause_ttl_secs: AtomicU64,
    stop_ttl_secs: AtomicU64,
    step_count: AtomicU64,
    steer_seq: AtomicU64,
    pin_seq: AtomicU64,
    started: Instant,
    computer: String,
    theme: Mutex<String>,
    history: Mutex<VecDeque<ActionRecord>>,
    steer_queue: Mutex<VecDeque<SteerDirective>>,
    steer_gen_tx: tokio::sync::watch::Sender<u64>,
    pin_gen_tx: tokio::sync::watch::Sender<u64>,
    /// Global mouse speed multiplier (`0.25x` slow/teachable .. `4.0x` turbo/instant) (`[W17-03]`).
    mouse_speed_bits: AtomicU32,
    /// `[W27-03]` Adaptive execution speed profile (`teach` | `balanced` | `turbo`).
    speed_profile: AtomicU8,
    speed_profile_gen: AtomicU64,
    batch_narrate: AtomicBool,
    /// `[FF-01]` Active execution mode (`background` = 0, `drive` = 1, `dry_run` = 2).
    execution_mode: AtomicU8,
    /// Per-application mouse speed overrides (lowercased app name -> multiplier `0.25..=4.0`) (`[W17-03]`).
    app_mouse_speeds: Mutex<HashMap<String, f32>>,
    /// `[W21-03]` Active human-pinned focus rectangle with TTL for two-way visual co-piloting.
    steer_region: Mutex<Option<SteerRegion>>,
    /// `[W21-03]` Opt-in human takeover quiescence auto-resume window in ms (`0` = disabled).
    takeover_auto_resume_ms: AtomicU64,
    /// `[W22-03]` Bounded dual-modality session stream ring (voice + typed steer + agent captions + coach).
    session_stream_seq: AtomicU64,
    session_stream: Mutex<VecDeque<SessionStreamEntry>>,
    /// `[W22-03]` Customizable native overlay caption pill style.
    caption_style: Mutex<CaptionStyle>,
    /// `[W23-03]` Bounded Tri-OS portable task checkpoints (cleared on wipe_memory).
    portable_checkpoints: Mutex<HashMap<String, PortableCheckpoint>>,
    /// `[W31-03]` Thread-safe speculative live step queue for `Batch(stream_queue=true)`.
    live_step_queue: Mutex<VecDeque<serde_json::Value>>,
    /// `[W31-03]` Latest atomic cross-machine fleet handoff status for Companion HUD Fleet strip.
    last_fleet_handoff: Mutex<Option<serde_json::Value>>,
    /// `[W33-03]` Bounded RAM-only pending dry-run flight plans (60s TTL, cleared on commit/wipe).
    pending_flight_plans: Mutex<VecDeque<PendingFlightPlan>>,
    /// Rolling 24 buckets of action counts (each bucket = 2s window) for the overlay sparkline.
    spark_ts: Mutex<VecDeque<Instant>>,
    tx: broadcast::Sender<ActionRecord>,
}

/// `[FF-01]` Execution mode: `background` (non-focus-stealing AX/CDP), `drive` (active cursor), `dry_run`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ExecutionMode {
    Background = 0,
    Drive = 1,
    DryRun = 2,
}

impl ExecutionMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => ExecutionMode::Background,
            2 => ExecutionMode::DryRun,
            _ => ExecutionMode::Drive,
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "background" | "bg" | "stealth" => ExecutionMode::Background,
            "dry_run" | "dry-run" | "preview" => ExecutionMode::DryRun,
            _ => ExecutionMode::Drive,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ExecutionMode::Background => "background",
            ExecutionMode::Drive => "drive",
            ExecutionMode::DryRun => "dry_run",
        }
    }
}


/// `[W27-03]` Adaptive execution speed profile (`"teach"` | `"balanced"` | `"turbo"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SpeedProfile {
    Teach = 0,
    Balanced = 1,
    Turbo = 2,
}

impl SpeedProfile {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => SpeedProfile::Teach,
            2 => SpeedProfile::Turbo,
            _ => SpeedProfile::Balanced,
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "teach" | "slow" | "deliberate" => SpeedProfile::Teach,
            "turbo" | "fastest" | "instant" | "warp" => SpeedProfile::Turbo,
            _ => SpeedProfile::Balanced,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SpeedProfile::Teach => "teach",
            SpeedProfile::Balanced => "balanced",
            SpeedProfile::Turbo => "turbo",
        }
    }

    pub fn settle_pacing_ms(self) -> u64 {
        match self {
            SpeedProfile::Teach => 250,
            SpeedProfile::Balanced => 80,
            SpeedProfile::Turbo => 0,
        }
    }
}

static GLOBAL_SPEED_PROFILE: AtomicU8 = AtomicU8::new(SpeedProfile::Balanced as u8);

pub fn global_speed_profile() -> SpeedProfile {
    SpeedProfile::from_u8(GLOBAL_SPEED_PROFILE.load(Ordering::Acquire))
}

pub fn set_global_speed_profile(p: SpeedProfile) -> SpeedProfile {
    GLOBAL_SPEED_PROFILE.store(p as u8, Ordering::Release);
    p
}

/// `[W27-03]` Pure speed-profile velocity resolver (testable without global state).
pub fn resolve_profile_velocity_multiplier(
    profile: SpeedProfile,
    base_mult: f32,
    safety_gate_elevated: bool,
    dirty_tiles: u32,
    teach_active: bool,
) -> f32 {
    let base = base_mult.clamp(0.25, 4.0);
    match profile {
        SpeedProfile::Teach => base.min(0.65),
        SpeedProfile::Balanced => {
            if teach_active || safety_gate_elevated {
                return base.min(1.0);
            }
            adaptive_velocity_multiplier(base, false, dirty_tiles)
        }
        SpeedProfile::Turbo => {
            if safety_gate_elevated {
                base.min(1.0)
            } else {
                4.0
            }
        }
    }
}

/// `[W27-03]` Computes effective cursor glide duration in milliseconds for a standard 300ms glide.
pub fn effective_velocity_ms_for_multiplier(mult: f32) -> u64 {
    let (dur_s, _) = scale_mouse_move_timing(0.30, mult);
    (dur_s * 1000.0).round() as u64
}

static GLOBAL_MOUSE_SPEED_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static GLOBAL_APP_MOUSE_SPEEDS: std::sync::OnceLock<Mutex<HashMap<String, f32>>> = std::sync::OnceLock::new();

fn global_app_speeds() -> &'static Mutex<HashMap<String, f32>> {
    GLOBAL_APP_MOUSE_SPEEDS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns the active global mouse speed multiplier (`0.25..=4.0`, default `1.0`).
pub fn global_mouse_speed_multiplier() -> f32 {
    f32::from_bits(GLOBAL_MOUSE_SPEED_BITS.load(Ordering::Relaxed)).clamp(0.25, 4.0)
}

/// `[W19-02]` Resolves the effective mouse speed multiplier for `app` (per-app override if set,
/// else global multiplier). Used by macOS, Windows, and Linux smooth-move helpers.
/// `[W23-03]` Adaptive Velocity Governor: automatically downshifts cursor speed from `warp`/`fast`
/// toward `glide` (`1.0x`) when `SafetyGate` risk is elevated or `VisionRing` dirty-tile entropy
/// indicates active page reflow (`>= 24` dirty tiles).
pub fn adaptive_velocity_multiplier(base_mult: f32, safety_gate_elevated: bool, dirty_tiles: u32) -> f32 {
    let base = base_mult.clamp(0.25, 4.0);
    if safety_gate_elevated {
        return base.min(1.0);
    }
    if dirty_tiles >= 24 && base > 1.0 {
        return (base * 0.5).clamp(1.0, 2.0);
    }
    base
}

pub fn global_mouse_speed_for_app(app: Option<&str>) -> f32 {
    let mut base = global_mouse_speed_multiplier();
    if let Some(a) = app {
        let key = a.trim().to_ascii_lowercase();
        if !key.is_empty() {
            if let Ok(g) = global_app_speeds().lock() {
                if let Some(&v) = g.get(&key) {
                    base = v.clamp(0.25, 4.0);
                }
            }
        }
    }
    let sg_elevated = crate::safety_gate::global_gate().is_elevated_risk();
    let dirty_tiles = crate::vision_ring::global_ring().recent_dirty_tile_count();
    let teach_active = crate::overlay_draw::global_teach().is_enabled();
    let profile = global_speed_profile();
    resolve_profile_velocity_multiplier(profile, base, sg_elevated, dirty_tiles, teach_active)
}

/// `[W19-02]` Maps a numeric mouse speed multiplier (`0.25..=4.0`) to an overlay speed pill label.
pub fn speed_pill_label_for_multiplier(mult: f32) -> &'static str {
    let m = mult.clamp(0.25, 4.0);
    if m <= 0.65 {
        "slow"
    } else if m <= 1.45 {
        "normal"
    } else if m <= 2.95 {
        "fast"
    } else {
        "instant"
    }
}

/// Scales a base mouse glide duration & step count by `multiplier` (`0.25x`..`4.0x`).
/// At `>= 4.0x` returns `(0.0, 1)` for instant warp jump.
pub fn scale_mouse_move_timing(base_duration_s: f64, multiplier: f32) -> (f64, usize) {
    let m = multiplier.clamp(0.25, 4.0);
    if m >= 4.0 || base_duration_s <= 0.0 {
        return (0.0, 1);
    }
    let scaled_dur = (base_duration_s / m as f64).clamp(0.005, 4.0);
    let steps = ((scaled_dur * 60.0).round() as usize).clamp(2, 600);
    (scaled_dur, steps)
}

impl AgentControl {
    pub fn new(initial_theme: &str) -> Arc<Self> {
        let computer = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| if cfg!(windows) { "Windows-PC".into() } else { "Mac-Host".into() });
        let (tx, _) = broadcast::channel(256);
        Arc::new(Self {
            state: AtomicU8::new(RunState::Running as u8),
            manual_pause: AtomicBool::new(false),
            state_changed_at: Mutex::new(None),
            pause_ttl_secs: AtomicU64::new(300),
            stop_ttl_secs: AtomicU64::new(600),
            step_count: AtomicU64::new(0),
            steer_seq: AtomicU64::new(0),
            pin_seq: AtomicU64::new(0),
            started: Instant::now(),
            computer,
            theme: Mutex::new(initial_theme.to_string()),
            history: Mutex::new(VecDeque::with_capacity(512)),
            steer_queue: Mutex::new(VecDeque::with_capacity(32)),
            steer_gen_tx: tokio::sync::watch::channel(0u64).0,
            pin_gen_tx: tokio::sync::watch::channel(0u64).0,
            mouse_speed_bits: AtomicU32::new(1.0f32.to_bits()),
            speed_profile: AtomicU8::new(SpeedProfile::Balanced as u8),
            speed_profile_gen: AtomicU64::new(0),
            batch_narrate: AtomicBool::new(false),
            execution_mode: AtomicU8::new(ExecutionMode::Drive as u8),
            app_mouse_speeds: Mutex::new(HashMap::new()),
            steer_region: Mutex::new(None),
            takeover_auto_resume_ms: AtomicU64::new(0),
            session_stream_seq: AtomicU64::new(0),
            session_stream: Mutex::new(VecDeque::with_capacity(MAX_SESSION_STREAM_ENTRIES)),
            caption_style: Mutex::new(CaptionStyle::default()),
            portable_checkpoints: Mutex::new(HashMap::new()),
            live_step_queue: Mutex::new(VecDeque::with_capacity(64)),
            last_fleet_handoff: Mutex::new(None),
            pending_flight_plans: Mutex::new(VecDeque::with_capacity(8)),
            spark_ts: Mutex::new(VecDeque::with_capacity(128)),
            tx,
        })
    }

    pub fn steer_rx(&self) -> tokio::sync::watch::Receiver<u64> {
        self.steer_gen_tx.subscribe()
    }

    /// `[W31-03]` Appends speculative steps to the live streaming Batch queue (capped at 128).
    /// `[FF-01]` Returns the current `ExecutionMode` (`background` | `drive` | `dry_run`).
    pub fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::from_u8(self.execution_mode.load(Ordering::Relaxed))
    }

    /// `[FF-01]` Sets the active `ExecutionMode`.
    pub fn set_execution_mode(&self, mode: ExecutionMode) -> ExecutionMode {
        self.execution_mode.store(mode as u8, Ordering::Relaxed);
        mode
    }

    /// `[NS-01]` Convenience wrapper pushing a single speculative step into `live_step_queue`.
    pub fn push_live_step(&self, step: serde_json::Value) -> usize {
        self.append_live_steps(vec![step])
    }

    /// `[NS-02]` Computes the clear takeover status pill progression:
    /// `HUMAN CONTROL` -> `RESUMING IN Ns` -> `RUNNING`.
    pub fn takeover_pill_status(&self, idle_elapsed_ms: u64) -> String {
        let auto_ms = self.takeover_auto_resume_ms();
        if auto_ms == 0 {
            return "HUMAN CONTROL".to_string();
        }
        if idle_elapsed_ms >= auto_ms {
            return "RUNNING".to_string();
        }
        let rem_ms = auto_ms.saturating_sub(idle_elapsed_ms);
        if idle_elapsed_ms < 500 {
            "HUMAN CONTROL".to_string()
        } else {
            let secs = ((rem_ms + 999) / 1000).max(1);
            format!("RESUMING IN {secs}s")
        }
    }

    pub fn append_live_steps(&self, steps: Vec<serde_json::Value>) -> usize {
        let mut q = self.live_step_queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut added = 0usize;
        for step in steps {
            if q.len() >= 128 {
                break;
            }
            q.push_back(step);
            added += 1;
        }
        added
    }

    /// `[W31-03]` Pops the next queued step for `Batch(stream_queue=true)`.
    pub fn pop_live_step(&self) -> Option<serde_json::Value> {
        self.live_step_queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
    }

    /// `[W31-03]` Returns current live streaming step queue length.
    pub fn live_queue_len(&self) -> usize {
        self.live_step_queue.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// `[W31-03]` Clears all queued live streaming steps.
    pub fn clear_live_queue(&self) -> usize {
        let mut q = self.live_step_queue.lock().unwrap_or_else(|e| e.into_inner());
        let n = q.len();
        q.clear();
        n
    }

    /// `[W31-03]` Records latest cross-machine fleet handoff metadata for HUD Fleet strip.
    pub fn set_last_fleet_handoff(&self, info: serde_json::Value) {
        *self.last_fleet_handoff.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
    }

    /// `[W31-03]` Returns latest cross-machine fleet handoff metadata.
    pub fn last_fleet_handoff(&self) -> Option<serde_json::Value> {
        self.last_fleet_handoff.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `[W33-03]` Saves a RAM-only pending dry-run flight plan (bounded to 8 entries, 60s TTL).
    pub fn save_pending_flight_plan(&self, plan: PendingFlightPlan) -> PendingFlightPlan {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        if let Ok(mut g) = self.pending_flight_plans.lock() {
            g.retain(|p| p.expires_at_ms > now && p.plan_id != plan.plan_id);
            while g.len() >= 8 {
                g.pop_front();
            }
            g.push_back(plan.clone());
        }
        plan
    }

    /// `[W33-03]` Pops an unexpired pending flight plan by `plan_id` (or the latest one if `plan_id` is `None`).
    /// `[W37-01]` Peeks a pending flight plan without removing it (so recoverable drift does not destroy the plan).
    pub fn peek_pending_flight_plan(&self, plan_id: Option<&str>) -> Option<PendingFlightPlan> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut g = self.pending_flight_plans.lock().ok()?;
        g.retain(|p| p.expires_at_ms > now);
        if let Some(pid) = plan_id.map(str::trim).filter(|s| !s.is_empty()) {
            g.iter().find(|p| p.plan_id == pid).cloned()
        } else {
            g.back().cloned()
        }
    }

    pub fn take_pending_flight_plan(&self, plan_id: Option<&str>) -> Option<PendingFlightPlan> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut g = self.pending_flight_plans.lock().ok()?;
        g.retain(|p| p.expires_at_ms > now);
        if let Some(pid) = plan_id.map(str::trim).filter(|s| !s.is_empty()) {
            let pos = g.iter().position(|p| p.plan_id == pid)?;
            g.remove(pos)
        } else {
            g.pop_back()
        }
    }

    /// `[W33-03]` Returns a compact HUD summary of the latest unexpired pending flight plan.
    pub fn active_pending_flight_plan_summary(&self) -> Option<serde_json::Value> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut g = self.pending_flight_plans.lock().ok()?;
        g.retain(|p| p.expires_at_ms > now);
        let top = g.back()?;
        Some(serde_json::json!({
            "plan_id": top.plan_id,
            "steps_count": top.steps.len(),
            "estimated_ms": top.estimated_ms,
            "guardrail_verdicts_count": top.guardrail_verdicts.len(),
            "remaining_ms": top.expires_at_ms.saturating_sub(now),
            "expires_at_ms": top.expires_at_ms,
        }))
    }

    /// `[W33-03]` Clears all pending dry-run flight plans and returns the tags to clear from overlay.
    pub fn clear_pending_flight_plans(&self) -> Vec<String> {
        if let Ok(mut g) = self.pending_flight_plans.lock() {
            let mut tags = Vec::new();
            for p in g.drain(..) {
                tags.extend(p.trajectory_tags);
            }
            tags
        } else {
            Vec::new()
        }
    }

    /// `[W21-03]` Pins a two-way interactive human focus rectangle `[x, y, w, h]` with TTL.
    pub fn set_steer_region(&self, rect: [i32; 4], note: Option<String>, ttl_ms: u64) -> SteerRegion {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let clamped_ttl = ttl_ms.clamp(1_000, 600_000);
        let region = SteerRegion {
            rect,
            note: note.filter(|s| !s.trim().is_empty()),
            set_at_ms: now,
            expires_at_ms: now.saturating_add(clamped_ttl),
        };
        if let Ok(mut g) = self.steer_region.lock() {
            *g = Some(region.clone());
        }
        let next_pin = self.pin_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.pin_gen_tx.send_replace(next_pin);
        region
    }

    /// `[W32-01]` Returns the monotonic visual-pin generation (decoupled from free-text `steer_gen`).
    pub fn current_pin_gen(&self) -> u64 {
        *self.pin_gen_tx.borrow()
    }

    /// `[W32-01]` Permit-safe waiter for visual pointer pin events (`set_steer_region`).
    pub async fn wait_for_pin_since(&self, seen_pin_gen: u64) {
        let mut rx = self.pin_gen_tx.subscribe();
        if *rx.borrow() != seen_pin_gen {
            return;
        }
        loop {
            if rx.changed().await.is_err() {
                return;
            }
            if *rx.borrow() != seen_pin_gen {
                return;
            }
        }
    }

    /// `[W32-01]` Removes any pending `"ui_pin_target"` entries from `steer_queue` after
    /// `Batch(action="wait_annotation")` consumes a pinned region so no phantom steer remains.
    pub fn consume_pin_target_steer(&self) -> usize {
        let mut q = self.steer_queue.lock().unwrap_or_else(|e| e.into_inner());
        let before = q.len();
        q.retain(|d| d.source != "ui_pin_target");
        before.saturating_sub(q.len())
    }

    pub fn clear_steer_region(&self) {
        if let Ok(mut g) = self.steer_region.lock() {
            *g = None;
        }
    }

    /// `[W23-03]` / `[W35-01]` Saves a portable cross-OS Batch checkpoint into RAM (bounded to 32 entries),
    /// always stripping ephemeral clipboard bytes first.
    pub fn save_portable_checkpoint(&self, mut cp: PortableCheckpoint) -> PortableCheckpoint {
        cp.redact_ephemeral_fields();
        if let Ok(mut g) = self.portable_checkpoints.lock() {
            if g.len() >= 32 && !g.contains_key(&cp.id) {
                if let Some(oldest_k) = g
                    .iter()
                    .min_by_key(|(_, v)| v.created_at_ms)
                    .map(|(k, _)| k.clone())
                {
                    g.remove(&oldest_k);
                }
            }
            g.insert(cp.id.clone(), cp.clone());
        }
        cp
    }

    pub fn get_portable_checkpoint(&self, id: &str) -> Option<PortableCheckpoint> {
        self.portable_checkpoints
            .lock()
            .ok()
            .and_then(|g| g.get(id).cloned())
    }

    pub fn list_portable_checkpoints(&self) -> Vec<PortableCheckpoint> {
        let mut out: Vec<PortableCheckpoint> = self
            .portable_checkpoints
            .lock()
            .ok()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        out
    }

    pub fn clear_portable_checkpoints(&self) -> usize {
        if let Ok(mut g) = self.portable_checkpoints.lock() {
            let n = g.len();
            g.clear();
            n
        } else {
            0
        }
    }

    pub fn active_steer_region(&self) -> Option<SteerRegion> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut g = self.steer_region.lock().ok()?;
        if let Some(ref r) = *g {
            if now < r.expires_at_ms {
                return Some(r.clone());
            }
            *g = None;
        }
        None
    }

    pub fn steer_region_hint(&self) -> Option<String> {
        let r = self.active_steer_region()?;
        let [x, y, w, h] = r.rect;
        if let Some(ref n) = r.note {
            Some(format!("[Human Focus Region: {x},{y},{w},{h} ({n})]"))
        } else {
            Some(format!("[Human Focus Region: {x},{y},{w},{h}]"))
        }
    }

    /// `[W21-03]` Returns the opt-in takeover quiescence auto-resume duration (`0` = disabled).
    pub fn takeover_auto_resume_ms(&self) -> u64 {
        self.takeover_auto_resume_ms.load(Ordering::Acquire)
    }

    /// `[W21-03]` Enables (`>0`, clamped to `500..=30000`ms) or disables (`0`) takeover quiescence auto-resume.
    pub fn set_takeover_auto_resume_ms(&self, ms: u64) -> u64 {
        let val = if ms == 0 { 0 } else { ms.clamp(500, 30_000) };
        self.takeover_auto_resume_ms.store(val, Ordering::Release);
        val
    }

    pub fn configure_ttls(&self, pause_secs: u64, stop_secs: u64) {
        self.pause_ttl_secs.store(pause_secs.max(1), Ordering::Relaxed);
        self.stop_ttl_secs.store(stop_secs.max(1), Ordering::Relaxed);
    }

    /// Sets the global mouse speed multiplier (`0.25x`..`4.0x`) and syncs the global atomic mirror (`[W19-02]`).
    pub fn set_mouse_speed_multiplier(&self, mult: f32) -> f32 {
        let clamped = mult.clamp(0.25, 4.0);
        self.mouse_speed_bits.store(clamped.to_bits(), Ordering::Relaxed);
        GLOBAL_MOUSE_SPEED_BITS.store(clamped.to_bits(), Ordering::Relaxed);
        clamped
    }

    pub fn mouse_speed_multiplier(&self) -> f32 {
        f32::from_bits(self.mouse_speed_bits.load(Ordering::Relaxed)).clamp(0.25, 4.0)
    }

    /// `[W27-03]` / `[W29-02]` Sets adaptive execution speed profile (`teach` | `balanced` | `turbo`),
    /// increments the generation counter, and syncs `GLOBAL_SPEED_PROFILE`.
    pub fn set_speed_profile(&self, profile: SpeedProfile) -> SpeedProfile {
        self.speed_profile_gen.fetch_add(1, Ordering::AcqRel);
        self.speed_profile.store(profile as u8, Ordering::Release);
        set_global_speed_profile(profile);
        profile
    }

    pub fn speed_profile_gen(&self) -> u64 {
        self.speed_profile_gen.load(Ordering::Acquire)
    }

    /// `[W29-02]` Restores `prev` only if no external update changed `speed_profile_gen` since `expected_gen`.
    pub fn restore_speed_profile_if_gen(&self, expected_gen: u64, prev: SpeedProfile) -> bool {
        if self
            .speed_profile_gen
            .compare_exchange(
                expected_gen,
                expected_gen.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.speed_profile.store(prev as u8, Ordering::Release);
            set_global_speed_profile(prev);
            true
        } else {
            false
        }
    }

    pub fn speed_profile(&self) -> SpeedProfile {
        SpeedProfile::from_u8(self.speed_profile.load(Ordering::Acquire))
    }

    /// `[W29-03]` Toggles live cross-OS Batch step narration captions.
    pub fn set_batch_narrate(&self, enabled: bool) -> bool {
        self.batch_narrate.store(enabled, Ordering::Release);
        enabled
    }

    pub fn batch_narrate(&self) -> bool {
        self.batch_narrate.load(Ordering::Acquire)
    }

    pub fn effective_velocity_ms(&self, app: Option<&str>) -> u64 {
        let base = self.mouse_speed_for_app(app);
        let sg_elevated = crate::safety_gate::global_gate().is_elevated_risk();
        let dirty_tiles = crate::vision_ring::global_ring().recent_dirty_tile_count();
        let teach_active = crate::overlay_draw::global_teach().is_enabled();
        let eff_mult = resolve_profile_velocity_multiplier(
            self.speed_profile(),
            base,
            sg_elevated,
            dirty_tiles,
            teach_active,
        );
        effective_velocity_ms_for_multiplier(eff_mult)
    }

    /// Sets a per-application mouse speed override (`0.25x`..`4.0x`) and syncs the global mirror (`[W19-02]`).
    pub fn set_app_mouse_speed(&self, app: &str, mult: f32) -> f32 {
        let clamped = mult.clamp(0.25, 4.0);
        let key = app.trim().to_ascii_lowercase();
        if !key.is_empty() {
            if let Ok(mut g) = self.app_mouse_speeds.lock() {
                g.insert(key.clone(), clamped);
            }
            if let Ok(mut gg) = global_app_speeds().lock() {
                gg.insert(key, clamped);
            }
        }
        clamped
    }

    /// Returns a snapshot of per-application mouse speed overrides (`[W19-02]`).
    pub fn app_mouse_speeds_snapshot(&self) -> HashMap<String, f32> {
        self.app_mouse_speeds
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Resolves effective mouse speed for `app` (per-app override if present, else global multiplier).
    pub fn mouse_speed_for_app(&self, app: Option<&str>) -> f32 {
        if let Some(a) = app {
            let key = a.trim().to_ascii_lowercase();
            if !key.is_empty() {
                if let Ok(g) = self.app_mouse_speeds.lock() {
                    if let Some(&v) = g.get(&key) {
                        return v.clamp(0.25, 4.0);
                    }
                }
            }
        }
        self.mouse_speed_multiplier()
    }

    pub fn state(&self) -> RunState {
        let cur = RunState::from_u8(self.state.load(Ordering::Relaxed));
        if cur == RunState::Running {
            return cur;
        }
        let ttl = match cur {
            RunState::Paused => self.pause_ttl_secs.load(Ordering::Relaxed),
            RunState::Stopped => self.stop_ttl_secs.load(Ordering::Relaxed),
            RunState::Running => return RunState::Running,
        };
        if let Ok(mut g) = self.state_changed_at.lock() {
            if let Some(t0) = *g {
                if t0.elapsed().as_secs() >= ttl {
                    // Never silently auto-resume Stopped while an explicit AbortFlag kill switch is active.
                    if crate::interrupt::global().is_aborted() {
                        return cur;
                    }
                    self.state.store(RunState::Running as u8, Ordering::Relaxed);
                    self.manual_pause.store(false, Ordering::Release);
                    *g = None;
                    return RunState::Running;
                }
            }
        }
        cur
    }

    pub fn remaining_ttl_secs(&self) -> Option<u64> {
        let cur = self.state();
        if cur == RunState::Running {
            return None;
        }
        let ttl = match cur {
            RunState::Paused => self.pause_ttl_secs.load(Ordering::Relaxed),
            RunState::Stopped => self.stop_ttl_secs.load(Ordering::Relaxed),
            RunState::Running => return None,
        };
        if let Ok(g) = self.state_changed_at.lock() {
            if let Some(t0) = *g {
                let elapsed = t0.elapsed().as_secs();
                return Some(ttl.saturating_sub(elapsed));
            }
        }
        Some(ttl)
    }

    pub fn refusal_message(&self, cur: RunState) -> String {
        if cur!=RunState::Running && crate::interrupt::global().is_aborted(){
            return format!("{} by user. Waiting for an explicit resume.",cur.as_str());
        }
        let rem = self.remaining_ttl_secs().unwrap_or(0);
        match cur {
            RunState::Paused => format!(
                "paused by user (auto-resumes in {rem}s; resume immediately via /ui or POST /ui/control action=resume)"
            ),
            RunState::Stopped => format!(
                "stopped by user (auto-resumes in {rem}s; resume immediately via /ui or POST /ui/control action=resume)"
            ),
            RunState::Running => String::new(),
        }
    }

    pub fn set_state(&self, s: RunState) {
        self.state.store(s as u8, Ordering::Relaxed);
        self.manual_pause.store(s == RunState::Paused, Ordering::Release);
        if let Ok(mut g) = self.state_changed_at.lock() {
            *g = if s == RunState::Running { None } else { Some(Instant::now()) };
        }
    }

    /// Transitions into Paused due to physical human takeover (eligible for 5s idle auto-resume,
    /// unlike a manual `/ui` or overlay Pause).
    pub fn set_takeover_paused(&self) {
        // Never downgrade a manual pause into an auto-resumable takeover pause.
        if self.is_manual_pause() {
            return;
        }
        self.manual_pause.store(false, Ordering::Release);
        self.state.store(RunState::Paused as u8, Ordering::Relaxed);
        if let Ok(mut g) = self.state_changed_at.lock() {
            *g = Some(Instant::now());
        }
    }

    /// Returns true when the current Paused state was set explicitly by the user (e.g. `/ui` or
    /// overlay Pause button) and must NOT be overridden by the 5s idle takeover auto-resume watcher.
    pub fn is_manual_pause(&self) -> bool {
        self.manual_pause.load(Ordering::Acquire) && self.state() == RunState::Paused
    }

    /// Auto-resumes from a human-takeover pause only; returns `false` if paused manually or stopped.
    pub fn auto_resume_from_takeover(&self) -> bool {
        if self.is_manual_pause() {
            return false;
        }
        if self.state() != RunState::Paused {
            return false;
        }
        self.state.store(RunState::Running as u8, Ordering::Relaxed);
        self.manual_pause.store(false, Ordering::Release);
        if let Ok(mut g) = self.state_changed_at.lock() {
            *g = None;
        }
        true
    }

    /// Returns the effective `RunState` synchronized with `abort_flag` so an explicit abort
    /// never silently desyncs from `AgentControl`.
    pub fn state_synced(&self, abort_flag: &crate::interrupt::AbortFlag) -> RunState {
        if abort_flag.is_aborted() {
            return RunState::Stopped;
        }
        self.state()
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

    /// `[W22-03]` Appends a compact entry to the bounded dual-modality `SessionStream` ring.
    /// Honors `zero_retention`: suppresses raw text retention when `zero_retention` is active.
    pub fn push_session_stream_with_zr(
        &self,
        modality: &str,
        text: &str,
        meta: Option<String>,
        zero_retention: bool,
    ) -> Option<SessionStreamEntry> {
        let trimmed = text.trim();
        if trimmed.is_empty() || zero_retention {
            return None;
        }
        let seq = self.session_stream_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let clamped: String = trimmed.chars().take(240).collect();
        let entry = SessionStreamEntry {
            seq,
            ts_ms,
            modality: modality.to_string(),
            text: clamped,
            meta,
        };
        let mut g = self.session_stream.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_SESSION_STREAM_ENTRIES {
            g.pop_front();
        }
        g.push_back(entry.clone());
        Some(entry)
    }

    pub fn push_session_stream(
        &self,
        modality: &str,
        text: &str,
        meta: Option<String>,
    ) -> Option<SessionStreamEntry> {
        self.push_session_stream_with_zr(
            modality,
            text,
            meta,
            crate::privacy::global().is_zero_retention(),
        )
    }

    /// `[W22-03]` Returns up to `limit` most recent `SessionStream` entries (chronological order).
    pub fn session_stream_snapshot(&self, limit: usize) -> Vec<SessionStreamEntry> {
        let g = self.session_stream.lock().unwrap_or_else(|e| e.into_inner());
        let cap = limit.clamp(1, MAX_SESSION_STREAM_ENTRIES);
        let skip = g.len().saturating_sub(cap);
        g.iter().skip(skip).cloned().collect()
    }

    /// `[W22-03]` Zeroizes and clears all entries in `SessionStream` (for zero-retention wipe).
    pub fn clear_session_stream(&self) -> usize {
        let mut g = self.session_stream.lock().unwrap_or_else(|e| e.into_inner());
        let n = g.len();
        for mut e in g.drain(..) {
            let mut tb = std::mem::take(&mut e.text).into_bytes();
            crate::vision_ring::zeroize_slice(&mut tb);
            if let Some(m) = e.meta.take() {
                let mut mb = m.into_bytes();
                crate::vision_ring::zeroize_slice(&mut mb);
            }
        }
        n
    }

    /// `[W22-03]` Updates the customizable native caption pill style (`preset`, optional `bg_hex`/`fg_hex`).
    pub fn set_caption_style(
        &self,
        preset: Option<&str>,
        bg_hex: Option<&str>,
        fg_hex: Option<&str>,
    ) -> CaptionStyle {
        let mut g = self.caption_style.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = preset.map(str::trim).filter(|s| !s.is_empty()) {
            *g = CaptionStyle::from_preset(p);
        }
        if let Some(bg) = bg_hex.and_then(CaptionStyle::sanitize_hex) {
            g.bg_hex = bg;
            if preset.is_none() {
                g.preset = "custom".into();
            }
        }
        if let Some(fg) = fg_hex.and_then(CaptionStyle::sanitize_hex) {
            g.fg_hex = fg;
            if preset.is_none() {
                g.preset = "custom".into();
            }
        }
        g.clone()
    }

    pub fn caption_style(&self) -> CaptionStyle {
        self.caption_style.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
        if tool != "UserSteer" {
            let _ = self.push_session_stream(
                "agent_action",
                &format!("{tool}: {}", rec.args_summary),
                Some(rec.status.clone()),
            );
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

    /// Queues a mid-action user steering directive (from overlay Keep-Focus bar, `/ui/control`,
    /// or on-screen annotation draw) to be surfaced on the next tool return / active `Batch` step.
    pub fn push_steer(
        &self,
        text: impl Into<String>,
        source: &str,
        rect: Option<[i32; 4]>,
    ) -> Option<SteerDirective> {
        let trimmed = text.into().trim().to_string();
        if trimmed.is_empty() && rect.is_none() {
            return None;
        }
        let id = self.steer_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let dir = SteerDirective {
            id,
            ts_ms,
            text: if trimmed.is_empty() {
                if let Some([x, y, w, h]) = rect {
                    format!("User highlighted screen region [{x}, {y}, {w}x{h}]")
                } else {
                    String::new()
                }
            } else {
                trimmed
            },
            source: source.to_string(),
            rect,
        };
        {
            let mut q = self.steer_queue.lock().unwrap();
            if q.len() >= 32 {
                q.pop_front();
            }
            q.push_back(dir.clone());
        }
        self.steer_gen_tx.send_modify(|g| *g = g.wrapping_add(1));
        let preview = match dir.rect {
            Some([x, y, w, h]) => format!("{} [rect={x},{y},{w}x{h}]", dir.text),
            None => dir.text.clone(),
        };
        let mod_name = if source.starts_with("voice") {
            "voice_final"
        } else {
            "typed_steer"
        };
        let _ = self.push_session_stream(mod_name, &dir.text, Some(source.to_string()));
        self.record("UserSteer", format!("source={source}"), "steer", 0, preview, false);
        Some(dir)
    }

    pub fn peek_steer(&self) -> Vec<SteerDirective> {
        self.steer_queue.lock().unwrap().iter().cloned().collect()
    }

    pub fn drain_steer(&self) -> Vec<SteerDirective> {
        let mut q = self.steer_queue.lock().unwrap();
        q.drain(..).collect()
    }

    pub fn pending_steer_count(&self) -> usize {
        self.steer_queue.lock().unwrap().len()
    }

    /// `[W18-01]` Returns the current monotonic steer generation counter. Capture this
    /// *before* calling `drain_steer()` or `pending_steer_count()` and pass it to
    /// `wait_for_steer_since()` for zero-loss steer preemption.
    pub fn current_steer_gen(&self) -> u64 {
        *self.steer_gen_tx.borrow()
    }

    /// `[W18-01]` Subscribes to the monotonic steer generation watch channel.
    pub fn steer_watcher(&self) -> tokio::sync::watch::Receiver<u64> {
        self.steer_gen_tx.subscribe()
    }

    /// `[W18-01]` Permit-safe steer waiter: returns immediately if a steer arrived since
    /// `seen_gen` (or if `steer_queue` is non-empty), eliminating the `Notify::notify_waiters()`
    /// lost-wakeup race in parallel/auto DAG loops and `wait_ms` sleeps.
    pub async fn wait_for_steer_since(&self, seen_gen: u64) {
        let mut rx = self.steer_gen_tx.subscribe();
        if *rx.borrow() != seen_gen || self.pending_steer_count() > 0 {
            return;
        }
        loop {
            if rx.changed().await.is_err() {
                return;
            }
            if *rx.borrow() != seen_gen || self.pending_steer_count() > 0 {
                return;
            }
        }
    }

    /// `[W16-01]` / `[W18-01]` Convenience wrapper awaiting the next steer generation.
    pub async fn steer_notified(&self) {
        let seen = self.current_steer_gen();
        self.wait_for_steer_since(seen).await;
    }

    /// Drains and securely zeroizes all pending steer directives strictly outside the lock.
    pub fn wipe_steer_queue_zeroize(&self) -> usize {
        let mut drained: Vec<SteerDirective> = {
            let mut q = self.steer_queue.lock().unwrap_or_else(|e| e.into_inner());
            q.drain(..).collect()
        };
        let count = drained.len();
        for d in &mut drained {
            let mut bytes = std::mem::take(&mut d.text).into_bytes();
            crate::vision_ring::zeroize_slice(&mut bytes);
        }
        count
    }

    /// Formats a list of drained steering directives into a compact prompt-visible note.
    pub fn format_steer_notes(dirs: &[SteerDirective]) -> Option<String> {
        if dirs.is_empty() {
            return None;
        }
        let mut out = String::from("[USER STEER]");
        for d in dirs {
            out.push('\n');
            if let Some([x, y, w, h]) = d.rect {
                out.push_str(&format!("- ({}) {} [rect: x={x}, y={y}, w={w}, h={h}]", d.source, d.text));
            } else {
                out.push_str(&format!("- ({}) {}", d.source, d.text));
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_steer_queue_push_peek_drain_and_format() {
        let ctrl = AgentControl::new("halftone");
        assert_eq!(ctrl.pending_steer_count(), 0);
        assert!(ctrl.push_steer("   ", "overlay", None).is_none());

        let d1 = ctrl
            .push_steer("Click the blue Submit button instead", "overlay", None)
            .expect("d1 queued");
        assert_eq!(d1.id, 1);
        let d2 = ctrl
            .push_steer("Focus here", "annotation", Some([120, 240, 300, 80]))
            .expect("d2 queued");
        assert_eq!(d2.id, 2);
        assert_eq!(ctrl.pending_steer_count(), 2);
        assert_eq!(ctrl.peek_steer().len(), 2);

        let drained = ctrl.drain_steer();
        assert_eq!(drained.len(), 2);
        assert_eq!(ctrl.pending_steer_count(), 0);

        let banner = AgentControl::format_steer_notes(&drained).expect("banner");
        assert!(banner.contains("[USER STEER]"));
        assert!(banner.contains("Click the blue Submit button instead"));
        assert!(banner.contains("x=120, y=240, w=300, h=80"));
    }

    #[test]
    fn test_manual_pause_preserved_against_takeover_auto_resume() {
        let ctrl = AgentControl::new("halftone");
        // Manual pause via /ui or overlay button
        ctrl.set_state(RunState::Paused);
        assert!(ctrl.is_manual_pause());
        // Takeover auto-resume must NOT override manual pause
        assert!(!ctrl.auto_resume_from_takeover());
        assert_eq!(ctrl.state(), RunState::Paused);
        // Even if a takeover event arrives while manually paused, manual pause stays sticky
        ctrl.set_takeover_paused();
        assert!(ctrl.is_manual_pause());
        assert!(!ctrl.auto_resume_from_takeover());

        // Explicit resume clears manual pause; a subsequent takeover pause CAN auto-resume
        ctrl.set_state(RunState::Running);
        assert!(!ctrl.is_manual_pause());
        ctrl.set_takeover_paused();
        assert!(!ctrl.is_manual_pause());
        assert_eq!(ctrl.state(), RunState::Paused);
        assert!(ctrl.auto_resume_from_takeover());
        assert_eq!(ctrl.state(), RunState::Running);
    }

    #[test]
    fn test_abort_flag_and_control_stop_state_stay_synced() {
        let ctrl = AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();
        flag.trigger_abort(crate::interrupt::AbortReason::Manual);
        ctrl.set_state(RunState::Stopped);
        assert_eq!(ctrl.state_synced(&flag), RunState::Stopped);

        // Even if control's state were cleared without resuming AbortFlag, state_synced reports Stopped
        ctrl.set_state(RunState::Running);
        assert_eq!(ctrl.state_synced(&flag), RunState::Stopped);

        // Resuming AbortFlag restores Running cleanly
        flag.resume();
        assert_eq!(ctrl.state_synced(&flag), RunState::Running);
    }
}


#[cfg(test)]
mod w17_mouse_speed_tests {
    use super::*;

    #[test]
    fn test_w17_mouse_speed_multiplier_monotonic_and_per_app_override() {
        let ctrl = AgentControl::new("pastel");
        assert!((ctrl.mouse_speed_multiplier() - 1.0).abs() < 1e-5);
        ctrl.set_mouse_speed_multiplier(0.1);
        assert!((ctrl.mouse_speed_multiplier() - 0.25).abs() < 1e-5);
        ctrl.set_mouse_speed_multiplier(9.0);
        assert!((ctrl.mouse_speed_multiplier() - 4.0).abs() < 1e-5);
        ctrl.set_mouse_speed_multiplier(1.0);

        ctrl.set_app_mouse_speed("Figma", 0.5);
        assert!((ctrl.mouse_speed_for_app(Some("figma")) - 0.5).abs() < 1e-5);
        assert!((ctrl.mouse_speed_for_app(Some("Safari")) - 1.0).abs() < 1e-5);

        let (d_slow, s_slow) = scale_mouse_move_timing(0.20, 0.25);
        let (d_norm, s_norm) = scale_mouse_move_timing(0.20, 1.0);
        let (d_fast, s_fast) = scale_mouse_move_timing(0.20, 2.0);
        let (d_warp, s_warp) = scale_mouse_move_timing(0.20, 4.0);
        assert!(d_slow > d_norm && d_norm > d_fast && d_fast > d_warp);
        assert!(s_slow > s_norm && s_norm > s_fast && s_fast > s_warp);
        assert_eq!(d_warp, 0.0);
        assert_eq!(s_warp, 1);
    }

    #[tokio::test]
    async fn test_w18_01_steer_watch_zero_loss_preemption() {
        let ctrl = AgentControl::new("halftone");
        // Capture generation BEFORE draining / checking queue
        let seen_gen = ctrl.current_steer_gen();
        assert!(ctrl.drain_steer().is_empty());
        // Simulate steer arriving in the race window BEFORE wait_for_steer_since() is polled
        ctrl.push_steer("switch to Slack", "voice", None);
        let t0 = std::time::Instant::now();
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            ctrl.wait_for_steer_since(seen_gen),
        )
        .await
        .expect("watch-based steer waiter must NEVER lose a wakeup pushed before await");
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(15),
            "must wake immediately, took {:?}",
            t0.elapsed()
        );
    }
}

#[cfg(test)]
mod w19_mouse_speed_tests {
    use super::*;

    #[test]
    fn test_w19_global_per_app_mouse_speed_and_pill_labels() {
        let ctrl = AgentControl::new("neon");
        ctrl.set_mouse_speed_multiplier(1.0);
        ctrl.set_app_mouse_speed("Figma", 0.5);
        assert!((global_mouse_speed_for_app(Some("figma")) - 0.5).abs() < 1e-5);
        assert!((global_mouse_speed_for_app(Some("Terminal")) - 1.0).abs() < 1e-5);
        assert_eq!(speed_pill_label_for_multiplier(0.5), "slow");
        assert_eq!(speed_pill_label_for_multiplier(1.0), "normal");
        assert_eq!(speed_pill_label_for_multiplier(2.0), "fast");
        assert_eq!(speed_pill_label_for_multiplier(4.0), "instant");
    }


    #[test]
    fn test_w21_steer_region_ttl_and_takeover_auto_resume_mode() {
        let ctrl = AgentControl::new("halftone");
        assert!(ctrl.active_steer_region().is_none());
        let reg = ctrl.set_steer_region([100, 200, 320, 180], Some("Click Save here".into()), 30_000);
        assert_eq!(reg.rect, [100, 200, 320, 180]);
        let hint = ctrl.steer_region_hint().unwrap();
        assert!(hint.contains("[Human Focus Region: 100,200,320,180 (Click Save here)]"));
        ctrl.clear_steer_region();
        assert!(ctrl.active_steer_region().is_none());

        assert_eq!(ctrl.takeover_auto_resume_ms(), 0);
        assert_eq!(ctrl.set_takeover_auto_resume_ms(2500), 2500);
        assert_eq!(ctrl.takeover_auto_resume_ms(), 2500);
        assert_eq!(ctrl.set_takeover_auto_resume_ms(0), 0);

        let delta = HumanTakeoverDelta {
            pre_seq: 10,
            post_seq: 14,
            dirty_tiles: 9,
            dirty_bbox: Some([10, 20, 300, 200]),
            prev_app: Some("Safari".into()),
            curr_app: Some("Code".into()),
            paused_ms: 2600,
        };
        let s = delta.format_compact();
        assert!(s.contains("dirty_tiles=9") && s.contains("bbox=10,20,300,200") && s.contains("app=Safari->Code"));
    }

    #[test]
    fn test_w22_03_session_stream_and_caption_style_presets() {
        let ctrl = AgentControl::new("mac");
        assert_eq!(ctrl.caption_style().preset, "default");
        let hc = ctrl.set_caption_style(Some("high_contrast"), None, None);
        assert_eq!(hc.bg_hex, "#000000");
        assert_eq!(hc.fg_hex, "#FFFF00");
        let custom = ctrl.set_caption_style(None, Some("#102030"), Some("#abcdef"));
        assert_eq!(custom.preset, "custom");
        assert_eq!(custom.bg_hex, "#102030");
        assert_eq!(custom.fg_hex, "#ABCDEF");

        assert!(ctrl.push_session_stream_with_zr("voice_final", "secret", None, true).is_none());
        assert!(ctrl.session_stream_snapshot(10).is_empty());

        ctrl.push_session_stream_with_zr("voice_partial", "scroll down", None, false);
        ctrl.push_session_stream_with_zr("typed_steer", "focus Safari", Some("ui".into()), false);
        let snap = ctrl.session_stream_snapshot(10);
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].modality, "voice_partial");
        assert_eq!(snap[1].modality, "typed_steer");
        assert_eq!(ctrl.clear_session_stream(), 2);
        assert!(ctrl.session_stream_snapshot(10).is_empty());
    }


    #[test]
    fn test_w23_adaptive_velocity_governor_and_portable_checkpoint() {
        // Elevated SafetyGate risk downshifts warp (4.0) -> glide (1.0)
        assert!((adaptive_velocity_multiplier(4.0, true, 0) - 1.0).abs() < 1e-5);
        // Active page reflow (>= 24 dirty tiles) downshifts warp (4.0) -> 2.0
        assert!((adaptive_velocity_multiplier(4.0, false, 30) - 2.0).abs() < 1e-5);
        // Calm page preserves warp (4.0)
        assert!((adaptive_velocity_multiplier(4.0, false, 4) - 4.0).abs() < 1e-5);
        // Slow mode (0.5) stays slow even when SafetyGate elevated
        assert!((adaptive_velocity_multiplier(0.5, true, 50) - 0.5).abs() < 1e-5);

        let ctrl = AgentControl::new("halftone");
        let cp = PortableCheckpoint {
            id: "cp-cross-os".into(),
            source_os: "macos".into(),
            source_computer: "Mac-mini".into(),
            completed_step_index: 2,
            total_steps: 5,
            target_refs: vec!["btn:Submit".into()],
            steer_region: None,
            takeover_delta: None,
            notes: Some("handoff to windows".into()),
            guardrails_snapshot: Vec::new(),
            clipboard_text: None,
            created_at_ms: 123456,
            ram_only: true,
        };
        ctrl.save_portable_checkpoint(cp.clone());
        let got = ctrl.get_portable_checkpoint("cp-cross-os").unwrap();
        assert_eq!(got.completed_step_index, 2);
        assert_eq!(ctrl.list_portable_checkpoints().len(), 1);
        ctrl.clear_portable_checkpoints();
        assert!(ctrl.list_portable_checkpoints().is_empty());
    }

}

#[cfg(test)]
mod w27_speed_profile_tests {
    use super::*;

    #[test]
    fn test_w27_adaptive_speed_profiles_teach_balanced_turbo() {
        assert_eq!(SpeedProfile::parse("teach"), SpeedProfile::Teach);
        assert_eq!(SpeedProfile::parse("turbo"), SpeedProfile::Turbo);
        assert_eq!(SpeedProfile::parse("balanced"), SpeedProfile::Balanced);

        // Teach caps at 0.65x
        assert!((resolve_profile_velocity_multiplier(SpeedProfile::Teach, 2.0, false, 0, false) - 0.65).abs() < 1e-5);
        // Balanced downshifts on elevated risk or teach mode
        assert!((resolve_profile_velocity_multiplier(SpeedProfile::Balanced, 3.0, true, 0, false) - 1.0).abs() < 1e-5);
        assert!((resolve_profile_velocity_multiplier(SpeedProfile::Balanced, 3.0, false, 0, true) - 1.0).abs() < 1e-5);
        // Turbo snaps to 4.0x (0ms) when safe, downshifts to <= 1.0x when elevated
        assert!((resolve_profile_velocity_multiplier(SpeedProfile::Turbo, 1.0, false, 0, false) - 4.0).abs() < 1e-5);
        assert_eq!(effective_velocity_ms_for_multiplier(4.0), 0);
        assert!((resolve_profile_velocity_multiplier(SpeedProfile::Turbo, 2.0, true, 0, false) - 1.0).abs() < 1e-5);
    }
}

#[cfg(test)]
mod w29_control_tests {
    use super::*;

    #[test]
    fn test_w29_02_speed_profile_gen_prevents_stale_restore_and_narrate_toggle() {
        let ctrl = AgentControl::new("aurora");
        assert_eq!(ctrl.speed_profile(), SpeedProfile::Balanced);
        ctrl.set_speed_profile(SpeedProfile::Turbo);
        let gen1 = ctrl.speed_profile_gen();

        // Simulate external /ui/control update changing profile to Teach mid-batch
        ctrl.set_speed_profile(SpeedProfile::Teach);
        assert!(!ctrl.restore_speed_profile_if_gen(gen1, SpeedProfile::Balanced));
        assert_eq!(ctrl.speed_profile(), SpeedProfile::Teach);

        // When no external change intervened, restore succeeds
        let gen2 = ctrl.speed_profile_gen();
        assert!(ctrl.restore_speed_profile_if_gen(gen2, SpeedProfile::Balanced));
        assert_eq!(ctrl.speed_profile(), SpeedProfile::Balanced);

        // Live narration toggle
        assert!(!ctrl.batch_narrate());
        assert!(ctrl.set_batch_narrate(true));
        assert!(ctrl.batch_narrate());
    }
}
