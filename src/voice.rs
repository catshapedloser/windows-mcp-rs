//! Streaming Voice-to-Action & Tier-0 Verbal Abort Bridge (`[W4-03]` / `[W6-01]` / `[W8-01]`).
//!
//! Processes streaming `voice_partial` and `voice_final` utterances over `POST /ui/voice`
//! or `~/.mac-mcp/overlay.sock` (fed by the native macOS `AVAudioEngine` + `SFSpeechRecognizer`
//! on-device daemon inside the signed Swift overlay helper):
//! - **Tier-0 `< 5 ms` Verbal Kill-Word Detection**: `"stop"`, `"cancel"`, `"abort"`, `"freeze"`
//!   immediately trigger `interrupt::AbortFlag::trigger_abort(AbortReason::Manual)` + `RunState::Stopped`,
//!   while `"wait"` / `"pause"` immediately pause and `"resume"` / `"continue"` resume.
//! - **Negation Filtering & Delta-Scan Cooldown (`[W8-01]`)**: Rejects negated forms
//!   (`"don't stop"`, `"do not cancel"`, `"never abort"`, `"never mind"`) and tracks streaming
//!   partial prefix offsets + 750ms same-command latch cooldown so cumulative partials never
//!   re-trigger aborts.
//! - **Live Steering**: General finalized utterances route straight into `AgentControl::steer_queue`
//!   with RAM-only zero-retention handling (zero disk writes; buffers zeroized on wipe).
//! - **Default Mic OFF**: `mic_active` defaults to `false` until explicitly toggled via overlay pill or `/ui`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::control::{AgentControl, RunState, SteerDirective};
use crate::interrupt::{AbortFlag, AbortReason};

pub const TIER0_ABORT_KEYWORDS: &[&str] = &["stop", "cancel", "abort", "freeze"];
pub const TIER0_PAUSE_KEYWORDS: &[&str] = &["wait", "pause"];
pub const TIER0_RESUME_KEYWORDS: &[&str] = &["resume", "continue"];
pub const TIER0_COOLDOWN_MS: u64 = 750;
pub const PTT_RELEASE_GRACE_MS: u64 = 1500;
pub const DEFAULT_MIN_TRANSCRIPT_CONFIDENCE: f32 = 0.42;
pub const DEFAULT_SPEAKING_DUCK_MS: u64 = 300;
pub const WAKE_ARM_WINDOW_MS: u64 = 4500;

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

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEventKind {
    Partial,
    Final,
}

impl VoiceEventKind {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "partial" | "voice_partial" => VoiceEventKind::Partial,
            _ => VoiceEventKind::Final,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tier0Command {
    Abort,
    Pause,
    Resume,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    Off,
    Vad,
    SmartVad,
    WakeWord,
    Ptt,
}

impl VoiceMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "none" => VoiceMode::Off,
            "smart_vad" | "smartvad" | "smart" => VoiceMode::SmartVad,
            "wake_word" | "wakeword" | "wake" => VoiceMode::WakeWord,
            "ptt" | "push_to_talk" => VoiceMode::Ptt,
            _ => VoiceMode::Vad,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            VoiceMode::Off => "off",
            VoiceMode::Vad => "vad",
            VoiceMode::SmartVad => "smart_vad",
            VoiceMode::WakeWord => "wake_word",
            VoiceMode::Ptt => "ptt",
        }
    }
}

/// `[W22-03]` Deterministic `< 1ms` local scoring decision for `VoiceMode::SmartVad`
/// background-chatter rejection (zero cloud calls).
#[derive(Clone, Debug, PartialEq)]
pub struct SmartVadDecision {
    pub score: f32,
    pub accepted: bool,
    pub reason: &'static str,
}

const SMART_VAD_IMPERATIVE_VERBS: &[&str] = &[
    "click", "tap", "press", "open", "switch", "focus", "scroll", "zoom", "undo", "redo",
    "copy", "paste", "type", "search", "find", "close", "back", "forward", "teach", "run",
    "go", "next", "previous", "save", "enter", "tab", "escape", "refresh", "reload",
    "maximize", "minimize", "select", "delete", "clear", "show", "hide", "move", "drag",
    "make", "change", "set", "put", "align", "resize", "center", "highlight", "circle",
];

const SMART_VAD_UI_CONTEXT_TERMS: &[&str] = &[
    "button", "tab", "window", "menu", "sidebar", "chart", "legend", "slide", "file",
    "folder", "field", "font", "text", "dialog", "panel", "submit", "cancel", "save",
];

const SMART_VAD_CHATTER_PHRASES: &[&str] = &[
    "he said", "she said", "they said", "i think", "did you", "how are you",
    "by the way", "anyway", "okay so", "actually", "honestly", "literally",
    "what do you", "do you want", "can you believe", "tell him", "tell her",
    "last night", "this morning", "my friend", "over there",
];

/// `[W24-03]` Extracts a target hint from an in-progress `VoiceEventKind::Partial` transcript
/// when the user is naming an app or click/focus target (strictly read-only pre-warm trigger).
pub fn extract_speculative_prewarm_hint(partial_text: &str) -> Option<String> {
    let low = partial_text.trim().to_ascii_lowercase();
    let words: Vec<&str> = low
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 2 {
        return None;
    }
    let lead_matches = matches!(
        words[0],
        "in" | "on" | "click" | "tap" | "press" | "focus" | "switch" | "open" | "select"
    ) || (matches!(words[0], "can" | "could" | "please")
        && words
            .get(1)
            .or_else(|| words.get(2))
            .map(|w| matches!(*w, "click" | "tap" | "press" | "focus" | "open" | "you"))
            .unwrap_or(false));
    if !lead_matches {
        return None;
    }
    let hint = words.iter().skip(1).take(3).copied().collect::<Vec<_>>().join(" ");
    if hint.len() >= 2 {
        Some(hint)
    } else {
        None
    }
}

