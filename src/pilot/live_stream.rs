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
            full_frame_tokens: 1024,
            sample_rate_hz: 16_000,
        })
    }

    /// Builds the provider-specific session setup payload without exposing secrets.
    pub fn setup_payload(&self) -> Value {
        let silence_ms = wait_ms(self.eagerness, PhraseKind::Default);
        match self.provider {
            LiveProvider::GeminiLive => json!({
                "setup": {
                    "model": format!("models/{}", self.endpoint.model_id),
                    "generationConfig": {
                        "responseModalities": ["TEXT", "AUDIO"]
                    },
                    "realtimeInputConfig": {
                        "automaticActivityDetection": {
                            "disabled": false,
                            "silenceDurationMs": silence_ms
                        }
                    }
                },
                "route": self.endpoint.sanitized_for_agent()
            }),
            LiveProvider::OpenAiRealtime => json!({
                "type": "session.update",
                "session": {
                    "model": self.endpoint.model_id,
                    "modalities": ["text", "audio"],
                    "turn_detection": {
                        "type": "server_vad",
                        "silence_duration_ms": silence_ms,
                        "interrupt_response": true
                    }
                },
                "route": self.endpoint.sanitized_for_agent()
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
    delta_gate: Option<TiledDeltaGate>,
    metrics: StreamMetrics,
}

impl FullDuplexSession {
    pub fn new(config: LiveSessionConfig) -> Self {
        Self {
            config,
            generation: 0,
            in_flight: false,
            vad_active: false,
            utterance_open: false,
            partial_text: String::new(),
            phrase_kind: PhraseKind::Default,
            last_voice_ms: 0,
            delta_gate: None,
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

    pub fn on_vad_start(&mut self, now_ms: u64) -> StreamDirective {
        self.vad_active = true;
        self.utterance_open = true;
        self.last_voice_ms = now_ms;
        if self.in_flight {
            self.in_flight = false;
            self.generation += 1;
            self.metrics.barge_ins += 1;
            return StreamDirective::CancelInFlight {
                generation: self.generation,
                reason: "voice_barge_in",
            };
        }
        StreamDirective::Continue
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
}
