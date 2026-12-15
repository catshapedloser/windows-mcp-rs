//! Real-Time Streaming Partial-Speech Intent Fast-Path (`[W10-01]`).
//!
//! Deterministic, zero-LLM-latency local voice-to-action intent parser & executor (`VoiceIntent`)
//! that parses stable partial or final speech clauses from `VoiceBridge` (`POST /ui/voice` or
//! `overlay.sock`) while the user is still speaking and executes safe, reversible local UI
//! actions in `< 15 ms` when `voice_fast_action` is enabled.
//!
//! Safety & anti-jitter invariants:
//! - Clause-aware negation filter (`"don't scroll down"`, `"do not click submit"`, `"never mind"`).
//! - Per-clause dedup & 600 ms intent cooldown so growing partials never double-fire.
//! - Immediate halt whenever `AbortFlag` is aborted, `TakeoverState != Idle`, or `RunState != Running`.
//! - Full `PrivacyGuard` gating when a sensitive app is frontmost.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::control::{AgentControl, RunState};
use crate::interrupt::{AbortFlag, TakeoverState};

/// Cooldown window (ms) preventing growing partial speech transcripts from double-firing an intent.
pub const VOICE_INTENT_COOLDOWN_MS: u64 = 600;

const NEGATION_WORDS: &[&str] = &[
    "not",
    "no",
    "never",
    "without",
    "don't",
    "dont",
    "didn't",
    "didnt",
    "won't",
    "wont",
    "can't",
    "cant",
    "cannot",
    "shouldn't",
    "shouldnt",
    "wouldn't",
    "wouldnt",
    "couldn't",
    "couldnt",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDir {
    Down,
    Up,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", content = "arg", rename_all = "snake_case")]
pub enum VoiceIntent {
    Scroll(ScrollDir),
    GoBack,
    GoForward,
    PressEnter,
    PressEscape,
    Copy,
    Paste,
    Undo,
    Redo,
    NewTab,
    CloseTab,
    SwitchApp(String),
    ClickTarget(String),
    TeachTarget(String),
}

impl VoiceIntent {
    /// Stable dedup key for cooldown & partial-prefix deduplication.
    pub fn dedup_key(&self) -> String {
        match self {
            VoiceIntent::Scroll(ScrollDir::Down) => "scroll:down".into(),
            VoiceIntent::Scroll(ScrollDir::Up) => "scroll:up".into(),
            VoiceIntent::Scroll(ScrollDir::Left) => "scroll:left".into(),
            VoiceIntent::Scroll(ScrollDir::Right) => "scroll:right".into(),
            VoiceIntent::GoBack => "nav:back".into(),
            VoiceIntent::GoForward => "nav:forward".into(),
            VoiceIntent::PressEnter => "key:enter".into(),
            VoiceIntent::PressEscape => "key:escape".into(),
            VoiceIntent::Copy => "edit:copy".into(),
            VoiceIntent::Paste => "edit:paste".into(),
            VoiceIntent::Undo => "edit:undo".into(),
            VoiceIntent::Redo => "edit:redo".into(),
            VoiceIntent::NewTab => "tab:new".into(),
            VoiceIntent::CloseTab => "tab:close".into(),
            VoiceIntent::SwitchApp(app) => format!("switch:{}", app.to_ascii_lowercase()),
            VoiceIntent::ClickTarget(t) => format!("click:{}", t.to_ascii_lowercase()),
            VoiceIntent::TeachTarget(t) => format!("teach:{}", t.to_ascii_lowercase()),
        }
    }

    /// Human-readable label surfaced in `/ui/diagnostics` and `/ui` Command Center.
    pub fn display_label(&self) -> String {
        match self {
            VoiceIntent::Scroll(ScrollDir::Down) => "scroll down".into(),
            VoiceIntent::Scroll(ScrollDir::Up) => "scroll up".into(),
            VoiceIntent::Scroll(ScrollDir::Left) => "scroll left".into(),
            VoiceIntent::Scroll(ScrollDir::Right) => "scroll right".into(),
            VoiceIntent::GoBack => "go back".into(),
            VoiceIntent::GoForward => "go forward".into(),
            VoiceIntent::PressEnter => "press enter".into(),
            VoiceIntent::PressEscape => "press escape".into(),
            VoiceIntent::Copy => "copy".into(),
            VoiceIntent::Paste => "paste".into(),
            VoiceIntent::Undo => "undo".into(),
            VoiceIntent::Redo => "redo".into(),
            VoiceIntent::NewTab => "new tab".into(),
            VoiceIntent::CloseTab => "close tab".into(),
            VoiceIntent::SwitchApp(app) => format!("switch to {app}"),
            VoiceIntent::ClickTarget(t) => format!("click {t}"),
            VoiceIntent::TeachTarget(t) => format!("teach {t}"),
        }
    }

    /// Maps each intent to its deterministic local OS action descriptor (used for audit & tests).
    pub fn action_descriptor(&self) -> (&'static str, String) {
        match self {
            VoiceIntent::Scroll(ScrollDir::Down) => ("scroll", "vertical:-4".into()),
            VoiceIntent::Scroll(ScrollDir::Up) => ("scroll", "vertical:+4".into()),
            VoiceIntent::Scroll(ScrollDir::Left) => ("scroll", "horizontal:-4".into()),
            VoiceIntent::Scroll(ScrollDir::Right) => ("scroll", "horizontal:+4".into()),
            VoiceIntent::GoBack => ("shortcut", if cfg!(target_os = "macos") { "cmd+[".into() } else { "alt+left".into() }),
            VoiceIntent::GoForward => ("shortcut", if cfg!(target_os = "macos") { "cmd+]".into() } else { "alt+right".into() }),
            VoiceIntent::PressEnter => ("shortcut", "return".into()),
            VoiceIntent::PressEscape => ("shortcut", "escape".into()),
            VoiceIntent::Copy => ("shortcut", if cfg!(target_os = "macos") { "cmd+c".into() } else { "ctrl+c".into() }),
            VoiceIntent::Paste => ("shortcut", if cfg!(target_os = "macos") { "cmd+v".into() } else { "ctrl+v".into() }),
            VoiceIntent::Undo => ("shortcut", if cfg!(target_os = "macos") { "cmd+z".into() } else { "ctrl+z".into() }),
            VoiceIntent::Redo => ("shortcut", if cfg!(target_os = "macos") { "cmd+shift+z".into() } else { "ctrl+y".into() }),
            VoiceIntent::NewTab => ("shortcut", if cfg!(target_os = "macos") { "cmd+t".into() } else { "ctrl+t".into() }),
            VoiceIntent::CloseTab => ("shortcut", if cfg!(target_os = "macos") { "cmd+w".into() } else { "ctrl+w".into() }),
            VoiceIntent::SwitchApp(app) => ("switch_app", app.clone()),
            VoiceIntent::ClickTarget(t) => ("click_target", t.clone()),
            VoiceIntent::TeachTarget(t) => ("teach_target", t.clone()),
        }
    }

    /// Parameterized intents (`switch to <app>`, `click <target>`, `teach <target>`) can keep
    /// growing across streaming partials (`"click sub"` -> `"click submit"`), so partial firing
    /// waits for a clause delimiter or final utterance unless explicitly complete.
    pub fn is_parameterized(&self) -> bool {
        matches!(
            self,
            VoiceIntent::SwitchApp(_) | VoiceIntent::ClickTarget(_) | VoiceIntent::TeachTarget(_)
        )
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VoiceIntentResult {
    pub intent: String,
    pub executed: bool,
    pub dry_run: bool,
    pub detail: String,
    pub latency_us: u64,
}

fn is_negation_word(tok: &str) -> bool {
    NEGATION_WORDS.iter().any(|&w| w == tok)
}

fn has_preceding_negation(tokens: &[String], idx: usize) -> bool {
    let start = idx.saturating_sub(3);
    tokens[start..idx].iter().any(|t| is_negation_word(t))
}

fn tokenize_clause(clause: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for raw in clause.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}' || c == '#' || c == ':')) {
        let cleaned = raw
            .replace('\u{2019}', "'")
            .trim_matches('\'')
            .to_ascii_lowercase();
        if !cleaned.is_empty() {
            tokens.push(cleaned);
        }
    }
    tokens
}

fn extract_target_after(clause: &str, trigger: &str) -> Option<String> {
    let low = clause.to_ascii_lowercase();
    let pos = low.find(trigger)?;
    let rest = clause[pos + trigger.len()..].trim();
    let cleaned = rest
        .trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';' | '"' | '\''))
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    // Strip leading polite fillers like "the " / "on " for click/teach targets
    let trimmed = cleaned
        .strip_prefix("the ")
        .or_else(|| cleaned.strip_prefix("The "))
        .or_else(|| cleaned.strip_prefix("on "))
        .or_else(|| cleaned.strip_prefix("On "))
        .unwrap_or(cleaned)
        .trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Deterministic, clause-aware local voice intent parser with strict negation filtering.
/// Rejects `"don't scroll down"`, `"do not click submit"`, `"never mind"`, etc.
pub fn parse_voice_intent(text: &str) -> Option<VoiceIntent> {
    let low_all = text.to_ascii_lowercase();
    if low_all.contains("never mind") || low_all.contains("nevermind") {
        return None;
    }

    for clause in text.split(|c: char| matches!(c, ',' | '.' | ';' | '!' | '?' | '\n')) {
        let tokens = tokenize_clause(clause);
        if tokens.is_empty() {
            continue;
        }
        if tokens.windows(2).any(|w| w[0] == "never" && w[1] == "mind") {
            continue;
        }

        // 1. Two-word fixed phrases (highest precision)
        for i in 0..tokens.len() {
            if i + 1 < tokens.len() {
                let a = tokens[i].as_str();
                let b = tokens[i + 1].as_str();
                let pair_match = match (a, b) {
                    ("scroll", "down") => Some(VoiceIntent::Scroll(ScrollDir::Down)),
                    ("scroll", "up") => Some(VoiceIntent::Scroll(ScrollDir::Up)),
                    ("scroll", "left") => Some(VoiceIntent::Scroll(ScrollDir::Left)),
                    ("scroll", "right") => Some(VoiceIntent::Scroll(ScrollDir::Right)),
                    ("go", "back") => Some(VoiceIntent::GoBack),
                    ("go", "forward") => Some(VoiceIntent::GoForward),
                    ("press", "enter") | ("hit", "enter") => Some(VoiceIntent::PressEnter),
                    ("press", "escape") | ("hit", "escape") | ("press", "esc") => Some(VoiceIntent::PressEscape),
                    ("new", "tab") => Some(VoiceIntent::NewTab),
                    ("close", "tab") => Some(VoiceIntent::CloseTab),
                    _ => None,
                };
                if let Some(intent) = pair_match {
                    if !has_preceding_negation(&tokens, i) {
                        return Some(intent);
                    }
                    continue;
                }
            }
            // "close this tab" / "close the tab"
            if i + 2 < tokens.len()
                && tokens[i] == "close"
                && matches!(tokens[i + 1].as_str(), "this" | "the" | "current")
                && tokens[i + 2] == "tab"
            {
                if !has_preceding_negation(&tokens, i) {
                    return Some(VoiceIntent::CloseTab);
                }
                continue;
            }
        }

        // 2. Parameterized intents: `switch to <app>`, `teach <target>`, `click <target>`
        for i in 0..tokens.len() {
            if i + 2 < tokens.len() && tokens[i] == "switch" && tokens[i + 1] == "to" {
                if !has_preceding_negation(&tokens, i) {
                    if let Some(app) = extract_target_after(clause, "switch to") {
                        return Some(VoiceIntent::SwitchApp(app));
                    }
                }
            } else if tokens[i] == "teach" && i + 1 < tokens.len() {
                if !has_preceding_negation(&tokens, i) {
                    if let Some(target) = extract_target_after(clause, "teach") {
                        return Some(VoiceIntent::TeachTarget(target));
                    }
                }
            } else if tokens[i] == "click" && i + 1 < tokens.len() {
                if !has_preceding_negation(&tokens, i) {
                    if let Some(target) = extract_target_after(clause, "click") {
                        return Some(VoiceIntent::ClickTarget(target));
                    }
                }
            }
        }

        // 3. Single-word edit actions (`copy`, `paste`, `undo`, `redo`) — guarded to short clauses
        //    (<= 4 tokens) so casual sentences like "make a copy of the report" never misfire.
        if tokens.len() <= 4 {
            for (i, tok) in tokens.iter().enumerate() {
                let single = match tok.as_str() {
                    "copy" => Some(VoiceIntent::Copy),
                    "paste" => Some(VoiceIntent::Paste),
                    "undo" => Some(VoiceIntent::Undo),
                    "redo" => Some(VoiceIntent::Redo),
                    _ => None,
                };
                if let Some(intent) = single {
                    if !has_preceding_negation(&tokens, i) {
                        return Some(intent);
                    }
                }
            }
        }
    }

    None
}

struct DedupRecord {
    intent_key: String,
    clause_norm: String,
    fired_at: Instant,
}

/// Global local voice-to-action fast-path state & anti-jitter dedup engine.
pub struct VoiceIntentEngine {
    enabled: AtomicBool,
    intents_executed: AtomicU64,
    last_intent: Mutex<Option<String>>,
    last_fired: Mutex<Option<DedupRecord>>,
}

impl VoiceIntentEngine {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            intents_executed: AtomicU64::new(0),
            last_intent: Mutex::new(None),
            last_fired: Mutex::new(None),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) -> bool {
        self.enabled.store(enabled, Ordering::Release);
        enabled
    }

    pub fn toggle(&self) -> bool {
        let prev = self.enabled.fetch_xor(true, Ordering::AcqRel);
        !prev
    }

    pub fn executed_count(&self) -> u64 {
        self.intents_executed.load(Ordering::Relaxed)
    }

    pub fn last_intent(&self) -> Option<String> {
        self.last_intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn reset_dedup(&self) {
        let mut g = self.last_fired.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }

    pub fn wipe_memory(&self) {
        self.reset_dedup();
        let mut li = self.last_intent.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut s) = *li {
            let mut bytes = std::mem::take(s).into_bytes();
            crate::vision_ring::zeroize_slice(&mut bytes);
        }
        *li = None;
    }

    /// Checks strict safety gates: AbortFlag, TakeoverState == Idle, RunState == Running,
    /// and PrivacyGuard frontmost sensitive app exclusion.
    pub fn check_safety_gates(
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> Result<(), &'static str> {
        if abort_flag.is_aborted() {
            return Err("blocked_aborted");
        }
        if abort_flag.takeover_state() != TakeoverState::Idle {
            return Err("blocked_takeover");
        }
        if control.state() != RunState::Running {
            return Err("blocked_not_running");
        }
        if crate::privacy::global().check_frontmost_sensitive().is_some() {
            return Err("blocked_privacy");
        }
        Ok(())
    }

    /// Evaluates dedup & 600ms cooldown for a parsed intent against `raw_text`.
    /// Returns `true` if the intent is cleared to fire right now, `false` if suppressed.
    pub fn check_and_latch_dedup(&self, intent: &VoiceIntent, raw_text: &str) -> bool {
        let key = intent.dedup_key();
        let norm = raw_text.trim().to_ascii_lowercase();
        let now = Instant::now();
        let mut g = self.last_fired.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref prev) = *g {
            let within_cooldown =
                now.saturating_duration_since(prev.fired_at) < Duration::from_millis(VOICE_INTENT_COOLDOWN_MS);
            if prev.intent_key == key && within_cooldown {
                return false;
            }
            // Growing partial prefix of the same clause never double-fires even right after cooldown
            if prev.intent_key == key && norm.starts_with(&prev.clause_norm) && norm.len() >= prev.clause_norm.len() {
                return false;
            }
        }
        *g = Some(DedupRecord {
            intent_key: key,
            clause_norm: norm,
            fired_at: now,
        });
        true
    }

    pub fn record_execution(&self, intent: &VoiceIntent) {
        self.intents_executed.fetch_add(1, Ordering::Relaxed);
        let mut li = self.last_intent.lock().unwrap_or_else(|e| e.into_inner());
        *li = Some(intent.display_label());
    }

    /// Attempts to parse, gate, deduplicate, and (optionally) dry-run a voice utterance.
    /// Returns `Some(Ok(VoiceIntent))` when ready to execute, `Some(Err(reason))` when
    /// matched but blocked by safety/cooldown, or `None` when no fast-path intent matched
    /// (or `voice_fast_action` is disabled).
    pub fn evaluate_utterance(
        &self,
        is_partial: bool,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> Option<Result<VoiceIntent, &'static str>> {
        if !self.is_enabled() {
            return None;
        }
        let intent = parse_voice_intent(text)?;
        // For parameterized intents during streaming partials, wait for a clause delimiter
        // (or Final) so we don't fire on truncated targets like "click sub".
        if is_partial && intent.is_parameterized() {
            let has_delim = text
                .trim_end()
                .ends_with(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';'));
            if !has_delim {
                return Some(Err("awaiting_stable_target"));
            }
        }
        if let Err(reason) = Self::check_safety_gates(control, abort_flag) {
            return Some(Err(reason));
        }
        if !self.check_and_latch_dedup(&intent, text) {
            return Some(Err("cooldown_dedup"));
        }
        Some(Ok(intent))
    }
}