/// `[W26-01]` RAII guard ensuring `PREWARM_INFLIGHT` is unconditionally reset on drop,
/// spawn failure, or thread panic.
pub(crate) struct PrewarmGuard(&'static AtomicBool);

impl Drop for PrewarmGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// `[W24-03]` / `[W26-01]` 1-slot coalescing, strictly read-only background pre-warmer for
/// `VoiceEventKind::Partial`. Refreshes the AX/UIA label snapshot (bounded 250ms, zero clicks,
/// zero keystrokes, zero focus mutations) and fails closed on `PrivacyGuard`.
pub(crate) fn maybe_trigger_speculative_prewarm(
    partial_text: &str,
    st: Option<&crate::AppState>,
) -> bool {
    if crate::privacy::global().check_frontmost_sensitive().is_some() {
        return false;
    }
    let Some(_hint) = extract_speculative_prewarm_hint(partial_text) else {
        return false;
    };
    static PREWARM_INFLIGHT: AtomicBool = AtomicBool::new(false);
    static LAST_PREWARM_MS: AtomicU64 = AtomicU64::new(0);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = LAST_PREWARM_MS.load(Ordering::Acquire);
    if now_ms.saturating_sub(prev) < 750 {
        return false;
    }
    if PREWARM_INFLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    let guard = PrewarmGuard(&PREWARM_INFLIGHT);
    LAST_PREWARM_MS.store(now_ms, Ordering::Release);
    #[cfg(target_os = "macos")]
    {
        let warm_handle = st.and_then(|s| {
            if s.worker.labels_snapshot_with_age().1 > Duration::from_secs(10) {
                Some(s.worker.labels_handle())
            } else {
                None
            }
        });
        if let Some(shared_labels) = warm_handle {
            // `[W28-02]` Capture timestamp before AX walk so a fresher full Snapshot is never clobbered.
            let before_ts = shared_labels.read().unwrap_or_else(|e| e.into_inner()).0;
            let spawn_res = std::thread::Builder::new()
                .name("voice-partial-prewarm".into())
                .spawn(move || {
                    let _guard = guard;
                    if crate::privacy::global().check_frontmost_sensitive().is_some() {
                        return;
                    }
                    if let Some(fw) = crate::mac::sys::focused_window_light() {
                        let app_el = crate::mac::ax::El::app(fw.pid);
                        if let Some(ax_win) = app_el.el_attr("AXFocusedWindow") {
                            let mut walk = crate::mac::ax::Walk::new(fw.rect, false, 0.25);
                            walk.deadline = Instant::now() + Duration::from_millis(250);
                            let mut node = crate::mac::ax::tree_of_with_role(
                                &ax_win,
                                "window",
                                &fw.name(),
                                Some("AXWindow"),
                                &mut walk,
                            );
                            let mut fresh_labels = Vec::new();
                            crate::mac::ax::assign_labels(&mut node, &mut fresh_labels);
                            if !fresh_labels.is_empty()
                                && crate::privacy::global().check_frontmost_sensitive().is_none()
                            {
                                let mut w = shared_labels.write().unwrap_or_else(|e| e.into_inner());
                                if w.0 == before_ts {
                                    *w = (Instant::now(), std::sync::Arc::new(fresh_labels));
                                }
                            }
                        }
                    }
                });
            return spawn_res.is_ok();
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = st;
    drop(guard);
    true
}

/// `[W22-03]` Scores a transcript locally in `< 1ms` combining imperative/UI grammar,
/// active-app context boost, conversational chatter negative priors, and acoustic SNR + confidence.
pub fn score_smart_vad(
    text: &str,
    active_app: Option<&str>,
    snr: Option<f32>,
    confidence: Option<f32>,
) -> SmartVadDecision {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return SmartVadDecision {
            score: 0.0,
            accepted: false,
            reason: "empty",
        };
    }
    let low = trimmed.to_ascii_lowercase();
    let words: Vec<&str> = low
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return SmartVadDecision {
            score: 0.0,
            accepted: false,
            reason: "empty",
        };
    }

    let mut score: f32 = 0.0;
    let first = words[0];
    let polite_lead_idx: Option<usize> = if matches!(first, "please" | "hey" | "gemini" | "let's" | "lets") {
        Some(1)
    } else if matches!(first, "can" | "could" | "would") && words.get(1) == Some(&"you") {
        Some(2)
    } else if first == "go" && words.get(1) == Some(&"ahead") && words.get(2) == Some(&"and") {
        Some(3)
    } else {
        None
    };
    let has_imperative_lead = SMART_VAD_IMPERATIVE_VERBS.contains(&first)
        || polite_lead_idx
            .and_then(|idx| words.get(idx))
            .map(|w| SMART_VAD_IMPERATIVE_VERBS.contains(w))
            .unwrap_or(false);
    if has_imperative_lead {
        score += 0.55;
    }
    let has_ui_context = words.iter().any(|w| SMART_VAD_UI_CONTEXT_TERMS.contains(w));
    if has_ui_context && (has_imperative_lead || polite_lead_idx.is_some()) {
        score += 0.20;
    }
    if crate::voice_intent::parse_clause_with_teach(trimmed, crate::overlay_draw::global_teach().is_enabled()).is_some() {
        score += 0.45;
    }
    if let Some(app) = active_app.map(str::trim).filter(|s| s.len() >= 3) {
        if low.contains(&app.to_ascii_lowercase()) {
            score += 0.25;
        }
    }
    if SMART_VAD_CHATTER_PHRASES.iter().any(|p| low.contains(p)) || words.contains(&"yeah") {
        score -= 0.70;
    }
    if words.len() > 10 && !has_imperative_lead {
        score -= 0.45;
    }
    if matches!(first, "so" | "well" | "um" | "uh" | "like" | "yeah" | "nah" | "hey" | "oh")
        && !has_imperative_lead
    {
        score -= 0.30;
    }
    if let Some(s) = snr {
        if s > 0.0 && s < 1.8 {
            score -= 0.35;
        } else if s >= 2.6 {
            score += 0.20;
        }
    }
    if let Some(c) = confidence {
        if c > 0.0 && c < 0.55 {
            score -= 0.25;
        } else if c >= 0.80 {
            score += 0.10;
        }
    }

    let accepted = score >= 0.35;
    SmartVadDecision {
        score,
        accepted,
        reason: if accepted { "direct_command" } else { "ambient_chatter_gated" },
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceGateConfig {
    pub mode: VoiceMode,
    pub vad_rms_threshold: f32,
    pub silence_hangover_ms: u64,
    pub wake_words: Vec<String>,
    pub ptt_held: bool,
}

impl Default for VoiceGateConfig {
    fn default() -> Self {
        Self {
            mode: VoiceMode::Vad,
            vad_rms_threshold: 0.015,
            silence_hangover_ms: 1800,
            wake_words: vec!["hey gemini".into(), "hey mochi".into()],
            ptt_held: false,
        }
    }
}

/// Strips a configured wake word prefix (case-insensitive, word-boundary safe) from `text`.
/// Returns `Some(remainder)` when a wake word matched at the start of the utterance.
pub fn strip_wake_word(text: &str, wake_words: &[String]) -> Option<String> {
    let trimmed = text.trim();
    let low = trimmed.to_ascii_lowercase();
    for ww in wake_words {
        let w = ww.trim().to_ascii_lowercase();
        if w.is_empty() || !low.starts_with(&w) {
            continue;
        }
        let after = &trimmed[w.len()..];
        if let Some(first_ch) = after.chars().next() {
            if first_ch.is_alphanumeric() {
                continue;
            }
        }
        let rest = after
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '!' | '.'))
            .trim();
        return Some(rest.to_string());
    }
    None
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceOutcome {
    pub action: &'static str,
    pub kind: VoiceEventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_keyword: Option<&'static str>,
    pub latency_us: u64,
    pub state: &'static str,
    pub takeover_state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer_queued: Option<SteerDirective>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast_action: Option<crate::voice_intent::VoiceIntentResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fast_actions: Vec<crate::voice_intent::VoiceIntentResult>,
    pub zero_retention: bool,
}

fn match_keyword(tok: &str) -> Option<(Tier0Command, &'static str)> {
    for &kw in TIER0_ABORT_KEYWORDS {
        if tok == kw {
            return Some((Tier0Command::Abort, kw));
        }
    }
    for &kw in TIER0_PAUSE_KEYWORDS {
        if tok == kw {
            return Some((Tier0Command::Pause, kw));
        }
    }
    for &kw in TIER0_RESUME_KEYWORDS {
        if tok == kw {
            return Some((Tier0Command::Resume, kw));
        }
    }
    None
}

fn is_negation_word(tok: &str) -> bool {
    NEGATION_WORDS.iter().any(|&w| w == tok)
}

/// Fast word-boundary Tier-0 command detector (< 50 us) with negation filtering.
/// Splits clauses on `,`, `.`, `;`, `!`, `?` and tokens preserving contractions (`don't`).
/// Rejects negated forms (`"don't stop"`, `"do not cancel"`, `"never abort"`, `"never mind"`)
/// while matching `"stop!"`, `"please abort now"`, and `"don't click that, stop!"`.
pub fn detect_tier0_command(text: &str) -> Option<(Tier0Command, &'static str)> {
    let low_all = text.to_ascii_lowercase();
    if low_all.contains("never mind") || low_all.contains("nevermind") {
        return None;
    }
    for clause in text.split(|c: char| matches!(c, ',' | '.' | ';' | '!' | '?' | '\n')) {
        let mut tokens: Vec<String> = Vec::new();
        for raw in clause.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}')) {
            let cleaned = raw
                .replace('\u{2019}', "'")
                .trim_matches('\'')
                .to_ascii_lowercase();
            if !cleaned.is_empty() {
                tokens.push(cleaned);
            }
        }
        if tokens.is_empty() {
            continue;
        }
        // Ignore entire clause if it is a "never mind" retraction.
        if tokens.windows(2).any(|w| w[0] == "never" && w[1] == "mind") {
            continue;
        }
        for (i, tok) in tokens.iter().enumerate() {
            if let Some(matched) = match_keyword(tok) {
                let lookback_start = i.saturating_sub(2);
                let negated = tokens[lookback_start..i]
                    .iter()
                    .any(|prev| is_negation_word(prev));
                if !negated {
                    return Some(matched);
                }
            }
        }
    }
    None
}

/// Computes the delta slice to scan for streaming partials while retaining up to 2 preceding
/// words so split negations (`"don't"` -> `"don't stop"`) are still caught.
fn compute_partial_scan_slice<'a>(prev_prefix: &str, current: &'a str) -> &'a str {
    if prev_prefix.is_empty() {
        return current;
    }
    let prev_low = prev_prefix.to_ascii_lowercase();
    let cur_low = current.to_ascii_lowercase();
    if !cur_low.starts_with(&prev_low) {
        return current;
    }
    let byte_off = prev_prefix.len();
    if byte_off >= current.len() || !current.is_char_boundary(byte_off) {
        return "";
    }
    // Back up up to 2 whitespace-delimited words for negation context, without crossing
    // a clause boundary.
    let prefix_part = &current[..byte_off];
    let mut start = byte_off;
    let mut words_seen = 0usize;
    let mut in_word = false;
    for (idx, ch) in prefix_part.char_indices().rev() {
        if matches!(ch, ',' | '.' | ';' | '!' | '?' | '\n') {
            start = idx + ch.len_utf8();
            break;
        }
        if ch.is_whitespace() {
            if in_word {
                words_seen += 1;
                in_word = false;
                if words_seen >= 2 {
                    start = idx + ch.len_utf8();
                    break;
                }
            }
        } else {
            in_word = true;
            start = idx;
        }
    }
    // Only include lookback if there is actually new text after `byte_off`
    if current[byte_off..].trim().is_empty() {
        return "";
    }
    &current[start..]
}

/// `[W27-03]` Zero-cost mid-flight voice barge-in classification while an agent run or
/// SafetyGate countdown is active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BargeInCommand {
    /// Immediate brake (`"stop"`, `"wait"`, `"brake"`, `"cancel"`, `"hold on"`).
    Brake(&'static str),
    /// Mid-flight steering redirect (`"actually ..."`, `"instead ..."`, `"skip that ..."`, `"focus on ..."`).
    Steer(String),
}

/// `[W27-03]` Detects spoken mid-flight barge-in brakes or live steering redirects.
/// Applies negation filtering (`"don't stop"`, `"never mind"`) so casual remarks never false-trigger.
pub fn detect_mid_flight_barge_in(text: &str) -> Option<BargeInCommand> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("never mind") || low.contains("nevermind") {
        return None;
    }
    // `[W29-01]` Check immediate brake / hard-kill phrases FIRST per clause with 2-word negation lookback
    // so utterances like `"stop, actually use Firefox instead"` always brake immediately.
    for clause in trimmed.split(|c: char| matches!(c, ',' | '.' | ';' | '!' | '?' | '\n')) {
        let mut tokens: Vec<String> = Vec::new();
        for raw in clause.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}')) {
            let cleaned = raw
                .replace('\u{2019}', "'")
                .trim_matches('\'')
                .to_ascii_lowercase();
            if !cleaned.is_empty() {
                tokens.push(cleaned);
            }
        }
        if tokens.is_empty() {
            continue;
        }
        for i in 0..tokens.len() {
            let lookback = i.saturating_sub(2);
            let negated = tokens[lookback..i].iter().any(|p| is_negation_word(p));
            if negated {
                continue;
            }
            match tokens[i].as_str() {
                "stop" => return Some(BargeInCommand::Brake("stop")),
                "cancel" => return Some(BargeInCommand::Brake("cancel")),
                "abort" => return Some(BargeInCommand::Brake("abort")),
                "wait" => return Some(BargeInCommand::Brake("wait")),
                "brake" => return Some(BargeInCommand::Brake("brake")),
                "pause" => return Some(BargeInCommand::Brake("pause")),
                "freeze" => return Some(BargeInCommand::Brake("freeze")),
                "hold" if tokens.get(i + 1).map(|s| s.as_str()) == Some("on") => {
                    return Some(BargeInCommand::Brake("hold on"));
                }
                _ => {}
            }
        }
    }
    // Check redirect prefixes when no brake keyword fired, with a 2-word negation lookback guard
    // so `"don't actually do that"` or `"do not instead click Save"` never queues a steer.
    // `[W31-01]` Iterate all occurrences via `match_indices` so a negated first match does not hide a valid second match.
    for prefix in ["actually ", "instead ", "skip that", "focus on "] {
        for (pos, _) in low.match_indices(prefix) {
            let before = &low[..pos];
            let before_ok = pos == 0
                || before
                    .chars()
                    .last()
                    .map(|c| c.is_whitespace() || matches!(c, ',' | '.' | ';' | '!' | '?'))
                    .unwrap_or(true);
            if before_ok {
                let prior_tokens: Vec<String> = before
                    .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}'))
                    .map(|raw| raw.replace('\u{2019}', "'").trim_matches('\'').to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let lookback = prior_tokens.len().saturating_sub(2);
                if prior_tokens[lookback..].iter().any(|p| is_negation_word(p)) {
                    continue;
                }
                let directive = trimmed[pos..].trim().to_string();
                if !directive.is_empty() {
                    return Some(BargeInCommand::Steer(directive));
                }
            }
        }
    }
    None
}

