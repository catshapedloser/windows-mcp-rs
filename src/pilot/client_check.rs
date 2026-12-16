//! Exercise the exact Pilot relay and local tools referenced by registered
//! clients. No vendor process, model turn or client-supplied command is run.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn run() -> Value {
    let status = super::client_setup::status();
    let mut checked = serde_json::Map::new();
    let start = Instant::now();
    if let Some(entries) = status.as_object() {
        for (name, state) in entries {
            if state != "registered" {
                continue;
            }
            let before = Instant::now();
            let passed = probe().unwrap_or(false);
            checked.insert(
                name.clone(),
                json!({"passed":passed,"elapsed_us":before.elapsed().as_micros()}),
            );
            if !passed && start.elapsed() >= Duration::from_secs(4) {
                break;
            }
        }
    }
    let after = super::client_setup::status();
    let total = status
        .as_object()
        .map(|v| v.values().filter(|x| *x == "registered").count())
        .unwrap_or(0);
    json!({"passed":total>0 && status==after && checked.len()==total && checked.values().all(|v|v["passed"]==true),
        "registrations":total,"links":checked,"elapsed_us":start.elapsed().as_micros(),"model_turns":0})
}
fn probe() -> std::io::Result<bool> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--stdio")
        // A check must not launch another copy if the server is offline.
        .env("PILOT_SOCKET", super::stdio::default_ui_path()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut data = Vec::with_capacity(64 * 1024);
        output.take(1024 * 1024).read_to_end(&mut data).ok()?;
        Some(checked(&data))
    });
    let before = Instant::now();
    let result = (|| -> std::io::Result<bool> {
        for (id, method, params) in [
            (
                1,
                "initialize",
                json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"CircuitPaw Link Check","version":"1"}}),
            ),
            (2, "tools/list", json!({})),
            (3, "resources/read", json!({"uri":"pilot://guide"})),
            (
                4,
                "tools/call",
                json!({"name":"WaitFor","arguments":{"condition":"pilot_status","timeout":1}}),
            ),
        ] {
            writeln!(
                input,
                "{}",
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            )?;
        }
        drop(input);
        while before.elapsed() < Duration::from_secs(3) {
            if let Some(code) = child.try_wait()? {
                return Ok(code.success());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(false)
    })();
    if !matches!(result, Ok(true)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    let verified = reader.join().ok().flatten() == Some(true);
    Ok(result? && verified)
}
fn checked(bytes: &[u8]) -> bool {
    let mut got = [false; 4];
    for line in bytes.split(|&v| v == b'\n').filter(|v| !v.is_empty()) {
        let Ok(msg) = serde_json::from_slice::<Value>(line) else {
            return false;
        };
        let v = &msg["result"];
        if !msg["error"].is_null() {
            return false;
        }
        match msg["id"].as_u64() {
            Some(1) => got[0] = v["_meta"]["nativeVersion"] == env!("CARGO_PKG_VERSION"),
            Some(2) => {
                got[1] = v["tools"]
                    .as_array()
                    .is_some_and(|t| t.len() == 25 && t.iter().any(|s| s["name"] == "Batch"))
            }
            Some(3) => {
                got[2] = v["contents"][0]["text"]
                    .as_str()
                    .is_some_and(|s| s.contains("pilot_stream"))
            }
            Some(4) => {
                got[3] = v["isError"] != true
                    && v["content"][0]["text"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .is_some_and(|data| data["os"] == "macos")
            }
            _ => return false,
        }
    }
    got.into_iter().all(|v| v)
}

#[test]
fn incomplete_never_counts_as_connected() {
    assert!(!checked(b""));
    assert!(!checked(
        br#"{"id":1,"result":{"_meta":{"nativeVersion":"wrong"}}}"#
    ));
    assert!(!checked(br#"{"id":4,"error":{"message":"offline"}}"#));
}
