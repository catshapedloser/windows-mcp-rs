//! Provider-agnostic Full-Duplex Live Multimodal Streaming Adapter.
//!
//! Unites continuous voice input (VAD + partial transcripts + `eagerness.rs`
//! adaptive endpointing + mid-sentence barge-in cancellation + strict
//! irreversible-action gating) with continuous screen/video ingestion via
//! `region_diff::TiledDeltaGate` (>90% vision token reduction, KV-safe).
//!
//! Zero vendor lock-in: builds clean, credential-isolated capability configs
//! for Gemini Live (`BidiGenerateContent`), OpenAI Realtime, and Local Holo4
//! streaming without embedding raw API keys or making unverified cloud calls.

#![forbid(unsafe_code)]

use super::eagerness::{wait_ms, Eagerness, PhraseKind};
use std::sync::{Mutex, OnceLock};

/// Safety classification for mid-utterance actions (`UF-08`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionClass {
    /// Strictly read-only / local preflight (snapshot prefetch, habit match, outline).
    Free,
    /// Reversible mutation (must wait for utterance commit).
    Undoable,
    /// Irreversible external/destructive action (must wait for commit + countdown).
    Committing,
}

/// Strictly `ActionClass::Free` local preflight work emitted during live speech.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightWork {
    WarmAppSnapshot { app: String },
    PreMatchHabit { phrase_prefix: String },
    OutlineControl { label: String },
}

impl PreflightWork {
    /// Compile-time invariant: every preflight variant is strictly `ActionClass::Free`.
    pub const fn class(&self) -> ActionClass {
        ActionClass::Free
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreflightPlan {
    pub generation: u64,
    pub work: Vec<PreflightWork>,
}

/// Warm preflight artifacts handed cleanly to `codex.rs` / `mod.rs` on `CommitUtterance`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WarmPreflight {
    pub warm_app: Option<String>,
    pub matched_habit: Option<String>,
    pub outlined_control: Option<String>,
}

impl WarmPreflight {
    pub fn is_empty(&self) -> bool {
        self.warm_app.is_none()
            && self.matched_habit.is_none()
            && self.outlined_control.is_none()
    }

