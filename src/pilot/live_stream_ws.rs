//! Credential-Isolated Full-Duplex Bidirectional WebSocket Driver (`AF-14`).
//!
//! Real RFC 6455 bidirectional WebSocket transport built strictly on existing
//! cross-platform `tungstenite` (`Cargo.toml`, zero new crates):
//! - Enforces NOCA #3 credential isolation (`IsolatedCredential` accepts ONLY
//!   an `UPPER_SNAKE_CASE` env var name, resolves secrets strictly inside the
//!   RFC 6455 HTTP Upgrade header builder, and NEVER emits secret values into
//!   wire payloads, logs, or error strings).
//! - Multiplexes `Setup`, `AudioChunk`, `VideoDelta`, `BargeInCancel`,
//!   `ServerToken`, and `ServerCancelled` frames over real RFC 6455 WebSocket
//!   connections with bounded exponential reconnect backoff (`250 ms -> 16 s`).
//! - Includes `run_loopback_rfc6455_selftest` exposed via `--verify-live-ws`
//!   for real loopback RFC 6455 smoke & RTT verification (zero faked cloud calls).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::handshake::client::generate_key;
use tungstenite::http::Request;
use tungstenite::protocol::WebSocket;
use tungstenite::Message;

use super::live_stream::LiveProvider;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolatedCredential {
    env_name: String,
}

