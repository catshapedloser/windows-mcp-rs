//! Optional static hub route for a trusted SSH stream-local forward. The only
//! permitted name is a short sibling of the hub's private nodes file. Existing
//! HTTP(S) routes keep their auth, schema and persistent connection pools.
use serde_json::Value;
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};
pub const PREFIX: &str = "pilot+unix://";

fn peer_path(nodes: &Path, endpoint: &str) -> Result<PathBuf, &'static str> {
    let id = endpoint.strip_prefix(PREFIX).ok_or("Unknown transport")?;
    if id.is_empty()
        || id.len() > 48
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err("Invalid local route name");
    }
    let dir = nodes.parent().ok_or("Missing peer directory")?;
    Ok(dir.join(format!("{id}.rpc")))
}

async fn send_one(nodes: &Path, endpoint: &str, body: Value) -> Result<Value, &'static str> {
    let path = peer_path(nodes, endpoint)?;
    let dir = path
        .parent()
        .ok_or("No socket directory")?
        .symlink_metadata()
        .map_err(|_| "Cannot read socket directory")?;
    let file = path
        .symlink_metadata()
        .map_err(|_| "Peer is not connected")?;
    if !dir.is_dir()
        || dir.uid() != super::socket::uid()
        || dir.mode() & 0o077 != 0
        || file.uid() != dir.uid()
        || !file.file_type().is_socket()
        || file.mode() & 0o077 != 0
    {
        return Err("Use a private, owner-only socket and directory");
    }
    let socket = UnixStream::connect(path)
        .await
        .map_err(|_| "Peer connection failed")?;
    if socket.peer_cred().map(|p| p.uid()).ok() != Some(dir.uid()) {
        return Err("Unexpected socket owner");
    }
    let mut socket = BufReader::new(socket);
    let mut serialized = serde_json::to_vec(&body).map_err(|_| "Cannot encode request")?;
    if serialized.len() >= 16 * 1024 * 1024 {
        return Err("Request too large");
    }
    serialized.push(b'\n');
    let result = socket.get_mut().write_all(&serialized).await;
    crate::vision_ring::zeroize_slice(&mut serialized);
    result.map_err(|_| "Request interrupted. Check target before retrying")?;
    let mut data = Vec::new();
    socket
        .take(64 * 1024 * 1024)
        .read_until(b'\n', &mut data)
        .await
        .map_err(|_| "Connection lost. Check target before retrying")?;
    if data.last() != Some(&b'\n') {
        return Err("Incomplete reply. Check target before retrying");
    }
    let reply = serde_json::from_slice::<Value>(&data);
    crate::vision_ring::zeroize_slice(&mut data);
    let response = reply.map_err(|_| "Invalid peer response")?;
    if response["jsonrpc"] != "2.0" || response["id"] != body["id"] {
        return Err("Unexpected response ID");
    }
    Ok(response)
}
pub async fn call(
    nodes: &Path,
    endpoint: &str,
    body: Value,
    timeout: Duration,
) -> Result<Value, &'static str> {
    // Unix relay requests use fresh sockets. Carry the originating client
    // outside tool arguments so snapshot references remain agent-specific.
    let mut body = body;
    if let (Some(who), Some(map)) = (crate::client::current(), body.as_object_mut()) {
        map.insert("pilotSession".into(), Value::String(who.id.clone()));
    }
    // A disconnect after dispatch is ambiguous. Never retry a mutation here.
    tokio::time::timeout(timeout, send_one(nodes, endpoint, body))
        .await
        .map_err(|_| "Peer timed out. Check target before retrying")?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_socket_stays_inside_the_private_directory() {
        let file = Path::new("/local/peers/hub-nodes.json");
        assert_eq!(
            peer_path(file, "pilot+unix://mini").unwrap(),
            Path::new("/local/peers/mini.rpc")
        );
        for id in [
            "",
            "../work",
            "/run/socket",
            "x?",
            "host:11",
            "ssh@x",
            "a/b",
            "one%2Ftwo",
        ] {
            assert!(peer_path(file, &format!("{PREFIX}{id}")).is_err());
        }
    }
}

