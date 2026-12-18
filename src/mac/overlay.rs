//! Native macOS visual activity overlay host ("Skydive-class interactive overlay").
//!
//! Architecture:
//! - AppKit (`NSApplication` / `NSPanel` / CoreAnimation) must run on thread 0 of its own process.
//!   Because `mac-mcp-rs` runs Tokio on thread 0, this module spawns a tiny native Swift/AppKit
//!   micro-helper (`mac-mcp-overlay`) on demand inside a background supervisor thread and feeds it
//!   NDJSON events over a non-blocking pipe.
//! - `OverlayHandle::notify*` uses a bounded `SyncSender::try_send` so tool calls pay <1us and never
//!   block or stall even if the helper is compiling, restarting, or running in a headless session.
//! - All overlay panels use `.nonactivatingPanel`, `canBecomeKey = false`, `ignoresMouseEvents = true`,
//!   and `sharingType = .none` (macOS equivalent of `WDA_EXCLUDEFROMCAPTURE`): they never steal focus,
//!   never intercept clicks, and never appear in screenshots or OCR.
//! - Renders at 60fps via `CALayer` animations:
//!   1. Target highlight circles/rings (concentric pulsing reticle around `(x, y)`).
//!   2. Floating annotation callouts anchored cleanly near `(x, y)` (screen-clamped).
//!   3. Non-focus-stealing live status badge (`"ACTIVE"`, `"User Takeover"`, `"Stopped (Esc×2)"`, etc.).
//! - API-compatible with Windows `crate::overlay` (`ActionKind`, `OverlayEvent`, `OverlayHandle`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::control::{AgentControl, RunState};
use crate::overlay_draw::Theme;

/// Maximum queued overlay events before oldest/excess events are dropped (fire-and-forget).
const CHANNEL_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Click,
    Type,
    Scroll,
    Shortcut,
    Window,
    Scan,
    Success,
    Error,
}

impl ActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionKind::Click => "click",
            ActionKind::Type => "type",
            ActionKind::Scroll => "scroll",
            ActionKind::Shortcut => "shortcut",
            ActionKind::Window => "window",
            ActionKind::Scan => "scan",
            ActionKind::Success => "success",
            ActionKind::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct OverlayEvent {
    pub kind: ActionKind,
    pub target_hwnd: Option<isize>,
    pub point: Option<(i32, i32)>,
    pub caption: String,
    pub step: String,
    pub next_step: Option<String>,
    pub highlight_rect: Option<(i32, i32, i32, i32)>,
    pub theme_override: Option<String>,
}

impl OverlayEvent {
    pub fn simple(
        kind: ActionKind,
        target_hwnd: Option<isize>,
        point: Option<(i32, i32)>,
        caption: String,
        step: String,
    ) -> Self {
        Self {
            kind,
            target_hwnd,
            point,
            caption,
            step,
            next_step: None,
            highlight_rect: None,
            theme_override: None,
        }
    }
}

/// Extended interactive overlay payload for target highlight rings, floating annotation callouts,
/// and live status badges.
#[derive(Clone, Debug)]
pub struct RichOverlayEvent {
    pub base: OverlayEvent,
    pub ring_radius: Option<f32>,
    pub callout: Option<String>,
    pub status_badge: Option<String>,
}

/// Persistent or TTL on-screen annotation rendered on `fxPanel` via `CAShapeLayer` + `CATextLayer`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct AnnotationSpec {
    /// `"circle"` | `"rect"` | `"arrow"` | `"text"` | `"clear"`
    pub shape: String,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub w: f64,
    #[serde(default)]
    pub h: f64,
    #[serde(default)]
    pub x2: f64,
    #[serde(default)]
    pub y2: f64,
    #[serde(default)]
    pub radius: f64,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    /// Auto-fade TTL in ms (`None` or `Some(0)` = persistent until `"clear"`).
    #[serde(default)]
    pub ttl_ms: Option<u64>,
    /// `[W21-02]` Optional tag for scoped replacement/clearing (e.g. `"safety_gate"`, `"human_focus"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// `[W21-02]` When `shape == "clear"`, clears only layers matching `clear_tag` if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_tag: Option<String>,
    /// `[W26-01]` When `true`, purges existing layers with the same `tag` before adding this shape
    /// (single-slot callers like `safety_gate`). Multi-shape `Batch(action="annotate")` sets `false`.
    #[serde(default)]
    pub replace_tag: bool,
    /// `[W28-03]` Optional translucent spotlight dim backdrop with cutout around the annotated target.
    #[serde(default)]
    pub dim_background: bool,
    /// `[W28-03]` Optional live window-origin tracking (`CGWindowList` delta shift at <1ms/tick).
    #[serde(default)]
    pub anchor_track: bool,
    /// `[W28-03]` CGWindowID / HWND to track when `anchor_track == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_window_id: Option<u32>,
    /// `[W28-03]` Initial logical window origin `[x, y]` at annotation creation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_origin: Option<[i32; 2]>,
}

/// `[W39-02]` Specification for agent/context-aware floating pill repositioning.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PillPositionSpec {
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub avoid_rect: Option<[f64; 4]>,
    #[serde(default)]
    pub force: bool,
}

enum Msg {
    Event(RichOverlayEvent),
    Annotation(AnnotationSpec),
    MovePill(PillPositionSpec),
    Teach(Option<crate::overlay_draw::TeachStep>),
    SafetyGate(Option<crate::safety_gate::SafetyGateOverlayInfo>),
    HudCard(Option<crate::overlay_draw::HudCardSpec>),
    Mic(bool),
    VoiceConfig(crate::voice::VoiceGateConfig),
    SpeedSync(String),
    CaptionStyle(crate::control::CaptionStyle),
    Shutdown,
}

static OVERLAY_APP_STATE: OnceLock<Mutex<Option<Weak<crate::AppState>>>> = OnceLock::new();
static LATEST_TEACH_SLOT: OnceLock<Mutex<Option<Option<crate::overlay_draw::TeachStep>>>> =
    OnceLock::new();

/// Registers the live `AppState` so `overlay.sock` voice & teach commands execute against real
/// AX labels, `OverlayHandle`, and `AgentControl` (`[W12-01]`).
pub fn register_app_state(st: Weak<crate::AppState>) {
    let lock = OVERLAY_APP_STATE.get_or_init(|| Mutex::new(None));
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(st);
}

pub(crate) fn current_app_state() -> Option<Arc<crate::AppState>> {
    let lock = OVERLAY_APP_STATE.get()?;
    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|w| w.upgrade())
}

static LATEST_SAFETY_GATE_SLOT: OnceLock<Mutex<Option<Option<crate::safety_gate::SafetyGateOverlayInfo>>>> = OnceLock::new();

fn stash_latest_safety_gate(info: Option<crate::safety_gate::SafetyGateOverlayInfo>) {
    let lock = LATEST_SAFETY_GATE_SLOT.get_or_init(|| Mutex::new(None));
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(info);
}

fn take_latest_safety_gate() -> Option<Option<crate::safety_gate::SafetyGateOverlayInfo>> {
    let lock = LATEST_SAFETY_GATE_SLOT.get_or_init(|| Mutex::new(None));
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.take()
}

fn stash_latest_teach(step: Option<crate::overlay_draw::TeachStep>) {
    let lock = LATEST_TEACH_SLOT.get_or_init(|| Mutex::new(None));
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(step);
}

fn take_latest_teach() -> Option<Option<crate::overlay_draw::TeachStep>> {
    let lock = LATEST_TEACH_SLOT.get()?;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.take()
}

fn has_pending_teach() -> bool {
    LATEST_TEACH_SLOT
        .get()
        .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()).is_some())
        .unwrap_or(false)
}

fn has_pending_safety_gate() -> bool {
    LATEST_SAFETY_GATE_SLOT
        .get()
        .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()).is_some())
        .unwrap_or(false)
}

static LATEST_HUD_CARD_SLOT: OnceLock<Mutex<Option<Option<crate::overlay_draw::HudCardSpec>>>> = OnceLock::new();

fn stash_latest_hud_card(card: Option<crate::overlay_draw::HudCardSpec>) {
    let lock = LATEST_HUD_CARD_SLOT.get_or_init(|| Mutex::new(None));
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(card);
}

fn take_latest_hud_card() -> Option<Option<crate::overlay_draw::HudCardSpec>> {
    let lock = LATEST_HUD_CARD_SLOT.get()?;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.take()
}

fn has_pending_hud_card() -> bool {
    LATEST_HUD_CARD_SLOT
        .get()
        .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()).is_some())
        .unwrap_or(false)
}

/// `[W18-02]` Coalescing slot for cursor speed sync so `Msg::SpeedSync` never drops on channel saturation.
static LATEST_SPEED_SYNC_SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn stash_latest_speed_sync(mode: String) {
    let lock = LATEST_SPEED_SYNC_SLOT.get_or_init(|| Mutex::new(None));
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(mode);
}

fn take_latest_speed_sync() -> Option<String> {
    let lock = LATEST_SPEED_SYNC_SLOT.get()?;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.take()
}

#[derive(Clone)]
pub struct OverlayHandle {
    tx: Option<SyncSender<Msg>>,
}

impl OverlayHandle {
    pub fn disabled() -> OverlayHandle {
        OverlayHandle { tx: None }
    }

    pub fn is_enabled(&self) -> bool {
        self.tx.is_some()
    }

    pub fn start(enabled: bool, ui_scale: f32, control: Arc<AgentControl>) -> OverlayHandle {
        if !enabled || env_overlay_disabled() {
            return OverlayHandle::disabled();
        }
        let scale = ui_scale.clamp(0.5, 1.5);
        let (tx, rx) = mpsc::sync_channel::<Msg>(CHANNEL_CAPACITY);
        let spawn_res = std::thread::Builder::new()
            .name("gemini-mac-overlay".into())
            .spawn(move || run_supervisor(rx, scale, control));
        if spawn_res.is_err() {
            return OverlayHandle::disabled();
        }
        OverlayHandle { tx: Some(tx) }
    }

    /// Fire-and-forget notification; strictly non-blocking (<1us).
    pub fn notify(&self, ev: OverlayEvent) {
        let ring_radius = ev.point.map(|_| 24.0);
        let callout = if ev.point.is_some() && !ev.caption.is_empty() {
            Some(ev.caption.clone())
        } else {
            None
        };
        self.notify_rich(RichOverlayEvent {
            base: ev,
            ring_radius,
            callout,
            status_badge: None,
        });
    }

    /// Fire-and-forget rich notification with target highlight ring, floating callout, and badge.
    pub fn notify_rich(&self, ev: RichOverlayEvent) {
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::Event(ev)) {
                Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// Convenience helper: highlight a screen target `(x, y)` with a pulsing ring + floating callout.
    pub fn notify_target_callout(
        &self,
        kind: ActionKind,
        point: (i32, i32),
        caption: String,
        step: String,
        callout: String,
        ring_radius: f32,
        status_badge: Option<String>,
    ) {
        self.notify_rich(RichOverlayEvent {
            base: OverlayEvent::simple(kind, None, Some(point), caption, step),
            ring_radius: Some(ring_radius.clamp(12.0, 96.0)),
            callout: Some(callout),
            status_badge,
        });
    }

    /// Convenience helper: update the non-focus-stealing live status badge (e.g. `"User Takeover"`,
    /// `"Stopped (Esc×2)"`, or `"Batch 2/5"`).
    pub fn notify_status_badge(
        &self,
        kind: ActionKind,
        caption: String,
        step: String,
        badge: String,
    ) {
        self.notify_rich(RichOverlayEvent {
            base: OverlayEvent::simple(kind, None, None, caption, step),
            ring_radius: None,
            callout: None,
            status_badge: Some(badge),
        });
    }

    /// Dispatch a persistent or TTL `CAShapeLayer`/`CATextLayer` annotation (`circle`, `rect`,
    /// `arrow`, `text`, `clear`) to the macOS overlay `fxPanel`.
    pub fn notify_annotation(&self, ann: AnnotationSpec) {
        if crate::pilot::guides::desktop() {crate::pilot::guides::hint(serde_json::json!(ann));return;}
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::Annotation(ann)) {
                Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// Dispatch a non-focus-stealing Visual Teaching Mode step (`Some(step)`) or clear (`None`)
    /// to the macOS overlay helper (`fxPanel` `teachLayer` + pill `teachBtn`).
    /// Uses a coalescing slot when the channel is momentarily full so Teach updates are never dropped.
    pub fn notify_teach(&self, step: Option<crate::overlay_draw::TeachStep>) {
        if crate::pilot::guides::desktop() {
            let mark=match &step{
                Some(s) if s.anchor_state!="lost"=>serde_json::json!({"shape":"rect","x":s.x,"y":s.y,"w":s.w,"h":s.h,
                    "text":s.label,"title":format!("Step {} of {}",s.step_num,s.total_steps),
                    "tag":"pilot.teach","replace_tag":true,"anchor_track":s.anchor_window_id.is_some(),
                    "anchor_window_id":s.anchor_window_id,"anchor_origin":s.anchor_win_origin,"ttl_ms":0}),
                _=>serde_json::json!({"shape":"clear","clear_tag":"pilot.teach"})
            };
            crate::pilot::guides::hint(mark);return;
        }
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::Teach(step.clone())) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    stash_latest_teach(step);
                }
                Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// Push updated local RMS VAD / voice gate settings to the Swift `VoiceDaemon`.
    pub fn notify_voice_config(&self, cfg: crate::voice::VoiceGateConfig) {
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::VoiceConfig(cfg)) {
                Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// `[W16-01]` / `[W18-02]` Syncs cursor speed mode (`warp`/`fast`/`glide`/`slow`) live to the Swift pill `speedBtn`.
    /// Uses a coalescing slot when the channel is saturated so SpeedSync updates are never dropped.
    pub fn notify_speed_sync(&self, mode: &str) {
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::SpeedSync(mode.to_string())) {
                Ok(()) => {}
                Err(TrySendError::Full(Msg::SpeedSync(dropped))) => {
                    stash_latest_speed_sync(dropped);
                }
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// `[W22-03]` Pushes customizable caption pill style (`preset`, `bg_hex`, `fg_hex`) to the Swift overlay.
    pub fn notify_caption_style(&self, style: &crate::control::CaptionStyle) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::CaptionStyle(style.clone()));
        }
    }

    /// `[W39-02]` Smoothly repositions the native floating pill (respecting user-drag cooldown unless `force: true`).
    pub fn notify_move_pill(&self, spec: PillPositionSpec) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::MovePill(spec));
        }
    }

    /// Dispatch a non-focus-stealing amber SafetyGate countdown pill (`Some(info)`) or clear (`None`).
    /// Uses a coalescing slot when the channel is momentarily full so SafetyGate updates are never dropped.
    pub fn notify_safety_gate(&self, info: Option<crate::safety_gate::SafetyGateOverlayInfo>) {
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::SafetyGate(info.clone())) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    stash_latest_safety_gate(info);
                }
                Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// Display or dismiss a frosted-glass click-through floating HUD response card (`[W15-03]` + `[W17-02]` coalescing slot).
    pub fn notify_hud_card(&self, card: Option<crate::overlay_draw::HudCardSpec>) {
        if crate::pilot::guides::desktop() {crate::pilot::guides::hint(crate::pilot::guides::bubble(card.as_ref()));return;}
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::HudCard(card)) {
                Ok(()) => {}
                Err(TrySendError::Full(Msg::HudCard(dropped))) => {
                    stash_latest_hud_card(dropped);
                }
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// Toggle the native macOS on-device streaming microphone daemon (`AVAudioEngine` + `SFSpeechRecognizer`).
    pub fn notify_mic(&self, active: bool) {
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::Mic(active)) {
                Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// Request a clean shutdown of the background overlay helper (non-blocking).
    pub fn shutdown(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::Shutdown);
        }
    }
}

/// Returns true if `MAC_MCP_OVERLAY` explicitly disables the overlay (`0`, `false`, `off`, `no`).
pub fn env_overlay_disabled() -> bool {
    match std::env::var("MAC_MCP_OVERLAY") {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
        Err(_) => false,
    }
}

/// Returns true when the current macOS process is attached to an interactive Aqua GUI session
/// (including `launchd` `gui/<uid>` LaunchAgents with `ProcessType = Interactive`).
pub fn has_gui_session() -> bool {
    if env_overlay_disabled() {
        return false;
    }
    let out = Command::new("/bin/launchctl")
        .arg("managername")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let mgr = String::from_utf8_lossy(&o.stdout);
            mgr.trim().eq_ignore_ascii_case("Aqua")
        }
        _ => false,
    }
}

/// Deterministic short SHA-256 hash of the embedded Swift helper source.
pub fn helper_source_hash() -> String {
    let mut h = Sha256::new();
    h.update(OVERLAY_SWIFT.as_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Directory where the compiled native AppKit micro-helper is cached.
pub fn helper_cache_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MAC_MCP_OVERLAY_CACHE_DIR") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let cfg_cache = crate::config::config_dir().join("cache");
    if std::fs::create_dir_all(&cfg_cache).is_ok() {
        return cfg_cache;
    }
    std::env::temp_dir().join("mac-mcp-overlay-cache")
}

/// Locate or lazily compile the native macOS Swift/AppKit overlay helper binary.
/// Atomic rename guarantees concurrent processes never execute a half-written binary.
pub fn ensure_helper_binary() -> Result<PathBuf, String> {
    if let Ok(explicit) = std::env::var("MAC_MCP_OVERLAY_HELPER") {
        let p = PathBuf::from(explicit.trim());
        if is_executable(&p) {
            return Ok(p);
        }
    }
    // The app ships the helper beside its engine, so nothing compiles on first use.
    if let Some(shipped) = std::env::current_exe().ok().map(|p| p.with_file_name("PilotMarks")) {
        if is_executable(&shipped) {
            return Ok(shipped);
        }
    }
    let cache_dir = helper_cache_dir();
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("failed to create overlay cache dir: {e}"))?;
    let hash = helper_source_hash();
    let bin_path = cache_dir.join(format!("mac-mcp-overlay-{hash}"));
    if is_executable(&bin_path) {
        return Ok(bin_path);
    }

    static COMPILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    let seq = COMPILE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_swift = cache_dir.join(format!("mac-mcp-overlay-{hash}-{pid}-{seq}.swift"));
    let tmp_bin = cache_dir.join(format!("mac-mcp-overlay-{hash}-{pid}-{seq}.tmp"));

    std::fs::write(&tmp_swift, OVERLAY_SWIFT)
        .map_err(|e| format!("failed to write overlay Swift source: {e}"))?;

    let status = Command::new("/usr/bin/swiftc")
        .args([
            "-O",
            "-suppress-warnings",
            "-framework",
            "AppKit",
            "-framework",
            "QuartzCore",
            "-framework",
            "AVFoundation",
            "-framework",
            "Speech",
            "-o",
        ])
        .arg(&tmp_bin)
        .arg(&tmp_swift)
        .stdin(Stdio::null())
        .output();

    let _ = std::fs::remove_file(&tmp_swift);

    let out = match status {
        Ok(o) => o,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_bin);
            return Err(format!("swiftc failed to start: {e}"));
        }
    };

    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_bin);
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "swiftc failed ({}): {}",
            out.status,
            stderr.chars().take(400).collect::<String>()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755));
    }

    if let Err(e) = std::fs::rename(&tmp_bin, &bin_path) {
        let _ = std::fs::remove_file(&tmp_bin);
        if is_executable(&bin_path) {
            return Ok(bin_path);
        }
        return Err(format!("failed to install compiled overlay helper: {e}"));
    }

    Ok(bin_path)
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Serialize a `RichOverlayEvent` into a single-line NDJSON payload for the macOS helper.
pub fn serialize_rich_event_json(
    rev: &RichOverlayEvent,
    default_theme: &str,
    scale: f32,
    run_state: RunState,
    sparkline: &[f32; 24],
) -> String {
    let ev = &rev.base;
    let theme_name = ev
        .theme_override
        .as_deref()
        .map(|t| Theme::parse(t).name())
        .unwrap_or_else(|| Theme::parse(default_theme).name());
    let state_str = match run_state {
        RunState::Running => "running",
        RunState::Paused => "paused",
        RunState::Stopped => "stopped",
    };
    let default_badge = match run_state {
        RunState::Running => "ACTIVE",
        RunState::Paused => "User Takeover",
        RunState::Stopped => "Stopped (Esc×2)",
    };
    let badge = rev
        .status_badge
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_badge);
    let eq = &sparkline[16..24];
    let mut obj = serde_json::json!({
        "kind": ev.kind.as_str(),
        "caption": ev.caption,
        "step": ev.step,
        "theme": theme_name,
        "scale": scale,
        "state": state_str,
        "badge": badge,
        "cursor_mode": crate::mac::input::current_glide_mode().as_str(),
        "cursor_glide_ms": crate::mac::input::current_glide_base_ms(),
        "eq": eq,
    });
    if let Some((x, y)) = ev.point {
        obj["x"] = serde_json::json!(x);
        obj["y"] = serde_json::json!(y);
    }
    if let Some(r) = rev.ring_radius {
        obj["ring_radius"] = serde_json::json!(r);
    }
    if let Some(callout) = rev.callout.as_deref().filter(|s| !s.trim().is_empty()) {
        obj["callout"] = serde_json::json!(callout);
    }
    if let Some(next) = &ev.next_step {
        obj["next_step"] = serde_json::json!(next);
    }
    if let Some((rx, ry, rw, rh)) = ev.highlight_rect {
        obj["rect"] = serde_json::json!([rx, ry, rw, rh]);
    }
    obj.to_string()
}

/// Serialize an `OverlayEvent` into a single-line NDJSON payload for the macOS helper.
pub fn serialize_event_json(
    ev: &OverlayEvent,
    default_theme: &str,
    scale: f32,
    run_state: RunState,
    sparkline: &[f32; 24],
) -> String {
    let rev = RichOverlayEvent {
        base: ev.clone(),
        ring_radius: ev.point.map(|_| 24.0),
        callout: if ev.point.is_some() && !ev.caption.is_empty() {
            Some(ev.caption.clone())
        } else {
            None
        },
        status_badge: None,
    };
    serialize_rich_event_json(&rev, default_theme, scale, run_state, sparkline)
}

/// Path to the owner-only (`0600`) bidirectional overlay IPC Unix domain socket.
pub fn overlay_socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("MAC_MCP_OVERLAY_SOCK") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let dir = crate::config::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir.join("overlay.sock")
}

/// Processes a single JSON command line sent from the Swift overlay helper over `overlay.sock`
/// (or stdout fallback) and mutates `AgentControl` / `AbortFlag` / `CursorGlideMode` immediately.
pub fn handle_overlay_command(
    control: &AgentControl,
    abort_flag: &crate::interrupt::AbortFlag,
    line: &str,
) -> Option<String> {
    let st = current_app_state();
    handle_overlay_command_with_state(control, abort_flag, line, st.as_deref())
}

static PILL_HOTKEY: OnceLock<Mutex<String>> = OnceLock::new();

/// `[W38-03]` Configures the global macOS native pill summon hotkey (`"ctrl+space"`, `"alt+space"`, or `"ctrl+shift+space"`).
pub fn set_pill_hotkey(raw: &str) {
    let norm = match raw.trim().to_ascii_lowercase().as_str() {
        "alt+space" => "alt+space",
        "ctrl+shift+space" => "ctrl+shift+space",
        _ => "ctrl+space",
    };
    let mu = PILL_HOTKEY.get_or_init(|| Mutex::new("ctrl+space".to_string()));
    if let Ok(mut g) = mu.lock() {
        *g = norm.to_string();
    }
}

pub fn current_pill_hotkey() -> String {
    PILL_HOTKEY
        .get_or_init(|| Mutex::new("ctrl+space".to_string()))
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "ctrl+space".to_string())
}

