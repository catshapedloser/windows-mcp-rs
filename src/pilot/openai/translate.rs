//! OpenAI's API behind the protocol the engine already speaks to the Codex app
//! server, so one turn loop drives both. This file is only the translation:
//! no sockets and no clocks, each message in gives the messages out.

use crate::pilot::wire::bare;
use std::collections::HashMap;
use serde_json::{json, Value};

/// Where one message goes.
#[derive(Debug, PartialEq)]
pub enum Out {
    Engine(Value),
    /// Send on the socket, opening it first if need be.
    Api(Value),
    /// Open the socket, then give the engine this answer.
    Open(Value),
    /// Drop the socket, and with it what OpenAI was holding.
    Hang,
}

/// A turn waits either on the model or on Pilot's tools.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Writing,
    Acting,
}

struct Turn {
    id: String,
    phase: Phase,
    /// The shape the reply has to take, when the engine asked for one.
    schema: Option<Value>,
    /// Tool calls Pilot has not answered: the engine's number and OpenAI's.
    waiting: Vec<(u64, String)>,
    /// Results that came in while the reply was still being written.
    results: Vec<Value>,
    /// Words added during the turn, for the next request.
    added: Vec<Value>,
    /// How long the history was when this request was sent.
    mark: usize,
    /// The reply being written has asked for a tool, so it must not be re-asked.
    acted: bool,
    retried: bool,
}

const THREAD: &str = "openai";
const FALLBACK: &str = "gpt-6.2-sol";
/// Past this many tokens OpenAI folds the older part of the conversation.
const COMPACT: u64 = 120_000;

pub struct Translator {
    model: String,
    effort: &'static str,
    /// Pilot's rules, the first item of the conversation. OpenAI bills the
    /// `instructions` field in full on every request, but caches a message.
    rules: Option<Value>,
    /// The reply being written folded the older part of the conversation.
    folded: bool,
    tools: Vec<Value>,
    /// Every item so far, to rebuild the conversation if the socket drops.
    history: Vec<Value>,
    /// The last reply OpenAI is holding, and how much of the history it covers.
    held: Option<(String, usize)>,
    turn: Option<Turn>,
    serial: u64,
    /// Input, cached input and output tokens so far, and requests.
    spent: (u64, u64, u64, u32),
    /// Models this key can use that Pilot has not heard of (see `offers_with`).
    found: Vec<String>,
}

impl Default for Translator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator {
    pub fn new() -> Self {
        Self {
            model: FALLBACK.into(),
            effort: "low",
            rules: None,
            folded: false,
            tools: Vec::new(),
            history: Vec::new(),
            held: None,
            turn: None,
            serial: 0,
            spent: (0, 0, 0, 0),
            found: Vec::new(),
        }
    }

    /// The models the account listed, kept for the menu.
    pub fn found(&mut self, ids: Vec<String>) {
        self.found = ids;
    }

    pub fn engine(&mut self, msg: Value) -> Vec<Out> {
        let id = msg["id"].clone();
        let p = &msg["params"];
        match msg["method"].as_str() {
            None => self.answered(&msg),
            Some("initialize") => vec![reply(id, json!({}))],
            Some("model/list") => vec![reply(id, json!({"data": offers_with(&self.found), "nextCursor": null}))],
            Some("thread/start") => self.launch(id, p),
            Some("turn/start") => self.ask(id, p),
            Some("turn/steer") => self.add(id, p),
            Some("turn/interrupt") => self.stop(id, p),
            Some(_) if !id.is_null() => {
                vec![Out::Engine(json!({"id": id, "error": {"code": -32601, "message": "Unavailable"}}))]
            }
            Some(_) => vec![],
        }
    }

