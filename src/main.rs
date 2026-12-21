#![recursion_limit = "256"]
#![allow(non_upper_case_globals, dead_code)]
//! windows-mcp-rs: native Rust, windows-mcp compatible MCP server (Streamable HTTP + OAuth 2.0 PKCE).
//! Runs on Windows (UI Automation) and macOS (Accessibility). No local approval popups, no telemetry.

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
compile_error!("windows-mcp-rs supports Windows, macOS, and Linux");

mod action_journal;
mod action_receipt;
mod awake;
mod agent;
mod grid;
mod workbook;
mod ax_diff;
mod grounder;
mod browser;
mod cdp;
mod cdp_pool;
mod config;
mod client;
mod control;
mod durable;
mod effect;
mod escalate;
mod undo;
mod frames;
mod hub;
#[cfg(any(target_os = "macos", test))]
mod ids;
mod ink;
mod interrupt;
mod lifecycle_lock;
#[cfg(target_os = "macos")]
mod ios;
mod macro_runner;
mod presence;
mod pilot;
mod media;
#[cfg(target_os = "macos")]
mod live_view;
mod reel;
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
#[cfg(all(windows, feature = "overlay-demo"))]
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
    pub sessions: client::Sessions,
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
    if argv.get(1).map(String::as_str) == Some("--zero-gap-check") {
        let rep = pilot::zero_gap::run_zero_gap_selfcheck();
        println!(
            "{}",
            serde_json::to_string(&rep).unwrap_or_else(|_| "{}".into())
        );
        if rep["ok"].as_bool() != Some(true) {
            std::process::exit(1);
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--emit-conformance-report") {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime for conformance report");
        let rep = rt.block_on(ui::emit_conformance_report_json());
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
        );
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--local-models") {
        let pin = argv.get(2).map(String::as_str);
        let inv = pilot::local_models::collect_live_local_inventory(pin);
        println!(
            "{}",
            serde_json::to_string(&inv).unwrap_or_else(|_| "{}".into())
        );
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--local-probe") {
        let mut prompt: Option<String> = None;
        let mut vision_prompt: Option<String> = None;
        let mut image_path: Option<std::path::PathBuf> = None;
        let mut warm_rounds: usize = 1;
        let mut warm_ttl: Option<u64> = None;
        let mut test_idle_ttl = false;
        let mut i = 2usize;
        while i < argv.len() {
            match argv[i].as_str() {
                "--image" if i + 1 < argv.len() => {
                    image_path = Some(std::path::PathBuf::from(&argv[i + 1]));
                    i += 2;
                }
                "--prompt" if i + 1 < argv.len() => {
                    prompt = Some(argv[i + 1].clone());
                    i += 2;
                }
                "--vision-prompt" if i + 1 < argv.len() => {
                    vision_prompt = Some(argv[i + 1].clone());
                    i += 2;
                }
                "--warm-rounds" if i + 1 < argv.len() => {
                    warm_rounds = argv[i + 1].parse::<usize>().unwrap_or(1);
                    i += 2;
                }
                "--warm-ttl" if i + 1 < argv.len() => {
                    warm_ttl = argv[i + 1].parse::<u64>().ok();
                    i += 2;
                }
                "--test-idle-ttl" => {
                    test_idle_ttl = true;
                    i += 1;
                }
                other if prompt.is_none() && !other.starts_with("--") => {
                    prompt = Some(other.to_string());
                    i += 1;
                }
                _ => i += 1,
            }
        }
        #[cfg(target_os = "macos")]
        {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("local-probe tokio runtime");
            match rt.block_on(pilot::local::run_local_probe_ex(
                prompt.as_deref(),
                image_path.as_deref(),
                vision_prompt.as_deref(),
                warm_rounds,
                warm_ttl,
                test_idle_ttl,
            )) {
                Ok(v) => {
                    println!("{}", serde_json::to_string(&v).unwrap_or_else(|_| "{}".into()));
                }
                Err(e) => {
                    println!(
                        "{}",
                        serde_json::json!({"ok": false, "error": e})
                    );
                    std::process::exit(1);
                }
            }
            return;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (prompt, vision_prompt, image_path, warm_rounds, warm_ttl, test_idle_ttl);
            println!(
                "{}",
                serde_json::json!({"ok": false, "error": "local_probe_supported_on_macos_only"})
            );
            std::process::exit(1);
        }
    }
    if argv.get(1).map(String::as_str) == Some("--spoke-status") {
        let cfg_path = config::config_dir().join("config.toml");
        let port = if cfg_path.is_file() {
            config::Config::load_args(Vec::new(), cfg_path)
                .map(|c| c.port)
                .unwrap_or(8000)
        } else {
            8000
        };
        let live = pilot::spoke_status::probe_local_hub_health(port, 150);
        let card = pilot::spoke_status::collect_live_spoke_card(live, live, None);
        println!(
            "{}",
            serde_json::to_string(&card).unwrap_or_else(|_| "{}".into())
        );
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--ready-check") {
        let repair = argv.iter().skip(2).any(|a| a == "--fix");
        #[cfg(target_os = "macos")]
        let seen = Some(doctor_live_probes());
        #[cfg(not(target_os = "macos"))]
        let seen = None;
        let report = pilot::ready_check::run_live_ready_check(seen, repair);
        println!(
            "{}",
            serde_json::to_string(&report).unwrap_or_else(|_| "{}".into())
        );
        let code = report.exit_code();
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--assess-artifact") {
        let Some(path) = argv.get(2) else {
            eprintln!("usage: --assess-artifact <path> [required_section...]");
            std::process::exit(2);
        };
        let reqs: Vec<&str> = argv.iter().skip(3).map(String::as_str).collect();
        match pilot::artifact_assessor::assess_artifact_path(std::path::Path::new(path), &reqs) {
            pilot::artifact_assessor::ArtifactVerdict::Approved { summary } => {
                println!("{}", serde_json::json!({"approved": true, "path": path, "summary": summary}));
            }
            pilot::artifact_assessor::ArtifactVerdict::Blocked { issues } => {
                let items: Vec<_> = issues
                    .into_iter()
                    .map(|i| serde_json::json!({"kind": i.kind, "detail": i.detail}))
                    .collect();
                println!("{}", serde_json::json!({"approved": false, "path": path, "issues": items}));
                std::process::exit(2);
            }
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--verify-live-ws") {
        let cycles: u64 = argv
            .get(2)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(200);
        match pilot::live_stream_ws::run_loopback_rfc6455_selftest(cycles) {
            Ok(summary) => println!("{summary}"),
            Err(err) => {
                eprintln!("live ws selftest error: {err}");
                std::process::exit(2);
            }
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--verify-bg-ax") {
        let rep = pilot::bg_ax_verify::run_bg_ax_selftest();
        println!(
            "{}",
            serde_json::to_string(&rep).unwrap_or_else(|_| "{}".into())
        );
        if !rep.ok {
            std::process::exit(2);
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--verify-deploy-health") {
        let exp_ver = argv.get(2).map(String::as_str);
        let exp_secret = argv.get(3).map(String::as_str);
        let rep = pilot::deploy_freshness::run_live_deploy_health_check(exp_ver, exp_secret);
        println!(
            "{}",
            serde_json::to_string(&rep).unwrap_or_else(|_| "{}".into())
        );
        if !rep.ok {
            std::process::exit(rep.exit_code);
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--sys-tx-stress-worker") {
        let (Some(tx_root), Some(mode)) = (argv.get(2), argv.get(3)) else {
            eprintln!("usage: --sys-tx-stress-worker <tx_root> <begin_mutate_hold|recover_all|verify_rollback> [args...]");
            std::process::exit(2);
        };
        let root = std::path::Path::new(tx_root);
        match mode.as_str() {
            "recover_all" => {
                let reports = pilot::sys_tx::SysTransaction::recover_all_orphans(root);
                println!("{}", serde_json::json!({"mode": "recover_all", "reports": reports}));
            }
            "begin_mutate_hold" => {
                let (Some(tx_id), Some(f1), Some(f2), Some(f_new)) =
                    (argv.get(4), argv.get(5), argv.get(6), argv.get(7))
                else {
                    eprintln!("usage: --sys-tx-stress-worker <tx_root> begin_mutate_hold <tx_id> <f1> <f2> <f_new>");
                    std::process::exit(2);
                };
                let targets = [
                    std::path::Path::new(f1),
                    std::path::Path::new(f2),
                    std::path::Path::new(f_new),
                ];
                let _tx = match pilot::sys_tx::SysTransaction::begin(root, tx_id, &targets) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("sys_tx begin error: {e}");
                        std::process::exit(2);
                    }
                };
                let _ = std::fs::write(f1, b"CORRUPTED_BEFORE_SIGKILL_1\n");
                let _ = std::fs::write(f2, b"CORRUPTED_BEFORE_SIGKILL_2\n");
                let _ = std::fs::write(f_new, b"ORPHAN_NEW_FILE\n");
                println!(
                    "{}",
                    serde_json::json!({"state": "READY_FOR_SIGKILL", "tx_id": tx_id, "pid": std::process::id()})
                );
                let _ = std::io::Write::flush(&mut std::io::stdout());
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            }
            "verify_rollback" => {
                let (Some(tx_id), Some(cmd), Some(f1), Some(f2), Some(f_new)) =
                    (argv.get(4), argv.get(5), argv.get(6), argv.get(7), argv.get(8))
                else {
                    eprintln!("usage: --sys-tx-stress-worker <tx_root> verify_rollback <tx_id> <cmd> <f1> <f2> <f_new>");
                    std::process::exit(2);
                };
                let targets = [
                    std::path::Path::new(f1),
                    std::path::Path::new(f2),
                    std::path::Path::new(f_new),
                ];
                let tx = match pilot::sys_tx::SysTransaction::begin(root, tx_id, &targets) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("sys_tx begin error: {e}");
                        std::process::exit(2);
                    }
                };
                let _ = std::fs::write(f1, b"MUTATED_BY_TEST_1\n");
                let _ = std::fs::write(f2, b"MUTATED_BY_TEST_2\n");
                let _ = std::fs::write(f_new, b"NEW_FILE_BY_TEST\n");
                match tx.verify_and_finalize(|| {
                    pilot::sys_tx::run_verify_cmd(cmd, std::time::Duration::from_secs(10))
                        .map(|_| ())
                }) {
                    Ok(_) => {
                        println!("{}", serde_json::json!({"status": "COMMITTED", "tx_id": tx_id}));
                    }
                    Err(rep) => {
                        println!("{}", serde_json::json!({"status": "ROLLED_BACK", "report": rep}));
                        std::process::exit(2);
                    }
                }
            }
            other => {
                eprintln!("unknown sys_tx mode: {other}");
                std::process::exit(2);
            }
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--goal-stress-worker") {
        let (Some(db), Some(gid), Some(total_s), Some(stop_s), Some(log_path)) =
            (argv.get(2), argv.get(3), argv.get(4), argv.get(5), argv.get(6))
        else {
            eprintln!("usage: --goal-stress-worker <db> <goal_id> <total_steps> <stop_after|all> <side_effect_log> [--hold-for-sigkill]");
            std::process::exit(2);
        };
        let total: usize = total_s.parse().unwrap_or(60);
        let stop_after = if stop_s == "all" { None } else { stop_s.parse::<usize>().ok() };
        let hold = argv.iter().any(|a| a == "--hold-for-sigkill");
        match pilot::goal_store::run_stress_worker_step_loop(
            std::path::Path::new(db),
            gid,
            total,
            stop_after,
            std::path::Path::new(log_path),
        ) {
            Ok((completed, ran_now)) => {
                println!(
                    "{}",
                    serde_json::json!({"goal_id": gid, "completed": completed, "executed_now": ran_now, "total": total})
                );
                let _ = std::io::Write::flush(&mut std::io::stdout());
                if hold && completed < total {
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }
                }
            }
            Err(err) => {
                eprintln!("goal stress worker error: {err}");
                std::process::exit(2);
            }
        }
        return;
    }
    if argv.get(1).map(String::as_str) == Some("--verify-replay-trace") {
        let Some(path) = argv.get(2) else {
            eprintln!("usage: --verify-replay-trace <trace.jsonl>");
            std::process::exit(2);
        };
        match pilot::replay_trace::ReplayTrace::load_jsonl(std::path::Path::new(path)) {
            Ok(trace) => {
                let report = pilot::replay_trace::LiteReplayRunner::replay(&trace, false, |step| {
                    Ok(format!("dry-run {}:{}", step.step_id, step.tool))
                });
                let summary = serde_json::json!({
                    "trace_id": trace.trace_id,
                    "goal": trace.goal,
                    "total_steps": trace.steps.len(),
                    "safe_steps_replayed": report.steps_replayed,
                    "model_tokens_used": report.model_tokens_used,
                    "halted_at": report.halted_at.map(|(seq, reason)| serde_json::json!({"seq": seq, "reason": reason})),
                });
                println!("{summary}");
            }
            Err(err) => {
                eprintln!("replay trace error: {err}");
                std::process::exit(2);
            }
        }
        return;
    }
    #[cfg(unix)]
    if argv.get(1).map(String::as_str)==Some("--pilot-review-worker") {
        if pilot::reviews::worker().is_err(){std::process::exit(2)}
        return;
    }
    #[cfg(unix)]
    if matches!(argv.get(1).map(|s| s.as_str()),Some("--stdio"|"--fleet-stdio")) {
        match pilot::stdio::run(argv[1]=="--fleet-stdio"){
            Ok(pilot::stdio::Relayed::Done)=>{}
            Ok(pilot::stdio::Relayed::NoServer)=>serve_pipes(),
            Err(e)=>{
                eprintln!("Cannot connect to CircuitPaw Pilot: {e}");
                std::process::exit(3);
            }
        }
        return;
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--local-engine"){
        let served=tokio::runtime::Builder::new_current_thread().enable_all().build()
            .and_then(|rt|rt.block_on(pilot::local::serve()));
        if served.is_err(){std::process::exit(3)}
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--openai-engine"){
        let served=tokio::runtime::Builder::new_current_thread().enable_all().build()
            .and_then(|rt|rt.block_on(pilot::openai::serve()));
        if served.is_err(){std::process::exit(3)}
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--claude-engine"){
        let Some(binary)=argv.get(2) else{std::process::exit(2)};
        let billing=argv.get(3).and_then(|s|pilot::picker::BillingMode::parse(s)).unwrap_or_default();
        let served=tokio::runtime::Builder::new_current_thread().enable_all().build()
            .and_then(|rt|rt.block_on(pilot::claude::serve(binary.into(),billing)));
        if served.is_err(){std::process::exit(3)}
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--acp-engine"){
        let Some(binary)=argv.get(2) else{std::process::exit(2)};
        let served=tokio::runtime::Builder::new_current_thread().enable_all().build()
            .and_then(|rt|rt.block_on(pilot::acp::serve(binary.into(),argv[3..].to_vec())));
        if served.is_err(){std::process::exit(3)}
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--acp-tools"){
        let Some(socket)=argv.get(2) else{std::process::exit(2)};
        if pilot::acp::relay(socket).is_err(){std::process::exit(3)}
        return
    }
    #[cfg(target_os="macos")]
    if matches!(argv.get(1).map(String::as_str),Some("--check-claude"|"--open-claude")){
        match pilot::client_setup::interactive_claude(argv[1]=="--open-claude"){
            Ok(status)=>println!("{status}"),
            Err(msg)=>{eprintln!("{msg}");std::process::exit(2)}
        }
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--provider-readiness"){
        println!("{}",pilot::client_setup::provider_readiness());
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--office-text"){
        if pilot::office::run(argv.get(2).map(String::as_str).unwrap_or("")).is_err(){std::process::exit(2)}
        return
    }
    #[cfg(target_os="macos")]
    if argv.get(1).map(String::as_str)==Some("--check-clients"){
        println!("{}",pilot::client_check::run());
        return
    }
    #[cfg(unix)]
    if argv.get(1).map(String::as_str)==Some("--connect-installed"){
        println!("{}",pilot::client_setup::connect_installed(&argv[2..]));
        return
    }
    #[cfg(unix)]
    if argv.get(1).map(String::as_str)==Some("--client-status"){
        println!("{}",pilot::client_setup::status());
        return
    }
    #[cfg(unix)]
    if matches!(argv.get(1).map(String::as_str),Some("--install-client"|"--remove-client")){
        match pilot::client_setup::change(argv.get(2).map(String::as_str).unwrap_or(""),argv[1]=="--remove-client"){
            Ok(summary)=>println!("{summary}"),
            Err(e)=>{eprintln!("{e}");std::process::exit(2)}
        }
        return
    }
    #[cfg(target_os="macos")]
    if matches!(argv.get(1).map(String::as_str),Some("--check-codex"|"--list-models"|"--check-connection"|"--check-plan"|"--check-realtime")){
        let Ok(path)=pilot::stdio::default_ui_path() else{std::process::exit(3)};
        let Some(base)=path.parent() else{std::process::exit(3)};
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        if argv[1]!="--check-codex"{
            let query=if argv[1]=="--check-plan"{rt.block_on(pilot::codex::plan_check(base))}
            else if argv[1]=="--check-realtime"{rt.block_on(pilot::codex::check_realtime(base))}
            else if argv[1]=="--check-connection"{rt.block_on(pilot::codex::check_connection(base))}
            else{rt.block_on(pilot::codex::catalog(base))};
            match query{
                Ok(choices)=>println!("{choices}"),
                Err(reason)=>{eprintln!("{reason}");std::process::exit(2)}
            }
            return;
        }
        match rt.block_on(pilot::codex::probe(base)){
            Ok(())=>println!("Codex signed in with ChatGPT. No model request made."),
            Err(reason)=>{eprintln!("{reason}");std::process::exit(2)}
        }
        return;
    }
    if argv.get(1).map(|s| s.as_str()) == Some("--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    #[cfg(target_os="macos")]
    if argv.get(1).is_some_and(|s|s=="--verify-grid") {
        let check = || -> Result<usize,String> {
            if argv.len()!=4 {return Err("usage: --verify-grid spec.json saved.xlsx".into());}
            let grid=grid::Grid::parse(&serde_json::from_slice(&std::fs::read(&argv[2]).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?)?;
            workbook::verify(&std::fs::read(&argv[3]).map_err(|e|e.to_string())?,&grid)
        };
        match check(){ Ok(n)=>println!("Verified {n} exact saved Excel fills."),Err(e)=>{eprintln!("{e}");std::process::exit(1);} }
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
    #[cfg(all(windows, feature = "overlay-demo"))]
    if argv.iter().any(|a| a == "--overlay-demo") {
        let arg_after = |k: &str| argv.windows(2).find(|w| w[0] == k).map(|w| w[1].clone());
        let secs = arg_after("--overlay-demo-secs").and_then(|s| s.parse::<u64>().ok()).unwrap_or(26);
        let theme = arg_after("--overlay-theme").unwrap_or_else(|| "halftone".into());
        overlay_demo::run_demo(secs, &theme);
        return;
    }
    #[cfg(all(windows, feature = "overlay-demo"))]
    if let Some(dir) = argv.windows(2).find(|w| w[0] == "--overlay-dump-png").map(|w| w[1].clone()) {
        overlay_demo::dump_png(std::path::Path::new(&dir));
        return;
    }
    if argv.get(1).map(|s| s.as_str()) == Some("hub") {
        std::process::exit(hub::cli(&argv[2..]));
    }
    #[cfg(unix)]
    if argv.get(1).map(String::as_str)==Some("--peer-session"){
        if let Err(e)=pilot::mesh::session(argv.get(2).map(String::as_str).unwrap_or("")){
            eprintln!("Peer unavailable: {e}");std::process::exit(3);
        }
        return;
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
    run_engine(rt,cfg,if local_only_flag{Front::LocalOnly}else{Front::Network});
}

/// ReplayKit, NSWorkspace and ScreenCaptureKit deliver callbacks on the
/// main queue. Parking that thread inside block_on traps callbacks for the
/// lifetime of the process. Keep application work on the Tokio workers.
fn run_engine(rt:tokio::runtime::Runtime,cfg:config::Config,front:Front) {
    #[cfg(target_os="macos")]
    {
        use mac::ffi::*;
        let task=rt.spawn(serve(cfg,front));
        while !task.is_finished(){
            unsafe {
                let pool=objc_autoreleasePoolPush();
                let status=CFRunLoopRunInMode(kCFRunLoopDefaultMode,0.10,0);
                objc_autoreleasePoolPop(pool);
                if status==1 { std::thread::sleep(std::time::Duration::from_millis(10)); }
            }
        }
        rt.block_on(task).expect("engine");
    }
    #[cfg(not(target_os="macos"))]
    rt.block_on(serve(cfg,front));
}

/// Where this process takes its agents from.
#[derive(Clone,Copy,PartialEq)]
enum Front {
    /// HTTP, and the other computers if a hub is set up.
    Network,
    /// HTTP on this machine only.
    LocalOnly,
    /// One agent on this process's own input and output.
    Pipes,
}

/// `--stdio` with nothing running: one agent, no port, no key, no service.
#[cfg(unix)]
fn serve_pipes() {
    let cfg = match config::Config::load_or_default() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            std::process::exit(2);
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    run_engine(rt,cfg,Front::Pipes);
    // The agent has gone. A thread still reading keys must not keep this alive.
    std::process::exit(0);
}

async fn serve(mut cfg: config::Config, front: Front) {
    let local_only_mode = front == Front::LocalOnly;
    if std::env::var_os("PILOT_DESKTOP").is_some(){cfg.host="127.0.0.1".into();}
    if local_only_mode {
        cfg.host = "127.0.0.1".to_string();
        eprintln!("windows-mcp-rs v{} starting in --local-only native device mode (127.0.0.1:{}, zero remote peer polling)", env!("CARGO_PKG_VERSION"), cfg.port);
    }
    #[cfg(target_os="macos")]
    if let Some(owner)=std::env::var("PILOT_PARENT_PID").ok().and_then(|v|v.parse::<i32>().ok()).filter(|p|*p>1){
        // The private app instance must not keep listening if its UI crashes.
        extern "C" {fn getppid()->i32;}
        tokio::spawn(async move{
            loop{
                if unsafe {getppid()}!=owner {
                    interrupt::global().trigger_abort(interrupt::AbortReason::Manual);
                    std::process::exit(0);
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        });
    }
    privacy::global().set_active_config_dir(cfg.dir.clone());
    targeting::global_targeting().load_from_dir(&cfg.dir);
    for rep in pilot::sys_tx::SysTransaction::recover_all_orphans(&cfg.dir.join("tx")) {
        eprintln!(
            "sys_tx: recovered orphan {} (restored={}, removed_new={}, integrity={})",
            rep.tx_id, rep.restored_files, rep.removed_new_files, rep.integrity_verified
        );
    }
    #[cfg(target_os = "macos")]
    mac::startup();
    let worker = worker::Worker::start();
    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse().expect("bind address");
    let oauth = oauth::OAuth::new(&cfg);
    // Older Pilot builds generated a local-only config without a hub table.
    // Add our default in memory, respecting any explicit user configuration.
    if std::env::var_os("PILOT_DUAL").is_some() && std::env::var_os("PILOT_DESKTOP").is_some() && cfg.raw.get("hub").is_none(){
        if let Some(raw)=cfg.raw.as_table_mut() {
            let mut hub=toml::Table::new();
            hub.insert("name".into(),toml::Value::String("This Mac".into()));
            hub.insert("nodes_file".into(),toml::Value::String("pilot-peers.json".into()));
            raw.insert("hub".into(),toml::Value::Table(hub));
        }
    }
    let hub = if local_only_mode {
        None
    } else {
        hub::HubCfg::from_toml(&cfg.raw, &cfg.dir).map(|h| Arc::new(hub::Hub::new(h)))
    };
    let node = if local_only_mode || std::env::var_os("PILOT_DESKTOP").is_some() {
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
        if std::env::var_os("PILOT_DESKTOP").is_none() || mac::ax::trusted(){
            interrupt::start_macos_monitor(control.clone(), overlay.clone());
        }
    }
    #[cfg(windows)]
    {
        interrupt::start_windows_monitor(control.clone(), overlay.clone());
    }
    #[cfg(target_os="linux")]
    linux::x11::start_hotkeys(control.clone());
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
    #[cfg(target_os="macos")]
    pilot::availability::monitor(&state);
    #[cfg(target_os="macos")]
    mac::look::warm_up_reading();
    if let Some(h) = &state.hub {
        eprintln!("hub: \"{}\" with {} other computer(s): {}", h.cfg.name, h.nodes().len(), h.names_for_description());
        h.start_health_loop();
    }
    hub::start_announce(&state);
    #[cfg(unix)]
    if let Some(path)=std::env::var_os("PILOT_SOCKET"){
        if std::env::var_os("PILOT_DESKTOP").is_some(){pilot::reviews::follow_stop();}
        if let Err(e)=pilot::socket::bind(path.into(),state.clone()){
            eprintln!("Cannot bind Pilot socket: {e}");
            std::process::exit(3);
        }
    }

    #[cfg(target_os = "macos")]
    mac::overlay::register_app_state(Arc::downgrade(&state));
    ui::start_teach_anchor_tracker(state.clone());
    #[cfg(unix)]
    if front == Front::Pipes {
        if let Err(e)=pilot::stdio::pipes(state).await{eprintln!("Agent connection lost: {e}");}
        return;
    }
    #[cfg(unix)]
    if std::env::var_os("PILOT_PEER_SESSION").is_some() {
        pilot::mesh::lifetime(state.clone());
        return std::future::pending::<()>().await;
    }
    if std::env::var_os("PILOT_DESKTOP").is_some() {
        // A previous test server can own 8010. A local agent can still use the
        // app over --stdio. Never displace a listener or try a different port.
        if state.cfg.auth_key.is_none() && state.cfg.api_keys.is_empty() {
            return std::future::pending::<()>().await;
        }
        let Ok(listener)=tokio::net::TcpListener::bind(addr).await else{
            eprintln!("Pilot is using local stdio only. Port {} already in use.",addr.port());
            return std::future::pending::<()>().await;
        };
        let desktop=Router::new()
            .route("/health",get(health_handler))
            .route("/hub/status",get(hub::status))
            .route("/mcp",post(mcp::post).get(mcp::get).delete(mcp::delete))
            .route("/mcp/",post(mcp::post).get(mcp::get).delete(mcp::delete))
            .with_state(state);
        let _=axum::serve(listener,desktop.into_make_service_with_connect_info::<SocketAddr>()).await;
        return;
    }
    scheduler::start_background_loop(state.clone());

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/media/{id}", get(media::serve_media))
        .merge(
            Router::new()
                .route("/ui", get(ui::index))
                .route("/ui/history", get(ui::history))
                .route("/ui/diagnostics", get(ui::diagnostics))
                .route("/ui/spoke", get(ui::get_spoke_status))
                .route("/ui/local-models", get(ui::get_local_models))
                .route("/ui/local-models/warm", post(ui::post_local_models_warm))
                .route("/ui/fleet", get(ui::get_fleet_drawer))
                .route("/ui/efficiency", get(ui::get_efficiency_ledger))
                .route("/ui/phone-command", post(ui::post_phone_command))
                .route("/ui/phone-admin", post(ui::post_phone_admin))
                .route("/ui/phone-handoff", post(ui::post_phone_handoff))
                .route("/ui/privacy-audit", get(ui::get_privacy_audit))
                .route("/ui/privacy-status", get(ui::get_privacy_status))
                .route("/ui/privacy-wipe", post(ui::post_privacy_wipe))
                .route("/ui/goal-edit", post(ui::post_goal_edit))
                .route(
                    "/ui/goal-recipes",
                    get(ui::get_goal_recipes).post(ui::post_goal_recipes),
                )
                .route(
                    "/ui/session-continuity",
                    get(ui::get_session_continuity).post(ui::post_session_continuity),
                )
                .route(
                    "/ui/fleet-heal",
                    get(ui::get_fleet_heal).post(ui::post_fleet_heal),
                )
                .route("/ui/fleet-reconnect", post(ui::post_fleet_reconnect))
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

    // For explicit ports, acquire the OS lifecycle lock BEFORE binding so duplicate
    // instances fail immediately. For ephemeral port 0, bind first and lock the
    // OS-assigned port so concurrent ephemeral servers never collide on server-0.lock.
    let mut _lifecycle_lock = if state.cfg.port != 0 {
        match lifecycle_lock::LifecycleLock::try_acquire(&state.cfg.dir, state.cfg.port) {
            Ok(guard) => Some(guard),
            Err(err) => {
                eprintln!("lifecycle lock busy ({err}); refusing to clobber active server");
                std::process::exit(3);
            }
        }
    } else {
        None
    };

    let raw_listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|e| {
            eprintln!("bind {addr} failed: {e}");
            std::process::exit(3);
        });
    let bound_addr = raw_listener.local_addr().unwrap_or(addr);
    if _lifecycle_lock.is_none() && bound_addr.port() != 0 {
        _lifecycle_lock = lifecycle_lock::LifecycleLock::try_acquire(&state.cfg.dir, bound_addr.port()).ok();
    }
    let listener = raw_listener.tap_io(|tcp_stream| {
        let _ = tcp_stream.set_nodelay(true);
    });
    #[cfg(target_os = "macos")]
    {
        // Warm the CoreGraphics WindowServer Mach connection once before serving traffic so
        // the very first Batch focus-hijack fence check runs in sub-millisecond time.
        let _ = crate::mac::sys::frontmost_app_name_cg();
    }
    eprintln!(
        "{} listening on http://{bound_addr}/mcp (public: {})",
        if cfg!(windows) { "windows-mcp-rs".to_string() } else { format!("mac-mcp-rs {}", env!("CARGO_PKG_VERSION")) },
        state.cfg.public_url.as_deref().unwrap_or("-")
    );
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server");
    #[cfg(target_os = "macos")]
    {
        let _ = pilot::local::stop_warm_supervisor("server_shutdown").await;
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            let _ = sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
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
    // Everything printed is also kept, so a run launched as an app (no terminal) leaves a file to read.
    let mut report = String::new();
    macro_rules! say {
        ($($a:tt)*) => {{
            let line = format!($($a)*);
            println!("{line}");
            report.push_str(&line);
            report.push('\n');
        }};
    }
    #[allow(unused_mut, unused_assignments)]
    let mut probe_exit = 0;
    say!("windows-mcp-rs Doctor v{} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
    say!("------------------------------------------------------------");
    let cfg = config::Config::load().ok();
    if let Some(ref c) = cfg {
        say!("Config dir:      {}", c.dir.display());
        say!("Bind target:     {}:{}", c.host, c.port);
        say!("Overlay enabled: {}", c.overlay);
    } else {
        say!("Config:          not loaded (using defaults)");
    }

    // Disk space check
    let disk = sysinfo::check_disk_space();
    if let Some(avail) = disk.get("avail_gib").and_then(|v| v.as_f64()) {
        let pct = disk.get("free_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
        say!("Disk free:       {:.2} GiB ({:.1}%)", avail, pct);
    }

    // Isolated Chrome 9223 check (never probes 9222!)
    let chrome_9223_ok = std::net::TcpStream::connect_timeout(
        &"127.0.0.1:9223".parse().unwrap(),
        std::time::Duration::from_millis(200),
    )
    .is_ok();
    say!(
        "Chrome CDP 9223: {}",
        if chrome_9223_ok { "listening (isolated profile)" } else { "idle (launches on demand)" }
    );

    #[cfg(target_os = "macos")]
    {
        // The flags are only a list. Read one live thing per permission and judge that.
        let seen = doctor_live_probes();
        let findings = pilot::probes::judge(&seen);
        for f in &findings {
            say!("{:<16} {}: {}", f.what, f.grade.label(), f.say);
        }
        say!("                 (permissions belong to the app that launches this check: from Terminal they are Terminal's. For Pilot's own, run this from a shell Pilot gives you, or read doctor.txt in the config folder)");
        probe_exit = pilot::probes::exit_code(&findings);
        let displays = crate::mac::sys::displays();
        say!("Displays:        {} active", displays.len());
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
            say!("Codesign:        {cs_msg}");
        }
    }

    if let Some(ref c) = cfg {
        if let Some(hcfg) = hub::HubCfg::from_toml(&c.raw, &c.dir) {
            let h = hub::Hub::new(hcfg);
            let nodes = h.nodes();
            say!("Fleet Hub:       {} ({} configured spoke(s))", h.cfg.name, nodes.len());
            for n in nodes {
                let drift = if !n.version.is_empty() && n.version != env!("CARGO_PKG_VERSION") {
                    " [version_drift]"
                } else {
                    ""
                };
                say!("  - {} ({}, v{}){}", n.name, n.os, n.version, drift);
            }
        } else {
            say!("Fleet Hub:       standalone / local-only");
        }
    }
    say!("------------------------------------------------------------");
    say!("Doctor check complete.");
    // The report lands beside the settings even when the settings file did not load.
    let report_dir = config::config_dir();
    if report_dir.is_dir() {
        use std::io::Write;
        let path = report_dir.join("doctor.txt");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut f) = opts.open(&path) {
            let _ = f.write_all(report.as_bytes());
        }
    }
    probe_exit
}

/// Measure, never prompt: the frame capture runs only when the list already says yes,
/// because asking for a capture without the permission can raise the system dialog.
#[cfg(target_os = "macos")]
fn doctor_live_probes() -> pilot::probes::Seen {
    use pilot::probes::{frame_has_content, names_visible, Probe, Seen};
    let ax_flag = unsafe { crate::mac::ffi::AXIsProcessTrusted() != 0 };
    let screen_flag = unsafe { crate::mac::ffi::CGPreflightScreenCaptureAccess() };
    let rows = crate::mac::sys::doctor_window_rows();
    let ax_read = if !ax_flag {
        Probe::Failed
    } else {
        let mut pids: Vec<i32> = Vec::new();
        if let Some(p) = crate::mac::sys::front_pid() {
            pids.push(p);
        }
        for (pid, other, _) in &rows {
            if *other && !pids.contains(pid) && pids.len() < 5 {
                pids.push(*pid);
            }
        }
        if pids.is_empty() {
            Probe::NotTried
        } else if pids.iter().any(|p| crate::mac::ax::El::app(*p).str_attr("AXRole").as_deref() == Some("AXApplication")) {
            Probe::Worked
        } else {
            Probe::Failed
        }
    };
    let names = if screen_flag {
        let shaped: Vec<(bool, bool, &str)> = rows.iter().map(|(_, other, t)| (true, *other, t.as_str())).collect();
        names_visible(&shaped)
    } else {
        Probe::Failed
    };
    let frame = if screen_flag {
        let area = crate::mac::ffi::CGRect { origin: Default::default(), size: crate::mac::ffi::CGSize { width: 128.0, height: 128.0 } };
        match crate::mac::ffi::capture_region_bgra_in_memory(area, None) {
            Some((buf, _, _, _)) => frame_has_content(&buf),
            None => Probe::Failed,
        }
    } else {
        Probe::Failed
    };
    Seen { ax_flag, ax_read, screen_flag, names, frame }
}
