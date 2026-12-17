//! Calls from a linked Mac, served by the Pilot already running on this one.
//!
//! macOS gives screen access to the running app and not to a process ssh started,
//! so the peer session only carries lines between the tunnel and the app. The app
//! treats such a connection as linked: it reaches no further computer, and the
//! other Mac's Stop cuts its calls without lifting a Stop made here.

use crate::control::{AgentControl, RunState};
use crate::interrupt::{self, AbortFlag, AbortReason};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;

/// First line of a connection the peer session carries.
pub(super) const HELLO: &str = "pilot/linked";
/// The other Mac pressed Stop: cut the linked calls in flight.
pub(super) const CUT: &str = "pilot/cut";

static FLYING: AtomicUsize = AtomicUsize::new(0);

/// Held while a linked call runs.
pub(super) struct Flying;
impl Flying {
    pub(super) fn start() -> Self {
        FLYING.fetch_add(1, Ordering::SeqCst);
        Flying
    }
}
impl Drop for Flying {
    fn drop(&mut self) {
        FLYING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Input watches the same flag as Stop. It is lifted again once the linked calls
/// have ended, unless something here raised a Stop in the meantime.
pub(super) async fn cut(st: &crate::AppState) {
    lift_after(interrupt::global(), &st.control, &FLYING).await
}

async fn lift_after(flag: &AbortFlag, control: &AgentControl, flying: &AtomicUsize) {
    if flying.load(Ordering::SeqCst) == 0 || flag.is_aborted() {
        return;
    }
    flag.trigger_abort(AbortReason::Manual);
    let ours = flag.generation();
    for _ in 0..200 {
        if flying.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if flag.generation() == ours && control.state() == RunState::Running {
        flag.resume();
    }
}

/// The local socket of the Pilot running here, when it answers.
pub(super) fn running_app() -> Option<PathBuf> {
    let path = super::stdio::rpc_path(&super::stdio::default_ui_path().ok()?);
    super::stdio::private_socket(&path).ok()?;
    Some(path)
}

/// What the other Mac last asked of this link.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Link {
    Open,
    /// It pressed Stop or Pause. Nothing is passed on until it resumes.
    Held,
    Closed,
}

impl Link {
    fn after(self, command: &str) -> Self {
        match (self, command) {
            (Link::Closed, _) | (_, "close") => Link::Closed,
            (_, "stop" | "pause") => Link::Held,
            (_, "resume") => Link::Open,
            (same, _) => same,
        }
    }
}

/// Serve the tunnel's socket by passing each connection to the app. Returns when
/// the other Mac closes the link, the app goes away or an update replaces it.
pub(super) fn relay(runtime: &Path, app: PathBuf) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "no runtime")?;
    let socket = runtime.join("peer.rpc");
    rt.block_on(async move {
        let (listener, owner) =
            super::socket::private_listener(&socket).map_err(|_| "cannot open the link socket")?;
        println!("PILOT_READY {}", env!("CARGO_PKG_VERSION"));
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let (link, _) = watch::channel(Link::Open);
        let mut commands = stdin_lines();
        let engine = super::mesh::engine_file();
        let mut seen = engine;
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    if stream.peer_cred().map(|p| p.uid()).ok() != Some(owner) {
                        continue;
                    }
                    let state = *link.borrow();
                    match state {
                        Link::Open => {
                            let Ok(server) = UnixStream::connect(&app).await else { return Ok(()) };
                            tokio::spawn(carry(stream, server, link.subscribe()));
                        }
                        _ => { tokio::spawn(refuse(stream)); }
                    }
                }
                command = commands.recv() => {
                    let was = *link.borrow();
                    let now = was.after(command.as_deref().unwrap_or("close"));
                    if now != was {
                        // Tell the app before the connections drop.
                        if now != Link::Open {
                            send_cut(&app).await;
                        }
                        link.send_replace(now);
                    }
                    if now == Link::Closed {
                        return Ok(());
                    }
                }
                _ = tick.tick() => {
                    let now = super::mesh::engine_file();
                    if now != engine && now == seen && link.receiver_count() == 0 {
                        return Ok(());
                    }
                    seen = now;
                }
            }
        }
    })
}

/// The peer session's commands arrive on the pipe ssh holds open.
fn stdin_lines() -> tokio::sync::mpsc::Receiver<String> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn line(method: &str) -> Vec<u8> {
    let mut data = json!({"jsonrpc": "2.0", "method": method}).to_string().into_bytes();
    data.push(b'\n');
    data
}

async fn send_cut(app: &Path) {
    let Ok(mut server) = UnixStream::connect(app).await else { return };
    let mut data = line(HELLO);
    data.extend(line(CUT));
    let _ = server.write_all(&data).await;
}

async fn carry(mut tunnel: UnixStream, mut app: UnixStream, mut link: watch::Receiver<Link>) {
    if app.write_all(&line(HELLO)).await.is_err() {
        return;
    }
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut tunnel, &mut app) => {}
        _ = link.wait_for(|state| *state != Link::Open) => {}
    }
}

async fn refuse(stream: UnixStream) {
    let mut stream = BufReader::new(stream);
    let mut request = Vec::new();
    if (&mut stream).take(16 * 1024 * 1024).read_until(b'\n', &mut request).await.is_err() {
        return;
    }
    let Ok(request) = serde_json::from_slice::<Value>(&request) else { return };
    let mut reply = json!({"jsonrpc": "2.0", "id": request["id"], "error": {
        "code": -32000, "message": "Stopped from the other Mac. Resume there first."}})
    .to_string()
    .into_bytes();
    reply.push(b'\n');
    let _ = stream.get_mut().write_all(&reply).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_resume_reopens_a_held_link() {
        let held = Link::Open.after("stop");
        assert_eq!(held, Link::Held);
        assert_eq!(held.after("anything else"), Link::Held);
        assert_eq!(held.after("resume"), Link::Open);
        assert_eq!(Link::Open.after("pause"), Link::Held);
        assert_eq!(held.after("close").after("resume"), Link::Closed);
    }

    #[tokio::test]
    async fn a_cut_lifts_its_own_stop_and_no_other() {
        let flag = AbortFlag::new();
        let control = AgentControl::new("halftone");
        let flying = AtomicUsize::new(1);
        let soon = Duration::from_millis(20);
        tokio::join!(lift_after(&flag, &control, &flying), async {
            tokio::time::sleep(soon).await;
            assert!(flag.is_aborted());
            flying.store(0, Ordering::SeqCst);
        });
        assert!(!flag.is_aborted());

        // A Stop raised here while the cut waits stays up.
        flying.store(1, Ordering::SeqCst);
        tokio::join!(lift_after(&flag, &control, &flying), async {
            tokio::time::sleep(soon).await;
            flag.trigger_abort(AbortReason::Manual);
            flying.store(0, Ordering::SeqCst);
        });
        assert!(flag.is_aborted());
    }

    #[tokio::test]
    async fn a_held_link_answers_instead_of_passing_the_call_on() {
        let (mut mac, here) = UnixStream::pair().unwrap();
        let serving = tokio::spawn(refuse(here));
        mac.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\"}\n").await.unwrap();
        let mut reply = String::new();
        mac.read_to_string(&mut reply).await.unwrap();
        serving.await.unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["id"], 7);
        assert!(reply["error"]["message"].as_str().unwrap().starts_with("Stopped"));
    }
}