    pub fn to_context_note(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(ref app) = self.warm_app {
            parts.push(format!("warm_app={app}"));
        }
        if let Some(ref habit) = self.matched_habit {
            parts.push(format!("habit_hint={habit}"));
        }
        if let Some(ref ctrl) = self.outlined_control {
            parts.push(format!("target_hint={ctrl}"));
        }
        Some(format!("[Preflight: {}]", parts.join("; ")))
    }
}

const PREFLIGHT_KNOWN_APPS: &[(&str, &str)] = &[
    ("safari", "Safari"),
    ("chrome", "Google Chrome"),
    ("notes", "Notes"),
    ("calculator", "Calculator"),
    ("finder", "Finder"),
    ("blender", "Blender"),
    ("roblox", "Roblox Studio"),
    ("excel", "Microsoft Excel"),
    ("mail", "Mail"),
    ("freeform", "Freeform"),
    ("terminal", "Terminal"),
];

const PREFLIGHT_CORRECTION_CUES: &[&str] = &[
    "actually",
    "wait no",
    "no,",
    "instead",
    "never mind",
    "scratch that",
];

fn extract_click_target(clause: &str) -> Option<String> {
    for verb in ["click ", "press ", "tap "] {
        if let Some(pos) = clause.rfind(verb) {
            let rest: Vec<&str> = clause[pos + verb.len()..]
                .split_whitespace()
                .take(2)
                .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
                .filter(|w| !w.is_empty() && !matches!(*w, "the" | "on" | "button"))
                .collect();
            if !rest.is_empty() {
                return Some(rest.join(" "));
            }
        }
    }
    None
}

/// Debounced, `ActionClass::Free`-only mid-utterance preflight engine (`UF-08`).
pub struct SpeechPreflightEngine {
    generation: u64,
    debounce_ms: u64,
    last_preflight_ms: u64,
    last_app: Option<String>,
    last_target: Option<String>,
    cached_snapshot_app: Option<(u64, String)>,
    cached_habit: Option<(u64, String)>,
    cached_outline: Option<(u64, String)>,
}

impl SpeechPreflightEngine {
    pub fn new(debounce_ms: u64) -> Self {
        Self {
            generation: 0,
            debounce_ms,
            last_preflight_ms: 0,
            last_app: None,
            last_target: None,
            cached_snapshot_app: None,
            cached_habit: None,
            cached_outline: None,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Evaluates a streaming partial transcript and returns strictly `Free`-class
    /// local preflight work (zero LLM tokens, zero mutations). Mid-sentence self-
    /// corrections bump `generation` and invalidate stale warm state cleanly.
    pub fn on_partial(
        &mut self,
        partial: &str,
        now_ms: u64,
        known_habits: &[&str],
    ) -> Option<PreflightPlan> {
        let trimmed = partial.trim();
        if trimmed.split_whitespace().count() < 2 {
            return None;
        }
        if self.last_preflight_ms > 0
            && now_ms.saturating_sub(self.last_preflight_ms) < self.debounce_ms
        {
            return None;
        }

        let lower = trimmed.to_ascii_lowercase();
        let active_clause = PREFLIGHT_CORRECTION_CUES
            .iter()
            .filter_map(|cue| lower.rfind(cue).map(|pos| &lower[pos + cue.len()..]))
            .max_by_key(|slice| slice.as_ptr() as usize)
            .unwrap_or(&lower);

        let detected_app = PREFLIGHT_KNOWN_APPS
            .iter()
            .filter_map(|(kw, canon)| {
                active_clause
                    .rfind(kw)
                    .map(|pos| (pos, (*canon).to_string()))
            })
            .max_by_key(|(pos, _)| *pos)
            .map(|(_, canon)| canon);

        let detected_target = extract_click_target(active_clause);

        if detected_app != self.last_app && detected_app.is_some() {
            self.generation += 1;
            self.cached_snapshot_app = None;
            self.cached_habit = None;
            self.cached_outline = None;
            self.last_target = None;
        }

        let mut work = Vec::new();
        if let Some(ref app) = detected_app {
            if self.last_app.as_ref() != Some(app) {
                work.push(PreflightWork::WarmAppSnapshot { app: app.clone() });
                self.cached_snapshot_app = Some((self.generation, app.clone()));
                self.last_app = Some(app.clone());
            }
        }
        if let Some(ref tgt) = detected_target {
            if self.last_target.as_ref() != Some(tgt) {
                work.push(PreflightWork::OutlineControl { label: tgt.clone() });
                self.cached_outline = Some((self.generation, tgt.clone()));
                self.last_target = Some(tgt.clone());
            }
        }
        let norm_clause = active_clause.trim();
        if norm_clause.len() >= 8 {
            if let Some(h) = known_habits
                .iter()
                .find(|h| h.to_ascii_lowercase().starts_with(norm_clause))
            {
                if self.cached_habit.as_ref().map(|(_, s)| s.as_str()) != Some(*h) {
                    work.push(PreflightWork::PreMatchHabit {
                        phrase_prefix: (*h).to_string(),
                    });
                    self.cached_habit = Some((self.generation, (*h).to_string()));
                }
            }
        }

        if work.is_empty() {
            return None;
        }
        self.last_preflight_ms = now_ms;
        debug_assert!(work.iter().all(|w| w.class() == ActionClass::Free));
        Some(PreflightPlan {
            generation: self.generation,
            work,
        })
    }

    pub fn take_commit_warm(&mut self) -> WarmPreflight {
        let gen = self.generation;
        let warm = WarmPreflight {
            warm_app: self
                .cached_snapshot_app
                .take()
                .filter(|(g, _)| *g == gen)
                .map(|(_, a)| a),
            matched_habit: self
                .cached_habit
                .take()
                .filter(|(g, _)| *g == gen)
                .map(|(_, h)| h),
            outlined_control: self
                .cached_outline
                .take()
                .filter(|(g, _)| *g == gen)
                .map(|(_, c)| c),
        };
        self.last_app = None;
        self.last_target = None;
        self.last_preflight_ms = 0;
        warm
    }
}

fn pending_preflight_slot() -> &'static Mutex<Option<WarmPreflight>> {
    static SLOT: OnceLock<Mutex<Option<WarmPreflight>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Stores warm `Free`-class preflight context computed during speech for the
/// upcoming committed provider turn (`codex.rs::Link::enqueue`).
pub fn store_pending_preflight(warm: WarmPreflight) {
    if !warm.is_empty() {
        if let Ok(mut slot) = pending_preflight_slot().lock() {
            *slot = Some(warm);
        }
    }
}

/// Drains any pending warm preflight hint when a committed utterance is enqueued.
pub fn take_pending_preflight() -> Option<WarmPreflight> {
    pending_preflight_slot().lock().ok().and_then(|mut s| s.take())
}
use super::region_diff::{DeltaEvent, TiledDeltaGate};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveProvider {
    GeminiLive,
    OpenAiRealtime,
    LocalHolo4,
}

/// Credential-isolated streaming route endpoint (NOCA #3): keeps raw API keys
/// outside the agent runtime by validating an UPPER_SNAKE_CASE env var name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEndpoint {
    pub model_id: String,
    pub endpoint: String,
    pub credential_env: Option<String>,
}

impl LiveEndpoint {
    pub fn new(
        model_id: impl Into<String>,
        endpoint: impl Into<String>,
        credential_env: Option<String>,
    ) -> Result<Self, &'static str> {
        if let Some(ref env_name) = credential_env {
            let trimmed = env_name.trim();
            let looks_like_secret = trimmed.starts_with("sk-")
                || trimmed.starts_with("AIza")
                || trimmed.starts_with("ghp_")
                || trimmed.to_ascii_lowercase().starts_with("bearer ")
                || trimmed.len() > 64;
            let valid_env = !trimmed.is_empty()
                && trimmed
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if looks_like_secret || !valid_env {
                return Err("credential_env must be an UPPER_SNAKE_CASE env var name, never a raw secret");
            }
        }
        Ok(Self {
            model_id: model_id.into(),
            endpoint: endpoint.into(),
            credential_env,
        })
    }