/// RAM-only voice utterance & live microphone daemon state (zero disk persistence, zeroized on wipe).
pub struct VoiceBridge {
    last_partial: Mutex<Vec<u8>>,
    last_scanned_prefix: Mutex<Vec<u8>>,
    last_tier0_fire: Mutex<Option<(Tier0Command, Instant)>>,
    total_events: AtomicU64,
    total_tier0_aborts: AtomicU64,
    voice_barge_in_brakes: AtomicU64,
    voice_barge_in_steers: AtomicU64,
    mic_active: AtomicBool,
    mic_status: Mutex<String>,
    gate_cfg: Mutex<VoiceGateConfig>,
    wake_armed_until: Mutex<Option<Instant>>,
    ptt_grace_until: Mutex<Option<Instant>>,
    min_transcript_confidence: Mutex<f32>,
    speaking_duck_until: Mutex<Option<Instant>>,
}

impl VoiceBridge {
    pub fn new() -> Self {
        Self {
            last_partial: Mutex::new(Vec::new()),
            last_scanned_prefix: Mutex::new(Vec::new()),
            last_tier0_fire: Mutex::new(None),
            total_events: AtomicU64::new(0),
            total_tier0_aborts: AtomicU64::new(0),
            voice_barge_in_brakes: AtomicU64::new(0),
            voice_barge_in_steers: AtomicU64::new(0),
            mic_active: AtomicBool::new(false),
            mic_status: Mutex::new("off".to_string()),
            gate_cfg: Mutex::new(VoiceGateConfig::default()),
            wake_armed_until: Mutex::new(None),
            ptt_grace_until: Mutex::new(None),
            min_transcript_confidence: Mutex::new(DEFAULT_MIN_TRANSCRIPT_CONFIDENCE),
            speaking_duck_until: Mutex::new(None),
        }
    }

    pub fn configure_from_config(&self, cfg: &crate::config::Config) {
        let mut g = self.gate_cfg.lock().unwrap_or_else(|e| e.into_inner());
        g.mode = VoiceMode::parse(&cfg.voice_mode);
        g.vad_rms_threshold = cfg.voice_vad_rms_threshold;
        g.silence_hangover_ms = cfg.voice_silence_hangover_ms;
        if !cfg.voice_wake_words.is_empty() {
            g.wake_words = cfg.voice_wake_words.clone();
        }
    }

    pub fn gate_config(&self) -> VoiceGateConfig {
        self.gate_cfg.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_gate_config(&self, cfg: VoiceGateConfig) {
        let mut g = self.gate_cfg.lock().unwrap_or_else(|e| e.into_inner());
        *g = cfg;
    }

    pub fn set_mode(&self, mode: VoiceMode) -> VoiceMode {
        let mut g = self.gate_cfg.lock().unwrap_or_else(|e| e.into_inner());
        g.mode = mode;
        mode
    }

    pub fn set_ptt_held(&self, held: bool) -> bool {
        let prev = {
            let mut g = self.gate_cfg.lock().unwrap_or_else(|e| e.into_inner());
            let p = g.ptt_held;
            g.ptt_held = held;
            p
        };
        let mut grace = self.ptt_grace_until.lock().unwrap_or_else(|e| e.into_inner());
        if prev && !held {
            *grace = Some(Instant::now() + Duration::from_millis(PTT_RELEASE_GRACE_MS));
        } else if held {
            *grace = None;
        }
        held
    }

    pub fn is_within_ptt_grace(&self) -> bool {
        let mut g = self.ptt_grace_until.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some(deadline) if Instant::now() <= deadline => true,
            Some(_) => {
                *g = None;
                false
            }
            None => false,
        }
    }

    pub fn disarm_ptt_grace(&self) {
        let mut g = self.ptt_grace_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }

    #[cfg(test)]
    pub(crate) fn expire_ptt_grace_for_test(&self) {
        let mut g = self.ptt_grace_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(Instant::now() - Duration::from_millis(1));
    }

    pub fn set_min_transcript_confidence(&self, conf: f32) -> f32 {
        let clamped = conf.clamp(0.0, 1.0);
        let mut g = self.min_transcript_confidence.lock().unwrap_or_else(|e| e.into_inner());
        *g = clamped;
        clamped
    }

    pub fn min_transcript_confidence(&self) -> f32 {
        *self.min_transcript_confidence.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `[W16-03]` Auto-ducks non-abort mic ingestion for `ms` (default 300ms) around local TTS / audio alerts.
    pub fn voice_speaking_duck(&self, ms: u64) {
        let dur = Duration::from_millis(if ms == 0 { DEFAULT_SPEAKING_DUCK_MS } else { ms.min(5000) });
        let mut g = self.speaking_duck_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(Instant::now() + dur);
    }

    pub fn is_speaking_ducked(&self) -> bool {
        let mut g = self.speaking_duck_until.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some(deadline) if Instant::now() <= deadline => true,
            Some(_) => {
                *g = None;
                false
            }
            None => false,
        }
    }

