//! Personal, local model guide. Only outcomes and timings are retained.
//! Selection runs between turns. A new preference never moves a running turn.
#[path = "picker_tables.rs"]
mod tables;
pub fn comparisons(models: &[Value]) -> Vec<Value> {
    tables::comparison(models)
}
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BillingMode {
    #[default]
    Auto,
    Plan,
    Api,
}

impl BillingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Plan => "plan",
            Self::Api => "api",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "automatic" => Some(Self::Auto),
            "plan" | "subscription" | "sub" | "oauth" => Some(Self::Plan),
            "api" | "api_key" | "apikey" | "key" | "credit" | "credits" => Some(Self::Api),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preference {
    pub model: String,
    pub effort: String,
    pub priority: Priority,
    pub billing: BillingMode,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
}

impl Preference {
    /// Target provider implied by `model` first, then explicit `provider`.
    pub fn target_brain(&self) -> Option<super::brain::Brain> {
        if let Some(from_model) = super::brain::Brain::of(&self.model) {
            return Some(from_model);
        }
        match self.provider.trim().to_ascii_lowercase().as_str() {
            "chatgpt" | "openai" | "codex" => Some(super::brain::Brain::ChatGpt),
            "claude" | "anthropic" => Some(super::brain::Brain::Claude),
            "gemini" | "google" => Some(super::brain::Brain::Gemini),
            "local" | "holo" | "holo4" | "offline" => Some(super::brain::Brain::Local),
            _ => None,
        }
    }

    /// True when this preference requests cloud routing (including waking off local).
    pub fn wants_cloud(&self) -> bool {
        if self.wants_local_model() {
            return false;
        }
        self.provider.eq_ignore_ascii_case("auto")
            || self
                .target_brain()
                .is_some_and(|b| b != super::brain::Brain::Local)
            || self.billing != BillingMode::Auto
    }

    /// True when this preference explicitly selects the local on-device model.
    pub fn wants_local_model(&self) -> bool {
        self.provider.eq_ignore_ascii_case("local")
            || super::brain::Brain::of(&self.model) == Some(super::brain::Brain::Local)
    }
}
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Balanced,
    #[default]
    Speed,
    Quality,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Show,
    Pick(Preference),
    Rate(bool),
    Client(&'static str),
    Claude(&'static str, &'static str),
}

/// Capability-typed routing lanes (NOCA #3): separates chat/planning,
/// fast UI parser/grounding (e.g., local Holo4 or optional parser side-route),
/// and native live-stream audio/video models with zero vendor lock-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    Chat,
    ParserGrounding,
    LiveStream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub chat: bool,
    pub parser_grounding: bool,
    pub live_stream: bool,
    pub local: bool,
}

/// Infers model capabilities from explicit catalog flags first, falling back to
/// provider-neutral metadata so OpenAI/Codex, Claude, Gemini Live, local Holo4,
/// and future models route cleanly without hardcoded vendor lists.
pub fn capabilities_of(model: &Value) -> ModelCapabilities {
    let caps = &model["capabilities"];
    let id = model["id"].as_str().unwrap_or("").to_ascii_lowercase();
    let tokens: Vec<&str> = id.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    let local = caps["local"].as_bool().unwrap_or_else(|| {
        model["provider"].as_str().is_some_and(|p| p.eq_ignore_ascii_case("local"))
            || tokens.iter().any(|t| matches!(*t, "holo4" | "local" | "gguf" | "mlx"))
    });
    let parser_grounding = caps["parser"].as_bool().unwrap_or_else(|| {
        local || tokens.iter().any(|t| matches!(*t, "holo" | "holo4" | "parser" | "omniparser" | "grounding"))
    });
    let live_stream = caps["live_stream"].as_bool().unwrap_or_else(|| {
        tokens.iter().any(|t| matches!(*t, "live" | "realtime" | "stream"))
    });
    let chat = caps["chat"].as_bool().unwrap_or(true);
    ModelCapabilities {
        chat,
        parser_grounding,
        live_stream,
        local,
    }
}

/// Selects the strongest catalog model matching `kind` without provider bias.
pub fn route_for<'a>(models: &'a [Value], kind: RouteKind) -> Option<&'a Value> {
    let score = |m: &Value| -> (u64, u64) {
        let caps = capabilities_of(m);
        let rank = m["capability_rank"].as_u64().unwrap_or(0);
        match kind {
            RouteKind::Chat => (u64::from(caps.chat), rank),
            RouteKind::ParserGrounding => {
                // Prefer explicit parser/grounding models; among equals, local wins for low latency.
                let fit = if caps.parser_grounding {
                    if caps.local { 3 } else { 2 }
                } else {
                    0
                };
                (fit, rank)
            }
            RouteKind::LiveStream => (u64::from(caps.live_stream), rank),
        }
    };
    models
        .iter()
        .filter(|m| score(m).0 > 0)
        .max_by_key(|m| score(m))
        .or_else(|| (kind == RouteKind::Chat).then(|| models.first()).flatten())
}

/// Credential-isolated route descriptor (NOCA #3): keeps raw API keys/secrets
/// outside the agent runtime by referencing ONLY an env var name (`credential_env`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEndpoint {
    pub kind: RouteKind,
    pub model_id: String,
    pub endpoint: String,
    pub credential_env: Option<String>,
}

impl RouteEndpoint {
    pub fn new(
        kind: RouteKind,
        model_id: impl Into<String>,
        endpoint: impl Into<String>,
        credential_env: Option<String>,
    ) -> Result<Self, &'static str> {
        if let Some(ref env_name) = credential_env {
            let trimmed = env_name.trim();
            let looks_like_secret = trimmed.starts_with("sk-")
                || trimmed.starts_with("AIza")
                || trimmed.starts_with("ghp_")
                || trimmed.to_ascii_lowercase().starts_with("bearer ")
                || trimmed.len() > 64;
            let valid_env = !trimmed.is_empty()
                && trimmed.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if looks_like_secret || !valid_env {
                return Err("credential_env must be an UPPER_SNAKE_CASE env var name, never a raw secret");
            }
        }
        Ok(Self {
            kind,
            model_id: model_id.into(),
            endpoint: endpoint.into(),
            credential_env,
        })
    }

    /// Safe metadata view for agent prompts/logs (never contains secret values).
    pub fn sanitized_for_agent(&self) -> Value {
        json!({
            "kind": format!("{:?}", self.kind),
            "model_id": self.model_id,
            "endpoint": self.endpoint,
            "has_credential_env": self.credential_env.is_some(),
        })
    }
}

/// Builds a provider-neutral, credential-isolated capability routing snapshot
/// across `Chat`, `ParserGrounding`, and `LiveStream` for a live model catalog.
pub fn route_snapshot(models: &[Value]) -> Value {
    let lane = |kind: RouteKind| -> Value {
        let Some(model) = route_for(models, kind) else {
            return Value::Null;
        };
        let id = model["id"].as_str().unwrap_or_default();
        let caps = capabilities_of(model);
        let endpoint = model["endpoint"]
            .as_str()
            .unwrap_or(if caps.local { "local://llama-server" } else { "provider://default" });
        let cred_env = model["credential_env"].as_str().map(str::to_owned);
        match RouteEndpoint::new(kind, id, endpoint, cred_env) {
            Ok(ep) => {
                let mut v = ep.sanitized_for_agent();
                v["local"] = json!(caps.local);
                v
            }
            Err(_) => json!({"kind": format!("{kind:?}"), "model_id": id, "local": caps.local, "has_credential_env": false}),
        }
    };
    json!({
        "chat": lane(RouteKind::Chat),
        "parser_grounding": lane(RouteKind::ParserGrounding),
        "live_stream": lane(RouteKind::LiveStream),
    })
}

