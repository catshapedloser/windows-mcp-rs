//! The OpenAI side of Pilot on the owner's own API key: one WebSocket to the
//! Responses API, translated to the engine's protocol. A ChatGPT plan's free
//! API credit does not cover Codex, so this path does not go through it.

mod translate;

use translate::{Out, Translator};

use crate::pilot::wallet;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::{protocol::Role, Error, Message};
use tokio_tungstenite::WebSocketStream;

const URL: &str = "https://api.openai.com/v1/responses";
const MODELS_URL: &str = "https://api.openai.com/v1/models";
/// The account's model names, asked for at most this often.
const LIST_EVERY: Duration = Duration::from_secs(6 * 3600);
const LIST: &str = "openai-models.json";
/// How long a key that could not pay is left alone before it is tried again.
const LEFT_ALONE: Duration = Duration::from_secs(6 * 3600);

/// An empty file whose age says when the key last could not pay, so a restart
/// does not spend a request finding that out again. Adding a key removes it.
const DRY: &str = "openai-dry";

fn dry(dir: &Path) -> bool {
    std::fs::metadata(dir.join(DRY))
        .and_then(|note| note.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < LEFT_ALONE))
}

/// True when a prior OpenAI API credit refusal is still within the cooldown window.
pub fn is_dry(dir: &Path) -> bool {
    dry(dir)
}

/// Clears any stale `openai-dry` marker so an explicit API switch or newly saved key
/// is tried immediately.
pub fn clear_dry(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(DRY));
}

/// True when an OpenAI API key is saved in Keychain (never returns the key itself).
pub fn key_saved() -> bool {
    if cfg!(test) {
        return false;
    }
    wallet::saved(wallet::OPENAI).is_some()
}

/// Whether there is a saved key worth trying before the ChatGPT plan.
pub async fn usable(dir: &Path) -> bool {
    // Tests must never spend the owner's credit.
    if cfg!(test) || dry(dir) {
        return false;
    }
    tokio::task::spawn_blocking(|| wallet::saved(wallet::OPENAI).is_some()).await.unwrap_or(false)
}

pub fn mark_dry(dir: &Path) {
    let _ = std::fs::write(dir.join(DRY), []);
}

/// Errors that mean the key cannot pay, so the plan should answer instead.
pub fn refused(error: &str) -> bool {
    ["credit_balance_exhausted", "insufficient_quota", "invalid_api_key", "billing_hard_limit_reached", "billing_not_active"]
        .iter()
        .any(|code| error.contains(code))
}

type Socket = WebSocketStream<reqwest::Upgraded>;

async fn open(url: &str, key: &str) -> Result<Socket, Value> {
    let failed = |code: &str, message: &str| json!({"code": code, "message": message});
    let lost = |_| failed("unreachable", "OpenAI could not be reached");
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| failed("unreachable", "No random numbers"))?;
    let client = reqwest::Client::builder()
        .http1_only()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(lost)?;
    let answered = client
        .get(url)
        .bearer_auth(key)
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", STANDARD.encode(nonce))
        .send();
    let response = tokio::time::timeout(Duration::from_secs(20), answered)
        .await
        .map_err(|_| failed("unreachable", "OpenAI did not answer"))?
        .map_err(lost)?;
    if response.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS {
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap_or_default();
        let code = body["error"]["code"].as_str().or_else(|| body["error"]["type"].as_str());
        let code = code.map_or_else(|| format!("http_{status}"), str::to_owned);
        return Err(failed(&code, body["error"]["message"].as_str().unwrap_or("OpenAI refused the connection")));
    }
    let upgraded = response.upgrade().await.map_err(lost)?;
    Ok(WebSocketStream::from_raw_socket(upgraded, Role::Client, None).await)
}

