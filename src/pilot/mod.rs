//! Pilot owns local speech intent state. Three distinct paths: immediate stop,
//! bounded reversible actions, and an explicit handoff to a waiting MCP client.
//! Recognition results never become shell commands or arbitrary strings to type.
use crate::{
    control::RunState,
    interrupt::{self, AbortReason},
    tools::R,
    AppState,
};
use serde_json::{json, Value};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
mod arithmetic;
#[cfg(target_os = "macos")]
mod instant;
mod language;
#[cfg(target_os = "macos")]
mod timer;
#[cfg(target_os = "macos")]
pub(crate) mod local;
pub mod availability;
pub mod probes;
#[cfg(any(test, target_os = "macos"))]
mod chat_turn;
#[cfg(target_os = "macos")]
pub mod client_check;
#[cfg(unix)]
pub mod client_setup;
#[cfg(unix)]
mod which;
#[cfg(target_os = "macos")]
pub mod codex;
#[cfg(target_os = "macos")]
pub(crate) mod aside;
#[cfg(target_os = "macos")]
mod engine_home;
#[cfg(target_os="macos")]
mod early;
#[cfg(target_os = "macos")]
mod pace;
#[cfg(target_os = "macos")]
pub(crate) mod hold;
#[cfg(target_os = "macos")]
mod quiet;
mod allowance;
mod brain;
#[cfg(target_os = "macos")]
pub mod claude;
#[cfg(target_os = "macos")]
pub mod acp;
#[cfg(target_os = "macos")]
pub mod openai;
#[cfg(target_os = "macos")]
mod wallet;
#[cfg(target_os = "macos")]
mod wire;
pub(crate) mod anchor;
pub(crate) mod anticipator;
pub(crate) mod artifact_assessor;
pub(crate) mod ax_compact;
pub(crate) mod backpatch;
pub(crate) mod barge_in;
pub(crate) mod batch_coalesce;
pub(crate) mod batch_preflight;
pub(crate) mod bg_ax_verify;
pub(crate) mod canvas_contract;
pub(crate) mod provider_router;
pub(crate) mod chime;
pub(crate) mod deploy_freshness;
pub(crate) mod duo_handoff;
pub(crate) mod eagerness;
pub(crate) mod effect_contract;
pub(crate) mod efficiency;
pub(crate) mod failure_autopsy;
pub(crate) mod fleet_auto_heal;
pub(crate) mod fleet_health;
pub(crate) mod focus_shield;
pub(crate) mod game_shield;
pub(crate) mod goal_compactor;
pub(crate) mod goal_recipes;
pub(crate) mod goal_store;
pub(crate) mod ground_cache;
pub mod guard_target;
#[path = "local/gbnf_ax_delta.rs"]
pub(crate) mod local_gbnf_ax_delta;
#[path = "local/kv_compact.rs"]
pub(crate) mod local_kv_compact;
pub(crate) mod zero_gap;
pub(crate) mod lookahead_warmer;
pub(crate) mod partial_binder;
pub(crate) mod prewarm_cache;
pub(crate) mod speculative_probe;
pub(crate) mod window_cache;
pub(crate) mod window_lease;
pub(crate) mod idle_gate;
pub(crate) mod live_compactor;
pub(crate) mod live_stream;
pub(crate) mod live_stream_ws;
pub(crate) mod local_models;
pub(crate) mod macro_miner;
pub(crate) mod phone_mirror;
pub(crate) mod ready_check;
pub(crate) mod recovery;
pub(crate) mod region_diff;
pub(crate) mod replay_trace;
pub(crate) mod routes;
pub(crate) mod browser_guard;
pub(crate) mod goal_editor;
pub(crate) mod latency_governor;
#[path = "local/slot_pin.rs"]
pub(crate) mod local_slot_pin;
pub(crate) mod ocr_diff;
pub(crate) mod privacy_shield;
pub(crate) mod replay_healer;
pub(crate) mod session_continuity;
pub(crate) mod speech_stitch;
pub(crate) mod table_verifier;
pub(crate) mod voice_pacing;
pub(crate) mod spoke_status;
pub(crate) mod stroke;
pub(crate) mod sys_tx;
pub(crate) mod task_state;
pub(crate) mod video_cadence;
pub(crate) mod visual_qa;
pub(crate) mod yield_handoff;
#[cfg(target_os = "macos")]
mod moves;
#[cfg(target_os = "macos")]
mod habit;
#[cfg(target_os = "macos")]
mod app_action;
#[cfg(target_os = "macos")]
pub(crate) mod operator;
#[cfg(any(test,target_os="macos"))]
mod navigation;
#[cfg(any(test,target_os="macos"))]
mod task_outcome;
#[cfg(target_os="macos")]
mod studio;
#[cfg(target_os="macos")]
mod live_sheet;
#[cfg(target_os="macos")]
mod launch;
#[cfg(any(test, target_os = "macos"))]
mod context_access;
#[cfg(target_os = "macos")]
mod window_feed;
#[cfg(target_os="macos")]
mod places;
#[cfg(target_os = "macos")]
mod maintenance;
#[cfg(target_os = "macos")]
mod storage;
mod desk;
#[cfg(unix)]
pub mod folder;
pub(crate) mod from_json;
#[cfg(target_os = "macos")]
pub mod guides;
#[cfg(target_os = "macos")]
pub(crate) mod sight;
pub mod inbox;
#[cfg(unix)]
mod linked;
#[cfg(unix)]
pub mod mesh;
#[cfg(target_os = "macos")]
pub mod picker;
#[cfg(target_os="macos")]
pub mod office;
#[cfg(unix)]
mod presence;
pub mod report;
#[cfg(any(target_os="macos",test))]
mod local_documents;
#[cfg(unix)]
pub mod reviews;
#[cfg(unix)]
pub mod socket;
#[cfg(unix)]
pub mod stdio;

pub fn emit(event: Value) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(event);
    }
}
static EVENTS: OnceLock<broadcast::Sender<Value>> = OnceLock::new();
pub fn subscribe() -> broadcast::Receiver<Value> {
    EVENTS.get_or_init(|| broadcast::channel(96).0).subscribe()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Intent {
    Open(String),
    Stop,
    Pause,
    Resume,
    ShowStatus,
    Compute(arithmetic::Answer),
    Route(String),
    Correct(String),
    Hold,
    Run(String),
    #[cfg(target_os = "macos")]
    Quick(instant::Quick),
    #[cfg(target_os = "macos")]
    Timer(timer::Ask),
}
#[derive(Default)]
struct Utterance {
    id: u64,
    fired: Vec<String>,
    closed: bool,
    /// Full access: a sentence is never held for the words in it.
    open: bool,
}

fn normalized(s: &str) -> String {
    s.replace('’', "'")
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
fn app(s: &str) -> Option<&'static str> {
    match s.trim().trim_end_matches(" please") {
        "excel" | "microsoft excel" | "xcel" | "excell" | "ex cell" | "xl" => Some("Microsoft Excel"),
        "textedit" | "text edit" => Some("TextEdit"),
        "calculator" | "the calculator" => Some("Calculator"),
        "notes" => Some("Notes"),
        "preview" => Some("Preview"),
        "calendar" => Some("Calendar"),
        "numbers" => Some("Numbers"),
        "pages" => Some("Pages"),
        "finder" => Some("Finder"),
        "safari" => Some("Safari"),
        "activity monitor" => Some("Activity Monitor"),
        "settings" | "system settings" => Some("System Settings"),
        "xcode" | "x code" => Some("Xcode"),
        "outlook" | "microsoft outlook" => Some("Microsoft Outlook"),
        "visual studio code" | "vs code" => Some("Visual Studio Code"),
        "reminders" => Some("Reminders"),
        _ => None,
    }
}
fn resolve_app(s:&str,finalized:bool)->Option<String>{
    let literal=s.trim().trim_end_matches(" please");
    let known=app(literal);
    #[cfg(target_os = "macos")]
    if finalized && (known.is_none()||matches!(known,Some("Pages"|"Numbers"))){
        if let Some(name)=crate::mac::tools::pilot_installed_label(literal){return Some(name)}
    }
    // Wait for the full name when a first word is also an app name.
    let _=finalized;
    known.map(str::to_owned)
}
fn dangerous(s: &str) -> bool {
    // A draft with an explicit “do not send” is still a draft. Only remove
    // the exact negated verb. A later request to send remains consequential.
    let draft = s
        .split_whitespace()
        .any(|w| matches!(w, "draft" | "rewrite" | "summarize" | "compose"));
    let mut previous = "";
    s.split_whitespace().any(|w| {
        let before = previous;
        previous = w;
        // A share of a bill is a noun. A subsequent sharing instruction
        // is still evaluated separately, including in a compound request.
        if w=="share" && matches!(before,"my"|"our"|"their"|"per")
            && s.split_whitespace().any(|v|matches!(v,"bill"|"add"|"split"|"fee"|"cost"|"price"|"calculate"|"subtotal"|"total"|"divide")){
            return false
        }
        if draft
            && matches!(before, "not" | "don't" | "never")
            && matches!(w, "send" | "submit" | "post" | "publish" | "share")
        {
            return false;
        }
        matches!(
            w,
            "send"
                | "submit"
                | "post"
                | "delete"
                | "purchase"
                | "pay"
                | "buy"
                | "replace"
                | "overwrite"
                | "publish"
                | "install"
                | "erase"
                | "deploy"
                | "share"
                | "transfer"
                | "remove"
                | "approve"
                | "unlock"
                | "password"
                | "wipe"
                | "empty"
                | "shutdown"
                | "restart"
                | "checkout"
        )
    })
}
impl Utterance {
    fn accept(&mut self, id: u64, raw: &str, finalized: bool) -> Vec<Intent> {
        if id == 0 || id < self.id || (id == self.id && self.closed) {
            return vec![];
        }
        if id != self.id {
            *self = Self {
                id,
                open: self.open,
                ..Default::default()
            };
        }
        self.closed = finalized;
        let text = normalized(raw);
        let t = text
            .strip_prefix("hey pilot ")
            .or_else(|| text.strip_prefix("pilot "))
            .unwrap_or(&text);
        if t.is_empty() {
            return vec![];
        }
        if matches!(
            t,
            "stop"
                | "cancel"
                | "stop now"
                | "stop please"
                | "wait stop"
                | "please stop"
                | "stop everything"
                | "hold it"
        ) || t.ends_with(" wait stop")
        {
            self.closed = true;
            return vec![Intent::Stop];
        }
        if t == "wait" && !finalized {
            // "Wait for an email" is a task, not a command to pause.
            // Hold this one ambiguous prefix. Stop and Pause stay immediate.
            return vec![];
        }
        if matches!(
            t,
            "wait" | "pause" | "hold on" | "pause please" | "pause that"
        ) {
            if !self.fired.iter().any(|x| x == "pause") {
                self.fired.push("pause".into());
                return vec![Intent::Pause];
            }
            return vec![];
        }
        if matches!(t, "resume" | "continue" | "keep going") {
            return if finalized {
                vec![Intent::Resume]
            } else {
                vec![]
            };
        }
        if matches!(t, "status" | "what are you doing" | "show status") {
            return if finalized {
                vec![Intent::ShowStatus]
            } else {
                vec![]
            };
        }
        #[cfg(target_os = "macos")]
        if finalized {
            if let Some(ask) = timer::read(t) {
                return vec![Intent::Timer(ask)];
            }
        }
        if !self.open && dangerous(t) {
            return if finalized {
                vec![Intent::Hold]
            } else {
                vec![]
            };
        }
        if finalized {
            if let Some(answer) = arithmetic::calculate(raw) {
                return vec![Intent::Compute(answer)];
            }
        }
        #[cfg(target_os = "macos")]
        if finalized {
            if let Some(quick) = instant::read(t) {
                return vec![Intent::Quick(quick)];
            }
        }
        let corrected = t.starts_with("actually ")
            || t.starts_with("instead ")
            || t.starts_with("no ")
            || t.contains(" actually ");
        let stable = t
            .rsplit_once(" actually ")
            .map(|v| v.1)
            .unwrap_or(t)
            .trim_start_matches("actually ")
            .trim_start_matches("instead ")
            .trim_start_matches("no ");
        let parts = stable
            .replace(" and then ", " then ")
            .replace(" and open ", " then open ")
            .replace(" then open up ", " then open ");
        let mut out = vec![];
        let mut known = false;
        for (index, clause) in parts.split(" then ").enumerate().take(8) {
            let prompt = clause.trim().trim_start_matches("please ");
            let launch = if finalized{language::request(prompt)}else{language::partial(prompt)};
            let target = launch
                .strip_prefix("open ")
                .or_else(|| launch.strip_prefix("launch "))
                .or_else(|| launch.strip_prefix("start "))
                .or_else(|| launch.strip_prefix("bring up "));
            if let Some(a) = target.and_then(|s|resolve_app(s,finalized)) {
                known = true;
                let key = format!("{index}:{a}");
                if !self.fired.contains(&key) && self.fired.len() < 8 {
                    self.fired.push(key);
                    out.push(Intent::Open(a));
                }
            } else if let Some(name) = prompt
                .strip_prefix("run ")
                .filter(|s| s.len() <= 64 && !s.is_empty())
            {
                if finalized {
                    out.push(Intent::Run(name.into()));
                }
            } else if finalized {
                if corrected {
                    out.push(Intent::Correct(raw.trim().into()));
                } else if known {
                    out.push(Intent::Route(clause.into()));
                } else {
                    out.push(Intent::Route(raw.trim().into()));
                }
                break;
            }
        }
        out
    }
}

fn notify(state: &str, detail: &str) {
    emit(json!({"phase":state,"detail":detail}));
}

fn deliver(packet: Value) -> Result<(), &'static str> {
    let depth = inbox::inbox().deliver(packet)?;
    emit(
        json!({"phase":"queued","detail":"Sent to connected agent","pending":depth,"waiting":inbox::inbox().count()}),
    );
    Ok(())
}

