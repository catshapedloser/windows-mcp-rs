//! Protocol state for a single signed-in, ephemeral conversation. No tool
//! arguments or model-generated text can create or steer a turn.
use serde_json::{json, Value};
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Ready,
    Starting(u64),
    Running(String),
}
pub struct Conversation {
    pub thread: String,
    pub state: State,
    serial: u64,
    pending: VecDeque<(String, Vec<Value>)>,
    /// Words sent into a running turn and not yet acknowledged, then the ones
    /// it refused because it was already ending.
    steers: VecDeque<(u64, String, Vec<Value>)>,
    late: VecDeque<(String, Vec<Value>)>,
    pub text: String,
    pub last_message: String,
}
impl Conversation {
    pub fn new(thread: String) -> Self {
        Self {
            thread,
            state: State::Ready,
            serial: 20,
            pending: VecDeque::new(),
            steers: VecDeque::new(),
            late: VecDeque::new(),
            text: String::new(),
            last_message: String::new(),
        }
    }
    pub fn turn(&self) -> Option<&str> {
        if let State::Running(id) = &self.state {
            Some(id)
        } else {
            None
        }
    }
    /// Whether a turn event belongs to the running turn.
    pub fn owns(&self, p: &Value) -> bool {
        p["threadId"] == self.thread && self.turn().is_some_and(|id| p["turn"]["id"] == id)
    }
    pub fn current(&self, p: &Value) -> bool {
        p["threadId"] == self.thread && self.turn().is_some_and(|id| p["turnId"] == id)
    }
    #[cfg(test)]
    pub fn prompt(&mut self, text: String) -> Result<Option<Value>, &'static str> {
        self.direction(text, vec![])
    }
    pub fn direction(
        &mut self,
        text: String,
        extra: Vec<Value>,
    ) -> Result<Option<Value>, &'static str> {
        if text.trim().is_empty() || text.len() > 7_000 {
            return Err("Check the direction");
        }
        self.serial += 1;
        if matches!(self.state, State::Starting(_)) {
            if self.pending.len() >= 8 {
                return Err("Too many pending directions");
            }
            self.pending.push_back((text, extra));
            return Ok(None);
        }
        let mut input = vec![json!({"type":"text","text":text})];
        input.extend(extra);
        Ok(Some(match &self.state {
            State::Ready => {
                self.last_message.clear();
                self.text.clear();
                self.state = State::Starting(self.serial);
                json!({"id":self.serial,"method":"turn/start","params":{"threadId":self.thread,"input":input}})
            }
            State::Starting(_) => unreachable!(),
            State::Running(id) => {
                if self.steers.len() >= 8 { self.steers.pop_front(); }
                self.steers.push_back((self.serial, input[0]["text"].as_str().unwrap_or_default().to_owned(), input[1..].to_vec()));
                json!({"id":self.serial,"method":"turn/steer","params":{
                    "threadId":self.thread,"expectedTurnId":id,"input":input}})
            }
        }))
    }
    pub fn accepted(&mut self, id: u64) {
        self.steers.retain(|(sent, ..)| *sent != id);
    }
    /// The provider would not take these words. True when they were a steer,
    /// which is then kept for the next turn instead of being lost.
    pub fn refused(&mut self, id: u64) -> bool {
        let Some(at) = self.steers.iter().position(|(sent, ..)| *sent == id) else { return false };
        if let Some((_, text, extra)) = self.steers.remove(at) { self.late.push_back((text, extra)); }
        true
    }
    /// Once no turn is running, the refused words open the next one.
    pub fn resume(&mut self) -> Result<Vec<Value>, &'static str> {
        let mut output = vec![];
        if self.state != State::Ready { return Ok(output); }
        while let Some((line, extra)) = self.late.pop_front() {
            if let Some(message) = self.direction(line, extra)? { output.push(message); }
        }
        Ok(output)
    }
    pub fn started(&mut self, id: u64, turn: &str) -> Result<Vec<Value>, &'static str> {
        if self.state != State::Starting(id) {
            return Ok(vec![]);
        }
        if turn.is_empty() {
            return Err("Codex returned no turn");
        }
        self.state = State::Running(turn.into());
        let mut output = vec![];
        while let Some((line, extra)) = self.pending.pop_front() {
            if let Some(message) = self.direction(line, extra)? {
                output.push(message);
            }
        }
        Ok(output)
    }
    pub fn complete(&mut self, p: &Value) -> bool {
        if p["threadId"] != self.thread || !self.turn().is_some_and(|s| p["turn"]["id"] == s) {
            return false;
        }
        self.state = State::Ready;
        true
    }
    pub fn interrupt(&mut self)->Option<Value>{
        self.pending.clear();
        self.steers.clear();
        self.late.clear();
        let id=self.turn()?.to_owned();
        self.serial+=1;
        Some(json!({"id":self.serial,"method":"turn/interrupt","params":{"threadId":self.thread,"turnId":id}}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quick_correction_keeps_its_own_form() {
        let mut c = Conversation::new("thread".into());
        let first = c.direction("one".into(), vec![]).unwrap().unwrap();
        assert!(c
            .direction(
                "updated".into(),
                vec![json!({"type":"text","text":"bound controls"})]
            )
            .unwrap()
            .is_none());
        let packets = c.started(first["id"].as_u64().unwrap(), "t1").unwrap();
        assert_eq!(packets[0]["params"]["input"][1]["text"], "bound controls");
        assert_eq!(first["params"]["input"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn steer_before_start_and_reject_stale_completion() {
        let mut c = Conversation::new("thread".into());
        let start = c.prompt("first".into()).unwrap().unwrap();
        assert_eq!(start["method"], "turn/start");
        assert_eq!(c.prompt("other file".into()), Ok(None));
        assert!(c.started(3, "wrong").unwrap().is_empty());
        let corrections = c.started(start["id"].as_u64().unwrap(), "test").unwrap();
        assert_eq!(corrections.len(), 1);
        assert_eq!(corrections[0]["method"], "turn/steer");
        assert_eq!(corrections[0]["params"]["expectedTurnId"], "test");
        assert!(!c.complete(&json!({"threadId":"thread","turn":{"id":"earlier"}})));
        assert_eq!(c.interrupt().unwrap()["params"]["turnId"], "test");
        assert!(c.complete(&json!({"threadId":"thread","turn":{"id":"test"}})));
        assert!(c.interrupt().is_none());
        assert_eq!(
            c.prompt("next".into()).unwrap().unwrap()["method"],
            "turn/start"
        );
    }
    #[test]
    fn words_a_finishing_turn_refuses_open_the_next_one() {
        let mut c = Conversation::new("thread".into());
        let start = c.prompt("first".into()).unwrap().unwrap();
        c.started(start["id"].as_u64().unwrap(), "t1").unwrap();
        let steer = c.direction("and my number".into(), vec![]).unwrap().unwrap();
        assert!(c.refused(steer["id"].as_u64().unwrap()));
        assert!(c.resume().unwrap().is_empty(), "waits for the turn to end");
        assert!(c.complete(&json!({"threadId":"thread","turn":{"id":"t1"}})));
        let next = c.resume().unwrap();
        assert_eq!(next[0]["method"], "turn/start");
        assert_eq!(next[0]["params"]["input"][0]["text"], "and my number");
        assert!(!c.refused(999));
    }
}
