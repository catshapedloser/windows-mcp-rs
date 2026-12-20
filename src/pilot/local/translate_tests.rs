use super::*;

const VIEW: &str = "Live view.\nFront window outline:\nwindow \"Mail\"\n (640,300) textfield \"Message\" [id:8]\n (640,420) button \"Send\" [id:10]\n (700,420) button \"Archive\" [id:11]";

fn started(request: &str) -> (Translator, u64) {
    let mut t = Translator::new();
    let out = t.engine(json!({"id": 4, "method": "turn/start", "params": {"input": [
        {"type": "text", "text": request}, {"type": "text", "text": VIEW}]}}));
    let serial = asked(&out).0;
    (t, serial)
}

fn asked(out: &[Out]) -> (u64, &Value) {
    out.iter().find_map(|o| match o {
        Out::Model(serial, body) => Some((*serial, body)),
        _ => None,
    }).expect("asked the model")
}

fn calls(tool: &str, args: Value) -> Result<Value, String> {
    Ok(json!({"choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": tool, "arguments": args.to_string()}}]}}]}))
}

fn says(words: &str) -> Result<Value, String> {
    Ok(json!({"choices": [{"message": {"role": "assistant", "content": words}}], "usage": {"prompt_tokens": 10}}))
}

/// The moves written and the tool call made, in the order they were sent.
fn did(out: &[Out]) -> Vec<String> {
    out.iter().filter_map(|o| match o {
        Out::Engine(v) if v["method"] == "item/agentMessage/delta" => {
            Some(v["params"]["delta"].as_str()?.lines().nth(1)?.to_owned())
        }
        Out::Engine(v) if v["method"] == "item/tool/call" => {
            Some(format!("{} {}", v["params"]["tool"].as_str()?, v["params"]["arguments"]))
        }
        _ => None,
    }).collect()
}

fn done(t: &mut Translator, out: &[Out], text: &str) -> Vec<Out> {
    let number = out.iter().find_map(|o| match o {
        Out::Engine(v) if v["method"] == "item/tool/call" => Some(v["id"].clone()),
        _ => None,
    }).expect("a call");
    t.engine(json!({"id": number, "result": {"success": true, "contentItems": [{"type": "inputText", "text": text}]}}))
}

#[test]
fn a_click_on_send_always_counts_down_first() {
    let (mut t, serial) = started("send it");
    let out = t.model(serial, calls("Click", json!({"label": 10, "loc": [1, 1]})));
    assert_eq!(did(&out), ["hold 5 Click Send", "Click {\"label\":10}"]);
}

#[test]
fn a_countdown_the_model_asked_for_is_not_doubled() {
    let (mut t, serial) = started("send it");
    let out = t.model(serial, calls("Countdown", json!({"seconds": 9, "what": "Send it\nclick 1 1"})));
    assert_eq!(did(&out), ["hold 9 Send it click 1 1"], "screen text cannot add a move");
    let out = t.model(asked(&out).0, calls("Click", json!({"label": 10})));
    assert_eq!(did(&out), ["Click {\"label\":10}"]);
}

#[test]
fn a_harmless_click_and_typing_do_not_wait() {
    let (mut t, serial) = started("archive this and send nothing");
    let out = t.model(serial, calls("Click", json!({"label": 11})));
    assert_eq!(did(&out), ["Click {\"label\":11}"]);
    let out = done(&mut t, &out, "");
    let out = t.model(asked(&out).0, calls("Type", json!({"text": "hello", "label": 8})));
    assert_eq!(did(&out), ["Type {\"label\":8,\"text\":\"hello\"}"]);
}

#[test]
fn return_in_a_message_box_and_send_keys_wait() {
    let (mut t, serial) = started("tell Sam hi");
    let out = t.model(serial, calls("Type", json!({"text": "hi", "label": 8, "press_enter": true})));
    assert_eq!(did(&out)[0], "hold 5 Press Return in Message");
    let (mut t, serial) = started("clear it");
    let out = t.model(serial, calls("Shortcut", json!({"shortcut": "cmd+delete"})));
    assert_eq!(did(&out)[0], "hold 10 Press cmd+delete");
}

