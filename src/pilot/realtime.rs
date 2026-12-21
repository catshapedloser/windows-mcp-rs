//! A deliberate capability check for an ordinary signed-in plan. The presence
//! of a method in the CLI schema does NOT establish a working transport.
//! No microphone, device, file, current application or conversation is used.
//! No trial automatically upgrades a tier, asks for a key, or retries a denial.
use super::*;
use std::time::Instant;

const NOT_INCLUDED: &str = "The account did not report ordinary plan usage available.";
const STOP: &str = "thread/realtime/stop";
const START: &str = "thread/realtime/start";
#[derive(Debug, Default)]
struct Report {
    voices: bool,
    accepted: bool,
    started: bool,
    input: bool,
    output: bool,
    first: Option<u128>,
    version: Option<&'static str>,
    reason: Option<&'static str>,
}
impl Report {
    fn summary(&self) -> Value {
        json!({"transport":"plan","cli_voices":self.voices,"accepted":self.accepted,
            "version":self.version,"started":self.started,"text_sent":self.input,
            "text_returned":self.output,"first_ms":self.first,"reason":self.reason})
    }
}
fn denied(s: &str) -> &'static str {
    let l = s.to_ascii_lowercase();
    let any = |tokens: &[&str]| tokens.iter().any(|t| l.contains(t));
    if any(&[
        "not available",
        "unauthorized",
        "forbidden",
        "not entitled",
        "access denied",
        "403",
        "401",
        "not allowed",
        "not enabled",
    ]) {
        "not enabled"
    } else if any(&["quota", "usage limit", "429", "rate limit"]) {
        "unavailable under current limits"
    } else if any(&[
        "unsupported",
        "unknown method",
        "method not found",
        "invalid params",
        "invalid request",
        "schema",
        "not supported",
    ]) {
        "unsupported by this version"
    } else if any(&["transport", "webrtc", "websocket transport"]) {
        "transport incompatible"
    } else if any(&[
        "credential",
        "api key",
        "authentication",
        "login",
        "permission",
    ]) {
        "requires separate access"
    } else if any(&["model", "voice", "version", "handoff", "modality"]) {
        "model or protocol option unavailable"
    } else if any(&["disabled", "feature", "gated", "permission", "flag"]) {
        "not enabled"
    } else if any(&["network", "connection", "timeout", "websocket"]) {
        "connection failed"
    } else {
        "session unavailable"
    }
}
fn version(s: &Value) -> Option<&'static str> {
    match s.as_str() {
        Some("v1") => Some("v1"),
        Some("v2") => Some("v2"),
        Some("v3") => Some("v3"),
        _ => None,
    }
}
async fn check(host: &mut Server, id: &str, report: &mut Report) -> Result<()> {
    let mut data = Vec::new();
    host.write(json!({"id":6,"method":START,"params":{
        "threadId":id,"includeStartupContext":false,"outputModality":"text",
        "transport":{"type":"websocket"}
    }}))
    .await?;
    let began = Instant::now();
    let mut sent = None;
    let mut output = String::new();
    let valid = |word: &str| {
        word.trim_matches(|ch: char| !ch.is_alphabetic())
            .eq_ignore_ascii_case("hot")
    };
    loop {
        let msg = read_message(&mut host.output, &mut data).await?;
        let p = &msg["params"];
        if !msg["id"].is_null() {
            if !msg["method"].is_null() {
                host.reject(&msg["id"]).await?;
                continue;
            }
            if !msg["error"].is_null() {
                report.reason = Some(denied(msg["error"]["message"].as_str().unwrap_or("")));
                break;
            }
            if msg["id"] == 6 {
                report.accepted = true
            }
            if msg["id"] == 7 {
                report.input = true
            }
        }
        if p["threadId"] == id {
            match msg["method"].as_str().unwrap_or_default() {
                "thread/realtime/started" => {
                    report.started = true;
                    report.version = version(&p["version"])
                }
                "thread/realtime/error" => {
                    report.reason = Some(denied(p["message"].as_str().unwrap_or("")));
                    break;
                }
                "thread/realtime/closed" => {
                    report.reason = Some("closed before a reply");
                    break;
                }
                "thread/realtime/transcript/delta"
                | "thread/realtime/transcript/done"
                | "thread/realtime/item/transcript/delta"
                    if sent.is_some() && p["role"] != "user" =>
                {
                    let part = p["delta"]
                        .as_str()
                        .or_else(|| p["text"].as_str())
                        .unwrap_or_default();
                    if !part.is_empty() {
                        report.first.get_or_insert(began.elapsed().as_millis());
                        if output.len() < 1024 {
                            output.push_str(part)
                        }
                        if valid(part) || valid(&output) {
                            report.output = true;
                            break;
                        }
                    }
                }
                "thread/realtime/item/completed" | "thread/realtime/itemAdded"
                    if sent.is_some() =>
                {
                    let item = &p["item"];
                    if item["role"] == "assistant"
                        && (item["text"].as_str().is_some_and(valid)
                            || item["content"].as_array().is_some_and(|content| {
                                content
                                    .iter()
                                    .any(|c| c["text"].as_str().is_some_and(valid))
                            }))
                    {
                        report.first.get_or_insert(began.elapsed().as_millis());
                        report.output = true;
                        break;
                    }
                }
                _ => (),
            }
        }
        if report.accepted && report.started && sent.is_none() {
            sent = Some(Instant::now());
            host.write(json!({"method":"thread/realtime/appendText","id":7,"params":{"threadId":id,
                "text":"Which word means the opposite of cold? Reply with one word. Do not use tools."}})).await?;
        }
    }
    Ok(())
}

