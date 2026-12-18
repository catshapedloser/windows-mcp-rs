use super::*;

fn engine(out: &[Out]) -> Vec<&Value> {
    out.iter().filter_map(|o| if let Out::Engine(v) = o { Some(v) } else { None }).collect()
}
fn cli(out: &[Out]) -> Vec<&Value> {
    out.iter().filter_map(|o| if let Out::Cli(v) = o { Some(v) } else { None }).collect()
}
/// Starts a turn and returns its id and the mark on its words.
fn begin(t: &mut Translator) -> (String, String) {
    let out = t.engine(json!({"id": 21, "method": "turn/start", "params": {"input": [{"type": "text", "text": "go"}]}}));
    let turn = engine(&out)[0]["result"]["turn"]["id"].as_str().unwrap().to_owned();
    let mark = cli(&out).last().unwrap()["uuid"].as_str().unwrap().to_owned();
    (turn, mark)
}
fn echo(mark: &str) -> Value {
    json!({"type": "user", "uuid": mark, "isReplay": true, "message": {"role": "user", "content": []}})
}
fn text(delta: &str) -> Value {
    json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": delta}}})
}
fn done() -> Value {
    json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok"})
}
fn call(request: &str) -> Value {
    json!({"type": "control_request", "request_id": request, "request": {"subtype": "mcp_message",
        "message": {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "Click", "arguments": {"loc": [1, 2]}}}}})
}
fn completed(out: &[Out]) -> Option<String> {
    engine(out)
        .into_iter()
        .find(|v| v["method"] == "turn/completed")
        .map(|v| v["params"]["turn"]["status"].as_str().unwrap().to_owned())
}

#[test]
fn a_thread_starts_claude_with_the_engines_instructions_and_tools() {
    let mut t = Translator::new();
    let out = t.engine(json!({"id": 3, "method": "thread/start", "params": {
        "baseInstructions": "base", "developerInstructions": "more",
        "dynamicTools": [{"type": "function", "name": "Click", "deferLoading": false, "description": "d", "inputSchema": {"type": "object"}}]}}));
    assert_eq!(out[0], Out::Launch { system: "base\n\nmore".into(), model: "sonnet".into(), effort: "low".into() });
    assert_eq!(engine(&out)[0]["result"]["thread"]["id"], "claude");
    let list = t.cli(json!({"type": "control_request", "request_id": "r", "request": {"subtype": "mcp_message",
        "message": {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}}}));
    let tools = &cli(&list)[0]["response"]["response"]["mcp_response"]["result"]["tools"];
    assert_eq!(tools[0], json!({"name": "Click", "description": "d", "inputSchema": {"type": "object"}}));
}

#[test]
fn words_stream_and_a_tool_call_goes_to_the_engine_and_back() {
    let mut t = Translator::new();
    let (turn, mark) = begin(&mut t);
    t.cli(echo(&mark));
    let out = t.cli(text("clicking"));
    assert_eq!(engine(&out)[0]["method"], "item/agentMessage/delta");
    assert_eq!(engine(&out)[0]["params"]["turnId"], turn);
    let out = t.cli(call("r1"));
    let asked = engine(&out)[0].clone();
    assert_eq!(asked["params"]["tool"], "Click");
    let out = t.engine(json!({"id": asked["id"], "result": {"success": true, "contentItems": [
        {"type": "inputText", "text": "clicked"},
        {"type": "inputImage", "imageUrl": "data:image/png;base64,AAAA"}]}}));
    let result = &cli(&out)[0]["response"]["response"]["mcp_response"];
    assert_eq!(result["id"], 7);
    assert_eq!(result["result"]["isError"], false);
    assert_eq!(result["result"]["content"][1], json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}));
    assert_eq!(completed(&t.cli(done())).as_deref(), Some("completed"));
}

#[test]
fn added_words_keep_the_turn_open_until_claude_has_read_them() {
    let mut t = Translator::new();
    let (turn, mark) = begin(&mut t);
    t.cli(echo(&mark));
    let out = t.engine(json!({"id": 22, "method": "turn/steer", "params": {"expectedTurnId": turn,
        "input": [{"type": "text", "text": "also this"}]}}));
    assert_eq!(engine(&out)[0]["result"]["turnId"], turn);
    let added = cli(&out)[0]["uuid"].as_str().unwrap().to_owned();
    assert_eq!(completed(&t.cli(done())), None);
    t.cli(echo(&added));
    assert_eq!(completed(&t.cli(done())).as_deref(), Some("completed"));
    let late = t.engine(json!({"id": 23, "method": "turn/steer", "params": {"expectedTurnId": turn,
        "input": [{"type": "text", "text": "too late"}]}}));
    assert!(engine(&late)[0]["error"].is_object());
    assert!(cli(&late).is_empty());
}

#[test]
fn a_stopped_turn_runs_no_more_tools_and_reports_interrupted() {
    let mut t = Translator::new();
    let (turn, mark) = begin(&mut t);
    t.cli(echo(&mark));
    let out = t.engine(json!({"id": 24, "method": "turn/interrupt", "params": {"turnId": turn}}));
    assert_eq!(cli(&out)[0]["request"]["subtype"], "interrupt");
    let refused = t.cli(call("r2"));
    assert!(engine(&refused).is_empty());
    assert_eq!(cli(&refused)[0]["response"]["response"]["mcp_response"]["result"]["isError"], true);
    assert_eq!(completed(&t.cli(done())).as_deref(), Some("interrupted"));
}

