//! The Claude side of Pilot: the owner's own Claude Code sign in, run as one
//! long-lived session and translated to the engine's protocol.

mod translate;

pub use translate::offers;
use translate::{Out, Translator};

use crate::pilot::picker::BillingMode;
use crate::pilot::wallet;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Anything inherited here would change who pays, or carry this session's own
/// settings into the owner's. Only a key they saved for Pilot is added back.
const UNSET: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "PILOT_SOCKET",
    "PILOT_PARENT_PID",
    "PILOT_STATE_DIR",
    "PILOT_DESKTOP",
];

/// How long an empty credit balance is left alone before it is tried again.
const DRY: Duration = Duration::from_secs(6 * 3600);

/// Whether the API refused the saved key itself, or has no credit left on it.
fn key_cannot_pay(msg: &Value) -> bool {
    msg["type"] == "result"
        && msg["is_error"] == true
        && (matches!(msg["api_error_status"].as_u64(), Some(401 | 403))
            || msg["result"].as_str().is_some_and(|said| {
                let said = said.to_ascii_lowercase();
                said.contains("credit balance is too low") || said.contains("api usage limits")
            }))
}

/// One line to the app server.
async fn tell(to: &mut (impl AsyncWrite + Unpin), value: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    to.write_all(&bytes).await?;
    to.flush().await
}

/// What a session was started with, kept so it can be started again on the plan.
#[derive(Default)]
struct Session {
    system: String,
    model: String,
    effort: String,
    /// Settings sent since the start, and the words of the turn not yet answered.
    sent: Vec<Value>,
    on_credit: bool,
    billing: BillingMode,
    dry: Option<Instant>,
}

impl Session {
    fn start(&mut self, binary: &PathBuf, saved: fn() -> Option<String>) -> std::io::Result<Claude> {
        let key = match self.billing {
            BillingMode::Plan => None,
            BillingMode::Api => saved(),
            BillingMode::Auto => self.dry.is_none_or(|since| since.elapsed() > DRY).then(saved).flatten(),
        };
        self.on_credit = key.is_some();
        start(binary, &self.system, &self.model, &self.effort, key.as_deref())
    }

    fn answered(&mut self) {
        self.sent.retain(|v| v["type"] != "user");
    }
}

async fn send(claude: &mut Claude, value: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    claude.input.write_all(&bytes).await?;
    claude.input.flush().await
}

struct Claude {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

fn start(binary: &PathBuf, system: &str, model: &str, effort: &str, key: Option<&str>) -> std::io::Result<Claude> {
    let mut command = Command::new(binary);
    command.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{"pilot":{"type":"sdk","name":"pilot"}}}"#,
        // Pilot's tools only: none of Claude Code's own, and none of the
        // owner's settings, hooks or plugins.
        "--tools",
        "",
        "--allowedTools",
        "mcp__pilot__*",
        "--setting-sources",
        "",
        "--no-session-persistence",
    ]);
    command.args(["--model", model, "--effort", effort, "--system-prompt", system]);
    for key in UNSET {
        command.env_remove(key);
    }
    command.env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
    // Pilot's few tools are all sent up front: looking one up costs a request.
    command.env("ENABLE_TOOL_SEARCH", "false");
    if let Some(key) = key {
        command.env("ANTHROPIC_API_KEY", key);
        // On a key the cache lasts 5 minutes unless asked for an hour, and
        // Pilot is often quiet longer than that between requests.
        command.env("ENABLE_PROMPT_CACHING_1H", "1");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let lost = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
    let input = child.stdin.take().ok_or_else(lost)?;
    let output = BufReader::new(child.stdout.take().ok_or_else(lost)?).lines();
    Ok(Claude { child, input, output })
}

async fn line(claude: &mut Option<Claude>) -> std::io::Result<Option<String>> {
    match claude {
        Some(c) => c.output.next_line().await,
        None => std::future::pending().await,
    }
}

/// Runs until the engine hangs up or Claude Code exits.
pub async fn serve(binary: PathBuf, billing: BillingMode) -> std::io::Result<()> {
    run(
        binary,
        tokio::io::stdin(),
        tokio::io::stdout(),
        || wallet::saved(wallet::CLAUDE),
        billing,
    )
    .await
}

/// Where the models Claude Code last reported are kept: names and efforts, nothing else.
fn models_file() -> PathBuf {
    crate::config::config_dir().join("claude-models.json")
}

