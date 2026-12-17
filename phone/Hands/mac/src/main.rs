//! `hands`: start Pilot Hands on an iPhone (or a simulator) and drive it.

mod device;
mod link;
mod mcp;
mod names;
mod session;
mod watch;

use session::{found, told, Host, Session, State};

const HELP: &str = "hands up [--sim NAME|UDID] [--device NAME|UDID] [--team ID] [--port N]
         [--prebuilt PLAN.xctestrun]  start a runner that is already built and signed
         [--one-app]                  put the control inside Pilot Remote, so there is one app
hands act LINE...            for example: hands act 'open Settings' 'scroll to General'
                              point something out: 'highlight General' 'label 200 600 then this'
hands look [--find WORDS]    the screen as text with ids, or only the lines saying WORDS
hands screenshot FILE.jpg
hands strip FILE.jpg         the frames seen while the last act ran, as one picture
hands watch                  the screen, live, in a browser on this Mac
hands apps                   installed apps and their bundle ids
hands status | down
hands mcp                    the phone as an MCP server, for any agent";

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn run(args: &[String]) -> Result<bool, String> {
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("up") => {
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
            let bytes = Session::current()?.screenshot()?;
            std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
            println!("{path}: {} bytes", bytes.len());
        }
        Some("strip") => {
            let path = rest.first().ok_or("strip needs a file name")?;
            let bytes = Session::current()?.strip()?;
            std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
            println!("{path}: {} bytes", bytes.len());
        }
        Some("watch") => watch::serve(&Session::current()?.link, &session::token()?)?,
        Some("apps") => {
            for (name, id) in Session::current()?.apps()? {
                println!("{name}  {id}");
            }
        }
        Some("status") => {
            let session = Session::current()?;
            let state = session.state();
            println!("{} ({}): {state:?}", session.device.name, session.device.kind.name());
            if matches!(state, State::Starting) {
                println!("log: {}", Session::log()?.display());
            }
            return Ok(matches!(state, State::Serving));
        }
        Some("down") => {
            Session::current()?.down()?;
            println!("down");
        }
        Some("mcp") => mcp::serve()?,
        _ => println!("{HELP}"),
    }
    Ok(true)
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
