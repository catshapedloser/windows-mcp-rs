//! One job, one signed native worker, no server in the child. Only a chosen
//! folder and a closed goal cross stdin. No control strings or scripts.
//! The optional disconnected mode is for explicitly requested peer reviews.
use super::folder::{self, Goal, Phase, Report, R};
use crate::tools::Out;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
const PRIVATE: &str = "Review storage unavailable";
const FAIL: &str = "Cannot start this review";
const MAX_TIME: Duration = Duration::from_secs(5400);
static LEAVING: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    folder: PathBuf,
    id: String,
    goal: Goal,
    finish_offline: bool,
    parent: i32,
    epoch: String,
    private: bool,
}
fn valid(s: &str) -> bool {
    s.len() == 24
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn token() -> String {
    crate::util::rand_token(18)
}
fn private(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && m.mode() & 0o077 == 0 && m.uid() == super::socket::uid())
}
fn store() -> R<PathBuf> {
    let home = std::env::var_os("PILOT_STATE_DIR")
        .map(PathBuf::from)
        .ok_or(PRIVATE)?;
    if !home.is_absolute() || !private(&home) {
        return Err(PRIVATE);
    }
    let root = home.join(".reviews");
    if !root.exists() {
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&root) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(PRIVATE);
            }
        }
    }
    if !private(&root) {
        return Err(PRIVATE);
    }
    Ok(root)
}
fn job(root: &Path, id: &str) -> R<PathBuf> {
    if !valid(id) {
        return Err("Invalid report ID");
    }
    let d = root.join(id);
    if !private(&d) {
        return Err("Unknown report ID");
    }
    Ok(d)
}
fn write(dir: &Path, file: &str, data: &[u8]) -> R<()> {
    let temp = dir.join(format!(".pending-{}", token()));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|_| PRIVATE)?;
    let op = f
        .write_all(data)
        .and_then(|_| fs::rename(&temp, dir.join(file)));
    if op.is_err() {
        let _ = fs::remove_file(temp);
    }
    op.map_err(|_| PRIVATE)
}
fn save(dir: &Path, r: &Report, private: bool) -> R<()> {
    let mut visible = r.clone();
    if private || visible.phase != Phase::Verified {
        visible.examples.clear()
    }
    write(
        dir,
        "status.json",
        &serde_json::to_vec(&visible).map_err(|_| PRIVATE)?,
    )
}
fn read(dir: &Path) -> R<Report> {
    let path = dir.join("status.json");
    let m = path.symlink_metadata().map_err(|_| PRIVATE)?;
    if !m.is_file() || m.len() > 32768 || m.mode() & 0o077 != 0 || m.uid() != super::socket::uid() {
        return Err(PRIVATE);
    }
    let status: Report =
        serde_json::from_slice(&fs::read(&path).map_err(|_| PRIVATE)?).map_err(|_| PRIVATE)?;
    if dir.file_name() != Some(std::ffi::OsStr::new(&status.id)) {
        return Err(PRIVATE);
    }
    Ok(status)
}
fn lease(path: &Path) -> R<File> {
    if path.is_symlink() {
        return Err(PRIVATE);
    }
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|_| PRIVATE)
}
fn epoch(dir: &Path) -> R<String> {
    let p = dir.join("stop");
    if !p.exists() {
        return Ok(String::new());
    }
    if p.is_symlink() || p.metadata().map_err(|_| PRIVATE)?.len() != 24 {
        return Err(PRIVATE);
    }
    fs::read_to_string(p).map_err(|_| PRIVATE)
}
pub fn leave() {
    LEAVING.store(true, Ordering::Release)
}
pub fn halt() {
    if LEAVING.load(Ordering::Acquire) {
        return;
    }
    if let Some(base) = std::env::var_os("PILOT_STATE_DIR") {
        let root = PathBuf::from(base).join(".reviews");
        if private(&root) {
            let _ = write(&root, "stop", token().as_bytes());
        }
    }
}
pub fn follow_stop() {
    // Read-only workers already see parent death. EOF, unlike a stop command,
    // lets explicitly detached reviews finish.
    tokio::spawn(async {
        loop {
            let _ = crate::interrupt::global().cancelled().await;
            if LEAVING.load(Ordering::Acquire) {
                return;
            }
            if crate::interrupt::global().is_aborted() {
                halt();
            }
            while crate::interrupt::global().check().is_err() {
                tokio::time::sleep(Duration::from_millis(35)).await
            }
        }
    });
}
fn status(root: &Path, id: &str) -> R<Report> {
    let dir = job(root, id)?;
    let mut r = read(&dir)?;
    if r.phase.running() {
        let lock = lease(&dir.join("lease"))?;
        match lock.try_lock() {
            Ok(()) => {
                // Re-read after acquiring: a worker may just have committed.
                r = read(&dir)?;
                if r.phase.running() {
                    r.phase = Phase::Interrupted;
                    r.detail = "The review stopped before verification.".into();
                    r.examples.clear();
                    save(&dir, &r, true)?;
                }
            }
            Err(std::fs::TryLockError::WouldBlock) => (),
            Err(_) => return Err(PRIVATE),
        }
    }
    Ok(r)
}
fn slot(root: &Path) -> R<File> {
    for n in 0..2 {
        let f = lease(&root.join(format!("slot{n}")))?;
        if f.try_lock().is_ok() {
            return Ok(f);
        }
    }
    Err("Two folder reviews are already in progress")
}
fn complete(dir: &Path, r: &mut Report, reason: &str, phase: Phase) -> R<()> {
    r.phase = phase;
    r.detail = reason.to_string();
    r.examples.clear();
    save(dir, r, true)
}
fn execute(req: Request) -> R<()> {
    let root = store()?;
    let dir = job(&root, &req.id)?;
    let lock = lease(&dir.join("lease"))?;
    lock.try_lock().map_err(|_| FAIL)?;
    if dir.join("status.json").exists() {
        return Err("Review already started");
    }
    let mut report = Report::new(req.id, req.goal, req.finish_offline);
    let _permit = match slot(&root) {
        Ok(v) => v,
        Err(why) => return complete(&dir, &mut report, why, Phase::Failed),
    };
    let started = Instant::now();
    report.detail = "Counting visible local files".into();
    save(&dir, &report, true)?;
    let mut next_check = Duration::ZERO;
    let mut publish = Duration::from_millis(150);
    let mut cancelled = None;
    let mut update = |state: &mut Report| -> R<()> {
        let elapsed = started.elapsed();
        if elapsed < next_check {
            return Ok(());
        }
        next_check = elapsed + Duration::from_millis(8);
        unsafe extern "C" {
            fn getppid() -> i32;
        }
        let parent = unsafe { getppid() };
        let reason = if elapsed >= MAX_TIME {
            Some(("Review reached the time limit.", Phase::Interrupted))
        } else if !req.finish_offline && parent != req.parent {
            Some(("Connection closed before verification.", Phase::Interrupted))
        } else if dir.join("cancel").exists() || epoch(&root)? != req.epoch {
            Some(("Review stopped.", Phase::Stopped))
        } else {
            None
        };
        if let Some((message, phase)) = reason {
            cancelled = Some(phase);
            return Err(message);
        }
        if elapsed >= publish {
            state.elapsed_ms = elapsed.as_millis() as u64;
            state.detail = match state.phase {
                Phase::Scanning => "Counting visible files",
                Phase::Comparing => "Comparing same size files",
                Phase::Checking => "Checking for changes",
                _ => "Preparing report",
            }
            .into();
            save(&dir, state, true)?;
            publish = elapsed + Duration::from_millis(150)
        }
        Ok(())
    };
    let result = folder::scan(&req.folder, &mut report, &mut update);
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    if let Err(why) = result {
        return complete(&dir, &mut report, why, cancelled.unwrap_or(Phase::Failed));
    }
    if dir.join("cancel").exists() || epoch(&root)? != req.epoch {
        return complete(&dir, &mut report, "Review stopped.", Phase::Stopped);
    }
    save(&dir, &report, req.private)
}
pub fn worker() -> R<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| FAIL)?;
    if bytes.len() > 8192 {
        return Err(FAIL);
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| FAIL)?;
    execute(request)
}
fn start(path: &Path, goal: Goal, offline: bool) -> R<Report> {
    let root = store()?;
    let epoch = epoch(&root)?;
    if crate::interrupt::global().check().is_err() {
        return Err("Resume first");
    }
    let path = folder::check_root(path)?;
    if path.starts_with(&root) {
        return Err("Choose a work folder");
    }
    let peer = std::env::var_os("PILOT_PEER_SESSION").is_some()
        || crate::client::current()
            .is_some_and(|c| c.linked.load(std::sync::atomic::Ordering::Relaxed));
    if offline && !peer {
        return Err("Finish offline applies to a connected peer only");
    }
    let id = token();
    let dir = root.join(&id);
    let req = Request {
        folder: path,
        id: id.clone(),
        goal,
        finish_offline: offline,
        parent: std::process::id() as i32,
        epoch,
        private: crate::privacy::global().is_zero_retention(),
    };
    let payload = serde_json::to_vec(&req).map_err(|_| FAIL)?;
    if payload.len() > 8192 {
        return Err("Folder name too long");
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|_| FAIL)?;
    let mut child = Command::new(std::env::current_exe().map_err(|_| FAIL)?)
        .arg("--pilot-review-worker")
        .env_clear()
        .env("PILOT_STATE_DIR", root.parent().ok_or(PRIVATE)?)
        .process_group(0)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAIL)?;
    let sent = child.stdin.take().ok_or(FAIL)?.write_all(&payload).is_ok();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    if !sent {
        return Err(FAIL);
    }
    let launch = Instant::now();
    while !dir.join("status.json").is_file() {
        if launch.elapsed() > Duration::from_secs(3) || crate::interrupt::global().is_aborted() {
            write(&dir, "cancel", b"cancel")?;
            return Err("Review launch was not confirmed. Cancelled.");
        }
        std::thread::sleep(Duration::from_millis(3))
    }
    let r = status(&root, &id)?;
    if r.phase == Phase::Failed && r.detail == "Two folder reviews are already in progress" {
        return Err("Two folder reviews are already in progress");
    }
    Ok(r)
}

