//! Native macOS visual activity overlay host ("cute UI & animations").
//!
//! Architecture:
//! - AppKit (`NSApplication` / `NSPanel` / CoreAnimation) must run on thread 0 of its own process.
//!   Because `mac-mcp-rs` runs Tokio on thread 0, this module spawns a tiny native Swift/AppKit
//!   micro-helper (`mac-mcp-overlay`) on demand inside a background supervisor thread and feeds it
//!   NDJSON events over a non-blocking pipe.
//! - `OverlayHandle::notify` uses a bounded `SyncSender::try_send` so tool calls pay <1us and never
//!   block or stall even if the helper is compiling, restarting, or running in a headless session.
//! - All overlay panels use `.nonactivatingPanel`, `canBecomeKey = false`, `ignoresMouseEvents = true`,
//!   and `sharingType = .none` (macOS equivalent of `WDA_EXCLUDEFROMCAPTURE`): they never steal focus,
//!   never intercept clicks, and never appear in screenshots or OCR.
//! - API-compatible with Windows `crate::overlay` (`ActionKind`, `OverlayEvent`, `OverlayHandle`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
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

enum Msg {
    Event(OverlayEvent),
    Shutdown,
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
        if let Some(tx) = &self.tx {
            match tx.try_send(Msg::Event(ev)) {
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
    let cache_dir = helper_cache_dir();
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("failed to create overlay cache dir: {e}"))?;
    let hash = helper_source_hash();
    let bin_path = cache_dir.join(format!("mac-mcp-overlay-{hash}"));
    if is_executable(&bin_path) {
        return Ok(bin_path);
    }

    let pid = std::process::id();
    let tmp_swift = cache_dir.join(format!("mac-mcp-overlay-{hash}-{pid}.swift"));
    let tmp_bin = cache_dir.join(format!("mac-mcp-overlay-{hash}-{pid}.tmp"));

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

/// Serialize an `OverlayEvent` into a single-line NDJSON payload for the macOS helper.
pub fn serialize_event_json(
    ev: &OverlayEvent,
    default_theme: &str,
    scale: f32,
    run_state: RunState,
    sparkline: &[f32; 24],
) -> String {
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
    // Take the last 8 buckets for the compact pill equalizer.
    let eq = &sparkline[16..24];
    let mut obj = serde_json::json!({
        "kind": ev.kind.as_str(),
        "caption": ev.caption,
        "step": ev.step,
        "theme": theme_name,
        "scale": scale,
        "state": state_str,
        "eq": eq,
    });
    if let Some((x, y)) = ev.point {
        obj["x"] = serde_json::json!(x);
        obj["y"] = serde_json::json!(y);
    }
    if let Some(next) = &ev.next_step {
        obj["next_step"] = serde_json::json!(next);
    }
    if let Some((rx, ry, rw, rh)) = ev.highlight_rect {
        obj["rect"] = serde_json::json!([rx, ry, rw, rh]);
    }
    obj.to_string()
}

struct HelperProc {
    child: Child,
    stdin: ChildStdin,
}

impl HelperProc {
    fn spawn(bin: &Path) -> Result<Self, String> {
        let mut child = Command::new(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn overlay helper: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "overlay helper stdin unavailable".to_string())?;

        // Drain stdout on a tiny detached reader so the helper can never block on stdout buffer.
        if let Some(stdout) = child.stdout.take() {
            let _ = std::thread::Builder::new()
                .name("gemini-mac-overlay-out".into())
                .spawn(move || {
                    let reader = BufReader::new(stdout);
                    for _ in reader.lines() {}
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

fn run_supervisor(rx: mpsc::Receiver<Msg>, ui_scale: f32, control: Arc<AgentControl>) {
    if !has_gui_session() {
        eprintln!("mac-overlay: no Aqua GUI session detected; overlay inactive");
        // Drain channel cleanly until dropped or shutdown.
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

    let mut proc: Option<HelperProc> = None;
    let mut last_spawn_fail: Option<Instant> = None;

    while let Ok(msg) = rx.recv() {
        let ev = match msg {
            Msg::Shutdown => break,
            Msg::Event(e) => e,
        };

        // Lazily spawn the AppKit helper on the first real event (or restart after backoff).
        if proc.is_none() {
            let backoff_ok = last_spawn_fail
                .map(|t| t.elapsed() >= Duration::from_secs(5))
                .unwrap_or(true);
            if !backoff_ok {
                continue;
            }
            match HelperProc::spawn(&bin) {
                Ok(h) => {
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

        let theme = control.theme();
        let state = control.state();
        let spark = control.sparkline_buckets();
        let line = serialize_event_json(&ev, &theme, ui_scale, state, &spark);

        if let Some(h) = proc.as_mut() {
            if !h.send_line(&line) {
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
}

/// Self-contained native macOS AppKit + CoreAnimation visual overlay helper.
/// Renders:
/// 1. Borderless click-through screen-edge glow + scan sweep + target highlight box.
/// 2. Floating top-center frosted dark status pill with animated cat-paw badge & live equalizer.
/// 3. Full-screen click ripple rings + 4-point sparkle bursts + gliding mini cat-paw indicator.
/// Never steals focus (`NSApp.setActivationPolicy(.accessory)`, `.nonactivatingPanel`,
/// `canBecomeKey = false`), never intercepts mouse events (`ignoresMouseEvents = true`), and is
/// invisible to screenshots/OCR (`sharingType = .none`).
pub const OVERLAY_SWIFT: &str = r#"import AppKit
import QuartzCore
import Foundation

struct Palette {
    let accent: NSColor
    let pink: NSColor
    let mint: NSColor
    let blue: NSColor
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
                fur:    NSColor(srgbRed: 0.99, green: 0.97, blue: 0.99, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.57, blue: 0.74, alpha: 1)
            )
        case "neon":
            return Palette(
                accent: NSColor(srgbRed: 0.28, green: 0.92, blue: 1.00, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.19, blue: 0.44, alpha: 1),
                mint:   NSColor(srgbRed: 0.16, green: 1.00, blue: 0.69, alpha: 1),
                blue:   NSColor(srgbRed: 0.20, green: 0.60, blue: 1.00, alpha: 1),
                fur:    NSColor(srgbRed: 0.96, green: 0.97, blue: 1.00, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.44, blue: 0.70, alpha: 1)
            )
        case "sakura", "pink":
            return Palette(
                accent: NSColor(srgbRed: 1.00, green: 0.60, blue: 0.76, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.58, blue: 0.75, alpha: 1),
                mint:   NSColor(srgbRed: 1.00, green: 0.78, blue: 0.67, alpha: 1),
                blue:   NSColor(srgbRed: 0.88, green: 0.66, blue: 1.00, alpha: 1),
                fur:    NSColor(srgbRed: 1.00, green: 0.96, blue: 0.98, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.52, blue: 0.69, alpha: 1)
            )
        default: // halftone
            return Palette(
                accent: NSColor(srgbRed: 0.78, green: 0.52, blue: 1.00, alpha: 1),
                pink:   NSColor(srgbRed: 1.00, green: 0.32, blue: 0.46, alpha: 1),
                mint:   NSColor(srgbRed: 0.30, green: 0.96, blue: 0.66, alpha: 1),
                blue:   NSColor(srgbRed: 0.32, green: 0.66, blue: 1.00, alpha: 1),
                fur:    NSColor(srgbRed: 0.99, green: 0.97, blue: 0.99, alpha: 1),
                bean:   NSColor(srgbRed: 1.00, green: 0.57, blue: 0.74, alpha: 1)
            )
        }
    }
}

final class OverlayPanel: NSPanel {
    override var canBecomeKey: Bool { false }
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
        self.sharingType = .none
        self.level = .statusBar
        self.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .stationary]
        self.alphaValue = 0.0
    }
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

final class OverlayController: NSObject, NSApplicationDelegate {
    private var framePanel: OverlayPanel!
    private var pillPanel: OverlayPanel!
    private var fxPanel: OverlayPanel!

    private var borderLayer = CAShapeLayer()
    private var highlightLayer = CAShapeLayer()
    private var scanLayer = CAGradientLayer()

    private var pillBg = CALayer()
    private var pillPawBadge = CALayer()
    private var pillPawIcon = CALayer()
    private var captionField = NSTextField(labelWithString: "Gemini is working")
    private var stepField = NSTextField(labelWithString: "Ready")
    private var statusDot = CALayer()
    private var eqBars: [CALayer] = []

    private var floatingPaw = CALayer()
    private var floatingPawTimer: Timer?
    private var hideTimer: Timer?

    private var currentPalette = Palette.forName("halftone")
    private var currentScale: CGFloat = 0.85

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        let screen = NSScreen.screens.first ?? NSScreen.main!
        let sf = screen.frame

        setupFramePanel(screenFrame: sf)
        setupPillPanel(screen: screen, scale: currentScale)
        setupFxPanel(screenFrame: sf)

        startStdinReader()

        let pid = ProcessInfo.processInfo.processIdentifier
        let ready = "{\"ready\":true,\"pid\":\(pid)}\n"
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

    private func setupPillPanel(screen: NSScreen, scale: CGFloat) {
        let w: CGFloat = round(370 * max(0.7, min(1.35, scale)))
        let h: CGFloat = round(50 * max(0.75, min(1.35, scale)))
        let vf = screen.visibleFrame
        let x = vf.midX - w * 0.5
        let y = vf.maxY - h - 12
        pillPanel = OverlayPanel(frame: NSRect(x: x, y: y, width: w, height: h))

        let view = NSView(frame: NSRect(x: 0, y: 0, width: w, height: h))
        view.wantsLayer = true
        guard let root = view.layer else { return }

        pillBg.frame = root.bounds.insetBy(dx: 2, dy: 2)
        pillBg.cornerRadius = (h - 4) * 0.5
        pillBg.backgroundColor = NSColor(srgbRed: 0.07, green: 0.06, blue: 0.12, alpha: 0.90).cgColor
        pillBg.borderColor = currentPalette.accent.withAlphaComponent(0.72).cgColor
        pillBg.borderWidth = 1.6
        pillBg.shadowColor = currentPalette.accent.cgColor
        pillBg.shadowRadius = 10
        pillBg.shadowOpacity = 0.55
        pillBg.shadowOffset = .zero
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

        let textX = 9 + badgeSize + 10
        let textW = w - textX - 66
        captionField.frame = NSRect(x: textX, y: h * 0.46, width: textW, height: 18)
        captionField.font = NSFont.systemFont(ofSize: max(11, 12.5 * scale), weight: .semibold)
        captionField.textColor = NSColor(srgbRed: 0.97, green: 0.96, blue: 1.00, alpha: 1.0)
        captionField.lineBreakMode = .byTruncatingTail
        view.addSubview(captionField)

        stepField.frame = NSRect(x: textX, y: 7, width: textW, height: 15)
        stepField.font = NSFont.monospacedSystemFont(ofSize: max(9.5, 10.5 * scale), weight: .regular)
        stepField.textColor = NSColor(srgbRed: 0.72, green: 0.68, blue: 0.85, alpha: 0.95)
        stepField.lineBreakMode = .byTruncatingTail
        view.addSubview(stepField)

        statusDot.frame = CGRect(x: w - 22, y: (h - 9) * 0.5, width: 9, height: 9)
        statusDot.cornerRadius = 4.5
        statusDot.backgroundColor = currentPalette.mint.cgColor
        statusDot.shadowColor = currentPalette.mint.cgColor
        statusDot.shadowRadius = 6
        statusDot.shadowOpacity = 0.9
        statusDot.shadowOffset = .zero
        root.addSublayer(statusDot)

        eqBars.removeAll()
        let barCount = 6
        let startX = w - 58
        for i in 0..<barCount {
            let bar = CALayer()
            bar.frame = CGRect(x: startX + CGFloat(i) * 5.0, y: (h - 14) * 0.5, width: 3.0, height: 6.0)
            bar.cornerRadius = 1.5
            bar.backgroundColor = currentPalette.blue.withAlphaComponent(0.85).cgColor
            root.addSublayer(bar)
            eqBars.append(bar)
        }

        pillPanel.contentView = view
        pillPanel.orderFrontRegardless()
    }

    private func setupFxPanel(screenFrame sf: NSRect) {
        fxPanel = OverlayPanel(frame: sf)
        let view = NSView(frame: NSRect(origin: .zero, size: sf.size))
        view.wantsLayer = true
        guard let root = view.layer else { return }

        floatingPaw = makeCatPawLayer(size: 32, palette: currentPalette)
        floatingPaw.opacity = 0.0
        floatingPaw.position = CGPoint(x: sf.midX, y: sf.midY)
        root.addSublayer(floatingPaw)

        fxPanel.contentView = view
        fxPanel.orderFrontRegardless()
    }

    private func applyTheme(_ name: String) {
        currentPalette = Palette.forName(name)
        borderLayer.strokeColor = currentPalette.accent.withAlphaComponent(0.75).cgColor
        borderLayer.shadowColor = currentPalette.accent.cgColor
        pillBg.borderColor = currentPalette.accent.withAlphaComponent(0.72).cgColor
        pillBg.shadowColor = currentPalette.accent.cgColor
        pillPawBadge.backgroundColor = currentPalette.accent.withAlphaComponent(0.24).cgColor
        pillPawBadge.borderColor = currentPalette.pink.withAlphaComponent(0.75).cgColor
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

    private func triggerClickRipple(at pt: CGPoint, kind: String) {
        guard let root = fxPanel.contentView?.layer else { return }
        fxPanel.alphaValue = 1.0

        // Two concentric expanding ripple rings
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

        // 6 cute radial sparkle dots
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

        // Glide cute mini cat-paw to the action point
        CATransaction.begin()
        CATransaction.setAnimationDuration(0.22)
        CATransaction.setAnimationTimingFunction(CAMediaTimingFunction(name: .easeOut))
        floatingPaw.opacity = 0.95
        floatingPaw.position = CGPoint(x: pt.x + 18, y: pt.y - 18)
        CATransaction.commit()

        floatingPawTimer?.invalidate()
        floatingPawTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: false) { [weak self] _ in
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

    private func handleEvent(_ dict: [String: Any]) {
        let kind = (dict["kind"] as? String) ?? "scan"
        if kind == "quit" {
            NSApp.terminate(nil)
            return
        }
        if let theme = dict["theme"] as? String {
            applyTheme(theme)
        }
        let caption = (dict["caption"] as? String) ?? "Gemini is working"
        let step = (dict["step"] as? String) ?? ""
        let state = (dict["state"] as? String) ?? "running"

        captionField.stringValue = caption.isEmpty ? "Gemini is working" : caption
        stepField.stringValue = step.isEmpty ? kind.capitalized : step

        switch state {
        case "paused":
            statusDot.backgroundColor = NSColor(srgbRed: 1.0, green: 0.83, blue: 0.44, alpha: 1).cgColor
        case "stopped":
            statusDot.backgroundColor = currentPalette.pink.cgColor
        default:
            statusDot.backgroundColor = (kind == "error" ? currentPalette.pink : currentPalette.mint).cgColor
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

        // Show panels smoothly without stealing focus
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.16
            framePanel.animator().alphaValue = 1.0
            pillPanel.animator().alphaValue = 1.0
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

        if let xn = dict["x"] as? NSNumber, let yn = dict["y"] as? NSNumber {
            let pt = cgPointToAppKit(x: CGFloat(xn.doubleValue), y: CGFloat(yn.doubleValue))
            triggerClickRipple(at: pt, kind: kind)
        }

        // Schedule smooth auto-hide after idle
        hideTimer?.invalidate()
        hideTimer = Timer.scheduledTimer(withTimeInterval: 3.5, repeats: false) { [weak self] _ in
            guard let self = self else { return }
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.35
                self.framePanel.animator().alphaValue = 0.0
                self.pillPanel.animator().alphaValue = 0.0
            }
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
            // Parent closed stdin -> exit cleanly with zero zombies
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
        assert_eq!(v["caption"], "Clicking Submit");
        assert_eq!(v["rect"], serde_json::json!([600, 340, 120, 40]));
        assert_eq!(v["eq"].as_array().unwrap().len(), 8);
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
        assert!(t0.elapsed() < Duration::from_millis(5));
    }

    #[test]
    fn enabled_handle_notify_is_non_blocking_under_1ms() {
        let ctrl = AgentControl::new("halftone");
        // Use a channel-backed handle directly to benchmark fire-and-forget notify latency
        let (tx, _rx) = mpsc::sync_channel::<Msg>(CHANNEL_CAPACITY);
        let h = OverlayHandle { tx: Some(tx) };
        let t0 = Instant::now();
        for i in 0..200 {
            // Even past CHANNEL_CAPACITY (64), try_send never blocks!
            h.notify(OverlayEvent::simple(
                ActionKind::Click,
                None,
                Some((100 + i, 200)),
                "Clicking".into(),
                format!("Click #{i}"),
            ));
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(1),
            "200 fire-and-forget notify calls took {:?} (expected <1ms)",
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
            OverlayEvent::simple(
                ActionKind::Scan,
                None,
                None,
                "Scanning (Snapshot)...".into(),
                "Snapshot running".into(),
            ),
            OverlayEvent::simple(
                ActionKind::Click,
                None,
                Some((520, 340)),
                "Clicking Submit".into(),
                "Click (520,340)".into(),
            ),
            OverlayEvent::simple(
                ActionKind::Success,
                None,
                Some((520, 340)),
                "Done!".into(),
                "Overlay test passed".into(),
            ),
        ];

        for ev in &events {
            let line = serialize_event_json(ev, "halftone", 0.85, RunState::Running, &spark);
            let t0 = Instant::now();
            writeln!(stdin, "{line}").expect("write event");
            stdin.flush().expect("flush");
            assert!(t0.elapsed() < Duration::from_millis(5));
            std::thread::sleep(Duration::from_millis(220));
        }

        // Verify process is still alive (didn't crash during CoreAnimation)
        assert!(
            matches!(child.try_wait(), Ok(None)),
            "overlay helper exited unexpectedly during animation"
        );

        // Close stdin / send quit -> must exit cleanly within 1s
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
}
