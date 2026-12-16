//! Owner UI protocol check for the two disposable profiles in tests/mac/places.sh.
//! No credentials, models, desktop input, file contents or actual user profiles.
#[cfg(not(target_os = "macos"))]
fn main() {}
#[cfg(target_os = "macos")]
fn main() {
    use serde_json::{json, Value};
    use std::{
        env, fs,
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        path::PathBuf,
        time::{Duration, Instant},
    };
    let root = PathBuf::from(env::var_os("PILOT_STATE_DIR").unwrap());
    assert_eq!(
        fs::read_to_string(root.join(".pilot-lab")).unwrap(),
        "test only\n"
    );
    let address = PathBuf::from(env::var_os("PILOT_SOCKET").unwrap());
    assert_eq!(address.file_name().unwrap(), "private.sock");
    let mode = env::args().nth(1).unwrap();
    let mut input = UnixStream::connect(&address).unwrap();
    input
        .set_read_timeout(Some(Duration::from_secs(7)))
        .unwrap();
    let mut output = BufReader::new(input.try_clone().unwrap());
    let mut id = 0u64;
    let mut call = |mut instruction: Value, handlers: &[&str]| -> Value {
        id += 1;
        instruction["id"] = json!(id);
        writeln!(input, "{instruction}").unwrap();
        for _ in 0..48 {
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let msg: Value = serde_json::from_str(&line).unwrap();
            let phase = msg["phase"].as_str().unwrap_or("");
            if handlers.contains(&phase) {
                return msg;
            }
            assert!(
                !matches!(
                    phase,
                    "unavailable" | "review" | "queued" | "codex" | "interrupted"
                ),
                "unexpected {phase}"
            );
        }
        panic!("No answer");
    };
    let started = Instant::now();
    if mode == "other" {
        let r = call(
            json!({"kind":"final","text":"remember my test is other"}),
            &["saved_item"],
        );
        assert_eq!(r["title"], "Not saved");
    } else {
        assert_eq!(
            call(json!({"kind":"companion"}), &["companion"])["accepted"],
            true
        );
        assert_eq!(
            call(json!({"kind":"stats"}), &["stats"])["retention_off"],
            true
        );
        let mut query = |text: &str| -> Value {
            if let Some(peer) = text.strip_prefix('#') {
                return call(
                    json!({"kind":"saved_sync","peer":peer,"explicit":true}),
                    &["saved_item"],
                );
            }
            call(
                json!({"kind":"final","text":text}),
                &["saved_item", "open_place", "sync_places", "capture_place"],
            )
        };
        match mode.as_str() {
            "origin" => {
                assert!(!query("show my saved places")["body"]
                    .as_str()
                    .unwrap()
                    .contains("test"));
                assert_eq!(
                    query("remember my parts board is https://local.example.invalid")["title"],
                    "Saved on this Mac"
                );
                assert_eq!(query("remember across devices my ticket board is https://tickets.example.invalid/Dispatch")["sync"],true);
                assert_eq!(
                    query("wait for an email about the return label")["title"],
                    "Added to waiting list"
                );
                assert_eq!(query("sync my saved places")["phase"], "sync_places");
                assert_eq!(query("#unknown")["title"], "Sync unavailable");
                assert_eq!(query("#mini")["body"], "Checked mini. Updated 1.");
                assert_eq!(query("#mini")["body"], "Checked mini. Updated 0.");
            }
            "destination" => {
                assert_eq!(
                    query("open my ticket board")["url"],
                    "https://tickets.example.invalid/Dispatch"
                );
                assert!(query("open my parts board")["url"].is_null());
                assert_eq!(query("what am I waiting for?")["body"], "Nothing pending.");
                assert_eq!(query("remember across devices my printer queue is https://printers.example.invalid/West")["sync"],true);
                assert_eq!(
                    query("remember my mini note is violet")["title"],
                    "Saved on this Mac"
                );
            }
            "back" => {
                assert_eq!(query("#mini")["body"], "Checked mini. Updated 1.");
                assert_eq!(
                    query("go to my printer queue")["url"],
                    "https://printers.example.invalid/West"
                );
                assert_ne!(query("recall my mini note")["body"], "violet");
                assert_eq!(query("forget my ticket board")["title"], "Forgotten");
                assert_eq!(query("#mini")["body"], "Checked mini. Updated 1.");
                assert_eq!(query("#mini")["body"], "Checked mini. Updated 0.");
            }
            "check" => {
                assert_eq!(query("recall my mini note")["body"], "violet");
                assert!(query("go to my ticket board")["url"].is_null());
                assert_eq!(
                    query("go to my printer queue")["url"],
                    "https://printers.example.invalid/West"
                );
            }
            _ => panic!("unknown phase"),
        }
    }
    println!(
        "{}",
        json!({"phase":mode,"checked":id,"elapsedUs":started.elapsed().as_micros(),"passed":true})
    );
}