/// Full-context overlay command dispatcher wired with `AppState` (`[W12-01]` / `[W12-02]`).
pub fn handle_overlay_command_with_state(
    control: &AgentControl,
    abort_flag: &crate::interrupt::AbortFlag,
    line: &str,
    st: Option<&crate::AppState>,
) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let cmd = v.get("cmd").and_then(|c| c.as_str())?;
    match cmd {
        "pause" => {
            control.set_state(RunState::Paused);
            Some("pause".into())
        }
        "resume" => {
            abort_flag.resume();
            control.set_state(RunState::Running);
            Some("resume".into())
        }
        "toggle_pause" => {
            let next = control.toggle_pause();
            if next == RunState::Running {
                abort_flag.resume();
            }
            Some("toggle_pause".into())
        }
        "stop" => {
            abort_flag.trigger_abort(crate::interrupt::AbortReason::Manual);
            control.set_state(RunState::Stopped);
            Some("stop".into())
        }
        "pill_summoned" => {
            control.push_session_stream("pill", "Native pill summoned via hotkey", None);
            Some("pill_summoned".into())
        }
        "pill_dismissed" => {
            control.push_session_stream("pill", "Native pill dismissed by user", None);
            Some("pill_dismissed".into())
        }
        "steer" => {
            let text = v.get("text").and_then(|t| t.as_str()).unwrap_or("");
            control.push_steer(text, "overlay", None)?;
            Some("steer".into())
        }
        "draw_rect" => {
            let arr = v.get("rect").and_then(|r| r.as_array())?;
            if arr.len() != 4 {
                return None;
            }
            let rect = [
                arr[0].as_i64()? as i32,
                arr[1].as_i64()? as i32,
                arr[2].as_i64()? as i32,
                arr[3].as_i64()? as i32,
            ];
            let text = v.get("text").and_then(|t| t.as_str()).unwrap_or("");
            control.push_steer(text, "annotation", Some(rect))?;
            // `[W39-02]` Also render the requested annotation visibly on the live overlay layer.
            if let Some(app_st) = st {
                let rw = if rect[2] > rect[0] { (rect[2] - rect[0]).max(40) } else { rect[2].max(40) };
                let rh = if rect[3] > rect[1] { (rect[3] - rect[1]).max(32) } else { rect[3].max(32) };
                app_st.overlay.notify_annotation(AnnotationSpec {
                    shape: "rect".into(),
                    x: rect[0] as f64,
                    y: rect[1] as f64,
                    w: rw as f64,
                    h: rh as f64,
                    x2: 0.0,
                    y2: 0.0,
                    radius: 0.0,
                    text: if text.is_empty() { None } else { Some(text.to_string()) },
                    color: v.get("color").and_then(|c| c.as_str()).map(String::from).or_else(|| Some("#22D3EE".into())),
                    ttl_ms: v.get("ttl_ms").and_then(|t| t.as_u64()).or(Some(8_000)),
                    tag: Some("draw_rect".into()),
                    clear_tag: None,
                    replace_tag: true,
                    dim_background: false,
                    anchor_track: false,
                    anchor_window_id: None,
                    anchor_origin: None,
                });
            }
            Some("draw_rect".into())
        }
        "move_pill" | "pill_position" => {
            let spec: PillPositionSpec = serde_json::from_value(v.clone()).unwrap_or_default();
            if let Some(app_st) = st {
                app_st.overlay.notify_move_pill(spec);
            }
            Some("move_pill".into())
        }
        "speed" => {
            if let Some(mode) = v.get("cursor_mode").and_then(|m| m.as_str()) {
                crate::mac::input::set_cursor_mode(mode);
            }
            if let Some(ms) = v.get("cursor_glide_ms").and_then(|m| m.as_u64()) {
                crate::mac::input::set_cursor_glide_ms(ms);
            }
            Some("speed".into())
        }
        "voice_partial" | "voice_final" => {
            let text = v.get("text").and_then(|t| t.as_str()).unwrap_or("");
            let dry_run = v.get("dry_run").and_then(|b| b.as_bool()).unwrap_or(false);
            let confidence = v.get("confidence").and_then(|c| c.as_f64()).map(|c| c as f32);
            let snr = v.get("snr").and_then(|c| c.as_f64()).map(|c| c as f32);
            let kind = crate::voice::VoiceEventKind::parse(cmd);
            let out = if dry_run {
                let dry_ctrl = crate::control::AgentControl::new("halftone");
                let dry_flag = crate::interrupt::AbortFlag::new();
                let dry_bridge = crate::voice::VoiceBridge::new();
                dry_bridge.set_gate_config(crate::voice::global_voice().gate_config());
                dry_bridge.process_utterance_with_metrics(
                    kind,
                    text,
                    &dry_ctrl,
                    &dry_flag,
                    true,
                    st,
                    confidence,
                    snr,
                    None,
                )
            } else {
                crate::voice::global_voice().process_utterance_with_metrics(
                    kind,
                    text,
                    control,
                    abort_flag,
                    false,
                    st,
                    confidence,
                    snr,
                    None,
                )
            };
            if !dry_run
                && !text.trim().is_empty()
                && out.action != "ambient_chatter_gated"
                && out.action != "ignored"
                && crate::privacy::global().check_frontmost_sensitive().is_none()
            {
                let _ = control.push_session_stream(cmd, text, None);
            }
            if !dry_run {
                if let Some(app_st) = st {
                    match out.action {
                    "abort" => app_st.overlay.notify_status_badge(
                        ActionKind::Error,
                        "Voice Abort".to_string(),
                        format!("Tier-0 verbal kill ({}us)", out.latency_us),
                        "Stopped (Voice)".to_string(),
                    ),
                    "pause" => app_st.overlay.notify_status_badge(
                        ActionKind::Window,
                        "Voice Pause".to_string(),
                        "Paused by voice command".to_string(),
                        "Paused".to_string(),
                    ),
                    "resume" => app_st.overlay.notify_status_badge(
                        ActionKind::Success,
                        "Voice Resume".to_string(),
                        "Resumed by voice command".to_string(),
                        "ACTIVE".to_string(),
                    ),
                    _ => {}
                    }
                }
            }
            Some(format!("voice:{}", out.action))
        }
        "speaking_duck" => {
            let ms = v.get("ms").and_then(|m| m.as_u64()).unwrap_or(600).clamp(300, 5000);
            crate::voice::global_voice().voice_speaking_duck(ms);
            Some(format!("speaking_duck:{ms}"))
        }
        "mic_state" => {
            let active = v.get("active").and_then(|b| b.as_bool()).unwrap_or(false);
            let status = v
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or(if active { "listening" } else { "off" });
            crate::voice::global_voice().set_mic_active(active);
            crate::voice::global_voice().set_mic_status(status);
            Some(format!("mic_state:{active}:{status}"))
        }
        "mic_toggle" => {
            let active = crate::voice::global_voice().toggle_mic();
            Some(format!("mic:{active}"))
        }
        "mic_start" => {
            crate::voice::global_voice().set_mic_active(true);
            Some("mic:true".into())
        }
        "mic_stop" => {
            crate::voice::global_voice().set_mic_active(false);
            Some("mic:false".into())
        }
        "ptt_state" => {
            let held = v.get("held").and_then(|b| b.as_bool()).unwrap_or(false);
            crate::voice::global_voice().set_ptt_held(held);
            if let Some(app_st) = st {
                app_st
                    .overlay
                    .notify_voice_config(crate::voice::global_voice().gate_config());
            }
            Some(format!("ptt_state:{held}"))
        }
        "privacy" => {
            let zr = if let Some(b) = v.get("zero_retention").and_then(|x| x.as_bool()) {
                crate::privacy::global().set_zero_retention(b)
            } else {
                crate::privacy::global().toggle_zero_retention()
            };
            if zr {
                let _ = control.clear_session_stream();
                let _ = control.clear_portable_checkpoints();
                let _ = crate::agent::purge_portable_checkpoints_disk(&crate::config::config_dir());
            }
            Some(format!("privacy:{zr}"))
        }
        "wipe_memory" => {
            let _ = crate::privacy::global().wipe_all_memory(control);
            Some("wipe_memory".into())
        }
        "teach_toggle" => {
            let enabled = crate::overlay_draw::global_teach().toggle();
            let tstatus = crate::overlay_draw::global_teach().status();
            if let Some(app_st) = st {
                app_st.overlay.notify_teach(if enabled {
                    tstatus.current_step.clone()
                } else {
                    None
                });
            }
            Some(format!("teach:{enabled}"))
        }
        "teach_next" => {
            let tstatus = crate::overlay_draw::global_teach().next_step();
            if let Some(app_st) = st {
                app_st.overlay.notify_teach(tstatus.current_step.clone());
            }
            Some(format!("teach_next:{}", tstatus.active))
        }
        "teach_prev" => {
            let tstatus = crate::overlay_draw::global_teach().prev_step();
            if let Some(app_st) = st {
                app_st.overlay.notify_teach(tstatus.current_step.clone());
            }
            Some(format!("teach_prev:{}", tstatus.current_index))
        }
        "teach_clear" => {
            let _ = crate::overlay_draw::global_teach().clear();
            if let Some(app_st) = st {
                app_st.overlay.notify_teach(None);
            }
            Some("teach_clear".into())
        }
        "teach_execute" => {
            let dry_run = v.get("dry_run").and_then(|b| b.as_bool()).unwrap_or(false);
            match crate::voice_intent::execute_teach_step_now(dry_run, st) {
                Ok((_, tstatus)) => Some(format!("teach_execute:ok:{}", tstatus.active)),
                Err(e) => Some(format!("teach_execute:err:{e}")),
            }
        }
        "safety_approve" => {
            let id = v.get("id").and_then(|x| x.as_u64());
            let ok = crate::safety_gate::global_gate().approve(id);
            Some(format!("safety_approve:{ok}"))
        }
        "safety_cancel" => {
            let id = v.get("id").and_then(|x| x.as_u64());
            let ok = crate::safety_gate::global_gate().cancel(id);
            Some(format!("safety_cancel:{ok}"))
        }
        _ => None,
    }
}

/// Serializes an `AnnotationSpec` into a single-line NDJSON command for the Swift overlay helper.
pub fn serialize_annotation_json(ann: &AnnotationSpec) -> String {
    serde_json::json!({
        "kind": "annotate",
        "annotation": ann,
    })
    .to_string()
}

/// Serializes an active Visual Teaching Mode step (or `None` to clear) into a single-line NDJSON
/// payload for the Swift overlay helper.
pub(crate) fn serialize_hud_card_json(card: Option<&crate::overlay_draw::HudCardSpec>) -> String {
    match card {
        Some(c) => {
            let mut obj = serde_json::json!({
                "kind": "hud_card",
                "active": true,
                "title": c.title,
                "body": c.body,
                "ttl_ms": c.ttl_ms,
            });
            if let Some((x, y)) = c.anchor {
                obj["anchor"] = serde_json::json!([x, y]);
            }
            if let Some(ref acc) = c.accent {
                obj["accent"] = serde_json::json!(acc);
            }
            if let Some(ref bg) = c.bg_color {
                obj["bg_color"] = serde_json::json!(bg);
            }
            if let Some(ref fg) = c.text_color {
                obj["text_color"] = serde_json::json!(fg);
            }
            obj.to_string()
        }
        None => serde_json::json!({"kind": "hud_card", "active": false}).to_string(),
    }
}

fn serialize_safety_gate_json(info: Option<&crate::safety_gate::SafetyGateOverlayInfo>) -> String {
    match info {
        Some(g) => serde_json::json!({
            "kind": "safety_gate",
            "active": true,
            "id": g.id,
            "action_kind": g.action_kind,
            "label": g.label,
            "reason": g.reason,
            "timeout_ms": g.timeout_ms,
            "remaining_ms": g.remaining_ms,
            "mode": g.mode,
        })
        .to_string(),
        None => serde_json::json!({
            "kind": "safety_gate",
            "active": false,
        })
        .to_string(),
    }
}

pub fn serialize_teach_json(step: Option<&crate::overlay_draw::TeachStep>) -> String {
    match step {
        Some(st) => serde_json::json!({
            "kind": "teach",
            "active": true,
            "x": st.x,
            "y": st.y,
            "w": st.w,
            "h": st.h,
            "label": st.label,
            "step_num": st.step_num,
            "total_steps": st.total_steps.max(1),
            "target_ref": st.target_ref,
            "coach_hint": st.coach_hint,
        })
        .to_string(),
        None => serde_json::json!({
            "kind": "teach",
            "active": false,
        })
        .to_string(),
    }
}

/// The app's own helper draws marks only, whichever engine starts it (an
/// outside agent's too). The app already has a pill and a pointer, and a second
/// set drawn over them looks broken.
fn marks_only(helper: &Path, desktop: bool) -> bool {
    desktop || helper.file_name().is_some_and(|name| name == "PilotMarks")
}

struct HelperProc {
    child: Child,
    stdin: ChildStdin,
}

impl HelperProc {
    fn spawn(bin: &Path, sock_path: Option<&Path>, control: Arc<AgentControl>) -> Result<Self, String> {
        let mut cmd = Command::new(bin);
        cmd.env("MAC_MCP_PILL_HOTKEY", current_pill_hotkey());
        if let Some(sp) = sock_path {
            cmd.arg("--sock").arg(sp);
        }
        if marks_only(bin, std::env::var_os("PILOT_DESKTOP").is_some()) {
            cmd.arg("--marks-only");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn overlay helper: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "overlay helper stdin unavailable".to_string())?;

        if let Some(stdout) = child.stdout.take() {
            let _ = std::thread::Builder::new()
                .name("gemini-mac-overlay-out".into())
                .spawn(move || {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        let _ = handle_overlay_command(&control, crate::interrupt::global(), &line);
                    }
                });
        }

        Ok(Self { child, stdin })
    }

    fn send_line(&mut self, line: &str) -> bool {
        if writeln!(self.stdin, "{line}").is_err() {
            return false;
        }
        self.stdin.flush().is_ok()
    }

    fn stop(mut self) {
        let _ = writeln!(self.stdin, "{{\"kind\":\"quit\"}}");
        let _ = self.stdin.flush();
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn bind_overlay_socket(sock_path: &Path, control: Arc<AgentControl>) -> Option<PathBuf> {
    if let Some(parent) = sock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(sock_path);
    let listener = match UnixListener::bind(sock_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mac-overlay: failed to bind {}: {e}", sock_path.display());
            return None;
        }
    };
    let _ = std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o600));
    let _ = std::thread::Builder::new()
        .name("gemini-mac-overlay-sock".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let ctrl_c = control.clone();
                let _ = std::thread::Builder::new()
                    .name("gemini-mac-overlay-client".into())
                    .spawn(move || {
                        let (work_tx, work_rx) = mpsc::sync_channel::<String>(32);
                        let ctrl_w = ctrl_c.clone();
                        let _ = std::thread::Builder::new()
                            .name("gemini-mac-overlay-voice-worker".into())
                            .spawn(move || {
                                while let Ok(l) = work_rx.recv() {
                                    let _ = handle_overlay_command(&ctrl_w, crate::interrupt::global(), &l);
                                }
                            });
                        let reader = BufReader::new(stream);
                        for line in reader.lines().map_while(Result::ok) {
                            let is_voice_cmd = line.contains("\"voice_partial\"")
                                || line.contains("\"voice_final\"");
                            if is_voice_cmd {
                                // [W14-01] Inline lock-free Tier-0 verbal preemption (< 10 us)
                                // directly on the reader thread BEFORE worker offload so shouting
                                // "STOP!" / "cancel" never deadlocks behind SafetyGate::check_blocking().
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                                    let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
                                    let text = v.get("text").and_then(|t| t.as_str()).unwrap_or("");
                                    let dry_run = v.get("dry_run").and_then(|b| b.as_bool()).unwrap_or(false);
                                    if matches!(cmd, "voice_partial" | "voice_final") {
                                        let kind = crate::voice::VoiceEventKind::parse(cmd);
                                        if let Some(out) = crate::voice::global_voice().try_handle_tier0_fast_with_dry_run(
                                            kind,
                                            text,
                                            &ctrl_c,
                                            crate::interrupt::global(),
                                            dry_run,
                                        ) {
                                            if let Some(app_st) = current_app_state() {
                                                match out.action {
                                                    "abort" => app_st.overlay.notify_status_badge(
                                                        ActionKind::Error,
                                                        "Voice Abort".to_string(),
                                                        format!("Tier-0 verbal kill ({}us)", out.latency_us),
                                                        "Stopped (Voice)".to_string(),
                                                    ),
                                                    "pause" => app_st.overlay.notify_status_badge(
                                                        ActionKind::Window,
                                                        "Voice Pause".to_string(),
                                                        "Paused by voice command".to_string(),
                                                        "Paused".to_string(),
                                                    ),
                                                    "resume" => app_st.overlay.notify_status_badge(
                                                        ActionKind::Success,
                                                        "Voice Resume".to_string(),
                                                        "Resumed by voice command".to_string(),
                                                        "ACTIVE".to_string(),
                                                    ),
                                                    _ => {}
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                }
                                let _ = work_tx.try_send(line);
                            } else if line.contains("\"teach_execute\"") {
                                let _ = work_tx.try_send(line);
                            } else {
                                let _ = handle_overlay_command(&ctrl_c, crate::interrupt::global(), &line);
                            }
                        }
                    });
            }
        });
    Some(sock_path.to_path_buf())
}

fn run_supervisor(rx: mpsc::Receiver<Msg>, ui_scale: f32, control: Arc<AgentControl>) {
    if !has_gui_session() {
        eprintln!("mac-overlay: no Aqua GUI session detected; overlay inactive");
        while let Ok(msg) = rx.recv() {
            if matches!(msg, Msg::Shutdown) {
                break;
            }
        }
        return;
    }

    let bin = match ensure_helper_binary() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mac-overlay: disabled ({e})");
            while let Ok(msg) = rx.recv() {
                if matches!(msg, Msg::Shutdown) {
                    break;
                }
            }
            return;
        }
    };

    let sock_path = bind_overlay_socket(&overlay_socket_path(), control.clone());

    let mut proc: Option<HelperProc> = None;
    let mut last_spawn_fail: Option<Instant> = None;

    loop {
        let msg = if has_pending_teach() || has_pending_safety_gate() || has_pending_hud_card() {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(m) => Some(m),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            }
        };

        let line = match msg {
            Some(Msg::Shutdown) => break,
            Some(Msg::Event(rev)) => {
                let theme = control.theme();
                let state = control.state();
                let spark = control.sparkline_buckets();
                Some(serialize_rich_event_json(&rev, &theme, ui_scale, state, &spark))
            }
            Some(Msg::Annotation(ann)) => Some(serialize_annotation_json(&ann)),
            Some(Msg::MovePill(spec)) => Some(
                serde_json::json!({
                    "kind": "move_pill",
                    "x": spec.x,
                    "y": spec.y,
                    "anchor": spec.anchor,
                    "avoid_rect": spec.avoid_rect,
                    "force": spec.force,
                })
                .to_string(),
            ),
            Some(Msg::Teach(step)) => Some(serialize_teach_json(step.as_ref())),
            Some(Msg::SafetyGate(info)) => Some(serialize_safety_gate_json(info.as_ref())),
            Some(Msg::HudCard(card)) => Some(serialize_hud_card_json(card.as_ref())),
            Some(Msg::Mic(active)) => {
                Some(serde_json::json!({"kind": "mic", "active": active}).to_string())
            }
            Some(Msg::VoiceConfig(cfg)) => Some(
                serde_json::json!({
                    "kind": "voice_config",
                    "mode": cfg.mode.as_str(),
                    "vad_rms_threshold": cfg.vad_rms_threshold,
                    "silence_hangover_ms": cfg.silence_hangover_ms,
                    "ptt_held": cfg.ptt_held,
                })
                .to_string(),
            ),
            Some(Msg::SpeedSync(mode)) => Some(
                serde_json::json!({
                    "kind": "speed_sync",
                    "cursor_mode": mode,
                })
                .to_string(),
            ),
            Some(Msg::CaptionStyle(style)) => Some(
                serde_json::json!({
                    "kind": "caption_style",
                    "preset": style.preset,
                    "bg_hex": style.bg_hex,
                    "fg_hex": style.fg_hex,
                })
                .to_string(),
            ),
            None => None,
        };

        if proc.is_none() {
            let backoff_ok = last_spawn_fail
                .map(|t| t.elapsed() >= Duration::from_secs(5))
                .unwrap_or(true);
            if !backoff_ok {
                continue;
            }
            match HelperProc::spawn(&bin, sock_path.as_deref(), control.clone()) {
                Ok(mut h) => {
                    let vcfg = crate::voice::global_voice().gate_config();
                    let vline = serde_json::json!({
                        "kind": "voice_config",
                        "mode": vcfg.mode.as_str(),
                        "vad_rms_threshold": vcfg.vad_rms_threshold,
                        "silence_hangover_ms": vcfg.silence_hangover_ms,
                        "ptt_held": vcfg.ptt_held,
                    })
                    .to_string();
                    let _ = h.send_line(&vline);
                    // `[W26-02]` Replay active CaptionStyle on overlay spawn/respawn so custom presets/colors persist.
                    let cs = control.caption_style();
                    let cs_line = serde_json::json!({
                        "kind": "caption_style",
                        "preset": cs.preset,
                        "bg_hex": cs.bg_hex,
                        "fg_hex": cs.fg_hex,
                    })
                    .to_string();
                    let _ = h.send_line(&cs_line);
                    if let Some(active_step) = crate::overlay_draw::global_teach().current_step() {
                        let _ = h.send_line(&serialize_teach_json(Some(&active_step)));
                    }
                    proc = Some(h);
                    last_spawn_fail = None;
                }
                Err(e) => {
                    eprintln!("mac-overlay: spawn error: {e}");
                    last_spawn_fail = Some(Instant::now());
                    continue;
                }
            }
        }

        if let Some(h) = proc.as_mut() {
            let mut ok = match line.as_deref() {
                Some(l) => h.send_line(l),
                None => true,
            };
            if ok {
                if let Some(coalesced) = take_latest_teach() {
                    ok = h.send_line(&serialize_teach_json(coalesced.as_ref()));
                }
            }
            if ok {
                if let Some(coalesced_sg) = take_latest_safety_gate() {
                    ok = h.send_line(&serialize_safety_gate_json(coalesced_sg.as_ref()));
                }
            }
            if ok {
                if let Some(coalesced_hud) = take_latest_hud_card() {
                    ok = h.send_line(&serialize_hud_card_json(coalesced_hud.as_ref()));
                }
            }
            if ok {
                if let Some(coalesced_speed) = take_latest_speed_sync() {
                    let line = serde_json::json!({"cmd": "speed_sync", "mode": coalesced_speed}).to_string();
                    ok = h.send_line(&line);
                }
            }
            if !ok {
                if let Some(dead) = proc.take() {
                    dead.stop();
                }
                last_spawn_fail = Some(Instant::now());
            }
        }
    }

    if let Some(h) = proc.take() {
        h.stop();
    }
    if let Some(sp) = sock_path {
        let _ = std::fs::remove_file(sp);
    }
}

/// Self-contained native macOS AppKit + CoreAnimation visual overlay helper.
/// Renders at 60fps via `CALayer` animations:
/// 1. Borderless click-through screen-edge glow + scan sweep + target highlight box.
/// 2. Live target highlight circle/reticle (concentric pulsing rings around `(x, y)`).
/// 3. Floating frosted-glass annotation callout anchored near `(x, y)` (auto-clamped on screen).
/// 4. Top-center frosted dark status pill with animated cat-paw badge, live equalizer, and a
///    dedicated non-focus-stealing live status badge (`"ACTIVE"`, `"User Takeover"`,
///    `"Stopped (Esc×2)"`, `"Stopped (Ctrl+Space)"`).
/// Never steals focus (`NSApp.setActivationPolicy(.accessory)`, `.nonactivatingPanel`,
/// `canBecomeKey = false`), never intercepts mouse events (`ignoresMouseEvents = true`), and is
/// invisible to screenshots/OCR (`sharingType = .none`).
pub const OVERLAY_SWIFT: &str = r#"import AppKit
import QuartzCore
import Foundation
import AVFoundation
import Speech

/// Native macOS on-device streaming microphone ASR daemon (`AVAudioEngine` + `SFSpeechRecognizer`).
/// Strictly default OFF at startup: requests TCC permissions only when explicitly toggled ON.
/// Enforces `requiresOnDeviceRecognition = true` and `shouldReportPartialResults = true`
/// (zero cloud upload, zero disk audio writes, RAM-only PCM buffers zeroized on stop).
/// Auto-restarts cleanly every 55s before Apple's 60-second `SFSpeechRecognitionTask` limit.
final class VoiceDaemon {
    private let stateLock = NSLock()
    private let audioEngine = AVAudioEngine()
    private var speechRecognizer: SFSpeechRecognizer?
    private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
    private var recognitionTask: SFSpeechRecognitionTask?
    private var restartTimer: Timer?
    private var isRunning: Bool = false
    private var tapInstalled: Bool = false
    private var taskGen: UInt64 = 0
    // [W12-03] / [W14-01] Local RMS VAD gate + real PTT audio gate + 250ms pre-roll ring (< 0.5% idle CPU)
    private var vadEnabled: Bool = true
    private var pttMode: Bool = false
    private var pttHeld: Bool = false
    private var audioAppendedSinceReset: Bool = false
    // [W18-02] Tracks whether endAudio() closed the current recognitionRequest (prevents 55s silent PTT deafness)
    private var requestEnded: Bool = false
    private var pttWatchdogWork: DispatchWorkItem?
    // [W18-03] / [W20-02] / [W20-03] Per-segment confidence floor, PTT restart guard, and adaptive EMA ambient noise floor
    private var minSegmentConfidence: Double = 0.25
    private var restartPending: Bool = false
    private var vadRmsThreshold: Float = 0.015
    private var noiseFloorRms: Float = 0.012
    private let noiseFloorAlpha: Float = 0.05
    private var silenceHangoverSec: TimeInterval = 1.8
    private var lastSpeechTs: TimeInterval = 0
    private var vadActiveSpeech: Bool = false
    private var lastSpeechSnr: Float = 0.0
    private var preRollRing: [AVAudioPCMBuffer] = []
    private var preRollMaxBuffers: Int = 12

    var onTranscript: ((Bool, String, Double, Double) -> Void)?
    var onStateChange: ((Bool, String) -> Void)?

    func configureVad(threshold: Float, hangoverMs: Double, enabled: Bool, pttMode: Bool = false, pttHeld: Bool = false) {
        stateLock.lock()
        let modeChanged = (self.vadEnabled != enabled) || (self.pttMode != pttMode)
        vadRmsThreshold = max(0.001, min(0.5, threshold))
        silenceHangoverSec = max(0.25, min(15.0, hangoverMs / 1000.0))
        vadEnabled = enabled
        self.pttMode = pttMode
        self.pttHeld = pttHeld
        var toZeroize: [AVAudioPCMBuffer] = []
        if !enabled || modeChanged {
            toZeroize = preRollRing
            preRollRing.removeAll(keepingCapacity: true)
            vadActiveSpeech = false
        }
        stateLock.unlock()
        for b in toZeroize { VoiceDaemon.zeroizePcmBuffer(b) }
    }