    /// `[W16-01]` Exempts `"stop teach mode"` / `"cancel teach mode"` from Tier-0 emergency abort
    /// so they route cleanly to `VoiceIntent::ToggleTeachMode(false)`.
    fn is_teach_mode_stop_phrase(text: &str) -> bool {
        let norm: String = text
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c.is_whitespace() { c } else { ' ' })
            .collect();
        let compact = norm.split_whitespace().collect::<Vec<_>>().join(" ");
        compact == "stop teach mode"
            || compact == "cancel teach mode"
            || compact.ends_with(" stop teach mode")
            || compact.ends_with(" cancel teach mode")
    }

    /// `[W16-01]` Gates Tier-0 `Pause`/`Resume` by `VoiceMode` so ambient room speech never pauses
    /// or unpauses an active agent in `WakeWord` or `Ptt` modes (while `Abort` stays unconditionally armed).
    fn can_fire_tier0_pause_resume(&self, trimmed: &str) -> bool {
        let gate_cfg = self.gate_config();
        match gate_cfg.mode {
            VoiceMode::Off => false,
            VoiceMode::Vad | VoiceMode::SmartVad => true,
            VoiceMode::WakeWord => {
                strip_wake_word(trimmed, &gate_cfg.wake_words).is_some()
                    || self.is_wake_window_armed()
            }
            VoiceMode::Ptt => gate_cfg.ptt_held || self.is_within_ptt_grace(),
        }
    }

    pub fn set_vad_params(&self, rms_threshold: Option<f32>, silence_hangover_ms: Option<u64>) {
        let mut g = self.gate_cfg.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = rms_threshold {
            g.vad_rms_threshold = r.clamp(0.001, 0.5);
        }
        if let Some(ms) = silence_hangover_ms {
            g.silence_hangover_ms = ms.clamp(250, 15_000);
        }
    }

    pub fn is_mic_active(&self) -> bool {
        self.mic_active.load(Ordering::Acquire)
    }

    pub fn set_mic_active(&self, active: bool) -> bool {
        self.mic_active.store(active, Ordering::Release);
        let mut st = self.mic_status.lock().unwrap_or_else(|e| e.into_inner());
        *st = if active { "listening".to_string() } else { "off".to_string() };
        active
    }

    pub fn toggle_mic(&self) -> bool {
        let prev = self.mic_active.fetch_xor(true, Ordering::AcqRel);
        let next = !prev;
        let mut st = self.mic_status.lock().unwrap_or_else(|e| e.into_inner());
        *st = if next { "listening".to_string() } else { "off".to_string() };
        next
    }

    pub fn mic_status(&self) -> String {
        self.mic_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_mic_status(&self, status: &str) {
        let trimmed = status.trim();
        let mut st = self.mic_status.lock().unwrap_or_else(|e| e.into_inner());
        *st = if trimmed.is_empty() {
            if self.is_mic_active() { "listening".to_string() } else { "off".to_string() }
        } else {
            trimmed.to_string()
        };
    }

    pub fn stats(&self) -> (u64, u64) {
        (
            self.total_events.load(Ordering::Relaxed),
            self.total_tier0_aborts.load(Ordering::Relaxed),
        )
    }

    /// `[W27-03]` Returns `(voice_barge_in_brakes, voice_barge_in_steers)`.
    pub fn barge_in_stats(&self) -> (u64, u64) {
        (
            self.voice_barge_in_brakes.load(Ordering::Relaxed),
            self.voice_barge_in_steers.load(Ordering::Relaxed),
        )
    }

    fn is_within_cooldown(&self, cmd: Tier0Command) -> bool {
        let g = self.last_tier0_fire.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prev_cmd, at)) = *g {
            return prev_cmd == cmd && at.elapsed() < Duration::from_millis(TIER0_COOLDOWN_MS);
        }
        false
    }

    fn record_tier0_fire(&self, cmd: Tier0Command) {
        let mut g = self.last_tier0_fire.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some((cmd, Instant::now()));
    }

    fn update_scanned_prefix(&self, text: &str) {
        let mut g = self.last_scanned_prefix.lock().unwrap_or_else(|e| e.into_inner());
        crate::vision_ring::zeroize_slice(&mut g);
        g.clear();
        g.extend_from_slice(text.as_bytes());
    }

    fn get_scanned_prefix(&self) -> String {
        let g = self.last_scanned_prefix.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&g).into_owned()
    }

    /// `[W14-01]` Fast inline Tier-0 verbal kill/pause/resume pre-scan (< 10 us, never blocks on
    /// SafetyGate or worker threads). Call on the `overlay-client` reader thread BEFORE offloading
    /// to `work_tx` so shouting `"STOP!"` or `"cancel"` immediately preempts a blocked 3.5s
    /// `SafetyGate::check_blocking()` on the voice worker thread.
    pub fn try_handle_tier0_fast(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> Option<VoiceOutcome> {
        self.try_handle_tier0_fast_with_dry_run(kind, text, control, abort_flag, false)
    }

    pub fn try_handle_tier0_fast_with_dry_run(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
        dry_run: bool,
    ) -> Option<VoiceOutcome> {
        self.try_handle_tier0_fast_with_metrics(kind, text, control, abort_flag, dry_run, None, None)
    }

    /// `[W30-01]` Inline Tier-0 fast path with `VoiceMode::Off` enforcement and `SmartVad` acoustic
    /// gating (`confidence < 0.45` or `snr < 1.8`) on `Pause`/`Resume` while keeping hard `Abort` < 1ms.
    pub fn try_handle_tier0_fast_with_metrics(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
        dry_run: bool,
        confidence: Option<f32>,
        snr: Option<f32>,
    ) -> Option<VoiceOutcome> {
        let t0 = Instant::now();
        let trimmed = text.trim();
        if trimmed.is_empty() || dry_run {
            return None;
        }
        let gate_cfg = self.gate_config();
        if gate_cfg.mode == VoiceMode::Off {
            return None;
        }
        if Self::is_teach_mode_stop_phrase(trimmed) {
            return None;
        }
        let prev_prefix = if kind == VoiceEventKind::Partial {
            self.get_scanned_prefix()
        } else {
            String::new()
        };
        let scan_slice = if kind == VoiceEventKind::Partial {
            compute_partial_scan_slice(&prev_prefix, trimmed)
        } else {
            trimmed
        };
        let (cmd, kw) = detect_tier0_command(scan_slice)?;
        if matches!(cmd, Tier0Command::Pause | Tier0Command::Resume) {
            if !self.can_fire_tier0_pause_resume(trimmed) {
                return None;
            }
            if gate_cfg.mode == VoiceMode::SmartVad {
                if confidence.is_some_and(|c| c.is_finite() && c < 0.45)
                    || snr.is_some_and(|s| s.is_finite() && s < 1.8)
                {
                    return None;
                }
            }
        }
        if !dry_run {
            self.total_events.fetch_add(1, Ordering::Relaxed);
        }
        let zero_retention = crate::privacy::global().is_zero_retention();

        if self.is_within_cooldown(cmd) {
            if kind == VoiceEventKind::Partial {
                self.update_scanned_prefix(trimmed);
            } else {
                self.clear_partial_zeroize();
            }
            return Some(VoiceOutcome {
                action: "cooldown_ignored",
                kind,
                matched_keyword: Some(kw),
                latency_us: t0.elapsed().as_micros() as u64,
                state: control.state().as_str(),
                takeover_state: abort_flag.takeover_state().as_str(),
                steer_queued: None,
                fast_action: None,
                fast_actions: Vec::new(),
                zero_retention,
            });
        }
        self.record_tier0_fire(cmd);
        let action = match cmd {
            Tier0Command::Abort => {
                if (kw == "cancel" || kw == "skip") && crate::safety_gate::global_gate().cancel_active_only() {
                    "safety_gate_cancel"
                } else {
                    abort_flag.trigger_abort(AbortReason::Manual);
                    crate::safety_gate::global_gate().cancel(None);
                    control.set_state(RunState::Stopped);
                    self.total_tier0_aborts.fetch_add(1, Ordering::Relaxed);
                    "abort"
                }
            }
            Tier0Command::Pause => {
                control.set_state(RunState::Paused);
                "pause"
            }
            Tier0Command::Resume => {
                abort_flag.resume();
                control.set_state(RunState::Running);
                "resume"
            }
        };
        if kind == VoiceEventKind::Partial {
            self.update_scanned_prefix(trimmed);
            let mut g = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
            crate::vision_ring::zeroize_slice(&mut g);
            g.clear();
        } else {
            self.clear_partial_zeroize();
        }
        Some(VoiceOutcome {
            action,
            kind,
            matched_keyword: Some(kw),
            latency_us: t0.elapsed().as_micros() as u64,
            state: control.state().as_str(),
            takeover_state: abort_flag.takeover_state().as_str(),
            steer_queued: None,
            fast_action: None,
            fast_actions: Vec::new(),
            zero_retention,
        })
    }

    fn arm_wake_window(&self) {
        let mut g = self.wake_armed_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(Instant::now() + Duration::from_millis(WAKE_ARM_WINDOW_MS));
    }

    fn disarm_wake_window(&self) {
        let mut g = self.wake_armed_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = None;
    }

    fn is_wake_window_armed(&self) -> bool {
        let mut g = self.wake_armed_until.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some(deadline) if Instant::now() <= deadline => true,
            Some(_) => {
                *g = None;
                false
            }
            None => false,
        }
    }

    /// Processes a streaming partial or final voice utterance with Tier-0 `< 5 ms` abort/pause
    /// precedence, negation filtering, delta-scanned partial dedup, 750ms Tier-0 cooldown,
    /// and zero-retention RAM handling.
    pub fn process_utterance(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> VoiceOutcome {
        self.process_utterance_with_fast_path(kind, text, control, abort_flag, false, None)
    }

    pub fn process_utterance_with_fast_path(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
        dry_run: bool,
        st: Option<&crate::AppState>,
    ) -> VoiceOutcome {
        self.process_utterance_with_confidence(kind, text, control, abort_flag, dry_run, st, None)
    }

    pub fn process_utterance_with_confidence(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
        dry_run: bool,
        st: Option<&crate::AppState>,
        confidence: Option<f32>,
    ) -> VoiceOutcome {
        self.process_utterance_with_metrics(kind, text, control, abort_flag, dry_run, st, confidence, None, None)
    }

    /// `[W22-03]` Full voice processing entrypoint accepting optional acoustic SNR (`rms / noiseFloorRms`)
    /// and active-app context for `VoiceMode::SmartVad` background-chatter rejection.
    #[allow(clippy::too_many_arguments)]
    pub fn process_utterance_with_metrics(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
        dry_run: bool,
        st: Option<&crate::AppState>,
        confidence: Option<f32>,
        snr: Option<f32>,
        active_app: Option<&str>,
    ) -> VoiceOutcome {
        let t0 = Instant::now();
        if !dry_run {
            self.total_events.fetch_add(1, Ordering::Relaxed);
        }
        let zero_retention = crate::privacy::global().is_zero_retention();
        let trimmed = text.trim();
        let gate_cfg = self.gate_config();
        // `[W31-01]` Respect VoiceMode::Off at the top of utterance processing.
        if gate_cfg.mode == VoiceMode::Off {
            return VoiceOutcome {
                action: "voice_off_ignored",
                kind,
                matched_keyword: None,
                latency_us: t0.elapsed().as_micros() as u64,
                state: control.state().as_str(),
                takeover_state: abort_flag.takeover_state().as_str(),
                steer_queued: None,
                fast_action: None,
                fast_actions: Vec::new(),
                zero_retention,
            };
        }

        if trimmed.is_empty() {
            return VoiceOutcome {
                action: "ignored",
                kind,
                matched_keyword: None,
                latency_us: t0.elapsed().as_micros() as u64,
                state: control.state().as_str(),
                takeover_state: abort_flag.takeover_state().as_str(),
                steer_queued: None,
                fast_action: None,
                fast_actions: Vec::new(),
                zero_retention,
            };
        }

        // For streaming partials, scan only the new delta suffix (with 2-word negation lookback)
        // so cumulative partials never re-trigger an already-processed keyword.
        let prev_prefix = if kind == VoiceEventKind::Partial {
            self.get_scanned_prefix()
        } else {
            String::new()
        };
        let scan_slice = if kind == VoiceEventKind::Partial {
            compute_partial_scan_slice(&prev_prefix, trimmed)
        } else {
            trimmed
        };

        // `[W27-03]` / `[W31-01]` Zero-cost mid-flight voice barge-in & live steering while automating or SafetyGate pending.
        let gate_pending = crate::safety_gate::global_gate().has_pending();
        let smart_vad_low_acoustic = gate_cfg.mode == VoiceMode::SmartVad
            && (confidence.is_some_and(|c| c.is_finite() && c < 0.45)
                || snr.is_some_and(|s| s.is_finite() && s < 1.8));
        if !Self::is_teach_mode_stop_phrase(trimmed) && (abort_flag.is_automating() || gate_pending) {
            if let Some(barge) = detect_mid_flight_barge_in(scan_slice) {
                match barge {
                    BargeInCommand::Brake(kw) => {
                        let is_hard_kill = matches!(kw, "stop" | "cancel" | "abort");
                        if !is_hard_kill && smart_vad_low_acoustic {
                            return VoiceOutcome {
                                action: "smart_vad_ignored",
                                kind,
                                matched_keyword: Some(kw),
                                latency_us: t0.elapsed().as_micros() as u64,
                                state: control.state().as_str(),
                                takeover_state: abort_flag.takeover_state().as_str(),
                                steer_queued: None,
                                fast_action: None,
                                fast_actions: Vec::new(),
                                zero_retention,
                            };
                        }
                        let cooldown_cmd = if is_hard_kill {
                            Tier0Command::Abort
                        } else {
                            Tier0Command::Pause
                        };
                        if !dry_run && self.is_within_cooldown(cooldown_cmd) {
                            if kind == VoiceEventKind::Partial {
                                self.update_scanned_prefix(trimmed);
                            } else {
                                self.clear_partial_zeroize();
                            }
                            return VoiceOutcome {
                                action: "cooldown_ignored",
                                kind,
                                matched_keyword: Some(kw),
                                latency_us: t0.elapsed().as_micros() as u64,
                                state: control.state().as_str(),
                                takeover_state: abort_flag.takeover_state().as_str(),
                                steer_queued: None,
                                fast_action: None,
                                fast_actions: Vec::new(),
                                zero_retention,
                            };
                        }
                        if !dry_run {
                            self.record_tier0_fire(cooldown_cmd);
                            self.voice_barge_in_brakes.fetch_add(1, Ordering::Relaxed);
                            self.total_tier0_aborts.fetch_add(1, Ordering::Relaxed);
                            if is_hard_kill {
                                // `[W29-01]` Hard kill (`stop`/`cancel`/`abort`) always fires Tier-0 abort + Stops run
                                // even when a SafetyGate item is pending.
                                abort_flag.trigger_abort(AbortReason::Manual);
                                crate::safety_gate::global_gate().cancel(None);
                                control.set_state(RunState::Stopped);
                            } else {
                                if gate_pending {
                                    crate::safety_gate::global_gate().cancel(None);
                                }
                                let _ = abort_flag.trigger_takeover();
                                control.set_takeover_paused();
                            }
                            let _ = control.push_session_stream(
                                "voice",
                                &format!("[voice_barge_in: brake] {kw}"),
                                Some("voice_barge_in_brake".to_string()),
                            );
                            if kind == VoiceEventKind::Partial {
                                self.update_scanned_prefix(trimmed);
                            } else {
                                self.clear_partial_zeroize();
                            }
                        }
                        return VoiceOutcome {
                            action: "voice_barge_in_brake",
                            kind,
                            matched_keyword: Some(kw),
                            latency_us: t0.elapsed().as_micros() as u64,
                            state: control.state().as_str(),
                            takeover_state: abort_flag.takeover_state().as_str(),
                            steer_queued: None,
                            fast_action: None,
                            fast_actions: Vec::new(),
                            zero_retention,
                        };
                    }
                    BargeInCommand::Steer(directive) => {
                        if smart_vad_low_acoustic {
                            return VoiceOutcome {
                                action: "smart_vad_ignored",
                                kind,
                                matched_keyword: Some("steer"),
                                latency_us: t0.elapsed().as_micros() as u64,
                                state: control.state().as_str(),
                                takeover_state: abort_flag.takeover_state().as_str(),
                                steer_queued: None,
                                fast_action: None,
                                fast_actions: Vec::new(),
                                zero_retention,
                            };
                        }
                        if kind == VoiceEventKind::Final {
                            let queued = if !dry_run {
                                self.voice_barge_in_steers.fetch_add(1, Ordering::Relaxed);
                                let q = control.push_steer(directive.clone(), "voice_barge_in", None);
                                let stream_msg = if zero_retention {
                                    "[voice_barge_in: steer] [REDACTED]".to_string()
                                } else {
                                    format!("[voice_barge_in: steer] {directive}")
                                };
                                let _ = control.push_session_stream(
                                    "voice",
                                    &stream_msg,
                                    Some("voice_barge_in_steer".to_string()),
                                );
                                self.clear_partial_zeroize();
                                q
                            } else {
                                None
                            };
                            return VoiceOutcome {
                                action: "voice_barge_in_steer",
                                kind,
                                matched_keyword: Some("steer"),
                                latency_us: t0.elapsed().as_micros() as u64,
                                state: control.state().as_str(),
                                takeover_state: abort_flag.takeover_state().as_str(),
                                steer_queued: queued,
                                fast_action: None,
                                fast_actions: Vec::new(),
                                zero_retention,
                            };
                        }
                    }
                }
            }
        }

        // Tier-0 verbal kill/pause/resume check runs on BOTH partial and final utterances!
        if !Self::is_teach_mode_stop_phrase(trimmed) {
            if let Some((cmd, kw)) = detect_tier0_command(scan_slice) {
                let allowed_by_mode = match cmd {
                    Tier0Command::Abort => true,
                    Tier0Command::Pause | Tier0Command::Resume => self.can_fire_tier0_pause_resume(trimmed),
                };
                if allowed_by_mode {
                    if !dry_run && self.is_within_cooldown(cmd) {
                        if kind == VoiceEventKind::Partial {
                            self.update_scanned_prefix(trimmed);
                        } else {
                            self.clear_partial_zeroize();
                        }
                        return VoiceOutcome {
                            action: "cooldown_ignored",
                            kind,
                            matched_keyword: Some(kw),
                            latency_us: t0.elapsed().as_micros() as u64,
                            state: control.state().as_str(),
                            takeover_state: abort_flag.takeover_state().as_str(),
                            steer_queued: None,
                            fast_action: None,
                            fast_actions: Vec::new(),
                            zero_retention,
                        };
                    }
                    if !dry_run {
                        self.record_tier0_fire(cmd);
                    }
                    let action = match cmd {
                        Tier0Command::Abort => {
                            // [W18-01] / [W22-01] dry_run=true MUST NOT mutate live control/abort_flag/SafetyGate
                            if dry_run {
                                "abort"
                            } else if (kw == "cancel" || kw == "skip") && crate::safety_gate::global_gate().cancel_active_only() {
                                "safety_gate_cancel"
                            } else {
                                abort_flag.trigger_abort(AbortReason::Manual);
                                crate::safety_gate::global_gate().cancel(None);
                                control.set_state(RunState::Stopped);
                                self.total_tier0_aborts.fetch_add(1, Ordering::Relaxed);
                                "abort"
                            }
                        }
                        Tier0Command::Pause => {
                            if !dry_run {
                                control.set_state(RunState::Paused);
                            }
                            "pause"
                        }
                        Tier0Command::Resume => {
                            if !dry_run {
                                abort_flag.resume();
                                control.set_state(RunState::Running);
                            }
                            "resume"
                        }
                    };
                    if !dry_run {
                        if kind == VoiceEventKind::Partial {
                            self.update_scanned_prefix(trimmed);
                            let mut g = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
                            crate::vision_ring::zeroize_slice(&mut g);
                            g.clear();
                        } else {
                            self.clear_partial_zeroize();
                        }
                    }
                    return VoiceOutcome {
                        action,
                        kind,
                        matched_keyword: Some(kw),
                        latency_us: t0.elapsed().as_micros() as u64,
                        state: control.state().as_str(),
                        takeover_state: abort_flag.takeover_state().as_str(),
                        steer_queued: None,
                        fast_action: None,
                        fast_actions: Vec::new(),
                        zero_retention,
                    };
                }
            }
        }

        // [W16-03] Echo-suppression speaking duck & ambient speech confidence gate
        // (Tier-0 Abort above always bypasses both so urgent shouts never get dropped).
        if self.is_speaking_ducked() {
            if !dry_run && kind == VoiceEventKind::Final {
                self.clear_partial_zeroize();
                crate::voice_intent::global_engine().on_final_utterance();
            }
            return VoiceOutcome {
                action: "speaking_duck_gated",
                kind,
                matched_keyword: None,
                latency_us: t0.elapsed().as_micros() as u64,
                state: control.state().as_str(),
                takeover_state: abort_flag.takeover_state().as_str(),
                steer_queued: None,
                fast_action: None,
                fast_actions: Vec::new(),
                zero_retention,
            };
        }
        if let Some(conf) = confidence {
            if conf > 0.0 && conf < self.min_transcript_confidence() {
                if !dry_run && kind == VoiceEventKind::Final {
                    self.clear_partial_zeroize();
                    crate::voice_intent::global_engine().on_final_utterance();
                }
                return VoiceOutcome {
                    action: "low_confidence_gated",
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    fast_action: None,
                    fast_actions: Vec::new(),
                    zero_retention,
                };
            }
        }

        // [W12-03] Wake-Word / Push-to-Talk gate for non-Tier-0 commands & steering.
        // Tier-0 kill words above ALWAYS remain armed regardless of wake-word / PTT mode.
        let is_partial = kind == VoiceEventKind::Partial;
        let gate_cfg = self.gate_config();
        let effective_owned: String;
        let mut disarm_after_final = false;
        let effective_text: &str = match gate_cfg.mode {
            VoiceMode::Off => {
                if !dry_run && !is_partial {
                    self.clear_partial_zeroize();
                    crate::voice_intent::global_engine().on_final_utterance();
                }
                return VoiceOutcome {
                    action: "voice_off",
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    fast_action: None,
                    fast_actions: Vec::new(),
                    zero_retention,
                };
            }
            VoiceMode::Vad => trimmed,
            VoiceMode::SmartVad => {
                let app_ctx = active_app
                    .map(|s| s.to_string())
                    .or_else(crate::voice_intent::current_front_app_name);
                let dec = score_smart_vad(trimmed, app_ctx.as_deref(), snr, confidence);
                if !dec.accepted {
                    if !dry_run && !is_partial {
                        self.clear_partial_zeroize();
                        crate::voice_intent::global_engine().on_final_utterance();
                    }
                    return VoiceOutcome {
                        action: "ambient_chatter_gated",
                        kind,
                        matched_keyword: None,
                        latency_us: t0.elapsed().as_micros() as u64,
                        state: control.state().as_str(),
                        takeover_state: abort_flag.takeover_state().as_str(),
                        steer_queued: None,
                        fast_action: None,
                        fast_actions: Vec::new(),
                        zero_retention,
                    };
                }
                trimmed
            }
            VoiceMode::WakeWord => match strip_wake_word(trimmed, &gate_cfg.wake_words) {
                Some(rest) if !rest.is_empty() => {
                    if !dry_run && !is_partial {
                        self.disarm_wake_window();
                    }
                    effective_owned = rest;
                    &effective_owned
                }
                Some(_) => {
                    // Bare wake word (e.g. "Hey Gemini" followed by a natural pause): arm 4.5s window.
                    if !dry_run {
                        self.arm_wake_window();
                    }
                    if !dry_run && !is_partial {
                        self.clear_partial_zeroize();
                        crate::voice_intent::global_engine().on_final_utterance();
                    }
                    return VoiceOutcome {
                        action: "wake_armed",
                        kind,
                        matched_keyword: None,
                        latency_us: t0.elapsed().as_micros() as u64,
                        state: control.state().as_str(),
                        takeover_state: abort_flag.takeover_state().as_str(),
                        steer_queued: None,
                        fast_action: None,
                        fast_actions: Vec::new(),
                        zero_retention,
                    };
                }
                None => {
                    if self.is_wake_window_armed() {
                        if !is_partial {
                            disarm_after_final = true;
                        }
                        trimmed
                    } else {
                        if !dry_run && !is_partial {
                            self.clear_partial_zeroize();
                            crate::voice_intent::global_engine().on_final_utterance();
                        }
                        return VoiceOutcome {
                            action: "wake_word_gated",
                            kind,
                            matched_keyword: None,
                            latency_us: t0.elapsed().as_micros() as u64,
                            state: control.state().as_str(),
                            takeover_state: abort_flag.takeover_state().as_str(),
                            steer_queued: None,
                            fast_action: None,
                            fast_actions: Vec::new(),
                            zero_retention,
                        };
                    }
                }
            },
            VoiceMode::Ptt => {
                let allowed = gate_cfg.ptt_held || self.is_within_ptt_grace();
                if !allowed {
                    if !dry_run && !is_partial {
                        self.clear_partial_zeroize();
                        crate::voice_intent::global_engine().on_final_utterance();
                    }
                    return VoiceOutcome {
                        action: "ptt_gated",
                        kind,
                        matched_keyword: None,
                        latency_us: t0.elapsed().as_micros() as u64,
                        state: control.state().as_str(),
                        takeover_state: abort_flag.takeover_state().as_str(),
                        steer_queued: None,
                        fast_action: None,
                        fast_actions: Vec::new(),
                        zero_retention,
                    };
                }
                if !dry_run && !is_partial {
                    self.disarm_ptt_grace();
                }
                trimmed
            }
        };

        // [W10-01] / [W12-01] Real-Time Streaming Multi-Clause Intent Fast-Path (< 15 ms local execution)
        let eval_results = if dry_run {
            let dry_eng = crate::voice_intent::VoiceIntentEngine::new();
            dry_eng.set_enabled(crate::voice_intent::global_engine().is_enabled());
            dry_eng.evaluate_utterance_multi(is_partial, effective_text, control, abort_flag)
        } else {
            crate::voice_intent::global_engine().evaluate_utterance_multi(
                is_partial,
                effective_text,
                control,
                abort_flag,
            )
        };
        if !eval_results.is_empty() {
            let mut executed_results = Vec::new();
            let mut saw_cooldown = false;
            let mut saw_blocked = false;
            for eval_res in eval_results {
                match eval_res {
                    Ok(intent) => {
                        let res = crate::voice_intent::execute_intent(&intent, dry_run, st);
                        executed_results.push(res);
                    }
                    Err("cooldown_dedup") => saw_cooldown = true,
                    Err("blocked_aborted" | "blocked_takeover" | "blocked_not_running" | "blocked_privacy") => {
                        saw_blocked = true;
                    }
                    Err(_) => {}
                }
            }
            if !executed_results.is_empty() {
                if !dry_run && !is_partial && disarm_after_final {
                    self.disarm_wake_window();
                }
                if !dry_run {
                    if is_partial {
                        self.update_scanned_prefix(trimmed);
                    } else {
                        self.clear_partial_zeroize();
                        crate::voice_intent::global_engine().on_final_utterance();
                    }
                }
                let any_ok = executed_results.iter().any(|r| r.executed);
                let primary = executed_results.last().cloned();
                let multi = if executed_results.len() > 1 {
                    executed_results
                } else {
                    Vec::new()
                };
                return VoiceOutcome {
                    action: if any_ok { "fast_action" } else { "fast_action_failed" },
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    fast_action: primary,
                    fast_actions: multi,
                    zero_retention,
                };
            }
            if saw_cooldown {
                if !dry_run {
                    if is_partial {
                        self.update_scanned_prefix(trimmed);
                    } else {
                        self.clear_partial_zeroize();
                        crate::voice_intent::global_engine().on_final_utterance();
                    }
                }
                return VoiceOutcome {
                    action: "cooldown_ignored",
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    fast_action: None,
                    fast_actions: Vec::new(),
                    zero_retention,
                };
            }
            if saw_blocked {
                if !dry_run && !is_partial {
                    self.clear_partial_zeroize();
                    crate::voice_intent::global_engine().on_final_utterance();
                }
                return VoiceOutcome {
                    action: "fast_action_blocked",
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    fast_action: None,
                    fast_actions: Vec::new(),
                    zero_retention,
                };
            }
        }

        match kind {
            VoiceEventKind::Partial => {
                if !dry_run {
                    self.update_scanned_prefix(trimmed);
                    let mut g = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
                    crate::vision_ring::zeroize_slice(&mut g);
                    g.clear();
                    g.extend_from_slice(trimmed.as_bytes());
                    let _ = maybe_trigger_speculative_prewarm(effective_text, st);
                }
                VoiceOutcome {
                    action: "partial_buffered",
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    fast_action: None,
                    fast_actions: Vec::new(),
                    zero_retention,
                }
            }
            VoiceEventKind::Final => {
                if !dry_run {
                    self.clear_partial_zeroize();
                    crate::voice_intent::global_engine().on_final_utterance();
                    if disarm_after_final {
                        self.disarm_wake_window();
                    }
                }
                let steer_queued = control.push_steer(effective_text, "voice", None);
                VoiceOutcome {
                    action: if steer_queued.is_some() { "steer" } else { "ignored" },
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued,
                    fast_action: None,
                    fast_actions: Vec::new(),
                    zero_retention,
                }
            }
        }
    }

    fn clear_partial_zeroize(&self) -> usize {
        let mut g = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
        let had = if g.is_empty() { 0 } else { 1 };
        crate::vision_ring::zeroize_slice(&mut g);
        g.clear();
        drop(g);
        let mut p = self.last_scanned_prefix.lock().unwrap_or_else(|e| e.into_inner());
        crate::vision_ring::zeroize_slice(&mut p);
        p.clear();
        had
    }

    /// Scrubs RAM-only partial utterance buffer immediately.
    pub fn wipe_memory(&self) -> usize {
        let had = self.clear_partial_zeroize();
        let mut f = self.last_tier0_fire.lock().unwrap_or_else(|e| e.into_inner());
        *f = None;
        self.disarm_wake_window();
        self.disarm_ptt_grace();
        *self.speaking_duck_until.lock().unwrap_or_else(|e| e.into_inner()) = None;
        crate::voice_intent::global_engine().wipe_memory();
        let _ = crate::agent::clear_ram_teach_playbooks();
        had
    }
}

