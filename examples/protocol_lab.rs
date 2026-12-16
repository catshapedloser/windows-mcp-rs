//! No live provider, network, model use or credentials. This binary plays
//! both sides of the documented CLI protocol in a temporary, empty home.
//! An optional local-only case uses the signed InspectionBoard window.
#[cfg(not(unix))]
fn main() {}
#[cfg(unix)]
fn main() {
    lab::run()
}
#[cfg(unix)]
mod lab {
    use serde_json::{json, Value};
    use std::{
        fs::{self, OpenOptions},
        io::{self, BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        path::PathBuf,
        process::{Child, ChildStdin, ChildStdout, Command, Stdio},
        time::{Duration, Instant},
    };
    fn home() -> PathBuf {
        let d = PathBuf::from(std::env::var_os("PILOT_TEST_FIXTURE").unwrap());
        assert!(d.ends_with("mock-provider") && d.join("fixture").is_file());
        assert_eq!(std::env::var_os("HOME").unwrap(), d.as_os_str());
        d
    }
    fn log(label: &str) {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(home().join("observed"))
            .unwrap();
        writeln!(file, "{label}").unwrap()
    }
    fn packet(input: &mut impl BufRead) -> Value {
        let mut s = String::new();
        input.read_line(&mut s).unwrap();
        assert!(!s.is_empty(), "Unexpected end of connection");
        serde_json::from_str(&s).unwrap()
    }
    fn answer(id: &Value, result: Value) {
        println!("{}", json!({"id":id,"result":result}));
    }
    fn event(method: &str, params: Value) {
        println!("{}", json!({"method":method,"params":params}));
    }
    fn ask(id: u64, key: &str, turn: &str) {
        println!(
            "{}",
            json!({"id":id,"method":"item/tool/call","params":{"threadId":"local","turnId":turn,"tool":"pilot","callId":key,"arguments":{"action":"preview","value":"inventory.txt"}}})
        );
    }
    fn done(turn: &str, phrase: &str) {
        event(
            "item/agentMessage/delta",
            json!({"threadId":"local","turnId":"old","itemId":"o","delta":"obsolete"}),
        );
        event(
            "item/completed",
            json!({"threadId":"local","turnId":turn,"item":{"type":"agentMessage","id":"b","text":phrase}}),
        );
        event(
            "turn/completed",
            json!({"threadId":"local","turn":{"id":turn,"status":"completed"}}),
        );
    }
    fn provider() {
        let base = home();
        assert_eq!(
            std::env::current_exe().unwrap().canonicalize().unwrap(),
            base.join(".local/bin/codex").canonicalize().unwrap()
        );
        let cli = std::env::args().collect::<Vec<_>>();
        for key in [
            "--stdio",
            "model_provider=\"openai\"",
            "features.hooks=false",
            "features.shell_tool=false",
            "features.multi_agent=false",
            "mcp_servers={}",
            "features.computer_use=false",
            "skills.include_instructions=false",
            "project_doc_max_bytes=0",
        ] {
            assert!(cli.contains(&key.to_string()))
        }
        // The engine runs in Pilot's own folder, sharing only the sign-in.
        let engine = std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
        assert!(engine.ends_with("engine") && !engine.join("config.toml").exists());
        assert!(engine.join("auth.json").is_symlink());
        let denied = base.join("key-mode").exists();
        let mut turns = 0;
        // The pacing case: how far the one long turn has got.
        let pacing = base.join("pacing").is_file();
        let mut stage = 0;
        // The silent case: the first turn never answers.
        let silent = base.join("silent").is_file();
        // The moves case: actions written in the reply.
        let moving = base.join("moves").is_file();
        let write = |turn: &str, item: &str, delta: &str| {
            event(
                "item/agentMessage/delta",
                json!({"threadId":"local","turnId":turn,"itemId":item,"delta":delta}),
            )
        };
        for line in io::stdin().lock().lines() {
            let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let id = &msg["id"];
            let p = &msg["params"];
            match msg["method"].as_str() {
                Some("turn/start") if pacing => {
                    assert_eq!(stage, 0);
                    answer(id, json!({"turn":{"id":"t1"}}));
                    // A long step: words said during it must not reach us until it lands.
                    std::thread::sleep(Duration::from_secs(5));
                    println!("{}", json!({"id":500,"method":"item/tool/call","params":{"threadId":"local","turnId":"t1","tool":"Wait","callId":"long","arguments":{"duration":2}}}));
                    log("called");
                    stage = 1;
                }
                Some("turn/steer") if pacing => {
                    let said = p["input"][0]["text"].as_str().unwrap().to_lowercase();
                    answer(id, json!({"turnId":"t1"}));
                    match stage {
                        1 => panic!("New words cut into a long step"),
                        2 => {
                            assert!(said.contains("second"), "{said}");
                            log("second-after-step");
                            stage = 3;
                        }
                        3 => {
                            assert!(said.contains("third"), "{said}");
                            log("third-after-action");
                            done("t1", "Counted.");
                        }
                        _ => panic!("Unexpected words"),
                    }
                }
                None if pacing && id == 500 => {
                    assert_eq!(stage, 1);
                    assert_eq!(msg["result"]["success"], true, "Words cancelled a running action");
                    log("action-finished");
                    stage = 2;
                }
                Some("turn/start") if silent => {
                    stage += 1;
                    answer(id, json!({"turn":{"id":format!("t{stage}")}}));
                    if stage > 1 {
                        assert!(p["input"].to_string().contains("never arrived"), "{p}");
                        log("asked-again");
                        write("t2", "a", "Here now.");
                        event("turn/completed", json!({"threadId":"local","turn":{"id":"t2","status":"completed"}}));
                    }
                }
                Some("turn/interrupt") if silent => {
                    assert_eq!(p["turnId"], "t1");
                    log("stopped-silent-turn");
                    answer(id, json!({}));
                    event("turn/completed", json!({"threadId":"local","turn":{"id":"t1","status":"interrupted"}}));
                }
                Some("turn/start") if moving => {
                    stage += 1;
                    let turn = format!("t{stage}");
                    answer(id, json!({"turn":{"id":turn}}));
                    if stage == 1 {
                        // The turn stays open: the finished line must run now.
                        write("t1", "a", "```act\ncle");
                        write("t1", "a", "ar\n");
                    } else {
                        let told = p["input"].to_string();
                        assert!(told.contains("did not work") && told.contains("click #999999"), "{told}");
                        log("repair-asked");
                        write("t2", "c", "All clear.");
                        event("turn/completed", json!({"threadId":"local","turn":{"id":"t2","status":"completed"}}));
                    }
                }
                Some("turn/steer") if moving => {
                    let told = p["input"].to_string();
                    // Performed, or refused because this Mac is locked: either way it is told.
                    assert!(told.contains("Pilot's record") && told.contains("clear"), "{told}");
                    log("told-what-ran");
                    answer(id, json!({"turnId":"t1"}));
                    write("t1", "b", "```act\nclick #999999\n```\n");
                    event("turn/completed", json!({"threadId":"local","turn":{"id":"t1","status":"completed"}}));
                }
                Some("initialize") => answer(id, json!({"userAgent":"offline"})),
                Some("initialized") => (),
                Some("account/read") => {
                    assert_eq!(p["refreshToken"], false);
                    if denied {
                        log("declined-key");
                        answer(id, json!({"account":{"type":"apiKey"}}));
                        continue;
                    }
                    log("plan");
                    answer(id, json!({"account":{"type":"chatgpt"}}))
                }
                Some("model/list") => {
                    assert!(!denied);
                    assert_eq!(p["includeHidden"], false);
                    if p["cursor"].is_null() {
                        answer(
                            id,
                            json!({"nextCursor":"page-two","data":[{"model":"gpt-6.3-astra","displayName":"Astra","isDefault":true,"defaultReasoningEffort":"medium","supportedReasoningEfforts":[{"reasoningEffort":"medium"},{"reasoningEffort":"high"}]},{"id":"unlisted","hidden":true}]}),
                        )
                    } else {
                        assert_eq!(p["cursor"], "page-two");
                        log("paged");
                        let mut data = json!({"data":[{"id":"gpt-6.2-astra","defaultReasoningEffort":"low","supportedReasoningEfforts":[{"reasoningEffort":"xhigh"},{"reasoningEffort":"low"}]}]});
                        if id.is_string() {
                            log("refreshed");
                            data["data"].as_array_mut().unwrap().push(json!({"id":"lab-new","displayName":"Lab model","supportedReasoningEfforts":[{"reasoningEffort":"low"}]}));
                        }
                        answer(id, data)
                    }
                }
                Some("thread/start") => {
                    assert!(!denied);
                    assert_eq!(p["ephemeral"], true);
                    assert_eq!(p["sandbox"], "read-only");
                    assert_eq!(p["approvalPolicy"], "never");
                    assert_eq!(p["allowProviderModelFallback"], false);
                    assert_eq!(p["dynamicTools"][0]["name"], "pilot");
                    assert_eq!(p["dynamicTools"][1]["name"], "workspace");
                    answer(
                        id,
                        json!({"thread":{"id":"local"},"modelProvider":"openai"}),
                    )
                }
                Some("turn/start") => {
                    assert!(!denied);
                    turns += 1;
                    let turn = format!("t{turns}");
                    if base.join("inspection").is_file() {
                        assert!(p["input"][0]["text"]
                            .as_str()
                            .unwrap()
                            .starts_with("Watch this window"));
                        answer(id, json!({"turn":{"id":turn}}));
                        let delay = fs::read_to_string(base.join("inspection"))
                            .unwrap()
                            .trim()
                            .parse::<u64>()
                            .unwrap();
                        std::thread::sleep(Duration::from_millis(delay.min(6000)));
                        if p["input"].as_array().unwrap().len() > 1 {
                            inspect_packet(&base, &p["input"], true, true);
                            done(&turn, "Received the initial visual request.");
                            continue;
                        }
                        println!(
                            "{}",
                            json!({"id":410,"method":"item/tool/call","params":{"threadId":"local","turnId":turn,"tool":"pilot","callId":"view","arguments":{"action":"screen","value":""}}})
                        );
                        continue;
                    }
                    if turns == 1 {
                        assert_eq!(p["model"], "gpt-6.3-astra");
                        assert_eq!(p["effort"], "high");
                        log("pin-high");
                        event(
                            "turn/started",
                            json!({"threadId":"local","turn":{"id":"t1"}}),
                        );
                        event(
                            "item/agentMessage/delta",
                            json!({"threadId":"local","turnId":"t1","itemId":"a","delta":"First thought"}),
                        );
                    }
                    if turns == 2 {
                        assert_eq!(p["model"], "gpt-6.2-astra");
                        assert_eq!(p["effort"], "xhigh");
                        log("next-extra-high")
                    }
                    answer(id, json!({"turn":{"id":turn}}));
                    if turns == 2 {
                        ask(406, "fresh", "t2")
                    }
                    if turns == 3 {
                        ask(407, "outside", "t3");
                        println!(
                            "{}",
                            json!({"id":408,"method":"item/tool/call","params":{"threadId":"local","turnId":"t3","tool":"pilot","callId":"screen","arguments":{"action":"screen","value":""}}})
                        );
                    }
                    if turns == 4 {
                        ask(409, "explicit", "t4");
                    }
                    if turns == 5 {
                        assert_eq!(p["effort"], "medium");
                        log("fastest-supported");
                        log("active");
                        event(
                            "item/agentMessage/delta",
                            json!({"threadId":"local","turnId":turn,"itemId":"c","delta":"Waiting"}),
                        );
                    }
                }
                Some("turn/steer") => {
                    assert_eq!(p["expectedTurnId"], "t1");
                    assert_eq!(turns, 1);
                    assert!(p["input"][0]["text"]
                        .as_str()
                        .unwrap()
                        .to_lowercase()
                        .contains("friday"));
                    log("steer-t1");
                    answer(id, json!({"turnId":"t1"}));
                    ask(401, "outdated", "old");
                    ask(402, "first", "t1");
                    ask(403, "second", "t1");
                    println!(
                        "{}",
                        json!({"id":404,"method":"item/commandExecution/requestApproval","params":{}})
                    );
                }
                Some("turn/interrupt") => {
                    assert_eq!(p["turnId"], "t5");
                    log("interrupt-t5");
                    return;
                }
                None => {
                    let r = &msg["result"];
                    match id.as_u64().unwrap() {
                        401 | 403 => {
                            assert_eq!(r["success"], false);
                            log("blocked")
                        }
                        402 => {
                            assert_eq!(r["success"], false);
                            assert!(!r.to_string().contains("fixture 33"));
                            log("declined");
                            done("t1", "Stock still unknown.")
                        }
                        404 => {
                            assert_eq!(msg["error"]["code"], -32601);
                            log("no-shell")
                        }
                        406 => {
                            assert_eq!(r["success"], true);
                            assert!(r.to_string().contains("fixture 33"));
                            log("approved-once");
                            done("t2", "Found the fixture.")
                        }
                        407 | 408 => {
                            assert_eq!(r["success"], false);
                            assert!(!r.to_string().contains("fixture 33"));
                            assert!(r.to_string().contains("Outside the current request"));
                            log("unrelated");
                            if id == 408 {
                                done("t3", "Paris.")
                            }
                        }
                        409 => {
                            assert_eq!(r["success"], true);
                            assert!(r.to_string().contains("fixture 33"));
                            log("requested");
                            done("t4", "33.")
                        }
                        410 if base.join("inspection").is_file() => {
                            inspect_packet(&base, &r["contentItems"], false, r["success"] == true);
                            done("t1", "The local receiver finished.")
                        }
                        _ => panic!("Unexpected response"),
                    }
                }
                _ => panic!("Unexpected operation"),
            }
        }
    }
    fn inspect_packet(base: &std::path::Path, items: &Value, direct: bool, ok: bool) {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let mut sizes = vec![];
        let mut anchors = vec![];
        for item in items.as_array().unwrap() {
            match item["type"].as_str() {
                Some("image" | "inputImage") => {
                    assert_eq!(item["type"], if direct { "image" } else { "inputImage" });
                    let path = if direct { "url" } else { "imageUrl" };
                    let data = item[path]
                        .as_str()
                        .unwrap()
                        .strip_prefix("data:image/jpeg;base64,")
                        .unwrap();
                    let bytes = STANDARD.decode(data).unwrap();
                    assert!(bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]));
                    sizes.push(bytes.len());
                }
                Some("text" | "inputText") => {
                    assert_eq!(item["type"], if direct { "text" } else { "inputText" });
                    let text = item["text"].as_str().unwrap();
                    if text.starts_with("Earlier view") || text.starts_with("Latest observed view")
                    {
                        anchors.extend(
                            text.split_whitespace()
                                .filter(|s| s.len() == 4 && s.chars().all(|c| c.is_ascii_digit()))
                                .map(str::to_owned),
                        );
                    }
                }
                _ => panic!("unexpected visual input"),
            }
        }
        let report = json!({"source":"offline receiver","initial_request":direct,"success":ok,"jpeg_bytes":sizes,"readable_job_labels":anchors});
        fs::write(base.join("received.json"), report.to_string()).unwrap();
    }
    struct Panel {
        input: UnixStream,
        output: BufReader<UnixStream>,
        seq: u64,
    }
    impl Panel {
        fn new() -> Self {
            let stream = UnixStream::connect(std::env::var_os("PILOT_SOCKET").unwrap()).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut ui = Self {
                input: stream.try_clone().unwrap(),
                output: BufReader::new(stream),
                seq: 0,
            };
            ui.until(|m| m["phase"] == "hello");
            ui.send(json!({"kind":"companion"}));
            ui.until(|m| m["phase"] == "companion" && m["accepted"] == true);
            ui
        }
        fn send(&mut self, v: Value) {
            writeln!(self.input, "{v}").unwrap()
        }
        fn say(&mut self, text: &str) {
            self.seq += 1;
            self.send(json!({"kind":"final","text":text,"id":self.seq}))
        }
        fn until(&mut self, mut pred: impl FnMut(&Value) -> bool) -> Value {
            for _ in 0..80 {
                let v = packet(&mut self.output);
                assert_ne!(v["body"], "obsolete");
                if pred(&v) {
                    return v;
                }
            }
            panic!("No matching result")
        }
    }
    struct Transport {
        child: Child,
        input: Option<ChildStdin>,
        output: BufReader<ChildStdout>,
    }
    impl Transport {
        fn new() -> Self {
            let mut child = Command::new(std::env::var_os("PILOT_CORE").unwrap())
                .arg("--stdio")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let input = child.stdin.take();
            let output = BufReader::new(child.stdout.take().unwrap());
            Self {
                input,
                output,
                child,
            }
        }
        fn call(&mut self, condition: &str) {
            writeln!(self.input.as_mut().unwrap(),"{}",json!({"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"name":"WaitFor","arguments":{"condition":condition,"timeout":1}}})).unwrap()
        }
        fn recv(&mut self, fail: bool) -> String {
            let msg = packet(&mut self.output);
            assert_eq!(msg["result"]["isError"], fail);
            msg["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        }
        fn take(&mut self) -> Value {
            serde_json::from_str(&self.recv(false)).unwrap()
        }
    }
    impl Drop for Transport {
        fn drop(&mut self) {
            self.input.take();
            let _ = self.child.wait();
        }
    }
    fn burst(panel: &mut Panel) {
        let mut a = Transport::new();
        let mut b = Transport::new();
        a.call("pilot_stream");
        panel.until(|v| v["phase"] == "ready" && v["detail"] == "Agent listening");
        panel.say("Review the first request");
        assert_eq!(a.take()["instruction"], "Review the first request");
        b.call("pilot_stream");
        assert!(b.recv(true).contains("already listening"));
        let mut times = vec![];
        for i in 0..64 {
            let begin = Instant::now();
            panel.say("Check the first shelf");
            panel.say("Count the blue tags");
            panel.say("Actually count the red tags");
            panel.until(|v| v["phase"] == "queued" && v["pending"] == 2);
            panel.until(|v| v["phase"] == "queued" && v["pending"] == 2);
            a.call("pilot_stream");
            assert_eq!(a.take()["instruction"], "Check the first shelf");
            a.call("pilot_stream");
            let v = a.take();
            assert_eq!(v["instruction"], "Actually count the red tags");
            assert_eq!(v["revision"], true);
            assert_eq!(v["waiting"], 0);
            assert_eq!(v["supersedes"], (i * 3 + 3) as u64);
            times.push(begin.elapsed().as_micros());
        }
        times.sort();
        a.call("pilot_disconnect");
        a.recv(false);
        println!(
            "{}",
            json!({"bursts":64,"instructions":192,"claimed":128,"superseded":64,"median_us":times[31],"p95_us":times[60],"max_us":times[63]})
        );
    }
    fn inspection(base: PathBuf) {
        let root = PathBuf::from(std::env::var_os("PILOT_TEST_BOARD").unwrap());
        assert_eq!(root.parent(), base.parent());
        assert!(std::env::var_os("PILOT_LIMIT_WINDOW_PID").is_some());
        let expected = fs::read_to_string(root.join("target")).unwrap();
        let mut panel = Panel::new();
        panel
            .input
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        panel.send(json!({"kind":"codex","on":true}));
        panel.until(|v| v["phase"] == "codex" && v["state"] == "ready");
        panel.say("Watch this window as it changes. Read the large job number before and after the status changes.");
        panel.until(|v| v["phase"] == "window_view");
        fs::write(root.join("change"), b"change").unwrap();
        let mut reads = vec![];
        panel.until(|v| {
            if v["phase"] == "window_read" {
                reads.push(v["sequences"].clone());
            }
            v["phase"] == "codex_text" && v["final"] == true
        });
        let mut result: Value =
            serde_json::from_slice(&fs::read(base.join("received.json")).unwrap()).unwrap();
        result["sequences"] = json!(reads);
        result["matched"] = json!(
            result["readable_job_labels"] == json!(expected.split_whitespace().collect::<Vec<_>>())
        );
        println!("{}", result);
        assert!(result["matched"] == true && result["jpeg_bytes"].as_array().unwrap().len() == 2);
    }
    /// Full access, with the owner talking over the work.
    fn paced(base: PathBuf) {
        fs::write(base.join(".local/bin/codex-code-mode-host"), b"").unwrap();
        let mut panel = Panel::new();
        panel.send(json!({"kind":"codex","on":true}));
        panel.until(|v| v["phase"] == "codex" && v["state"] == "ready");
        panel.say("Count the first thing");
        std::thread::sleep(Duration::from_millis(3900));
        panel.say("and then the second thing");
        for _ in 0..600 {
            if fs::read_to_string(base.join("observed")).unwrap().contains("called") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // The action is running now.
        std::thread::sleep(Duration::from_millis(400));
        panel.say("plus the third thing");
        panel.until(|v| v["phase"] == "codex_text" && v["final"] == true && v["body"] == "Counted.");
        let observed = fs::read_to_string(base.join("observed")).unwrap();
        for label in ["called", "action-finished", "second-after-step", "third-after-action"] {
            assert!(observed.contains(label), "missing {label}")
        }
        println!("{}", json!({"protocol":"synthetic","long_step_kept":true,"action_kept":true,"words_kept":2}));
    }
    /// Lines in the reply are performed as they arrive.
    fn moved(base: PathBuf) {
        fs::write(base.join(".local/bin/codex-code-mode-host"), b"").unwrap();
        let mut panel = Panel::new();
        panel.send(json!({"kind":"codex","on":true}));
        panel.until(|v| v["phase"] == "codex" && v["state"] == "ready");
        panel.say("Status please");
        // The provider has not completed the turn, so this ran mid-reply.
        panel.until(|v| {
            v["phase"] == "run_step"
                && (v["step"] == "done" || v["step"] == "failed")
                && v["action"] == "Batch"
        });
        panel.say("and then the rest");
        let done = panel.until(|v| v["phase"] == "codex_text" && v["final"] == true);
        assert_eq!(done["body"], "All clear.");
        let observed = fs::read_to_string(base.join("observed")).unwrap();
        for label in ["told-what-ran", "repair-asked"] {
            assert!(observed.contains(label), "missing {label}")
        }
        println!("{}", json!({"protocol":"synthetic","ran_mid_reply":true,"told_what_ran":true,"failed_line_repaired":true}));
    }
    /// A provider that goes quiet is said out loud, stopped and asked again.
    fn silenced(base: PathBuf) {
        fs::write(base.join(".local/bin/codex-code-mode-host"), b"").unwrap();
        let mut panel = Panel::new();
        panel.input.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        panel.send(json!({"kind":"codex","on":true}));
        panel.until(|v| v["phase"] == "codex" && v["state"] == "ready");
        let began = Instant::now();
        panel.say("Are you there");
        panel.until(|v| v["detail"] == "Still thinking");
        let said = began.elapsed().as_secs();
        panel.until(|v| v["detail"] == "No answer yet, asking again");
        let retried = began.elapsed().as_secs();
        let done = panel.until(|v| v["phase"] == "codex_text" && v["final"] == true);
        assert_eq!(done["body"], "Here now.");
        let observed = fs::read_to_string(base.join("observed")).unwrap();
        for label in ["stopped-silent-turn", "asked-again"] {
            assert!(observed.contains(label), "missing {label}")
        }
        println!("{}", json!({"protocol":"synthetic","said_after_s":said,"retried_after_s":retried,"answered":true}));
    }
    fn test() {
        let base = home();
        if base.join("silent").is_file() {
            return silenced(base);
        }
        if base.join("moves").is_file() {
            return moved(base);
        }
        if base.join("pacing").is_file() {
            return paced(base);
        }
        if base.join("inspection").is_file() {
            return inspection(base);
        }
        // These assertions describe guarded access. Full access is the default,
        // so the fixture chooses guarded in its own private state folder.
        let state = PathBuf::from(std::env::var_os("PILOT_STATE_DIR").unwrap());
        fs::write(state.join("access.json"), r#"{"access":"guarded"}"#).unwrap();
        let dir = base.join("selected");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("inventory.txt"), "Count fixture 33").unwrap();
        // Pilot prefers a Codex with its helper beside it. Without this file the
        // real app on this Mac would be picked over the mock.
        fs::write(base.join(".local/bin/codex-code-mode-host"), b"").unwrap();
        let mut panel = Panel::new();
        burst(&mut panel);
        panel.send(json!({"kind":"scope","path":dir}));
        panel.until(|v| v["phase"] == "scope");
        fs::write(base.join("key-mode"), b"test").unwrap();
        panel.send(json!({"kind":"codex","on":true}));
        panel.until(|v| {
            v["phase"] == "codex"
                && v["state"] == "offline"
                && v["detail"] == "Sign in to Codex with ChatGPT"
        });
        fs::remove_file(base.join("key-mode")).unwrap();
        panel.send(json!({"kind":"codex","on":true}));
        let view = panel.until(|v| v["phase"] == "model_catalog");
        assert_eq!(view["models"].as_array().unwrap().len(), 2);
        panel.until(|v| v["phase"] == "codex" && v["state"] == "ready");
        panel.send(json!({"kind":"catalog"}));
        let new = panel.until(|v| v["phase"] == "model_catalog");
        assert_eq!(new["added"], 1);
        assert_eq!(new["models"][2]["id"], "lab-new");
        panel.say("Use Astra on high");
        panel.until(|v| v["phase"] == "preference");
        panel.say("Outline an inventory review");
        panel.until(|v| v["phase"] == "codex_text" && v["body"] == "First thought");
        panel.say("Actually check inventory.txt for Friday and ask first");
        let note = panel.until(|v| v["phase"] == "codex_review");
        assert_eq!(note["body"], "Count fixture 33");
        panel.send(json!({"kind":"codex_review","token":"wrong","allow":true}));
        panel.send(json!({"kind":"codex_review","token":note["token"],"allow":false}));
        panel.until(|v| {
            // The provider wrote an answer, but the requested read was
            // declined. The app must terminate as canceled, never successful.
            assert_ne!(v["phase"], "codex_text");
            v["phase"] == "codex"
                && v["state"] == "failed"
                && v["detail"] == "The request was canceled."
        });
        panel.say("Use GPT 6.2 Astron extra high");
        panel.until(|v| v["phase"] == "preference");
        panel.say("Review inventory.txt and ask first");
        let question = panel.until(|v| v["phase"] == "codex_review");
        panel.send(json!({"kind":"codex_review","token":note["token"],"allow":true}));
        panel.send(json!({"kind":"codex_review","token":question["token"],"allow":true}));
        panel.until(|v| {
            v["phase"] == "codex_text" && v["final"] == true && v["body"] == "Found the fixture."
        });
        panel.say("Good answer");
        let rated = panel.until(|v| v["phase"] == "model_feedback");
        assert_eq!(rated["stats"][0]["positive"], 1);
        assert_eq!(rated["stats"].as_array().unwrap().len(), 1);
        panel.say("What's the capital of France?");
        panel.until(|v| {
            assert_ne!(v["phase"], "codex_review");
            v["phase"] == "codex_text" && v["final"] == true && v["body"] == "Paris."
        });
        panel.say("Can you check inventory.txt for the count?");
        panel.until(|v| {
            assert_ne!(v["phase"], "codex_review");
            v["phase"] == "codex_text" && v["final"] == true && v["body"] == "33."
        });
        panel.say("Pick the best model");
        panel.until(|v| v["phase"] == "preference" && v["preference"]["priority"] == "speed");
        panel.say("Continue the report");
        panel.until(|v| v["phase"] == "codex_text" && v["body"] == "Waiting");
        let now = Instant::now();
        panel.send(json!({"kind":"stop"}));
        panel.until(|v| v["phase"] == "interrupted");
        let us = now.elapsed().as_micros();
        for _ in 0..60 {
            if fs::read_to_string(base.join("observed"))
                .unwrap()
                .contains("interrupt-t5")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5))
        }
        let observed = fs::read_to_string(base.join("observed")).unwrap();
        for label in [
            "declined-key",
            "plan",
            "paged",
            "refreshed",
            "pin-high",
            "next-extra-high",
            "steer-t1",
            "declined",
            "approved-once",
            "no-shell",
            "requested",
            "fastest-supported",
            "interrupt-t5",
        ] {
            assert!(observed.contains(label), "missing {label}")
        }
        assert_eq!(observed.matches("blocked").count(), 2);
        assert_eq!(observed.matches("unrelated").count(), 2);
        println!(
            "{}",
            json!({"protocol":"synthetic","catalog":2,"hot_refresh":3,"steer":true,"fastest_supported":true,"unrelated_denials":2,"requested_reads_without_prompt":1,"separate_reviews":true,"rejected_key_mode":true,"rating":true,"stop_us":us,"interrupted_provider":true})
        );
    }
    pub fn run() {
        if std::env::args().nth(1).as_deref() == Some("app-server") {
            provider()
        } else {
            test()
        }
    }
}