    func setPttHeld(_ held: Bool) {
        stateLock.lock()
        let wasHeld = pttHeld
        let isPtt = pttMode
        pttHeld = held
        var reqToFlush: SFSpeechAudioBufferRecognitionRequest? = nil
        var needImmediateRestart = false
        var flushGen: UInt64 = taskGen
        if held {
            if requestEnded && isRunning && !restartPending {
                restartPending = true
                needImmediateRestart = true
            }
        } else {
            vadActiveSpeech = false
            lastSpeechSnr = 0.0
            if wasHeld && isPtt && audioAppendedSinceReset {
                reqToFlush = recognitionRequest
                requestEnded = true
                flushGen = taskGen
            }
        }
        let toZeroize: [AVAudioPCMBuffer] = held ? [] : preRollRing
        if !held {
            preRollRing.removeAll(keepingCapacity: true)
        }
        stateLock.unlock()
        for b in toZeroize { VoiceDaemon.zeroizePcmBuffer(b) }
        if needImmediateRestart {
            DispatchQueue.main.async { [weak self] in
                self?.startRecognitionTask()
            }
            return
        }
        if let req = reqToFlush {
            // [W16-01] Flush SFSpeechRecognizer immediately on PTT release so isFinal arrives within ~150-300ms
            req.endAudio()
            // [W18-02] / [W22-01] 1.6s generation-guarded watchdog with !restartPending guard
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                self.pttWatchdogWork?.cancel()
                let work = DispatchWorkItem { [weak self] in
                    guard let self = self, self.isActiveGeneration(flushGen) else { return }
                    self.stateLock.lock()
                    let ended = self.requestEnded
                    self.stateLock.unlock()
                    if ended && self.claimRestart(forGen: flushGen) {
                        self.startRecognitionTask()
                    }
                }
                self.pttWatchdogWork = work
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.6, execute: work)
            }
        }
    }

    private static func computeRms(_ buffer: AVAudioPCMBuffer) -> Float {
        let frames = Int(buffer.frameLength)
        let channels = Int(buffer.format.channelCount)
        guard frames > 0, channels > 0 else { return 0.0 }
        let interleaved = buffer.format.isInterleaved
        var maxRms: Float = 0.0
        if let chData = buffer.floatChannelData {
            if interleaved {
                let ptr = chData[0]
                for c in 0..<channels {
                    var sumSq: Float = 0.0
                    var idx = c
                    for _ in 0..<frames {
                        let v = ptr[idx]
                        sumSq += v * v
                        idx += channels
                    }
                    let rms = sqrt(sumSq / Float(frames))
                    if rms > maxRms { maxRms = rms }
                }
            } else {
                for c in 0..<channels {
                    let ptr = chData[c]
                    var sumSq: Float = 0.0
                    for i in 0..<frames {
                        let v = ptr[i]
                        sumSq += v * v
                    }
                    let rms = sqrt(sumSq / Float(frames))
                    if rms > maxRms { maxRms = rms }
                }
            }
            return maxRms
        }
        if let chData16 = buffer.int16ChannelData {
            let inv: Float = 1.0 / 32768.0
            if interleaved {
                let ptr = chData16[0]
                for c in 0..<channels {
                    var sumSq: Float = 0.0
                    var idx = c
                    for _ in 0..<frames {
                        let v = Float(ptr[idx]) * inv
                        sumSq += v * v
                        idx += channels
                    }
                    let rms = sqrt(sumSq / Float(frames))
                    if rms > maxRms { maxRms = rms }
                }
            } else {
                for c in 0..<channels {
                    let ptr = chData16[c]
                    var sumSq: Float = 0.0
                    for i in 0..<frames {
                        let v = Float(ptr[i]) * inv
                        sumSq += v * v
                    }
                    let rms = sqrt(sumSq / Float(frames))
                    if rms > maxRms { maxRms = rms }
                }
            }
            return maxRms
        }
        if let chData32 = buffer.int32ChannelData {
            let inv: Float = 1.0 / 2147483648.0
            if interleaved {
                let ptr = chData32[0]
                for c in 0..<channels {
                    var sumSq: Float = 0.0
                    var idx = c
                    for _ in 0..<frames {
                        let v = Float(ptr[idx]) * inv
                        sumSq += v * v
                        idx += channels
                    }
                    let rms = sqrt(sumSq / Float(frames))
                    if rms > maxRms { maxRms = rms }
                }
            } else {
                for c in 0..<channels {
                    let ptr = chData32[c]
                    var sumSq: Float = 0.0
                    for i in 0..<frames {
                        let v = Float(ptr[i]) * inv
                        sumSq += v * v
                    }
                    let rms = sqrt(sumSq / Float(frames))
                    if rms > maxRms { maxRms = rms }
                }
            }
            return maxRms
        }
        return 0.0
    }

    private func snapshotState() -> (running: Bool, req: SFSpeechAudioBufferRecognitionRequest?, gen: UInt64) {
        stateLock.lock()
        let snap = (isRunning, recognitionRequest, taskGen)
        stateLock.unlock()
        return snap
    }

    private func currentGeneration() -> UInt64 {
        stateLock.lock()
        let g = taskGen
        stateLock.unlock()
        return g
    }

    private func isActiveGeneration(_ gen: UInt64) -> Bool {
        stateLock.lock()
        let ok = isRunning && (taskGen == gen)
        stateLock.unlock()
        return ok
    }

    private static func copyPcmBuffer(_ src: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        let frames = src.frameLength
        guard frames > 0, let dst = AVAudioPCMBuffer(pcmFormat: src.format, frameCapacity: frames) else {
            return nil
        }
        dst.frameLength = frames
        let channels = Int(src.format.channelCount)
        let n = Int(frames)
        let interleaved = src.format.isInterleaved
        if let sFloat = src.floatChannelData, let dFloat = dst.floatChannelData {
            if interleaved {
                let bytes = n * channels * MemoryLayout<Float>.size
                memcpy(dFloat[0], sFloat[0], bytes)
            } else {
                let bytes = n * MemoryLayout<Float>.size
                for c in 0..<channels {
                    memcpy(dFloat[c], sFloat[c], bytes)
                }
            }
            return dst
        }
        if let sInt16 = src.int16ChannelData, let dInt16 = dst.int16ChannelData {
            if interleaved {
                let bytes = n * channels * MemoryLayout<Int16>.size
                memcpy(dInt16[0], sInt16[0], bytes)
            } else {
                let bytes = n * MemoryLayout<Int16>.size
                for c in 0..<channels {
                    memcpy(dInt16[c], sInt16[c], bytes)
                }
            }
            return dst
        }
        if let sInt32 = src.int32ChannelData, let dInt32 = dst.int32ChannelData {
            if interleaved {
                let bytes = n * channels * MemoryLayout<Int32>.size
                memcpy(dInt32[0], sInt32[0], bytes)
            } else {
                let bytes = n * MemoryLayout<Int32>.size
                for c in 0..<channels {
                    memcpy(dInt32[c], sInt32[c], bytes)
                }
            }
            return dst
        }
        return nil
    }

    private static func zeroizePcmBuffer(_ buffer: AVAudioPCMBuffer) {
        let frames = Int(buffer.frameLength)
        let channels = Int(buffer.format.channelCount)
        guard frames > 0, channels > 0 else { return }
        let interleaved = buffer.format.isInterleaved
        if let chData = buffer.floatChannelData {
            if interleaved {
                let bytes = frames * channels * MemoryLayout<Float>.size
                _ = memset_s(chData[0], bytes, 0, bytes)
            } else {
                let bytes = frames * MemoryLayout<Float>.size
                for c in 0..<channels {
                    _ = memset_s(chData[c], bytes, 0, bytes)
                }
            }
        }
        if let chData16 = buffer.int16ChannelData {
            if interleaved {
                let bytes = frames * channels * MemoryLayout<Int16>.size
                _ = memset_s(chData16[0], bytes, 0, bytes)
            } else {
                let bytes = frames * MemoryLayout<Int16>.size
                for c in 0..<channels {
                    _ = memset_s(chData16[c], bytes, 0, bytes)
                }
            }
        }
        if let chData32 = buffer.int32ChannelData {
            if interleaved {
                let bytes = frames * channels * MemoryLayout<Int32>.size
                _ = memset_s(chData32[0], bytes, 0, bytes)
            } else {
                let bytes = frames * MemoryLayout<Int32>.size
                for c in 0..<channels {
                    _ = memset_s(chData32[c], bytes, 0, bytes)
                }
            }
        }
    }

    func start() {
        stateLock.lock()
        let alreadyRunning = isRunning
        stateLock.unlock()
        if alreadyRunning { return }
        // Request Speech & Microphone permissions strictly on explicit user toggle
        SFSpeechRecognizer.requestAuthorization { [weak self] authStatus in
            DispatchQueue.main.async {
                guard let self = self else { return }
                guard authStatus == .authorized else {
                    self.stateLock.lock()
                    self.isRunning = false
                    self.stateLock.unlock()
                    self.onStateChange?(false, "speech_permission_denied")
                    return
                }
                AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
                    DispatchQueue.main.async {
                        guard let self = self else { return }
                        guard granted else {
                            self.stateLock.lock()
                            self.isRunning = false
                            self.stateLock.unlock()
                            self.onStateChange?(false, "mic_permission_denied")
                            return
                        }
                        self.beginCaptureSession()
                    }
                }
            }
        }
    }

    private func beginCaptureSession() {
        let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "en-US")) ?? SFSpeechRecognizer()
        guard let rec = recognizer, rec.isAvailable else {
            stateLock.lock()
            isRunning = false
            stateLock.unlock()
            onStateChange?(false, "recognizer_unavailable")
            return
        }
        guard rec.supportsOnDeviceRecognition else {
            stateLock.lock()
            isRunning = false
            stateLock.unlock()
            onStateChange?(false, "on_device_unavailable")
            return
        }
        self.speechRecognizer = rec
        stateLock.lock()
        self.isRunning = true
        stateLock.unlock()
        self.onStateChange?(true, "listening")
        startRecognitionTask()
    }

    private func startRecognitionTask() {
        stateLock.lock()
        let running = isRunning
        if !running {
            restartPending = false
        }
        stateLock.unlock()
        guard running, let recognizer = speechRecognizer else { return }
        teardownTaskOnly()

        let request = SFSpeechAudioBufferRecognitionRequest()
        request.requiresOnDeviceRecognition = true
        request.shouldReportPartialResults = true
        if #available(macOS 13.0, *) {
            request.addsPunctuation = false
        }

        self.pttWatchdogWork?.cancel()
        self.pttWatchdogWork = nil
        stateLock.lock()
        self.requestEnded = false
        self.restartPending = false
        self.taskGen &+= 1
        let gen = self.taskGen
        self.recognitionRequest = request
        stateLock.unlock()

        let inputNode = audioEngine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        if format.channelCount == 0 || format.sampleRate <= 0 {
            stopWithStatus("no_mic_input")
            return
        }

        let bufSec = Double(1024) / max(8000.0, format.sampleRate)
        let ringCap = max(4, min(24, Int(ceil(0.25 / bufSec))))
        stateLock.lock()
        preRollMaxBuffers = ringCap
        let oldPreRoll = preRollRing
        preRollRing.removeAll(keepingCapacity: true)
        vadActiveSpeech = false
        audioAppendedSinceReset = false
        lastSpeechTs = 0
        stateLock.unlock()
        for oldBuf in oldPreRoll { VoiceDaemon.zeroizePcmBuffer(oldBuf) }

        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self = self else { return }
            let rms = VoiceDaemon.computeRms(buffer)
            let nowTs = ProcessInfo.processInfo.systemUptime
            let ownedCopy = VoiceDaemon.copyPcmBuffer(buffer)
            VoiceDaemon.zeroizePcmBuffer(buffer)

            var reqToFeed: SFSpeechAudioBufferRecognitionRequest? = nil
            var buffersToAppend: [AVAudioPCMBuffer] = []
            var buffersToZeroize: [AVAudioPCMBuffer] = []

            // [W22-01] Single short stateLock critical section on CoreAudio tap thread; all zeroization runs off-lock.
            self.stateLock.lock()
            let active = self.isRunning && self.taskGen == gen
            let req = self.recognitionRequest
            let reqBlocked = self.requestEnded || self.restartPending
            let pttDrop = self.pttMode && !self.pttHeld
            if !active || req == nil || reqBlocked || pttDrop {
                self.stateLock.unlock()
                if let c = ownedCopy { VoiceDaemon.zeroizePcmBuffer(c) }
                return
            }
            guard let copy = ownedCopy else {
                self.stateLock.unlock()
                return
            }
            if !self.vadEnabled || (self.pttMode && self.pttHeld) {
                self.audioAppendedSinceReset = true
                self.lastSpeechSnr = rms / max(0.008, self.noiseFloorRms)
                reqToFeed = req
                buffersToAppend.append(copy)
            } else {
                let thresh = self.vadRmsThreshold
                let effectiveThreshold = max(thresh, min(0.15, self.noiseFloorRms * 2.2))
                if rms >= effectiveThreshold {
                    let wasSilent = !self.vadActiveSpeech
                    self.vadActiveSpeech = true
                    self.audioAppendedSinceReset = true
                    self.lastSpeechTs = nowTs
                    self.lastSpeechSnr = rms / max(0.008, self.noiseFloorRms)
                    reqToFeed = req
                    if wasSilent && !self.preRollRing.isEmpty {
                        buffersToAppend = self.preRollRing
                        self.preRollRing.removeAll(keepingCapacity: true)
                    }
                    buffersToAppend.append(copy)
                } else if self.vadActiveSpeech && (nowTs - self.lastSpeechTs) <= self.silenceHangoverSec {
                    self.audioAppendedSinceReset = true
                    self.lastSpeechSnr = max(self.lastSpeechSnr, rms / max(0.008, self.noiseFloorRms))
                    reqToFeed = req
                    buffersToAppend.append(copy)
                } else {
                    self.vadActiveSpeech = false
                    self.lastSpeechSnr = 0.0
                    let nextFloor = self.noiseFloorRms * (1.0 - self.noiseFloorAlpha) + rms * self.noiseFloorAlpha
                    self.noiseFloorRms = max(0.008, min(0.06, nextFloor))
                    self.preRollRing.append(copy)
                    while self.preRollRing.count > self.preRollMaxBuffers {
                        buffersToZeroize.append(self.preRollRing.removeFirst())
                    }
                }
            }
            self.stateLock.unlock()

            for evicted in buffersToZeroize {
                VoiceDaemon.zeroizePcmBuffer(evicted)
            }
            if let r = reqToFeed {
                for buf in buffersToAppend {
                    r.append(buf)
                }
            }
        }
        tapInstalled = true

        audioEngine.prepare()
        do {
            try audioEngine.start()
        } catch {
            stopWithStatus("audio_engine_error")
            return
        }

        recognitionTask = recognizer.recognitionTask(with: request) { [weak self] result, error in
            guard let self = self else { return }
            // Ignore stale callbacks from cancelled/superseded generations (prevents 250ms restart storm).
            guard self.isActiveGeneration(gen) else { return }
            if let res = result {
                // [W18-03] / [W20-02] Smart per-segment confidence trimming: preserve proper-noun targets
                // of parameterized commands (e.g. "click Figma"), trimming trailing < minSegmentConfidence
                // segments ONLY when they are filler/non-alphanumeric noise or follow a > 1.0s post-speech gap.
                let allSegs = res.bestTranscription.segments
                var keptSegs = allSegs
                let paramPrefixes: Set<String> = ["click", "tap", "press", "open", "switch", "focus", "teach", "type", "search", "find", "run", "go", "scroll", "zoom"]
                let fillerNoise: Set<String> = ["uh", "um", "hm", "hmm", "ah", "eh", "mm", "er"]
                let leadWord = allSegs.first?.substring.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
                let isParameterizedCmd = paramPrefixes.contains(leadWord)
                while keptSegs.count > 1 {
                    if let last = keptSegs.last, last.confidence > 0.0, Double(last.confidence) < self.minSegmentConfidence {
                        let subLow = last.substring.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                        let hasAlphaNum = subLow.unicodeScalars.contains { CharacterSet.alphanumerics.contains($0) }
                        let isFiller = !hasAlphaNum || fillerNoise.contains(subLow)
                        let prev = keptSegs[keptSegs.count - 2]
                        let gapSec = last.timestamp - (prev.timestamp + prev.duration)
                        if isFiller || gapSec > 1.0 || !isParameterizedCmd {
                            keptSegs.removeLast()
                        } else {
                            break
                        }
                    } else {
                        break
                    }
                }
                let text: String
                if !keptSegs.isEmpty && keptSegs.count < allSegs.count {
                    text = keptSegs.map { $0.substring }.joined(separator: " ").trimmingCharacters(in: .whitespacesAndNewlines)
                } else {
                    text = res.bestTranscription.formattedString.trimmingCharacters(in: .whitespacesAndNewlines)
                }
                if !text.isEmpty {
                    var confSum: Double = 0.0
                    var confCnt: Int = 0
                    for seg in keptSegs {
                        if seg.confidence > 0.0 {
                            confSum += Double(seg.confidence)
                            confCnt += 1
                        }
                    }
                    let avgConf: Double = confCnt > 0 ? (confSum / Double(confCnt)) : 0.0
                    self.stateLock.lock()
                    let snrVal = Double(self.lastSpeechSnr)
                    self.stateLock.unlock()
                    DispatchQueue.main.async { [weak self] in
                        guard let self = self, self.isActiveGeneration(gen) else { return }
                        self.onTranscript?(res.isFinal, text, avgConf, snrVal)
                    }
                }
                if res.isFinal && self.claimRestart(forGen: gen) {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self] in
                        guard let self = self, self.isActiveGeneration(gen) else { return }
                        self.startRecognitionTask()
                    }
                }
            } else if error != nil && self.claimRestart(forGen: gen) {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self] in
                    guard let self = self, self.isActiveGeneration(gen) else { return }
                    self.startRecognitionTask()
                }
            }
        }

        // Proactively cycle the recognition task at 55s (before Apple's 60-second session cap),
        // skipping unnecessary AVAudioEngine teardown during pure silence.
        scheduleRestartTimer(forGen: gen)
    }

    private func scheduleRestartTimer(forGen gen: UInt64) {
        restartTimer?.invalidate()
        restartTimer = Timer.scheduledTimer(withTimeInterval: 55.0, repeats: false) { [weak self] _ in
            guard let self = self, self.isActiveGeneration(gen) else { return }
            self.stateLock.lock()
            let idle = !self.vadActiveSpeech && !self.audioAppendedSinceReset
            self.stateLock.unlock()
            if idle {
                self.scheduleRestartTimer(forGen: gen)
            } else {
                self.startRecognitionTask()
            }
        }
    }

    private func claimRestart(forGen gen: UInt64) -> Bool {
        stateLock.lock()
        let ok = isRunning && taskGen == gen && !restartPending
        if ok {
            restartPending = true
        }
        stateLock.unlock()
        return ok
    }

    private func teardownTaskOnly() {
        restartTimer?.invalidate()
        restartTimer = nil
        // Advance generation token BEFORE cancelling task so async cancellation callbacks are ignored.
        stateLock.lock()
        taskGen &+= 1
        restartPending = false
        lastSpeechSnr = 0.0
        let oldReq = recognitionRequest
        recognitionRequest = nil
        let oldPreRoll = preRollRing
        preRollRing.removeAll()
        vadActiveSpeech = false
        stateLock.unlock()
        for b in oldPreRoll { VoiceDaemon.zeroizePcmBuffer(b) }

        if audioEngine.isRunning {
            audioEngine.stop()
        }
        if tapInstalled {
            audioEngine.inputNode.removeTap(onBus: 0)
            tapInstalled = false
        }
        oldReq?.endAudio()
        recognitionTask?.cancel()
        recognitionTask = nil
    }

    private func stopWithStatus(_ status: String) {
        stateLock.lock()
        isRunning = false
        restartPending = false
        stateLock.unlock()
        teardownTaskOnly()
        onStateChange?(false, status)
    }

    func stop() {
        stopWithStatus("off")
    }
}

struct Palette {
    let accent: NSColor
    let pink: NSColor
    let mint: NSColor
    let blue: NSColor
    let amber: NSColor
    let fur: NSColor
    let bean: NSColor

    static func forName(_ name: String) -> Palette {
        switch name.lowercased() {
        case "pastel":
            return Palette(
                accent: NSColor(srgbRed: 1.00, green: 0.61, blue: 0.77, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.57, blue: 0.70, alpha: 1),
                mint:   NSColor(srgbRed: 0.56, green: 0.95, blue: 0.78, alpha: 1),
                blue:   NSColor(srgbRed: 0.55, green: 0.78, blue: 1.00, alpha: 1),
                amber:  NSColor(srgbRed: 1.00, green: 0.80, blue: 0.42, alpha: 1),
                fur:    NSColor(srgbRed: 0.99, green: 0.97, blue: 0.99, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.57, blue: 0.74, alpha: 1)
            )
        case "neon":
            return Palette(
                accent: NSColor(srgbRed: 0.28, green: 0.92, blue: 1.00, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.19, blue: 0.44, alpha: 1),
                mint:   NSColor(srgbRed: 0.16, green: 1.00, blue: 0.69, alpha: 1),
                blue:   NSColor(srgbRed: 0.20, green: 0.60, blue: 1.00, alpha: 1),
                amber:  NSColor(srgbRed: 1.00, green: 0.78, blue: 0.24, alpha: 1),
                fur:    NSColor(srgbRed: 0.96, green: 0.97, blue: 1.00, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.44, blue: 0.70, alpha: 1)
            )
        case "sakura", "pink":
            return Palette(
                accent: NSColor(srgbRed: 1.00, green: 0.60, blue: 0.76, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.58, blue: 0.75, alpha: 1),
                mint:   NSColor(srgbRed: 1.00, green: 0.78, blue: 0.67, alpha: 1),
                blue:   NSColor(srgbRed: 0.88, green: 0.66, blue: 1.00, alpha: 1),
                amber:  NSColor(srgbRed: 1.00, green: 0.82, blue: 0.46, alpha: 1),
                fur:    NSColor(srgbRed: 1.00, green: 0.96, blue: 0.98, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.52, blue: 0.69, alpha: 1)
            )
        default: // halftone
            return Palette(
                accent: NSColor(srgbRed: 0.78, green: 0.52, blue: 1.00, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.32, blue: 0.46, alpha: 1),
                mint:   NSColor(srgbRed: 0.30, green: 0.96, blue: 0.66, alpha: 1),
                blue:   NSColor(srgbRed: 0.32, green: 0.66, blue: 1.00, alpha: 1),
                amber:  NSColor(srgbRed: 1.00, green: 0.82, blue: 0.38, alpha: 1),
                fur:    NSColor(srgbRed: 0.99, green: 0.97, blue: 0.99, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.57, blue: 0.74, alpha: 1)
            )
        }
    }
}

final class OverlayPanel: NSPanel {
    var allowKeyFocus: Bool = false
    /// Marks-only mode: this panel never comes on screen.
    var muted = false
    override func orderFrontRegardless() { if !muted { super.orderFrontRegardless() } }
    override var canBecomeKey: Bool { allowKeyFocus }
    override var canBecomeMain: Bool { false }

    init(frame: NSRect) {
        super.init(
            contentRect: frame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        self.isFloatingPanel = true
        self.becomesKeyOnlyIfNeeded = true
        self.hidesOnDeactivate = false
        self.isOpaque = false
        self.backgroundColor = .clear
        self.hasShadow = false
        self.ignoresMouseEvents = true
        // [W39-02] Visible to screen capture / real E2E visual proof while staying non-activating.
        self.sharingType = .readOnly
        self.level = .statusBar
        self.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .stationary]
        self.alphaValue = 0.0
    }
}

/// The agent's own pointer. The tip is the anchor, so its position is the spot.
func makeAgentPointerLayer(color: NSColor) -> CALayer {
    let arrow = CAShapeLayer()
    let path = CGMutablePath()
    path.addLines(between: [CGPoint(x: 2, y: 30), CGPoint(x: 2, y: 5), CGPoint(x: 8, y: 11), CGPoint(x: 12.5, y: 1.5),
                            CGPoint(x: 17.5, y: 4), CGPoint(x: 13, y: 13), CGPoint(x: 22, y: 13)])
    path.closeSubpath()
    arrow.path = path
    arrow.bounds = CGRect(x: 0, y: 0, width: 24, height: 32)
    arrow.anchorPoint = CGPoint(x: 2.0 / 24.0, y: 30.0 / 32.0)
    arrow.fillColor = color.cgColor
    arrow.strokeColor = NSColor.white.cgColor
    arrow.lineWidth = 2
    arrow.lineJoin = .round
    arrow.shadowOpacity = 0.35
    arrow.shadowRadius = 3
    arrow.shadowOffset = CGSize(width: 0, height: -2)
    return arrow
}

/// Builds a cute vector cat-paw CALayer (main pad + 4 soft toe beans).
func makeCatPawLayer(size: CGFloat, palette: Palette) -> CALayer {
    let root = CALayer()
    root.bounds = CGRect(x: 0, y: 0, width: size, height: size)

    let pad = CAShapeLayer()
    let padW = size * 0.48
    let padH = size * 0.36
    let padRect = CGRect(x: (size - padW) * 0.5, y: size * 0.16, width: padW, height: padH)
    pad.path = CGPath(roundedRect: padRect, cornerWidth: padH * 0.48, cornerHeight: padH * 0.48, transform: nil)
    pad.fillColor = palette.bean.cgColor
    pad.strokeColor = palette.fur.cgColor
    pad.lineWidth = max(1.2, size * 0.06)
    root.addSublayer(pad)

    let toes: [(CGFloat, CGFloat, CGFloat)] = [
        (0.24, 0.58, 0.17),
        (0.41, 0.70, 0.18),
        (0.59, 0.70, 0.18),
        (0.76, 0.58, 0.17)
    ]
    for (tx, ty, d) in toes {
        let toe = CAShapeLayer()
        let dia = size * d
        let r = CGRect(x: size * tx - dia * 0.5, y: size * ty - dia * 0.5, width: dia, height: dia)
        toe.path = CGPath(ellipseIn: r, transform: nil)
        toe.fillColor = palette.bean.cgColor
        toe.strokeColor = palette.fur.cgColor
        toe.lineWidth = max(1.0, size * 0.05)
        root.addSublayer(toe)
    }
    return root
}

final class UnixSocketClient {
    private var fd: Int32 = -1
    private let path: String

    init(path: String) {
        self.path = path
        connectSock()
    }

    deinit {
        if fd >= 0 { close(fd) }
    }

    private func connectSock() {
        if fd >= 0 { close(fd); fd = -1 }
        let s = socket(AF_UNIX, SOCK_STREAM, 0)
        guard s >= 0 else { return }
        var noSigPipe: Int32 = 1
        _ = setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let maxLen = MemoryLayout.size(ofValue: addr.sun_path) - 1
        guard bytes.count <= maxLen else { close(s); return }
        withUnsafeMutablePointer(to: &addr.sun_path) { ptr in
            ptr.withMemoryRebound(to: CChar.self, capacity: maxLen + 1) { cptr in
                for i in 0..<bytes.count { cptr[i] = CChar(bitPattern: bytes[i]) }
                cptr[bytes.count] = 0
            }
        }
        let len = socklen_t(MemoryLayout<sockaddr_un>.size)
        let res = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(s, $0, len)
            }
        }
        if res == 0 {
            fd = s
        } else {
            close(s)
        }
    }

    private func writeAll(_ data: Data) -> Bool {
        guard fd >= 0 else { return false }
        var ok = false
        data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            let written = Darwin.write(fd, base, data.count)
            ok = (written == data.count)
        }
        return ok
    }

    @discardableResult
    func sendLine(_ line: String) -> Bool {
        guard let data = (line + "\n").data(using: .utf8) else { return false }
        if fd < 0 { connectSock() }
        if writeAll(data) {
            return true
        }
        // Broken pipe / peer restart: close, reconnect once, and retry once.
        if fd >= 0 { close(fd); fd = -1 }
        connectSock()
        if writeAll(data) {
            return true
        }
        if fd >= 0 { close(fd); fd = -1 }
        return false
    }
}

final class SteerTextField: NSTextField {
    var onActivateRequest: (() -> Void)?
    override func mouseDown(with event: NSEvent) {
        onActivateRequest?()
        super.mouseDown(with: event)
    }
}

final class DrawFxView: NSView {
    var isDrawingEnabled: Bool = false
    var onDrawComplete: ((NSRect) -> Void)?
    private var startPt: NSPoint?
    private var previewLayer = CAShapeLayer()

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        self.wantsLayer = true
        previewLayer.fillColor = NSColor(srgbRed: 0.30, green: 0.96, blue: 0.66, alpha: 0.16).cgColor
        previewLayer.strokeColor = NSColor(srgbRed: 0.30, green: 0.96, blue: 0.66, alpha: 0.95).cgColor
        previewLayer.lineWidth = 2.5
        previewLayer.lineDashPattern = [6, 4]
        previewLayer.opacity = 0.0
        self.layer?.addSublayer(previewLayer)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not implemented") }

