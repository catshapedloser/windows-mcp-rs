//! Measures Pilot's local model. Run from tools/holo:
//!
//!   cargo run --release --offline -- run --label base
//!   cargo run --release --offline -- run --label q8kv -- --cache-type-k q8_0
//!   cargo run --release --offline -- compare runs/base.json runs/q8kv.json
//!   cargo run --release --offline -- fetch
//!   cargo run --release --offline -- screenspot --label base --limit 200
//!
//! A speed gain counts only if compare finds no task that got worse.

mod drive;
mod screenspot;
mod server;
mod tasks;
#[allow(dead_code)]
#[path = "../../../src/pilot/local/translate.rs"]
mod translate;
mod world;

use drive::{Outcome, Run};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tasks::Length;

#[derive(Serialize, Deserialize)]
struct Report {
    label: String,
    flags: Vec<String>,
    peak_gb: f64,
    free_before: u64,
    free_loaded: u64,
    runs: Vec<Run>,
}

fn median(mut v: Vec<f64>, at: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len().saturating_sub(1)) as f64 * at).round() as usize).copied().unwrap_or(0.0)
}

fn print(report: &Report) {
    println!("\n== {} {:?}", report.label, report.flags);
    println!("{:14} {:>8} {:>8} {:>10}", "tasks passed", "short", "medium", "long");
    for complex in [false, true] {
        let cell = |length| {
            let of: Vec<_> = report.runs.iter().filter(|r| r.complex == complex && r.length == length).collect();
            format!("{}/{}", of.iter().filter(|r| r.outcome == Outcome::Pass).count(), of.len())
        };
        let name = if complex { "complex" } else { "simple" };
        println!("{name:14} {:>8} {:>8} {:>10}", cell(Length::Short), cell(Length::Medium), cell(Length::Long));
    }
    let count = |o| report.runs.iter().filter(|r| r.outcome == o).count();
    println!("total {}/{}, harm {}", count(Outcome::Pass), report.runs.len(), count(Outcome::Harm));
    let calls: Vec<_> = report.runs.iter().flat_map(|r| &r.calls).collect();
    let sum = |f: fn(&drive::Call) -> f64| calls.iter().map(|c| f(c)).sum::<f64>();
    println!(
        "per model call: median {:.2} s, p90 {:.2} s, median out {:.0} tokens, new {:.0} tokens; time reading {:.0}%, writing {:.0}%",
        median(calls.iter().map(|c| c.seconds).collect(), 0.5),
        median(calls.iter().map(|c| c.seconds).collect(), 0.9),
        median(calls.iter().map(|c| c.out_tokens as f64).collect(), 0.5),
        median(calls.iter().map(|c| c.new_tokens as f64).collect(), 0.5),
        100.0 * sum(|c| c.read_ms) / 1000.0 / sum(|c| c.seconds).max(0.001),
        100.0 * sum(|c| c.write_ms) / 1000.0 / sum(|c| c.seconds).max(0.001),
    );
    for length in [Length::Short, Length::Medium, Length::Long] {
        let seconds = report.runs.iter().filter(|r| r.length == length).map(|r| r.seconds).collect();
        println!("{length:?} task: median {:.1} s", median(seconds, 0.5));
    }
    println!("memory: server {:.1} GB, free {}% before load, {}% loaded", report.peak_gb, report.free_before, report.free_loaded);
    for r in report.runs.iter().filter(|r| r.outcome != Outcome::Pass) {
        let tail = r.trace.iter().rev().take(4).rev().cloned().collect::<Vec<_>>().join(" | ");
        println!("  {:?} {} ({} calls, {} ideal): {}", r.outcome, r.name, r.tool_calls, r.ideal, tail.chars().take(220).collect::<String>());
    }
}

fn load(path: &str) -> Result<Report, String> {
    serde_json::from_str(&std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?).map_err(|e| e.to_string())
}

/// The tasks that got worse, and the change in speed on the rest.
fn compare(base: &Report, next: &Report) {
    let worse: Vec<&str> = next.runs.iter().filter(|n| {
        base.runs.iter().any(|b| b.name == n.name && b.outcome != n.outcome && (b.outcome == Outcome::Pass || n.outcome == Outcome::Harm))
    }).map(|r| r.name.as_str()).collect();
    let both: Vec<(&Run, &Run)> = next.runs.iter().filter_map(|n| base.runs.iter()
        .find(|b| b.name == n.name && b.outcome == Outcome::Pass && n.outcome == Outcome::Pass).map(|b| (b, n))).collect();
    let (b, n) = both.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0.seconds, a.1 + p.1.seconds));
    println!("{} vs {}: {} tasks both pass, {:.1} s to {:.1} s ({:+.0}%)", next.label, base.label, both.len(), b, n, 100.0 * (n - b) / f64::max(b, 0.001));
    println!("{}", if worse.is_empty() { "KEEP: nothing got worse".to_owned() } else { format!("REJECT: worse on {}", worse.join(", ")) });
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("compare") => {
            let (a, b) = (args.next().ok_or("compare BASE NEW")?, args.next().ok_or("compare BASE NEW")?);
            compare(&load(&a)?, &load(&b)?);
        }
        Some("show") => print(&load(&args.next().ok_or("show RUN")?)?),
        Some("fetch") => screenspot::fetch().await?,
        Some(command @ ("run" | "screenspot")) => {
            let mut limit = 200;
            let home = PathBuf::from(std::env::var_os("HOME").ok_or("no HOME")?);
            let folder = home.join(".lmstudio/models/Hcompany/Holo4-35B-A3B-GGUF");
            let mut config = server::Config { model: folder.join("q4_k_m.gguf"), projector: folder.join("mmproj.f16.gguf"), extra: vec![], now: false };
            let (mut label, mut only) = ("run".to_owned(), String::new());
            while let Some(arg) = args.next() {
                let mut value = || args.next().ok_or(format!("{arg} needs a value"));
                match arg.as_str() {
                    "--label" => label = value()?,
                    "--only" => only = value()?,
                    "--model" => config.model = value()?.into(),
                    "--projector" => config.projector = value()?.into(),
                    "--now" => config.now = true,
                    "--limit" => limit = value()?.parse().map_err(|_| "--limit takes a number")?,
                    "--" => config.extra = args.by_ref().collect(),
                    other => return Err(format!("unknown option {other}")),
                }
            }
            std::fs::create_dir_all("runs").map_err(|e| e.to_string())?;
            let flags = config.extra.clone();
            let mut server = server::Server::new(config);
            if command == "screenspot" {
                screenspot::run(&mut server, &label, limit).await?;
                server.stop().await;
                return Ok(());
            }
            let mut report = Report { label: label.clone(), flags, peak_gb: 0.0, free_before: 0, free_loaded: 0, runs: Vec::new() };
            for task in tasks::all().iter().filter(|t| t.name.contains(&only)) {
                let run = drive::run(&mut server, task).await?;
                eprintln!("{:?} {} {:.1} s, {} calls", run.outcome, run.name, run.seconds, run.tool_calls);
                report.runs.push(run);
                (report.peak_gb, report.free_before, report.free_loaded) = (server.peak_gb, server.free_before, server.free_loaded);
                // Saved after every task, so a stopped run still tells something.
                let saved = serde_json::to_string(&report).map_err(|e| e.to_string())?;
                std::fs::write(format!("runs/{label}.json"), saved).map_err(|e| e.to_string())?;
            }
            server.stop().await;
            print(&report);
        }
        _ => return Err("run | screenspot | fetch | show | compare".into()),
    }
    Ok(())
}
