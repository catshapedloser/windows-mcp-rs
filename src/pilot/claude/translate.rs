//! Claude behind the protocol the engine already speaks to the Codex app
//! server, so one turn loop drives both. This file is only the translation:
//! no processes and no clocks, each message in gives the messages out.

use crate::pilot::wire::{bare, picture, refusal, shown};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Where one message goes.
#[derive(Debug, PartialEq)]
pub enum Out {
    Engine(Value),
    Cli(Value),
    /// Start Claude Code with these instructions.
    Launch { system: String, model: String, effort: String },
    /// The models this Claude Code says it can run, to be kept for the next start.
    Models(Vec<Value>),
}

struct Open {
    id: String,
    /// Marks the words that began this turn.
    opening: String,
    /// Words added during the turn that Claude has not picked up yet.
    unread: Vec<String>,
    /// The reply has to be bare JSON.
    exact: bool,
}

enum Turn {
    Idle,
    /// Words sent and not yet picked up. Anything arriving is from before.
    Asked(Open),
    Working(Open),
    /// Told to stop, waiting for Claude to confirm.
    Stopping(Open),
}

const FIRST_MODEL: &str = "sonnet";
const FIRST_EFFORT: &str = "low";
const PREFIX: &str = "claude-";

pub struct Translator {
    thread: String,
    turn: Turn,
    model: String,
    effort: String,
    tools: Vec<Value>,
    /// Engine call number to the request Claude is waiting on.
    calls: HashMap<u64, (String, Value)>,
    serial: u64,
    message: String,
    said: String,
    /// Input, cached input and output tokens so far, and round trips to the model.
    spent: (u64, u64, u64, u32),
    /// What Claude Code last said it can run (see `listed`).
    live: Vec<Value>,
}

impl Default for Translator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator {
    pub fn new() -> Self {
        Self {
            thread: "claude".into(),
            turn: Turn::Idle,
            model: FIRST_MODEL.into(),
            effort: FIRST_EFFORT.into(),
            tools: Vec::new(),
            calls: HashMap::new(),
            serial: 0,
            message: String::new(),
            said: String::new(),
            spent: (0, 0, 0, 0),
            live: Vec::new(),
        }
    }

    /// Starts with the models Claude Code reported last time, so the menu is right before it runs.
    pub fn known(mut self, live: Vec<Value>) -> Self {
        self.live = live;
        self
    }