#[test]
fn leftovers_from_an_older_turn_are_ignored() {
    let mut t = Translator::new();
    let (_, mark) = begin(&mut t);
    assert!(t.cli(text("old")).is_empty());
    assert!(t.cli(done()).is_empty());
    t.cli(echo(&mark));
    assert_eq!(engine(&t.cli(text("new"))).len(), 1);
    t.cli(done());
    let stray = t.cli(json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m"}}}));
    assert_eq!(cli(&stray)[0]["request"]["subtype"], "interrupt");
}

#[test]
fn a_new_model_or_effort_changes_the_running_session() {
    let mut t = Translator::new();
    let out = t.engine(json!({"id": 25, "method": "turn/start", "params": {
        "model": "claude-haiku", "effort": "medium", "input": [{"type": "text", "text": "go"}]}}));
    let sent = cli(&out);
    assert_eq!(sent[0]["request"], json!({"subtype": "set_model", "model": "haiku"}));
    assert_eq!(sent[1]["request"]["settings"]["effortLevel"], "medium");
    assert_eq!(sent[2]["type"], "user");
}

#[test]
fn a_failed_reply_says_why_and_fenced_json_is_unwrapped() {
    let mut t = Translator::new();
    let (_, mark) = begin(&mut t);
    t.cli(echo(&mark));
    let out = t.cli(json!({"type": "result", "subtype": "success", "is_error": true, "result": "Usage limit reached"}));
    assert!(engine(&out).iter().any(|v| v["params"]["item"]["text"] == "Usage limit reached"));
    assert_eq!(completed(&out).as_deref(), Some("failed"));
    assert_eq!(bare("```json\n{\"a\":1}\n```"), "{\"a\":1}");
    assert_eq!(bare(" plain "), "plain");
}

#[test]
fn the_menu_shape_is_the_one_the_engine_reads() {
    let all = offers();
    assert_eq!(all[0]["model"], "claude-sonnet");
    assert_eq!(all[0]["isDefault"], true);
    assert_eq!(all[2]["supportedReasoningEfforts"], json!([]));
    assert!(all[2]["defaultReasoningEffort"].is_null());
}

#[test]
fn what_a_turn_cost_is_reported_as_a_running_total_with_cached_input_counted_in() {
    let mut t = Translator::new();
    let spend = |t: &mut Translator| {
        let (_, mark) = begin(t);
        t.cli(echo(&mark));
        let out = t.cli(json!({"type": "result", "subtype": "success", "result": "ok", "usage": {
            "input_tokens": 2, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 900, "output_tokens": 7}}));
        engine(&out)
            .into_iter()
            .find(|v| v["method"] == "thread/tokenUsage/updated")
            .unwrap()["params"]["tokenUsage"]["total"]
            .clone()
    };
    assert_eq!(spend(&mut t), json!({"inputTokens": 1002, "cachedInputTokens": 900, "outputTokens": 7, "modelRequests": 0}));
    assert_eq!(spend(&mut t), json!({"inputTokens": 2004, "cachedInputTokens": 1800, "outputTokens": 14, "modelRequests": 0}));
}

#[test]
fn what_is_left_of_the_claude_plan_is_passed_on() {
    let mut t = Translator::new();
    // Claude Code's own event, as it sent one on a plan with a weekly window.
    let out = t.cli(json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed",
        "rateLimitType": "seven_day", "unifiedWindows": {"seven_day": {"utilization": 0.72, "resetsAt": 1797832800}}}}));
    let update = engine(&out)[0];
    assert_eq!(update["method"], "account/rateLimits/updated");
    let left = crate::pilot::allowance::headroom(&update["params"]).unwrap();
    assert_eq!((left.left, left.resets_at, left.window_mins), (28, Some(1797832800), Some(10_080)));
    assert!(t.cli(json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}})).is_empty());
}

#[test]
fn a_model_claude_code_reports_that_pilot_never_heard_of_is_offered() {
    let mut t = Translator::new();
    let report = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "init", "response": {"models": [
        {"value": "default", "displayName": "Default (recommended)"},
        {"value": "sonnet", "displayName": "Sonnet 5.5", "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]},
        {"value": "fable", "displayName": "Fable 5.2", "supportedEffortLevels": ["low", "medium", "high"]},
        {"value": "claude-fable-5-1", "displayName": "Fable 5.1"},
        {"value": "Bad Name", "displayName": "Odd"}]}}});
    let out = t.cli(report.clone());
    assert!(matches!(out.as_slice(), [Out::Models(list)] if list.len() == 5));
    // Said again, it is not news.
    assert!(t.cli(report).is_empty());
    let asked = t.engine(json!({"id": 1, "method": "model/list"}));
    let menu = engine(&asked)[0]["result"]["data"].as_array().unwrap().clone();
    let ids: Vec<&str> = menu.iter().filter_map(|m| m["model"].as_str()).collect();
    assert_eq!(ids, ["claude-sonnet", "claude-opus", "claude-haiku", "claude-fable"]);
    assert_eq!(menu[0]["isDefault"], true);
    assert_eq!(menu[0]["supportedReasoningEfforts"], offers()[0]["supportedReasoningEfforts"]);
    assert_eq!(menu[3]["displayName"], "Claude Fable 5.2");
    assert_eq!(menu[3]["supportedReasoningEfforts"], json!([{"reasoningEffort": "low"}, {"reasoningEffort": "medium"}, {"reasoningEffort": "high"}]));
    // What was reported last time is in the menu before Claude Code runs.
    let kept = match out.into_iter().next() {
        Some(Out::Models(list)) => list,
        _ => panic!("no list kept"),
    };
    let mut fresh = Translator::new().known(kept);
    let asked = fresh.engine(json!({"id": 2, "method": "model/list"}));
    assert_eq!(engine(&asked)[0]["result"]["data"].as_array().unwrap().len(), 4);
}
