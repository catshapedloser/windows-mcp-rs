//! One running Hands: started, asked and stopped. What is known about it is kept in
//! `~/.pilot-hands` so that any later command, or any agent, can use the same one.

use crate::device::{self, Device, Kind};
use crate::link::Link;
use crate::names;
use serde_json::{json, Value};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PORT: u16 = 8789;
/// A scroll to something far down takes many seconds; nothing honest takes longer than this.
const LONG: Duration = Duration::from_secs(150);

#[derive(Debug)]
pub enum State {
    /// Nothing was started, or it has ended.
    Down,
    /// Started, not yet answering: building, or waiting for the phone to be unlocked.
    Starting,
    Serving,
}

pub struct Session {
    pub device: Device,
    pub link: Link,
    pid: u32,
}

pub(crate) fn home() -> Result<PathBuf, String> {
    let dir = match std::env::var_os("HANDS_HOME") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?).join(".pilot-hands"),
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn save(value: &Value) -> Result<(), String> {
    use std::io::Write;
    let path = home()?.join("state.json");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(value.to_string().as_bytes()).map_err(|e| e.to_string())
}

pub fn token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn alive(pid: u32) -> bool {
    pid != 0
        && Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// Whether a process's command line is a `hands up` still waiting for its runner.
fn starter(command: &str) -> bool {
    ["hands up", "PilotHandsCtl up"].iter().any(|tool| command.contains(tool))
}

/// Ends the `up` recorded for the last run, which outlives whoever started it.
fn end_starter() {
    let Some(pid) = home().ok().and_then(|d| std::fs::read_to_string(d.join("up.pid")).ok()).and_then(|p| p.trim().parse::<u32>().ok()) else { return };
    // The number may belong to something else by now.
    let command = Command::new("ps").args(["-o", "command=", "-p", &pid.to_string()]).output();
    if pid != std::process::id() && command.is_ok_and(|c| starter(&String::from_utf8_lossy(&c.stdout))) {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
}

/// Why a run is over, going by what xcodebuild wrote. It can stay alive for
/// minutes after the test has died, so a live process proves nothing.
pub fn ended(log: &str) -> Option<&'static str> {
    if log.contains("Failed to initialize for UI testing") && log.contains("com.apple.LocalAuthentication") {
        Some("Your iPhone asked for your passcode to allow control and it was canceled. Turn it on again and enter it on the iPhone.")
    } else if log.contains("Failed to initialize for UI testing") {
        Some("The iPhone would not allow control. Unlock it and turn it on again.")
    } else if log.contains("exited with code 0 before finishing") || log.contains("Restarting after unexpected exit") {
        Some("Pilot Remote was closed or quit on the iPhone, which ends phone control.")
    } else if log.contains("** BUILD INTERRUPTED **") {
        Some("Starting phone control was interrupted. Turn it on again.")
    } else if log.contains("** TEST EXECUTE FAILED **") || log.contains("** TEST EXECUTE SUCCEEDED **") {
        Some("The runner on the iPhone ended.")
    } else {
        None
    }
}

/// Builds and signs the runner, and gives back its test plan.
/// Which app on the phone does the controlling.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Host {
    /// Its own runner app, built from Hands.xcodeproj.
    Runner,
    /// Pilot Remote, so there is one app.
    PilotRemote,
}

impl Host {
    /// The Xcode project under the Hands folder, its scheme, and where builds of it are kept.
    fn project(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Host::Runner => ("Hands.xcodeproj", "Hands", ""),
            Host::PilotRemote => ("../PilotRemote.xcodeproj", "PilotOne", "-one"),
        }
    }
}

fn build(host: Host, device: &Device, team: Option<String>, dir: &Path, destination: &str, say: &dyn Fn(&str)) -> Result<PathBuf, String> {
    let (file, scheme, suffix) = host.project();
    let derived = dir.join(format!("build-{}{suffix}", device.kind.name()));
    say(&format!("building for {}", device.name));
    let mut build = Command::new("nice");
    build
        .args(["-n", "10", "xcodebuild", "build-for-testing", "-scheme", scheme, "-destination", destination])
        .arg("-project")
        .arg(project()?.join(file))
        .arg("-derivedDataPath")
        .arg(&derived);
    if device.kind == Kind::Phone {
        let team = team.or_else(device::team).ok_or("no signing team: pass --team")?;
        build.arg("-allowProvisioningUpdates").arg(format!("DEVELOPMENT_TEAM={team}"));
    }
    let built = build.output().map_err(|e| format!("cannot run xcodebuild: {e}"))?;
    std::fs::write(dir.join("build.log"), &built.stdout).map_err(|e| e.to_string())?;
    if !built.status.success() {
        let text = String::from_utf8_lossy(&built.stdout);
        let errors: Vec<&str> = text.lines().filter(|l| l.contains("error:")).take(6).collect();
        return Err(format!("the build failed:\n{}\nfull log: {}", errors.join("\n"), dir.join("build.log").display()));
    }

    let products = derived.join("Build/Products");
    let wanted = match device.kind {
        Kind::Phone => "iphoneos",
        Kind::Simulator => "iphonesimulator",
    };
    let plan = std::fs::read_dir(&products)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            name.ends_with(".xctestrun") && name.contains(wanted)
        })
        .ok_or("the build left no test plan")?;
    if host == Host::PilotRemote {
        drive_the_screen(&plan)?;
    }
    Ok(plan)
}