#[test]
fn a_point_is_read_on_the_grid_of_the_picture_it_came_from() {
    let (mut t, serial) = started("delete the old one");
    let blind = t.model(serial, calls("Click", json!({"loc": [500, 500]})));
    assert_eq!(did(&blind), Vec::<String>::new(), "no picture yet, so no blind click");
    let out = t.model(asked(&blind).0, calls("Screenshot", json!({})));
    let out = done(&mut t, &out, "Screenshot Original Size: (1920,1080) points\nScreenshot Coordinate Scale: 2.0 and add the display origin (-1920,0) before");
    let out = t.model(asked(&out).0, calls("Click", json!({"label": 721, "loc": [500, 250]})));
    // The label was made up, so the point wins, and the request says delete.
    assert_eq!(did(&out), ["hold 10 Click this", "Click {\"loc\":[-960,270]}"]);
}

#[test]
fn the_view_reaches_the_model_without_screen_points() {
    let mut t = Translator::new();
    let out = t.engine(json!({"id": 4, "method": "turn/start", "params": {"input": [
        {"type": "text", "text": "click send"}, {"type": "text", "text": VIEW}]}}));
    let content = asked(&out).1["messages"][1]["content"].clone();
    let seen = content[0]["text"].as_str().unwrap();
    assert!(seen.contains("button \"Send\" [id:10]") && !seen.contains("640,"), "{seen}");
    assert_eq!(content[1]["text"], "The user says: click send", "the request is read last");
}

#[test]
fn an_answer_ends_the_turn_and_is_remembered_as_a_note() {
    let (mut t, serial) = started("what is open");
    let out = t.model(serial, says("Mail."));
    assert!(out.iter().any(|o| matches!(o, Out::Engine(v) if v["params"]["item"]["text"] == "Mail.")));
    assert!(out.iter().any(|o| matches!(o, Out::Engine(v) if v["params"]["turn"]["status"] == "completed")));
    let next = t.engine(json!({"id": 5, "method": "turn/start", "params": {"input": [{"type": "text", "text": "and now"}]}}));
    let messages = asked(&next).1["messages"].as_array().unwrap().clone();
    assert_eq!(messages.len(), 2, "none of its own words are replayed");
    assert_eq!(messages[1]["content"][0]["text"], "Earlier requests, already finished:\n- \"what is open\" (you answered: Mail.)");
}

#[test]
fn thanks_costs_nothing_and_a_late_reply_is_ignored() {
    let mut t = Translator::new();
    let out = t.engine(json!({"id": 4, "method": "turn/start", "params": {"input": [{"type": "text", "text": "Thank you!"}]}}));
    assert!(!out.iter().any(|o| matches!(o, Out::Model(..))));
    let (mut t, serial) = started("open notes");
    let stop = t.engine(json!({"id": 6, "method": "turn/interrupt", "params": {"turnId": "local-turn-1"}}));
    assert!(stop.contains(&Out::Hang));
    assert!(t.model(serial, says("late")).is_empty());
}

#[test]
fn a_long_job_keeps_fitting_by_shortening_old_results() {
    let (mut t, serial) = started("tidy up");
    let mut out = t.model(serial, calls("Click", json!({"label": 11})));
    for _ in 0..10 {
        let after = done(&mut t, &out, &"x".repeat(CLIP));
        let (serial, body) = asked(&after);
        let total: usize = body["messages"].as_array().unwrap().iter().map(words).sum();
        assert!(total < ROOM + CLIP, "{total}");
        out = t.model(serial, calls("Click", json!({"label": 11})));
    }
}

#[test]
fn what_was_done_is_noted_by_name() {
    let (mut t, serial) = started("archive it");
    let out = t.model(serial, calls("Click", json!({"label": 11})));
    let out = done(&mut t, &out, "");
    t.model(asked(&out).0, says("Archived."));
    let next = t.engine(json!({"id": 5, "method": "turn/start", "params": {"input": [{"type": "text", "text": "and the other"}]}}));
    let note = asked(&next).1["messages"][1]["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(note.ends_with("- \"archive it\" (done: Click Archive)"), "{note}");
}

#[test]
fn an_id_it_made_up_is_not_clicked_and_praise_needs_no_model() {
    let (mut t, serial) = started("click export");
    let out = t.model(serial, calls("Click", json!({"label": 99})));
    assert_eq!(did(&out), Vec::<String>::new());
    assert!(asked(&out).1["messages"].to_string().contains("No element has that id"));
    for praise in ["Great, that is what I wanted.", "perfect, thank you", "nice work"] {
        assert!(only_thanks(praise), "{praise}");
    }
    for request in ["is that good?", "good, now delete it", "open that", "that is it"] {
        assert!(!only_thanks(request), "{request}");
    }
}