/// The transport owns the lifetime of this local-only spoke. A fresh nonce
/// binds its Unix sockets to this session. The peer never opens a TCP port.
pub fn session(id: &str) -> Result<(), String> {
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid session".into());
    }
    let runtime = PathBuf::from(format!("/tmp/cpp-{id}"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&runtime)
        .map_err(|_| "socket path already in use")?;
    // With Pilot running here its app serves the calls, with the access it already has.
    if let Some(app) = super::linked::running_app() {
        let served = super::linked::relay(&runtime, app);
        clear_runtime(&runtime);
        return served;
    }
    let exe = std::env::current_exe().map_err(|_| "no peer executable")?;
    // Nothing is ever written inside a signed app.
    let state = if exe.to_string_lossy().contains(".app/Contents/") {
        PathBuf::from(std::env::var_os("HOME").ok_or("no home folder")?)
            .join("Library/Application Support/CircuitPaw Pilot/peer")
    } else {
        exe.parent().ok_or("no peer directory")?.join("state")
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&state)
        .map_err(|_| "no state directory")?;
    let meta = state
        .symlink_metadata()
        .map_err(|_| "cannot read state directory")?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != super::socket::uid() {
        return Err("peer state must be private".into());
    }
    let conf = runtime.join("config.toml");
    fs::write(&conf,"[server]\nhost='127.0.0.1'\nport=8010\n[rust]\nbackground=true\noverlay=true\ntakeover_on_input=false\n").map_err(|_|"cannot prepare session")?;
    // Process is still single threaded. No state is shared with another spoke.
    std::env::set_var("PILOT_DESKTOP", "1");
    std::env::set_var("PILOT_STATE_DIR", &state);
    std::env::set_var("PILOT_SOCKET", runtime.join("peer.sock"));
    std::env::set_var("MAC_MCP_OVERLAY_SOCK", runtime.join("overlay.sock"));
    std::env::set_var("PILOT_PEER_SESSION", &runtime);
    let mut cfg = crate::config::Config::load_args(vec!["peer".into()], conf)?;
    cfg.dir = state;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|_| "no runtime")?;
    crate::run_engine(rt, cfg, crate::Front::LocalOnly);
    Ok(())
}

pub fn lifetime(st: std::sync::Arc<crate::AppState>) {
    let old = st.clone();
    std::thread::spawn(move || leave_when_replaced(&old));
    std::thread::spawn(move || {
        use std::io::{self, BufRead, Write};
        println!("PILOT_READY {}", env!("CARGO_PKG_VERSION"));
        let _ = io::stdout().flush();
        let input = io::stdin();
        for cmd in input.lock().lines() {
            match cmd.as_deref() {
                Ok("stop") => super::stop(&st, false),
                Ok("pause") => super::stop(&st, true),
                Ok("resume") => super::resume(&st),
                Ok("close") | Err(_) => break,
                _ => continue,
            }
        }
        leave(&st);
    });
}

fn leave(st: &std::sync::Arc<crate::AppState>) -> ! {
    super::reviews::leave();
    super::stop(st, false);
    if let Some(root) = std::env::var_os("PILOT_PEER_SESSION").map(PathBuf::from) {
        clear_runtime(&root);
    }
    std::process::exit(0);
}

fn clear_runtime(root: &Path) {
    if root.parent() == Some(Path::new("/tmp"))
        && root
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("cpp-"))
    {
        for file in ["peer.rpc", "peer.sock", "config.toml"] {
            let _ = std::fs::remove_file(root.join(file));
        }
        let _ = std::fs::remove_dir(root);
    }
}

pub(super) fn engine_file() -> Option<(u64, u64, u64)> {
    let meta = std::fs::metadata(std::env::current_exe().ok()?).ok()?;
    Some((meta.dev(), meta.ino(), meta.len()))
}

/// An update replaces this engine's file. Leave between calls, so the other
/// computer reconnects to the new one.
fn leave_when_replaced(st: &std::sync::Arc<crate::AppState>) {
    let Some(mine) = engine_file() else { return };
    let mut seen = None;
    loop {
        std::thread::sleep(Duration::from_secs(5));
        // The same twice over, so a file still being copied does not count.
        let now = engine_file();
        if now == seen && now.is_some_and(|now| now != mine) && crate::awake::idle() {
            leave(st);
        }
        seen = now;
    }
}