fn known_models() -> Vec<Value> {
    std::fs::read(models_file()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn keep_models(list: &[Value]) {
    let file = models_file();
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let _ = std::fs::write(file, Value::Array(list.to_vec()).to_string());
}

async fn run(
    binary: PathBuf,
    asked: impl AsyncRead + Unpin,
    mut answers: impl AsyncWrite + Unpin,
    saved: fn() -> Option<String>,
    billing: BillingMode,
) -> std::io::Result<()> {
    let mut engine = BufReader::new(asked).lines();
    let mut translator = Translator::new().known(known_models());
    let mut claude: Option<Claude> = None;
    let mut session = Session { billing, ..Session::default() };
    loop {
        let out = tokio::select! {
            said = engine.next_line() => match said? {
                Some(said) => serde_json::from_str(&said).map(|v| translator.engine(v)).unwrap_or_default(),
                None => break,
            },
            said = line(&mut claude) => match said? {
                Some(said) => {
                    let msg: Value = serde_json::from_str(&said).unwrap_or_default();
                    // In Auto mode only, if the API key cannot pay, ask again on the plan.
                    // In explicit API mode, surface the refusal cleanly instead of falling back to an absent plan.
                    if session.billing == BillingMode::Auto && session.on_credit && key_cannot_pay(&msg) {
                        session.dry = Some(Instant::now());
                        let mut again = session.start(&binary, saved)?;
                        for value in &session.sent {
                            send(&mut again, value).await?;
                        }
                        claude = Some(again);
                        tell(&mut answers, &json!({"method": "pilot/wallet/updated", "params": {"credit": false}})).await?;
                        continue;
                    }
                    if msg["type"] == "result" {
                        session.answered();
                    }
                    translator.cli(msg)
                }
                None => break,
            },
        };
        for item in out {
            match item {
                Out::Engine(mut value) => {
                    // The thread's opening says who is paying for it.
                    if value["result"]["thread"].is_object() {
                        value["result"]["credit"] = session.on_credit.into();
                    }
                    tell(&mut answers, &value).await?;
                }
                Out::Cli(value) => {
                    if let Some(c) = &mut claude {
                        send(c, &value).await?;
                    }
                    if value["type"] == "user" || value["type"] == "control_request" {
                        session.sent.push(value);
                    }
                }
                Out::Models(list) => keep_models(&list),
                Out::Launch { system, model, effort } => {
                    let was = claude.is_some().then_some(session.on_credit);
                    session = Session {
                        system,
                        model,
                        effort,
                        billing,
                        dry: session.dry,
                        ..Session::default()
                    };
                    claude = Some(session.start(&binary, saved)?);
                    // A key that is tried again, or was just saved, changes who pays.
                    if was.is_some_and(|was| was != session.on_credit) {
                        tell(&mut answers, &json!({"method": "pilot/wallet/updated", "params": {"credit": session.on_credit}})).await?;
                    }
                }
            }
        }
    }
    if let Some(mut c) = claude {
        drop(c.input);
        if tokio::time::timeout(Duration::from_secs(1), c.child.wait())
            .await
            .is_err()
        {
            let _ = c.child.kill().await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_key_that_cannot_pay_moves_a_session_to_the_plan() {
        let said = |text: &str, bad: bool| json!({"type": "result", "is_error": bad, "result": text});
        assert!(key_cannot_pay(&said("Credit balance is too low", true)));
        assert!(key_cannot_pay(&said("API Error: 400 Your credit balance is too low to access the Anthropic API.", true)));
        assert!(!key_cannot_pay(&said("Claude usage limit reached", true)));
        assert!(key_cannot_pay(&said("You have reached your specified API usage limits.", true)));
        assert!(key_cannot_pay(&json!({"type": "result", "is_error": true, "result": "Forbidden", "api_error_status": 403})));
        assert!(!key_cannot_pay(&json!({"type": "result", "is_error": true, "result": "Overloaded", "api_error_status": 529})));
        assert!(!key_cannot_pay(&said("Your credit balance is too low", false)));
    }

    /// A stand in for Claude Code whose API key is refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_the_key_cannot_pay_for_is_answered_on_the_plan() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pilot-wallet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("claude");
        std::fs::write(&fake, r#"#!/bin/sh
while read -r line; do
  case "$line" in
    *'"type":"user"'*)
      if [ -n "$ANTHROPIC_API_KEY" ]; then
        echo '{"type":"result","subtype":"success","is_error":true,"api_error_status":401,"result":"Invalid API key · Fix external API key"}'
      else
        printf '%s\n' "$line" | sed 's/^{/{"isReplay":true,/'
        echo '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
      fi;;
  esac
done
"#).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (mut ours, theirs) = tokio::io::duplex(1 << 16);
        let (reads, writes) = tokio::io::split(theirs);
        let running = tokio::spawn(run(fake, reads, writes, || Some("sk-ant-none".into()), BillingMode::Auto));
        for asked in [
            json!({"id": 1, "method": "thread/start", "params": {"dynamicTools": []}}),
            json!({"id": 2, "method": "turn/start", "params": {"input": [{"type": "text", "text": "go"}]}}),
        ] {
            ours.write_all(format!("{asked}\n").as_bytes()).await.unwrap();
        }
        let mut told = BufReader::new(ours).lines();
        let mut paying = Vec::new();
        let status = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let line = told.next_line().await.unwrap().expect("the engine hung up");
                let said: Value = serde_json::from_str(&line).unwrap();
                if said["result"]["thread"].is_object() {
                    paying.push(said["result"]["credit"].clone());
                }
                if said["method"] == "pilot/wallet/updated" {
                    paying.push(said["params"]["credit"].clone());
                }
                if said["method"] == "turn/completed" {
                    break said["params"]["turn"]["status"].clone();
                }
            }
        })
        .await
        .expect("the turn never finished");
        assert_eq!(status, "completed");
        assert_eq!(paying, [json!(true), json!(false)], "the key first, then the plan");
        running.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
