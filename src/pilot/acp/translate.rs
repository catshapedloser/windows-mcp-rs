//! Any agent that speaks the Agent Client Protocol, behind the protocol the
//! engine already speaks. This file is only the translation: no processes and
//! no clocks, each message in gives the messages out.

use crate::pilot::wire::{bare, picture, refusal, shown};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

/// Where one message goes.
#[derive(Debug, PartialEq)]
pub enum Out {
    Engine(Value),
    Agent(Value),
    /// An answer on one of the agent's tool server connections.
    Tools(u64, Value),
    /// Start the agent.
    Launch,
}

/// What we asked the agent and are waiting to hear back about.
#[derive(Clone, Copy)]
enum Asked {
    Hello,
    Session,
    Prompt,
}

enum Session {
    Unopened,
    /// The engine's thread/start, answered once the agent has a session.
    Opening { thread: Value, system: String },
    Open(String),
}

struct Open {
    id: String,
    /// The reply has to be bare JSON.
    exact: bool,
    /// Words added during the turn that the agent has not seen yet.
    waiting: Vec<Value>,
}

/// A tool call the agent is waiting on.
struct Call {
    conn: u64,
    id: Value,
    /// Our number for it with the engine.
    n: u64,
    name: Value,
    arguments: Value,
}

enum Turn {
    Idle,
    Working(Open),
    /// Told to stop, waiting for the agent to confirm.
    Stopping(Open),
}

const THREAD: &str = "acp";
const FIRST_MODEL: &str = "gemini-4-carbon";
const FIRST_EFFORT: &str = "low";
/// The agent is shown tool names only and reads a file for each schema, one
/// round trip per tool. Giving them up front saves those.
const GUIDE: &str = "Pilot's tools are on the MCP server \"pilot\". Call them with call_mcp_tool. Every schema is below, so never read a schema file first.";
const ADDED: &str = "The user added this while you were working. Take it into account now:";

pub struct Translator {
    /// Where the agent works and how it reaches Pilot's tools.
    cwd: String,
    tool_server: Value,
    session: Session,
    turn: Turn,
    /// The model and effort wanted, and the one the agent was last told.
    model: String,
    effort: String,
    told: String,
    tools: Vec<Value>,
    asked: HashMap<u64, Asked>,
    /// Oldest first, and only the front one is with the engine: it runs one at
    /// a time, and a later step usually depends on the one before.
    calls: VecDeque<Call>,
    serial: u64,
    /// The reply being written: its id and text so far.
    message: Option<(String, String)>,
    /// Input, cached input and output tokens so far, and round trips to the model.
    spent: (u64, u64, u64, u32),
}

impl Translator {
    pub fn new(cwd: String, tool_server: Value) -> Self {
        Self {
            cwd,
            tool_server,
            session: Session::Unopened,
            turn: Turn::Idle,
            model: FIRST_MODEL.into(),
            effort: FIRST_EFFORT.into(),
            told: String::new(),
            tools: Vec::new(),
            asked: HashMap::new(),
            calls: VecDeque::new(),
            serial: 0,
            message: None,
            spent: (0, 0, 0, 0),
        }
    }