fn key(s: &str) -> String {
    let s = s
        .to_lowercase()
        .replace("g p t", "gpt")
        .replace("g.p.t.", "gpt")
        .replace("six point three", "6.3")
        .replace("six point two", "6.2")
        .replace("six point one", "6.1")
        .replace("five point six", "5.6")
        .replace("six", "6")
        .replace("five", "5")
        .replace("point", ".")
        .replace("extra high", "xhigh")
        .replace("extra-high", "xhigh")
        .replace("x high", "xhigh")
        .replace("maximum", "max")
        .replace("medium effort", "medium");
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}
fn exact<'a>(s: &str, choices: &[&'a str]) -> Option<&'a str> {
    let t = key(s);
    choices.iter().find(|c| t == key(c)).copied()
}
/// Matches a spoken model switch against either built-in family aliases or any
/// exact id/label exposed by the live dynamic catalog (zero vendor lock-in).
pub fn control_with_catalog(text: &str, previous: &Preference, models: &[Value]) -> Option<Control> {
    if let Some(found) = control(text, previous) {
        if found != Control::Show {
            return Some(found);
        }
    }
    let norm = super::normalized(text);
    let mut s = super::language::request(&norm).trim_end_matches(" please").trim();
    for prefix in ["please ", "can you ", "could you ", "try to ", "let's ", "lets "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    let candidate = [
        "use model ",
        "set model to ",
        "set the model to ",
        "switch models to ",
        "switch model to ",
        "switch the model to ",
        "change models to ",
        "change model to ",
        "change the model to ",
        "switch to model ",
        "switch to ",
        "change to ",
        "use ",
    ]
    .iter()
    .find_map(|v| s.strip_prefix(v))?;
    let mut p = previous.clone();
    if let Some(m) = models.iter().find(|m| model_matches(m, candidate)) {
        if let Some(id) = m["id"].as_str() {
            p.model = id.into();
            return Some(Control::Pick(p));
        }
    }
    control(text, previous)
}
/// Strips a trailing or standalone billing qualifier (`api`, `api key`, `plan`, `subscription`)
/// from a model/provider phrase, returning `(remaining_phrase, explicit_billing)`.
fn extract_billing(phrase: &str) -> (&str, Option<BillingMode>) {
    let trimmed = phrase.trim();
    for (suffix, mode) in [
        (" on api key", BillingMode::Api),
        (" with api key", BillingMode::Api),
        (" via api key", BillingMode::Api),
        (" api key", BillingMode::Api),
        (" on api", BillingMode::Api),
        (" with api", BillingMode::Api),
        (" via api", BillingMode::Api),
        (" api credit", BillingMode::Api),
        (" api credits", BillingMode::Api),
        (" api", BillingMode::Api),
        (" on plan", BillingMode::Plan),
        (" with plan", BillingMode::Plan),
        (" via plan", BillingMode::Plan),
        (" on my plan", BillingMode::Plan),
        (" subscription", BillingMode::Plan),
        (" plan", BillingMode::Plan),
    ] {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            return (rest.trim(), Some(mode));
        }
    }
    (trimmed, None)
}

pub fn control(text: &str, previous: &Preference) -> Option<Control> {
    let norm = super::normalized(text);
    let mut s = super::language::request(&norm).trim_end_matches(" please").trim();
    for prefix in ["please ", "can you ", "could you ", "try to ", "let's ", "lets "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    match s {
        "models" | "model picker" | "show models" | "open model picker" | "show model stats"
        | "choose a model" | "show my models" => return Some(Control::Show),
        "use auto"
        | "switch to auto"
        | "switch model to auto"
        | "switch models to auto"
        | "change model to auto"
        | "change models to auto"
        | "automatic model"
        | "pick automatically"
        | "choose automatically"
        | "use automatic selection"
        | "auto select"
        | "pick the best model"
        | "get off local"
        | "stop using local"
        | "leave local"
        | "leave local mode"
        | "exit local"
        | "exit local mode"
        | "use cloud"
        | "switch to cloud"
        | "use cloud model"
        | "use cloud models" => {
            return Some(Control::Pick(Preference {
                provider: "auto".into(),
                ..Default::default()
            }))
        }
        "prioritize speed" | "prefer speed" | "use the fastest model" => {
            return Some(Control::Pick(Preference {
                priority: Priority::Speed,
                ..Default::default()
            }))
        }
        "prioritize quality" | "prefer quality" | "use the most reliable model" => {
            return Some(Control::Pick(Preference {
                priority: Priority::Quality,
                ..Default::default()
            }))
        }
        "good answer" | "that answer helped" => return Some(Control::Rate(true)),
        "bad answer" | "that answer missed" => return Some(Control::Rate(false)),
        _ => (),
    }
    let mut p = previous.clone();
    let efforts = [
        "low", "medium", "high", "xhigh", "max", "ultra", "minimal", "none", "auto",
    ];
    if let Some(t) = [
        "set reasoning effort to ",
        "set reasoning to ",
        "set effort to ",
        "use reasoning ",
        "reasoning effort ",
        "effort ",
    ]
    .iter()
    .find_map(|v| s.strip_prefix(v))
    {
        let Some(e) = exact(t, &efforts) else {
            return Some(Control::Show);
        };
        p.effort = if e == "auto" { "".into() } else { e.into() };
        return Some(Control::Pick(p));
    }
    let candidate = [
        "use model ",
        "set model to ",
        "set the model to ",
        "set provider to ",
        "switch models to ",
        "switch model to ",
        "switch the model to ",
        "switch provider to ",
        "change models to ",
        "change model to ",
        "change the model to ",
        "change provider to ",
        "switch to model ",
        "switch to ",
        "change to ",
        "use provider ",
        "use ",
        "run on ",
        "run ",
    ]
    .iter()
    .find_map(|v| s.strip_prefix(v))?;
    let raw_phrase = candidate
        .trim_start_matches("my ")
        .trim_start_matches("model ")
        .trim_start_matches("models ")
        .trim_end_matches(" reasoning")
        .trim_end_matches(" effort")
        .trim();
    // Standalone billing switches ("use api", "use api key", "use plan", "use subscription").
    if matches!(
        raw_phrase,
        "api" | "api key" | "api credit" | "api credits" | "my api" | "my api key"
    ) {
        if p.wants_local_model() {
            p.model.clear();
            p.effort.clear();
            p.provider = "auto".into();
        }
        p.billing = BillingMode::Api;
        return Some(Control::Pick(p));
    }
    if matches!(raw_phrase, "plan" | "my plan" | "subscription" | "my subscription") {
        if p.wants_local_model() {
            p.model.clear();
            p.effort.clear();
            p.provider = "auto".into();
        }
        p.billing = BillingMode::Plan;
        return Some(Control::Pick(p));
    }
    let (phrase, billing_override) = extract_billing(raw_phrase);
    if let Some(mode) = billing_override {
        p.billing = mode;
    }
    // Normalize common spoken variants of ChatGPT / OpenAI.
    let norm_provider = match phrase {
        "chat gpt" | "chat g p t" | "openai" | "open ai" | "codex" | "chatgpt" => Some("chatgpt"),
        _ => None,
    };
    if norm_provider == Some("chatgpt") {
        p.provider = "chatgpt".into();
        p.model.clear();
        p.effort.clear();
        return Some(Control::Pick(p));
    }
    // Gemini CLI names the separate app. Plain Gemini is Pilot's own model.
    if matches!(phrase, "gemini cli" | "gemini code") {
        return Some(Control::Client("Gemini"));
    }
    // Speech often hears "Holo" as a word it knows.
    let local = phrase.trim_start_matches("the ").trim_end_matches(" model").trim_end_matches(" mode").trim();
    if matches!(local, "holo" | "holo4" | "holo 4" | "hollow" | "local" | "offline" | "on this mac") {
        p.provider = "local".into();
        p.model = "holo4".into();
        p.effort = String::new();
        return Some(Control::Pick(p));
    }
    if phrase.starts_with("gemini") || phrase.starts_with("neon") {
        let mut words = phrase.split_whitespace().filter(|w| !matches!(*w, "gemini" | "4" | "on" | "at" | "with")).peekable();
        let name = words.next_if(|w| matches!(*w, "carbon" | "hydrogen" | "neon")).unwrap_or("carbon");
        let rest = words.collect::<Vec<_>>().join(" ");
        let effort = if rest.is_empty() { Some("") } else { exact(&rest, &["low", "medium", "high", "xhigh", "auto"]) };
        let Some(effort) = effort.filter(|e| *e != "xhigh" || name != "carbon") else {
            return Some(Control::Show);
        };
        p.provider = "gemini".into();
        p.model = format!("gemini-4-{name}");
        p.effort = if effort == "auto" { "".into() } else { effort.into() };
        return Some(Control::Pick(p));
    }
    let recognized = ["gpt", "g p t", "astra", "sol", "luna", "terra", "chatgpt", "openai", "open ai"]
        .iter()
        .any(|prefix| phrase.starts_with(prefix));
    let claude = phrase
        .strip_prefix("claude code ")
        .or_else(|| phrase.strip_prefix("claude api "))
        .or_else(|| phrase.strip_prefix("claude plan "))
        .or_else(|| phrase.strip_prefix("claude "))
        .unwrap_or(phrase);
    if phrase.starts_with("claude api ") {
        p.billing = BillingMode::Api;
    } else if phrase.starts_with("claude plan ") {
        p.billing = BillingMode::Plan;
    }
    let alias = claude.split_whitespace().next().unwrap_or("");
    // "Claude Code" names the separate app. Plain Claude is Pilot's own model.
    let external = phrase.starts_with("claude code");
    if phrase == "claude code" {
        return Some(Control::Client("Claude Code"));
    }
    if phrase == "claude" || phrase == "anthropic" {
        p.provider = "claude".into();
        p.model = "claude-sonnet".into();
        p.effort = String::new();
        return Some(Control::Pick(p));
    }
    if let Some(model) = exact(alias, &["opus", "fable", "sonnet", "haiku"]) {
        let rest = claude[alias.len()..]
            .trim()
            .trim_start_matches("on ")
            .trim_start_matches("at ")
            .trim_start_matches("with ");
        let reasoning = if rest.is_empty() {
            ""
        } else {
            exact(rest, &efforts).unwrap_or("unsupported")
        };
        let supported = match model {
            "opus" => matches!(
                reasoning,
                "" | "low" | "medium" | "high" | "xhigh" | "max" | "auto"
            ),
            "fable" | "sonnet" => matches!(reasoning, "" | "low" | "medium" | "high" | "auto"),
            _ => matches!(reasoning, "" | "auto"),
        };
        let effort = if reasoning == "auto" { "" } else { reasoning };
        return Some(if !supported {
            Control::Client("Claude Code")
        } else if external {
            Control::Claude(model, effort)
        } else {
            p.provider = "claude".into();
            p.model = format!("claude-{model}");
            p.effort = effort.into();
            Control::Pick(p)
        });
    }
    if !recognized {
        return (s.starts_with("use model ") || s.starts_with("set model "))
            .then_some(Control::Show);
    }
    let mut stem = phrase
        .trim_start_matches("chatgpt ")
        .trim_start_matches("openai ")
        .trim_start_matches("open ai ");
    if let Some(rest) = stem.strip_prefix("api ") {
        p.billing = BillingMode::Api;
        stem = rest;
    } else if let Some(rest) = stem.strip_prefix("plan ") {
        p.billing = BillingMode::Plan;
        stem = rest;
    }
    let mut chosen = "";
    for suffix in [
        "extra high",
        "x high",
        "high",
        "medium",
        "low",
        "xhigh",
        "ultra",
        "max",
        "maximum",
        "minimal",
        "auto",
    ] {
        if let Some(rest) = stem.strip_suffix(&format!(" {suffix}")) {
            stem = rest
                .trim_end_matches(" on")
                .trim_end_matches(" at")
                .trim_end_matches(" with")
                .trim_end_matches(" reasoning");
            chosen = exact(suffix, &efforts)?;
            break;
        }
    }
    if matches!(stem, "chatgpt" | "openai" | "open ai") {
        p.provider = "chatgpt".into();
        p.model.clear();
        p.effort = if chosen == "auto" {
            "".into()
        } else {
            chosen.into()
        };
        return Some(Control::Pick(p));
    }
    // Speech can fuse "Astra on" into the last syllable. Limit this
    // correction to a model phrase immediately followed by a known effort.
    p.provider = "chatgpt".into();
    p.model = if !chosen.is_empty() && stem.ends_with("astron") {
        format!("{}astra", stem.trim_end_matches("astron"))
    } else {
        stem.into()
    };
    p.effort = if chosen == "auto" {
        "".into()
    } else {
        chosen.into()
    };
    Some(Control::Pick(p))
}
/// Only split a complete, explicit model directive. Never lowercase the body
/// of the request or drop a later occurrence of "to" in the user's text.
pub fn directed<'a>(text: &'a str, previous: &Preference) -> Option<(Preference, &'a str)> {
    let raw = text.trim();
    let named = raw.to_ascii_lowercase();
    for (i, _) in named.match_indices(" to ") {
        let Some(Control::Pick(pin)) = control(&raw[..i], previous) else {
            continue;
        };
        let tail = raw[i + 4..].trim();
        let names_target =
            !pin.model.is_empty() || !pin.provider.is_empty() || pin.billing != previous.billing;
        if !tail.is_empty() && names_target && !super::dangerous(&super::normalized(tail)) {
            return Some((pin, tail));
        }
    }
    None
}

