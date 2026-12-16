//! An Agent Client Protocol agent (Antigravity for Gemini) run as one
//! long-lived session and translated to the engine's protocol. The agent
//! reaches Pilot's tools through a tiny relay it starts itself.

mod translate;

pub use translate::offers;
use translate::{Out, Translator};

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

/// This session's own settings must not reach the agent.
const UNSET: &[&str] = &["PILOT_SOCKET", "PILOT_PARENT_PID", "PILOT_STATE_DIR", "PILOT_DESKTOP"];

struct Agent {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

fn start(binary: &PathBuf, args: &[String]) -> std::io::Result<Agent> {
    let mut command = Command::new(binary);
    command.args(args);
    for key in UNSET {
        command.env_remove(key);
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
    Ok(Agent { child, input, output })
}

async fn line(agent: &mut Option<Agent>) -> std::io::Result<Option<String>> {
    match agent {
        Some(a) => a.output.next_line().await,
        None => std::future::pending().await,
    }
}

async fn send(to: &mut (impl AsyncWriteExt + Unpin), value: &serde_json::Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    to.write_all(&bytes).await?;
    to.flush().await
}

/// The socket the relay calls back on, in a folder only the owner can open.
struct Door {
    folder: PathBuf,
    path: PathBuf,
}

impl Door {
    fn new() -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let folder = std::env::temp_dir().join(format!("pilot-acp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let path = folder.join("tools.sock");
        Ok(Self { folder, path })
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Set PILOT_ACP_TRACE to a file to keep the start of every message, which is
/// how a model's tool calls get looked at. Off unless asked for.
fn trace(file: &mut Option<std::fs::File>, from: &str, said: &str) {
    use std::io::Write;
    if let Some(file) = file {
        let start: String = said.chars().take(700).collect();
        let _ = writeln!(file, "{from} {start}");
    }
}

/// Runs until the engine hangs up or the agent exits.
pub async fn serve(binary: PathBuf, args: Vec<String>) -> std::io::Result<()> {
    let door = Door::new()?;
    let listener = UnixListener::bind(&door.path)?;
    let tool_server = serde_json::json!({"name": "pilot", "command": std::env::current_exe()?,
        "args": ["--acp-tools", &door.path], "env": []});
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    let mut translator = Translator::new(cwd, tool_server);
    let mut engine = BufReader::new(tokio::io::stdin()).lines();
    let mut answers = tokio::io::stdout();
    let mut agent: Option<Agent> = None;
    let mut connections: HashMap<u64, OwnedWriteHalf> = HashMap::new();
    let mut opened = 0;
    let (asked, mut asks) = mpsc::channel::<(u64, String)>(16);
    let mut traced = std::env::var_os("PILOT_ACP_TRACE")
        .and_then(|path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok());
    loop {
        let out = tokio::select! {
            said = engine.next_line() => match said? {
                Some(said) => {
                    trace(&mut traced, "engine", &said);
                    serde_json::from_str(&said).map(|v| translator.engine(v)).unwrap_or_default()
                }
                None => break,
            },
            said = line(&mut agent) => match said? {
                Some(said) => {
                    trace(&mut traced, "agent", &said);
                    serde_json::from_str(&said).map(|v| translator.agent(v)).unwrap_or_default()
                }
                None => break,
            },
            connected = listener.accept() => {
                let (read, write) = connected?.0.into_split();
                opened += 1;
                let (conn, asked) = (opened, asked.clone());
                connections.insert(conn, write);
                tokio::spawn(async move {
                    let mut lines = BufReader::new(read).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if asked.send((conn, line)).await.is_err() { break }
                    }
                });
                continue;
            },
            Some((conn, said)) = asks.recv() => {
                serde_json::from_str(&said).map(|v| translator.tool_server(conn, v)).unwrap_or_default()
            },
        };
        for item in out {
            match item {
                Out::Engine(value) => {
                    if value["method"] == "item/tool/call" {
                        let (tool, arguments) = (&value["params"]["tool"], &value["params"]["arguments"]);
                        trace(&mut traced, "call", &format!("{tool} {arguments}"));
                    }
                    send(&mut answers, &value).await?
                }
                Out::Agent(value) => {
                    if let Some(a) = &mut agent {
                        send(&mut a.input, &value).await?;
                    }
                }
                Out::Tools(conn, value) => {
                    // A relay that has gone away is not a reason to stop.
                    if let Some(to) = connections.get_mut(&conn) {
                        if send(to, &value).await.is_err() {
                            connections.remove(&conn);
                        }
                    }
                }
                Out::Launch => agent = Some(start(&binary, &args)?),
            }
        }
    }
    if let Some(mut a) = agent {
        drop(a.input);
        if tokio::time::timeout(std::time::Duration::from_secs(1), a.child.wait())
            .await
            .is_err()
        {
            let _ = a.child.kill().await;
        }
    }
    Ok(())
}

/// What the agent starts as its tool server: a pipe back to `serve`.
pub fn relay(socket: &str) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    let mut forward = stream.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut forward);
        let _ = forward.shutdown(std::net::Shutdown::Both);
    });
    let mut back = stream;
    let mut out = std::io::stdout().lock();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = back.read(&mut buffer)?;
        if n == 0 {
            return Ok(());
        }
        out.write_all(&buffer[..n])?;
        out.flush()?;
    }
}