pub fn global_engine() -> &'static VoiceIntentEngine {
    static ENGINE: OnceLock<VoiceIntentEngine> = OnceLock::new();
    ENGINE.get_or_init(VoiceIntentEngine::new)
}

/// Executes a validated `VoiceIntent` locally in `< 15 ms` (or simulates it when `dry_run = true`).
pub fn execute_intent(
    intent: &VoiceIntent,
    dry_run: bool,
    st: Option<&crate::AppState>,
) -> VoiceIntentResult {
    let t0 = Instant::now();
    let label = intent.display_label();
    let (act, arg) = intent.action_descriptor();

    if dry_run {
        global_engine().record_execution(intent);
        return VoiceIntentResult {
            intent: label,
            executed: true,
            dry_run: true,
            detail: format!("dry_run:{act}:{arg}"),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    }

    let exec_res: Result<String, String> = match intent {
        VoiceIntent::TeachTarget(target) => {
            if let Some(app_st) = st {
                let step = crate::ui::resolve_single_teach_target(app_st, target, 1, 1);
                match step {
                    Ok(s) => {
                        let status = crate::overlay_draw::global_teach().start_steps(vec![s.clone()]);
                        app_st.overlay.notify_teach(status.current_step.clone());
                        Ok(format!("teaching '{}' at ({},{})", s.label, s.x, s.y))
                    }
                    Err(e) => Err(e),
                }
            } else {
                Err("app state unavailable for teach target".into())
            }
        }
        #[cfg(target_os = "macos")]
        VoiceIntent::Scroll(dir) => {
            match dir {
                ScrollDir::Down => crate::mac::input::scroll(false, -4),
                ScrollDir::Up => crate::mac::input::scroll(false, 4),
                ScrollDir::Left => crate::mac::input::scroll(true, -4),
                ScrollDir::Right => crate::mac::input::scroll(true, 4),
            }
            Ok(format!("scrolled {arg}"))
        }
        #[cfg(target_os = "macos")]
        VoiceIntent::GoBack
        | VoiceIntent::GoForward
        | VoiceIntent::PressEnter
        | VoiceIntent::PressEscape
        | VoiceIntent::Copy
        | VoiceIntent::Paste
        | VoiceIntent::Undo
        | VoiceIntent::Redo
        | VoiceIntent::NewTab
        | VoiceIntent::CloseTab => crate::mac::input::shortcut(&arg).map(|_| format!("shortcut {arg}")),
        #[cfg(target_os = "macos")]
        VoiceIntent::SwitchApp(app_name) => {
            if let Some(w) = crate::mac::sys::find_window_light(app_name) {
                let app_el = crate::mac::ax::El::app(w.pid);
                let _ = app_el.set_bool("AXFrontmost", true);
                Ok(format!("switched to {}", w.name()))
            } else {
                Err(format!("app '{app_name}' not found"))
            }
        }
        #[cfg(target_os = "macos")]
        VoiceIntent::ClickTarget(target) => {
            if let Some(app_st) = st {
                execute_mac_click_target(app_st, target)
            } else {
                Err("app state unavailable for click target".into())
            }
        }
        #[cfg(not(target_os = "macos"))]
        _ => Ok(format!("dispatched {act}:{arg}")),
    };

    let (executed, detail) = match exec_res {
        Ok(msg) => {
            global_engine().record_execution(intent);
            if let Some(app_st) = st {
                app_st.control.record(
                    "VoiceFastAction",
                    label.clone(),
                    "ok",
                    t0.elapsed().as_millis() as u64,
                    msg.clone(),
                    false,
                );
            }
            (true, msg)
        }
        Err(err) => (false, err),
    };

    VoiceIntentResult {
        intent: label,
        executed,
        dry_run: false,
        detail,
        latency_us: t0.elapsed().as_micros() as u64,
    }
}

#[cfg(target_os = "macos")]
fn execute_mac_click_target(st: &crate::AppState, target: &str) -> Result<String, String> {
    let labels = st.worker.labels_snapshot();
    let trimmed = target.trim();

    // 1. Direct `#id` lookup in cached AX labels (try non-focus-stealing AXPress first)
    if let Some(num_str) = trimmed.strip_prefix('#') {
        if let Ok(id) = num_str.parse::<usize>() {
            if let Some(lbl) = labels.get(id) {
                if let Some(ref el) = lbl.el {
                    if el.perform("AXPress").is_ok() {
                        return Ok(format!("AXPress #{} '{}'", id, lbl.name));
                    }
                }
                crate::mac::input::click(lbl.pt.0, lbl.pt.1, "left", 1);
                return Ok(format!("clicked #{} '{}' at ({},{})", id, lbl.name, lbl.pt.0, lbl.pt.1));
            }
        }
    }

    // 2. Case-insensitive label match in cached AX elements
    let q_low = trimmed.to_ascii_lowercase();
    if let Some((idx, lbl)) = labels
        .iter()
        .enumerate()
        .find(|(_, l)| l.name.trim().eq_ignore_ascii_case(trimmed))
        .or_else(|| {
            labels
                .iter()
                .enumerate()
                .find(|(_, l)| !l.name.is_empty() && l.name.to_ascii_lowercase().contains(&q_low))
        })
    {
        if let Some(ref el) = lbl.el {
            if el.perform("AXPress").is_ok() {
                return Ok(format!("AXPress #{} '{}'", idx, lbl.name));
            }
        }
        crate::mac::input::click(lbl.pt.0, lbl.pt.1, "left", 1);
        return Ok(format!("clicked #{} '{}' at ({},{})", idx, lbl.name, lbl.pt.0, lbl.pt.1));
    }

    // 3. Cached Vision OCR box match (zero screen-capture latency)
    let ocr_q = trimmed.strip_prefix("ocr:").or_else(|| trimmed.strip_prefix("OCR:")).unwrap_or(trimmed);
    if let Some(([x, y, w, h], matched)) = crate::mac::look::find_cached_ocr_box(ocr_q) {
        let cx = x + w / 2;
        let cy = y + h / 2;
        crate::mac::input::click(cx, cy, "left", 1);
        return Ok(format!("clicked OCR '{matched}' at ({cx},{cy})"));
    }

    Err(format!("target '{trimmed}' not found in cached AX labels or Vision OCR"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_voice_intent_parsing_all_safe_intents() {
        assert_eq!(parse_voice_intent("scroll down"), Some(VoiceIntent::Scroll(ScrollDir::Down)));
        assert_eq!(parse_voice_intent("please scroll up"), Some(VoiceIntent::Scroll(ScrollDir::Up)));
        assert_eq!(parse_voice_intent("scroll left"), Some(VoiceIntent::Scroll(ScrollDir::Left)));
        assert_eq!(parse_voice_intent("scroll right"), Some(VoiceIntent::Scroll(ScrollDir::Right)));
        assert_eq!(parse_voice_intent("go back"), Some(VoiceIntent::GoBack));
        assert_eq!(parse_voice_intent("go forward"), Some(VoiceIntent::GoForward));
        assert_eq!(parse_voice_intent("press enter"), Some(VoiceIntent::PressEnter));
        assert_eq!(parse_voice_intent("press escape"), Some(VoiceIntent::PressEscape));
        assert_eq!(parse_voice_intent("copy"), Some(VoiceIntent::Copy));
        assert_eq!(parse_voice_intent("paste"), Some(VoiceIntent::Paste));
        assert_eq!(parse_voice_intent("undo"), Some(VoiceIntent::Undo));
        assert_eq!(parse_voice_intent("redo"), Some(VoiceIntent::Redo));
        assert_eq!(parse_voice_intent("new tab"), Some(VoiceIntent::NewTab));
        assert_eq!(parse_voice_intent("close tab"), Some(VoiceIntent::CloseTab));
        assert_eq!(parse_voice_intent("close this tab"), Some(VoiceIntent::CloseTab));
        assert_eq!(
            parse_voice_intent("switch to Safari"),
            Some(VoiceIntent::SwitchApp("Safari".into()))
        );
        assert_eq!(
            parse_voice_intent("click Submit"),
            Some(VoiceIntent::ClickTarget("Submit".into()))
        );
        assert_eq!(
            parse_voice_intent("teach #12"),
            Some(VoiceIntent::TeachTarget("#12".into()))
        );
    }

    #[test]
    fn test_voice_intent_negation_rejection() {
        assert_eq!(parse_voice_intent("don't scroll down"), None);
        assert_eq!(parse_voice_intent("do not scroll up"), None);
        assert_eq!(parse_voice_intent("do not click submit"), None);
        assert_eq!(parse_voice_intent("don't click the save button"), None);
        assert_eq!(parse_voice_intent("never mind, scroll down"), None);
        assert_eq!(parse_voice_intent("nevermind close tab"), None);
        assert_eq!(parse_voice_intent("don't close tab"), None);
        assert_eq!(parse_voice_intent("do not paste"), None);
        assert_eq!(parse_voice_intent("never switch to Mail"), None);
        // Clause boundary resets negation for a trailing affirmative command
        assert_eq!(
            parse_voice_intent("don't click that, scroll down"),
            Some(VoiceIntent::Scroll(ScrollDir::Down))
        );
    }

    #[test]
    fn test_voice_intent_partial_dedup_cooldown_and_safety_gates() {
        let engine = VoiceIntentEngine::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // Disabled by default
        assert!(!engine.is_enabled());
        assert!(engine.evaluate_utterance(true, "scroll down", &ctrl, &flag).is_none());

        // Enable fast-path
        assert!(engine.set_enabled(true));

        // First partial fires
        let r1 = engine.evaluate_utterance(true, "scroll down", &ctrl, &flag);
        assert_eq!(r1, Some(Ok(VoiceIntent::Scroll(ScrollDir::Down))));

        // Growing partial & final within 600ms cooldown must NOT double-fire
        let r2 = engine.evaluate_utterance(true, "scroll down please", &ctrl, &flag);
        assert_eq!(r2, Some(Err("cooldown_dedup")));
        let r3 = engine.evaluate_utterance(false, "scroll down please", &ctrl, &flag);
        assert_eq!(r3, Some(Err("cooldown_dedup")));

        // Parameterized partial without delimiter waits for stable target
        let r4 = engine.evaluate_utterance(true, "click sub", &ctrl, &flag);
        assert_eq!(r4, Some(Err("awaiting_stable_target")));
        // Final fires cleanly
        let r5 = engine.evaluate_utterance(false, "click submit", &ctrl, &flag);
        assert_eq!(r5, Some(Ok(VoiceIntent::ClickTarget("submit".into()))));

        // Immediate halt on AbortFlag
        flag.trigger_abort(crate::interrupt::AbortReason::Manual);
        let r6 = engine.evaluate_utterance(false, "new tab", &ctrl, &flag);
        assert_eq!(r6, Some(Err("blocked_aborted")));
        flag.resume();

        // Immediate halt when TakeoverState != Idle (e.g. Automating or UserTakeover)
        {
            let _guard = flag.enter_automation();
            let r7 = engine.evaluate_utterance(false, "new tab", &ctrl, &flag);
            assert_eq!(r7, Some(Err("blocked_takeover")));
        }

        // Immediate halt when AgentControl is Paused
        ctrl.set_state(RunState::Paused);
        let r8 = engine.evaluate_utterance(false, "new tab", &ctrl, &flag);
        assert_eq!(r8, Some(Err("blocked_not_running")));
        ctrl.set_state(RunState::Running);

        // Action descriptor mapping check
        assert_eq!(VoiceIntent::Scroll(ScrollDir::Down).action_descriptor(), ("scroll", "vertical:-4".into()));
        assert_eq!(VoiceIntent::PressEnter.action_descriptor(), ("shortcut", "return".into()));
        assert_eq!(VoiceIntent::TeachTarget("#3".into()).action_descriptor(), ("teach_target", "#3".into()));
    }
}
