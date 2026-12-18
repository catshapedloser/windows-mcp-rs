//! Refresh the provider's catalog on the existing connection. Pages are staged
//! until the complete list is known. A late or partial list never changes a pin.
use super::{offers, Instant};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;
const INTERVAL: Duration = Duration::from_secs(300);
/// The first look comes early: Claude Code and the OpenAI list only report a few seconds after the
/// engine starts, and a newly reported model should be pickable well before five minutes.
const FIRST: Duration = Duration::from_secs(25);
const LIMIT: Duration = Duration::from_secs(12);

#[derive(Default)]
struct Pages {
    data: Vec<Value>,
    seen: HashSet<String>,
    cursors: HashSet<String>,
}
enum State {
    Ready(Instant),
    Reading {
        until: Instant,
        expected: String,
        pages: Pages,
    },
}
pub struct LiveCatalog {
    state: State,
    serial: u64,
}
pub enum Update {
    More(Value),
    Publish(Vec<Value>),
    Stale,
    Ignore,
}
impl LiveCatalog {
    pub fn new() -> Self {
        Self {
            state: State::Ready(Instant::now() + FIRST),
            serial: 0,
        }
    }
    pub fn deadline(&self) -> Instant {
        match &self.state {
            State::Ready(d) => *d,
            State::Reading { until, .. } => *until,
        }
    }
    fn page(&mut self, cursor: Value, pages: Pages, until: Instant) -> Value {
        self.serial = self.serial.wrapping_add(1);
        let expected = format!("pilot-models-{}", self.serial);
        let request = json!({"id":expected,"method":"model/list","params":{"limit":100,"includeHidden":false,"cursor":cursor}});
        self.state = State::Reading {
            until,
            expected,
            pages,
        };
        request
    }
    pub fn begin(&mut self) -> Option<Value> {
        if matches!(self.state, State::Reading { .. }) {
            return None;
        }
        Some(self.page(Value::Null, Pages::default(), Instant::now() + LIMIT))
    }
    pub fn tick(&mut self) -> Update {
        if self.deadline() > Instant::now() {
            return Update::Ignore;
        }
        if let Some(msg) = self.begin() {
            Update::More(msg)
        } else {
            self.state = State::Ready(Instant::now() + INTERVAL);
            Update::Stale
        }
    }
    pub fn accepts(msg: &Value) -> bool {
        msg["method"].is_null()
            && msg["id"]
                .as_str()
                .is_some_and(|s| s.starts_with("pilot-models-"))
    }
    pub fn accept(&mut self, msg: &Value) -> Update {
        if !matches!(&self.state,State::Reading{expected,..} if msg["id"]==*expected) {
            return Update::Ignore;
        }
        let State::Reading {
            until, mut pages, ..
        } = std::mem::replace(&mut self.state, State::Ready(Instant::now() + INTERVAL))
        else {
            unreachable!()
        };
        let result = &msg["result"];
        if Instant::now() >= until
            || !msg["error"].is_null()
            || !result["data"]
                .as_array()
                .is_some_and(|items| items.len() <= 100)
        {
            return Update::Stale;
        }
        for model in offers(result) {
            let Some(id) = model["id"].as_str() else {
                continue;
            };
            if pages.seen.insert(id.to_string()) {
                pages.data.push(model)
            }
        }
        match &result["nextCursor"] {
            Value::String(next) if !next.is_empty() => {
                if pages.cursors.len() >= 7
                    || next.len() > 8192
                    || !pages.cursors.insert(next.clone())
                {
                    return Update::Stale;
                }
                Update::More(self.page(json!(next), pages, until))
            }
            Value::Null | Value::String(_) if !pages.data.is_empty() => Update::Publish(pages.data),
            _ => Update::Stale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_is_atomic_coalesced_and_rejects_stale_results() {
        let mut c = LiveCatalog::new();
        let first = c.begin().unwrap();
        assert!(c.begin().is_none());
        let page = json!({"id":first["id"],"result":{"data":[{"id":"new"},{"id":"hidden","hidden":true}],"nextCursor":"next"}});
        let Update::More(second) = c.accept(&page) else {
            panic!()
        };
        assert!(matches!(c.accept(&page), Update::Ignore));
        let end = json!({"id":second["id"],"result":{"data":[{"id":"new"},{"id":"fast"}]}});
        let Update::Publish(items) = c.accept(&end) else {
            panic!()
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["id"], "fast");
        let id = c.begin().unwrap()["id"].clone();
        assert!(matches!(
            c.accept(&json!({"id":id,"error":{}})),
            Update::Stale
        ));
        assert!(matches!(c.accept(&end), Update::Ignore));
    }
    #[test]
    fn the_first_look_is_early_and_later_ones_keep_their_spacing() {
        let mut c = LiveCatalog::new();
        assert!(c.deadline() <= Instant::now() + FIRST);
        let first = c.begin().unwrap();
        let Update::Publish(_) = c.accept(&json!({"id":first["id"],"result":{"data":[{"id":"a"}]}})) else {
            panic!()
        };
        assert!(c.deadline() > Instant::now() + FIRST + Duration::from_secs(60));
    }
    #[test]
    fn catalog_can_timeout_without_stopping_an_active_turn() {
        let mut c = LiveCatalog::new();
        let _ = c.page(json!(null), Pages::default(), Instant::now() - LIMIT);
        assert!(matches!(c.tick(), Update::Stale));
        assert!(c.begin().is_some());
    }
}
