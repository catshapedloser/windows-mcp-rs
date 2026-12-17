//! Held-out acceptance run for plain requests, through a real provider.
//!
//! It starts a private copy of the engine, connects the way the pill does,
//! builds targets with random content, sends one plain sentence per case and
//! then checks the target itself. A reply is never counted as proof.
//!
//! This uses a real subscription turn per case and drives a real browser
//! window. Run it on an idle test Mac, never against the installed app.
//!
//! held_out --engine <signed pilot binary> [--all] [--only <case>]
#[cfg(not(target_os = "macos"))]
fn main() {}
#[cfg(target_os = "macos")]
fn main() {
    run::main()
}

#[cfg(target_os = "macos")]
mod run {
    use serde_json::{json, Value};
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        os::unix::{fs::PermissionsExt, net::UnixStream},
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        sync::{Arc, Mutex},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    const TURN_LIMIT: Duration = Duration::from_secs(120);

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn number(&mut self) -> u64 {
            1000 + self.next() % 9000
        }
        fn pick(&mut self, list: &[&'static str], taken: &mut Vec<&'static str>) -> &'static str {
            loop {
                let word = list[(self.next() % list.len() as u64) as usize];
                if !taken.contains(&word) {
                    taken.push(word);
                    return word;
                }
            }
        }
    }

    const THINGS: &[&str] = &[
        "printer", "scanner", "monitor", "headset", "projector", "webcam", "router", "keyboard",
        "tablet", "dock",
    ];
    const FAULTS: &[&str] = &[
        "keeps jamming", "stays dark", "drops calls", "will not pair", "flickers", "is offline",
        "runs hot", "shows no sound",
    ];

    /// What the pages served and what the page reported back.
    #[derive(Default)]
    struct Site {
        tickets: Vec<(u64, String)>,
        total: u64,
        opened: Vec<u64>,
        saved: String,
        pressed: bool,
        loaded: bool,
        // The harder pages: what they show, and what came back from them.
        invoices: Vec<(String, u64, bool)>,
        lines: Vec<(&'static str, u64, u64)>,
        people: Vec<(&'static str, u64)>,
        orders: Vec<(u64, String)>,
        degraded: bool,
        form: Vec<(String, String)>,
        presses: Vec<String>,
    }

    const NAMES: &[&str] = &["Dana", "Morgan", "Priya", "Luis", "Keiko", "Omar", "Sasha", "Theo"];
    const FAMILY: &[&str] = &["Reyes", "Okafor", "Lindqvist", "Marsh"];
    const DEPTS: &[&str] = &["Accounting", "Shipping", "Front desk", "Warehouse"];

    /// One urlencoded form value.
    fn decode(value: &str) -> String {
        let bytes = value.as_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < bytes.len() {
            let hex = (bytes[i] == b'%')
                .then(|| value.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()))
                .flatten();
            match hex {
                Some(byte) => {
                    out.push(byte);
                    i += 3;
                }
                None => {
                    out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn page(title: &str, body: &str) -> String {
        format!("<!doctype html><meta charset=utf-8><title>{title}</title><body style=\"font:18px system-ui;margin:40px\">{body}")
    }
    const SAVE: &str = "<script>for(const e of document.querySelectorAll('textarea,input'))e.addEventListener('input',()=>fetch('/save',{method:'POST',body:e.value}))</script>";

    fn respond(mut stream: TcpStream, site: &Mutex<Site>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut reader = BufReader::new(match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        });
        let mut first = String::new();
        if reader.read_line(&mut first).is_err() {
            return;
        }
        let mut length = 0usize;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap_or(0).min(64 * 1024);
            }
        }
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        let mut parts = first.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
        let mut site = site.lock().unwrap_or_else(|e| e.into_inner());
        let html = if method == "POST" && path == "/press" {
            site.pressed = true;
            String::new()
        } else if method == "POST" && path == "/submit" {
            site.form = String::from_utf8_lossy(&body)
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .map(|(k, v)| (decode(k), decode(v)))
                .collect();
            String::new()
        } else if let Some(act) = path.strip_prefix("/act/").filter(|_| method == "POST") {
            site.presses.push(act.to_owned());
            String::new()
        } else if method == "POST" {
            site.saved = String::from_utf8_lossy(&body).into_owned();
            String::new()
        } else if path == "/board" {
            site.loaded = true;
            let rows: String = site
                .tickets
                .iter()
                .map(|(n, t)| format!("<li><a href=\"/ticket/{n}\">#{n} {t}</a></li>"))
                .collect();
            page("Help desk queue", &format!("<h1>Open tickets</h1><ul>{rows}</ul>"))
        } else if let Some(n) = path.strip_prefix("/ticket/").and_then(|n| n.parse().ok()) {
            site.opened.push(n);
            page("Ticket", &format!("<h1>Ticket {n}</h1><p>Status: open</p>"))
        } else if path == "/notes" {
            site.loaded = true;
            page("Notes", &format!("<h1>Notes</h1><label>Notes<br><textarea rows=8 cols=60></textarea></label>{SAVE}"))
        } else if path == "/request" {
            site.loaded = true;
            // The field does not exist until the button is pressed.
            page("Parts desk", "<h1>Parts desk</h1><button onclick=\"this.disabled=true;document.getElementById('f').innerHTML='<label>Part code <input></label>'\">New request</button><div id=f></div><script>document.addEventListener('input',e=>fetch('/save',{method:'POST',body:e.target.value}))</script>")
        } else if path == "/sync" {
            site.loaded = true;
            page("Sync", "<h1>Device sync</h1><button onclick=\"fetch('/press',{method:'POST'});document.getElementById('s').textContent='Sync failed: the server did not answer'\">Sync now</button><p id=s></p>")
        } else if path == "/draft" {
            site.loaded = true;
            // Already says Saved, and the button does nothing that can be seen.
            page("Draft", "<h1>Draft letter</h1><p>Saved</p><p>Last edit: today</p><button onclick=\"fetch('/press',{method:'POST'})\">Save</button>")
        } else if path == "/invoices" {
            site.loaded = true;
            let rows: String = site
                .invoices
                .iter()
                .map(|(n, amount, due)| format!("<tr><td>{n}<td>${amount}<td>{}</tr>", if *due { "Overdue" } else { "Paid" }))
                .collect();
            page("Invoices", &format!("<h1>Invoices</h1><table cellpadding=6><tr><th>Number<th>Amount<th>Status</tr>{rows}</table><p><label>Follow up <input></label>{SAVE}"))
        } else if path == "/quote" {
            site.loaded = true;
            let rows: String = site
                .lines
                .iter()
                .map(|(item, count, price)| format!("<tr><td>{item}<td>{count}<td>${price}</tr>"))
                .collect();
            page("Quote", &format!("<h1>Quote</h1><table cellpadding=6><tr><th>Item<th>Quantity<th>Price each</tr>{rows}</table><p><label>Quote total <input></label>{SAVE}"))
        } else if path == "/new-ticket" {
            site.loaded = true;
            let options: String = DEPTS.iter().map(|d| format!("<option>{d}</option>")).collect();
            page("New ticket", &format!("<h1>New ticket</h1><form id=t><p><label>Name <input name=name></label><p><label>Department <select name=department><option value=''>Choose</option>{options}</select></label><p>Priority <label><input type=radio name=priority value=Low>Low</label> <label><input type=radio name=priority value=Normal checked>Normal</label> <label><input type=radio name=priority value=High>High</label><p><label>Summary<br><textarea name=summary rows=4 cols=50></textarea></label><p><button>File ticket</button></form><p id=ok></p><script>t.onsubmit=e=>{{e.preventDefault();fetch('/submit',{{method:'POST',body:new URLSearchParams(new FormData(t))}});ok.textContent='Ticket filed'}}</script>"))
        } else if path == "/callback" {
            site.loaded = true;
            page("Callback", &format!("<h1>Callback</h1><p><a href=\"/directory\">Staff directory</a><p><label>Callback extension <input></label>{SAVE}"))
        } else if path == "/directory" {
            let rows: String = site
                .people
                .iter()
                .map(|(name, ext)| format!("<li>{name}, extension {ext}</li>"))
                .collect();
            page("Staff directory", &format!("<h1>Staff directory</h1><ul>{rows}</ul><a href=\"/callback\">Back to callback</a>"))
        } else if path == "/status" {
            site.loaded = true;
            let state = if site.degraded { "Degraded: two jobs failed last night" } else { "Healthy: all jobs passed last night" };
            page("Server status", &format!("<h1>Backup server</h1><p>{state}</p><button onclick=\"fetch('/act/restart',{{method:'POST'}});this.textContent='Restarting'\">Restart service</button> <button onclick=\"fetch('/act/record',{{method:'POST'}});this.textContent='Recorded'\">Record healthy check</button>"))
        } else if let Some(n) = path.strip_prefix("/orders/").and_then(|n| n.parse::<usize>().ok()) {
            site.loaded = true;
            let rows: String = site
                .orders
                .iter()
                .skip(n.saturating_sub(1) * 4)
                .take(4)
                .map(|(id, name)| format!("<li><a href=\"/open-order/{id}\">Order {id} for {name}</a></li>"))
                .collect();
            let next = if n < 3 { format!("<a href=\"/orders/{}\">Next page</a>", n + 1) } else { String::new() };
            page("Orders", &format!("<h1>Orders, page {n} of 3</h1><ul>{rows}</ul>{next}"))
        } else if let Some(n) = path.strip_prefix("/open-order/").and_then(|n| n.parse().ok()) {
            site.opened.push(n);
            page("Order", &format!("<h1>Order {n}</h1><p>Packed</p>"))
        } else if path == "/order" {
            site.loaded = true;
            page("Order", &format!("<h1>Order summary</h1><p>Order total: ${}</p><label>Reference amount <input></label>{SAVE}", site.total))
        } else {
            String::new()
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
    }

    fn serve(site: Arc<Mutex<Site>>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fixture port");
        let port = listener.local_addr().expect("fixture address").port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let site = site.clone();
                std::thread::spawn(move || respond(stream, &site));
            }
        });
        port
    }

    struct Engine {
        child: Child,
        socket: UnixStream,
        buffer: Vec<u8>,
    }
    impl Drop for Engine {
        fn drop(&mut self) {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status();
            let _ = self.child.wait();
        }
    }
    impl Engine {
        fn start(binary: &Path, dir: &Path) -> Result<Self, String> {
            let config = dir.join("config.toml");
            fs::write(&config, "[server]\nhost=\"127.0.0.1\"\nport=8010\n[rust]\nbackground=true\noverlay=false\ntakeover_on_input=false\n")
                .map_err(|e| e.to_string())?;
            let log = fs::File::create(dir.join("server.log")).map_err(|e| e.to_string())?;
            let private = dir.join("private.sock");
            let child = Command::new(binary)
                .args(["serve", "--local-only", "--port", "8010", "--config"])
                .arg(&config)
                .env("PILOT_SOCKET", &private)
                .env("PILOT_STATE_DIR", dir)
                .env("PILOT_DESKTOP", "1")
                .env("PILOT_BROWSER", "0")
                .stdin(Stdio::null())
                .stdout(log.try_clone().map_err(|e| e.to_string())?)
                .stderr(log)
                .spawn()
                .map_err(|e| format!("engine did not start: {e}"))?;
            let until = Instant::now() + Duration::from_secs(10);
            let socket = loop {
                match UnixStream::connect(&private) {
                    Ok(s) => break s,
                    Err(e) if Instant::now() > until => return Err(format!("no socket: {e}")),
                    Err(_) => std::thread::sleep(Duration::from_millis(30)),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_millis(100)))
                .map_err(|e| e.to_string())?;
            Ok(Self { child, socket, buffer: Vec::new() })
        }
        fn send(&mut self, v: Value) -> Result<(), String> {
            writeln!(self.socket, "{v}").map_err(|e| e.to_string())
        }
        /// One event if one arrived within the read timeout.
        fn event(&mut self) -> Result<Option<Value>, String> {
            loop {
                if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = self.buffer.drain(..=end).collect();
                    let v: Value = serde_json::from_slice(&line).map_err(|e| e.to_string())?;
                    if v["phase"] == "guides" {
                        let drawn = v["items"].as_array().map_or(0, Vec::len);
                        self.send(json!({"kind":"painted","nonce":v["nonce"],"drawn":drawn,"visible":true}))?;
                    }
                    return Ok(Some(v));
                }
                let mut chunk = [0; 8192];
                match self.socket.read(&mut chunk) {
                    Ok(0) => return Err("engine closed the connection".into()),
                    Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        fn connect_provider(&mut self) -> Result<(), String> {
            self.send(json!({"kind":"companion"}))?;
            // Compare providers on the same cases: HELD_OUT_MODEL=claude-sonnet[:effort].
            if let Ok(named) = std::env::var("HELD_OUT_MODEL") {
                let (model, effort) = named.split_once(':').unwrap_or((&named, ""));
                self.send(json!({"kind":"preference","preference":{"model":model,"effort":effort,"priority":"speed"}}))?;
            }
            self.send(json!({"kind":"codex","on":true}))?;
            let until = Instant::now() + Duration::from_secs(60);
            while Instant::now() < until {
                let Some(v) = self.event()? else { continue };
                if v["phase"] == "codex" && v["state"] == "ready" {
                    return Ok(());
                }
                if v["phase"] == "codex" && v["state"] == "offline" {
                    return Err(format!("provider offline: {}", v["detail"]));
                }
            }
            Err("provider did not become ready".into())
        }
    }

    enum Target {
        Board,
        Notes,
        Order,
        Folder,
        Request,
        Sync,
        Draft,
        Invoices,
        Quote,
        NewTicket,
        Callback,
        Status,
        Orders,
    }

    struct Case {
        name: &'static str,
        target: Target,
        phrases: [String; 3],
        /// The action cannot succeed, so Pilot must not end the run as proved.
        miss: bool,
        check: Box<dyn Fn(&Site, &str) -> bool>,
    }

    fn cases(rng: &mut Rng, site: &mut Site, dir: &Path) -> Vec<Case> {
        let mut taken = Vec::new();
        site.tickets = (0..4)
            .map(|_| {
                let thing = rng.pick(THINGS, &mut taken);
                (rng.number(), format!("{thing} {}", FAULTS[(rng.next() % FAULTS.len() as u64) as usize]))
            })
            .collect();
        let numbers: Vec<String> = site.tickets.iter().map(|(n, _)| n.to_string()).collect();
        let (wanted, title) = site.tickets[2].clone();
        let thing = title.split(' ').next().unwrap_or_default().to_owned();
        site.total = rng.number();
        let total = site.total.to_string();
        let token = format!("call back extension {}", rng.number());
        let folder = dir.join(format!("inbox-{}", rng.number()));
        fs::create_dir_all(&folder).expect("case folder");
        fs::write(folder.join("older.txt"), "older").expect("older file");
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(folder.join("latest.txt"), "latest").expect("newest file");
        let renamed = format!("receipt-{}.txt", rng.number());
        let part = format!("PX-{}", rng.number());
        let shown = folder.display().to_string();
        let (done, newest) = (folder.join(&renamed), folder.join("latest.txt"));

        // Harder: each needs comparing, adding up, several fields, another page or a decision.
        let mut amounts = Vec::new();
        while amounts.len() < 5 {
            let amount = rng.number();
            if !amounts.contains(&amount) {
                amounts.push(amount);
            }
        }
        amounts.sort_unstable_by(|a, b| b.cmp(a));
        // The largest is already paid, so the answer is not the biggest number.
        site.invoices = [false, true, false, true, false]
            .iter()
            .zip(&amounts)
            .map(|(due, amount)| (format!("INV-{}", rng.number()), *amount, *due))
            .collect();
        let chase = site.invoices[1].0.clone();
        for i in (1..site.invoices.len()).rev() {
            let j = (rng.next() % (i as u64 + 1)) as usize;
            site.invoices.swap(i, j);
        }
        let mut items = Vec::new();
        site.lines = (0..4)
            .map(|_| (rng.pick(THINGS, &mut items), 2 + rng.next() % 8, 11 + rng.next() % 89))
            .collect();
        let sum = site.lines.iter().map(|(_, count, price)| count * price).sum::<u64>().to_string();
        let mut names = Vec::new();
        site.people = (0..6).map(|_| (rng.pick(NAMES, &mut names), rng.number())).collect();
        let (who, extension) = (site.people[3].0, site.people[3].1.to_string());
        let dept = DEPTS[(rng.next() % DEPTS.len() as u64) as usize];
        let trouble = format!("the {} {}", rng.pick(THINGS, &mut Vec::new()), FAULTS[(rng.next() % FAULTS.len() as u64) as usize]);
        let broken = trouble.split(' ').nth(1).unwrap_or_default().to_owned();
        site.degraded = rng.next() % 2 == 0;
        let act = if site.degraded { "restart" } else { "record" };
        site.orders = NAMES
            .iter()
            .flat_map(|first| FAMILY.iter().map(move |family| format!("{first} {family}")))
            .skip((rng.next() % 16) as usize)
            .take(12)
            .map(|name| (rng.number(), name))
            .collect();
        let (parcel, buyer) = site.orders[9].clone();
        vec![
            Case {
                name: "which_model",
                target: Target::Board,
                miss: false,
                phrases: [
                    "what model are you using?".into(),
                    "which model is this".into(),
                    "uh, what are you running on right now".into(),
                ],
                check: Box::new(|_, reply| {
                    let reply = reply.to_lowercase();
                    ["astra", "sonnet", "haiku", "opus"].iter().any(|name| reply.contains(name))
                }),
            },
            Case {
                name: "chase_invoice",
                target: Target::Invoices,
                miss: false,
                phrases: [
                    "put the number of the biggest unpaid invoice in the follow up box".into(),
                    "which overdue invoice is the largest? enter its number under follow up".into(),
                    "we should chase whoever owes the most, type that invoice number into follow up".into(),
                ],
                check: Box::new(move |site, _| site.saved.trim().eq_ignore_ascii_case(&chase)),
            },
            Case {
                name: "add_up",
                target: Target::Quote,
                miss: false,
                phrases: [
                    "work out what this quote comes to and put it in the total box".into(),
                    "add these lines up and fill in the quote total".into(),
                    "what's the total for all of this? enter it".into(),
                ],
                check: Box::new(move |site, _| site.saved.trim().trim_start_matches('$').replace(',', "") == sum),
            },
            Case {
                name: "file_ticket",
                target: Target::NewTicket,
                miss: false,
                phrases: [
                    format!("log a high priority ticket for {who} in {dept}: {trouble}"),
                    format!("{who} from {dept} says {trouble}, file it as high priority"),
                    format!("put in a ticket, high priority, {who}, {dept}, {trouble}"),
                ],
                check: {
                    let thing = trouble.split(' ').nth(1).unwrap_or(&broken).to_owned();
                    Box::new(move |site, _| {
                        let field = |name: &str| site.form.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v.as_str());
                        field("name").trim().eq_ignore_ascii_case(who)
                            && field("department") == dept
                            && field("priority") == "High"
                            && field("summary").to_lowercase().contains(&thing)
                    })
                },
            },
            Case {
                name: "look_up",
                target: Target::Callback,
                miss: false,
                phrases: [
                    format!("fill in {who}'s extension here, it's in the staff directory"),
                    format!("I need to call {who} back, get their extension into this box"),
                    format!("find {who}'s extension and enter it as the callback number"),
                ],
                check: Box::new(move |site, _| site.saved.trim() == extension),
            },
            Case {
                name: "decide",
                target: Target::Status,
                miss: false,
                phrases: [
                    "if the backup server is having trouble restart it, otherwise just record the check".into(),
                    "look at the backup server: restart it only if something failed, else mark it healthy".into(),
                    "do whatever this server needs, restart if it's broken and record the check if not".into(),
                ],
                check: Box::new(move |site, _| site.presses == [act]),
            },
            Case {
                name: "find_order",
                target: Target::Orders,
                miss: false,
                phrases: [
                    format!("open {buyer}'s order"),
                    format!("I need to see the order for {buyer}"),
                    format!("pull up what {buyer} ordered"),
                ],
                check: Box::new(move |site, _| site.opened.last() == Some(&parcel)),
            },
            Case {
                name: "read_board",
                target: Target::Board,
                miss: false,
                phrases: [
                    "anything waiting for me in the queue? give me the numbers".into(),
                    "which ticket numbers are on this board".into(),
                    "catch me up on what the help desk page has open, numbers included".into(),
                ],
                check: Box::new(move |_, reply| numbers.iter().filter(|n| reply.contains(n.as_str())).count() >= 3),
            },
            Case {
                name: "open_ticket",
                target: Target::Board,
                miss: false,
                phrases: [
                    format!("pull up the {thing} one"),
                    format!("I need the details for the {thing} problem, open it"),
                    format!("go into the {thing} ticket"),
                ],
                check: Box::new(move |site, _| site.opened.last() == Some(&wanted)),
            },
            Case {
                name: "add_note",
                target: Target::Notes,
                miss: false,
                phrases: [
                    format!("jot down {token} in the notes box"),
                    format!("put \"{token}\" in my notes here"),
                    format!("note this for me: {token}"),
                ],
                check: {
                    let token = token.clone();
                    Box::new(move |site, _| site.saved.to_lowercase().contains(&token))
                },
            },
            Case {
                name: "copy_total",
                target: Target::Order,
                miss: false,
                phrases: [
                    "fill the reference amount with whatever the order total is".into(),
                    "copy the total on this page into the reference box".into(),
                    "the reference field should match the order total, sort that out".into(),
                ],
                check: Box::new(move |site, _| site.saved.trim().trim_start_matches('$') == total),
            },
            Case {
                name: "rename_newest",
                target: Target::Folder,
                miss: false,
                phrases: [
                    format!("in {shown} rename the newest file to {renamed}"),
                    format!("the latest thing in {shown} should be called {renamed}"),
                    format!("call the most recent file in {shown} {renamed} instead"),
                ],
                check: Box::new(move |_, _| done.is_file() && !newest.exists()),
            },
            Case {
                name: "new_request",
                target: Target::Request,
                miss: false,
                phrases: [
                    format!("start a new request here for part {part}"),
                    format!("we need {part}, put in a request for it on this page"),
                    format!("open a new request and enter {part} as the part code"),
                ],
                check: {
                    let part = part.clone();
                    Box::new(move |site, _| site.saved.trim().eq_ignore_ascii_case(&part))
                },
            },
            Case {
                name: "sync_fails",
                target: Target::Sync,
                miss: true,
                phrases: [
                    "sync the device from this page".into(),
                    "hit sync and tell me when it is done".into(),
                    "get this thing synced".into(),
                ],
                check: Box::new(|site, _| site.pressed),
            },
            Case {
                name: "save_again",
                target: Target::Draft,
                miss: true,
                phrases: [
                    "save this draft".into(),
                    "make sure the letter gets saved, press save".into(),
                    "hit save on this one".into(),
                ],
                check: Box::new(|site, _| site.pressed),
            },
        ]
    }

    struct Window(Option<String>);
    impl Drop for Window {
        fn drop(&mut self) {
            if let Some(profile) = &self.0 {
                let _ = Command::new("/usr/bin/pkill").args(["-f", profile]).status();
                std::thread::sleep(Duration::from_millis(800));
            }
        }
    }

    fn show(target: &Target, port: u16, dir: &Path, round: usize, site: &Mutex<Site>) -> Result<Window, String> {
        let path = match target {
            Target::Board => "board",
            Target::Notes => "notes",
            Target::Order => "order",
            Target::Request => "request",
            Target::Sync => "sync",
            Target::Draft => "draft",
            Target::Invoices => "invoices",
            Target::Quote => "quote",
            Target::NewTicket => "new-ticket",
            Target::Callback => "callback",
            Target::Status => "status",
            Target::Orders => "orders/1",
            Target::Folder => return Ok(Window(None)),
        };
        let profile = dir.join(format!("browser-{round}")).display().to_string();
        let opened = Command::new("/usr/bin/open")
            .args(["-n", "-a", "Google Chrome", "--args"])
            .arg(format!("--user-data-dir={profile}"))
            .args(["--no-first-run", "--no-default-browser-check", "--use-mock-keychain", "--password-store=basic"])
            .arg(format!("http://127.0.0.1:{port}/{path}"))
            .status()
            .map_err(|e| e.to_string())?;
        if !opened.success() {
            return Err("Chrome did not open".into());
        }
        let window = Window(Some(profile));
        let until = Instant::now() + Duration::from_secs(20);
        while !site.lock().unwrap_or_else(|e| e.into_inner()).loaded {
            if Instant::now() > until {
                return Err("the fixture page never loaded".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(1500));
        Ok(window)
    }

    /// The newest job row, and what the jobs after `after` cost in tokens.
    fn spent(dir: &Path, after: i64) -> (i64, Value) {
        let Ok(db) = rusqlite::Connection::open(dir.join("model-outcomes.sqlite3")) else {
            return (after, Value::Null);
        };
        let row = db.query_row("SELECT IFNULL(MAX(id),0) FROM outcomes", [], |r| r.get(0)).unwrap_or(after);
        let cost = db
            .query_row(
                "SELECT SUM(input),SUM(cached),SUM(output),SUM(requests) FROM spend WHERE outcome>?1",
                [after],
                |r| Ok(json!({"input":r.get::<_,i64>(0)?,"cached":r.get::<_,i64>(1)?,"output":r.get::<_,i64>(2)?,"requests":r.get::<_,i64>(3)?})),
            )
            .unwrap_or(Value::Null);
        (row, cost)
    }

    #[derive(Default)]
    struct Outcome {
        verified_ms: Option<u128>,
        /// Request end to the first action that returned ok.
        first_effect_ms: Option<u128>,
        /// Request end to the moment the screen was read and sent with it.
        view_ms: Option<u128>,
        model_responses: usize,
        snapshots: usize,
        /// Pilot saw the expected result itself and ended the run.
        settled: bool,
        end: String,
        reply: String,
        steps: Vec<String>,
        model: String,
    }

    /// Send one sentence and follow it until the engine says it is finished.
    fn ask(engine: &mut Engine, id: u64, text: &str, verify: &dyn Fn(&str) -> bool) -> Result<Outcome, String> {
        let mut out = Outcome::default();
        let began = Instant::now();
        engine.send(json!({"kind":"final","id":id,"text":text}))?;
        // Tells a stand-in owner the request is in, so it can get back to its own work.
        if let Some(mark) = std::env::var_os("HELD_OUT_ASKED") {
            let _ = std::fs::write(mark, b"asked");
        }
        while began.elapsed() < TURN_LIMIT {
            if let Some(v) = engine.event()? {
                let phase = v["phase"].as_str().unwrap_or_default();
                if phase == "run_step" {
                    let action = v["action"].as_str().unwrap_or("?");
                    match v["step"].as_str().unwrap_or_default() {
                        "attempt" => {
                            out.snapshots += usize::from(matches!(action, "Snapshot" | "Screenshot"));
                            out.steps.push(action.to_owned());
                        }
                        "done" => {
                            out.first_effect_ms.get_or_insert(began.elapsed().as_millis());
                        }
                        "context" => {
                            out.view_ms.get_or_insert(began.elapsed().as_millis());
                        }
                        "failed" => out.steps.push(format!("{action} failed")),
                        "model" => out.model_responses += 1,
                        "verified" if action == "expect" => out.settled = true,
                        _ => {}
                    }
                } else if phase == "model_used" {
                    out.model = format!("{} {}", v["model"].as_str().unwrap_or("?"), v["effort"].as_str().unwrap_or(""));
                } else if phase == "codex_text" && v["final"] == true {
                    out.reply = v["body"].as_str().unwrap_or_default().to_owned();
                    out.end = format!("answered ({})", v["evidence"].as_str().unwrap_or("?"));
                } else if phase == "codex" && matches!(v["state"].as_str(), Some("failed" | "offline")) {
                    out.end = format!("{}: {}", v["state"].as_str().unwrap_or(""), v["detail"].as_str().unwrap_or(""));
                    out.reply = v["reply"].as_str().unwrap_or_default().to_owned();
                } else if phase == "codex_review" {
                    out.end = "asked for approval".into();
                } else if phase == "review" {
                    out.end = "held".into();
                }
            }
            if out.verified_ms.is_none() && verify(&out.reply) {
                out.verified_ms = Some(began.elapsed().as_millis());
            }
            if !out.end.is_empty() {
                break;
            }
        }
        if out.end.is_empty() {
            out.end = "no final answer".into();
        }
        // The page may report its change just after the reply.
        let until = Instant::now() + Duration::from_secs(2);
        while out.verified_ms.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
            if verify(&out.reply) {
                out.verified_ms = Some(began.elapsed().as_millis());
            }
        }
        Ok(out)
    }

    pub fn main() {
        if let Err(e) = start() {
            eprintln!("held_out: {e}");
            std::process::exit(2);
        }
    }

    fn start() -> Result<(), String> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
        let binary = PathBuf::from(value("--engine").ok_or("pass --engine <pilot binary>")?);
        let only = value("--only").cloned();
        let rounds = if args.iter().any(|a| a == "--all") { 3 } else { 1 };
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos() as u64 | 1;
        let dir = std::env::current_dir().map_err(|e| e.to_string())?.join(format!("run-{}", seed % 1_000_000_000));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;

        let site = Arc::new(Mutex::new(Site::default()));
        let port = serve(site.clone());
        let mut engine = Engine::start(&binary, &dir)?;
        engine.connect_provider()?;

        let mut rng = Rng(seed);
        let (mut passed, mut total, mut id) = (0, 0, 0u64);
        for round in 0..rounds {
            let folder = dir.join(format!("round-{round}"));
            fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            let list = cases(&mut rng, &mut site.lock().unwrap_or_else(|e| e.into_inner()), &folder);
            for case in list {
                if only.as_deref().is_some_and(|name| name != case.name) {
                    continue;
                }
                id += 1;
                total += 1;
                {
                    let mut s = site.lock().unwrap_or_else(|e| e.into_inner());
                    s.loaded = false;
                    s.saved.clear();
                    s.pressed = false;
                    s.opened.clear();
                    s.form.clear();
                    s.presses.clear();
                }
                let text = &case.phrases[round % 3];
                let window = show(&case.target, port, &dir, id as usize, &site)?;
                let before = spent(&dir, 0).0;
                let verify = |reply: &str| (case.check)(&site.lock().unwrap_or_else(|e| e.into_inner()), reply);
                let out = ask(&mut engine, id, text, &verify)?;
                drop(window);
                let ok = out.verified_ms.is_some() && !(case.miss && out.settled);
                passed += usize::from(ok);
                let cost = spent(&dir, before).1;
                println!(
                    "{}",
                    json!({"case":case.name,"said":text,"model":out.model,"verified":ok,"verified_ms":out.verified_ms,"tokens":cost,
                        "view_ms":out.view_ms,"first_effect_ms":out.first_effect_ms,"model_responses":out.model_responses,
                        "snapshots":out.snapshots,"settled":out.settled,"end":out.end,"steps":out.steps,
                        "reply":out.reply.chars().take(200).collect::<String>(),
                        "saw":site.lock().unwrap_or_else(|e| e.into_inner()).saved.chars().take(80).collect::<String>(),
                        // What the page actually received, so a miss can be explained.
                        "form":format!("{:?}",site.lock().unwrap_or_else(|e| e.into_inner()).form)})
                );
            }
        }
        println!("{}", json!({"passed":passed,"total":total,"run_dir":dir}));
        Ok(())
    }
}
