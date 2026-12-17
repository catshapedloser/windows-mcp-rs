//! MCP for local clients. A tiny stdio relay reuses the running engine, its
//! foreground guards, frame cache and UI. Its only transport is the user's Unix
//! socket. No client token, secondary server, shell, or open TCP port is required.
#[path = "relay.rs"]
mod relay;
use super::socket::private_listener;
use crate::AppState;
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::Mutex,
    task::JoinSet,
};

pub fn rpc_path(path: &Path) -> PathBuf {
    path.with_extension("rpc")
}

pub fn bind(path: &Path, state: Arc<AppState>) -> io::Result<()> {
    let split = state.hub.is_some() && std::env::var_os("PILOT_DUAL").is_some();
    if split {
        listen(&path.with_extension("mesh"), state.clone(), false)?;
    }
    listen(&rpc_path(path), state, split)
}
fn listen(path: &Path, state: Arc<AppState>, local: bool) -> io::Result<()> {
    let (listener, uid) = private_listener(path)?;
    tokio::spawn(async move {
        let clients = Arc::new(tokio::sync::Semaphore::new(24));
        while let Ok((stream, _)) = listener.accept().await {
            if stream.peer_cred().map(|p| p.uid()).ok() != Some(uid) {
                continue;
            }
            let Ok(lease) = clients.clone().try_acquire_owned() else {
                continue;
            };
            let app = state.clone();
            tokio::spawn(async move {
                let _lease = lease;
                let (read, write) = stream.into_split();
                let _ = serve(read, write, app, local).await;
            });
        }
    });
    Ok(())
}

const LIMIT: u64 = 16 * 1024 * 1024;

/// The same server on this process's own input and output, for a machine with
/// no Pilot running: the agent that started it is its only client.
pub async fn pipes(state: Arc<AppState>) -> io::Result<()> {
    serve(tokio::io::stdin(), tokio::io::stdout(), state, false).await
}

