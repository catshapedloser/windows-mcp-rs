//! Real-Time Streaming Partial-Speech Intent Fast-Path (`[W10-01]` / `[W12-01]` / `[W12-02]` / `[W12-03]`).
//!
//! Deterministic, zero-LLM-latency local voice-to-action intent parser & executor (`VoiceIntent`)
//! that parses stable partial or final speech clauses from `VoiceBridge` (`POST /ui/voice` or
//! `overlay.sock`) while the user is still speaking and executes safe, reversible local UI
//! actions in `< 15 ms` when `voice_fast_action` is enabled.
//!
//! Safety & anti-jitter invariants:
//! - Command-framed clause validation + 5-token negation lookback (`"don't accidentally hit close tab"`).
//! - Word-boundary token matching (`"doubleclick the icon"` never matches `"click"`).
//! - Multi-clause splitting (`"scroll down, click submit"` executes both clauses).
//! - Per-clause dedup with `VOICE_INTENT_COOLDOWN_MS = 600` and `MAX_PREFIX_DEDUP_MS = 2500`
//!   + `utterance_gen` reset on `Final` so repeated identical commands execute reliably.
//! - Immediate halt whenever `AbortFlag` is aborted, `TakeoverState != Idle`, or `RunState != Running`.
//! - Full `PrivacyGuard` gating when a sensitive app is frontmost, and `SafetyGate` gating for
//!   destructive intents when enabled.
//! - 10-entry RAM-only zeroized `VoiceUndoEntry` stack wired to `"undo that"` and `/ui`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::control::{AgentControl, RunState};
use crate::interrupt::{AbortFlag, TakeoverState};

/// Cooldown window (ms) preventing growing partial speech transcripts from double-firing an intent.
pub const VOICE_INTENT_COOLDOWN_MS: u64 = 600;
/// Maximum prefix-dedup window (ms) within the same utterance so repeat commands never lock out.
pub const MAX_PREFIX_DEDUP_MS: u64 = 2500;
/// Maximum entries kept in the RAM-only zeroized voice undo stack.
pub const MAX_VOICE_UNDO_ENTRIES: usize = 10;
/// Maximum age (ms) for a voice undo entry before refusing as stale.
pub const MAX_UNDO_AGE_MS: u64 = 120_000;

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

const POLITE_LEAD_WORDS: &[&str] = &[
    "please", "pls", "now", "just", "okay", "ok", "hey", "can", "could", "you", "go", "and", "then",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDir {
    Down,
    Up,
    Left,
    Right,
}

impl ScrollDir {
    pub fn opposite(self) -> Self {
        match self {
            ScrollDir::Down => ScrollDir::Up,
            ScrollDir::Up => ScrollDir::Down,
            ScrollDir::Left => ScrollDir::Right,
            ScrollDir::Right => ScrollDir::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceSpeedMode {
    Deliberate,
    Normal,
    Warp,
}

impl VoiceSpeedMode {
    pub fn cursor_mode_str(self) -> &'static str {
        match self {
            VoiceSpeedMode::Deliberate => "slow",
            VoiceSpeedMode::Normal => "glide",
            VoiceSpeedMode::Warp => "warp",
        }
    }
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
    /// `[W12-02]` Zero-LLM `< 15 ms` Teach-to-Act handoff (`"do it for me"` / `"click it"`).
    /// Only matched when `global_teach().current_step().is_some()`.
    DoTeachStep,
    /// `[W12-03]` Reversible voice undo (`"undo that"` / `"undo last action"`).
    UndoLastVoice,
    /// `[W18-03]` Multi-step cross-app reversible voice undo (bounded 1..=5).
    UndoLastVoiceCount(usize),
    /// `[W14-03]` Zero-LLM voice pacing control (`"slow down"`, `"normal speed"`, `"warp speed"`).
    SetSpeed(VoiceSpeedMode),
    /// `[W14-03]` Zero-LLM Teach Mode toggle (`"teach mode"`, `"exit teach mode"`).
    ToggleTeachMode(bool),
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
            VoiceIntent::DoTeachStep => "teach:do_step".into(),
            VoiceIntent::UndoLastVoice => "voice:undo_last".into(),
            VoiceIntent::UndoLastVoiceCount(n) => format!("voice:undo_last:{n}"),
            VoiceIntent::SetSpeed(m) => format!("speed:{}", m.cursor_mode_str()),
            VoiceIntent::ToggleTeachMode(on) => format!("teach:mode:{on}"),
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
            VoiceIntent::DoTeachStep => "do teach step".into(),
            VoiceIntent::UndoLastVoice => "undo last voice action".into(),
            VoiceIntent::UndoLastVoiceCount(n) => format!("undo last {n} voice actions"),
            VoiceIntent::SetSpeed(VoiceSpeedMode::Deliberate) => "set speed deliberate".into(),
            VoiceIntent::SetSpeed(VoiceSpeedMode::Normal) => "set speed balanced".into(),
            VoiceIntent::SetSpeed(VoiceSpeedMode::Warp) => "set speed warp".into(),
            VoiceIntent::ToggleTeachMode(true) => "enter teach mode".into(),
            VoiceIntent::ToggleTeachMode(false) => "exit teach mode".into(),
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
            VoiceIntent::DoTeachStep => ("do_teach_step", "active".into()),
            VoiceIntent::UndoLastVoice => ("undo_last_voice", "pop".into()),
            VoiceIntent::UndoLastVoiceCount(n) => ("undo_last_voice_multi", n.to_string()),
            VoiceIntent::SetSpeed(m) => ("set_speed", m.cursor_mode_str().into()),
            VoiceIntent::ToggleTeachMode(on) => ("toggle_teach_mode", on.to_string()),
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

    /// `[W16-03]` Returns `true` only for safe, non-destructive intents eligible for speculative
    /// mid-utterance dispatch on `VoiceEventKind::Partial`. Destructive / irreversible intents
    /// (`CloseTab`, `PressEnter`, `ClickTarget`, `DoTeachStep`, `Paste`, `Undo`, `Redo`, `UndoLastVoice`)
    /// are strictly deferred until `VoiceEventKind::Final`.
    pub fn is_safe_speculative(&self) -> bool {
        matches!(
            self,
            VoiceIntent::Scroll(_)
                | VoiceIntent::GoBack
                | VoiceIntent::GoForward
                | VoiceIntent::PressEscape
                | VoiceIntent::Copy
                | VoiceIntent::SwitchApp(_)
                | VoiceIntent::SetSpeed(_)
                | VoiceIntent::ToggleTeachMode(_)
                | VoiceIntent::TeachTarget(_)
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

/// `[W12-03]` Reversible rollback descriptor stored in RAM (max 10 entries, zeroized on wipe).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VoiceUndoAction {
    RestoreAppPid { pid: i32 },
    ReopenTab,
    ScrollInverse { dir: ScrollDir },
    ShortcutUndo,
    ShortcutCloseTab,
    NoteOnly { note: String },
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VoiceUndoEntry {
    #[serde(default)]
    pub seq: u64,
    pub intent_label: String,
    pub rollback: VoiceUndoAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pid: Option<i32>,
    #[serde(default)]
    pub created_at_ms: u64,
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn current_front_pid() -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        crate::mac::sys::front_pid()
    }
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid > 0 { Some(pid as i32) } else { None }
        }
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::front_pid()
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        None
    }
}

impl VoiceUndoEntry {
    fn zeroize(&mut self) {
        let mut bytes = std::mem::take(&mut self.intent_label).into_bytes();
        crate::vision_ring::zeroize_slice(&mut bytes);
        if let VoiceUndoAction::NoteOnly { ref mut note } = self.rollback {
            let mut nb = std::mem::take(note).into_bytes();
            crate::vision_ring::zeroize_slice(&mut nb);
        }
    }
}

fn is_negation_word(tok: &str) -> bool {
    NEGATION_WORDS.iter().any(|&w| w == tok)
}

fn is_polite_lead(tok: &str) -> bool {
    POLITE_LEAD_WORDS.iter().any(|&w| w == tok)
}

/// Expanded 5-token negation lookback so phrases like `"don't accidentally hit close tab"`
/// are rejected cleanly.
fn has_preceding_negation(tokens: &[String], idx: usize) -> bool {
    let start = idx.saturating_sub(5);
    tokens[start..idx].iter().any(|t| is_negation_word(t))
}

/// Ensures the matched command starts at an imperative lead position (ignoring polite prefixes
/// like `"please"`, `"can you"`, `"now"`) or lives in a compact command-framed clause (`<= 6` tokens)
/// without conversational hedging like `"we should probably ..."`.
fn is_command_framed(tokens: &[String], cmd_idx: usize) -> bool {
    // Reject obvious conversational narration prefixes even in short clauses
    if cmd_idx > 0 {
        let non_polite_before = tokens[..cmd_idx]
            .iter()
            .filter(|t| !is_polite_lead(t))
            .count();
        if non_polite_before > 0 {
            // Allow at most 1 extra word only if total clause is very short (<= 4 tokens) and
            // does not start with narrative subjects/modals.
            let narrative_lead = matches!(
                tokens.first().map(|s| s.as_str()),
                Some("we" | "i" | "they" | "he" | "she" | "someone" | "maybe" | "probably" | "if" | "when" | "should" | "would")
            );
            if narrative_lead || tokens.len() > 5 || non_polite_before > 1 {
                return false;
            }
        }
    }
    tokens.len() <= 6 || cmd_idx <= 2
}

struct TokenSpan<'a> {
    norm: String,
    raw: &'a str,
    start: usize,
    end: usize,
}

fn tokenize_clause_spans(clause: &str) -> Vec<TokenSpan<'_>> {
    let mut out = Vec::new();
    let mut tok_start: Option<usize> = None;
    for (idx, ch) in clause.char_indices() {
        let is_tok = ch.is_alphanumeric() || ch == '\'' || ch == '\u{2019}' || ch == '#' || ch == ':';
        if is_tok {
            if tok_start.is_none() {
                tok_start = Some(idx);
            }
        } else if let Some(s) = tok_start.take() {
            let raw = &clause[s..idx];
            let norm = raw
                .replace('\u{2019}', "'")
                .trim_matches('\'')
                .to_ascii_lowercase();
            if !norm.is_empty() {
                out.push(TokenSpan { norm, raw, start: s, end: idx });
            }
        }
    }
    if let Some(s) = tok_start {
        let raw = &clause[s..];
        let norm = raw
            .replace('\u{2019}', "'")
            .trim_matches('\'')
            .to_ascii_lowercase();
        if !norm.is_empty() {
            out.push(TokenSpan { norm, raw, start: s, end: clause.len() });
        }
    }
    out
}

/// Word-boundary target extraction after token index `after_tok_end_byte`, iteratively stripping
/// leading fillers (`"on "`, `"the "`, `"a "`, `"an "`, `"button "`) and trailing `" button"`.
fn extract_target_after_span(clause: &str, after_byte: usize) -> Option<String> {
    if after_byte >= clause.len() {
        return None;
    }
    let rest = clause[after_byte..].trim();
    let mut cleaned = rest
        .trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';' | '"' | '\''))
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return None;
    }

    // Iteratively strip leading filler words (case-insensitive)
    loop {
        let low = cleaned.to_ascii_lowercase();
        let stripped = if low.starts_with("on ") {
            Some(cleaned[3..].trim())
        } else if low.starts_with("the ") {
            Some(cleaned[4..].trim())
        } else if low.starts_with("button ") {
            Some(cleaned[7..].trim())
        } else if low.starts_with("a ") {
            Some(cleaned[2..].trim())
        } else if low.starts_with("an ") {
            Some(cleaned[3..].trim())
        } else {
            None
        };
        if let Some(next) = stripped {
            if next.is_empty() {
                break;
            }
            cleaned = next.to_string();
        } else {
            break;
        }
    }

    // Strip trailing " button" when another target word precedes it (e.g., "submit button" -> "submit")
    let low = cleaned.to_ascii_lowercase();
    if low.ends_with(" button") && cleaned.len() > 7 {
        let prefix = cleaned[..cleaned.len() - 7].trim();
        if !prefix.is_empty() {
            cleaned = prefix.to_string();
        }
    }

    if cleaned.is_empty()
        || matches!(
            cleaned.to_ascii_lowercase().as_str(),
            "it" | "that" | "this" | "them" | "here" | "there"
        )
    {
        None
    } else {
        Some(cleaned)
    }
}

/// Splits an utterance into command clauses on punctuation (`,`, `.`, `;`, `!`, `?`, `\n`) and
/// conjunction delimiters (`" and then "`, `" then "`) using UTF-8-safe `char_indices()`.
pub fn split_utterance_clauses(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for raw_seg in text.split(|c: char| matches!(c, ',' | '.' | ';' | '!' | '?' | '\n')) {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        let mut cursor = 0usize;
        let mut skip_until = 0usize;
        for (i, _ch) in seg.char_indices() {
            if i < skip_until {
                continue;
            }
            if seg
                .get(i..i + 10)
                .map(|s| s.eq_ignore_ascii_case(" and then "))
                .unwrap_or(false)
            {
                let part = seg[cursor..i].trim();
                if !part.is_empty() {
                    out.push(part);
                }
                cursor = i + 10;
                skip_until = cursor;
                continue;
            }
            if seg
                .get(i..i + 6)
                .map(|s| s.eq_ignore_ascii_case(" then "))
                .unwrap_or(false)
            {
                let part = seg[cursor..i].trim();
                if !part.is_empty() {
                    out.push(part);
                }
                cursor = i + 6;
                skip_until = cursor;
                continue;
            }
        }
        let tail = seg[cursor..].trim();
        if !tail.is_empty() {
            out.push(tail);
        }
    }
    out
}

