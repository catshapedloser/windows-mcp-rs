//! One agent may listen. A single request leaves no backlog. The opt-in
//! stream keeps a short, same-connection queue while its caller is working.
//! No history, transcripts on disk, cross-connection or pre-claim delivery.
use crate::{client::Client, interrupt};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::sync::watch;
type R<T> = Result<T, &'static str>;
const BUSY: &str = "Another agent is already listening";
const EMPTY: &str = "No Pilot instruction during the requested interval";
const STOPPED: &str = "Pilot stopped";
const CAP: usize = 16;
const GRACE: Duration = Duration::from_secs(25);

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    One,
    Stream,
}
#[derive(Clone, Copy)]
enum Status {
    Waiting,
    Working(Instant),
}
struct Listener {
    who: Weak<Client>,
    mode: Mode,
    status: Status,
    generation: u64,
    epoch: u64,
    queue: VecDeque<Value>,
}
impl Listener {
    fn owns(&self, who: &Arc<Client>) -> bool {
        self.who.ptr_eq(&Arc::downgrade(who))
    }
    fn active(&self) -> bool {
        self.epoch == interrupt::global().generation()
            && !interrupt::global().is_aborted()
            && self.who.strong_count() != 0
            && match self.status {
                Status::Waiting => true,
                Status::Working(until) => Instant::now() < until,
            }
    }
}
pub struct Inbox {
    inner: Mutex<Option<Listener>>,
    sequence: std::sync::atomic::AtomicU64,
    changed: watch::Sender<()>,
}
impl Inbox {
    fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            sequence: std::sync::atomic::AtomicU64::new(0),
            changed: watch::channel(()).0,
        }
    }
    fn current(&self) -> MutexGuard<'_, Option<Listener>> {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|s| !s.active()) {
            slot.take();
            self.changed.send_replace(());
        }
        slot
    }
    pub fn count(&self) -> usize {
        usize::from(self.current().is_some())
    }
    pub fn clear(&self) {
        self.current().take();
        self.changed.send_replace(());
    }
    pub fn release(&self, who: &Arc<Client>) -> R<()> {
        let mut slot = self.current();
        if let Some(s) = slot.as_ref() {
            if !s.owns(who) {
                return Err(BUSY);
            }
            slot.take();
            self.changed.send_replace(());
        }
        Ok(())
    }
    fn begin(&self, who: &Arc<Client>, mode: Mode) -> R<Ticket<'_>> {
        let mut slot = self.current();
        if interrupt::global().is_aborted() {
            return Err(STOPPED);
        }
        let seq = self
            .sequence
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(s) = slot.as_mut() {
            if !s.owns(who)
                || s.mode != Mode::Stream
                || mode != Mode::Stream
                || matches!(s.status, Status::Waiting)
            {
                return Err(BUSY);
            }
            s.generation = seq;
            s.status = Status::Waiting;
        } else {
            *slot = Some(Listener {
                who: Arc::downgrade(who),
                mode,
                status: Status::Waiting,
                generation: seq,
                epoch: interrupt::global().generation(),
                queue: VecDeque::new(),
            })
        }
        Ok(Ticket {
            router: self,
            seq,
            committed: false,
        })
    }
    pub fn deliver(&self, mut packet: Value) -> R<usize> {
        let mut slot = self.current();
        let Some(s) = slot.as_mut() else {
            return Err("No agent listening");
        };
        if s.mode == Mode::One && !s.queue.is_empty() {
            return Err("Agent is busy");
        }
        // A direct correction supersedes a direction the agent hasn't even
        // received yet. Preserve unrelated work ahead of it in order.
        if s.mode == Mode::Stream && packet["revision"] == true {
            if let Some(prior) = s.queue.pop_back() {
                packet["supersedes"] = prior["id"].clone();
            }
        }
        if s.queue.len() >= CAP {
            return Err("Agent inbox full");
        }
        s.queue.push_back(packet);
        let depth = s.queue.len();
        self.changed.send_replace(());
        Ok(depth)
    }
    async fn receive(&'static self, who: &Arc<Client>, mode: Mode, timeout: Duration) -> R<Value> {
        let mut events = self.changed.subscribe();
        let mut ticket = self.begin(who, mode)?;
        super::notify("ready", "Agent listening");
        let read = async {
            loop {
                if let Some(v) = ticket.pop()? {
                    return Ok(v);
                }
                tokio::select! {
                    biased;
                    _=interrupt::global().cancelled()=>return Err(STOPPED),
                    x=events.changed()=>{x.map_err(|_|STOPPED)?;},
                }
            }
        };
        tokio::time::timeout(timeout, read)
            .await
            .map_err(|_| EMPTY)?
    }
}
struct Ticket<'a> {
    router: &'a Inbox,
    seq: u64,
    committed: bool,
}
impl Ticket<'_> {
    fn pop(&mut self) -> R<Option<Value>> {
        let mut slot = self.router.current();
        let s = slot
            .as_mut()
            .filter(|s| s.generation == self.seq)
            .ok_or(STOPPED)?;
        let Some(mut msg) = s.queue.pop_front() else {
            return Ok(None);
        };
        if s.mode == Mode::Stream {
            s.status = Status::Working(Instant::now() + GRACE);
            msg["waiting"] = json!(s.queue.len());
            msg["listen_again_ms"] = json!(GRACE.as_millis());
        } else {
            slot.take();
        }
        self.committed = true;
        Ok(Some(msg))
    }
}
impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut slot = self.router.current();
            if slot.as_ref().is_some_and(|s| s.generation == self.seq) {
                slot.take();
            }
        }
    }
}
pub fn inbox() -> &'static Inbox {
    static SLOT: OnceLock<Inbox> = OnceLock::new();
    SLOT.get_or_init(Inbox::new)
}
pub fn owns_condition(args: &Value) -> bool {
    matches!(
        args["condition"].as_str(),
        Some("pilot_request" | "pilot_stream" | "pilot_disconnect")
    )
}
pub async fn next(args: &Value) -> crate::tools::R<crate::tools::Out> {
    use crate::tools::Out;
    let who = crate::client::current().unwrap_or_else(Client::fresh);
    if args["condition"] == "pilot_disconnect" {
        inbox().release(&who)?;
        super::notify("ready", "Ready");
        return Ok(Out::Text("Pilot listener released".into()));
    }
    let secs = args["timeout"].as_f64().unwrap_or(30.).clamp(0.1, 300.);
    let mode = if args["condition"] == "pilot_stream" {
        Mode::Stream
    } else {
        Mode::One
    };
    let msg = inbox()
        .receive(&who, mode, Duration::from_secs_f64(secs))
        .await?;
    if mode == Mode::Stream {
        // Purge stale contents even with no further traffic. Dropping the
        // session also revokes it. A stale timer never removes a new ticket.
        tokio::spawn(async {
            tokio::time::sleep(GRACE + Duration::from_millis(5)).await;
            let expired = {
                let mut slot = inbox().inner.lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|s| !s.active()) {
                    slot.take();
                    true
                } else {
                    false
                }
            };
            if expired {
                super::notify("listener_closed", "Agent disconnected")
            }
        });
    }
    Ok(Out::Text(msg.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn burst_keeps_order_and_removes_only_the_superseded_item() {
        let r = Inbox::new();
        let a = Client::fresh();
        let b = Client::fresh();
        assert!(r.deliver(json!({"id":1})).is_err());
        let mut t = r.begin(&a, Mode::Stream).unwrap();
        assert!(r.begin(&a, Mode::Stream).is_err());
        r.deliver(json!({"id":2})).unwrap();
        assert_eq!(t.pop().unwrap().unwrap()["id"], 2);
        for id in 3..=5 {
            r.deliver(json!({"id":id})).unwrap();
        }
        r.deliver(json!({"id":6,"revision":true})).unwrap();
        assert!(r.begin(&b, Mode::Stream).is_err());
        assert!(r.release(&b).is_err());
        for id in [3, 4, 6] {
            let v = r.begin(&a, Mode::Stream).unwrap().pop().unwrap().unwrap();
            assert_eq!(v["id"], id);
            if id == 6 {
                assert_eq!(v["supersedes"], 5);
                assert_eq!(v["waiting"], 0);
            }
        }
        r.deliver(json!({"id":7})).unwrap();
        drop(a);
        assert_eq!(r.count(), 0);
        let mut t = r.begin(&b, Mode::One).unwrap();
        assert!(t.pop().unwrap().is_none());
        r.deliver(json!({"id":8})).unwrap();
        assert!(r.deliver(json!({"id":9})).is_err());
        assert_eq!(t.pop().unwrap().unwrap()["id"], 8);
        assert!(r.deliver(json!({"id":10})).is_err());
    }
    #[test]
    fn bounded_stream_timeout_and_stop() {
        let r = Inbox::new();
        let a = Client::fresh();
        let mut t = r.begin(&a, Mode::Stream).unwrap();
        for i in 0..CAP {
            assert_eq!(r.deliver(json!({"id":i})), Ok(i + 1))
        }
        assert!(r.deliver(json!({"id":50})).is_err());
        assert_eq!(t.pop().unwrap().unwrap()["waiting"], CAP - 1);
        r.current().as_mut().unwrap().status = Status::Working(Instant::now());
        assert_eq!(r.count(), 0);
        let mut t = r.begin(&a, Mode::Stream).unwrap();
        r.clear();
        assert!(t.pop().is_err());
        let next = r.begin(&a, Mode::One).unwrap();
        drop(t);
        assert_eq!(r.count(), 1);
        drop(next);
        assert_eq!(r.count(), 0);
    }
}
