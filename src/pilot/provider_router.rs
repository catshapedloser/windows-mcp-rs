//! Dynamic Cross-Provider Circuit-Breaker & Zero-Bias Auto-Escalation Router (`AF-26`).
//!
//! Bridges Local `Holo-Pilot-4B` <-> OpenAI / Claude / Gemini with:
//! 1. Per-provider circuit breaker (`Closed -> Open(cooldown) -> HalfOpen { probe_in_flight }`)
//!    preventing thundering-herd probes across parallel lanes.
//! 2. Zero cloud-vendor bias: selects healthy candidates strictly by EWMA latency,
//!    quota headroom, and health, granting a free-local fast-path ONLY when
//!    `safe_for_local == true` AND `local_promoted == true`.
//! 3. Instant failover on `429` / `529` / timeout surfacing exact plain-English
//!    `switch_reason` to `efficiency.rs`.
//! 4. Fail-closed `AllUnavailable { earliest_reopen_ms }` when every eligible
//!    provider is tripped or quota-exhausted.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProviderId {
    LocalHolo,
    OpenAi,
    Anthropic,
    GoogleGemini,
}

impl ProviderId {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::LocalHolo => "Holo-Pilot-4B",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Claude",
            Self::GoogleGemini => "Gemini",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" | "holo" | "holo4" | "holo-pilot-4b" => Some(Self::LocalHolo),
            "openai" | "chatgpt" | "codex" => Some(Self::OpenAi),
            "claude" | "anthropic" => Some(Self::Anthropic),
            "gemini" | "google" | "google_gemini" => Some(Self::GoogleGemini),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open { reopen_at_ms: u64 },
    HalfOpen { probe_in_flight: bool },
}

#[derive(Clone, Debug)]
pub struct ProviderHealth {
    pub id: ProviderId,
    pub configured: bool,
    pub local_promoted: bool,
    pub quota_left_pct: u8,
    pub ewma_latency_ms: f64,
    pub consecutive_failures: u8,
    pub state: CircuitState,
    pub last_error: Option<&'static str>,
}

impl ProviderHealth {
    pub fn new(id: ProviderId, configured: bool, initial_latency_ms: f64) -> Self {
        Self {
            id,
            configured,
            local_promoted: id != ProviderId::LocalHolo,
            quota_left_pct: 100,
            ewma_latency_ms: initial_latency_ms,
            consecutive_failures: 0,
            state: CircuitState::Closed,
            last_error: None,
        }
    }