/// Parses a single clause into an optional `VoiceIntent`.
/// `teach_active` controls whether `VoiceIntent::DoTeachStep` (`"do it for me"`, `"click it"`,
/// `"go ahead"`, `"take over step"`) is eligible to match.
pub fn parse_clause_with_teach(clause: &str, teach_active: bool) -> Option<VoiceIntent> {
    let spans = tokenize_clause_spans(clause);
    if spans.is_empty() {
        return None;
    }
    let tokens: Vec<String> = spans.iter().map(|s| s.norm.clone()).collect();
    if tokens.windows(2).any(|w| w[0] == "never" && w[1] == "mind")
        || tokens.iter().any(|t| t == "nevermind")
    {
        return None;
    }

    // 0. Reversible voice undo ("undo that", "undo last", "undo last 2/3 actions", "revert that")
    fn parse_small_undo_count(tok: &str) -> Option<usize> {
        match tok {
            "1" | "one" => Some(1),
            "2" | "two" => Some(2),
            "3" | "three" => Some(3),
            "4" | "four" => Some(4),
            "5" | "five" => Some(5),
            _ => tok.parse::<usize>().ok().filter(|&n| (1..=5).contains(&n)),
        }
    }
    for i in 0..tokens.len() {
        if i + 1 < tokens.len() && !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
            let a = tokens[i].as_str();
            let b = tokens[i + 1].as_str();
            if matches!((a, b), ("undo", "last") | ("revert", "last")) {
                if let Some(n) = tokens.get(i + 2).and_then(|t| parse_small_undo_count(t.as_str())) {
                    return Some(if n <= 1 {
                        VoiceIntent::UndoLastVoice
                    } else {
                        VoiceIntent::UndoLastVoiceCount(n.clamp(1, 5))
                    });
                }
                return Some(VoiceIntent::UndoLastVoice);
            }
            if matches!(a, "undo" | "revert") {
                if let Some(n) = parse_small_undo_count(b) {
                    return Some(if n <= 1 {
                        VoiceIntent::UndoLastVoice
                    } else {
                        VoiceIntent::UndoLastVoiceCount(n.clamp(1, 5))
                    });
                }
            }
            if matches!((a, b), ("undo", "that") | ("revert", "that")) {
                return Some(VoiceIntent::UndoLastVoice);
            }
        }
    }

    // 0b. [W12-02] Zero-LLM Teach-to-Act handoff — ONLY when Teach Mode has an active step!
    if teach_active {
        for i in 0..tokens.len() {
            let matched = if i + 3 < tokens.len()
                && tokens[i] == "do"
                && tokens[i + 1] == "it"
                && tokens[i + 2] == "for"
                && tokens[i + 3] == "me"
            {
                true
            } else if i + 2 < tokens.len()
                && tokens[i] == "take"
                && tokens[i + 1] == "over"
                && tokens[i + 2] == "step"
            {
                true
            } else if i + 1 < tokens.len()
                && matches!(
                    (tokens[i].as_str(), tokens[i + 1].as_str()),
                    ("do", "it") | ("click", "it") | ("go", "ahead")
                )
            {
                true
            } else {
                false
            };
            if matched && !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                return Some(VoiceIntent::DoTeachStep);
            }
        }
    }

    // 1. Two-word fixed phrases (highest precision, command-framed)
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
                ("slow", "down") | ("deliberate", "mode") | ("deliberate", "speed") => {
                    Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Deliberate))
                }
                ("normal", "speed") | ("balanced", "mode") | ("balanced", "speed") => {
                    Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Normal))
                }
                ("go", "faster") | ("warp", "speed") | ("fastest", "mode") | ("fast", "mode") => {
                    Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Warp))
                }
                ("teach", "mode") => {
                    let prev_start = i.saturating_sub(3);
                    let has_off_prefix = tokens[prev_start..i].iter().any(|t| {
                        matches!(
                            t.as_str(),
                            "off" | "exit" | "leave" | "stop" | "close" | "cancel" | "disable"
                        )
                    });
                    if has_off_prefix {
                        None
                    } else {
                        Some(VoiceIntent::ToggleTeachMode(true))
                    }
                }
                _ => None,
            };
            if let Some(intent) = pair_match {
                if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                    return Some(intent);
                }
                continue;
            }
        }
        // "turn off teach mode" / "turn on teach mode"
        if i + 3 < tokens.len()
            && tokens[i] == "turn"
            && matches!(tokens[i + 1].as_str(), "off" | "on")
            && tokens[i + 2] == "teach"
            && tokens[i + 3] == "mode"
        {
            let enable = tokens[i + 1] == "on";
            if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                return Some(VoiceIntent::ToggleTeachMode(enable));
            }
            continue;
        }
        // "exit teach mode" / "stop teach mode" / "leave teach mode" / "start teach mode" / "enter teach mode"
        if i + 2 < tokens.len() && tokens[i + 1] == "teach" && tokens[i + 2] == "mode" {
            let mode_toggle = match tokens[i].as_str() {
                "exit" | "leave" | "stop" | "close" | "off" | "cancel" | "disable" => Some(false),
                "enter" | "start" | "open" | "enable" | "on" => Some(true),
                _ => None,
            };
            if let Some(enable) = mode_toggle {
                if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                    return Some(VoiceIntent::ToggleTeachMode(enable));
                }
                continue;
            }
        }
        // "close this tab" / "close the tab" / "close current tab"
        if i + 2 < tokens.len()
            && tokens[i] == "close"
            && matches!(tokens[i + 1].as_str(), "this" | "the" | "current")
            && tokens[i + 2] == "tab"
        {
            if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                return Some(VoiceIntent::CloseTab);
            }
            continue;
        }
    }

    // 2. Parameterized intents: `switch to <app>`, `teach <target>`, `click <target>`
    // Uses word-boundary token spans (never substring `low.find("click")`!)
    for i in 0..tokens.len() {
        if i + 2 < tokens.len() && tokens[i] == "switch" && tokens[i + 1] == "to" {
            if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                if let Some(app) = extract_target_after_span(clause, spans[i + 1].end) {
                    return Some(VoiceIntent::SwitchApp(app));
                }
            }
        } else if tokens[i] == "teach" && i + 1 < tokens.len() {
            if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                if let Some(target) = extract_target_after_span(clause, spans[i].end) {
                    return Some(VoiceIntent::TeachTarget(target));
                }
            }
        } else if tokens[i] == "click" && i + 1 < tokens.len() {
            if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                if let Some(target) = extract_target_after_span(clause, spans[i].end) {
                    return Some(VoiceIntent::ClickTarget(target));
                }
            }
        }
    }

    // 3. Single-word edit actions (`copy`, `paste`, `undo`, `redo`) — guarded to short command clauses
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
                if !has_preceding_negation(&tokens, i) && is_command_framed(&tokens, i) {
                    return Some(intent);
                }
            }
        }
    }

    None
}

/// Multi-clause deterministic voice intent parser (`[W12-01]`).
/// Splits `"scroll down, click submit"` into `[Scroll(Down), ClickTarget("submit")]`.
pub fn parse_voice_intents_with_teach(text: &str, teach_active: bool) -> Vec<(String, VoiceIntent)> {
    let mut results = Vec::new();
    for clause in split_utterance_clauses(text) {
        if let Some(intent) = parse_clause_with_teach(clause, teach_active) {
            results.push((clause.to_string(), intent));
        }
    }
    results
}

pub fn parse_voice_intents(text: &str) -> Vec<VoiceIntent> {
    let teach_active = crate::overlay_draw::global_teach().current_step().is_some();
    parse_voice_intents_with_teach(text, teach_active)
        .into_iter()
        .map(|(_, intent)| intent)
        .collect()
}

/// Deterministic, clause-aware local voice intent parser with strict negation filtering.
/// Returns the first matched intent across clauses (use `parse_voice_intents` for multi-clause).
pub fn parse_voice_intent(text: &str) -> Option<VoiceIntent> {
    parse_voice_intents(text).into_iter().next()
}

struct DedupRecord {
    intent_key: String,
    clause_norm: String,
    utterance_gen: u64,
    fired_at: Instant,
}

#[derive(Default)]
struct SpeculativeClauseState {
    dispatched_clause_count: usize,
    last_clause_byte_end: usize,
    dispatched_clauses: Vec<(usize, String, (&'static str, String))>,
}

/// Global local voice-to-action fast-path state, anti-jitter dedup engine & reversible undo stack.
pub struct VoiceIntentEngine {
    enabled: AtomicBool,
    intents_executed: AtomicU64,
    utterance_gen: AtomicU64,
    last_intent: Mutex<Option<String>>,
    recent_fired: Mutex<VecDeque<DedupRecord>>,
    undo_seq: AtomicU64,
    undo_stack: Mutex<VecDeque<VoiceUndoEntry>>,
    speculative: Mutex<SpeculativeClauseState>,
}

impl VoiceIntentEngine {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            intents_executed: AtomicU64::new(0),
            utterance_gen: AtomicU64::new(1),
            last_intent: Mutex::new(None),
            recent_fired: Mutex::new(VecDeque::with_capacity(8)),
            undo_seq: AtomicU64::new(0),
            undo_stack: Mutex::new(VecDeque::with_capacity(MAX_VOICE_UNDO_ENTRIES)),
            speculative: Mutex::new(SpeculativeClauseState::default()),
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

    /// Advances the utterance generation when a `Final` transcript completes so subsequent
    /// identical commands (e.g. saying `"scroll down"` twice) are never permanently locked out.
    pub fn on_final_utterance(&self) {
        self.utterance_gen.fetch_add(1, Ordering::AcqRel);
        self.reset_speculative_state();
    }

    fn reset_speculative_state(&self) {
        let mut sp = self.speculative.lock().unwrap_or_else(|e| e.into_inner());
        for (_, ref mut txt, (_, ref mut arg)) in sp.dispatched_clauses.iter_mut() {
            let mut bytes = std::mem::take(txt).into_bytes();
            crate::vision_ring::zeroize_slice(&mut bytes);
            let mut arg_bytes = std::mem::take(arg).into_bytes();
            crate::vision_ring::zeroize_slice(&mut arg_bytes);
        }
        sp.dispatched_clauses.clear();
        sp.dispatched_clause_count = 0;
        sp.last_clause_byte_end = 0;
    }

    pub fn reset_dedup(&self) {
        let mut g = self.recent_fired.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
        self.utterance_gen.fetch_add(1, Ordering::AcqRel);
    }

    pub fn push_undo(&self, mut entry: VoiceUndoEntry) {
        if entry.seq == 0 {
            entry.seq = self.undo_seq.fetch_add(1, Ordering::AcqRel) + 1;
        }
        let mut g = self.undo_stack.lock().unwrap_or_else(|e| e.into_inner());
        while g.len() >= MAX_VOICE_UNDO_ENTRIES {
            if let Some(mut evicted) = g.pop_front() {
                evicted.zeroize();
            }
        }
        g.push_back(entry);
    }

    pub fn peek_undo(&self) -> Option<VoiceUndoEntry> {
        let g = self.undo_stack.lock().unwrap_or_else(|e| e.into_inner());
        g.back().cloned()
    }

    pub fn pop_undo(&self) -> Option<VoiceUndoEntry> {
        let mut g = self.undo_stack.lock().unwrap_or_else(|e| e.into_inner());
        g.pop_back()
    }

    /// `[W24-01]` Atomically pops the top `VoiceUndoEntry` only if its monotonic `seq` matches `expected_seq`.
    pub fn pop_undo_if_seq_matches(&self, expected_seq: u64) -> Option<VoiceUndoEntry> {
        let mut g = self.undo_stack.lock().unwrap_or_else(|e| e.into_inner());
        if g.back().map(|e| e.seq) == Some(expected_seq) {
            g.pop_back()
        } else {
            None
        }
    }

    pub fn undo_stack_len(&self) -> usize {
        self.undo_stack
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn undo_stack_snapshot(&self) -> Vec<VoiceUndoEntry> {
        self.undo_stack
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    pub fn wipe_memory(&self) {
        self.reset_dedup();
        self.reset_speculative_state();
        {
            let mut li = self.last_intent.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut s) = *li {
                let mut bytes = std::mem::take(s).into_bytes();
                crate::vision_ring::zeroize_slice(&mut bytes);
            }
            *li = None;
        }
        {
            let mut u = self.undo_stack.lock().unwrap_or_else(|e| e.into_inner());
            while let Some(mut entry) = u.pop_back() {
                entry.zeroize();
            }
        }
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

    /// Evaluates per-clause dedup & 600ms cooldown with a `MAX_PREFIX_DEDUP_MS = 2500` expiry
    /// window + `utterance_gen` scoping so identical repeat commands after cooldown execute cleanly.
    pub fn check_and_latch_dedup(&self, intent: &VoiceIntent, clause_text: &str) -> bool {
        self.check_and_latch_dedup_at(intent, clause_text, Instant::now())
    }

    pub(crate) fn check_and_latch_dedup_at(
        &self,
        intent: &VoiceIntent,
        clause_text: &str,
        now: Instant,
    ) -> bool {
        let key = intent.dedup_key();
        let norm = clause_text.trim().to_ascii_lowercase();
        let cur_gen = self.utterance_gen.load(Ordering::Acquire);
        let mut g = self.recent_fired.lock().unwrap_or_else(|e| e.into_inner());
        // Prune expired entries older than MAX_PREFIX_DEDUP_MS
        while let Some(front) = g.front() {
            if now.saturating_duration_since(front.fired_at)
                >= Duration::from_millis(MAX_PREFIX_DEDUP_MS)
            {
                g.pop_front();
            } else {
                break;
            }
        }
        for prev in g.iter() {
            if prev.intent_key != key {
                continue;
            }
            let elapsed = now.saturating_duration_since(prev.fired_at);
            if elapsed < Duration::from_millis(VOICE_INTENT_COOLDOWN_MS) {
                return false;
            }
            // Prefix dedup only suppresses growing partials within the SAME utterance & < MAX_PREFIX_DEDUP_MS
            if prev.utterance_gen == cur_gen
                && elapsed < Duration::from_millis(MAX_PREFIX_DEDUP_MS)
                && norm.starts_with(&prev.clause_norm)
                && norm.len() >= prev.clause_norm.len()
            {
                return false;
            }
        }
        if g.len() >= 8 {
            g.pop_front();
        }
        g.push_back(DedupRecord {
            intent_key: key,
            clause_norm: norm,
            utterance_gen: cur_gen,
            fired_at: now,
        });
        true
    }

    pub fn record_execution(&self, intent: &VoiceIntent) {
        self.intents_executed.fetch_add(1, Ordering::Relaxed);
        let mut li = self.last_intent.lock().unwrap_or_else(|e| e.into_inner());
        *li = Some(intent.display_label());
    }

    /// Evaluates all clauses in a streaming partial or final utterance (`[W12-01]` / `[W16-03]` / `[W18-01]`).
    /// Enforces strict in-order speculative prefix execution: during `Partial`, safe non-destructive
    /// leading clauses dispatch immediately (`< 15ms`, 0 LLM tokens), while the first destructive,
    /// parameterized-trailing, or deferred clause pushes its deferral error and **breaks** so no
    /// subsequent clause ever executes out of order ahead of it. Uses raw clause indices from
    /// `split_utterance_clauses(text)` so filler clauses never mis-index speculative tracking.
    pub fn evaluate_utterance_multi(
        &self,
        is_partial: bool,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> Vec<Result<VoiceIntent, &'static str>> {
        if !self.is_enabled() {
            return Vec::new();
        }
        let teach_active = crate::overlay_draw::global_teach().current_step().is_some();
        let raw_clauses = split_utterance_clauses(text);
        let total_raw_clauses = raw_clauses.len();
        if total_raw_clauses == 0 {
            return Vec::new();
        }
        let indexed_parsed: Vec<(usize, String, VoiceIntent)> = raw_clauses
            .iter()
            .enumerate()
            .filter_map(|(raw_idx, clause)| {
                parse_clause_with_teach(clause, teach_active)
                    .map(|intent| (raw_idx, (*clause).to_string(), intent))
            })
            .collect();
        if indexed_parsed.is_empty() {
            return Vec::new();
        }
        let mut outcomes = Vec::with_capacity(indexed_parsed.len());
        let trailing_delim = text
            .trim_end()
            .ends_with(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';'));
        let last_raw_idx = total_raw_clauses.saturating_sub(1);

        for (raw_idx, clause_txt, intent) in indexed_parsed {
            let norm_clause = clause_txt.trim().to_ascii_lowercase();
            let intent_desc = intent.action_descriptor();
            // `[W22-01]` On Final, skip clauses already speculatively dispatched during Partial if
            // raw_idx matches and either normalized text OR resolved action_descriptor matches
            // (prevents double-execution on speech revisions like "scroll down" -> "scroll down please").
            if !is_partial {
                let already_dispatched = {
                    let sp = self.speculative.lock().unwrap_or_else(|e| e.into_inner());
                    sp.dispatched_clauses.iter().any(|(d_idx, d_norm, d_desc)| {
                        *d_idx == raw_idx && (*d_norm == norm_clause || *d_desc == intent_desc)
                    })
                };
                if already_dispatched {
                    outcomes.push(Err("cooldown_dedup"));
                    continue;
                }
            } else {
                // For parameterized intents during streaming partials, wait for a clause delimiter
                // (or Final) on the trailing clause so we don't fire on truncated targets like "click sub".
                if intent.is_parameterized() && raw_idx == last_raw_idx && !trailing_delim {
                    outcomes.push(Err("awaiting_stable_target"));
                    break;
                }
                // [W18-01] Strict in-order prefix: NEVER speculatively execute destructive intents
                // on Partial, and STOP immediately so later clauses never run out of order!
                if !intent.is_safe_speculative() {
                    outcomes.push(Err("deferred_until_final"));
                    break;
                }
                // Skip if this completed clause was already speculatively dispatched on an earlier Partial
                let already_spec = {
                    let sp = self.speculative.lock().unwrap_or_else(|e| e.into_inner());
                    raw_idx < sp.dispatched_clause_count
                        && sp.dispatched_clauses.iter().any(|(d_idx, d_norm, d_desc)| {
                            *d_idx == raw_idx && (*d_norm == norm_clause || *d_desc == intent_desc)
                        })
                };
                if already_spec {
                    outcomes.push(Err("cooldown_dedup"));
                    continue;
                }
            }

            if let Err(reason) = Self::check_safety_gates(control, abort_flag) {
                outcomes.push(Err(reason));
                if is_partial {
                    break;
                }
                continue;
            }
            if !self.check_and_latch_dedup(&intent, &clause_txt) {
                outcomes.push(Err("cooldown_dedup"));
                continue;
            }
            // `[W20-01]` / `[W22-01]` Record/update ALL clauses dispatched during Partial so revised
            // speech or Final arriving >800ms later never double-executes.
            if is_partial {
                let mut sp = self.speculative.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = sp
                    .dispatched_clauses
                    .iter_mut()
                    .find(|(d_idx, _, _)| *d_idx == raw_idx)
                {
                    existing.1 = norm_clause;
                    existing.2 = intent_desc;
                } else {
                    sp.dispatched_clauses
                        .push((raw_idx, norm_clause, intent_desc));
                }
                if raw_idx + 1 > sp.dispatched_clause_count {
                    sp.dispatched_clause_count = raw_idx + 1;
                }
                sp.last_clause_byte_end = text.len();
            }
            outcomes.push(Ok(intent));
        }
        outcomes
    }

    /// Single-intent convenience wrapper over `evaluate_utterance_multi`.
    pub fn evaluate_utterance(
        &self,
        is_partial: bool,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> Option<Result<VoiceIntent, &'static str>> {
        let mut all = self.evaluate_utterance_multi(is_partial, text, control, abort_flag);
        // Prefer the first Ok intent if any clause succeeded (so multi-clause Final after partial
        // returns the newly eligible second clause instead of the already-deduped first clause).
        if let Some(pos) = all.iter().position(|r| r.is_ok()) {
            return Some(all.remove(pos));
        }
        all.into_iter().next()
    }
}

pub fn global_engine() -> &'static VoiceIntentEngine {
    static ENGINE: OnceLock<VoiceIntentEngine> = OnceLock::new();
    ENGINE.get_or_init(VoiceIntentEngine::new)
}

fn check_voice_safety_gate(
    action_kind: &str,
    label: &str,
    reason: &str,
    st: Option<&crate::AppState>,
) -> Result<(), String> {
    crate::safety_gate::global_gate().check_blocking(
        action_kind,
        label,
        reason,
        crate::interrupt::global(),
        |info| {
            if let Some(app_st) = st {
                #[cfg(target_os = "macos")]
                app_st.overlay.notify_safety_gate(info);
                #[cfg(not(target_os = "macos"))]
                let _ = (app_st, info);
            }
        },
    )
}

/// `[W12-02]` Executes the active `TeachStep` locally in `< 15 ms` (preferring non-focus-stealing
/// `AXPress`, falling back to `SYNTHETIC_EVENT_TAG`-tagged click at `(x + w/2, y + h/2)`),
/// gated by `SafetyGate`, recording an undo entry, and advancing `global_teach()` to the next step.
/// `[W14-02]` Classifies BOTH `step.label` and `step.anchor_ax_name` through `SafetyGate`
/// so custom user notes cannot bypass destructive-action protection.
pub fn classify_teach_step_safety(step: &crate::overlay_draw::TeachStep) -> Option<&'static str> {
    if let Some(reason) = crate::safety_gate::classify_ui_action(&step.label) {
        return Some(reason);
    }
    if let Some(ax_name) = step.anchor_ax_name.as_deref() {
        if let Some(reason) = crate::safety_gate::classify_ui_action(ax_name) {
            return Some(reason);
        }
    }
    None
}

pub fn execute_teach_step_now(
    dry_run: bool,
    st: Option<&crate::AppState>,
) -> Result<(String, crate::overlay_draw::TeachStatus), String> {
    // [W14-02] Enforce PrivacyGuard / AbortFlag / RunState before any Teach-to-Act handoff
    if !dry_run {
        if let Some(app_st) = st {
            if let Err(reason) = VoiceIntentEngine::check_safety_gates(&app_st.control, crate::interrupt::global()) {
                return Err(format!("teach execute blocked: {reason}"));
            }
        } else {
            if crate::interrupt::global().is_aborted() {
                return Err("teach execute blocked: blocked_aborted".into());
            }
            if crate::privacy::global().check_frontmost_sensitive().is_some() {
                return Err("teach execute blocked: blocked_privacy".into());
            }
        }
    }

    let step = crate::overlay_draw::global_teach()
        .current_step()
        .ok_or_else(|| "no active teach step".to_string())?;

    // [W14-02] / [W16-02] Fail closed if anchored window closed/minimized or playbook step is unanchored_preview
    if step.anchor_state == "anchor_lost" {
        return Err("teach anchor window closed or minimized".to_string());
    }
    if step.anchor_state == "unanchored_preview" {
        return Err("teach step is unanchored_preview (re-anchor required before execution)".to_string());
    }
    #[cfg(target_os = "macos")]
    if !dry_run {
        if let Some(wid) = step.anchor_window_id {
            let win_visible = crate::mac::sys::windows_cg_only()
                .into_iter()
                .any(|w| w.id == wid && w.status != "Minimized");
            if !win_visible {
                let _ = crate::overlay_draw::global_teach().mark_active_anchor_lost();
                if let Some(app_st) = st {
                    app_st.overlay.notify_teach(None);
                }
                return Err("teach anchor window closed or minimized".to_string());
            }
        }
    }

    // [W18-03] / [W20-01] Multi-window Teach playbook app verification: exact/stem match, fail-closed on None
    if let Some(expected_app) = step.expected_app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        verify_expected_app_frontmost(expected_app, &step.label, current_front_app_name().as_deref(), dry_run)?;
    }