    override func mouseDown(with event: NSEvent) {
        guard isDrawingEnabled else { return }
        startPt = convert(event.locationInWindow, from: nil)
        previewLayer.opacity = 1.0
    }

    override func mouseDragged(with event: NSEvent) {
        guard isDrawingEnabled, let s = startPt else { return }
        let cur = convert(event.locationInWindow, from: nil)
        let r = NSRect(x: min(s.x, cur.x), y: min(s.y, cur.y), width: abs(cur.x - s.x), height: abs(cur.y - s.y))
        previewLayer.path = CGPath(roundedRect: r, cornerWidth: 8, cornerHeight: 8, transform: nil)
    }

    override func mouseUp(with event: NSEvent) {
        guard isDrawingEnabled, let s = startPt else { return }
        let cur = convert(event.locationInWindow, from: nil)
        let r = NSRect(x: min(s.x, cur.x), y: min(s.y, cur.y), width: abs(cur.x - s.x), height: abs(cur.y - s.y))
        startPt = nil
        previewLayer.opacity = 0.0
        previewLayer.path = nil
        isDrawingEnabled = false
        onDrawComplete?(r)
    }
}

final class OverlayController: NSObject, NSApplicationDelegate, NSTextFieldDelegate {
    private var framePanel: OverlayPanel!
    private var pillPanel: OverlayPanel!
    private var fxPanel: OverlayPanel!
    private var calloutPanel: OverlayPanel!
    private var hudCardPanel: OverlayPanel!
    private var hudCardBg = CALayer()
    private var hudCardTitle = NSTextField(labelWithString: "")
    private var hudCardBody = NSTextField(wrappingLabelWithString: "")
    private var hudCardTimer: Timer?

    private var borderLayer = CAShapeLayer()
    private var highlightLayer = CAShapeLayer()
    private var scanLayer = CAGradientLayer()

    private var pillBg = CALayer()
    private var customPillBgColor: CGColor? = nil
    private var customCaptionFgColor: NSColor? = nil
    private var pillPawBadge = CALayer()
    private var pillPawIcon = CALayer()
    private var captionField = NSTextField(labelWithString: "Gemini is working")
    private var stepField = NSTextField(labelWithString: "Ready")
    private var statusBadgeBg = CALayer()
    private var statusBadgeField = NSTextField(labelWithString: "ACTIVE")
    private var statusDot = CALayer()
    private var eqBars: [CALayer] = []

    // Interactive Skydive-class target highlight circle/ring + floating callout
    private var targetRingOuter = CAShapeLayer()
    private var targetRingInner = CAShapeLayer()
    private var targetRingTimer: Timer?

    private var calloutBg = CALayer()
    private var calloutDot = CALayer()
    private var calloutField = NSTextField(labelWithString: "")
    private var calloutTimer: Timer?

    private var floatingPaw = CALayer()
    private var floatingPawTimer: Timer?
    private var marksOnly = false
    private var hideTimer: Timer?

    private var currentPalette = Palette.forName("halftone")
    private var currentScale: CGFloat = 0.85
    private var currentState: String = "running"
    private var currentCursorMode: String = "warp"
    private var isSteeringFocused: Bool = false
    private var isDrawingMode: Bool = false
    private var isMicActive: Bool = false
    private var isTeachActive: Bool = false
    /// [W36-UX] / [W39-02] Minimal Skydive-style persistent, freely user-movable & context-aware floating pill.
    private var pillSticky: Bool = true
    private var pillDismissed: Bool = false
    private var lastUserDragTs: TimeInterval = 0
    private var isProgrammaticPillMove: Bool = false
    private let userDragCooldownSec: TimeInterval = 8.0
    private var compactPillMode: Bool = true
    private var globalCtrlSpaceMonitor: Any?
    private var localCtrlSpaceMonitor: Any?
    private var previousApp: NSRunningApplication?
    private var sockClient: UnixSocketClient?
    private var voiceDaemon = VoiceDaemon()

    private var pauseBtn = NSButton(title: "⏸", target: nil, action: nil)
    private var stopBtn = NSButton(title: "■", target: nil, action: nil)
    private var speedBtn = NSButton(title: "WARP", target: nil, action: nil)
    private var drawBtn = NSButton(title: "✎", target: nil, action: nil)
    private var teachBtn = NSButton(title: "🎓", target: nil, action: nil)
    private var teachDoBtn = NSButton(title: "▶ Do", target: nil, action: nil)
    private var safetyAllowBtn = NSButton(title: "Allow", target: nil, action: nil)
    private var safetyCancelBtn = NSButton(title: "Cancel", target: nil, action: nil)
    private var safetyGateTimer: Timer?
    private var safetyActionWatchdog: Timer?
    private var safetyGateDeadline: Date?
    private var safetyGateTotalSecs: Double = 3.5
    private var safetyProgressLayer = CALayer()
    private var activeSafetyGateId: Int64 = 0
    private var micBtn = NSButton(title: "🎙", target: nil, action: nil)
    private var micDot = CALayer()
    private var steerField = SteerTextField(string: "")
    private var fxDrawView: DrawFxView?
    private var annotationLayer = CALayer()
    private let sharedDimLayer = CAShapeLayer()
    private var dimCutouts: [String: (tag: String, rect: CGRect)] = [:]
    private var dimCutoutOrder: [String] = []
    private let maxDimCutouts: Int = 32
    private var teachLayer = CALayer()

    private func unionScreenFrame() -> NSRect {
        let screens = NSScreen.screens
        guard let first = screens.first else {
            return NSScreen.main?.frame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        }
        var u = first.frame
        for sc in screens.dropFirst() {
            u = u.union(sc.frame)
        }
        return u
    }

    private func screenScale(forAppKitPoint pt: CGPoint) -> CGFloat {
        for sc in NSScreen.screens {
            if sc.frame.contains(pt) {
                return sc.backingScaleFactor
            }
        }
        return NSScreen.screens.first?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2.0
    }

    @objc private func onScreenParametersChanged(_ note: Notification) {
        let unionRect = unionScreenFrame()
        framePanel.setFrame(unionRect, display: true)
        if let fView = framePanel.contentView {
            fView.frame = NSRect(origin: .zero, size: unionRect.size)
            if let root = fView.layer {
                borderLayer.frame = root.bounds
                let insetRect = root.bounds.insetBy(dx: 5, dy: 5)
                borderLayer.path = CGPath(roundedRect: insetRect, cornerWidth: 18, cornerHeight: 18, transform: nil)
                highlightLayer.frame = root.bounds
                scanLayer.frame = CGRect(x: 0, y: unionRect.height, width: unionRect.width, height: 110)
            }
        }
        fxPanel.setFrame(unionRect, display: true)
        if let fxView = fxPanel.contentView {
            fxView.frame = NSRect(origin: .zero, size: unionRect.size)
            if let root = fxView.layer {
                annotationLayer.frame = root.bounds
                teachLayer.frame = root.bounds
                rebuildSharedDimLayer()
            }
        }
        if lastUserDragTs == 0, let primary = NSScreen.screens.first ?? NSScreen.main {
            let vf = primary.visibleFrame
            let pw = pillPanel.frame.width
            let ph = pillPanel.frame.height
            let px = vf.midX - pw * 0.5
            let py = vf.maxY - ph - 14.0
            isProgrammaticPillMove = true
            pillPanel.setFrameOrigin(NSPoint(x: px, y: py))
            isProgrammaticPillMove = false
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        let screen = NSScreen.screens.first ?? NSScreen.main!
        let sf = unionScreenFrame()

        setupFramePanel(screenFrame: sf)
        // Inside the Pilot app the orb and pill already exist. This helper
        // then draws only where the agent points, clicks and types.
        let marksOnly = CommandLine.arguments.contains("--marks-only")
        self.marksOnly = marksOnly
        setupPillPanel(screen: screen, scale: currentScale)
        if marksOnly {
            pillPanel.muted = true
            pillPanel.orderOut(nil)
        }
        setupFxPanel(screenFrame: sf)
        setupCalloutPanel()
        setupHudCardPanel()

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onScreenParametersChanged(_:)),
            name: NSApplication.didChangeScreenParametersNotification,
            object: nil
        )

        let args = CommandLine.arguments
        if let idx = args.firstIndex(of: "--sock"), idx + 1 < args.count {
            sockClient = UnixSocketClient(path: args[idx + 1])
        }

        var lastPartialText = ""
        var lastPartialEmitAt: TimeInterval = 0
        let tier0FastWords: Set<String> = [
            "stop", "cancel", "abort", "freeze", "wait", "pause", "resume", "continue",
            "scroll", "undo", "redo", "copy", "paste", "click", "teach", "switch",
            "enter", "escape", "tab", "back", "forward", "do", "go"
        ]
        voiceDaemon.onTranscript = { [weak self] isFinal, text, conf, snr in
            guard let self = self else { return }
            self.stepField.stringValue = "🎙 \(text)"
            if isFinal {
                lastPartialText = ""
                lastPartialEmitAt = 0
                self.emitCommand(["cmd": "voice_final", "text": text, "confidence": conf, "snr": snr])
                return
            }
            if text == lastPartialText {
                return
            }
            let nowTs = ProcessInfo.processInfo.systemUptime
            let hasFastWord = text.lowercased().split { !$0.isLetter }.contains { tier0FastWords.contains(String($0)) }
            if !hasFastWord && (nowTs - lastPartialEmitAt) < 0.12 {
                return
            }
            lastPartialText = text
            lastPartialEmitAt = nowTs
            self.emitCommand(["cmd": "voice_partial", "text": text, "confidence": conf, "snr": snr])
        }
        voiceDaemon.onStateChange = { [weak self] active, status in
            guard let self = self else { return }
            self.isMicActive = active
            self.updateMicButtonVisual(active: active)
            self.emitCommand(["cmd": "mic_state", "active": active, "status": status])
            if active {
                self.hideTimer?.invalidate()
                self.stepField.stringValue = "🎙 On-device voice listening..."
            } else if status != "off" {
                self.stepField.stringValue = "🎙 Mic: \(status)"
            }
            self.scheduleHideIfAllowed()
        }
        if !marksOnly { setupGlobalCtrlSpaceMonitor() }
        // [W36-UX] Keep the minimal Skydive-style floating pill persistently visible while active.
        if pillSticky && !pillDismissed {
            pillPanel.alphaValue = 1.0
            pillPanel.orderFrontRegardless()
        }
        startStdinReader()