/// Xcode plans a bundle hosted in an app as a unit test, which may not touch the
/// screen. Marking it a UI test too, aimed at its own host, lets it.
fn drive_the_screen(plan: &Path) -> Result<(), String> {
    let edit = |command: String| -> Result<String, String> {
        let out = Command::new("/usr/libexec/PlistBuddy")
            .arg("-c")
            .arg(&command)
            .arg(plan)
            .output()
            .map_err(|e| format!("cannot edit the test plan: {e}"))?;
        if !out.status.success() {
            return Err(format!("cannot edit the test plan ({command}): {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let app = edit("Print :PilotHands:TestHostPath".into())?;
    let id = edit("Print :PilotHands:TestHostBundleIdentifier".into())?;
    for (key, kind, value) in [
        ("IsUITestBundle", "bool", "true".to_string()),
        ("UITargetAppPath", "string", app),
        ("UITargetAppBundleIdentifier", "string", id),
    ] {
        // Absent on a fresh plan, present when the same build is planned again.
        let _ = edit(format!("Delete :PilotHands:{key}"));
        edit(format!("Add :PilotHands:{key} {kind} {value}"))?;
    }
    // For a phone Xcode plans its injection library inside the app and does not
    // always copy it there. The developer image on the phone has the same one.
    const IN_APP: &str = "__TESTHOST__/Frameworks/libXCTestBundleInject.dylib";
    const ON_PHONE: &str = "/System/Developer/usr/lib/libXCTestBundleInject.dylib";
    let key = "PilotHands:TestingEnvironmentVariables:DYLD_INSERT_LIBRARIES";
    let app = edit("Print :PilotHands:TestHostPath".into())?;
    let built = plan.parent().unwrap_or(plan).join(app.trim_start_matches("__TESTROOT__/"));
    if let Ok(libraries) = edit(format!("Print :{key}")) {
        if libraries.contains(IN_APP) && !built.join("Frameworks/libXCTestBundleInject.dylib").exists() {
            edit(format!("Set :{key} {}", libraries.replace(IN_APP, ON_PHONE)))?;
        }
    }
    Ok(())
}

/// A second plan that starts what is already on the device, so nothing is copied over again.
/// Only for the app hosted runner, and only when the installed app is the plan's own build.
fn already_there(plan: &Path, device: &Device) -> Option<PathBuf> {
    let buddy = |file: &Path, command: &str| {
        let out = Command::new("/usr/libexec/PlistBuddy").arg("-c").arg(command).arg(file).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let app = buddy(plan, "Print :PilotHands:TestHostPath")?;
    let id = buddy(plan, "Print :PilotHands:TestHostBundleIdentifier")?;
    let built = plan.parent()?.join(app.trim_start_matches("__TESTROOT__/")).join("Info.plist");
    let wanted = buddy(&built, "Print :CFBundleVersion")?;
    // Xcode allows this on a real device only.
    if device.kind != Kind::Phone {
        return None;
    }
    let out = Command::new("xcrun")
        .args(["devicectl", "device", "info", "apps", "--device", &device.udid, "--bundle-id", &id])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let have = text.lines().find(|l| l.contains(&id))?.split_whitespace().last()?.to_string();
    if have != wanted {
        return None;
    }
    let quick = plan.with_extension("installed.xctestrun");
    std::fs::copy(plan, &quick).ok()?;
    for key in ["TestBundlePath", "TestHostPath", "UITargetAppPath", "DependentProductPaths"] {
        // Not every plan has each one.
        let _ = buddy(&quick, &format!("Delete :PilotHands:{key}"));
    }
    buddy(&quick, "Add :PilotHands:UseDestinationArtifacts bool true")?;
    buddy(&quick, "Add :PilotHands:TestBundleDestinationRelativePath string __TESTHOST__/PlugIns/PilotHands.xctest")?;
    Some(quick)
}

/// The folder holding Hands.xcodeproj.
fn project() -> Result<PathBuf, String> {
    let dir = std::env::var_os("HANDS_PROJECT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join(".."));
    if !dir.join("Hands.xcodeproj").exists() {
        return Err(format!("no Hands.xcodeproj in {}; set HANDS_PROJECT", dir.display()));
    }
    Ok(dir)
}

impl Session {
    /// The session started last, if any.
    pub fn current() -> Result<Session, String> {
        let text = std::fs::read(home()?.join("state.json")).map_err(|_| "Hands is not up; run `hands up`")?;
        let v: Value = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let kind = if v["kind"] == "simulator" { Kind::Simulator } else { Kind::Phone };
        Ok(Session {
            device: Device { kind, udid: text("udid"), name: text("name") },
            link: Link { host: text("host"), port: v["port"].as_u64().unwrap_or(PORT as u64) as u16, token: text("token") },
            pid: v["pid"].as_u64().unwrap_or(0) as u32,
        })
    }

    fn stored(&self) -> Value {
        json!({
            "kind": self.device.kind.name(), "udid": self.device.udid, "name": self.device.name,
            "host": self.link.host, "port": self.link.port, "token": self.link.token, "pid": self.pid,
        })
    }

    pub fn state(&self) -> State {
        match self.link.request("GET", "/health", b"", Duration::from_secs(5)) {
            Ok(_) => State::Serving,
            Err(_) if alive(self.pid) && self.why_ended().is_none() => State::Starting,
            Err(_) => State::Down,
        }
    }

    /// The reason the last run is over, when its log gives one.
    pub fn why_ended(&self) -> Option<&'static str> {
        ended(&std::fs::read_to_string(Self::log().ok()?).unwrap_or_default())
    }

    pub fn log() -> Result<PathBuf, String> {
        Ok(home()?.join("run.log"))
    }

    /// Builds, installs and starts the runner, and waits until it answers.
    pub fn up(host: Host, device: Device, team: Option<String>, prebuilt: Option<PathBuf>, port: u16, say: &dyn Fn(&str)) -> Result<Session, String> {
        // Starting from the installed app is the quick way. If the phone will not have it,
        // the full install still works, so one failure costs a few seconds and nothing else.
        if host == Host::PilotRemote && prebuilt.as_ref().is_some_and(|p| p.is_file()) && device.kind == Kind::Phone {
            match Self::start(true, host, device.clone(), team.clone(), prebuilt.clone(), port, say) {
                Err(e) => say(&format!("installing afresh ({e})")),
                started => return started,
            }
        }
        Self::start(false, host, device, team, prebuilt, port, say)
    }

    fn start(reuse: bool, host: Host, device: Device, team: Option<String>, prebuilt: Option<PathBuf>, port: u16, say: &dyn Fn(&str)) -> Result<Session, String> {
        if let Ok(old) = Session::current() {
            old.down()?;
        }
        // Another program on the port would be asked for health, and so be sent the key.
        if device.kind == Kind::Simulator && std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
            return Err(format!("port {port} is taken by another program; leave --port off"));
        }
        let dir = home()?;
        std::fs::write(dir.join("up.pid"), std::process::id().to_string()).map_err(|e| e.to_string())?;
        let destination = match device.kind {
            Kind::Phone => format!("platform=iOS,id={}", device.udid),
            Kind::Simulator => format!("platform=iOS Simulator,id={}", device.udid),
        };
        // A runner built and signed elsewhere starts here as it is: a Mac reached
        // over SSH can launch on its phone but cannot open its keychain to sign.
        let plan = match prebuilt {
            Some(plan) if plan.is_file() => {
                // Straight from Xcode, an app hosted plan still may not touch the screen.
                if host == Host::PilotRemote {
                    drive_the_screen(&plan)?;
                    match already_there(&plan, &device).filter(|_| reuse) {
                        Some(quick) => {
                            say("using the app already installed");
                            quick
                        }
                        None if reuse => return Err("the installed app is another build".into()),
                        None => plan,
                    }
                } else {
                    plan
                }
            }
            Some(plan) => return Err(format!("no test plan at {}", plan.display())),
            None => build(host, &device, team, &dir, &destination, say)?,
        };

        let token = token()?;
        let log = std::fs::File::create(dir.join("run.log")).map_err(|e| e.to_string())?;
        say("starting the runner");
        let child = Command::new("xcodebuild")
            .args(["test-without-building", "-destination", &destination])
            .args(["-parallel-testing-enabled", "NO", "-test-timeouts-enabled", "NO"])
            // Gathering these holds a dead run open for four minutes.
            .args(["-collect-test-diagnostics", "never"])
            .arg("-xctestrun")
            .arg(&plan)
            // xcodebuild hands TEST_RUNNER_ variables to the test without the prefix.
            .env("TEST_RUNNER_HANDS_TOKEN", &token)
            .env("TEST_RUNNER_HANDS_PORT", port.to_string())
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            // Its own group: it outlives this command and a Ctrl-C in this shell.
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot run xcodebuild: {e}"))?;

        let mut session = Session {
            link: Link { host: String::new(), port, token },
            pid: child.id(),
            device,
        };
        let started = Instant::now();
        let mut told = false;
        loop {
            if session.link.host.is_empty() {
                session.link.host = device::address(&session.device).unwrap_or_default();
            }
            save(&session.stored())?;
            if !session.link.host.is_empty()
                && matches!(session.state(), State::Serving) {
                    return Ok(session);
                }
            let text = std::fs::read_to_string(dir.join("run.log")).unwrap_or_default();
            if !told && text.contains("Unlock") && text.contains("to Continue") {
                told = true;
                say(&format!("waiting: unlock {}", session.device.name));
            }
            if !alive(session.pid) || ended(&text).is_some() {
                let _ = session.down();
                return Err(ended(&text).map(str::to_string).unwrap_or_else(|| format!("the runner did not start; see {}", dir.join("run.log").display())));
            }
            if started.elapsed() > Duration::from_secs(240) {
                let _ = session.down();
                return Err(if told {
                    format!("{} stayed locked. Unlock it and run `hands up` again.", session.device.name)
                } else {
                    format!("no answer after 4 minutes; see {}", dir.join("run.log").display())
                });
            }
            std::thread::sleep(Duration::from_millis(700));
        }
    }

    /// Ends the list the runner is on, and leaves it serving.
    pub fn cut(&self) -> Result<(), String> {
        self.link.request("POST", "/cut", b"", Duration::from_secs(5)).map(|_| ())
    }

    pub fn down(&self) -> Result<(), String> {
        end_starter();
        let _ = self.link.request("POST", "/stop", b"", Duration::from_secs(5));
        let until = Instant::now() + Duration::from_secs(15);
        // Starting a new run before the old one has ended gets the new one killed.
        while alive(self.pid) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(250));
        }
        if alive(self.pid) {
            let _ = Command::new("kill").arg(self.pid.to_string()).status();
        }
        Ok(())
    }

    /// The tunnel's address changes when it is set up again, so a failed connection asks once more.
    fn request(&mut self, method: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, String> {
        match self.link.request(method, path, body, LONG) {
            Err(why) if why.starts_with("the runner is not answering") && self.device.kind == Kind::Phone => {
                let host = device::address(&self.device)?;
                if host == self.link.host {
                    return Err(format!("{why}. Run `hands up` again."));
                }
                self.link.host = host;
                save(&self.stored())?;
                self.link.request(method, path, body, LONG)
            }
            other => other,
        }
    }

    fn json(&mut self, method: &str, path: &str, body: &[u8]) -> Result<Value, String> {
        let reply = self.request(method, path, body)?;
        serde_json::from_slice(&reply).map_err(|e| format!("unreadable answer: {e}"))
    }

    /// Which phone it is and what it can do. An older runner has nothing to say.
    pub fn profile(&mut self) -> Option<String> {
        let v: serde_json::Value = serde_json::from_slice(&self.request("GET", "/device", b"").ok()?).ok()?;
        v["device"].as_str().map(str::to_string)
    }

    pub fn outline(&mut self) -> Result<String, String> {
        self.read_outline("/outline")
    }

    /// With every name further down the page, for a search to go through.
    pub fn whole_outline(&mut self) -> Result<String, String> {
        self.read_outline("/outline?all")
    }

    fn read_outline(&mut self, path: &str) -> Result<String, String> {
        let v = self.json("GET", path, b"")?;
        v["outline"].as_str().map(str::to_string).ok_or_else(|| problem(&v))
    }

    pub fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        self.screenshot_of(None)
    }

    /// A part of the screen, as x, y, width, height in tap points, blown up to fill a picture.
    pub fn screenshot_of(&mut self, region: Option<[i64; 4]>) -> Result<Vec<u8>, String> {
        let path = match region {
            Some([x, y, w, h]) => format!("/screenshot?region={x},{y},{w},{h}"),
            None => "/screenshot".into(),
        };
        let bytes = self.request("GET", &path, b"")?;        if bytes.starts_with(&[0xff, 0xd8]) {
            Ok(bytes)
        } else {
            Err(problem(&serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
        }
    }

    /// What the last action looked like on the way, as one picture of the frames that changed.
    /// With `seconds`, watches that long first. `Err(words)` of the outer result is a failure;
    /// the inner one is said in words because there was nothing worth a picture.
    pub fn strip(&mut self, seconds: f64) -> Result<Result<Vec<u8>, String>, String> {
        let path = if seconds > 0.0 { format!("/strip?seconds={}", seconds.min(30.0)) } else { "/strip".into() };
        let bytes = self.request("GET", &path, b"")?;
        if bytes.starts_with(&[0xff, 0xd8]) {
            return Ok(Ok(bytes));
        }
        let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        match reply["still"].as_str() {
            Some(words) => Ok(Err(words.to_string())),
            None => Err(problem(&reply)),
        }
    }

    /// Runs act lines. App names in `open` lines are turned into bundle ids first.
    pub fn act(&mut self, lines: &[String]) -> Result<Value, String> {
        self.act_seeing(lines, None)
    }

    /// `see` asks for a small picture of where the lines acted; drawings bring one unless told not to.
    pub fn act_seeing(&mut self, lines: &[String], see: Option<bool>) -> Result<Value, String> {
        self.act_bound(lines, see, std::env::var("HANDS_FRAME").ok().as_deref())
    }

    /// `frame` is the id a look or a refusal gave: if the screen is no longer that one, nothing is touched.
    pub fn act_bound(&mut self, lines: &[String], see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let lines = self.named(lines)?;
        let mut body = json!({ "lines": lines });
        if let Some(frame) = frame.filter(|f| !f.is_empty()) {
            body["frame"] = json!(frame);
        }
        if let Some(see) = see {
            body["see"] = json!(see);
        }
        self.json("POST", "/act", body.to_string().as_bytes())
    }

    /// Runs structured multi-step phone batch (`POST /batch`) with initial frame guard and drift stop.
    pub fn batch_bound(&mut self, steps: &[Value], see: Option<bool>, frame: Option<&str>, stop_on_drift: bool) -> Result<Value, String> {
        let mut body = json!({ "steps": steps, "stop_on_drift": stop_on_drift });
        if let Some(frame) = frame.filter(|f| !f.is_empty()) {
            body["frame"] = json!(frame);
        }
        if let Some(see) = see {
            body["see"] = json!(see);
        }
        self.json("POST", "/batch", body.to_string().as_bytes())
    }

    /// Bounded desktop-parity `wait_for` (`POST /wait_for`): waits for `text` and/or `gone`.
    #[allow(dead_code)]
    pub fn wait_for(&mut self, text: Option<&str>, gone: Option<&str>, timeout: f64) -> Result<Value, String> {
        let mut body = json!({ "timeout": timeout.clamp(0.2, 30.0) });
        if let Some(t) = text.filter(|s| !s.is_empty()) {
            body["text"] = json!(t);
        }
        if let Some(g) = gone.filter(|s| !s.is_empty()) {
            body["gone"] = json!(g);
        }
        self.json("POST", "/wait_for", body.to_string().as_bytes())
    }

    /// Upgraded bounded on-device `wait_for` (`POST /wait_for`) supporting `appear`, `disappear`,
    /// `text_contains`, and `settle` with `timeout_ms` (`100..=10_000`) & `interval_ms` (`100..=1_000`).
    pub fn wait_for_payload(&mut self, payload: &Value) -> Result<Value, String> {
        self.json("POST", "/wait_for", payload.to_string().as_bytes())
    }

    /// Single-call deterministic post-action screen contract (`POST /assert_screen`).
    pub fn assert_screen(
        &mut self,
        must_contain: &[String],
        must_not_contain: &[String],
        expected_app: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = json!({
            "must_contain": must_contain,
            "must_not_contain": must_not_contain,
        });
        if let Some(app) = expected_app.filter(|s| !s.is_empty()) {
            body["expected_app"] = json!(app);
        }
        self.json("POST", "/assert_screen", body.to_string().as_bytes())
    }

    /// Fail-closed deep-link & public HTTPS launcher (`POST /open_url`).
    pub fn open_url_bound(&mut self, url: &str, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "url": url });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/open_url", body.to_string().as_bytes())
    }

    /// Bounded structured list/table row reader (`POST /read_table`) with secure-field masking.
    pub fn read_table_bound(&mut self, max_rows: u64, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "max_rows": max_rows.clamp(1, 100) });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/read_table", body.to_string().as_bytes())
    }

    /// Lightweight focused-input probe (`POST /focused_input`) with fail-closed secure masking.
    pub fn focused_input_bound(&mut self, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/focused_input", body.to_string().as_bytes())
    }

    /// Bounded desktop-parity `scroll_to` (`POST /scroll_to`): scrolls `down`/`up` with edge-stuck stop.
    pub fn scroll_to(&mut self, text: &str, direction: &str, max_flicks: u64) -> Result<Value, String> {
        let body = json!({
            "text": text,
            "direction": direction,
            "max_flicks": max_flicks.clamp(1, 12),
        });
        self.json("POST", "/scroll_to", body.to_string().as_bytes())
    }

    /// Compact live screen search (`POST /find`) matching desktop `Snapshot(find=...)`.
    pub fn find_controls(&mut self, query: &str, word_boundary: bool, limit: u64) -> Result<Value, String> {
        let body = json!({
            "query": query,
            "word_boundary": word_boundary,
            "limit": limit.clamp(1, 50),
        });
        self.json("POST", "/find", body.to_string().as_bytes())
    }

    /// Smart element finder (`POST /find_element`) with optional bounded `auto_scroll` (`0..=5`).
    pub fn find_element_payload(&mut self, payload: &Value) -> Result<Value, String> {
        self.json("POST", "/find_element", payload.to_string().as_bytes())
    }

    /// Precision gesture executor (`POST /gesture`: `double_tap`, `long_press`, `pinch`).
    pub fn gesture_payload(&mut self, payload: &Value, see: Option<bool>) -> Result<Value, String> {
        let mut body = payload.clone();
        if let (Some(s), Some(obj)) = (see, body.as_object_mut()) {
            obj.insert("see".into(), json!(s));
        }
        self.json("POST", "/gesture", body.to_string().as_bytes())
    }

    /// Queries iOS application lifecycle state (`POST /app_state`).
    pub fn app_state(&mut self, bundle_id: &str) -> Result<Value, String> {
        let body = json!({ "bundle_id": bundle_id });
        self.json("POST", "/app_state", body.to_string().as_bytes())
    }

    /// Inspects visible system/app alerts & sheets (`POST /read_alerts`).
    pub fn read_alerts_bound(&mut self, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/read_alerts", body.to_string().as_bytes())
    }

    /// Safely dismisses a visible alert by tapping an explicitly named non-destructive button (`POST /dismiss_alert`).
    pub fn dismiss_alert_bound(&mut self, button: &str, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "button": button });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/dismiss_alert", body.to_string().as_bytes())
    }

    /// Reads visible semantic controls (`switch`, `slider`, `segmented`, `stepper`) via `POST /read_controls`.
    pub fn read_controls_bound(&mut self, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/read_controls", body.to_string().as_bytes())
    }

    /// Sets a non-sensitive semantic control with readback verification via `POST /set_control`.
    pub fn set_control_payload(&mut self, payload: &Value) -> Result<Value, String> {
        self.json("POST", "/set_control", payload.to_string().as_bytes())
    }

    /// Reads display, safe area, orientation, and live keyboard metrics via `POST /device_metrics`.
    pub fn device_metrics_bound(&mut self, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/device_metrics", body.to_string().as_bytes())
    }

    /// Presses a strictly allowlisted hardware button (`volume_up`, `volume_down`, `home`, `app_switcher`)
    /// via `POST /press_hardware`.
    pub fn press_hardware_bound(&mut self, button: &str, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "button": button });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/press_hardware", body.to_string().as_bytes())
    }

    /// Selects a value on a non-sensitive UIPickerView wheel (`POST /set_picker`) with readback verification.
    pub fn set_picker_payload(&mut self, payload: &Value) -> Result<Value, String> {
        self.json("POST", "/set_picker", payload.to_string().as_bytes())
    }

    /// Extracts visible interactive links, tabs, and navigation targets (`POST /list_links`, `1..=100`).
    pub fn list_links_bound(&mut self, max_items: u64, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "max_items": max_items.clamp(1, 100) });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/list_links", body.to_string().as_bytes())
    }

    /// Frame-bound `double_tap` (`POST /double_tap`).
    pub fn double_tap_bound(&mut self, target: Option<&str>, coords: Option<(i64, i64)>, see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(t) = target { body["target"] = json!(t); }
        if let Some((x, y)) = coords { body["x"] = json!(x); body["y"] = json!(y); }
        if let Some(f) = frame.filter(|s| !s.is_empty()) { body["frame"] = json!(f); }
        if let Some(s) = see { body["see"] = json!(s); }
        self.json("POST", "/double_tap", body.to_string().as_bytes())
    }

    /// Frame-bound `long_press` (`POST /long_press`).
    pub fn long_press_bound(&mut self, target: Option<&str>, coords: Option<(i64, i64)>, seconds: Option<f64>, see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(t) = target { body["target"] = json!(t); }
        if let Some((x, y)) = coords { body["x"] = json!(x); body["y"] = json!(y); }
        if let Some(sec) = seconds { body["seconds"] = json!(sec.clamp(0.2, 10.0)); }
        if let Some(f) = frame.filter(|s| !s.is_empty()) { body["frame"] = json!(f); }
        if let Some(s) = see { body["see"] = json!(s); }
        self.json("POST", "/long_press", body.to_string().as_bytes())
    }

    /// Frame-bound `drag` / `swipe` (`POST /drag` or `POST /swipe`) with duration clamped `0.1..=3.0` s.
    pub fn drag_bound(&mut self, payload: &Value, is_swipe: bool, see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let mut body = payload.clone();
        if let Some(obj) = body.as_object_mut() {
            if let Some(f) = frame.filter(|s| !s.is_empty()) {
                obj.insert("frame".into(), json!(f));
            }
            if let Some(s) = see {
                obj.insert("see".into(), json!(s));
            }
        }
        let path = if is_swipe { "/swipe" } else { "/drag" };
        self.json("POST", path, body.to_string().as_bytes())
    }

    /// Untruncated element value readback (`POST /read_value`), matching desktop `Snapshot(full_values=true)`.
    pub fn read_value(&mut self, target: Option<&str>, coords: Option<(i64, i64)>, max_chars: u64) -> Result<Value, String> {
        let mut body = json!({ "max_chars": max_chars.clamp(1, 65_536) });
        if let Some(t) = target { body["target"] = json!(t); }
        if let Some((x, y)) = coords { body["x"] = json!(x); body["y"] = json!(y); }
        self.json("POST", "/read_value", body.to_string().as_bytes())
    }

    /// Frame-bound Home Screen navigation (`POST /home`).
    pub fn home_bound(&mut self, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(f) = frame.filter(|s| !s.is_empty()) { body["frame"] = json!(f); }
        self.json("POST", "/home", body.to_string().as_bytes())
    }

    /// Frame-bound left-edge back gesture (`POST /edge_back`).
    pub fn edge_back_bound(&mut self, see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({});
        if let Some(f) = frame.filter(|s| !s.is_empty()) { body["frame"] = json!(f); }
        if let Some(s) = see { body["see"] = json!(s); }
        self.json("POST", "/edge_back", body.to_string().as_bytes())
    }

    /// Strict reverse-DNS `open_app` (`POST /open_app`).
    pub fn open_app_bound(&mut self, bundle_id: &str, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "bundle_id": bundle_id });
        if let Some(f) = frame.filter(|s| !s.is_empty()) { body["frame"] = json!(f); }
        self.json("POST", "/open_app", body.to_string().as_bytes())
    }

    /// Single-round-trip multi-field form fill (`POST /form_fill`) with per-field readback verification.
    pub fn form_fill_bound(&mut self, fields: &[Value], see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "fields": fields });
        if let Some(f) = frame.filter(|s| !s.is_empty()) { body["frame"] = json!(f); }
        if let Some(s) = see { body["see"] = json!(s); }
        self.json("POST", "/form_fill", body.to_string().as_bytes())
    }

    /// Compact semantic screen diff since `since_frame` (`POST /screen_delta`).
    pub fn screen_delta(&mut self, since_frame: &str, max_lines: u64) -> Result<Value, String> {
        let body = json!({
            "since_frame": since_frame,
            "max_lines": max_lines.clamp(10, 200),
        });
        self.json("POST", "/screen_delta", body.to_string().as_bytes())
    }

    /// Region-crop PNG screenshot (`POST /crop_png`) with secure-field masking and optional frame guard.
    pub fn crop_png_bound(
        &mut self,
        target: Option<&str>,
        region: Option<[i64; 4]>,
        padding: u64,
        frame: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = json!({ "padding": padding.min(80) });
        if let Some(t) = target {
            body["target"] = json!(t);
        }
        if let Some(r) = region {
            body["region"] = json!(r);
        }
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/crop_png", body.to_string().as_bytes())
    }

    /// Bounded multi-scroll list/feed collector (`POST /collect_list`) with deduplication and secure masking.
    pub fn collect_list_bound(
        &mut self,
        direction: &str,
        max_flicks: u64,
        max_items: u64,
        frame: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = json!({
            "direction": direction,
            "max_flicks": max_flicks.clamp(1, 10),
            "max_items": max_items.clamp(1, 200),
        });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/collect_list", body.to_string().as_bytes())
    }

    /// Bounded secret-redacting clipboard read (`POST /clipboard_get`).
    pub fn clipboard_get_bound(&mut self, max_chars: u64, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "max_chars": max_chars.clamp(1, 16_384) });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/clipboard_get", body.to_string().as_bytes())
    }

    /// Bounded non-secret clipboard write (`POST /clipboard_set`) with readback verification.
    pub fn clipboard_set_bound(&mut self, text: &str, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "text": text });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        self.json("POST", "/clipboard_set", body.to_string().as_bytes())
    }

    /// Focused key-action sequence (`POST /press_keys`) with secure-field wall and `guardReturn()`.
    pub fn press_keys_bound(&mut self, keys: &[String], see: Option<bool>, frame: Option<&str>) -> Result<Value, String> {
        let mut body = json!({ "keys": keys });
        if let Some(f) = frame.filter(|s| !s.is_empty()) {
            body["frame"] = json!(f);
        }
        if let Some(s) = see {
            body["see"] = json!(s);
        }
        self.json("POST", "/press_keys", body.to_string().as_bytes())
    }

    pub fn apps(&self) -> Result<Vec<(String, String)>, String> {
        device::apps(&self.device)
    }

    fn named(&mut self, lines: &[String]) -> Result<Vec<String>, String> {
        let mut apps: Option<Vec<(String, String)>> = None;
        let mut out = Vec::with_capacity(lines.len());
        for line in lines {
            let target = ["open ", "in ", "beside "].iter().find_map(|verb| line.strip_prefix(verb));
            let verb = line.split(' ').next().unwrap_or("open");
            let Some(target) = target.map(str::trim).filter(|t| !t.is_empty() && !t.contains("://")) else {
                out.push(line.clone());
                continue;
            };
            if apps.is_none() {
                apps = Some(self.apps()?);
            }
            let apps = apps.as_deref().unwrap_or_default();
            out.push(match names::read(target, apps) {
                names::Target::AsWritten => line.clone(),
                names::Target::Web(address) => format!("{verb} {address}"),
                names::Target::Name => format!("{verb} {}", names::resolve(target, apps)?),
                names::Target::Missing => return Err(format!("no app with the id {target} is installed")),
            });
        }
        Ok(out)
    }
}