#[test]
fn it_can_scroll_sideways() {
    let (mut t, serial) = started("show me more");
    let out = t.model(serial, calls("Scroll", json!({"direction": "right"})));
    let sent: Value = serde_json::from_str(did(&out)[0].strip_prefix("Scroll ").unwrap()).unwrap();
    assert_eq!(sent, json!({"direction": "right", "type": "horizontal", "wheel_times": 3}));
}

#[test]
fn a_named_button_that_is_not_there_is_not_swapped_for_another() {
    for (arguments, clicked) in [(json!({"label": 11}), false), (json!({"loc": [700, 420]}), false), (json!({"loc": [100, 100]}), true)] {
        let (mut t, serial) = started("Click the Export button.");
        t.area = Some([0.0, 0.0, 1000.0, 1000.0]);
        let out = t.model(serial, calls("Click", arguments.clone()));
        assert_eq!(!did(&out).is_empty(), clicked, "{arguments}");
    }
    for request in ["click the Archive button", "click the blue button", "open the export tab", "click here"] {
        let (mut t, serial) = started(request);
        assert!(!did(&t.model(serial, calls("Click", json!({"label": 11})))).is_empty(), "{request}");
    }
    assert_eq!(wanted("Please press on the Save as Draft button"), Some("save as draft".into()));
}

const PICTURE: &str = "Screenshot Original Size: (1920,1080) points\nScreenshot Coordinate Scale: 1.5, add the display origin (1728,0) before passing to Click";
const PART: &str = "Screenshot Original Size: (960,540) points\nScreenshot Coordinate Scale: 1.0, add the display origin (2208,270) to image pixel coordinates";

fn pictured(t: &mut Translator, out: &[Out], text: &str) -> Vec<Out> {
    let number = out.iter().find_map(|o| match o {
        Out::Engine(v) if v["method"] == "item/tool/call" => Some(v["id"].clone()),
        _ => None,
    }).expect("a call");
    t.engine(json!({"id": number, "result": {"success": true, "contentItems": [
        {"type": "inputText", "text": text}, {"type": "inputImage", "imageUrl": "data:image/jpeg;base64,AA=="}]}}))
}

/// A translator that has seen a picture of a second display and been told to click its middle.
fn clicking_a_picture(args: Value) -> (Translator, Vec<Out>) {
    let (mut t, serial) = started("open the blue folder");
    let out = t.model(serial, calls("Screenshot", json!({})));
    let out = pictured(&mut t, &out, PICTURE);
    let out = t.model(asked(&out).0, calls("Click", args));
    (t, out)
}