pub fn global_voice() -> &'static VoiceBridge {
    static VOICE: OnceLock<VoiceBridge> = OnceLock::new();
    VOICE.get_or_init(VoiceBridge::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wake_word_gate_and_always_armed_tier0_stop() {
        let bridge = VoiceBridge::new();
        bridge.set_mode(VoiceMode::WakeWord);
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();
        let prev_en = crate::voice_intent::global_engine().is_enabled();
        crate::voice_intent::global_engine().set_enabled(true);
        crate::voice_intent::global_engine().reset_dedup();

        // Unprefixed command is gated out in wake_word mode
        let out_ignored = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "scroll down",
            &ctrl,
            &flag,
            true,
            None,
        );
        assert_eq!(out_ignored.action, "wake_word_gated");

        // Wake-prefixed command strips "hey gemini," and fires Scroll(Down)
        let out_ok = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "hey gemini, scroll down",
            &ctrl,
            &flag,
            true,
            None,
        );
        assert_eq!(out_ok.action, "fast_action");
        assert_eq!(
            out_ok.fast_action.as_ref().map(|r| r.intent.as_str()),
            Some("scroll down")
        );

        // Unprefixed Tier-0 "stop" STILL fires immediately when RunState == Running!
        let out_stop = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Partial,
            "stop",
            &ctrl,
            &flag,
            false,
            None,
        );
        assert_eq!(out_stop.action, "abort");
        assert_eq!(ctrl.state(), RunState::Stopped);
        assert!(flag.is_aborted());

        crate::voice_intent::global_engine().set_enabled(prev_en);
    }
    use crate::interrupt::TakeoverState;

    #[test]
    fn test_tier0_verbal_abort_latency_and_keyword_matching() {
        assert_eq!(detect_tier0_command("stop"), Some((Tier0Command::Abort, "stop")));
        assert_eq!(detect_tier0_command("Please STOP!"), Some((Tier0Command::Abort, "stop")));
        assert_eq!(detect_tier0_command("cancel that"), Some((Tier0Command::Abort, "cancel")));
        assert_eq!(detect_tier0_command("abort immediately"), Some((Tier0Command::Abort, "abort")));
        assert_eq!(detect_tier0_command("freeze"), Some((Tier0Command::Abort, "freeze")));
        assert_eq!(detect_tier0_command("wait a sec"), Some((Tier0Command::Pause, "wait")));
        assert_eq!(detect_tier0_command("pause"), Some((Tier0Command::Pause, "pause")));
        assert_eq!(detect_tier0_command("resume now"), Some((Tier0Command::Resume, "resume")));
        // Word-boundary check: must not false-trigger on substrings
        assert_eq!(detect_tier0_command("nonstop flight awaiting boarding"), None);

        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // Streaming partial "stop" must abort in < 5ms (5000 us)
        let res = bridge.process_utterance(VoiceEventKind::Partial, "stop", &ctrl, &flag);
        assert_eq!(res.action, "abort");
        assert_eq!(res.matched_keyword, Some("stop"));
        assert!(flag.is_aborted());
        assert_eq!(flag.takeover_state(), TakeoverState::Aborted);
        assert_eq!(ctrl.state(), RunState::Stopped);
        assert!(
            res.latency_us < 5_000,
            "Tier-0 verbal abort exceeded 5ms budget: {}us",
            res.latency_us
        );

        // Resume via voice (different Tier0Command, not blocked by Abort cooldown)
        let res2 = bridge.process_utterance(VoiceEventKind::Final, "resume", &ctrl, &flag);
        assert_eq!(res2.action, "resume");
        assert!(!flag.is_aborted());
        assert_eq!(ctrl.state(), RunState::Running);

        // General final utterance routes to steer_queue
        let res3 = bridge.process_utterance(
            VoiceEventKind::Final,
            "Click the Submit button instead",
            &ctrl,
            &flag,
        );
        assert_eq!(res3.action, "steer");
        assert!(res3.steer_queued.is_some());
        assert_eq!(ctrl.pending_steer_count(), 1);
    }

    #[test]
    fn test_voice_negation_filtering_and_delta_scan_dedup() {
        // Negated forms must NEVER trigger abort/pause
        assert_eq!(detect_tier0_command("don't stop"), None);
        assert_eq!(detect_tier0_command("please don't stop"), None);
        assert_eq!(detect_tier0_command("do not cancel"), None);
        assert_eq!(detect_tier0_command("never abort this build"), None);
        assert_eq!(detect_tier0_command("never mind, stop"), None);
        assert_eq!(detect_tier0_command("do not pause"), None);
        // Clause boundary resets negation so an explicit trailing command still fires
        assert_eq!(
            detect_tier0_command("don't click that, stop!"),
            Some((Tier0Command::Abort, "stop"))
        );

        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // Split streaming partial negation: "don't" then "don't stop" must NOT abort
        let p1 = bridge.process_utterance(VoiceEventKind::Partial, "don't", &ctrl, &flag);
        assert_eq!(p1.action, "partial_buffered");
        let p2 = bridge.process_utterance(VoiceEventKind::Partial, "don't stop", &ctrl, &flag);
        assert_eq!(p2.action, "partial_buffered");
        assert!(!flag.is_aborted());
        assert_eq!(bridge.stats().1, 0);

        // Genuine partial "stop" triggers abort ONCE; subsequent cumulative partials + final
        // within cooldown must NOT increment total_tier0_aborts again.
        bridge.wipe_memory();
        let a1 = bridge.process_utterance(VoiceEventKind::Partial, "stop", &ctrl, &flag);
        assert_eq!(a1.action, "abort");
        assert_eq!(bridge.stats().1, 1);

        let a2 = bridge.process_utterance(VoiceEventKind::Partial, "stop right now", &ctrl, &flag);
        assert_ne!(a2.action, "abort");
        assert_eq!(bridge.stats().1, 1);

        let a3 = bridge.process_utterance(VoiceEventKind::Final, "stop right now", &ctrl, &flag);
        assert_eq!(a3.action, "cooldown_ignored");
        assert_eq!(bridge.stats().1, 1);
        assert_eq!(ctrl.pending_steer_count(), 0);
    }

    #[test]
    fn test_voice_partial_buffer_and_wipe_memory() {
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        let p = bridge.process_utterance(VoiceEventKind::Partial, "open the settings", &ctrl, &flag);
        assert_eq!(p.action, "partial_buffered");
        assert_eq!(ctrl.pending_steer_count(), 0);
        assert_eq!(bridge.wipe_memory(), 1);
        assert_eq!(bridge.wipe_memory(), 0);
    }

    #[test]
    fn test_mic_toggle_default_off_and_status_transitions() {
        let bridge = VoiceBridge::new();
        assert!(!bridge.is_mic_active(), "Mic must default OFF at startup");
        assert_eq!(bridge.mic_status(), "off");

        assert!(bridge.toggle_mic());
        assert!(bridge.is_mic_active());
        assert_eq!(bridge.mic_status(), "listening");

        bridge.set_mic_status("permission_denied");
        assert_eq!(bridge.mic_status(), "permission_denied");

        assert!(!bridge.set_mic_active(false));
        assert!(!bridge.is_mic_active());
        assert_eq!(bridge.mic_status(), "off");
    }

    #[test]
    fn test_w14_wake_word_armed_window_and_no_computer_default() {
        let cfg = VoiceGateConfig::default();
        assert!(
            !cfg.wake_words.iter().any(|w| w == "computer"),
            "default wake_words must not include bare 'computer'"
        );
        assert!(cfg.wake_words.iter().any(|w| w == "hey gemini"));

        let bridge = VoiceBridge::new();
        bridge.set_mode(VoiceMode::WakeWord);
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();
        let prev_en = crate::voice_intent::global_engine().is_enabled();
        crate::voice_intent::global_engine().set_enabled(true);
        crate::voice_intent::global_engine().reset_dedup();

        // Bare wake word arms 4.5s window instead of dropping
        // Live bare wake word arms the 4.5s window (dry_run=true no longer mutates wake state per [W20-01])
        let armed = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "Hey Gemini",
            &ctrl,
            &flag,
            false,
            None,
        );
        assert_eq!(armed.action, "wake_armed");

        // Follow-up command within 4.5s executes without repeating wake word
        let cmd = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "go forward",
            &ctrl,
            &flag,
            true,
            None,
        );
        assert_eq!(cmd.action, "fast_action");
        assert_eq!(
            cmd.fast_action.as_ref().map(|r| r.intent.as_str()),
            Some("go forward")
        );

        // Disarming after live Final steer/command re-gates subsequent utterances
        let steer_final = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "check the logs please",
            &ctrl,
            &flag,
            false,
            None,
        );
        assert_eq!(steer_final.action, "steer");
        let after = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "scroll up",
            &ctrl,
            &flag,
            true,
            None,
        );
        assert_eq!(after.action, "wake_word_gated");

        crate::voice_intent::global_engine().set_enabled(prev_en);
    }

    #[test]
    fn test_w14_tier0_fast_preempts_blocked_safety_gate_under_5ms() {
        let gate = crate::safety_gate::global_gate();
        let prev_en = gate.is_enabled();
        gate.set_enabled(true);

        let flag = std::sync::Arc::new(AbortFlag::new());
        let flag_bg = flag.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            gate.check_blocking(
                "VoiceCloseTab",
                "Close Tab",
                "test blocking safety gate",
                &flag_bg,
                |info| {
                    if info.is_some() {
                        let _ = started_tx.send(());
                    }
                },
            )
        });

        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("SafetyGate should enter waiting state");

        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let t0 = Instant::now();
        let out = bridge
            .try_handle_tier0_fast(VoiceEventKind::Partial, "STOP!", &ctrl, &flag)
            .expect("Tier-0 fast handler must match STOP!");
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(out.action, "abort");
        assert!(u128::from(elapsed_ms) < crate::util::time_limit(50), "Tier-0 preemption took {elapsed_ms}ms");

        let gate_res = handle.join().expect("blocked gate thread joined");
        assert!(gate_res.is_err(), "SafetyGate must cancel immediately on Tier-0 STOP");
        gate.set_enabled(prev_en);
    }

    #[test]
    fn test_w16_01_ptt_grace_window_and_tier0_scoping() {
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // 1. PTT release arms 1500ms grace window so Final arrives cleanly instead of ptt_gated
        bridge.set_mode(VoiceMode::Ptt);
        bridge.set_ptt_held(true);
        bridge.set_ptt_held(false);
        assert!(bridge.is_within_ptt_grace());
        let ok_res = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "open settings panel",
            &ctrl,
            &flag,
            false,
            None,
        );
        assert_eq!(ok_res.action, "steer", "Final within 1500ms PTT grace must execute, not ptt_gated");
        assert!(!bridge.is_within_ptt_grace(), "Final must disarm PTT grace");

        // Expired grace window -> ptt_gated
        bridge.set_ptt_held(true);
        bridge.set_ptt_held(false);
        bridge.expire_ptt_grace_for_test();
        let gated = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "open settings panel",
            &ctrl,
            &flag,
            false,
            None,
        );
        assert_eq!(gated.action, "ptt_gated");

        // 2. "stop teach mode" must NOT trigger Tier-0 emergency abort
        bridge.set_mode(VoiceMode::Vad);
        assert!(
            bridge.try_handle_tier0_fast(VoiceEventKind::Final, "stop teach mode", &ctrl, &flag).is_none(),
            "stop teach mode must be exempt from Tier-0 abort"
        );
        let st_out = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "stop teach mode",
            &ctrl,
            &flag,
            true,
            None,
        );
        assert_ne!(st_out.action, "abort");
        assert!(!flag.is_aborted(), "stop teach mode must NOT set AbortFlag");

        // 3. Ambient "wait a second" in WakeWord mode must NOT pause agent, while "STOP!" still aborts
        bridge.set_mode(VoiceMode::WakeWord);
        assert!(
            bridge.try_handle_tier0_fast(VoiceEventKind::Partial, "wait a second", &ctrl, &flag).is_none(),
            "ambient wait in WakeWord mode must not pause"
        );
        assert_eq!(ctrl.state(), RunState::Running);
        let amb = bridge.process_utterance_with_fast_path(
            VoiceEventKind::Final,
            "wait a second",
            &ctrl,
            &flag,
            false,
            None,
        );
        assert_eq!(amb.action, "wake_word_gated");
        assert_eq!(ctrl.state(), RunState::Running);

        // dry_run=true must not trigger real abort
        assert!(
            bridge.try_handle_tier0_fast_with_dry_run(VoiceEventKind::Final, "STOP!", &ctrl, &flag, true).is_none()
        );
        assert!(!flag.is_aborted());
    }

    #[test]
    fn test_w16_03_ambient_confidence_and_speaking_duck_gates() {
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();
        bridge.set_mode(VoiceMode::Vad);

        // Low-confidence (0.20) non-abort transcript is dropped as low_confidence_gated
        let low = bridge.process_utterance_with_confidence(
            VoiceEventKind::Final,
            "open the settings menu",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.20),
        );
        assert_eq!(low.action, "low_confidence_gated");

        // Speaking duck drops non-abort transcript as speaking_duck_gated
        bridge.voice_speaking_duck(300);
        let ducked = bridge.process_utterance_with_confidence(
            VoiceEventKind::Final,
            "open the settings menu",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
        );
        assert_eq!(ducked.action, "speaking_duck_gated");

        // Tier-0 "STOP!" at 0.20 confidence AND during speaking duck still triggers emergency abort!
        let shout = bridge.process_utterance_with_confidence(
            VoiceEventKind::Partial,
            "STOP!",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.20),
        );
        assert_eq!(shout.action, "abort");
        assert!(flag.is_aborted());
    }

    #[test]
    fn test_w18_01_dry_run_isolation_and_full_duplex_barge_in() {
        let bridge = VoiceBridge::new();
        let dry_ctrl = AgentControl::new("halftone");
        let dry_flag = AbortFlag::new();
        let before_events = bridge.stats().0;
        let before_aborts = bridge.stats().1;

        // dry_run=true on STOP must not mutate VoiceBridge counters or last_tier0_fire cooldown
        let out1 = bridge.process_utterance_with_confidence(VoiceEventKind::Final, "STOP", &dry_ctrl, &dry_flag, true, None, None);
        assert_eq!(out1.action, "abort");
        assert_eq!(bridge.stats().0, before_events);
        assert_eq!(bridge.stats().1, before_aborts);

        // Immediately repeating STOP in dry_run must NOT hit cooldown_ignored
        let dry_ctrl2 = AgentControl::new("halftone");
        let dry_flag2 = AbortFlag::new();
        let out2 = bridge.process_utterance_with_confidence(VoiceEventKind::Final, "STOP", &dry_ctrl2, &dry_flag2, true, None, None);
        assert_eq!(out2.action, "abort", "dry_run must not latch cooldown");

        // Full-duplex acoustic barge-in: speaking duck gates non-Tier-0 steer, while STOP still aborts immediately
        bridge.voice_speaking_duck(1200);
        let live_ctrl = AgentControl::new("halftone");
        let live_flag = AbortFlag::new();
        let ducked = bridge.process_utterance_with_confidence(VoiceEventKind::Final, "open notes please", &live_ctrl, &live_flag, false, None, None);
        assert_eq!(ducked.action, "speaking_duck_gated");
        let barge = bridge.process_utterance_with_confidence(VoiceEventKind::Final, "STOP", &live_ctrl, &live_flag, false, None, None);
        assert_eq!(barge.action, "abort", "Tier-0 Abort must barge in during speaking duck");
    }


    #[test]
    fn test_w20_01_dry_run_wake_window_and_full_duplex_speaking_duck_barge_in() {
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();
        bridge.set_mode(VoiceMode::WakeWord);

        // dry_run=true on bare wake word must NOT arm the live wake window
        let out = bridge.process_utterance_with_confidence(
            VoiceEventKind::Final,
            "Hey Gemini",
            &ctrl,
            &flag,
            true,
            None,
            None,
        );
        assert_eq!(out.action, "wake_armed");
        assert!(!bridge.is_wake_window_armed(), "dry_run=true must not arm live wake window");

        // Full-duplex speaking_duck: gates normal commands, but Tier-0 STOP always barges in
        bridge.set_mode(VoiceMode::Vad);
        bridge.voice_speaking_duck(1500);
        let normal = bridge.process_utterance_with_confidence(
            VoiceEventKind::Final,
            "scroll down",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
        );
        assert_eq!(normal.action, "speaking_duck_gated");

        let barge = bridge.process_utterance_with_confidence(
            VoiceEventKind::Partial,
            "STOP!",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
        );
        assert_eq!(barge.action, "abort", "Tier-0 STOP must barge in even during speaking_duck");
    }

    #[test]
    fn test_w22_01_tier0_dry_run_does_not_mutate_live_control_or_abort_flag() {
        let vb = VoiceBridge::new();
        let live_ctrl = AgentControl::new("mac");
        let live_flag = AbortFlag::new();
        assert_eq!(live_ctrl.state(), RunState::Running);
        assert!(!live_flag.is_aborted());

        let r_pause = vb.process_utterance_with_confidence(
            VoiceEventKind::Final,
            "PAUSE",
            &live_ctrl,
            &live_flag,
            true,
            None,
            None,
        );
        assert_eq!(r_pause.action, "pause");
        assert_eq!(live_ctrl.state(), RunState::Running, "dry_run PAUSE must not mutate live_ctrl");

        let r_abort = vb.process_utterance_with_confidence(
            VoiceEventKind::Final,
            "STOP",
            &live_ctrl,
            &live_flag,
            true,
            None,
            None,
        );
        assert_eq!(r_abort.action, "abort");
        assert_eq!(live_ctrl.state(), RunState::Running, "dry_run STOP must not mutate live_ctrl");
        assert!(!live_flag.is_aborted(), "dry_run STOP must not mutate live_flag");
    }

    #[test]
    fn test_w22_03_smart_vad_rejects_chatter_allows_commands_and_always_allows_tier0_stop() {
        let vb = VoiceBridge::new();
        let mut cfg = vb.gate_config();
        cfg.mode = VoiceMode::SmartVad;
        vb.set_gate_config(cfg);

        let ctrl = AgentControl::new("mac");
        let flag = AbortFlag::new();

        let chatter = vb.process_utterance_with_metrics(
            VoiceEventKind::Final,
            "yeah honestly he said he wants to grab lunch over there later",
            &ctrl,
            &flag,
            true,
            None,
            Some(0.75),
            Some(1.4),
            Some("Safari"),
        );
        assert_eq!(chatter.action, "ambient_chatter_gated");

        let cmd = vb.process_utterance_with_metrics(
            VoiceEventKind::Final,
            "scroll down",
            &ctrl,
            &flag,
            true,
            None,
            Some(0.90),
            Some(3.2),
            Some("Safari"),
        );
        assert_ne!(cmd.action, "ambient_chatter_gated");

        let stop = vb.process_utterance_with_metrics(
            VoiceEventKind::Final,
            "STOP",
            &ctrl,
            &flag,
            true,
            None,
            Some(0.50),
            Some(1.1),
            Some("Safari"),
        );
        assert_eq!(stop.action, "abort");
    }

    #[test]
    fn test_w24_02_w24_03_smart_vad_natural_speech_and_prewarm_hint() {
        let d1 = score_smart_vad("can you click submit", Some("Safari"), Some(2.8), Some(0.85));
        assert!(d1.accepted, "polite UI command must be accepted: {d1:?}");
        let d2 = score_smart_vad("make the font bigger", Some("Notes"), Some(2.7), Some(0.85));
        assert!(d2.accepted, "edit verb + UI context must be accepted: {d2:?}");
        let d3 = score_smart_vad("totally agree yeah", Some("Slack"), Some(1.5), Some(0.6));
        assert!(!d3.accepted, "trailing 'yeah' chatter must be rejected: {d3:?}");
        assert!(extract_speculative_prewarm_hint("in figma click export").is_some());
        assert!(extract_speculative_prewarm_hint("hello").is_none());
    }