fn problem(v: &Value) -> String {
    v["error"].as_str().unwrap_or("the runner gave no answer").to_string()
}

/// A simulator shares this Mac's ports, so it gets one nobody holds. A phone has its own.
pub fn port_for(device: &Device) -> Result<u16, String> {
    if device.kind == Kind::Phone {
        return Ok(PORT);
    }
    let free = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    Ok(free.local_addr().map_err(|e| e.to_string())?.port())
}

/// Split at commas, except the ones inside a number: "1,100" is one thing to look for.
fn at_commas(words: &str) -> Vec<String> {
    let chars: Vec<char> = words.chars().collect();
    let digit = |at: usize| chars.get(at).is_some_and(char::is_ascii_digit);
    let mut out = vec![String::new()];
    for (at, &c) in chars.iter().enumerate() {
        if c == ',' && !(at > 0 && digit(at - 1) && digit(at + 1)) {
            out.push(String::new());
        } else if let Some(word) = out.last_mut() {
            word.push(c);
        }
    }
    out
}

/// `look` with `find`: the header and only the lines that say any of the words (commas between).
pub fn found(outline: &str, words: &str) -> String {
    let plain = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let wanted: Vec<String> = at_commas(words).iter().map(|w| plain(w)).filter(|w| !w.is_empty()).collect();
    let says = |said: &str| wanted.iter().any(|w| plain(said).contains(w));
    let (header, rest) = outline.split_once('\n').unwrap_or((outline, ""));
    // What an element says is in quotes; its place, kind and id are not.
    let mut hits = Vec::new();
    for line in rest.lines() {
        let quoted = || line.split('"').skip(1).step_by(2);
        if line.starts_with("Further down") {
            // One long line of names: only the ones asked about are worth sending.
            let kinds = line.split('"').skip(2).step_by(2);
            let names: Vec<String> = quoted()
                .zip(kinds)
                .filter(|(name, _)| says(name))
                .map(|(name, kind)| format!("\"{name}\"{}", kind.split(',').next().unwrap_or("").trim_end()))
                .collect();
            if !names.is_empty() {
                hits.push(format!("Further down (tap by its words): {}", names.join(", ")));
            }
        } else if quoted().any(says) {
            hits.push(line.to_string());
        }
    }
    if hits.is_empty() {
        return format!("{header}\nNothing on screen or further down says \"{words}\".");
    }
    format!("{header}\n{}", hits.join("\n"))
}