fn stop(st: &AppState, pause: bool) {
    interrupt::global().trigger_abort(AbortReason::Manual);
    prewarm_cache::invalidate_on_mutation();
    let _ = window_lease::release_lane_global("side");
    #[cfg(unix)]
    reviews::halt();
    st.control.set_state(if pause {
        RunState::Paused
    } else {
        RunState::Stopped
    });
    inbox::inbox().clear();
    crate::safety_gate::global_gate().cancel(None);
    // The session sends a single measured acknowledgement to the UI.
}
fn resume(st: &AppState) {
    interrupt::global().resume();
    st.control.set_state(RunState::Running);
    notify("ready", "Ready");
}

fn validate_recipe(steps: &[Value]) -> R<()> {
    if steps.is_empty() || steps.len() > 32 {
        return Err("recipe requires 1 to 32 actions".into());
    }
    for step in steps {
        let a = &step["args"];
        if !step.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "tool" | "args" | "verify_contains" | "verify_not_contains"
                )
            })
        }) || !a
            .as_object()
            .is_some_and(|o| !o.contains_key("computer") && !o.keys().any(|k| k.starts_with('_')))
        {
            return Err("recipe contains an unapproved option".into());
        }
        let safe = match step["tool"].as_str().unwrap_or("") {
            "Wait" => a["duration"]
                .as_f64()
                .is_some_and(|n| (0.0..=5.).contains(&n)),
            "DisplayInventory" => true,
            "FileSystem" => matches!(a["mode"].as_str(), Some("list" | "info" | "search")),
            "Browser" => matches!(
                a["action"].as_str(),
                Some("read" | "tabs" | "form_inspect" | "smart_read")
            ),
            "App" => {
                a["mode"] == "launch"
                    && a["background"] == true
                    && a["name"]
                        .as_str()
                        .is_some_and(|s| app(&normalized(s)) == Some(s))
                    && a.as_object().unwrap().keys().all(|k| {
                        matches!(k.as_str(), "mode" | "background" | "name" | "pilot_grid")
                    })
            }
            _ => false,
        };
        if !safe {
            return Err("recipe needs review in your agent".into());
        }
    }
    Ok(())
}

async fn recipe(st: &Arc<AppState>, name: &str) -> R<Value> {
    // User recipes live only in Pilot's own directory.
    if !name
        .bytes()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b' ')
    {
        return Err("invalid recipe name".into());
    }
    let file = st
        .cfg
        .dir
        .join("recipes")
        .join(format!("{}.json", name.replace(' ', "_")));
    if file.is_symlink() || file.metadata().map_err(|_| "unknown recipe")?.len() > 65536 {
        return Err("unavailable recipe".into());
    }
    let data = std::fs::read(file).map_err(|_| "cannot read recipe")?;
    let steps: Vec<Value> = serde_json::from_slice(&data).map_err(|_| "invalid recipe")?;
    validate_recipe(&steps)?;
    Ok(crate::tools::call(st, "Batch", json!({"steps":steps})).await)
}