    fn launch(&mut self, id: Value, p: &Value) -> Vec<Out> {
        self.tools = p["dynamicTools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| json!({"type": "function", "name": t["name"], "description": t["description"],
                "parameters": t["inputSchema"], "strict": false}))
            .collect();
        let rules = ["baseInstructions", "developerInstructions"]
            .iter()
            .filter_map(|key| p[*key].as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.rules = (!rules.is_empty())
            .then(|| json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": rules}]}));
        self.history = self.rules.iter().cloned().collect();
        self.held = None;
        self.turn = None;
        vec![Out::Open(json!({"id": id, "result": {"thread": {"id": THREAD}, "modelProvider": "openai"}}))]
    }

    fn ask(&mut self, id: Value, p: &Value) -> Vec<Out> {
        if let Some(model) = p["model"].as_str().filter(|m| !m.is_empty()) {
            self.model = model.into();
        }
        if let Some(asked) = p["effort"].as_str() {
            self.effort = effort(asked);
        }
        let mut out = Vec::new();
        if self.turn.is_some() {
            out.push(self.abandon());
        }
        self.history.push(user(&p["input"]));
        self.serial += 1;
        let turn = format!("openai-turn-{}", self.serial);
        self.turn = Some(Turn {
            id: turn.clone(),
            phase: Phase::Writing,
            schema: Some(p["outputSchema"].clone()).filter(Value::is_object),
            waiting: Vec::new(),
            results: Vec::new(),
            added: Vec::new(),
            mark: 0,
            acted: false,
            retried: false,
        });
        out.push(reply(id, json!({"turn": {"id": turn}})));
        out.extend(self.send());
        out
    }

    /// Asks for the next reply, sending only what OpenAI is not already holding.
    fn send(&mut self) -> Option<Out> {
        let turn = self.turn.as_mut()?;
        turn.phase = Phase::Writing;
        turn.acted = false;
        turn.mark = self.history.len();
        let input = match &self.held {
            Some((_, covered)) => self.history[*covered..].to_vec(),
            None => replay(&self.history),
        };
        let mut body = json!({
            "type": "response.create", "model": self.model,
            "tools": self.tools, "input": input, "store": false, "parallel_tool_calls": false,
            "prompt_cache_key": "pilot", "reasoning": {"effort": self.effort},
            "include": ["reasoning.encrypted_content"],
            "context_management": [{"type": "compaction", "compact_threshold": COMPACT}],
        });
        if let Some((id, _)) = &self.held {
            body["previous_response_id"] = json!(id);
        }
        if let Some(schema) = &turn.schema {
            body["text"] = json!({"format": {"type": "json_schema", "name": "reply", "strict": false, "schema": schema}});
        }
        Some(Out::Api(body))
    }

    fn add(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let wanted = p["expectedTurnId"].as_str().unwrap_or_default();
        match &mut self.turn {
            Some(turn) if turn.id == wanted => {
                turn.added.push(user(&p["input"]));
                vec![reply(id, json!({"turnId": wanted}))]
            }
            _ => vec![Out::Engine(json!({"id": id, "error": {"code": -32000, "message": "That turn is over"}}))],
        }
    }

    fn stop(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let mut out = vec![reply(id, json!({}))];
        let wanted = p["turnId"].as_str().unwrap_or_default();
        if self.turn.as_ref().is_some_and(|turn| turn.id == wanted) {
            out.push(self.finish("interrupted"));
            out.push(self.abandon());
        }
        out
    }

    /// Ends the turn, leaving a conversation OpenAI will still accept: every
    /// tool call it holds has to have a result.
    fn abandon(&mut self) -> Out {
        if let Some(turn) = self.turn.take() {
            if turn.phase == Phase::Writing && !turn.acted {
                self.history.truncate(turn.mark);
            } else {
                self.history.extend(turn.results);
                for (_, call) in turn.waiting {
                    self.history.push(result(&call, json!("Stopped before this ran.")));
                }
            }
        }
        self.held = None;
        Out::Hang
    }

    /// The engine's answer to a tool call.
    fn answered(&mut self, msg: &Value) -> Vec<Out> {
        let Some(turn) = &mut self.turn else { return vec![] };
        let Some(number) = msg["id"].as_u64() else { return vec![] };
        let Some(at) = turn.waiting.iter().position(|(n, _)| *n == number) else { return vec![] };
        let (_, call) = turn.waiting.remove(at);
        let output = if msg["error"].is_null() {
            output(&msg["result"]["contentItems"])
        } else {
            json!("Pilot did not run that.")
        };
        let item = result(&call, output);
        match turn.phase {
            Phase::Writing => turn.results.push(item),
            Phase::Acting => {
                self.history.push(item);
                if turn.waiting.is_empty() {
                    self.history.append(&mut turn.added);
                    return self.send().into_iter().collect();
                }
            }
        }
        vec![]
    }

    /// An event from OpenAI, or `closed` when the socket went away.
    pub fn server(&mut self, msg: Value) -> Vec<Out> {
        match msg["type"].as_str() {
            Some("closed") => {
                self.held = None;
                match &self.turn {
                    Some(turn) if turn.phase == Phase::Writing => {
                        self.failed(&json!({"code": "closed", "message": "The connection to OpenAI dropped"}))
                    }
                    _ => vec![],
                }
            }
            _ if self.turn.is_none() => vec![],
            Some("response.output_text.delta") => {
                vec![self.note("item/agentMessage/delta", json!({"itemId": msg["item_id"], "delta": msg["delta"]}))]
            }
            // Nothing to show, but the engine should know it is alive.
            Some(kind) if kind.starts_with("response.reasoning") => {
                vec![self.note("item/reasoning/textDelta", json!({}))]
            }
            Some("response.output_item.done") => self.item(&msg["item"]),
            Some("response.completed") => self.completed(&msg["response"]),
            Some("response.incomplete") => {
                let why = msg["response"]["incomplete_details"]["reason"].as_str().unwrap_or("unfinished");
                self.failed(&json!({"code": "incomplete", "message": why}))
            }
            Some("response.failed") => self.failed(&msg["response"]["error"]),
            Some("error") => self.failed(if msg["error"].is_object() { &msg["error"] } else { &msg }),
            _ => vec![],
        }
    }

    fn item(&mut self, item: &Value) -> Vec<Out> {
        let Some(turn) = &mut self.turn else { return vec![] };
        // The folded summary replaces everything before it, the rules included,
        // so they follow it and the next request sends both again.
        if item["type"] == "compaction" {
            self.history = std::iter::once(item.clone()).chain(self.rules.clone()).collect();
            self.folded = true;
            turn.mark = self.history.len();
            return vec![];
        }
        self.history.push(item.clone());
        match item["type"].as_str() {
            Some("function_call") => {
                let call = item["call_id"].as_str().unwrap_or_default().to_owned();
                let arguments: Value = item["arguments"]
                    .as_str()
                    .and_then(|a| serde_json::from_str(a).ok())
                    .unwrap_or_else(|| json!({}));
                self.serial += 1;
                turn.waiting.push((self.serial, call.clone()));
                turn.acted = true;
                vec![Out::Engine(json!({"id": self.serial, "method": "item/tool/call", "params": {
                    "threadId": THREAD, "turnId": turn.id, "callId": call,
                    "tool": item["name"], "arguments": arguments}}))]
            }
            Some("message") => {
                let said: String = item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str())
                    .collect();
                if said.is_empty() {
                    return vec![];
                }
                let text = if turn.schema.is_some() { bare(&said) } else { said };
                vec![self.note("item/completed", json!({"item": {"type": "agentMessage", "id": item["id"], "text": text}}))]
            }
            _ => vec![],
        }
    }

    fn completed(&mut self, response: &Value) -> Vec<Out> {
        let usage = &response["usage"];
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        self.spent.0 += n(&usage["input_tokens"]);
        self.spent.1 += n(&usage["input_tokens_details"]["cached_tokens"]);
        self.spent.2 += n(&usage["output_tokens"]);
        self.spent.3 += 1;
        let (input, cached, output, requests) = self.spent;
        let mut out = vec![self.note("thread/tokenUsage/updated", json!({"tokenUsage": {"total": {
            "inputTokens": input, "cachedInputTokens": cached, "outputTokens": output, "modelRequests": requests}}}))];
        let folded = std::mem::take(&mut self.folded);
        self.held = response["id"].as_str().filter(|_| !folded).map(|id| (id.to_owned(), self.history.len()));
        let Some(turn) = &mut self.turn else { return out };
        turn.retried = false;
        turn.phase = Phase::Acting;
        let answered = !turn.results.is_empty();
        self.history.append(&mut turn.results);
        if turn.waiting.is_empty() {
            if answered || !turn.added.is_empty() {
                self.history.append(&mut turn.added);
                out.extend(self.send());
            } else {
                out.push(self.finish("completed"));
                self.turn = None;
            }
        }
        out
    }

    /// A reply failed. Ask again once where that is safe, else end the turn.
    fn failed(&mut self, error: &Value) -> Vec<Out> {
        self.held = None;
        self.folded = false;
        let Some(turn) = &mut self.turn else { return vec![] };
        let code = error["code"].as_str().or_else(|| error["type"].as_str()).unwrap_or("error");
        let message = error["message"].as_str().unwrap_or("OpenAI returned an error");
        if !turn.acted && !turn.retried {
            let lost = matches!(code, "previous_response_not_found" | "websocket_connection_limit_reached" | "closed");
            let unknown = code == "model_not_found" && self.model != FALLBACK;
            if unknown {
                self.model = FALLBACK.into();
            }
            if lost || unknown {
                turn.retried = true;
                self.history.truncate(turn.mark);
                let mut out = vec![Out::Hang];
                out.extend(self.send());
                return out;
            }
        }
        let why = format!("{code}: {message}");
        vec![
            self.note("item/completed", json!({"item": {"type": "agentMessage", "id": "api-error", "text": why}})),
            self.finish("failed"),
            self.abandon(),
        ]
    }

    fn turn_id(&self) -> &str {
        self.turn.as_ref().map_or("", |turn| turn.id.as_str())
    }

    fn note(&self, method: &str, mut params: Value) -> Out {
        params["threadId"] = json!(THREAD);
        params["turnId"] = json!(self.turn_id());
        Out::Engine(json!({"method": method, "params": params}))
    }

    fn finish(&self, status: &str) -> Out {
        Out::Engine(json!({"method": "turn/completed", "params": {
            "threadId": THREAD, "turn": {"id": self.turn_id(), "status": status}}}))
    }
}