        let pid = ProcessInfo.processInfo.processIdentifier
        let ready = "{\"ready\":true,\"pid\":\(pid),\"features\":[\"target_ring\",\"callout\",\"status_badge\",\"steer_bar\",\"annotations\",\"cursor_speed\",\"unix_sock\"]}\n"
        if let data = ready.data(using: .utf8) {
            FileHandle.standardOutput.write(data)
        }
    }

    private func setupFramePanel(screenFrame sf: NSRect) {
        framePanel = OverlayPanel(frame: sf)
        let view = NSView(frame: NSRect(origin: .zero, size: sf.size))
        view.wantsLayer = true
        guard let root = view.layer else { return }

        borderLayer.frame = root.bounds
        let insetRect = root.bounds.insetBy(dx: 5, dy: 5)
        borderLayer.path = CGPath(roundedRect: insetRect, cornerWidth: 18, cornerHeight: 18, transform: nil)
        borderLayer.fillColor = NSColor.clear.cgColor
        borderLayer.strokeColor = currentPalette.accent.withAlphaComponent(0.75).cgColor
        borderLayer.lineWidth = 3.5
        borderLayer.shadowColor = currentPalette.accent.cgColor
        borderLayer.shadowRadius = 14
        borderLayer.shadowOpacity = 0.85
        borderLayer.shadowOffset = .zero
        root.addSublayer(borderLayer)

        highlightLayer.frame = root.bounds
        highlightLayer.fillColor = currentPalette.accent.withAlphaComponent(0.08).cgColor
        highlightLayer.strokeColor = currentPalette.mint.withAlphaComponent(0.9).cgColor
        highlightLayer.lineWidth = 2.5
        highlightLayer.opacity = 0.0
        root.addSublayer(highlightLayer)

        scanLayer.frame = CGRect(x: 0, y: sf.height, width: sf.width, height: 110)
        scanLayer.colors = [
            NSColor.clear.cgColor,
            currentPalette.blue.withAlphaComponent(0.24).cgColor,
            currentPalette.accent.withAlphaComponent(0.32).cgColor,
            NSColor.clear.cgColor
        ]
        scanLayer.startPoint = CGPoint(x: 0.5, y: 0.0)
        scanLayer.endPoint = CGPoint(x: 0.5, y: 1.0)
        scanLayer.opacity = 0.0
        root.addSublayer(scanLayer)

        framePanel.contentView = view
        framePanel.orderFrontRegardless()
    }

    private func stylePillButton(_ btn: NSButton, frame: NSRect, title: String, tint: NSColor, action: Selector) {
        btn.frame = frame
        btn.title = title
        btn.target = self
        btn.action = action
        btn.isBordered = false
        btn.wantsLayer = true
        btn.font = NSFont.systemFont(ofSize: 10.5, weight: .bold)
        btn.contentTintColor = tint
        btn.layer?.cornerRadius = frame.height * 0.5
        btn.layer?.backgroundColor = tint.withAlphaComponent(0.18).cgColor
        btn.layer?.borderColor = tint.withAlphaComponent(0.65).cgColor
        btn.layer?.borderWidth = 1.0
    }

    private func emitCommand(_ dict: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: dict),
              let line = String(data: data, encoding: .utf8) else { return }
        // Single-fire IPC: when overlay.sock is connected, write ONLY to overlay.sock.
        // Fall back to stdout strictly when the Unix socket is disconnected.
        if let client = sockClient, client.sendLine(line) {
            return
        }
        if let out = (line + "\n").data(using: .utf8) {
            FileHandle.standardOutput.write(out)
        }
    }

    @objc private func onPauseClick(_ sender: Any?) {
        let cmd = (currentState == "paused" || currentState == "stopped") ? "resume" : "pause"
        emitCommand(["cmd": cmd])
        currentState = (cmd == "resume") ? "running" : "paused"
        pauseBtn.title = (currentState == "running") ? "⏸" : "▶"
        if currentState != "running" { hideTimer?.invalidate() }
        updateStatusBadge(badge: currentState == "running" ? "ACTIVE" : "Paused", state: currentState, kind: "window")
    }

    // [W20-02] / [W20-03] Full-duplex speaking_duck emitter for local macOS notice/TTS audio
    func emitSpeakingDuck(_ ms: Int) {
        let clamped = max(250, min(5000, ms))
        emitCommand(["cmd": "speaking_duck", "ms": clamped])
    }


    @objc private func onStopClick(_ sender: Any?) {
        let wasActive = (currentState == "running" || isMicActive)
        if isMicActive {
            setMicActive(false)
        }
        hideTimer?.invalidate()
        if wasActive {
            // [W38-01] Stage 1: Stop active run and show "Stopped" on the pill without immediately vanishing.
            emitCommand(["cmd": "stop"])
            currentState = "stopped"
            pauseBtn.title = "▶"
            updateStatusBadge(badge: "Stopped (User)", state: "stopped", kind: "error")
        } else {
            // [W38-01] Stage 2: Already idle/stopped -> explicitly dismiss pill until hotkey or next active run.
            pillDismissed = true
            currentState = "stopped"
            pauseBtn.title = "▶"
            endSteerFocus(restoreApp: true)
            emitCommand(["cmd": "pill_dismissed"])
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.18
                self.pillPanel.animator().alphaValue = 0.0
                self.framePanel.animator().alphaValue = 0.0
                self.calloutPanel.animator().alphaValue = 0.0
            }
        }
    }

    /// [W36-UX] / [W38-03] Global + local configurable pill summon hotkey (`ctrl+space` default,
    /// `alt+space`, or `ctrl+shift+space`) immediately summons & focuses the minimal floating pill.
    private func matchesConfiguredPillHotkey(_ ev: NSEvent) -> Bool {
        guard ev.keyCode == 49 else { return false }
        let flags = ev.modifierFlags.intersection([.control, .command, .option, .shift])
        let hk = (ProcessInfo.processInfo.environment["MAC_MCP_PILL_HOTKEY"] ?? "ctrl+space").lowercased()
        switch hk {
        case "alt+space":
            return flags == .option
        case "ctrl+shift+space":
            return flags == [.control, .shift]
        default:
            return flags == .control
        }
    }

    private func setupGlobalCtrlSpaceMonitor() {
        let handler: (NSEvent) -> Void = { [weak self] ev in
            guard let self = self else { return }
            if self.matchesConfiguredPillHotkey(ev) {
                DispatchQueue.main.async {
                    self.summonMinimalPill(focusInput: true)
                }
            } else if ev.keyCode == 2 && ev.modifierFlags.intersection([.control, .command, .option, .shift]) == .command {
                // [W39-02] Cmd+D toggles voice listening vs text steering focus on the floating pill.
                DispatchQueue.main.async {
                    self.summonMinimalPill(focusInput: !self.isMicActive)
                    self.setMicActive(!self.isMicActive)
                }
            }
        }
        globalCtrlSpaceMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown, handler: handler)
        localCtrlSpaceMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] ev in
            guard let self = self else { return ev }
            if self.matchesConfiguredPillHotkey(ev) {
                DispatchQueue.main.async {
                    self.summonMinimalPill(focusInput: true)
                }
                return nil
            }
            return ev
        }
    }

    @objc private func onPillWindowDidMove(_ note: Notification) {
        if !isProgrammaticPillMove {
            lastUserDragTs = ProcessInfo.processInfo.systemUptime
        }
    }

    /// [W39-02] Smoothly repositions the floating pill to explicit coordinates, a named anchor,
    /// or the nearest clear corner avoiding `avoidRect` (respects manual user drag cooldown unless `force`).
    private func movePill(
        x: CGFloat?,
        y: CGFloat?,
        anchor: String?,
        avoidRect: CGRect?,
        force: Bool
    ) {
        let nowTs = ProcessInfo.processInfo.systemUptime
        if !force && lastUserDragTs > 0 && (nowTs - lastUserDragTs) < userDragCooldownSec {
            return
        }
        guard let screen = pillPanel.screen ?? NSScreen.screens.first ?? NSScreen.main else { return }
        let vf = screen.visibleFrame
        let pw = pillPanel.frame.width
        let ph = pillPanel.frame.height
        let pad: CGFloat = 14.0

        let candidates: [(String, NSPoint)] = [
            ("top_center", NSPoint(x: vf.midX - pw * 0.5, y: vf.maxY - ph - pad)),
            ("top_right", NSPoint(x: vf.maxX - pw - pad, y: vf.maxY - ph - pad)),
            ("bottom_right", NSPoint(x: vf.maxX - pw - pad, y: vf.minY + pad)),
            ("bottom_left", NSPoint(x: vf.minX + pad, y: vf.minY + pad)),
            ("top_left", NSPoint(x: vf.minX + pad, y: vf.maxY - ph - pad)),
        ]

        var dest: NSPoint? = nil
        if let tx = x, let ty = y {
            let primaryH = NSScreen.screens.first?.frame.height ?? vf.maxY
            let appY = primaryH - ty - ph
            let cx = max(vf.minX + 6, min(vf.maxX - pw - 6, tx))
            let cy = max(vf.minY + 6, min(vf.maxY - ph - 6, appY))
            dest = NSPoint(x: cx, y: cy)
        } else if let anc = anchor?.lowercased(), anc != "clear_of" {
            if let hit = candidates.first(where: { $0.0 == anc }) {
                dest = hit.1
            }
        }
        if dest == nil, let avoid = avoidRect {
            let expanded = avoid.insetBy(dx: -24, dy: -24)
            if !pillPanel.frame.intersects(expanded) {
                return
            }
            for (_, pt) in candidates {
                let f = NSRect(origin: pt, size: NSSize(width: pw, height: ph))
                if !f.intersects(expanded) {
                    dest = pt
                    break
                }
            }
        }
        guard let finalPt = dest else { return }
        let targetFrame = NSRect(origin: finalPt, size: pillPanel.frame.size)
        isProgrammaticPillMove = true
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.24
            ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            self.pillPanel.animator().setFrame(targetFrame, display: true)
        }, completionHandler: { [weak self] in
            self?.isProgrammaticPillMove = false
        })
    }

    /// [W39-02] Automatically slides the floating pill out of the way if an active agent target overlaps it.
    private func dodgePillIfOverlapping(appKitRect: CGRect) {
        movePill(x: nil, y: nil, anchor: "clear_of", avoidRect: appKitRect, force: false)
    }

    /// [W36-UX] Brings the minimal floating pill on-screen persistently (`sticky: true`).
    private func summonMinimalPill(focusInput: Bool) {
        pillDismissed = false
        pillSticky = true
        hideTimer?.invalidate()
        pillPanel.orderFrontRegardless()
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.16
            self.pillPanel.animator().alphaValue = 1.0
        }
        if focusInput {
            beginSteerFocus()
        }
        emitCommand(["cmd": "pill_summoned"])
    }

    private func armSafetyActionWatchdog() {
        safetyActionWatchdog?.invalidate()
        safetyActionWatchdog = Timer.scheduledTimer(withTimeInterval: 3.0, repeats: false) { [weak self] _ in
            guard let self = self else { return }
            if self.activeSafetyGateId != 0 {
                let expiredId = self.activeSafetyGateId
                self.emitCommand(["cmd": "safety_cancel", "id": expiredId, "reason": "ui_watchdog"])
                self.clearSafetyGatePill()
            }
        }
    }

    @objc private func onSafetyAllowClick(_ sender: Any?) {
        var payload: [String: Any] = ["cmd": "safety_approve"]
        if activeSafetyGateId > 0 { payload["id"] = activeSafetyGateId }
        safetyAllowBtn.isEnabled = false
        safetyCancelBtn.isEnabled = false
        stepField.stringValue = "Processing..."
        armSafetyActionWatchdog()
        emitCommand(payload)
    }

    @objc private func onSafetyCancelClick(_ sender: Any?) {
        var payload: [String: Any] = ["cmd": "safety_cancel"]
        if activeSafetyGateId > 0 { payload["id"] = activeSafetyGateId }
        safetyAllowBtn.isEnabled = false
        safetyCancelBtn.isEnabled = false
        stepField.stringValue = "Processing..."
        armSafetyActionWatchdog()
        emitCommand(payload)
    }

    private func clearSafetyGatePill() {
        safetyActionWatchdog?.invalidate()
        safetyActionWatchdog = nil
        safetyGateTimer?.invalidate()
        safetyGateTimer = nil
        safetyGateDeadline = nil
        activeSafetyGateId = 0
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        safetyProgressLayer.isHidden = true
        safetyProgressLayer.frame = CGRect(x: 18, y: 2, width: 0, height: 3)
        CATransaction.commit()
        safetyAllowBtn.isEnabled = true
        safetyCancelBtn.isEnabled = true
        safetyAllowBtn.isHidden = true
        safetyCancelBtn.isHidden = true
        steerField.isHidden = false
        updateStatusBadge(badge: "ACTIVE", state: currentState, kind: "event")
    }

    @objc private func onSpeedClick(_ sender: Any?) {
        let order = ["warp", "fast", "glide", "slow"]
        let idx = order.firstIndex(of: currentCursorMode) ?? 0
        currentCursorMode = order[(idx + 1) % order.count]
        speedBtn.title = currentCursorMode.uppercased()
        emitCommand(["cmd": "speed", "cursor_mode": currentCursorMode])
    }

    @objc private func onDrawClick(_ sender: Any?) {
        isDrawingMode.toggle()
        fxDrawView?.isDrawingEnabled = isDrawingMode
        fxPanel.ignoresMouseEvents = !isDrawingMode
        if isDrawingMode {
            hideTimer?.invalidate()
            drawBtn.layer?.backgroundColor = currentPalette.mint.withAlphaComponent(0.45).cgColor
            stepField.stringValue = "Drag on screen to highlight region..."
        } else {
            drawBtn.layer?.backgroundColor = currentPalette.blue.withAlphaComponent(0.18).cgColor
        }
    }

    private func beginSteerFocus() {
        if !isSteeringFocused {
            previousApp = NSWorkspace.shared.frontmostApplication
            isSteeringFocused = true
            hideTimer?.invalidate()
            pillPanel.allowKeyFocus = true
            NSApp.activate(ignoringOtherApps: true)
            pillPanel.makeKeyAndOrderFront(nil)
            pillPanel.makeFirstResponder(steerField)
        }
    }

    private func endSteerFocus(restoreApp: Bool) {
        isSteeringFocused = false
        pillPanel.allowKeyFocus = false
        pillPanel.makeFirstResponder(nil)
        if restoreApp, let prev = previousApp, prev.processIdentifier != ProcessInfo.processInfo.processIdentifier {
            prev.activate(options: [])
        }
        previousApp = nil
        scheduleHideIfAllowed()
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            let txt = steerField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            if !txt.isEmpty {
                emitCommand(["cmd": "steer", "text": txt])
                stepField.stringValue = "Steer queued: \(txt)"
            }
            steerField.stringValue = ""
            endSteerFocus(restoreApp: true)
            return true
        }
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
            steerField.stringValue = ""
            endSteerFocus(restoreApp: true)
            return true
        }
        return false
    }

    private var pttSuppressNextClick: Bool = false

    @objc private func onMicClick(_ sender: Any?) {
        if pttSuppressNextClick {
            pttSuppressNextClick = false
            return
        }
        setMicActive(!isMicActive)
    }

    @objc private func onMicPress(_ gesture: NSPressGestureRecognizer) {
        switch gesture.state {
        case .began:
            pttSuppressNextClick = true
            if !isMicActive { setMicActive(true) }
            voiceDaemon.setPttHeld(true)
            emitCommand(["cmd": "ptt_state", "held": true])
        case .ended, .cancelled, .failed:
            voiceDaemon.setPttHeld(false)
            emitCommand(["cmd": "ptt_state", "held": false])
            // [W18-02] Always clear pttSuppressNextClick on the next main-loop turn so cancelled/dragged-off
            // presses or swallowed button actions never eat the next real mic click.
            DispatchQueue.main.async { [weak self] in
                self?.pttSuppressNextClick = false
            }
        default:
            break
        }
    }

    @objc private func onTeachClick(_ sender: Any?) {
        emitCommand(["cmd": "teach_toggle"])
        if isTeachActive {
            renderTeach(["active": false])
        }
    }

    @objc private func onTeachDoClick(_ sender: Any?) {
        emitCommand(["cmd": "teach_execute"])
    }

    private func setMicActive(_ active: Bool) {
        if active {
            hideTimer?.invalidate()
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.16
                pillPanel.animator().alphaValue = 1.0
            }
            voiceDaemon.start()
        } else {
            voiceDaemon.stop()
        }
    }

    private func updateMicButtonVisual(active: Bool) {
        let tint = active ? currentPalette.mint : currentPalette.accent
        micBtn.contentTintColor = tint
        micBtn.layer?.backgroundColor = tint.withAlphaComponent(active ? 0.42 : 0.18).cgColor
        micBtn.layer?.borderColor = tint.withAlphaComponent(active ? 0.95 : 0.65).cgColor
        micDot.backgroundColor = (active ? currentPalette.mint : NSColor.clear).cgColor
        micDot.shadowOpacity = active ? 0.95 : 0.0
    }

    private func shouldKeepPillPinned() -> Bool {
        if pillDismissed {
            return false
        }
        if pillSticky {
            return true
        }
        let st = currentState.lowercased()
        return st == "running" || st == "active" || st == "listening" || st == "steering" || st == "resuming"
            || st == "paused" || st == "stopped" || st == "user_takeover"
            || isSteeringFocused || isDrawingMode || isMicActive || isTeachActive
    }

    private func scheduleHideIfAllowed() {
        hideTimer?.invalidate()
        // [W36-UX] Transient frame border & callout can fade after idle, but pillPanel stays rock-solid
        // on screen whenever `shouldKeepPillPinned()` is true (NEVER disappears while active).
        hideTimer = Timer.scheduledTimer(withTimeInterval: 3.8, repeats: false) { [weak self] _ in
            guard let self = self else { return }
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.35
                self.framePanel.animator().alphaValue = 0.0
                self.calloutPanel.animator().alphaValue = 0.0
                if !self.shouldKeepPillPinned() {
                    self.pillPanel.animator().alphaValue = 0.0
                }
            }
        }
    }

    private func setupPillPanel(screen: NSScreen, scale: CGFloat) {
        let s = max(0.7, min(1.35, scale))
        let w: CGFloat = compactPillMode ? round(500 * s) : round(818 * s)
        let h: CGFloat = compactPillMode ? round(48 * max(0.84, s)) : round(56 * max(0.80, s))
        let vf = screen.visibleFrame
        let x = vf.midX - w * 0.5
        let y = vf.maxY - h - 12
        pillPanel = OverlayPanel(frame: NSRect(x: x, y: y, width: w, height: h))
        pillPanel.ignoresMouseEvents = false // Selectively interactive pill (non-focus-stealing buttons + keep-focus steer bar)
        pillPanel.isMovableByWindowBackground = true
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onPillWindowDidMove(_:)),
            name: NSWindow.didMoveNotification,
            object: pillPanel
        )

        let view = NSView(frame: NSRect(x: 0, y: 0, width: w, height: h))
        view.wantsLayer = true
        guard let root = view.layer else { return }

        pillBg.frame = root.bounds.insetBy(dx: 2, dy: 2)
        pillBg.cornerRadius = (h - 4) * 0.5
        pillBg.backgroundColor = NSColor(srgbRed: 0.07, green: 0.06, blue: 0.12, alpha: 0.94).cgColor
        pillBg.borderColor = currentPalette.accent.withAlphaComponent(0.75).cgColor
        pillBg.borderWidth = 1.6
        pillBg.shadowColor = currentPalette.accent.cgColor
        pillBg.shadowRadius = 12
        pillBg.shadowOpacity = 0.55
        pillBg.shadowOffset = .zero
        safetyProgressLayer.backgroundColor = NSColor(srgbRed: 0.96, green: 0.46, blue: 0.28, alpha: 0.96).cgColor
        safetyProgressLayer.cornerRadius = 1.5
        safetyProgressLayer.isHidden = true
        safetyProgressLayer.frame = CGRect(x: 18, y: 2, width: 0, height: 3)
        pillBg.addSublayer(safetyProgressLayer)
        root.addSublayer(pillBg)

        let badgeSize = h - 14
        pillPawBadge.frame = CGRect(x: 9, y: (h - badgeSize) * 0.5, width: badgeSize, height: badgeSize)
        pillPawBadge.cornerRadius = badgeSize * 0.5
        pillPawBadge.backgroundColor = currentPalette.accent.withAlphaComponent(0.24).cgColor
        pillPawBadge.borderColor = currentPalette.pink.withAlphaComponent(0.75).cgColor
        pillPawBadge.borderWidth = 1.2
        root.addSublayer(pillPawBadge)

        pillPawIcon = makeCatPawLayer(size: badgeSize * 0.78, palette: currentPalette)
        pillPawIcon.position = CGPoint(x: badgeSize * 0.5, y: badgeSize * 0.5)
        pillPawBadge.addSublayer(pillPawIcon)

        // Status badge chip on far right
        let chipW: CGFloat = round(112 * s)
        let chipH: CGFloat = round(24 * max(0.82, s))
        let chipX = w - chipW - 12
        let chipY = (h - chipH) * 0.5
        statusBadgeBg.frame = CGRect(x: chipX, y: chipY, width: chipW, height: chipH)
        statusBadgeBg.cornerRadius = chipH * 0.5
        statusBadgeBg.backgroundColor = currentPalette.mint.withAlphaComponent(0.18).cgColor
        statusBadgeBg.borderColor = currentPalette.mint.withAlphaComponent(0.80).cgColor
        statusBadgeBg.borderWidth = 1.2
        root.addSublayer(statusBadgeBg)

        statusDot.frame = CGRect(x: chipX + 8, y: chipY + (chipH - 8) * 0.5, width: 8, height: 8)
        statusDot.cornerRadius = 4.0
        statusDot.backgroundColor = currentPalette.mint.cgColor
        statusDot.shadowColor = currentPalette.mint.cgColor
        statusDot.shadowRadius = 5
        statusDot.shadowOpacity = 0.9
        statusDot.shadowOffset = .zero
        root.addSublayer(statusDot)

        statusBadgeField.frame = NSRect(x: chipX + 19, y: chipY + (chipH - 15) * 0.5 - 1, width: chipW - 24, height: 16)
        statusBadgeField.font = NSFont.systemFont(ofSize: max(9.0, 10.0 * s), weight: .bold)
        statusBadgeField.textColor = currentPalette.mint
        statusBadgeField.alignment = .center
        statusBadgeField.lineBreakMode = .byTruncatingTail
        view.addSubview(statusBadgeField)

        // Interactive non-focus-stealing buttons: Pause/Resume, Stop, Speed, Draw
        let btnH: CGFloat = round(24 * max(0.82, s))
        let btnY = (h - btnH) * 0.5
        let stopW: CGFloat = round(26 * s)
        let pauseW: CGFloat = round(26 * s)
        let speedW: CGFloat = round(48 * s)
        let drawW: CGFloat = round(26 * s)
        let teachW: CGFloat = round(28 * s)
        let teachDoW: CGFloat = round(42 * s)
        let micW: CGFloat = round(28 * s)
        let steerW: CGFloat = round(130 * s)

        let stopX = chipX - stopW - 6
        let pauseX = stopX - pauseW - 5
        let speedX = pauseX - speedW - 5
        let drawX = speedX - drawW - 5
        let teachX = drawX - teachW - 5
        let teachDoX = teachX - teachDoW - 4
        let micX = teachDoX - micW - 5
        let steerX = micX - steerW - 6

        stylePillButton(stopBtn, frame: NSRect(x: stopX, y: btnY, width: stopW, height: btnH), title: "■", tint: currentPalette.pink, action: #selector(onStopClick(_:)))
        stylePillButton(pauseBtn, frame: NSRect(x: pauseX, y: btnY, width: pauseW, height: btnH), title: "⏸", tint: currentPalette.amber, action: #selector(onPauseClick(_:)))
        stylePillButton(speedBtn, frame: NSRect(x: speedX, y: btnY, width: speedW, height: btnH), title: currentCursorMode.uppercased(), tint: currentPalette.accent, action: #selector(onSpeedClick(_:)))
        stylePillButton(drawBtn, frame: NSRect(x: drawX, y: btnY, width: drawW, height: btnH), title: "✎", tint: currentPalette.blue, action: #selector(onDrawClick(_:)))
        stylePillButton(teachBtn, frame: NSRect(x: teachX, y: btnY, width: teachW, height: btnH), title: "🎓", tint: currentPalette.mint, action: #selector(onTeachClick(_:)))
        stylePillButton(teachDoBtn, frame: NSRect(x: teachDoX, y: btnY, width: teachDoW, height: btnH), title: "▶ Do", tint: currentPalette.mint, action: #selector(onTeachDoClick(_:)))
        teachDoBtn.isHidden = true
        let sgBtnW: CGFloat = round(60 * s)
        stylePillButton(safetyAllowBtn, frame: NSRect(x: steerX, y: btnY, width: sgBtnW, height: btnH), title: "Allow", tint: currentPalette.mint, action: #selector(onSafetyAllowClick(_:)))
        stylePillButton(safetyCancelBtn, frame: NSRect(x: steerX + sgBtnW + 6, y: btnY, width: sgBtnW, height: btnH), title: "Cancel", tint: currentPalette.pink, action: #selector(onSafetyCancelClick(_:)))
        safetyAllowBtn.isHidden = true
        safetyCancelBtn.isHidden = true
        stylePillButton(micBtn, frame: NSRect(x: micX, y: btnY, width: micW, height: btnH), title: "🎙", tint: currentPalette.accent, action: #selector(onMicClick(_:)))
        let pttGesture = NSPressGestureRecognizer(target: self, action: #selector(onMicPress(_:)))
        pttGesture.minimumPressDuration = 0.22
        micBtn.addGestureRecognizer(pttGesture)
        micDot.frame = CGRect(x: micX + micW - 6, y: btnY + btnH - 6, width: 6, height: 6)
        micDot.cornerRadius = 3.0
        micDot.backgroundColor = NSColor.clear.cgColor
        micDot.shadowColor = currentPalette.mint.cgColor
        micDot.shadowRadius = 4
        micDot.shadowOpacity = 0.0
        micDot.shadowOffset = .zero
        root.addSublayer(micDot)
        view.addSubview(stopBtn)
        view.addSubview(pauseBtn)
        view.addSubview(speedBtn)
        view.addSubview(drawBtn)
        view.addSubview(teachBtn)
        view.addSubview(teachDoBtn)
        view.addSubview(safetyAllowBtn)
        view.addSubview(safetyCancelBtn)
        view.addSubview(micBtn)

        // Keep-Focus Steer text bar
        steerField.frame = NSRect(x: steerX, y: btnY, width: steerW, height: btnH)
        steerField.placeholderString = "Ask or steer (Ctrl+Space)..."
        steerField.font = NSFont.systemFont(ofSize: max(10.0, 11.0 * s), weight: .regular)
        steerField.textColor = NSColor(srgbRed: 0.96, green: 0.96, blue: 1.0, alpha: 1.0)
        steerField.backgroundColor = NSColor(srgbRed: 0.14, green: 0.12, blue: 0.22, alpha: 0.92)
        steerField.drawsBackground = true
        steerField.isBordered = false
        steerField.focusRingType = .none
        steerField.wantsLayer = true
        steerField.layer?.cornerRadius = btnH * 0.45
        steerField.layer?.borderColor = currentPalette.accent.withAlphaComponent(0.50).cgColor
        steerField.layer?.borderWidth = 1.0
        steerField.delegate = self
        steerField.onActivateRequest = { [weak self] in self?.beginSteerFocus() }
        view.addSubview(steerField)

        eqBars.removeAll()
        let barCount = 5
        let eqWidth = CGFloat(barCount) * 5.0
        let eqStartX = steerX - eqWidth - 8
        for i in 0..<barCount {
            let bar = CALayer()
            bar.frame = CGRect(x: eqStartX + CGFloat(i) * 5.0, y: (h - 14) * 0.5, width: 3.0, height: 6.0)
            bar.cornerRadius = 1.5
            bar.backgroundColor = currentPalette.blue.withAlphaComponent(0.85).cgColor
            root.addSublayer(bar)
            eqBars.append(bar)
        }

        let textX = 9 + badgeSize + 10
        let textW = max(90, eqStartX - textX - 8)
        captionField.frame = NSRect(x: textX, y: h * 0.47, width: textW, height: 18)
        captionField.font = NSFont.systemFont(ofSize: max(11, 12.5 * s), weight: .semibold)
        captionField.textColor = NSColor(srgbRed: 0.97, green: 0.96, blue: 1.00, alpha: 1.0)
        captionField.lineBreakMode = .byTruncatingTail
        view.addSubview(captionField)

        stepField.frame = NSRect(x: textX, y: 7, width: textW, height: 15)
        stepField.font = NSFont.monospacedSystemFont(ofSize: max(9.5, 10.5 * s), weight: .regular)
        stepField.textColor = NSColor(srgbRed: 0.72, green: 0.68, blue: 0.85, alpha: 0.95)
        stepField.lineBreakMode = .byTruncatingTail
        view.addSubview(stepField)

        pillPanel.contentView = view
        relayoutPillButtons()
        pillPanel.orderFrontRegardless()
    }

    /// [W14-02] Dynamically collapses `teachDoBtn` width to 0 when Teach Mode is inactive
    /// so `micBtn`, `steerField`, `eqBars`, and text fields reclaim the 46pt gap cleanly.
    private func relayoutPillButtons() {
        let s = currentScale
        let w = pillPanel.frame.width
        let h = pillPanel.frame.height
        let badgeSize = h - 14
        let btnH: CGFloat = round(26 * max(0.84, s))
        let btnY = (h - btnH) * 0.5
        let stopW: CGFloat = round(28 * s)
        let micW: CGFloat = round(30 * s)
        let textX = 9 + badgeSize + 8

        if compactPillMode {
            // [W36-UX] Minimal Skydive-style floating pill:
            // [Paw] [Status text] [Clean text input] [Mic/Talk] [Stop/Dismiss] [Compact Status Badge]
            pauseBtn.isHidden = true
            speedBtn.isHidden = true
            drawBtn.isHidden = true
            teachBtn.isHidden = true
            teachDoBtn.isHidden = true
            for bar in eqBars { bar.isHidden = true }

            let chipW: CGFloat = round(92 * s)
            let chipX = w - chipW - 10
            statusBadgeBg.frame = CGRect(x: chipX, y: (h - 22) * 0.5, width: chipW, height: 22)
            statusBadgeField.frame = NSRect(x: chipX + 16, y: (h - 16) * 0.5, width: chipW - 20, height: 15)
            statusDot.frame = CGRect(x: chipX + 7, y: (h - 6) * 0.5, width: 6, height: 6)

            let stopX = chipX - stopW - 6
            let micX = stopX - micW - 6
            stopBtn.frame = NSRect(x: stopX, y: btnY, width: stopW, height: btnH)
            stopBtn.toolTip = "Stop / Dismiss"
            micBtn.frame = NSRect(x: micX, y: btnY, width: micW, height: btnH)
            micDot.frame = CGRect(x: micX + micW - 6, y: btnY + btnH - 6, width: 6, height: 6)

            let steerW: CGFloat = round(176 * s)
            let steerX = micX - steerW - 6
            steerField.frame = NSRect(x: steerX, y: btnY, width: steerW, height: btnH)
            let sgBtnW: CGFloat = round(60 * s)
            safetyAllowBtn.frame = NSRect(x: steerX, y: btnY, width: sgBtnW, height: btnH)
            safetyCancelBtn.frame = NSRect(x: steerX + sgBtnW + 6, y: btnY, width: sgBtnW, height: btnH)

            let textW = max(64.0, steerX - textX - 8)
            captionField.frame = NSRect(x: textX, y: h * 0.46, width: textW, height: 17)
            stepField.frame = NSRect(x: textX, y: 6, width: textW, height: 14)
            return
        }

        pauseBtn.isHidden = false
        speedBtn.isHidden = false
        drawBtn.isHidden = false
        teachBtn.isHidden = false
        for bar in eqBars { bar.isHidden = false }

        let chipW: CGFloat = round(112 * s)
        let chipX = w - chipW - 12
        let pauseW: CGFloat = round(26 * s)
        let speedW: CGFloat = round(48 * s)
        let drawW: CGFloat = round(26 * s)
        let teachW: CGFloat = round(28 * s)
        let teachDoW: CGFloat = isTeachActive ? round(42 * s) : 0.0
        let teachDoGap: CGFloat = isTeachActive ? 4.0 : 0.0
        let stopX = chipX - stopW - 6
        let pauseX = stopX - pauseW - 5
        let speedX = pauseX - speedW - 5
        let drawX = speedX - drawW - 5
        let teachX = drawX - teachW - 5
        let teachDoX = teachX - teachDoW - teachDoGap
        let micX = teachDoX - micW - 5

        let eqWidth = CGFloat(eqBars.count) * 5.0
        let availForSteerAndText = (micX - 6) - (textX + 8 + eqWidth + 8)
        let desiredSteerW: CGFloat = round(130 * s)
        let minSteerW: CGFloat = round(76 * s)
        let steerW: CGFloat = max(minSteerW, min(desiredSteerW, availForSteerAndText - 90.0))
        let steerX = micX - steerW - 6

        teachDoBtn.frame = NSRect(x: teachDoX, y: btnY, width: teachDoW, height: btnH)
        teachDoBtn.isHidden = !isTeachActive
        micBtn.frame = NSRect(x: micX, y: btnY, width: micW, height: btnH)
        micDot.frame = CGRect(x: micX + micW - 6, y: btnY + btnH - 6, width: 6, height: 6)
        steerField.frame = NSRect(x: steerX, y: btnY, width: steerW, height: btnH)
        let sgBtnW: CGFloat = round(60 * s)
        safetyAllowBtn.frame = NSRect(x: steerX, y: btnY, width: sgBtnW, height: btnH)
        safetyCancelBtn.frame = NSRect(x: steerX + sgBtnW + 6, y: btnY, width: sgBtnW, height: btnH)

        let eqStartX = steerX - eqWidth - 8
        for (i, bar) in eqBars.enumerated() {
            bar.frame = CGRect(x: eqStartX + CGFloat(i) * 5.0, y: bar.frame.origin.y, width: 3.0, height: bar.frame.height)
        }
        let textW = max(48.0, eqStartX - textX - 8)
        captionField.frame = NSRect(x: textX, y: h * 0.47, width: textW, height: 18)
        stepField.frame = NSRect(x: textX, y: 7, width: textW, height: 15)
    }

    private func setupFxPanel(screenFrame sf: NSRect) {
        fxPanel = OverlayPanel(frame: sf)
        let view = DrawFxView(frame: NSRect(origin: .zero, size: sf.size))
        view.onDrawComplete = { [weak self] appKitRect in
            guard let self = self else { return }
            self.isDrawingMode = false
            self.fxPanel.ignoresMouseEvents = true
            self.drawBtn.layer?.backgroundColor = self.currentPalette.blue.withAlphaComponent(0.18).cgColor
            let screenRect = self.fxPanel.convertToScreen(appKitRect)
            let primaryH = NSScreen.screens.first?.frame.height ?? sf.height
            let cgX = Int(round(screenRect.origin.x))
            let cgY = Int(round(primaryH - screenRect.origin.y - screenRect.size.height))
            let cgW = max(1, Int(round(screenRect.size.width)))
            let cgH = max(1, Int(round(screenRect.size.height)))
            self.renderAnnotation([
                "shape": "rect",
                "x": cgX, "y": cgY, "w": cgW, "h": cgH,
                "text": "User Highlight",
                "ttl_ms": 6000
            ])
            self.emitCommand(["cmd": "draw_rect", "rect": [cgX, cgY, cgW, cgH], "text": "User highlighted region"])
            self.stepField.stringValue = "Highlighted [\(cgX),\(cgY) \(cgW)x\(cgH)]"
            self.scheduleHideIfAllowed()
        }
        fxDrawView = view
        guard let root = view.layer else { return }
        annotationLayer.frame = root.bounds
        root.addSublayer(annotationLayer)
        teachLayer.frame = root.bounds
        root.addSublayer(teachLayer)

        // Persistent pulsing target highlight circle/ring (outer dashed halo + inner crisp ring)
        targetRingOuter.fillColor = currentPalette.accent.withAlphaComponent(0.10).cgColor
        targetRingOuter.strokeColor = currentPalette.accent.withAlphaComponent(0.92).cgColor
        targetRingOuter.lineWidth = 4.5
        targetRingOuter.lineDashPattern = [13, 7]
        targetRingOuter.shadowColor = NSColor.black.cgColor
        targetRingOuter.shadowRadius = 3
        targetRingOuter.shadowOpacity = 0.85
        targetRingOuter.shadowOffset = .zero
        targetRingOuter.opacity = 0.0
        root.addSublayer(targetRingOuter)

        targetRingInner.fillColor = NSColor.clear.cgColor
        targetRingInner.strokeColor = currentPalette.mint.withAlphaComponent(0.95).cgColor
        targetRingInner.lineWidth = 3.0
        // Dark edges keep the rings readable on any page.
        targetRingInner.shadowColor = NSColor.black.cgColor
        targetRingInner.shadowRadius = 2
        targetRingInner.shadowOpacity = 0.9
        targetRingInner.shadowOffset = .zero
        targetRingInner.opacity = 0.0
        root.addSublayer(targetRingInner)

        floatingPaw = marksOnly ? makeAgentPointerLayer(color: currentPalette.blue) : makeCatPawLayer(size: 30, palette: currentPalette)
        floatingPaw.opacity = 0.0
        floatingPaw.position = CGPoint(x: sf.midX, y: sf.midY)
        root.addSublayer(floatingPaw)

        // Above open menus, so the pointer and click rings show on a menu item
        // too. The panel ignores the mouse, so nothing underneath is blocked.
        fxPanel.level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.popUpMenuWindow)) + 1)
        fxPanel.contentView = view
        fxPanel.orderFrontRegardless()
    }

    private func setupCalloutPanel() {
        calloutPanel = OverlayPanel(frame: NSRect(x: 100, y: 100, width: 240, height: 32))
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 240, height: 32))
        view.wantsLayer = true
        guard let root = view.layer else { return }

        calloutBg.frame = root.bounds.insetBy(dx: 1, dy: 1)
        calloutBg.cornerRadius = 15
        calloutBg.backgroundColor = NSColor(srgbRed: 0.08, green: 0.07, blue: 0.14, alpha: 0.92).cgColor
        calloutBg.borderColor = currentPalette.mint.withAlphaComponent(0.82).cgColor
        calloutBg.borderWidth = 1.4
        calloutBg.shadowColor = currentPalette.accent.cgColor
        calloutBg.shadowRadius = 8
        calloutBg.shadowOpacity = 0.5
        calloutBg.shadowOffset = .zero
        root.addSublayer(calloutBg)

        calloutDot.frame = CGRect(x: 10, y: 12, width: 8, height: 8)
        calloutDot.cornerRadius = 4
        calloutDot.backgroundColor = currentPalette.mint.cgColor
        root.addSublayer(calloutDot)

        calloutField.frame = NSRect(x: 24, y: 7, width: 204, height: 18)
        calloutField.font = NSFont.systemFont(ofSize: 15, weight: .semibold)
        calloutField.textColor = NSColor(srgbRed: 0.96, green: 0.97, blue: 1.0, alpha: 1.0)
        calloutField.lineBreakMode = .byTruncatingTail
        view.addSubview(calloutField)

        calloutPanel.contentView = view
        calloutPanel.orderFrontRegardless()
    }

    private func setupHudCardPanel() {
        hudCardPanel = OverlayPanel(frame: NSRect(x: 100, y: 100, width: 340, height: 120))
        hudCardPanel.ignoresMouseEvents = true
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 340, height: 120))
        view.wantsLayer = true
        guard let root = view.layer else { return }

        hudCardBg.frame = root.bounds.insetBy(dx: 1, dy: 1)
        hudCardBg.cornerRadius = 14
        hudCardBg.backgroundColor = NSColor(srgbRed: 0.07, green: 0.06, blue: 0.13, alpha: 0.93).cgColor
        hudCardBg.borderColor = currentPalette.accent.withAlphaComponent(0.85).cgColor
        hudCardBg.borderWidth = 1.5
        hudCardBg.shadowColor = NSColor.black.cgColor
        hudCardBg.shadowRadius = 14
        hudCardBg.shadowOpacity = 0.45
        hudCardBg.shadowOffset = .zero
        root.addSublayer(hudCardBg)

        hudCardTitle.frame = NSRect(x: 14, y: 88, width: 312, height: 20)
        hudCardTitle.font = NSFont.systemFont(ofSize: 13.0, weight: .bold)
        hudCardTitle.textColor = currentPalette.mint
        hudCardTitle.lineBreakMode = .byTruncatingTail
        view.addSubview(hudCardTitle)

        hudCardBody.frame = NSRect(x: 14, y: 12, width: 312, height: 72)
        hudCardBody.font = NSFont.systemFont(ofSize: 12.0, weight: .regular)
        hudCardBody.textColor = NSColor(srgbRed: 0.95, green: 0.96, blue: 1.0, alpha: 0.96)
        hudCardBody.maximumNumberOfLines = 6
        view.addSubview(hudCardBody)

        hudCardPanel.contentView = view
        hudCardPanel.alphaValue = 0.0
        hudCardPanel.orderFrontRegardless()
    }

    private func parseHexColor(_ raw: String) -> NSColor? {
        var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.unicodeScalars.first == UnicodeScalar(35) { s.removeFirst() }
        guard s.count == 6, let val = UInt32(s, radix: 16) else { return nil }
        let r = CGFloat((val >> 16) & 0xFF) / 255.0
        let g = CGFloat((val >> 8) & 0xFF) / 255.0
        let b = CGFloat(val & 0xFF) / 255.0
        return NSColor(calibratedRed: r, green: g, blue: b, alpha: 1.0)
    }

    private func renderHudCard(_ dict: [String: Any]) {
        hudCardTimer?.invalidate()
        hudCardTimer = nil
        let active = (dict["active"] as? Bool) ?? false
        if !active {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.2
                self.hudCardPanel.animator().alphaValue = 0.0
            }
            return
        }
        let title = (dict["title"] as? String) ?? "Gemini"
        let body = (dict["body"] as? String) ?? ""
        let ttlMs = (dict["ttl_ms"] as? NSNumber)?.doubleValue ?? 6000.0
        let accentName = ((dict["accent"] as? String) ?? "").lowercased()
        let accentColor: NSColor
        switch accentName {
        case "mint", "green", "success": accentColor = currentPalette.mint
        case "amber", "warn", "warning": accentColor = currentPalette.amber
        case "pink", "red", "error": accentColor = currentPalette.pink
        default: accentColor = currentPalette.accent
        }

        let cardW: CGFloat = 356
        hudCardBody.stringValue = body
        let measured = hudCardBody.cell?.cellSize(forBounds: NSRect(x: 0, y: 0, width: cardW - 28, height: 260)) ?? NSSize(width: cardW - 28, height: 20)
        let bodyH = max(20.0, min(220.0, ceil(measured.height) + 4.0))
        let cardH: CGFloat = 46.0 + bodyH

        var targetScreen = NSScreen.main ?? NSScreen.screens.first
        var anchorPt: CGPoint? = nil
        if let anchor = dict["anchor"] as? [NSNumber], anchor.count >= 2 {
            let pt = cgPointToAppKit(x: CGFloat(anchor[0].doubleValue), y: CGFloat(anchor[1].doubleValue))
            anchorPt = pt
            targetScreen = NSScreen.screens.first { $0.frame.contains(pt) } ?? NSScreen.main ?? NSScreen.screens.first
        }
        let vf = targetScreen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        var originX = vf.maxX - cardW - 22
        var originY = vf.maxY - cardH - 74
        if let pt = anchorPt {
            originX = max(vf.minX + 12, min(vf.maxX - cardW - 12, pt.x))
            originY = max(vf.minY + 12, min(vf.maxY - cardH - 12, pt.y - cardH))
        }
        hudCardPanel.setFrame(NSRect(x: originX, y: originY, width: cardW, height: cardH), display: true)
        if let v = hudCardPanel.contentView {
            v.frame = NSRect(x: 0, y: 0, width: cardW, height: cardH)
            hudCardBg.frame = v.bounds.insetBy(dx: 1, dy: 1)
            hudCardBg.borderColor = accentColor.withAlphaComponent(0.88).cgColor
            if let bgHex = dict["bg_color"] as? String, let bgCol = parseHexColor(bgHex) {
                hudCardBg.backgroundColor = bgCol.withAlphaComponent(0.92).cgColor
            } else {
                hudCardBg.backgroundColor = NSColor(calibratedRed: 0.08, green: 0.07, blue: 0.13, alpha: 0.90).cgColor
            }
            hudCardTitle.frame = NSRect(x: 14, y: cardH - 30, width: cardW - 28, height: 20)
            hudCardTitle.stringValue = title
            hudCardTitle.textColor = accentColor
            hudCardBody.frame = NSRect(x: 14, y: 12, width: cardW - 28, height: bodyH)
            if let fgHex = dict["text_color"] as? String, let fgCol = parseHexColor(fgHex) {
                hudCardBody.textColor = fgCol
            } else {
                hudCardBody.textColor = NSColor(calibratedWhite: 0.95, alpha: 0.94)
            }
        }
        hudCardPanel.orderFrontRegardless()
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.18
            self.hudCardPanel.animator().alphaValue = 1.0
        }
        let sec = max(1.0, min(60.0, ttlMs / 1000.0))
        hudCardTimer = Timer.scheduledTimer(withTimeInterval: sec, repeats: false) { [weak self] _ in
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.25
                self?.hudCardPanel.animator().alphaValue = 0.0
            }
        }
    }

    private func applyTheme(_ name: String) {
        currentPalette = Palette.forName(name)
        borderLayer.strokeColor = currentPalette.accent.withAlphaComponent(0.75).cgColor
        borderLayer.shadowColor = currentPalette.accent.cgColor
        if let customBg = customPillBgColor {
            pillBg.backgroundColor = customBg
        } else {
            pillBg.backgroundColor = NSColor(srgbRed: 0.07, green: 0.06, blue: 0.12, alpha: 0.94).cgColor
        }
        if let customFg = customCaptionFgColor {
            captionField.textColor = customFg
        } else {
            captionField.textColor = NSColor.white
        }
        pillBg.borderColor = currentPalette.accent.withAlphaComponent(0.75).cgColor
        pillBg.shadowColor = currentPalette.accent.cgColor
        pillPawBadge.backgroundColor = currentPalette.accent.withAlphaComponent(0.24).cgColor
        pillPawBadge.borderColor = currentPalette.pink.withAlphaComponent(0.75).cgColor
        targetRingOuter.fillColor = currentPalette.accent.withAlphaComponent(0.10).cgColor
        targetRingOuter.strokeColor = currentPalette.accent.withAlphaComponent(0.92).cgColor
        targetRingOuter.shadowColor = NSColor.black.cgColor
        targetRingInner.strokeColor = currentPalette.mint.withAlphaComponent(0.95).cgColor
        calloutBg.borderColor = currentPalette.mint.withAlphaComponent(0.82).cgColor
        calloutBg.shadowColor = currentPalette.accent.cgColor
        calloutDot.backgroundColor = currentPalette.mint.cgColor
        scanLayer.colors = [
            NSColor.clear.cgColor,
            currentPalette.blue.withAlphaComponent(0.24).cgColor,
            currentPalette.accent.withAlphaComponent(0.32).cgColor,
            NSColor.clear.cgColor
        ]
    }

    private func cgPointToAppKit(x: CGFloat, y: CGFloat) -> CGPoint {
        let primaryH = NSScreen.screens.first?.frame.height ?? 1080
        return CGPoint(x: x, y: primaryH - y)
    }

    private func cgPointToFxLocal(x: CGFloat, y: CGFloat) -> CGPoint {
        let globalPt = cgPointToAppKit(x: x, y: y)
        return CGPoint(x: globalPt.x - fxPanel.frame.origin.x, y: globalPt.y - fxPanel.frame.origin.y)
    }

    private func showTargetRing(at pt: CGPoint, radius: CGFloat, kind: String) {
        fxPanel.alphaValue = 1.0
        let r = max(28.0, min(96.0, radius))
        let outerD = r * 2.0
        let innerD = r * 1.15

        let ringCol: NSColor
        switch kind {
        case "error": ringCol = currentPalette.pink
        case "type": ringCol = currentPalette.blue
        case "scroll": ringCol = currentPalette.amber
        default: ringCol = currentPalette.mint
        }

        targetRingOuter.removeAllAnimations()
        targetRingInner.removeAllAnimations()

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        targetRingOuter.bounds = CGRect(x: 0, y: 0, width: outerD, height: outerD)
        targetRingOuter.position = pt
        targetRingOuter.path = CGPath(ellipseIn: targetRingOuter.bounds, transform: nil)
        targetRingOuter.strokeColor = ringCol.withAlphaComponent(0.92).cgColor
        targetRingOuter.fillColor = ringCol.withAlphaComponent(0.16).cgColor
        targetRingOuter.opacity = 1.0

        targetRingInner.bounds = CGRect(x: 0, y: 0, width: innerD, height: innerD)
        targetRingInner.position = pt
        targetRingInner.path = CGPath(ellipseIn: targetRingInner.bounds, transform: nil)
        targetRingInner.strokeColor = currentPalette.fur.withAlphaComponent(0.90).cgColor
        targetRingInner.opacity = 0.95
        CATransaction.commit()

        // Smooth 60fps breathing pulse + subtle dash rotation on the target highlight circle
        let pulse = CABasicAnimation(keyPath: "transform.scale")
        pulse.fromValue = 0.92
        pulse.toValue = 1.12
        pulse.duration = 0.65
        pulse.autoreverses = true
        pulse.repeatCount = 4
        pulse.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        targetRingOuter.add(pulse, forKey: "pulse")

        let spin = CABasicAnimation(keyPath: "transform.rotation.z")
        spin.fromValue = 0.0
        spin.toValue = CGFloat.pi * 2.0
        spin.duration = 3.2
        spin.repeatCount = 2
        targetRingOuter.add(spin, forKey: "spin")

        targetRingTimer?.invalidate()
        targetRingTimer = Timer.scheduledTimer(withTimeInterval: 2.4, repeats: false) { [weak self] _ in
            CATransaction.begin()
            CATransaction.setAnimationDuration(0.32)
            self?.targetRingOuter.opacity = 0.0
            self?.targetRingInner.opacity = 0.0
            CATransaction.commit()
        }
    }

    private func showFloatingCallout(text: String, near pt: CGPoint, radius: CGFloat) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let sf = (NSScreen.screens.first ?? NSScreen.main)?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)

        calloutField.stringValue = trimmed
        let measured = (trimmed as NSString).size(withAttributes: [.font: calloutField.font!]).width
        let w = max(110.0, min(380.0, ceil(measured) + 52.0))
        let h: CGFloat = 38.0

        // Clear of the ring at its largest pulse.
        let radius = max(28.0, radius) + 4.0
        var x = pt.x + radius + 12.0
        var y = pt.y - h * 0.5
        if x + w > sf.maxX - 12.0 {
            x = pt.x - radius - 12.0 - w
        }
        x = max(sf.minX + 12.0, min(sf.maxX - w - 12.0, x))
        y = max(sf.minY + 12.0, min(sf.maxY - h - 12.0, y))

        calloutPanel.setFrame(NSRect(x: x, y: y, width: w, height: h), display: false)
        if let view = calloutPanel.contentView {
            view.frame = NSRect(x: 0, y: 0, width: w, height: h)
            calloutBg.frame = view.bounds.insetBy(dx: 1, dy: 1)
            calloutBg.cornerRadius = (h - 2) * 0.5
            calloutDot.frame = CGRect(x: 14, y: (h - 10) * 0.5, width: 10, height: 10)
            calloutDot.cornerRadius = 5
            calloutField.frame = NSRect(x: 32, y: (h - 20) * 0.5, width: w - 42, height: 20)
        }

        calloutPanel.orderFrontRegardless()
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.14
            calloutPanel.animator().alphaValue = 1.0
        }

        calloutTimer?.invalidate()
        calloutTimer = Timer.scheduledTimer(withTimeInterval: 2.6, repeats: false) { [weak self] _ in
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.30
                self?.calloutPanel.animator().alphaValue = 0.0
            }
        }
    }

    private func updateStatusBadge(badge: String, state: String, kind: String) {
        let label = badge.isEmpty ? "ACTIVE" : badge
        statusBadgeField.stringValue = label

        let col: NSColor
        if state == "stopped" || label.lowercased().contains("stopped") || kind == "error" {
            col = currentPalette.pink
        } else if state == "paused" || label.lowercased().contains("takeover") || label.lowercased().contains("paused") {
            col = currentPalette.amber
        } else {
            col = currentPalette.mint
        }

        statusDot.backgroundColor = col.cgColor
        statusDot.shadowColor = col.cgColor
        statusBadgeBg.backgroundColor = col.withAlphaComponent(0.18).cgColor
        statusBadgeBg.borderColor = col.withAlphaComponent(0.84).cgColor
        statusBadgeField.textColor = col
    }

    private func triggerClickRipple(at pt: CGPoint, kind: String) {
        guard let root = fxPanel.contentView?.layer else { return }
        fxPanel.alphaValue = 1.0

        let ringColors: [NSColor] = (kind == "error")
            ? [currentPalette.pink, currentPalette.accent]
            : [currentPalette.pink, currentPalette.mint]

        for (idx, col) in ringColors.enumerated() {
            let ring = CAShapeLayer()
            let r: CGFloat = 18
            ring.bounds = CGRect(x: 0, y: 0, width: r * 2, height: r * 2)
            ring.position = pt
            ring.path = CGPath(ellipseIn: ring.bounds, transform: nil)
            ring.fillColor = NSColor.clear.cgColor
            ring.strokeColor = col.cgColor
            ring.lineWidth = idx == 0 ? 3.0 : 2.0
            root.addSublayer(ring)

            let delay = Double(idx) * 0.08
            let scaleAnim = CABasicAnimation(keyPath: "transform.scale")
            scaleAnim.fromValue = 0.25
            scaleAnim.toValue = idx == 0 ? 2.5 : 3.2
            scaleAnim.duration = 0.55
            scaleAnim.beginTime = CACurrentMediaTime() + delay
            scaleAnim.timingFunction = CAMediaTimingFunction(name: .easeOut)
            scaleAnim.fillMode = .forwards
            scaleAnim.isRemovedOnCompletion = false

            let fadeAnim = CABasicAnimation(keyPath: "opacity")
            fadeAnim.fromValue = 0.92
            fadeAnim.toValue = 0.0
            fadeAnim.duration = 0.55
            fadeAnim.beginTime = CACurrentMediaTime() + delay
            fadeAnim.timingFunction = CAMediaTimingFunction(name: .easeOut)
            fadeAnim.fillMode = .forwards
            fadeAnim.isRemovedOnCompletion = false

            ring.add(scaleAnim, forKey: "scale")
            ring.add(fadeAnim, forKey: "fade")

            DispatchQueue.main.asyncAfter(deadline: .now() + 0.72) {
                ring.removeFromSuperlayer()
            }
        }

        for i in 0..<6 {
            let angle = (CGFloat(i) / 6.0) * .pi * 2.0 + 0.3
            let dist: CGFloat = 34
            let target = CGPoint(x: pt.x + cos(angle) * dist, y: pt.y + sin(angle) * dist)

            let spark = CALayer()
            spark.bounds = CGRect(x: 0, y: 0, width: 6, height: 6)
            spark.cornerRadius = 3
            spark.position = pt
            spark.backgroundColor = (i % 2 == 0 ? currentPalette.accent : currentPalette.blue).cgColor
            root.addSublayer(spark)

            let posAnim = CABasicAnimation(keyPath: "position")
            posAnim.fromValue = pt
            posAnim.toValue = target
            posAnim.duration = 0.45
            posAnim.timingFunction = CAMediaTimingFunction(name: .easeOut)
            posAnim.fillMode = .forwards
            posAnim.isRemovedOnCompletion = false

            let opAnim = CABasicAnimation(keyPath: "opacity")
            opAnim.fromValue = 1.0
            opAnim.toValue = 0.0
            opAnim.duration = 0.45
            opAnim.fillMode = .forwards
            opAnim.isRemovedOnCompletion = false

            spark.add(posAnim, forKey: "pos")
            spark.add(opAnim, forKey: "op")

            DispatchQueue.main.asyncAfter(deadline: .now() + 0.55) {
                spark.removeFromSuperlayer()
            }
        }

        CATransaction.begin()
        CATransaction.setAnimationDuration(0.22)
        CATransaction.setAnimationTimingFunction(CAMediaTimingFunction(name: .easeOut))
        floatingPaw.opacity = marksOnly ? 1.0 : 0.95
        floatingPaw.position = marksOnly ? pt : CGPoint(x: pt.x + 22, y: pt.y - 22)
        CATransaction.commit()

        floatingPawTimer?.invalidate()
        // Its own pointer stays where it last worked, so "where" is never a guess.
        floatingPawTimer = Timer.scheduledTimer(withTimeInterval: marksOnly ? 12.0 : 2.0, repeats: false) { [weak self] _ in
            CATransaction.begin()
            CATransaction.setAnimationDuration(0.35)
            self?.floatingPaw.opacity = 0.0
            CATransaction.commit()
        }
    }

    private func triggerScanSweep() {
        let h = framePanel.frame.height
        scanLayer.removeAllAnimations()
        scanLayer.opacity = 0.95
        let anim = CABasicAnimation(keyPath: "position.y")
        anim.fromValue = h + 60
        anim.toValue = -60
        anim.duration = 0.72
        anim.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        scanLayer.add(anim, forKey: "sweep")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.75) { [weak self] in
            self?.scanLayer.opacity = 0.0
        }
    }

    private func animatePillPaw(kind: String) {
        pillPawBadge.removeAllAnimations()
        if kind == "error" {
            let shake = CAKeyframeAnimation(keyPath: "transform.translation.x")
            shake.values = [0, -5, 5, -3, 3, 0]
            shake.duration = 0.36
            pillPawBadge.add(shake, forKey: "shake")
        } else {
            let pop = CAKeyframeAnimation(keyPath: "transform.scale")
            pop.values = [1.0, 1.24, 0.90, 1.06, 1.0]
            pop.duration = 0.36
            pillPawBadge.add(pop, forKey: "pop")
        }
    }

    private func annotationColor(_ name: String?) -> NSColor {
        switch (name ?? "").lowercased() {
        case "pink", "red": return currentPalette.pink
        case "blue", "cyan": return currentPalette.blue
        case "amber", "yellow", "orange": return currentPalette.amber
        case "accent", "purple": return currentPalette.accent
        default: return currentPalette.mint
        }
    }

    private func rebuildSharedDimLayer() {
        let dimLayer = sharedDimLayer
        if dimCutouts.isEmpty {
            dimLayer.path = nil
            dimLayer.removeFromSuperlayer()
            return
        }
        let dimPath = CGMutablePath()
        dimPath.addRect(annotationLayer.bounds)
        for (_, entry) in dimCutouts {
            let cutout = entry.rect.insetBy(dx: -8, dy: -8)
            dimPath.addRoundedRect(in: cutout, cornerWidth: 12, cornerHeight: 12)
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        dimLayer.frame = annotationLayer.bounds
        dimLayer.transform = CATransform3DIdentity
        dimLayer.path = dimPath
        dimLayer.fillRule = .evenOdd
        dimLayer.fillColor = NSColor(srgbRed: 0.02, green: 0.02, blue: 0.05, alpha: 0.45).cgColor
        if dimLayer.superlayer !== annotationLayer {
            annotationLayer.insertSublayer(dimLayer, at: 0)
        }
        CATransaction.commit()
    }

    private func renderAnnotation(_ ann: [String: Any]) {
        let shape = ((ann["shape"] as? String) ?? "clear").lowercased()
        if shape == "clear" {
            if let clearTag = ann["clear_tag"] as? String, !clearTag.isEmpty {
                annotationLayer.sublayers?.filter { $0.name == clearTag }.forEach { $0.removeFromSuperlayer() }
                dimCutouts = dimCutouts.filter { $0.value.tag != clearTag }
                dimCutoutOrder.removeAll { dimCutouts[$0] == nil }
            } else {
                annotationLayer.sublayers?.forEach { $0.removeFromSuperlayer() }
                dimCutouts.removeAll()
                dimCutoutOrder.removeAll()
            }
            rebuildSharedDimLayer()
            return
        }
        let annTag = ann["tag"] as? String
        let replaceTag = (ann["replace_tag"] as? Bool) ?? false
        if let tag = annTag, !tag.isEmpty, replaceTag {
            annotationLayer.sublayers?.filter { $0.name == tag }.forEach { $0.removeFromSuperlayer() }
            dimCutouts = dimCutouts.filter { $0.value.tag != tag }
            dimCutoutOrder.removeAll { dimCutouts[$0] == nil }
            rebuildSharedDimLayer()
        }
        let col = annotationColor(ann["color"] as? String)
        let primaryH = NSScreen.screens.first?.frame.height ?? fxPanel.frame.height
        let x = CGFloat((ann["x"] as? NSNumber)?.doubleValue ?? 0.0)
        let y = CGFloat((ann["y"] as? NSNumber)?.doubleValue ?? 0.0)
        let w = CGFloat((ann["w"] as? NSNumber)?.doubleValue ?? 80.0)
        let h = CGFloat((ann["h"] as? NSNumber)?.doubleValue ?? 40.0)
        let x2 = CGFloat((ann["x2"] as? NSNumber)?.doubleValue ?? (x + 80.0))
        let y2 = CGFloat((ann["y2"] as? NSNumber)?.doubleValue ?? y)
        let r = CGFloat((ann["radius"] as? NSNumber)?.doubleValue ?? 28.0)
        let labelText = ann["text"] as? String
        let ttlMs = (ann["ttl_ms"] as? NSNumber)?.doubleValue ?? 0.0
        let dimBackground = (ann["dim_background"] as? Bool) ?? false
        let anchorTrack = (ann["anchor_track"] as? Bool) ?? false
        let anchorWinId = (ann["anchor_window_id"] as? NSNumber)?.uint32Value ?? 0
        let anchorOrigArr = ann["anchor_origin"] as? [NSNumber]

        let container = CALayer()
        container.frame = annotationLayer.bounds
        if let tag = annTag, !tag.isEmpty {
            container.name = tag
        }

        let basePt = cgPointToFxLocal(x: x, y: y)
        var labelOrigin = CGPoint(x: basePt.x, y: basePt.y + 8)
        var spotlightRect = CGRect(x: basePt.x - r, y: basePt.y - r, width: max(32, r * 2), height: max(32, r * 2))
        if shape == "rect" {
            spotlightRect = CGRect(
                x: x - fxPanel.frame.origin.x,
                y: (primaryH - y - h) - fxPanel.frame.origin.y,
                width: max(16, w),
                height: max(16, h)
            )
        } else if shape == "arrow" {
            let p2 = cgPointToFxLocal(x: x2, y: y2)
            spotlightRect = CGRect(x: p2.x - 32, y: p2.y - 32, width: 64, height: 64)
        }
        let dimCutoutKey: String? = dimBackground ? UUID().uuidString : nil
        if let key = dimCutoutKey {
            dimCutouts[key] = (tag: annTag ?? "", rect: spotlightRect)
            dimCutoutOrder.removeAll { $0 == key }
            dimCutoutOrder.append(key)
            while dimCutoutOrder.count > maxDimCutouts {
                let oldest = dimCutoutOrder.removeFirst()
                dimCutouts.removeValue(forKey: oldest)
            }
            rebuildSharedDimLayer()
        }
        if shape == "circle" {
            let pt = cgPointToFxLocal(x: x, y: y)
            let sh = CAShapeLayer()
            let rect = CGRect(x: pt.x - r, y: pt.y - r, width: r * 2, height: r * 2)
            sh.path = CGPath(ellipseIn: rect, transform: nil)
            sh.fillColor = col.withAlphaComponent(0.14).cgColor
            sh.strokeColor = col.cgColor
            sh.lineWidth = 2.8
            container.addSublayer(sh)
            labelOrigin = CGPoint(x: pt.x + r + 6, y: pt.y - 8)
        } else if shape == "callout" {
            let pt = cgPointToFxLocal(x: x, y: y)
            let dot = CAShapeLayer()
            dot.path = CGPath(ellipseIn: CGRect(x: pt.x - 5, y: pt.y - 5, width: 10, height: 10), transform: nil)
            dot.fillColor = col.cgColor
            container.addSublayer(dot)
            labelOrigin = CGPoint(x: pt.x + 12, y: pt.y + 8)
        } else if shape == "rect" {
            let rect = CGRect(
                x: x - fxPanel.frame.origin.x,
                y: (primaryH - y - h) - fxPanel.frame.origin.y,
                width: w,
                height: h
            )
            let sh = CAShapeLayer()
            sh.path = CGPath(roundedRect: rect, cornerWidth: 8, cornerHeight: 8, transform: nil)
            sh.fillColor = col.withAlphaComponent(0.12).cgColor
            sh.strokeColor = col.cgColor
            sh.lineWidth = 2.6
            container.addSublayer(sh)
            labelOrigin = CGPoint(x: rect.minX, y: rect.maxY + 4)
        } else if shape == "arrow" {
            let p1 = cgPointToFxLocal(x: x, y: y)
            let p2 = cgPointToFxLocal(x: x2, y: y2)
            let path = CGMutablePath()
            path.move(to: p1)
            path.addLine(to: p2)
            let angle = atan2(p2.y - p1.y, p2.x - p1.x)
            let headLen: CGFloat = 14.0
            path.move(to: p2)
            path.addLine(to: CGPoint(x: p2.x - headLen * cos(angle - 0.45), y: p2.y - headLen * sin(angle - 0.45)))
            path.move(to: p2)
            path.addLine(to: CGPoint(x: p2.x - headLen * cos(angle + 0.45), y: p2.y - headLen * sin(angle + 0.45)))
            let sh = CAShapeLayer()
            sh.path = path
            sh.strokeColor = col.cgColor
            sh.fillColor = NSColor.clear.cgColor
            sh.lineWidth = 3.0
            sh.lineCap = .round
            sh.lineJoin = .round
            container.addSublayer(sh)
            labelOrigin = CGPoint(x: (p1.x + p2.x) * 0.5, y: (p1.y + p2.y) * 0.5 + 8)
        } else if shape == "text" {
            let pt = cgPointToFxLocal(x: x, y: y)
            labelOrigin = pt
        }

        if let txt = labelText, !txt.isEmpty {
            let tl = CATextLayer()
            tl.string = " \(txt) "
            tl.fontSize = 12
            let globalLabelPt = CGPoint(
                x: labelOrigin.x + fxPanel.frame.origin.x,
                y: labelOrigin.y + fxPanel.frame.origin.y
            )
            tl.contentsScale = screenScale(forAppKitPoint: globalLabelPt)
            tl.foregroundColor = NSColor.white.cgColor
            tl.backgroundColor = NSColor(srgbRed: 0.08, green: 0.07, blue: 0.14, alpha: 0.90).cgColor
            tl.borderColor = col.cgColor
            tl.borderWidth = 1.2
            tl.cornerRadius = 6
            let tw = max(60, min(320, CGFloat(txt.count) * 7.6 + 18))
            tl.frame = CGRect(x: labelOrigin.x, y: labelOrigin.y, width: tw, height: 22)
            tl.alignmentMode = .center
            container.addSublayer(tl)
        }

        fxPanel.alphaValue = 1.0
        annotationLayer.addSublayer(container)

        var trackTimer: Timer? = nil
        if anchorTrack && anchorWinId > 0, let orig = anchorOrigArr, orig.count >= 2 {
            let origX = CGFloat(orig[0].doubleValue)
            let origY = CGFloat(orig[1].doubleValue)
            var missingWindowMisses = 0
            trackTimer = Timer.scheduledTimer(withTimeInterval: 0.06, repeats: true) { [weak self] timer in
                guard let self = self, container.superlayer != nil else {
                    timer.invalidate()
                    if let key = dimCutoutKey, let self = self {
                        self.dimCutouts.removeValue(forKey: key)
                        self.dimCutoutOrder.removeAll { $0 == key }
                        self.rebuildSharedDimLayer()
                    }
                    return
                }
                if let list = CGWindowListCopyWindowInfo([.optionIncludingWindow], CGWindowID(anchorWinId)) as? [[String: Any]],
                   let first = list.first,
                   let boundsDict = first[kCGWindowBounds as String] as? NSDictionary {
                    var wb = CGRect.zero
                    if CGRectMakeWithDictionaryRepresentation(boundsDict, &wb) {
                        missingWindowMisses = 0
                        let dx = wb.origin.x - origX
                        let dy = wb.origin.y - origY
                        CATransaction.begin()
                        CATransaction.setDisableActions(true)
                        container.transform = CATransform3DMakeTranslation(dx, -dy, 0)
                        CATransaction.commit()
                        if let key = dimCutoutKey, self.dimCutouts[key] != nil {
                            self.dimCutouts[key] = (tag: annTag ?? "", rect: spotlightRect.offsetBy(dx: dx, dy: -dy))
                            self.rebuildSharedDimLayer()
                        }
                        return
                    }
                }
                missingWindowMisses += 1
                if missingWindowMisses >= 3 {
                    timer.invalidate()
                    container.removeFromSuperlayer()
                    if let key = dimCutoutKey {
                        self.dimCutouts.removeValue(forKey: key)
                        self.dimCutoutOrder.removeAll { $0 == key }
                        self.rebuildSharedDimLayer()
                    }
                }
            }
        }

        if ttlMs > 0 {
            DispatchQueue.main.asyncAfter(deadline: .now() + (ttlMs / 1000.0)) { [weak self] in
                trackTimer?.invalidate()
                container.removeFromSuperlayer()
                if let key = dimCutoutKey, let self = self {
                    self.dimCutouts.removeValue(forKey: key)
                    self.dimCutoutOrder.removeAll { $0 == key }
                    self.rebuildSharedDimLayer()
                }
            }
        }
    }

    private func renderTeach(_ dict: [String: Any]) {
        teachLayer.sublayers?.forEach { $0.removeFromSuperlayer() }
        let active = (dict["active"] as? Bool) ?? false
        isTeachActive = active
        relayoutPillButtons()
        if !active {
            teachBtn.layer?.backgroundColor = currentPalette.mint.withAlphaComponent(0.18).cgColor
            scheduleHideIfAllowed()
            return
        }

        let primaryH = NSScreen.screens.first?.frame.height ?? fxPanel.frame.height
        let x = CGFloat((dict["x"] as? NSNumber)?.doubleValue ?? 100.0)
        let y = CGFloat((dict["y"] as? NSNumber)?.doubleValue ?? 100.0)
        let w = max(24.0, CGFloat((dict["w"] as? NSNumber)?.doubleValue ?? 88.0))
        let h = max(20.0, CGFloat((dict["h"] as? NSNumber)?.doubleValue ?? 36.0))
        let stepNum = (dict["step_num"] as? NSNumber)?.intValue ?? 1
        let totalSteps = max(1, (dict["total_steps"] as? NSNumber)?.intValue ?? 1)
        let label = (dict["label"] as? String) ?? "Target"

        let box = CGRect(
            x: x - fxPanel.frame.origin.x,
            y: (primaryH - y - h) - fxPanel.frame.origin.y,
            width: w,
            height: h
        )

        let container = CALayer()
        container.frame = teachLayer.bounds

        // 1. Animated pulsing outer halo + inner crisp rounded-rect
        let halo = CAShapeLayer()
        let haloBox = box.insetBy(dx: -5, dy: -5)
        halo.bounds = CGRect(origin: .zero, size: haloBox.size)
        halo.position = CGPoint(x: haloBox.midX, y: haloBox.midY)
        halo.path = CGPath(roundedRect: halo.bounds, cornerWidth: 12, cornerHeight: 12, transform: nil)
        halo.fillColor = currentPalette.mint.withAlphaComponent(0.10).cgColor
        halo.strokeColor = currentPalette.accent.withAlphaComponent(0.92).cgColor
        halo.lineWidth = 3.0
        halo.lineDashPattern = [7, 4]
        halo.shadowColor = currentPalette.mint.cgColor
        halo.shadowRadius = 12
        halo.shadowOpacity = 0.85
        halo.shadowOffset = .zero
        let pulse = CABasicAnimation(keyPath: "transform.scale")
        pulse.fromValue = 0.97
        pulse.toValue = 1.05
        pulse.duration = 0.72
        pulse.autoreverses = true
        pulse.repeatCount = .infinity
        pulse.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        halo.add(pulse, forKey: "teachPulse")
        container.addSublayer(halo)

        let inner = CAShapeLayer()
        inner.path = CGPath(roundedRect: box, cornerWidth: 8, cornerHeight: 8, transform: nil)
        inner.fillColor = currentPalette.mint.withAlphaComponent(0.14).cgColor
        inner.strokeColor = currentPalette.mint.cgColor
        inner.lineWidth = 2.6
        container.addSublayer(inner)

        // [W16-02] Determine containing NSScreen bounds in fxPanel local coordinates for top-edge flip & X clamp
        let boxCenterAppKit = CGPoint(x: box.midX + fxPanel.frame.origin.x, y: box.midY + fxPanel.frame.origin.y)
        let containingScreenFrame = NSScreen.screens.first(where: { $0.frame.contains(boxCenterAppKit) })?.frame ?? fxPanel.frame
        let screenLocalMinX = containingScreenFrame.minX - fxPanel.frame.origin.x
        let screenLocalMaxX = containingScreenFrame.maxX - fxPanel.frame.origin.x
        let screenLocalMinY = containingScreenFrame.minY - fxPanel.frame.origin.y
        let screenLocalMaxY = containingScreenFrame.maxY - fxPanel.frame.origin.y
        let flipBelow = (box.maxY + 42.0) > screenLocalMaxY

        // 2. Numbered step badge circle (auto-flips below near top edge, X-clamped to containing screen)
        let badgeDia: CGFloat = 24.0
        let badgeX = max(screenLocalMinX + 16.0, min(screenLocalMaxX - 16.0, box.minX - 4.0))
        let badgeY = flipBelow ? max(screenLocalMinY + 16.0, box.minY - 12.0) : min(screenLocalMaxY - 16.0, box.maxY + 4.0)
        let badgeCenter = CGPoint(x: badgeX, y: badgeY)
        let badgeBg = CAShapeLayer()
        let badgeRect = CGRect(x: badgeCenter.x - badgeDia * 0.5, y: badgeCenter.y - badgeDia * 0.5, width: badgeDia, height: badgeDia)
        badgeBg.path = CGPath(ellipseIn: badgeRect, transform: nil)
        badgeBg.fillColor = currentPalette.mint.cgColor
        badgeBg.strokeColor = NSColor(srgbRed: 0.08, green: 0.07, blue: 0.14, alpha: 1.0).cgColor
        badgeBg.lineWidth = 2.0
        container.addSublayer(badgeBg)

        let badgeTxt = CATextLayer()
        badgeTxt.string = "\(stepNum)"
        badgeTxt.fontSize = 12.5
        badgeTxt.contentsScale = screenScale(forAppKitPoint: CGPoint(x: badgeCenter.x + fxPanel.frame.origin.x, y: badgeCenter.y + fxPanel.frame.origin.y))
        badgeTxt.foregroundColor = NSColor(srgbRed: 0.06, green: 0.05, blue: 0.12, alpha: 1.0).cgColor
        badgeTxt.alignmentMode = .center
        badgeTxt.frame = CGRect(x: badgeRect.minX, y: badgeRect.minY + 3, width: badgeDia, height: 17)
        container.addSublayer(badgeTxt)

        // 3. Directional arrow pointing into target box (flips upward from below near top edge)
        let arrowX = max(screenLocalMinX + 16.0, min(screenLocalMaxX - 16.0, box.midX))
        let tip = flipBelow ? CGPoint(x: arrowX, y: box.minY - 6.0) : CGPoint(x: arrowX, y: box.maxY + 6.0)
        let tail = flipBelow ? CGPoint(x: arrowX, y: box.minY - 36.0) : CGPoint(x: arrowX, y: box.maxY + 36.0)
        let headDir: CGFloat = flipBelow ? -10.0 : 10.0
        let arrowPath = CGMutablePath()
        arrowPath.move(to: tail)
        arrowPath.addLine(to: tip)
        arrowPath.move(to: tip)
        arrowPath.addLine(to: CGPoint(x: tip.x - 8, y: tip.y + headDir))
        arrowPath.move(to: tip)
        arrowPath.addLine(to: CGPoint(x: tip.x + 8, y: tip.y + headDir))
        let arrow = CAShapeLayer()
        arrow.path = arrowPath
        arrow.strokeColor = currentPalette.mint.cgColor
        arrow.fillColor = NSColor.clear.cgColor
        arrow.lineWidth = 3.0
        arrow.lineCap = .round
        arrow.lineJoin = .round
        container.addSublayer(arrow)

        // 4. Instruction banner pill above (or below when flipped) arrow (+ optional [W24-02] coach_hint subtitle)
        let coachHint = ((dict["coach_hint"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let bannerTitle = " Step \(stepNum)/\(totalSteps) · \(label) "
        let bannerText = coachHint.isEmpty ? bannerTitle : "\(bannerTitle)\n \(coachHint) "
        let maxLineLen = max(bannerTitle.count, coachHint.count + 2)
        let bw = max(120.0, min(420.0, CGFloat(maxLineLen) * 7.6 + 24.0))
        let bh: CGFloat = coachHint.isEmpty ? 26.0 : 44.0
        let bx = max(screenLocalMinX + 16.0, min(screenLocalMaxX - bw - 16.0, box.midX - bw * 0.5))
        let by = flipBelow
            ? max(screenLocalMinY + 14.0, tail.y - bh - 6.0)
            : min(screenLocalMaxY - bh - 14.0, tail.y + 6.0)
        let banner = CATextLayer()
        banner.string = bannerText
        banner.fontSize = 12.0
        banner.isWrapped = !coachHint.isEmpty
        banner.contentsScale = screenScale(forAppKitPoint: CGPoint(x: bx + fxPanel.frame.origin.x, y: by + fxPanel.frame.origin.y))
        banner.foregroundColor = NSColor.white.cgColor
        banner.backgroundColor = NSColor(srgbRed: 0.08, green: 0.07, blue: 0.16, alpha: 0.94).cgColor
        banner.borderColor = currentPalette.mint.cgColor
        banner.borderWidth = 1.5
        banner.cornerRadius = 8.0
        banner.alignmentMode = .center
        banner.frame = CGRect(x: bx, y: by, width: bw, height: bh)
        container.addSublayer(banner)

        teachLayer.addSublayer(container)
        fxPanel.alphaValue = 1.0
        teachBtn.layer?.backgroundColor = currentPalette.mint.withAlphaComponent(0.45).cgColor
        stepField.stringValue = coachHint.isEmpty ? "🎓 Step \(stepNum)/\(totalSteps): \(label)" : "🎓 \(stepNum)/\(totalSteps): \(label) - \(coachHint)"
        hideTimer?.invalidate()
    }

    private func handleEvent(_ dict: [String: Any]) {
        let kind = (dict["kind"] as? String) ?? "scan"
        if kind == "quit" {
            voiceDaemon.stop()
            NSApp.terminate(nil)
            return
        }
        if kind == "mic" {
            let active = (dict["active"] as? Bool) ?? false
            setMicActive(active)
            return
        }
        if kind == "speed_sync" {
            if let mode = dict["cursor_mode"] as? String, !mode.isEmpty {
                currentCursorMode = mode.lowercased()
                speedBtn.title = currentCursorMode.uppercased()
            }
            return
        }
        if kind == "caption_style" {
            let preset = (dict["preset"] as? String)?.lowercased() ?? ""
            if preset == "default" {
                customPillBgColor = nil
                customCaptionFgColor = nil
                pillBg.backgroundColor = NSColor(srgbRed: 0.07, green: 0.06, blue: 0.12, alpha: 0.94).cgColor
                captionField.textColor = NSColor.white
            }
            if let fgHex = dict["fg_hex"] as? String, let fgColor = parseHexColor(fgHex) {
                captionField.textColor = fgColor
                if preset != "default" {
                    customCaptionFgColor = fgColor
                }
            }
            if let bgHex = dict["bg_hex"] as? String, let bgColor = parseHexColor(bgHex) {
                let cgBg = bgColor.withAlphaComponent(0.94).cgColor
                pillBg.backgroundColor = cgBg
                if preset != "default" {
                    customPillBgColor = cgBg
                }
            }
            return
        }
        if kind == "speaking_duck" || kind == "speak_notice" {
            let ms = (dict["ms"] as? NSNumber)?.intValue ?? 600
            emitSpeakingDuck(ms)
            if (dict["beep"] as? Bool) == true {
                NSSound.beep()
            }
            return
        }
        if kind == "voice_config" {
            let thresh = Float((dict["vad_rms_threshold"] as? NSNumber)?.doubleValue ?? 0.015)
            let hangMs = (dict["silence_hangover_ms"] as? NSNumber)?.doubleValue ?? 1800.0
            let mode = (dict["mode"] as? String) ?? "vad"
            let pttHeld = (dict["ptt_held"] as? Bool) ?? false
            voiceDaemon.configureVad(
                threshold: thresh,
                hangoverMs: hangMs,
                enabled: mode != "ptt",
                pttMode: mode == "ptt",
                pttHeld: pttHeld
            )
            return
        }
        if kind == "move_pill" {
            let xVal = (dict["x"] as? NSNumber).map { CGFloat($0.doubleValue) }
            let yVal = (dict["y"] as? NSNumber).map { CGFloat($0.doubleValue) }
            let anchor = dict["anchor"] as? String
            let force = (dict["force"] as? Bool) ?? false
            var avoid: CGRect? = nil
            if let arr = dict["avoid_rect"] as? [NSNumber], arr.count == 4 {
                let primaryH = NSScreen.screens.first?.frame.height ?? 1080
                let rx = CGFloat(arr[0].doubleValue)
                let ry = CGFloat(arr[1].doubleValue)
                let rw = CGFloat(arr[2].doubleValue)
                let rh = CGFloat(arr[3].doubleValue)
                avoid = CGRect(x: rx, y: primaryH - ry - rh, width: rw, height: rh)
            }
            movePill(x: xVal, y: yVal, anchor: anchor, avoidRect: avoid, force: force)
            return
        }
        if kind == "annotate", let ann = dict["annotation"] as? [String: Any] {
            if let ax = (ann["x"] as? NSNumber)?.doubleValue,
               let ay = (ann["y"] as? NSNumber)?.doubleValue {
                let aw = max(40.0, (ann["w"] as? NSNumber)?.doubleValue ?? 80.0)
                let ah = max(32.0, (ann["h"] as? NSNumber)?.doubleValue ?? 60.0)
                let primaryH = NSScreen.screens.first?.frame.height ?? 1080
                dodgePillIfOverlapping(appKitRect: CGRect(x: CGFloat(ax), y: primaryH - CGFloat(ay) - CGFloat(ah), width: CGFloat(aw), height: CGFloat(ah)))
            }
            renderAnnotation(ann)
            return
        }
        if kind == "teach" {
            renderTeach(dict)
            return
        }
        if kind == "hud_card" {
            renderHudCard(dict)
            return
        }
        if kind == "safety_gate" {
            let active = (dict["active"] as? Bool) ?? false
            if active {
                let ak = (dict["action_kind"] as? String) ?? "Action"
                let lbl = (dict["label"] as? String) ?? ""
                let mode = (dict["mode"] as? String) ?? "confirm"
                let isCountdown = (mode == "countdown")
                let tms = (dict["timeout_ms"] as? NSNumber)?.doubleValue ?? 3500.0
                let remMs = (dict["remaining_ms"] as? NSNumber)?.doubleValue ?? tms
                activeSafetyGateId = (dict["id"] as? NSNumber)?.int64Value ?? 0
                safetyGateTotalSecs = max(0.1, tms / 1000.0)
                safetyGateDeadline = Date().addingTimeInterval(max(0.0, remMs / 1000.0))
                let maxBarW = max(24.0, pillBg.bounds.width - 36.0)
                if isCountdown {
                    captionField.stringValue = "Auto-running: \(ak) '\(lbl)'"
                    stepField.stringValue = String(format: "Executing in %.1fs · Move mouse / Esc to BRAKE", remMs / 1000.0)
                    safetyAllowBtn.title = "Run Now"
                    safetyCancelBtn.title = "BRAKE"
                    updateStatusBadge(badge: "BRAKE", state: "stopped", kind: "safety_gate")
                    let frac = min(1.0, max(0.0, (remMs / 1000.0) / safetyGateTotalSecs))
                    CATransaction.begin()
                    CATransaction.setDisableActions(true)
                    safetyProgressLayer.isHidden = false
                    safetyProgressLayer.frame = CGRect(x: 18, y: 2, width: maxBarW * CGFloat(frac), height: 3)
                    CATransaction.commit()
                } else {
                    captionField.stringValue = "Review: \(ak) '\(lbl)'"
                    stepField.stringValue = String(format: "%.1fs · Allow / Cancel or Esc", remMs / 1000.0)
                    safetyAllowBtn.title = "Allow"
                    safetyCancelBtn.title = "Cancel"
                    updateStatusBadge(badge: "REVIEW", state: "paused", kind: "safety_gate")
                    CATransaction.begin()
                    CATransaction.setDisableActions(true)
                    safetyProgressLayer.isHidden = true
                    CATransaction.commit()
                }
                steerField.isHidden = true
                safetyAllowBtn.isEnabled = true
                safetyCancelBtn.isEnabled = true
                safetyAllowBtn.isHidden = false
                safetyCancelBtn.isHidden = false
                emitSpeakingDuck(450)
                hideTimer?.invalidate()
                pillPanel.alphaValue = 1.0
                pillPanel.orderFrontRegardless()
                safetyGateTimer?.invalidate()
                safetyGateTimer = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { [weak self] t in
                    guard let self = self, let dl = self.safetyGateDeadline else {
                        t.invalidate()
                        return
                    }
                    let rem = max(0.0, dl.timeIntervalSinceNow)
                    if isCountdown {
                        self.stepField.stringValue = String(format: "Executing in %.1fs · Move mouse / Esc to BRAKE", rem)
                        let frac = min(1.0, max(0.0, rem / max(0.1, self.safetyGateTotalSecs)))
                        let bw = max(24.0, self.pillBg.bounds.width - 36.0)
                        CATransaction.begin()
                        CATransaction.setDisableActions(true)
                        self.safetyProgressLayer.frame = CGRect(x: 18, y: 2, width: bw * CGFloat(frac), height: 3)
                        CATransaction.commit()
                    } else {
                        self.stepField.stringValue = String(format: "%.1fs · Allow / Cancel or Esc", rem)
                    }
                    if rem <= 0.0 {
                        t.invalidate()
                    }
                }
            } else {
                clearSafetyGatePill()
            }
            return
        }
        if let cmdStr = dict["cmd"] as? String {
            if cmdStr == "pill_summon" {
                summonMinimalPill(focusInput: (dict["focus"] as? Bool) ?? false)
                return
            } else if cmdStr == "pill_dismiss" {
                pillDismissed = true
                endSteerFocus(restoreApp: true)
                NSAnimationContext.runAnimationGroup { ctx in
                    ctx.duration = 0.16
                    self.pillPanel.animator().alphaValue = 0.0
                }
                return
            } else if cmdStr == "pill_sticky" {
                pillSticky = (dict["sticky"] as? Bool) ?? true
                if pillSticky && !pillDismissed {
                    hideTimer?.invalidate()
                    pillPanel.alphaValue = 1.0
                    pillPanel.orderFrontRegardless()
                }
                return
            }
        }
        if let stickyVal = dict["sticky"] as? Bool {
            pillSticky = stickyVal
        }
        if let theme = dict["theme"] as? String {
            applyTheme(theme)
        }
        let caption = (dict["caption"] as? String) ?? "Gemini is working"
        let step = (dict["step"] as? String) ?? ""
        let state = (dict["state"] as? String) ?? currentState
        let prevState = currentState
        currentState = state
        // [W38-01] Only clear pillDismissed when transitioning into a new active run, never on passive/idle updates.
        if state == "running" && prevState != "running" {
            pillDismissed = false
        }
        pauseBtn.title = (state == "running") ? "⏸" : "▶"
        if let cm = dict["cursor_mode"] as? String, !cm.isEmpty {
            currentCursorMode = cm.lowercased()
            speedBtn.title = currentCursorMode.uppercased()
        }
        let badge = (dict["badge"] as? String) ?? (state == "paused" ? "User Takeover" : (state == "stopped" ? "Stopped (Esc×2)" : "ACTIVE"))

        // Wave 15 [W15-01]: Never clobber an active SafetyGate REVIEW pill with background Msg::Event updates.
        if activeSafetyGateId == 0 {
            captionField.stringValue = caption.isEmpty ? "Gemini is working" : caption
            stepField.stringValue = step.isEmpty ? kind.capitalized : step
            updateStatusBadge(badge: badge, state: state, kind: kind)
        }

        if let eq = dict["eq"] as? [NSNumber] {
            let maxV = max(1.0, eq.map { $0.doubleValue }.max() ?? 1.0)
            for (i, bar) in eqBars.enumerated() {
                let raw = i < eq.count ? eq[i].doubleValue : 0.0
                let frac = max(0.22, min(1.0, CGFloat(raw / maxV)))
                let bh = 5.0 + frac * 15.0
                var f = bar.frame
                f.size.height = bh
                f.origin.y = (pillPanel.frame.height - bh) * 0.5
                bar.frame = f
                bar.backgroundColor = (i % 2 == 0 ? currentPalette.accent : currentPalette.blue).withAlphaComponent(0.88).cgColor
            }
        }

        // Show panels smoothly without stealing focus (respect user-dismissed pill on passive updates)
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.16
            framePanel.animator().alphaValue = pillDismissed || marksOnly ? 0.0 : 1.0
            if !pillDismissed {
                pillPanel.animator().alphaValue = 1.0
            }
        }
        animatePillPaw(kind: kind)

        if let rectArr = dict["rect"] as? [NSNumber], rectArr.count == 4 {
            let rx = CGFloat(rectArr[0].doubleValue)
            let ry = CGFloat(rectArr[1].doubleValue)
            let rw = CGFloat(rectArr[2].doubleValue)
            let rh = CGFloat(rectArr[3].doubleValue)
            let primaryH = NSScreen.screens.first?.frame.height ?? 1080
            let box = CGRect(x: rx, y: primaryH - ry - rh, width: rw, height: rh)
            highlightLayer.path = CGPath(roundedRect: box, cornerWidth: 10, cornerHeight: 10, transform: nil)
            highlightLayer.opacity = 1.0
        } else {
            highlightLayer.opacity = 0.0
        }

        if kind == "scan" {
            triggerScanSweep()
        }

        let ringRadius = CGFloat((dict["ring_radius"] as? NSNumber)?.doubleValue ?? 24.0)
        if let xn = dict["x"] as? NSNumber, let yn = dict["y"] as? NSNumber {
            let globalPt = cgPointToAppKit(x: CGFloat(xn.doubleValue), y: CGFloat(yn.doubleValue))
            let fxPt = cgPointToFxLocal(x: CGFloat(xn.doubleValue), y: CGFloat(yn.doubleValue))
            dodgePillIfOverlapping(appKitRect: CGRect(x: globalPt.x - ringRadius, y: globalPt.y - ringRadius, width: ringRadius * 2, height: ringRadius * 2))
            if !marksOnly { showTargetRing(at: fxPt, radius: ringRadius, kind: kind) }
            triggerClickRipple(at: fxPt, kind: kind)
            if !marksOnly, let callout = dict["callout"] as? String, !callout.isEmpty {
                showFloatingCallout(text: callout, near: globalPt, radius: ringRadius)
            }
        } else if !marksOnly, let callout = dict["callout"] as? String, !callout.isEmpty {
            // Anchor floating callout right under the top-center status pill when no (x,y) is given
            let anchor = CGPoint(x: pillPanel.frame.midX - 60, y: pillPanel.frame.minY - 24)
            showFloatingCallout(text: callout, near: anchor, radius: 12)
        }

        if activeSafetyGateId == 0 {
            scheduleHideIfAllowed()
        }
    }

    private func startStdinReader() {
        DispatchQueue.global(qos: .userInteractive).async { [weak self] in
            while let line = readLine(strippingNewline: true) {
                guard let data = line.data(using: .utf8),
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                    continue
                }
                DispatchQueue.main.async {
                    self?.handleEvent(obj)
                }
            }
            DispatchQueue.main.async {
                NSApp.terminate(nil)
            }
        }
    }
}

let app = NSApplication.shared
let delegate = OverlayController()
app.delegate = delegate
app.run()
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outside_agent_never_draws_a_second_pill_over_the_app() {
        let shipped = Path::new("/Applications/CircuitPaw Pilot.app/Contents/MacOS/PilotMarks");
        let built = Path::new("/tmp/cache/mac-mcp-overlay-1a2b");
        assert!(super::marks_only(shipped, false));
        assert!(super::marks_only(built, true));
        assert!(!super::marks_only(built, false));
    }

    #[test]
    fn serialize_event_contains_all_fields() {
        let ev = OverlayEvent {
            kind: ActionKind::Click,
            target_hwnd: None,
            point: Some((640, 360)),
            caption: "Clicking Submit".into(),
            step: "Click (640,360)".into(),
            next_step: Some("Wait for confirmation".into()),
            highlight_rect: Some((600, 340, 120, 40)),
            theme_override: Some("sakura".into()),
        };
        let mut spark = [0.0f32; 24];
        spark[23] = 0.85;
        let json_str = serialize_event_json(&ev, "halftone", 0.85, RunState::Running, &spark);
        let v: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(v["kind"], "click");
        assert_eq!(v["x"], 640);
        assert_eq!(v["y"], 360);
        assert_eq!(v["theme"], "sakura");
        assert_eq!(v["state"], "running");
        assert_eq!(v["badge"], "ACTIVE");
        assert_eq!(v["ring_radius"], 24.0);
        assert_eq!(v["callout"], "Clicking Submit");
        assert_eq!(v["caption"], "Clicking Submit");
        assert_eq!(v["rect"], serde_json::json!([600, 340, 120, 40]));
        assert_eq!(v["eq"].as_array().unwrap().len(), 8);
    }

    #[test]
    fn serialize_rich_event_supports_custom_ring_callout_and_badges() {
        let spark = [0.0f32; 24];
        let rev = RichOverlayEvent {
            base: OverlayEvent::simple(
                ActionKind::Window,
                None,
                Some((500, 300)),
                "User Takeover".into(),
                "Manual input detected".into(),
            ),
            ring_radius: Some(36.0),
            callout: Some("Yielded to user cursor".into()),
            status_badge: Some("User Takeover".into()),
        };
        let s = serialize_rich_event_json(&rev, "neon", 0.9, RunState::Paused, &spark);
        let v: serde_json::Value = serde_json::from_str(&s).expect("valid json");
        assert_eq!(v["badge"], "User Takeover");
        assert_eq!(v["callout"], "Yielded to user cursor");
        assert_eq!(v["ring_radius"], 36.0);
        assert_eq!(v["state"], "paused");

        let stopped = RichOverlayEvent {
            base: OverlayEvent::simple(
                ActionKind::Error,
                None,
                None,
                "Stopped (Esc×2)".into(),
                "Kill switch".into(),
            ),
            ring_radius: None,
            callout: None,
            status_badge: Some("Stopped (Esc×2)".into()),
        };
        let s2 = serialize_rich_event_json(&stopped, "halftone", 0.85, RunState::Stopped, &spark);
        let v2: serde_json::Value = serde_json::from_str(&s2).expect("valid json");
        assert_eq!(v2["badge"], "Stopped (Esc×2)");
        assert_eq!(v2["state"], "stopped");
    }

    #[test]
    fn source_hash_is_stable_16_hex_chars() {
        let h1 = helper_source_hash();
        let h2 = helper_source_hash();
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn disabled_handle_notify_is_noop_and_sub_microsecond() {
        let h = OverlayHandle::disabled();
        assert!(!h.is_enabled());
        let t0 = Instant::now();
        for i in 0..1000 {
            h.notify(OverlayEvent::simple(
                ActionKind::Click,
                None,
                Some((i, i)),
                "Click".into(),
                "step".into(),
            ));
        }
        assert!(t0.elapsed() < Duration::from_millis(crate::util::time_limit(5) as u64));
    }

    #[test]
    fn enabled_handle_notify_is_non_blocking_under_1ms() {
        let ctrl = AgentControl::new("halftone");
        let (tx, _rx) = mpsc::sync_channel::<Msg>(CHANNEL_CAPACITY);
        let h = OverlayHandle { tx: Some(tx) };
        // The best of three batches: one pause of a loaded shared runner lands in
        // one batch, while a notify that really blocks would slow all three.
        let elapsed = (0..3)
            .map(|_| {
                let t0 = Instant::now();
                for i in 0..200 {
                    h.notify(OverlayEvent::simple(
                        ActionKind::Click,
                        None,
                        Some((100 + i, 200)),
                        "Clicking".into(),
                        format!("Click #{i}"),
                    ));
                }
                t0.elapsed()
            })
            .min()
            .unwrap();
        assert!(
            elapsed.as_micros() < crate::util::one_sample_limit_us(1000),
            "200 fire-and-forget notify calls took {:?} at best (expected <1ms)",
            elapsed
        );
        let _ = ctrl;
    }

    #[test]
    fn helper_compiles_with_swiftc() {
        let bin = ensure_helper_binary().expect("mac-mcp-overlay Swift helper should compile cleanly");
        assert!(is_executable(&bin), "compiled helper must be executable: {}", bin.display());
    }

    #[test]
    fn live_helper_initializes_animates_and_exits_cleanly() {
        if !has_gui_session() {
            eprintln!("skipping live GUI overlay test (no Aqua session)");
            return;
        }
        let bin = ensure_helper_binary().expect("compile helper");
        let mut child = Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mac-mcp-overlay");

        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let mut reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        reader.read_line(&mut ready_line).expect("read ready line");
        let ready: serde_json::Value =
            serde_json::from_str(ready_line.trim()).expect("valid ready json");
        assert_eq!(ready["ready"], true);

        let spark = [0.0f32; 24];
        let events = [
            RichOverlayEvent {
                base: OverlayEvent::simple(
                    ActionKind::Scan,
                    None,
                    None,
                    "Scanning (Snapshot)...".into(),
                    "Snapshot running".into(),
                ),
                ring_radius: None,
                callout: None,
                status_badge: Some("ACTIVE".into()),
            },
            RichOverlayEvent {
                base: OverlayEvent::simple(
                    ActionKind::Click,
                    None,
                    Some((520, 340)),
                    "Clicking Submit".into(),
                    "Click (520,340)".into(),
                ),
                ring_radius: Some(30.0),
                callout: Some("Target: Submit Button".into()),
                status_badge: Some("ACTIVE".into()),
            },
            RichOverlayEvent {
                base: OverlayEvent::simple(
                    ActionKind::Window,
                    None,
                    Some((520, 340)),
                    "User Takeover".into(),
                    "Paused for user input".into(),
                ),
                ring_radius: Some(26.0),
                callout: Some("User Takeover — Yielded".into()),
                status_badge: Some("User Takeover".into()),
            },
            RichOverlayEvent {
                base: OverlayEvent::simple(
                    ActionKind::Error,
                    None,
                    None,
                    "Stopped (Esc×2)".into(),
                    "Global kill switch".into(),
                ),
                ring_radius: None,
                callout: None,
                status_badge: Some("Stopped (Esc×2)".into()),
            },
        ];

        for (idx, ev) in events.iter().enumerate() {
            let st = match idx {
                2 => RunState::Paused,
                3 => RunState::Stopped,
                _ => RunState::Running,
            };
            let line = serialize_rich_event_json(ev, "halftone", 0.85, st, &spark);
            let t0 = Instant::now();
            writeln!(stdin, "{line}").expect("write event");
            stdin.flush().expect("flush");
            assert!(t0.elapsed() < Duration::from_millis(crate::util::time_limit(5) as u64));
            std::thread::sleep(Duration::from_millis(180));
        }

        assert!(
            matches!(child.try_wait(), Ok(None)),
            "overlay helper exited unexpectedly during animation"
        );

        writeln!(stdin, "{{\"kind\":\"quit\"}}").expect("write quit");
        let _ = stdin.flush();
        drop(stdin);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut exited = false;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                assert!(status.success(), "overlay helper exited with {status}");
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        if !exited {
            let _ = child.kill();
            panic!("overlay helper did not exit cleanly after quit/EOF");
        }
    }

    #[test]
    fn handle_overlay_command_dispatches_pause_stop_steer_draw_and_speed() {
        let ctrl = AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();

        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"pause"}"#).as_deref(),
            Some("pause")
        );
        assert_eq!(ctrl.state(), RunState::Paused);

        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"stop"}"#).as_deref(),
            Some("stop")
        );
        assert_eq!(ctrl.state(), RunState::Stopped);
        assert!(flag.is_aborted());

        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"resume"}"#).as_deref(),
            Some("resume")
        );
        assert_eq!(ctrl.state(), RunState::Running);
        assert!(!flag.is_aborted());

        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"steer","text":"Use dark mode"}"#).as_deref(),
            Some("steer")
        );
        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"draw_rect","rect":[10,20,300,150],"text":"Target box"}"#).as_deref(),
            Some("draw_rect")
        );
        let dirs = ctrl.drain_steer();
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].text, "Use dark mode");
        assert_eq!(dirs[0].source, "overlay");
        assert_eq!(dirs[1].rect, Some([10, 20, 300, 150]));
        assert_eq!(dirs[1].source, "annotation");

        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"speed","cursor_mode":"glide","cursor_glide_ms":180}"#).as_deref(),
            Some("speed")
        );
        assert_eq!(crate::mac::input::current_glide_mode(), crate::mac::input::CursorGlideMode::Glide);
        assert_eq!(crate::mac::input::current_glide_base_ms(), 180);
        // Restore default warp mode so other tests stay clean
        crate::mac::input::configure_cursor_glide("warp", 220);
    }

    #[test]
    fn serialize_annotation_json_supports_shapes_and_ttl() {
        let ann = AnnotationSpec {
            shape: "arrow".into(),
            x: 100.0,
            y: 200.0,
            w: 0.0,
            h: 0.0,
            x2: 350.0,
            y2: 260.0,
            radius: 0.0,
            text: Some("Click here".into()),
            color: Some("mint".into()),
            ttl_ms: Some(3000),
            tag: None,
            clear_tag: None,
            replace_tag: false,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        };
        let s = serialize_annotation_json(&ann);
        let v: serde_json::Value = serde_json::from_str(&s).expect("valid json");
        assert_eq!(v["kind"], "annotate");
        assert_eq!(v["annotation"]["shape"], "arrow");
        assert_eq!(v["annotation"]["x2"], 350.0);
        assert_eq!(v["annotation"]["ttl_ms"], 3000);
    }

    #[test]
    fn unix_socket_ipc_round_trip_with_0600_permissions() {
        use std::os::unix::net::UnixStream;
        let ctrl = AgentControl::new("halftone");
        let tmp = std::env::temp_dir().join(format!("mac-mcp-test-overlay-{}.sock", std::process::id()));
        let bound = bind_overlay_socket(&tmp, ctrl.clone()).expect("bind socket");
        let mode = std::fs::metadata(&bound).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "overlay.sock must be 0600");

        let mut stream = UnixStream::connect(&bound).expect("connect overlay.sock");
        writeln!(stream, r#"{{"cmd":"steer","text":"Socket steer ok"}}"#).expect("write steer");
        stream.flush().expect("flush");
        drop(stream);

        let deadline = Instant::now() + Duration::from_secs(1);
        while ctrl.pending_steer_count() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let dirs = ctrl.drain_steer();
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].text, "Socket steer ok");
        let _ = std::fs::remove_file(&bound);
    }

    #[test]
    fn test_overlay_single_fire_dedup_and_swift_invariants() {
        // Verify Swift source enforces single-fire socket transport, SO_NOSIGPIPE, and multi-monitor/Retina accuracy.
        assert!(OVERLAY_SWIFT.contains("SO_NOSIGPIPE"));
        assert!(OVERLAY_SWIFT.contains("if let client = sockClient, client.sendLine(line) {"));
        assert!(OVERLAY_SWIFT.contains("fxPanel.convertToScreen(appKitRect)"));
        assert!(OVERLAY_SWIFT.contains("didChangeScreenParametersNotification"));
        assert!(OVERLAY_SWIFT.contains("screenScale(forAppKitPoint:"));

        // Verify a single command sent over overlay.sock increments pending_steer_count by exactly 1 (never 2).
        let ctrl = AgentControl::new("halftone");
        let sock_path = std::env::temp_dir().join(format!("wmcp-dedup-test-{}.sock", std::process::id()));
        let bound = bind_overlay_socket(&sock_path, ctrl.clone()).expect("bind dedup sock");
        let mut stream = std::os::unix::net::UnixStream::connect(&bound).expect("connect dedup sock");
        writeln!(stream, r#"{{"cmd":"steer","text":"Single fire check"}}"#).expect("write steer");
        stream.flush().expect("flush");

        let deadline = Instant::now() + Duration::from_secs(2);
        while ctrl.pending_steer_count() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Brief settle to ensure no duplicate second delivery arrives
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(ctrl.pending_steer_count(), 1, "overlay steer must increment pending_steer_count by exactly 1");
        let _ = std::fs::remove_file(&bound);
    }

    #[test]
    fn test_serialize_teach_json_and_overlay_commands() {
        let step = crate::overlay_draw::TeachStep {
            x: 240,
            y: 180,
            w: 110,
            h: 36,
            label: "Click Save".into(),
            step_num: 1,
            total_steps: 3,
            target_ref: Some("#7".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        };
        let active_json = serialize_teach_json(Some(&step));
        let v: serde_json::Value = serde_json::from_str(&active_json).expect("valid teach json");
        assert_eq!(v["kind"], "teach");
        assert_eq!(v["active"], true);
        assert_eq!(v["x"], 240);
        assert_eq!(v["y"], 180);
        assert_eq!(v["w"], 110);
        assert_eq!(v["h"], 36);
        assert_eq!(v["step_num"], 1);
        assert_eq!(v["total_steps"], 3);
        assert_eq!(v["label"], "Click Save");

        let clear_json = serialize_teach_json(None);
        let vc: serde_json::Value = serde_json::from_str(&clear_json).expect("valid clear json");
        assert_eq!(vc["kind"], "teach");
        assert_eq!(vc["active"], false);

        let ctrl = AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();
        assert_eq!(
            handle_overlay_command(&ctrl, &flag, r#"{"cmd":"teach_clear"}"#),
            Some("teach_clear".into())
        );
    }

    #[test]
    fn test_w15_hud_card_serialization_and_render() {
        let card = crate::overlay_draw::HudCardSpec {
            title: "Quick Answer".into(),
            body: "CPU is 14%, RAM free 11.2 GB.".into(),
            anchor: Some((300, 120)),
            accent: Some("mint".into()),
            ttl_ms: 5000,
            bg_color: None,
            text_color: None,
        };
        let raw = serialize_hud_card_json(Some(&card));
        let v: serde_json::Value = serde_json::from_str(&raw).expect("valid hud_card json");
        assert_eq!(v["kind"], "hud_card");
        assert_eq!(v["active"], true);
        assert_eq!(v["title"], "Quick Answer");
        assert_eq!(v["body"], "CPU is 14%, RAM free 11.2 GB.");
        assert_eq!(v["anchor"], serde_json::json!([300, 120]));
        assert_eq!(v["accent"], "mint");
        assert_eq!(v["ttl_ms"], 5000);

        let clear = serialize_hud_card_json(None);
        let vc: serde_json::Value = serde_json::from_str(&clear).expect("valid hud_card clear json");
        assert_eq!(vc["kind"], "hud_card");
        assert_eq!(vc["active"], false);

        // Verify Windows/cross-platform BGRA HUD card render produces non-empty alpha pixels
        let mut buf = vec![0u8; 640 * 360 * 4];
        let rect = crate::overlay_draw::draw_hud_card(
            &mut buf,
            640,
            360,
            &card,
            crate::overlay_draw::Theme::Pastel,
            1.0,
        );
        assert!(rect.w > 0 && rect.h > 0);
        assert!(buf.chunks_exact(4).any(|px| px[3] > 0));
    }

    #[test]
    fn test_w17_mac_hud_card_multimonitor_colors_watchdog_and_callout() {
        let card = crate::overlay_draw::HudCardSpec {
            title: "Secondary Screen".into(),
            body: "Rendered on external display.".into(),
            anchor: Some((2200, 180)),
            accent: Some("amber".into()),
            ttl_ms: 4500,
            bg_color: Some("#181426".into()),
            text_color: Some("#f8fafc".into()),
        };
        let raw = serialize_hud_card_json(Some(&card));
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["bg_color"], "#181426");
        assert_eq!(v["text_color"], "#f8fafc");
        assert_eq!(v["anchor"], serde_json::json!([2200, 180]));

        assert!(OVERLAY_SWIFT.contains("NSScreen.screens.first { $0.frame.contains(pt) }"));
        assert!(OVERLAY_SWIFT.contains("cellSize(forBounds:"));
        assert!(OVERLAY_SWIFT.contains("safetyActionWatchdog"));
        assert!(OVERLAY_SWIFT.contains("withTimeInterval: 3.0"));
        assert!(OVERLAY_SWIFT.contains("shape == \"callout\""));

        stash_latest_hud_card(Some(card.clone()));
        assert!(has_pending_hud_card());
        let taken = take_latest_hud_card().expect("coalesced card present");
        assert_eq!(taken.as_ref().map(|c| c.title.as_str()), Some("Secondary Screen"));
        assert!(!has_pending_hud_card());
    }

    #[test]
    fn test_w18_02_swift_ptt_watchdog_click_reset_segment_trim_and_speed_coalesce() {
        assert!(OVERLAY_SWIFT.contains("private var requestEnded: Bool = false"));
        assert!(OVERLAY_SWIFT.contains("pttWatchdogWork"));
        assert!(OVERLAY_SWIFT.contains("deadline: .now() + 1.6"));
        assert!(OVERLAY_SWIFT.contains("self?.pttSuppressNextClick = false"));
        assert!(OVERLAY_SWIFT.contains("minSegmentConfidence"));

        stash_latest_speed_sync("slow".into());
        stash_latest_speed_sync("warp".into());
        assert_eq!(take_latest_speed_sync().as_deref(), Some("warp"));
        assert_eq!(take_latest_speed_sync(), None);
    }
}

#[cfg(test)]
mod w19_overlay_watchdog_tests {
    use super::*;

    #[test]
    fn test_w19_swift_review_watchdog_emits_safety_cancel_at_3s() {
        assert!(OVERLAY_SWIFT.contains("withTimeInterval: 3.0"));
        assert!(OVERLAY_SWIFT.contains(r#""reason": "ui_watchdog""#));
    }


    #[test]
    fn test_w20_02_w20_03_swift_restart_pending_ema_noise_floor_proper_noun_trim_and_speaking_duck() {
        assert!(OVERLAY_SWIFT.contains("private var restartPending: Bool = false"));
        assert!(OVERLAY_SWIFT.contains("self.requestEnded || self.restartPending"));
        assert!(OVERLAY_SWIFT.contains("private var noiseFloorRms: Float = 0.012"));
        assert!(OVERLAY_SWIFT.contains("let effectiveThreshold = max(thresh, min(0.15, self.noiseFloorRms * 2.2))"));
        assert!(OVERLAY_SWIFT.contains("let paramPrefixes: Set<String>"));
        assert!(OVERLAY_SWIFT.contains("func emitSpeakingDuck(_ ms: Int)"));
        assert!(OVERLAY_SWIFT.contains("\"cmd\": \"speaking_duck\""));
    }


    #[test]
    fn test_w21_annotation_tag_and_clear_tag_serialization() {
        let tagged = AnnotationSpec {
            shape: "rect".into(),
            x: 10.0, y: 20.0, w: 100.0, h: 40.0, x2: 0.0, y2: 0.0, radius: 0.0,
            text: Some("REVIEW".into()),
            color: Some("#FF5870".into()),
            ttl_ms: Some(15_000),
            tag: Some("safety_gate".into()),
            clear_tag: None,
            replace_tag: false,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        };
        let v1: serde_json::Value = serde_json::from_str(&serialize_annotation_json(&tagged)).unwrap();
        assert_eq!(v1["annotation"]["tag"], "safety_gate");

        let clear = AnnotationSpec {
            shape: "clear".into(),
            x: 0.0, y: 0.0, w: 0.0, h: 0.0, x2: 0.0, y2: 0.0, radius: 0.0,
            text: None, color: None, ttl_ms: None,
            tag: None,
            clear_tag: Some("safety_gate".into()),
            replace_tag: false,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        };
        let v2: serde_json::Value = serde_json::from_str(&serialize_annotation_json(&clear)).unwrap();
        assert_eq!(v2["annotation"]["clear_tag"], "safety_gate");
    }

    #[test]
    fn test_w22_01_w22_03_swift_voice_daemon_hardening_speaking_duck_and_caption_style() {
        let td_idx = OVERLAY_SWIFT.find("private func teardownTaskOnly()").expect("teardownTaskOnly");
        let td_slice = &OVERLAY_SWIFT[td_idx..td_idx + 400];
        assert!(td_slice.contains("restartPending = false"), "teardownTaskOnly must reset restartPending");

        assert!(
            OVERLAY_SWIFT.contains("claimRestart(forGen: flushGen)"),
            "pttWatchdogWork must guard via claimRestart(forGen:)"
        );

        let call_count = OVERLAY_SWIFT.matches("emitSpeakingDuck(").count();
        assert!(call_count >= 2, "emitSpeakingDuck must have live call sites, found {call_count}");

        assert!(OVERLAY_SWIFT.contains("kind == \"caption_style\""));
        assert!(OVERLAY_SWIFT.contains("\"snr\": snr"));
    }

    #[test]
    fn test_w24_01_w24_02_swift_claim_restart_snr_reset_pill_bg_and_coach_hint() {
        assert!(OVERLAY_SWIFT.contains("private func claimRestart(forGen gen: UInt64) -> Bool"));
        assert!(OVERLAY_SWIFT.contains("if res.isFinal && self.claimRestart(forGen: gen)"));
        assert!(OVERLAY_SWIFT.contains("else if error != nil && self.claimRestart(forGen: gen)"));
        let td_idx = OVERLAY_SWIFT.find("private func teardownTaskOnly()").unwrap();
        assert!(OVERLAY_SWIFT[td_idx..td_idx + 400].contains("lastSpeechSnr = 0.0"));
        assert!(OVERLAY_SWIFT.contains("pillBg.backgroundColor = cgBg"));
        assert!(OVERLAY_SWIFT.contains("customPillBgColor"));
        assert!(OVERLAY_SWIFT.contains("dict[\"coach_hint\"]"));

        let step = crate::overlay_draw::TeachStep {
            x: 10, y: 20, w: 80, h: 30, label: "Export".into(), step_num: 1, total_steps: 2,
            target_ref: None, anchor_pid: None, anchor_window_id: None, anchor_win_origin: None,
            anchor_snapshot_gen: None, anchor_ax_name: None, anchor_state: "tracked".into(),
            expected_app: Some("Figma".into()), coach_hint: Some("Top-right blue button".into()),
        };
        let j: serde_json::Value = serde_json::from_str(&serialize_teach_json(Some(&step))).unwrap();
        assert_eq!(j["coach_hint"], "Top-right blue button");
    }

#[test]
    fn test_w26_overlay_replace_tag_caption_replay_and_theme_reset() {
        let ann = AnnotationSpec {
            shape: "circle".into(),
            x: 100.0, y: 120.0, w: 40.0, h: 40.0, x2: 100.0, y2: 120.0, radius: 20.0,
            text: Some("Step 1".into()),
            color: Some("#78EEC4".into()),
            ttl_ms: Some(3000),
            tag: Some("multi".into()),
            clear_tag: None,
            replace_tag: false,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        };
        let j: serde_json::Value = serde_json::from_str(&serialize_annotation_json(&ann)).unwrap();
        assert_eq!(j["annotation"]["replace_tag"], false);
        assert!(OVERLAY_SWIFT.contains(r#"let replaceTag = (ann["replace_tag"] as? Bool) ?? false"#));
        assert!(OVERLAY_SWIFT.contains("if let tag = annTag, !tag.isEmpty, replaceTag"));
        assert!(OVERLAY_SWIFT.contains("NSColor(srgbRed: 0.07, green: 0.06, blue: 0.12, alpha: 0.94).cgColor"));
        let src = include_str!("overlay.rs");
        assert!(src.contains("let cs = control.caption_style();"));
    }
}

#[cfg(test)]
mod w27_overlay_swift_tests {
    use super::*;

    #[test]
    fn test_w27_overlay_swift_safety_progress_layer() {
        assert!(OVERLAY_SWIFT.contains("private var safetyProgressLayer = CALayer()"));
        assert!(OVERLAY_SWIFT.contains("pillBg.addSublayer(safetyProgressLayer)"));
        assert!(OVERLAY_SWIFT.contains("self.safetyProgressLayer.frame = CGRect"));
        assert!(OVERLAY_SWIFT.contains("safetyProgressLayer.isHidden = true"));
    }


    #[test]
    fn test_w28_02_w28_03_default_caption_repaint_spotlight_and_anchor_track() {
        assert!(OVERLAY_SWIFT.contains("pillBg.backgroundColor = NSColor(srgbRed: 0.07, green: 0.06, blue: 0.12, alpha: 0.94).cgColor"));
        assert!(OVERLAY_SWIFT.contains("dimLayer.fillRule = .evenOdd"));
        assert!(OVERLAY_SWIFT.contains("CGWindowListCopyWindowInfo([.optionIncludingWindow]"));
        let ann = AnnotationSpec {
            shape: "rect".into(),
            x: 100.0, y: 200.0, w: 120.0, h: 48.0, x2: 180.0, y2: 200.0, radius: 24.0,
            text: Some("Spotlight".into()),
            color: Some("#78EEC4".into()),
            ttl_ms: Some(3000),
            tag: Some("w28".into()),
            clear_tag: None,
            replace_tag: false,
            dim_background: true,
            anchor_track: true,
            anchor_window_id: Some(42),
            anchor_origin: Some([10, 20]),
        };
        let s = serialize_annotation_json(&ann);
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["annotation"]["dim_background"], true);
        assert_eq!(v["annotation"]["anchor_track"], true);
        assert_eq!(v["annotation"]["anchor_window_id"], 42);
        assert_eq!(v["annotation"]["anchor_origin"], serde_json::json!([10, 20]));
    }


#[test]
    fn test_w30_01_shared_dim_layer_untransformed_and_track_timer_cleanup() {
        assert!(OVERLAY_SWIFT.contains("private let sharedDimLayer = CAShapeLayer()"));
        assert!(OVERLAY_SWIFT.contains("dimLayer.transform = CATransform3DIdentity"));
        assert!(OVERLAY_SWIFT.contains("annotationLayer.insertSublayer(dimLayer, at: 0)"));
        assert!(OVERLAY_SWIFT.contains("missingWindowMisses >= 3"));
    }


    #[test]
    fn test_w32_02_macos_shared_dim_layer_resize_and_cutout_cap() {
        let idx = OVERLAY_SWIFT
            .find("func onScreenParametersChanged(")
            .expect("onScreenParametersChanged must exist");
        let body = &OVERLAY_SWIFT[idx..idx.saturating_add(1500).min(OVERLAY_SWIFT.len())];
        assert!(
            body.contains("rebuildSharedDimLayer()"),
            "onScreenParametersChanged must refresh sharedDimLayer"
        );
        assert!(OVERLAY_SWIFT.contains("private let maxDimCutouts: Int = 32"));
        assert!(OVERLAY_SWIFT.contains("dimCutoutOrder.count > maxDimCutouts"));
    }


    #[test]
    fn test_w34_01_macos_dim_cutout_order_cleanup_and_track_timer_guard() {
        assert!(
            OVERLAY_SWIFT.matches("self.dimCutoutOrder.removeAll { $0 == key }").count() >= 3,
            "All 3 macOS expiry/close handlers must remove key from dimCutoutOrder"
        );
        assert!(
            OVERLAY_SWIFT.contains("if let key = dimCutoutKey, self.dimCutouts[key] != nil"),
            "trackTimer must guard dimCutouts update so evicted cutouts are never resurrected"
        );
    }

}

#[cfg(test)]
mod w39_overlay_tests {
    use super::*;

    #[test]
    fn test_w39_02_overlay_movable_pill_and_visible_sharing() {
        assert!(OVERLAY_SWIFT.contains("self.sharingType = .readOnly"));
        assert!(OVERLAY_SWIFT.contains("pillPanel.isMovableByWindowBackground = true"));
        assert!(OVERLAY_SWIFT.contains("func movePill("));
        assert!(OVERLAY_SWIFT.contains("func dodgePillIfOverlapping("));
        assert!(OVERLAY_SWIFT.contains("userDragCooldownSec"));
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();
        assert_eq!(
            handle_overlay_command(
                &ctrl,
                &flag,
                r#"{"cmd":"move_pill","anchor":"top_right","force":false}"#
            ).as_deref(),
            Some("move_pill")
        );
    }

    #[test]
    fn test_w39_01_redact_payload_receipt_hides_raw_text() {
        let secret = "SuperSecretPassword123!
Line2";
        let rcpt = crate::mac::input::redact_payload_receipt(secret);
        assert!(!rcpt.contains("SuperSecretPassword123"));
        assert!(rcpt.contains("chars"));
        assert!(rcpt.contains("lines"));
        assert!(rcpt.contains("h="));
    }
}
