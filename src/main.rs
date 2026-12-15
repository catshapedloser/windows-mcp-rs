#![recursion_limit = "256"]
#![allow(non_upper_case_globals, dead_code)]
//! windows-mcp-rs: native Rust, windows-mcp compatible MCP server (Streamable HTTP + OAuth 2.0 PKCE).
//! Runs on Windows (UI Automation) and macOS (Accessibility). No local approval popups, no telemetry.

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
compile_error!("windows-mcp-rs supports Windows, macOS, and Linux");

mod action_journal;
mod action_receipt;
mod agent;
mod ax_diff;
mod grounder;
mod browser;
mod cdp;
mod cdp_pool;
mod config;
mod control;
mod durable;
mod escalate;
mod undo;
mod frames;
mod hub;
mod interrupt;
mod macro_runner;
mod presence;
mod media;
mod overlay_draw;
mod fs_extra;
mod scheduler;
mod scrape;
mod sysinfo;
mod targeting;
mod terminal;
mod ui;
mod mcp;
mod oauth;
mod tools;
mod util;
mod vault;
mod privacy;
mod safety_gate;
mod vision_ring;
mod voice;
mod voice_intent;

#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod look;
#[cfg(windows)]
mod ocr;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod overlay_demo;
#[cfg(windows)]
mod tools_win;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod worker;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac::worker;
#[cfg(target_os = "macos")]
use mac::overlay;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::worker;
#[cfg(target_os = "linux")]
use linux::overlay;

use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::routing::{get, post};
use axum::serve::ListenerExt;
use axum::Router;
use tower_http::compression::{predicate::Predicate, CompressionLayer};
use tower_http::decompression::RequestDecompressionLayer;

pub struct AppState {
    pub cfg: config::Config,
    pub oauth: oauth::OAuth,
    pub worker: worker::Worker,
    pub overlay: overlay::OverlayHandle,
    pub control: Arc<control::AgentControl>,
    pub media: media::MediaStore,
    pub snap_diff: agent::SnapshotDiffState,
    pub sessions: std::sync::Mutex<std::collections::HashSet<String>>,
    pub hub: Option<Arc<hub::Hub>>,
    pub node: Option<hub::NodeCfg>,
}

fn main() {
    // Per-monitor DPI awareness so UIA, SendInput, and capture all use physical pixels.
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).map(|s| s.as_str()) == Some("--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if argv.iter().any(|a| a == "--doctor") {
        std::process::exit(run_doctor_cli());
    }
    let local_only_flag = argv.iter().any(|a| a == "--local-only");
    #[cfg(target_os = "macos")]
    if argv.get(1).map(|s| s.as_str()) == Some("--vision-ocr-worker") {
        std::process::exit(crate::mac::look::run_vision_ocr_worker_stdio());
    }
    #[cfg(windows)]
    if argv.iter().any(|a| a == "--overlay-demo") {
        let arg_after = |k: &str| argv.windows(2).find(|w| w[0] == k).map(|w| w[1].clone());
        let secs = arg_after("--overlay-demo-secs").and_then(|s| s.parse::<u64>().ok()).unwrap_or(26);
        let theme = arg_after("--overlay-theme").unwrap_or_else(|| "halftone".into());
        overlay_demo::run_demo(secs, &theme);
        return;
    }
    #[cfg(windows)]
    if let Some(dir) = argv.windows(2).find(|w| w[0] == "--overlay-dump-png").map(|w| w[1].clone()) {
        overlay_demo::dump_png(std::path::Path::new(&dir));
        return;
    }
    if argv.get(1).map(|s| s.as_str()) == Some("hub") {
        std::process::exit(hub::cli(&argv[2..]));
    }
    let cfg = match config::Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            std::process::exit(2);
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(serve(cfg, local_only_flag));
}