    if !dry_run {
        if let Some(reason) = classify_teach_step_safety(&step) {
            let gate_label = step.anchor_ax_name.as_deref().unwrap_or(&step.label);
            check_voice_safety_gate("TeachStep", gate_label, reason, st)?;
        }
    }

    let cx = step.x + step.w / 2;
    let cy = step.y + step.h / 2;
    let detail = if dry_run {
        format!("dry_run:do_teach_step '{}' at ({cx},{cy})", step.label)
    } else {
        #[cfg(target_os = "macos")]
        {
            let mut ax_pressed = false;
            if let (Some(app_st), Some(tref)) = (st, step.target_ref.as_deref()) {
                if let Some(num_str) = tref.strip_prefix('#') {
                    if let Ok(id) = num_str.parse::<usize>() {
                        let cur_gen = crate::mac::ax::snapshot_cache_gen();
                        let gen_ok = step
                            .anchor_snapshot_gen
                            .map(|g| g == cur_gen)
                            .unwrap_or(true);
                        let labels = app_st.worker.labels_snapshot();
                        if gen_ok {
                            if let Some(lbl) = labels.get(id) {
                                let name_ok = step
                                    .anchor_ax_name
                                    .as_deref()
                                    .map(|expected| expected.is_empty() || lbl.name.eq_ignore_ascii_case(expected))
                                    .unwrap_or(true);
                                if name_ok {
                                    if let Some(ref el) = lbl.el {
                                        if el.perform("AXPress").is_ok() {
                                            ax_pressed = true;
                                        }
                                    }
                                }
                            }
                        } else if let Some(expected_name) = step
                            .anchor_ax_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|n| !n.is_empty())
                        {
                            // [W16-02] Cross-snapshot re-binding via unique anchor_ax_name inside anchored window
                            let win_rect = step.anchor_window_id.and_then(|wid| {
                                crate::mac::sys::windows_cg_only()
                                    .into_iter()
                                    .find(|w| w.id == wid && w.status != "Minimized")
                                    .map(|w| w.rect)
                            });
                            let matches: Vec<(usize, &crate::mac::ax::Label)> = labels
                                .iter()
                                .enumerate()
                                .filter(|(_, lbl)| {
                                    if !lbl.name.eq_ignore_ascii_case(expected_name) {
                                        return false;
                                    }
                                    if let (Some(wr), Some(r)) = (win_rect, lbl.rect) {
                                        r[0] >= wr.left - 4
                                            && r[1] >= wr.top - 4
                                            && (r[0] + r[2]) <= wr.right + 4
                                            && (r[1] + r[3]) <= wr.bottom + 4
                                    } else {
                                        true
                                    }
                                })
                                .collect();
                            if matches.len() == 1 {
                                let (new_id, lbl) = matches[0];
                                let _ = crate::overlay_draw::global_teach().rebind_active_target(
                                    format!("#{new_id}"),
                                    cur_gen,
                                    lbl.rect.map(|r| (r[0], r[1], r[2], r[3])),
                                );
                                if let Some(ref el) = lbl.el {
                                    if el.perform("AXPress").is_ok() {
                                        ax_pressed = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if ax_pressed {
                format!("AXPress teach step '{}' ({}/{})", step.label, step.step_num, step.total_steps.max(1))
            } else {
                crate::mac::input::click(cx, cy, "left", 1);
                format!(
                    "clicked teach step '{}' at ({cx},{cy}) ({}/{})",
                    step.label,
                    step.step_num,
                    step.total_steps.max(1)
                )
            }
        }
        #[cfg(windows)]
        {
            crate::input::click(cx, cy, "left", 1);
            format!(
                "clicked teach step '{}' at ({cx},{cy}) ({}/{})",
                step.label,
                step.step_num,
                step.total_steps.max(1)
            )
        }
        #[cfg(target_os = "linux")]
        {
            crate::linux::input::click(cx, cy, "left", 1)?;
            format!(
                "clicked teach step '{}' at ({cx},{cy}) ({}/{})",
                step.label,
                step.step_num,
                step.total_steps.max(1)
            )
        }
    };

    if !dry_run {
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: format!("do teach step: {}", step.label),
            rollback: VoiceUndoAction::ShortcutUndo,
            target_pid: step.anchor_pid.or_else(current_front_pid),
            created_at_ms: now_unix_ms(),
        });
    }

    // `[W20-01]` dry_run=true MUST NOT advance global_teach() or push live overlay updates.
    if dry_run {
        let cur_status = crate::overlay_draw::global_teach().status();
        return Ok((detail, cur_status));
    }

    let next_status = crate::overlay_draw::global_teach().next_step();
    if let Some(app_st) = st {
        app_st.overlay.notify_teach(next_status.current_step.clone());
    }
    Ok((detail, next_status))
}

fn normalize_app_stem(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(stripped) = s.strip_suffix(".app") {
        s = stripped.to_string();
    } else if let Some(stripped) = s.strip_suffix(".exe") {
        s = stripped.to_string();
    }
    s
}

/// `[W20-01]` Strict case-insensitive exact or known-alias app stem matcher.
/// Never uses arbitrary bidirectional substring matching (so `"Code"` rejects `"Xcode"` and `"Mail"` rejects `"Gmail"`).
pub(crate) fn expected_app_matches(expected: &str, active: &str) -> bool {
    let exp = normalize_app_stem(expected);
    let act = normalize_app_stem(active);
    if exp.is_empty() || act.is_empty() {
        return false;
    }
    if exp == act {
        return true;
    }
    const ALIAS_GROUPS: &[&[&str]] = &[
        &["code", "visual studio code", "vscode", "code - insiders"],
        &["chrome", "google chrome", "google-chrome"],
        &["edge", "msedge", "microsoft edge"],
        &["firefox", "mozilla firefox"],
        &["iterm", "iterm2"],
        &["terminal", "windowsterminal", "wt"],
        &["explorer", "windows explorer"],
    ];
    for group in ALIAS_GROUPS {
        if group.contains(&exp.as_str()) && group.contains(&act.as_str()) {
            return true;
        }
    }
    false
}

/// `[W20-01]` Verifies `expected_app` against `active_app`, failing closed when `active_app` is `None`
/// (unless `dry_run == true`).
pub(crate) fn verify_expected_app_frontmost(
    expected_app: &str,
    step_label: &str,
    active_app: Option<&str>,
    dry_run: bool,
) -> Result<(), String> {
    match active_app.map(str::trim).filter(|s| !s.is_empty()) {
        Some(active) => {
            if !expected_app_matches(expected_app, active) {
                return Err(format!(
                    "step '{}' expects app '{}' frontmost, but active app is '{}'",
                    step_label, expected_app, active
                ));
            }
            Ok(())
        }
        None if dry_run => Ok(()),
        None => Err(format!(
            "step '{}' expects app '{}' frontmost, but active app could not be verified (fail-closed)",
            step_label, expected_app
        )),
    }
}

#[cfg(windows)]
pub(crate) fn process_stem_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
    }
}

pub(crate) fn current_front_app_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let wins = crate::mac::sys::windows_cg_only();
        let fpid = crate::mac::sys::front_pid();
        if let Some(pid) = fpid {
            if let Some(w) = wins.into_iter().find(|w| w.pid == pid && !w.app.trim().is_empty()) {
                return Some(w.app);
            }
        }
        None
    }
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            process_stem_for_pid(pid)
        }
    }
    #[cfg(target_os = "linux")]
    {
        let pid = crate::linux::front_pid()?;
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let trimmed = comm.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        None
    }
}

