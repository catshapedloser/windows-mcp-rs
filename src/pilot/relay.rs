//! Keep a desktop client's stdio transport intact while its local Pilot
//! restarts. Only a minimal MCP greeting is reconstructed. A request that
//! might already have reached the computer must never be replayed.
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    time::{Duration, Instant},
};

const REPLY_LIMIT: u64 = 96 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 128;
const LOST:&str="Pilot restarted before confirming this request. Inspect the current app state before retrying.";
const OFFLINE: &str = "The Mac app is offline. Nothing was sent. Open Pilot to reconnect.";
struct Line(Vec<u8>);
impl Drop for Line {
    fn drop(&mut self) {
        crate::vision_ring::zeroize_slice(&mut self.0)
    }
}
fn read_line(input: &mut impl BufRead, limit: u64) -> io::Result<Option<Line>> {
    let mut line = Line(Vec::with_capacity(1024));
    let size = input.take(limit).read_until(b'\n', &mut line.0)?;
    if size == 0 {
        return Ok(None);
    }
    if size as u64 == limit || !line.0.ends_with(b"\n") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(line))
}
#[derive(Clone, Copy)]
enum Peer {
    Client,
    Engine(u64),
}
type Event = (Peer, io::Result<Option<Line>>);
fn read(mut input: impl BufRead, peer: Peer, sender: SyncSender<Event>, limit: u64) {
    loop {
        let item = read_line(&mut input, limit);
        let done = !matches!(item, Ok(Some(_)));
        if sender.send((peer, item)).is_err() || done {
            return;
        }
    }
}

