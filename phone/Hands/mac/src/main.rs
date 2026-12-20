//! `hands`: start Pilot Hands on an iPhone (or a simulator) and drive it.

mod device;
mod link;
mod mcp;
mod names;
mod repeats;
mod session;
mod voice;
mod watch;

use session::{found, told, Host, Session, State};

const HELP: &str = "hands up [--sim NAME|UDID] [--device NAME|UDID] [--team ID] [--port N]
         [--prebuilt PLAN.xctestrun]  start a runner that is already built and signed
         [--one-app]                  put the control inside Pilot Remote, so there is one app
hands act LINE...            for example: hands act 'open Settings' 'scroll to General'
                              point something out: 'highlight General' 'label 200 600 then this'
hands look [--find WORDS]    the screen as text with ids, or only the lines saying WORDS
hands screenshot FILE.jpg
hands strip FILE.jpg [S]     the frames seen while the last act ran (or over S seconds), as one picture
hands watch                  the screen, live, in a browser on this Mac
hands voice [--model NAME] [--say TEXT]
                              act on what is said into Pilot Remote, while it is being said
hands do [--model NAME] WORDS...
                              one instruction, carried out by Claude
hands apps                   installed apps and their bundle ids
hands reach                   whether this Mac can reach an iPhone
hands status | down
hands mcp                    the phone as an MCP server, for any agent";

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// A mistyped `--sim` once fell through to the real phone.
fn up_options(args: &[String]) -> Result<(), String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sim" | "--device" | "--team" | "--port" | "--prebuilt" => {
                if args.next().is_none_or(|value| value.starts_with("--")) {
                    return Err(format!("{arg} needs a value"));
                }
            }
            "--one-app" => {}
            _ => return Err(format!("up does not know {arg}; nothing was started")),
        }
    }
    Ok(())
}

fn run(args: &[String]) -> Result<bool, String> {
    let rest = args.get(1..).unwrap_or_default();
    // `up --help` once started a build.
    if rest.iter().any(|a| a == "--help" || a == "-h") && args.first().is_some_and(|a| a != "do") {
        println!("{HELP}");
        return Ok(true);
    }
    match args.first().map(String::as_str) {
        Some("up") => {
            up_options(rest)?;
            let device = match option(rest, "--sim") {
                Some(sim) => device::simulator(&sim)?,
                None => device::phone(option(rest, "--device").as_deref())?,
            };
            let port = match option(rest, "--port") {
                Some(p) => p.parse().map_err(|_| "--port needs a number")?,
                None => session::port_for(&device)?,
            };
            let prebuilt = option(rest, "--prebuilt").map(std::path::PathBuf::from);
            let host = if rest.iter().any(|a| a == "--one-app") { Host::PilotRemote } else { Host::Runner };
            let session = Session::up(host, device, option(rest, "--team"), prebuilt, port, &|line| eprintln!("{line}"))?;
            println!("Hands is up on {}", session.device.name);
        }
        Some("act") => {
            if rest.is_empty() {
                return Err("act needs at least one line".into());
            }
            let reply = Session::current()?.act(rest)?;
            println!("{}", told(&reply));
            // A batch that was refused has no times to give.
            if reply["ms"].is_number() {
                // Said again here: this may be the only line someone reads.
                let failed = if reply["ok"] == true { "" } else { "FAILED, " };
                eprintln!("{failed}acted {} ms, total {} ms", reply["act_ms"], reply["ms"]);
            }
            return Ok(reply["ok"] == true);
        }
        Some("look" | "outline") => {
            let mut session = Session::current()?;
            match option(rest, "--find") {
                Some(words) => println!("{}", found(&session.whole_outline()?, &words)),
                None => println!("{}", session.outline()?),
            }
        }
        Some("screenshot") => {
            let path = rest.first().ok_or("screenshot needs a file name")?;
            let part: Vec<i64> = rest.iter().skip(1).filter_map(|n| n.parse().ok()).collect();
            let region = (part.len() == 4).then(|| [part[0], part[1], part[2], part[3]]);
            let mut session = Session::current()?;
            let bytes = match region {
                Some(r) => session.screenshot_of(Some(r))?,
                None => session.screenshot()?,
            };
            std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
            println!("{path}: {} bytes", bytes.len());
        }
        Some("strip") => {
            let path = rest.first().ok_or("strip needs a file name")?;
            let seconds = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(0.0);
            match Session::current()?.strip(seconds)? {
                Ok(bytes) => {
                    std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
                    println!("{path}: {} bytes", bytes.len());
                }
                Err(words) => println!("{words}"),
            }
        }
        Some("watch") => watch::serve(&Session::current()?.link, &session::token()?)?,
        Some("voice") => voice::listen(&Session::current()?.link, option(rest, "--model").as_deref().unwrap_or("sonnet"), option(rest, "--say"))?,
        Some("do") => {
            let model = option(rest, "--model");
            let skip = if model.is_some() { 2 } else { 0 };
            let task = rest.get(skip..).unwrap_or_default().join(" ");
            if task.trim().is_empty() {
                return Err("do needs words".into());
            }
            Session::current()?;
            println!("{}", voice::once(model.as_deref().unwrap_or("sonnet"), &task)?);
        }
        Some("apps") => {
            for (name, id) in Session::current()?.apps()? {
                println!("{name}  {id}");
            }
        }
        // Can this Mac drive a phone right now? Another Mac asks this over SSH.
        Some("reach") => println!("reachable: {}", device::phone(None)?.name),
        Some("status") => {
            let session = Session::current()?;
            let state = session.state();
            println!("{} ({}): {state:?}", session.device.name, session.device.kind.name());
            if matches!(state, State::Starting) {
                println!("log: {}", Session::log()?.display());
            }
            if let (State::Down, Some(why)) = (&state, session.why_ended()) {
                println!("hands: {why}");
                // Nothing is left to wait for, so nothing is left running.
                session.down()?;
            }
            return Ok(matches!(state, State::Serving));
        }
        Some("down") => {
            Session::current()?.down()?;
            println!("down");
        }
        Some("cut") => Session::current()?.cut()?,
        // For Pilot on the Mac, which draws the phone's countdowns while it waits on an act.
        Some("holds") => holds(&Session::current()?)?,
        Some("mcp") => mcp::serve()?,
        _ => println!("{HELP}"),
    }
    Ok(true)
}

/// One line of JSON per countdown step, until whoever reads them goes away.
fn holds(session: &Session) -> Result<(), String> {
    use std::io::Write;
    let mut since = voice::events(&session.link, 0)?.0;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (seq, events) = voice::events(&session.link, since)?;
        since = seq;
        for event in events.iter().filter(|e| e["kind"] == "hold") {
            if writeln!(std::io::stdout(), "{event}").is_err() {
                return Ok(());
            }
        }
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(why) => {
            eprintln!("hands: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn up_refuses_what_it_does_not_know() {
        let check = |words: &[&str]| super::up_options(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert!(check(&["--sim", "Lab", "--one-app"]).is_ok());
        for wrong in [&["--simulator", "Lab"][..], &["--sim"], &["--sim", "--one-app"], &["Lab"]] {
            assert!(check(wrong).is_err(), "{wrong:?}");
        }
    }
}