/// `[W20-01]` Cross-OS refocus helper with focus-settle polling (10ms intervals up to 120ms)
/// and mandatory post-focus `PrivacyGuard` re-check.
/// `[W30-02]` Shared KDE session detector checking `KDE_FULL_SESSION` or `XDG_CURRENT_DESKTOP` containing `KDE`.
pub(crate) fn is_kde_session_from_env(kde_full: Option<&str>, xdg_desktop: Option<&str>) -> bool {
    if kde_full.is_some_and(|s| !s.trim().is_empty()) {
        return true;
    }
    xdg_desktop.is_some_and(|s| s.to_ascii_lowercase().contains("kde"))
}

#[cfg(all(not(target_os = "macos"), not(windows)))]
pub(crate) fn is_kde_session() -> bool {
    let kde_full = std::env::var("KDE_FULL_SESSION").ok();
    let xdg = std::env::var("XDG_CURRENT_DESKTOP").ok();
    is_kde_session_from_env(kde_full.as_deref(), xdg.as_deref())
}

pub(crate) fn refocus_pid_and_verify(target: i32) -> Result<(), String> {
    if target <= 0 {
        return Err(format!("invalid target pid {target}"));
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if unsafe { kill(target, 0) } != 0 {
            return Err(format!("target pid {target} is no longer running"));
        }
        let app_el = crate::mac::ax::El::app(target);
        app_el
            .set_bool("AXFrontmost", true)
            .map_err(|e| format!("failed to focus pid {target}: {e}"))?;
    }
    #[cfg(windows)]
    {
        let wins = crate::desktop::windows();
        let target_win = wins
            .into_iter()
            .find(|w| w.pid as i32 == target && w.status != "Minimized")
            .ok_or_else(|| format!("no visible window found for pid {target}"))?;
        let hwnd = windows::Win32::Foundation::HWND(target_win.hwnd as *mut std::ffi::c_void);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let mut activated = false;
        // `[W24-02]` Env-gated pure-Wayland focus dispatch with 150ms wall-clock timeout
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            let arg = format!("pid:{target}");
            if crate::linux::run_cmd_with_timeout("hyprctl", &["dispatch", "focuswindow", &arg], 150).is_some() {
                activated = true;
            }
        }
        if !activated && std::env::var("SWAYSOCK").ok().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            let crit = format!("[pid={target}]");
            if crate::linux::run_cmd_with_timeout("swaymsg", &[&crit, "focus"], 150).is_some() {
                activated = true;
            }
        }
        if !activated && is_kde_session() {
            let pid_s = target.to_string();
            if let Some(wid) = crate::linux::run_cmd_with_timeout("kdotool", &["search", "--pid", &pid_s], 150) {
                if let Some(first_wid) = wid.lines().next().map(str::trim).filter(|s| !s.is_empty()) {
                    if crate::linux::run_cmd_with_timeout("kdotool", &["windowactivate", first_wid], 150).is_some() {
                        activated = true;
                    }
                }
            }
        }
        if !activated {
            if let Some(text) = crate::linux::run_cmd_with_timeout("wmctrl", &["-lp"], 150) {
                for line in text.lines() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 3 && parts[2].parse::<i32>().ok() == Some(target) {
                        if crate::linux::run_cmd_with_timeout("wmctrl", &["-i", "-a", parts[0]], 150).is_some() {
                            activated = true;
                            break;
                        }
                    }
                }
            }
        }
        if !activated {
            let pid_s = target.to_string();
            if crate::linux::run_cmd_with_timeout("xdotool", &["search", "--pid", &pid_s, "windowactivate"], 150).is_none() {
                return Err(format!("failed to focus Linux pid {target} via Wayland/wmctrl/xdotool"));
            }
        }
    }

    // Poll up to 120ms (12 x 10ms) until focus settles onto `target`.
    let mut settled = current_front_pid() == Some(target);
    for _ in 0..12 {
        if settled {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        settled = current_front_pid() == Some(target);
    }
    if !settled {
        return Err(format!(
            "focus did not settle on target pid {target} within 120ms (active={:?})",
            current_front_pid()
        ));
    }
    // Re-check PrivacyGuard immediately AFTER refocus so we never fire undo into a sensitive app.
    if crate::privacy::global().check_frontmost_sensitive().is_some() {
        return Err(format!(
            "blocked by PrivacyGuard after refocusing pid {target}"
        ));
    }
    Ok(())
}

/// `[W20-03]` Focuses a running app by name (`expected_app`), polls up to 120ms for focus settle,
/// and re-checks `PrivacyGuard`.
pub(crate) fn focus_app_by_name_and_verify(expected_app: &str) -> Result<(), String> {
    if let Some(active) = current_front_app_name() {
        if expected_app_matches(expected_app, &active) {
            if crate::privacy::global().check_frontmost_sensitive().is_some() {
                return Err(format!("blocked by PrivacyGuard in '{active}'"));
            }
            return Ok(());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let wins = crate::mac::sys::windows_cg_only();
        let pid = wins
            .into_iter()
            .find(|w| w.status != "Minimized" && expected_app_matches(expected_app, &w.app))
            .map(|w| w.pid)
            .ok_or_else(|| format!("expected app '{expected_app}' not found among open windows"))?;
        refocus_pid_and_verify(pid)?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        let wins = crate::desktop::windows();
        let pid = wins
            .into_iter()
            .find(|w| {
                w.status != "Minimized"
                    && process_stem_for_pid(w.pid)
                        .as_deref()
                        .map(|stem| expected_app_matches(expected_app, stem))
                        .unwrap_or(false)
            })
            .map(|w| w.pid as i32)
            .ok_or_else(|| format!("expected app '{expected_app}' not found among open windows"))?;
        refocus_pid_and_verify(pid)?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        // `[W24-02]` Env-gated pure-Wayland app lookup (Hyprland/Sway/KDE) + timed wmctrl fallback
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            if let Some(out) = crate::linux::run_cmd_with_timeout("hyprctl", &["clients", "-j"], 150) {
                if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&out) {
                    if let Some(pid) = arr.iter().find_map(|c| {
                        let cls = c.get("class").and_then(|v| v.as_str()).unwrap_or("");
                        let title = c.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        if expected_app_matches(expected_app, cls) || expected_app_matches(expected_app, title) {
                            c.get("pid").and_then(|v| v.as_i64()).map(|p| p as i32)
                        } else {
                            None
                        }
                    }) {
                        refocus_pid_and_verify(pid)?;
                        return Ok(());
                    }
                }
            }
        }
        if std::env::var("SWAYSOCK").ok().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            if let Some(out) = crate::linux::run_cmd_with_timeout("swaymsg", &["-t", "get_tree"], 150) {
                if let Ok(tree) = serde_json::from_str::<serde_json::Value>(&out) {
                    fn find_sway_pid(node: &serde_json::Value, expected_app: &str) -> Option<i32> {
                        let app_id = node.get("app_id").and_then(|v| v.as_str()).unwrap_or("");
                        let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let win_cls = node
                            .get("window_properties")
                            .and_then(|wp| wp.get("class"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if let Some(pid) = node.get("pid").and_then(|v| v.as_i64()).filter(|&p| p > 0) {
                            if expected_app_matches(expected_app, app_id)
                                || expected_app_matches(expected_app, win_cls)
                                || expected_app_matches(expected_app, name)
                            {
                                return Some(pid as i32);
                            }
                        }
                        for key in ["nodes", "floating_nodes"] {
                            if let Some(arr) = node.get(key).and_then(|v| v.as_array()) {
                                for child in arr {
                                    if let Some(pid) = find_sway_pid(child, expected_app) {
                                        return Some(pid);
                                    }
                                }
                            }
                        }
                        None
                    }
                    if let Some(pid) = find_sway_pid(&tree, expected_app) {
                        refocus_pid_and_verify(pid)?;
                        return Ok(());
                    }
                }
            }
        }
        if is_kde_session() && !expected_app.starts_with('-') {
            let wid_opt = crate::linux::run_cmd_with_timeout("kdotool", &["search", "--name", "--", expected_app], 150)
                .and_then(|out| out.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string))
                .or_else(|| {
                    crate::linux::run_cmd_with_timeout("kdotool", &["search", "--classname", "--", expected_app], 150)
                        .and_then(|out| out.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string))
                });
            if let Some(wid) = wid_opt {
                let win_name = crate::linux::run_cmd_with_timeout("kdotool", &["getwindowname", &wid], 150)
                    .unwrap_or_default();
                let win_class = crate::linux::run_cmd_with_timeout("kdotool", &["getwindowclassname", &wid], 150)
                    .unwrap_or_default();
                let verified = win_name.trim().is_empty() && win_class.trim().is_empty()
                    || expected_app_matches(expected_app, win_name.trim())
                    || expected_app_matches(expected_app, win_class.trim());
                if verified {
                    if let Some(pid_out) = crate::linux::run_cmd_with_timeout("kdotool", &["getwindowpid", &wid], 150) {
                        if let Ok(pid) = pid_out.trim().parse::<i32>() {
                            if pid > 0 {
                                refocus_pid_and_verify(pid)?;
                                return Ok(());
                            }
                        }
                    }
                    if crate::linux::run_cmd_with_timeout("kdotool", &["windowactivate", &wid], 150).is_some() {
                        if let Some(sens) = crate::privacy::global().check_frontmost_sensitive() {
                            return Err(crate::privacy::PrivacyGuard::redact_message(&sens, "KDE window focus"));
                        }
                        return Ok(());
                    }
                }
            }
        }
        let stdout = crate::linux::run_cmd_with_timeout("wmctrl", &["-lp"], 150)
            .ok_or_else(|| format!("expected app '{expected_app}' not found (wmctrl timed out or failed)"))?;
        let mut matched_pid: Option<i32> = None;
        for line in stdout.lines() {
            let mut cols = line.split_whitespace();
            let _wid = cols.next();
            let _desk = cols.next();
            if let Some(pid_s) = cols.next() {
                if let Ok(pid) = pid_s.parse::<i32>() {
                    if pid > 0 {
                        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
                            if expected_app_matches(expected_app, comm.trim()) {
                                matched_pid = Some(pid);
                                break;
                            }
                        }
                    }
                }
            }
        }
        let pid = matched_pid
            .ok_or_else(|| format!("expected app '{expected_app}' not found among open windows"))?;
        refocus_pid_and_verify(pid)?;
        return Ok(());
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        Err(format!("expected app '{expected_app}' is not frontmost"))
    }
}

/// `[W18-03]` / `[W20-01]` / `[W20-03]` Unified chronological cross-app reversible undo timeline
/// (`"undo last 2/3 actions"`, bounded `1..=5`) bridging both `ActionJournal` and `VoiceUndo`.
/// Under `dry_run=true`, inspects read-only snapshots with ZERO mutations to either stack.
pub fn execute_undo_multi(
    count: usize,
    dry_run: bool,
    st: Option<&crate::AppState>,
) -> VoiceIntentResult {
    execute_undo_multi_with_front_pid(count, dry_run, st, current_front_pid(), now_unix_ms())
}