#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: Option<String>,
}
fn header(line: &Line) -> Option<Header> {
    serde_json::from_slice(&line.0).ok()
}
fn greeting(line: &Line) -> Option<Value> {
    // Ignore everything but public protocol fields. In particular, there is
    // no need to retain extensions or the rest of the initialize payload.
    let v: Value = serde_json::from_slice(&line.0).ok()?;
    let p = &v["params"];
    let short = |key: &Value| {
        key.as_str()
            .unwrap_or_default()
            .chars()
            .take(64)
            .collect::<String>()
    };
    Some(
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":short(&p["protocolVersion"]),"capabilities":{},
            "clientInfo":{"name":short(&p["clientInfo"]["name"]),"version":short(&p["clientInfo"]["version"])}
        }}),
    )
}
#[derive(Debug, PartialEq, Eq)]
enum Pending {
    Greeting(Value),
    Request(Value),
}
impl Pending {
    fn id(&self) -> &Value {
        match self {
            Self::Greeting(id) | Self::Request(id) => id,
        }
    }
}
#[derive(Default)]
struct Ledger {
    greeting: Option<Value>,
    requests: Vec<Pending>,
}
impl Ledger {
    fn remember(&mut self, line: &Line) -> io::Result<()> {
        let Some(h) = header(line) else { return Ok(()) };
        if let Some(id) = h.id {
            let hello = (h.method.as_deref() == Some("initialize"))
                .then(|| greeting(line))
                .flatten();
            // Some hosts send the identical greeting twice before reading
            // either response. Both are safe to acknowledge. Do not extend
            // that exception to a duplicated action or a changed identity.
            let duplicate = self.requests.iter().find(|req| req.id() == &id);
            let same_hello = matches!(duplicate, Some(Pending::Greeting(_)))
                && hello.is_some()
                && self.greeting == hello;
            if self.requests.len() >= MAX_IN_FLIGHT || (duplicate.is_some() && !same_hello) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let pending = if hello.is_some() {
                self.greeting = hello;
                Pending::Greeting(id)
            } else {
                Pending::Request(id)
            };
            self.requests.push(pending);
        }
        Ok(())
    }
    fn answer(&mut self, line: &Line) {
        if let Some(id) = header(line).and_then(|h| h.id) {
            if let Some(i) = self.requests.iter().position(|x| x.id() == &id) {
                self.requests.swap_remove(i);
            }
        }
    }
    fn fail(&mut self, output: &mut impl Write, reason: &str) -> io::Result<()> {
        for req in self.requests.drain(..) {
            let id = req.id();
            let error = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":reason}});
            writeln!(output, "{error}")?;
        }
        output.flush()
    }
}
struct Link {
    epoch: u64,
    writer: UnixStream,
}
impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.writer.shutdown(Shutdown::Both);
    }
}
impl Link {
    fn start(
        mut stream: UnixStream,
        queue: &SyncSender<Event>,
        epoch: u64,
        hello: Option<&Value>,
    ) -> io::Result<Self> {
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        if let Some(h) = hello {
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            writeln!(&mut stream, "{h}")?;
            let reply = read_line(&mut reader, 1024 * 1024)?.ok_or(io::ErrorKind::UnexpectedEof)?;
            let got: Value = serde_json::from_slice(&reply.0)?;
            if got["id"] != 0 || !got["result"]["protocolVersion"].is_string() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            stream
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")?;
            stream.set_read_timeout(None)?;
        }
        let sender = queue.clone();
        std::thread::Builder::new()
            .name("pilot-replies".into())
            .spawn(move || read(reader, Peer::Engine(epoch), sender, REPLY_LIMIT))?;
        Ok(Self {
            writer: stream,
            epoch,
        })
    }
}
enum State {
    Online(Link),
    Recovering { next: Instant, delay: Duration },
}
impl State {
    fn disconnected() -> Self {
        Self::Recovering {
            next: Instant::now(),
            delay: Duration::from_millis(45),
        }
    }
    fn epoch(&self) -> Option<u64> {
        match self {
            Self::Online(link) => Some(link.epoch),
            _ => None,
        }
    }
}
pub(super) fn run(
    stream: UnixStream,
    connect: impl Fn() -> io::Result<UnixStream>,
) -> io::Result<()> {
    let (queue, events) = mpsc::sync_channel(4);
    let sender = queue.clone();
    std::thread::Builder::new()
        .name("pilot-client".into())
        .spawn(move || read(io::stdin().lock(), Peer::Client, sender, super::LIMIT))?;
    pump(stream, connect, queue, events, io::stdout().lock())
}
fn pump(
    stream: UnixStream,
    connect: impl Fn() -> io::Result<UnixStream>,
    queue: SyncSender<Event>,
    events: Receiver<Event>,
    mut output: impl Write,
) -> io::Result<()> {
    let mut epoch = 1u64;
    let mut session = Ledger::default();
    let mut state = State::Online(Link::start(stream, &queue, epoch, None)?);
    let mut ended = false;
    loop {
        let (from, row) = match &mut state {
            State::Online(_) => events.recv().map_err(|_| io::ErrorKind::BrokenPipe)?,
            State::Recovering { next, delay } => {
                if ended {
                    return Ok(());
                }
                if Instant::now() >= *next {
                    epoch += 1;
                    match connect()
                        .and_then(|s| Link::start(s, &queue, epoch, session.greeting.as_ref()))
                    {
                        Ok(link) => {
                            state = State::Online(link);
                            continue;
                        }
                        Err(_) => {
                            *next = Instant::now() + *delay;
                            *delay = (*delay * 2).min(Duration::from_secs(2));
                        }
                    }
                }
                match events.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(item) => item,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(_) => return Ok(()),
                }
            }
        };
        match from {
            Peer::Client => {
                let Some(line) = row? else {
                    ended = true;
                    if let State::Online(link) = &state {
                        let _ = link.writer.shutdown(Shutdown::Write);
                    }
                    continue;
                };
                session.remember(&line)?;
                if let State::Online(link) = &mut state {
                    if link.writer.write_all(&line.0).is_err() {
                        state = State::disconnected();
                        session.fail(&mut output, LOST)?;
                    }
                } else {
                    session.fail(&mut output, OFFLINE)?;
                }
            }
            Peer::Engine(n) if state.epoch() == Some(n) => {
                if let Ok(Some(line)) = row {
                    session.answer(&line);
                    output.write_all(&line.0)?;
                    output.flush()?;
                } else {
                    if ended {
                        session.fail(&mut output, LOST)?;
                        return Ok(());
                    }
                    state = State::disconnected();
                    session.fail(&mut output, LOST)?;
                }
            }
            Peer::Engine(_) => (), // delayed reader shutdown from the prior transport
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(v: Value) -> Event {
        (Peer::Client, Ok(Some(Line(format!("{v}\n").into_bytes()))))
    }
    #[test]
    fn repeated_greeting_does_not_drop_the_client_or_allow_duplicate_actions() {
        let mut ledger = Ledger::default();
        let frame = |s: &str| Line(s.as_bytes().to_vec());
        let hello =
            frame(r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"client"}}}"#);
        let other =
            frame(r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"different"}}}"#);
        let action = frame(r#"{"id":1,"method":"tools/call"}"#);
        let reply = frame(r#"{"id":1,"result":{}}"#);
        ledger.remember(&hello).unwrap();
        ledger.remember(&hello).unwrap();
        assert!(ledger.remember(&other).is_err());
        assert!(ledger.remember(&action).is_err());
        ledger.answer(&reply);
        assert_eq!(ledger.requests.len(), 1);
        ledger.answer(&reply);
        assert!(ledger.requests.is_empty());
        ledger.remember(&action).unwrap();
        assert!(ledger.remember(&action).is_err());
        assert!(ledger.remember(&hello).is_err());
        ledger.answer(&reply);
        assert!(ledger.requests.is_empty());
    }
    fn receive(input: &mut impl BufRead) -> Value {
        let row = read_line(input, 8 * 1024).unwrap().unwrap();
        serde_json::from_slice(&row.0).unwrap()
    }
    fn reader(socket: UnixStream) -> BufReader<UnixStream> {
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        BufReader::new(socket)
    }
    #[test]
    fn idle_restart_restores_only_the_greeting_and_never_replays_work() {
        let (queue, events) = mpsc::sync_channel(4);
        let (engine, transport) = UnixStream::pair().unwrap();
        let (expected, fresh) = UnixStream::pair().unwrap();
        let (out, client) = UnixStream::pair().unwrap();
        let (a, b) = mpsc::channel();
        a.send(fresh).unwrap();
        let sender = queue.clone();
        let server = std::thread::spawn(move || {
            pump(
                transport,
                || {
                    b.recv()
                        .map_err(|_| io::ErrorKind::ConnectionRefused.into())
                },
                sender,
                events,
                out,
            )
        });
        let mut original = reader(engine);
        let mut next = reader(expected);
        let mut client = reader(client);
        queue.send(item(json!({"id":"request one","method":"initialize","params":{"clientInfo":{"name":"Demo","version":"v4"},"protocolVersion":"2025-06-18","extension":"not part of the greeting"}}))).unwrap();
        let init = receive(&mut original);
        assert_eq!(init["id"], "request one");
        writeln!(
            original.get_mut(),
            "{}",
            json!({"id":"request one","result":{}})
        )
        .unwrap();
        assert_eq!(receive(&mut client)["id"], "request one");
        queue
            .send(item(
                json!({"id":17,"method":"tools/call","params":{"name":"Type"}}),
            ))
            .unwrap();
        assert_eq!(receive(&mut original)["id"], 17);
        drop(original);
        let error = receive(&mut client);
        assert_eq!(error["id"], 17);
        assert_eq!(error["error"]["message"], LOST);
        let greeting = receive(&mut next);
        assert_eq!(greeting["method"], "initialize");
        assert_eq!(greeting["params"]["clientInfo"]["name"], "Demo");
        assert!(greeting["params"].get("extension").is_none());
        writeln!(
            next.get_mut(),
            "{}",
            json!({"id":0,"result":{"protocolVersion":"2025-06-18"}})
        )
        .unwrap();
        assert_eq!(receive(&mut next)["method"], "notifications/initialized");
        queue
            .send(item(json!({"id":"foo","method":"ping"})))
            .unwrap();
        let latest = receive(&mut next);
        assert_eq!(latest["method"], "ping");
        assert_eq!(latest["id"], "foo");
        queue.send((Peer::Client, Ok(None))).unwrap();
        writeln!(next.get_mut(), "{}", json!({"id":"foo","result":{}})).unwrap();
        drop(next);
        assert_eq!(receive(&mut client)["id"], "foo");
        server.join().unwrap().unwrap();
    }
    #[test]
    fn partial_records_are_not_forwarded() {
        for mut text in [b"x".as_slice(), b"1234\n", b"abcde\n"] {
            assert!(read_line(&mut text, 5).is_err());
        }
        assert_eq!(
            read_line(&mut b"123\n".as_slice(), 5)
                .unwrap()
                .unwrap()
                .0
                .len(),
            4
        );
    }
}