    pub fn sanitized_for_agent(&self) -> Value {
        json!({
            "kind": "LiveStream",
            "model_id": self.model_id,
            "endpoint": self.endpoint,
            "has_credential_env": self.credential_env.is_some(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSessionConfig {
    pub provider: LiveProvider,
    pub endpoint: LiveEndpoint,
    pub eagerness: Eagerness,
    pub delta_tile_px: usize,
    pub delta_threshold: u32,
    pub full_frame_tokens: usize,
    pub sample_rate_hz: u32,
}

impl LiveSessionConfig {
    pub fn new(
        provider: LiveProvider,
        model_id: impl Into<String>,
        url: impl Into<String>,
        credential_env: Option<String>,
        eagerness: Eagerness,
    ) -> Result<Self, &'static str> {
        let endpoint = LiveEndpoint::new(model_id, url, credential_env)?;
        Ok(Self {
            provider,
            endpoint,
            eagerness,
            delta_tile_px: 64,
            delta_threshold: 6,
            full_frame_tokens: 2048,
            sample_rate_hz: 16_000,
        })
    }

    /// Returns sanitized local-only route metadata for diagnostics/UI without
    /// polluting wire-level cloud WebSocket setup payloads.
    #[allow(dead_code)]
    pub fn route_metadata(&self) -> Value {
        self.endpoint.sanitized_for_agent()
    }

    /// Builds the strict wire-protocol session setup payload for each provider
    /// (zero raw secrets; zero invalid top-level `"route"` keys on Gemini Live /
    /// OpenAI Realtime wire frames).
    pub fn setup_payload(&self) -> Value {
        let silence_ms = wait_ms(self.eagerness, PhraseKind::Default);
        let semantic_eagerness = match self.eagerness {
            Eagerness::High => "high",
            Eagerness::Medium => "auto",
            Eagerness::Low => "low",
        };
        match self.provider {
            LiveProvider::GeminiLive => json!({
                "setup": {
                    "model": format!("models/{}", self.endpoint.model_id),
                    "generationConfig": {
                        "responseModalities": ["TEXT", "AUDIO"]
                    },
                    "realtimeInputConfig": {
                        "activityHandling": "START_OF_ACTIVITY_INTERRUPTS",
                        "automaticActivityDetection": {
                            "disabled": false,
                            "silenceDurationMs": silence_ms
                        }
                    }
                }
            }),
            LiveProvider::OpenAiRealtime => json!({
                "type": "session.update",
                "session": {
                    "model": self.endpoint.model_id,
                    "modalities": ["text", "audio"],
                    "turn_detection": {
                        "type": "semantic_vad",
                        "eagerness": semantic_eagerness,
                        "interrupt_response": true
                    }
                }
            }),
            LiveProvider::LocalHolo4 => json!({
                "type": "local.live_stream.setup",
                "model": self.endpoint.model_id,
                "eagerness": format!("{:?}", self.eagerness),
                "silence_duration_ms": silence_ms,
                "delta_tile_px": self.delta_tile_px,
                "delta_threshold": self.delta_threshold,
                "max_vision_tokens": self.full_frame_tokens,
                "route": self.endpoint.sanitized_for_agent()
            }),
        }
    }
}

/// Builds an OpenAI Realtime `conversation.item.truncate` wire frame synced to
/// locally played assistant audio (`audio_end_ms`) for barge-in context trimming.
pub fn build_openai_truncate_payload(item_id: &str, audio_end_ms: u64) -> Value {
    json!({
        "type": "conversation.item.truncate",
        "item_id": item_id,
        "content_index": 0,
        "audio_end_ms": audio_end_ms,
    })
}

/// Result of handling an inbound provider WebSocket interrupt/control event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInterruptAction {
    pub flush_playback: bool,
    pub tripped_voice_fence_epoch: Option<u64>,
    pub outbound_frames: Vec<Value>,
}

/// Returns a safe blueprint of supported full-duplex live streaming providers
/// for diagnostics and UI capability discovery (never includes raw secrets).
pub fn provider_blueprints(eagerness: Eagerness) -> Vec<Value> {
    let entries = [
        (
            LiveProvider::GeminiLive,
            "gemini-live-2.5-flash",
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
            Some("GEMINI_API_KEY".to_owned()),
        ),
        (
            LiveProvider::OpenAiRealtime,
            "gpt-realtime",
            "wss://api.openai.com/v1/realtime",
            Some("OPENAI_API_KEY".to_owned()),
        ),
        (
            LiveProvider::LocalHolo4,
            "holo4",
            "local://llama-server",
            None,
        ),
    ];
    entries
        .into_iter()
        .filter_map(|(prov, model, url, env)| {
            LiveSessionConfig::new(prov, model, url, env, eagerness)
                .ok()
                .map(|c| c.setup_payload())
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamDirective {
    /// No state transition needed yet.
    Continue,
    /// Mid-sentence barge-in detected: cancel any active output/action from prior generation.
    CancelInFlight { generation: u64, reason: &'static str },
    /// Adaptive endpointing settled: full utterance ready for execution.
    CommitUtterance { generation: u64, text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionGate {
    Allow,
    HoldUntilSettled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamMetrics {
    pub frames_seen: u64,
    pub frames_emitted: u64,
    pub vision_tokens_naive: usize,
    pub vision_tokens_emitted: usize,
    pub barge_ins: u64,
    pub commits: u64,
}

impl StreamMetrics {
    pub fn token_savings_pct(&self) -> f64 {
        if self.vision_tokens_naive == 0 {
            return 0.0;
        }
        100.0 * (self.vision_tokens_naive.saturating_sub(self.vision_tokens_emitted)) as f64
            / self.vision_tokens_naive as f64
    }
}

/// Full-duplex multimodal session state machine combining adaptive voice
/// endpointing, barge-in cancellation, irreversible-action gating, and tiled
/// screen-delta token compression.
pub struct FullDuplexSession {
    config: LiveSessionConfig,
    generation: u64,
    in_flight: bool,
    vad_active: bool,
    utterance_open: bool,
    partial_text: String,
    phrase_kind: PhraseKind,
    last_voice_ms: u64,
    playback_item_id: Option<String>,
    playback_audio_ms: u64,
    playback_flushed_count: u64,
    delta_gate: Option<TiledDeltaGate>,
    video_cadence: super::video_cadence::AdaptiveVideoCadence,
    barge_in_guard: super::barge_in::AcousticBargeInGuard,
    partial_binder: super::partial_binder::LivePartialTargetBinder,
    preflight: SpeechPreflightEngine,
    compactor: super::live_compactor::LiveSessionCompactor,
    metrics: StreamMetrics,
}

impl FullDuplexSession {
    pub fn new(config: LiveSessionConfig) -> Self {
        let full_tokens = config.full_frame_tokens;
        let comp_lane = super::live_compactor::LiveProviderLane::from(config.provider);
        Self {
            config,
            generation: 0,
            in_flight: false,
            vad_active: false,
            utterance_open: false,
            partial_text: String::new(),
            phrase_kind: PhraseKind::Default,
            last_voice_ms: 0,
            playback_item_id: None,
            playback_audio_ms: 0,
            playback_flushed_count: 0,
            delta_gate: None,
            video_cadence: super::video_cadence::AdaptiveVideoCadence::new(
                full_tokens,
                full_tokens.saturating_mul(12),
            ),
            barge_in_guard: super::barge_in::AcousticBargeInGuard::default(),
            partial_binder: super::partial_binder::LivePartialTargetBinder::new(),
            preflight: SpeechPreflightEngine::new(120),
            compactor: super::live_compactor::LiveSessionCompactor::new(
                comp_lane,
                "CircuitPaw Pilot Live Session: strict safety and zero retention",
            ),
            metrics: StreamMetrics::default(),
        }
    }

    pub fn attach_video_gate(
        &mut self,
        width: usize,
        height: usize,
        bpp: usize,
    ) -> Result<(), &'static str> {
        self.delta_gate = Some(TiledDeltaGate::new(
            width,
            height,
            bpp,
            self.config.delta_tile_px,
            self.config.delta_threshold,
            self.config.full_frame_tokens,
        )?);
        Ok(())
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn metrics(&self) -> StreamMetrics {
        self.metrics
    }

    pub fn mark_in_flight(&mut self, active: bool) {
        self.in_flight = active;
    }

    /// Strict safety gate: irreversible actions (send/delete/pay/submit) MUST
    /// wait until VAD is quiet and no partial utterance is still open.
    pub fn gate_action(&self, irreversible: bool) -> ActionGate {
        if irreversible && (self.vad_active || self.utterance_open) {
            ActionGate::HoldUntilSettled
        } else {
            ActionGate::Allow
        }
    }

    /// Strict runtime `ActionClass` gate (`UF-08`): only `ActionClass::Free` may run
    /// while the user is still speaking (`vad_active || utterance_open`).
    pub fn may_execute(&self, class: ActionClass) -> bool {
        match class {
            ActionClass::Free => true,
            ActionClass::Undoable | ActionClass::Committing => {
                !(self.vad_active || self.utterance_open)
            }
        }
    }

    /// Evaluates a live partial transcript for both barge-in and debounced
    /// `ActionClass::Free`-only local preflight (zero LLM calls, zero mutations).
    pub fn on_partial_with_preflight(
        &mut self,
        text: &str,
        kind: PhraseKind,
        now_ms: u64,
        known_habits: &[&str],
    ) -> (StreamDirective, Option<PreflightPlan>) {
        let dir = self.on_partial_transcript(text, kind, now_ms);
        let plan = self.preflight.on_partial(text, now_ms, known_habits);
        (dir, plan)
    }

    /// Drains any validated warm preflight artifacts matched to the final generation.
    pub fn commit_warm_preflight(&mut self) -> WarmPreflight {
        self.preflight.take_commit_warm()
    }

    pub fn on_vad_start(&mut self, now_ms: u64) -> StreamDirective {
        self.vad_active = true;
        self.utterance_open = true;
        self.last_voice_ms = now_ms;
        if self.in_flight {
            self.in_flight = false;
            self.generation += 1;
            self.metrics.barge_ins += 1;
            let _ = super::zero_gap::trip_voice_barge_in_fence("voice_barge_in");
            return StreamDirective::CancelInFlight {
                generation: self.generation,
                reason: "voice_barge_in",
            };
        }
        StreamDirective::Continue
    }

    /// Records locally rendered assistant TTS playback progress for OpenAI Realtime
    /// `conversation.item.truncate(audio_end_ms)` context synchronization on barge-in.
    pub fn on_assistant_audio_progress(&mut self, item_id: &str, played_ms: u64) {
        self.playback_item_id = Some(item_id.to_string());
        self.playback_audio_ms = played_ms;
    }

    pub fn playback_flushed_count(&self) -> u64 {
        self.playback_flushed_count
    }

    /// Handles inbound provider WebSocket events:
    /// - Gemini Live `serverContent.interrupted == true`: flushes local playback and trips
    ///   `zero_gap::PreconditionFence` immediately (`< 10 ms` local batch abort).
    /// - OpenAI Realtime `input_audio_buffer.speech_started`: flushes local playback, trips
    ///   `zero_gap::PreconditionFence`, and emits `response.cancel` plus
    ///   `conversation.item.truncate(audio_end_ms)` when an assistant audio item was playing.
    pub fn on_server_event(&mut self, event: &Value, now_ms: u64) -> ServerInterruptAction {
        let gemini_interrupted = event
            .pointer("/serverContent/interrupted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if gemini_interrupted {
            self.in_flight = false;
            self.playback_item_id = None;
            self.playback_audio_ms = 0;
            self.playback_flushed_count = self.playback_flushed_count.saturating_add(1);
            self.generation += 1;
            self.metrics.barge_ins += 1;
            self.last_voice_ms = now_ms;
            let ep = super::zero_gap::trip_voice_barge_in_fence("gemini_server_content_interrupted");
            return ServerInterruptAction {
                flush_playback: true,
                tripped_voice_fence_epoch: Some(ep),
                outbound_frames: Vec::new(),
            };
        }

        let ev_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if ev_type == "input_audio_buffer.speech_started" {
            self.vad_active = true;
            self.utterance_open = true;
            self.in_flight = false;
            self.last_voice_ms = now_ms;
            self.playback_flushed_count = self.playback_flushed_count.saturating_add(1);
            self.generation += 1;
            self.metrics.barge_ins += 1;
            let ep = super::zero_gap::trip_voice_barge_in_fence("openai_speech_started");
            let mut outbound_frames = vec![json!({"type": "response.cancel"})];
            if let Some(item_id) = self.playback_item_id.take() {
                let end_ms = self.playback_audio_ms;
                self.playback_audio_ms = 0;
                outbound_frames.push(build_openai_truncate_payload(&item_id, end_ms));
            }
            return ServerInterruptAction {
                flush_playback: true,
                tripped_voice_fence_epoch: Some(ep),
                outbound_frames,
            };
        }

        ServerInterruptAction {
            flush_playback: false,
            tripped_voice_fence_epoch: None,
            outbound_frames: Vec::new(),
        }
    }

    pub fn on_partial_transcript(
        &mut self,
        text: &str,
        kind: PhraseKind,
        now_ms: u64,
    ) -> StreamDirective {
        self.partial_text = text.trim().to_owned();
        self.phrase_kind = kind;
        self.utterance_open = !self.partial_text.is_empty();
        self.last_voice_ms = now_ms;
        if self.in_flight && !self.partial_text.is_empty() {
            self.in_flight = false;
            self.generation += 1;
            self.metrics.barge_ins += 1;
            return StreamDirective::CancelInFlight {
                generation: self.generation,
                reason: "superseding_partial_transcript",
            };
        }
        StreamDirective::Continue
    }

    pub fn on_vad_end(&mut self, now_ms: u64) {
        self.vad_active = false;
        self.last_voice_ms = now_ms;
    }

    /// Adaptive endpointing driven directly by `eagerness.rs::wait_ms`.
    pub fn poll_endpoint(&mut self, now_ms: u64) -> StreamDirective {
        if !self.utterance_open || self.vad_active || self.partial_text.is_empty() {
            return StreamDirective::Continue;
        }
        let needed_ms = wait_ms(self.config.eagerness, self.phrase_kind);
        if now_ms.saturating_sub(self.last_voice_ms) < needed_ms {
            return StreamDirective::Continue;
        }
        self.utterance_open = false;
        self.generation += 1;
        self.metrics.commits += 1;
        let text = std::mem::take(&mut self.partial_text);
        StreamDirective::CommitUtterance {
            generation: self.generation,
            text,
        }
    }

    pub fn on_final_transcript(&mut self, text: &str) -> StreamDirective {
        self.vad_active = false;
        self.utterance_open = false;
        self.partial_text.clear();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return StreamDirective::Continue;
        }
        self.generation += 1;
        self.metrics.commits += 1;
        StreamDirective::CommitUtterance {
            generation: self.generation,
            text: trimmed.to_owned(),
        }
    }

    /// Feeds one raw RGB/RGBA/BGRA frame through `TiledDeltaGate`. Drops idle
    /// frames (`Ok(None)`) and updates cumulative vision-token compression metrics.
    pub fn on_video_frame(
        &mut self,
        pixels: &[u8],
        timestamp_ms: u64,
    ) -> Result<Option<DeltaEvent>, &'static str> {
        let Some(gate) = self.delta_gate.as_mut() else {
            return Err("video delta gate not attached");
        };
        self.metrics.frames_seen += 1;
        self.metrics.vision_tokens_naive += self.config.full_frame_tokens;
        let ev = gate.ingest(pixels, timestamp_ms)?;
        if let Some(ref delta) = ev {
            self.metrics.frames_emitted += 1;
            self.metrics.vision_tokens_emitted += delta.est_vision_tokens;
        }
        Ok(ev)
    }

    /// Evaluates one perception frame signal through `AF-24` `AdaptiveVideoCadence`.
    /// Enforces `privacy_blanked -> DropPrivacyBlanked` (`0` tokens/bytes emitted),
    /// spinner immunity, adaptive motion tiers, and rolling 60 s token budgets.
    pub fn evaluate_video_cadence(
        &mut self,
        sig: super::video_cadence::FrameSignal,
    ) -> super::video_cadence::CadenceDecision {
        let decision = self.video_cadence.evaluate(sig);
        self.metrics.frames_seen += 1;
        match decision {
            super::video_cadence::CadenceDecision::DropPrivacyBlanked => {}
            super::video_cadence::CadenceDecision::SkipSpinnerNoise
            | super::video_cadence::CadenceDecision::SkipUnchangedOrThrottled { .. } => {
                self.metrics.vision_tokens_naive += self.config.full_frame_tokens;
            }
            super::video_cadence::CadenceDecision::EmitDirtyCrop { est_tokens, .. }
            | super::video_cadence::CadenceDecision::EmitKeyframe { est_tokens, .. } => {
                self.metrics.vision_tokens_naive += self.config.full_frame_tokens;
                self.metrics.frames_emitted += 1;
                self.metrics.vision_tokens_emitted += est_tokens;
            }
        }
        decision
    }

    pub fn video_cadence_tier(&self) -> super::video_cadence::MotionTier {
        self.video_cadence.tier()
    }

    /// Notifies the `UF-16` acoustic echo guard that Pilot started speaking TTS.
    pub fn on_tts_started(&mut self, spoken_text: &str) {
        self.barge_in_guard.on_tts_started(spoken_text);
    }

    /// Notifies the `UF-16` acoustic echo guard that Pilot finished speaking TTS.
    pub fn on_tts_ended(&mut self, now_ms: u64) {
        self.barge_in_guard.on_tts_ended(now_ms);
    }

    /// Evaluates an incoming mic transcript through the `UF-16` echo guard before
    /// routing into barge-in cancellation or partial transcript handling.
    pub fn on_guarded_mic_transcript(
        &mut self,
        raw_transcript: &str,
        kind: PhraseKind,
        now_ms: u64,
        mic_above_tts_ratio: f32,
    ) -> (super::barge_in::BargeInDecision, StreamDirective) {
        let decision = self.barge_in_guard.evaluate_mic_transcript(
            raw_transcript,
            now_ms,
            mic_above_tts_ratio,
        );
        let directive = match &decision {
            super::barge_in::BargeInDecision::SuppressSelfEcho { .. } => StreamDirective::Continue,
            super::barge_in::BargeInDecision::CutTtsAndExecuteImmediate { .. } => {
                self.in_flight = false;
                self.generation += 1;
                self.metrics.barge_ins += 1;
                self.partial_binder.clear();
                let _ = super::zero_gap::trip_voice_barge_in_fence("acoustic_instant_pierce");
                StreamDirective::CancelInFlight {
                    generation: self.generation,
                    reason: "acoustic_instant_pierce",
                }
            }
            super::barge_in::BargeInDecision::CutTtsAndSteer { .. } => {
                self.on_partial_transcript(raw_transcript, kind, now_ms)
            }
            super::barge_in::BargeInDecision::PassThrough => {
                self.on_partial_transcript(raw_transcript, kind, now_ms)
            }
        };
        (decision, directive)
    }

    /// Pre-binds an unambiguous spoken UI target during live partial ASR (`AF-30`)
    /// with zero mid-speech mutations (`ActionClass::Free` RAM-only pre-bind).
    pub fn on_partial_bind_target(
        &mut self,
        partial: &str,
        candidates: &[super::partial_binder::UiBoxCandidate],
        ring_seq: u64,
        privacy_blanked: bool,
    ) -> super::partial_binder::PartialBindOutcome {
        self.partial_binder
            .on_partial_transcript(partial, candidates, ring_seq, privacy_blanked)
    }

    /// Resolves a pre-bound partial-ASR target at endpointing (`AF-30`), enforcing
    /// frame-drift, privacy, negation/conditional, and hard `Committing` countdown locks.
    pub fn on_commit_bound_target(
        &mut self,
        final_text: &str,
        live_ring_seq: u64,
        max_frame_drift: u64,
        privacy_blanked: bool,
    ) -> super::partial_binder::CommitLaunchDecision {
        self.partial_binder.on_commit_endpoint(
            final_text,
            live_ring_seq,
            max_frame_drift,
            privacy_blanked,
        )
    }

    /// Ingests one live audio+screen turn into the rolling `AF-41` session compactor.
    /// Syncs epoch rebases to `local_slot_pin` so `llama-server` drops stale KV prefixes cleanly.
    pub fn ingest_live_turn(
        &mut self,
        turn: super::live_compactor::LiveTurn,
    ) -> super::live_compactor::IngestOutcome {
        let out = self.compactor.ingest(turn);
        if let super::live_compactor::IngestOutcome::AppendedAndRebasedEpoch { new_kv_epoch } = out
        {
            let _ = super::local_slot_pin::advance_global_kv_epoch(new_kv_epoch);
        }
        out
    }

    pub fn render_live_context(&self) -> super::live_compactor::RenderedLiveContext {
        self.compactor.render()
    }

    pub fn panic_wipe_context(&mut self) -> usize {
        let cleared = self.compactor.panic_wipe();
        let _ = super::local_slot_pin::advance_global_kv_epoch(self.compactor.kv_epoch());
        cleared
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_blueprints_cover_gemini_openai_and_local_without_leaking_secrets() {
        let list = provider_blueprints(Eagerness::High);
        assert_eq!(list.len(), 3);
        let joined = Value::Array(list.clone()).to_string();
        assert!(joined.contains("BidiGenerateContent") || joined.contains("realtimeInputConfig"));
        assert!(joined.contains("session.update"));
        assert!(joined.contains("local.live_stream.setup"));
        assert!(!joined.contains("GEMINI_API_KEY"));
        assert!(!joined.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn full_duplex_barge_in_cancels_in_flight_and_gates_irreversible_until_settled() {
        let cfg = LiveSessionConfig::new(
            LiveProvider::LocalHolo4,
            "holo4",
            "local://llama-server",
            None,
            Eagerness::High,
        )
        .unwrap();
        let mut s = FullDuplexSession::new(cfg);

        // 1. Mid-turn barge-in while an action is in flight cancels prior generation.
        s.mark_in_flight(true);
        let d = s.on_vad_start(100);
        assert_eq!(
            d,
            StreamDirective::CancelInFlight {
                generation: 1,
                reason: "voice_barge_in"
            }
        );

        // 2. While speaking partially, reversible read is allowed, irreversible send is HELD.
        let _ = s.on_partial_transcript("delete the draft and...", PhraseKind::TrailingOff, 200);
        assert_eq!(s.gate_action(false), ActionGate::Allow);
        assert_eq!(s.gate_action(true), ActionGate::HoldUntilSettled);

        // 3. VAD ends; trailing-off respects eagerness HIGH floor (5000 ms).
        s.on_vad_end(300);
        assert_eq!(s.poll_endpoint(2_000), StreamDirective::Continue);
        assert_eq!(s.gate_action(true), ActionGate::HoldUntilSettled);

        let committed = s.poll_endpoint(5_400);
        assert_eq!(
            committed,
            StreamDirective::CommitUtterance {
                generation: 2,
                text: "delete the draft and...".into()
            }
        );
        assert_eq!(s.gate_action(true), ActionGate::Allow);
        assert_eq!(s.metrics().barge_ins, 1);
        assert_eq!(s.metrics().commits, 1);
        super::super::zero_gap::clear_voice_barge_in_fence();
    }

    #[test]
    fn full_duplex_video_stream_cuts_over_90_percent_vision_tokens_on_idle_plus_toast() {
        let cfg = LiveSessionConfig::new(
            LiveProvider::GeminiLive,
            "gemini-live-2.5-flash",
            "wss://example.invalid/live",
            Some("GEMINI_API_KEY".into()),
            Eagerness::Medium,
        )
        .unwrap();
        let mut s = FullDuplexSession::new(cfg);
        let (w, h) = (640usize, 360usize);
        s.attach_video_gate(w, h, 4).unwrap();
        let mut buf = vec![220u8; w * h * 4];
        for i in 0..20u64 {
            if i == 10 {
                for y in 16..64 {
                    for x in 500..620 {
                        let p = (y * w + x) * 4;
                        buf[p..p + 4].copy_from_slice(&[20, 120, 240, 255]);
                    }
                }
            }
            let _ = s.on_video_frame(&buf, i * 33).unwrap();
        }
        let m = s.metrics();
        assert_eq!(m.frames_seen, 20);
        assert_eq!(m.frames_emitted, 2);
        assert!(m.token_savings_pct() > 90.0, "savings={:.1}%", m.token_savings_pct());
    }

    #[test]
    fn mid_sentence_self_correction_invalidates_stale_preflight_and_blocks_mutations() {
        let cfg = LiveSessionConfig::new(
            LiveProvider::GeminiLive,
            "gemini-2.5-flash",
            "wss://example.invalid/live",
            None,
            Eagerness::Medium,
        )
        .unwrap();
        let mut s = FullDuplexSession::new(cfg);
        let habits = [
            "open notes and create shopping list",
            "open calculator and multiply",
        ];

        s.on_vad_start(100);
        assert!(s.may_execute(ActionClass::Free));
        assert!(!s.may_execute(ActionClass::Undoable));
        assert!(!s.may_execute(ActionClass::Committing));

        let (_, p1) = s.on_partial_with_preflight(
            "open Safari and click submit",
            PhraseKind::Default,
            250,
            &habits,
        );
        let p1 = p1.expect("p1");
        assert!(p1.work.iter().all(|w| w.class() == ActionClass::Free));
        assert!(p1.work.contains(&PreflightWork::WarmAppSnapshot {
            app: "Safari".into()
        }));
        assert!(p1.work.contains(&PreflightWork::OutlineControl {
            label: "submit".into()
        }));
        let gen1 = p1.generation;

        // Mid-sentence self-correction: Safari invalidated, Notes warmed instead!
        let (_, p2) = s.on_partial_with_preflight(
            "open Safari actually no, open Notes and create",
            PhraseKind::Default,
            500,
            &habits,
        );
        let p2 = p2.expect("p2");
        assert!(p2.generation > gen1, "self-correction must bump generation");
        assert!(p2.work.contains(&PreflightWork::WarmAppSnapshot {
            app: "Notes".into()
        }));
        assert!(p2.work.contains(&PreflightWork::PreMatchHabit {
            phrase_prefix: "open notes and create shopping list".into()
        }));

        // Commit utterance unlocks mutations and delivers ONLY the fresh Notes preflight!
        let dir = s.on_final_transcript("open Notes and create shopping list");
        assert!(matches!(dir, StreamDirective::CommitUtterance { .. }));
        assert!(s.may_execute(ActionClass::Undoable));
        assert!(s.may_execute(ActionClass::Committing));

        let warm = s.commit_warm_preflight();
        assert_eq!(warm.warm_app.as_deref(), Some("Notes"));
        assert_eq!(
            warm.matched_habit.as_deref(),
            Some("open notes and create shopping list")
        );
        assert!(warm.outlined_control.is_none());
        assert!(warm.to_context_note().unwrap().contains("warm_app=Notes"));
    }

    #[test]
    fn preflight_debounce_throttles_rapid_partials() {
        let cfg = LiveSessionConfig::new(
            LiveProvider::OpenAiRealtime,
            "gpt-4o-realtime",
            "wss://example.invalid/realtime",
            None,
            Eagerness::Medium,
        )
        .unwrap();
        let mut s = FullDuplexSession::new(cfg);
        let (_, p1) = s.on_partial_with_preflight("open Finder", PhraseKind::Default, 200, &[]);
        assert!(p1.is_some());
        let (_, p2) = s.on_partial_with_preflight(
            "open Finder and click Downloads",
            PhraseKind::Default,
            250,
            &[],
        );
        assert!(p2.is_none(), "within 120ms debounce window");
        let (_, p3) = s.on_partial_with_preflight(
            "open Finder and click Downloads",
            PhraseKind::Default,
            400,
            &[],
        );
        assert!(p3.is_some(), "after debounce expires");
    }

    #[test]
    fn af24_video_cadence_and_uf16_echo_guard_integrate_into_full_duplex_session() {
        let cfg = LiveSessionConfig::new(
            LiveProvider::GeminiLive,
            "gemini-live-2.5-flash",
            "wss://example.invalid/live",
            None,
            Eagerness::Medium,
        )
        .unwrap();
        let mut s = FullDuplexSession::new(cfg);

        // AF-24: privacy_blanked emits 0 tokens even with force_keyframe=true.
        let d_priv = s.evaluate_video_cadence(super::super::video_cadence::FrameSignal {
            now_ms: 100,
            privacy_blanked: true,
            spinner_only: false,
            dirty_tiles: 64,
            total_tiles: 64,
            force_keyframe: true,
        });
        assert_eq!(d_priv, super::super::video_cadence::CadenceDecision::DropPrivacyBlanked);
        assert_eq!(s.metrics().vision_tokens_emitted, 0);
        assert_eq!(s.video_cadence_tier(), super::super::video_cadence::MotionTier::Idle);

        // UF-16: TTS self-echo never cancels in-flight work; "stop" pierces at 0 ms.
        s.mark_in_flight(true);
        s.on_tts_started("Opening the quarterly report in Mail. Say stop anytime.");
        let (dec_echo, dir_echo) = s.on_guarded_mic_transcript(
            "quarterly report in Mail",
            PhraseKind::Default,
            500,
            f32::NAN,
        );
        assert!(matches!(
            dec_echo,
            super::super::barge_in::BargeInDecision::SuppressSelfEcho { .. }
        ));
        assert_eq!(dir_echo, StreamDirective::Continue);
        assert_eq!(s.metrics().barge_ins, 0);

        let (dec_stop, dir_stop) =
            s.on_guarded_mic_transcript("stop", PhraseKind::Default, 600, 1.0);
        assert_eq!(
            dec_stop,
            super::super::barge_in::BargeInDecision::CutTtsAndExecuteImmediate {
                command: "stop".into()
            }
        );
        assert!(matches!(
            dir_stop,
            StreamDirective::CancelInFlight {
                reason: "acoustic_instant_pierce",
                ..
            }
        ));
        s.on_tts_ended(600);
        super::super::zero_gap::clear_voice_barge_in_fence();
    }

    #[test]
    fn full_duplex_session_integrates_rolling_compactor_privacy_drop_and_wipe() {
        let cfg = LiveSessionConfig::new(
            LiveProvider::LocalHolo4,
            "holo4",
            "local://llama-server",
            None,
            Eagerness::Medium,
        )
        .unwrap();
        let mut s = FullDuplexSession::new(cfg);

        assert_eq!(
            s.ingest_live_turn(super::super::live_compactor::LiveTurn {
                seq: 1,
                timestamp_ms: 1_000,
                app: "1Password".into(),
                audio_transcript: "secret master pass".into(),
                screen_summary: "Vault locked".into(),
                verified_action: None,
                open_constraint: None,
                privacy_blanked: true,
            }),
            super::super::live_compactor::IngestOutcome::DroppedPrivacyBlanked
        );

        for seq in 2..=15u64 {
            let _ = s.ingest_live_turn(super::super::live_compactor::LiveTurn {
                seq,
                timestamp_ms: seq * 2_000,
                app: "Notes".into(),
                audio_transcript: format!("Check draft section {seq}"),
                screen_summary: format!("Notes editor line {seq}"),
                verified_action: Some(format!("checked_{seq}")),
                open_constraint: (seq == 2).then(|| "keep bullet order".into()),
                privacy_blanked: false,
            });
        }
        let ctx = s.render_live_context();
        assert!(ctx.sealed_segments >= 1);
        assert!(ctx.full_prompt.contains("keep bullet order"));
        assert!(!ctx.full_prompt.contains("1Password"));
        assert_eq!(ctx.privacy_dropped_turns, 1);

        let prev_epoch = ctx.kv_epoch;
        assert!(s.panic_wipe_context() > 0);
        let wiped = s.render_live_context();
        assert_eq!(wiped.sealed_segments, 0);
        assert_eq!(wiped.hot_turns, 0);
        assert_eq!(wiped.kv_epoch, prev_epoch + 1);
    }

    #[test]
    fn test_v095_wire_setup_strips_invalid_route_and_handles_interrupt_and_truncate() {
        let bps = provider_blueprints(Eagerness::High);
        assert_eq!(bps.len(), 3);

        // 1. Gemini Live setup payload: ZERO top-level "route", includes activityHandling interrupt mode.
        let gemini = &bps[0];
        assert!(gemini.get("route").is_none(), "Gemini Live wire setup must omit top-level route");
        assert_eq!(
            gemini.pointer("/setup/realtimeInputConfig/activityHandling"),
            Some(&json!("START_OF_ACTIVITY_INTERRUPTS"))
        );

        // 2. OpenAI Realtime setup payload: ZERO top-level "route", semantic_vad + interrupt_response.
        let openai = &bps[1];
        assert!(openai.get("route").is_none(), "OpenAI Realtime wire setup must omit top-level route");
        assert_eq!(openai["type"], json!("session.update"));
        assert_eq!(
            openai.pointer("/session/turn_detection/type"),
            Some(&json!("semantic_vad"))
        );
        assert_eq!(
            openai.pointer("/session/turn_detection/eagerness"),
            Some(&json!("high"))
        );
        assert_eq!(
            openai.pointer("/session/turn_detection/interrupt_response"),
            Some(&json!(true))
        );

        // 3. Gemini serverContent.interrupted flushes playback & trips zero_gap PreconditionFence.
        super::super::zero_gap::clear_voice_barge_in_fence();
        let g_cfg = LiveSessionConfig::new(
            LiveProvider::GeminiLive,
            "gemini-live-2.5-flash",
            "wss://example.invalid/live",
            Some("GEMINI_API_KEY".into()),
            Eagerness::Medium,
        )
        .unwrap();
        let mut g_sess = FullDuplexSession::new(g_cfg);
        g_sess.on_assistant_audio_progress("g-turn-1", 840);
        let g_act = g_sess.on_server_event(&json!({"serverContent": {"interrupted": true}}), 1_000);
        assert!(g_act.flush_playback);
        assert!(g_act.tripped_voice_fence_epoch.is_some());
        assert_eq!(g_sess.playback_flushed_count(), 1);
        assert!(super::super::zero_gap::is_voice_barge_in_active());
        super::super::zero_gap::clear_voice_barge_in_fence();

        // 4. OpenAI speech_started flushes playback, emits response.cancel + conversation.item.truncate(audio_end_ms),
        //    and trips zero_gap PreconditionFence.
        let o_cfg = LiveSessionConfig::new(
            LiveProvider::OpenAiRealtime,
            "gpt-realtime",
            "wss://example.invalid/realtime",
            Some("OPENAI_API_KEY".into()),
            Eagerness::Medium,
        )
        .unwrap();
        let mut o_sess = FullDuplexSession::new(o_cfg);
        o_sess.on_assistant_audio_progress("item_abc123", 1_420);
        let o_act = o_sess.on_server_event(&json!({"type": "input_audio_buffer.speech_started"}), 2_000);
        assert!(o_act.flush_playback);
        assert!(o_act.tripped_voice_fence_epoch.is_some());
        assert_eq!(o_act.outbound_frames.len(), 2);
        assert_eq!(o_act.outbound_frames[0], json!({"type": "response.cancel"}));
        assert_eq!(
            o_act.outbound_frames[1],
            json!({
                "type": "conversation.item.truncate",
                "item_id": "item_abc123",
                "content_index": 0,
                "audio_end_ms": 1420
            })
        );
        assert!(super::super::zero_gap::is_voice_barge_in_active());
        super::super::zero_gap::clear_voice_barge_in_fence();
    }
}