pub(crate) fn execute_undo_multi_with_front_pid(
    count: usize,
    dry_run: bool,
    st: Option<&crate::AppState>,
    initial_front_pid: Option<i32>,
    now_ms: u64,
) -> VoiceIntentResult {
    let t0 = Instant::now();
    let n = count.clamp(1, 5);
    if !dry_run && crate::privacy::global().check_frontmost_sensitive().is_some() {
        return VoiceIntentResult {
            intent: format!("undo last {n} voice actions"),
            executed: false,
            dry_run,
            detail: "blocked by PrivacyGuard (sensitive app frontmost)".into(),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    }

    let mut cur_front_pid = initial_front_pid;
    let mut details: Vec<String> = Vec::with_capacity(n);
    let mut undone = 0usize;

    if dry_run {
        // `[W20-01]` Read-only simulation over unified chronological snapshots (zero mutations).
        let j_snap = crate::action_journal::global_journal().snapshot(n);
        let v_snap = global_engine().undo_stack_snapshot();
        let mut ji = 0usize;
        let mut vi = 0usize;
        for step_idx in 0..n {
            let j_next = j_snap.get(ji);
            let v_next = v_snap.get(vi);
            let pick_journal = match (j_next, v_next) {
                (Some(j), Some(v)) => j.timestamp_ms >= v.created_at_ms,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => {
                    if undone == 0 {
                        return VoiceIntentResult {
                            intent: format!("undo last {n} voice actions"),
                            executed: false,
                            dry_run: true,
                            detail: "voice undo stack is empty".into(),
                            latency_us: t0.elapsed().as_micros() as u64,
                        };
                    }
                    break;
                }
            };
            if pick_journal {
                let j = j_next.unwrap();
                if j.timestamp_ms > 0 && now_ms.saturating_sub(j.timestamp_ms) > MAX_UNDO_AGE_MS {
                    details.push(format!(
                        "refused stale journal entry #{} (> {}s old)",
                        j.seq,
                        MAX_UNDO_AGE_MS / 1000
                    ));
                    break;
                }
                ji += 1;
                undone += 1;
                details.push(format!(
                    "dry_run:journal #{} ({} in {})",
                    j.seq, j.tool, j.target_app
                ));
            } else {
                let v = v_next.unwrap();
                if v.created_at_ms > 0 && now_ms.saturating_sub(v.created_at_ms) > MAX_UNDO_AGE_MS {
                    details.push(format!(
                        "refused stale undo entry (> {}s old)",
                        MAX_UNDO_AGE_MS / 1000
                    ));
                    break;
                }
                if !matches!(v.rollback, VoiceUndoAction::RestoreAppPid { .. }) {
                    if let (Some(target), Some(front)) = (v.target_pid, cur_front_pid) {
                        if front != target {
                            details.push(format!(
                                "stopped at step {}: target pid {} not frontmost (active {})",
                                step_idx + 1,
                                target,
                                front
                            ));
                            break;
                        }
                    }
                }
                vi += 1;
                undone += 1;
                details.push(format!("dry_run:undo '{}' ({:?})", v.intent_label, v.rollback));
                if let VoiceUndoAction::RestoreAppPid { pid } = v.rollback {
                    cur_front_pid = Some(pid);
                }
            }
        }
        return VoiceIntentResult {
            intent: format!("undo last {n} voice actions"),
            executed: undone > 0,
            dry_run: true,
            detail: format!("undid {undone}/{n}: {}", details.join(" | ")),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    }

    for step_idx in 0..n {
        let j_peek = crate::action_journal::global_journal().peek_last_undoable();
        let v_peek = global_engine().peek_undo();
        let pick_journal = match (&j_peek, &v_peek) {
            (Some(j), Some(v)) => j.timestamp_ms >= v.created_at_ms,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => {
                if undone == 0 {
                    return VoiceIntentResult {
                        intent: format!("undo last {n} voice actions"),
                        executed: false,
                        dry_run: false,
                        detail: "voice undo stack is empty".into(),
                        latency_us: t0.elapsed().as_micros() as u64,
                    };
                }
                break;
            }
        };

        if pick_journal {
            let j = j_peek.unwrap();
            if j.timestamp_ms > 0 && now_ms.saturating_sub(j.timestamp_ms) > MAX_UNDO_AGE_MS {
                details.push(format!(
                    "refused stale journal entry #{} (> {}s old)",
                    j.seq,
                    MAX_UNDO_AGE_MS / 1000
                ));
                break;
            }
            if matches!(j.reversible_op, crate::action_journal::ReversibleOp::TextReplace { .. }) {
                let tgt = j.target_app.trim();
                if !tgt.is_empty() && !matches!(tgt.to_ascii_lowercase().as_str(), "macos" | "windows" | "linux" | "unknown") {
                    if let Err(e) = focus_app_by_name_and_verify(tgt) {
                        details.push(format!("stopped at step {}: {e}", step_idx + 1));
                        break;
                    }
                    cur_front_pid = current_front_pid();
                }
            }
            if crate::privacy::global().check_frontmost_sensitive().is_some() {
                details.push(format!("stopped at step {}: blocked by PrivacyGuard", step_idx + 1));
                break;
            }
            match crate::action_journal::global_journal().rewind_if_seq_matches(j.seq) {
                Ok(msg) => {
                    undone += 1;
                    details.push(msg);
                }
                Err(e) => {
                    details.push(e);
                    break;
                }
            }
            continue;
        }

        let peeked = v_peek.unwrap();
        // Cross-app target_pid verification with verified focus-settle & post-focus PrivacyGuard
        if !matches!(peeked.rollback, VoiceUndoAction::RestoreAppPid { .. }) {
            if let (Some(target), Some(front)) = (peeked.target_pid, cur_front_pid) {
                if front != target {
                    match refocus_pid_and_verify(target) {
                        Ok(()) => {
                            cur_front_pid = Some(target);
                        }
                        Err(e) => {
                            details.push(format!("stopped at step {}: {e}", step_idx + 1));
                            break;
                        }
                    }
                }
            }
        }

        let step_res = execute_undo_last_with_front_pid_and_seq(
            false,
            st,
            cur_front_pid,
            now_ms,
            Some(peeked.seq),
        );
        if step_res.executed {
            undone += 1;
            details.push(step_res.detail);
            if let VoiceUndoAction::RestoreAppPid { pid } = peeked.rollback {
                cur_front_pid = Some(pid);
            }
        } else {
            details.push(step_res.detail);
            break;
        }
    }

    VoiceIntentResult {
        intent: format!("undo last {n} voice actions"),
        executed: undone > 0,
        dry_run: false,
        detail: format!("undid {undone}/{n}: {}", details.join(" | ")),
        latency_us: t0.elapsed().as_micros() as u64,
    }
}

/// `[W12-03]` / `[W14-01]` Pops and executes the most recent reversible `VoiceUndoEntry`
/// with `PrivacyGuard`, 120s staleness expiry, and app-scoped (`target_pid`) safety checks.
pub fn execute_undo_last(
    dry_run: bool,
    st: Option<&crate::AppState>,
) -> VoiceIntentResult {
    execute_undo_last_with_front_pid(dry_run, st, current_front_pid(), now_unix_ms())
}

pub(crate) fn execute_undo_last_with_front_pid(
    dry_run: bool,
    st: Option<&crate::AppState>,
    front_pid: Option<i32>,
    now_ms: u64,
) -> VoiceIntentResult {
    execute_undo_last_with_front_pid_and_seq(dry_run, st, front_pid, now_ms, None)
}

pub(crate) fn execute_undo_last_with_front_pid_and_seq(
    dry_run: bool,
    st: Option<&crate::AppState>,
    front_pid: Option<i32>,
    now_ms: u64,
    expected_seq: Option<u64>,
) -> VoiceIntentResult {
    let t0 = Instant::now();
    if !dry_run && crate::privacy::global().check_frontmost_sensitive().is_some() {
        return VoiceIntentResult {
            intent: "undo last voice action".into(),
            executed: false,
            dry_run,
            detail: "blocked by PrivacyGuard (sensitive app frontmost)".into(),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    }

    // [W16-01] Peek before pop so cross-app refusal never destroys a valid undo entry.
    let Some(peeked) = global_engine().peek_undo() else {
        return VoiceIntentResult {
            intent: "undo last voice action".into(),
            executed: false,
            dry_run,
            detail: "voice undo stack is empty".into(),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    };

    if let Some(exp) = expected_seq {
        if peeked.seq != exp {
            return VoiceIntentResult {
                intent: "undo last voice action".into(),
                executed: false,
                dry_run,
                detail: format!(
                    "aborted undo: stack head changed concurrently (expected seq {exp}, saw {})",
                    peeked.seq
                ),
                latency_us: t0.elapsed().as_micros() as u64,
            };
        }
    }

    if peeked.created_at_ms > 0 && now_ms.saturating_sub(peeked.created_at_ms) > MAX_UNDO_AGE_MS {
        if !dry_run {
            let _ = global_engine().pop_undo_if_seq_matches(peeked.seq);
        }
        return VoiceIntentResult {
            intent: format!("undo: {}", peeked.intent_label),
            executed: false,
            dry_run,
            detail: format!("refused stale undo entry (> {}s old)", MAX_UNDO_AGE_MS / 1000),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    }

    if !matches!(peeked.rollback, VoiceUndoAction::RestoreAppPid { .. }) {
        if let (Some(target), Some(front)) = (peeked.target_pid, front_pid) {
            if front != target {
                return VoiceIntentResult {
                    intent: format!("undo: {}", peeked.intent_label),
                    executed: false,
                    dry_run,
                    detail: format!(
                        "refused cross-app undo: frontmost pid {front} != recorded pid {target}"
                    ),
                    latency_us: t0.elapsed().as_micros() as u64,
                };
            }
        }
    }

    // `[W20-01]` / `[W24-01]` Under dry_run=true, never pop the user's real undo stack;
    // when popping live, use `pop_undo_if_seq_matches` to close the peek-to-pop TOCTOU race.
    let target_seq = expected_seq.unwrap_or(peeked.seq);
    let entry = if dry_run {
        peeked
    } else {
        let Some(e) = global_engine().pop_undo_if_seq_matches(target_seq) else {
            return VoiceIntentResult {
                intent: "undo last voice action".into(),
                executed: false,
                dry_run,
                detail: format!("aborted undo: stack head seq {target_seq} changed concurrently"),
                latency_us: t0.elapsed().as_micros() as u64,
            };
        };
        e
    };

    let res: Result<String, String> = if dry_run {
        Ok(format!("dry_run:undo '{}' ({:?})", entry.intent_label, entry.rollback))
    } else {
        match &entry.rollback {
            VoiceUndoAction::RestoreAppPid { pid } => {
                refocus_pid_and_verify(*pid)
                    .map(|_| format!("restored prior app pid {pid} (undo '{}')", entry.intent_label))
            }
            VoiceUndoAction::ReopenTab => {
                #[cfg(target_os = "macos")]
                {
                    crate::mac::input::shortcut("cmd+shift+t")
                        .map(|_| format!("reopened tab via cmd+shift+t (undo '{}')", entry.intent_label))
                }
                #[cfg(windows)]
                {
                    crate::input::shortcut("ctrl+shift+t")
                        .map(|_| format!("reopened tab via ctrl+shift+t (undo '{}')", entry.intent_label))
                }
                #[cfg(target_os = "linux")]
                {
                    let keys: Vec<String> = ["ctrl", "shift", "t"].iter().map(|s| s.to_string()).collect();
                    crate::linux::input::shortcut(&keys)
                        .map(|_| format!("reopened tab via ctrl+shift+t (undo '{}')", entry.intent_label))
                }
            }
            VoiceUndoAction::ScrollInverse { dir } => {
                #[cfg(target_os = "macos")]
                {
                    match dir {
                        ScrollDir::Down => crate::mac::input::scroll(false, -4),
                        ScrollDir::Up => crate::mac::input::scroll(false, 4),
                        ScrollDir::Left => crate::mac::input::scroll(true, -4),
                        ScrollDir::Right => crate::mac::input::scroll(true, 4),
                    }
                    Ok(format!("inverse scrolled {:?} (undo '{}')", dir, entry.intent_label))
                }
                #[cfg(windows)]
                {
                    match dir {
                        ScrollDir::Down => crate::input::scroll(false, -4),
                        ScrollDir::Up => crate::input::scroll(false, 4),
                        ScrollDir::Left => crate::input::scroll(true, -4),
                        ScrollDir::Right => crate::input::scroll(true, 4),
                    }
                    Ok(format!("inverse scrolled {:?} (undo '{}')", dir, entry.intent_label))
                }
                #[cfg(target_os = "linux")]
                {
                    let d = match dir {
                        ScrollDir::Down => "down",
                        ScrollDir::Up => "up",
                        ScrollDir::Left => "left",
                        ScrollDir::Right => "right",
                    };
                    crate::linux::input::scroll(d, 4)
                        .map(|_| format!("inverse scrolled {:?} (undo '{}')", dir, entry.intent_label))
                }
            }
            VoiceUndoAction::ShortcutUndo => {
                #[cfg(target_os = "macos")]
                {
                    crate::mac::input::shortcut("cmd+z")
                        .map(|_| format!("sent cmd+z (undo '{}')", entry.intent_label))
                }
                #[cfg(windows)]
                {
                    crate::input::shortcut("ctrl+z")
                        .map(|_| format!("sent ctrl+z (undo '{}')", entry.intent_label))
                }
                #[cfg(target_os = "linux")]
                {
                    let keys: Vec<String> = ["ctrl", "z"].iter().map(|s| s.to_string()).collect();
                    crate::linux::input::shortcut(&keys)
                        .map(|_| format!("sent ctrl+z (undo '{}')", entry.intent_label))
                }
            }
            VoiceUndoAction::ShortcutCloseTab => {
                #[cfg(target_os = "macos")]
                {
                    crate::mac::input::shortcut("cmd+w")
                        .map(|_| format!("closed tab via cmd+w (undo '{}')", entry.intent_label))
                }
                #[cfg(windows)]
                {
                    crate::input::shortcut("ctrl+w")
                        .map(|_| format!("closed tab via ctrl+w (undo '{}')", entry.intent_label))
                }
                #[cfg(target_os = "linux")]
                {
                    let keys: Vec<String> = ["ctrl", "w"].iter().map(|s| s.to_string()).collect();
                    crate::linux::input::shortcut(&keys)
                        .map(|_| format!("closed tab via ctrl+w (undo '{}')", entry.intent_label))
                }
            }
            VoiceUndoAction::NoteOnly { note } => Ok(format!("undid '{}': {note}", entry.intent_label)),
        }
    };

    let (executed, detail) = match res {
        Ok(msg) => {
            if !dry_run {
                if let Some(app_st) = st {
                    app_st.control.record(
                        "VoiceUndo",
                        entry.intent_label.clone(),
                        "ok",
                        t0.elapsed().as_millis() as u64,
                        msg.clone(),
                        false,
                    );
                }
            }
            (true, msg)
        }
        Err(e) => (false, e),
    };

    VoiceIntentResult {
        intent: format!("undo: {}", entry.intent_label),
        executed,
        dry_run,
        detail,
        latency_us: t0.elapsed().as_micros() as u64,
    }
}

fn record_undo_for_intent(intent: &VoiceIntent, prior_pid: Option<i32>) {
    let rollback = match intent {
        VoiceIntent::Scroll(dir) => Some(VoiceUndoAction::ScrollInverse { dir: dir.opposite() }),
        VoiceIntent::CloseTab => Some(VoiceUndoAction::ReopenTab),
        VoiceIntent::Paste => Some(VoiceUndoAction::ShortcutUndo),
        VoiceIntent::NewTab => Some(VoiceUndoAction::ShortcutCloseTab),
        VoiceIntent::SwitchApp(_) => prior_pid.map(|pid| VoiceUndoAction::RestoreAppPid { pid }),
        _ => None,
    };
    if let Some(rb) = rollback {
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: intent.display_label(),
            rollback: rb,
            target_pid: prior_pid.or_else(current_front_pid),
            created_at_ms: now_unix_ms(),
        });
    }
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

    if matches!(intent, VoiceIntent::UndoLastVoice) {
        let res = execute_undo_multi(1, dry_run, st);
        if res.executed && !dry_run {
            global_engine().record_execution(intent);
        }
        return res;
    }

    if let VoiceIntent::UndoLastVoiceCount(n) = intent {
        let res = execute_undo_multi(*n, dry_run, st);
        if res.executed && !dry_run {
            global_engine().record_execution(intent);
        }
        return res;
    }

    if matches!(intent, VoiceIntent::DoTeachStep) {
        return match execute_teach_step_now(dry_run, st) {
            Ok((msg, _status)) => {
                if !dry_run {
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
                }
                VoiceIntentResult {
                    intent: label,
                    executed: true,
                    dry_run,
                    detail: msg,
                    latency_us: t0.elapsed().as_micros() as u64,
                }
            }
            Err(e) => VoiceIntentResult {
                intent: label,
                executed: false,
                dry_run,
                detail: e,
                latency_us: t0.elapsed().as_micros() as u64,
            },
        };
    }

    let prior_pid = current_front_pid();

    if dry_run {
        // [W14-01] Never mutate live undo_stack during dry_run!
        global_engine().record_execution(intent);
        return VoiceIntentResult {
            intent: label,
            executed: true,
            dry_run: true,
            detail: format!("dry_run:{act}:{arg}"),
            latency_us: t0.elapsed().as_micros() as u64,
        };
    }

    // Route potentially destructive voice intents through SafetyGate when enabled
    let gate_res: Result<(), String> = match intent {
        VoiceIntent::CloseTab => check_voice_safety_gate(
            "VoiceCloseTab",
            "Close Tab",
            "Voice fast-action closing active tab",
            st,
        ),
        VoiceIntent::PressEnter => check_voice_safety_gate(
            "VoicePressEnter",
            "Press Enter",
            "Voice fast-action submitting with Enter",
            st,
        ),
        VoiceIntent::ClickTarget(target) => {
            if let Some(reason) = crate::safety_gate::classify_ui_action(target) {
                check_voice_safety_gate("VoiceClick", target, reason, st)
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    };
    if let Err(reason) = gate_res {
        return VoiceIntentResult {
            intent: label,
            executed: false,
            dry_run: false,
            detail: reason,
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
        VoiceIntent::SetSpeed(mode) => {
            let canonical = crate::overlay_draw::set_pill_cursor_mode(mode.cursor_mode_str());
            if let Some(app_st) = st {
                app_st.overlay.notify_speed_sync(canonical);
                app_st.overlay.notify(crate::overlay::OverlayEvent::simple(
                    crate::overlay::ActionKind::Window,
                    None,
                    None,
                    format!("Speed: {}", canonical.to_uppercase()),
                    format!("Voice set cursor speed to {canonical}"),
                ));
            }
            Ok(format!("cursor_mode set to {canonical}"))
        }
        VoiceIntent::ToggleTeachMode(enable) => {
            let enabled = crate::overlay_draw::global_teach().set_enabled(*enable);
            let status = crate::overlay_draw::global_teach().status();
            if let Some(app_st) = st {
                app_st.overlay.notify_teach(if enabled {
                    status.current_step.clone()
                } else {
                    None
                });
            }
            Ok(format!("teach_mode={enabled}"))
        }
        VoiceIntent::DoTeachStep | VoiceIntent::UndoLastVoice | VoiceIntent::UndoLastVoiceCount(_) => unreachable!(),
        #[cfg(windows)]
        VoiceIntent::Scroll(dir) => {
            match dir {
                ScrollDir::Down => crate::input::scroll(false, -4),
                ScrollDir::Up => crate::input::scroll(false, 4),
                ScrollDir::Left => crate::input::scroll(true, -4),
                ScrollDir::Right => crate::input::scroll(true, 4),
            }
            Ok(format!("scrolled {arg}"))
        }
        #[cfg(windows)]
        VoiceIntent::GoBack
        | VoiceIntent::GoForward
        | VoiceIntent::PressEnter
        | VoiceIntent::PressEscape
        | VoiceIntent::Copy
        | VoiceIntent::Paste
        | VoiceIntent::Undo
        | VoiceIntent::Redo
        | VoiceIntent::NewTab
        | VoiceIntent::CloseTab => crate::input::shortcut(&arg).map(|_| format!("shortcut {arg}")),
        #[cfg(target_os = "linux")]
        VoiceIntent::Scroll(dir) => {
            let d = match dir {
                ScrollDir::Down => "down",
                ScrollDir::Up => "up",
                ScrollDir::Left => "left",
                ScrollDir::Right => "right",
            };
            crate::linux::input::scroll(d, 4).map(|_| format!("scrolled {arg}"))
        }
        #[cfg(target_os = "linux")]
        VoiceIntent::GoBack
        | VoiceIntent::GoForward
        | VoiceIntent::PressEnter
        | VoiceIntent::PressEscape
        | VoiceIntent::Copy
        | VoiceIntent::Paste
        | VoiceIntent::Undo
        | VoiceIntent::Redo
        | VoiceIntent::NewTab
        | VoiceIntent::CloseTab => {
            let keys: Vec<String> = arg.split('+').map(|s| s.to_string()).collect();
            crate::linux::input::shortcut(&keys).map(|_| format!("shortcut {arg}"))
        }
        #[cfg(not(target_os = "macos"))]
        _ => Ok(format!("dispatched {act}:{arg}")),
    };

    let (executed, detail) = match exec_res {
        Ok(msg) => {
            record_undo_for_intent(intent, prior_pid);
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

    // 3. Cached Vision OCR box match (zero screen-capture latency; true logical screen points)
    let ocr_q = trimmed.strip_prefix("ocr:").or_else(|| trimmed.strip_prefix("OCR:")).unwrap_or(trimmed);
    if let Some(([x, y, w, h], matched)) = crate::mac::look::find_cached_ocr_box(ocr_q) {
        let cx = x + w / 2;
        let cy = y + h / 2;
        crate::mac::input::click(cx, cy, "left", 1);
        return Ok(format!("clicked OCR '{matched}' at ({cx},{cy})"));
    }

    Err(format!("target '{trimmed}' not found in cached AX labels or Vision OCR"))
}


/// `[NS-01]` Local energy-gated VAD filter that suppresses silent audio frames (0 silent-token burn).
#[derive(Clone, Copy, Debug)]
pub struct SmartVad {
    pub threshold_db: f32,
}

impl Default for SmartVad {
    fn default() -> Self {
        Self { threshold_db: -45.0 }
    }
}

impl SmartVad {
    pub fn new(threshold_db: f32) -> Self {
        Self { threshold_db }
    }

    pub fn should_emit(&self, energy_db: f32) -> bool {
        energy_db.is_finite() && energy_db >= self.threshold_db
    }
}

/// `[NS-01]` / `[FF-05]` Splits an incremental partial transcript into actionable clauses on
/// natural boundaries (`" and then "`, `" then "`, `","`, `";"`) or an intra-utterance pause (`>= 450ms`).
pub fn split_streaming_clauses(partial_text: &str, silence_ms: u64) -> Vec<String> {
    let trimmed = partial_text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let normalized = trimmed
        .replace(" and then ", "\n")
        .replace(" AND THEN ", "\n")
        .replace(" then ", "\n")
        .replace(" THEN ", "\n")
        .replace(',', "\n")
        .replace(';', "\n");
    let mut parts: Vec<String> = normalized
        .split('\n')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    // If there was only a single clause without delimiter, only emit if intra-utterance pause >= 450ms
    // or if the clause ends with terminal punctuation.
    if parts.len() == 1 && silence_ms < 450 {
        let last_ch = trimmed.chars().last().unwrap_or(' ');
        if !matches!(last_ch, '.' | '!' | '?') && !normalized.contains('\n') {
            return Vec::new();
        }
    }
    // Strip trailing terminal punctuation for cleaner intent matching.
    for p in &mut parts {
        while p.ends_with('.') || p.ends_with('!') || p.ends_with('?') {
            p.pop();
        }
        *p = p.trim().to_string();
    }
    parts.retain(|p| !p.is_empty());
    parts
}

/// `[NS-01]` / `[FF-05]` Converts a completed spoken clause into a speculative `live_step_queue`
/// step JSON object, tagging destructive/financial/outbound clauses with `requires_gate: true`.
pub fn clause_to_live_step(clause: &str) -> Option<serde_json::Value> {
    let c = clause.trim();
    if c.is_empty() {
        return None;
    }
    let risk = crate::safety_gate::classify_ui_action(c);
    let requires_gate = risk.is_some();
    let c_low = c.to_ascii_lowercase();
    if let Some(intent) = parse_clause_with_teach(c, false) {
        let mut step = match intent {
            VoiceIntent::Scroll(dir) => serde_json::json!({
                "tool": "Scroll",
                "args": { "direction": match dir {
                    ScrollDir::Down => "down",
                    ScrollDir::Up => "up",
                    ScrollDir::Left => "left",
                    ScrollDir::Right => "right",
                }, "wheel_times": 4 }
            }),
            VoiceIntent::SwitchApp(app) => serde_json::json!({
                "tool": "App",
                "args": { "mode": "switch", "name": app }
            }),
            VoiceIntent::ClickTarget(target) => serde_json::json!({
                "tool": "Click",
                "args": { "target": target }
            }),
            VoiceIntent::NewTab => serde_json::json!({
                "tool": "Shortcut",
                "args": { "shortcut": if cfg!(target_os = "macos") { "cmd+t" } else { "ctrl+t" } }
            }),
            VoiceIntent::CloseTab => serde_json::json!({
                "tool": "Shortcut",
                "args": { "shortcut": if cfg!(target_os = "macos") { "cmd+w" } else { "ctrl+w" } }
            }),
            VoiceIntent::PressEnter => serde_json::json!({
                "tool": "Shortcut",
                "args": { "shortcut": "enter" }
            }),
            VoiceIntent::PressEscape => serde_json::json!({
                "tool": "Shortcut",
                "args": { "shortcut": "escape" }
            }),
            VoiceIntent::GoBack => serde_json::json!({
                "tool": "Shortcut",
                "args": { "shortcut": if cfg!(target_os = "macos") { "cmd+[" } else { "alt+left" } }
            }),
            VoiceIntent::GoForward => serde_json::json!({
                "tool": "Shortcut",
                "args": { "shortcut": if cfg!(target_os = "macos") { "cmd+]" } else { "alt+right" } }
            }),
            _ => serde_json::json!({
                "tool": "Wait",
                "args": { "duration": 0.05 },
                "voice_clause": c,
            }),
        };
        if let Some(m) = step.as_object_mut() {
            m.insert("source".into(), serde_json::json!("ws_vad_clause"));
            m.insert("requires_gate".into(), serde_json::json!(requires_gate));
            if let Some(r) = risk {
                m.insert("safety_reason".into(), serde_json::json!(r));
            }
        }
        return Some(step);
    }
    // Even if not a built-in fast intent, destructive/outbound clauses still surface as gated steps.
    if requires_gate
        || c_low.starts_with("send ")
        || c_low.starts_with("delete ")
        || c_low.starts_with("pay ")
        || c_low.starts_with("buy ")
    {
        return Some(serde_json::json!({
            "tool": "Click",
            "args": { "target": c },
            "source": "ws_vad_clause",
            "requires_gate": true,
            "safety_reason": risk.unwrap_or("destructive_or_outbound"),
        }));
    }
    None
}

/// `[NS-02]` Typed mid-flight steering directive parsed from spoken or typed user corrections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SteerDirectiveKind {
    Retarget { query: String },
    SkipCurrent,
    WaitCondition { predicate: String },
    RerouteComputer { computer: String },
    Abort,
}

/// `[NS-02]` Classifies free-text/voice mid-flight steering input into a typed `SteerDirectiveKind`.
pub fn classify_steer_directive(raw: &str) -> Option<SteerDirectiveKind> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let low = t.to_ascii_lowercase();
    // 1. Abort
    if matches!(
        low.as_str(),
        "stop" | "abort" | "cancel" | "halt" | "stop now" | "cancel everything" | "emergency stop"
    ) || low.starts_with("stop everything")
        || low.starts_with("abort ")
    {
        return Some(SteerDirectiveKind::Abort);
    }
    // 2. SkipCurrent
    if low.contains("skip that")
        || low.contains("skip this")
        || low == "skip"
        || low.contains("never mind that")
        || low.contains("nevermind that")
        || low.contains("skip current")
    {
        return Some(SteerDirectiveKind::SkipCurrent);
    }
    // 3. RerouteComputer ("do that on my laptop instead", "run on macbook", "switch to windows")
    for marker in [" on my ", " on ", " to my ", " to "] {
        if (low.contains("do that")
            || low.contains("run that")
            || low.contains("run it")
            || low.contains("move that")
            || low.contains("reroute")
            || low.contains("switch"))
            && low.contains(marker)
        {
            if let Some(pos) = low.find(marker) {
                let tail = t[pos + marker.len()..].trim();
                let comp = tail
                    .trim_end_matches(" instead")
                    .trim_end_matches('.')
                    .trim_end_matches('!')
                    .trim();
                if !comp.is_empty() {
                    return Some(SteerDirectiveKind::RerouteComputer {
                        computer: comp.to_string(),
                    });
                }
            }
        }
    }
    // 4. WaitCondition ("wait until it finishes loading", "wait for ...")
    for prefix in ["wait until ", "wait for ", "hold on until ", "pause until "] {
        if let Some(pos) = low.find(prefix) {
            let pred = t[pos + prefix.len()..].trim().trim_end_matches('.').trim();
            if !pred.is_empty() {
                return Some(SteerDirectiveKind::WaitCondition {
                    predicate: pred.to_string(),
                });
            }
        }
    }
    // 5. Retarget ("no, click the blue one instead", "click cancel instead", "use the submit button")
    let cleaned = low
        .trim_start_matches("no,")
        .trim_start_matches("no ")
        .trim_start_matches("actually,")
        .trim_start_matches("actually ")
        .trim_start_matches("wait,")
        .trim_start_matches("wait ")
        .trim();
    for verb in ["click ", "tap ", "press ", "hit ", "select ", "choose ", "use "] {
        if let Some(rest) = cleaned.strip_prefix(verb) {
            let target = rest
                .trim_end_matches(" instead")
                .trim_end_matches('.')
                .trim_end_matches('!')
                .trim();
            if !target.is_empty() {
                return Some(SteerDirectiveKind::Retarget {
                    query: target.to_string(),
                });
            }
        }
    }
    if low.ends_with(" instead") {
        let target = t[..t.len() - " instead".len()]
            .trim_start_matches("no,")
            .trim_start_matches("no ")
            .trim();
        if !target.is_empty() {
            return Some(SteerDirectiveKind::Retarget {
                query: target.to_string(),
            });
        }
    }
    None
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
            parse_voice_intent("click on the Submit button"),
            Some(VoiceIntent::ClickTarget("Submit".into()))
        );
        assert_eq!(
            parse_voice_intent("teach #12"),
            Some(VoiceIntent::TeachTarget("#12".into()))
        );
        assert_eq!(
            parse_voice_intent("undo that"),
            Some(VoiceIntent::UndoLastVoice)
        );
    }

    #[test]
    fn test_voice_intent_negation_and_false_positive_rejection() {
        assert_eq!(parse_voice_intent("don't scroll down"), None);
        assert_eq!(parse_voice_intent("do not scroll up"), None);
        assert_eq!(parse_voice_intent("do not click submit"), None);
        assert_eq!(parse_voice_intent("don't click the save button"), None);
        assert_eq!(parse_voice_intent("never mind scroll down"), None);
        assert_eq!(parse_voice_intent("nevermind close tab"), None);
        assert_eq!(parse_voice_intent("don't close tab"), None);
        assert_eq!(parse_voice_intent("do not paste"), None);
        assert_eq!(parse_voice_intent("never switch to Mail"), None);
        // [W12-01] 5-token negation lookback & word-boundary & conversational narration checks
        assert_eq!(parse_voice_intent("don't accidentally hit close tab"), None);
        assert_eq!(parse_voice_intent("doubleclick the icon"), None);
        assert_eq!(parse_voice_intent("we should probably close tab three later"), None);
        // Clause boundary resets negation for a trailing affirmative command
        assert_eq!(
            parse_voice_intent("don't click that, scroll down"),
            Some(VoiceIntent::Scroll(ScrollDir::Down))
        );
    }

    #[test]
    fn test_voice_intent_repeat_after_expiry_and_multi_clause() {
        let engine = VoiceIntentEngine::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();
        engine.set_enabled(true);

        // [W12-01] Repeat identical command >600ms apart on new utterance executes BOTH times
        let t0 = Instant::now();
        let scroll_down = VoiceIntent::Scroll(ScrollDir::Down);
        assert!(engine.check_and_latch_dedup_at(&scroll_down, "scroll down", t0));
        // Within 600ms cooldown -> blocked
        assert!(!engine.check_and_latch_dedup_at(
            &scroll_down,
            "scroll down",
            t0 + Duration::from_millis(300)
        ));
        // Same utterance growing partial within MAX_PREFIX_DEDUP_MS -> blocked
        assert!(!engine.check_and_latch_dedup_at(
            &scroll_down,
            "scroll down please",
            t0 + Duration::from_millis(900)
        ));
        // After Final utterance reset & >600ms cooldown -> allowed!
        engine.on_final_utterance();
        assert!(engine.check_and_latch_dedup_at(
            &scroll_down,
            "scroll down",
            t0 + Duration::from_millis(700)
        ));
        // Even without Final reset, after MAX_PREFIX_DEDUP_MS -> allowed!
        assert!(engine.check_and_latch_dedup_at(
            &scroll_down,
            "scroll down",
            t0 + Duration::from_millis(700 + MAX_PREFIX_DEDUP_MS + 50)
        ));

        // [W12-01] Multi-clause splitting: "scroll down, click submit" executes BOTH
        let engine2 = VoiceIntentEngine::new();
        engine2.set_enabled(true);
        // Partial fires scroll down first
        let p1 = engine2.evaluate_utterance_multi(true, "scroll down, click sub", &ctrl, &flag);
        assert_eq!(p1, vec![Ok(VoiceIntent::Scroll(ScrollDir::Down)), Err("awaiting_stable_target")]);
        // Final dedups scroll down, executes click submit!
        let p2 = engine2.evaluate_utterance_multi(false, "scroll down, click submit", &ctrl, &flag);
        assert_eq!(p2, vec![Err("cooldown_dedup"), Ok(VoiceIntent::ClickTarget("submit".into()))]);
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

        // Aborted flag blocks execution
        flag.trigger_abort(crate::interrupt::AbortReason::Manual);
        let r6 = engine.evaluate_utterance(false, "go back", &ctrl, &flag);
        assert_eq!(r6, Some(Err("blocked_aborted")));
        flag.resume();

        // Paused control blocks execution
        ctrl.set_state(RunState::Paused);
        let r7 = engine.evaluate_utterance(false, "go back", &ctrl, &flag);
        assert_eq!(r7, Some(Err("blocked_not_running")));
        ctrl.set_state(RunState::Running);

        let r8 = engine.evaluate_utterance(false, "go back", &ctrl, &flag);
        assert_eq!(r8, Some(Ok(VoiceIntent::GoBack)));
    }

    #[test]
    fn test_do_teach_step_only_matches_when_teach_active_and_executes_fast() {
        // Inactive Teach Mode -> "do it for me" MUST NOT match
        assert_eq!(parse_clause_with_teach("do it for me", false), None);
        assert_eq!(parse_clause_with_teach("click it", false), None);
        assert_eq!(parse_clause_with_teach("go ahead", false), None);

        // Active Teach Mode -> matches DoTeachStep
        assert_eq!(parse_clause_with_teach("do it for me", true), Some(VoiceIntent::DoTeachStep));
        assert_eq!(parse_clause_with_teach("click it", true), Some(VoiceIntent::DoTeachStep));
        assert_eq!(parse_clause_with_teach("go ahead", true), Some(VoiceIntent::DoTeachStep));
        assert_eq!(parse_clause_with_teach("don't do it for me", true), None);

        // Execute active teach step in dry_run and confirm < 15 ms + step advance
        let _ = crate::overlay_draw::global_teach().start_steps(vec![
            crate::overlay_draw::TeachStep {
                x: 100,
                y: 200,
                w: 80,
                h: 32,
                label: "Dark Mode".into(),
                step_num: 1,
                total_steps: 2,
                target_ref: Some("#1".into()),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
                anchor_snapshot_gen: None,
                anchor_ax_name: None,
                anchor_state: "tracked".into(),
                expected_app: None,
                coach_hint: None,
            },
            crate::overlay_draw::TeachStep {
                x: 220,
                y: 260,
                w: 80,
                h: 32,
                label: "Apply".into(),
                step_num: 2,
                total_steps: 2,
                target_ref: Some("#2".into()),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
                anchor_snapshot_gen: None,
                anchor_ax_name: None,
                anchor_state: "tracked".into(),
                expected_app: None,
                coach_hint: None,
            },
        ]);
        let res = execute_intent(&VoiceIntent::DoTeachStep, true, None);
        assert!(res.executed, "expected DoTeachStep dry_run to succeed: {}", res.detail);
        assert!(res.latency_us < 15_000, "expected <15ms, got {}us", res.latency_us);
        let cur = crate::overlay_draw::global_teach().current_step().expect("dry_run preserves step 1");
        assert_eq!(cur.step_num, 1);
        let _ = crate::overlay_draw::global_teach().clear();
    }

    #[test]
    fn test_voice_undo_stack_lifo_cap_and_zeroize() {
        let engine = VoiceIntentEngine::new();
        engine.push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll down".into(),
            rollback: VoiceUndoAction::ScrollInverse { dir: ScrollDir::Up },
            target_pid: Some(100),
            created_at_ms: now_unix_ms(),
        });
        engine.push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "close tab".into(),
            rollback: VoiceUndoAction::ReopenTab,
            target_pid: Some(100),
            created_at_ms: now_unix_ms(),
        });
        engine.push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "switch to Safari".into(),
            rollback: VoiceUndoAction::RestoreAppPid { pid: 4242 },
            target_pid: Some(100),
            created_at_ms: now_unix_ms(),
        });
        assert_eq!(engine.undo_stack_len(), 3);

        // LIFO pop order
        assert_eq!(
            engine.pop_undo().map(|e| e.rollback),
            Some(VoiceUndoAction::RestoreAppPid { pid: 4242 })
        );
        assert_eq!(
            engine.pop_undo().map(|e| e.rollback),
            Some(VoiceUndoAction::ReopenTab)
        );
        assert_eq!(
            engine.pop_undo().map(|e| e.rollback),
            Some(VoiceUndoAction::ScrollInverse { dir: ScrollDir::Up })
        );
        assert!(engine.pop_undo().is_none());

        // Cap at MAX_VOICE_UNDO_ENTRIES (10) and wipe_memory clears & zeroizes
        for i in 0..14 {
            engine.push_undo(VoiceUndoEntry {
            seq: 0,
                intent_label: format!("cmd-{i}"),
                rollback: VoiceUndoAction::NoteOnly { note: format!("secret-{i}") },
                target_pid: None,
                created_at_ms: now_unix_ms(),
            });
        }
        assert_eq!(engine.undo_stack_len(), MAX_VOICE_UNDO_ENTRIES);
        engine.wipe_memory();
        assert_eq!(engine.undo_stack_len(), 0);
    }

    #[test]
    fn test_w14_utf8_clause_splitting_never_panics_and_scoped_never_mind() {
        let clauses = split_utterance_clauses("scroll down and then click İstatistik");
        assert_eq!(clauses, vec!["scroll down", "click İstatistik"]);

        // Scoped "never mind" only cancels its own clause, not an independent trailing command
        let intents = parse_voice_intents_with_teach("never mind, scroll down", false);
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].1, VoiceIntent::Scroll(ScrollDir::Down));
    }

    #[test]
    fn test_w14_dry_run_never_mutates_undo_stack_and_scoped_stale_undo_refused() {
        let _undo_guard = GLOBAL_UNDO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        global_engine().wipe_memory();
        let before = global_engine().undo_stack_len();
        let r = execute_intent(&VoiceIntent::Scroll(ScrollDir::Down), true, None);
        assert!(r.executed && r.dry_run);
        assert_eq!(global_engine().undo_stack_len(), before, "dry_run must not push to undo_stack");

        // Stale undo (> 120s) is refused
        let now = now_unix_ms();
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll down".into(),
            rollback: VoiceUndoAction::ScrollInverse { dir: ScrollDir::Up },
            target_pid: Some(500),
            created_at_ms: now.saturating_sub(MAX_UNDO_AGE_MS + 5_000),
        });
        let stale_res = execute_undo_last_with_front_pid(true, None, Some(500), now);
        assert!(!stale_res.executed);
        assert!(stale_res.detail.contains("stale"));

        // Cross-app undo (frontmost pid != target_pid) is refused
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "close tab".into(),
            rollback: VoiceUndoAction::ReopenTab,
            target_pid: Some(500),
            created_at_ms: now,
        });
        let cross_res = execute_undo_last_with_front_pid(true, None, Some(999), now);
        assert!(!cross_res.executed);
        assert!(cross_res.detail.contains("cross-app"));
    }

    #[test]
    fn test_w14_teach_anchor_lost_and_custom_note_safety_gate() {
        let step = crate::overlay_draw::TeachStep {
            x: 100,
            y: 100,
            w: 80,
            h: 32,
            label: "Step 1".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("#1".into()),
            anchor_pid: Some(42),
            anchor_window_id: Some(777),
            anchor_win_origin: Some((10, 10)),
            anchor_snapshot_gen: Some(1),
            anchor_ax_name: Some("Delete Account".into()),
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        };
        assert!(
            classify_teach_step_safety(&step).is_some(),
            "custom label 'Step 1' must not bypass SafetyGate when anchor_ax_name is 'Delete Account'"
        );

        let _ = crate::overlay_draw::global_teach().start_steps(vec![step]);
        assert!(crate::overlay_draw::global_teach().mark_active_anchor_lost().is_some());
        let res = execute_teach_step_now(true, None);
        assert!(res.is_err(), "anchor_lost must fail closed");
        let _ = crate::overlay_draw::global_teach().clear();
    }

    #[test]
    fn test_w14_voice_speed_and_teach_mode_commands_with_negation() {
        assert_eq!(
            parse_voice_intent("slow down"),
            Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Deliberate))
        );
        assert_eq!(
            parse_voice_intent("deliberate mode"),
            Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Deliberate))
        );
        assert_eq!(
            parse_voice_intent("normal speed"),
            Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Normal))
        );
        assert_eq!(
            parse_voice_intent("warp speed"),
            Some(VoiceIntent::SetSpeed(VoiceSpeedMode::Warp))
        );
        assert_eq!(parse_voice_intent("don't slow down"), None);
        assert_eq!(parse_voice_intent("do not go faster"), None);

        assert_eq!(
            parse_voice_intent("teach mode"),
            Some(VoiceIntent::ToggleTeachMode(true))
        );
        assert_eq!(
            parse_voice_intent("exit teach mode"),
            Some(VoiceIntent::ToggleTeachMode(false))
        );

        let r = execute_intent(&VoiceIntent::SetSpeed(VoiceSpeedMode::Deliberate), false, None);
        assert!(r.executed);
        assert_eq!(crate::overlay_draw::current_pill_cursor_mode(), "slow");
        let r2 = execute_intent(&VoiceIntent::SetSpeed(VoiceSpeedMode::Warp), false, None);
        assert!(r2.executed);
        assert_eq!(crate::overlay_draw::current_pill_cursor_mode(), "warp");
    }

    #[test]
    fn test_w16_01_cross_app_undo_peek_preserves_stack_and_teach_mode_phrases() {
        let _undo_guard = GLOBAL_UNDO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            parse_clause_with_teach("stop teach mode", true),
            Some(VoiceIntent::ToggleTeachMode(false))
        );
        assert_eq!(
            parse_clause_with_teach("turn off teach mode", true),
            Some(VoiceIntent::ToggleTeachMode(false))
        );
        assert_eq!(
            parse_clause_with_teach("turn on teach mode", false),
            Some(VoiceIntent::ToggleTeachMode(true))
        );

        global_engine().wipe_memory();
        let now = now_unix_ms();
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll down".into(),
            rollback: VoiceUndoAction::ShortcutUndo,
            target_pid: Some(1234),
            created_at_ms: now,
        });
        assert_eq!(global_engine().undo_stack_len(), 1);
        // Cross-app refusal must preserve stack entry (peek-before-pop)
        let cross = execute_undo_last_with_front_pid(true, None, Some(9999), now);
        assert!(!cross.executed);
        assert!(cross.detail.contains("refused cross-app undo"));
        assert_eq!(global_engine().undo_stack_len(), 1, "cross-app refusal must NOT pop entry");

        // Matching front PID succeeds under dry_run=true WITHOUT mutating live undo stack ([W20-01])
        let ok = execute_undo_last_with_front_pid(true, None, Some(1234), now);
        assert!(ok.executed);
        assert_eq!(global_engine().undo_stack_len(), 1);
        while global_engine().pop_undo().is_some() {}
    }

    #[test]
    fn test_w16_02_execute_teach_step_refuses_unanchored_preview() {
        let step = crate::overlay_draw::TeachStep {
            x: 100,
            y: 120,
            w: 80,
            h: 30,
            label: "Save".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("#3".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: Some("Save".into()),
            anchor_state: "unanchored_preview".into(),
            expected_app: None,
            coach_hint: None,
        };
        let _ = crate::overlay_draw::global_teach().start_steps(vec![step]);
        let err = execute_teach_step_now(true, None).expect_err("must fail closed on unanchored_preview");
        assert!(err.contains("unanchored_preview"), "got: {err}");
        let _ = crate::overlay_draw::global_teach().clear();
    }

    #[test]
    fn test_w16_03_speculative_clause_pipelining_safe_vs_destructive() {
        let engine = VoiceIntentEngine::new();
        engine.set_enabled(true);
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // 1. Safe leading clause dispatches on Partial; Final skips it and runs ONLY ClickTarget("Submit")
        let p = engine.evaluate_utterance_multi(true, "scroll down and then click...", &ctrl, &flag);
        assert_eq!(p.first(), Some(&Ok(VoiceIntent::Scroll(ScrollDir::Down))));

        let f = engine.evaluate_utterance_multi(false, "scroll down and then click Submit", &ctrl, &flag);
        assert_eq!(f, vec![Err("cooldown_dedup"), Ok(VoiceIntent::ClickTarget("Submit".into()))]);
        engine.on_final_utterance();

        // 2. [W18-01] Destructive leading clause ("close tab") must defer BOTH clauses on Partial
        // (zero out-of-order Scroll(Up) execution!) and execute both in order on Final.
        engine.reset_dedup();
        let p2 = engine.evaluate_utterance_multi(true, "close tab and then scroll up", &ctrl, &flag);
        assert_eq!(p2, vec![Err("deferred_until_final")], "must break on first deferred clause");
        let f2 = engine.evaluate_utterance_multi(false, "close tab and then scroll up", &ctrl, &flag);
        assert_eq!(
            f2,
            vec![Ok(VoiceIntent::CloseTab), Ok(VoiceIntent::Scroll(ScrollDir::Up))],
            "Final must execute CloseTab then Scroll(Up) in strict order"
        );
        engine.on_final_utterance();

        // 3. [W18-01] Filler-prefixed multi-clause utterance maps raw clause indices cleanly
        engine.reset_dedup();
        let p3 = engine.evaluate_utterance_multi(
            true,
            "um okay and then scroll down and then click Save",
            &ctrl,
            &flag,
        );
        assert_eq!(
            p3,
            vec![Ok(VoiceIntent::Scroll(ScrollDir::Down)), Err("awaiting_stable_target")],
            "filler clause 0 skipped while raw index 1 Scroll(Down) dispatches and raw index 2 breaks"
        );
        let f3 = engine.evaluate_utterance_multi(
            false,
            "um okay and then scroll down and then click Save",
            &ctrl,
            &flag,
        );
        assert_eq!(
            f3,
            vec![Err("cooldown_dedup"), Ok(VoiceIntent::ClickTarget("Save".into()))],
            "Final skips already-dispatched raw index 1 and executes raw index 2 ClickTarget(Save)"
        );
    }

    #[test]
    fn test_w18_02_teach_ocr_unanchored_rebind_with_window_and_execute() {
        let step = crate::overlay_draw::TeachStep {
            x: 100,
            y: 120,
            w: 80,
            h: 28,
            label: "Export".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("ocr:Export".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: Some("Export".into()),
            anchor_state: "unanchored_preview".into(),
            expected_app: None,
            coach_hint: None,
        };
        let _ = crate::overlay_draw::global_teach().start_steps(vec![step]);
        let rebound = crate::overlay_draw::global_teach()
            .rebind_active_target_with_window(
                "ocr:Export".into(),
                42,
                Some((210, 240, 90, 30)),
                Some(999),
                Some(77),
                Some((200, 200)),
            )
            .expect("rebind should succeed");
        assert_eq!(rebound.anchor_state, "tracked");
        assert_eq!(rebound.anchor_pid, Some(999));
        assert_eq!(rebound.anchor_window_id, Some(77));
        assert_eq!(rebound.anchor_win_origin, Some((200, 200)));
        assert_eq!((rebound.x, rebound.y), (210, 240));
        let (detail, _) = execute_teach_step_now(true, None)
            .expect("tracked rebound OCR step must pass execute_teach_step_now");
        assert!(detail.contains("Export"), "got: {detail}");
        let _ = crate::overlay_draw::global_teach().clear();
    }

    static GLOBAL_UNDO_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_w18_03_multi_step_voice_undo_and_cross_app_peek_fail_closed() {
        let _undo_guard = GLOBAL_UNDO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(parse_voice_intent("undo last 2 actions"), Some(VoiceIntent::UndoLastVoiceCount(2)));
        assert_eq!(parse_voice_intent("undo last three actions"), Some(VoiceIntent::UndoLastVoiceCount(3)));
        assert_eq!(parse_voice_intent("undo last 1 action"), Some(VoiceIntent::UndoLastVoice));

        while global_engine().pop_undo().is_some() {}
        let now = now_unix_ms();
        // Bottom entry belongs to pid 2222; top two belong to pid 1111
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll up".into(),
            rollback: VoiceUndoAction::ScrollInverse { dir: ScrollDir::Down },
            target_pid: Some(2222),
            created_at_ms: now,
        });
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll down".into(),
            rollback: VoiceUndoAction::ScrollInverse { dir: ScrollDir::Up },
            target_pid: Some(1111),
            created_at_ms: now,
        });
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "paste".into(),
            rollback: VoiceUndoAction::ShortcutUndo,
            target_pid: Some(1111),
            created_at_ms: now,
        });

        // Ask to undo last 3 while front_pid == 1111 (dry_run=true): must simulate top 2, stop
        // fail-closed before pid 2222, and leave all 3 entries intact on the stack (`[W20-01]`)!
        let res = execute_undo_multi_with_front_pid(3, true, None, Some(1111), now);
        assert!(res.executed);
        assert!(res.detail.contains("undid 2/3"), "got: {}", res.detail);
        assert_eq!(
            global_engine().undo_stack_len(),
            3,
            "dry_run=true must not mutate the live voice undo stack"
        );
        while global_engine().pop_undo().is_some() {}
    }


    #[test]
    fn test_w20_01_expected_app_strict_stem_and_fail_closed() {
        assert!(expected_app_matches("Code", "Visual Studio Code"));
        assert!(expected_app_matches("code.exe", "Code"));
        assert!(expected_app_matches("Safari.app", "safari"));
        assert!(!expected_app_matches("Code", "Xcode"), "Code must NOT match Xcode");
        assert!(!expected_app_matches("Mail", "Gmail"), "Mail must NOT match Gmail");
        assert!(verify_expected_app_frontmost("Code", "Save", None, false).is_err());
        assert!(verify_expected_app_frontmost("Code", "Save", None, true).is_ok());
        assert!(verify_expected_app_frontmost("Code", "Save", Some("Xcode"), false).is_err());
        assert!(verify_expected_app_frontmost("Code", "Save", Some("Visual Studio Code"), false).is_ok());
    }

    #[test]
    fn test_w20_01_speculative_single_clause_and_trailing_delim_no_double_exec() {
        let eng = VoiceIntentEngine::new();
        eng.set_enabled(true);
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // Single-clause partial dispatched -> simulate >800ms cooldown expiry -> Final must NOT double-execute
        let p1 = eng.evaluate_utterance_multi(true, "scroll down", &ctrl, &flag);
        assert_eq!(p1, vec![Ok(VoiceIntent::Scroll(ScrollDir::Down))]);
        eng.reset_dedup(); // simulate >800ms gap
        let f1 = eng.evaluate_utterance_multi(false, "scroll down", &ctrl, &flag);
        assert_eq!(f1, vec![Err("cooldown_dedup")]);
        eng.on_final_utterance();

        // Delimiter-terminated trailing clause on partial -> Final after >800ms must NOT double-execute
        let p2 = eng.evaluate_utterance_multi(true, "scroll down and then scroll up.", &ctrl, &flag);
        assert_eq!(
            p2,
            vec![
                Ok(VoiceIntent::Scroll(ScrollDir::Down)),
                Ok(VoiceIntent::Scroll(ScrollDir::Up)),
            ]
        );
        eng.reset_dedup();
        let f2 = eng.evaluate_utterance_multi(false, "scroll down and then scroll up.", &ctrl, &flag);
        assert_eq!(f2, vec![Err("cooldown_dedup"), Err("cooldown_dedup")]);
        eng.on_final_utterance();
    }

    #[test]
    fn test_w20_01_dry_run_zero_mutations_on_undo_and_teach() {
        let _undo_guard = GLOBAL_UNDO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        while global_engine().pop_undo().is_some() {}
        let now = now_unix_ms();
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "paste".into(),
            rollback: VoiceUndoAction::ShortcutUndo,
            target_pid: Some(7777),
            created_at_ms: now,
        });
        let before_undo_len = global_engine().undo_stack_len();
        let res = execute_undo_last_with_front_pid(true, None, Some(7777), now);
        assert!(res.executed);
        assert_eq!(global_engine().undo_stack_len(), before_undo_len, "dry_run undo must not pop");

        let s1 = crate::overlay_draw::TeachStep {
            x: 10,
            y: 10,
            w: 40,
            h: 20,
            label: "Step One".into(),
            step_num: 1,
            total_steps: 2,
            target_ref: Some("explicit".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        };
        let mut s2 = s1.clone();
        s2.label = "Step Two".into();
        s2.step_num = 2;
        let _ = crate::overlay_draw::global_teach().start_steps(vec![s1, s2]);
        let before_exec = global_engine().executed_count();
        let tr = execute_intent(&VoiceIntent::DoTeachStep, true, None);
        assert!(tr.executed);
        assert_eq!(
            crate::overlay_draw::global_teach().status().current_index,
            0,
            "dry_run DoTeachStep must not advance teach step index"
        );
        assert_eq!(
            global_engine().executed_count(),
            before_exec,
            "dry_run DoTeachStep must not increment executed_count"
        );
        let _ = crate::overlay_draw::global_teach().clear();
        while global_engine().pop_undo().is_some() {}
    }

    #[test]
    fn test_w20_03_unified_chronological_undo_timeline_dry_run() {
        let _undo_guard = GLOBAL_UNDO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        while global_engine().pop_undo().is_some() {}
        crate::action_journal::global_journal().clear();

        let now = now_unix_ms();
        // VoiceUndo entry created BEFORE ActionJournal entry
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll down".into(),
            rollback: VoiceUndoAction::ScrollInverse { dir: ScrollDir::Up },
            target_pid: Some(1111),
            created_at_ms: now.saturating_sub(500),
        });
        let j_entry = crate::action_journal::global_journal().record(
            "Type",
            "Notes",
            crate::action_journal::ReversibleOp::TextReplace {
                before: "a".into(),
                after: "ab".into(),
            },
        );
        assert!(j_entry.timestamp_ms >= now.saturating_sub(500));

        let res = execute_undo_multi_with_front_pid(2, true, None, Some(1111), now + 500);
        assert!(res.executed);
        assert!(res.detail.contains("undid 2/2"), "got: {}", res.detail);
        let j_pos = res.detail.find("dry_run:journal").expect("journal entry must appear");
        let v_pos = res.detail.find("dry_run:undo").expect("voice entry must appear");
        assert!(j_pos < v_pos, "newer ActionJournal entry must unwind before older VoiceUndo: {}", res.detail);
        // Zero mutations under dry_run
        assert_eq!(crate::action_journal::global_journal().len(), 1);
        assert_eq!(global_engine().undo_stack_len(), 1);

        crate::action_journal::global_journal().clear();
        while global_engine().pop_undo().is_some() {}
    }

    #[test]
    fn test_w22_01_undo_last_voice_chronological_and_stale_journal_refusal() {
        let _guard = GLOBAL_UNDO_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::action_journal::global_journal().clear();
        while global_engine().pop_undo().is_some() {}

        // Push an ActionJournal entry first (older), then a newer VoiceUndo entry
        let j_entry = crate::action_journal::global_journal().record(
            "Type",
            "Notes",
            crate::action_journal::ReversibleOp::TextReplace {
                before: "hello".into(),
                after: "world".into(),
            },
        );
        let newer_ms = j_entry.timestamp_ms.saturating_add(50);
        global_engine().push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "scroll down".into(),
            rollback: VoiceUndoAction::ScrollInverse { dir: ScrollDir::Up },
            created_at_ms: newer_ms,
            target_pid: None,
        });

        // Single-step UndoLastVoice (via execute_undo_multi(1)) must pick the NEWER VoiceUndo entry first!
        let r1 = execute_intent(&VoiceIntent::UndoLastVoice, true, None);
        assert!(r1.executed, "expected undo dry_run to execute: {}", r1.detail);
        assert!(
            r1.detail.contains("dry_run:undo 'scroll down'"),
            "UndoLastVoice must unwind newer VoiceUndo before older ActionJournal: {}",
            r1.detail
        );

        // Stale journal entry (> MAX_UNDO_AGE_MS old) must be refused
        while global_engine().pop_undo().is_some() {}
        let future_now = j_entry.timestamp_ms.saturating_add(MAX_UNDO_AGE_MS + 5_000);
        let r_stale = execute_undo_multi_with_front_pid(1, true, None, None, future_now);
        assert!(!r_stale.executed, "stale journal entry must be refused");
        assert!(
            r_stale.detail.contains("refused stale journal entry"),
            "unexpected detail: {}",
            r_stale.detail
        );
        crate::action_journal::global_journal().clear();
    }

    #[test]
    fn test_w22_01_revised_partial_scroll_does_not_double_execute_on_final() {
        let eng = VoiceIntentEngine::new();
        eng.set_enabled(true);
        let ctrl = AgentControl::new("mac");
        let flag = AbortFlag::new();

        // 1. Partial "scroll down" dispatches speculatively at raw_idx=0
        let p1 = eng.evaluate_utterance_multi(true, "scroll down", &ctrl, &flag);
        assert_eq!(p1.len(), 1);
        assert!(p1[0].is_ok(), "first partial should dispatch");

        // 2. Simulate >800ms elapsing (clear time-based dedup window while keeping speculative clause state)
        eng.recent_fired.lock().unwrap().clear();

        // 3. Final arrives with speech revision "scroll down please" (same action_descriptor)
        let f1 = eng.evaluate_utterance_multi(false, "scroll down please", &ctrl, &flag);
        assert_eq!(f1.len(), 1);
        assert_eq!(
            f1[0],
            Err("cooldown_dedup"),
            "revised final with identical action_descriptor must not double-execute"
        );
    }

    #[test]
    fn test_w24_01_pop_undo_if_seq_matches_closes_toctou_race() {
        let eng = VoiceIntentEngine::new();
        eng.push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "first".into(),
            rollback: VoiceUndoAction::NoteOnly { note: "a".into() },
            target_pid: Some(100),
            created_at_ms: 1000,
        });
        let peeked = eng.peek_undo().expect("first entry");
        assert!(peeked.seq >= 1);

        // Concurrent push changes stack head before pop
        eng.push_undo(VoiceUndoEntry {
            seq: 0,
            intent_label: "second".into(),
            rollback: VoiceUndoAction::NoteOnly { note: "b".into() },
            target_pid: Some(200),
            created_at_ms: 2000,
        });
        assert!(
            eng.pop_undo_if_seq_matches(peeked.seq).is_none(),
            "stale seq must refuse pop when stack head changed concurrently"
        );
        let head = eng.peek_undo().expect("second entry still intact");
        assert_eq!(head.intent_label, "second");
        let popped = eng.pop_undo_if_seq_matches(head.seq).expect("matching seq pops");
        assert_eq!(popped.intent_label, "second");
    }


    #[test]
    fn test_w28_02_kde_focus_routes_through_refocus_pid_and_verify() {
        let src = include_str!("voice_intent.rs");
        assert!(src.contains(r#""getwindowpid""#));
        assert!(src.contains(r#""--classname""#));
        assert!(src.contains("refocus_pid_and_verify(pid)?;"));
    }

}

#[cfg(test)]
mod w29_voice_undo_tests {
    #[test]
    fn test_w29_01_voice_undo_uses_peek_last_undoable() {
        let src = include_str!("voice_intent.rs");
        assert!(
            src.contains("crate::action_journal::global_journal().peek_last_undoable()"),
            "execute_voice_undo_n must call peek_last_undoable() so Observed rows never break rewind"
        );
        let j = crate::action_journal::ActionJournal::new();
        let undoable = j.record(
            "Type",
            "Notes",
            crate::action_journal::ReversibleOp::TextReplace {
                before: "old".into(),
                after: "new".into(),
            },
        );
        let _obs = j.record(
            "Click",
            "Notes",
            crate::action_journal::ReversibleOp::Observed {
                summary: "Save".into(),
                args: Some(serde_json::json!({"label": "Save"})),
            },
        );
        let peeked = j.peek_last_undoable().expect("must find undoable entry beneath Observed");
        assert_eq!(peeked.seq, undoable.seq);
        let res = j.rewind_if_seq_matches_with(peeked.seq, |_| Ok("rewound".into()));
        assert_eq!(res.as_deref(), Ok("rewound"));
    }

#[test]
    fn test_w30_02_is_kde_session_matches_xdg_current_desktop() {
        use super::is_kde_session_from_env;
        assert!(is_kde_session_from_env(Some("true"), None));
        assert!(is_kde_session_from_env(None, Some("KDE")));
        assert!(is_kde_session_from_env(None, Some("ubuntu:kde:plasma")));
        assert!(!is_kde_session_from_env(None, Some("GNOME")));
        assert!(!is_kde_session_from_env(Some("   "), Some("Hyprland")));
    }
}