/// Very short pauses may split "actually, use the other one" or a
/// negation. Carry only the lead-in, never a fragment of dictated content.
#[derive(Default)]
struct TurnLead {
    pending: Option<(&'static str, Instant)>,
}
impl TurnLead {
    fn apply(&mut self, packet: &mut Value) -> bool {
        if !matches!(packet["kind"].as_str(), Some("partial" | "final")) {
            self.pending = None;
            return false;
        }
        let raw = packet["text"].as_str().unwrap_or("");
        let phrase = normalized(raw);
        let finalized = packet["kind"] == "final";
        let lead = match phrase.as_str() {
            "actually" | "no" | "instead" | "no actually" => Some("actually"),
            "change that to" | "change that too" | "change it to" | "change it too" => {
                Some("change that to")
            }
            "don't" | "do not" | "never" | "don't do that" | "no don't" => Some("don't"),
            "hey pilot" | "pilot" | "please" => Some("pilot"),
            _ => None,
        };
        if let Some(prefix) = lead {
            if finalized {
                self.pending = Some((prefix, Instant::now()));
            }
            return true;
        }
        let Some((prefix, then)) = self.pending else {
            return false;
        };
        if finalized || then.elapsed() > Duration::from_secs(4) {
            self.pending = None
        }
        if then.elapsed() > Duration::from_secs(4) {
            return false;
        }
        if prefix == "don't" {
            // Treat this as a veto. Do not send a bare follow-up to an agent.
            if finalized {
                notify("review", "No action taken")
            }
            return true;
        }
        if !matches!(
            phrase.as_str(),
            "stop"
                | "wait stop"
                | "stop now"
                | "pause"
                | "cancel"
                | "resume"
                | "continue"
                | "hold on"
        ) {
            packet["text"] = json!(format!("{prefix} {raw}"));
        }
        false
    }
}
pub struct Session {
    speech: Utterance,
    lead: TurnLead,
    pub desk: desk::Desk,
    #[cfg(target_os = "macos")]
    codex: Option<codex::Link>,
    /// Bounded background lanes running beside the foreground job (<= 3 side lanes, <= 4 total).
    #[cfg(target_os = "macos")]
    sides: Vec<codex::Link>,
    #[cfg(target_os="macos")]
    local_action:app_action::LocalLane,
    #[cfg(target_os="macos")]
    pointing:app_action::live::pointing::Previews,
    #[cfg(target_os="macos")]
    upkeep:maintenance::Conversation,
    #[cfg(target_os="macos")]
    studio:studio::Session,
    #[cfg(target_os="macos")]
    openings:launch::Openings,
    /// The last utterance that already had its front window read.
    #[cfg(target_os="macos")]
    warmed:u64,
    #[cfg(target_os="macos")]
    early:early::Early,
    #[cfg(target_os = "macos")]
    preference: picker::Preference,
    #[cfg(target_os = "macos")]
    catalog: Vec<Value>,
    ui: tokio::sync::mpsc::Sender<(u64, Value)>,
    steered: Option<u64>,
    active_goal_id: Option<String>,
    preflight: live_stream::SpeechPreflightEngine,
}
impl Session {
    pub fn new(output: tokio::sync::mpsc::Sender<(u64, Value)>) -> Self {
        Self {
            speech: Utterance::default(),
            lead: TurnLead::default(),
            #[cfg(target_os = "macos")]
            codex: None,
            #[cfg(target_os = "macos")]
            sides: Vec::new(),
            #[cfg(target_os="macos")]
            local_action:app_action::LocalLane::default(),
            #[cfg(target_os="macos")]
            pointing:Default::default(),
            #[cfg(target_os="macos")]
            upkeep:maintenance::Conversation::default(),
            #[cfg(target_os="macos")]
            studio:studio::Session::default(),
            #[cfg(target_os="macos")]
            openings:launch::Openings::default(),
            #[cfg(target_os="macos")]
            warmed:0,
            #[cfg(target_os="macos")]
            early:Default::default(),
            #[cfg(target_os = "macos")]
            preference: picker::Preference::default(),
            #[cfg(target_os = "macos")]
            catalog: Vec::new(),
            ui: output.clone(),
            desk: desk::Desk::new(output),
            steered: None,
            active_goal_id: None,
            preflight: live_stream::SpeechPreflightEngine::new(120),
        }
    }
    fn goal_progress_packet(&self, st: &Arc<AppState>, pause_reason: Option<&str>) -> Value {
        let dir = &st.cfg.dir;
        let fleet = st
            .hub
            .as_ref()
            .map(|h| h.fleet_health_snapshot())
            .unwrap_or_default();
        let fleet_ok = fleet
            .iter()
            .filter(|n| n["grade"].as_str() == Some("healthy"))
            .count()
            .min(u8::MAX as usize) as u8;
        let fleet_warn = fleet
            .iter()
            .filter(|n| n["grade"].as_str() != Some("healthy"))
            .count()
            .min(u8::MAX as usize) as u8;
        let privacy_redactions = crate::privacy::global()
            .privacy_shield_ledger_json()["redacted_frames_total"]
            .as_u64()
            .unwrap_or(0);
        let journal = crate::action_journal::global_journal();
        let can_undo = journal.peek_last_undoable().is_some();
        let recent: Vec<String> = journal
            .snapshot(4)
            .into_iter()
            .map(|entry| {
                if entry.target_app.is_empty() {
                    entry.tool
                } else {
                    format!("{} in {}", entry.tool, entry.target_app)
                }
            })
            .collect();
        #[cfg(target_os = "macos")]
        let active_lanes: u8 = {
            let main_busy = usize::from(self.codex.as_ref().is_some_and(|l| l.busy_with().is_some()));
            let side_busy = self.sides.iter().filter(|l| l.busy_with().is_some()).count();
            (main_busy + side_busy).max(1).min(4) as u8
        };
        #[cfg(not(target_os = "macos"))]
        let active_lanes: u8 = 1;
        let eff_snap = efficiency::snapshot_for_goal_packet(active_lanes);
        let weekly = efficiency::global_weekly_summary();
        if weekly.total_turns > 0 {
            let _ = efficiency::persist_global_weekly_ledger(dir);
        }
        if let Some(goal_id) = self.active_goal_id.as_deref() {
            if let Ok(store) = goal_store::GoalStore::open(&dir.join("goals.db")) {
                if let Ok(mut pkt) = store.progress_packet(goal_id, privacy_redactions, can_undo) {
                    if let Some(reason) = pause_reason {
                        pkt["state"] = json!("paused");
                        pkt["pause_reason"] = json!(reason);
                    }
                    if pkt["recent"].as_array().is_none_or(|a| a.is_empty()) && !recent.is_empty() {
                        pkt["recent"] = json!(recent);
                    }
                    pkt["fleet"] = json!(fleet);
                    pkt["efficiency"] = eff_snap;
                    pkt["goal_editor"] = goal_editor::goal_editor_status_json();
                    pkt["quiet_focus_shield"] = focus_shield::focus_shield_status_json();
                    goal_recipes::ensure_global_hydrated(dir);
                    pkt["pinned_recipes"] = goal_recipes::pinned_recipes_wire_json();
                    let targets: Vec<String> = fleet
                        .iter()
                        .filter_map(|v| {
                            if v["grade"].as_str() == Some("healthy") {
                                v["name"].as_str().map(str::to_owned)
                            } else {
                                None
                            }
                        })
                        .collect();
                    if let Some(cont) = session_continuity::session_continuity_card_json(&targets) {
                        pkt["session_continuity"] = cont;
                    }
                    pkt["game_shield"] =
                        game_shield::global_game_shield_wire_json(&st.control.computer());
                    if let Some(reason) = pause_reason {
                        let step_idx = pkt["step"].as_u64().unwrap_or(0) as usize;
                        let card = goal_store::diagnose_goal_failure(
                            "goal_paused",
                            reason,
                            false,
                            None,
                            step_idx,
                        );
                        pkt["failure_autopsy"] = json!(card);
                    } else if let Some(card) = failure_autopsy::latest_global_autopsy() {
                        pkt["failure_autopsy"] = json!(card);
                    }
                    pkt["receipt_md"] = json!(store
                        .export_redacted_receipt_md(goal_id, &weekly)
                        .unwrap_or_default());
                    pkt["recent_goals"] = json!([]);
                    let mirror = phone_mirror::PhoneMirrorState {
                        phase: phone_mirror::PillPhase::from_goal_state(
                            pkt["state"].as_str().unwrap_or("idle"),
                            pause_reason.is_some(),
                        ),
                        line: pkt["step_label"].as_str().unwrap_or("Working").to_owned(),
                        step: pkt["step"].as_u64().map(|v| v.min(u16::MAX as u64) as u16),
                        total: pkt["total"].as_u64().map(|v| v.min(u16::MAX as u64) as u16),
                        pause_reason: pause_reason.map(str::to_owned),
                        can_undo,
                        fleet_ok,
                        fleet_warn,
                        until_epoch_s: None,
                    };
                    pkt["phone_mirror"] = mirror.to_compact_value();
                    return pkt;
                }
            }
        }
        let state = if pause_reason.is_some() { "paused" } else { "idle" };
        let step_label = recent.last().cloned().unwrap_or_else(|| "Ready".into());
        let recent_goals = if state == "idle" {
            let db_path = dir.join("goals.db");
            if db_path.is_file() {
                goal_store::GoalStore::open(&db_path)
                    .map(|store| store.recent_completed_drawer(&dir.join("traces"), false, 5))
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let mirror = phone_mirror::PhoneMirrorState {
            phase: phone_mirror::PillPhase::from_goal_state(state, pause_reason.is_some()),
            line: step_label.clone(),
            step: Some(recent.len().min(u16::MAX as usize) as u16),
            total: Some(recent.len().max(1).min(u16::MAX as usize) as u16),
            pause_reason: pause_reason.map(str::to_owned),
            can_undo,
            fleet_ok,
            fleet_warn,
            until_epoch_s: None,
        };
        goal_recipes::ensure_global_hydrated(dir);
        let pinned_recipes = goal_recipes::pinned_recipes_wire_json();
        let targets: Vec<String> = fleet
            .iter()
            .filter_map(|v| {
                if v["grade"].as_str() == Some("healthy") {
                    v["name"].as_str().map(str::to_owned)
                } else {
                    None
                }
            })
            .collect();
        let session_continuity_card = session_continuity::session_continuity_card_json(&targets);
        let game_shield_wire = game_shield::global_game_shield_wire_json(&st.control.computer());
        json!({
            "phase": "goal_progress",
            "goal_id": self.active_goal_id.as_deref().unwrap_or(""),
            "title": "Current session",
            "step": recent.len(),
            "total": recent.len().max(1),
            "elapsed_s": 0,
            "state": state,
            "step_label": step_label,
            "pause_reason": pause_reason,
            "recent": recent,
            "recent_goals": recent_goals,
            "privacy_redactions": privacy_redactions,
            "can_undo": can_undo,
            "fleet": fleet,
            "efficiency": eff_snap,
            "quiet_focus_shield": focus_shield::focus_shield_status_json(),
            "pinned_recipes": pinned_recipes,
            "session_continuity": session_continuity_card,
            "game_shield": game_shield_wire,
            "fleet_auto_heal": fleet_auto_heal::fleet_auto_heal_cards_json(),
            "failure_autopsy": pause_reason
                .map(|r| {
                    goal_store::diagnose_goal_failure("goal_paused", r, false, None, recent.len())
                })
                .or_else(failure_autopsy::latest_global_autopsy),
            "receipt_md": efficiency::render_redacted_receipt_md(
                "Current session",
                state,
                recent.len(),
                recent.len(),
                0,
                &[],
                &weekly,
            ),
            "phone_mirror": mirror.to_compact_value(),
        })
    }
    pub fn interrupted(&mut self) {
        self.desk.cancel();
        #[cfg(target_os = "macos")]
        {
            self.codex = None;
            self.sides.clear();
            if let Ok(mut pool) = aside::global_lane_pool().lock() {
                pool.clear();
            }
            self.openings.clear();
            self.local_action.cancel();
            self.upkeep=Default::default();
        }
    }
    #[cfg(target_os = "macos")]
    fn watch_provider(&mut self, packet: &mut Value) {
        // The second lane manages only itself.
        if packet["lane"] == "side" {
            if packet["state"] == "offline" {
                self.sides.retain(|link| link.busy_with().is_some());
            }
            return;
        }
        if packet["phase"] == "model_catalog" {
            self.register_models(packet)
        }
        if let Some(link) = &mut self.codex {
            link.observe(packet);
            if packet["state"] == "offline"
                && matches!(packet["phase"].as_str(), Some("provider_status" | "codex"))
            {
                self.codex = None;
            }
        }
    }
    #[cfg(target_os = "macos")]
    fn active_provider(&self) -> bool {
        self.codex.as_ref().is_some_and(codex::Link::opted_in)
    }
    #[cfg(target_os = "macos")]
    fn register_models(&mut self, packet: &Value) {
        if let Some(list) = packet["models"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 800)
        {
            self.catalog = list.clone();
            if !self.preference.model.is_empty() || !self.preference.effort.is_empty() {
                self.pick(picker::Control::Pick(self.preference.clone()));
            }
        }
    }
    #[cfg(target_os = "macos")]
    fn choose(&mut self, p: picker::Preference) -> Result<picker::Preference, &'static str> {
        let target_brain = p.target_brain();
        let catalog_has_target = target_brain.is_none_or(|b| {
            self.catalog
                .iter()
                .any(|m| m["id"].as_str().and_then(brain::Brain::of) == Some(b))
        });
        let selected = if self.catalog.is_empty() || !catalog_has_target {
            p
        } else {
            picker::canonical(&self.catalog, &p)?
        };
        self.preference = selected.clone();
        Ok(selected)
    }
    #[cfg(target_os = "macos")]
    fn pick(&mut self, action: picker::Control) {
        use picker::Control::*;
        let mut wake_cloud_pref: Option<picker::Preference> = None;
        let packet = match action {
            Show => json!({"phase":"show_models"}),
            Client(name) => json!({"phase":"show_models","client":name}),
            Claude(model, effort) => {
                json!({"phase":"show_models","client":"Claude Code","model":model,"effort":effort})
            }
            Rate(good) => {
                if let Some(link) = &self.codex {
                    if link.rate(good) {
                        return;
                    }
                }
                json!({"phase":"model_feedback","detail":"No finished answer to rate"})
            }
            Pick(p) => match self.choose(p) {
                Ok(selected) => {
                    let target = selected.target_brain();
                    if let Some(link) = self.codex.as_mut() {
                        let next_brain = target.unwrap_or_else(|| {
                            if selected.wants_cloud() && link.brain() == brain::Brain::Local {
                                brain::Brain::ChatGpt
                            } else {
                                link.brain()
                            }
                        });
                        link.use_route(next_brain, selected.billing);
                    } else if selected.wants_cloud() || selected.wants_local_model() {
                        wake_cloud_pref = Some(selected.clone());
                    }
                    json!({"phase":"preference","preference":selected,"connected":self.active_provider(),"confirmed":!self.catalog.is_empty(),"routes":picker::route_snapshot(&self.catalog),"live_stream":live_stream::provider_blueprints(eagerness::Eagerness::Medium)})
                }
                Err(msg) => json!({"phase":"selection_error","detail":msg}),
            },
        };
        let _ = self.ui.try_send((codex::PRIVATE, packet));
        if let Some(pref) = wake_cloud_pref {
            let _ = self.ui.try_send((
                codex::PRIVATE,
                json!({"phase":"choose_agent","on":true,"preference":pref}),
            ));
        }
    }
    pub fn input(&mut self, st: &Arc<AppState>, mut v: Value, _companion:bool) {
        let start = Instant::now();
        let id = v["id"].as_u64().unwrap_or(0);
        let running = st.control.state() == RunState::Running && !interrupt::global().is_aborted();
        #[cfg(target_os = "macos")]
        if matches!(v["kind"].as_str(), Some("partial" | "final")) {
            self.speech.open = operator::Reach::load(&st.cfg.dir).full();
        }
        // A local preview is neither a direction nor a speech result. It never
        // enters the provider, the agent inbox, recent history or the mesh.
        #[cfg(target_os = "macos")]
        if v["kind"]=="point_preview" {
            if running && _companion {
                self.pointing.read(id,v["text"].as_str().unwrap_or_default(),&self.ui)
            }
            return
        }
        #[cfg(target_os = "macos")]
        if matches!(v["kind"].as_str(),Some("stop"|"pause"|"dismiss"|"final")){
            self.pointing.cancel()
        }
        #[cfg(target_os = "macos")]
        if running && _companion && v["kind"]=="excel_access" {
            let ask=v["ask"]==true;
            let tx=self.ui.clone();
            tokio::task::spawn_blocking(move||{
                let status=crate::mac::excel::grid_access(ask && availability::require_desktop().is_ok());
                let _=tx.try_send((codex::PRIVATE,json!({"phase":"excel_access","excel":status})));
            });
            return
        }
        #[cfg(target_os="macos")]
        if running && _companion && v["kind"]=="studio_receipt"{
            self.studio.acknowledge(&v);return
        }
        #[cfg(target_os = "macos")]
        if running && _companion && v["kind"]=="capture_place"{
            let reply=places::capture(&st.cfg.dir,v["label"].as_str().unwrap_or(""),v["url"].as_str().unwrap_or(""),v["shared"]==true);
            let _=self.ui.try_send((codex::PRIVATE,reply));
            return
        }
        #[cfg(target_os="macos")]
        if running && _companion && v["kind"]=="saved_sync"{
            if let Some(peer)=v["peer"].as_str(){
                places::connect(st.clone(),self.ui.clone(),peer,v["explicit"]==true);
            }
            return
        }
        #[cfg(target_os="macos")]
        if running && v["kind"] == "catalog" {
            if let Some(link)=self.codex.as_ref(){
                link.refresh()
            }else{
                self.register_models(&v)
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if running && v["kind"] == "preference" {
            if let Ok(p) = serde_json::from_value(v["preference"].clone()) {
                self.pick(picker::Control::Pick(p))
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if running && v["kind"] == "feedback" {
            if let Some(good) = v["helpful"].as_bool() {
                self.pick(picker::Control::Rate(good))
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if v["kind"] == "codex" {
            if running && v["on"] == true {
                if v["preference"].is_object() {
                    if let Ok(p) = serde_json::from_value::<picker::Preference>(v["preference"].clone()) {
                        let _ = self.choose(p);
                    }
                }
                operator::keep_warm(st);
                let standby = v["standby"] == true;
                if !standby {
                    let target = self.preference.target_brain();
                    let billing = self.preference.billing;
                    if let Some(link) = self.codex.as_mut() {
                        if let Some(ready) = link.activate() {
                            let next_brain = target.unwrap_or_else(|| link.brain());
                            link.use_route(next_brain, billing);
                            let _ = self.ui.try_send((codex::PRIVATE, ready));
                            return;
                        }
                    }
                } else if self.active_provider() {
                    return;
                }
                let brain = self.preference.target_brain().unwrap_or_default();
                let billing = self.preference.billing;
                self.codex = Some(codex::Link::connect(
                    st.clone(),
                    self.ui.clone(),
                    standby,
                    self.openings.clone(),
                    brain,
                    billing,
                ));
            } else {
                self.codex = None;
                let _ = self.ui.try_send((
                    codex::PRIVATE,
                    json!({"phase":"codex","state":"offline","detail":"Disconnected"}),
                ));
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if v["kind"] == "ask_held" && running {
            let raw = v["text"].as_str().unwrap_or("");
            let ok = !raw.is_empty()
                && !dangerous(&normalized(raw))
                && self.codex.as_ref().is_some_and(|link| {
                    link.submit(
                        id,
                        raw.into(),
                        self.desk.selected_folder(),
                        self.preference.clone(),
                    )
                });
            if !ok {
                let _ = self.ui.try_send((
                    codex::PRIVATE,
                    json!({"phase":"selection_error","detail":"Not sent. Check the request."}),
                ));
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if v["kind"] == "codex_review" && running {
            if let (Some(c), Some(key)) = (&self.codex, v["token"].as_str()) {
                c.approve(key.to_owned(), v["allow"] == true);
                // Each background lane answers only its own question.
                for side in &self.sides {
                    side.approve(key.to_owned(), v["allow"] == true);
                }
            }
            return;
        }
        // Typed requests send no partials; the companion asks as the field opens.
        #[cfg(target_os="macos")]
        if v["kind"] == "warm" && running {
            operator::warm(st);
            return;
        }
        if v["kind"] == "scope" && running {
            self.desk.scope(v["path"].as_str().map(Into::into));
            return;
        }
        if v["kind"] == "dismiss" {
            #[cfg(target_os="macos")]
            {self.openings.clear();if let Some(link)=self.codex.as_ref(){link.recent.clear()}}
            self.desk.cancel();
            return;
        }
        // The finished sentence turned out to be for another device (the
        // iPhone): drop whatever was started here on its first words.
        #[cfg(target_os = "macos")]
        if v["kind"] == "abandon" {
            let started = self.early.started(id);
            self.early.forget();
            self.openings.clear();
            self.speech = Utterance { id, closed: true, open: self.speech.open, ..Default::default() };
            if !started {
                return;
            }
            v = json!({"kind":"stop"});
        }
        let valid =
            id > 0 && (id > self.speech.id || (id == self.speech.id && !self.speech.closed));
        // A countdown is waiting for an answer. Agreement ends here; anything
        // else stops it and carries on as a new direction.
        #[cfg(target_os = "macos")]
        if valid && matches!(v["kind"].as_str(), Some("partial" | "final")) {
            let text = v["text"].as_str().unwrap_or_default();
            if hold::hear(text, v["kind"] == "final") {
                self.speech = Utterance { id, closed: true, ..Default::default() };
                return;
            }
        }
        if (valid || !matches!(v["kind"].as_str(), Some("partial" | "final")))
            && self.lead.apply(&mut v)
        {
            return;
        }
        #[cfg(target_os="macos")]
        if matches!(v["kind"].as_str(),Some("stop"|"pause"|"resume"|"dismiss")) {
            self.upkeep=Default::default();self.studio.reset();self.openings.clear();
            if let Some(link)=self.codex.as_ref(){link.recent.clear()}
        }
        #[cfg(target_os="macos")]
        if matches!(v["kind"].as_str(),Some("stop"|"pause")) || (valid && v["kind"]=="final") {
            self.local_action.cancel()
        }
        // Held words may turn out to be for the owner's iPhone, so they only
        // warm things up. Nothing on this Mac is opened or started on them.
        #[cfg(target_os="macos")]
        let held=v["kind"]=="partial" && v["hold"]==true;
        // The fast ear hears a second sooner and guesses more. It may only
        // react (bring up a named app, get the screen read), never speak for
        // the owner: no stop, no model, no record of what was asked.
        #[cfg(target_os="macos")]
        if v["kind"]=="partial" && v["quick"]==true {
            if running && valid && _companion && !(self.speech.id==id && self.speech.closed) {
                let raw=v["text"].as_str().unwrap_or_default();
                self.openings.begin(id,v["origin"]=="phone");
                if !held {self.openings.prepare(id,raw,st.clone())}
                if self.warmed!=id && !raw.is_empty(){self.warmed=id;operator::warm(st)}
            }
            return
        }
        // The volume moves nothing on screen: it changes at once while a job
        // runs, and that job is neither steered nor stopped by it.
        #[cfg(target_os = "macos")]
        if running && valid && _companion && v["kind"]=="final"
            && self.codex.as_ref().is_some_and(|link|link.busy_with().is_some_and(|job|job!=id)) {
            let line=normalized(v["text"].as_str().unwrap_or_default());
            if let Some(ask)=timer::read(&line) {
                self.speech=Utterance{id,closed:true,..Default::default()};
                let _=self.ui.try_send((codex::PRIVATE,ask.event(id,true)));
                return
            }
            if let Some(quick)=instant::beside(&line) {
                self.speech=Utterance{id,closed:true,..Default::default()};
                let (st,ui,start)=(st.clone(),self.ui.clone(),std::time::Instant::now());
                tokio::spawn(async move {
                    let (label,reply)=instant::run(&st,quick).await;
                    let phase=if reply["isError"]==false{"complete"}else{"failed"};
                    let _=ui.try_send((codex::PRIVATE,json!({"phase":phase,"id":id,"detail":label,"route":"local","operation":"do","beside":true,"elapsed_us":start.elapsed().as_micros()})));
                });
                return
            }
        }
        // Asked to do this beside the job on screen: a second lane takes it.
        #[cfg(target_os="macos")]
        if running && valid && _companion && matches!(v["kind"].as_str(),Some("partial"|"final"))
            && inbox::inbox().count()==0 && operator::Reach::load(&st.cfg.dir).full() {
            let raw=v["text"].as_str().unwrap_or_default();
            let main=self.codex.as_ref().filter(|link|link.busy_with().is_some_and(|job|job!=id));
            if let Some(brain)=main.filter(|_|aside::asked(raw)).map(codex::Link::brain) {
                if v["kind"]=="final" {
                    let pressure = aside::current_memory_pressure();
                    let max_side_lanes = pressure.max_lanes(4).saturating_sub(1);
                    if max_side_lanes == 0 {
                        let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"side","id":id,"active_lanes":1,"state":"deferred_memory_pressure","text":raw})));
                        return;
                    }
                    self.speech=Utterance{id,closed:true,..Default::default()};
                    let (output,openings)=(self.ui.clone(),self.openings.clone());
                    let slot = if let Some(idx) = self.sides.iter().position(|l| l.busy_with().is_none()) {
                        idx
                    } else if self.sides.len() < max_side_lanes {
                        self.sides.push(codex::Link::beside(st.clone(), output, openings, brain, self.preference.billing));
                        self.sides.len() - 1
                    } else {
                        (id as usize) % self.sides.len()
                    };
                    if let Ok(mut pool) = aside::global_lane_pool().lock() {
                        let lane_key = format!("side-{slot}");
                        pool.release(&lane_key);
                        let _ = pool.admit(&lane_key, None, false, pressure);
                    }
                    let sent=self.sides[slot].submit(id,raw.to_owned(),self.desk.selected_folder(),self.preference.clone());
                    let active = (1 + self.sides.iter().filter(|l| l.busy_with().is_some()).count()).min(4);
                    let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"side","id":id,"lane_index":slot,"active_lanes":active,"state":if sent{"started"}else{"failed"},"text":raw})));
                }
                return
            }
        }
        #[cfg(target_os="macos")]
        if running && valid && _companion && matches!(v["kind"].as_str(),Some("partial"|"final")){
            let raw=v["text"].as_str().unwrap_or_default();
            let line=normalized(raw);
            if v["kind"]=="final"{
                let target=if inbox::inbox().count()>0{"MCP listener"}else if self.active_provider(){self.codex.as_ref().map_or("ChatGPT",|l|l.brain().name())}else{"Local only"};
                let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"run_step","request_id":id,"step":"provider","action":target})));
            }
            self.openings.begin(id,v["origin"]=="phone");
            if v["kind"]=="partial" {
                if !held {self.openings.prepare(id,raw,st.clone())}
                if self.warmed!=id && !raw.is_empty(){
                    self.warmed=id;
                    operator::warm(st);
                }
            }
            if v["kind"]=="final"{
                // The ordinary intent parser deduplicates launches. The
                // companion owns a verified receipt instead. Rebuild the
                // final requested set and join any existing launches.
                if self.speech.id==id{self.speech.fired.retain(|v|v=="pause")}
                if let Some(link)=self.codex.as_ref(){
                    let continuation=link.recent.begin(id,v["origin"]=="phone",raw);
                    if let Some((text,previous))=continuation.filter(|_|link.opted_in() && inbox::inbox().count()==0){
                        self.speech=Utterance{id,closed:true,..Default::default()};
                        self.studio.reset();self.upkeep=Default::default();
                        if !link.follow(id,text,previous,self.preference.clone()){
                            let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"failed","id":id,"detail":"Couldn’t continue in that app. Nothing sent."})));
                        }
                        return
                    }
                }
            }
            // Only the recognized app destination is reconciled. The raw
            // utterance and all non-creative actions stay untouched.
            let spoken=if v["voice"]==true{
                self.openings.spoken_destination(id,v["origin"]=="phone",&line)
            }else{None};
            // With full access the agent does this work itself, on screen. The
            // phrase-matched sheet writer is only for the guarded setting.
            if !held && !operator::Reach::load(&st.cfg.dir).full() && inbox::inbox().count()==0 && self.studio.receive(&v,spoken.as_deref().unwrap_or(&line),&self.ui,self.codex.as_ref(),&self.preference){
                if self.speech.id!=id{self.speech=Utterance{id,..Default::default()}}
                if v["kind"]=="final"{self.speech.closed=true;self.upkeep=Default::default()}
                return
            }
            // Spoken only: typed text is still being edited. A job already under
            // way is left alone until the whole sentence is in: half of one could
            // be thinking out loud, or the start of a second job.
            let elsewhere=self.codex.as_ref().is_some_and(|link|link.busy_with().is_some_and(|job|job!=id));
            if v["kind"]=="partial" && !held && v["voice"]==true && !elsewhere && !hold::pending() && self.active_provider() && inbox::inbox().count()==0 {
                if let Some(start_on)=self.early.partial(id,raw){
                    // A job known by heart waits for all of its words: it costs nothing to.
                    if habit::expects(&start_on) || !self.codex.as_ref().is_some_and(|link|link.submit(id,start_on,self.desk.selected_folder(),self.preference.clone())){
                        self.early.forget();
                    }
                }
            }
        }
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut intents = match v["kind"].as_str() {
            Some("goal_status") => {
                let pkt = self.goal_progress_packet(st, None);
                let _ = self.ui.try_send((0, pkt));
                return;
            }
            Some("fleet_drawer") => {
                let fleet = st.hub.as_ref().map(|h| h.fleet_cache_json());
                let drawer = fleet_health::build_drawer_from_hub_cache(
                    env!("CARGO_PKG_VERSION"),
                    &st.control.computer(),
                    fleet.as_ref(),
                    crate::hub::cached_local_tcc(),
                );
                let handoff = fleet_health::select_handoff_target(
                    &drawer,
                    v["target"].as_str(),
                    v["needs_gui"] == true,
                    v["allow_hub_fallback"] == true,
                );
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "fleet_drawer",
                        "drawer": drawer.to_json(),
                        "handoff": handoff.to_json(),
                    }),
                ));
                return;
            }
            Some("prewarm_hint") => {
                let blanked = crate::privacy::global().check_frontmost_sensitive().is_some();
                prewarm_cache::sync_privacy_blanked(blanked);
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let window_sig = v["window_sig"].as_str().unwrap_or("");
                let ring_seq = v["ring_seq"]
                    .as_u64()
                    .unwrap_or_else(|| crate::vision_ring::global_ring().len() as u64);
                let anchor_pt = match (v["x"].as_i64(), v["y"].as_i64()) {
                    (Some(x), Some(y)) => Some((x as i32, y as i32)),
                    _ => None,
                };
                let outline = v["compact_outline"].as_str().unwrap_or("");
                let action = anticipator::predict_and_prewarm_global(
                    window_sig,
                    ring_seq,
                    anchor_pt,
                    outline,
                    now_ms,
                );
                let reply = match action {
                    anticipator::AnticipateAction::PrefetchFree {
                        next,
                        confidence,
                        order,
                        needs_countdown_on_confirm,
                    } => json!({
                        "phase": "prewarm_status",
                        "prefetched": true,
                        "app": next.app,
                        "role": next.role,
                        "name": next.name,
                        "confidence": confidence,
                        "order": order,
                        "needs_countdown_on_confirm": needs_countdown_on_confirm,
                        "cache": prewarm_cache::prewarm_cache_status_json(),
                    }),
                    anticipator::AnticipateAction::NoPrefetch => json!({
                        "phase": "prewarm_status",
                        "prefetched": false,
                        "cache": prewarm_cache::prewarm_cache_status_json(),
                    }),
                };
                let _ = self.ui.try_send((0, reply));
                return;
            }
            Some("prewarm_lookup") => {
                let blanked = crate::privacy::global().check_frontmost_sensitive().is_some();
                prewarm_cache::sync_privacy_blanked(blanked);
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let key = prewarm_cache::PrewarmKey {
                    app: v["app"].as_str().unwrap_or("").to_ascii_lowercase(),
                    role: v["role"].as_str().unwrap_or("").to_owned(),
                    name: v["name"].as_str().unwrap_or("").to_owned(),
                };
                let window_sig = v["window_sig"].as_str().unwrap_or("");
                let ring_seq = v["ring_seq"]
                    .as_u64()
                    .unwrap_or_else(|| crate::vision_ring::global_ring().len() as u64);
                let lookup = prewarm_cache::lookup_warm(&key, window_sig, ring_seq, now_ms);
                let reply = match lookup {
                    prewarm_cache::PrewarmLookup::Hit {
                        anchor_pt,
                        compact_outline,
                        needs_countdown_on_confirm,
                        age_ms,
                    } => json!({
                        "phase": "prewarm_lookup",
                        "hit": true,
                        "anchor_pt": anchor_pt,
                        "compact_outline": compact_outline,
                        "needs_countdown_on_confirm": needs_countdown_on_confirm,
                        "age_ms": age_ms,
                    }),
                    prewarm_cache::PrewarmLookup::Miss { reason } => {
                        if v["penalize_miss"] == true {
                            anticipator::penalize_miss_global(
                                &anticipator::StepKey {
                                    app: key.app,
                                    role: key.role,
                                    name: key.name,
                                },
                                now_ms / 1000,
                            );
                        }
                        json!({
                            "phase": "prewarm_lookup",
                            "hit": false,
                            "reason": reason,
                        })
                    }
                };
                let _ = self.ui.try_send((0, reply));
                return;
            }
            Some("provider_route") => {
                let safe_for_local = v["safe_for_local"] == true;
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let preferred = v["preferred"]
                    .as_str()
                    .and_then(provider_router::ProviderId::parse);
                let outcome = provider_router::route_turn_and_record_efficiency(
                    provider_router::TurnRequest {
                        safe_for_local,
                        now_ms,
                        preferred,
                    },
                );
                let reply = match outcome {
                    provider_router::RouteOutcome::Selected {
                        provider,
                        is_half_open_probe,
                        switch_reason,
                    } => json!({
                        "phase": "provider_routed",
                        "provider": provider.display_name(),
                        "is_half_open_probe": is_half_open_probe,
                        "switch_reason": switch_reason,
                    }),
                    provider_router::RouteOutcome::AllUnavailable {
                        earliest_reopen_ms,
                        reason,
                    } => json!({
                        "phase": "provider_unavailable",
                        "earliest_reopen_ms": earliest_reopen_ms,
                        "reason": reason,
                    }),
                };
                let _ = self.ui.try_send((0, reply));
                return;
            }
            Some("provider_feedback") => {
                if let Some(pid) = v["provider"]
                    .as_str()
                    .and_then(provider_router::ProviderId::parse)
                {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let err_tag = match v["error"].as_str() {
                        Some("429") => Some("429"),
                        Some("529") => Some("529"),
                        Some("503") => Some("503"),
                        Some("timeout") => Some("timeout"),
                        Some(_) => Some("error"),
                        None => None,
                    };
                    provider_router::record_provider_feedback(
                        pid,
                        v["ok"] == true,
                        v["latency_ms"].as_f64(),
                        err_tag,
                        v["quota_left_pct"].as_u64().map(|q| q.min(100) as u8),
                        v["local_promoted"].as_bool(),
                        now_ms,
                    );
                }
                return;
            }
            Some("kv_slot_acquire") => {
                let lane = v["lane_id"].as_str().unwrap_or("main");
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let prefix_hash = v["prefix_hash"]
                    .as_u64()
                    .unwrap_or_else(|| local_slot_pin::hash_prompt_prefix(&v));
                let acq = local_slot_pin::global_kv_slot_pinner()
                    .lock()
                    .map(|mut p| p.acquire(lane, prefix_hash, now_ms))
                    .unwrap_or(local_slot_pin::SlotAcquire::AllSlotsBusy);
                let reply = match acq {
                    local_slot_pin::SlotAcquire::WarmHit {
                        id_slot,
                        cache_prompt,
                    } => json!({
                        "phase": "kv_slot",
                        "status": "warm_hit",
                        "id_slot": id_slot,
                        "cache_prompt": cache_prompt,
                    }),
                    local_slot_pin::SlotAcquire::ColdAssigned {
                        id_slot,
                        cache_prompt,
                    } => json!({
                        "phase": "kv_slot",
                        "status": "cold_assigned",
                        "id_slot": id_slot,
                        "cache_prompt": cache_prompt,
                    }),
                    local_slot_pin::SlotAcquire::AllSlotsBusy => json!({
                        "phase": "kv_slot",
                        "status": "all_slots_busy",
                    }),
                };
                let _ = self.ui.try_send((0, reply));
                return;
            }
            Some("kv_slot_release") => {
                if let Some(id_slot) = v["id_slot"].as_u64() {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if let Ok(mut p) = local_slot_pin::global_kv_slot_pinner().lock() {
                        p.release(id_slot as usize, now_ms);
                    }
                }
                return;
            }
            Some("voice_pacing") => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let safety = match v["safety"].as_str().unwrap_or("undoable") {
                    "committing" => voice_pacing::SafetyClass::Committing,
                    "free" => voice_pacing::SafetyClass::Free,
                    _ => voice_pacing::SafetyClass::Undoable,
                };
                let ctx = voice_pacing::PacingContext {
                    now_ms,
                    safety,
                    outcome_failed: v["outcome_failed"] == true,
                    ambiguous: v["ambiguous"] == true,
                    media_playing: v["media_playing"] == true,
                    focus_quiet_mode: v["focus_quiet_mode"] == true,
                    gap_since_last_cmd_ms: v["gap_since_last_cmd_ms"].as_u64().unwrap_or(8_000),
                    user_words_per_min: v["user_words_per_min"].as_u64().unwrap_or(130) as u16,
                    is_goal_milestone: v["is_goal_milestone"] == true,
                    countdown_s: v["countdown_s"].as_u64().map(|n| n.min(60) as u8),
                    draft_message: v["draft_message"].as_str().unwrap_or("").to_owned(),
                };
                let dir = voice_pacing::global_voice_pacing()
                    .lock()
                    .map(|mut arb| arb.decide(&ctx))
                    .unwrap_or(voice_pacing::PacingDirective::SilentChimeOnly {
                        reason: "lock_poisoned",
                    });
                let reply = match dir {
                    voice_pacing::PacingDirective::SilentChimeOnly { reason } => json!({
                        "phase": "voice_pacing",
                        "mode": "silent_chime_only",
                        "reason": reason,
                    }),
                    voice_pacing::PacingDirective::TerseSpoken { text } => json!({
                        "phase": "voice_pacing",
                        "mode": "terse_spoken",
                        "text": text,
                    }),
                    voice_pacing::PacingDirective::UrgentSpokenAlert { countdown_s, text } => json!({
                        "phase": "voice_pacing",
                        "mode": "urgent_spoken_alert",
                        "countdown_s": countdown_s,
                        "text": text,
                    }),
                };
                let _ = self.ui.try_send((0, reply));
                return;
            }
            Some("goal_edit") => {
                let op = match v["op"].as_str().unwrap_or("") {
                    "inject_constraint" => Some(goal_editor::GoalEditOp::InjectMidRunConstraint {
                        constraint: v["constraint"].as_str().unwrap_or("").to_owned(),
                    }),
                    "skip_step" => Some(goal_editor::GoalEditOp::SkipStep {
                        step_id: v["step_id"].as_str().unwrap_or("").to_owned(),
                        cascade: v["cascade"] == true,
                    }),
                    "edit_title" => Some(goal_editor::GoalEditOp::EditStepTitle {
                        step_id: v["step_id"].as_str().unwrap_or("").to_owned(),
                        new_title: v["new_title"].as_str().unwrap_or("").to_owned(),
                    }),
                    "reorder_step" => Some(goal_editor::GoalEditOp::ReorderPendingStep {
                        step_id: v["step_id"].as_str().unwrap_or("").to_owned(),
                        new_index: v["new_index"].as_u64().unwrap_or(0) as usize,
                    }),
                    "insert_after" => Some(goal_editor::GoalEditOp::InsertStepAfter {
                        after_step_id: v["after_step_id"].as_str().unwrap_or("").to_owned(),
                        new_step: goal_editor::EditableStep {
                            step_id: v["step_id"].as_str().unwrap_or("").to_owned(),
                            title: v["new_title"].as_str().unwrap_or("").to_owned(),
                            depends_on: v["depends_on"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default(),
                            status: goal_editor::StepStatus::Pending,
                        },
                    }),
                    _ => None,
                };
                if let Some(edit_op) = op {
                    let (outcome, plan) = goal_editor::apply_global_goal_edit(edit_op);
                    let _ = self.ui.try_send((
                        0,
                        json!({
                            "phase": "goal_edit",
                            "outcome": outcome,
                            "plan": plan,
                        }),
                    ));
                }
                return;
            }
            Some("latency_sample") => {
                let lane = match v["lane"].as_str().unwrap_or("local") {
                    "macro" | "zero_token_macro" => latency_governor::ExecutionLane::ZeroTokenMacro,
                    "cloud" | "cloud_model" => latency_governor::ExecutionLane::CloudModel,
                    _ => latency_governor::ExecutionLane::LocalModel,
                };
                let sample = latency_governor::TurnLatencySample {
                    lane,
                    stt_final_ms: v["stt_final_ms"].as_u64().unwrap_or(0),
                    endpoint_hold_ms: v["endpoint_hold_ms"].as_u64().unwrap_or(0),
                    model_ttft_ms: v["model_ttft_ms"].as_u64().unwrap_or(0),
                    first_action_ms: v["first_action_ms"].as_u64().unwrap_or(0),
                    premature_cut: v["premature_cut"] == true,
                    clean_dispatch: v["clean_dispatch"] == true,
                };
                let next_hold = latency_governor::record_global_turn_latency(sample);
                let mut stitcher = speech_stitch::ZeroCutVoiceStitcher::new(next_hold, 900);
                stitcher.set_soft_hold_ms(next_hold);
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "latency_governor",
                        "soft_hold_ms": stitcher.soft_hold_ms(),
                        "governor": latency_governor::latency_governor_status_json(),
                    }),
                ));
                return;
            }
            Some("verify_table") => {
                let before: Vec<table_verifier::CellState> =
                    serde_json::from_value(v["before"].clone()).unwrap_or_default();
                let after: Vec<table_verifier::CellState> =
                    serde_json::from_value(v["after"].clone()).unwrap_or_default();
                let edits: Vec<table_verifier::ExpectedCellEdit> =
                    serde_json::from_value(v["edits"].clone()).unwrap_or_default();
                let row_delta = v["expected_row_delta"].as_i64().unwrap_or(0) as isize;
                let before_rows = v["before_rows"].as_u64().unwrap_or(0) as usize;
                let after_rows = v["after_rows"].as_u64().unwrap_or(0) as usize;
                let verdict = crate::workbook::verify_sheet_cell_edits(
                    &before,
                    &after,
                    &edits,
                    row_delta,
                    before_rows,
                    after_rows,
                );
                let contract = effect_contract::verify_spreadsheet_contract(
                    &before,
                    &after,
                    &edits,
                    row_delta,
                    before_rows,
                    after_rows,
                );
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "verify_table",
                        "verified": contract.is_verified(),
                        "verdict": verdict,
                    }),
                ));
                return;
            }
            Some("diagnose_failure") => {
                let error_code = v["error_code"].as_str().unwrap_or("unknown");
                let raw_message = v["raw_message"].as_str().unwrap_or("");
                let committing_step = v["committing_step"] == true;
                let tool_name = v["tool_name"].as_str();
                let step_index = v["step_index"].as_u64().unwrap_or(0) as usize;
                let card = failure_autopsy::record_global_autopsy(&failure_autopsy::FailureContext {
                    error_code,
                    raw_message,
                    committing_step,
                    tool_name,
                    step_index,
                });
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "failure_autopsy",
                        "failure_autopsy": card,
                    }),
                ));
                return;
            }
            Some("autopsy_repair") => {
                let action = v["action"].as_str().unwrap_or("").trim();
                failure_autopsy::record_global_repair_request();
                if action != "inspect_and_resume" {
                    failure_autopsy::clear_global_autopsy();
                }
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "autopsy_repair_ack",
                        "action": action,
                        "status": if action == "inspect_and_resume" { "awaiting_user_review" } else { "repair_queued" },
                    }),
                ));
                return;
            }
            Some("verify_canvas_stroke") => {
                let w = v["width"].as_u64().unwrap_or(0) as usize;
                let h = v["height"].as_u64().unwrap_or(0) as usize;
                let before: Vec<u8> =
                    serde_json::from_value(v["before"].clone()).unwrap_or_default();
                let after: Vec<u8> =
                    serde_json::from_value(v["after"].clone()).unwrap_or_default();
                let spec: Option<canvas_contract::StrokeContractSpec> =
                    serde_json::from_value(v["spec"].clone()).ok();
                let (verified, verdict_json) = match spec {
                    Some(sp) => {
                        let contract =
                            effect_contract::verify_canvas_stroke_contract(&before, &after, w, h, &sp);
                        let raw = canvas_contract::verify_stroke_delta(&before, &after, w, h, &sp)
                            .ok()
                            .and_then(|v| serde_json::to_value(v).ok())
                            .unwrap_or(Value::Null);
                        (contract.is_verified(), raw)
                    }
                    None => (false, Value::Null),
                };
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "verify_canvas_stroke",
                        "verified": verified,
                        "verdict": verdict_json,
                    }),
                ));
                return;
            }
            Some("verify_viewport_orbit") => {
                let w = v["width"].as_u64().unwrap_or(0) as usize;
                let h = v["height"].as_u64().unwrap_or(0) as usize;
                let before: Vec<u8> =
                    serde_json::from_value(v["before"].clone()).unwrap_or_default();
                let after: Vec<u8> =
                    serde_json::from_value(v["after"].clone()).unwrap_or_default();
                let roi = canvas_contract::ViewportRoi {
                    x0: v["roi"]["x0"].as_u64().unwrap_or(0) as usize,
                    y0: v["roi"]["y0"].as_u64().unwrap_or(0) as usize,
                    x1: v["roi"]["x1"].as_u64().unwrap_or(w as u64) as usize,
                    y1: v["roi"]["y1"].as_u64().unwrap_or(h as u64) as usize,
                };
                let spinner_mask = v["spinner_mask"].as_u64().unwrap_or(0);
                let min_delta = v["min_channel_delta"].as_u64().unwrap_or(12).min(255) as u8;
                let contract = effect_contract::verify_viewport_orbit_contract(
                    &before,
                    &after,
                    w,
                    h,
                    roi,
                    spinner_mask,
                    min_delta,
                );
                let raw = region_diff::verify_orbit_in_dirty_rect(
                    &before,
                    &after,
                    w,
                    h,
                    region_diff::DirtyRect {
                        x0: roi.x0,
                        y0: roi.y0,
                        x1: roi.x1,
                        y1: roi.y1,
                    },
                    spinner_mask,
                    min_delta,
                )
                .ok()
                .and_then(|v| serde_json::to_value(v).ok())
                .unwrap_or(Value::Null);
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "verify_viewport_orbit",
                        "verified": contract.is_verified(),
                        "verdict": raw,
                    }),
                ));
                return;
            }
            Some("focus_shield") => {
                let now_ms = v["now_ms"].as_u64().unwrap_or_else(window_cache::now_epoch_ms);
                let title_buf: Vec<String> = v["visible_titles"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let title_refs: Vec<&str> = title_buf.iter().map(String::as_str).collect();
                let obs = focus_shield::FocusObservation {
                    now_ms,
                    system_screen_capture_active: v["system_screen_capture_active"] == true,
                    visible_titles: &title_refs,
                    macos_focus_active: v["macos_focus_active"] == true,
                    ms_since_user_keystroke: v["ms_since_user_keystroke"].as_u64(),
                    manual_shield: v["manual_shield"].as_bool(),
                    callout_pending: v["callout_pending"] == true,
                };
                let dir = focus_shield::evaluate_global_focus_shield(&obs);
                let snap = focus_shield::global_focus_shield_snapshot();
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "focus_shield",
                        "directive": dir,
                        "quiet_focus_shield": snap,
                    }),
                ));
                return;
            }
            Some("launch_recipe") => {
                let recipe_id = v["recipe_id"].as_str().unwrap_or("").trim();
                let slot_buf: Vec<String> = v["slot_inputs"]
                    .as_array()
                    .or_else(|| v["args"].as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let slot_refs: Vec<&str> = slot_buf.iter().map(String::as_str).collect();
                goal_recipes::ensure_global_hydrated(&st.cfg.dir);
                let res = goal_recipes::global_recipe_book()
                    .lock()
                    .map(|mut book| {
                        let out = book.prepare_launch(recipe_id, &slot_refs);
                        if out.is_ok() {
                            let _ = book.save_to_disk(&st.cfg.dir);
                        }
                        out
                    })
                    .unwrap_or(Err(goal_recipes::PinError::RecipeNotFound));
                match res {
                    Ok(plan) => {
                        let _ = self.ui.try_send((
                            0,
                            json!({
                                "phase": "goal_recipes",
                                "ok": true,
                                "launch_plan": plan,
                                "pinned_recipes": goal_recipes::pinned_recipes_wire_json(),
                            }),
                        ));
                    }
                    Err(err) => {
                        let _ = self.ui.try_send((
                            0,
                            json!({
                                "phase": "goal_recipes",
                                "ok": false,
                                "error": err,
                                "pinned_recipes": goal_recipes::pinned_recipes_wire_json(),
                            }),
                        ));
                    }
                }
                return;
            }
            Some("handoff_session") => {
                let target_node = v["target_node"].as_str().unwrap_or("").trim();
                let target_os = session_continuity::DeviceOs::parse_str(
                    v["target_os"].as_str().unwrap_or("macOS"),
                );
                let target_online = v["target_online"].as_bool().unwrap_or_else(|| {
                    st.hub.as_ref().is_some_and(|h| {
                        h.fleet_health_snapshot().iter().any(|row| {
                            goal_recipes::sanitize_id(row["name"].as_str().unwrap_or(""))
                                == goal_recipes::sanitize_id(target_node)
                                && row["grade"].as_str() == Some("healthy")
                        })
                    })
                });
                let now_ms = v["now_ms"]
                    .as_u64()
                    .unwrap_or_else(window_cache::now_epoch_ms);
                let info = session_continuity::FleetNodeInfo {
                    node_id: target_node.to_owned(),
                    os: target_os,
                    online: target_online,
                };
                match session_continuity::initiate_global_handoff(&info, now_ms) {
                    Ok(bundle) => {
                        let _ = self.ui.try_send((
                            0,
                            json!({
                                "phase": "session_continuity",
                                "ok": true,
                                "bundle": bundle,
                                "session_continuity": session_continuity::session_continuity_card_json(&[]),
                            }),
                        ));
                    }
                    Err(err) => {
                        let _ = self.ui.try_send((
                            0,
                            json!({
                                "phase": "session_continuity",
                                "ok": false,
                                "reason": err,
                                "session_continuity": session_continuity::session_continuity_card_json(&[]),
                            }),
                        ));
                    }
                }
                return;
            }
            Some("game_shield") => {
                let now_ms = v["now_ms"]
                    .as_u64()
                    .unwrap_or_else(window_cache::now_epoch_ms);
                let quns = game_shield::WinNotificationState::from_quns_code(
                    v["quns"].as_u64().unwrap_or(5) as u32,
                );
                let exe = v["fg_process_exe"].as_str().unwrap_or("");
                let cls = v["fg_window_class"].as_str().unwrap_or("");
                let mon = game_shield::WinRect {
                    left: 0,
                    top: 0,
                    right: v["monitor_w"].as_i64().unwrap_or(1920) as i32,
                    bottom: v["monitor_h"].as_i64().unwrap_or(1080) as i32,
                };
                let fg = game_shield::WinRect {
                    left: 0,
                    top: 0,
                    right: v["fg_w"].as_i64().unwrap_or(mon.right as i64) as i32,
                    bottom: v["fg_h"].as_i64().unwrap_or(mon.bottom as i64) as i32,
                };
                let sample = game_shield::WinForegroundSample {
                    now_ms,
                    quns,
                    fg_process_exe: exe,
                    fg_window_class: cls,
                    fg_rect: fg,
                    monitor_rect: mon,
                };
                let active = game_shield::update_global_game_shield(&sample);
                let wire = game_shield::global_game_shield_wire_json(&st.control.computer());
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "game_shield",
                        "game_shield_active": active,
                        "game_shield": wire,
                    }),
                ));
                return;
            }
            Some("reconnect_peer") | Some("reconnect_fleet_peer") => {
                let node_id = v["node_id"].as_str().unwrap_or("").trim();
                let now_ms = v["now_ms"]
                    .as_u64()
                    .unwrap_or_else(window_cache::now_epoch_ms);
                let (accepted, probe_ready) =
                    fleet_auto_heal::request_global_manual_reconnect(node_id, now_ms);
                let _ = self.ui.try_send((
                    0,
                    json!({
                        "phase": "fleet_auto_heal",
                        "ok": accepted,
                        "node_id": node_id,
                        "probe_ready": probe_ready,
                        "fleet_auto_heal": fleet_auto_heal::fleet_auto_heal_cards_json(),
                    }),
                ));
                return;
            }
            Some("undo_last") => {
                let detail = match crate::action_journal::global_journal().rewind_last_native() {
                    Ok(done) => done,
                    Err(err) => err,
                };
                let mut pkt = self.goal_progress_packet(st, None);
                pkt["undo_result"] = json!(detail);
                let _ = self.ui.try_send((0, pkt));
                return;
            }
            Some("replay_goal") => {
                let goal_id = v["goal_id"].as_str().unwrap_or("").trim();
                let confirmed = v["confirmed_irreversible"] == true;
                if !goal_store::is_safe_goal_id(goal_id) {
                    let pkt = self.goal_progress_packet(st, Some("Invalid replay goal ID"));
                    let _ = self.ui.try_send((0, pkt));
                    return;
                }
                if let Some(raw_macro_id) = goal_id.strip_prefix("macro-") {
                    let Ok(macro_id) = raw_macro_id.parse::<usize>() else {
                        let pkt = self.goal_progress_packet(st, Some("Invalid distilled macro ID"));
                        let _ = self.ui.try_send((0, pkt));
                        return;
                    };
                    let owned_args: Vec<String> = v["args"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|item| item.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                    match macro_miner::try_instantiate_macro(macro_id, &arg_refs) {
                        Some(Ok(plan)) => {
                            match replay_trace::ReplayTrace::from_zero_token_plan(
                                goal_id,
                                format!("macro-{macro_id}"),
                                &plan,
                            ) {
                                Ok(trace) => {
                                    let needs_confirm = trace.steps.iter().any(|s| s.irreversible);
                                    if needs_confirm && !confirmed {
                                        let pkt = self.goal_progress_packet(
                                            st,
                                            Some("Confirm replay before irreversible step"),
                                        );
                                        let _ = self.ui.try_send((0, pkt));
                                        return;
                                    }
                                    let _ = self.ui.try_send((
                                        0,
                                        json!({
                                            "phase": "replay_queued",
                                            "goal_id": goal_id,
                                            "macro_id": macro_id,
                                            "steps": trace.steps.len(),
                                            "model_tokens": 0
                                        }),
                                    ));
                                }
                                Err(why) => {
                                    let pkt = self.goal_progress_packet(st, Some(why));
                                    let _ = self.ui.try_send((0, pkt));
                                }
                            }
                        }
                        Some(Err(why)) => {
                            let pkt = self.goal_progress_packet(st, Some(why));
                            let _ = self.ui.try_send((0, pkt));
                        }
                        None => {
                            let pkt = self.goal_progress_packet(st, Some("Distilled macro not found"));
                            let _ = self.ui.try_send((0, pkt));
                        }
                    }
                    return;
                }
                let trace_path = st.cfg.dir.join("traces").join(format!("{goal_id}.jsonl"));
                match replay_trace::ReplayTrace::load_jsonl(&trace_path) {
                    Ok(trace) if !trace.steps.is_empty() => {
                        let needs_confirm = trace.steps.iter().any(|s| s.irreversible);
                        if needs_confirm && !confirmed {
                            let pkt = self.goal_progress_packet(
                                st,
                                Some("Confirm replay before irreversible step"),
                            );
                            let _ = self.ui.try_send((0, pkt));
                            return;
                        }
                        let _ = self.ui.try_send((
                            0,
                            json!({
                                "phase": "replay_queued",
                                "goal_id": goal_id,
                                "steps": trace.steps.len(),
                                "model_tokens": 0
                            }),
                        ));
                    }
                    _ => {
                        let pkt = self.goal_progress_packet(st, Some("Verified replay trace unavailable"));
                        let _ = self.ui.try_send((0, pkt));
                    }
                }
                return;
            }
            Some("stop") => vec![Intent::Stop],
            Some("pause") => {
                if let Some(goal_id) = self.active_goal_id.as_deref() {
                    if let Ok(mut store) = goal_store::GoalStore::open(&st.cfg.dir.join("goals.db")) {
                        let _ = store.set_status(goal_id, task_state::TaskStatus::Interrupted, Some("Paused by you"));
                    }
                }
                let pkt = self.goal_progress_packet(st, Some("Paused by you"));
                let _ = self.ui.try_send((0, pkt));
                vec![Intent::Pause]
            }
            Some("resume") => {
                crate::interrupt::global().resume();
                let live_ui = yield_handoff::capture_live_ui_digest();
                let delta = yield_handoff::resume_with_digest(&live_ui);
                if let Some(goal_id) = self.active_goal_id.as_deref() {
                    if let Ok(mut store) = goal_store::GoalStore::open(&st.cfg.dir.join("goals.db")) {
                        let _ = store.set_status(goal_id, task_state::TaskStatus::Running, None);
                    }
                }
                let mut pkt = self.goal_progress_packet(st, None);
                if let Some(d) = delta {
                    pkt["resume_delta"] = json!(d);
                }
                let _ = self.ui.try_send((0, pkt));
                vec![Intent::Resume]
            }
            Some("status") => vec![Intent::ShowStatus],
            Some("partial" | "final") => {
                let raw_text = v["text"].as_str().unwrap_or("");
                if v["kind"] == "partial" {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let _ = self.preflight.on_partial(raw_text, now_ms, &[]);
                }
                if v["kind"] == "final" {
                    let warm = self.preflight.take_commit_warm();
                    live_stream::store_pending_preflight(warm);
                    if yield_handoff::is_resume_phrase(raw_text) && yield_handoff::is_yielded_for_user() {
                        crate::interrupt::global().resume();
                        let live_ui = yield_handoff::capture_live_ui_digest();
                        let delta = yield_handoff::resume_with_digest(&live_ui);
                        let mut pkt = self.goal_progress_packet(st, None);
                        if let Some(d) = delta {
                            pkt["resume_delta"] = json!(d);
                        }
                        let _ = self.ui.try_send((0, pkt));
                    }
                    if let Some(trigger) = goal_store::detect_goal_trigger(raw_text) {
                        let db_path = st.cfg.dir.join("goals.db");
                        match trigger {
                            goal_store::GoalTrigger::Start(title) => {
                                if let Ok(mut store) = goal_store::GoalStore::open(&db_path) {
                                    let goal_id = format!("goal-{id}");
                                    let mut machine = task_state::TaskMachine::running();
                                    if machine.set_plan(vec![task_state::PlanStep::new("s0", &title, true)]).is_ok()
                                        && store.create_goal_from_machine(&goal_id, &title, &machine).is_ok()
                                    {
                                        self.active_goal_id = Some(goal_id);
                                        let pkt = self.goal_progress_packet(st, None);
                                        let _ = self.ui.try_send((0, pkt));
                                    }
                                }
                            }
                            goal_store::GoalTrigger::Resume => {
                                let mut resumed_ctx = None;
                                if let Ok(mut store) = goal_store::GoalStore::open(&db_path) {
                                    if let Ok(active) = store.list_active_goals() {
                                        if let Some(first) = active.first() {
                                            let _ = store.set_status(&first.goal_id, task_state::TaskStatus::Running, None);
                                            resumed_ctx = store.compacted_resume_context(&first.goal_id, &[], 10).ok();
                                            self.active_goal_id = Some(first.goal_id.clone());
                                        }
                                    }
                                }
                                let mut pkt = self.goal_progress_packet(st, None);
                                if let Some(ctx) = resumed_ctx {
                                    pkt["compacted_resume_prompt"] = json!(ctx.full_prompt);
                                    pkt["done_step_ids"] = json!(ctx.done_step_ids);
                                }
                                let _ = self.ui.try_send((0, pkt));
                            }
                            goal_store::GoalTrigger::Status => {
                                let pkt = self.goal_progress_packet(st, None);
                                let _ = self.ui.try_send((0, pkt));
                                return;
                            }
                        }
                    }
                }
                self.speech
                    .accept(id, v["text"].as_str().unwrap_or(""), v["kind"] == "final")
            }
            _ => return,
        };
        // A quick command is taken only on its own. Beside a running job the
        // same words may be steering it, so they go to the model.
        #[cfg(target_os = "macos")]
        {
            let alone = _companion && !self.codex.as_ref().is_some_and(|link| link.busy_with().is_some_and(|job| job != id));
            for intent in &mut intents {
                let model = matches!(intent, Intent::Quick(quick) if !(alone && instant::ready(*quick)));
                // Only the companion keeps time.
                if model || (!_companion && matches!(intent, Intent::Timer(_))) {
                    *intent = Intent::Route(v["text"].as_str().unwrap_or_default().trim().into());
                }
            }
        }
        if running && valid && matches!(v["kind"].as_str(), Some("partial" | "final")) {
            let raw = v["text"].as_str().unwrap_or("");
            let t = normalized(raw);
            #[cfg(target_os="macos")]
            if held {intents.retain(|i|matches!(i,Intent::Stop|Intent::Pause))}
            #[cfg(target_os="macos")]
            if _companion && v["kind"]=="partial" {
                for intent in &intents{
                    if let Intent::Open(name)=intent{
                        self.openings.open(id,launch::Target(name.clone()),st.clone());
                    }
                }
                intents.retain(|i|!matches!(i,Intent::Open(_)));
            }
            #[cfg(target_os="macos")]
            if _companion && v["kind"]=="final" && !intents.is_empty() && intents.iter().all(|i|matches!(i,Intent::Open(_))){
                let apps=intents.into_iter().filter_map(|i|if let Intent::Open(app)=i{Some(app)}else{None}).collect();
                self.openings.settle(id,apps,st.clone(),self.ui.clone(),start);
                return
            }
            #[cfg(target_os = "macos")]
            if _companion && v["kind"]=="final" && self.active_provider() && inbox::inbox().count()==0 &&
                intents.iter().any(|i|matches!(i,Intent::Route(_)|Intent::Correct(_))) &&
                launch::Target::compound(raw).is_some(){
                // Preserve the named target when a second clause starts
                // with “then”. One owner performs the launch and binds it.
                intents=vec![Intent::Route(raw.to_owned())];
            }
            #[cfg(target_os = "macos")]
            if _companion {
                let maintenance=if v["kind"]=="final"{
                    self.upkeep.accept(&t,v["origin"]=="phone")
                }else{maintenance::request(&t)};
                if v["kind"]=="final" && !self.active_provider() && inbox::inbox().count()==0 {
                    if let Some(task)=app_action::LocalTask::parse(raw) {
                        self.local_action.start(task,st.clone(),id,self.ui.clone());
                        return
                    }
                }
                if let Some((mut reply,mode)) = maintenance {
                    if v["kind"] == "final" {
                        reply["id"] = json!(id);
                        maintenance::dispatch(reply,mode,&st.cfg.dir,self.ui.clone());
                    }
                    return;
                }
            }
            #[cfg(target_os = "macos")]
            let words=if v["voice"]==true && v["kind"]=="final"{places::speech(raw)}else{std::borrow::Cow::Borrowed(raw)};
            #[cfg(target_os="macos")]
            if let Some(mut reply)=places::handle(&st.cfg.dir,&words,_companion,v["kind"]=="final"){
                if !reply.is_null(){
                    reply["id"]=json!(id);
                    let _=self.ui.try_send((codex::PRIVATE,reply));
                }
                return
            }
            #[cfg(target_os="macos")]
            if !dangerous(&t) && v["kind"] == "final" {
                let overlay = match t.as_str() {
                    "keep that up"
                    | "keep it up"
                    | "keep that on screen"
                    | "leave that up"
                    | "leave it there"
                    | "leave it on screen"
                    | "leave that on screen"
                    | "leave it on the screen"
                    | "keep that visible"
                    | "pin that"
                    | "pin this"
                    | "pin the answer"
                    | "keep this guide" => Some("pin"),
                    "clear that" | "clear this" | "unpin that" | "dismiss that"
                    | "hide that bubble" => Some("clear_last"),
                    "clear annotations"
                    | "clear my annotations"
                    | "clear guides"
                    | "clear all bubbles"
                    | "clear the bubbles"
                    | "clear all guides"
                    | "clear the drawings" => Some("clear_all"),
                    "show last answer"
                    | "show the whole answer"
                    | "expand the answer"
                    | "show full answer" => Some("expand"),
                    _ => None,
                };
                if let Some(action) = overlay {
                    let _ = self.ui.try_send((
                        codex::PRIVATE,
                        json!({"phase":"display_command","action":action,"request_id":id}),
                    ));
                    return;
                }
                if matches!(
                    t.as_str(),
                    "use local mode" | "switch to local mode"
                ) {
                    let has_local = local_models::collect_live_local_inventory(None).cards.iter().any(|c| c.selectable);
                    if has_local {
                        self.preference.provider = "local".into();
                        self.preference.model = "holo4".into();
                        self.preference.effort.clear();
                        let pref = self.preference.clone();
                        let _ = self.ui.try_send((codex::PRIVATE, json!({"phase":"choose_agent","on":true,"preference":pref})));
                    } else {
                        let _ = self.ui.try_send((codex::PRIVATE, json!({"phase":"choose_agent","on":false})));
                    }
                    return;
                }
                if matches!(t.as_str(), "disconnect chatgpt" | "disconnect chat gpt") {
                    let _ = self.ui.try_send((codex::PRIVATE, json!({"phase":"choose_agent","on":false})));
                    return;
                }
                if matches!(
                    t.as_str(),
                    "connect chatgpt"
                        | "use chatgpt"
                        | "connect chat gpt"
                        | "use chat gpt"
                        | "connect codex"
                        | "use codex"
                        | "connect chat g p t"
                        | "use chat g p t"
                        | "connect openai"
                        | "use openai"
                ) {
                    self.preference.provider = "chatgpt".into();
                    self.preference.model.clear();
                    self.preference.effort.clear();
                    let billing = self.preference.billing;
                    if let Some(link) = self.codex.as_mut() {
                        link.use_route(brain::Brain::ChatGpt, billing);
                    }
                    let _ = self.ui.try_send((
                        codex::PRIVATE,
                        json!({"phase":"choose_agent","on":true,"preference":self.preference}),
                    ));
                    return;
                }
                if let Some((pin, question)) = picker::directed(raw, &self.preference) {
                    let event = match self.choose(pin) {
                        Err(msg) => json!({"phase":"selection_error","detail":msg}),
                        Ok(choice) if !self.active_provider() => {
                            // Wake directly onto the requested cloud provider/billing mode and run immediately.
                            json!({"phase":"choose_agent","on":true,"preference":choice,"instruction":question})
                        }
                        Ok(choice) => {
                            if let Some(link) = self.codex.as_mut() {
                                let next_brain = choice.target_brain().unwrap_or_else(|| link.brain());
                                link.use_route(next_brain, choice.billing);
                            }
                            if self.codex.as_ref().is_some_and(|link| {
                                link.submit(
                                    id,
                                    question.to_owned(),
                                    self.desk.selected_folder(),
                                    choice.clone(),
                                )
                            }) {
                                json!({"phase":"preference","preference":choice,"connected":true,"confirmed":!self.catalog.is_empty()})
                            } else {
                                json!({"phase":"selection_error","detail":"Reconnect first. Nothing sent."})
                            }
                        }
                    };
                    let _ = self.ui.try_send((codex::PRIVATE, event));
                    return;
                }
                if let Some(action) = picker::control_with_catalog(raw, &self.preference, &self.catalog) {
                    self.pick(action);
                    return;
                }
            }
            if !dangerous(&t)
                && !intents.iter().any(|i| {
                    matches!(
                        i,
                        Intent::Stop | Intent::Pause | Intent::Resume | Intent::ShowStatus
                    )
                })
            {
                #[cfg(target_os="macos")]
                if let Some(packet)=local_documents::message(&t,self.desk.selected_folder().is_some(),id,v["kind"]=="final"){
                    if self.desk.document(packet["phase"].as_str().unwrap_or("")){
                        let _=self.ui.try_send((codex::PRIVATE,packet));
                        return
                    }
                }
                let heard = if v["voice"] == true && v["kind"] == "final" && self.desk.selected_folder().is_some() {
                    report::spoken_total(&t)
                } else {
                    None
                };
                if self.desk.handle(heard.as_deref().unwrap_or(raw), id, v["kind"] == "final") {
                    return;
                }
                if !self.desk.has_focus()
                    && self.steered != Some(id)
                    && (t == "actually"
                        || t.starts_with("actually ")
                        || t.starts_with("change course ")
                        || t.starts_with("instead "))
                    && interrupt::global().is_automating()
                {
                    // Never expose volatile words to an agent. A new direction only
                    // settles after recognition. The current batch yields now.
                    st.control.push_steer(
                        "Direction changing. Wait for the final instruction.",
                        "pilot",
                        None,
                    );
                    self.steered = Some(id);
                    emit(
                        json!({"phase":"steered","detail":"Changing course","id":id,"control_us":start.elapsed().as_micros()}),
                    );
                }
            }
        }
        // Words already with the model are not asked for again.
        #[cfg(target_os="macos")]
        if _companion && v["kind"]=="final" {
            let rest=self.early.rest(id,v["text"].as_str().unwrap_or_default());
            if rest!=early::Rest::All{
                intents.retain(|i|!matches!(i,Intent::Route(_)|Intent::Correct(_)));
                if let early::Rest::More(text)=rest{intents.push(Intent::Route(text))}
            }
        }
        for intent in intents {
            match intent {
                Intent::Stop | Intent::Pause => {
                    self.desk.cancel();
                    stop(st, intent == Intent::Pause);
                    emit(
                        json!({"phase":"interrupted","id":id,"control_us":start.elapsed().as_micros(),"detail":if intent==Intent::Pause{"Paused"}else{"Stopped"}}),
                    );
                }
                Intent::Resume => {
                    // A stray voice result must never release a physical kill switch.
                    if v["kind"] == "resume" || st.control.state() == RunState::Paused {
                        resume(st)
                    } else if !running {
                        notify("interrupted", "Stopped")
                    } else {
                        notify("ready", "Ready")
                    }
                }
                Intent::ShowStatus => emit(
                    json!({"phase":"status","id":id,"detail":st.control.state().as_str(),"waiting":inbox::inbox().count(),"active":crate::interrupt::global().is_automating()}),
                ),
                Intent::Hold => {
                    emit(json!({"phase":"review","detail":"Action held for review","id":id}))
                }
                _ if st.control.state() != RunState::Running
                    || interrupt::global().is_aborted() =>
                {
                    notify("interrupted", "Resume first")
                }
                #[cfg(target_os = "macos")]
                Intent::Timer(ask) => {
                    let _=self.ui.try_send((u64::MAX,ask.event(id,false)));
                }
                Intent::Compute(answer) => {
                    let _=self.ui.try_send((u64::MAX,json!({"phase":"calculation","route":"local","id":id,
                        "expression":answer.expression,"body":answer.value,"elapsed_us":start.elapsed().as_micros()})));
                }
                #[cfg(target_os = "macos")]
                Intent::Route(text) | Intent::Correct(text)
                    if self.active_provider() && inbox::inbox().count() == 0 =>
                {
                    if !self.codex.as_ref().unwrap().submit(
                        id,
                        text,
                        self.desk.selected_folder(),
                        self.preference.clone(),
                    ) {
                        self.codex = None;
                        let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"codex","request_id":id,"state":"offline","detail":"Not sent. Reconnect Codex."})));
                    }
                }
                Intent::Correct(text) => {
                    if let Err(detail) = deliver(
                        json!({"instruction":text,"id":id,"source":"pilot","revision":true,"review_required":true}),
                    ) {
                        if interrupt::global().is_automating() && self.steered != Some(id) {
                            st.control.push_steer(text, "pilot", None);
                            notify("steered", "Direction updated");
                        } else {
                            notify("unavailable", detail);
                        }
                    }
                }
                Intent::Route(text) => {
                    #[cfg(target_os="macos")]
                    if _companion{
                        let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"run_step","request_id":id,"step":"route","action":"External MCP"})));
                    }
                    if let Err(detail) = deliver(
                        json!({"instruction":text,"id":id,"source":"pilot","review_required":true}),
                    ) {
                        #[cfg(target_os = "macos")]
                        if self.codex.is_some() && inbox::inbox().count() == 0 {
                            let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"pending_instruction","request_id":id,"instruction":text,"detail":"Not sent"})));
                            continue;
                        }
                        #[cfg(target_os="macos")]
                        if _companion{
                            let _=self.ui.try_send((codex::PRIVATE,json!({"phase":"run_step","request_id":id,"step":"unavailable","action":"No active listener"})));
                        }
                        notify("unavailable", detail);
                    }
                }
                action => {
                    let st = st.clone();
                    let generation = interrupt::global().generation();
                    tokio::spawn(async move {
                        if interrupt::global().generation() != generation
                            || interrupt::global().is_aborted()
                        {
                            return;
                        }
                        let operation = match &action {
                            Intent::Open(_) => "open",
                            Intent::Run(_) => "run",
                            _ => "do",
                        };
                        let (label, res) = match action {
                            Intent::Open(a) => {
                                notify("navigating", &a);
                                (
                                    a.to_string(),
                                    Ok(crate::tools::call(
                                        &st,
                                        "App",
                                        json!({"name":a,"mode":"launch","background":true,"pilot_exact":true}),
                                    )
                                    .await),
                                )
                            }
                            Intent::Run(name) => {
                                notify("thinking", "Running recipe");
                                let res = recipe(&st, &name).await;
                                (name, res)
                            }
                            #[cfg(target_os = "macos")]
                            Intent::Quick(quick) => {
                                let (done, reply) = instant::run(&st, quick).await;
                                (done, Ok(reply))
                            }
                            _ => return,
                        };
                        if interrupt::global().generation() != generation {
                            return;
                        }
                        let already = res.as_ref().is_ok_and(|r| {
                            r["content"][0]["text"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("Already open:"))
                        });
                        let ok = res.is_ok_and(|r| r["isError"] == false);
                        emit(
                            json!({"phase":if ok{"complete"}else{"failed"},"id":id,"detail":label,"route":"local","operation":operation,"already_open":already,"elapsed_us":start.elapsed().as_micros()}),
                        );
                    });
                }
            }
        }
    }
}