/// What the model menu offers, in the app server's own shape.
pub fn offers() -> Vec<Value> {
    let efforts: Vec<Value> = ["low", "medium", "high", "xhigh", "max"].iter().map(|e| json!({"reasoningEffort": e})).collect();
    [
        ("gpt-6.3-astra", "GPT-6.3 Astra"),
        ("gpt-6.2-sol", "GPT-6.2 Sol"),
        ("gpt-6.1-terra", "GPT-6.1 Terra"),
        ("gpt-6-luna", "GPT-6 Luna"),
    ]
    .iter()
    .map(|(id, label)| {
        json!({"model": id, "displayName": label, "isDefault": *id == FALLBACK,
            "supportedReasoningEfforts": efforts, "defaultReasoningEffort": "low",
            "inputModalities": ["text", "image"]})
    })
    .collect()
}

/// "gpt-6.4-vega" is a model family name: gpt, a version, one plain word. Dated copies, audio,
/// image, search and the like are other things and never a place to send a job.
pub fn family(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix("gpt-")?;
    let (version, word) = rest.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let numbered = match version.split_once('.') {
        Some((a, b)) => digits(a) && digits(b),
        None => digits(version),
    };
    let other = ["audio", "realtime", "image", "transcribe", "tts", "search", "embedding", "moderation", "instruct", "preview", "pro", "codex"];
    if !numbered || word.is_empty() || !word.chars().all(|c| c.is_ascii_lowercase()) || other.contains(&word) {
        return None;
    }
    let mut name = word.to_owned();
    name[..1].make_ascii_uppercase();
    Some((version.to_owned(), name))
}