fn load(id: &str, cancel: bool) -> R<Report> {
    let root = store()?;
    if cancel {
        let d = job(&root, id)?;
        if read(&d)?.phase.running() {
            write(&d, "cancel", b"cancel")?
        }
    }
    status(&root, id)
}
fn report_json(report: &Report) -> Value {
    let mut v = serde_json::to_value(report).unwrap_or_default();
    v["verified"] = json!(report.phase == Phase::Verified);
    v["running"] = json!(report.phase.running());
    v
}
pub fn handles(name: &str, a: &Value) -> bool {
    (name == "WaitFor" && a["condition"] == "pilot_report")
        || (name == "FileSystem" && a.get("pilot_review").is_some())
}
pub async fn run(name: &str, a: &Value) -> crate::tools::R<Out> {
    if std::env::var_os("PILOT_DESKTOP").is_none() {
        return Err("Open Pilot to use background reports".into());
    }
    let config = &a["pilot_review"];
    let action = if name == "WaitFor" {
        "status"
    } else {
        if a["mode"] != "info" {
            return Err("Folder review uses FileSystem info".into());
        }
        config["action"].as_str().ok_or("Specify a report action")?
    };
    match action {
        "start" => {
            let path = PathBuf::from(a["path"].as_str().ok_or("Choose a folder")?);
            let goal = serde_json::from_value::<Goal>(config["goal"].clone())
                .map_err(|_| "Choose inventory or duplicates")?;
            if config
                .get("finish_offline")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err("finish_offline must be a boolean".into());
            }
            let offline = config["finish_offline"] == true;
            let report =
                crate::tools::blocking(move || start(&path, goal, offline).map_err(String::from))
                    .await?;
            Ok(Out::Json(report_json(&report)))
        }
        "cancel" | "status" => {
            let id = if name == "WaitFor" {
                a["text"].as_str()
            } else {
                config["id"].as_str()
            }
            .ok_or("Missing report ID")?
            .to_string();
            let wait = if action == "cancel" {
                1.0
            } else {
                a["timeout"].as_f64().unwrap_or(0.).clamp(0., 120.)
            };
            let stop = Instant::now() + Duration::from_secs_f64(wait);
            let mut cancel = action == "cancel";
            loop {
                let key = id.clone();
                let report =
                    crate::tools::blocking(move || load(&key, cancel).map_err(String::from))
                        .await?;
                cancel = false;
                if !report.phase.running() || Instant::now() >= stop {
                    return Ok(Out::Json(report_json(&report)));
                }
                tokio::select! {
                    biased;
                    error=crate::interrupt::global().cancelled()=>return Err(error),
                    _=tokio::time::sleep(Duration::from_millis(65))=>()
                }
            }
        }
        _ => Err("Unknown folder review action".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jobs_require_exact_opaque_ids() {
        for k in [
            "",
            "../",
            "a/b",
            "../../folder/aaaaaaaaaaa",
            "12 34",
            "inventory",
            "aaaaaaaaaaaaaaaaaaaaaaa%",
        ] {
            assert!(!valid(k));
        }
        assert!(valid(&token()));
        assert!(handles("WaitFor", &json!({"condition":"pilot_report"})));
        assert!(!handles("FileSystem", &json!({"mode":"info"})));
    }
    #[test]
    fn active_lease_crash_check_and_private_receipts() {
        let root = std::env::temp_dir().join(token());
        let key = token();
        let dir = root.join(&key);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)
            .unwrap();
        let mut r = Report::new(key.clone(), Goal::Duplicates, true);
        r.examples.push(folder::Pair {
            first: "red".into(),
            other: "copy".into(),
            bytes: 5,
        });
        let live = lease(&dir.join("lease")).unwrap();
        live.try_lock().unwrap();
        save(&dir, &r, true).unwrap();
        assert_eq!(status(&root, &key).unwrap().phase, Phase::Scanning);
        drop(live);
        let stopped = status(&root, &key).unwrap();
        assert_eq!(stopped.phase, Phase::Interrupted);
        assert_eq!(report_json(&stopped)["verified"], false);
        assert!(stopped.examples.is_empty());
        assert!(read(&dir).unwrap().examples.is_empty());
        fs::remove_dir_all(root).unwrap()
    }
}