    fn next(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    fn request(&mut self, method: &str, params: Value, asked: Option<Asked>) -> Out {
        let id = self.next();
        if let Some(asked) = asked {
            self.asked.insert(id, asked);
        }
        Out::Agent(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
    }

    pub fn engine(&mut self, msg: Value) -> Vec<Out> {
        let id = msg["id"].clone();
        let p = &msg["params"];
        match msg["method"].as_str() {
            None => self.answered(msg),
            Some("initialize") => vec![reply(id, json!({}))],
            Some("model/list") => vec![reply(id, json!({"data": offers(), "nextCursor": null}))],
            Some("thread/start") => self.launch(id, p),
            Some("turn/start") => self.ask(id, p),
            Some("turn/steer") => self.add(id, p),
            Some("turn/interrupt") => self.stop(id, p),
            Some(_) if !id.is_null() => vec![failure(id, "Unavailable")],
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
        let mut system = ["baseInstructions", "developerInstructions"]
            .iter()
            .filter_map(|key| p[*key].as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !self.tools.is_empty() {
            system.push_str(&format!("\n\n{GUIDE}"));
            for tool in &self.tools {
                system.push_str(&format!("\n{tool}"));
            }
        }
        self.session = Session::Opening { thread: id, system };
        let hello = self.request(
            "initialize",
            json!({"protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}},
                "clientInfo": {"name": "pilot", "version": env!("CARGO_PKG_VERSION")}}),
            Some(Asked::Hello),
        );
        vec![Out::Launch, hello]
    }

    /// The model id the agent knows carries the effort in its name.
    fn wanted(&self) -> String {
        format!("{}-{}", self.model, self.effort)
    }

    fn set_model(&mut self) -> Option<Out> {
        let Session::Open(session) = &self.session else { return None };
        let (session, wanted) = (session.clone(), self.wanted());
        if wanted == self.told {
            return None;
        }
        self.told = wanted.clone();
        Some(self.request("session/set_model", json!({"sessionId": session, "modelId": wanted}), None))
    }

    fn prompt(&mut self, content: Vec<Value>) -> Option<Out> {
        let Session::Open(session) = &self.session else { return None };
        let session = session.clone();
        self.message = None;
        Some(self.request("session/prompt", json!({"sessionId": session, "prompt": content}), Some(Asked::Prompt)))
    }

    fn ask(&mut self, id: Value, p: &Value) -> Vec<Out> {
        if !matches!(self.session, Session::Open(_)) {
            return vec![failure(id, "The agent is not ready")];
        }
        if let Some(model) = p["model"].as_str().filter(|m| m.starts_with("gemini-")) {
            self.model = model.into();
        }
        if let Some(effort) = p["effort"].as_str().filter(|e| !e.is_empty()) {
            self.effort = effort.into();
        }
        let mut content = blocks(&p["input"]);
        let exact = p["outputSchema"].is_object();
        if exact {
            content.push(json!({"type": "text", "text": format!(
                "Reply with only one JSON value matching this JSON Schema, with no other text and no code fence: {}",
                p["outputSchema"]
            )}));
        }
        if content.is_empty() {
            content.push(json!({"type": "text", "text": "Continue."}));
        }
        let turn = format!("acp-turn-{}", self.next());
        self.calls.clear();
        self.turn = Turn::Working(Open { id: turn.clone(), exact, waiting: Vec::new() });
        let mut out = vec![reply(id, json!({"turn": {"id": turn}}))];
        out.extend(self.set_model());
        out.extend(self.prompt(content));
        out
    }

    /// The protocol takes one prompt at a time, so added words ride along with
    /// the next tool result, or follow as a prompt in the same turn.
    fn add(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let wanted = p["expectedTurnId"].as_str().unwrap_or_default();
        match &mut self.turn {
            Turn::Working(open) if open.id == wanted => {
                open.waiting.extend(blocks(&p["input"]));
                vec![reply(id, json!({"turnId": wanted}))]
            }
            _ => vec![failure(id, "That turn is over")],
        }
    }

    fn stop(&mut self, id: Value, p: &Value) -> Vec<Out> {
        let wanted = p["turnId"].as_str().unwrap_or_default();
        let mut out = vec![reply(id, json!({}))];
        self.turn = match std::mem::replace(&mut self.turn, Turn::Idle) {
            Turn::Working(open) if open.id == wanted => {
                if let Session::Open(session) = &self.session {
                    out.push(Out::Agent(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}})));
                }
                // Tool calls still waiting are answered now; late results are dropped.
                out.extend(self.refuse_waiting("Stopped. Do nothing more."));
                Turn::Stopping(open)
            }
            other => other,
        };
        out
    }

    /// Hands the oldest waiting call to the engine.
    fn run_next(&self) -> Option<Out> {
        let (Turn::Working(open), Some(call)) = (&self.turn, self.calls.front()) else { return None };
        Some(Out::Engine(json!({"id": call.n, "method": "item/tool/call", "params": {
            "threadId": THREAD, "turnId": open.id, "callId": format!("acp-call-{}", call.n),
            "tool": call.name, "arguments": call.arguments}})))
    }

    fn refuse_waiting(&mut self, why: &str) -> Vec<Out> {
        std::mem::take(&mut self.calls).into_iter().map(|c| answer(c.conn, c.id, refusal(why))).collect()
    }

    /// The engine's answer to a tool call.
    fn answered(&mut self, msg: Value) -> Vec<Out> {
        if msg["id"].as_u64() != self.calls.front().map(|c| c.n) {
            return vec![];
        }
        let Some(done) = self.calls.pop_front() else { return vec![] };
        let worked = msg["error"].is_null() && msg["result"]["success"] == true;
        let result = if msg["error"].is_null() {
            let mut content = shown(&msg["result"]["contentItems"]);
            if let Turn::Working(open) = &mut self.turn {
                if !open.waiting.is_empty() {
                    content.push(json!({"type": "text", "text": ADDED}));
                    content.append(&mut open.waiting);
                }
            }
            json!({"content": content, "isError": !worked})
        } else {
            refusal("Pilot did not run that.")
        };
        let mut out = vec![answer(done.conn, done.id, result)];
        if worked {
            out.extend(self.run_next());
        } else {
            out.extend(self.refuse_waiting("Not run, because the step before it failed. Look at the screen, then go on."));
        }
        out
    }

    /// One message from the agent's tool server connection.
    pub fn tool_server(&mut self, conn: u64, msg: Value) -> Vec<Out> {
        // Notifications want no answer.
        let Some(call) = msg.get("id").filter(|id| !id.is_null()).cloned() else {
            return vec![];
        };
        match msg["method"].as_str() {
            Some("initialize") => vec![answer(
                conn,
                call,
                json!({"protocolVersion": msg["params"]["protocolVersion"], "capabilities": {"tools": {}},
                    "serverInfo": {"name": "pilot", "version": env!("CARGO_PKG_VERSION")}}),
            )],
            Some("tools/list") => vec![answer(conn, call, json!({"tools": self.tools}))],
            Some("tools/call") => {
                if !matches!(self.turn, Turn::Working(_)) {
                    return vec![answer(conn, call, refusal("That turn is over. Nothing was done."))];
                }
                let n = self.next();
                let (name, arguments) = (msg["params"]["name"].clone(), msg["params"]["arguments"].clone());
                self.calls.push_back(Call { conn, id: call, n, name, arguments });
                if self.calls.len() == 1 {
                    self.run_next().into_iter().collect()
                } else {
                    vec![]
                }
            }
            _ => vec![answer(conn, call, json!({}))],
        }
    }

    pub fn agent(&mut self, msg: Value) -> Vec<Out> {
        let id = msg["id"].clone();
        match msg["method"].as_str() {
            Some("session/update") => self.update(&msg["params"]["update"]),
            Some("session/request_permission") => vec![permit(id, &msg["params"])],
            // Nothing else was offered to the agent.
            Some(_) if !id.is_null() => vec![Out::Agent(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Unavailable"}}),
            )],
            Some(_) => vec![],
            None => match id.as_u64().and_then(|n| self.asked.remove(&n)) {
                Some(Asked::Hello) => self.greeted(&msg),
                Some(Asked::Session) => self.opened(&msg),
                Some(Asked::Prompt) => self.finished(&msg),
                None => vec![],
            },
        }
    }

    fn refused(&mut self, why: &str) -> Vec<Out> {
        match std::mem::replace(&mut self.session, Session::Unopened) {
            Session::Opening { thread, .. } => vec![failure(thread, why)],
            other => {
                self.session = other;
                vec![]
            }
        }
    }

    fn greeted(&mut self, msg: &Value) -> Vec<Out> {
        if !msg["error"].is_null() {
            return self.refused("The agent would not start");
        }
        let Session::Opening { system, .. } = &self.session else { return vec![] };
        let params = json!({"cwd": self.cwd, "mcpServers": [self.tool_server],
            "_meta": {"antigravity": {"systemPrompt": {"append": system}}}});
        vec![self.request("session/new", params, Some(Asked::Session))]
    }

    fn opened(&mut self, msg: &Value) -> Vec<Out> {
        let Some(session) = msg["result"]["sessionId"].as_str() else {
            return self.refused(msg["error"]["message"].as_str().unwrap_or("The agent gave no session"));
        };
        let Session::Opening { thread, .. } = std::mem::replace(&mut self.session, Session::Open(session.into())) else {
            return vec![];
        };
        self.told = msg["result"]["models"]["currentModelId"].as_str().unwrap_or_default().into();
        let mut out: Vec<Out> = self.set_model().into_iter().collect();
        out.push(reply(thread, json!({"thread": {"id": THREAD}, "modelProvider": "google"})));
        out
    }

    fn note(&self, method: &str, turn: &str, mut params: Value) -> Out {
        params["threadId"] = json!(THREAD);
        params["turnId"] = json!(turn);
        Out::Engine(json!({"method": method, "params": params}))
    }

    /// Closes the reply being written, if there is one.
    fn said(&mut self) -> Option<Out> {
        let Turn::Working(open) = &self.turn else { return None };
        let (turn, exact) = (open.id.clone(), open.exact);
        let (id, text) = self.message.take()?;
        let text = if exact { bare(&text) } else { text };
        Some(self.note("item/completed", &turn, json!({"item": {"type": "agentMessage", "id": id, "text": text}})))
    }

    fn update(&mut self, u: &Value) -> Vec<Out> {
        // Each request to the model reports its usage once.
        if u["sessionUpdate"] == "usage_update" && u["_meta"]["antigravity"]["turnUsage"].is_object() {
            self.spent.3 += 1;
        }
        let Turn::Working(open) = &self.turn else { return vec![] };
        let turn = open.id.clone();
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let delta = u["content"]["text"].as_str().unwrap_or_default().to_owned();
                let id = u["messageId"].as_str().unwrap_or("acp-reply").to_owned();
                let mut out = Vec::new();
                if self.message.as_ref().is_some_and(|(current, _)| *current != id) {
                    out.extend(self.said());
                }
                self.message.get_or_insert_with(|| (id.clone(), String::new())).1.push_str(&delta);
                out.push(self.note("item/agentMessage/delta", &turn, json!({"itemId": id, "delta": delta})));
                out
            }
            // Nothing to show, but the engine should know it is alive.
            Some("agent_thought_chunk") => vec![self.note("item/reasoning/textDelta", &turn, json!({}))],
            Some("tool_call") => self.said().into_iter().collect(),
            _ => vec![],
        }
    }

    /// The answer to a prompt, which ends it.
    fn finished(&mut self, msg: &Value) -> Vec<Out> {
        // The agent leaves cached tokens out of the input. The app server
        // reports a running total with them in, so match that.
        let n = |key: &str| msg["result"]["usage"][key].as_u64().unwrap_or(0);
        self.spent.0 += n("inputTokens") + n("cachedReadTokens") + n("cachedWriteTokens");
        self.spent.1 += n("cachedReadTokens");
        self.spent.2 += n("outputTokens");
        let stop = msg["result"]["stopReason"].as_str().unwrap_or_default();
        let mut out: Vec<Out> = self.said().into_iter().collect();
        let (open, status) = match std::mem::replace(&mut self.turn, Turn::Idle) {
            // Words added after the last tool call get their own prompt.
            Turn::Working(mut open) if stop == "end_turn" && !open.waiting.is_empty() => {
                let content = std::mem::take(&mut open.waiting);
                self.turn = Turn::Working(open);
                out.extend(self.prompt(content));
                return out;
            }
            Turn::Working(open) => {
                let status = match stop {
                    "end_turn" => "completed",
                    "cancelled" => "interrupted",
                    _ => "failed",
                };
                (open, status)
            }
            Turn::Stopping(open) => (open, "interrupted"),
            Turn::Idle => return out,
        };
        self.calls.clear();
        self.message = None;
        let (input, cached, output, requests) = self.spent;
        out.push(self.note("thread/tokenUsage/updated", &open.id, json!({"tokenUsage": {"total": {
            "inputTokens": input, "cachedInputTokens": cached, "outputTokens": output, "modelRequests": requests}}})));
        // Usage limits and sign-in problems arrive as errors.
        if let Some(why) = msg["error"]["message"].as_str() {
            out.push(self.note("item/completed", &open.id, json!({"item": {"type": "agentMessage", "id": "acp-error", "text": why}})));
        }
        out.push(Out::Engine(json!({"method": "turn/completed", "params": {
            "threadId": THREAD, "turn": {"id": open.id, "status": status}}})));
        out
    }
}