/// What a tool call is doing, for the companion to put in plain words.
pub fn call_name(tool: &str, args: &Value) -> String {
    match args["action"].as_str() {
        Some(action @ ("annotate" | "annotate_clear")) if tool == "Batch" => action.into(),
        _ => tool.into(),
    }
}
pub fn activity(tool: &str, args: &Value) {
    if EVENTS.get().is_none_or(|s| s.receiver_count() == 0) {
        return;
    }
    #[cfg(target_os = "macos")]
    if matches!(tool, "Click" | "Type") {
        // Emit a single marker after the actual target was resolved.
        return;
    }
    let phase = match tool {
        "Type" => "typing",
        "Click" => "click",
        "Scroll" => "navigating",
        "Snapshot" | "Screenshot" | "Look" | "Scrape" => "reading",
        "Move" if args["drag"] == true || args["from_loc"].is_array() => "drag",
        "Move" => "navigating",
        "WaitFor" | "Wait" => return,
        _ => "thinking",
    };
    let point = args["loc"]
        .as_array()
        .filter(|v| v.len() == 2 && v.iter().all(Value::is_number));
    emit(json!({"phase":phase,"detail":tool,"call":call_name(tool,args),"point":point,"from":args["from_loc"]}));
}
#[cfg(test)]
mod tests {
    #[test]
    fn unsent_drafts_and_clear_requests_are_distinct() {
        assert!(!super::dangerous(&super::normalized(
            "Draft a note and don’t send it"
        )));
        assert!(!super::dangerous("compose a reply but do not submit it"));
        assert!(super::dangerous("draft a note and send it"));
        assert!(super::dangerous(
            "draft do not send it then send it tomorrow"
        ));
        assert!(super::dangerous("do not send that email"));
        assert!(!dangerous("now add a booking fee to my share"));
        assert!(dangerous("share my bill with my friends"));
        assert!(dangerous("add 3 to my share then share the total"));
        assert!(dangerous("share the price per share"));
    }
    use super::*;
    #[test]
    fn artwork_never_selects_a_sample() {
        let mut s=Utterance::default();
        assert!(s.accept(40,"draw a pixel cat in excel",false).is_empty());
        assert!(matches!(s.accept(40,"draw a pixel cat in excel",true).as_slice(),[Intent::Route(_)]));
        assert!(s.accept(40,"draw a pixel cat in excel",true).is_empty());
        assert_eq!(s.accept(41,"draw a cat in excel and send it",true),vec![Intent::Hold]);
    }
    #[test]
    fn a_polite_question_waits_for_the_rest_before_launching() {
        let mut input = Utterance::default();
        assert!(input.accept(114,"Would you open Calculator",false).is_empty());
        let final_intent=input.accept(114,"Would you open Calculator",true);
        assert!(matches!(final_intent.as_slice(),[Intent::Open(label)] if label=="Calculator"));
        assert!(input.accept(115,"Please could you open Calculator",false).is_empty());
        assert!(!input.accept(115,"Please could you open Calculator if needed",true).iter().any(|v|matches!(v,Intent::Open(_))));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn music_words_need_no_model() {
        for (id, said) in ["pause the music", "stop the music", "Skip this song", "next song", "play music", "Previous song."].into_iter().enumerate() {
            let intents = Utterance::default().accept(200 + id as u64, said, true);
            assert!(matches!(intents.as_slice(), [Intent::Quick(_)]), "{said}: {intents:?}");
        }
    }
    #[test]
    fn partial_revisions_are_exactly_once() {
        let mut s = Utterance::default();
        assert!(s.accept(1, "Open cal", false).is_empty());
        assert_eq!(
            s.accept(1, "Open calculator", false),
            vec![Intent::Open("Calculator".into())]
        );
        assert!(s
            .accept(1, "Open Calculator, then open text", false)
            .is_empty());
        assert_eq!(
            s.accept(1, "Open Calculator, then open text edit.", false),
            vec![Intent::Open("TextEdit".into())]
        );
        assert!(s
            .accept(1, "Open Calculator, then open TextEdit.", true)
            .is_empty());
        assert!(s.accept(1, "Open Excel", false).is_empty());
        assert_eq!(
            s.accept(2, "open Excel", true),
            vec![Intent::Open("Microsoft Excel".into())]
        );
        assert!(s.accept(1, "stop", false).is_empty());
    }
    #[test]
    fn bare_wait_needs_final_speech_but_stop_is_immediate() {
        let mut u=super::Utterance::default();
        assert!(u.accept(1,"Wait",false).is_empty());
        assert!(!u.accept(1,"Wait for an email about a printer",true).iter().any(|i|matches!(i,super::Intent::Pause)));
        assert_eq!(u.accept(2,"wait",true),vec![super::Intent::Pause]);
        assert_eq!(u.accept(3,"stop",false),vec![super::Intent::Stop]);
        assert_eq!(u.accept(4,"pause",false),vec![super::Intent::Pause]);
    }
    #[test]
    fn short_pauses_do_not_reverse_intent() {
        let mut lead = TurnLead::default();
        assert!(lead.apply(&mut json!({"kind":"final","text":"No."})));
        let mut v = json!({"kind":"partial","text":"Use the scanner"});
        assert!(!lead.apply(&mut v));
        assert_eq!(v["text"], "actually Use the scanner");
        assert!(lead.apply(&mut json!({"kind":"final","text":"Do not."})));
        assert!(lead.apply(&mut json!({"kind":"partial","text":"open excel"})));
        assert!(lead.apply(&mut json!({"kind":"final","text":"open Excel."})));
        assert!(!lead.apply(&mut json!({"kind":"partial","text":"open excel"})));
    }
    #[test]
    fn control_and_safety() {
        let mut s = Utterance::default();
        assert!(s.accept(1, "send email", false).is_empty());
        assert_eq!(s.accept(1, "send email", true), vec![Intent::Hold]);
        assert!(s.accept(2, "don't stop", false).is_empty());
        assert_eq!(s.accept(2, "Wait, stop!", false), vec![Intent::Stop]);
        assert_eq!(
            s.accept(3, "Actually use the other sheet", true),
            vec![Intent::Correct("Actually use the other sheet".into())]
        );
        assert!(validate_recipe(&[json!({"tool":"PowerShell","args":{}})]).is_err());
        assert!(validate_recipe(&[
            json!({"tool":"Wait","args":{"duration":0},"on_fail_cmd":"no"})
        ])
        .is_err());
        assert!(validate_recipe(&[
            json!({"tool":"App","args":{"mode":"launch","background":true,"name":"Calculator"}})
        ])
        .is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_v096_wake_off_local_switches_provider_and_billing_without_getting_stuck() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let mut session = Session::new(tx);
        // Simulate a stale ChatGPT-only catalog while disconnected (startup == local).
        session.catalog = vec![json!({"id": "gpt-6.3-astra", "default": true, "efforts": ["low", "high"]})];
        assert!(session.codex.is_none());

        // Switching to Claude API while disconnected must NOT fail on the stale ChatGPT catalog
        // AND must emit choose_agent(on=true) to wake off local immediately.
        let Some(action) = picker::control_with_catalog("use claude api", &session.preference, &session.catalog) else {
            panic!("expected picker control for 'use claude api'");
        };
        session.pick(action);
        let mut events = Vec::new();
        while let Ok((_, pkt)) = rx.try_recv() {
            events.push(pkt);
        }
        assert!(
            events.iter().any(|e| e["phase"] == "preference"
                && e["preference"]["provider"] == "claude"
                && e["preference"]["billing"] == "api"),
            "expected preference packet, got: {events:?}"
        );
        assert!(
            events.iter().any(|e| e["phase"] == "choose_agent"
                && e["on"] == true
                && e["preference"]["provider"] == "claude"
                && e["preference"]["billing"] == "api"),
            "expected choose_agent wake packet, got: {events:?}"
        );

        // Saying "get off local" while disconnected also wakes cloud automatically.
        let Some(wake) = picker::control_with_catalog("get off local", &session.preference, &session.catalog) else {
            panic!("expected picker control for 'get off local'");
        };
        session.pick(wake);
        let mut wake_events = Vec::new();
        while let Ok((_, pkt)) = rx.try_recv() {
            wake_events.push(pkt);
        }
        assert!(
            wake_events
                .iter()
                .any(|e| e["phase"] == "choose_agent" && e["on"] == true),
            "expected wake packet for 'get off local', got: {wake_events:?}"
        );
    }
}