async fn serve<R, W>(read: R, write: W, state: Arc<AppState>, local: bool) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut read = BufReader::new(read);
    let out = Arc::new(Mutex::new(write));
    let mut jobs = JoinSet::new();
    let connection = crate::client::Client::fresh();
    let peer = std::env::var_os("PILOT_PEER_SESSION").is_some();
    // Set when the first line says the peer session carries this connection.
    let mut linked = false;
    let mut first = true;
    let presence = super::presence::Presence::session();
    loop {
        while jobs.try_join_next().is_some() {}
        if jobs.len() >= 16 {
            jobs.join_next().await;
        }
        let mut line = Vec::with_capacity(1024);
        let n = (&mut read).take(LIMIT).read_until(b'\n', &mut line).await?;
        if n == 0 {
            break;
        }
        if n as u64 == LIMIT || line.last() != Some(&b'\n') {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let message = serde_json::from_slice::<serde_json::Value>(&line);
        crate::vision_ring::zeroize_slice(&mut line);
        let method = message.as_ref().ok().and_then(|m| m["method"].as_str());
        if std::mem::take(&mut first) && !peer && method == Some(super::linked::HELLO) {
            linked = true;
            connection.linked.store(true, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        if linked && method == Some(super::linked::CUT) {
            super::linked::cut(&state).await;
            continue;
        }
        let remote = peer || linked;
        // A linked call stays on this computer.
        let local = local || linked;
        let app = state.clone();
        let writer = out.clone();
        let session = if remote {
            message
                .as_ref()
                .ok()
                .and_then(|m| m.get("pilotSession"))
                .and_then(|v| v.as_str())
                .filter(|name| {
                    name.len() == 24
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                })
                .and_then(|name| state.sessions.lookup(&format!("mesh:{name}"), true))
        } else {
            None
        }
        .unwrap_or_else(|| connection.clone());
        if linked {
            session.linked.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let flying = linked.then(super::linked::Flying::start);
        let identity = message
            .as_ref()
            .ok()
            .filter(|m| !remote && m["method"] == "initialize")
            .map(|m| {
                (
                    presence.clone(),
                    m["params"]["clientInfo"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(64)
                        .collect::<String>(),
                )
            });
        jobs.spawn(crate::client::CURRENT.scope(session,async move{
            let _flying=flying;
            let mut session=None;
            let response=match message {
                Ok(msg)=>{
                    #[cfg(target_os="macos")]
                    if remote && msg["method"]=="circuitpaw/places" {
                        let answer=super::places::receive(&app,&msg);
                        let mut data=serde_json::to_vec(&answer).unwrap_or_default();
                        data.push(b'\n');
                        let _=tokio::time::timeout(std::time::Duration::from_secs(3),writer.lock().await.write_all(&data)).await;
                        crate::vision_ring::zeroize_slice(&mut data);
                        return
                    }
                    let init=msg["method"]=="initialize";
                    let mut reply=crate::mcp::handle_session(&app,msg,&mut session,local).await;
                    if init {
                        if let Some(v)=reply.as_mut().and_then(|v|v.get_mut("result")) {
                            if let Some((presence,name))=identity{
                                if name!="CircuitPaw Link Check"{presence.register(&name)}
                            }
                            v["_meta"]["nativeVersion"]=serde_json::json!(env!("CARGO_PKG_VERSION"));
                        }
                    }
                    reply
                },
                Err(_)=>Some(serde_json::json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}))
            };
            if let Some(sid)=session{
                app.sessions.remove(&sid);
            }
            if let Some(reply)=response{
                if let Ok(mut data)=serde_json::to_vec(&reply){
                    data.push(b'\n');
                    let mut writer=writer.lock().await;
                    let _=tokio::time::timeout(std::time::Duration::from_secs(10),async{
                        writer.write_all(&data).await?;
                        writer.flush().await
                    }).await;
                    crate::vision_ring::zeroize_slice(&mut data);
                }
            }
        }));
    }
    drop(presence);
    while jobs.join_next().await.is_some() {}
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn default_ui_path() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("PILOT_SOCKET") {
        return Ok(path.into());
    }
    let home = std::env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?;
    Ok(PathBuf::from(home).join("Library/Application Support/CircuitPaw Pilot/live.sock"))
}
#[cfg(target_os = "linux")]
pub fn default_ui_path() -> io::Result<PathBuf> {
    Ok(crate::config::config_dir().join("live.sock"))
}

/// Connect to a socket only this user can have made.
pub(super) fn private_socket(path: &Path) -> io::Result<std::os::unix::net::UnixStream> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let dir = path
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .symlink_metadata()?;
    let sock = path.symlink_metadata()?;
    if !dir.is_dir()
        || dir.mode() & 0o077 != 0
        || !sock.file_type().is_socket()
        || sock.uid() != dir.uid()
        || sock.mode() & 0o077 != 0
        || sock.uid() != super::socket::uid()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    std::os::unix::net::UnixStream::connect(path)
}

/// What became of a `--stdio` start.
pub enum Relayed {
    /// A running Pilot served the agent until it left.
    Done,
    /// Nothing is running here, so this process has to serve the agent itself.
    NoServer,
}

pub fn run(fleet: bool) -> io::Result<Relayed> {
    let path = std::env::var_os("PILOT_SOCKET")
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(default_ui_path)?;
    let path = if fleet {
        path.with_extension("mesh")
    } else {
        rpc_path(&path)
    };
    let connect = || private_socket(&path);
    let stream = match connect() {
        Ok(stream) => stream,
        #[cfg(target_os = "macos")]
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) && std::env::var_os("PILOT_SOCKET").is_none() =>
        {
            let exe = std::env::current_exe()?;
            let app = exe
                .ancestors()
                .nth(3)
                .filter(|p| p.extension() == Some(std::ffi::OsStr::new("app")))
                .ok_or(e)?;
            let opened = std::process::Command::new("/usr/bin/open")
                .arg("-g")
                .arg(app)
                .status()?;
            if !opened.success() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                if let Ok(s) = connect() {
                    break s;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
        #[cfg(target_os = "linux")]
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) && !fleet
                && std::env::var_os("PILOT_SOCKET").is_none() =>
        {
            return Ok(Relayed::NoServer)
        }
        Err(e) => return Err(e),
    };
    relay::run(stream, connect).map(|()| Relayed::Done)
}