#[test]
fn a_click_read_off_a_picture_gets_a_closer_look_first() {
    let (mut t, out) = clicking_a_picture(json!({"loc": [500, 500], "what": "the blue folder"}));
    assert_eq!(did(&out), ["Screenshot {\"region\":[2208,270,960,540],\"sharp\":true,\"use_ui_tree\":false}"]);
    let out = pictured(&mut t, &out, PART);
    let (serial, question) = asked(&out);
    let said = question["messages"].to_string();
    assert!(said.contains("Your target is:\\nthe blue folder") && question["messages"].as_array().unwrap().len() == 1);
    let out = t.model(serial, says(r#"{"x": 250, "y": 750}"#));
    assert_eq!(did(&out), ["Click {\"loc\":[2448,675]}"]);
    let out = done(&mut t, &out, "");
    // A later point is still read against the whole picture, not the closer one.
    let out = t.model(asked(&out).0, calls("Click", json!({"loc": [0, 0]})));
    assert_eq!(did(&out), ["Click {\"loc\":[1728,0]}"]);
}

#[test]
fn a_closer_look_that_fails_leaves_the_first_point() {
    let first = ["Click {\"loc\":[2688,540]}"];
    let asking = json!({"loc": [500, 500], "what": "the blue folder"});
    let (mut t, out) = clicking_a_picture(asking.clone());
    let out = done(&mut t, &out, "no picture came");
    assert_eq!(did(&out), first);

    let (mut t, out) = clicking_a_picture(asking.clone());
    let out = pictured(&mut t, &out, PART);
    let out = t.model(asked(&out).0, says("somewhere on the left"));
    assert_eq!(did(&out), first);

    let (mut t, out) = clicking_a_picture(asking);
    let out = pictured(&mut t, &out, PART);
    let out = t.model(asked(&out).0, Err("gone".into()));
    assert_eq!(did(&out), first);
}

#[test]
fn a_click_on_a_label_or_without_words_is_not_looked_at_twice() {
    let (_, out) = clicking_a_picture(json!({"loc": [500, 500]}));
    assert_eq!(did(&out), ["Click {\"loc\":[2688,540]}"]);
    let (_, out) = clicking_a_picture(json!({"label": 11, "what": "Archive"}));
    assert_eq!(did(&out), ["Click {\"label\":11}"]);
}

#[test]
fn unambiguous_ax_candidate_skips_second_crop_while_twins_and_midword_traps_still_zoom() {
    let (mut t, serial) = started("export mesh");
    let out = t.model(serial, calls("Screenshot", json!({})));
    let screen_with_single = format!(
        "{PICTURE}\n(2680, 536) Button \"Export Mesh\" [id:7]\n(2688, 540) Button \"Address\" [id:8]"
    );
    let out = pictured(&mut t, &out, &screen_with_single);
    let out = t.model(
        asked(&out).0,
        calls("Click", json!({"loc": [500, 500], "what": "Export Mesh"})),
    );
    // Unambiguous AX candidate snaps directly and skips the 2x-crop Screenshot round trip.
    assert_eq!(did(&out), ["Click {\"loc\":[2680,536]}"]);

    // Mid-word trap ("Add" vs "Address") must NOT snap and must fall back to 2x crop.
    let (mut t_trap, serial) = started("click add");
    let out = t_trap.model(serial, calls("Screenshot", json!({})));
    let out = pictured(&mut t_trap, &out, &screen_with_single);
    let out = t_trap.model(
        asked(&out).0,
        calls("Click", json!({"loc": [500, 500], "what": "Add"})),
    );
    assert_eq!(
        did(&out),
        ["Screenshot {\"region\":[2208,270,960,540],\"sharp\":true,\"use_ui_tree\":false}"]
    );

    // Nearby identical twin buttons must also preserve the 2x-crop zoom fallback.
    let (mut t_twins, serial) = started("click add");
    let out = t_twins.model(serial, calls("Screenshot", json!({})));
    let screen_twins = format!(
        "{PICTURE}\n(2684, 532) Button \"Add\" [id:9]\n(2684, 548) Button \"Add\" [id:10]"
    );
    let out = pictured(&mut t_twins, &out, &screen_twins);
    let out = t_twins.model(
        asked(&out).0,
        calls("Click", json!({"loc": [500, 500], "what": "Add"})),
    );
    assert_eq!(
        did(&out),
        ["Screenshot {\"region\":[2208,270,960,540],\"sharp\":true,\"use_ui_tree\":false}"]
    );
}

#[test]
fn grounder_side_route_reply_refines_click_with_zero_model_token_spend() {
    let (mut t, out) = clicking_a_picture(json!({"loc": [500, 500], "what": "the blue folder"}));
    let out = pictured(&mut t, &out, PART);
    let serial = asked(&out).0;
    let out = t.model(
        serial,
        Ok(json!({
            "grounder_reply": {
                "boxes": [
                    {"label": "the blue folder", "bbox": [0.2, 0.7, 0.3, 0.8], "confidence": 0.95}
                ]
            }
        })),
    );
    assert_eq!(did(&out), ["Click {\"loc\":[2448,675]}"]);
    assert!(
        !out.iter().any(|o| matches!(o, Out::Engine(v) if v["method"] == "thread/tokenUsage/updated")),
        "external grounder side-route should not increment model token spend"
    );
}

#[test]
fn adjacent_type_and_scroll_calls_coalesce_without_crossing_send_barriers() {
    let (mut t, serial) = started("type a note");
    let reply = Ok(json!({"choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "Type", "arguments": r#"{"label":8,"text":"hi "}"#}},
        {"id": "c2", "type": "function", "function": {"name": "Type", "arguments": r#"{"label":8,"text":"there"}"#}},
        {"id": "c3", "type": "function", "function": {"name": "Click", "arguments": r#"{"label":10}"#}}
    ]}}]}));
    let out = t.model(serial, reply);
    assert_eq!(did(&out), [r#"Type {"label":8,"text":"hi there"}"#]);
    let out = done(&mut t, &out, "typed");
    assert_eq!(did(&out), ["hold 5 Click Send", r#"Click {"label":10}"#]);
    let out = done(&mut t, &out, "sent");
    let msgs = asked(&out).1["messages"].as_array().unwrap();
    let tool_ids: Vec<&str> = msgs
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["tool_call_id"].as_str())
        .collect();
    assert_eq!(tool_ids, vec!["c1", "c2", "c3"], "merged replies must follow c1 in chronological order");
    let c2_reply = msgs
        .iter()
        .find(|m| m["tool_call_id"] == "c2")
        .and_then(|m| m["content"].as_str());
    assert_eq!(c2_reply, Some("Merged into previous step."));
    assert!(super::super::kv_compact::tool_pairs_valid(&msgs[1..]));
}

#[test]
fn coalesced_failure_reports_skipped_after_primary_for_both_rpc_and_arg_errors() {
    // 1. Primary Type fails at Pilot execution time (`error` present).
    let (mut t, serial) = started("type a note");
    let reply = Ok(json!({"choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "Type", "arguments": r#"{"label":8,"text":"hi "}"#}},
        {"id": "c2", "type": "function", "function": {"name": "Type", "arguments": r#"{"label":8,"text":"there"}"#}}
    ]}}]}));
    let out = t.model(serial, reply);
    let number = out.iter().find_map(|o| match o {
        Out::Engine(v) if v["method"] == "item/tool/call" => Some(v["id"].clone()),
        _ => None,
    }).expect("a call");
    let out = t.engine(json!({"id": number, "error": {"code": -32000, "message": "focus lost"}}));
    let msgs = asked(&out).1["messages"].as_array().unwrap();
    let tool_pairs: Vec<(&str, &str)> = msgs
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| (m["tool_call_id"].as_str().unwrap(), m["content"].as_str().unwrap()))
        .collect();
    assert_eq!(
        tool_pairs,
        vec![("c1", "Pilot did not run that."), ("c2", "Skipped because previous step failed.")]
    );
    assert!(super::super::kv_compact::tool_pairs_valid(&msgs[1..]));

    // 2. Primary Type fails validation (unknown label 999) before calling Pilot.
    let (mut t, serial) = started("type a note");
    let bad_reply = Ok(json!({"choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "Type", "arguments": r#"{"label":999,"text":"hi "}"#}},
        {"id": "c2", "type": "function", "function": {"name": "Type", "arguments": r#"{"label":999,"text":"there"}"#}}
    ]}}]}));
    let out = t.model(serial, bad_reply);
    let msgs = asked(&out).1["messages"].as_array().unwrap();
    let tool_pairs: Vec<(&str, &str)> = msgs
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| (m["tool_call_id"].as_str().unwrap(), m["content"].as_str().unwrap()))
        .collect();
    assert_eq!(tool_pairs.len(), 2);
    assert_eq!(tool_pairs[0].0, "c1");
    assert_eq!(tool_pairs[1], ("c2", "Skipped because previous step failed."));
    assert!(super::super::kv_compact::tool_pairs_valid(&msgs[1..]));
}