async fn next(socket: &mut Option<Socket>) -> Option<Result<Message, Error>> {
    match socket {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

async fn tell(answers: &mut (impl AsyncWrite + Unpin), value: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    answers.write_all(&bytes).await?;
    answers.flush().await
}

/// Runs until the engine hangs up.
pub async fn serve() -> std::io::Result<()> {
    let key = wallet::saved(wallet::OPENAI).unwrap_or_default();
    run(URL, &key, Some(MODELS_URL), tokio::io::stdin(), tokio::io::stdout()).await
}

fn kept_models(dir: &Path) -> (Vec<String>, bool) {
    let list = std::fs::read(dir.join(LIST)).ok().and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok());
    let fresh = std::fs::metadata(dir.join(LIST))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < LIST_EVERY);
    (list.unwrap_or_default(), fresh)
}

/// Asks the account which models it can use. Free, no tokens. Nothing is kept if the answer is bad.
async fn list_models(url: &str, key: &str) -> Option<Vec<String>> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().ok()?;
    let answer = client.get(url).bearer_auth(key).send().await.ok()?.error_for_status().ok()?;
    let body: Value = answer.json().await.ok()?;
    let ids = body["data"].as_array()?;
    Some(ids.iter().filter_map(|m| m["id"].as_str()).filter(|id| translate::family(id).is_some()).map(str::to_owned).collect())
}

