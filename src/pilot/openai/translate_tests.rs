use super::*;

fn engine(out: &[Out]) -> Vec<&Value> {
    out.iter().filter_map(|o| if let Out::Engine(v) = o { Some(v) } else { None }).collect()
}
fn api(out: &[Out]) -> Vec<&Value> {
    out.iter().filter_map(|o| if let Out::Api(v) = o { Some(v) } else { None }).collect()
}
fn started() -> Translator {
    let mut t = Translator::new();
    t.engine(json!({"id": 3, "method": "thread/start", "params": {
        "developerInstructions": "rules",
        "dynamicTools": [{"type": "function", "name": "pilot", "description": "d", "inputSchema": {"type": "object"}}]}}));
    t
}
fn ask(t: &mut Translator, words: &str) -> Vec<Out> {
    t.engine(json!({"id": 21, "method": "turn/start", "params": {"model": "gpt-6-luna", "effort": "ultra",
        "input": [{"type": "text", "text": words}]}}))
}
fn call(id: &str) -> Value {
    json!({"type": "response.output_item.done", "item": {"type": "function_call", "call_id": id,
        "name": "pilot", "arguments": "{\"action\":\"screen\"}"}})
}
fn done(id: &str) -> Value {
    json!({"type": "response.completed", "response": {"id": id,
        "usage": {"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60}, "output_tokens": 5}}})
}
fn answer(out: &[Out], picture: &str) -> Value {
    json!({"id": engine(out)[0]["id"], "result": {"success": true, "contentItems": [
        {"type": "inputText", "text": "the screen"}, {"type": "inputImage", "imageUrl": picture}]}})
}
fn status(out: &[Out]) -> Option<String> {
    engine(out).into_iter().find(|v| v["method"] == "turn/completed").map(|v| v["params"]["turn"]["status"].as_str().unwrap().to_owned())
}

#[test]
fn a_thread_opens_the_socket_and_the_first_request_carries_everything() {
    let mut t = Translator::new();
    let out = t.engine(json!({"id": 3, "method": "thread/start", "params": {
        "baseInstructions": "base", "developerInstructions": "more",
        "dynamicTools": [{"type": "function", "name": "pilot", "description": "d", "inputSchema": {"type": "object"}}]}}));
    assert_eq!(out, vec![Out::Open(json!({"id": 3, "result": {"thread": {"id": "openai"}, "modelProvider": "openai"}}))]);
    let out = ask(&mut t, "go");
    let body = api(&out)[0];
    assert_eq!(body["type"], "response.create");
    assert!(body.get("instructions").is_none());
    assert_eq!(body["input"][0], json!({"type": "message", "role": "developer",
        "content": [{"type": "input_text", "text": "base\n\nmore"}]}));
    assert_eq!(body["tools"][0], json!({"type": "function", "name": "pilot", "description": "d", "parameters": {"type": "object"}, "strict": false}));
    assert_eq!((&body["model"], &body["reasoning"]["effort"], &body["store"]), (&json!("gpt-6-luna"), &json!("max"), &json!(false)));
    assert!(body.get("previous_response_id").is_none());
}

#[test]
fn a_tool_step_sends_only_its_result() {
    let mut t = started();
    ask(&mut t, "go");
    let asked = t.server(call("c1"));
    assert_eq!(engine(&asked)[0]["method"], "item/tool/call");
    assert_eq!(engine(&asked)[0]["params"]["arguments"], json!({"action": "screen"}));
    assert!(api(&t.server(done("r1"))).is_empty());
    let out = t.engine(answer(&asked, "data:image/png;base64,AAAA"));
    let body = api(&out)[0];
    assert_eq!(body["previous_response_id"], "r1");
    assert_eq!(body["input"].as_array().unwrap().len(), 1);
    assert_eq!(body["input"][0]["type"], "function_call_output");
    assert_eq!(body["input"][0]["output"][1], json!({"type": "input_image", "image_url": "data:image/png;base64,AAAA"}));
    t.server(json!({"type": "response.output_item.done", "item": {"type": "message", "id": "m1",
        "content": [{"type": "output_text", "text": "Done."}]}}));
    let end = t.server(done("r2"));
    assert_eq!(status(&end).as_deref(), Some("completed"));
    assert_eq!(engine(&end)[0]["params"]["tokenUsage"]["total"]["cachedInputTokens"], 120);
}

#[test]
fn a_result_that_beats_the_end_of_the_reply_waits_for_it() {
    let mut t = started();
    ask(&mut t, "go");
    let asked = t.server(call("c1"));
    assert!(t.engine(answer(&asked, "data:image/png;base64,AAAA")).is_empty());
    let out = t.server(done("r1"));
    assert_eq!(api(&out)[0]["previous_response_id"], "r1");
    assert_eq!(api(&out)[0]["input"][0]["type"], "function_call_output");
}

#[test]
fn stopping_during_a_tool_call_leaves_a_conversation_openai_will_take() {
    let mut t = started();
    let turn = engine(&ask(&mut t, "go"))[0]["result"]["turn"]["id"].clone();
    t.server(call("c1"));
    t.server(done("r1"));
    let out = t.engine(json!({"id": 22, "method": "turn/interrupt", "params": {"turnId": turn}}));
    assert_eq!(status(&out).as_deref(), Some("interrupted"));
    assert!(out.contains(&Out::Hang));
    let next = ask(&mut t, "instead do this");
    let input = api(&next)[0]["input"].as_array().unwrap().clone();
    assert_eq!(input.iter().map(|i| i["type"].as_str().unwrap()).collect::<Vec<_>>(),
        ["message", "message", "function_call", "function_call_output", "message"]);
}

#[test]
fn a_dropped_socket_is_asked_again_once_with_old_pictures_left_out() {
    let mut t = started();
    ask(&mut t, "go");
    for (n, id) in ["c1", "c2", "c3"].into_iter().enumerate() {
        let asked = t.server(call(id));
        t.server(done(&format!("r{n}")));
        t.engine(answer(&asked, "data:image/png;base64,AAAA"));
    }
    let again = t.server(json!({"type": "closed"}));
    let body = api(&again)[0];
    assert!(body.get("previous_response_id").is_none());
    let text = body["input"].to_string();
    assert_eq!(text.matches("input_image").count(), 2);
    assert_eq!(text.matches("an earlier picture").count(), 1);
    assert_eq!(status(&t.server(json!({"type": "closed"}))).as_deref(), Some("failed"));
}

#[test]
fn an_empty_balance_ends_the_turn_and_names_the_reason() {
    let mut t = started();
    ask(&mut t, "go");
    let out = t.server(json!({"type": "error", "status": 429, "error": {
        "code": "credit_balance_exhausted", "message": "No credits left"}}));
    assert_eq!(engine(&out)[0]["params"]["item"]["text"], "credit_balance_exhausted: No credits left");
    assert_eq!(status(&out).as_deref(), Some("failed"));
}

#[test]
fn words_added_mid_turn_go_with_the_next_request() {
    let mut t = started();
    let turn = engine(&ask(&mut t, "go"))[0]["result"]["turn"]["id"].clone();
    let out = t.engine(json!({"id": 22, "method": "turn/steer", "params": {"expectedTurnId": turn,
        "input": [{"type": "text", "text": "also this"}]}}));
    assert_eq!(engine(&out)[0]["result"]["turnId"], turn);
    let next = t.server(done("r1"));
    assert_eq!(status(&next), None);
    assert_eq!(api(&next)[0]["input"][0]["content"][0]["text"], "also this");
}

#[test]
fn folding_the_conversation_sends_the_rules_again_after_the_summary() {
    let mut t = started();
    ask(&mut t, "go");
    t.server(json!({"type": "response.output_item.done", "item": {"type": "compaction", "encrypted_content": "xx"}}));
    let asked = t.server(call("c1"));
    t.server(done("r1"));
    let out = t.engine(answer(&asked, "data:image/png;base64,AAAA"));
    let body = api(&out)[0];
    assert!(body.get("previous_response_id").is_none());
    let kinds: Vec<_> = body["input"].as_array().unwrap().iter().map(|i| (i["type"].as_str().unwrap(), i["role"].as_str())).collect();
    assert_eq!(kinds, [("compaction", None), ("message", Some("developer")), ("function_call", None), ("function_call_output", None)]);
}

#[test]
fn only_plain_model_families_are_taken_from_the_accounts_list() {
    for (id, version, name) in [("gpt-6.4-vega", "6.4", "Vega"), ("gpt-7-orion", "7", "Orion")] {
        assert_eq!(family(id), Some((version.into(), name.into())), "{id}");
    }
    for id in ["gpt-6.4-vega-2026-12-01", "gpt-5.5-pro", "gpt-5.3-codex", "gpt-6-audio", "gpt-6.4-realtime", "gpt-image-2", "text-embedding-4", "o9-mini", "gpt-6.x-vega", "gpt-6.4-", "gpt-6.4"] {
        assert_eq!(family(id), None, "{id}");
    }
}

#[test]
fn a_family_the_account_lists_joins_the_menu_with_the_efforts_every_model_has() {
    let mut t = Translator::new();
    let ask = |t: &mut Translator| match &t.engine(json!({"id": 1, "method": "model/list"}))[..] {
        [Out::Engine(v)] => v["result"]["data"].as_array().unwrap().clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(ask(&mut t).len(), offers().len());
    // Same release as one already offered, older releases, other kinds of model: all ignored.
    t.found(["gpt-6.2-sol", "gpt-6.1-sol", "gpt-5.6-luna", "gpt-6-audio", "gpt-5.5-pro", "gpt-6.4-vega", "gpt-6.5-vega", "gpt-5.9-vega"].map(String::from).to_vec());
    let menu = ask(&mut t);
    assert_eq!(menu.len(), offers().len() + 1);
    let new = menu.last().unwrap();
    assert_eq!((new["model"].as_str(), new["displayName"].as_str()), (Some("gpt-6.5-vega"), Some("GPT-6.5 Vega")));
    assert_eq!(new["supportedReasoningEfforts"].as_array().unwrap().len(), 3);
    assert_eq!(new["isDefault"], false);
    // A new name from an older generation is left out, from the current one it is offered.
    t.found(vec!["gpt-5.4-mini".into(), "gpt-5.4-nano".into()]);
    assert_eq!(ask(&mut t).len(), offers().len());
    t.found(vec!["gpt-6.1-mini".into()]);
    assert_eq!(ask(&mut t).last().unwrap()["model"], "gpt-6.1-mini");
    // A newer release of a name already offered is offered.
    t.found(vec!["gpt-6.4-astra".into()]);
    assert_eq!(ask(&mut t).last().unwrap()["model"], "gpt-6.4-astra");
}