async fn serve(mut cfg: config::Config, local_only_mode: bool) {
    if local_only_mode {
        cfg.host = "127.0.0.1".to_string();
        eprintln!("windows-mcp-rs v{} starting in --local-only native device mode (127.0.0.1:{}, zero remote peer polling)", env!("CARGO_PKG_VERSION"), cfg.port);
    }
    privacy::global().set_active_config_dir(cfg.dir.clone());
    targeting::global_targeting().load_from_dir(&cfg.dir);
    #[cfg(target_os = "macos")]
    mac::startup();
    let worker = worker::Worker::start();
    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse().expect("bind address");
    let oauth = oauth::OAuth::new(&cfg);
    let hub = if local_only_mode {
        None
    } else {
        hub::HubCfg::from_toml(&cfg.raw, &cfg.dir).map(|h| Arc::new(hub::Hub::new(h)))
    };
    let node = if local_only_mode {
        None
    } else {
        hub::NodeCfg::from_toml(&cfg.raw)
    };
    let control = control::AgentControl::new(&cfg.overlay_theme);
    control.configure_ttls(cfg.control_pause_ttl_secs, cfg.control_stop_ttl_secs);
    safety_gate::global_gate().configure_from_toml(&cfg.raw);
    let _ = safety_gate::global_gate().load_guardrails_disk(&cfg.dir);
    voice::global_voice().configure_from_config(&cfg);
    #[cfg(target_os = "macos")]
    mac::overlay::set_pill_hotkey(&cfg.pill_hotkey);
    let overlay = overlay::OverlayHandle::start(cfg.overlay, cfg.overlay_scale, control.clone());
    // `[W39-01]` Persist running version into config dir (`~/.mac-mcp/version`) on startup
    let _ = std::fs::write(cfg.dir.join("version"), format!("{}\n", env!("CARGO_PKG_VERSION")));
    // `[W39-01]` Apply takeover_on_input across all OSes (default false = independent dual-input)
    interrupt::global().set_takeover_on_input(cfg.takeover_on_input);
    #[cfg(target_os = "macos")]
    {
        mac::input::configure_cursor_glide(&cfg.cursor_mode, cfg.cursor_glide_ms);
        interrupt::start_macos_monitor(control.clone(), overlay.clone());
    }
    #[cfg(windows)]
    {
        interrupt::start_windows_monitor(control.clone(), overlay.clone());
    }
    let state = Arc::new(AppState {
        cfg,
        oauth,
        worker,
        overlay,
        control,
        media: media::MediaStore::new(),
        snap_diff: agent::SnapshotDiffState::new(),
        sessions: Default::default(),
        hub,
        node,
    });
    if let Some(h) = &state.hub {
        eprintln!("hub: \"{}\" with {} other computer(s): {}", h.cfg.name, h.nodes().len(), h.names_for_description());
        h.start_health_loop();
    }
    hub::start_announce(&state);

    #[cfg(target_os = "macos")]
    mac::overlay::register_app_state(Arc::downgrade(&state));
    ui::start_teach_anchor_tracker(state.clone());
    scheduler::start_background_loop(state.clone());

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/media/{id}", get(media::serve_media))
        .merge(
            Router::new()
                .route("/ui", get(ui::index))
                .route("/ui/history", get(ui::history))
                .route("/ui/diagnostics", get(ui::diagnostics))
                .route("/ui/privacy-audit", get(ui::get_privacy_audit))
                .route("/ui/events", get(ui::sse_events))
                .route("/ui/stream", get(ui::mjpeg_stream))
                .route("/ui/session", get(ui::session_stream))
                .route("/ui/ws", get(ui::ws_stream))
                .route("/ui/control", post(ui::post_control))
                .route("/ui/voice", post(ui::post_voice))
                .route("/ui/teach", post(ui::post_teach).get(ui::get_teach))
                .route("/ui/journal", get(ui::get_journal))
                .route("/ui/journal/rewind", post(ui::post_journal_rewind))
                .route("/ui/vision/meta", get(ui::get_vision_meta))
                .route("/ui/vision/deltas", get(ui::vision_deltas))
                .route("/ui/vision/stream", get(ui::vision_mjpeg_stream))
                .route("/ws/live", get(ui::ws_live_video_stream))
                .route("/ui/checkpoints", get(ui::get_checkpoints))
                .route("/ui/checkpoints/import", post(ui::post_checkpoints_import))
                .layer(axum::middleware::from_fn(ui::local_only)),
        )
        .route("/.well-known/oauth-authorization-server", get(oauth::metadata))
        .route("/.well-known/oauth-authorization-server/{*rest}", get(oauth::metadata))
        .route("/.well-known/openid-configuration", get(oauth::metadata))
        .route("/.well-known/oauth-protected-resource", get(oauth::protected_resource))
        .route("/.well-known/oauth-protected-resource/{*rest}", get(oauth::protected_resource))
        .route("/oauth/register", post(oauth::register))
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/oauth/token", post(oauth::token))
        .route("/hub/join", post(hub::join))
        .route("/hub/leave", post(hub::leave))
        .route("/hub/status", get(hub::status))
        .route("/mcp", post(mcp::post).get(mcp::get).delete(mcp::delete))
        .route("/mcp/", post(mcp::post).get(mcp::get).delete(mcp::delete))
        .layer(CompressionLayer::new().gzip(true).compress_when(
            tower_http::compression::predicate::DefaultPredicate::new()
                .and(tower_http::compression::predicate::NotForContentType::new("text/event-stream")),
        ))
        .layer(RequestDecompressionLayer::new().gzip(true))
        .layer(axum::middleware::from_fn(log_req))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|e| {
            eprintln!("bind {addr} failed: {e}");
            std::process::exit(3);
        })
        .tap_io(|tcp_stream| {
            let _ = tcp_stream.set_nodelay(true);
        });
    eprintln!(
        "{} listening on http://{addr}/mcp (public: {})",
        if cfg!(windows) { "windows-mcp-rs".to_string() } else { format!("mac-mcp-rs {}", env!("CARGO_PKG_VERSION")) },
        state.cfg.public_url.as_deref().unwrap_or("-")
    );
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .await
        .expect("server");
}

