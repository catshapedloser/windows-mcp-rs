//! A short-lived AX binding for the current request. The provider can refer to
//! controls we actually observed, never supply a PID, path, script or key chord.
//! Window identity, user intent and control values are checked again locally.
use super::{availability, context_access::private_text, normalized};
use crate::{
    control::RunState,
    interrupt,
    mac::{
        ax::{self, El},
        sys,
    },
    AppState,
};

use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;
const MOVED: &str = "The window changed. I stopped before touching a different control.";
const CANCELLED: &str = "The direction changed. No further edits were made.";
const BLOCKED: &str = "I couldn’t match those edits to your request.";
const STOPPED: &str = "I couldn’t verify another change. I stopped here.";

mod answers;
pub(super) mod continuation;
pub(super) mod decision;
mod intent;
pub(super) mod live;
use answers::Questions;
use ax::controls::ControlMetadata;
mod literal;
mod note;
use intent::{any, Intent};
pub(super) use literal::{LocalLane, LocalTask};

fn unsuitable(s: &str) -> bool {
    private_text(s) || crate::privacy::global().match_sensitive_name(s).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Toggle,
    Button,
}
#[derive(Clone)]
struct Control {
    kind: Kind,
    name: String,
    value: Option<String>,
    rect: [i32; 4],
}
impl Control {
    fn same(&self, b: &Self) -> bool {
        self.name == b.name
            && self.kind == b.kind
            && self
                .rect
                .iter()
                .zip(&b.rect)
                .all(|(a, b)| a.abs_diff(*b) <= 2)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Write,
    Append,
    Check,
    Uncheck,
    Press,
}
struct Step {
    id: usize,
    action: Action,
    value: String,
}
struct Plan {
    form: String,
    steps: Vec<Step>,
}
enum Change {
    Text(String),
    Toggle(bool),
    Button,
}
fn toggle(el: &El) -> Option<bool> {
    el.f64_attr("AXValue")
        .and_then(|v| {
            if v == 0. {
                Some(false)
            } else if v == 1. {
                Some(true)
            } else {
                None
            }
        })
        .or_else(|| el.bool_attr("AXValue"))
}
fn name(el: &El) -> Option<String> {
    ["AXDescription", "AXTitle", "AXPlaceholderValue"]
        .iter()
        .find_map(|attr| {
            el.str_attr(attr)
                .filter(|s| !s.trim().is_empty() && s.len() <= 110)
        })
}
fn control(el: &El, role: &str) -> Option<Control> {
    let info = ControlMetadata::read(el);
    if info.role(el) != role {
        return None;
    }
    observed_control(el, role, &info)
}
fn observed_control(el: &El, role: &str, info: &ControlMetadata) -> Option<Control> {
    if !info.usable(el, role) {
        return None;
    }
    let name = info.caption(el)?;
    // A button label is visible metadata. Rules for editable field labels
    // must not hide navigation or math keys. Press is validated separately.
    if unsuitable(&name) || (role != "AXButton" && !intent::permitted_label(&name)) {
        return None;
    }
    let (kind, value) = match role {
        "AXTextField" | "AXTextArea" if el.settable("AXValue") => {
            let text = el.str_attr("AXValue")?;
            if private_text(&text) || text.len() > 3500 {
                return None;
            }
            (Kind::Text, Some(text))
        }
        "AXCheckBox" => (Kind::Toggle, Some(toggle(el)?.to_string())),
        "AXButton" => (Kind::Button, None),
        _ => return None,
    };
    let r = info.frame(el)?;
    if r.w() < 2 || r.h() < 2 {
        return None;
    }
    Some(Control {
        kind,
        name,
        value,
        rect: [r.left, r.top, r.w(), r.h()],
    })
}
// Form filling stays inside the form body. A live viewer may additionally
// expose named navigation buttons. Never include toolbar search queries,
// menu items or editable fields in the content of the document.
#[derive(Clone, Copy, PartialEq)]
enum Region {
    Form,
    Body,
    Toolbar,
}
impl Region {
    fn entering(self, role: &str) -> Option<Self> {
        match (self, role) {
            (Self::Form, "AXToolbar") => None,
            (_, "AXToolbar") => Some(Self::Toolbar),
            (Self::Toolbar, "AXGroup" | "AXSplitGroup" | "AXRadioGroup" | "AXButton") => {
                Some(Self::Toolbar)
            }
            (Self::Toolbar, _) => None,
            _ => Some(self),
        }
    }
}

struct Surface {
    calculator: bool,
    display: Option<String>,
    controls: Vec<(Control, El)>,
    reading: bool,
    words: Vec<(String, Option<ax::Rect>)>,
    nodes: usize,
    until: Instant,
}
impl Surface {
    fn walk(
        &mut self,
        node: El,
        depth: u32,
        region: Region,
        inspect: impl Fn(&El) -> ControlMetadata + Copy,
    ) -> Result<()> {
        if self.nodes >= 450
            || self.controls.len() >= 70
            || depth > 15
            || Instant::now() > self.until
        {
            return Err("This form is too large to bind reliably.");
        }
        self.nodes += 1;
        let info = inspect(&node);
        if info.hidden() {
            return Ok(());
        }
        let role = info.role(&node);
        let Some(region) = region.entering(&role) else {
            return Ok(());
        };
        match role.as_str() {
            "AXTextField" | "AXTextArea" | "AXCheckBox" | "AXButton" => {
                if let Some(c) = observed_control(&node, &role, &info) {
                    if region != Region::Toolbar || live::navigation_button(&normalized(&c.name)) {
                        self.controls.push((c, node))
                    }
                }
            }
            "AXScrollArea" if self.reading && self.calculator => {
                if let Some(value) = node
                    .str_attr("AXIdentifier")
                    .and_then(|id| {
                        id.strip_prefix("StandardInputView;value:")
                            .map(str::to_owned)
                    })
                    .filter(|n| {
                        !n.is_empty()
                            && n.chars().count() <= 80
                            && n.chars().any(|v| v.is_ascii_digit())
                            && n.chars().all(|v| {
                                v.is_ascii_digit()
                                    || ".,−-+eE ×÷/*%()^".contains(v)
                                    || v.is_whitespace()
                            })
                    })
                {
                    self.display = Some(value);
                }
                for child in info.children(&node) {
                    self.walk(child, depth + 1, region, inspect)?
                }
            }
            "AXStaticText" => {
                if self.reading && self.words.len() < 95 {
                    if let Some(t) = node
                        .str_attr("AXValue")
                        .or_else(|| info.caption(&node))
                        .filter(|t| !t.is_empty() && t.len() < 192 && !unsuitable(t))
                    {
                        self.words.push((t, info.frame(&node)));
                    }
                }
            }
            "AXWebArea" | "AXMenu" | "AXMenuBar" | "AXSecureTextField" | "AXSheet" | "AXDrawer"
            | "AXPasswordField" => {}
            _ => {
                for child in info.children(&node) {
                    self.walk(child, depth + 1, region, inspect)?
                }
            }
        }
        Ok(())
    }
    fn get(w: &sys::Win, reading: bool) -> Result<Self> {
        Self::observe(w, reading, Region::Body, ControlMetadata::read)
    }
    fn form(w: &sys::Win, reading: bool) -> Result<Self> {
        Self::observe(w, reading, Region::Form, ControlMetadata::read)
    }
    fn observe(
        w: &sys::Win,
        reading: bool,
        region: Region,
        inspect: impl Fn(&El) -> ControlMetadata + Copy,
    ) -> Result<Self> {
        let root = sys::resolve_ax_window_for(w)
            .filter(|el| el.window_id() == Some(w.id) && el.pid() == w.pid)
            .ok_or("Couldn’t identify the requested window.")?;
        let mut out = Self {
            calculator: w.app == "Calculator",
            display: None,
            controls: Vec::new(),
            reading,
            words: Vec::new(),
            nodes: 0,
            until: Instant::now() + Duration::from_millis(800),
        };
        out.walk(root, 0, region, inspect)?;
        Ok(out)
    }
}

fn permitted_window(w: &sys::Win) -> bool {
    let app = normalized(&w.app);
    if let Some(expected) = std::env::var_os("PILOT_LIMIT_WINDOW_PID") {
        if expected.to_string_lossy().parse::<i32>().ok() != Some(w.pid) {
            return false;
        }
    }
    w.id > 0
        && w.pid > 0
        && !app.is_empty()
        && !unsuitable(&w.app)
        && !unsuitable(&w.title)
        && !sys::is_browser(w)
        && !any(
            &app,
            &[
                "pilot",
                "terminal",
                "iterm",
                "iterm2",
                "powershell",
                "warp",
                "keychain",
                "settings",
                "system preferences",
                "passwords",
                "wallet",
                "securityagent",
                "authentication",
                "remote desktop",
                "rustdesk",
                "screen sharing",
                "shell",
                "script editor",
                "automator",
                "shortcuts",
                "xcode",
                "code",
                "codex",
                "claude",
                "gemini",
                "antigravity",
                "chatgpt",
                "cursor",
                "wezterm",
                "ghostty",
                "alacritty",
                "kitty",
            ],
        )
}
struct Form {
    ticket: String,
    intent: Intent,
    pid: i32,
    id: u32,
    app: String,
    title: String,
    fields: Vec<Control>,
    words: Vec<String>,
}
impl Form {
    fn bind(intent: Intent) -> Result<Option<Self>> {
        availability::require_desktop().map_err(|_| "Unlock this Mac to work in a window.")?;
        let choices = sys::windows_cg_only();
        let titles: Vec<_> = choices.iter().filter(|w| intent.names(&w.title)).collect();
        let by_name: Vec<_> = choices.iter().filter(|w| intent.names(&w.app)).collect();
        let front = if intent.front() {
            sys::focused_window_light()
        } else {
            None
        };
        let matches = if !titles.is_empty() { titles } else { by_name };
        let w = match matches.as_slice() {
            [w] => *w,
            [] if front.is_some() => front.as_ref().unwrap(),
            [] => return Ok(None),
            _ => return Err("Several windows match. Use the title of one window."),
        };
        if !permitted_window(w) {
            return Err("I can’t safely edit controls in that window.");
        }
        if !ax::trusted() {
            return Err("Allow Accessibility in Pilot to edit the form.");
        }
        let tree = Surface::form(w, intent.draft)?;
        let words = intent.labels(tree.words)?;
        let fields = tree
            .controls
            .into_iter()
            .map(|(c, _)| c)
            .collect::<Vec<_>>();
        if fields.is_empty() {
            return Err("I couldn’t identify any editable controls in that window.");
        }
        let ticket = crate::util::rand_token(8);
        Ok(Some(Self {
            ticket,
            intent,
            pid: w.pid,
            id: w.id,
            app: w.app.clone(),
            title: w.title.clone(),
            fields,
            words,
        }))
    }
    fn window(&self) -> Result<sys::Win> {
        sys::visible_window(self.id)
            .filter(|w| {
                w.pid == self.pid
                    && w.app == self.app
                    && w.title == self.title
                    && permitted_window(w)
            })
            .ok_or(MOVED)
    }
    fn plan(&self, plan: &Plan) -> Result<Vec<(Control, Change)>> {
        if plan.form != self.ticket || plan.steps.is_empty() || plan.steps.len() > 20 {
            return Err(BLOCKED);
        }
        let mut ids = HashSet::new();
        let mut steps = vec![];
        for (n, step) in plan.steps.iter().enumerate() {
            if !ids.insert(step.id)
                || (matches!(step.action, Action::Press) && n + 1 != plan.steps.len())
            {
                return Err(BLOCKED);
            }
            let field = self
                .fields
                .get(step.id.checked_sub(1).ok_or(BLOCKED)?)
                .ok_or(BLOCKED)?;
            if self
                .fields
                .iter()
                .filter(|c| c.kind == field.kind && normalized(&c.name) == normalized(&field.name))
                .count()
                != 1
            {
                return Err("Two controls have the same label. I left the form untouched.");
            }
            steps.push((field.clone(), self.intent.validate(step, field)?))
        }
        if self
            .fields
            .iter()
            .enumerate()
            .any(|(i, f)| self.intent.requested(f) && !ids.contains(&(i + 1)))
        {
            return Err("Part of the requested edit was missing. I left the form alone.");
        }
        Ok(steps)
    }
    fn execute(self, plan: Plan, live: impl Fn() -> bool) -> Evidence {
        static EXECUTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let Ok(_exclusive) = EXECUTING.try_lock() else {
            return Evidence {
                problem: Some("Another edit is in progress. I left this form alone."),
                ..Default::default()
            };
        };
        let mut receipt = Evidence::default();
        let result = (|| -> Result<()> {
            if !live() {
                return Err(CANCELLED);
            }
            let steps = self.plan(&plan)?;
            let surface = Surface::form(&self.window()?, self.intent.draft)?;
            if self.intent.labels(surface.words)? != self.words {
                return Err("The source changed while I was reading it. No fields changed.");
            }
            let mut work = Vec::new();
            for (before, change) in steps {
                let mut resolved = surface.controls.iter().filter(|(c, _)| before.same(c));
                let next = resolved.next().ok_or(MOVED)?;
                if resolved.next().is_some() || next.0.value != before.value {
                    return Err(MOVED);
                }
                work.push((before, change, next.1.clone()));
            }
            let _activity = interrupt::global().enter_automation();
            let started = Instant::now();
            let validate_all = || -> Result<()> {
                for (_, change, el) in &work {
                    if !live() {
                        return Err(CANCELLED);
                    }
                    if el.pid() != self.pid
                        || el.el_attr("AXWindow").and_then(|win| win.window_id()) != Some(self.id)
                    {
                        return Err(MOVED);
                    }
                    let valid = match change {
                        Change::Text(value) => el.str_attr("AXValue").as_ref() == Some(value),
                        Change::Toggle(state) => toggle(el) == Some(*state),
                        Change::Button => true,
                    };
                    if !valid {
                        return Err("A field changed again. I couldn’t verify the final values.");
                    }
                }
                Ok(())
            };
            for (before, change, el) in &work {
                let step_time = Instant::now();
                if matches!(change, Change::Button) {
                    validate_all()?
                }
                if !live() || started.elapsed() > Duration::from_secs(12) {
                    return Err(CANCELLED);
                }
                self.window()?;
                let valid = || {
                    el.pid() == self.pid
                        && el.el_attr("AXWindow").and_then(|win| win.window_id()) == Some(self.id)
                };
                let observed = control(&el, &el.role()).ok_or(MOVED)?;
                if !valid() || !before.same(&observed) || before.value != observed.value {
                    return Err(MOVED);
                }
                let same = match &change {
                    Change::Text(s) => observed.value.as_ref() == Some(s),
                    Change::Toggle(wanted) => toggle(&el) == Some(*wanted),
                    Change::Button => false,
                };
                if same {
                    receipt.already += 1;
                    continue;
                }
                let [x, y, w, h] = observed.rect;
                let kind = if matches!(change, Change::Text(_)) {
                    "typing"
                } else {
                    "click"
                };
                if !live() {
                    return Err(CANCELLED);
                }
                super::emit(
                    json!({"phase":kind,"point":[x+w/2,y+h/2],"rect":observed.rect,"pid":self.pid,"window":self.id,"detail":"Form"}),
                );
                let sent = match &change {
                    Change::Text(text) => el.set_str("AXValue", text),
                    _ => el.perform("AXPress"),
                };
                if sent.is_err() {
                    return Err("The app declined that edit. I stopped here.");
                }
                let mut verified = false;
                for delay in [0, 10, 20, 40, 80, 120, 180] {
                    if delay > 0 {
                        std::thread::sleep(Duration::from_millis(delay))
                    }
                    if !live() {
                        return Err(CANCELLED);
                    }
                    if !valid() {
                        break;
                    }
                    verified = match &change {
                        Change::Text(s) => el.str_attr("AXValue").as_ref() == Some(s),
                        Change::Toggle(wanted) => toggle(&el) == Some(*wanted),
                        Change::Button => name(el).is_some_and(|after| {
                            if normalized(&before.name).starts_with("save ") {
                                normalized(&after) == "saved"
                            } else {
                                normalized(&after) != normalized(&before.name)
                                    && !after.trim().is_empty()
                            }
                        }),
                    };
                    if verified {
                        break;
                    }
                }
                if !verified {
                    return Err(STOPPED);
                }
                receipt
                    .checked_us
                    .push(step_time.elapsed().as_micros() as u64);
                match change {
                    Change::Text(_) => receipt.edited += 1,
                    Change::Toggle(_) => receipt.toggled += 1,
                    Change::Button => {
                        let after = name(&el).unwrap_or_default();
                        let saved = normalized(&after) == "saved";
                        receipt.button = Some(if saved {
                            "The app shows Saved."
                        } else {
                            "The button changed state."
                        })
                    }
                }
            }
            validate_all()
        })();
        receipt.problem = result.err();
        receipt
    }
}

#[derive(Default)]
struct Evidence {
    checked_us: Vec<u64>,
    edited: usize,
    toggled: usize,
    already: usize,
    button: Option<&'static str>,
    problem: Option<&'static str>,
}
impl Evidence {
    fn message(&self) -> String {
        let mut parts = vec![];
        let count =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut changed = vec![];
        if self.edited > 0 {
            changed.push(count(self.edited, "field", "fields"));
        }
        if self.toggled > 0 {
            changed.push(count(self.toggled, "checkbox", "checkboxes"));
        }
        if !changed.is_empty() {
            parts.push(format!("Verified {}.", changed.join(" and ")));
        }
        if self.already > 0 {
            parts.push(format!("{} already matched.", self.already))
        }
        if let Some(note) = self.button {
            parts.push(note.to_string())
        }
        if let Some(why) = self.problem {
            parts.push(why.to_string())
        }
        parts.join(" ")
    }
}

pub(super) struct Work(Phase);
enum Phase {
    None,
    Bound(Form, Questions),
    OpeningNote(note::Request),
    EditingNote(Box<note::Writer>),
    SavedNote(note::Proof),
    FailedNote(String),
    ClarifyNote,
    Finished(Evidence),
    Unavailable(&'static str),
}
impl Default for Work {
    fn default() -> Self {
        Self(Phase::None)
    }
}
struct Live {
    running: Arc<AtomicBool>,
    generation: u64,
    state: Arc<AppState>,
}
impl Live {
    fn new(state: Arc<AppState>) -> Self {
        Self {
            running: Arc::new(AtomicBool::new(true)),
            generation: interrupt::global().generation(),
            state,
        }
    }
    fn lease(&self) -> Lease {
        Lease(self.running.clone())
    }
    fn current(&self) -> bool {
        self.running.load(Ordering::Acquire)
            && interrupt::global().generation() == self.generation
            && !interrupt::global().is_aborted()
            && self.state.control.state() == RunState::Running
    }
    fn ready(&self) -> bool {
        self.current() && availability::require_desktop().is_ok()
    }
}
struct Lease(Arc<AtomicBool>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release)
    }
}
impl Work {
    pub async fn begin(user: &str) -> Self {
        let Some(intent) = Intent::parse(user) else {
            return Self::default();
        };
        let phase = match tokio::task::spawn_blocking(move || Form::bind(intent)).await {
            Ok(Ok(Some(form))) => match Questions::from_form(&form) {
                Ok(q)
                    if q.prompt(&form)["text"]
                        .as_str()
                        .is_some_and(|s| s.len() <= 12500) =>
                {
                    Phase::Bound(form, q)
                }
                Ok(_) => Phase::Unavailable("There are too many labels to read reliably."),
                Err(reason) => Phase::Unavailable(reason),
            },
            Ok(Ok(None)) => Phase::None,
            Ok(Err(reason)) => Phase::Unavailable(reason),
            Err(_) => Phase::Unavailable("Couldn’t read that form."),
        };
        Self(phase)
    }
    pub fn candidate(text: &str) -> bool {
        Intent::parse(text).is_some() || note::Request::new(text, None).is_some()
    }
    pub fn writing(text: &str, prior: Option<&continuation::Anchor>) -> Option<Self> {
        note::Request::new(text, prior).map(|r| Self(Phase::OpeningNote(r)))
    }
    pub fn note(&self) -> bool {
        matches!(
            self.0,
            Phase::OpeningNote(_)
                | Phase::EditingNote(_)
                | Phase::SavedNote(_)
                | Phase::FailedNote(_)
                | Phase::ClarifyNote
        )
    }
    pub fn awaiting_detail(&self) -> bool {
        matches!(self.0, Phase::ClarifyNote)
    }
    pub fn note_result(&self) -> Option<Value> {
        if let Phase::SavedNote(proof) = &self.0 {
            Some(proof.summary())
        } else {
            None
        }
    }
    pub fn anchor(&self) -> Option<continuation::Anchor> {
        if let Phase::SavedNote(proof) = &self.0 {
            Some(proof.anchor())
        } else {
            None
        }
    }
    pub async fn open_note(
        &mut self,
        id: u64,
        st: &Arc<AppState>,
        tx: &tokio::sync::mpsc::Sender<(u64, Value)>,
        revision: tokio::sync::watch::Receiver<u64>,
        number: u64,
        recent: continuation::Recent,
    ) -> crate::tools::R<()> {
        let Phase::OpeningNote(req) = std::mem::replace(&mut self.0, Phase::Unavailable(CANCELLED))
        else {
            return Err("No document is pending.".into());
        };
        let writer = note::Writer::start(req, id, st, tx, revision, number, recent).await?;
        self.0 = Phase::EditingNote(Box::new(writer));
        Ok(())
    }
    pub fn progress(&mut self, data: &str) {
        if let Phase::EditingNote(writer) = &mut self.0 {
            writer.progress(data)
        }
    }
    pub fn input(&self) -> Option<Value> {
        match &self.0 {
            Phase::Bound(form, q) => Some(q.prompt(form)),
            Phase::EditingNote(writer) => Some(writer.input()),
            _ => None,
        }
    }
    pub fn schema(&self) -> Option<Value> {
        match &self.0 {
            Phase::Bound(form, q) => Some(q.schema(form)),
            Phase::EditingNote(_) => Some(note::Writer::schema()),
            _ => None,
        }
    }
    pub fn unavailable(&self) -> Option<&'static str> {
        if let Phase::Unavailable(reason) = self.0 {
            Some(reason)
        } else {
            None
        }
    }
    pub fn active(&self) -> bool {
        !matches!(self.0, Phase::None)
    }
    pub fn final_status(&self) -> Option<(bool, String)> {
        match &self.0 {
            Phase::Finished(receipt) => Some((receipt.problem.is_none(), receipt.message())),
            Phase::Bound(_, _) => Some((
                false,
                "The agent didn’t return an edit plan. No fields changed.".into(),
            )),
            Phase::SavedNote(proof) => Some((proof.verified(), proof.message())),
            Phase::OpeningNote(_) | Phase::EditingNote(_) => {
                Some((false, "I couldn’t finish the draft. Check TextEdit.".into()))
            }
            Phase::FailedNote(reason) => Some((false, reason.clone())),
            Phase::ClarifyNote=>Some((false,"TextEdit is open. The agent returned no text. You can narrow the request or add the missing details here.".into())),
            Phase::Unavailable(reason) => Some((false, reason.to_string())),
            Phase::None => None,
        }
    }
    pub async fn complete(&mut self, st: &Arc<AppState>, response: &str) {
        if self.note() {
            if let Phase::EditingNote(writer) =
                std::mem::replace(&mut self.0, Phase::Unavailable(CANCELLED))
            {
                if writer.declined(response) {
                    self.0 = Phase::ClarifyNote;
                    return;
                }
                self.0 = match writer.finish(response).await {
                    Ok(proof) => Phase::SavedNote(proof),
                    Err(reason) => Phase::FailedNote(reason),
                }
            }
            return;
        }
        if !matches!(&self.0, Phase::Bound(_, _)) {
            return;
        }
        let Phase::Bound(form, q) = std::mem::replace(&mut self.0, Phase::Unavailable(CANCELLED))
        else {
            return;
        };
        let plan = match q.finish(&form, response) {
            Ok(p) => p,
            Err(problem) => {
                self.0 = Phase::Unavailable(problem);
                return;
            }
        };
        let guard = Live::new(st.clone());
        let _lease = guard.lease();
        self.0 =
            match tokio::task::spawn_blocking(move || form.execute(plan, || guard.ready())).await {
                Ok(e) => Phase::Finished(e),
                Err(_) => Phase::Unavailable(STOPPED),
            };
    }
}

#[cfg(test)]
mod tests;