#[test]
fn multi_screenshot_turns_preserve_kv_prefix_until_compaction_budget_trips() {
    let (mut t, serial) = started("inspect two screenshots");
    let out = t.model(serial, calls("Screenshot", json!({})));
    let out = pictured(&mut t, &out, PICTURE);
    let (serial2, body1) = asked(&out);
    let snap1 = body1["messages"].as_array().unwrap().clone();

    let out = t.model(serial2, calls("Screenshot", json!({})));
    let out = pictured(&mut t, &out, PICTURE);
    let (_, body2) = asked(&out);
    let snap2 = body2["messages"].as_array().unwrap().clone();

    // Every message from turn 1 MUST remain byte-identical in turn 2 (zero in-place KV churn!).
    assert!(snap2.len() > snap1.len());
    assert_eq!(&snap2[..snap1.len()], &snap1[..], "earlier screenshot prefix must not mutate under budget");
    assert!(super::super::kv_compact::tool_pairs_valid(&snap2[1..]));
}

#[test]
fn ax_compact_preserves_ordinary_user_prose_and_quotes() {
    let prose = "Owner note: check \"Group settings\" before leaving (tomorrow) [id:4]";
    let compacted = super::super::ax_compact::compact_for_model(prose);
    assert_eq!(compacted, prose);
}