fn model_matches(model: &Value, phrase: &str) -> bool {
    let token = key(phrase);
    let id = key(model["id"].as_str().unwrap_or(""));
    !token.is_empty()
        && (id == token
            || id.strip_prefix("gpt") == Some(token.as_str())
            || model["label"].as_str().is_some_and(|s| key(s) == token)
            || model["id"]
                .as_str()
                .is_some_and(|s| s.rsplit('-').next().is_some_and(|k| key(k) == token)))
}
fn supported(model: &Value, effort: &str) -> bool {
    effort.is_empty()
        || model["efforts"]
            .as_array()
            .is_some_and(|a| a.iter().any(|item| item == effort))
}
/// What this one request asked for, speed or care, for this turn only. Speed
/// lowers the thinking level. Care raises it and, unless the owner named a
/// model, moves to the provider's strongest one. A level picked by hand stays.
fn asked(models: &[Value], pref: &Preference, text: &str, pick: Pick) -> Pick {
    const CARE: [&str; 9] = ["carefully", "be careful", "take your time", "think hard", "think harder", "think carefully", "double check", "get it right", "no rush"];
    const HASTE: [&str; 9] = ["quickly", "real quick", "hurry", "hurry up", "asap", "do it fast", "as fast as you can", "fast as possible", "make it quick"];
    if !pref.effort.is_empty() {
        return pick;
    }
    let said = format!(" {} ", super::normalized(text));
    let has = |phrases: &[&str]| phrases.iter().any(|p| said.contains(&format!(" {p} ")));
    // Care wins when a request says both: a wrong fast answer is not fast.
    let (levels, source): (&[&str], _) = if has(&CARE) {
        (&["high", "medium"], "You asked for care")
    } else if has(&HASTE) {
        (&["none", "minimal", "low"], "You asked for speed")
    } else {
        return pick;
    };
    // Prefer any model marked highest tier/rank in the live catalog, then fall
    // back across major providers evenly so no single vendor is favored.
    fn strongest_model(models: &[Value]) -> Option<&Value> {
        if let Some(ranked) = models
            .iter()
            .filter_map(|m| m["capability_rank"].as_u64().map(|r| (r, m)))
            .max_by_key(|(r, _)| *r)
            .map(|(_, m)| m)
        {
            return Some(ranked);
        }
        const TIER_KEYS: &[&str] = &["opus", "astra", "neon", "pro", "max", "ultra"];
        models
            .iter()
            .find(|m| {
                let id = m["id"].as_str().unwrap_or("").to_ascii_lowercase();
                id.split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|tok| TIER_KEYS.contains(&tok))
            })
            .or_else(|| models.iter().find(|m| m["default"] == true))
            .or_else(|| models.first())
    }
    let find = |id: &str| models.iter().find(|m| m["id"] == id);
    let model = (source == "You asked for care" && pref.model.is_empty())
        .then(|| strongest_model(models))
        .flatten()
        .or_else(|| find(&pick.id));
    let level = |m: &Value| levels.iter().copied().find(|e| supported(m, e));
    match model.and_then(|m| Some((m["id"].as_str()?, level(m)?))) {
        Some((id, effort)) => Pick { id: id.into(), effort: effort.into(), source, ..pick },
        None => pick,
    }
}
/// One notch more thinking, for a job that is proving hard. It never climbs
/// past "high", where rounds get slow.
pub fn harder(models: &[Value], pick: &Pick) -> Option<Pick> {
    const LADDER: [&str; 5] = ["none", "minimal", "low", "medium", "high"];
    let model = models.iter().find(|m| m["id"] == pick.id.as_str())?;
    let next = match LADDER.iter().position(|e| *e == pick.effort) {
        Some(at) => LADDER[at + 1..].iter().copied().find(|e| supported(model, e))?,
        // The provider's own default: only "high" is known to be more.
        None if pick.effort.is_empty() && model["standard"] != "high" => {
            Some("high").filter(|e| supported(model, e))?
        }
        None => return None,
    };
    Some(Pick { effort: next.into(), source: "Stepped up", ..pick.clone() })
}
fn named<'a>(models: &'a [Value], model: &str) -> Result<&'a Value, &'static str> {
    let mut choices = models
        .iter()
        .filter(|m| model.is_empty() || model_matches(m, model));
    let first = choices.next().ok_or("That model is unavailable")?;
    if first["default"] == true {
        return Ok(first);
    }
    let mut rest = choices.peekable();
    if rest.peek().is_none() {
        return Ok(first);
    }
    if let Some(default) = rest.find(|m| m["default"] == true) {
        return Ok(default);
    }
    // For a family name with no account default, keep provider ordering.
    if !model.is_empty() && !model.chars().any(|x| x.is_ascii_digit()) {
        Ok(first)
    } else {
        Err("Choose the model version")
    }
}
pub fn canonical(models: &[Value], p: &Preference) -> Result<Preference, &'static str> {
    let m = named(models, &p.model)?;
    if !supported(m, &p.effort) {
        return Err("Choose an effort supported by this model");
    }
    Ok(Preference {
        model: if p.model.is_empty() {
            String::new()
        } else {
            m["id"].as_str().unwrap_or("").into()
        },
        ..p.clone()
    })
}
fn category(input: &str) -> &'static str {
    // Legacy desktop scores counted the mere delivery of a reply. Keep the
    // history and ratings, but never rank an action on those old outcomes.
    if super::task_outcome::Outcome::new(input).action(){return "verified action"}
    let t = super::normalized(input);
    let has = |set: &[&str]| t.split_whitespace().any(|w| set.contains(&w));
    if has(&[
        "debug",
        "code",
        "rust",
        "swift",
        "compile",
        "refactor",
        "patch",
        "implement",
        "test",
        "tests",
    ]) {
        return "code";
    }
    if has(&[
        "invoice",
        "total",
        "budget",
        "table",
        "csv",
        "excel",
        "analyze",
        "spreadsheet",
        "compare",
        "summarize",
    ]) {
        return "analysis";
    }
    if has(&["walk", "explain", "teach", "guide", "tutorial", "steps"]) {
        return "walkthrough";
    }
    if has(&[
        "write", "draft", "reply", "rewrite", "edit", "compose", "email", "note", "shorten",
    ]) {
        return "writing";
    }
    if has(&[
        "open", "click", "type", "choose", "change", "window", "screen", "fill", "move", "select",
        "find", "switch",
    ]) {
        return "desktop";
    }
    "general"
}
#[derive(Clone, Debug)]
pub struct Pick {
    pub id: String,
    pub effort: String,
    pub source: &'static str,
    pub class: &'static str,
}
#[derive(Default, Debug)]
struct Stat {
    total: usize,
    ok: usize,
    good: usize,
    bad: usize,
    first: Vec<i64>,
    last: Vec<i64>,
    waits: Vec<i64>,
    tools: Vec<i64>,
    active: Vec<i64>,
}
fn median(v: &[i64]) -> Option<i64> {
    if v.is_empty() {
        None
    } else {
        let mut t = v.to_owned();
        t.sort_unstable();
        Some(t[(t.len() - 1) / 2])
    }
}
impl Stat {
    /// A delivered chat reply is not a measured action. Timings without
    /// human ratings apply only to operation classes with local receipts.
    fn verified_time(&self, class: &str) -> Option<i64> {
        if !matches!(class,"calculator"|"annotation"|"control"|"form"|"live writing"|
            "new drawing"|"drawing edit"|"detailed drawing"|
            "new sheet art"|"sheet art edit"|"detailed sheet art")
            || self.ok < 5 || self.ok*10 < self.total*9 || self.bad!=0
            || self.active.len()!=self.ok || self.first.len()!=self.ok {return None;}
        let end=median(&self.active)?;
        let first=median(&self.first)?;
        if end<=0 || first<0{return None}
        // Favor time to a verified effect. A quick first word alone is
        // not a good signal for a user waiting for a visible operation.
        Some(end.saturating_mul(3).saturating_add(first.min(end)))
    }
    fn rank(&self, p: Priority) -> Option<f64> {
        let rated = self.good + self.bad;
        if self.total < 5 || rated < 3 || self.ok * 5 < self.total * 4 || self.good * 5 < rated * 3
        {
            return None;
        }
        let quality = (self.good + 1) as f64 / (rated + 2) as f64;
        let reliability = (self.ok + 1) as f64 / (self.total + 2) as f64;
        let completion = median(&self.active).or_else(|| median(&self.last))? as f64;
        let delay = median(&self.first).map(|v| v as f64).unwrap_or(completion);
        let speed = 1. / (1. + (delay * 0.6 + completion * 0.4) / 2000.);
        let (a, b, c) = match p {
            Priority::Balanced => (0.55, 0.2, 0.25),
            Priority::Speed => (0.2, 0.15, 0.65),
            Priority::Quality => (0.75, 0.2, 0.05),
        };
        Some(a * quality + b * reliability + c * speed)
    }
}
type Key = (String, String, String);
type History = BTreeMap<Key, Stat>;
fn choose(
    models: &[Value],
    pref: &Preference,
    signals: &History,
    class: &'static str,
) -> Result<Pick, &'static str> {
    let base = named(models, &pref.model)?;
    if !supported(base, &pref.effort) {
        return Err("This model does not support that effort");
    }
    let fastest =
        if pref.priority == Priority::Speed && pref.effort.is_empty() {
            const EFFORTS: [&str; 8] =
                ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
            // Code and number work go wrong with almost no thinking, and a
            // wrong answer is slower than a moment more.
            let care = matches!(class, "code" | "analysis") && supported(base, "medium");
            care.then_some("medium")
                .or_else(|| EFFORTS.into_iter().find(|e| supported(base, e)))
        } else {
            None
        };
    let start = Pick {
        id: base["id"].as_str().ok_or("Missing model")?.into(),
        effort: if !pref.effort.is_empty() {
            pref.effort.clone()
        } else if let Some(short) = fastest {
            short.into()
        } else {
            base["standard"]
                .as_str()
                .filter(|e| supported(base, e))
                .unwrap_or("")
                .into()
        },
        source: if !pref.model.is_empty() {
            "Your choice"
        } else if fastest.is_some() {
            "Fast start"
        } else if pref.model.is_empty() && pref.effort.is_empty() {
            "Provider default"
        } else {
            "Your choice"
        },
        class,
    };
    if !pref.model.is_empty() {
        return Ok(start);
    }
    let mut eligible = Vec::new();
    let mut timed = Vec::new();
    for ((job, model, effort), stat) in signals {
        if job != class
            || (!pref.effort.is_empty() && pref.effort != *effort)
            || !models
                .iter()
                .any(|m| m["id"] == *model && supported(m, effort))
        {
            continue;
        }
        if pref.priority==Priority::Speed {
            if let Some(time)=stat.verified_time(class) {timed.push((time,model,effort));}
        }
        if let Some(score) = stat.rank(pref.priority) {
            eligible.push((score, model, effort))
        }
    }
    if eligible.len() < 2 {
        if timed.len()>=2 {
            timed.sort_unstable_by_key(|item| item.0);
            let (best,model,effort)=timed[0];
            // Prefer the current provider default if the difference
            // could be jitter. User ratings have their own ranking.
            if best.saturating_mul(10) <= timed[1].0.saturating_mul(9) {
                return Ok(Pick{id:model.clone(),effort:effort.clone(),source:"Verified timings",class});
            }
        }
        return Ok(start);
    }
    let (_, model, effort) = eligible
        .into_iter()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap();
    Ok(Pick {
        id: model.clone(),
        effort: effort.clone(),
        source: "Your rated history",
        class,
    })
}

