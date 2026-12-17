//! Local UI transport. The companion never gets MCP bearer credentials.
//! The containing directory is private. Only the current uid may connect.
use super::*;
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};
// A normal click should never pay for extra accessibility lookups merely
// because the desktop companion is running. The lease follows the socket.
#[cfg(target_os = "macos")]
static FOLLOWERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(target_os = "macos")]
pub fn follows_actions() -> bool {
    FOLLOWERS.load(std::sync::atomic::Ordering::Relaxed) > 0
}
#[cfg(target_os = "macos")]
struct FollowLease;
#[cfg(target_os = "macos")]
impl FollowLease {
    fn begin() -> Self {
        FOLLOWERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self
    }
}
#[cfg(target_os = "macos")]
impl Drop for FollowLease {
    fn drop(&mut self) {
        FOLLOWERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn uid() -> u32 {
    extern "C" {
        fn geteuid() -> u32;
    }
    // The OS owns this process credential. No pointer arguments.
    unsafe { geteuid() }
}

pub(super) fn private_listener(path: &std::path::Path) -> io::Result<(UnixListener, u32)> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Pilot directory must be private",
        ));
    }
    if let Ok(existing) = path.symlink_metadata() {
        if !existing.file_type().is_socket() || existing.uid() != meta.uid() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        match std::os::unix::net::UnixStream::connect(&path) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(&path)?,
            _ => return Err(io::ErrorKind::AddrInUse.into()),
        }
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, meta.uid()))
}

pub fn bind(path: PathBuf, st: Arc<AppState>) -> io::Result<()> {
    let (listener, owner) = private_listener(&path)?;
    super::stdio::bind(&path, st.clone())?;
    tokio::spawn(async move {
        let capacity = Arc::new(tokio::sync::Semaphore::new(8));
        while let Ok((socket, _)) = listener.accept().await {
            if socket.peer_cred().map(|p| p.uid()).ok() != Some(owner) {
                continue;
            }
            let Ok(lease) = capacity.clone().try_acquire_owned() else {
                continue;
            };
            let state = st.clone();
            tokio::spawn(async move {
                let _permit = lease;
                let _ = connection(socket, state).await;
            });
        }
    });
    Ok(())
}