/// What an act reply says, in the words an agent reads.
pub fn told(reply: &Value) -> String {
    let mut out = Vec::new();
    let list = |k: &str| -> Vec<&str> { reply[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect() };
    if let Some(failed) = reply["failed"].as_str().or(reply["error"].as_str()) {
        if let Some(reason) = reply["stopped_reason"].as_str() {
            out.push(format!("FAILED ({reason}) {failed}"));
        } else {
            out.push(format!("FAILED {failed}"));
        }
        let done = list("done");
        if !done.is_empty() {
            out.push(format!("done before it: {}", done.join("; ")));
        }
    } else if let Some(has_focus) = reply["has_focus"].as_bool() {
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        if has_focus {
            let kind = reply["kind"].as_str().unwrap_or("input");
            let label = reply["label"].as_str().unwrap_or("");
            let sec = if reply["is_secure"].as_bool() == Some(true) { " [secure]" } else { "" };
            let val = reply["value"].as_str().unwrap_or("");
            let mut line = format!("focused {kind} \"{label}\"{sec} = \"{val}\"");
            if !frame.is_empty() {
                line.push_str(&format!(" frame {frame}"));
            }
            out.push(line);
        } else {
            let mut line = "focused_input: none".to_string();
            if !frame.is_empty() {
                line.push_str(&format!(" frame {frame}"));
            }
            out.push(line);
        }
    } else if let Some(rows) = reply["rows"].as_array() {
        let count = reply["count"].as_u64().unwrap_or(rows.len() as u64);
        let masked = reply["masked_secure_fields"].as_u64().unwrap_or(0);
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        let mut header = format!("read_table {count} rows (masked={masked})");
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        for row in rows.iter().take(40) {
            let idx = row["row_index"].as_u64().unwrap_or(0);
            let label = row["label"].as_str().unwrap_or("");
            let val = row["value"].as_str().unwrap_or("");
            let sel = if row["selected"].as_bool() == Some(true) { " [selected]" } else { "" };
            if val.is_empty() {
                out.push(format!("#{idx} \"{label}\"{sel}"));
            } else {
                out.push(format!("#{idx} \"{label}\" = \"{val}\"{sel}"));
            }
        }
    } else if let Some(url) = reply["url"].as_str() {
        let scheme = reply["scheme"].as_str().unwrap_or("");
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        let mut line = format!("open_url ({scheme}) {url}");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if let Some(passed) = reply["passed"].as_bool() {
        let checks = reply["checks_run"].as_u64().unwrap_or(0);
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        if passed {
            let mut line = format!("assert_screen PASS ({checks} checks)");
            if !frame.is_empty() {
                line.push_str(&format!(" frame {frame}"));
            }
            out.push(line);
        } else {
            let fails = list("failed_checks");
            let mut line = format!("assert_screen FAIL ({}): {}", fails.len(), fails.join("; "));
            if !frame.is_empty() {
                line.push_str(&format!(" frame {frame}"));
            }
            out.push(line);
        }
    } else if reply["matched"].as_bool() == Some(true) {
        let cond = reply["condition"].as_str().unwrap_or("text");
        let label = reply["label"].as_str().unwrap_or("");
        let elapsed = reply["elapsed_ms"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("matched ({cond}) \"{label}\" in {elapsed} ms");
        if let Some(eid) = reply["element_id"].as_i64() {
            line.push_str(&format!(" [id:{eid}]"));
        }
        if let Some(rect) = reply["rect"].as_array() {
            let nums: Vec<String> = rect.iter().filter_map(Value::as_i64).map(|n| n.to_string()).collect();
            if nums.len() == 4 {
                line.push_str(&format!(" rect=[{}]", nums.join(",")));
            }
        }
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["scrolls_performed"].is_u64() && reply["matches"].is_array() {
        let found_any = reply["found"].as_bool() == Some(true);
        let scrolls = reply["scrolls_performed"].as_u64().unwrap_or(0);
        let count = reply["count"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut header = if found_any {
            format!("find_element found {count} match(es) after {scrolls} scroll(s)")
        } else {
            let reason = reply["stopped_reason"].as_str().unwrap_or("not_found");
            format!("find_element 0 matches after {scrolls} scroll(s) ({reason})")
        };
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        if let Some(matches) = reply["matches"].as_array() {
            for m in matches {
                if let Some(line) = m["line"].as_str() {
                    out.push(line.to_string());
                }
            }
        }
    } else if let Some(gesture) = reply["gesture"].as_str() {
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("gesture {gesture}");
        if let Some(pt) = reply["point"].as_array() {
            if pt.len() == 2 {
                if let (Some(x), Some(y)) = (pt[0].as_i64(), pt[1].as_i64()) {
                    line.push_str(&format!(" at {x},{y}"));
                }
            }
        }
        if let Some(dur) = reply["duration_ms"].as_u64() {
            line.push_str(&format!(" ({dur} ms)"));
        }
        if let Some(scale) = reply["scale"].as_f64() {
            line.push_str(&format!(" (scale {scale:.2})"));
        }
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if let (Some(bid), Some(state)) = (reply["bundle_id"].as_str(), reply["state"].as_str()) {
        let active = reply["active_bundle_id"].as_str().unwrap_or("");
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("app_state {bid}: {state}");
        if !active.is_empty() {
            line.push_str(&format!(" (active={active})"));
        }
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["has_alert"].is_boolean() {
        let has = reply["has_alert"].as_bool().unwrap_or(false);
        let frame = reply["frame"].as_str().unwrap_or("");
        if has {
            let title = reply["title"].as_str().unwrap_or("");
            let msg = reply["message"].as_str().unwrap_or("");
            let src = reply["source"].as_str().unwrap_or("app");
            let btns: Vec<String> = reply["buttons"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| {
                    let lbl = b["label"].as_str().unwrap_or("");
                    if b["is_destructive"].as_bool() == Some(true) {
                        format!("\"{lbl}\"[destructive]")
                    } else {
                        format!("\"{lbl}\"")
                    }
                })
                .collect();
            let mut line = format!("alert ({src}) \"{title}\" buttons=[{}]", btns.join(", "));
            if !frame.is_empty() {
                line.push_str(&format!(" frame {frame}"));
            }
            out.push(line);
            if !msg.is_empty() {
                out.push(msg.to_string());
            }
        } else {
            let mut line = "no alert visible".to_string();
            if !frame.is_empty() {
                line.push_str(&format!(" frame {frame}"));
            }
            out.push(line);
        }
    } else if reply["dismissed"].is_boolean() {
        let dismissed = reply["dismissed"].as_bool().unwrap_or(false);
        let btn = reply["button"].as_str().unwrap_or("");
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = if dismissed {
            format!("dismiss_alert tapped \"{btn}\"")
        } else {
            format!("dismiss_alert tapped \"{btn}\" (still visible)")
        };
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if let Some(controls) = reply["controls"].as_array() {
        let count = reply["count"].as_u64().unwrap_or(controls.len() as u64);
        let sens = reply["sensitive_count"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut header = format!("read_controls {count} controls (sensitive={sens})");
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        for c in controls.iter().take(25) {
            let eid = c["element_id"].as_i64().unwrap_or(0);
            let kind = c["kind"].as_str().unwrap_or("control");
            let label = c["label"].as_str().unwrap_or("");
            let val = c["value"].as_str().unwrap_or("");
            let tag = if c["is_sensitive"].as_bool() == Some(true) { " [sensitive]" } else { "" };
            out.push(format!("- [id:{eid}] {kind} \"{label}\" = \"{val}\"{tag}"));
        }
    } else if reply["screen_width_pt"].is_number() && reply["screen_height_pt"].is_number() {
        let w = reply["screen_width_pt"].as_f64().unwrap_or(0.0);
        let h = reply["screen_height_pt"].as_f64().unwrap_or(0.0);
        let scale = reply["scale"].as_f64().unwrap_or(1.0);
        let orient = reply["orientation"].as_str().unwrap_or("portrait");
        let top = reply["safe_top_pt"].as_f64().unwrap_or(0.0);
        let bot = reply["safe_bottom_pt"].as_f64().unwrap_or(0.0);
        let kb = reply["keyboard_visible"].as_bool().unwrap_or(false);
        let kb_h = reply["keyboard_height_pt"].as_f64().unwrap_or(0.0);
        let bid = reply["active_bundle_id"].as_str().unwrap_or("");
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        let kb_str = if kb { format!("kb={kb_h:.0}pt") } else { "kb=hidden".to_string() };
        let mut line = format!("device_metrics {w:.0}x{h:.0}pt @{scale:.0}x {orient} safe={top:.0}/{bot:.0}pt {kb_str} app={bid}");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if let Some(hw_btn) = reply["button"].as_str().filter(|_| reply["active_bundle_id"].is_string() && !reply["dismissed"].is_boolean()) {
        let active = reply["active_bundle_id"].as_str().unwrap_or("");
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        let mut line = format!("press_hardware {hw_btn} active={active}");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["wheel_index"].is_u64() && reply["after_value"].is_string() {
        let idx = reply["wheel_index"].as_u64().unwrap_or(0);
        let label = reply["label"].as_str().unwrap_or("Picker");
        let before = reply["before_value"].as_str().unwrap_or("");
        let after = reply["after_value"].as_str().unwrap_or("");
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        let mut line = format!("set_picker [{idx}] \"{label}\": \"{before}\" -> \"{after}\"");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["items"].as_array().is_some() && reply["flicks"].is_null() {
        let items = reply["items"].as_array().unwrap();
        let count = reply["count"].as_u64().unwrap_or(items.len() as u64);
        let masked = reply["masked_secure_fields"].as_u64().unwrap_or(0);
        let frame = reply["frame_id"].as_str().or(reply["frame"].as_str()).unwrap_or("");
        let mut header = format!("list_links {count} items (masked={masked})");
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        for item in items.iter().take(30) {
            let eid = item["element_id"].as_i64().unwrap_or(0);
            let role = item["role"].as_str().unwrap_or("link");
            let label = item["label"].as_str().unwrap_or("");
            let sel = if item["selected"].as_bool() == Some(true) { " [selected]" } else { "" };
            out.push(format!("- [id:{eid}] {role} \"{label}\"{sel}"));
        }
    } else if reply["after_value"].is_string() && reply["kind"].is_string() {
        let kind = reply["kind"].as_str().unwrap_or("control");
        let label = reply["label"].as_str().unwrap_or("");
        let before = reply["before_value"].as_str().unwrap_or("");
        let after = reply["after_value"].as_str().unwrap_or("");
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("set_control {kind} \"{label}\": \"{before}\" -> \"{after}\"");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["found"].as_bool() == Some(true) {
        let label = reply["label"].as_str().unwrap_or("");
        let flicks = reply["flicks"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("found \"{label}\" after {flicks} flicks");
        if let Some(eid) = reply["element_id"].as_i64() {
            line.push_str(&format!(" [id:{eid}]"));
        }
        if let Some(rect) = reply["rect"].as_array() {
            let nums: Vec<String> = rect.iter().filter_map(Value::as_i64).map(|n| n.to_string()).collect();
            if nums.len() == 4 {
                line.push_str(&format!(" rect=[{}]", nums.join(",")));
            }
        }
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if let Some(matches) = reply["matches"].as_array() {
        let header = reply["window"].as_str().unwrap_or("");
        let frame = reply["frame"].as_str().unwrap_or("");
        let query = reply["query"].as_str().unwrap_or("");
        if !header.is_empty() {
            out.push(header.to_string());
        } else if !frame.is_empty() {
            out.push(format!("frame {frame}"));
        }
        if matches.is_empty() {
            out.push(format!("No visible controls matched \"{query}\"."));
        } else {
            for m in matches {
                if let Some(line) = m["line"].as_str() {
                    out.push(line.to_string());
                }
            }
        }
        let beyond: Vec<&str> = reply["beyond"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !beyond.is_empty() {
            out.push(format!("Further down: {}", beyond.join(", ")));
        }
    } else if let (Some(val), Some(eid)) = (reply["value"].as_str(), reply["element_id"].as_i64()) {
        let kind = reply["kind"].as_str().unwrap_or("element");
        let name = reply["name"].as_str().unwrap_or("");
        let len = reply["length"].as_u64().unwrap_or(val.chars().count() as u64);
        let frame = reply["frame"].as_str().unwrap_or("");
        let trunc = if reply["truncated"].as_bool() == Some(true) { ", truncated" } else { "" };
        let mut header = format!("[id:{eid}] {kind} \"{name}\" ({len} chars{trunc})");
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        out.push(val.to_string());
    } else if reply["image_png_base64"].is_string() {
        let w = reply["width"].as_u64().unwrap_or(0);
        let h = reply["height"].as_u64().unwrap_or(0);
        let bytes = reply["bytes"].as_u64().unwrap_or(0);
        let masked = reply["masked_secure_fields"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("crop_png {w}x{h} ({bytes} B, masked={masked})");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["verified"].as_bool() == Some(true) && reply["length"].is_u64() {
        let len = reply["length"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("clipboard_set verified ({len} chars)");
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if reply["redacted"].is_boolean() && reply["text"].is_string() {
        let txt = reply["text"].as_str().unwrap_or("");
        let len = reply["length"].as_u64().unwrap_or(txt.chars().count() as u64);
        let redacted = reply["redacted_count"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut header = format!("clipboard ({len} chars, redacted={redacted})");
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        if !txt.is_empty() {
            out.push(txt.to_string());
        }
    } else if let Some(executed) = reply["executed"].as_array() {
        let names: Vec<&str> = executed.iter().filter_map(Value::as_str).collect();
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut line = format!("press_keys: {}", names.join(", "));
        if !frame.is_empty() {
            line.push_str(&format!(" frame {frame}"));
        }
        out.push(line);
    } else if let Some(items) = reply["items"].as_array() {
        let count = reply["count"].as_u64().unwrap_or(items.len() as u64);
        let flicks = reply["flicks"].as_u64().unwrap_or(0);
        let reason = reply["stopped_reason"].as_str().unwrap_or("done");
        let masked = reply["masked_secure_fields"].as_u64().unwrap_or(0);
        let frame = reply["frame"].as_str().unwrap_or("");
        let mut header = format!("collected {count} items in {flicks} flicks ({reason}, masked={masked})");
        if !frame.is_empty() {
            header.push_str(&format!(" frame {frame}"));
        }
        out.push(header);
        for item in items.iter().take(40) {
            let kind = item["kind"].as_str().unwrap_or("item");
            let name = item["name"].as_str().unwrap_or("");
            let val = item["value"].as_str().unwrap_or("");
            if val.is_empty() {
                out.push(format!("- {kind} \"{name}\""));
            } else {
                out.push(format!("- {kind} \"{name}\" = \"{val}\""));
            }
        }
    } else if let Some(delta_text) = reply["delta_text"].as_str() {
        out.push(delta_text.to_string());
    } else if reply["mode"].as_str() == Some("full") && reply["outline"].is_string() {
        if let Some(outline) = reply["outline"].as_str() {
            out.push(outline.to_string());
        }
    } else if let (Some(f), Some(t)) = (reply["filled_count"].as_u64(), reply["total_fields"].as_u64()) {
        out.push(format!("filled ({f}/{t}): {}", list("done").join("; ")));
    } else if let (Some(c), Some(t)) = (reply["completed_steps"].as_u64(), reply["total_steps"].as_u64()) {
        out.push(format!("done ({c}/{t}): {}", list("done").join("; ")));
    } else {
        out.push(format!("done: {}", list("done").join("; ")));
    }
    out.extend(list("notes").into_iter().map(|n| format!("note: {n}")));
    out.extend(list("proof").into_iter().map(str::to_string));
    if let Some(frames) = reply["frames"].as_u64() {
        out.push(format!("Motion: {frames} frames filmed (strip shows them)."));
    }
    if let Some(moved) = reply["moved"].as_str() {
        out.push(format!("Moved: scrolled {moved} percent of the screen"));
    }
    if let Some(meanwhile) = reply["meanwhile"].as_str() {
        out.push(meanwhile.to_string());
    }
    if let Some(now) = reply["now"].as_str() {
        out.push(now.to_string());
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_dead_run_says_why_however_long_xcodebuild_lingers() {
        assert_eq!(super::ended("Test Case started."), None);
        assert!(super::ended("Restarting after unexpected exit, crash, or test timeout").unwrap().contains("closed"));
        assert!(super::ended("** TEST EXECUTE FAILED **").is_some());
        let refused = "Failed to initialize for UI testing: Error Domain=com.apple.LocalAuthentication Code=-2 \"Canceled by user.\"";
        let why = super::ended(refused).unwrap();
        assert!(why.contains("passcode") && why.len() <= 140, "{}", why.len());
        assert!(super::ended("** BUILD INTERRUPTED **").is_some());
        assert!(super::starter("/A/PilotHandsCtl up --one-app --port 8791"));
        assert!(super::starter("hands up"));
        assert!(!super::starter("/A/PilotHandsCtl mcp") && !super::starter("vim up"));
    }

    use super::*;

    #[test]
    fn a_failure_says_what_was_done_before_it() {
        let reply = json!({"ok": false, "done": ["tap #1"], "failed": "tap #9: gone", "notes": ["n"], "now": "Now: x"});
        assert_eq!(told(&reply), "FAILED tap #9: gone\ndone before it: tap #1\nnote: n\nNow: x");
        assert_eq!(told(&json!({"ok": true, "done": ["home"]})), "done: home");
        let batch_ok = json!({"ok": true, "completed_steps": 2, "total_steps": 2, "done": ["tap #1", "type --clear hi"]});
        assert_eq!(told(&batch_ok), "done (2/2): tap #1; type --clear hi");
        let batch_stale = json!({"ok": false, "stopped_reason": "stale", "completed_steps": 0, "total_steps": 2, "done": [], "failed": "stale, nothing touched"});
        assert_eq!(told(&batch_stale), "FAILED (stale) stale, nothing touched");
        let wait_hit = json!({"ok": true, "matched": true, "condition": "text", "label": "Saved", "element_id": 7, "rect": [10, 20, 80, 32], "frame": "60c2c821", "elapsed_ms": 145});
        assert_eq!(told(&wait_hit), "matched (text) \"Saved\" in 145 ms [id:7] rect=[10,20,80,32] frame 60c2c821");
        let wait_timeout = json!({"ok": false, "matched": false, "stopped_reason": "timeout", "failed": "wait_for timed out"});
        assert_eq!(told(&wait_timeout), "FAILED (timeout) wait_for timed out");
        let scroll_hit = json!({"ok": true, "found": true, "label": "Privacy", "flicks": 2, "element_id": 14, "rect": [12, 340, 200, 44], "frame": "46f6f123"});
        assert_eq!(told(&scroll_hit), "found \"Privacy\" after 2 flicks [id:14] rect=[12,340,200,44] frame 46f6f123");
        let scroll_stuck = json!({"ok": false, "found": false, "stopped_reason": "edge_stuck", "failed": "scroll_to reached bottom"});
        assert_eq!(told(&scroll_stuck), "FAILED (edge_stuck) scroll_to reached bottom");
        let find_hit = json!({
            "ok": true, "query": "Next", "frame": "60c2c821", "window": "Window: a.b | A | frame 60c2c821",
            "count": 1, "matches": [{"id": 3, "line": "(100,200) button \"Next\"  [id:3]"}], "beyond": ["Settings"]
        });
        assert_eq!(told(&find_hit), "Window: a.b | A | frame 60c2c821\n(100,200) button \"Next\"  [id:3]\nFurther down: Settings");
        let read_val = json!({
            "ok": true, "element_id": 8, "kind": "textarea", "name": "Draft",
            "value": "Full untruncated body text across lines", "length": 39, "truncated": false, "frame": "60c2c821"
        });
        assert_eq!(
            told(&read_val),
            "[id:8] textarea \"Draft\" (39 chars) frame 60c2c821\nFull untruncated body text across lines"
        );
        let secure_refused = json!({
            "ok": false, "stopped_reason": "secure_field_blocked", "failed": "read_value refused on secure/password field"
        });
        assert_eq!(told(&secure_refused), "FAILED (secure_field_blocked) read_value refused on secure/password field");
        let ff_ok = json!({"ok": true, "filled_count": 2, "total_fields": 2, "done": ["fill Email", "fill Note"]});
        assert_eq!(told(&ff_ok), "filled (2/2): fill Email; fill Note");
        let delta_ok = json!({"ok": true, "mode": "unchanged", "delta_text": "Unchanged: Window: a.b | A | frame 6708e328"});
        assert_eq!(told(&delta_ok), "Unchanged: Window: a.b | A | frame 6708e328");
        let delta_full = json!({"ok": true, "mode": "full", "outline": "Window: a.b | B | frame 46f6f123"});
        assert_eq!(told(&delta_full), "Window: a.b | B | frame 46f6f123");
        let crop_ok = json!({
            "ok": true, "image_png_base64": "iVBORw0KGgo=", "width": 120, "height": 48,
            "bytes": 1420, "masked_secure_fields": 1, "frame": "6708e328"
        });
        assert_eq!(told(&crop_ok), "crop_png 120x48 (1420 B, masked=1) frame 6708e328");
        let collect_ok = json!({
            "ok": true, "count": 2, "flicks": 1, "stopped_reason": "edge_stuck", "masked_secure_fields": 1, "frame": "6708e328",
            "items": [
                {"id": 3, "kind": "button", "name": "Next"},
                {"id": 6, "kind": "securefield", "name": "Test Password", "value": "[masked]", "secure": true}
            ]
        });
        assert_eq!(
            told(&collect_ok),
            "collected 2 items in 1 flicks (edge_stuck, masked=1) frame 6708e328\n- button \"Next\"\n- securefield \"Test Password\" = \"[masked]\""
        );
        let clip_get = json!({
            "ok": true, "text": "hello [redacted]", "length": 16, "redacted": true, "redacted_count": 1, "frame": "6708e328"
        });
        assert_eq!(told(&clip_get), "clipboard (16 chars, redacted=1) frame 6708e328\nhello [redacted]");
        let clip_set = json!({"ok": true, "length": 9, "verified": true, "frame": "6708e328"});
        assert_eq!(told(&clip_set), "clipboard_set verified (9 chars) frame 6708e328");
        let keys_ok = json!({"ok": true, "executed": ["select_all", "copy"], "count": 2, "frame": "6708e328"});
        assert_eq!(told(&keys_ok), "press_keys: select_all, copy frame 6708e328");
        let assert_ok = json!({"ok": true, "passed": true, "checks_run": 3, "failed_checks": [], "frame_id": "6708e328"});
        assert_eq!(told(&assert_ok), "assert_screen PASS (3 checks) frame 6708e328");
        let assert_fail = json!({"ok": true, "passed": false, "checks_run": 2, "failed_checks": ["missing must_contain: \"Done\""], "frame_id": "6708e328"});
        assert_eq!(told(&assert_fail), "assert_screen FAIL (1): missing must_contain: \"Done\" frame 6708e328");
        let url_ok = json!({"ok": true, "url": "https://example.com/", "scheme": "https", "frame_id": "46f6f123"});
        assert_eq!(told(&url_ok), "open_url (https) https://example.com/ frame 46f6f123");
        let table_ok = json!({
            "ok": true, "count": 2, "masked_secure_fields": 1, "frame_id": "6708e328",
            "rows": [
                {"row_index": 0, "label": "Next", "value": "", "selected": false},
                {"row_index": 1, "label": "Test Password", "value": "[masked]", "selected": false, "secure": true}
            ]
        });
        assert_eq!(
            told(&table_ok),
            "read_table 2 rows (masked=1) frame 6708e328\n#0 \"Next\"\n#1 \"Test Password\" = \"[masked]\""
        );
        let focus_sec = json!({
            "ok": true, "has_focus": true, "kind": "securefield", "label": "Test Password",
            "is_secure": true, "value": "[masked]", "frame_id": "6708e328"
        });
        assert_eq!(told(&focus_sec), "focused securefield \"Test Password\" [secure] = \"[masked]\" frame 6708e328");
        let focus_none = json!({"ok": true, "has_focus": false, "frame_id": "6708e328"});
        assert_eq!(told(&focus_none), "focused_input: none frame 6708e328");
        let metrics_ok = json!({
            "ok": true, "screen_width_pt": 402.0, "screen_height_pt": 874.0, "scale": 3.0,
            "orientation": "portrait", "safe_top_pt": 62.0, "safe_bottom_pt": 34.0,
            "keyboard_visible": true, "keyboard_height_pt": 336.0,
            "active_bundle_id": "app.example.Test", "frame_id": "6708e328"
        });
        assert_eq!(
            told(&metrics_ok),
            "device_metrics 402x874pt @3x portrait safe=62/34pt kb=336pt app=app.example.Test frame 6708e328"
        );
        let hw_ok = json!({
            "ok": true, "button": "home", "active_bundle_id": "com.apple.springboard", "frame_id": "46f6f123"
        });
        assert_eq!(told(&hw_ok), "press_hardware home active=com.apple.springboard frame 46f6f123");
        let picker_ok = json!({
            "ok": true, "wheel_index": 0, "label": "Speed Mode",
            "before_value": "Balanced", "after_value": "Fast", "frame_id": "6708e328"
        });
        assert_eq!(told(&picker_ok), "set_picker [0] \"Speed Mode\": \"Balanced\" -> \"Fast\" frame 6708e328");
        let links_ok = json!({
            "ok": true, "count": 2, "masked_secure_fields": 1, "frame_id": "6708e328",
            "items": [
                {"element_id": 2, "role": "tab", "label": "Home", "enabled": true, "selected": true},
                {"element_id": 5, "role": "link", "label": "Help Docs", "enabled": true, "selected": false}
            ]
        });
        assert_eq!(
            told(&links_ok),
            "list_links 2 items (masked=1) frame 6708e328\n- [id:2] tab \"Home\" [selected]\n- [id:5] link \"Help Docs\""
        );
    }

    #[test]
    fn proofs_and_what_flashed_by_come_before_the_screen() {
        let reply = json!({"ok": true, "done": ["tap #1", "expect Saved"], "proof": ["Expect: seen after 9 ms."],
            "meanwhile": "Seen meanwhile: \"Saving\" (0.2s)", "now": "Now: x"});
        assert_eq!(told(&reply), "done: tap #1; expect Saved\nExpect: seen after 9 ms.\nSeen meanwhile: \"Saving\" (0.2s)\nNow: x");
    }

    #[test]
    fn find_keeps_the_header_and_matches_words_not_places() {
        let outline = "Window: a.b | A | screen 1x2\n(12,40) button \"Save  draft\"  [id:1]\n(1,2) textfield \"Name\"  [value:\"Sam\"]  [id:12]\nkeyboard shown, top y 12";
        assert_eq!(found(outline, "save draft"), "Window: a.b | A | screen 1x2\n(12,40) button \"Save  draft\"  [id:1]");
        assert!(found(outline, "sam").ends_with("[id:12]"));
        assert!(found(outline, "12").ends_with("Nothing on screen or further down says \"12\"."));
        assert!(found(outline, "button").contains("Nothing on screen"));
        let both = found(outline, "draft, sam");
        assert!(both.contains("[id:1]") && both.contains("[id:12]"), "{both}");
    }

    #[test]
    fn find_takes_only_the_asked_names_from_further_down() {
        let outline = "Window: a.b | A | screen 1x2\nFurther down (tap or scroll to by its words): \"Gym\", \"Add crib\" switch, \"Save\" button, +3 more";
        assert_eq!(found(outline, "crib, save"), "Window: a.b | A | screen 1x2\nFurther down (tap by its words): \"Add crib\" switch, \"Save\" button");
        assert!(found(outline, "pool").contains("Nothing on screen or further down"));
        assert_eq!(at_commas("1,100, Save"), ["1,100", " Save"]);
    }

    #[test]
    fn a_hosted_plan_may_touch_the_screen_and_finds_its_library() {
        let dir = std::env::temp_dir().join(format!("hands-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = dir.join("a.xctestrun");
        std::fs::write(&plan, r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>PilotHands</key><dict>
<key>TestHostPath</key><string>__TESTROOT__/Debug-iphoneos/PilotRemote.app</string>
<key>TestHostBundleIdentifier</key><string>app.example.Remote</string>
<key>TestingEnvironmentVariables</key><dict><key>DYLD_INSERT_LIBRARIES</key>
<string>__TESTHOST__/Frameworks/libXCTestBundleInject.dylib:/usr/lib/libRPAC.dylib</string></dict>
</dict></dict></plist>"#).unwrap();
        // Twice: the same build can be planned again.
        drive_the_screen(&plan).unwrap();
        drive_the_screen(&plan).unwrap();
        let text = std::fs::read_to_string(&plan).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(text.contains("<key>IsUITestBundle</key>"));
        assert!(text.contains("<key>UITargetAppBundleIdentifier</key>"));
        assert!(text.contains("/System/Developer/usr/lib/libXCTestBundleInject.dylib:/usr/lib/libRPAC.dylib"));
        assert!(!text.contains("__TESTHOST__/Frameworks"));
    }

    /// `hands up` builds the checked-in project, so a source added without `xcodegen generate` breaks it.
    #[test]
    fn every_runner_source_is_in_the_project() {
        let dir = project().unwrap();
        let listed = std::fs::read_to_string(dir.join("Hands.xcodeproj/project.pbxproj")).unwrap();
        for file in std::fs::read_dir(dir.join("Runner")).unwrap() {
            let name = file.unwrap().file_name().into_string().unwrap();
            assert!(!name.ends_with(".swift") || listed.contains(&name), "{name}: run xcodegen in phone/Hands");
        }
    }
}