/// "6.2" as something that compares: (6, 2).
fn release(version: &str) -> (u32, u32) {
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    (major.parse().unwrap_or(0), minor.parse().unwrap_or(0))
}

/// The built-in menu plus a model the account lists only when it is a newer release of a name
/// already known, or the newest of a new name, and never from an older generation than the oldest
/// one offered (such a model's effort levels are unknown). Their
/// effort levels are not known, so only the three every model has are offered.
pub fn offers_with(found: &[String]) -> Vec<Value> {
    let mut all = offers();
    let mut newest: HashMap<String, (u32, u32)> = HashMap::new();
    let note = |name: String, version: (u32, u32), newest: &mut HashMap<String, (u32, u32)>| {
        let best = newest.entry(name).or_default();
        *best = (*best).max(version);
    };
    for m in &all {
        if let Some((version, name)) = m["model"].as_str().and_then(family) {
            note(name, release(&version), &mut newest);
        }
    }
    // Nothing from a generation older than the oldest one already offered.
    let floor = newest.values().map(|v| v.0).min().unwrap_or(0);
    let mut listed: Vec<(String, String, String)> = found
        .iter()
        .filter_map(|id| family(id).map(|(version, name)| (id.clone(), version, name)))
        .collect();
    listed.sort_by_key(|(_, version, _)| std::cmp::Reverse(release(version)));
    for (id, version, name) in listed {
        if newest.get(&name).is_some_and(|best| release(&version) <= *best) || release(&version).0 < floor {
            continue;
        }
        note(name.clone(), release(&version), &mut newest);
        let efforts: Vec<Value> = ["low", "medium", "high"].iter().map(|e| json!({"reasoningEffort": e})).collect();
        all.push(json!({"model": id, "displayName": format!("GPT-{version} {name}"), "isDefault": false,
            "supportedReasoningEfforts": efforts, "defaultReasoningEffort": "low",
            "inputModalities": ["text", "image"]}));
    }
    all
}