pub(super) async fn available(base: &Path) -> Result<Value> {
    if plan_check(base).await?["test_ready"] != true {
        return Err(NOT_INCLUDED);
    }
    let mut host = tokio::time::timeout(Duration::from_secs(12), Server::open(base, super::super::brain::Brain::ChatGpt, super::super::picker::BillingMode::Plan))
        .await
        .map_err(|_| TIMEOUT)??;
    let mut report = Report::default();
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let list = host
            .call(4, "thread/realtime/listVoices", json!({}))
            .await?;
        report.voices = !list["voices"].is_null();
        let mut config = session_config(&host.directory, super::Reach::Guarded);
        config["dynamicTools"] = json!([]);
        config["developerInstructions"] =
            json!("Test this connection with one short text answer. Do not use any tools.");
        let thread = host.call(5, "thread/start", config).await?;
        if thread["modelProvider"]
            .as_str()
            .is_some_and(|s| s != "openai")
        {
            return Err(LOGIN);
        }
        let id = thread["thread"]["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(UPDATE)?;
        let status =
            tokio::time::timeout(Duration::from_secs(18), check(&mut host, id, &mut report)).await;
        if report.started || report.accepted {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                host.call(8, STOP, json!({"threadId":id})),
            )
            .await;
        }
        if let Ok(done) = status {
            done?
        } else {
            report.reason = Some("no verified reply within 18 seconds")
        }
        Ok(report.summary())
    })
    .await;
    host.shutdown().await;
    result.map_err(|_| TIMEOUT)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capability_requires_a_real_reply() {
        let r = Report {
            voices: true,
            accepted: true,
            started: true,
            input: true,
            ..Report::default()
        };
        assert_eq!(r.summary()["text_returned"], false);
        assert_eq!(denied("unknown response"), "session unavailable");
        assert_eq!(
            denied("requires separate authentication"),
            "requires separate access"
        );
        assert_eq!(denied("403 at private URL with private ID"), "not enabled");
        assert_eq!(
            denied("ordinary usage limit reached"),
            "unavailable under current limits"
        );
        assert_eq!(denied("this service lacks a feature"), "not enabled");
    }
}