async fn connection(socket: UnixStream, st: Arc<AppState>) -> io::Result<()> {
    let (mut read, mut write) = socket.into_split();
    let mut events = subscribe();
    let (output, mut replies) = tokio::sync::mpsc::channel::<(u64, Value)>(16);
    let mut session = Session::new(output);
    let mut data = Vec::with_capacity(2048);
    let mut buf = [0u8; 2048];
    let mut demand = None;
    let mut last = st.control.state();
    #[cfg(target_os = "macos")]
    let (display, mut panels) = tokio::sync::mpsc::channel::<guides::Presentation>(24);
    #[cfg(target_os = "macos")]
    let mut waiting =
        std::collections::HashMap::<u64, tokio::sync::oneshot::Sender<Result<Value, String>>>::new(
        );
    #[cfg(target_os = "macos")]
    let mut owns_display = false;
    #[cfg(target_os = "macos")]
    let mut follow: Option<FollowLease> = None;
    #[cfg(target_os = "macos")]
    let mut online = super::presence::Watch::new();
    let mut observe = tokio::time::interval(Duration::from_millis(100));
    let hello = json!({"phase":"hello","version":env!("CARGO_PKG_VERSION"),"detail":last.as_str()});
    #[cfg(target_os = "macos")]
    let hello = {
        let mut info = hello;
        info["availability"] = availability::status(availability::current());
        info["accessibility"] = json!(crate::mac::ax::trusted());
        info["screen"] = json!(unsafe { crate::mac::ffi::CGPreflightScreenCaptureAccess() });
        info
    };
    write.write_all(format!("{hello}\n").as_bytes()).await?;
    loop {
        tokio::select! {
            n=read.read(&mut buf)=>{
                let n=n?;
                if n==0{break;}
                for b in &buf[..n]{
                    if *b!=b'\n' {
                        if data.len()>=8192{return Err(io::ErrorKind::InvalidData.into());}
                        data.push(*b);
                        continue;
                    }
                    if let Ok(v)=serde_json::from_slice::<Value>(&data){
                        #[cfg(target_os="macos")]
                        if v["kind"]=="companion"{
                            let ok=guides::register(display.clone());
                            owns_display=ok;
                            let mut ack=json!({"phase":"companion","accepted":ok});
                            if ok {ack["live"]=online.packet()["live"].take()}
                            write.write_all(format!("{ack}\n").as_bytes()).await?;
                        }
                        #[cfg(target_os="macos")]
                        if v["kind"]=="focus_events" && owns_display {
                            if v["on"] == true {
                                follow.get_or_insert_with(FollowLease::begin);
                            } else {
                                follow.take();
                            }
                        }
                        #[cfg(target_os="macos")]
                        if v["kind"]=="painted"{
                            if let Some(channel)=v["nonce"].as_u64().and_then(|id|waiting.remove(&id)){
                                let result=Some(&v).filter(|v|v["visible"]==true&&v["drawn"].is_u64())
                                   .cloned().ok_or_else(||"Pilot controls are hidden or the target is unavailable".to_owned());
                                let _=channel.send(result);
                            }
                        }
                        #[cfg(target_os="macos")]
                        if !owns_display && matches!(v["kind"].as_str(),Some("codex"|"codex_review"|"feedback"|"preference"|"catalog"|"ask_held")){return Err(io::ErrorKind::PermissionDenied.into());}
                        if v["kind"]=="refresh_peers" {
                            if let Some(hub)=st.hub.clone(){
                                tokio::spawn(async move{hub.refresh_local_links(Duration::from_secs(3)).await;});
                            }
                        }else if v["kind"]=="access_status" {
                            #[cfg(target_os="macos")]
                            if owns_display {
                                let r=json!({"phase":"access_status","screen":unsafe{crate::mac::ffi::CGPreflightScreenCaptureAccess()},"accessibility":crate::mac::ax::trusted()});
                                write.write_all(format!("{r}\n").as_bytes()).await?;
                            }
                        }else if v["kind"]=="check_desktop" {
                            let mut packet=availability::status(availability::current());
                            packet["phase"]=json!("availability");
                            write.write_all(format!("{packet}\n").as_bytes()).await?;
                        }else if v["kind"]=="stats" {
                            let h=crate::vision_ring::hardware_status();
                            let meta=crate::vision_ring::global_ring().latest_meta();
                            let stats=json!({"phase":"stats","screen_active":h.sck_active,"capture_fps":h.sck_fps,
                                "frames":h.sck_frames,"metal":h.metal_diff_ready,
                                "dirty_tiles":crate::vision_ring::global_ring().recent_dirty_tile_count(),
                                "protected":crate::vision_ring::global_ring().is_privacy_blanked(),
                                "retention_off":crate::privacy::global().is_zero_retention(),
                                "sequence":meta.as_ref().map(|m|m.seq),
                                "monitor":interrupt::global().is_event_tap_active()});
                            tokio::time::timeout(Duration::from_millis(500),write.write_all(format!("{stats}\n").as_bytes())).await??;
                        }else if v["kind"]=="observe"{
                            let permit=!cfg!(target_os="macos") || availability::current()==availability::Console::Ready;
                            demand=if v["on"]==true && permit {Some(crate::vision_ring::global_ring().acquire_live())}else{None};
                            emit(json!({"phase":"observation","active":demand.is_some()}));
                        }else{
                            #[cfg(not(target_os="macos"))]
                            let owns_display=false;
                            session.input(&st,v,owns_display);
                        }
                    }
                    crate::vision_ring::zeroize_slice(&mut data);
                    data.clear();
                }
            }
            Some(mark)=async {
                #[cfg(target_os="macos")]
                {panels.recv().await}
                #[cfg(not(target_os="macos"))]
                {std::future::pending::<Option<()>>().await}
            }=>{
                #[cfg(target_os="macos")]
                {
                    waiting.retain(|_,r|!r.is_closed());
                    if mark.reply.as_ref().is_some_and(|r|r.is_closed()){continue}
                    if let Some(sender)=mark.reply {waiting.insert(mark.nonce,sender);}
                    let packet=match mark.payload {
                        Value::Object(mut own)=>{own.insert("nonce".into(),json!(mark.nonce));Value::Object(own)},
                        items=>json!({"phase":"guides","nonce":mark.nonce,"items":items}),
                    };
                    tokio::time::timeout(Duration::from_millis(400),write.write_all(format!("{packet}\n").as_bytes())).await??;
                }
                #[cfg(not(target_os="macos"))]
                let _=mark;
            },
            Some((generation,packet))=replies.recv()=>{
                #[cfg(target_os="macos")]
                let packet={let mut p=packet;session.watch_provider(&mut p);p};
                if (session.desk.current(generation) || generation==u64::MAX) && st.control.state()==RunState::Running && !interrupt::global().is_aborted(){
                    tokio::time::timeout(Duration::from_millis(500),write.write_all(format!("{packet}\n").as_bytes())).await??;
                }
            },
            val=events.recv()=>match val {
                Ok(v)=>{ tokio::time::timeout(Duration::from_millis(500),write.write_all(format!("{v}\n").as_bytes())).await??; }
                Err(broadcast::error::RecvError::Lagged(_))=>continue,
                Err(_)=>break,
            },
            _=observe.tick()=>{
                #[cfg(target_os="macos")]
                if owns_display && online.has_changed() {
                    let packet=online.packet();
                    tokio::time::timeout(Duration::from_millis(500),write.write_all(format!("{packet}\n").as_bytes())).await??;
                }
                #[cfg(target_os="macos")]
                if demand.is_some() && availability::require_desktop().is_err() {
                    demand=None;
                    emit(json!({"phase":"observation","active":false}));
                }
                let state=st.control.state();
                if state!=last{
                    last=state;
                    if last!=RunState::Running {session.interrupted();}
                    let v=json!({"phase":if state==RunState::Running{"ready"}else{"interrupted"},"detail":state.as_str()});
                    write.write_all(format!("{v}\n").as_bytes()).await?;
                }
            }
        }
    }
    drop(demand);
    Ok(())
}