/// The API has no `none` or `ultra` on these models.
fn effort(asked: &str) -> &'static str {
    match asked {
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" | "ultra" => "max",
        _ => "low",
    }
}

fn reply(id: Value, result: Value) -> Out {
    Out::Engine(json!({"id": id, "result": result}))
}

fn result(call: &str, output: Value) -> Value {
    json!({"type": "function_call_output", "call_id": call, "output": output})
}

/// The engine's tool answer as OpenAI takes it.
fn output(items: &Value) -> Value {
    let parts = parts(items, "inputText", "inputImage", "imageUrl");
    if parts.is_empty() {
        json!("Done.")
    } else {
        json!(parts)
    }
}

/// The words and pictures of one direction.
fn user(input: &Value) -> Value {
    let mut content = parts(input, "text", "image", "url");
    if content.is_empty() {
        content.push(json!({"type": "input_text", "text": "Continue."}));
    }
    json!({"type": "message", "role": "user", "content": content})
}

fn parts(items: &Value, text: &str, image: &str, link: &str) -> Vec<Value> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item["type"].as_str()? {
            kind if kind == text => item["text"].as_str().filter(|s| !s.is_empty()).map(|t| json!({"type": "input_text", "text": t})),
            kind if kind == image => item[link].as_str().map(|url| json!({"type": "input_image", "image_url": url})),
            _ => None,
        })
        .collect()
}

/// The whole conversation for a fresh socket, keeping only the last two pictures.
fn replay(history: &[Value]) -> Vec<Value> {
    let mut items = history.to_vec();
    let mut pictures = 0;
    for item in items.iter_mut().rev() {
        for key in ["content", "output"] {
            let Some(parts) = item.get_mut(key).and_then(Value::as_array_mut) else { continue };
            for part in parts.iter_mut().rev() {
                if part["type"] == "input_image" {
                    pictures += 1;
                    if pictures > 2 {
                        *part = json!({"type": "input_text", "text": "[an earlier picture]"});
                    }
                }
            }
        }
    }
    items
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