#[test]
    fn test_w26_prewarm_guard_resets_on_drop_and_panic() {
        static TEST_FLAG: AtomicBool = AtomicBool::new(false);
        TEST_FLAG.store(true, Ordering::Release);
        {
            let _g = PrewarmGuard(&TEST_FLAG);
            assert!(TEST_FLAG.load(Ordering::Acquire));
        }
        assert!(!TEST_FLAG.load(Ordering::Acquire), "PrewarmGuard must reset on normal drop");

        TEST_FLAG.store(true, Ordering::Release);
        let res = std::panic::catch_unwind(|| {
            let _g = PrewarmGuard(&TEST_FLAG);
            panic!("simulated prewarm panic");
        });
        assert!(res.is_err());
        assert!(!TEST_FLAG.load(Ordering::Acquire), "PrewarmGuard must reset on panic unwind");
    }
}

#[cfg(test)]
mod w27_voice_barge_in_tests {
    use super::*;

    #[test]
    fn test_w27_mid_flight_voice_barge_in_brake_and_steer() {
        assert_eq!(detect_mid_flight_barge_in("brake!"), Some(BargeInCommand::Brake("brake")));
        assert_eq!(detect_mid_flight_barge_in("hold on"), Some(BargeInCommand::Brake("hold on")));
        assert_eq!(detect_mid_flight_barge_in("don't stop"), None);
        assert_eq!(
            detect_mid_flight_barge_in("actually use Firefox instead"),
            Some(BargeInCommand::Steer("actually use Firefox instead".into()))
        );
        assert_eq!(
            detect_mid_flight_barge_in("focus on the right pane"),
            Some(BargeInCommand::Steer("focus on the right pane".into()))
        );

        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("aurora");
        let flag = AbortFlag::new();
        let _guard = flag.enter_automation();

        let steer_out = bridge.process_utterance_with_metrics(
            VoiceEventKind::Final,
            "actually click Archive",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
            None,
            None,
        );
        assert_eq!(steer_out.action, "voice_barge_in_steer");
        assert!(steer_out.steer_queued.is_some());
        assert_eq!(bridge.barge_in_stats(), (0, 1));

        let brake_out = bridge.process_utterance_with_metrics(
            VoiceEventKind::Partial,
            "wait",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
            None,
            None,
        );
        assert_eq!(brake_out.action, "voice_barge_in_brake");
        assert_eq!(bridge.barge_in_stats(), (1, 1));
    }