/// What a job cost. Input counts everything sent, cached included, for every
/// provider, so two models compare directly.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Spend {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    /// Round trips to the model. Each one resends the whole context.
    pub requests: u32,
}

/// Turns the engine's running per-thread totals into what each update added.
#[derive(Default)]
pub struct Meter {
    thread: String,
    seen: Spend,
}
impl Meter {
    pub fn added(&mut self, thread: &str, total: &Value) -> Spend {
        let n = |key: &str| total[key].as_u64().unwrap_or(0);
        // Claude reports once a turn and says how many round trips that was.
        // The app server reports once a round trip.
        let now = Spend { input: n("inputTokens"), cached: n("cachedInputTokens"), output: n("outputTokens"), requests: n("modelRequests") as u32 };
        // A new thread counts from zero again.
        if thread != self.thread || now.input < self.seen.input {
            self.thread = thread.into();
            self.seen = Spend::default();
        }
        let added = Spend {
            input: now.input - self.seen.input,
            cached: now.cached.saturating_sub(self.seen.cached),
            output: now.output.saturating_sub(self.seen.output),
            requests: match now.requests {
                0 => u32::from(now.input > self.seen.input),
                counted => counted.saturating_sub(self.seen.requests),
            },
        };
        self.seen = now;
        added
    }
}