/// Pilot's tools run, and so does anything that only looks. The agent's own
/// shell and editors do not: the job is done with Pilot's tools, in view.
fn permit(id: Value, params: &Value) -> Out {
    let call = &params["toolCall"];
    let ours = ["args", "rawInput"].iter().any(|key| call[*key]["ServerName"] == "pilot");
    let looks = matches!(call["kind"].as_str(), Some("read" | "search" | "think" | "fetch"));
    let wanted = if ours || looks { "allow" } else { "reject" };
    let outcome = params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["kind"].as_str().is_some_and(|k| k.starts_with(wanted)))
        .map_or_else(|| json!({"outcome": "cancelled"}), |o| json!({"outcome": "selected", "optionId": o["optionId"]}));
    Out::Agent(json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}))
}

/// What the model menu offers, in the app server's own shape.
pub fn offers() -> Vec<Value> {
    let efforts = |names: &[&str]| names.iter().map(|n| json!({"reasoningEffort": n})).collect::<Vec<_>>();
    [
        ("carbon", "Gemini Carbon", &["low", "medium", "high"][..], true),
        ("hydrogen", "Gemini Hydrogen", &["low", "medium", "high", "xhigh"][..], false),
        ("neon", "Gemini Neon", &["low", "medium", "high", "xhigh"][..], false),
    ]
    .iter()
    .map(|(name, label, levels, first)| {
        json!({"model": format!("gemini-4-{name}"), "displayName": label, "isDefault": first,
            "supportedReasoningEfforts": efforts(levels),
            "defaultReasoningEffort": levels.first(), "inputModalities": ["text", "image"]})
    })
    .collect()
}

fn reply(id: Value, result: Value) -> Out {
    Out::Engine(json!({"id": id, "result": result}))
}

fn failure(id: Value, why: &str) -> Out {
    Out::Engine(json!({"id": id, "error": {"code": -32000, "message": why}}))
}

fn answer(conn: u64, call: Value, result: Value) -> Out {
    Out::Tools(conn, json!({"jsonrpc": "2.0", "id": call, "result": result}))
}

/// The words and pictures of one direction, as the protocol takes them.
fn blocks(input: &Value) -> Vec<Value> {
    input
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item["type"].as_str()? {
            "text" => item["text"].as_str().filter(|s| !s.is_empty()).map(|text| json!({"type": "text", "text": text})),
            "image" => picture(item["url"].as_str()?)
                .map(|(kind, data)| json!({"type": "image", "mimeType": kind, "data": data})),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
