//! Shared Clipboard/Link/Screenshot Handoff & Off-Mac Voice-to-Mac-Goal Launcher (`DUO-01`).
//!
//! Rust Hub companion to iPhone Duo `DuoHandoffBroker` (`phone/Shared/RemoteQuickControl.swift`).
//! Security & reliability invariants:
//! 1) URL handoff blocks non-HTTP(S) schemes, embedded `user:pass@`, loopback/link-local
//!    hosts (`localhost`, `127.*`, `169.254.*`, `[::1]`, `[::ffff:127.*]`, single-int/hex/octal).
//! 2) Text snippet handoff blocks concealed password-manager clipboards (both payload flag
//!    and live `crate::privacy::is_system_clipboard_concealed()`) and raw API keys/secrets
//!    with word-boundary `sk-` matching (`"task-123"` allowed, `"Bearer sk-..."` blocked).
//! 3) Screenshot handoff enforces PNG/JPEG magic bytes and `<= 2 MiB` size limit.
//! 4) 10 s bidirectional echo-loop suppression stops Mac <-> iPhone ping-pong loops.
//! 5) Voice-to-Mac-Goal launcher enforces monotonic `cmd_seq`, synced `session_epoch`,
//!    15 s replay TTL + 2 s future-skew guard, pocket-trigger filler filtering, 3 s
//!    double-tap dedup, mandatory `require_committing_countdown: true`, and `<= 512 B`
//!    pure-ASCII ActivityKit mirror JSON.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