    fn next(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    pub fn engine(&mut self, msg: Value) -> Vec<Out> {
        let id = msg["id"].clone();
        let p = &msg["params"];
        match msg["method"].as_str() {
            None => self.answered(msg),
            Some("initialize") => vec![reply(id, json!({}))],
            Some("model/list") => {
                vec![reply(id, json!({"data": offers_with(&self.live), "nextCursor": null}))]
            }
            Some("thread/start") => self.launch(id, p),
            Some("turn/start") => self.ask(id, p),
            Some("turn/steer") => self.add(id, p),
            Some("turn/interrupt") => self.stop(id, p),
            Some(_) if !id.is_null() => vec![Out::Engine(
                json!({"id": id, "error": {"code": -32601, "message": "Unavailable"}}),
            )],
            Some(_) => vec![],
        }
    }

    fn launch(&mut self, id: Value, p: &Value) -> Vec<Out> {
        self.tools = p["dynamicTools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| json!({"name": t["name"], "description": t["description"], "inputSchema": t["inputSchema"]}))
            .collect();
        let system = ["baseInstructions", "developerInstructions"]
            .iter()
            .filter_map(|key| p[*key].as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        vec![
            Out::Launch {
                system,
                model: self.model.clone(),
                effort: self.effort.clone(),
            },
            Out::Cli(control("init", json!({"subtype": "initialize"}))),
            reply(id, json!({"thread": {"id": self.thread}, "modelProvider": "anthropic"})),
        ]
    }

    /// The model and effort change on the running session, so what was
    /// already said stays in mind.
    fn retune(&mut self, p: &Value) -> Vec<Out> {
        let mut out = Vec::new();
        if let Some(model) = p["model"].as_str().and_then(|m| m.strip_prefix(PREFIX)) {
            if model != self.model {
                self.model = model.into();
                let n = self.next();
                out.push(Out::Cli(control(
                    &format!("model-{n}"),
                    json!({"subtype": "set_model", "model": model}),
                )));
            }
        }
        if let Some(effort) = p["effort"].as_str() {
            if effort != self.effort {
                self.effort = effort.into();
                let n = self.next();
                out.push(Out::Cli(control(
                    &format!("effort-{n}"),
                    json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": effort}}),
                )));
            }
        }
        out
    }

    fn words(&mut self, mut content: Vec<Value>) -> (String, Out) {
        let n = self.next();
        // A fixed shape Claude Code accepts, unique within one session.
        let mark = format!("00000000-0000-4000-8000-{n:012}");
        if content.is_empty() {
            content.push(json!({"type": "text", "text": "Continue."}));
        }
        let line = json!({"type": "user", "uuid": mark, "message": {"role": "user", "content": content}});
        (mark, Out::Cli(line))
    }

    fn ask(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let mut out = self.retune(p);
        let mut content = blocks(&p["input"]);
        let exact = p["outputSchema"].is_object();
        if exact {
            content.push(json!({"type": "text", "text": format!(
                "Reply with only one JSON value matching this JSON Schema, with no other text and no code fence: {}",
                p["outputSchema"]
            )}));
        }
        let (opening, line) = self.words(content);
        let turn = format!("claude-turn-{}", self.next());
        self.calls.clear();
        self.said.clear();
        self.turn = Turn::Asked(Open {
            id: turn.clone(),
            opening,
            unread: Vec::new(),
            exact,
        });
        out.push(reply(id, json!({"turn": {"id": turn}})));
        out.push(line);
        out
    }

    fn add(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let wanted = p["expectedTurnId"].as_str().unwrap_or_default();
        let matches = matches!(&self.turn, Turn::Asked(open) | Turn::Working(open) if open.id == wanted);
        if !matches {
            return vec![Out::Engine(
                json!({"id": id, "error": {"code": -32000, "message": "That turn is over"}}),
            )];
        }
        let (mark, line) = self.words(blocks(&p["input"]));
        if let Turn::Asked(open) | Turn::Working(open) = &mut self.turn {
            open.unread.push(mark);
        }
        vec![line, reply(id, json!({"turnId": wanted}))]
    }

    fn stop(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let wanted = p["turnId"].as_str().unwrap_or_default();
        let mut out = vec![reply(id, json!({}))];
        self.turn = match std::mem::replace(&mut self.turn, Turn::Idle) {
            Turn::Asked(open) | Turn::Working(open) if open.id == wanted => {
                let n = self.next();
                out.push(Out::Cli(control(&format!("stop-{n}"), json!({"subtype": "interrupt"}))));
                Turn::Stopping(open)
            }
            other => other,
        };
        out
    }

    /// The engine's answer to a tool call.
    fn answered(&mut self, msg: Value) -> Vec<Out> {
        let Some((request, call)) = msg["id"].as_u64().and_then(|n| self.calls.remove(&n)) else {
            return vec![];
        };
        let result = if msg["error"].is_null() {
            json!({"content": shown(&msg["result"]["contentItems"]), "isError": msg["result"]["success"] != true})
        } else {
            refusal("Pilot did not run that.")
        };
        vec![tool_reply(&request, call, result)]
    }

    pub fn cli(&mut self, msg: Value) -> Vec<Out> {
        match msg["type"].as_str() {
            Some("control_request") => self.requested(msg),
            Some("user") => {
                self.picked_up(msg["uuid"].as_str().unwrap_or_default());
                vec![]
            }
            Some("stream_event") => self.streamed(&msg["event"]),
            Some("result") => self.finished(&msg),
            Some("rate_limit_event") => metered(&msg["rate_limit_info"]["unifiedWindows"]),
            Some("control_response") => self.reported(&msg),
            _ => vec![],
        }
    }

    /// Claude Code answers the opening request with every model it can run.
    fn reported(&mut self, msg: &Value) -> Vec<Out> {
        if msg["response"]["request_id"] != "init" {
            return vec![];
        }
        let listed = listed(&msg["response"]["response"]["models"]);
        if listed.is_empty() || listed == self.live {
            return vec![];
        }
        self.live = listed.clone();
        vec![Out::Models(listed)]
    }

    fn picked_up(&mut self, mark: &str) {
        self.turn = match std::mem::replace(&mut self.turn, Turn::Idle) {
            Turn::Asked(open) if open.opening == mark => Turn::Working(open),
            Turn::Working(mut open) => {
                open.unread.retain(|m| m != mark);
                Turn::Working(open)
            }
            other => other,
        };
    }

    fn requested(&mut self, msg: Value) -> Vec<Out> {
        let request = msg["request_id"].as_str().unwrap_or_default().to_owned();
        if msg["request"]["subtype"] != "mcp_message" {
            return vec![Out::Cli(json!({"type": "control_response", "response": {
                "subtype": "error", "request_id": request, "error": "Unavailable"}}))];
        }
        let q = &msg["request"]["message"];
        let call = q.get("id").cloned().unwrap_or(json!(0));
        match q["method"].as_str() {
            Some("initialize") => vec![tool_reply(
                &request,
                call,
                json!({"protocolVersion": q["params"]["protocolVersion"], "capabilities": {"tools": {}},
                    "serverInfo": {"name": "pilot", "version": env!("CARGO_PKG_VERSION")}}),
            )],
            Some("tools/list") => vec![tool_reply(&request, call, json!({"tools": self.tools}))],
            Some("tools/call") => {
                let Turn::Working(open) = &self.turn else {
                    return vec![tool_reply(&request, call, refusal("That turn is over. Nothing was done."))];
                };
                let turn = open.id.clone();
                let n = self.next();
                self.calls.insert(n, (request, call));
                vec![Out::Engine(json!({"id": n, "method": "item/tool/call", "params": {
                    "threadId": self.thread, "turnId": turn, "callId": format!("claude-call-{n}"),
                    "tool": q["params"]["name"], "arguments": q["params"]["arguments"]}}))]
            }
            _ => vec![tool_reply(&request, call, json!({}))],
        }
    }

    fn streamed(&mut self, e: &Value) -> Vec<Out> {
        let open = match &self.turn {
            Turn::Working(open) => open,
            // Claude is working with no turn open: words left over from a
            // stopped turn. Stop it again.
            Turn::Idle if e["type"] == "message_start" => {
                let n = self.next();
                return vec![Out::Cli(control(&format!("stray-{n}"), json!({"subtype": "interrupt"})))];
            }
            _ => return vec![],
        };
        let (turn, exact) = (open.id.clone(), open.exact);
        match e["type"].as_str() {
            Some("message_start") => {
                self.spent.3 += 1;
                self.message = e["message"]["id"].as_str().unwrap_or_default().into();
                self.said.clear();
                vec![]
            }
            Some("content_block_delta") => match e["delta"]["type"].as_str() {
                Some("text_delta") => {
                    let delta = e["delta"]["text"].as_str().unwrap_or_default();
                    self.said.push_str(delta);
                    vec![self.note("item/agentMessage/delta", &turn, json!({"itemId": self.message, "delta": delta}))]
                }
                // Nothing to show, but the engine should know it is alive.
                Some("thinking_delta") => vec![self.note("item/reasoning/textDelta", &turn, json!({}))],
                _ => vec![],
            },
            Some("message_stop") if !self.said.is_empty() => {
                let text = if exact { bare(&self.said) } else { self.said.clone() };
                vec![self.note(
                    "item/completed",
                    &turn,
                    json!({"item": {"type": "agentMessage", "id": self.message, "text": text}}),
                )]
            }
            _ => vec![],
        }
    }

    fn note(&self, method: &str, turn: &str, mut params: Value) -> Out {
        params["threadId"] = json!(self.thread);
        params["turnId"] = json!(turn);
        Out::Engine(json!({"method": method, "params": params}))
    }

    fn finished(&mut self, msg: &Value) -> Vec<Out> {
        let good = msg["subtype"] == "success" && msg["is_error"] != true;
        let (open, status) = match std::mem::replace(&mut self.turn, Turn::Idle) {
            // Claude answers added words in a follow-on reply. Same turn.
            Turn::Working(open) if good && !open.unread.is_empty() => {
                self.turn = Turn::Working(open);
                return vec![];
            }
            Turn::Working(open) => (open, if good { "completed" } else { "failed" }),
            Turn::Stopping(open) => (open, "interrupted"),
            other => {
                // A result from an earlier turn.
                self.turn = other;
                return vec![];
            }
        };
        self.calls.clear();
        // Claude counts one turn and leaves cached tokens out of the input.
        // The app server reports a running total with them in, so match that.
        let n = |key: &str| msg["usage"][key].as_u64().unwrap_or(0);
        self.spent.0 += n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
        self.spent.1 += n("cache_read_input_tokens");
        self.spent.2 += n("output_tokens");
        let (input, cached, output, requests) = self.spent;
        let mut out = vec![self.note("thread/tokenUsage/updated", &open.id, json!({"tokenUsage": {"total": {
            "inputTokens": input, "cachedInputTokens": cached, "outputTokens": output, "modelRequests": requests}}}))];
        if status == "failed" {
            // Usage limits and sign-in problems arrive as the result's text.
            if let Some(why) = msg["result"].as_str().filter(|s| !s.is_empty()) {
                out.push(self.note(
                    "item/completed",
                    &open.id,
                    json!({"item": {"type": "agentMessage", "id": "claude-error", "text": why}}),
                ));
            }
        }
        out.push(Out::Engine(json!({"method": "turn/completed", "params": {
            "threadId": self.thread, "turn": {"id": open.id, "status": status}}})));
        out
    }
}

/// What the model menu offers, in the app server's own shape.
pub fn offers() -> Vec<Value> {
    [
        ("sonnet", "Claude Sonnet", &["low", "medium", "high"][..], true),
        ("opus", "Claude Opus", &["low", "medium", "high", "xhigh", "max"][..], false),
        ("haiku", "Claude Haiku", &[][..], false),
    ]
    .iter()
    .map(|(alias, label, levels, first)| offer(alias, label, levels, *first))
    .collect()
}

fn offer(alias: &str, label: &str, levels: &[&str], first: bool) -> Value {
    let efforts = levels.iter().map(|n| json!({"reasoningEffort": n})).collect::<Vec<_>>();
    json!({"model": format!("{PREFIX}{alias}"), "displayName": label, "isDefault": first,
        "supportedReasoningEfforts": efforts,
        "defaultReasoningEffort": levels.first(), "inputModalities": ["text", "image"]})
}

/// What is kept of each model Claude Code reports: its short name, label and efforts.
fn listed(models: &Value) -> Vec<Value> {
    let words = |v: &Value| v.as_array().into_iter().flatten().filter_map(|e| e.as_str().map(str::to_owned)).collect::<Vec<_>>();
    let all = models.as_array().into_iter().flatten();
    all.filter_map(|m| {
        let (alias, name) = (m["value"].as_str()?, m["displayName"].as_str()?);
        Some(json!({"value": alias, "displayName": name, "efforts": words(&m["supportedEffortLevels"])}))
    })
    .collect()
}

/// The built-in menu, plus any model Claude Code reports that Pilot has not heard of. Only its
/// short names count: they always mean the newest of their kind. Its default and the pinned
/// versions ("claude-...") stay out, and a model already here keeps its own entry.
pub fn offers_with(live: &[Value]) -> Vec<Value> {
    let mut all = offers();
    for model in live {
        let (Some(alias), Some(name)) = (model["value"].as_str(), model["displayName"].as_str()) else { continue };
        let plain = alias != "default"
            && !alias.starts_with(PREFIX)
            && alias.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && alias.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        let id = format!("{PREFIX}{alias}");
        if !plain || all.iter().any(|m| m["model"] == id.as_str()) {
            continue;
        }
        let levels: Vec<&str> = model["efforts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        all.push(offer(alias, &format!("Claude {name}"), &levels, false));
    }
    all
}

fn reply(id: Value, result: Value) -> Out {
    Out::Engine(json!({"id": id, "result": result}))
}

fn control(name: &str, request: Value) -> Value {
    json!({"type": "control_request", "request_id": name, "request": request})
}

fn tool_reply(request: &str, call: Value, result: Value) -> Out {
    Out::Cli(json!({"type": "control_response", "response": {"subtype": "success", "request_id": request,
        "response": {"mcp_response": {"jsonrpc": "2.0", "id": call, "result": result}}}}))
}

/// The words and pictures of one direction, as Claude takes them.
fn blocks(input: &Value) -> Vec<Value> {
    input
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item["type"].as_str()? {
            "text" => item["text"].as_str().filter(|s| !s.is_empty()).map(|text| json!({"type": "text", "text": text})),
            "image" => picture(item["url"].as_str()?).map(|(kind, data)| {
                json!({"type": "image", "source": {"type": "base64", "media_type": kind, "data": data}})
            }),
            _ => None,
        })
        .collect()
}

/// The plan's windows, in the shape the ChatGPT engine reports its own.
fn metered(windows: &Value) -> Vec<Out> {
    let window = |name: &str, mins: u64| {
        let used = windows[name]["utilization"].as_f64()?;
        Some(json!({"usedPercent": used * 100.0, "resetsAt": windows[name]["resetsAt"], "windowDurationMins": mins}))
    };
    let (short, long) = (window("five_hour", 300), window("seven_day", 10_080));
    if short.is_none() && long.is_none() {
        return vec![];
    }
    vec![Out::Engine(json!({"method": "account/rateLimits/updated",
        "params": {"rateLimits": {"primary": short, "secondary": long}}}))]
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