    pub fn to_json(&self) -> Value {
        let state_str = match self.state {
            CircuitState::Closed => "closed",
            CircuitState::Open { .. } => "open",
            CircuitState::HalfOpen { .. } => "half_open",
        };
        json!({
            "id": self.id.display_name(),
            "configured": self.configured,
            "local_promoted": self.local_promoted,
            "quota_left_pct": self.quota_left_pct,
            "ewma_latency_ms": (self.ewma_latency_ms * 10.0).round() / 10.0,
            "consecutive_failures": self.consecutive_failures,
            "state": state_str,
            "last_error": self.last_error,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TurnRequest {
    pub safe_for_local: bool,
    pub now_ms: u64,
    pub preferred: Option<ProviderId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteOutcome {
    Selected {
        provider: ProviderId,
        is_half_open_probe: bool,
        switch_reason: Option<String>,
    },
    AllUnavailable {
        earliest_reopen_ms: Option<u64>,
        reason: &'static str,
    },
}

pub struct ProviderCircuitRouter {
    providers: Vec<ProviderHealth>,
    failure_threshold: u8,
    base_cooldown_ms: u64,
}

impl Default for ProviderCircuitRouter {
    fn default() -> Self {
        Self::new(vec![
            ProviderHealth::new(ProviderId::LocalHolo, true, 650.0),
            ProviderHealth::new(ProviderId::OpenAi, true, 2_000.0),
            ProviderHealth::new(ProviderId::Anthropic, true, 2_000.0),
            ProviderHealth::new(ProviderId::GoogleGemini, true, 2_000.0),
        ])
    }
}

impl ProviderCircuitRouter {
    pub fn new(providers: Vec<ProviderHealth>) -> Self {
        Self {
            providers,
            failure_threshold: 2,
            base_cooldown_ms: 15_000,
        }
    }

    pub fn record_success(&mut self, id: ProviderId, latency_ms: f64) {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == id) {
            p.consecutive_failures = 0;
            p.state = CircuitState::Closed;
            p.last_error = None;
            if latency_ms.is_finite() && latency_ms > 0.0 {
                p.ewma_latency_ms = 0.7 * p.ewma_latency_ms + 0.3 * latency_ms;
            }
        }
    }

    pub fn record_failure(
        &mut self,
        id: ProviderId,
        err_tag: &'static str,
        now_ms: u64,
        immediate_trip: bool,
    ) {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == id) {
            p.consecutive_failures = p.consecutive_failures.saturating_add(1);
            p.last_error = Some(err_tag);
            if immediate_trip
                || matches!(p.state, CircuitState::HalfOpen { .. })
                || p.consecutive_failures >= self.failure_threshold
            {
                let mult = 1u64 << (p.consecutive_failures.saturating_sub(1).min(3));
                let cooldown = self.base_cooldown_ms.saturating_mul(mult);
                p.state = CircuitState::Open {
                    reopen_at_ms: now_ms.saturating_add(cooldown),
                };
            }
        }
    }

    pub fn set_quota(&mut self, id: ProviderId, left_pct: u8) {
        if let Some(p) = self.providers.iter_mut().find(|p| p.id == id) {
            p.quota_left_pct = left_pct.min(100);
        }
    }

    pub fn set_local_promoted(&mut self, promoted: bool) {
        if let Some(p) = self
            .providers
            .iter_mut()
            .find(|p| p.id == ProviderId::LocalHolo)
        {
            p.local_promoted = promoted;
        }
    }

    fn is_eligible(p: &ProviderHealth, req: TurnRequest) -> (bool, bool) {
        if !p.configured || p.quota_left_pct == 0 {
            return (false, false);
        }
        if p.id == ProviderId::LocalHolo && (!req.safe_for_local || !p.local_promoted) {
            return (false, false);
        }
        match p.state {
            CircuitState::Closed => (true, false),
            CircuitState::HalfOpen { probe_in_flight } => (!probe_in_flight, !probe_in_flight),
            CircuitState::Open { reopen_at_ms } => {
                if req.now_ms >= reopen_at_ms {
                    (true, true)
                } else {
                    (false, false)
                }
            }
        }
    }

    /// Selects the fastest healthy eligible provider with zero cloud-vendor bias.
    pub fn select(&mut self, req: TurnRequest) -> RouteOutcome {
        for p in &mut self.providers {
            if let CircuitState::Open { reopen_at_ms } = p.state {
                if req.now_ms >= reopen_at_ms {
                    p.state = CircuitState::HalfOpen {
                        probe_in_flight: false,
                    };
                }
            }
        }

        let mut preferred_unavailable_note: Option<String> = None;
        if let Some(pref_id) = req.preferred {
            if let Some(idx) = self.providers.iter().position(|p| p.id == pref_id) {
                let (elig, probe) = Self::is_eligible(&self.providers[idx], req);
                if elig {
                    if probe {
                        self.providers[idx].state = CircuitState::HalfOpen {
                            probe_in_flight: true,
                        };
                    }
                    return RouteOutcome::Selected {
                        provider: pref_id,
                        is_half_open_probe: probe,
                        switch_reason: probe
                            .then(|| format!("probing {}", pref_id.display_name())),
                    };
                }
                let pref = &self.providers[idx];
                let why = if pref.quota_left_pct == 0 {
                    "quota 0%"
                } else if matches!(
                    pref.state,
                    CircuitState::HalfOpen {
                        probe_in_flight: true
                    }
                ) {
                    "probe in flight"
                } else if let Some(e) = pref.last_error {
                    e
                } else if pref_id == ProviderId::LocalHolo && !req.safe_for_local {
                    "needs cloud safety"
                } else {
                    "unavailable"
                };
                preferred_unavailable_note =
                    Some(format!("fallback: {} {why}", pref_id.display_name()));
            }
        }

        let best = self
            .providers
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| {
                let (elig, probe) = Self::is_eligible(p, req);
                if !elig {
                    return None;
                }
                let mut cost = p.ewma_latency_ms;
                if p.id == ProviderId::LocalHolo {
                    cost *= 0.35;
                }
                if probe {
                    cost += 5_000.0;
                }
                if p.quota_left_pct < 15 {
                    cost += 1_500.0;
                }
                Some((idx, p.id, probe, cost))
            })
            .min_by(|a, b| a.3.total_cmp(&b.3));

        if let Some((idx, provider, is_half_open_probe, _)) = best {
            if is_half_open_probe {
                self.providers[idx].state = CircuitState::HalfOpen {
                    probe_in_flight: true,
                };
            }
            let switch_reason = preferred_unavailable_note.or_else(|| {
                if provider == ProviderId::LocalHolo {
                    Some("local free".into())
                } else {
                    None
                }
            });
            RouteOutcome::Selected {
                provider,
                is_half_open_probe,
                switch_reason,
            }
        } else {
            let earliest_reopen_ms = self
                .providers
                .iter()
                .filter(|p| p.configured && p.quota_left_pct > 0)
                .filter(|p| {
                    p.id != ProviderId::LocalHolo || (req.safe_for_local && p.local_promoted)
                })
                .filter_map(|p| match p.state {
                    CircuitState::Open { reopen_at_ms } => Some(reopen_at_ms),
                    _ => None,
                })
                .min();
            RouteOutcome::AllUnavailable {
                earliest_reopen_ms,
                reason: "all_eligible_providers_unavailable",
            }
        }
    }

    pub fn snapshot_json(&self) -> Value {
        json!({
            "providers": self.providers.iter().map(ProviderHealth::to_json).collect::<Vec<_>>(),
        })
    }
}

pub fn global_provider_router() -> &'static Mutex<ProviderCircuitRouter> {
    static ROUTER: OnceLock<Mutex<ProviderCircuitRouter>> = OnceLock::new();
    ROUTER.get_or_init(|| Mutex::new(ProviderCircuitRouter::default()))
}

/// Routes a turn through the global `ProviderCircuitRouter` and feeds the chosen
/// provider + `switch_reason` directly into `efficiency.rs` for Pip's HUD footer.
pub fn route_turn_and_record_efficiency(req: TurnRequest) -> RouteOutcome {
    let outcome = global_provider_router()
        .lock()
        .map(|mut r| r.select(req))
        .unwrap_or(RouteOutcome::AllUnavailable {
            earliest_reopen_ms: None,
            reason: "router_lock_poisoned",
        });
    if let RouteOutcome::Selected {
        provider,
        ref switch_reason,
        ..
    } = outcome
    {
        let is_local = provider == ProviderId::LocalHolo;
        super::efficiency::record_turn_efficiency(
            provider.display_name(),
            is_local,
            switch_reason.clone(),
            0,
            0,
            if is_local { 1_200 } else { 0 },
            None,
        );
    }
    outcome
}

/// Updates live provider health from runtime latency, HTTP `429`/`529`/timeout
/// errors, quota snapshots, or local scorecard promotion gates.
pub fn record_provider_feedback(
    id: ProviderId,
    ok: bool,
    latency_ms: Option<f64>,
    err_tag: Option<&'static str>,
    quota_left_pct: Option<u8>,
    local_promoted: Option<bool>,
    now_ms: u64,
) {
    if let Ok(mut r) = global_provider_router().lock() {
        if let Some(q) = quota_left_pct {
            r.set_quota(id, q);
        }
        if let Some(p) = local_promoted {
            r.set_local_promoted(p);
        }
        if ok {
            r.record_success(id, latency_ms.unwrap_or(1_200.0));
        } else if let Some(tag) = err_tag {
            let immediate = matches!(tag, "429" | "529" | "timeout");
            r.record_failure(id, tag, now_ms, immediate);
        }
    }
}

pub fn router_status_json() -> Value {
    global_provider_router()
        .lock()
        .map(|r| r.snapshot_json())
        .unwrap_or_else(|_| json!({"providers": []}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_router() -> ProviderCircuitRouter {
        let mut local = ProviderHealth::new(ProviderId::LocalHolo, true, 650.0);
        local.local_promoted = true;
        ProviderCircuitRouter::new(vec![
            local,
            ProviderHealth::new(ProviderId::OpenAi, true, 2400.0),
            ProviderHealth::new(ProviderId::Anthropic, true, 2100.0),
            ProviderHealth::new(ProviderId::GoogleGemini, true, 1800.0),
        ])
    }

    #[test]
    fn routes_local_when_safe_fails_over_on_429_respects_half_open_and_blocks_unsafe_local() {
        let mut r = sample_router();

        assert_eq!(
            r.select(TurnRequest {
                safe_for_local: true,
                now_ms: 1_000,
                preferred: None
            }),
            RouteOutcome::Selected {
                provider: ProviderId::LocalHolo,
                is_half_open_probe: false,
                switch_reason: Some("local free".into()),
            }
        );

        assert_eq!(
            r.select(TurnRequest {
                safe_for_local: false,
                now_ms: 1_000,
                preferred: None
            }),
            RouteOutcome::Selected {
                provider: ProviderId::GoogleGemini,
                is_half_open_probe: false,
                switch_reason: None,
            }
        );

        r.record_failure(ProviderId::OpenAi, "429", 2_000, true);
        assert_eq!(
            r.select(TurnRequest {
                safe_for_local: false,
                now_ms: 2_500,
                preferred: Some(ProviderId::OpenAi)
            }),
            RouteOutcome::Selected {
                provider: ProviderId::GoogleGemini,
                is_half_open_probe: false,
                switch_reason: Some("fallback: OpenAI 429".into()),
            }
        );

        assert_eq!(
            r.select(TurnRequest {
                safe_for_local: false,
                now_ms: 17_500,
                preferred: Some(ProviderId::OpenAi)
            }),
            RouteOutcome::Selected {
                provider: ProviderId::OpenAi,
                is_half_open_probe: true,
                switch_reason: Some("probing OpenAI".into()),
            }
        );
        assert_eq!(
            r.select(TurnRequest {
                safe_for_local: false,
                now_ms: 17_505,
                preferred: Some(ProviderId::OpenAi)
            }),
            RouteOutcome::Selected {
                provider: ProviderId::GoogleGemini,
                is_half_open_probe: false,
                switch_reason: Some("fallback: OpenAI probe in flight".into()),
            }
        );
        r.record_success(ProviderId::OpenAi, 1500.0);

        r.record_failure(ProviderId::OpenAi, "503", 20_000, true);
        r.record_failure(ProviderId::Anthropic, "529", 20_500, true);
        r.set_quota(ProviderId::GoogleGemini, 0);
        assert_eq!(
            r.select(TurnRequest {
                safe_for_local: false,
                now_ms: 21_000,
                preferred: None
            }),
            RouteOutcome::AllUnavailable {
                earliest_reopen_ms: Some(35_000),
                reason: "all_eligible_providers_unavailable",
            }
        );
    }
}