impl IsolatedCredential {
    pub fn from_env_name(name: &str) -> Result<Self, &'static str> {
        let t = name.trim();
        let looks_secret = t.starts_with("sk-")
            || t.starts_with("AIza")
            || t.starts_with("ghp_")
            || t.to_ascii_lowercase().starts_with("bearer ")
            || t.len() > 64;
        let valid_ident = !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if looks_secret || !valid_ident {
            return Err("credential must be an UPPER_SNAKE_CASE env var name, never a raw secret");
        }
        Ok(Self {
            env_name: t.to_owned(),
        })
    }

    pub fn env_name(&self) -> &str {
        &self.env_name
    }

    /// Resolves secret strictly inside the RFC 6455 handshake header builder.
    pub fn build_auth_header<F>(
        &self,
        provider: LiveProvider,
        lookup: F,
    ) -> Result<(&'static str, String), &'static str>
    where
        F: FnOnce(&str) -> Option<String>,
    {
        let secret = lookup(&self.env_name)
            .filter(|s| !s.trim().is_empty())
            .ok_or("credential env var is unset or empty")?;
        Ok(match provider {
            LiveProvider::GeminiLive => ("x-goog-api-key", secret),
            LiveProvider::OpenAiRealtime | LiveProvider::LocalHolo4 => {
                ("Authorization", format!("Bearer {secret}"))
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveWireFrame {
    Setup {
        provider: String,
        model: String,
    },
    AudioChunk {
        gen: u64,
        seq: u32,
        samples: usize,
    },
    VideoDelta {
        gen: u64,
        dirty_tiles: u16,
        tokens: u16,
    },
    BargeInCancel {
        gen: u64,
        reason: String,
    },
    ServerToken {
        gen: u64,
        text: String,
    },
    ServerCancelled {
        gen: u64,
    },
}

impl LiveWireFrame {
    pub fn to_ws_message(&self) -> Result<Message, String> {
        let txt = serde_json::to_string(self).map_err(|e| format!("encode frame: {e}"))?;
        Ok(Message::Text(txt))
    }

    pub fn from_ws_message(msg: Message) -> Result<Self, String> {
        match msg {
            Message::Text(txt) => {
                serde_json::from_str(&txt).map_err(|e| format!("decode frame: {e}"))
            }
            other => Err(format!("unexpected non-text WS frame: {other:?}")),
        }
    }
}

/// Bounded exponential reconnect backoff schedule (`250 ms -> 500 ms -> ... -> 16 s` cap).
pub fn reconnect_backoff_ms(attempt: u32) -> u64 {
    let shift = attempt.min(6);
    250u64.saturating_mul(1u64 << shift).min(16_000)
}

pub struct LiveWsClient {
    socket: WebSocket<TcpStream>,
}

impl LiveWsClient {
    /// Connects over TCP + real RFC 6455 HTTP Upgrade handshake, attaching the
    /// isolated provider credential header strictly on the handshake request.
    pub fn connect_with_lookup<F>(
        addr: &str,
        ws_url: &str,
        provider: LiveProvider,
        credential: &IsolatedCredential,
        lookup: F,
    ) -> Result<Self, String>
    where
        F: FnOnce(&str) -> Option<String>,
    {
        let (hdr_name, hdr_val) = credential
            .build_auth_header(provider, lookup)
            .map_err(|e| format!("credential isolation error: {e}"))?;
        let parsed = url::Url::parse(ws_url).map_err(|e| format!("invalid ws url: {e}"))?;
        let host_hdr = match parsed.port() {
            Some(p) => format!("{}:{p}", parsed.host_str().unwrap_or("127.0.0.1")),
            None => parsed.host_str().unwrap_or("127.0.0.1").to_owned(),
        };

        let stream = TcpStream::connect(addr).map_err(|e| format!("ws tcp connect: {e}"))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let req = Request::builder()
            .uri(ws_url)
            .header("Host", host_hdr)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", generate_key())
            .header(hdr_name, hdr_val)
            .body(())
            .map_err(|e| format!("ws request build: {e}"))?;

        let (socket, _resp) = tungstenite::client(req, stream)
            .map_err(|_| "RFC 6455 WebSocket handshake failed (credentials redacted)".to_string())?;
        Ok(Self { socket })
    }

    pub fn send_frame(&mut self, frame: &LiveWireFrame) -> Result<(), String> {
        let msg = frame.to_ws_message()?;
        self.socket
            .send(msg)
            .map_err(|e| format!("ws send error: {e}"))
    }

    pub fn recv_frame(&mut self) -> Result<LiveWireFrame, String> {
        let msg = self
            .socket
            .read()
            .map_err(|e| format!("ws recv error: {e}"))?;
        LiveWireFrame::from_ws_message(msg)
    }

    pub fn close(mut self) {
        let _ = self.socket.close(None);
    }
}

/// Real loopback RFC 6455 bidirectional WebSocket self-test (`--verify-live-ws`).
/// Proves handshake auth-header isolation, zero secret leaks, real RFC 6455
/// duplex framing (`VideoDelta` + instant `BargeInCancel` preemption), and RTT.
pub fn run_loopback_rfc6455_selftest(cycles: u64) -> Result<Value, String> {
    let cycles = cycles.clamp(1, 2_000);
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;

    let synthetic_secret = "SYNTHETIC_LOOPBACK_WS_TOKEN_ONLY";
    let expected_hdr = format!("Bearer {synthetic_secret}");

    let server = thread::spawn(move || -> Result<(bool, bool), String> {
        let (stream, _) = listener.accept().map_err(|e| format!("accept: {e}"))?;
        let _ = stream.set_nodelay(true);
        let mut auth_verified = false;
        let mut ws = tungstenite::accept_hdr(
            stream,
            |req: &tungstenite::handshake::server::Request,
             resp: tungstenite::handshake::server::Response| {
                if let Some(val) = req.headers().get("Authorization").and_then(|v| v.to_str().ok())
                {
                    if val == expected_hdr {
                        auth_verified = true;
                    }
                }
                Ok(resp)
            },
        )
        .map_err(|e| format!("server RFC 6455 accept: {e}"))?;

        let mut secret_leaked = false;
        while let Ok(msg) = ws.read() {
            if msg.is_close() {
                break;
            }
            if let Message::Text(ref raw) = msg {
                if raw.contains(synthetic_secret) {
                    secret_leaked = true;
                }
            }
            let frame = LiveWireFrame::from_ws_message(msg)?;
            let reply = match frame {
                LiveWireFrame::Setup { .. } => LiveWireFrame::ServerToken {
                    gen: 1,
                    text: "ready".into(),
                },
                LiveWireFrame::VideoDelta {
                    gen, dirty_tiles, ..
                } => LiveWireFrame::ServerToken {
                    gen,
                    text: format!("seen_{dirty_tiles}"),
                },
                LiveWireFrame::BargeInCancel { gen, .. } => LiveWireFrame::ServerCancelled { gen },
                LiveWireFrame::AudioChunk { gen, seq, .. } => LiveWireFrame::ServerToken {
                    gen,
                    text: format!("aud_{seq}"),
                },
                _ => continue,
            };
            ws.send(reply.to_ws_message()?)
                .map_err(|e| format!("server send: {e}"))?;
        }
        Ok((auth_verified, secret_leaked))
    });

    let cred = IsolatedCredential::from_env_name("OPENAI_API_KEY")
        .map_err(|e| e.to_string())?;
    let ws_url = format!("ws://{addr}/v1/realtime");
    let mut client = LiveWsClient::connect_with_lookup(
        &addr.to_string(),
        &ws_url,
        LiveProvider::OpenAiRealtime,
        &cred,
        |_| Some(synthetic_secret.to_owned()),
    )?;

    client.send_frame(&LiveWireFrame::Setup {
        provider: "OpenAiRealtime".into(),
        model: "gpt-realtime".into(),
    })?;
    let ready = client.recv_frame()?;
    if ready
        != (LiveWireFrame::ServerToken {
            gen: 1,
            text: "ready".into(),
        })
    {
        return Err(format!("unexpected setup reply: {ready:?}"));
    }

    let mut cadence = super::video_cadence::AdaptiveVideoCadence::new(1024, 24_000);
    let cadence_privacy_dropped = cadence.evaluate(super::video_cadence::FrameSignal {
        now_ms: 100,
        privacy_blanked: true,
        spinner_only: false,
        dirty_tiles: 64,
        total_tiles: 64,
        force_keyframe: true,
    }) == super::video_cadence::CadenceDecision::DropPrivacyBlanked;
    if !cadence_privacy_dropped || cadence.total_emitted_tokens != 0 {
        return Err("AF-24 cadence failed hard privacy blanking invariant".into());
    }
    let cadence_spinner_skipped = cadence.evaluate(super::video_cadence::FrameSignal {
        now_ms: 200,
        privacy_blanked: false,
        spinner_only: true,
        dirty_tiles: 2,
        total_tiles: 64,
        force_keyframe: false,
    }) == super::video_cadence::CadenceDecision::SkipSpinnerNoise;
    if !cadence_spinner_skipped {
        return Err("AF-24 cadence failed spinner-only immunity check".into());
    }

    let mut echo_guard = super::barge_in::AcousticBargeInGuard::default();
    echo_guard.on_tts_started("Opening quarterly report in Mail. Say stop anytime.");
    let barge_in_echo_suppressed = matches!(
        echo_guard.evaluate_mic_transcript("quarterly report in Mail", 500, f32::NAN),
        super::barge_in::BargeInDecision::SuppressSelfEcho { .. }
    );
    if !barge_in_echo_suppressed {
        return Err("UF-16 echo guard failed to suppress TTS bleed".into());
    }
    let barge_in_stop_pierced = matches!(
        echo_guard.evaluate_mic_transcript("stop", 600, 1.0),
        super::barge_in::BargeInDecision::CutTtsAndExecuteImmediate { .. }
    );
    if !barge_in_stop_pierced {
        return Err("UF-16 echo guard failed 0 ms instant stop pierce".into());
    }
    echo_guard.on_tts_ended(600);

    let binder_ui = vec![
        super::partial_binder::UiBoxCandidate {
            target_id: 1,
            label: "Save Draft".into(),
            cx: 120,
            cy: 40,
        },
        super::partial_binder::UiBoxCandidate {
            target_id: 2,
            label: "Cancel".into(),
            cx: 220,
            cy: 40,
        },
        super::partial_binder::UiBoxCandidate {
            target_id: 3,
            label: "Send Email".into(),
            cx: 340,
            cy: 40,
        },
    ];
    let mut partial_binder = super::partial_binder::LivePartialTargetBinder::new();
    let _ = partial_binder.on_partial_transcript(
        "click Save Draft, no wait, click Cancel",
        &binder_ui,
        10,
        false,
    );
    let partial_binder_self_corrected = matches!(
        partial_binder.on_commit_endpoint("click Save Draft, no wait, click Cancel", 10, 1, false),
        super::partial_binder::CommitLaunchDecision::LaunchFastPath { target_id: 2, .. }
    );
    if !partial_binder_self_corrected {
        return Err("AF-30 partial binder failed self-correction fast-path check".into());
    }
    let _ = partial_binder.on_partial_transcript("click Send Email", &binder_ui, 11, false);
    let partial_binder_commit_held = matches!(
        partial_binder.on_commit_endpoint("click Send Email", 11, 1, false),
        super::partial_binder::CommitLaunchDecision::HoldForCountdown { target_id: 3, .. }
    );
    if !partial_binder_commit_held {
        return Err("AF-30 partial binder failed committing countdown hold check".into());
    }
    let partial_binder_negation_blocked = partial_binder.on_partial_transcript(
        "don't click Cancel",
        &binder_ui,
        12,
        false,
    ) == super::partial_binder::PartialBindOutcome::NotBindable {
        reason: "negated_or_conditional_utterance",
    };
    if !partial_binder_negation_blocked {
        return Err("AF-30 partial binder failed negation safety block check".into());
    }

    let t0 = Instant::now();
    for g in 2..(2 + cycles) {
        let cad_tokens = match cadence.evaluate(super::video_cadence::FrameSignal {
            now_ms: 1_000 + g * 600,
            privacy_blanked: false,
            spinner_only: false,
            dirty_tiles: 4,
            total_tiles: 64,
            force_keyframe: false,
        }) {
            super::video_cadence::CadenceDecision::EmitDirtyCrop { est_tokens, .. }
            | super::video_cadence::CadenceDecision::EmitKeyframe { est_tokens, .. } => est_tokens,
            _ => 64,
        };
        client.send_frame(&LiveWireFrame::VideoDelta {
            gen: g,
            dirty_tiles: 4,
            tokens: cad_tokens.min(u16::MAX as usize) as u16,
        })?;
        let tok = client.recv_frame()?;
        if tok
            != (LiveWireFrame::ServerToken {
                gen: g,
                text: "seen_4".into(),
            })
        {
            return Err(format!("unexpected delta reply at gen {g}: {tok:?}"));
        }

        client.send_frame(&LiveWireFrame::BargeInCancel {
            gen: g,
            reason: "voice_barge_in".into(),
        })?;
        let cancelled = client.recv_frame()?;
        if cancelled != (LiveWireFrame::ServerCancelled { gen: g }) {
            return Err(format!("unexpected cancel reply at gen {g}: {cancelled:?}"));
        }
    }
    let elapsed = t0.elapsed();
    client.close();

    let (auth_verified, secret_leaked) = server
        .join()
        .map_err(|_| "loopback ws server panicked".to_string())??;
    if !auth_verified {
        return Err("handshake auth header was not verified by RFC 6455 server".into());
    }
    if secret_leaked {
        return Err("credential leaked into WebSocket payload frame".into());
    }

    let frames = cycles * 2;
    let avg_us = (elapsed.as_nanos() as f64 / frames as f64) / 1_000.0;
    Ok(json!({
        "rfc6455": true,
        "auth_header_verified": auth_verified,
        "secret_leaked": secret_leaked,
        "cadence_privacy_dropped": cadence_privacy_dropped,
        "cadence_spinner_skipped": cadence_spinner_skipped,
        "cadence_tier": format!("{:?}", cadence.tier()),
        "cadence_savings_pct": (cadence.token_savings_pct() * 10.0).round() / 10.0,
        "barge_in_echo_suppressed": barge_in_echo_suppressed,
        "barge_in_stop_pierced": barge_in_stop_pierced,
        "partial_binder_self_corrected": partial_binder_self_corrected,
        "partial_binder_commit_held": partial_binder_commit_held,
        "partial_binder_negation_blocked": partial_binder_negation_blocked,
        "cycles": cycles,
        "frames_exchanged": frames,
        "elapsed_ms": (elapsed.as_secs_f64() * 1_000.0 * 100.0).round() / 100.0,
        "avg_us_per_frame": (avg_us * 10.0).round() / 10.0
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_isolation_rejects_raw_secrets_and_never_leaks() {
        assert!(IsolatedCredential::from_env_name("sk-live-secret123").is_err());
        assert!(IsolatedCredential::from_env_name("AIzaSyDummyKey").is_err());
        assert!(IsolatedCredential::from_env_name("Bearer abc").is_err());
        assert!(IsolatedCredential::from_env_name("lowercase_key").is_err());

        let cred = IsolatedCredential::from_env_name("GEMINI_API_KEY").expect("valid env var");
        let (hdr, val) = cred
            .build_auth_header(LiveProvider::GeminiLive, |k| {
                assert_eq!(k, "GEMINI_API_KEY");
                Some("TEST_SYNTHETIC_TOKEN_ONLY".into())
            })
            .expect("header built");
        assert_eq!(hdr, "x-goog-api-key");
        assert_eq!(val, "TEST_SYNTHETIC_TOKEN_ONLY");

        let setup = LiveWireFrame::Setup {
            provider: "GeminiLive".into(),
            model: "gemini-live-2.5-flash".into(),
        }
        .to_ws_message()
        .unwrap();
        assert!(!setup.to_string().contains("TEST_SYNTHETIC_TOKEN_ONLY"));
        assert_eq!(reconnect_backoff_ms(0), 250);
        assert_eq!(reconnect_backoff_ms(3), 2_000);
        assert_eq!(reconnect_backoff_ms(20), 16_000);
    }

    #[test]
    fn real_rfc6455_loopback_websocket_duplex_barge_in_and_auth_header() {
        let rep = run_loopback_rfc6455_selftest(50).expect("RFC 6455 loopback selftest");
        assert_eq!(rep["rfc6455"], true);
        assert_eq!(rep["auth_header_verified"], true);
        assert_eq!(rep["secret_leaked"], false);
        assert_eq!(rep["cadence_privacy_dropped"], true);
        assert_eq!(rep["cadence_spinner_skipped"], true);
        assert_eq!(rep["barge_in_echo_suppressed"], true);
        assert_eq!(rep["barge_in_stop_pierced"], true);
        assert_eq!(rep["partial_binder_self_corrected"], true);
        assert_eq!(rep["partial_binder_commit_held"], true);
        assert_eq!(rep["partial_binder_negation_blocked"], true);
        assert_eq!(rep["frames_exchanged"], 100);
    }
}
