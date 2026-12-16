//! Frames as Antigravity 1.5.32 sent them, and what the engine sends.

use super::{Out, Translator};
use serde_json::{json, Value};

fn engine(out: &[Out]) -> Vec<&Value> {
    out.iter().filter_map(|o| match o { Out::Engine(v) => Some(v), _ => None }).collect()
}
fn agent(out: &[Out]) -> Vec<&Value> {
    out.iter().filter_map(|o| match o { Out::Agent(v) => Some(v), _ => None }).collect()
}
fn answer(to: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": to["id"], "result": result})
}
fn update(u: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": u}})
}

/// A translator with a session open and a turn running.
fn working() -> (Translator, String, Value) {
    let mut t = Translator::new("/tmp/x".into(), json!({"name": "pilot"}));
    let out = t.engine(json!({"id": 3, "method": "thread/start", "params": {
        "developerInstructions": "Be brief.",
        "dynamicTools": [{"name": "Click", "description": "Click.", "inputSchema": {"type": "object"}}]}}));
    assert_eq!(out[0], Out::Launch);
    let out = t.agent(answer(agent(&out)[0], json!({"protocolVersion": 1})));
    let new = agent(&out)[0].clone();
    assert_eq!(new["method"], "session/new");
    let system = new["params"]["_meta"]["antigravity"]["systemPrompt"]["append"].as_str().unwrap();
    assert!(system.starts_with("Be brief."));
    assert!(system.contains(r#""name":"Click""#), "schemas go up front: {system}");
    assert_eq!(new["params"]["mcpServers"][0]["name"], "pilot");
    let out = t.agent(answer(&new, json!({"sessionId": "s1", "models": {"currentModelId": "gemini-4-neon-high"}})));
    assert_eq!(agent(&out)[0]["params"]["modelId"], "gemini-4-carbon-low");
    assert_eq!(engine(&out)[0]["result"]["modelProvider"], "google");
    let out = t.engine(json!({"id": 4, "method": "turn/start", "params": {
        "input": [{"type": "text", "text": "File the ticket"}, {"type": "image", "url": "data:image/png;base64,AAA"}]}}));
    let turn = engine(&out)[0]["result"]["turn"]["id"].as_str().unwrap().to_owned();
    let prompt = agent(&out)[0].clone();
    assert_eq!(prompt["method"], "session/prompt");
    assert_eq!(prompt["params"]["prompt"][1], json!({"type": "image", "mimeType": "image/png", "data": "AAA"}));
    (t, turn, prompt)
}

fn call(t: &mut Translator) -> Vec<Out> {
    t.tool_server(7, json!({"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "Click", "arguments": {"label": 3}}}))
}

fn steer(t: &mut Translator, turn: &str) {
    let out = t.engine(json!({"id": 9, "method": "turn/steer", "params": {
        "expectedTurnId": turn, "input": [{"type": "text", "text": "Make it urgent"}]}}));
    assert_eq!(engine(&out)[0]["result"]["turnId"], turn);
}

const USAGE: &str = r#"{"inputTokens": 31302, "outputTokens": 166, "cachedReadTokens": 26742, "cachedWriteTokens": 0, "thoughtTokens": 129, "totalTokens": 58210}"#;

#[test]
fn pilot_tools_are_listed_and_a_call_goes_to_the_engine_and_back() {
    let (mut t, turn, _) = working();
    let out = t.tool_server(7, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let Out::Tools(7, list) = &out[0] else { panic!() };
    assert_eq!(list["result"]["tools"][0]["name"], "Click");
    assert!(t.tool_server(7, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_empty());
    let out = call(&mut t);
    let asked = engine(&out)[0].clone();
    assert_eq!(asked["method"], "item/tool/call");
    assert_eq!((asked["params"]["turnId"].as_str(), asked["params"]["tool"].as_str()), (Some(turn.as_str()), Some("Click")));
    let out = t.engine(json!({"id": asked["id"], "result": {"success": true, "contentItems": [{"type": "inputText", "text": "Clicked"}]}}));
    let Out::Tools(7, reply) = &out[0] else { panic!() };
    assert_eq!(reply["id"], 11);
    assert_eq!(reply["result"], json!({"content": [{"type": "text", "text": "Clicked"}], "isError": false}));
}

#[test]
fn calls_made_together_run_one_at_a_time_and_a_failure_drops_the_rest() {
    let (mut t, _, _) = working();
    let first = engine(&call(&mut t))[0].clone();
    assert!(call(&mut t).is_empty(), "the second waits its turn");
    assert!(call(&mut t).is_empty());
    let out = t.engine(json!({"id": first["id"], "result": {"success": true, "contentItems": []}}));
    let second = engine(&out)[0].clone();
    assert_eq!(second["method"], "item/tool/call");
    assert_ne!(second["id"], first["id"]);
    let out = t.engine(json!({"id": second["id"], "result": {"success": false, "contentItems": []}}));
    assert!(engine(&out).is_empty(), "the third is not run");
    let replies: Vec<_> = out.iter().filter(|o| matches!(o, Out::Tools(_, v) if v["result"]["isError"] == true)).collect();
    assert_eq!(replies.len(), 2);
}

#[test]
fn added_words_ride_with_the_next_tool_result() {
    let (mut t, turn, _) = working();
    let asked = engine(&call(&mut t))[0].clone();
    steer(&mut t, &turn);
    let out = t.engine(json!({"id": asked["id"], "result": {"success": true, "contentItems": []}}));
    let Out::Tools(_, reply) = &out[0] else { panic!() };
    assert_eq!(reply["result"]["content"][1]["text"], "Make it urgent");
}

#[test]
fn added_words_with_no_tool_left_become_a_prompt_in_the_same_turn() {
    let (mut t, turn, prompt) = working();
    steer(&mut t, &turn);
    let out = t.agent(answer(&prompt, json!({"stopReason": "end_turn"})));
    let next = agent(&out)[0];
    assert_eq!(next["method"], "session/prompt");
    assert_eq!(next["params"]["prompt"][0]["text"], "Make it urgent");
    assert!(engine(&out).is_empty(), "the turn is not over");
    let out = t.agent(answer(next, json!({"stopReason": "end_turn"})));
    assert_eq!(engine(&out).last().unwrap()["params"]["turn"], json!({"id": turn, "status": "completed"}));
}

#[test]
fn a_reply_streams_and_the_cost_counts_every_round_trip() {
    let (mut t, _, prompt) = working();
    let per_request = update(json!({"sessionUpdate": "usage_update", "used": 29061, "_meta": {"antigravity": {"turnUsage": {"inputTokens": 28953}}}}));
    t.agent(update(json!({"sessionUpdate": "usage_update", "used": 0, "size": 1048576})));
    t.agent(per_request.clone());
    let out = t.agent(update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Done"}, "messageId": "step-3"})));
    assert_eq!(engine(&out)[0]["params"]["delta"], "Done");
    t.agent(per_request);
    let out = t.agent(answer(&prompt, json!({"stopReason": "end_turn", "usage": serde_json::from_str::<Value>(USAGE).unwrap()})));
    let sent = engine(&out);
    assert_eq!(sent[0]["params"]["item"], json!({"type": "agentMessage", "id": "step-3", "text": "Done"}));
    assert_eq!(sent[1]["params"]["tokenUsage"]["total"],
        json!({"inputTokens": 58044, "cachedInputTokens": 26742, "outputTokens": 166, "modelRequests": 2}));
    assert_eq!(sent[2]["method"], "turn/completed");
}

#[test]
fn stop_cancels_the_prompt_and_refuses_what_is_waiting() {
    let (mut t, turn, prompt) = working();
    call(&mut t);
    let out = t.engine(json!({"id": 9, "method": "turn/interrupt", "params": {"turnId": turn}}));
    assert_eq!(agent(&out)[0]["method"], "session/cancel");
    assert!(out.iter().any(|o| matches!(o, Out::Tools(7, v) if v["result"]["isError"] == true)));
    let out = call(&mut t);
    assert!(engine(&out).is_empty(), "nothing runs after a stop");
    let out = t.agent(answer(&prompt, json!({"stopReason": "cancelled"})));
    assert_eq!(engine(&out).last().unwrap()["params"]["turn"]["status"], "interrupted");
}

#[test]
fn only_pilot_tools_and_looking_are_allowed() {
    let (mut t, _, _) = working();
    let mut ask = |call: Value| {
        let out = t.agent(json!({"jsonrpc": "2.0", "id": "1", "method": "session/request_permission", "params": {"toolCall": call,
            "options": [{"optionId": "allow", "kind": "allow_once"}, {"optionId": "deny", "kind": "reject_once"}]}}));
        agent(&out)[0]["result"]["outcome"]["optionId"].as_str().unwrap().to_owned()
    };
    assert_eq!(ask(json!({"kind": "execute", "args": {"ServerName": "pilot", "ToolName": "Click"}})), "allow");
    assert_eq!(ask(json!({"kind": "read", "args": {}})), "allow");
    assert_eq!(ask(json!({"kind": "execute", "args": {"CommandLine": "osascript"}})), "deny");
}

#[test]
fn a_missing_sign_in_fails_the_thread_with_the_agents_words() {
    let mut t = Translator::new("/tmp/x".into(), json!({}));
    let out = t.engine(json!({"id": 3, "method": "thread/start", "params": {}}));
    let out = t.agent(answer(agent(&out)[0], json!({})));
    let new = agent(&out)[0].clone();
    let out = t.agent(json!({"jsonrpc": "2.0", "id": new["id"], "error": {"code": -32000, "message": "Authentication required"}}));
    assert_eq!(engine(&out)[0]["id"], 3);
    assert_eq!(engine(&out)[0]["error"]["message"], "Authentication required");
}