async fn log_req(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    // health checks are not logged: the Windows updater uses the log's age to detect an idle server
    let path = req.uri().path();
    if path == "/health" || path == "/hub/status" {
        return next.run(req).await;
    }
    let t0 = std::time::Instant::now();
    let m = req.method().clone();
    let u = path.to_string();
    let (acc, ua, auth) = {
        let hd = req.headers();
        let h = |k: &str| -> Cow<'static, str> {
            hd.get(k)
                .and_then(|v| v.to_str().ok())
                .map(|s| Cow::Owned(s.to_string()))
                .unwrap_or(Cow::Borrowed("-"))
        };
        (h("accept"), h("user-agent"), if hd.contains_key("authorization") { "bearer" } else { "none" })
    };
    let resp = next.run(req).await;
    eprintln!(
        "{} {} {} -> {} {}ms accept={} auth={} ua={}",
        chrono::Local::now().format("%H:%M:%S%.3f"), m, u, resp.status().as_u16(), t0.elapsed().as_millis(), acc, auth, ua
    );
    resp
}

#[derive(serde::Deserialize)]
struct HealthQuery {
    detail: Option<String>,
}

async fn health_handler(
    axum::extract::State(st): axum::extract::State<Arc<AppState>>,
    axum::extract::Query(q): axum::extract::Query<HealthQuery>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if matches!(q.detail.as_deref(), Some("1" | "true")) {
        let hw = crate::vision_ring::hardware_status();
        return axum::Json(serde_json::json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "control_state": st.control.state().as_str(),
            "control_ttl_remaining_secs": st.control.remaining_ttl_secs(),
            "computer": st.control.computer(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "uptime_secs": st.control.elapsed_secs(),
            "step_count": st.control.step_count(),
            "sck_active": hw.sck_active,
            "metal_diff_ready": hw.metal_diff_ready,
            "ring_fps": crate::vision_ring::global_ring().ring_fps(),
            "zero_retention": crate::privacy::global().is_zero_retention(),
            "user_presence": crate::presence::sample_presence(),
        })).into_response();
    }
    "ok".into_response()
}

/// `[FF-04]` Plain-English `--doctor` CLI diagnostic report (TCC permissions, displays,
/// Chrome 9223 isolated profile, local codesign validity, disk space, and fleet spokes).
fn run_doctor_cli() -> i32 {
    println!("windows-mcp-rs Doctor v{} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
    println!("------------------------------------------------------------");
    let cfg = config::Config::load().ok();
    if let Some(ref c) = cfg {
        println!("Config dir:      {}", c.dir.display());
        println!("Bind target:     {}:{}", c.host, c.port);
        println!("Overlay enabled: {}", c.overlay);
    } else {
        println!("Config:          not loaded (using defaults)");
    }

    // Disk space check
    let disk = sysinfo::check_disk_space();
    if let Some(avail) = disk.get("avail_gib").and_then(|v| v.as_f64()) {
        let pct = disk.get("free_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
        println!("Disk free:       {:.2} GiB ({:.1}%)", avail, pct);
    }

    // Isolated Chrome 9223 check (never probes 9222!)
    let chrome_9223_ok = std::net::TcpStream::connect_timeout(
        &"127.0.0.1:9223".parse().unwrap(),
        std::time::Duration::from_millis(200),
    )
    .is_ok();
    println!(
        "Chrome CDP 9223: {}",
        if chrome_9223_ok { "listening (isolated profile)" } else { "idle (launches on demand)" }
    );

    #[cfg(target_os = "macos")]
    {
        let ax = unsafe { crate::mac::ffi::AXIsProcessTrusted() != 0 };
        let sc = unsafe { crate::mac::ffi::CGPreflightScreenCaptureAccess() };
        println!("macOS AX Trust:  {}", if ax { "OK (granted)" } else { "MISSING (grant Accessibility)" });
        println!("Screen Capture:  {}", if sc { "OK (granted)" } else { "MISSING (grant Screen Recording)" });
        let displays = crate::mac::sys::displays();
        println!("Displays:        {} active", displays.len());
        if let Ok(exe) = std::env::current_exe() {
            let cs = std::process::Command::new("/usr/bin/codesign")
                .args(["--verify", "--verbose=2"])
                .arg(&exe)
                .output();
            let cs_msg = match cs {
                Ok(o) if o.status.success() => "OK (valid local signature)".to_string(),
                Ok(o) => format!("WARN ({})", String::from_utf8_lossy(&o.stderr).trim()),
                Err(e) => format!("ERR ({e})"),
            };
            println!("Codesign:        {cs_msg}");
        }
    }

    if let Some(ref c) = cfg {
        if let Some(hcfg) = hub::HubCfg::from_toml(&c.raw, &c.dir) {
            let h = hub::Hub::new(hcfg);
            let nodes = h.nodes();
            println!("Fleet Hub:       {} ({} configured spoke(s))", h.cfg.name, nodes.len());
            for n in nodes {
                let drift = if !n.version.is_empty() && n.version != env!("CARGO_PKG_VERSION") {
                    " [version_drift]"
                } else {
                    ""
                };
                println!("  - {} ({}, v{}){}", n.name, n.os, n.version, drift);
            }
        } else {
            println!("Fleet Hub:       standalone / local-only");
        }
    }
    println!("------------------------------------------------------------");
    println!("Doctor check complete.");
    0
}