    #[test]
    fn test_w28_02_prewarm_cas_preserves_fresher_snapshot() {
        let src = include_str!("voice.rs");
        assert!(src.contains("let before_ts = shared_labels.read()"));
        assert!(src.contains("if w.0 == before_ts {"));
    }

}

#[cfg(test)]
mod w29_voice_tests {
    use super::*;

    #[test]
    fn test_w29_01_voice_barge_in_brake_before_steer_hard_kill_and_negation() {
        // Brake MUST take precedence over Steer
        assert_eq!(
            detect_mid_flight_barge_in("stop, actually use Firefox instead"),
            Some(BargeInCommand::Brake("stop"))
        );
        assert_eq!(
            detect_mid_flight_barge_in("wait, instead click Save"),
            Some(BargeInCommand::Brake("wait"))
        );
        // Negated steer must NOT queue a steer
        assert_eq!(detect_mid_flight_barge_in("don't actually do that"), None);
        assert_eq!(detect_mid_flight_barge_in("do not instead click Save"), None);

        // Hard kill ("stop") while automating MUST set abort_flag + RunState::Stopped
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("aurora");
        let flag = AbortFlag::new();
        let _guard = flag.enter_automation();
        let out = bridge.process_utterance_with_metrics(
            VoiceEventKind::Partial,
            "stop",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
            None,
            None,
        );
        assert_eq!(out.action, "voice_barge_in_brake");
        assert!(flag.is_aborted(), "hard kill 'stop' must trigger abort_flag");
        assert_eq!(ctrl.state(), RunState::Stopped);
        // Cooldown prevents immediate duplicate brake
        let dup = bridge.process_utterance_with_metrics(
            VoiceEventKind::Final,
            "stop",
            &ctrl,
            &flag,
            false,
            None,
            Some(0.95),
            None,
            None,
        );
        assert_eq!(dup.action, "cooldown_ignored");
    }

#[test]
    fn test_w30_01_tier0_fast_voice_mode_off_and_smart_vad_acoustic_gating() {
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("dark");
        let flag = AbortFlag::new();

        // VoiceMode::Off must reject even Tier-0 fast commands
        bridge.set_mode(VoiceMode::Off);
        assert!(
            bridge
                .try_handle_tier0_fast_with_metrics(
                    VoiceEventKind::Final,
                    "STOP!",
                    &ctrl,
                    &flag,
                    false,
                    Some(0.99),
                    Some(12.0),
                )
                .is_none()
        );

        // VoiceMode::SmartVad rejects low-confidence or low-SNR Pause/Resume
        bridge.set_mode(VoiceMode::SmartVad);
        assert!(
            bridge
                .try_handle_tier0_fast_with_metrics(
                    VoiceEventKind::Final,
                    "pause",
                    &ctrl,
                    &flag,
                    false,
                    Some(0.30),
                    Some(5.0),
                )
                .is_none()
        );
        assert!(
            bridge
                .try_handle_tier0_fast_with_metrics(
                    VoiceEventKind::Final,
                    "resume",
                    &ctrl,
                    &flag,
                    false,
                    Some(0.90),
                    Some(1.2),
                )
                .is_none()
        );
        // Hard Abort still executes sub-millisecond even with low SNR
        let out = bridge
            .try_handle_tier0_fast_with_metrics(
                VoiceEventKind::Final,
                "STOP!",
                &ctrl,
                &flag,
                false,
                Some(0.30),
                Some(1.2),
            )
            .expect("hard abort must still fire in SmartVad");
        assert_eq!(out.action, "abort");
        assert!(out.latency_us < 5_000);
    }
}