async fn run(
    url: &str,
    key: &str,
    models: Option<&str>,
    asked: impl AsyncRead + Unpin,
    mut answers: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut engine = BufReader::new(asked).lines();
    let mut translator = Translator::new();
    let mut socket: Option<Socket> = None;
    let dir = crate::config::config_dir();
    let mut listing = None;
    if let (Some(models), false) = (models, key.is_empty()) {
        let (kept, fresh) = kept_models(&dir);
        translator.found(kept);
        if !fresh {
            let (models, key) = (models.to_owned(), key.to_owned());
            listing = Some(tokio::spawn(async move { list_models(&models, &key).await }));
        }
    }
    loop {
        let out = tokio::select! {
            listed = async { match &mut listing { Some(task) => task.await, None => std::future::pending().await } } => {
                listing = None;
                if let Ok(Some(ids)) = listed {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::fs::write(dir.join(LIST), Value::from(ids.clone()).to_string());
                    translator.found(ids);
                }
                continue;
            }
            said = engine.next_line() => match said? {
                Some(said) => serde_json::from_str(&said).map(|v| translator.engine(v)).unwrap_or_default(),
                None => break,
            },
            said = next(&mut socket) => match said {
                Some(Ok(Message::Text(text))) => translator.server(serde_json::from_str(text.as_str()).unwrap_or_default()),
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_))) => continue,
                _ => {
                    socket = None;
                    translator.server(json!({"type": "closed"}))
                }
            },
        };
        let mut queue = VecDeque::from(out);
        while let Some(item) = queue.pop_front() {
            match item {
                Out::Engine(value) => tell(&mut answers, &value).await?,
                Out::Hang => socket = None,
                Out::Open(answer) => match open(url, key).await {
                    Ok(opened) => {
                        socket = Some(opened);
                        tell(&mut answers, &answer).await?;
                    }
                    Err(error) => {
                        let error = json!({"code": -32000, "message": error["message"]});
                        tell(&mut answers, &json!({"id": answer["id"], "error": error})).await?;
                    }
                },
                Out::Api(body) => {
                    if socket.is_none() {
                        match open(url, key).await {
                            Ok(opened) => socket = Some(opened),
                            Err(error) => {
                                queue.extend(translator.server(json!({"type": "error", "error": error})));
                                continue;
                            }
                        }
                    }
                    if let Some(s) = &mut socket {
                        if s.send(Message::text(body.to_string())).await.is_err() {
                            socket = None;
                            queue.extend(translator.server(json!({"type": "closed"})));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_key_that_could_not_pay_is_left_alone_across_restarts() {
        let dir = std::env::temp_dir().join(format!("pilot-dry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!super::dry(&dir));
        super::mark_dry(&dir);
        assert!(super::dry(&dir));
        let long_ago = std::time::SystemTime::now() - super::LEFT_ALONE - std::time::Duration::from_secs(1);
        std::fs::File::options().write(true).open(dir.join(super::DRY)).unwrap().set_modified(long_ago).unwrap();
        assert!(!super::dry(&dir), "it is tried again once the wait is over");
        std::fs::remove_dir_all(dir).unwrap();
    }

    use super::*;
    use axum::extract::ws::{Message as Frame, WebSocketUpgrade};
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;

    /// A stand in for OpenAI: it wants the right key, then asks for one tool
    /// and answers once it has the result.
    async fn stand_in(headers: HeaderMap, upgrade: WebSocketUpgrade) -> axum::response::Response {
        if headers.get("authorization").is_none_or(|h| h != "Bearer sk-right") {
            let body = json!({"error": {"code": "invalid_api_key", "message": "Incorrect API key"}});
            return (axum::http::StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
        }
        upgrade.on_upgrade(|mut socket| async move {
            while let Some(Ok(Frame::Text(text))) = socket.recv().await {
                let body: Value = serde_json::from_str(text.as_str()).unwrap();
                let events = if body["input"][0]["type"] == "function_call_output" {
                    vec![
                        json!({"type": "response.output_item.done", "item": {"type": "message", "id": "m",
                            "content": [{"type": "output_text", "text": "Seen."}]}}),
                        json!({"type": "response.completed", "response": {"id": "r2"}}),
                    ]
                } else {
                    vec![
                        json!({"type": "response.output_item.done", "item": {"type": "function_call",
                            "call_id": "c1", "name": "pilot", "arguments": "{}"}}),
                        json!({"type": "response.completed", "response": {"id": "r1"}}),
                    ]
                };
                for event in events {
                    if socket.send(Frame::Text(event.to_string().into())).await.is_err() {
                        return;
                    }
                }
            }
        })
    }

    async fn served() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/responses", listener.local_addr().unwrap());
        let app = axum::Router::new().route("/v1/responses", axum::routing::get(stand_in));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// Sends the engine's lines and reads the engine's answers, over pipes.
    async fn talk(key: &'static str) -> (tokio::io::DuplexStream, tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) {
        let url = served().await;
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (answers, heard) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move { run(&url, key, None, theirs, answers).await });
        (ours, BufReader::new(heard).lines())
    }

    async fn heard(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await.expect("answered");
        serde_json::from_str(&line.unwrap().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_whole_turn_with_a_tool_runs_over_a_real_socket() {
        let (mut ask, mut lines) = talk("sk-right").await;
        tell(&mut ask, &json!({"id": 3, "method": "thread/start", "params": {}})).await.unwrap();
        assert_eq!(heard(&mut lines).await["result"]["modelProvider"], "openai");
        tell(&mut ask, &json!({"id": 4, "method": "turn/start", "params": {"input": [{"type": "text", "text": "go"}]}})).await.unwrap();
        assert!(heard(&mut lines).await["result"]["turn"]["id"].is_string());
        let call = loop {
            let said = heard(&mut lines).await;
            if said["method"] == "item/tool/call" {
                break said;
            }
        };
        tell(&mut ask, &json!({"id": call["id"], "result": {"success": true, "contentItems": []}})).await.unwrap();
        let mut said_words = false;
        loop {
            let said = heard(&mut lines).await;
            said_words |= said["params"]["item"]["text"] == "Seen.";
            if said["method"] == "turn/completed" {
                assert_eq!(said["params"]["turn"]["status"], "completed");
                break;
            }
        }
        assert!(said_words);
    }

    #[tokio::test]
    async fn a_refused_key_fails_the_thread_so_the_plan_can_take_over() {
        let (mut ask, mut lines) = talk("sk-wrong").await;
        tell(&mut ask, &json!({"id": 3, "method": "thread/start", "params": {}})).await.unwrap();
        assert_eq!(heard(&mut lines).await["error"]["message"], "Incorrect API key");
    }
}