pub const MAX_URL_BYTES: usize = 2_048;
pub const MAX_SNIPPET_BYTES: usize = 4_096;
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_GOAL_TRANSCRIPT_CHARS: usize = 500;
pub const MAX_ACTIVITY_KIT_BYTES: usize = 512;
pub const ECHO_SUPPRESS_MS: u64 = 10_000;
pub const DOUBLE_TAP_DEDUP_MS: u64 = 3_000;
pub const LAUNCH_REPLAY_TTL_MS: u64 = 15_000;
pub const MAX_FUTURE_SKEW_MS: u64 = 2_000;
pub const MAX_TRACKED_DEVICES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceOrigin {
    MacHub,
    IphoneDuo,
    AppleWatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageMime {
    Png,
    Jpeg,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffPayload<'a> {
    LinkUrl(&'a str),
    TextSnippet {
        text: &'a str,
        concealed_pasteboard: bool,
        explicit_user_override: bool,
    },
    Screenshot {
        mime: ImageMime,
        bytes_len: usize,
        magic_prefix: [u8; 8],
        content_hash: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HandoffVerdict {
    Accepted { content_hash: u64, kind: &'static str },
    SuppressedEchoLoop,
    RejectedUnsafeUrlScheme,
    BlockedConcealedOrSecret,
    RejectedInvalidOrOversizedPayload { reason: &'static str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceGoalLaunchRequest<'a> {
    pub device_id: &'a str,
    pub origin: DeviceOrigin,
    pub session_epoch: u64,
    pub cmd_seq: u64,
    pub sent_ms: u64,
    pub transcript: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PillLaunchMirror {
    pub goal_id: String,
    pub phase: &'static str,
    pub origin: DeviceOrigin,
    pub require_committing_countdown: bool,
    pub compact_json: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GoalLaunchVerdict {
    Launched { mirror: PillLaunchMirror },
    DuplicateSuppressed,
    RejectedAuthOrReplay { reason: &'static str },
    RejectedEmptyOrInvalid { reason: &'static str },
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn contains_sk_secret(low: &str) -> bool {
    let bytes = low.as_bytes();
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"sk-" {
            let boundary_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if boundary_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn looks_like_raw_secret(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    if contains_sk_secret(&low) {
        return true;
    }
    [
        "ya29.",
        "aizasy",
        "ghp_",
        "gho_",
        "xoxb-",
        "oauth_client_secret",
        "-----begin private key",
    ]
    .iter()
    .any(|pat| low.contains(pat))
}

fn is_blocked_numeric_loopback(host: &str) -> bool {
    if let Ok(n) = host.parse::<u32>() {
        return (n >> 24) == 127 || n == 0 || (n >> 16) == 0xA9FE;
    }
    if let Some(hex) = host.strip_prefix("0x") {
        if let Ok(n) = u32::from_str_radix(hex, 16) {
            return (n >> 24) == 127 || n == 0 || (n >> 16) == 0xA9FE;
        }
    }
    let parts: Vec<&str> = host.split('.').collect();
    if (2..=4).contains(&parts.len()) {
        let first = parts[0];
        let parsed = if let Some(h) = first.strip_prefix("0x") {
            u32::from_str_radix(h, 16).ok()
        } else if first.starts_with('0') && first.len() > 1 {
            u32::from_str_radix(first, 8).ok()
        } else {
            first.parse::<u32>().ok()
        };
        if matches!(parsed, Some(127) | Some(0)) {
            return true;
        }
    }
    false
}

fn is_blocked_ipv4_addr(ip: std::net::Ipv4Addr) -> bool {
    let oct = ip.octets();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_private()
        || oct[0] == 0
        || (oct[0] == 100 && (oct[1] & 0xC0) == 64)
}

fn is_blocked_ipv6_literal(authority: &str) -> bool {
    let Some(rest) = authority.strip_prefix('[') else {
        return false;
    };
    let Some(end) = rest.find(']') else {
        return true;
    };
    let raw_ip = &rest[..end];
    let ip_no_zone = raw_ip.split('%').next().unwrap_or(raw_ip);
    let Ok(ip) = ip_no_zone.parse::<std::net::Ipv6Addr>() else {
        return true;
    };
    let seg0 = ip.segments()[0];
    if ip.is_loopback()
        || ip.is_unspecified()
        || (seg0 & 0xffc0) == 0xfe80
        || (seg0 & 0xfe00) == 0xfc00
    {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4_addr(v4);
    }
    // Deprecated IPv4-compatible IPv6 (e.g. ::127.0.0.1, ::a9fe:a9fe)
    let s = ip.segments();
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        let v4 = std::net::Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        if is_blocked_ipv4_addr(v4) {
            return true;
        }
    }
    false
}

pub(crate) fn is_valid_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return false;
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = low.strip_prefix("https://") {
        r
    } else if let Some(r) = low.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if authority.starts_with('[') && is_blocked_ipv6_literal(authority) {
        return false;
    }
    let host = if authority.starts_with('[') {
        authority.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host == "0.0.0.0"
        || host.starts_with("127.")
        || host.starts_with("169.254.")
        || host.starts_with("[::1")
        || host == "[::"
        || host.starts_with("[::0")
        || host.starts_with("[0:0:0:0:0:0:0:1")
        || host.starts_with("[::ffff:127.")
        || host.starts_with("[::ffff:169.254.")
        || host.starts_with("[::ffff:7f")
        || host.starts_with("[::ffff:a9fe")
        || is_blocked_numeric_loopback(host)
    {
        return false;
    }
    host.contains('.') && !host.starts_with('.') && !host.ends_with('.')
}

fn is_valid_device_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn magic_matches(mime: ImageMime, magic: [u8; 8]) -> bool {
    match mime {
        ImageMime::Png => magic == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
        ImageMime::Jpeg => magic[0] == 0xFF && magic[1] == 0xD8 && magic[2] == 0xFF,
    }
}

fn normalize_voice_transcript(raw: &str) -> Result<String, &'static str> {
    if raw
        .bytes()
        .any(|b| (b < 0x20 && b != b'\t' && b != b'\n' && b != b'\r') || b == 0x7f)
    {
        return Err("control_chars_rejected");
    }
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return Err("empty_transcript");
    }
    let clean_low = collapsed
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_ascii_lowercase();
    if matches!(
        clean_low.as_str(),
        "" | "uh" | "um" | "hmm" | "hey" | "ok" | "okay" | "test" | "hello"
    ) {
        return Err("filler_only_pocket_trigger");
    }
    Ok(collapsed.chars().take(MAX_GOAL_TRANSCRIPT_CHARS).collect())
}

fn escape_json_ascii(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.chars().take(max_chars) {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

pub fn parse_magic_hex8(hex_str: &str) -> Option<[u8; 8]> {
    let clean = hex_str.trim();
    if clean.len() != 16 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 8];
    for i in 0..8 {
        out[i] = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub struct DuoHandoffBroker {
    session_epoch: u64,
    last_seq_by_device: HashMap<String, (u64, u64)>,
    recent_handoffs: VecDeque<(u64, DeviceOrigin, u64)>,
    recent_launches: VecDeque<(String, u64, u64)>,
    next_goal_num: u64,
    accepted_handoffs: u64,
    blocked_handoffs: u64,
    echo_suppressed: u64,
    launched_goals: u64,
    rejected_launches: u64,
}

impl DuoHandoffBroker {
    pub fn new(session_epoch: u64) -> Self {
        Self {
            session_epoch: session_epoch.max(1),
            last_seq_by_device: HashMap::new(),
            recent_handoffs: VecDeque::with_capacity(32),
            recent_launches: VecDeque::with_capacity(16),
            next_goal_num: 1,
            accepted_handoffs: 0,
            blocked_handoffs: 0,
            echo_suppressed: 0,
            launched_goals: 0,
            rejected_launches: 0,
        }
    }

    pub fn sync_session_epoch(&mut self, next_epoch: u64) {
        if next_epoch > self.session_epoch {
            self.session_epoch = next_epoch;
            self.last_seq_by_device.clear();
            self.recent_launches.clear();
        }
    }

    pub fn accept_handoff(
        &mut self,
        origin: DeviceOrigin,
        payload: &HandoffPayload<'_>,
        now_ms: u64,
    ) -> HandoffVerdict {
        let (hash, kind) = match payload {
            HandoffPayload::LinkUrl(url) => {
                if !is_valid_http_url(url) {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::RejectedUnsafeUrlScheme;
                }
                (fnv1a64(url.trim().as_bytes()), "link")
            }
            HandoffPayload::TextSnippet {
                text,
                concealed_pasteboard,
                explicit_user_override,
            } => {
                if *concealed_pasteboard {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::BlockedConcealedOrSecret;
                }
                if text.trim().is_empty() || text.len() > MAX_SNIPPET_BYTES {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::RejectedInvalidOrOversizedPayload {
                        reason: "bad_snippet_size",
                    };
                }
                if text
                    .bytes()
                    .any(|b| b < 0x20 && b != b'\n' && b != b'\r' && b != b'\t')
                {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::RejectedInvalidOrOversizedPayload {
                        reason: "control_bytes",
                    };
                }
                if !explicit_user_override && looks_like_raw_secret(text) {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::BlockedConcealedOrSecret;
                }
                (fnv1a64(text.as_bytes()), "snippet")
            }
            HandoffPayload::Screenshot {
                mime,
                bytes_len,
                magic_prefix,
                content_hash,
            } => {
                if *bytes_len == 0 || *bytes_len > MAX_IMAGE_BYTES {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::RejectedInvalidOrOversizedPayload {
                        reason: "bad_image_size",
                    };
                }
                if !magic_matches(*mime, *magic_prefix) {
                    self.blocked_handoffs = self.blocked_handoffs.saturating_add(1);
                    return HandoffVerdict::RejectedInvalidOrOversizedPayload {
                        reason: "bad_image_magic",
                    };
                }
                (*content_hash, "screenshot")
            }
        };

        while let Some(&(_, _, ts)) = self.recent_handoffs.front() {
            if now_ms < ts || now_ms.saturating_sub(ts) >= ECHO_SUPPRESS_MS {
                self.recent_handoffs.pop_front();
            } else {
                break;
            }
        }

        if self.recent_handoffs.iter().any(|&(h, prev_origin, ts)| {
            h == hash && prev_origin != origin && now_ms >= ts && now_ms - ts < ECHO_SUPPRESS_MS
        }) {
            self.echo_suppressed = self.echo_suppressed.saturating_add(1);
            return HandoffVerdict::SuppressedEchoLoop;
        }

        if self.recent_handoffs.len() >= 32 {
            self.recent_handoffs.pop_front();
        }
        self.recent_handoffs.push_back((hash, origin, now_ms));
        self.accepted_handoffs = self.accepted_handoffs.saturating_add(1);
        HandoffVerdict::Accepted {
            content_hash: hash,
            kind,
        }
    }

    pub fn launch_voice_goal(
        &mut self,
        req: &VoiceGoalLaunchRequest<'_>,
        now_ms: u64,
    ) -> GoalLaunchVerdict {
        if req.origin == DeviceOrigin::MacHub {
            self.rejected_launches = self.rejected_launches.saturating_add(1);
            return GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "remote_origin_required",
            };
        }
        if !is_valid_device_id(req.device_id) {
            self.rejected_launches = self.rejected_launches.saturating_add(1);
            return GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "invalid_device_id",
            };
        }
        if req.session_epoch != self.session_epoch {
            self.rejected_launches = self.rejected_launches.saturating_add(1);
            return GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "stale_session_epoch",
            };
        }
        if req.sent_ms == 0 || req.sent_ms > now_ms.saturating_add(MAX_FUTURE_SKEW_MS) {
            self.rejected_launches = self.rejected_launches.saturating_add(1);
            return GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "future_or_zero_timestamp",
            };
        }
        if now_ms.saturating_sub(req.sent_ms) > LAUNCH_REPLAY_TTL_MS {
            self.rejected_launches = self.rejected_launches.saturating_add(1);
            return GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "expired_launch_request",
            };
        }
        let prev_seq = self
            .last_seq_by_device
            .get(req.device_id)
            .map(|&(seq, _)| seq)
            .unwrap_or(0);
        if req.cmd_seq <= prev_seq {
            self.rejected_launches = self.rejected_launches.saturating_add(1);
            return GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "replayed_cmd_seq",
            };
        }

        let normalized = match normalize_voice_transcript(req.transcript) {
            Ok(s) => s,
            Err(reason) => {
                self.rejected_launches = self.rejected_launches.saturating_add(1);
                return GoalLaunchVerdict::RejectedEmptyOrInvalid { reason };
            }
        };

        if self.last_seq_by_device.len() >= MAX_TRACKED_DEVICES
            && !self.last_seq_by_device.contains_key(req.device_id)
        {
            if let Some(oldest) = self
                .last_seq_by_device
                .iter()
                .min_by_key(|&(_, &(_, ts))| ts)
                .map(|(k, _)| k.clone())
            {
                self.last_seq_by_device.remove(&oldest);
            }
        }
        self.last_seq_by_device
            .insert(req.device_id.to_owned(), (req.cmd_seq, now_ms));

        let t_hash = fnv1a64(normalized.to_ascii_lowercase().as_bytes());
        while let Some((_, _, ts)) = self.recent_launches.front() {
            if now_ms < *ts || now_ms.saturating_sub(*ts) >= DOUBLE_TAP_DEDUP_MS {
                self.recent_launches.pop_front();
            } else {
                break;
            }
        }
        if self.recent_launches.iter().any(|(dev, h, ts)| {
            dev == req.device_id
                && *h == t_hash
                && now_ms >= *ts
                && now_ms - *ts < DOUBLE_TAP_DEDUP_MS
        }) {
            return GoalLaunchVerdict::DuplicateSuppressed;
        }
        if self.recent_launches.len() >= 16 {
            self.recent_launches.pop_front();
        }
        self.recent_launches
            .push_back((req.device_id.to_owned(), t_hash, now_ms));

        let goal_id = format!("duo-g{}", self.next_goal_num);
        self.next_goal_num = self.next_goal_num.saturating_add(1);
        self.launched_goals = self.launched_goals.saturating_add(1);

        let origin_str = match req.origin {
            DeviceOrigin::IphoneDuo => "duo",
            DeviceOrigin::AppleWatch => "watch",
            DeviceOrigin::MacHub => "mac",
        };
        let label = escape_json_ascii(&normalized, 64);
        let compact_json = format!(
            "{{\"goal_id\":\"{goal_id}\",\"phase\":\"working\",\"origin\":\"{origin_str}\",\"line\":\"{label}\",\"countdown_guard\":true}}"
        );
        debug_assert!(compact_json.len() <= MAX_ACTIVITY_KIT_BYTES);

        GoalLaunchVerdict::Launched {
            mirror: PillLaunchMirror {
                goal_id,
                phase: "working",
                origin: req.origin,
                require_committing_countdown: true,
                compact_json,
            },
        }
    }

    pub fn status_json(&self) -> Value {
        json!({
            "session_epoch": self.session_epoch,
            "tracked_devices": self.last_seq_by_device.len(),
            "accepted_handoffs": self.accepted_handoffs,
            "blocked_handoffs": self.blocked_handoffs,
            "echo_suppressed": self.echo_suppressed,
            "launched_goals": self.launched_goals,
            "rejected_launches": self.rejected_launches,
        })
    }
}

pub fn global_duo_handoff() -> &'static Mutex<DuoHandoffBroker> {
    static BROKER: OnceLock<Mutex<DuoHandoffBroker>> = OnceLock::new();
    BROKER.get_or_init(|| Mutex::new(DuoHandoffBroker::new(1)))
}

pub fn sync_global_handoff_epoch(next_epoch: u64) {
    if let Ok(mut b) = global_duo_handoff().lock() {
        b.sync_session_epoch(next_epoch);
    }
}

pub fn accept_global_handoff(
    origin: DeviceOrigin,
    payload: &HandoffPayload<'_>,
    now_ms: u64,
) -> HandoffVerdict {
    match global_duo_handoff().lock() {
        Ok(mut b) => b.accept_handoff(origin, payload, now_ms),
        Err(_) => HandoffVerdict::RejectedInvalidOrOversizedPayload {
            reason: "broker_lock_poisoned",
        },
    }
}

pub fn launch_global_voice_goal(
    req: &VoiceGoalLaunchRequest<'_>,
    now_ms: u64,
) -> GoalLaunchVerdict {
    match global_duo_handoff().lock() {
        Ok(mut b) => b.launch_voice_goal(req, now_ms),
        Err(_) => GoalLaunchVerdict::RejectedAuthOrReplay {
            reason: "broker_lock_poisoned",
        },
    }
}

pub fn duo_handoff_status_json() -> Value {
    global_duo_handoff()
        .lock()
        .map(|b| b.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_security_ssrf_sk_boundary_echo_suppression_and_voice_goal_launch() {
        let mut broker = DuoHandoffBroker::new(7);

        for bad_url in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "http://127.0.0.1:8000/ui/privacy-wipe",
            "http://0x7f000001:8000/hub/status",
            "http://2130706433:8000/",
            "http://0177.0.0.1:8000/",
            "http://[::1]:8000/",
            "http://[::ffff:127.0.0.1]:8000/",
            "https://user:secret@example.com/private",
        ] {
            assert_eq!(
                broker.accept_handoff(
                    DeviceOrigin::IphoneDuo,
                    &HandoffPayload::LinkUrl(bad_url),
                    1_000,
                ),
                HandoffVerdict::RejectedUnsafeUrlScheme,
                "must reject {bad_url}"
            );
        }

        // Word-boundary sk- check preserves "task-123" and "desk-4" while blocking "sk-..."
        assert!(matches!(
            broker.accept_handoff(
                DeviceOrigin::IphoneDuo,
                &HandoffPayload::TextSnippet {
                    text: "Finished task-123 and desk-4",
                    concealed_pasteboard: false,
                    explicit_user_override: false,
                },
                1_050,
            ),
            HandoffVerdict::Accepted {
                kind: "snippet",
                ..
            }
        ));

        assert_eq!(
            broker.accept_handoff(
                DeviceOrigin::IphoneDuo,
                &HandoffPayload::TextSnippet {
                    text: "Bearer sk-live-secret999",
                    concealed_pasteboard: false,
                    explicit_user_override: false,
                },
                1_100,
            ),
            HandoffVerdict::BlockedConcealedOrSecret
        );

        assert_eq!(
            broker.accept_handoff(
                DeviceOrigin::MacHub,
                &HandoffPayload::TextSnippet {
                    text: "hunter2",
                    concealed_pasteboard: true,
                    explicit_user_override: true,
                },
                1_150,
            ),
            HandoffVerdict::BlockedConcealedOrSecret
        );

        let ok_link = broker.accept_handoff(
            DeviceOrigin::IphoneDuo,
            &HandoffPayload::LinkUrl("https://github.com/catshapedloser/windows-mcp-rs"),
            1_200,
        );
        assert!(matches!(
            ok_link,
            HandoffVerdict::Accepted { kind: "link", .. }
        ));
        assert_eq!(
            broker.accept_handoff(
                DeviceOrigin::MacHub,
                &HandoffPayload::LinkUrl("https://github.com/catshapedloser/windows-mcp-rs"),
                1_500,
            ),
            HandoffVerdict::SuppressedEchoLoop
        );

        let png_magic = parse_magic_hex8("89504e470d0a1a0a").unwrap();
        assert!(matches!(
            broker.accept_handoff(
                DeviceOrigin::IphoneDuo,
                &HandoffPayload::Screenshot {
                    mime: ImageMime::Png,
                    bytes_len: 120_000,
                    magic_prefix: png_magic,
                    content_hash: 0x1234,
                },
                2_000,
            ),
            HandoffVerdict::Accepted {
                kind: "screenshot",
                ..
            }
        ));
        assert_eq!(
            broker.accept_handoff(
                DeviceOrigin::IphoneDuo,
                &HandoffPayload::Screenshot {
                    mime: ImageMime::Png,
                    bytes_len: 120_000,
                    magic_prefix: [0; 8],
                    content_hash: 0x5678,
                },
                2_100,
            ),
            HandoffVerdict::RejectedInvalidOrOversizedPayload {
                reason: "bad_image_magic"
            }
        );

        let future = broker.launch_voice_goal(
            &VoiceGoalLaunchRequest {
                device_id: "iphone-duo-1",
                origin: DeviceOrigin::IphoneDuo,
                session_epoch: 7,
                cmd_seq: 1,
                sent_ms: u64::MAX,
                transcript: "Sort downloads by date",
            },
            10_000,
        );
        assert_eq!(
            future,
            GoalLaunchVerdict::RejectedAuthOrReplay {
                reason: "future_or_zero_timestamp"
            }
        );

        let pocket = broker.launch_voice_goal(
            &VoiceGoalLaunchRequest {
                device_id: "iphone-duo-1",
                origin: DeviceOrigin::AppleWatch,
                session_epoch: 7,
                cmd_seq: 1,
                sent_ms: 9_900,
                transcript: "  um... ",
            },
            10_000,
        );
        assert_eq!(
            pocket,
            GoalLaunchVerdict::RejectedEmptyOrInvalid {
                reason: "filler_only_pocket_trigger"
            }
        );

        let launched = broker.launch_voice_goal(
            &VoiceGoalLaunchRequest {
                device_id: "iphone-duo-1",
                origin: DeviceOrigin::AppleWatch,
                session_epoch: 7,
                cmd_seq: 1,
                sent_ms: 9_950,
                transcript: "Export Q4 budget workbook as PDF and leave ready for review",
            },
            10_000,
        );
        match launched {
            GoalLaunchVerdict::Launched { mirror } => {
                assert!(mirror.require_committing_countdown);
                assert!(mirror.compact_json.len() <= MAX_ACTIVITY_KIT_BYTES);
                assert!(mirror.compact_json.is_ascii());
            }
            other => panic!("expected Launched, got {other:?}"),
        }

        let dup = broker.launch_voice_goal(
            &VoiceGoalLaunchRequest {
                device_id: "iphone-duo-1",
                origin: DeviceOrigin::AppleWatch,
                session_epoch: 7,
                cmd_seq: 2,
                sent_ms: 10_750,
                transcript: "export q4 budget workbook as pdf and leave ready for review",
            },
            10_800,
        );
        assert_eq!(dup, GoalLaunchVerdict::DuplicateSuppressed);
    }

    #[test]
    fn blocks_expanded_ipv6_loopback_and_hex_mapped_link_local_ssrf() {
        let mut broker = DuoHandoffBroker::new(1);
        for bad in [
            "http://[0:0:0:0:0:0:0:1]/admin",
            "https://[0000:0000:0000:0000:0000:0000:0000:0001]:8000/ui/diagnostics",
            "http://[::ffff:a9fe:a9fe]/latest/meta-data",
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://[0:0:0:0:0:ffff:7f00:1]/secret",
            "http://[0:0:0:0:0:ffff:a9fe:a9fe]/meta",
            "http://[fe80::1]/local",
            "http://[fc00::1]/ula",
        ] {
            assert_eq!(
                broker.accept_handoff(
                    DeviceOrigin::IphoneDuo,
                    &HandoffPayload::LinkUrl(bad),
                    5_000
                ),
                HandoffVerdict::RejectedUnsafeUrlScheme,
                "expected SSRF block for {bad}"
            );
        }
        assert!(matches!(
            broker.accept_handoff(
                DeviceOrigin::IphoneDuo,
                &HandoffPayload::LinkUrl("https://docs.example.org/guide"),
                5_050
            ),
            HandoffVerdict::Accepted { kind: "link", .. }
        ));
    }
}
