//! The Claude side of Pilot: the owner's own Claude Code sign in, run as one
//! long-lived session and translated to the engine's protocol.

mod translate;

pub use translate::offers;
use translate::{Out, Translator};

use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Anything here would move the session off the owner's plan, or carry this
/// session's own settings into theirs.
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

struct Claude {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

fn start(binary: &PathBuf, system: &str, model: &str, effort: &str) -> std::io::Result<Claude> {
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
pub async fn serve(binary: PathBuf) -> std::io::Result<()> {
    let mut engine = BufReader::new(tokio::io::stdin()).lines();
    let mut answers = tokio::io::stdout();
    let mut translator = Translator::new();
    let mut claude: Option<Claude> = None;
    loop {
        let out = tokio::select! {
            said = engine.next_line() => match said? {
                Some(said) => serde_json::from_str(&said).map(|v| translator.engine(v)).unwrap_or_default(),
                None => break,
            },
            said = line(&mut claude) => match said? {
                Some(said) => serde_json::from_str(&said).map(|v| translator.cli(v)).unwrap_or_default(),
                None => break,
            },
        };
        for item in out {
            match item {
                Out::Engine(value) => {
                    let mut bytes = serde_json::to_vec(&value)?;
                    bytes.push(b'\n');
                    answers.write_all(&bytes).await?;
                    answers.flush().await?;
                }
                Out::Cli(value) => {
                    if let Some(c) = &mut claude {
                        let mut bytes = serde_json::to_vec(&value)?;
                        bytes.push(b'\n');
                        c.input.write_all(&bytes).await?;
                        c.input.flush().await?;
                    }
                }
                Out::Launch { system, model, effort } => {
                    claude = Some(start(&binary, &system, &model, &effort)?);
                }
            }
        }
    }
    if let Some(mut c) = claude {
        drop(c.input);
        if tokio::time::timeout(std::time::Duration::from_secs(1), c.child.wait())
            .await
            .is_err()
        {
            let _ = c.child.kill().await;
        }
    }
    Ok(())
}