pub struct Trial {
    pub pick: Pick,
    pub spend: Spend,
    began: Instant,
    first: Option<i64>,
    /// When the words arrived, and how long until something was done about them.
    heard: Instant,
    acted: Option<i64>,
    pub steered: bool,
    /// The thinking level was picked by hand, so nothing raises it.
    pub pinned: bool,
    tools: Duration,
    paused: Duration,
    review: Option<Instant>,
}
impl Trial {
    pub fn new(pick: Pick) -> Self {
        Self {
            pick,
            spend: Spend::default(),
            began: Instant::now(),
            first: None,
            heard: Instant::now(),
            acted: None,
            steered: false,
            pinned: false,
            tools: Duration::ZERO,
            paused: Duration::ZERO,
            review: None,
        }
    }
    pub fn spent(&mut self, more: Spend) {
        self.spend.input += more.input;
        self.spend.cached += more.cached;
        self.spend.output += more.output;
        self.spend.requests += more.requests;
    }
    pub fn tool(&mut self, duration: Duration) {
        self.tools += duration
    }
    pub fn wait_started(&mut self) {
        self.review.get_or_insert_with(Instant::now);
    }
    pub fn wait_ended(&mut self) {
        if let Some(t) = self.review.take() {
            self.paused += t.elapsed();
        }
    }
    /// The words this job answers arrived at `at`, before the job began.
    pub fn heard_at(&mut self, at: Instant) {
        self.heard = at.min(self.began);
    }
    /// Something that can change the screen started at `at`. The earliest one counts.
    pub fn acted_at(&mut self, at: Instant) {
        let ms = at.saturating_duration_since(self.heard).as_millis() as i64;
        self.acted = Some(self.acted.map_or(ms, |first| first.min(ms)));
    }
    pub fn first(&mut self) {
        self.first
            .get_or_insert_with(|| self.began.elapsed().as_millis() as i64);
    }
}
pub struct HistoryStore {
    db: Connection,
}
impl HistoryStore {
    pub fn open(dir: &Path) -> Result<Self, &'static str> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let failure = "Cannot open local model stats";
        // macOS temporary directories use the system /var -> /private/var
        // alias. Resolve the parent before SQLite's strict NOFOLLOW walk.
        if dir.is_symlink() {
            return Err(failure);
        }
        let root =
            std::fs::canonicalize(dir).map_err(|_| "Cannot locate the model stats folder")?;
        let path = root.join("model-outcomes.sqlite3");
        if path.is_symlink() {
            return Err(failure);
        }
        if !path.exists() {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|_| failure)?;
        }
        if path.metadata().map_err(|_| failure)?.permissions().mode() & 0o077 != 0 {
            return Err(failure);
        }
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| failure)?;
        db.busy_timeout(Duration::from_millis(25))
            .map_err(|_| failure)?;
        db.execute_batch("PRAGMA trusted_schema=OFF;
          CREATE TABLE IF NOT EXISTS outcomes(id INTEGER PRIMARY KEY, task TEXT NOT NULL,model TEXT NOT NULL,effort TEXT NOT NULL,finished INTEGER NOT NULL,first_ms INTEGER,total_ms INTEGER NOT NULL,quality INTEGER,steered INTEGER NOT NULL DEFAULT 0);").map_err(|_|failure)?;
        db.execute_batch("PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS timing(outcome INTEGER PRIMARY KEY REFERENCES outcomes(id) ON DELETE CASCADE,tools_us INTEGER NOT NULL,review_ms INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS act(outcome INTEGER PRIMARY KEY REFERENCES outcomes(id) ON DELETE CASCADE,lead_ms INTEGER NOT NULL,acted_ms INTEGER);
            CREATE TABLE IF NOT EXISTS spend(outcome INTEGER PRIMARY KEY REFERENCES outcomes(id) ON DELETE CASCADE,input INTEGER NOT NULL,cached INTEGER NOT NULL,output INTEGER NOT NULL,requests INTEGER NOT NULL);").map_err(|_|failure)?;
        // Added after the first releases. An existing column is not an error.
        for column in ["evidence", "reason"] {
            let _ = db.execute(&format!("ALTER TABLE outcomes ADD COLUMN {column} TEXT"), []);
        }
        Ok(Self { db })
    }
    /// Why a turn counted or did not: what was proven, and the failure if any.
    pub fn explain(&self, row: i64, evidence: &str, reason: &str) {
        let _ = self.db.execute(
            "UPDATE outcomes SET evidence=?1,reason=?2 WHERE id=?3",
            params![evidence, reason, row],
        );
    }
    fn rows(&self) -> rusqlite::Result<History> {
        let mut query=self.db.prepare("SELECT task,model,effort,finished,first_ms,total_ms,quality,review_ms,tools_us FROM outcomes LEFT JOIN timing ON timing.outcome=outcomes.id WHERE steered=0 ORDER BY id DESC LIMIT 2000")?;
        let mut cursor = query.query([])?;
        let mut groups = History::new();
        while let Some(row) = cursor.next()? {
            let s = groups
                .entry((row.get(0)?, row.get(1)?, row.get(2)?))
                .or_default();
            if s.total == 60 {
                continue;
            }
            s.total += 1;
            if row.get::<_, bool>(3)? {
                s.ok += 1;
                if let Some(n) = row.get(4)? {
                    s.first.push(n)
                }
                let total: i64 = row.get(5)?;
                s.last.push(total);
                let wait: Option<i64> = row.get(7)?;
                s.active
                    .push(total.saturating_sub(wait.unwrap_or(0)).max(0));
                if let Some(t) = wait {
                    s.waits.push(t)
                }
                if let Some(t) = row.get(8)? {
                    s.tools.push(t)
                }
            }
            match row.get::<_, Option<bool>>(6)? {
                Some(true) => s.good += 1,
                Some(false) => s.bad += 1,
                None => (),
            }
        }
        Ok(groups)
    }
    // A measured operation class wins over keyword inference. Mixing
    // a long drawing with a single button press biases the next choice.
    pub fn select(
        &self,
        models: &[Value],
        pref: &Preference,
        text: &str,
        operation:Option<&'static str>
    ) -> Result<Pick, &'static str> {
        let history = self.rows().unwrap_or_default();
        let base = choose(models, pref, &history, operation.unwrap_or_else(||category(text)))?;
        Ok(asked(models, pref, text, tables::best(models, pref, &history, base, text)))
    }
    pub fn summary(&self) -> Vec<Value> {
        self.rows().unwrap_or_default().into_iter().map(|((class,model,effort),stat)|
            json!({"class":class,"model":model,"effort":effort,"total":stat.total,"completed":stat.ok,"positive":stat.good,"negative":stat.bad,"first_ms":median(&stat.first),"duration_ms":median(&stat.last),"active_ms":median(&stat.active),"local_tools_us":median(&stat.tools),"review_ms":median(&stat.waits),"eligible":stat.rank(Priority::Balanced).is_some() || stat.verified_time(&class).is_some()})
        ).collect()
    }
    pub fn finish(&self, mut trial: Trial, completed: bool) -> Option<i64> {
        trial.wait_ended();
        let elapsed = trial.began.elapsed().as_millis() as i64;
        let tx = self.db.unchecked_transaction().ok()?;
        tx.execute("INSERT INTO outcomes(task,model,effort,finished,first_ms,total_ms,steered) VALUES(?,?,?,?,?,?,?)",
           params![trial.pick.class,trial.pick.id,trial.pick.effort,completed,trial.first,elapsed,trial.steered]).ok()?;
        let row = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO act VALUES(?,?,?)",
            params![row, trial.began.saturating_duration_since(trial.heard).as_millis() as i64, trial.acted],
        )
        .ok()?;
        tx.execute(
            "INSERT INTO timing VALUES(?,?,?)",
            params![
                row,
                trial.tools.as_micros() as i64,
                trial.paused.as_millis() as i64
            ],
        )
        .ok()?;
        let spend = trial.spend;
        if spend.requests > 0 {
            tx.execute(
                "INSERT INTO spend VALUES(?,?,?,?,?)",
                params![row, spend.input as i64, spend.cached as i64, spend.output as i64, spend.requests],
            )
            .ok()?;
        }
        tx.commit().ok()?;
        if row % 100 == 0 {
            let _ = self
                .db
                .execute("DELETE FROM outcomes WHERE id<=?1", [row - 2000]);
        }
        Some(row)
    }
    pub fn rate(&self, row: i64, good: bool) -> bool {
        self.db
            .execute(
                "UPDATE outcomes SET quality=?1 WHERE id=?2 AND finished=1 AND quality IS NULL",
                params![good, row],
            )
            .ok()
            == Some(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn models() -> Vec<Value> {
        ["gpt-6.3-astra","gpt-6.2-astra","gpt-6-luna"].into_iter().enumerate().map(|(i,id)|json!({"id":id,"efforts":["low","high","xhigh"],"standard":"high","default":i==0})).collect()
    }
    #[test]
    fn a_job_keeps_the_time_from_the_words_to_the_first_action() {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(crate::util::rand_token(12));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let db = HistoryStore::open(&dir).unwrap();
        let pick = db.select(&models(), &Preference::default(), "Open my notes", None).unwrap();
        let heard = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let mut trial = Trial::new(pick.clone());
        trial.heard_at(heard);
        std::thread::sleep(std::time::Duration::from_millis(30));
        let later = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(30));
        // Told out of order, the earlier action still wins.
        trial.acted_at(Instant::now());
        trial.acted_at(later);
        let row = db.finish(trial, true).unwrap();
        let (lead, acted): (i64, i64) = db
            .db
            .query_row("SELECT lead_ms,acted_ms FROM act WHERE outcome=?1", [row], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert!(lead >= 30, "{lead}");
        assert!((60..90).contains(&acted) || acted >= lead + 30, "{acted}");
        // A job that only answered has no action time.
        let row = db.finish(Trial::new(pick), true).unwrap();
        let none: Option<i64> = db.db.query_row("SELECT acted_ms FROM act WHERE outcome=?1", [row], |r| r.get(0)).unwrap();
        assert_eq!(none, None);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_request_can_ask_for_speed_or_care() {
        let models = [json!({"id":"m","efforts":["low","medium","high"]})];
        let pick = Pick { id: "m".into(), effort: "medium".into(), source: "Fast start", class: "code" };
        let level = |text: &str, pref: &Preference| asked(&models, pref, text, pick.clone()).effort;
        let auto = Preference::default();
        assert_eq!(level("Fix this quickly, please", &auto), "low");
        assert_eq!(level("Double-check the totals and take your time", &auto), "high");
        assert_eq!(level("Quickly, but be careful", &auto), "high");
        assert_eq!(level("Open the fast forward settings", &auto), "medium");
        assert_eq!(level("hurry", &Preference { effort: "medium".into(), ..Default::default() }), "medium");
        let claude = [json!({"id":"claude-sonnet","efforts":["low","high"]}), json!({"id":"claude-opus","efforts":["low","high"]})];
        let pick = Pick { id: "claude-sonnet".into(), effort: "low".into(), source: "Fast start", class: "desktop" };
        let model = |text: &str, pref: &Preference| asked(&claude, pref, text, pick.clone()).id;
        assert_eq!(model("Rename these carefully", &auto), "claude-opus");
        assert_eq!(model("Rename these quickly", &auto), "claude-sonnet");
        assert_eq!(model("Rename these carefully", &Preference { model: "sonnet".into(), ..Default::default() }), "claude-sonnet");
    }

    #[test]
    fn a_hard_job_climbs_one_notch_and_leaves_a_pinned_level_alone() {
        let models = vec![json!({"id":"m","efforts":["low","medium","high","xhigh"],"standard":"medium","default":true})];
        let at = |effort: &str| Pick { id: "m".into(), effort: effort.into(), source: "Fast start", class: "general" };
        let up = |pick: &Pick| harder(&models, pick).map(|p| p.effort);
        assert_eq!(up(&at("low")).as_deref(), Some("medium"));
        assert_eq!(up(&at("medium")).as_deref(), Some("high"));
        assert_eq!(up(&at("")).as_deref(), Some("high"));
        assert_eq!(up(&at("high")), None);
        assert_eq!(up(&at("xhigh")), None);
    }

    #[test]
    fn speech_choice_respects_ambiguity_capabilities_and_local_only() {
        let mut p = Preference::default();
        for (s, id, effort) in [
            ("Use Astra on high.", "gpt-6.3-astra", "high"),
            (
                "Use GPT six point two Astra on extra high.",
                "gpt-6.2-astra",
                "xhigh",
            ),
            ("Set reasoning to low", "gpt-6.2-astra", "low"),
        ] {
            let Control::Pick(v) = control(s, &p).unwrap() else {
                panic!()
            };
            p = canonical(&models(), &v).unwrap();
            assert_eq!(p.model, id);
            assert_eq!(p.effort, effort);
        }
        let Control::Pick(v) = control("Use Luna on ultra", &p).unwrap() else {
            panic!()
        };
        assert!(canonical(&models(), &v).is_err());
        assert_eq!(control("Use the scanner instead", &p), None);
        for (words, id, effort) in [
            ("Use Claude Opus on extra high", "claude-opus", "xhigh"),
            ("Use Sonnet at high", "claude-sonnet", "high"),
            ("Use Claude", "claude-sonnet", ""),
        ] {
            let Some(Control::Pick(v)) = control(words, &p) else { panic!("{words}") };
            assert_eq!((v.model.as_str(), v.effort.as_str()), (id, effort));
        }
        assert_eq!(
            control("Use Claude Code Sonnet", &p),
            Some(Control::Claude("sonnet", ""))
        );
        assert_eq!(
            control("Use Haiku on ultra", &p),
            Some(Control::Client("Claude Code"))
        );
        let (pin, body) = directed("Use Astra on high to compare P416 to P419", &p).unwrap();
        assert_eq!(body, "compare P416 to P419");
        assert_eq!(pin.effort, "high");
        assert!(directed("Use Astra on high to send the estimate", &p).is_none());
        assert!(directed("Set reasoning to low", &p).is_none());
        assert_eq!(control("Use Gemini CLI", &p), Some(Control::Client("Gemini")));
        for (said, model, effort) in [
            ("Use Gemini", "gemini-4-carbon", ""),
            ("Use Gemini Neon on high", "gemini-4-neon", "high"),
            ("Switch to Gemini 4 Hydrogen on extra high", "gemini-4-hydrogen", "xhigh"),
            ("Use Gemini on low", "gemini-4-carbon", "low"),
        ] {
            let Some(Control::Pick(pick)) = control(said, &p) else { panic!("{said}") };
            assert_eq!((pick.model.as_str(), pick.effort.as_str()), (model, effort), "{said}");
        }
    }
    #[test]
    fn rank_prefers_measured_outcomes_and_never_changes_a_pin() {
        let models = models();
        let pref = Preference {
            priority: Priority::Balanced,
            ..Default::default()
        };
        let mut stats = History::new();
        let quick = choose(&models, &Preference::default(), &stats, "code").unwrap();
        assert_eq!(quick.effort, "low");
        assert_eq!(quick.source, "Fast start");
        for (name, positive, latency) in [("gpt-6.2-astra", 20, 6500), ("gpt-6-luna", 14, 180)] {
            stats.insert(
                ("writing".into(), name.into(), "high".into()),
                Stat {
                    total: 20,
                    ok: 20,
                    good: positive,
                    bad: 20 - positive,
                    first: vec![latency],
                    last: vec![latency],
                    ..Stat::default()
                },
            );
        }
        assert_eq!(
            choose(&models, &pref, &stats, "code").unwrap().source,
            "Provider default"
        );
        let slow = Preference {
            priority: Priority::Quality,
            ..Default::default()
        };
        assert_eq!(
            choose(&models, &slow, &stats, "writing").unwrap().id,
            "gpt-6.2-astra"
        );
        let fast = Preference {
            priority: Priority::Speed,
            ..Default::default()
        };
        assert_eq!(
            choose(&models, &fast, &stats, "writing").unwrap().id,
            "gpt-6-luna"
        );
        let pin = Preference {
            model: "gpt-6.3-astra".into(),
            ..fast
        };
        assert_eq!(
            choose(&models, &pin, &stats, "writing").unwrap().id,
            "gpt-6.3-astra"
        );
        stats.remove(&(
            "writing".to_string(),
            "gpt-6-luna".to_string(),
            "high".to_string(),
        ));
        assert_eq!(
            choose(&models, &pref, &stats, "writing").unwrap().source,
            "Provider default"
        );
    }
    #[test]
    fn timings_require_two_reliable_comparable_choices_and_beat_noise() {
        let models=models();
        let pref=Preference::default();
        let mut history=History::new();
        let fast=|latency,n| Stat{total:n,ok:n,first:vec![latency;n],active:vec![latency;n],..Stat::default()};
        let group=|class:&str,id:&str|(class.to_owned(),id.to_owned(),"low".to_owned());
        let primary="gpt-6.3-astra";
        let second="gpt-6-luna";
        let decision=|options:&History,task,mode:&Preference|choose(&models,mode,options,task).unwrap();
        history.insert(group("new drawing",primary),fast(1000,7));
        history.insert(group("drawing edit",second),fast(100,7));
        assert_eq!(decision(&history,"new drawing",&pref).id,primary);
        let key=group("new drawing",second);
        for stat in [fast(910,7),fast(250,4),Stat{total:8,..fast(250,7)},Stat{bad:1,..fast(250,7)}]{
            history.insert(key.clone(),stat);
            assert_eq!(decision(&history,"new drawing",&pref).id,primary);
        }
        history.insert(key,fast(300,7));
        let measured=decision(&history,"new drawing",&pref);
        assert_eq!(measured.id,second);
        assert_eq!(measured.source,"Verified timings");
        for other in [Preference{priority:Priority::Quality,..Default::default()},Preference{priority:Priority::Balanced,..Default::default()},Preference{effort:"high".into(),..Default::default()},Preference{model:primary.into(),..Default::default()}]{
            assert_eq!(decision(&history,"new drawing",&other).id,primary);
        }
        history.insert(group("general",primary),fast(5000,7));
        history.insert(group("general",second),fast(300,7));
        assert_eq!(decision(&history,"general",&pref).id,primary);
        assert_eq!(choose(&models[..1],&pref,&history,"new drawing").unwrap().id,primary);
    }
    #[test]
    fn choosing_a_model_retains_automatic_speed_without_overriding_explicit_effort(){
        let models=models();
        let mut pref=Preference{model:"gpt-6-luna".into(),..Preference::default()};
        let history=History::new();
        let first=choose(&models,&pref,&history,"drawing").unwrap();
        assert_eq!(first.id,"gpt-6-luna");
        assert_eq!(first.effort,"low");
        assert_eq!(first.source,"Your choice");
        pref.effort="xhigh".to_owned();
        let explicit=choose(&models,&pref,&history,"drawing").unwrap();
        assert_eq!(explicit.effort,"xhigh");
        pref.priority=Priority::Balanced;
        pref.effort.clear();
        assert_eq!(choose(&models,&pref,&history,"drawing").unwrap().effort,"high");
    }
    #[test]
    fn local_db_omits_prompt_content_and_bounds_feedback() {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(crate::util::rand_token(12));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let db = HistoryStore::open(&dir).unwrap();
        let pick = db
            .select(
                &models(),
                &Preference::default(),
                "Write a reply about synthetic invoice 7733",
                None,
            )
            .unwrap();
        let mut trial = Trial::new(pick);
        trial.first();
        trial.tool(Duration::from_micros(1739));
        trial.wait_started();
        std::thread::sleep(Duration::from_millis(5));
        trial.wait_ended();
        let id = db.finish(trial, true).unwrap();
        assert!(db.rate(id, true));
        assert!(!db.rate(id, false));
        drop(db);
        let db = HistoryStore::open(&dir).unwrap();
        assert_eq!(db.summary()[0]["positive"], 1);
        let report = &db.summary()[0];
        assert_eq!(report["local_tools_us"], 1739);
        assert!(report["review_ms"].as_i64().unwrap() >= 4);
        assert!(report["active_ms"].as_i64().unwrap() < report["duration_ms"].as_i64().unwrap());
        drop(db);
        assert!(!String::from_utf8_lossy(
            &std::fs::read(dir.join("model-outcomes.sqlite3")).unwrap()
        )
        .contains("7733"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn speed_thinks_a_little_more_for_code_and_numbers() {
        let models = vec![json!({"id":"m","efforts":["low","medium","high"],"standard":"high","default":true})];
        let effort = |class| choose(&models, &Preference::default(), &History::new(), class).unwrap().effort;
        assert_eq!(effort("desktop"), "low");
        assert_eq!(effort("writing"), "low");
        assert_eq!(effort("code"), "medium");
        assert_eq!(effort("analysis"), "medium");
    }

    #[test]
    fn care_picks_strongest_across_any_provider_and_catalog_switching_has_no_lock_in() {
        let openai_only = vec![
            json!({"id":"gpt-6-luna","efforts":["low","high"],"default":true}),
            json!({"id":"gpt-6.3-astra","efforts":["low","medium","high"],"default":false}),
        ];
        let base = choose(&openai_only, &Preference::default(), &History::new(), "general").unwrap();
        let picked = asked(&openai_only, &Preference::default(), "please be careful with this", base);
        assert_eq!(picked.id, "gpt-6.3-astra");
        assert_eq!(picked.effort, "high");

        let future = vec![
            json!({"id":"acme-prompt-1","efforts":["low","high"],"default":true}),
            json!({"id":"acme-deep-9","efforts":["low","high"],"capability_rank":9,"default":false}),
        ];
        assert_eq!(
            asked(
                &[json!({"id":"acme-prompt-1","efforts":["low","high"],"default":true}),
                  json!({"id":"acme-profile-2","efforts":["low","high"],"default":false})],
                &Preference::default(),
                "think hard about this",
                Pick { id: "acme-profile-2".into(), effort: String::new(), source: "Your choice", class: "general" }
            ).id,
            "acme-prompt-1",
            "substring prompt/profile must not match tier token pro"
        );
        let base = choose(&future, &Preference::default(), &History::new(), "general").unwrap();
        let picked = asked(&future, &Preference::default(), "think hard about this", base);
        assert_eq!(picked.id, "acme-deep-9");
        assert_eq!(
            control_with_catalog("use model acme-deep-9", &Preference::default(), &future),
            Some(Control::Pick(Preference { model: "acme-deep-9".into(), ..Default::default() }))
        );
    }

    #[test]
    fn capability_routing_and_noca_credential_isolation_stay_provider_neutral() {
        let catalog = vec![
            json!({"id": "gpt-5.4", "capability_rank": 90, "capabilities": {"chat": true, "parser": false, "live_stream": false}}),
            json!({"id": "claude-opus-4", "capability_rank": 95, "capabilities": {"chat": true, "parser": false, "live_stream": false}}),
            json!({"id": "gemini-live-3", "capability_rank": 88, "capabilities": {"chat": true, "parser": false, "live_stream": true}}),
            json!({"id": "holo4", "provider": "local", "capability_rank": 60, "capabilities": {"chat": true, "parser": true, "live_stream": false, "local": true}}),
            json!({"id": "omniparser-v2", "capability_rank": 70, "capabilities": {"chat": false, "parser": true, "live_stream": false, "local": false}}),
        ];
        assert_eq!(route_for(&catalog, RouteKind::Chat).unwrap()["id"], "claude-opus-4");
        assert_eq!(route_for(&catalog, RouteKind::ParserGrounding).unwrap()["id"], "holo4");
        assert_eq!(route_for(&catalog, RouteKind::LiveStream).unwrap()["id"], "gemini-live-3");

        // NOCA #3: reject raw secrets in credential_env, allow clean env var names, hide values from agent JSON.
        assert!(RouteEndpoint::new(RouteKind::Chat, "claude-opus-4", "https://api.example/v1", Some("sk-ant-123456".into())).is_err());
        assert!(RouteEndpoint::new(RouteKind::Chat, "gemini-live-3", "https://api.example/v1", Some("AIzaSyFakeKey".into())).is_err());
        let ep = RouteEndpoint::new(
            RouteKind::Chat,
            "claude-opus-4",
            "https://api.example/v1",
            Some("ANTHROPIC_API_KEY".into()),
        )
        .unwrap();
        let safe = ep.sanitized_for_agent();
        assert_eq!(safe["has_credential_env"], true);
        assert!(!safe.to_string().contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn test_v096_natural_language_provider_and_billing_switching() {
        let base = Preference::default();
        for (phrase, exp_brain, exp_billing, exp_cloud) in [
            ("switch models to claude", Some(super::super::brain::Brain::Claude), BillingMode::Auto, true),
            ("change model to claude", Some(super::super::brain::Brain::Claude), BillingMode::Auto, true),
            ("use claude api", Some(super::super::brain::Brain::Claude), BillingMode::Api, true),
            ("use claude api key", Some(super::super::brain::Brain::Claude), BillingMode::Api, true),
            ("use claude plan", Some(super::super::brain::Brain::Claude), BillingMode::Plan, true),
            ("use claude opus api", Some(super::super::brain::Brain::Claude), BillingMode::Api, true),
            ("use chatgpt", Some(super::super::brain::Brain::ChatGpt), BillingMode::Auto, true),
            ("use openai", Some(super::super::brain::Brain::ChatGpt), BillingMode::Auto, true),
            ("use chatgpt api", Some(super::super::brain::Brain::ChatGpt), BillingMode::Api, true),
            ("use chatgpt plan", Some(super::super::brain::Brain::ChatGpt), BillingMode::Plan, true),
            ("use openai api", Some(super::super::brain::Brain::ChatGpt), BillingMode::Api, true),
            ("use gemini", Some(super::super::brain::Brain::Gemini), BillingMode::Auto, true),
            ("use auto", None, BillingMode::Auto, true),
            ("get off local", None, BillingMode::Auto, true),
            ("stop using local", None, BillingMode::Auto, true),
            ("use cloud", None, BillingMode::Auto, true),
            ("use api", None, BillingMode::Api, true),
            ("use plan", None, BillingMode::Plan, true),
            ("use holo4", Some(super::super::brain::Brain::Local), BillingMode::Auto, false),
        ] {
            let Some(Control::Pick(pick)) = control(phrase, &base) else {
                panic!("expected Control::Pick for '{phrase}', got {:?}", control(phrase, &base));
            };
            assert_eq!(pick.target_brain(), exp_brain, "brain mismatch for '{phrase}'");
            assert_eq!(pick.billing, exp_billing, "billing mismatch for '{phrase}'");
            assert_eq!(pick.wants_cloud(), exp_cloud, "wants_cloud mismatch for '{phrase}'");
        }

        // Switching to API or Plan while previously pinned to local clears local and wakes cloud.
        let on_local = Preference {
            provider: "local".into(),
            model: "holo4".into(),
            ..Default::default()
        };
        let Some(Control::Pick(wake_api)) = control("use api", &on_local) else {
            panic!("use api from local must wake cloud");
        };
        assert!(wake_api.wants_cloud());
        assert_eq!(wake_api.billing, BillingMode::Api);
        assert!(wake_api.model.is_empty());

        // Directed instructions work with provider + billing mode.
        let (pin, body) = directed("use claude api to summarize the open window", &base).unwrap();
        assert_eq!(pin.target_brain(), Some(super::super::brain::Brain::Claude));
        assert_eq!(pin.billing, BillingMode::Api);
        assert_eq!(body, "summarize the open window");

        let (pin2, body2) = directed("use chatgpt plan to check the budget", &base).unwrap();
        assert_eq!(pin2.target_brain(), Some(super::super::brain::Brain::ChatGpt));
        assert_eq!(pin2.billing, BillingMode::Plan);
        assert_eq!(body2, "check the budget");
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;
    use serde_json::json;

    fn total(input: u64, cached: u64, output: u64) -> Value {
        json!({"inputTokens": input, "cachedInputTokens": cached, "outputTokens": output})
    }

    #[test]
    fn counts_what_each_update_added_once() {
        let mut meter = Meter::default();
        assert_eq!(meter.added("a", &total(100, 0, 5)), Spend { input: 100, cached: 0, output: 5, requests: 1 });
        assert_eq!(meter.added("a", &total(100, 0, 5)), Spend::default());
        assert_eq!(meter.added("a", &total(260, 90, 12)), Spend { input: 160, cached: 90, output: 7, requests: 1 });
        // A new thread starts over.
        assert_eq!(meter.added("b", &total(40, 10, 2)), Spend { input: 40, cached: 10, output: 2, requests: 1 });
        // So does a restart of the same one.
        assert_eq!(meter.added("b", &total(30, 0, 1)), Spend { input: 30, cached: 0, output: 1, requests: 1 });
        // A provider that counts its own round trips is believed.
        let counted = |input: u64, requests: u64| json!({"inputTokens": input, "modelRequests": requests});
        assert_eq!(meter.added("c", &counted(500, 3)).requests, 3);
        assert_eq!(meter.added("c", &counted(900, 5)).requests, 2);
    }

    #[test]
    fn test_v0961_local_model_nl_phrases_and_polite_prefixes() {
        let prev = Preference::default();
        for phrase in [
            "use local model",
            "use the local model",
            "switch to local model",
            "use local",
            "run local model",
            "please use local model",
            "can you run on the local model",
            "could you switch to local mode",
            "let's use holo4",
        ] {
            match control(phrase, &prev) {
                Some(Control::Pick(p)) => {
                    assert_eq!(p.provider, "local", "phrase={phrase}");
                    assert_eq!(p.model, "holo4", "phrase={phrase}");
                }
                other => panic!("expected Control::Pick(local/holo4) for {phrase:?}, got {other:?}"),
            }
        }
    }
}
