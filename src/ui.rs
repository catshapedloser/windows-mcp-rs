//! Live Activity Timeline & Command Center web UI (`GET /ui`), real-time SSE stream (`GET /ui/events`),
//! JSON history (`GET /ui/history`), redacted diagnostics bundle (`GET /ui/diagnostics`), and
//! CSRF/Origin-protected live control endpoint (`POST /ui/control`).

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Json, Response};
use serde::Deserialize;
use serde_json::json;

use crate::control::RunState;
use crate::AppState;

pub(crate) fn is_origin_allowed_str(orig: &str, public_url: Option<&str>) -> bool {
    let Ok(u) = url::Url::parse(orig.trim()) else {
        return false;
    };
    if matches!(u.scheme(), "http" | "https")
        && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        && u.username().is_empty()
        && u.password().is_none()
    {
        return true;
    }
    if let Some(pub_url) = public_url {
        if let Ok(pu) = url::Url::parse(pub_url.trim()) {
            return u.scheme() == pu.scheme()
                && u.host_str() == pu.host_str()
                && u.port_or_known_default() == pu.port_or_known_default();
        }
    }
    false
}

fn origin_allowed(st: &AppState, headers: &HeaderMap) -> bool {
    let Some(orig) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    is_origin_allowed_str(orig, st.cfg.public_url.as_deref())
}

fn has_valid_bearer(st: &AppState, headers: &HeaderMap) -> bool {
    let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(tok) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) else {
        return false;
    };
    st.oauth.validate(tok.trim())
}

fn check_ui_auth(st: &AppState, headers: &HeaderMap, addr: SocketAddr, check_origin: bool) -> Result<(), Response> {
    if check_origin && !origin_allowed(st, headers) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "Cross-origin request blocked by CSRF guard"})),
        )
            .into_response());
    }
    let forwarded = headers.contains_key("x-forwarded-for") || headers.contains_key("cf-connecting-ip");
    let is_local = addr.ip().is_loopback() && !forwarded;
    if !is_local && !has_valid_bearer(st, headers) {
        return Err((
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(json!({"error": "Bearer token required for remote /ui access"})),
        )
            .into_response());
    }
    Ok(())
}

pub async fn index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(UI_HTML),
    )
}

pub async fn history(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let items = st.control.recent(200);
    let disk = crate::sysinfo::check_disk_space();
    let presence = crate::presence::sample_presence();
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "state": st.control.state().as_str(),
            "ttl_remaining_secs": st.control.remaining_ttl_secs(),
            "theme": st.control.theme(),
            "computer": st.control.computer(),
            "os": std::env::consts::OS,
            "step_count": st.control.step_count(),
            "elapsed_secs": st.control.elapsed_secs(),
            "disk": disk,
            "presence": presence,
            "quiet_mode": crate::presence::is_quiet_mode(),
            "cursor_mode": current_cursor_mode_str(),
            "cursor_glide_ms": current_cursor_glide_ms(),
            "event_tap_active": crate::interrupt::global().is_event_tap_active(),
            "takeover_state": crate::interrupt::global().takeover_state().as_str(),
            "pending_steer_count": st.control.pending_steer_count(),
            "pending_steer": st.control.peek_steer(),
            "zero_retention": crate::privacy::global().is_zero_retention(),
            "privacy_shield": crate::privacy::global().privacy_shield_ledger_json(),
            "mic_active": crate::voice::global_voice().is_mic_active(),
            "mic_status": crate::voice::global_voice().mic_status(),
            "voice_fast_action_enabled": crate::voice_intent::global_engine().is_enabled(),
            "voice_intents_executed": crate::voice_intent::global_engine().executed_count(),
            "last_voice_intent": crate::voice_intent::global_engine().last_intent(),
            "voice_barge_in_brakes": crate::voice::global_voice().barge_in_stats().0,
            "voice_barge_in_steers": crate::voice::global_voice().barge_in_stats().1,
            "speed_profile": st.control.speed_profile().as_str(),
            "effective_velocity_ms": st.control.effective_velocity_ms(None),
            "batch_narrate": st.control.batch_narrate(),
            "guardrail_rules": crate::safety_gate::global_gate().guardrail_rules(),
            "pending_flight_plan": st.control.active_pending_flight_plan_summary(),
            "voice_mode": crate::voice::global_voice().gate_config().mode.as_str(),
            "voice_config": crate::voice::global_voice().gate_config(),
            "caption_style": st.control.caption_style(),
            "voice_undo_stack_len": crate::voice_intent::global_engine().undo_stack_len(),
            "voice_undo_stack": crate::voice_intent::global_engine().undo_stack_snapshot(),
            "teach_mode": crate::overlay_draw::global_teach().is_enabled(),
            "coach_auto_advance": crate::overlay_draw::global_teach().status().coach_auto_advance,
            "teach_status": crate::overlay_draw::global_teach().status(),
            "safety_gate": crate::safety_gate::global_gate().status_json(),
            "action_journal": crate::action_journal::global_journal().status_json(),
            "takeover_auto_resume_ms": st.control.takeover_auto_resume_ms(),
            "steer_region": st.control.active_steer_region(),
            "vision_meta": crate::vision_ring::global_ring().feeder_status(),
            "portable_checkpoints": st.control.list_portable_checkpoints(),
            "items": items,
        })),
    )
        .into_response()
}

pub async fn get_spoke_status(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let hub_connected = st.hub.is_some();
    let card = tokio::task::spawn_blocking(move || {
        crate::pilot::spoke_status::collect_live_spoke_card(true, hub_connected, None)
    })
    .await
    .unwrap_or_else(|_| {
        crate::pilot::spoke_status::collect_live_spoke_card(true, hub_connected, None)
    });
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(card),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalModelsWarmReq {
    #[serde(default = "default_warm_action")]
    pub action: String,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub wait: Option<bool>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default)]
    pub vision_prompt: Option<String>,
}

fn default_warm_action() -> String {
    "status".into()
}

/// Local-only bounded warm local `Holo-Pilot-4B` supervisor endpoint (`POST /ui/local-models/warm`).
/// Guarded by `ui::local_only` + `check_ui_auth(..., true)` with `Cache-Control: no-store`.
/// Cold `"warm"` without `"wait": true` kicks off single-flight background warming and returns
/// `202 Accepted` immediately; `"warm"` when already ready (or with `"wait": true`) returns `200 OK`.
pub async fn post_local_models_warm(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LocalModelsWarmReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    #[cfg(target_os = "macos")]
    {
        let img = req
            .image_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from);
        match crate::pilot::local::run_warm_ui_action(
            &req.action,
            req.ttl_secs,
            req.wait.unwrap_or(false),
            req.prompt.as_deref(),
            img.as_deref(),
            req.vision_prompt.as_deref(),
        )
        .await
        {
            Ok((code, val)) => {
                let status = if code == 202 {
                    StatusCode::ACCEPTED
                } else {
                    StatusCode::OK
                };
                (status, [(header::CACHE_CONTROL, "no-store")], Json(val)).into_response()
            }
            Err(err) => (
                StatusCode::BAD_REQUEST,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": false,
                    "error": err,
                    "warm_supervisor": crate::pilot::local_models::warm_supervisor_status_json(),
                })),
            )
                .into_response(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = req;
        (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": "warm_local_supervisor_supported_on_macos_only",
                "warm_supervisor": crate::pilot::local_models::warm_supervisor_status_json(),
            })),
        )
            .into_response()
    }
}

pub async fn get_local_models(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let inv = crate::pilot::local_models::collect_live_local_inventory_nonblocking(
        None,
        Duration::from_millis(1_500),
    )
    .await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(inv),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneCommandReq {
    #[serde(default)]
    device_id: String,
    #[serde(default = "default_session_epoch")]
    session_epoch: u64,
    #[serde(default)]
    cmd_seq: u64,
    #[serde(default)]
    sent_ms: u64,
    #[serde(default)]
    command: String,
    #[serde(default)]
    steer_text: Option<String>,
    #[serde(default)]
    hold_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneAdminReq {
    #[serde(default)]
    advance_epoch: Option<u64>,
    #[serde(default)]
    set_hold_id: Option<u64>,
}

#[derive(Deserialize, Default)]
pub struct FleetDrawerQuery {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    needs_gui: Option<bool>,
    #[serde(default)]
    allow_hub_fallback: Option<bool>,
}

#[derive(Deserialize, Default)]
pub struct EfficiencyQuery {
    #[serde(default)]
    goal_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PrivacyWipeReq {
    #[serde(default)]
    include_checkpoints: bool,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SessionContinuityReq {
    op: String,
    #[serde(default)]
    goal_id: Option<String>,
    #[serde(default)]
    owner_node: Option<String>,
    #[serde(default)]
    owner_os: Option<String>,
    #[serde(default)]
    lease_epoch: Option<u64>,
    #[serde(default)]
    sealed_milestones: Option<Vec<String>>,
    #[serde(default)]
    active_constraints: Option<Vec<String>>,
    #[serde(default)]
    active_urls: Option<Vec<String>>,
    #[serde(default)]
    steps: Option<Vec<crate::pilot::session_continuity::ContinuityStep>>,
    #[serde(default)]
    target_node: Option<String>,
    #[serde(default)]
    target_os: Option<String>,
    #[serde(default)]
    target_online: Option<bool>,
    #[serde(default)]
    acking_node: Option<String>,
    #[serde(default)]
    acked_epoch: Option<u64>,
    #[serde(default)]
    new_os: Option<String>,
    #[serde(default)]
    now_ms: Option<u64>,
}

fn continuity_online_targets(st: &AppState) -> Vec<String> {
    st.hub
        .as_ref()
        .map(|h| {
            h.fleet_health_snapshot()
                .into_iter()
                .filter(|row| row["grade"].as_str() == Some("healthy"))
                .filter_map(|row| row["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Local-only `UF-26` Session Continuity Card read endpoint (`GET /ui/session-continuity`).
/// Protected by `ui::local_only` + `check_ui_auth(..., false)` + `Cache-Control: no-store`.
pub async fn get_session_continuity(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let targets = continuity_online_targets(&st);
    let mut payload = crate::pilot::session_continuity::session_continuity_status_json(&targets);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(payload),
    )
        .into_response()
}

/// Local-only `UF-26` Session Continuity Card & Seamless Device Handoff mutation endpoint
/// (`POST /ui/session-continuity`). Protected by `ui::local_only` + `check_ui_auth(..., true)` +
/// `#[serde(deny_unknown_fields)]` + `Cache-Control: no-store`.
pub async fn post_session_continuity(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<SessionContinuityReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let targets = continuity_online_targets(&st);
    let now_ms = req
        .now_ms
        .unwrap_or_else(crate::pilot::window_cache::now_epoch_ms);
    match req.op.trim() {
        "seed" => {
            let goal_id = crate::pilot::goal_recipes::sanitize_id(
                req.goal_id.as_deref().unwrap_or("g-session"),
            );
            let owner_node = req
                .owner_node
                .unwrap_or_else(|| st.control.computer().to_owned());
            let owner_os = crate::pilot::session_continuity::DeviceOs::parse_str(
                req.owner_os.as_deref().unwrap_or(crate::hub::local_os()),
            );
            let sess = crate::pilot::session_continuity::ActiveGoalSession {
                goal_id: if goal_id.is_empty() {
                    "g-session".into()
                } else {
                    goal_id
                },
                owner_node,
                owner_os,
                lease_epoch: req.lease_epoch.unwrap_or(1).max(1),
                sealed_milestones: req.sealed_milestones.unwrap_or_default(),
                active_constraints: req.active_constraints.unwrap_or_default(),
                active_urls: req.active_urls.unwrap_or_default(),
                steps: req.steps.unwrap_or_default(),
                pending_transfer: None,
            };
            crate::pilot::session_continuity::seed_global_session(sess);
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": true,
                    "session_continuity": crate::pilot::session_continuity::session_continuity_status_json(&targets),
                })),
            )
                .into_response()
        }
        "initiate" => {
            let target_node = req.target_node.as_deref().unwrap_or("").trim();
            let target_os = crate::pilot::session_continuity::DeviceOs::parse_str(
                req.target_os.as_deref().unwrap_or("macOS"),
            );
            let target_online = req.target_online.unwrap_or_else(|| {
                let norm = crate::pilot::goal_recipes::sanitize_id(target_node);
                targets
                    .iter()
                    .any(|t| crate::pilot::goal_recipes::sanitize_id(t) == norm)
            });
            let info = crate::pilot::session_continuity::FleetNodeInfo {
                node_id: target_node.to_owned(),
                os: target_os,
                online: target_online,
            };
            match crate::pilot::session_continuity::initiate_global_handoff(&info, now_ms) {
                Ok(bundle) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": true,
                        "bundle": bundle,
                        "session_continuity": crate::pilot::session_continuity::session_continuity_status_json(&targets),
                    })),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "reason": err,
                        "session_continuity": crate::pilot::session_continuity::session_continuity_status_json(&targets),
                    })),
                )
                    .into_response(),
            }
        }
        "ack" => {
            let acking = req
                .acking_node
                .as_deref()
                .or(req.target_node.as_deref())
                .unwrap_or("");
            let epoch = req.acked_epoch.or(req.lease_epoch).unwrap_or(0);
            let new_os = crate::pilot::session_continuity::DeviceOs::parse_str(
                req.new_os
                    .as_deref()
                    .or(req.target_os.as_deref())
                    .unwrap_or("macOS"),
            );
            match crate::pilot::session_continuity::commit_global_ack(acking, epoch, new_os) {
                Ok(()) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": true,
                        "session_continuity": crate::pilot::session_continuity::session_continuity_status_json(&targets),
                    })),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "reason": err,
                        "session_continuity": crate::pilot::session_continuity::session_continuity_status_json(&targets),
                    })),
                )
                    .into_response(),
            }
        }
        "reclaim" => {
            let reclaimed = crate::pilot::session_continuity::reclaim_global_if_timed_out(now_ms);
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": true,
                    "reclaimed": reclaimed,
                    "session_continuity": crate::pilot::session_continuity::session_continuity_status_json(&targets),
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": false, "status": "unknown_session_continuity_op"})),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FleetHealReq {
    op: String,
    #[serde(default)]
    node_id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    grade: Option<String>,
    #[serde(default)]
    http_status: Option<u16>,
    #[serde(default)]
    local_version: Option<String>,
    #[serde(default)]
    now_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FleetReconnectReq {
    node_id: String,
    #[serde(default)]
    now_ms: Option<u64>,
}

/// Local-only `UF-27` Live Fleet Auto-Heal drawer read endpoint (`GET /ui/fleet-heal`).
/// Protected by `ui::local_only` + `check_ui_auth(..., false)` + `Cache-Control: no-store`.
pub async fn get_fleet_heal(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let now_ms = crate::pilot::window_cache::now_epoch_ms();
    if let Some(hub) = st.hub.as_ref() {
        let rows = hub.fleet_health_snapshot();
        let _ = crate::pilot::fleet_auto_heal::sync_global_from_fleet_rows(
            &rows,
            env!("CARGO_PKG_VERSION"),
            now_ms,
        );
    }
    let mut payload = crate::pilot::fleet_auto_heal::fleet_auto_heal_status_json();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(payload),
    )
        .into_response()
}

/// Local-only `UF-27` Live Fleet Auto-Heal mutation endpoint (`POST /ui/fleet-heal`).
/// Protected by `ui::local_only` + `check_ui_auth(..., true)` + `#[serde(deny_unknown_fields)]`
/// + `Cache-Control: no-store`.
pub async fn post_fleet_heal(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<FleetHealReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let now_ms = req
        .now_ms
        .unwrap_or_else(crate::pilot::window_cache::now_epoch_ms);
    match req.op.trim() {
        "diagnose" => {
            let node_id = req.node_id.as_deref().unwrap_or("").trim();
            if node_id.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({"ok": false, "status": "missing_node_id"})),
                )
                    .into_response();
            }
            let display_name = req
                .display_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(node_id);
            let os = crate::pilot::fleet_auto_heal::PeerOs::parse_str(
                req.os.as_deref().unwrap_or("macos"),
            );
            let state = crate::pilot::fleet_auto_heal::PeerProbeState::infer(
                req.grade.as_deref().unwrap_or(""),
                req.http_status,
                req.state.as_deref(),
            );
            let obs = crate::pilot::fleet_auto_heal::PeerObservation {
                node_id,
                display_name,
                os,
                state,
                local_version: req.local_version.as_deref(),
                hub_version: env!("CARGO_PKG_VERSION"),
            };
            let card = crate::pilot::fleet_auto_heal::diagnose_global_peer(&obs, now_ms);
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": true,
                    "card": card,
                    "fleet_auto_heal": crate::pilot::fleet_auto_heal::fleet_auto_heal_status_json(),
                })),
            )
                .into_response()
        }
        "reconnect" => {
            let node_id = req.node_id.as_deref().unwrap_or("").trim();
            let (accepted, probe_ready) =
                crate::pilot::fleet_auto_heal::request_global_manual_reconnect(node_id, now_ms);
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": accepted,
                    "debounced": !accepted,
                    "node_id": node_id,
                    "probe_ready": probe_ready,
                    "fleet_auto_heal": crate::pilot::fleet_auto_heal::fleet_auto_heal_status_json(),
                })),
            )
                .into_response()
        }
        "clear" => {
            crate::pilot::fleet_auto_heal::clear_global_fleet_heal();
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": true,
                    "fleet_auto_heal": crate::pilot::fleet_auto_heal::fleet_auto_heal_status_json(),
                })),
            )
                .into_response()
        }
        "list" => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "fleet_auto_heal": crate::pilot::fleet_auto_heal::fleet_auto_heal_status_json(),
            })),
        )
            .into_response(),
        _ => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": false, "status": "unknown_fleet_heal_op"})),
        )
            .into_response(),
    }
}

/// Local-only `UF-27` 1-click reconnect shorthand matching Duo Cycle 9
/// `RemoteQuickControl.makeFleetReconnectRequest` (`POST /ui/fleet-reconnect`).
pub async fn post_fleet_reconnect(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<FleetReconnectReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let now_ms = req
        .now_ms
        .unwrap_or_else(crate::pilot::window_cache::now_epoch_ms);
    let node_id = req.node_id.trim();
    if node_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": false, "status": "missing_node_id"})),
        )
            .into_response();
    }
    let (accepted, probe_ready) =
        crate::pilot::fleet_auto_heal::request_global_manual_reconnect(node_id, now_ms);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": accepted,
            "debounced": !accepted,
            "node_id": node_id,
            "probe_ready": probe_ready,
        })),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct GoalRecipesReq {
    op: String,
    #[serde(default)]
    recipe_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    macro_id: Option<usize>,
    #[serde(default)]
    support: Option<usize>,
    #[serde(default)]
    step_count: Option<usize>,
    #[serde(default)]
    quarantined: Option<bool>,
    #[serde(default)]
    slot_kinds: Option<Vec<String>>,
    #[serde(default)]
    requires_confirm_at: Option<usize>,
    #[serde(default)]
    schedule_interval_secs: Option<u64>,
    #[serde(default)]
    schedule_enabled: Option<bool>,
    #[serde(default)]
    bound_slots: Option<Vec<String>>,
    #[serde(default)]
    slot_inputs: Option<Vec<String>>,
}

/// Local-only `UF-25` One-Tap Goal Recipe Pinning & Local Schedule Cards read endpoint
/// (`GET /ui/goal-recipes`). Protected by `ui::local_only` + `check_ui_auth(..., false)` +
/// `Cache-Control: no-store`.
pub async fn get_goal_recipes(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    crate::pilot::goal_recipes::ensure_global_hydrated(&st.cfg.dir);
    let mut payload = crate::pilot::goal_recipes::goal_recipes_status_json();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(payload),
    )
        .into_response()
}

/// Local-only `UF-25` One-Tap Goal Recipe Pinning & Local Schedule Cards mutation endpoint
/// (`POST /ui/goal-recipes`). Protected by `ui::local_only` + `check_ui_auth(..., true)` +
/// `#[serde(deny_unknown_fields)]` + `Cache-Control: no-store`.
pub async fn post_goal_recipes(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<GoalRecipesReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    crate::pilot::goal_recipes::ensure_global_hydrated(&st.cfg.dir);
    let now_ms = crate::pilot::window_cache::now_epoch_ms();
    match req.op.trim() {
        "pin" => {
            let raw_id = req.recipe_id.as_deref().unwrap_or("");
            let raw_title = req.title.as_deref().unwrap_or("");
            let macro_id = req.macro_id.unwrap_or(0);
            let src = if let Some(found) = crate::pilot::macro_miner::find_macro_source(macro_id) {
                found
            } else {
                let mut parsed_slots = Vec::new();
                if let Some(ref raw_kinds) = req.slot_kinds {
                    for k in raw_kinds {
                        match crate::pilot::goal_recipes::SlotKind::parse_str(k) {
                            Some(sk) => parsed_slots.push(sk),
                            None => {
                                return (
                                    StatusCode::OK,
                                    [(header::CACHE_CONTROL, "no-store")],
                                    Json(json!({
                                        "ok": false,
                                        "error": "invalid_slot_kind",
                                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                                    })),
                                )
                                    .into_response();
                            }
                        }
                    }
                }
                crate::pilot::goal_recipes::MacroSource {
                    macro_id,
                    support: req.support.unwrap_or(0),
                    quarantined: req.quarantined.unwrap_or(false),
                    slot_kinds: parsed_slots,
                    requires_confirm_at: req.requires_confirm_at,
                    step_count: req.step_count.unwrap_or(0),
                }
            };
            let bound_vec = req.bound_slots.unwrap_or_default();
            let bound_refs: Vec<&str> = bound_vec.iter().map(String::as_str).collect();
            let res = crate::pilot::goal_recipes::global_recipe_book()
                .lock()
                .map(|mut book| {
                    let pinned = book
                        .pin_macro(
                            raw_id,
                            raw_title,
                            &src,
                            req.schedule_interval_secs,
                            &bound_refs,
                            now_ms,
                        )
                        .cloned();
                    if let Ok(ref card) = pinned {
                        let _ = book.save_to_disk(&st.cfg.dir);
                        crate::pilot::goal_recipes::sync_recipe_with_scheduler(&st.cfg.dir, card);
                    }
                    pinned
                })
                .unwrap_or(Err(crate::pilot::goal_recipes::PinError::RecipeNotFound));
            match res {
                Ok(card) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": true,
                        "card": card,
                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                    })),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "reason": err,
                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                    })),
                )
                    .into_response(),
            }
        }
        "unpin" => {
            let raw_id = req.recipe_id.as_deref().unwrap_or("");
            let removed = crate::pilot::goal_recipes::global_recipe_book()
                .lock()
                .map(|mut book| {
                    let ok = book.unpin(raw_id);
                    if ok {
                        let _ = book.save_to_disk(&st.cfg.dir);
                        crate::pilot::goal_recipes::remove_recipe_schedule_job(&st.cfg.dir, raw_id);
                    }
                    ok
                })
                .unwrap_or(false);
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": removed,
                    "removed": removed,
                    "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                })),
            )
                .into_response()
        }
        "set_schedule" => {
            let raw_id = req.recipe_id.as_deref().unwrap_or("");
            let enabled = req.schedule_enabled.unwrap_or(true);
            let bound_refs: Option<Vec<&str>> = req
                .bound_slots
                .as_ref()
                .map(|v| v.iter().map(String::as_str).collect());
            let res = crate::pilot::goal_recipes::global_recipe_book()
                .lock()
                .map(|mut book| {
                    let updated = book
                        .set_schedule(
                            raw_id,
                            enabled,
                            req.schedule_interval_secs,
                            bound_refs.as_deref(),
                        )
                        .cloned();
                    if let Ok(ref card) = updated {
                        let _ = book.save_to_disk(&st.cfg.dir);
                        crate::pilot::goal_recipes::sync_recipe_with_scheduler(&st.cfg.dir, card);
                    }
                    updated
                })
                .unwrap_or(Err(crate::pilot::goal_recipes::PinError::RecipeNotFound));
            match res {
                Ok(card) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": true,
                        "card": card,
                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                    })),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "reason": err,
                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                    })),
                )
                    .into_response(),
            }
        }
        "launch" => {
            let raw_id = req.recipe_id.as_deref().unwrap_or("");
            let inputs_vec = req.slot_inputs.unwrap_or_default();
            let input_refs: Vec<&str> = inputs_vec.iter().map(String::as_str).collect();
            let res = crate::pilot::goal_recipes::global_recipe_book()
                .lock()
                .map(|mut book| {
                    let plan = book.prepare_launch(raw_id, &input_refs);
                    if plan.is_ok() {
                        let _ = book.save_to_disk(&st.cfg.dir);
                    }
                    plan
                })
                .unwrap_or(Err(crate::pilot::goal_recipes::PinError::RecipeNotFound));
            match res {
                Ok(plan) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": true,
                        "launch_plan": plan,
                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                    })),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "reason": err,
                        "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                    })),
                )
                    .into_response(),
            }
        }
        "quarantine_macro" => {
            let macro_id = req.macro_id.unwrap_or(0);
            let affected = crate::pilot::goal_recipes::global_recipe_book()
                .lock()
                .map(|mut book| {
                    let n = book.on_macro_quarantined(macro_id);
                    if n > 0 {
                        let _ = book.save_to_disk(&st.cfg.dir);
                        for c in book.list() {
                            if c.macro_id == macro_id {
                                crate::pilot::goal_recipes::remove_recipe_schedule_job(
                                    &st.cfg.dir,
                                    &c.recipe_id,
                                );
                            }
                        }
                    }
                    n
                })
                .unwrap_or(0);
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": true,
                    "affected": affected,
                    "goal_recipes": crate::pilot::goal_recipes::goal_recipes_status_json(),
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": false, "status": "unknown_goal_recipes_op"})),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct GoalEditReq {
    op: String,
    #[serde(default)]
    step_id: Option<String>,
    #[serde(default)]
    after_step_id: Option<String>,
    #[serde(default)]
    new_title: Option<String>,
    #[serde(default)]
    new_index: Option<usize>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
    #[serde(default)]
    constraint: Option<String>,
    #[serde(default)]
    cascade: bool,
    #[serde(default)]
    seed_goal_title: Option<String>,
    #[serde(default)]
    seed_steps: Option<Vec<crate::pilot::goal_store::StoredStep>>,
    #[serde(default)]
    seed_sealed_count: Option<usize>,
}

/// Local-only interactive Goal Step Editor & Mid-Run Constraint Injection endpoint (`POST /ui/goal-edit`, `UF-22`).
/// Protected by `ui::local_only` + `check_ui_auth(..., true)` with `#[serde(deny_unknown_fields)]`
/// and `Cache-Control: no-store`. Preserves Zone 0 + Zone 1 KV-cache prefix byte-identically.
/// Returns HTTP 200 with `{"ok": false, "outcome": {"Rejected": ...}}` for domain rejections
/// (matching `POST /ui/phone-command`), HTTP 400 for unknown `op`, HTTP 422 for unknown fields,
/// and HTTP 403 on cross-origin or unauthenticated requests.
pub async fn post_goal_edit(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<GoalEditReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    if req.op.trim() == "seed" {
        let title = req
            .seed_goal_title
            .as_deref()
            .unwrap_or("Current session");
        let stored = req.seed_steps.unwrap_or_default();
        let sealed = req.seed_sealed_count.unwrap_or(0);
        let compactor = crate::pilot::goal_compactor::GoalMilestoneCompactor::new(title, &[], 4);
        let records: Vec<crate::pilot::goal_compactor::GoalStepRecord> = stored
            .iter()
            .map(|s| crate::pilot::goal_compactor::GoalStepRecord {
                seq: s.seq,
                step_id: s.step_id.clone(),
                title: s.title.clone(),
                completed: s.completed,
                receipt: s.receipt.clone(),
                artifact_path: None,
            })
            .collect();
        let mut comp = compactor;
        let compacted = comp.compact(&records);
        let editable = crate::pilot::goal_store::to_editable_steps(&stored, sealed);
        crate::pilot::goal_editor::seed_global_goal_plan(
            compacted.zone0_pinned_prefix.clone(),
            compacted.zone1_sealed_milestones.clone(),
            sealed,
            editable,
        );
        let prompt_preview = comp.render_prompt_with_constraints(&compacted, &[]);
        return (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "status": "seeded",
                "kv_prefix_bytes": compacted.zone0_pinned_prefix.len() + compacted.zone1_sealed_milestones.len(),
                "prompt_len": prompt_preview.len(),
                "plan": crate::pilot::goal_editor::goal_editor_status_json(),
            })),
        )
            .into_response();
    }
    let edit_op = match req.op.trim() {
        "inject_constraint" => crate::pilot::goal_editor::GoalEditOp::InjectMidRunConstraint {
            constraint: req.constraint.unwrap_or_default(),
        },
        "skip_step" => crate::pilot::goal_editor::GoalEditOp::SkipStep {
            step_id: req.step_id.unwrap_or_default(),
            cascade: req.cascade,
        },
        "edit_title" => crate::pilot::goal_editor::GoalEditOp::EditStepTitle {
            step_id: req.step_id.unwrap_or_default(),
            new_title: req.new_title.unwrap_or_default(),
        },
        "reorder_step" => crate::pilot::goal_editor::GoalEditOp::ReorderPendingStep {
            step_id: req.step_id.unwrap_or_default(),
            new_index: req.new_index.unwrap_or(0),
        },
        "insert_after" => crate::pilot::goal_editor::GoalEditOp::InsertStepAfter {
            after_step_id: req.after_step_id.unwrap_or_default(),
            new_step: crate::pilot::goal_editor::EditableStep {
                step_id: req.step_id.unwrap_or_default(),
                title: req.new_title.unwrap_or_default(),
                depends_on: req.depends_on.unwrap_or_default(),
                status: crate::pilot::goal_editor::StepStatus::Pending,
            },
        },
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"ok": false, "status": "unknown_goal_edit_op"})),
            )
                .into_response();
        }
    };
    let (outcome, plan) = crate::pilot::goal_editor::apply_global_goal_edit(edit_op);
    let ok = matches!(
        outcome,
        crate::pilot::goal_editor::GoalEditOutcome::Applied { .. }
    );
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": ok,
            "outcome": outcome,
            "plan": plan,
            "soft_hold_ms": crate::pilot::latency_governor::current_global_soft_hold_ms(),
        })),
    )
        .into_response()
}

/// Local-only live Privacy Shield counter endpoint (`GET /ui/privacy-status`, `UF-20`).
/// Structurally zero-leak: emits numeric counters and palette tokens only (zero app names).
pub async fn get_privacy_status(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "shield": crate::pilot::privacy_shield::privacy_shield_snapshot_json(),
        })),
    )
        .into_response()
}

/// Local-only 1-click Zero-Retention Panic Scrub endpoint (`POST /ui/privacy-wipe`, `UF-20`).
/// Wipes ephemeral RAM vision frames, prewarm cache, steer queue, voice buffers, and OCR cache
/// while preserving durable Goal Mode checkpoints unless `include_checkpoints == true`.
pub async fn post_privacy_wipe(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PrivacyWipeReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let (receipt, shield) = crate::pilot::privacy_shield::execute_panic_scrub(
        &st.control,
        &st.cfg.dir,
        req.include_checkpoints,
    );
    #[cfg(target_os = "macos")]
    let warm_local_stopped = crate::pilot::local::stop_warm_supervisor("privacy_wipe").await;
    #[cfg(not(target_os = "macos"))]
    let warm_local_stopped = json!({"stopped": false, "reason": "unsupported"});
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "receipt": receipt,
            "shield": shield,
            "warm_local_stopped": warm_local_stopped,
        })),
    )
        .into_response()
}

fn default_session_epoch() -> u64 {
    1
}

/// Local-only 7-day Efficiency Ledger & Redacted Markdown Receipt endpoint (`GET /ui/efficiency`, `UF-19`).
/// Protected by `ui::local_only` + `check_ui_auth` with `Cache-Control: no-store`.
pub async fn get_efficiency_ledger(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<EfficiencyQuery>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let weekly = crate::pilot::efficiency::global_weekly_summary();
    let db_path = st.cfg.dir.join("goals.db");
    let receipt_md = if db_path.is_file() {
        crate::pilot::goal_store::GoalStore::open(&db_path)
            .ok()
            .and_then(|store| {
                if let Some(ref gid) = q.goal_id {
                    if crate::pilot::goal_store::is_safe_goal_id(gid) {
                        return store.export_redacted_receipt_md(gid, &weekly).ok();
                    }
                    return None;
                }
                store
                    .list_active_goals()
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .or_else(|| {
                        store
                            .list_finished_goals(1)
                            .ok()
                            .and_then(|v| v.into_iter().next())
                    })
                    .and_then(|rec| store.export_redacted_receipt_md(&rec.goal_id, &weekly).ok())
            })
            .unwrap_or_else(|| {
                crate::pilot::efficiency::render_redacted_receipt_md(
                    "Current session",
                    st.control.state().as_str(),
                    st.control.step_count() as usize,
                    st.control.step_count() as usize,
                    st.control.elapsed_secs(),
                    &[],
                    &weekly,
                )
            })
    } else {
        crate::pilot::efficiency::render_redacted_receipt_md(
            "Current session",
            st.control.state().as_str(),
            st.control.step_count() as usize,
            st.control.step_count() as usize,
            st.control.elapsed_secs(),
            &[],
            &weekly,
        )
    };
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "weekly": weekly,
            "turn": crate::pilot::efficiency::snapshot_for_goal_packet(1),
            "receipt_md": receipt_md,
        })),
    )
        .into_response()
}

/// Local-only live Fleet Health & Handoff Drawer endpoint (`GET /ui/fleet`, `UF-18`).
/// Protected by `ui::local_only` + `check_ui_auth`.
pub async fn get_fleet_drawer(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<FleetDrawerQuery>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let fleet = st.hub.as_ref().map(|h| h.fleet_cache_json());
    let drawer = crate::pilot::fleet_health::build_drawer_from_hub_cache(
        env!("CARGO_PKG_VERSION"),
        &st.control.computer(),
        fleet.as_ref(),
        crate::hub::cached_local_tcc(),
    );
    let handoff = crate::pilot::fleet_health::select_handoff_target(
        &drawer,
        q.target.as_deref(),
        q.needs_gui.unwrap_or(false),
        q.allow_hub_fallback.unwrap_or(false),
    );
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "drawer": drawer.to_json(),
            "handoff": handoff.to_json(),
        })),
    )
        .into_response()
}

/// Host-only session/hold administration endpoint (`POST /ui/phone-admin`).
/// Separated from `POST /ui/phone-command` so remote device packets can never
/// mutate session epoch or active hold IDs.
pub async fn post_phone_admin(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PhoneAdminReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    if req.advance_epoch.is_none() && req.set_hold_id.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": false, "status": "missing_admin_action"})),
        )
            .into_response();
    }
    let mut status = "hold_updated";
    if let Some(next_epoch) = req.advance_epoch {
        if let Err(why) = crate::pilot::phone_mirror::advance_global_session_epoch(next_epoch) {
            return (
                StatusCode::BAD_REQUEST,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"ok": false, "status": why})),
            )
                .into_response();
        }
        status = "epoch_advanced";
    }
    if let Some(hid) = req.set_hold_id {
        crate::pilot::phone_mirror::set_global_active_hold(if hid == 0 { None } else { Some(hid) });
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "status": status,
            "phone_remote_gate": crate::pilot::phone_mirror::remote_gate_status_json(),
        })),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PhoneHandoffReq {
    op: String,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    concealed_pasteboard: bool,
    #[serde(default)]
    explicit_user_override: bool,
    #[serde(default)]
    mime: Option<String>,
    #[serde(default)]
    bytes_len: Option<usize>,
    #[serde(default)]
    magic_hex: Option<String>,
    #[serde(default)]
    content_hash: Option<u64>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default = "default_session_epoch")]
    session_epoch: u64,
    #[serde(default)]
    cmd_seq: u64,
    #[serde(default)]
    sent_ms: u64,
    #[serde(default)]
    transcript: Option<String>,
}

/// Local-only DUO-01 Shared Clipboard/Link/Screenshot Handoff & Off-Mac Voice-to-Mac-Goal
/// Launcher endpoint (`POST /ui/phone-handoff`). Protected by `ui::local_only` +
/// `check_ui_auth(..., true)` + `#[serde(deny_unknown_fields)]` + `Cache-Control: no-store`.
pub async fn post_phone_handoff(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PhoneHandoffReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let origin = match req
        .origin
        .as_deref()
        .unwrap_or("iphone_duo")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "mac" | "mac_hub" => crate::pilot::duo_handoff::DeviceOrigin::MacHub,
        "watch" | "apple_watch" => crate::pilot::duo_handoff::DeviceOrigin::AppleWatch,
        _ => crate::pilot::duo_handoff::DeviceOrigin::IphoneDuo,
    };
    let now_ms = crate::pilot::window_cache::now_epoch_ms();
    match req.op.trim() {
        "link" => {
            let url = req.url.as_deref().unwrap_or("");
            let verdict = crate::pilot::duo_handoff::accept_global_handoff(
                origin,
                &crate::pilot::duo_handoff::HandoffPayload::LinkUrl(url),
                now_ms,
            );
            let ok = matches!(
                verdict,
                crate::pilot::duo_handoff::HandoffVerdict::Accepted { .. }
            );
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": ok,
                    "verdict": verdict,
                    "duo_handoff": crate::pilot::duo_handoff::duo_handoff_status_json(),
                })),
            )
                .into_response()
        }
        "snippet" => {
            let text = req.text.as_deref().unwrap_or("");
            let concealed = req.concealed_pasteboard
                || (origin == crate::pilot::duo_handoff::DeviceOrigin::MacHub
                    && crate::privacy::is_system_clipboard_concealed());
            let verdict = crate::pilot::duo_handoff::accept_global_handoff(
                origin,
                &crate::pilot::duo_handoff::HandoffPayload::TextSnippet {
                    text,
                    concealed_pasteboard: concealed,
                    explicit_user_override: req.explicit_user_override,
                },
                now_ms,
            );
            let ok = matches!(
                verdict,
                crate::pilot::duo_handoff::HandoffVerdict::Accepted { .. }
            );
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": ok,
                    "verdict": verdict,
                    "duo_handoff": crate::pilot::duo_handoff::duo_handoff_status_json(),
                })),
            )
                .into_response()
        }
        "screenshot" => {
            let mime = match req
                .mime
                .as_deref()
                .unwrap_or("png")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "jpg" | "jpeg" | "image/jpeg" => crate::pilot::duo_handoff::ImageMime::Jpeg,
                _ => crate::pilot::duo_handoff::ImageMime::Png,
            };
            let magic = req
                .magic_hex
                .as_deref()
                .and_then(crate::pilot::duo_handoff::parse_magic_hex8)
                .unwrap_or([0u8; 8]);
            let verdict = crate::pilot::duo_handoff::accept_global_handoff(
                origin,
                &crate::pilot::duo_handoff::HandoffPayload::Screenshot {
                    mime,
                    bytes_len: req.bytes_len.unwrap_or(0),
                    magic_prefix: magic,
                    content_hash: req.content_hash.unwrap_or(0),
                },
                now_ms,
            );
            let ok = matches!(
                verdict,
                crate::pilot::duo_handoff::HandoffVerdict::Accepted { .. }
            );
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": ok,
                    "verdict": verdict,
                    "duo_handoff": crate::pilot::duo_handoff::duo_handoff_status_json(),
                })),
            )
                .into_response()
        }
        "launch_goal" => {
            let device_id = req.device_id.as_deref().unwrap_or("");
            let transcript = req.transcript.as_deref().unwrap_or("");
            let launch_req = crate::pilot::duo_handoff::VoiceGoalLaunchRequest {
                device_id,
                origin,
                session_epoch: req.session_epoch,
                cmd_seq: req.cmd_seq,
                sent_ms: req.sent_ms,
                transcript,
            };
            let verdict = crate::pilot::duo_handoff::launch_global_voice_goal(&launch_req, now_ms);
            let ok = matches!(
                verdict,
                crate::pilot::duo_handoff::GoalLaunchVerdict::Launched { .. }
            );
            if ok {
                st.control
                    .push_steer(transcript.trim().to_owned(), "phone-goal", None);
            }
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": ok,
                    "verdict": verdict,
                    "duo_handoff": crate::pilot::duo_handoff::duo_handoff_status_json(),
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": false, "status": "unknown_phone_handoff_op"})),
        )
            .into_response(),
    }
}

/// Authenticated iPhone `PilotHands` & Apple Watch bi-directional quick-control
/// endpoint (`POST /ui/phone-command`, `UF-17`). Protected by `ui::local_only`
/// + `check_ui_auth` (CSRF/Origin + remote auth) and `RemoteControlGate`.
pub async fn post_phone_command(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PhoneCommandReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let cmd = match req.command.trim().to_ascii_lowercase().as_str() {
        "stop" => crate::pilot::phone_mirror::RemoteCommand::Stop,
        "pause" => crate::pilot::phone_mirror::RemoteCommand::Pause,
        "resume" => crate::pilot::phone_mirror::RemoteCommand::Resume,
        "undo" => crate::pilot::phone_mirror::RemoteCommand::Undo,
        "quick_steer" | "steer" => crate::pilot::phone_mirror::RemoteCommand::QuickSteer(
            req.steer_text.unwrap_or_default(),
        ),
        "confirm_countdown" | "confirm" => {
            crate::pilot::phone_mirror::RemoteCommand::ConfirmCountdown {
                hold_id: req.hold_id.unwrap_or(0),
            }
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "seq": req.cmd_seq, "status": "unknown_command"})),
            )
                .into_response();
        }
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    // Never default sent_ms == 0 to now_ms: ConfirmCountdown MUST fail closed
    // when the sender omits or zeroes its timestamp!
    let pkt = crate::pilot::phone_mirror::RemoteControlPacket {
        device_id: req.device_id,
        session_epoch: req.session_epoch,
        cmd_seq: req.cmd_seq,
        sent_ms: req.sent_ms,
        command: cmd,
    };
    let decision = crate::pilot::phone_mirror::process_global_remote_command(pkt, now_ms);
    let ack_str = match decision {
        crate::pilot::phone_mirror::RemoteControlDecision::ExecuteImmediateStop { ack_json } => {
            let _ = apply_control_action(&st.control, crate::interrupt::global(), "stop");
            ack_json
        }
        crate::pilot::phone_mirror::RemoteControlDecision::Execute { command, ack_json } => {
            match command {
                crate::pilot::phone_mirror::RemoteCommand::Stop => {
                    let _ = apply_control_action(&st.control, crate::interrupt::global(), "stop");
                }
                crate::pilot::phone_mirror::RemoteCommand::Pause => {
                    let _ = apply_control_action(&st.control, crate::interrupt::global(), "pause");
                }
                crate::pilot::phone_mirror::RemoteCommand::Resume => {
                    let _ = apply_control_action(&st.control, crate::interrupt::global(), "resume");
                }
                crate::pilot::phone_mirror::RemoteCommand::Undo => {
                    let _ = crate::action_journal::global_journal().rewind_last_native();
                }
                crate::pilot::phone_mirror::RemoteCommand::QuickSteer(text) => {
                    st.control.push_steer(text, "phone", None);
                }
                crate::pilot::phone_mirror::RemoteCommand::ConfirmCountdown { .. } => {
                    #[cfg(target_os = "macos")]
                    let _ = crate::pilot::hold::confirm_remote();
                    let _ = apply_control_action(&st.control, crate::interrupt::global(), "resume");
                }
            }
            ack_json
        }
        crate::pilot::phone_mirror::RemoteControlDecision::Reject { ack_json, .. } => ack_json,
    };
    let ack_val: serde_json::Value =
        serde_json::from_str(&ack_str).unwrap_or_else(|_| json!({"ok": false, "status": "ack_err"}));
    (StatusCode::OK, Json(ack_val)).into_response()
}

pub async fn diagnostics(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let items = st.control.recent(100);
    let err_count = items.iter().filter(|i| i.is_error).count();
    let (p_open, p_hits, p_misses, p_reconn) = crate::cdp_pool::stats();
    let mut by_tool: std::collections::BTreeMap<String, (usize, usize, Vec<u64>, usize)> = std::collections::BTreeMap::new();
    for it in &items {
        let e = by_tool.entry(it.tool.clone()).or_insert((0, 0, Vec::new(), 0));
        e.0 += 1;
        if it.is_error { e.1 += 1; }
        e.2.push(it.duration_ms);
        e.3 += it.result_preview.len();
    }
    let mut tool_profiler = serde_json::Map::new();
    for (tname, (calls, errs, mut durs, bytes)) in by_tool {
        durs.sort_unstable();
        let avg_ms = if calls > 0 { durs.iter().sum::<u64>() / calls as u64 } else { 0 };
        let p95_idx = ((durs.len().saturating_sub(1)) * 95) / 100;
        let p95_ms = durs.get(p95_idx).copied().unwrap_or(0);
        tool_profiler.insert(tname, json!({
            "calls": calls,
            "errors": errs,
            "avg_ms": avg_ms,
            "p95_ms": p95_ms,
            "preview_bytes": bytes,
        }));
    }
    let fleet = st.hub.as_ref().map(|h| h.fleet_cache_json());
    let fleet_drawer = crate::pilot::fleet_health::build_drawer_from_hub_cache(
        env!("CARGO_PKG_VERSION"),
        &st.control.computer(),
        fleet.as_ref(),
        crate::hub::cached_local_tcc(),
    )
    .to_json();
    let privacy_blanked = crate::privacy::global().check_frontmost_sensitive().is_some();
    crate::pilot::prewarm_cache::sync_privacy_blanked(privacy_blanked);
    crate::pilot::speculative_probe::sync_global_privacy_blanked(privacy_blanked);
    crate::pilot::goal_recipes::ensure_global_hydrated(&st.cfg.dir);
    let goal_recipes_status = crate::pilot::goal_recipes::goal_recipes_status_json();
    let continuity_targets = continuity_online_targets(&st);
    let session_continuity_status =
        crate::pilot::session_continuity::session_continuity_status_json(&continuity_targets);
    let game_shield_status =
        crate::pilot::game_shield::global_game_shield_wire_json(&st.control.computer());
    let fleet_auto_heal_status = crate::pilot::fleet_auto_heal::fleet_auto_heal_status_json();
    let deploy_freshness_status = crate::pilot::deploy_freshness::deploy_freshness_status_json();
    let speculative_probe_status = crate::pilot::speculative_probe::speculative_probe_status_json();
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"diagnostics-redacted.json\""),
        ],
        Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "generated_at": crate::durable::now_iso(),
            "computer": st.control.computer(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "uptime_secs": st.control.elapsed_secs(),
            "control": {
                "state": st.control.state().as_str(),
                "ttl_remaining_secs": st.control.remaining_ttl_secs(),
                "step_count": st.control.step_count(),
                "cursor_mode": current_cursor_mode_str(),
                "cursor_glide_ms": current_cursor_glide_ms(),
                "event_tap_active": crate::interrupt::global().is_event_tap_active(),
                "takeover_state": crate::interrupt::global().takeover_state().as_str(),
                "takeover_on_input": crate::interrupt::global().takeover_on_input(),
                "auto_takeover_pause": crate::interrupt::global().takeover_on_input(),
                "pending_steer_count": st.control.pending_steer_count(),
            },
            "vision": {
                "sck_active": crate::vision_ring::hardware_status().sck_active,
                "metal_diff_ready": crate::vision_ring::hardware_status().metal_diff_ready,
                "ring_fps": crate::vision_ring::global_ring().ring_fps(),
                "sck_frames": crate::vision_ring::hardware_status().sck_frames,
                "tcc_denied": crate::vision_ring::hardware_status().tcc_denied,
                "ring_len": crate::vision_ring::global_ring().len(),
            },
            "privacy": {
                "zero_retention": crate::privacy::global().is_zero_retention(),
                "sensitive_apps": crate::privacy::global().sensitive_apps(),
                "frontmost_sensitive": crate::privacy::global().check_frontmost_sensitive(),
                "shield_ledger": crate::privacy::global().privacy_shield_ledger_json(),
            },
            "privacy_shield": crate::privacy::global().privacy_shield_ledger_json(),
            "efficiency": crate::vision_ring::global_efficiency().snapshot_json(),
            "distilled_macros": crate::pilot::macro_miner::active_macro_count(),
            "provider_router": crate::pilot::provider_router::router_status_json(),
            "phone_remote_gate": crate::pilot::phone_mirror::remote_gate_status_json(),
            "fleet_drawer": fleet_drawer,
            "prewarm_cache": crate::pilot::prewarm_cache::prewarm_cache_status_json(),
            "lane_leases": crate::pilot::window_lease::lane_leases_status_json(),
            "efficiency_ledger": crate::pilot::efficiency::weekly_summary_json(),
            "privacy_shield_pill": crate::pilot::privacy_shield::privacy_shield_snapshot_json(),
            "voice_pacing": crate::pilot::voice_pacing::voice_pacing_status_json(),
            "ocr_diff": crate::pilot::ocr_diff::ocr_diff_status_json(),
            "local_kv_slots": crate::pilot::local_slot_pin::local_kv_slots_status_json(),
            "local_sha256_cache": crate::pilot::local_slot_pin::sha256_cache_status_json(),
            "goal_editor": crate::pilot::goal_editor::goal_editor_status_json(),
            "latency_governor": crate::pilot::latency_governor::latency_governor_status_json(),
            "failure_autopsy": crate::pilot::failure_autopsy::autopsy_status_json(),
            "bg_ax_verify": crate::pilot::bg_ax_verify::bg_ax_status_json(),
            "focus_shield": crate::pilot::focus_shield::focus_shield_status_json(),
            "window_cache": crate::pilot::window_cache::window_cache_status_json(),
            "duo_handoff": crate::pilot::duo_handoff::duo_handoff_status_json(),
            "goal_recipes": goal_recipes_status,
            "batch_preflight": crate::pilot::batch_preflight::batch_preflight_status_json(),
            "live_compactor": crate::pilot::live_compactor::live_compactor_status_json(),
            "session_continuity": session_continuity_status,
            "local_gbnf_ax_delta": crate::pilot::local_gbnf_ax_delta::local_gbnf_ax_delta_status_json(),
            "game_shield": game_shield_status,
            "fleet_auto_heal": fleet_auto_heal_status,
            "deploy_freshness": deploy_freshness_status,
            "speculative_probe": speculative_probe_status,
            "zero_gap": crate::pilot::zero_gap::zero_gap_status_json(),
            "lookahead_warmer": crate::pilot::lookahead_warmer::lookahead_warmer_status_json(),
            "live_stream_setup_blueprints": crate::pilot::live_stream::provider_blueprints(
                crate::pilot::eagerness::Eagerness::Medium,
            ),
            "voice": {
                "total_events": crate::voice::global_voice().stats().0,
                "tier0_aborts": crate::voice::global_voice().stats().1,
                "voice_barge_in_brakes": crate::voice::global_voice().barge_in_stats().0,
                "voice_barge_in_steers": crate::voice::global_voice().barge_in_stats().1,
                "speed_profile": st.control.speed_profile().as_str(),
                "effective_velocity_ms": st.control.effective_velocity_ms(None),
                "batch_narrate": st.control.batch_narrate(),
                "guardrail_rules_count": crate::safety_gate::global_gate().guardrail_rules().len(),
                "mic_active": crate::voice::global_voice().is_mic_active(),
                "mic_status": crate::voice::global_voice().mic_status(),
                "voice_fast_action_enabled": crate::voice_intent::global_engine().is_enabled(),
                "voice_intents_executed": crate::voice_intent::global_engine().executed_count(),
                "last_voice_intent": crate::voice_intent::global_engine().last_intent(),
                "gate_config": crate::voice::global_voice().gate_config(),
                "undo_stack_len": crate::voice_intent::global_engine().undo_stack_len(),
                "undo_stack": crate::voice_intent::global_engine().undo_stack_snapshot(),
            },
            "teach": crate::overlay_draw::global_teach().status(),
            "safety_gate": crate::safety_gate::global_gate().status_json(),
            "action_journal": crate::action_journal::global_journal().status_json(),
            "disk_health": crate::sysinfo::check_disk_space(),
            "user_presence": crate::presence::sample_presence(),
            "cdp_pool": {
                "open": p_open,
                "hits": p_hits,
                "misses": p_misses,
                "reconnects": p_reconn,
            },
            "fleet": fleet,
            "learned_fixes_count": crate::agent::learned_fixes_count(&st.cfg.dir),
            "active_recalls": crate::agent::active_recalls_snapshot(),
            "agent_opened_tabs": crate::browser::agent_opened_tabs_count(),
            "action_verify_rate": crate::agent::action_verify_rate(),
            "action_verify": crate::agent::action_verify_stats(),
            "stream": {
                "active_viewers": active_stream_viewers(),
                "active_mjpeg_viewers": ACTIVE_MJPEG_VIEWERS.load(Ordering::Acquire),
                "active_ws_viewers": ACTIVE_WS_VIEWERS.load(Ordering::Acquire),
                "max_viewers": MAX_STREAM_VIEWERS,
                "shared_encodes": STREAM_ENCODE_COUNT.load(Ordering::Relaxed),
                "ws_enabled": true,
            },
            "stage_traces": crate::action_receipt::recent_stage_traces(16),
            "tool_profiler": tool_profiler,
            "recent_errors_in_last_100": err_count,
            "recent_actions": items.into_iter().take(30).collect::<Vec<_>>(),
        })),
    )
        .into_response()
}

fn current_cursor_mode_str() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        crate::mac::input::current_glide_mode().as_str()
    }
    #[cfg(not(target_os = "macos"))]
    {
        "warp"
    }
}

fn current_cursor_glide_ms() -> u64 {
    #[cfg(target_os = "macos")]
    {
        crate::mac::input::current_glide_base_ms()
    }
    #[cfg(not(target_os = "macos"))]
    {
        220
    }
}

/// Applies a control action directly to `AgentControl` + `AbortFlag` (shared by HTTP `/ui/control`
/// and unit tests).
pub(crate) fn apply_control_action(
    control: &crate::control::AgentControl,
    abort_flag: &crate::interrupt::AbortFlag,
    act: &str,
) -> Option<RunState> {
    match act {
        "pause" => {
            let _ = crate::pilot::zero_gap::trip_voice_barge_in_fence("pause");
            control.set_state(RunState::Paused);
            Some(RunState::Paused)
        }
        "resume" | "run" | "running" => {
            abort_flag.resume();
            crate::pilot::zero_gap::clear_voice_barge_in_fence();
            control.set_state(RunState::Running);
            Some(RunState::Running)
        }
        "stop" => {
            abort_flag.trigger_abort(crate::interrupt::AbortReason::Manual);
            let _ = crate::pilot::zero_gap::trip_voice_barge_in_fence("stop");
            control.set_state(RunState::Stopped);
            Some(RunState::Stopped)
        }
        "toggle_pause" => {
            let next = control.toggle_pause();
            if next == RunState::Running {
                abort_flag.resume();
                crate::pilot::zero_gap::clear_voice_barge_in_fence();
            } else {
                let _ = crate::pilot::zero_gap::trip_voice_barge_in_fence("toggle_pause");
            }
            Some(next)
        }
        _ => None,
    }
}

#[derive(Deserialize)]
pub struct ControlReq {
    pub action: Option<String>,
    pub theme: Option<String>,
    pub quiet_mode: Option<bool>,
    pub steer: Option<String>,
    pub cursor_mode: Option<String>,
    pub cursor_glide_ms: Option<u64>,
    pub annotate: Option<serde_json::Value>,
    pub zero_retention: Option<bool>,
    pub add_sensitive_app: Option<String>,
    pub remove_sensitive_app: Option<String>,
    pub voice_fast_action: Option<bool>,
    pub voice_mode: Option<String>,
    pub voice_ptt_held: Option<bool>,
    pub voice_vad_rms_threshold: Option<f32>,
    pub voice_silence_hangover_ms: Option<u64>,
    pub teach_mode: Option<bool>,
    pub confirm_destructive: Option<bool>,
    pub safety_gate_mode: Option<String>,
    pub safety_gate_countdown_ms: Option<u64>,
    pub safety_gate_id: Option<u64>,
    pub multiplier: Option<f32>,
    pub app: Option<String>,
    pub steer_region: Option<[i32; 4]>,
    pub steer_region_note: Option<String>,
    pub steer_region_ttl_ms: Option<u64>,
    pub pill_position: Option<serde_json::Value>,
    #[serde(default)]
    pub pin_only: Option<bool>,
    #[serde(default)]
    pub steps: Option<usize>,
    #[serde(default)]
    pub batch_id: Option<u64>,
    #[serde(default)]
    pub scope: Option<String>,
    pub takeover_auto_resume_ms: Option<u64>,
    pub caption_preset: Option<String>,
    pub bg_hex: Option<String>,
    pub fg_hex: Option<String>,
    pub speed_profile: Option<String>,
    pub batch_narrate: Option<bool>,
    pub macro_name: Option<String>,
    pub limit: Option<usize>,
    pub guardrail_rule: Option<serde_json::Value>,
    pub guardrail_id: Option<String>,
    pub plan_id: Option<String>,
}

/// `[W21-03]` Local-only metadata endpoint for the privacy-gated adaptive-FPS `VisionRing` feeder.
pub async fn get_vision_meta(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    Json(crate::vision_ring::global_ring().feeder_status()).into_response()
}

const MAX_VISION_DELTA_SUBS: usize = 8;
static ACTIVE_VISION_DELTA_SUBS: AtomicUsize = AtomicUsize::new(0);

struct VisionDeltaSubGuard;

impl VisionDeltaSubGuard {
    fn try_acquire() -> Option<Self> {
        let mut cur = ACTIVE_VISION_DELTA_SUBS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_VISION_DELTA_SUBS {
                return None;
            }
            match ACTIVE_VISION_DELTA_SUBS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for VisionDeltaSubGuard {
    fn drop(&mut self) {
        ACTIVE_VISION_DELTA_SUBS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `[W23-03]` / `[W25-02]` Local-only delta-only SSE stream (`GET /ui/vision/deltas`).
/// Bounded to 8 concurrent subscribers (429 when exceeded), drops `VisionDemandGuard` in < 5ms
/// via `tx.closed()` select, and reports honest platform `target_fps`/`backend` on meta frames.
pub async fn vision_deltas(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let Some(sub_guard) = VisionDeltaSubGuard::try_acquire() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "ok": false,
                "error": format!("Too many concurrent /ui/vision/deltas subscribers (max {MAX_VISION_DELTA_SUBS}).")
            })),
        )
            .into_response();
    };
    let (tx, mrx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(32);
    tokio::spawn(async move {
        let _sub_guard = sub_guard;
        let ring = crate::vision_ring::global_ring();
        let _demand = ring.acquire_demand();
        let mut init = ring.feeder_status();
        let backend_unavailable = init["backend"].as_str() == Some("unavailable")
            && init["target_fps"].as_u64().unwrap_or(0) == 0;
        if backend_unavailable {
            if let Some(obj) = init.as_object_mut() {
                obj.insert("unavailable".into(), json!(true));
            }
        }
        let mut last_seq = init["latest_seq"].as_u64().unwrap_or(0);
        let mut last_blanked = init["privacy_blanked"].as_bool().unwrap_or(false);
        if tx
            .send(Ok(Event::default().event("meta").data(init.to_string())))
            .await
            .is_err()
        {
            return;
        }
        if backend_unavailable {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
            }
            return;
        }
        loop {
            if tx.is_closed() {
                break;
            }
            let priv_now = crate::privacy::global().is_zero_retention()
                || crate::privacy::global().check_frontmost_sensitive().is_some();
            if priv_now != last_blanked {
                last_blanked = priv_now;
                let st_json = ring.feeder_status();
                let payload = json!({
                    "seq": last_seq,
                    "privacy_blanked": priv_now,
                    "target_fps": st_json["target_fps"],
                    "backend": st_json["backend"],
                });
                if tx
                    .send(Ok(Event::default().event("meta").data(payload.to_string())))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            if priv_now {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
                continue;
            }
            let next_delta = tokio::select! {
                _ = tx.closed() => break,
                d = ring.wait_for_next_delta(last_seq, 1_500) => d,
            };
            match next_delta {
                Some((seq, dirty, bbox, scale)) => {
                    last_seq = seq;
                    let payload = json!({
                        "seq": seq,
                        "dirty_tiles": dirty,
                        "bbox": bbox,
                        "scale": scale,
                        "privacy_blanked": false,
                    });
                    if tx
                        .send(Ok(Event::default().event("delta").data(payload.to_string())))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                None => {
                    if tx.is_closed() {
                        break;
                    }
                }
            }
        }
    });
    struct DeltaStream(tokio::sync::mpsc::Receiver<Result<Event, Infallible>>);
    impl futures_core::Stream for DeltaStream {
        type Item = Result<Event, Infallible>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.0.poll_recv(cx)
        }
    }
    Sse::new(DeltaStream(mrx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
        .into_response()
}

/// `[W25-03]` Local-only hub/spoke portable checkpoint listing (`GET /ui/checkpoints`).
pub async fn get_checkpoints(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let mut merged = st.control.list_portable_checkpoints();
    let zr = crate::privacy::global().is_zero_retention();
    if !zr {
        let mut seen: std::collections::HashSet<String> =
            merged.iter().map(|c| c.id.clone()).collect();
        for mut disk_cp in crate::agent::list_portable_checkpoints_disk(&st.cfg.dir) {
            disk_cp.redact_ephemeral_fields();
            if seen.insert(disk_cp.id.clone()) {
                merged.push(disk_cp);
            }
        }
        merged.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    }
    for cp in &mut merged {
        cp.redact_ephemeral_fields();
    }
    Json(json!({
        "ok": true,
        "computer": st.control.computer(),
        "os": std::env::consts::OS,
        "zero_retention": zr,
        "count": merged.len(),
        "checkpoints": merged,
    }))
    .into_response()
}

/// `[W27-02]` Validates payload bounds on `POST /ui/checkpoints/import` (`target_refs <= 64`,
/// each `target_ref <= 256` bytes, `notes <= 4096` bytes).
pub(crate) fn validate_checkpoint_import_bounds(
    cp: &crate::control::PortableCheckpoint,
) -> Result<(), String> {
    if cp.target_refs.len() > 64 {
        return Err(format!(
            "target_refs exceeds maximum of 64 entries (got {})",
            cp.target_refs.len()
        ));
    }
    if let Some(bad) = cp.target_refs.iter().find(|r| r.len() > 256) {
        return Err(format!(
            "target_ref entry exceeds maximum of 256 bytes (got {})",
            bad.len()
        ));
    }
    if let Some(ref notes) = cp.notes {
        if notes.len() > 4096 {
            return Err(format!(
                "notes exceeds maximum of 4096 bytes (got {})",
                notes.len()
            ));
        }
    }
    if let Some(ref clip) = cp.clipboard_text {
        if clip.len() > 16_384 {
            return Err(format!(
                "clipboard_text exceeds maximum of 16384 bytes (got {})",
                clip.len()
            ));
        }
    }
    Ok(())
}

/// `[W25-03]` Local-only hub/spoke portable checkpoint import (`POST /ui/checkpoints/import`).
pub async fn post_checkpoints_import(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(mut cp): Json<crate::control::PortableCheckpoint>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    if let Err(e) = validate_checkpoint_import_bounds(&cp) {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": e}))).into_response();
    }
    let id = match crate::agent::sanitize_portable_cp_id(&cp.id) {
        Ok(id) => id,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": e}))).into_response();
        }
    };
    cp.id = id;
    let zr = crate::privacy::global().is_zero_retention();
    cp.ram_only = zr;
    cp.redact_ephemeral_fields();
    st.control.save_portable_checkpoint(cp.clone());
    if !zr {
        let _ = crate::agent::save_portable_checkpoint_disk(&st.cfg.dir, &cp);
    }
    Json(json!({
        "ok": true,
        "imported_on_computer": st.control.computer(),
        "imported_on_os": std::env::consts::OS,
        "zero_retention": zr,
        "checkpoint": cp,
    }))
    .into_response()
}

/// `[W19-03]` Companion HUD endpoint returning the bounded 32-entry 4-op `ActionJournal` history.
pub async fn get_journal(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let entries = crate::action_journal::global_journal().snapshot(32);
    Json(serde_json::json!({
        "ok": true,
        "count": entries.len(),
        "entries": entries,
        "mouse_speed_multiplier": st.control.mouse_speed_multiplier(),
        "app_mouse_speeds": st.control.app_mouse_speeds_snapshot(),
    }))
    .into_response()
}

/// `[W19-03]` Companion HUD endpoint executing a 1-click native `ActionJournal` rewind.
pub async fn post_journal_rewind(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let res = tokio::task::spawn_blocking(|| {
        crate::action_journal::global_journal().rewind_last_native()
    })
    .await
    .unwrap_or_else(|e| Err(format!("journal rewind join error: {e}")));
    let remaining = crate::action_journal::global_journal().len();
    match res {
        Ok(msg) => Json(serde_json::json!({
            "ok": true,
            "result": msg,
            "remaining": remaining,
        }))
        .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": err,
                "remaining": remaining,
            })),
        )
            .into_response(),
    }
}

pub async fn post_control(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ControlReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let mut action_result: Option<String> = None;
    if let Some(act) = req.action.as_deref() {
        match act {
            "pause" | "resume" | "run" | "running" | "stop" | "toggle_pause" => {
                if let Some(next) = apply_control_action(&st.control, crate::interrupt::global(), act) {
                    #[cfg(not(target_os = "macos"))]
                    let _ = next;
                    #[cfg(target_os = "macos")]
                    match next {
                        RunState::Paused => st.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Window,
                            "Paused".to_string(),
                            "Paused via /ui/control".to_string(),
                            "Paused".to_string(),
                        ),
                        RunState::Stopped => st.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Error,
                            "Stopped (User)".to_string(),
                            "Stopped via /ui/control".to_string(),
                            "Stopped (User)".to_string(),
                        ),
                        RunState::Running => st.overlay.notify_status_badge(
                            crate::overlay::ActionKind::Success,
                            "Resumed".to_string(),
                            "Automation resumed".to_string(),
                            "ACTIVE".to_string(),
                        ),
                    }
                }
            }
            "close_agent_tabs" => {
                let res = tokio::task::spawn_blocking(crate::browser::close_agent_tabs_blocking)
                    .await
                    .unwrap_or_else(|e| Err(format!("join error: {e}")));
                action_result = Some(match res { Ok(m) | Err(m) => m });
            }
            "undo_last" => {
                if crate::voice_intent::global_engine().undo_stack_len() > 0 {
                    let st_bg = st.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        crate::voice_intent::execute_undo_last(false, Some(&st_bg))
                    })
                    .await
                    .map(|r| r.detail)
                    .unwrap_or_else(|e| format!("undo join error: {e}"));
                    action_result = Some(res);
                } else {
                    let res = crate::undo::undo_last(1);
                    action_result = Some(match res { Ok(m) | Err(m) => m });
                }
            }
            "fleet_refresh" => {
                if let Some(h) = &st.hub {
                    h.check_all(Duration::from_secs(3)).await;
                    action_result = Some("Fleet status refreshed".into());
                } else {
                    action_result = Some("Single-node mode (no hub)".into());
                }
            }
            "privacy" => {
                let zr = if let Some(val) = req.zero_retention {
                    crate::privacy::global().set_zero_retention(val)
                } else {
                    crate::privacy::global().toggle_zero_retention()
                };
                if let Some(app) = req.add_sensitive_app.as_deref() {
                    crate::privacy::global().add_sensitive_app(app);
                }
                if let Some(app) = req.remove_sensitive_app.as_deref() {
                    crate::privacy::global().remove_sensitive_app(app);
                }
                if zr {
                    let _ = st.control.clear_session_stream();
                    let _ = st.control.clear_portable_checkpoints();
                    let _ = crate::agent::purge_portable_checkpoints_disk(&st.cfg.dir);
                    let _ = crate::pilot::prewarm_cache::wipe_all_cached();
                }
                action_result = Some(format!("Privacy zero_retention={zr}"));
            }
            "wipe_memory" => {
                let _ = crate::pilot::prewarm_cache::wipe_all_cached();
                let rep = crate::privacy::global().wipe_all_memory_in(&st.control, &st.cfg.dir);
                action_result = Some(format!(
                    "Wiped {} vision frame(s), {} steer(s), {} voice buffer(s), {} session entr(ies), {} checkpoint(s)",
                    rep.vision_frames_wiped,
                    rep.steer_entries_wiped,
                    rep.voice_buffers_wiped,
                    rep.session_entries_wiped,
                    rep.checkpoints_wiped
                ));
            }
            "speed_profile" => {
                let raw = req.speed_profile.as_deref().unwrap_or("balanced");
                let p = st.control.set_speed_profile(crate::control::SpeedProfile::parse(raw));
                let eff_ms = st.control.effective_velocity_ms(req.app.as_deref());
                action_result = Some(format!(
                    "Speed profile set to '{}' (effective_velocity_ms={eff_ms}ms)",
                    p.as_str()
                ));
            }
            "batch_narrate" => {
                let next = req.batch_narrate.unwrap_or_else(|| !st.control.batch_narrate());
                let en = st.control.set_batch_narrate(next);
                action_result = Some(format!("Live Step Narration {}", if en { "ON" } else { "OFF" }));
            }
            "promote_dvr_macro" => {
                let limit = req.limit.unwrap_or(16).clamp(1, crate::action_journal::MAX_JOURNAL_ENTRIES);
                let raw_name = req
                    .macro_name
                    .as_deref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("dvr_promoted_macro");
                let draft = crate::action_journal::global_journal().compile_macro_draft(limit);
                match crate::macro_runner::compile_macro(raw_name, &draft)
                    .and_then(|c| {
                        let n = c.steps.len();
                        let name = c.name.clone();
                        crate::macro_runner::save_macro_with_privacy(&st.cfg.dir, &c)
                            .map(|(storage, _)| (name, n, storage))
                    }) {
                    Ok((name, n, storage)) => {
                        action_result = Some(format!("Promoted DVR to macro '{name}' ({n} steps, {storage})"));
                    }
                    Err(e) => {
                        action_result = Some(format!("DVR promotion error: {e}"));
                    }
                }
            }
            "guardrail_set" => {
                if let Some(rv) = req.guardrail_rule.clone() {
                    match serde_json::from_value::<crate::safety_gate::GuardrailRule>(rv)
                        .map_err(|e| e.to_string())
                        .and_then(|r| crate::safety_gate::global_gate().set_guardrail_rule(r))
                    {
                        Ok(r) => {
                            let _ = crate::safety_gate::global_gate().save_guardrails_disk(&st.cfg.dir);
                            action_result = Some(format!("Saved guardrail '{}' (scope='{}')", r.id, r.scope));
                        }
                        Err(e) => action_result = Some(format!("Guardrail error: {e}")),
                    }
                }
            }
            "guardrail_delete" => {
                if let Some(id) = req.guardrail_id.as_deref() {
                    let removed = crate::safety_gate::global_gate().remove_guardrail_rule(id);
                    let _ = crate::safety_gate::global_gate().save_guardrails_disk(&st.cfg.dir);
                    action_result = Some(format!("Guardrail '{}' removed={removed}", id));
                }
            }
            "flight_plan_commit" => {
                if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                    action_result = Some(format!(
                        "Flight plan error: [PRIVACY REDACTED] blocked while sensitive app '{app}' is frontmost"
                    ));
                } else {
                    let req_pid = req.plan_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                    let active = st.control.active_pending_flight_plan_summary();
                    let active_pid = active
                        .as_ref()
                        .and_then(|v| v.get("plan_id").and_then(|x| x.as_str()).map(str::to_string));
                    let matched_pid = match &req_pid {
                        Some(rp) => st.control.peek_pending_flight_plan(Some(rp)).map(|p| p.plan_id),
                        None => active_pid.clone(),
                    };
                    if let Some(pid) = matched_pid {
                        let payload = json!({"action": "flight_plan_commit", "plan_id": pid});
                        let st_bg = st.clone();
                        let pid_bg = pid.clone();
                        tokio::spawn(async move {
                            let res = crate::agent::run_batch(&st_bg, &payload).await;
                            let msg = match res {
                                Ok(body) => {
                                    if body.contains(r#""drift_detected":true"#) {
                                        format!("[flight_plan] '{pid_bg}' aborted: target drift detected")
                                    } else {
                                        format!("[flight_plan] '{pid_bg}' completed")
                                    }
                                }
                                Err(e) => format!("[flight_plan] '{pid_bg}' error: {e}"),
                            };
                            let _ = st_bg.control.push_session_stream(
                                "flight_plan",
                                &msg,
                                Some("flight_plan_commit".into()),
                            );
                        });
                        action_result = Some(format!("Committed flight plan '{pid}' (running)"));
                    } else {
                        action_result = Some(match req_pid {
                            Some(rp) => format!("Flight plan error: plan_id '{rp}' not found or expired"),
                            None => "Flight plan error: no active pending flight plan".into(),
                        });
                    }
                }
            }
            "flight_plan_dismiss" => {
                let tags = st.control.clear_pending_flight_plans();
                crate::agent::clear_flight_plan_overlay_tags(&st, &tags);
                action_result = Some(format!("Dismissed pending flight plan ({} overlay tag(s) cleared)", tags.len()));
            }
            "move_pill" | "pill_position" => {
                let spec: crate::overlay::PillPositionSpec = req
                    .pill_position
                    .as_ref()
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                st.overlay.notify_move_pill(spec);
                action_result = Some("Moved floating pill".into());
            }
            "mic_toggle" | "mic_start" | "mic_stop" => {
                let active = match act {
                    "mic_start" => crate::voice::global_voice().set_mic_active(true),
                    "mic_stop" => crate::voice::global_voice().set_mic_active(false),
                    _ => crate::voice::global_voice().toggle_mic(),
                };
                #[cfg(target_os = "macos")]
                st.overlay.notify_mic(active);
                action_result = Some(format!(
                    "Voice Mic {} (on-device)",
                    if active { "ON" } else { "OFF" }
                ));
            }
            "voice_fast_action" => {
                let enabled = if let Some(val) = req.voice_fast_action {
                    crate::voice_intent::global_engine().set_enabled(val)
                } else {
                    crate::voice_intent::global_engine().toggle()
                };
                action_result = Some(format!(
                    "Voice Fast-Action {}",
                    if enabled { "ON" } else { "OFF" }
                ));
            }
            "voice_undo" => {
                let st_bg = st.clone();
                let res = tokio::task::spawn_blocking(move || {
                    crate::voice_intent::execute_undo_last(false, Some(&st_bg))
                })
                .await
                .unwrap_or_else(|e| crate::voice_intent::VoiceIntentResult {
                    intent: "undo last voice action".into(),
                    executed: false,
                    dry_run: false,
                    detail: format!("undo join error: {e}"),
                    latency_us: 0,
                });
                action_result = Some(res.detail);
            }
            "teach_toggle" | "teach_clear" => {
                let enabled = if act == "teach_clear" {
                    let _ = crate::overlay_draw::global_teach().clear();
                    false
                } else if let Some(val) = req.teach_mode {
                    crate::overlay_draw::global_teach().set_enabled(val)
                } else {
                    crate::overlay_draw::global_teach().toggle()
                };
                if !enabled {
                    st.overlay.notify_teach(None);
                }
                action_result = Some(format!(
                    "Teach Mode {}",
                    if enabled { "ON" } else { "OFF" }
                ));
            }
            "safety_gate_toggle" => {
                if let Some(ms) = req.safety_gate_countdown_ms {
                    crate::safety_gate::global_gate().set_countdown_ms(ms);
                }
                if let Some(ref mode) = req.safety_gate_mode {
                    let applied = crate::safety_gate::global_gate().set_mode(mode);
                    action_result = Some(format!(
                        "SafetyGate mode: {applied} ({}ms)",
                        crate::safety_gate::global_gate().countdown_ms()
                    ));
                } else {
                    let enabled = if let Some(val) = req.confirm_destructive {
                        crate::safety_gate::global_gate().set_enabled(val)
                    } else {
                        crate::safety_gate::global_gate().toggle()
                    };
                    action_result = Some(format!(
                        "SafetyGate {}",
                        if enabled { "ON" } else { "OFF" }
                    ));
                }
            }
            "safety_approve" => {
                let ok = crate::safety_gate::global_gate().approve(req.safety_gate_id);
                action_result = Some(if ok {
                    "SafetyGate approved".into()
                } else {
                    "No pending SafetyGate".into()
                });
            }
            "safety_cancel" => {
                let ok = crate::safety_gate::global_gate().cancel(req.safety_gate_id);
                action_result = Some(if ok {
                    "SafetyGate cancelled".into()
                } else {
                    "No pending SafetyGate".into()
                });
            }
            "set_mouse_speed" => {
                if let Some(m) = req.multiplier {
                    if let Some(app_name) = req.app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let applied = st.control.set_app_mouse_speed(app_name, m);
                        action_result = Some(format!("Mouse speed for '{app_name}' set to {applied:.2}x"));
                    } else {
                        let applied = st.control.set_mouse_speed_multiplier(m);
                        let pill = crate::control::speed_pill_label_for_multiplier(applied);
                        st.overlay.notify_speed_sync(pill);
                        action_result = Some(format!("Global mouse speed set to {applied:.2}x ({pill})"));
                    }
                } else {
                    let cur = st.control.mouse_speed_for_app(req.app.as_deref());
                    action_result = Some(format!("Mouse speed: {cur:.2}x"));
                }
            }
            _ => {}
        }
    }
    if let Some(qm) = req.quiet_mode {
        crate::presence::set_quiet_mode(qm);
    }
    if req.action.as_deref() != Some("voice_fast_action") {
        if let Some(vfa) = req.voice_fast_action {
            let enabled = crate::voice_intent::global_engine().set_enabled(vfa);
            if action_result.is_none() {
                action_result = Some(format!("Voice Fast-Action {}", if enabled { "ON" } else { "OFF" }));
            }
        }
    }
    if !matches!(req.action.as_deref(), Some("teach_toggle" | "teach_clear")) {
        if let Some(tm) = req.teach_mode {
            let enabled = crate::overlay_draw::global_teach().set_enabled(tm);
            if !enabled {
                st.overlay.notify_teach(None);
            }
            if action_result.is_none() {
                action_result = Some(format!("Teach Mode {}", if enabled { "ON" } else { "OFF" }));
            }
        }
    }
    if req.action.as_deref() != Some("safety_gate_toggle") {
        if let Some(ms) = req.safety_gate_countdown_ms {
            crate::safety_gate::global_gate().set_countdown_ms(ms);
        }
        if let Some(ref mode) = req.safety_gate_mode {
            let applied = crate::safety_gate::global_gate().set_mode(mode);
            if action_result.is_none() {
                action_result = Some(format!("SafetyGate mode: {applied}"));
            }
        } else if let Some(cd) = req.confirm_destructive {
            let enabled = crate::safety_gate::global_gate().set_enabled(cd);
            if action_result.is_none() {
                action_result = Some(format!("SafetyGate {}", if enabled { "ON" } else { "OFF" }));
            }
        }
    }
    if let Some(th) = req.theme.as_deref() {
        let clean = crate::overlay_draw::Theme::parse(th).name();
        st.control.set_theme(clean);
    }
    let mut steer_queued: Option<crate::control::SteerDirective> = None;
    if let Some(steer_text) = req.steer.as_deref() {
        steer_queued = st.control.push_steer(steer_text, "ui", None);
        if steer_queued.is_some() && action_result.is_none() {
            action_result = Some("Steer directive queued".into());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut cursor_changed = false;
        if let Some(mode) = req.cursor_mode.as_deref() {
            let parsed = crate::mac::input::set_cursor_mode(mode);
            cursor_changed = true;
            if action_result.is_none() {
                action_result = Some(format!("Cursor mode set to {}", parsed.as_str()));
            }
        }
        if let Some(ms) = req.cursor_glide_ms {
            let clamped = crate::mac::input::set_cursor_glide_ms(ms);
            cursor_changed = true;
            if action_result.is_none() {
                action_result = Some(format!("Cursor glide base set to {clamped}ms"));
            }
        }
        if cursor_changed {
            st.overlay.notify_status_badge(
                crate::overlay::ActionKind::Window,
                format!("Cursor: {}", current_cursor_mode_str().to_uppercase()),
                format!("Glide base {}ms", current_cursor_glide_ms()),
                "ACTIVE".to_string(),
            );
        }
        if let Some(ann_val) = req.annotate {
            if let Ok(ann) = serde_json::from_value::<crate::mac::overlay::AnnotationSpec>(ann_val) {
                let shape = ann.shape.clone();
                st.overlay.notify_annotation(ann);
                if action_result.is_none() {
                    action_result = Some(format!("Annotation '{shape}' dispatched"));
                }
            }
        }
    }
    let mut voice_cfg_changed = false;
    if let Some(ref vm) = req.voice_mode {
        let m = crate::voice::global_voice().set_mode(crate::voice::VoiceMode::parse(vm));
        voice_cfg_changed = true;
        if action_result.is_none() {
            action_result = Some(format!("Voice mode set to {}", m.as_str()));
        }
    }
    if let Some(held) = req.voice_ptt_held {
        crate::voice::global_voice().set_ptt_held(held);
        voice_cfg_changed = true;
    }
    if req.voice_vad_rms_threshold.is_some() || req.voice_silence_hangover_ms.is_some() {
        crate::voice::global_voice()
            .set_vad_params(req.voice_vad_rms_threshold, req.voice_silence_hangover_ms);
        voice_cfg_changed = true;
    }
    #[cfg(target_os = "macos")]
    if voice_cfg_changed {
        st.overlay.notify_voice_config(crate::voice::global_voice().gate_config());
    }
    #[cfg(not(target_os = "macos"))]
    let _ = voice_cfg_changed;
    // `[W21-03]` Two-way interactive steering region (`steer_region` + tagged `"human_focus"` annotation)
    if let Some([rx, ry, rw, rh]) = req.steer_region {
        let ttl = req.steer_region_ttl_ms.unwrap_or(60_000);
        let region = st.control.set_steer_region([rx, ry, rw, rh], req.steer_region_note.clone(), ttl);
        if req.pin_only != Some(true) {
            let note_clean = region.note.as_deref().unwrap_or("").replace('"', "'");
            let pointer_msg = format!("[USER POINTER: rect=[{rx},{ry},{rw},{rh}] note=\"{note_clean}\"]");
            let _ = st.control.push_steer(pointer_msg, "ui_pin_target", Some([rx, ry, rw, rh]));
        }
        let label = region
            .note
            .clone()
            .unwrap_or_else(|| format!("FOCUS ({rx},{ry} {rw}x{rh})"));
        #[cfg(target_os = "macos")]
        st.overlay.notify_annotation(crate::overlay::AnnotationSpec {
            shape: "rect".into(),
            x: rx as f64,
            y: ry as f64,
            w: rw.max(12) as f64,
            h: rh.max(12) as f64,
            x2: 0.0,
            y2: 0.0,
            radius: 0.0,
            text: Some(label),
            color: Some("#36D399".into()),
            ttl_ms: Some(ttl.clamp(1_000, 600_000)),
            tag: Some("human_focus".into()),
            clear_tag: None,
            replace_tag: true,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        });
        #[cfg(target_os = "windows")]
        st.overlay.add_tagged_annotation_ttl(
            "human_focus",
            crate::overlay_draw::OverlayAnnotation::Rect {
                x: rx,
                y: ry,
                w: rw.max(12),
                h: rh.max(12),
                color: (54, 211, 153),
                label,
            },
            ttl.clamp(1_000, 600_000),
        );
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = label;
        if action_result.is_none() {
            action_result = Some(format!("Focus region pinned: [{rx},{ry},{rw},{rh}]"));
        }
    } else if req.action.as_deref() == Some("clear_steer_region") {
        st.control.clear_steer_region();
        #[cfg(target_os = "macos")]
        st.overlay.notify_annotation(crate::overlay::AnnotationSpec {
            shape: "clear".into(),
            x: 0.0, y: 0.0, w: 0.0, h: 0.0, x2: 0.0, y2: 0.0, radius: 0.0,
            text: None, color: None, ttl_ms: None,
            tag: None, clear_tag: Some("human_focus".into()),
            replace_tag: true,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        });
        #[cfg(target_os = "windows")]
        st.overlay.clear_annotations_by_tag("human_focus");
        action_result = Some("Focus region cleared".into());
    }
    // `[W21-03]` Opt-in zero-click human takeover quiescence auto-resume mode
    if req.action.as_deref() == Some("set_takeover_mode") || req.takeover_auto_resume_ms.is_some() {
        let target_ms = req.takeover_auto_resume_ms.unwrap_or_else(|| {
            if st.control.takeover_auto_resume_ms() > 0 { 0 } else { 2500 }
        });
        let applied = st.control.set_takeover_auto_resume_ms(target_ms);
        crate::interrupt::global().set_takeover_idle_resume_ms(applied);
        action_result = Some(if applied > 0 {
            format!("Takeover auto-resume ON ({applied}ms)")
        } else {
            "Takeover auto-resume OFF".into()
        });
    }
    // `[W32-03]` / `[W34-01]` / `[W34-03]` Atomic multi-step or batch-scoped rollback from Companion HUD ("Undo Batch")
    if req.action.as_deref() == Some("rollback_last") {
        let n = req.steps.unwrap_or(3).clamp(1, 20);
        let req_batch_id = req.batch_id;
        let req_scope = req.scope.clone();
        let rb_res = tokio::task::spawn_blocking(move || {
            let j = crate::action_journal::global_journal();
            let bid = req_batch_id.or_else(|| {
                if req_scope.as_deref().map(|s| s.eq_ignore_ascii_case("last_batch")).unwrap_or(false) {
                    j.latest_undoable_batch_id()
                } else {
                    None
                }
            });
            if let Some(b) = bid {
                j.rewind_batch_native(b)
            } else if req_scope.as_deref().map(|s| s.eq_ignore_ascii_case("last_batch")).unwrap_or(false) {
                crate::action_journal::RollbackReport {
                    requested_steps: 0,
                    rewound_steps: 0,
                    skipped_irreversible: 0,
                    batch_id: None,
                    details: vec!["No active batch to undo".into()],
                    errors: Vec::new(),
                }
            } else {
                j.rewind_n_native(n)
            }
        })
        .await;
        action_result = Some(match rb_res {
            Ok(rb) => {
                if rb.errors.is_empty() {
                    format!(
                        "Rollback: rewound {} step(s), skipped {} irreversible",
                        rb.rewound_steps, rb.skipped_irreversible
                    )
                } else {
                    format!(
                        "Rollback: rewound {} step(s), skipped {} irreversible; errors: {}",
                        rb.rewound_steps,
                        rb.skipped_irreversible,
                        rb.errors.join("; ")
                    )
                }
            }
            Err(e) => format!("Rollback failed: {e}"),
        });
    }
    // `[W22-03]` Customizable native on-screen caption pill style
    if req.action.as_deref() == Some("set_caption_style")
        || req.caption_preset.is_some()
        || req.bg_hex.is_some()
        || req.fg_hex.is_some()
    {
        let style = st.control.set_caption_style(
            req.caption_preset.as_deref(),
            req.bg_hex.as_deref(),
            req.fg_hex.as_deref(),
        );
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        st.overlay.notify_caption_style(&style);
        action_result = Some(format!(
            "Caption style: {} (bg={}, fg={})",
            style.preset, style.bg_hex, style.fg_hex
        ));
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "state": st.control.state().as_str(),
            "ttl_remaining_secs": st.control.remaining_ttl_secs(),
            "theme": st.control.theme(),
            "quiet_mode": crate::presence::is_quiet_mode(),
            "cursor_mode": current_cursor_mode_str(),
            "cursor_glide_ms": current_cursor_glide_ms(),
            "event_tap_active": crate::interrupt::global().is_event_tap_active(),
            "takeover_state": crate::interrupt::global().takeover_state().as_str(),
            "takeover_auto_resume_ms": st.control.takeover_auto_resume_ms(),
            "steer_region": st.control.active_steer_region(),
            "steer_queued": steer_queued,
            "pending_steer_count": st.control.pending_steer_count(),
            "zero_retention": crate::privacy::global().is_zero_retention(),
            "privacy_shield": crate::privacy::global().privacy_shield_ledger_json(),
            "mic_active": crate::voice::global_voice().is_mic_active(),
            "mic_status": crate::voice::global_voice().mic_status(),
            "voice_fast_action_enabled": crate::voice_intent::global_engine().is_enabled(),
            "voice_intents_executed": crate::voice_intent::global_engine().executed_count(),
            "last_voice_intent": crate::voice_intent::global_engine().last_intent(),
            "voice_barge_in_brakes": crate::voice::global_voice().barge_in_stats().0,
            "voice_barge_in_steers": crate::voice::global_voice().barge_in_stats().1,
            "speed_profile": st.control.speed_profile().as_str(),
            "effective_velocity_ms": st.control.effective_velocity_ms(None),
            "batch_narrate": st.control.batch_narrate(),
            "guardrail_rules": crate::safety_gate::global_gate().guardrail_rules(),
            "pending_flight_plan": st.control.active_pending_flight_plan_summary(),
            "voice_mode": crate::voice::global_voice().gate_config().mode.as_str(),
            "voice_config": crate::voice::global_voice().gate_config(),
            "caption_style": st.control.caption_style(),
            "voice_undo_stack_len": crate::voice_intent::global_engine().undo_stack_len(),
            "teach_mode": crate::overlay_draw::global_teach().is_enabled(),
            "coach_auto_advance": crate::overlay_draw::global_teach().status().coach_auto_advance,
            "teach_status": crate::overlay_draw::global_teach().status(),
            "safety_gate": crate::safety_gate::global_gate().status_json(),
            "action_result": action_result,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct VoiceReq {
    pub kind: Option<String>,
    pub text: String,
    #[serde(default)]
    pub dry_run: bool,
    pub confidence: Option<f32>,
    pub snr: Option<f32>,
}

/// `[W30-03]` Returns a secret-scrubbed local Privacy & Safety Audit Receipt JSON
/// (supporting `?download=1` for one-click HUD export).
pub async fn get_privacy_audit(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let receipt = crate::privacy::global().build_privacy_audit_receipt();
    let body = serde_json::to_string_pretty(&receipt).unwrap_or_else(|_| receipt.to_string());
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, axum::http::HeaderValue::from_static("application/json; charset=utf-8"));
    resp_headers.insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    if q.get("download").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false) {
        resp_headers.insert(
            header::CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_static("attachment; filename=\"privacy-audit-receipt.json\""),
        );
    }
    (StatusCode::OK, resp_headers, body).into_response()
}

pub async fn post_voice(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<VoiceReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let raw_kind = req.kind.as_deref().unwrap_or("final");
    // Direct acoustic/VAD barge-in onset fast path: trips PreconditionFence atomically (< 100 ns)
    // so active Batch(chunk_act=true) halts locally in < 10 ms before any cloud round trip.
    if !req.dry_run && raw_kind.eq_ignore_ascii_case("vad_onset") {
        let ep = crate::pilot::zero_gap::trip_voice_barge_in_fence("ui_voice_vad_onset");
        crate::interrupt::global().trigger_abort(crate::interrupt::AbortReason::Manual);
        return (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "action": "voice_barge_in_fence",
                "voice_barge_in_epoch": ep,
            })),
        )
            .into_response();
    }
    let kind = crate::voice::VoiceEventKind::parse(raw_kind);
    let text = req.text;
    let dry_run = req.dry_run;
    let conf = req.confidence;
    let snr = req.snr;

    // `[W28-01]` Inline <1ms Tier-0 fast path: execute pure-atomic abort/pause/resume directly
    // without spawn_blocking or synchronous check_frontmost_sensitive() AX/CG/xdotool IPC.
    if !dry_run {
        if let Some(outcome) = crate::voice::global_voice().try_handle_tier0_fast_with_metrics(
            kind,
            &text,
            &st.control,
            crate::interrupt::global(),
            false,
            conf,
            snr,
        ) {
            match outcome.action {
                "abort" | "pause" => {
                    let _ = crate::pilot::zero_gap::trip_voice_barge_in_fence(outcome.action);
                }
                "resume" => {
                    crate::pilot::zero_gap::clear_voice_barge_in_fence();
                }
                _ => {}
            }
            #[cfg(target_os = "macos")]
            match outcome.action {
                "abort" => st.overlay.notify_status_badge(
                    crate::overlay::ActionKind::Error,
                    "Voice Abort".to_string(),
                    format!("Tier-0 verbal kill ({}us)", outcome.latency_us),
                    "Stopped (Voice)".to_string(),
                ),
                "pause" => st.overlay.notify_status_badge(
                    crate::overlay::ActionKind::Window,
                    "Voice Pause".to_string(),
                    "Paused by voice command".to_string(),
                    "Paused".to_string(),
                ),
                "resume" => st.overlay.notify_status_badge(
                    crate::overlay::ActionKind::Success,
                    "Voice Resume".to_string(),
                    "Resumed by voice command".to_string(),
                    "ACTIVE".to_string(),
                ),
                _ => {}
            }
            if !text.trim().is_empty() && !crate::privacy::global().is_zero_retention() {
                let st_log = st.clone();
                let text_log = text;
                let mod_name = if kind == crate::voice::VoiceEventKind::Partial {
                    "voice_partial"
                } else {
                    "voice_final"
                };
                tokio::task::spawn_blocking(move || {
                    if crate::privacy::global().check_frontmost_sensitive().is_none() {
                        let _ = st_log.control.push_session_stream(
                            mod_name,
                            &text_log,
                            Some("ui_voice".into()),
                        );
                    }
                });
            }
            return (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(outcome),
            )
                .into_response();
        }
    }

    let text_for_stream = text.clone();
    let st_bg = st.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let out = if dry_run {
            let dry_ctrl = crate::control::AgentControl::new("halftone");
            let dry_flag = crate::interrupt::AbortFlag::new();
            let dry_bridge = crate::voice::VoiceBridge::new();
            dry_bridge.set_gate_config(crate::voice::global_voice().gate_config());
            dry_bridge.process_utterance_with_metrics(
                kind,
                &text,
                &dry_ctrl,
                &dry_flag,
                true,
                None,
                conf,
                snr,
                None,
            )
        } else {
            crate::voice::global_voice().process_utterance_with_metrics(
                kind,
                &text,
                &st_bg.control,
                crate::interrupt::global(),
                false,
                Some(&st_bg),
                conf,
                snr,
                None,
            )
        };
        // `[W28-01]` Never run synchronous check_frontmost_sensitive() on the Tokio async worker.
        if !dry_run
            && !text_for_stream.trim().is_empty()
            && out.action != "ambient_chatter_gated"
            && out.action != "ignored"
            && crate::privacy::global().check_frontmost_sensitive().is_none()
        {
            let mod_name = if kind == crate::voice::VoiceEventKind::Partial {
                "voice_partial"
            } else {
                "voice_final"
            };
            let _ = st_bg
                .control
                .push_session_stream(mod_name, &text_for_stream, Some("ui_voice".into()));
        }
        out
    })
    .await
    .unwrap_or_else(|_| crate::voice::VoiceOutcome {
        action: "error",
        kind,
        matched_keyword: None,
        latency_us: 0,
        state: st.control.state().as_str(),
        takeover_state: crate::interrupt::global().takeover_state().as_str(),
        steer_queued: None,
        fast_action: None,
        fast_actions: Vec::new(),
        zero_retention: crate::privacy::global().is_zero_retention(),
    });
    #[cfg(target_os = "macos")]
    if !dry_run {
    match outcome.action {
        "abort" => st.overlay.notify_status_badge(
            crate::overlay::ActionKind::Error,
            "Voice Abort".to_string(),
            format!("Tier-0 verbal kill ({}us)", outcome.latency_us),
            "Stopped (Voice)".to_string(),
        ),
        "pause" => st.overlay.notify_status_badge(
            crate::overlay::ActionKind::Window,
            "Voice Pause".to_string(),
            "Paused by voice command".to_string(),
            "Paused".to_string(),
        ),
        "resume" => st.overlay.notify_status_badge(
            crate::overlay::ActionKind::Success,
            "Voice Resume".to_string(),
            "Resumed by voice command".to_string(),
            "ACTIVE".to_string(),
        ),
        "voice_barge_in_brake" => st.overlay.notify_status_badge(
            crate::overlay::ActionKind::Error,
            "Voice Brake".to_string(),
            format!(
                "Mid-flight voice brake ({})",
                outcome.matched_keyword.unwrap_or("brake")
            ),
            if outcome.state == "stopped" {
                "Stopped (Voice)".to_string()
            } else {
                "Paused (Takeover)".to_string()
            },
        ),
        "voice_barge_in_steer" => st.overlay.notify_status_badge(
            crate::overlay::ActionKind::Window,
            "Voice Steer".to_string(),
            "Queued mid-flight voice redirect".to_string(),
            "STEER QUEUED".to_string(),
        ),
        _ => {}
    }
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(outcome),
    )
        .into_response()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum TeachStepInput {
    Ref(String),
    Spec {
        target: Option<String>,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<i32>,
        h: Option<i32>,
        label: Option<String>,
        step_num: Option<usize>,
        #[serde(default)]
        expected_app: Option<String>,
        #[serde(default)]
        coach_hint: Option<String>,
    },
}

#[derive(Deserialize)]
pub struct TeachReq {
    pub action: Option<String>,
    pub target: Option<TeachStepInput>,
    pub steps: Option<Vec<TeachStepInput>>,
    pub label: Option<String>,
    pub name: Option<String>,
    pub coach_auto_advance: Option<bool>,
}

/// Resolves a string target (`#id`, `#vN`, `ocr:<query>`, or cached AX element name) into a `TeachStep`.
pub fn resolve_single_teach_target(
    st: &AppState,
    target: &str,
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] step_num: usize,
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] total_steps: usize,
) -> Result<crate::overlay_draw::TeachStep, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("empty teach target".into());
    }

    #[cfg(target_os = "macos")]
    {
        let anchor_for_pt = |px: i32, py: i32| -> (Option<i32>, Option<u32>, Option<(i32, i32)>, Option<String>) {
            let wins = crate::mac::sys::windows_cg_only();
            let chosen = wins
                .iter()
                .find(|w| {
                    w.status != "Minimized"
                        && px >= w.rect.left
                        && px <= w.rect.right
                        && py >= w.rect.top
                        && py <= w.rect.bottom
                })
                .cloned()
                .or_else(crate::mac::sys::focused_window_light);
            match chosen {
                Some(w) => {
                    let app = (!w.app.trim().is_empty()).then(|| w.app.clone());
                    (Some(w.pid), Some(w.id), Some((w.rect.left, w.rect.top)), app)
                }
                None => (None, None, None, None),
            }
        };

        let snap_gen = crate::mac::ax::snapshot_cache_gen();

        // 1. Visual OCR synthetic label `#vN`
        if let Some(((cx, cy), text)) = crate::mac::look::resolve_visual_label(trimmed) {
            let (anchor_pid, anchor_window_id, anchor_win_origin, expected_app) = anchor_for_pt(cx, cy);
            return Ok(crate::overlay_draw::TeachStep {
                x: cx - 48,
                y: cy - 18,
                w: 96,
                h: 36,
                label: text.clone(),
                step_num,
                total_steps,
                target_ref: Some(trimmed.to_string()),
                anchor_pid,
                anchor_window_id,
                anchor_win_origin,
                anchor_snapshot_gen: Some(snap_gen),
                anchor_ax_name: Some(text),
                anchor_state: "tracked".into(),
                expected_app,
                coach_hint: None,
            });
        }

        // 2. Explicit `ocr:<query>` against cached Vision OCR boxes (logical screen points)
        if let Some(q) = trimmed.strip_prefix("ocr:").or_else(|| trimmed.strip_prefix("OCR:")) {
            if let Some(([x, y, w, h], matched)) = crate::mac::look::find_cached_ocr_box(q) {
                let (anchor_pid, anchor_window_id, anchor_win_origin, expected_app) = anchor_for_pt(x + w / 2, y + h / 2);
                return Ok(crate::overlay_draw::TeachStep {
                    x,
                    y,
                    w,
                    h,
                    label: matched.clone(),
                    step_num,
                    total_steps,
                    target_ref: Some(trimmed.to_string()),
                    anchor_pid,
                    anchor_window_id,
                    anchor_win_origin,
                    anchor_snapshot_gen: Some(snap_gen),
                    anchor_ax_name: Some(matched),
                    anchor_state: "tracked".into(),
                    expected_app,
                    coach_hint: None,
                });
            }
            return Err(format!("cached Vision OCR target '{q}' not found"));
        }

        // 3. `#id` or case-insensitive label match from live AX cache (uses real AXFrame rect)
        let labels = st.worker.labels_snapshot();
        if let Some(num_str) = trimmed.strip_prefix('#') {
            if let Ok(id) = num_str.parse::<usize>() {
                if let Some(lbl) = labels.get(id) {
                    let [rx, ry, rw, rh] = lbl.rect.unwrap_or([lbl.pt.0 - 44, lbl.pt.1 - 18, 88, 36]);
                    let (anchor_pid, anchor_window_id, anchor_win_origin, expected_app) = anchor_for_pt(lbl.pt.0, lbl.pt.1);
                    let ax_nm = if lbl.name.is_empty() { None } else { Some(lbl.name.clone()) };
                    return Ok(crate::overlay_draw::TeachStep {
                        x: rx,
                        y: ry,
                        w: rw.max(16),
                        h: rh.max(16),
                        label: if lbl.name.is_empty() { format!("Element #{id}") } else { lbl.name.clone() },
                        step_num,
                        total_steps,
                        target_ref: Some(trimmed.to_string()),
                        anchor_pid,
                        anchor_window_id,
                        anchor_win_origin,
                        anchor_snapshot_gen: Some(snap_gen),
                        anchor_ax_name: ax_nm,
                        anchor_state: "tracked".into(),
                        expected_app,
                        coach_hint: None,
                    });
                }
                return Err(format!("AX element #{id} not found in cache"));
            }
        }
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
            let [rx, ry, rw, rh] = lbl.rect.unwrap_or([lbl.pt.0 - 44, lbl.pt.1 - 18, 88, 36]);
            let (anchor_pid, anchor_window_id, anchor_win_origin, expected_app) = anchor_for_pt(lbl.pt.0, lbl.pt.1);
            return Ok(crate::overlay_draw::TeachStep {
                x: rx,
                y: ry,
                w: rw.max(16),
                h: rh.max(16),
                label: lbl.name.clone(),
                step_num,
                total_steps,
                target_ref: Some(format!("#{idx}")),
                anchor_pid,
                anchor_window_id,
                anchor_win_origin,
                anchor_snapshot_gen: Some(snap_gen),
                anchor_ax_name: Some(lbl.name.clone()),
                anchor_state: "tracked".into(),
                expected_app,
                coach_hint: None,
            });
        }
        // Fallback: try cached Vision OCR without prefix
        if let Some(([x, y, w, h], matched)) = crate::mac::look::find_cached_ocr_box(trimmed) {
            let (anchor_pid, anchor_window_id, anchor_win_origin, expected_app) = anchor_for_pt(x + w / 2, y + h / 2);
            return Ok(crate::overlay_draw::TeachStep {
                x,
                y,
                w,
                h,
                label: matched.clone(),
                step_num,
                total_steps,
                target_ref: Some(format!("ocr:{trimmed}")),
                anchor_pid,
                anchor_window_id,
                anchor_win_origin,
                anchor_snapshot_gen: Some(snap_gen),
                anchor_ax_name: Some(matched),
                anchor_state: "tracked".into(),
                expected_app,
                coach_hint: None,
            });
        }
    }

    #[cfg(not(target_os = "macos"))]
    let _ = st;

    Err(format!("teach target '{trimmed}' not found in live AX or OCR cache"))
}

pub(crate) fn resolve_teach_step_input(
    st: Option<&AppState>,
    input: &TeachStepInput,
    default_step_num: usize,
    total_steps: usize,
    label_override: Option<&str>,
) -> Result<crate::overlay_draw::TeachStep, String> {
    match input {
        TeachStepInput::Ref(r) => {
            let app_st = st.ok_or_else(|| "AppState required to resolve target ref".to_string())?;
            let mut step = resolve_single_teach_target(app_st, r, default_step_num, total_steps)?;
            if let Some(ov) = label_override.filter(|s| !s.trim().is_empty()) {
                step.label = ov.trim().to_string();
            }
            Ok(step)
        }
        TeachStepInput::Spec { target, x, y, w, h, label, step_num, expected_app, coach_hint } => {
            let snum = step_num.unwrap_or(default_step_num).max(1);
            let exp_app_clean = expected_app
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let hint_clean = coach_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let (Some(xv), Some(yv)) = (x, y) {
                return Ok(crate::overlay_draw::TeachStep {
                    x: *xv,
                    y: *yv,
                    w: w.unwrap_or(96).max(16),
                    h: h.unwrap_or(36).max(16),
                    label: label
                        .as_deref()
                        .or(label_override)
                        .unwrap_or("Click here")
                        .trim()
                        .to_string(),
                    step_num: snum,
                    total_steps,
                    target_ref: target.clone().or_else(|| Some("explicit".into())),
                    anchor_pid: None,
                    anchor_window_id: None,
                    anchor_win_origin: None,
                    anchor_snapshot_gen: None,
                    anchor_ax_name: None,
                    anchor_state: "tracked".into(),
                    expected_app: exp_app_clean,
                    coach_hint: hint_clean,
                });
            }
            if let Some(tref) = target.as_deref() {
                let app_st = st.ok_or_else(|| "AppState required to resolve target ref".to_string())?;
                let mut step = resolve_single_teach_target(app_st, tref, snum, total_steps)?;
                if let Some(ov) = label.as_deref().or(label_override).filter(|s| !s.trim().is_empty()) {
                    step.label = ov.trim().to_string();
                }
                if exp_app_clean.is_some() {
                    step.expected_app = exp_app_clean;
                }
                if hint_clean.is_some() {
                    step.coach_hint = hint_clean;
                }
                return Ok(step);
            }
            Err("teach step requires either {x, y} coordinates or a target ref (#id / ocr:<query>)".into())
        }
    }
}

pub async fn get_teach(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(crate::overlay_draw::global_teach().status()),
    )
        .into_response()
}

/// Interactive Non-Clicking Visual Teaching Mode endpoint (`POST /ui/teach`).
/// Highlights targets via `overlay.sock` (macOS) / layered Direct2D (Windows) WITHOUT clicking or stealing focus.
pub async fn post_teach(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<TeachReq>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, true) {
        return resp;
    }
    let act = req
        .action
        .as_deref()
        .unwrap_or(if req.steps.is_some() || req.target.is_some() { "start" } else { "status" })
        .trim()
        .to_ascii_lowercase();

    if let Some(ca) = req.coach_auto_advance {
        crate::overlay_draw::global_teach().set_coach_auto_advance(ca);
    }
    let status = match act.as_str() {
        "coach_check" => {
            let had_demand = crate::vision_ring::global_ring().active_demand_count() > 0;
            let _demand_guard = if crate::overlay_draw::global_teach().is_enabled() {
                Some(crate::vision_ring::global_ring().acquire_demand())
            } else {
                None
            };
            if !had_demand && _demand_guard.is_some() {
                let prev_seq = crate::vision_ring::global_ring()
                    .latest_meta()
                    .map(|m| m.seq)
                    .unwrap_or(0);
                let _ = crate::vision_ring::global_ring()
                    .wait_for_next_delta(prev_seq, 250)
                    .await;
            }
            let (frame_seq, dirty) = crate::vision_ring::global_ring()
                .latest_meta()
                .map(|m| (m.seq, m.diff_from_prev.map(|d| d.dirty_tiles).unwrap_or(0)))
                .unwrap_or((0, 0));
            let app = crate::voice_intent::current_front_app_name();
            if let Some(outcome) = crate::overlay_draw::global_teach()
                .verify_and_auto_advance_on_vision_delta(frame_seq, dirty, app.as_deref())
            {
                match outcome {
                    crate::overlay_draw::TeachClickOutcome::Advanced(next) => {
                        let _ = st.control.push_session_stream(
                            "coach",
                            &format!("Step {}/{}: {}", next.step_num, next.total_steps, next.label),
                            Some("auto_advanced".into()),
                        );
                        st.overlay.notify_teach(Some(next));
                    }
                    crate::overlay_draw::TeachClickOutcome::Completed => {
                        let _ = st.control.push_session_stream(
                            "coach",
                            "Coach session completed",
                            Some("completed".into()),
                        );
                        st.overlay.notify_teach(None);
                    }
                }
            }
            crate::overlay_draw::global_teach().status()
        }
        "clear" | "stop" | "off" => {
            let s = crate::overlay_draw::global_teach().clear();
            st.overlay.notify_teach(None);
            s
        }
        "next" => {
            let s = crate::overlay_draw::global_teach().next_step();
            st.overlay.notify_teach(s.current_step.clone());
            s
        }
        "prev" | "previous" => {
            let s = crate::overlay_draw::global_teach().prev_step();
            st.overlay.notify_teach(s.current_step.clone());
            s
        }
        "toggle" => {
            let enabled = crate::overlay_draw::global_teach().toggle();
            let s = crate::overlay_draw::global_teach().status();
            if !enabled {
                st.overlay.notify_teach(None);
            } else if let Some(ref cur) = s.current_step {
                st.overlay.notify_teach(Some(cur.clone()));
            }
            s
        }
        "execute_step" | "do_step" => {
            let st_bg = st.clone();
            let exec_res = tokio::task::spawn_blocking(move || {
                crate::voice_intent::execute_teach_step_now(false, Some(&st_bg))
            })
            .await
            .map_err(|e| format!("execute_step join error: {e}"))
            .and_then(|r| r);
            match exec_res {
                Ok((detail, next_status)) => {
                    return (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({
                            "executed": true,
                            "detail": detail,
                            "teach_status": next_status,
                        })),
                    )
                        .into_response();
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({
                            "executed": false,
                            "error": e,
                            "teach_status": crate::overlay_draw::global_teach().status(),
                        })),
                    )
                        .into_response();
                }
            }
        }
        "save_playbook" => {
            let pb_name = req.name.as_deref().unwrap_or("").trim();
            let steps_to_save = if let Some(list) = req.steps {
                let total = list.len();
                let mut resolved = Vec::with_capacity(total);
                for (idx, inp) in list.iter().enumerate() {
                    match resolve_teach_step_input(Some(&st), inp, idx + 1, total, req.label.as_deref()) {
                        Ok(step) => resolved.push(step),
                        Err(e) => {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"error": e, "step_index": idx})),
                            )
                                .into_response();
                        }
                    }
                }
                resolved
            } else {
                crate::overlay_draw::global_teach().steps_snapshot()
            };
            match crate::agent::save_teach_playbook(&st.cfg.dir, pb_name, &steps_to_save) {
                Ok(count) => {
                    return (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({
                            "saved": true,
                            "name": pb_name,
                            "steps": count,
                            "zero_retention": crate::privacy::global().is_zero_retention(),
                        })),
                    )
                        .into_response();
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({"saved": false, "error": e})),
                    )
                        .into_response();
                }
            }
        }
        "load_playbook" => {
            let pb_name = req.name.as_deref().unwrap_or("").trim();
            match crate::agent::load_teach_playbook(&st.cfg.dir, pb_name) {
                Ok(saved_steps) => {
                    let total = saved_steps.len();
                    let mut hydrated = Vec::with_capacity(total);
                    for (idx, step) in saved_steps.into_iter().enumerate() {
                        // Re-anchor dynamically via anchor_ax_name or target_ref when available
                        let re_resolved = step
                            .anchor_ax_name
                            .as_deref()
                            .and_then(|nm| resolve_single_teach_target(&st, nm, idx + 1, total).ok())
                            .or_else(|| {
                                step.target_ref
                                    .as_deref()
                                    .filter(|r| *r != "explicit")
                                    .and_then(|r| resolve_single_teach_target(&st, r, idx + 1, total).ok())
                            });
                        let mut final_step = match re_resolved {
                            Some(fresh) => fresh,
                            None => {
                                let mut preview = step;
                                preview.anchor_pid = None;
                                preview.anchor_window_id = None;
                                preview.anchor_win_origin = None;
                                preview.anchor_snapshot_gen = None;
                                preview.anchor_state = "unanchored_preview".to_string();
                                preview
                            }
                        };
                        final_step.step_num = idx + 1;
                        final_step.total_steps = total;
                        hydrated.push(final_step);
                    }
                    let s = crate::overlay_draw::global_teach().start_steps(hydrated);
                    st.overlay.notify_teach(s.current_step.clone());
                    s
                }
                Err(e) => {
                    return (
                        StatusCode::NOT_FOUND,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({"loaded": false, "error": e})),
                    )
                        .into_response();
                }
            }
        }
        "record_start" => {
            let name = crate::overlay_draw::global_teach_recorder().start(req.name.as_deref());
            st.overlay.notify_status_badge(
                crate::overlay::ActionKind::Scan,
                "Teach Record ON".to_string(),
                format!("Recording playbook '{name}' (clicks captured semantically)"),
                "RECORDING".to_string(),
            );
            return (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "recording": true,
                    "name": name,
                    "steps": 0,
                    "zero_retention": crate::privacy::global().is_zero_retention(),
                })),
            )
                .into_response();
        }
        "record_stop" => {
            let (rec_name, rec_steps) = crate::overlay_draw::global_teach_recorder().stop_and_take();
            let pb_name = req
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&rec_name);
            let saved = if rec_steps.is_empty() {
                false
            } else {
                crate::agent::save_teach_playbook(&st.cfg.dir, pb_name, &rec_steps).is_ok()
            };
            st.overlay.notify_status_badge(
                crate::overlay::ActionKind::Success,
                "Teach Record Stopped".to_string(),
                format!("Recorded {} step(s) for '{pb_name}'", rec_steps.len()),
                "ACTIVE".to_string(),
            );
            return (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "recording": false,
                    "saved": saved,
                    "name": pb_name,
                    "steps": rec_steps.len(),
                    "zero_retention": crate::privacy::global().is_zero_retention(),
                })),
            )
                .into_response();
        }
        "list_playbooks" => {
            let list: Vec<serde_json::Value> = crate::agent::list_teach_playbooks(&st.cfg.dir)
                .into_iter()
                .map(|(name, steps)| json!({"name": name, "steps": steps}))
                .collect();
            return (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "playbooks": list,
                    "zero_retention": crate::privacy::global().is_zero_retention(),
                })),
            )
                .into_response();
        }
        "compile_macro" => {
            let (rec_name, rec_steps) = crate::overlay_draw::global_teach_recorder().steps_snapshot();
            let macro_name = req
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| if !rec_name.trim().is_empty() { Some(rec_name.as_str()) } else { None })
                .unwrap_or("teach_macro")
                .to_string();
            let source_steps: Vec<crate::overlay_draw::TeachStep> = if let Some(list) = req.steps {
                let total = list.len();
                let mut resolved = Vec::with_capacity(total);
                for (idx, inp) in list.iter().enumerate() {
                    match resolve_teach_step_input(Some(&st), inp, idx + 1, total, req.label.as_deref()) {
                        Ok(step) => resolved.push(step),
                        Err(e) => {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"compiled": false, "error": e, "step_index": idx})),
                            )
                                .into_response();
                        }
                    }
                }
                resolved
            } else if !rec_steps.is_empty() {
                rec_steps
            } else {
                let active_steps = crate::overlay_draw::global_teach().steps_snapshot();
                if !active_steps.is_empty() {
                    active_steps
                } else {
                    crate::agent::load_teach_playbook(&st.cfg.dir, &macro_name).unwrap_or_default()
                }
            };
            match crate::macro_runner::compile_teach_steps_to_macro(&macro_name, &source_steps)
                .and_then(|compiled| {
                    crate::macro_runner::save_macro_with_privacy(&st.cfg.dir, &compiled)
                        .map(|(storage, path)| (compiled, storage, path))
                })
            {
                Ok((compiled, storage, path)) => {
                    return (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({
                            "compiled": true,
                            "name": compiled.name,
                            "version": compiled.version,
                            "steps": compiled.steps.len(),
                            "storage": storage,
                            "path": path.map(|p| p.display().to_string()),
                            "zero_retention": crate::privacy::global().is_zero_retention(),
                        })),
                    )
                        .into_response();
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({"compiled": false, "error": e})),
                    )
                        .into_response();
                }
            }
        }
        "status" => crate::overlay_draw::global_teach().status(),
        _ => {
            let mut inputs: Vec<TeachStepInput> = Vec::new();
            if let Some(list) = req.steps {
                inputs.extend(list);
            }
            if let Some(single) = req.target {
                inputs.push(single);
            }
            if inputs.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Provide 'target', 'steps', or action ('next'|'prev'|'clear'|'toggle'|'status')"})),
                )
                    .into_response();
            }
            let total = inputs.len();
            let mut resolved = Vec::with_capacity(total);
            for (idx, inp) in inputs.iter().enumerate() {
                match resolve_teach_step_input(Some(&st), inp, idx + 1, total, req.label.as_deref()) {
                    Ok(step) => resolved.push(step),
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": e, "step_index": idx})),
                        )
                            .into_response();
                    }
                }
            }
            let s = crate::overlay_draw::global_teach().start_steps(resolved);
            st.overlay.notify_teach(s.current_step.clone());
            s
        }
    };

    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(status),
    )
        .into_response()
}

/// `[W14-02]` Event-driven adaptive Teach anchor tracker:
/// - 0 Hz (zero CGWindow / AX syscalls) when Teach Mode is off.
/// - Single `windows_cg_only()` query per cycle (never dual-polled).
/// - Fail-closed `mark_active_anchor_lost()` + `notify_teach(None)` when `anchor_window_id`
///   closes or minimizes (eliminating ghost highlights and blind clicks).
/// - `<= 1 Hz` steady-state (`1000ms`), immediately waking at `200ms` during active window
///   move/resize or `AXObserver` notifications.
pub fn start_teach_anchor_tracker(state: Arc<AppState>) {
    #[cfg(target_os = "macos")]
    {
        std::thread::Builder::new()
            .name("mac-teach-anchor-tracker".into())
            .spawn(move || {
                let mut last_ax_ev: u64 = crate::mac::ax::ax_observer_event_count();
                let mut last_poll = std::time::Instant::now() - Duration::from_secs(2);
                let mut active_drag_until: Option<std::time::Instant> = None;

                loop {
                    if !crate::overlay_draw::global_teach().is_enabled() {
                        active_drag_until = None;
                        std::thread::sleep(Duration::from_millis(250));
                        continue;
                    }

                    let ax_ev = crate::mac::ax::ax_observer_event_count();
                    let ax_woke = ax_ev != last_ax_ev;
                    if ax_woke {
                        last_ax_ev = ax_ev;
                        active_drag_until = Some(std::time::Instant::now() + Duration::from_secs(1));
                    }

                    let interval = if active_drag_until
                        .map(|until| std::time::Instant::now() < until)
                        .unwrap_or(false)
                    {
                        Duration::from_millis(200)
                    } else {
                        Duration::from_millis(1000)
                    };

                    if !ax_woke && last_poll.elapsed() < interval {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    last_poll = std::time::Instant::now();

                    let Some(step) = crate::overlay_draw::global_teach().current_step() else {
                        continue;
                    };

                    // Single CGWindowListCopyWindowInfo call per cycle
                    let anchored_win = if let Some(wid) = step.anchor_window_id {
                        let wins = crate::mac::sys::windows_cg_only();
                        let found = wins.into_iter().find(|w| w.id == wid);
                        match found {
                            Some(w) if w.status != "Minimized" => Some(w),
                            _ => {
                                // Window closed or minimized: transition to anchor_lost & hide ghost ring
                                if crate::overlay_draw::global_teach()
                                    .mark_active_anchor_lost()
                                    .is_some()
                                {
                                    state.overlay.notify_teach(None);
                                }
                                continue;
                            }
                        }
                    } else {
                        None
                    };

                    // [W16-02] Self-healing recovery: if window returned from minimize/hide/Space
                    // even at its original (ox, oy), transition anchor_lost -> tracked & redraw ring!
                    let mut pushed = false;
                    if anchored_win.is_some() && step.anchor_state == "anchor_lost" {
                        if let Some(restored) = crate::overlay_draw::global_teach().restore_active_anchor_tracked() {
                            state.overlay.notify_teach(Some(restored));
                            pushed = true;
                        }
                    }

                    let new_orig = anchored_win.as_ref().map(|w| (w.rect.left, w.rect.top));
                    let win_moved = match (new_orig, step.anchor_win_origin) {
                        (Some((nx, ny)), Some((ox, oy))) => (nx - ox).abs() >= 2 || (ny - oy).abs() >= 2,
                        _ => false,
                    };
                    if win_moved {
                        active_drag_until = Some(std::time::Instant::now() + Duration::from_secs(1));
                    }

                    // [W16-02] Background anchored windows (anchor_pid != front_pid) still poll AXFrame at 1 Hz
                    let is_bg_window = step.anchor_pid.is_some()
                        && step.anchor_pid != crate::mac::sys::front_pid();
                    let should_check_ax = win_moved || ax_woke || is_bg_window;

                    if let Some(tref) = step.target_ref.as_deref() {
                        if let Some(num_str) = tref.strip_prefix('#') {
                            let cur_gen = crate::mac::ax::snapshot_cache_gen();
                            let gen_matches = step
                                .anchor_snapshot_gen
                                .map(|g| g == cur_gen)
                                .unwrap_or(false);
                            if gen_matches && should_check_ax {
                                if let Ok(id) = num_str.parse::<usize>() {
                                    let labels = state.worker.labels_snapshot();
                                    if let Some(lbl) = labels.get(id) {
                                        if let Some(ref el) = lbl.el {
                                            if let Some(fr) = el.frame() {
                                                if fr.w() > 4 && fr.h() > 4 {
                                                    if let Some(updated) = crate::overlay_draw::global_teach()
                                                        .update_active_step_rect(fr.left, fr.top, fr.w(), fr.h(), new_orig)
                                                    {
                                                        state.overlay.notify_teach(Some(updated));
                                                        pushed = true;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if !gen_matches {
                                // [W16-02] Cross-snapshot re-binding via unique anchor_ax_name inside anchored_win.rect
                                if let Some(expected_name) = step
                                    .anchor_ax_name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|n| !n.is_empty())
                                {
                                    let labels = state.worker.labels_snapshot();
                                    let win_rect = anchored_win.as_ref().map(|w| w.rect);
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
                                        let rect_opt = lbl
                                            .el
                                            .as_ref()
                                            .and_then(|e| e.frame())
                                            .map(|fr| (fr.left, fr.top, fr.w(), fr.h()))
                                            .or_else(|| lbl.rect.map(|r| (r[0], r[1], r[2], r[3])));
                                        let aw_pid = anchored_win.as_ref().map(|w| w.pid).or_else(crate::mac::sys::front_pid);
                                        let aw_wid = anchored_win.as_ref().map(|w| w.id);
                                        if let Some(rebound) = crate::overlay_draw::global_teach().rebind_active_target_with_window(
                                            format!("#{new_id}"),
                                            cur_gen,
                                            rect_opt,
                                            aw_pid,
                                            aw_wid,
                                            new_orig,
                                        ) {
                                            state.overlay.notify_teach(Some(rebound));
                                            pushed = true;
                                        }
                                    }
                                }
                            }
                        } else if let Some(ocr_q) = tref.strip_prefix("ocr:") {
                            // [W18-02] Self-healing OCR re-binding: re-anchor `ocr:<text>` / `unanchored_preview`
                            // steps from in-RAM Vision OCR cache + active window origin so recorded OCR playbooks execute cleanly.
                            if step.anchor_state == "unanchored_preview" || step.anchor_state == "anchor_lost" || should_check_ax {
                                let query = if !ocr_q.trim().is_empty() {
                                    ocr_q.trim()
                                } else {
                                    step.anchor_ax_name.as_deref().unwrap_or(&step.label).trim()
                                };
                                if let Some((matched_txt, bx)) = crate::mac::look::find_cached_ocr_box_by_text(query) {
                                    let front_win = anchored_win.clone().or_else(|| {
                                        let fpid = crate::mac::sys::front_pid()?;
                                        crate::mac::sys::windows_cg_only()
                                            .into_iter()
                                            .find(|w| w.pid == fpid && w.status != "Minimized")
                                    });
                                    let aw_pid = front_win.as_ref().map(|w| w.pid);
                                    let aw_wid = front_win.as_ref().map(|w| w.id);
                                    let aw_orig = front_win.as_ref().map(|w| (w.rect.left, w.rect.top));
                                    let cur_gen = crate::mac::ax::snapshot_cache_gen();
                                    if let Some(rebound) = crate::overlay_draw::global_teach().rebind_active_target_with_window(
                                        format!("ocr:{matched_txt}"),
                                        cur_gen,
                                        Some((bx[0], bx[1], bx[2], bx[3])),
                                        aw_pid,
                                        aw_wid,
                                        aw_orig,
                                    ) {
                                        state.overlay.notify_teach(Some(rebound));
                                        pushed = true;
                                    }
                                }
                            }
                        }
                    } else if step.anchor_state == "unanchored_preview" {
                        // [W18-02] Unanchored preview without explicit ref: try OCR cache by anchor_ax_name or label
                        let query = step.anchor_ax_name.as_deref().unwrap_or(&step.label).trim();
                        if !query.is_empty() {
                            if let Some((matched_txt, bx)) = crate::mac::look::find_cached_ocr_box_by_text(query) {
                                let front_win = crate::mac::sys::front_pid().and_then(|fpid| {
                                    crate::mac::sys::windows_cg_only()
                                        .into_iter()
                                        .find(|w| w.pid == fpid && w.status != "Minimized")
                                });
                                let cur_gen = crate::mac::ax::snapshot_cache_gen();
                                if let Some(rebound) = crate::overlay_draw::global_teach().rebind_active_target_with_window(
                                    format!("ocr:{matched_txt}"),
                                    cur_gen,
                                    Some((bx[0], bx[1], bx[2], bx[3])),
                                    front_win.as_ref().map(|w| w.pid),
                                    front_win.as_ref().map(|w| w.id),
                                    front_win.as_ref().map(|w| (w.rect.left, w.rect.top)),
                                ) {
                                    state.overlay.notify_teach(Some(rebound));
                                    pushed = true;
                                }
                            }
                        }
                    }

                    if !pushed {
                        if let Some(orig) = new_orig {
                            if let Some(updated) = crate::overlay_draw::global_teach()
                                .update_active_anchor_origin(orig)
                            {
                                state.overlay.notify_teach(Some(updated));
                            }
                        }
                    }
                }
            })
            .ok();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = state;
}

struct SseStream(tokio::sync::mpsc::Receiver<Result<Event, Infallible>>);

impl futures_core::Stream for SseStream {
    type Item = Result<Event, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// `[W32-01]` / `[W32-03]` Builds the live `/ui/events` SSE `metrics` JSON payload including
/// `privacy_shield` ledger and local-first `efficiency` telemetry.
pub(crate) fn build_sse_metrics_payload(
    ctrl: &crate::control::AgentControl,
    cur_ver: &str,
    version_drift: bool,
    cdp: (usize, u64, u64, u64),
    warm: (usize, u64, u64),
    sparkline: Vec<u64>,
    fleet: Option<serde_json::Value>,
) -> serde_json::Value {
    struct SseCtrlRef<'a> { control: &'a crate::control::AgentControl }
    let st_sse = SseCtrlRef { control: ctrl };
    let (p_open, p_hits, p_misses, p_reconn) = cdp;
    let (w_idle, w_hits, w_spawns) = warm;
    json!({
        "version": cur_ver,
        "version_drift": version_drift,
        "state": ctrl.state().as_str(),
        "ttl_remaining_secs": ctrl.remaining_ttl_secs(),
        "quiet_mode": crate::presence::is_quiet_mode(),
        "presence": crate::presence::sample_presence(),
        "cdp_pool": {"open": p_open, "hits": p_hits, "misses": p_misses, "reconnects": p_reconn},
        "warm_shell": {"idle": w_idle, "hits": w_hits, "spawns": w_spawns},
        "agent_opened_tabs": crate::browser::agent_opened_tabs_count(),
        "agent_tabs": crate::browser::agent_opened_tabs_count(),
        "cursor_mode": current_cursor_mode_str(),
        "zero_retention": crate::privacy::global().is_zero_retention(),
        "privacy_shield": crate::privacy::global().privacy_shield_ledger_json(),
        "efficiency": crate::vision_ring::global_efficiency().snapshot_json(),
        "mic_active": crate::voice::global_voice().is_mic_active(),
        "mic_status": crate::voice::global_voice().mic_status(),
        "voice_fast_action_enabled": crate::voice_intent::global_engine().is_enabled(),
        "voice_intents_executed": crate::voice_intent::global_engine().executed_count(),
        "last_voice_intent": crate::voice_intent::global_engine().last_intent(),
        "voice_mode": crate::voice::global_voice().gate_config().mode.as_str(),
        "voice_barge_in_brakes": crate::voice::global_voice().barge_in_stats().0,
        "voice_barge_in_steers": crate::voice::global_voice().barge_in_stats().1,
        "speed_profile": ctrl.speed_profile().as_str(),
        "effective_velocity_ms": st_sse.control.effective_velocity_ms(None),
        "batch_narrate": ctrl.batch_narrate(),
        "guardrail_rules": crate::safety_gate::global_gate().guardrail_rules(),
        "pending_flight_plan": ctrl.active_pending_flight_plan_summary(),
        "live_queue_len": ctrl.live_queue_len(),
        "last_fleet_handoff": ctrl.last_fleet_handoff(),
        "caption_style": ctrl.caption_style(),
        "teach_mode": crate::overlay_draw::global_teach().is_enabled(),
        "coach_auto_advance": crate::overlay_draw::global_teach().status().coach_auto_advance,
        "safety_gate": crate::safety_gate::global_gate().status_json(),
        "takeover_state": crate::interrupt::global().takeover_state().as_str(),
        "pending_steer_count": ctrl.pending_steer_count(),
        "event_tap_active": crate::interrupt::global().is_event_tap_active(),
        "ring_fps": crate::vision_ring::global_ring().ring_fps(),
        "active_recalls": crate::agent::active_recalls_snapshot(),
        "sparkline": sparkline,
        "fleet": fleet,
    })
}

pub async fn sse_events(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let mut rx = st.control.subscribe();
    let st_sse = st.clone();
    let (tx, mrx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let (p_open, p_hits, p_misses, p_reconn) = crate::cdp_pool::stats();
                    let (w_idle, w_hits, w_spawns) = crate::terminal::warm_pool_stats();
                    let sparkline: Vec<u64> = st_sse.control.recent(32).into_iter().rev().map(|r| r.duration_ms).collect();
                    let fleet = st_sse.hub.as_ref().map(|h| h.fleet_cache_json());
                    let cur_ver = env!("CARGO_PKG_VERSION");
                    let version_drift = fleet.as_ref().and_then(|f| f.as_array()).map(|arr| {
                        arr.iter().any(|n| {
                            n["status"] == "online"
                                && n["version"].as_str().map(|v| !v.is_empty() && v != cur_ver).unwrap_or(false)
                        })
                    }).unwrap_or(false);
                    let payload = build_sse_metrics_payload(
                        &st_sse.control,
                        cur_ver,
                        version_drift,
                        (p_open, p_hits, p_misses, p_reconn),
                        (w_idle, w_hits, w_spawns),
                        sparkline,
                        fleet,
                    );
                    if tx.send(Ok(Event::default().event("metrics").data(payload.to_string()))).await.is_err() {
                        break;
                    }
                }
                recv = rx.recv() => match recv {
                    Ok(rec) => {
                        if let Ok(s) = serde_json::to_string(&rec) {
                            if tx.send(Ok(Event::default().event("action").data(s))).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    Sse::new(SseStream(mrx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
        .into_response()
}


// ------------------------------------------------------------------ Wave 7 [W7-01]: Zero-Retention RAM-Only /ui/stream MJPEG Preview

struct BytesStream(tokio::sync::mpsc::Receiver<Result<axum::body::Bytes, Infallible>>);

impl futures_core::Stream for BytesStream {
    type Item = Result<axum::body::Bytes, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// Wraps a raw JPEG frame in a `multipart/x-mixed-replace; boundary=frame` chunk.
pub fn encode_mjpeg_part(jpeg: &[u8]) -> Vec<u8> {
    let header = format!(
        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        jpeg.len()
    );
    let mut out = Vec::with_capacity(header.len() + jpeg.len() + 2);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\r\n");
    out
}

/// Encodes a top-down BGRA buffer into a downscaled (`min_w..=max_w`) RAM-only JPEG.
/// Full previews use `min_w = 64`; 16x16 delta tiles use `min_w = 16` so 60px tiles stay 60px wide.
/// Cross-platform software BGRA->RGB downscaled JPEG encoder backed by `jpeg-encoder` (`[W15-01]`).
/// Used directly on Linux and Windows (no solid purple placeholders).
pub fn encode_bgra_jpeg_bounded_software(
    bgra: &[u8],
    w: u32,
    h: u32,
    max_w: u32,
    min_w: u32,
    quality: f32,
) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let target_w = w.min(max_w.max(min_w.max(1))).min(u16::MAX as u32);
    let target_h = (((h as u64 * target_w as u64) / w.max(1) as u64).max(1) as u32).min(u16::MAX as u32);
    let mut rgb = vec![0u8; (target_w as usize) * (target_h as usize) * 3];
    for ty in 0..target_h as usize {
        let sy = (ty * h as usize) / target_h as usize;
        for tx in 0..target_w as usize {
            let sx = (tx * w as usize) / target_w as usize;
            let si = (sy * w as usize + sx) * 4;
            let di = (ty * target_w as usize + tx) * 3;
            rgb[di] = bgra[si + 2];
            rgb[di + 1] = bgra[si + 1];
            rgb[di + 2] = bgra[si];
        }
    }
    let mut out = Vec::with_capacity(32 * 1024);
    let q = (quality.clamp(0.1, 1.0) * 100.0).round() as u8;
    let enc = jpeg_encoder::Encoder::new(&mut out, q);
    enc.encode(&rgb, target_w as u16, target_h as u16, jpeg_encoder::ColorType::Rgb).ok()?;
    Some(out)
}

pub fn encode_bgra_jpeg_bounded(
    bgra: &[u8],
    w: u32,
    h: u32,
    max_w: u32,
    min_w: u32,
    quality: f32,
) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let target_w = w.min(max_w.max(min_w.max(1)));
    #[cfg(target_os = "macos")]
    {
        crate::mac::ffi::encode_bgra_to_jpeg(bgra, w, h, target_w, quality as f64)
    }
    #[cfg(not(target_os = "macos"))]
    {
        encode_bgra_jpeg_bounded_software(bgra, w, h, target_w, min_w, quality)
    }
}

/// Encodes a top-down BGRA buffer into a downscaled (<= `max_w`) RAM-only JPEG (quality ~65).
pub fn encode_preview_jpeg(bgra: &[u8], w: u32, h: u32, max_w: u32) -> Option<Vec<u8>> {
    encode_bgra_jpeg_bounded(bgra, w, h, max_w, 64, 0.65)
}

/// Maximum concurrent live desktop preview viewers shared across `/ui/stream` and `/ui/ws`.
pub const MAX_STREAM_VIEWERS: usize = 4;

static ACTIVE_STREAM_VIEWERS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_MJPEG_VIEWERS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_WS_VIEWERS: AtomicUsize = AtomicUsize::new(0);
static STREAM_ENCODE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SOLID_JPEG_CACHE: OnceLock<Mutex<HashMap<(u8, u8, u8), axum::body::Bytes>>> = OnceLock::new();

/// Current number of active `/ui/stream` + `/ui/ws` viewers.
pub fn active_stream_viewers() -> usize {
    ACTIVE_STREAM_VIEWERS.load(Ordering::Acquire)
}

/// RAII viewer slot guard enforcing `MAX_STREAM_VIEWERS` across MJPEG and WebSocket viewers.
pub(crate) struct StreamViewerGuard {
    is_ws: bool,
}

impl StreamViewerGuard {
    fn try_acquire_kind(is_ws: bool) -> Option<Self> {
        let mut cur = ACTIVE_STREAM_VIEWERS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_STREAM_VIEWERS {
                return None;
            }
            match ACTIVE_STREAM_VIEWERS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if is_ws {
                        ACTIVE_WS_VIEWERS.fetch_add(1, Ordering::AcqRel);
                    } else {
                        ACTIVE_MJPEG_VIEWERS.fetch_add(1, Ordering::AcqRel);
                    }
                    return Some(Self { is_ws });
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn try_acquire() -> Option<Self> {
        Self::try_acquire_kind(false)
    }

    pub fn try_acquire_mjpeg() -> Option<Self> {
        Self::try_acquire_kind(false)
    }

    pub fn try_acquire_ws() -> Option<Self> {
        Self::try_acquire_kind(true)
    }
}

impl Drop for StreamViewerGuard {
    fn drop(&mut self) {
        if self.is_ws {
            ACTIVE_WS_VIEWERS.fetch_sub(1, Ordering::AcqRel);
        } else {
            ACTIVE_MJPEG_VIEWERS.fetch_sub(1, Ordering::AcqRel);
        }
        ACTIVE_STREAM_VIEWERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Cached solid-color RAM-only JPEG frame as zero-copy `Bytes` (encoded at most once per RGB triple).
pub fn render_solid_placeholder_bytes(r: u8, g: u8, b: u8) -> axum::body::Bytes {
    let cache = SOLID_JPEG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&(r, g, b)) {
            return hit.clone();
        }
    }
    let w: u32 = 320;
    let h: u32 = 180;
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for px in bgra.chunks_exact_mut(4) {
        px[0] = b;
        px[1] = g;
        px[2] = r;
        px[3] = 255;
    }
    let encoded: Vec<u8> = {
        #[cfg(target_os = "macos")]
        {
            crate::mac::ffi::encode_bgra_to_jpeg(&bgra, w, h, w, 0.65).unwrap_or_else(minimal_1x1_jpeg)
        }
        #[cfg(target_os = "windows")]
        {
            encode_preview_jpeg(&bgra, w, h, w).unwrap_or_else(minimal_1x1_jpeg)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            minimal_1x1_jpeg()
        }
    };
    let bytes = axum::body::Bytes::from(encoded);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() < 32 {
            guard.insert((r, g, b), bytes.clone());
        }
    }
    bytes
}

fn minimal_1x1_jpeg() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B,
        0x0C, 0x19, 0x12, 0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20,
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x09, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00,
        0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xD2, 0xCF, 0x20, 0xFF, 0xD9,
    ]
}

/// Generates a solid-color RAM-only JPEG frame (used for PrivacyGuard redaction and idle placeholder).
/// Zero disk writes; cached in memory per RGB triple.
pub fn render_solid_placeholder_jpeg(r: u8, g: u8, b: u8) -> Vec<u8> {
    render_solid_placeholder_bytes(r, g, b).to_vec()
}

fn preview_privacy_blocked() -> bool {
    let pg = crate::privacy::global();
    pg.check_visible_windows_sensitive()
        .or_else(|| pg.check_frontmost_sensitive())
        .is_some()
}

/// Produces the next preview JPEG frame along with its exact canonical dimensions `(w, h)` and `seq`.
pub fn next_preview_jpeg_frame_with_dims() -> (Vec<u8>, u16, u16, bool, u64) {
    if preview_privacy_blocked() {
        return (render_solid_placeholder_jpeg(42, 16, 26), 320, 180, true, 0);
    }
    let ring = crate::vision_ring::global_ring();
    if let Some((meta, arc)) = ring.latest_arc_if_fresh(5_000) {
        let (out_w, out_h) = canonical_preview_dims(meta.width, meta.height);
        if let Some(jpeg) = encode_preview_jpeg(arc.as_slice(), meta.width, meta.height, 960) {
            return (jpeg, out_w, out_h, false, meta.seq);
        }
    }
    (render_solid_placeholder_jpeg(18, 16, 28), 320, 180, false, 0)
}

/// Produces the next preview JPEG frame directly from `VisionRing` in RAM,
/// strictly substituting a solid PrivacyGuard redacted frame whenever ANY visible or frontmost sensitive app is present.
pub fn next_preview_jpeg_frame() -> (Vec<u8>, bool, u64) {
    let (jpeg, _, _, redacted, seq) = next_preview_jpeg_frame_with_dims();
    (jpeg, redacted, seq)
}

#[derive(Clone)]
struct SharedStreamFrame {
    mjpeg_part: Option<axum::body::Bytes>,
    ws_keyframe: Option<Arc<Vec<u8>>>,
    ws_delta: Option<Arc<Vec<u8>>>,
    redacted: bool,
    seq: u64,
    width: u16,
    height: u16,
}

struct StreamHub {
    tx: tokio::sync::broadcast::Sender<SharedStreamFrame>,
    /// Mutex-guarded running flag eliminating the producer-exit TOCTOU deadlock (Wave 11 [W11-01]).
    producer_running: Mutex<bool>,
}

fn stream_hub() -> &'static StreamHub {
    static HUB: OnceLock<StreamHub> = OnceLock::new();
    HUB.get_or_init(|| {
        let (tx, _) = tokio::sync::broadcast::channel(8);
        StreamHub {
            tx,
            producer_running: Mutex::new(false),
        }
    })
}

/// Canonical preview grid dimensions (`<= 960px` width) shared by producer keyframes, delta tiles, and `UI_HTML`.
pub fn canonical_preview_dims(src_w: u32, src_h: u32) -> (u16, u16) {
    let out_w = src_w.min(960).max(1);
    let out_h = ((src_h as u64 * out_w as u64) / src_w.max(1) as u64).max(1) as u32;
    (out_w.min(u16::MAX as u32) as u16, out_h.min(u16::MAX as u32) as u16)
}

/// Computes exact integer tile rectangle `(px0, py0, tw, th)` in canonical preview space with zero seam drift.
pub fn canonical_preview_tile_rect(preview_w: u16, preview_h: u16, tx: u32, ty: u32) -> (u32, u32, u32, u32) {
    let pw = preview_w as u32;
    let ph = preview_h as u32;
    let x0 = (tx * pw) / 16;
    let x1 = ((tx + 1) * pw) / 16;
    let y0 = (ty * ph) / 16;
    let y1 = ((ty + 1) * ph) / 16;
    (x0, y0, x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1))
}

/// Atomically checks if viewers are 0 under `producer_running` lock; only exits when truly 0.
fn try_exit_stream_producer() -> bool {
    let hub = stream_hub();
    let mut running = hub.producer_running.lock().unwrap_or_else(|e| e.into_inner());
    if ACTIVE_STREAM_VIEWERS.load(Ordering::Acquire) == 0 {
        *running = false;
        true
    } else {
        false
    }
}

/// Shared single-encode frame producer for `/ui/stream` (lazy MJPEG) and `/ui/ws` (canonical 960px delta-tiles).
fn produce_shared_frame(
    last_seq: u64,
    frames_since_key: u32,
    need_mjpeg: bool,
    need_ws: bool,
) -> (SharedStreamFrame, bool) {
    STREAM_ENCODE_COUNT.fetch_add(1, Ordering::Relaxed);
    if preview_privacy_blocked() {
        let jpeg = render_solid_placeholder_bytes(42, 16, 26);
        let mjpeg_part = if need_mjpeg {
            Some(axum::body::Bytes::from(encode_mjpeg_part(&jpeg)))
        } else {
            None
        };
        let ws_keyframe = if need_ws {
            Some(Arc::new(encode_ws_keyframe(true, 320, 180, 0, &jpeg)))
        } else {
            None
        };
        return (
            SharedStreamFrame {
                mjpeg_part,
                ws_keyframe,
                ws_delta: None,
                redacted: true,
                seq: 0,
                width: 320,
                height: 180,
            },
            false,
        );
    }

    let ring = crate::vision_ring::global_ring();
    if let Some((meta, arc)) = ring.latest_arc_if_fresh(5_000) {
        let (out_w, out_h) = canonical_preview_dims(meta.width, meta.height);
        let active = meta.seq != 0 && meta.seq != last_seq;

        // Build shared delta-tile packet ONCE in canonical 960px preview grid when WS viewers exist
        // and 1..=24 tiles changed since `last_seq` (Wave 13 [W13-01]: shared scratch buffer + 24-tile cutoff).
        let mut ws_delta: Option<Arc<Vec<u8>>> = None;
        if need_ws && last_seq > 0 && meta.seq > last_seq && frames_since_key < 60 {
            if let Some((_, mask)) = ring.accumulated_tile_mask_since(last_seq) {
                let dirty_tiles = crate::vision_ring::tile_mask_count(&mask);
                if dirty_tiles > 0 && dirty_tiles <= 24 {
                    let mut tiles: Vec<(u8, u8, u16, u16, Vec<u8>)> = Vec::with_capacity(dirty_tiles as usize);
                    let mut tile_scratch: Vec<u8> = Vec::new();
                    for ty in 0..16u32 {
                        for tx in 0..16u32 {
                            if crate::vision_ring::tile_mask_is_dirty(&mask, tx, ty) {
                                let sx0 = (tx * meta.width) / 16;
                                let sx1 = ((tx + 1) * meta.width) / 16;
                                let sy0 = (ty * meta.height) / 16;
                                let sy1 = ((ty + 1) * meta.height) / 16;
                                let sw = sx1.saturating_sub(sx0).max(1);
                                let sh = sy1.saturating_sub(sy0).max(1);
                                let (_, _, pw, ph) = canonical_preview_tile_rect(out_w, out_h, tx, ty);
                                if let Some(j) = encode_bgra_tile_jpeg_with_scratch(
                                    arc.as_slice(),
                                    meta.width,
                                    meta.height,
                                    sx0,
                                    sy0,
                                    sw,
                                    sh,
                                    pw,
                                    &mut tile_scratch,
                                ) {
                                    tiles.push((tx as u8, ty as u8, pw as u16, ph as u16, j));
                                }
                            }
                        }
                    }
                    if !tiles.is_empty() {
                        ws_delta = Some(Arc::new(encode_ws_delta_tiles(
                            out_w,
                            out_h,
                            meta.seq as u32,
                            &tiles,
                        )));
                    }
                }
            }
        }

        // Lazy full-frame JPEG: only encode when MJPEG viewers exist OR WS needs a keyframe.
        let need_full_jpeg = need_mjpeg || (need_ws && (ws_delta.is_none() || frames_since_key >= 60 || last_seq == 0));
        let full_jpeg = if need_full_jpeg {
            encode_preview_jpeg(arc.as_slice(), meta.width, meta.height, 960).map(axum::body::Bytes::from)
        } else {
            None
        };

        let mjpeg_part = if need_mjpeg {
            full_jpeg.as_ref().map(|j| axum::body::Bytes::from(encode_mjpeg_part(j)))
        } else {
            None
        };
        let ws_keyframe = if need_ws {
            full_jpeg.as_ref().map(|j| Arc::new(encode_ws_keyframe(false, out_w, out_h, meta.seq as u32, j)))
        } else {
            None
        };

        return (
            SharedStreamFrame {
                mjpeg_part,
                ws_keyframe,
                ws_delta,
                redacted: false,
                seq: meta.seq,
                width: out_w,
                height: out_h,
            },
            active,
        );
    }

    let idle_jpeg = render_solid_placeholder_bytes(18, 16, 28);
    let mjpeg_part = if need_mjpeg {
        Some(axum::body::Bytes::from(encode_mjpeg_part(&idle_jpeg)))
    } else {
        None
    };
    let ws_keyframe = if need_ws {
        Some(Arc::new(encode_ws_keyframe(false, 320, 180, 0, &idle_jpeg)))
    } else {
        None
    };
    (
        SharedStreamFrame {
            mjpeg_part,
            ws_keyframe,
            ws_delta: None,
            redacted: false,
            seq: 0,
            width: 320,
            height: 180,
        },
        false,
    )
}

fn ensure_shared_stream_producer() {
    let hub = stream_hub();
    {
        let mut running = hub.producer_running.lock().unwrap_or_else(|e| e.into_inner());
        if *running {
            return;
        }
        *running = true;
    }
    tokio::spawn(async move {
        let mut last_seq: u64 = 0;
        let mut frames_since_key: u32 = 60;
        loop {
            if try_exit_stream_producer() {
                return;
            }
            let need_mjpeg = ACTIVE_MJPEG_VIEWERS.load(Ordering::Acquire) > 0;
            let need_ws = ACTIVE_WS_VIEWERS.load(Ordering::Acquire) > 0;
            let prev_seq = last_seq;
            let fsk = frames_since_key;
            let (frame, active) = tokio::task::spawn_blocking(move || {
                produce_shared_frame(prev_seq, fsk, need_mjpeg, need_ws)
            })
            .await
            .unwrap_or_else(|_| {
                let j = render_solid_placeholder_bytes(18, 16, 28);
                (
                    SharedStreamFrame {
                        mjpeg_part: Some(axum::body::Bytes::from(encode_mjpeg_part(&j))),
                        ws_keyframe: Some(Arc::new(encode_ws_keyframe(false, 320, 180, 0, &j))),
                        ws_delta: None,
                        redacted: false,
                        seq: 0,
                        width: 320,
                        height: 180,
                    },
                    false,
                )
            });

            if try_exit_stream_producer() {
                return;
            }
            if frame.seq != 0 {
                last_seq = frame.seq;
            }
            if frame.ws_keyframe.is_some() || frame.redacted {
                frames_since_key = 0;
            } else if frame.ws_delta.is_some() {
                frames_since_key = frames_since_key.saturating_add(1);
            }
            let redacted = frame.redacted;
            let _ = stream_hub().tx.send(frame);

            let delay_ms = if redacted {
                500
            } else if active {
                45 // ~22 fps active, 1 shared encode across all viewers
            } else {
                400 // idle
            };
            let mut waited = 0u64;
            while waited < delay_ms {
                if ACTIVE_STREAM_VIEWERS.load(Ordering::Acquire) == 0 {
                    break;
                }
                let step = (delay_ms - waited).min(25);
                tokio::time::sleep(Duration::from_millis(step)).await;
                waited += step;
            }
        }
    });
}

/// Zero-retention RAM-only `GET /ui/stream` MJPEG live desktop preview endpoint.
/// Uses a single shared broadcast encoder across up to `MAX_STREAM_VIEWERS` (4) concurrent tabs,
/// returning `503 Service Unavailable` above cap and terminating in `< 1ms` on tab close.
/// `[W22-03]` Returns the unified dual-modality `SessionStream` JSON snapshot and active caption pill style.
pub async fn session_stream(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(32);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "entries": st.control.session_stream_snapshot(limit),
            "caption_style": st.control.caption_style(),
            "zero_retention": crate::privacy::global().is_zero_retention(),
        })),
    )
        .into_response()
}

pub async fn mjpeg_stream(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let wants_session_json = params
        .get("format")
        .map(|s| s.eq_ignore_ascii_case("json") || s.eq_ignore_ascii_case("session"))
        .unwrap_or(false)
        || params
            .get("mode")
            .map(|s| s.eq_ignore_ascii_case("session"))
            .unwrap_or(false)
        || headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .map(|a| a.contains("application/json") && !a.contains("multipart/"))
            .unwrap_or(false);
    if wants_session_json {
        let limit = params
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(32);
        return (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "entries": st.control.session_stream_snapshot(limit),
                "caption_style": st.control.caption_style(),
                "zero_retention": crate::privacy::global().is_zero_retention(),
            })),
        )
            .into_response();
    }
    let Some(guard) = StreamViewerGuard::try_acquire_mjpeg() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Max concurrent /ui/stream viewers (4) reached",
        )
            .into_response();
    };
    let mut bcast_rx = stream_hub().tx.subscribe();
    ensure_shared_stream_producer();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, Infallible>>(3);
    tokio::spawn(async move {
        let _viewer_guard = guard;
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                res = bcast_rx.recv() => {
                    match res {
                        Ok(frame) => {
                            let part = if frame.redacted || preview_privacy_blocked() {
                                axum::body::Bytes::from(encode_mjpeg_part(&render_solid_placeholder_bytes(42, 16, 26)))
                            } else if let Some(p) = frame.mjpeg_part {
                                p
                            } else {
                                continue;
                            };
                            if tx.send(Ok(part)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "multipart/x-mixed-replace; boundary=frame"),
            (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
            (header::PRAGMA, "no-cache"),
        ],
        axum::body::Body::from_stream(BytesStream(rx)),
    )
        .into_response()
}

// ------------------------------------------------------------------ Wave 9 [W9-03]: Binary Delta-Tile WebSocket /ui/ws

pub const WS_FRAME_KEYFRAME: u8 = 0x01;
pub const WS_FRAME_DELTA_TILES: u8 = 0x02;

/// Encodes a binary `/ui/ws` keyframe packet:
/// `[0x01, flags(bit0=redacted), w_le(2), h_le(2), seq_le(4), jpeg_bytes...]`
pub fn encode_ws_keyframe(redacted: bool, w: u16, h: u16, seq: u32, jpeg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + jpeg.len());
    out.push(WS_FRAME_KEYFRAME);
    out.push(if redacted { 0x01 } else { 0x00 });
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(jpeg);
    out
}

/// Encodes a binary `/ui/ws` delta-tile patch batch packet in canonical preview space:
/// `[0x02, flags(0), w_le(2), h_le(2), seq_le(4), tile_count(1), (tx:u8, ty:u8, tw_le:u16, th_le:u16, len_le:u32, jpeg...)...]`
pub fn encode_ws_delta_tiles(w: u16, h: u16, seq: u32, tiles: &[(u8, u8, u16, u16, Vec<u8>)]) -> Vec<u8> {
    let count = tiles.len().min(255);
    let extra: usize = tiles.iter().take(count).map(|t| 10 + t.4.len()).sum();
    let mut out = Vec::with_capacity(11 + extra);
    out.push(WS_FRAME_DELTA_TILES);
    out.push(0x00);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.push(count as u8);
    for (tx, ty, tw, th, jpeg) in tiles.iter().take(count) {
        out.push(*tx);
        out.push(*ty);
        out.extend_from_slice(&tw.to_le_bytes());
        out.extend_from_slice(&th.to_le_bytes());
        out.extend_from_slice(&(jpeg.len() as u32).to_le_bytes());
        out.extend_from_slice(jpeg);
    }
    out
}

/// Decodes a `/ui/ws` binary packet header -> `(frame_type, flags, width, height)`.
pub fn decode_ws_frame_header(pkt: &[u8]) -> Option<(u8, u8, u16, u16)> {
    if pkt.len() < 10 {
        return None;
    }
    let kind = pkt[0];
    let flags = pkt[1];
    let w = u16::from_le_bytes([pkt[2], pkt[3]]);
    let h = u16::from_le_bytes([pkt[4], pkt[5]]);
    Some((kind, flags, w, h))
}

/// Decodes the `seq: u32` field from a `/ui/ws` keyframe (`0x01`) or delta-tile (`0x02`) packet.
pub fn decode_ws_frame_seq(pkt: &[u8]) -> Option<u32> {
    if pkt.len() < 10 {
        return None;
    }
    Some(u32::from_le_bytes([pkt[6], pkt[7], pkt[8], pkt[9]]))
}

fn encode_bgra_tile_jpeg_with_scratch(
    bgra: &[u8],
    full_w: u32,
    full_h: u32,
    x0: u32,
    y0: u32,
    tw: u32,
    th: u32,
    target_w: u32,
    scratch: &mut Vec<u8>,
) -> Option<Vec<u8>> {
    if tw == 0 || th == 0 || x0 + tw > full_w || y0 + th > full_h {
        return None;
    }
    let needed = (tw as usize) * (th as usize) * 4;
    scratch.resize(needed, 0);
    let row_bytes = (tw as usize) * 4;
    let src_stride = (full_w as usize) * 4;
    for row in 0..th as usize {
        let src_off = (y0 as usize + row) * src_stride + (x0 as usize * 4);
        let dst_off = row * row_bytes;
        if src_off + row_bytes <= bgra.len() {
            scratch[dst_off..dst_off + row_bytes].copy_from_slice(&bgra[src_off..src_off + row_bytes]);
        }
    }
    encode_bgra_jpeg_bounded(&scratch[..needed], tw, th, target_w.max(16).min(128), 16, 0.65)
}

#[cfg(test)]
fn encode_bgra_tile_jpeg(bgra: &[u8], full_w: u32, full_h: u32, x0: u32, y0: u32, tw: u32, th: u32, target_w: u32) -> Option<Vec<u8>> {
    let mut scratch = Vec::new();
    encode_bgra_tile_jpeg_with_scratch(bgra, full_w, full_h, x0, y0, tw, th, target_w, &mut scratch)
}

#[derive(Debug, PartialEq, Eq)]
enum WsViewerAction {
    Send(Vec<u8>),
    /// Viewer needs a one-time keyframe resync; caller MUST run `next_preview_jpeg_frame_with_dims()`
    /// inside `tokio::task::spawn_blocking` rather than blocking the Tokio async worker.
    NeedBlockingKeyframeResync,
    Skip,
}

/// Pure non-blocking WS frame selection helper (Wave 13 [W13-01]: never runs JPEG encoding synchronously).
fn select_ws_packet_for_viewer(
    frame: &SharedStreamFrame,
    privacy_blocked_now: bool,
    sent_keyframe: &mut bool,
    last_seq: &mut u64,
) -> WsViewerAction {
    // Wave 11 [W11-01]: NEVER leak unredacted pixels if PrivacyGuard tripped before or mid-frame.
    if frame.redacted || privacy_blocked_now {
        *sent_keyframe = false;
        *last_seq = 0;
        if let Some(ref kf) = frame.ws_keyframe {
            if frame.redacted {
                return WsViewerAction::Send((**kf).clone());
            }
        }
        let redacted_jpg = render_solid_placeholder_bytes(42, 16, 26);
        return WsViewerAction::Send(encode_ws_keyframe(true, 320, 180, 0, &redacted_jpg));
    }
    // If viewer needs a keyframe (initial connect or after RecvError::Lagged), send keyframe ONLY.
    if !*sent_keyframe {
        if let Some(ref kf) = frame.ws_keyframe {
            *sent_keyframe = true;
            *last_seq = frame.seq;
            return WsViewerAction::Send((**kf).clone());
        }
        // Producer sent a delta-only frame for already-synced viewers; offload resync to spawn_blocking.
        return WsViewerAction::NeedBlockingKeyframeResync;
    }
    // Wave 13 [W13-01]: Skip stale broadcast frames whose seq <= last_seq (e.g. right after resync).
    if frame.seq > 0 && frame.seq <= *last_seq {
        return WsViewerAction::Skip;
    }
    if let Some(ref delta) = frame.ws_delta {
        *last_seq = frame.seq;
        return WsViewerAction::Send((**delta).clone());
    }
    if let Some(ref kf) = frame.ws_keyframe {
        *last_seq = frame.seq;
        return WsViewerAction::Send((**kf).clone());
    }
    WsViewerAction::Skip
}

/// Zero-retention RAM-only binary delta-tile WebSocket endpoint (`GET /ui/ws`).
/// Shares `MAX_STREAM_VIEWERS` cap and `PrivacyGuard` blackout gate with `/ui/stream`.
pub async fn ws_stream(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let Some(guard) = StreamViewerGuard::try_acquire_ws() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Max concurrent /ui/ws viewers (4) reached",
        )
            .into_response();
    };
    ws.on_upgrade(move |socket| handle_ws_stream(socket, st, guard))
}

/// `[W38-01]` Processes a `/ui/ws` `vad_partial` payload with `PrivacyGuard` gating,
/// strict `requires_gate` SafetyGate blocking (never enqueued into `live_step_queue`),
/// and per-utterance emitted-clause deduplication across growing partials.
pub(crate) fn process_vad_partial_clauses(
    control: &crate::control::AgentControl,
    text: &str,
    silence_ms: u64,
    clause_id: u64,
    is_final: bool,
    emitted_clauses: &mut Vec<String>,
) -> serde_json::Value {
    if text.trim().is_empty() {
        emitted_clauses.clear();
        return json!({
            "type": "vad_ack",
            "clause_id": clause_id,
            "queued_steps": 0,
            "gated_steps": 0,
            "awaiting_gate": false,
        });
    }
    if let Some(reason) = crate::privacy::global().check_frontmost_sensitive() {
        return json!({
            "type": "vad_ack",
            "clause_id": clause_id,
            "queued_steps": 0,
            "gated_steps": 0,
            "awaiting_gate": false,
            "blocked_privacy": true,
            "reason": reason,
        });
    }
    let clauses = crate::voice_intent::split_streaming_clauses(text, silence_ms);
    let mut queued = 0usize;
    let mut gated = 0usize;
    let mut gated_reasons: Vec<String> = Vec::new();
    for c in clauses {
        let norm = c.trim().to_ascii_lowercase();
        if norm.is_empty() || emitted_clauses.iter().any(|prev| prev == &norm) {
            continue;
        }
        if let Some(step) = crate::voice_intent::clause_to_live_step(&c) {
            if emitted_clauses.len() >= 64 {
                emitted_clauses.remove(0);
            }
            emitted_clauses.push(norm);
            if step.get("requires_gate").and_then(|v| v.as_bool()).unwrap_or(false) {
                gated += 1;
                if let Some(r) = step.get("safety_reason").and_then(|v| v.as_str()) {
                    gated_reasons.push(r.to_string());
                }
                // `[W38-01]` Never push gated/destructive voice steps into `live_step_queue`.
                continue;
            }
            control.push_live_step(step);
            queued += 1;
        }
    }
    if is_final || silence_ms >= 1500 {
        emitted_clauses.clear();
    }
    json!({
        "type": "vad_ack",
        "clause_id": clause_id,
        "queued_steps": queued,
        "gated_steps": gated,
        "awaiting_gate": gated > 0,
        "gated_reasons": gated_reasons,
    })
}

async fn handle_ws_stream(mut socket: WebSocket, st: Arc<AppState>, _guard: StreamViewerGuard) {
    let mut bcast_rx = stream_hub().tx.subscribe();
    ensure_shared_stream_producer();
    let mut sent_keyframe = false;
    let mut last_seq: u64 = 0;
    let mut last_clause_id: u64 = 0;
    let mut emitted_clauses: Vec<String> = Vec::new();
    let vad = crate::voice_intent::SmartVad::default();

    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(Message::Ping(p))) => {
                        if tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Pong(p))).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(txt))) => {
                        if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&txt) {
                            let mtype = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            if mtype == "vad_partial" {
                                let energy_db = msg.get("energy_db").and_then(|v| v.as_f64()).unwrap_or(-20.0) as f32;
                                let clause_id = msg.get("clause_id").and_then(|v| v.as_u64()).unwrap_or(0);
                                let silence_ms = msg.get("silence_ms").and_then(|v| v.as_u64()).unwrap_or(0);
                                let is_final = msg.get("is_final").and_then(|v| v.as_bool()).unwrap_or(false);
                                let text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                if vad.should_emit(energy_db) && (clause_id == 0 || clause_id > last_clause_id) {
                                    if clause_id > 0 {
                                        last_clause_id = clause_id;
                                    }
                                    let ack_val = process_vad_partial_clauses(
                                        &st.control,
                                        text,
                                        silence_ms,
                                        clause_id,
                                        is_final,
                                        &mut emitted_clauses,
                                    );
                                    let ack = ack_val.to_string();
                                    let _ = tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Text(ack.into()))).await;
                                }
                            } else if mtype == "steer" {
                                let text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
                                let dir = crate::voice_intent::classify_steer_directive(text);
                                if let Some(ref d) = dir {
                                    match d {
                                        crate::voice_intent::SteerDirectiveKind::Abort => {
                                            crate::interrupt::global().trigger_abort(crate::interrupt::AbortReason::Manual);
                                            st.control.set_state(crate::control::RunState::Stopped);
                                        }
                                        crate::voice_intent::SteerDirectiveKind::Retarget { query } => {
                                            let _ = st.control.push_steer(format!("retarget:{query}"), "ws_steer", None);
                                            #[cfg(target_os = "macos")]
                                            st.overlay.notify_status_badge(crate::overlay::ActionKind::Window, format!("Retarget: {query}"), "Mid-flight steer".to_string(), "STEER".to_string());
                                        }
                                        _ => {
                                            let _ = st.control.push_steer(text.to_string(), "ws_steer", None);
                                        }
                                    }
                                } else if !text.is_empty() {
                                    let _ = st.control.push_steer(text.to_string(), "ws_steer", None);
                                }
                                let ack = json!({
                                    "type": "steer_ack",
                                    "directive": dir,
                                })
                                .to_string();
                                let _ = tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Text(ack.into()))).await;
                            }
                        }
                    }
                    _ => {}
                }
            }
            res = bcast_rx.recv() => {
                match res {
                    Ok(frame) => {
                        let priv_now = preview_privacy_blocked();
                        let pkt_opt = match select_ws_packet_for_viewer(&frame, priv_now, &mut sent_keyframe, &mut last_seq) {
                            WsViewerAction::Send(pkt) => Some(pkt),
                            WsViewerAction::Skip => None,
                            WsViewerAction::NeedBlockingKeyframeResync => {
                                match tokio::task::spawn_blocking(next_preview_jpeg_frame_with_dims).await {
                                    Ok((jpeg, actual_w, actual_h, is_redacted, actual_seq)) => {
                                        if is_redacted {
                                            sent_keyframe = false;
                                            last_seq = 0;
                                            Some(encode_ws_keyframe(true, 320, 180, 0, &jpeg))
                                        } else {
                                            sent_keyframe = true;
                                            last_seq = actual_seq;
                                            Some(encode_ws_keyframe(false, actual_w, actual_h, actual_seq as u32, &jpeg))
                                        }
                                    }
                                    Err(_) => None,
                                }
                            }
                        };
                        if let Some(pkt) = pkt_opt {
                            // Wave 11 [W11-03]: 2s send timeout evicts stalled viewers cleanly.
                            match tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Binary(pkt.into()))).await {
                                Ok(Ok(())) => {}
                                _ => break,
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Wave 11 [W11-03]: Force keyframe resync after missed frames to prevent canvas corruption.
                        sent_keyframe = false;
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

const UI_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Gemini Activity Command Center · windows-mcp-rs</title>
<style>
  :root {
    --bg: #0f0e16; --panel: rgba(24, 21, 36, 0.86); --border: rgba(198, 132, 255, 0.28);
    --accent: #c684ff; --accent2: #52a8ff; --accent3: #4cf5a8; --pink: #ff5276; --warn: #ffd470;
    --text: #f4f1ff; --muted: #9e96ba;
  }
  body[data-theme="pastel"] { --accent: #ff9cc4; --accent2: #8ec6ff; --accent3: #8ef2c8; --border: rgba(255,156,196,0.32); }
  body[data-theme="neon"]   { --accent: #48ebff; --accent2: #ba48ff; --accent3: #28ffaf; --border: rgba(72,235,255,0.36); }
  body[data-theme="sakura"] { --accent: #ff98c2; --accent2: #e0a8ff; --accent3: #ffc6ac; --border: rgba(255,152,194,0.34); }
  * { box-sizing: border-box; }
  body {
    margin: 0; font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, sans-serif;
    background-color: var(--bg); color: var(--text); min-height: 100vh;
    background-image:
      radial-gradient(circle at 2px 2px, rgba(255,82,118,0.16) 1px, transparent 0),
      radial-gradient(circle at 6px 6px, rgba(76,245,168,0.14) 1px, transparent 0),
      radial-gradient(circle at 10px 2px, rgba(82,168,255,0.16) 1px, transparent 0),
      radial-gradient(circle at 14px 6px, rgba(198,112,255,0.16) 1px, transparent 0);
    background-size: 16px 8px;
  }
  .wrap { max-width: 1160px; margin: 0 auto; padding: 22px 20px 60px; }
  .topbar {
    display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 14px;
    padding: 16px 20px; border-radius: 18px; background: var(--panel);
    border: 1px solid var(--border); backdrop-filter: blur(14px);
    box-shadow: 0 12px 40px rgba(0,0,0,0.45), inset 0 1px 0 rgba(255,255,255,0.08);
  }
  .brand { display: flex; align-items: center; gap: 12px; }
  @keyframes pawFloat { 0%, 100% { transform: translateY(0) scale(1); box-shadow: 0 0 16px rgba(198,132,255,0.42); } 50% { transform: translateY(-2px) scale(1.04); box-shadow: 0 0 24px var(--accent); } }
  @keyframes pawPop { 0% { transform: scale(1); } 35% { transform: scale(1.22) rotate(-7deg); } 70% { transform: scale(0.94) rotate(4deg); } 100% { transform: scale(1); } }
  @keyframes livePulse { 0%, 100% { opacity: 1; transform: scale(1); } 50% { opacity: 0.45; transform: scale(0.75); } }
  @keyframes slideIn { from { opacity: 0; transform: translateY(-8px) scale(0.985); } to { opacity: 1; transform: translateY(0) scale(1); } }
  .paw { width: 34px; height: 34px; border-radius: 12px; background: linear-gradient(135deg, var(--pink), var(--accent), var(--accent2)); display: grid; place-items: center; font-size: 18px; box-shadow: 0 0 18px rgba(198,132,255,0.45); animation: pawFloat 3.4s ease-in-out infinite; transition: transform 0.2s ease; }
  .paw.pop { animation: pawPop 0.38s cubic-bezier(.22,1,.36,1); }
  .badge.running::before { content: ""; display: inline-block; width: 7px; height: 7px; border-radius: 50%; background: var(--accent3); margin-right: 6px; vertical-align: middle; box-shadow: 0 0 8px var(--accent3); animation: livePulse 1.8s ease-in-out infinite; }
  .item.fresh { animation: slideIn 0.26s cubic-bezier(.22,1,.36,1); }
  @media (prefers-reduced-motion: reduce) { .paw, .paw.pop, .badge.running::before, .item.fresh { animation: none !important; } }
  .title { font-weight: 700; font-size: 17px; }
  .sub { font-size: 12px; color: var(--muted); }
  .controls { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  button, select, input, a.btn {
    background: rgba(34, 30, 52, 0.92); color: var(--text); border: 1px solid var(--border);
    border-radius: 10px; padding: 7px 12px; font-size: 13px; cursor: pointer; transition: 0.15s; text-decoration: none;
  }
  button:hover, a.btn:hover { border-color: var(--accent); transform: translateY(-1px); }
  button.stop { background: rgba(185, 42, 76, 0.85); border-color: rgba(255,140,165,0.5); }
  button.resume { background: rgba(46, 168, 118, 0.85); border-color: rgba(130,255,195,0.5); }
  .badge { padding: 4px 10px; border-radius: 999px; font-size: 12px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.6px; }
  .badge.running { background: rgba(76,245,168,0.16); color: var(--accent3); border: 1px solid rgba(76,245,168,0.4); }
  .badge.paused  { background: rgba(255,206,92,0.18); color: var(--warn); border: 1px solid rgba(255,206,92,0.45); }
  .badge.stopped { background: rgba(255,82,118,0.18); color: #ff8aa4; border: 1px solid rgba(255,82,118,0.45); }
  .stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 12px; margin: 16px 0; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 14px; padding: 14px 16px; }
  .card.warn { border-color: rgba(255,206,92,0.65); background: rgba(48, 36, 16, 0.85); }
  .card .k { font-size: 11px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.7px; }
  .card .v { font-size: 20px; font-weight: 700; margin-top: 4px; color: var(--text); }
  .filters { display: flex; flex-wrap: wrap; gap: 10px; margin-bottom: 14px; }
  .filters input { flex: 1; min-width: 220px; cursor: text; }
  .timeline { display: flex; flex-direction: column; gap: 10px; }
  .item { background: var(--panel); border: 1px solid var(--border); border-left: 4px solid var(--accent); border-radius: 12px; padding: 12px 15px; }
  .item.err { border-left-color: var(--pink); background: rgba(48, 18, 28, 0.85); }
  .item-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; }
  .tool-name { font-weight: 700; color: var(--accent); font-size: 14px; }
  .item.err .tool-name { color: #ff8ca4; }
  .meta { font-size: 12px; color: var(--muted); display: flex; gap: 10px; align-items: center; }
  .dur { padding: 2px 7px; border-radius: 6px; background: rgba(255,255,255,0.06); color: var(--accent2); font-family: ui-monospace, monospace; }
  .args { font-family: ui-monospace, monospace; font-size: 12px; color: #d4cce8; margin-top: 6px; word-break: break-word; }
  .preview { margin-top: 8px; padding: 8px 10px; border-radius: 8px; background: rgba(10, 9, 16, 0.72); font-family: ui-monospace, monospace; font-size: 12px; color: #c7c0dc; white-space: pre-wrap; max-height: 140px; overflow: auto; }
  .empty { text-align: center; padding: 48px 20px; color: var(--muted); border: 1px dashed var(--border); border-radius: 14px; }
</style>
</head>
<body data-theme="halftone">
<div class="wrap">
  <div class="topbar">
    <div class="brand">
      <div class="paw">&#x1F43E;</div>
      <div>
        <div class="title">Gemini Activity Command Center</div>
        <div class="sub"><span id="comp">Host</span> · <span id="osTag">-</span> · Live background automation feed</div>
      </div>
    </div>
    <div class="controls">
      <span id="stateBadge" class="badge running">running</span>
      <select id="themeSel" title="Overlay & UI Theme">
        <option value="halftone">Halftone RGB</option>
        <option value="pastel">Pastel</option>
        <option value="neon">Neon</option>
        <option value="sakura">Sakura</option>
      </select>
      <a class="btn" href="/ui/diagnostics" download="diagnostics-redacted.json">Diagnostics JSON</a>
      <button id="closeTabsBtn" title="Close tabs opened by the agent">Close Agent Tabs</button>
      <button id="undoBtn" title="Undo last FileSystem write/patch">Undo Last</button>
      <button id="journalRewindBtn" title="Rewind last 4-op ActionJournal entry via /ui/journal/rewind">Rewind Action</button>
      <span id="journalTopLabel" style="font-size:11px;color:var(--muted);max-width:220px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" title="Top reversible ActionJournal entry"></span>
      <select id="speedSel" title="Cursor Speed Profile">
        <option value="warp">Cursor: Warp</option>
        <option value="fast">Cursor: Fast</option>
        <option value="glide">Cursor: Glide</option>
        <option value="slow">Cursor: Slow</option>
      </select>
      <select id="speedProfileSel" title="Adaptive Execution Speed Profile (Teach / Balanced / Turbo)">
        <option value="teach">Profile: Teach</option>
        <option value="balanced">Profile: Balanced</option>
        <option value="turbo">Profile: Turbo</option>
      </select>
      <span id="bargeInPill" class="badge" title="Mid-flight Voice Barge-In &amp; Effective Velocity">0 brakes · 0 steers</span>
      <button id="narrateBtn" title="Toggle Cross-OS Live Step Narration">Narrate: OFF</button>
      <button id="saveDvrMacroBtn" title="Promote recent DVR timeline into a reusable deterministic Macro">Save DVR Macro</button>
      <button id="micBtn" title="Toggle On-Device Streaming Microphone (AVAudioEngine + SFSpeechRecognizer)">Mic: OFF</button>
      <select id="voiceModeSel" title="Voice Gate Mode (VAD / Smart VAD / Wake / PTT)">
        <option value="vad">Voice: VAD</option>
        <option value="smart_vad">Voice: Smart VAD</option>
        <option value="wake">Voice: Wake</option>
        <option value="ptt">Voice: PTT</option>
      </select>
      <select id="captionStyleSel" title="Native On-Screen Caption Pill Style">
        <option value="default">Caption: Default</option>
        <option value="high_contrast">Caption: High Contrast</option>
        <option value="minimal">Caption: Minimal</option>
      </select>
      <button id="fastVoiceBtn" title="Toggle Real-Time Streaming Voice-to-Action Fast-Path (< 15ms)">Fast Voice: OFF</button>
      <button id="teachBtn" title="Toggle Non-Clicking Visual Teaching Mode">Teach: OFF</button>
      <button id="coachAutoBtn" title="Toggle Coach Auto-Advance on clicks and VisionRing deltas">Coach Auto: ON</button>
      <button id="safetyGateBtn" title="Toggle Pre-Action SafetyGate Confirmation">Safety: OFF</button>
      <button id="guardrailsBtn" title="Manage App/Domain Guardrail Rules">Guardrails (0)</button>
      <button id="privacyBtn" title="Toggle Zero-Retention Privacy Mode">Privacy: OFF</button>
      <span id="privacyShieldPill" class="badge" title="On-Device Privacy Shield Ledger (frames masked · outbound comms gated)">Shield: 0 masked · 0 gated</span>
      <span id="efficiencyPill" class="badge" title="Local Session Efficiency &amp; Token Savings (0-tok idle ticks · saved actions)">Local: 0-tok idle · 0 saved</span>
      <button id="undoBatchBtn" title="Atomically rewind recent reversible actions in ActionJournal">Undo Batch</button>
      <button id="exportAuditBtn" title="Export Verifiable Local Privacy &amp; Safety Audit Receipt JSON">Export Audit</button>
      <button id="pinTargetBtn" title="Toggle Box-Select Visual Pointing Mode on Live Preview (feeds Batch wait_annotation)">Pin Target: OFF</button>
      <button id="wipeBtn" class="stop" title="Zeroize vision ring, steer queue &amp; voice buffers">Wipe Memory</button>
      <button id="takeoverBtn" title="Toggle zero-click human takeover quiescence auto-resume (2500ms)">Takeover: OFF</button>
      <button id="quietBtn" title="Defer foreground actions while working">Quiet: OFF</button>
      <button id="pauseBtn">Pause</button>
      <button id="stopBtn" class="stop">Stop</button>
    </div>
  </div>
  <div class="stats">
    <div class="card"><div class="k">Total Actions</div><div class="v" id="stTotal">0</div></div>
    <div class="card"><div class="k">Median Latency</div><div class="v" id="stMed">-</div></div>
    <div class="card"><div class="k">Errors</div><div class="v" id="stErr">0</div></div>
    <div class="card" id="diskCard"><div class="k">Disk Free</div><div class="v" id="stDisk">-</div></div>
    <div class="card"><div class="k">User Presence</div><div class="v" id="stPres">-</div></div>
    <div class="card"><div class="k">CDP Pool</div><div class="v" id="stPool">-</div></div>
    <div class="card"><div class="k">Fleet</div><div class="v" id="stFleet">-</div></div>
    <div class="card"><div class="k">Live Feed</div><div class="v" id="stSse">Connecting</div></div>
  </div>
  <details id="sessionDrawer" class="card" style="margin-top:10px;padding:10px 14px;">
    <summary style="cursor:pointer;font-weight:600;">Dual-Modality SessionStream (<span id="sessionCount">0</span>)</summary>
    <div id="sessionList" style="margin-top:8px;max-height:180px;overflow:auto;font-size:12px;display:flex;flex-direction:column;gap:4px;"></div>
  </details>
  <details id="guardrailsDrawer" class="card" style="margin-top:10px;padding:10px 14px;">
    <summary style="cursor:pointer;font-weight:600;">Guardrails (<span id="guardrailsCount">0</span>)</summary>
    <div id="guardrailsList" style="margin-top:8px;display:flex;flex-direction:column;gap:6px;font-size:12px;"></div>
    <div style="margin-top:8px;display:flex;gap:6px;flex-wrap:wrap;align-items:center;">
      <input id="grIdIn" placeholder="rule id" style="width:110px;" />
      <input id="grScopeIn" placeholder="scope (e.g. mail, *)" style="width:140px;" />
      <input id="grDenyIn" placeholder="deny labels (csv)" style="width:150px;" />
      <input id="grNoteIn" placeholder="note (optional)" style="width:140px;" />
      <select id="grSpeedIn" title="Max speed cap">
        <option value="">Max Speed: Any</option>
        <option value="teach">Teach</option>
        <option value="balanced">Balanced</option>
        <option value="turbo">Turbo</option>
      </select>
      <label style="font-size:12px;display:flex;align-items:center;gap:4px;"><input type="checkbox" id="grConfirmIn" /> Confirm</label>
      <button id="grAddBtn" class="resume">Add Rule</button>
    </div>
    <div id="grStatus" style="margin-top:6px;font-size:11px;opacity:0.85;"></div>
  </details>
  <div id="safetyBanner" style="display:none;margin-top:12px;padding:12px 16px;border-radius:12px;background:rgba(255,212,112,0.14);border:1px solid rgba(255,212,112,0.65);align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;">
    <div><strong id="safetyBannerTitle" style="color:var(--warn);">SafetyGate Review:</strong> <span id="safetyBannerText">Pending destructive action</span></div>
    <div style="display:flex;gap:8px;">
      <button id="safetyApproveBtn" class="resume">Allow</button>
      <button id="safetyCancelBtn" class="stop">Cancel</button>
    </div>
  </div>
  <div id="flightPlanBanner" style="display:none;margin-top:12px;padding:12px 16px;border-radius:12px;background:rgba(56,189,248,0.14);border:1px solid rgba(56,189,248,0.65);align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;">
    <div><strong style="color:#38BDF8;">Flight Plan Ready:</strong> <span id="flightPlanText">Dry-run preview pending approval</span></div>
    <div style="display:flex;gap:8px;">
      <button id="fpApproveBtn" class="resume">Approve &amp; Run Plan</button>
      <button id="fpDismissBtn" class="stop">Dismiss</button>
    </div>
  </div>
  <div class="card" style="margin-top:14px; margin-bottom:12px;">
    <div style="display:flex;align-items:center;justify-content:space-between;gap:10px;margin-bottom:10px;flex-wrap:wrap;">
      <div style="display:flex;align-items:center;gap:10px;">
        <span class="k" style="margin:0;">Live Desktop Preview (RAM-Only MJPEG)</span>
        <span id="streamStatus" class="badge running">LIVE</span>
        <span id="visionMetaBadge" class="badge" title="Adaptive-FPS VisionFeeder status (GET /ui/vision/meta)">Feeder: 0 FPS</span>
        <span id="recallPill" class="badge" style="cursor:pointer;" title="Active SiteMemory Auto-Recalls">0 recalls</span>
      </div>
      <div style="display:flex;gap:8px;flex-wrap:wrap;">
        <button id="pinFocusBtn" title="Pin a screen focus region for the agent (x,y,w,h)">Pin Focus</button>
        <button id="clearFocusBtn" style="display:none;" title="Clear active human focus region">Clear Focus</button>
        <button id="streamToggleBtn">Pause Preview</button>
      </div>
    </div>
    <div id="recallDrawer" style="display:none;margin-bottom:10px;padding:8px 10px;border-radius:10px;background:rgba(15,14,22,0.72);border:1px solid var(--border);font-size:12px;color:var(--muted);">No active SiteMemory recalls yet.</div>
    <div style="position:relative;width:100%;max-height:380px;overflow:hidden;border-radius:12px;background:#0a0912;border:1px solid var(--border);">
      <canvas id="streamCanvas" style="display:block;width:100%;max-height:380px;object-fit:contain;user-select:none;"></canvas>
      <img id="liveStream" data-stream-url="/ui/stream" alt="Live Desktop Preview" draggable="false" style="display:none;width:100%;max-height:380px;object-fit:contain;user-select:none;">
      <canvas id="streamOverlay" style="position:absolute;inset:0;width:100%;height:100%;pointer-events:none;"></canvas>
    </div>
  </div>
  <div class="filters" style="margin-bottom:10px;">
    <input id="steerInput" placeholder="Live Steer directive for the agent (e.g. click Submit instead)...">
    <button id="steerBtn" class="resume">Send Steer</button>
    <span id="steerBadge" class="badge running" style="display:inline-flex;align-items:center;">0 queued</span>
    <input id="voiceInput" placeholder="Tier-0 Voice test (e.g. stop, pause, resume, or steer text)...">
    <button id="voiceBtn">Voice Test</button>
  </div>
  <div class="filters">
    <input id="q" placeholder="Filter by tool, args, or result text...">
    <select id="statusF"><option value="all">All statuses</option><option value="ok">OK only</option><option value="err">Errors only</option></select>
  </div>
  <div id="timeline" class="timeline"><div class="empty">Waiting for tool activity...</div></div>
</div>
<script>
let items = [], runState = 'running', quietMode = false, zeroRetention = false, micActive = false, voiceFastAction = false, teachMode = false, safetyGateEnabled = false, pendingSafetyId = null;
const fmtTime = ms => new Date(ms).toLocaleTimeString([], {hour:'2-digit', minute:'2-digit', second:'2-digit'});
const esc = s => String(s || '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
function updateStats() {
  document.getElementById('stTotal').textContent = items.length;
  document.getElementById('stErr').textContent = items.filter(x => x.is_error).length;
  if (items.length) { const ds = items.map(x => x.duration_ms).sort((a,b)=>a-b); document.getElementById('stMed').textContent = ds[Math.floor(ds.length/2)] + ' ms'; }
}
function updateStateUI(st, ttl) {
  runState = st;
  const b = document.getElementById('stateBadge');
  b.textContent = (ttl && st !== 'running') ? `${st} (${ttl}s)` : st;
  b.className = 'badge ' + st;
  const pb = document.getElementById('pauseBtn'); pb.textContent = st === 'paused' ? 'Resume' : 'Pause'; pb.className = st === 'paused' ? 'resume' : '';
  const sb = document.getElementById('stopBtn'); sb.textContent = st === 'stopped' ? 'Resume' : 'Stop'; sb.className = st === 'stopped' ? 'resume' : 'stop';
}
function render() {
  updateStats();
  const q = document.getElementById('q').value.trim().toLowerCase();
  const sf = document.getElementById('statusF').value;
  const filtered = items.filter(it => {
    if (sf === 'ok' && it.is_error) return false;
    if (sf === 'err' && !it.is_error) return false;
    return !q || (it.tool + ' ' + it.args_summary + ' ' + it.result_preview).toLowerCase().includes(q);
  });
  const el = document.getElementById('timeline');
  if (!filtered.length) { el.innerHTML = '<div class="empty">No matching actions yet.</div>'; return; }
  el.innerHTML = filtered.slice(0, 120).map(it => `<div class="item ${it.is_error ? 'err' : ''} ${it.id && it.id === newestId ? 'fresh' : ''}"><div class="item-head"><span class="tool-name">#${it.id} ${esc(it.tool)}</span><div class="meta"><span>${esc(it.computer)}</span><span class="dur">${it.duration_ms} ms</span><span>${fmtTime(it.ts_ms)}</span></div></div>${it.args_summary ? `<div class="args">${esc(it.args_summary)}</div>` : ''}${it.result_preview ? `<div class="preview">${esc(it.result_preview)}</div>` : ''}</div>`).join('');
}
function uiAuthHeaders(extra) {
  const hdrs = Object.assign({}, extra || {});
  try {
    const qTok = new URLSearchParams(window.location.search).get('token');
    if (qTok && qTok.trim()) {
      window._mcpAuthToken = qTok.trim();
      try { sessionStorage.setItem('mcp_ui_token', window._mcpAuthToken); } catch (_) {}
    }
    const stored = (!window._mcpAuthToken && typeof sessionStorage !== 'undefined') ? sessionStorage.getItem('mcp_ui_token') : '';
    const tok = (window._mcpAuthToken || stored || '').trim();
    if (tok) hdrs['Authorization'] = 'Bearer ' + tok;
  } catch (_) {}
  return hdrs;
}
async function sendControl(payload) {
  try {
    const r = await fetch('/ui/control', { method:'POST', headers:uiAuthHeaders({'Content-Type':'application/json'}), credentials:'same-origin', body:JSON.stringify(payload) });
    if (!r.ok) {
      const errMsg = `HTTP ${r.status}`;
      const sseEl = document.getElementById('stSse');
      if (sseEl) sseEl.textContent = `Control error: ${errMsg}`;
      return { ok: false, error: errMsg };
    }
    const d = await r.json();
    updateStateUI(d.state, d.ttl_remaining_secs);
    if (d.quiet_mode != null) updateQuietUI(d.quiet_mode);
    if (d.takeover_auto_resume_ms != null) updateTakeoverUI(d.takeover_auto_resume_ms);
    if (d.steer_region !== undefined) updateFocusUI(d.steer_region);
    if (d.zero_retention != null) updatePrivacyUI(d.zero_retention);
    if (d.mic_active != null) updateMicUI(d.mic_active, d.mic_status);
    if (d.voice_fast_action_enabled != null) updateFastVoiceUI(d.voice_fast_action_enabled, d.voice_intents_executed, d.last_voice_intent);
    if (d.teach_mode != null) updateTeachUI(d.teach_mode);
    hydrateHudControls(d);
    if (d.safety_gate) updateSafetyGateUI(d.safety_gate);
    if (d.cursor_mode) document.getElementById('speedSel').value = d.cursor_mode;
    if (d.pending_steer_count != null) document.getElementById('steerBadge').textContent = `${d.pending_steer_count} queued`;
    if (d.action_result) document.getElementById('stSse').textContent = d.action_result.slice(0, 48);
    document.body.dataset.theme = d.theme; document.getElementById('themeSel').value = d.theme;
    return d;
  } catch (err) {
    const errMsg = String((err && err.message) || err || 'Network error');
    const sseEl = document.getElementById('stSse');
    if (sseEl) sseEl.textContent = `Control error: ${errMsg.slice(0, 34)}`;
    return { ok: false, error: errMsg };
  }
}
function updateQuietUI(q) { quietMode = !!q; const b = document.getElementById('quietBtn'); b.textContent = quietMode ? 'Quiet: ON' : 'Quiet: OFF'; b.className = quietMode ? 'resume' : ''; }
function updatePrivacyUI(z) { zeroRetention = !!z; const b = document.getElementById('privacyBtn'); b.textContent = zeroRetention ? 'Privacy: ON' : 'Privacy: OFF'; b.className = zeroRetention ? 'resume' : ''; }
function updatePrivacyShieldUI(ps) {
  if (!ps) return;
  const el = document.getElementById('privacyShieldPill');
  if (!el) return;
  const masked = ps.redacted_windows_total || 0;
  const gated = ps.outbound_comms_gated_total || 0;
  const app = ps.outbound_comms_approved_total || 0;
  const den = ps.outbound_comms_denied_total || 0;
  el.textContent = `Shield: ${masked} masked · ${gated} gated`;
  el.title = `On-Device Privacy Shield: ${ps.redacted_frames_total || 0} frames (${masked} windows) masked locally · ${gated} outbound comms gated (${app} approved, ${den} denied)`;
}
function updateMicUI(a, st) { micActive = !!a; const b = document.getElementById('micBtn'); b.textContent = micActive ? 'Mic: ON' : 'Mic: OFF'; b.className = micActive ? 'resume' : ''; if (st) b.title = `On-Device Streaming Mic (${st})`; }
function updateFastVoiceUI(en, cnt, last) { voiceFastAction = !!en; const b = document.getElementById('fastVoiceBtn'); if (!b) return; b.textContent = voiceFastAction ? `Fast Voice: ON (${cnt || 0})` : 'Fast Voice: OFF'; b.className = voiceFastAction ? 'resume' : ''; if (last) b.title = `Last fast voice intent: ${last}`; }
function updateTeachUI(en) { teachMode = !!en; const b = document.getElementById('teachBtn'); if (!b) return; b.textContent = teachMode ? 'Teach: ON' : 'Teach: OFF'; b.className = teachMode ? 'resume' : ''; }
function updateEfficiencyUI(eff) {
  if (!eff) return;
  const el = document.getElementById('efficiencyPill');
  if (!el) return;
  const saved = eff.local_actions_saved || 0;
  const toks = eff.estimated_tokens_saved || 0;
  const p50 = eff.p50_step_ms != null ? eff.p50_step_ms : (eff.median_step_ms || 0);
  const p95 = eff.p95_step_ms != null ? eff.p95_step_ms : p50;
  const idleS = eff.zero_token_idle_secs != null ? eff.zero_token_idle_secs : 0;
  el.textContent = `Local: 0-tok idle · ${saved} saved`;
  el.title = `Session Efficiency: ${eff.stream_diff_zero_token_ticks || 0} zero-tok ticks (${idleS}s idle), ${eff.stream_diff_cropped_frames || 0} crops, ${eff.prefetch_hits || 0} prefetch hits, ${eff.macro_local_steps || 0} macro steps (~${toks} tokens saved, p50 ${p50}ms / p95 ${p95}ms)`;
}
function hydrateHudControls(d) {
  if (!d) return;
  if (d.privacy_shield) updatePrivacyShieldUI(d.privacy_shield);
  if (d.efficiency) updateEfficiencyUI(d.efficiency);
  const vm = d.voice_mode || (d.voice_config && d.voice_config.mode);
  if (vm) { const el = document.getElementById('voiceModeSel'); if (el && document.activeElement !== el) el.value = vm; }
  const cp = d.caption_style && d.caption_style.preset;
  if (cp) { const el = document.getElementById('captionStyleSel'); if (el && document.activeElement !== el) el.value = cp; }
  const ca = d.coach_auto_advance != null ? d.coach_auto_advance : (d.teach_status && d.teach_status.coach_auto_advance);
  if (ca != null) {
    coachAutoAdvance = !!ca;
    const b = document.getElementById('coachAutoBtn');
    if (b) { b.textContent = coachAutoAdvance ? 'Coach Auto: ON' : 'Coach Auto: OFF'; b.className = coachAutoAdvance ? 'resume' : ''; }
  }
  if (d.speed_profile) {
    const sp = document.getElementById('speedProfileSel');
    if (sp && document.activeElement !== sp) sp.value = d.speed_profile;
  }
  const bi = document.getElementById('bargeInPill');
  if (bi && (d.voice_barge_in_brakes != null || d.voice_barge_in_steers != null || d.effective_velocity_ms != null)) {
    const br = d.voice_barge_in_brakes || 0;
    const stc = d.voice_barge_in_steers || 0;
    const vel = d.effective_velocity_ms != null ? ` · ${d.effective_velocity_ms}ms` : '';
    bi.textContent = `${br} brakes · ${stc} steers${vel}`;
  }
  if (d.batch_narrate != null) {
    batchNarrate = !!d.batch_narrate;
    const nb = document.getElementById('narrateBtn');
    if (nb) { nb.textContent = batchNarrate ? 'Narrate: ON' : 'Narrate: OFF'; nb.className = batchNarrate ? 'resume' : ''; }
  }
  if (Array.isArray(d.guardrail_rules)) {
    renderGuardrails(d.guardrail_rules);
  }
  if (d.pending_flight_plan !== undefined) {
    updateFlightPlanUI(d.pending_flight_plan);
  }
}
let lastGuardrailsJson = '';
let activeFlightPlanId = null;
let fpCountdownTimer = null;
let fpExpiresAtMs = 0;
let fpMeta = null;
function renderFlightPlanBannerTick() {
  const banner = document.getElementById('flightPlanBanner');
  const txt = document.getElementById('flightPlanText');
  if (!banner || !txt || !fpMeta) return;
  const remS = Math.max(0, Math.ceil((fpExpiresAtMs - Date.now()) / 1000));
  if (remS <= 0) {
    activeFlightPlanId = null;
    fpMeta = null;
    banner.style.display = 'none';
    if (fpCountdownTimer) { clearInterval(fpCountdownTimer); fpCountdownTimer = null; }
    return;
  }
  const gv = fpMeta.guardrail_verdicts_count ? ` · ${fpMeta.guardrail_verdicts_count} risk/guardrail note(s)` : '';
  txt.textContent = `${fpMeta.steps_count || 0} step(s), ~${fpMeta.estimated_ms || 0}ms${gv} (expires in ${remS}s)`;
  banner.style.display = 'flex';
}
function updateFlightPlanUI(fp) {
  const banner = document.getElementById('flightPlanBanner');
  const txt = document.getElementById('flightPlanText');
  if (!banner || !txt) return;
  if (fp && fp.plan_id) {
    activeFlightPlanId = fp.plan_id;
    fpMeta = fp;
    fpExpiresAtMs = fp.expires_at_ms ? Number(fp.expires_at_ms) : (Date.now() + Number(fp.remaining_ms || 0));
    renderFlightPlanBannerTick();
    if (!fpCountdownTimer) {
      fpCountdownTimer = setInterval(renderFlightPlanBannerTick, 1000);
    }
  } else {
    activeFlightPlanId = null;
    fpMeta = null;
    if (fpCountdownTimer) { clearInterval(fpCountdownTimer); fpCountdownTimer = null; }
    banner.style.display = 'none';
  }
}
function renderGuardrails(rules) {
  const n = rules.length;
  const btn = document.getElementById('guardrailsBtn');
  if (btn) btn.textContent = `Guardrails (${n})`;
  const cnt = document.getElementById('guardrailsCount');
  if (cnt) cnt.textContent = String(n);
  const list = document.getElementById('guardrailsList');
  if (!list) return;
  const serialized = JSON.stringify(rules);
  if (serialized === lastGuardrailsJson) return;
  lastGuardrailsJson = serialized;
  if (!n) {
    list.innerHTML = '<div style="opacity:0.7;">No active guardrail rules.</div>';
    return;
  }
  list.innerHTML = rules.map(r => {
    const deny = Array.isArray(r.deny_labels) && r.deny_labels.length ? ` · deny=[${r.deny_labels.join(', ')}]` : '';
    const conf = r.require_confirm ? ' · confirm=ON' : '';
    const sp = r.max_speed_profile ? ` · max=${r.max_speed_profile}` : '';
    const note = r.note ? ` · ${r.note}` : '';
    return `<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;padding:4px 8px;border:1px solid rgba(255,255,255,0.12);border-radius:8px;"><span><strong>${esc(r.id)}</strong> (${esc(r.scope)})${esc(conf)}${esc(deny)}${esc(sp)}${esc(note)}</span><button class="stop gr-del-btn" data-rule-id="${esc(r.id)}">Delete</button></div>`;
  }).join('');
}
function deleteGuardrail(id) {
  sendControl({action: 'guardrail_delete', guardrail_id: id});
}
const grListEl = document.getElementById('guardrailsList');
if (grListEl) grListEl.addEventListener('click', e => {
  const btn = e.target && e.target.closest ? e.target.closest('.gr-del-btn') : null;
  if (btn && btn.dataset && btn.dataset.ruleId) {
    deleteGuardrail(btn.dataset.ruleId);
  }
});
let safetyGateMode = 'off';
let safetyTickTimer = null;
let safetyTickDeadline = 0;
let safetyTickMeta = null;
function renderSafetyBannerTick() {
  const txt = document.getElementById('safetyBannerText');
  if (!txt || !safetyTickMeta || !pendingSafetyId) return;
  const rem = Math.max(0, (safetyTickDeadline - Date.now()) / 1000).toFixed(1);
  if (safetyTickMeta.mode === 'countdown') {
    txt.textContent = `${safetyTickMeta.action_kind} '${safetyTickMeta.label}' (${safetyTickMeta.reason}) · Auto-executing in ${rem}s · Move mouse / Esc to BRAKE`;
  } else {
    txt.textContent = `${safetyTickMeta.action_kind} '${safetyTickMeta.label}' (${safetyTickMeta.reason}) · ${rem}s left`;
  }
}
function updateSafetyGateUI(sg) {
  if (!sg) return;
  safetyGateEnabled = !!sg.enabled;
  safetyGateMode = sg.mode || (safetyGateEnabled ? 'confirm' : 'off');
  const b = document.getElementById('safetyGateBtn');
  if (b) {
    if (safetyGateMode === 'countdown') { b.textContent = `Safety: Brake (${Math.round((sg.countdown_ms || 2500)/100)/10}s)`; b.className = 'resume'; }
    else if (safetyGateEnabled) { b.textContent = 'Safety: Confirm'; b.className = 'resume'; }
    else { b.textContent = 'Safety: OFF'; b.className = ''; }
  }
  const ban = document.getElementById('safetyBanner');
  const title = document.getElementById('safetyBannerTitle');
  const txt = document.getElementById('safetyBannerText');
  const appBtn = document.getElementById('safetyApproveBtn');
  const canBtn = document.getElementById('safetyCancelBtn');
  if (ban && txt) {
    if (sg.pending) {
      pendingSafetyId = sg.pending.id;
      const isCountdown = sg.pending.mode === 'countdown';
      const remMs = Number(sg.pending.remaining_ms ?? sg.pending.timeout_ms ?? 3500);
      safetyTickDeadline = Date.now() + remMs;
      safetyTickMeta = sg.pending;
      if (isCountdown) {
        ban.style.borderColor = 'rgba(255,95,86,0.85)';
        ban.style.background = 'rgba(255,95,86,0.16)';
        if (title) { title.style.color = '#ff7b72'; title.textContent = 'Brake-Before-Impact (Auto-Executing): '; }
        if (appBtn) appBtn.textContent = 'Run Now';
        if (canBtn) canBtn.textContent = 'BRAKE';
      } else {
        ban.style.borderColor = 'rgba(255,212,112,0.65)';
        ban.style.background = 'rgba(255,212,112,0.14)';
        if (title) { title.style.color = 'var(--warn)'; title.textContent = 'SafetyGate Review: '; }
        if (appBtn) appBtn.textContent = 'Allow';
        if (canBtn) canBtn.textContent = 'Cancel';
      }
      renderSafetyBannerTick();
      if (!safetyTickTimer) {
        safetyTickTimer = setInterval(renderSafetyBannerTick, 100);
      }
      ban.style.display = 'flex';
    } else {
      pendingSafetyId = null;
      safetyTickMeta = null;
      if (safetyTickTimer) { clearInterval(safetyTickTimer); safetyTickTimer = null; }
      ban.style.display = 'none';
    }
  }
}
document.getElementById('closeTabsBtn').onclick = async () => { const d = await sendControl({action:'close_agent_tabs'}); if (d && d.action_result) document.getElementById('stSse').textContent = d.action_result.slice(0, 48); };
document.getElementById('undoBtn').onclick = async () => { const d = await sendControl({action:'undo_last'}); if (d && d.action_result) document.getElementById('stSse').textContent = d.action_result.slice(0, 48); };
async function refreshJournalTop() {
  try {
    const r = await fetch('/ui/journal', { headers: uiAuthHeaders(), credentials: 'same-origin' });
    if (!r.ok) return;
    const d = await r.json();
    const entries = Array.isArray(d.entries) ? d.entries : [];
    const lbl = document.getElementById('journalTopLabel');
    const btn = document.getElementById('journalRewindBtn');
    if (!lbl) return;
    if (entries.length > 0) {
      const top = entries[0];
      const ageS = Math.max(0, Math.round((Date.now() - (top.timestamp_ms || top.ts_ms || Date.now())) / 1000));
      const msBadge = top.elapsed_ms ? ` · ${top.elapsed_ms}ms` : '';
      const tileBadge = top.dirty_tiles ? ` · ${top.dirty_tiles} tiles` : '';
      const txt = `Rewind: ${top.tool || 'action'} (${ageS}s ago${msBadge}${tileBadge})`;
      lbl.textContent = txt;
      if (btn) btn.title = `${txt} — ${top.target_app || ''}`;
    } else {
      lbl.textContent = '';
    }
  } catch (_) {}
}
refreshJournalTop();
setInterval(refreshJournalTop, 5000);
document.getElementById('journalRewindBtn').onclick = async () => { const r = await fetch('/ui/journal/rewind', { method:'POST', headers: uiAuthHeaders(), credentials: 'same-origin' }); const d = await r.json().catch(() => ({})); const msg = d.result || d.error || ('HTTP ' + r.status); document.getElementById('stSse').textContent = String(msg).slice(0, 48); refreshJournalTop(); };
let takeoverAutoMs = 0;
function updateTakeoverUI(ms) { takeoverAutoMs = Number(ms) || 0; const b = document.getElementById('takeoverBtn'); if (!b) return; b.textContent = takeoverAutoMs > 0 ? `Takeover: ${takeoverAutoMs}ms` : 'Takeover: OFF'; b.className = takeoverAutoMs > 0 ? 'resume' : ''; }
document.getElementById('takeoverBtn').onclick = () => sendControl({action: 'set_takeover_mode', takeover_auto_resume_ms: takeoverAutoMs > 0 ? 0 : 2500});
function updateFocusUI(reg) {
  const clr = document.getElementById('clearFocusBtn');
  const pin = document.getElementById('pinFocusBtn');
  if (!clr || !pin) return;
  if (reg && Array.isArray(reg.rect) && reg.rect.length === 4) {
    clr.style.display = '';
    clr.textContent = `Clear Focus [${reg.rect.join(',')}]`;
    pin.className = 'resume';
  } else {
    clr.style.display = 'none';
    pin.className = '';
  }
}
document.getElementById('clearFocusBtn').onclick = () => sendControl({action: 'clear_steer_region'});
document.getElementById('pinFocusBtn').onclick = () => {
  const raw = window.prompt('Pin focus region as x,y,w,h (e.g. 100,120,640,400):', '100,120,640,400');
  if (!raw) return;
  const nums = raw.split(',').map(v => parseInt(v.trim(), 10));
  if (nums.length === 4 && nums.every(n => Number.isFinite(n))) {
    const note = window.prompt('Optional focus note for the agent:', '') || undefined;
    sendControl({steer_region: nums, steer_region_note: note, steer_region_ttl_ms: 60000});
  }
};
function updateVisionMetaUI(meta) {
  if (meta && (meta.logical_width || meta.latest_width)) {
    const sc = meta.latest_scale || 1.0;
    const lw = meta.logical_width || Math.round((meta.latest_width || 1440) / sc) || 1440;
    const lh = meta.logical_height || Math.round((meta.latest_height || 900) / sc) || 900;
    window._lastVisionMeta = {
      origin_x: meta.origin_x || 0,
      origin_y: meta.origin_y || 0,
      logical_width: lw,
      logical_height: lh,
    };
  }
  const el = document.getElementById('visionMetaBadge');
  if (!el || !meta) return;
  if (meta.privacy_blanked) { el.textContent = 'Feeder: PRIVACY BLANKED'; el.className = 'badge warn'; }
  else { el.textContent = `Feeder: ${meta.target_fps || 0} FPS (${meta.active_subscribers || 0} sub)`; el.className = (meta.target_fps || 0) > 0 ? 'badge running' : 'badge'; }
}
async function pollVisionMeta() {
  if (document.hidden) return;
  try { const r = await fetch('/ui/vision/meta', { headers: uiAuthHeaders(), credentials: 'same-origin' }); if (r.ok) updateVisionMetaUI(await r.json()); } catch (_) {}
}
pollVisionMeta();
window.addEventListener('resize', pollVisionMeta);
setInterval(pollVisionMeta, 5000);
document.getElementById('quietBtn').onclick = () => sendControl({quiet_mode: !quietMode});
document.getElementById('pauseBtn').onclick = () => sendControl({action: runState === 'paused' ? 'resume' : 'pause'});
document.getElementById('stopBtn').onclick = () => sendControl({action: runState === 'stopped' ? 'resume' : 'stop'});
document.getElementById('themeSel').onchange = e => sendControl({theme: e.target.value});
document.getElementById('speedSel').onchange = e => sendControl({cursor_mode: e.target.value});
document.getElementById('speedProfileSel').onchange = e => sendControl({action: 'speed_profile', speed_profile: e.target.value});
let batchNarrate = false;
document.getElementById('narrateBtn').onclick = () => sendControl({action: 'batch_narrate', batch_narrate: !batchNarrate});
const grBtnEl = document.getElementById('guardrailsBtn');
if (grBtnEl) grBtnEl.onclick = () => { const d = document.getElementById('guardrailsDrawer'); if (d) d.open = !d.open; };
const grAddEl = document.getElementById('grAddBtn');
if (grAddEl) grAddEl.onclick = async () => {
  const statusEl = document.getElementById('grStatus');
  const id = (document.getElementById('grIdIn').value || '').trim();
  const scope = (document.getElementById('grScopeIn').value || '*').trim();
  const denyRaw = (document.getElementById('grDenyIn').value || '').trim();
  const noteRaw = (document.getElementById('grNoteIn') ? document.getElementById('grNoteIn').value : '').trim();
  const deny_labels = denyRaw ? denyRaw.split(',').map(s => s.trim()).filter(Boolean) : [];
  const max_speed_profile = document.getElementById('grSpeedIn').value || null;
  const require_confirm = !!document.getElementById('grConfirmIn').checked;
  if (!id) {
    if (statusEl) statusEl.textContent = 'Rule ID is required (1..=64 chars).';
    return;
  }
  if (statusEl) statusEl.textContent = 'Saving guardrail...';
  const d = await sendControl({action: 'guardrail_set', guardrail_rule: {id, scope, require_confirm, deny_labels, max_speed_profile, note: noteRaw || null}});
  const resTxt = d && d.action_result ? String(d.action_result) : '';
  if (!d || d.ok === false || resTxt.startsWith('Guardrail error:')) {
    if (statusEl) statusEl.textContent = (d && d.error) ? `Guardrail error: ${d.error}` : (resTxt || 'Failed to save guardrail rule.');
    return;
  }
  if (statusEl) statusEl.textContent = resTxt || `Saved guardrail '${id}'.`;
  document.getElementById('grIdIn').value = '';
  document.getElementById('grDenyIn').value = '';
  if (document.getElementById('grNoteIn')) document.getElementById('grNoteIn').value = '';
};
const fpApproveEl = document.getElementById('fpApproveBtn');
if (fpApproveEl) fpApproveEl.onclick = () => sendControl({action: 'flight_plan_commit', plan_id: activeFlightPlanId});
const fpDismissEl = document.getElementById('fpDismissBtn');
if (fpDismissEl) fpDismissEl.onclick = () => sendControl({action: 'flight_plan_dismiss'});
document.getElementById('saveDvrMacroBtn').onclick = () => {
  const name = prompt('Save recent DVR timeline as Macro name:', 'dvr_workflow');
  if (name && name.trim()) sendControl({action: 'promote_dvr_macro', macro_name: name.trim(), limit: 16});
};
let coachAutoAdvance = true;
document.getElementById('micBtn').onclick = () => sendControl({action: 'mic_toggle'});
document.getElementById('voiceModeSel').onchange = e => sendControl({voice_mode: e.target.value});
document.getElementById('captionStyleSel').onchange = e => sendControl({action: 'set_caption_style', caption_preset: e.target.value});
document.getElementById('fastVoiceBtn').onclick = () => sendControl({action: 'voice_fast_action', voice_fast_action: !voiceFastAction});
document.getElementById('teachBtn').onclick = () => sendControl({action: 'teach_toggle', teach_mode: !teachMode});
document.getElementById('coachAutoBtn').onclick = () => {
  coachAutoAdvance = !coachAutoAdvance;
  const b = document.getElementById('coachAutoBtn');
  b.textContent = coachAutoAdvance ? 'Coach Auto: ON' : 'Coach Auto: OFF';
  fetch('/ui/teach', { method:'POST', headers: uiAuthHeaders({'Content-Type':'application/json'}), credentials: 'same-origin', body: JSON.stringify({action:'status', coach_auto_advance: coachAutoAdvance}) }).catch(()=>{});
};
function pollSessionStream() {
  const dr = document.getElementById('sessionDrawer');
  if (document.visibilityState !== 'visible' || !dr || !dr.open) return;
  fetch('/ui/session?limit=24', { headers: uiAuthHeaders(), credentials: 'same-origin' }).then(r => r.json()).then(d => {
    const entries = d.entries || [];
    document.getElementById('sessionCount').textContent = entries.length;
    const list = document.getElementById('sessionList');
    list.innerHTML = entries.map(e => `<div><span class="badge">${esc(e.modality)}</span> ${esc(e.text)}</div>`).join('') || '<div style="color:var(--muted)">No entries (zero-retention active or empty)</div>';
  }).catch(()=>{});
}
document.getElementById('sessionDrawer').addEventListener('toggle', pollSessionStream);
setInterval(pollSessionStream, 4000);
document.getElementById('safetyGateBtn').onclick = () => {
  const nextMode = safetyGateMode === 'off' ? 'confirm' : (safetyGateMode === 'confirm' ? 'countdown' : 'off');
  sendControl({action: 'safety_gate_toggle', safety_gate_mode: nextMode});
};
document.getElementById('safetyApproveBtn').onclick = () => sendControl({action: 'safety_approve', safety_gate_id: pendingSafetyId});
document.getElementById('safetyCancelBtn').onclick = () => sendControl({action: 'safety_cancel', safety_gate_id: pendingSafetyId});
document.getElementById('privacyBtn').onclick = () => sendControl({action: 'privacy', zero_retention: !zeroRetention});
document.getElementById('wipeBtn').onclick = () => sendControl({action: 'wipe_memory'});
async function submitSteer() {
  const inp = document.getElementById('steerInput');
  const txt = inp.value.trim();
  if (!txt) return;
  await sendControl({steer: txt});
  inp.value = '';
}
document.getElementById('steerBtn').onclick = submitSteer;
document.getElementById('steerInput').addEventListener('keydown', e => { if (e.key === 'Enter') submitSteer(); });
async function submitVoiceTest() {
  const inp = document.getElementById('voiceInput');
  const txt = inp.value.trim();
  if (!txt) return;
  const r = await fetch('/ui/voice', { method:'POST', headers: uiAuthHeaders({'Content-Type':'application/json'}), credentials: 'same-origin', body:JSON.stringify({kind:'final', text: txt}) });
  if (r.ok) {
    const d = await r.json();
    document.getElementById('stSse').textContent = `Voice: ${d.action} (${d.latency_us}us)`;
    inp.value = '';
  }
}
document.getElementById('voiceBtn').onclick = submitVoiceTest;
document.getElementById('voiceInput').addEventListener('keydown', e => { if (e.key === 'Enter') submitVoiceTest(); });
document.getElementById('q').oninput = render; document.getElementById('statusF').onchange = render;
fetch('/ui/history', { headers: uiAuthHeaders(), credentials: 'same-origin' }).then(r => r.json()).then(d => {
  document.getElementById('comp').textContent = d.computer || 'Host';
  document.getElementById('osTag').textContent = d.os || '-';
  updateStateUI(d.state || 'running', d.ttl_remaining_secs);
  document.body.dataset.theme = d.theme || 'halftone'; document.getElementById('themeSel').value = d.theme || 'halftone';
  if (d.disk && d.disk.avail_gib != null) {
    document.getElementById('stDisk').textContent = `${d.disk.avail_gib} GiB (${d.disk.free_pct}%)`;
    if (d.disk.low) document.getElementById('diskCard').classList.add('warn');
  }
  if (d.presence) {
    document.getElementById('stPres').textContent = d.quiet_mode ? 'Quiet Mode' : (d.presence.user_busy ? 'Simultaneous (User Active)' : 'Simultaneous (Idle)');
    updateQuietUI(d.quiet_mode);
  }
  if (d.cursor_mode) document.getElementById('speedSel').value = d.cursor_mode;
  if (d.zero_retention != null) updatePrivacyUI(d.zero_retention);
  if (d.mic_active != null) updateMicUI(d.mic_active, d.mic_status);
  if (d.voice_fast_action_enabled != null) updateFastVoiceUI(d.voice_fast_action_enabled, d.voice_intents_executed, d.last_voice_intent);
  if (d.teach_mode != null) updateTeachUI(d.teach_mode);
  hydrateHudControls(d);
  if (d.safety_gate) updateSafetyGateUI(d.safety_gate);
  if (d.takeover_auto_resume_ms != null) updateTakeoverUI(d.takeover_auto_resume_ms);
  if (d.steer_region !== undefined) updateFocusUI(d.steer_region);
  if (d.vision_meta) updateVisionMetaUI(d.vision_meta);
  if (d.pending_steer_count != null) document.getElementById('steerBadge').textContent = `${d.pending_steer_count} queued`;
  items = d.items || []; render();
});
const _evTok = (window._mcpAuthToken || sessionStorage.getItem('mcp_ui_token') || '').trim();
const es = new EventSource(_evTok ? ('/ui/events?token=' + encodeURIComponent(_evTok)) : '/ui/events');
es.onopen = () => { document.getElementById('stSse').textContent = 'Live'; };
es.onerror = () => { document.getElementById('stSse').textContent = 'Reconnecting'; };
let newestId = 0;
function pulsePaw() { const p = document.querySelector('.paw'); if (!p) return; p.classList.remove('pop'); void p.offsetWidth; p.classList.add('pop'); }
es.addEventListener('action', ev => { try { const it = JSON.parse(ev.data); newestId = it.id || 0; items.unshift(it); if (items.length > 300) items.pop(); pulsePaw(); render(); } catch (_) {} });
es.addEventListener('metrics', ev => {
  try {
    const m = JSON.parse(ev.data);
    if (m.disk && m.disk.avail_gib != null) document.getElementById('stDisk').textContent = `${m.disk.avail_gib} GiB (${m.disk.free_pct}%)`;
    if (m.cdp_pool) {
      const tot = (m.cdp_pool.hits || 0) + (m.cdp_pool.misses || 0);
      const pct = tot ? Math.round((m.cdp_pool.hits * 100) / tot) : 0;
      document.getElementById('stPool').textContent = `${m.cdp_pool.open} open (${pct}% hit)`;
    }
    if (m.fleet && Array.isArray(m.fleet.nodes)) {
      const on = m.fleet.nodes.filter(n => n.status === 'online').length;
      const ho = m.last_fleet_handoff && m.last_fleet_handoff.target_computer ? ` · handoff->${m.last_fleet_handoff.target_computer}` : '';
      document.getElementById('stFleet').textContent = `${on}/${m.fleet.nodes.length} online${ho}`;
    }
    const openTabs = m.agent_opened_tabs != null ? m.agent_opened_tabs : m.agent_tabs;
    if (openTabs != null) {
      document.getElementById('closeTabsBtn').textContent = `Close Agent Tabs (${openTabs})`;
    }
    if (m.state) updateStateUI(m.state, m.ttl_remaining_secs);
    if (m.cursor_mode) document.getElementById('speedSel').value = m.cursor_mode;
    if (m.zero_retention != null) updatePrivacyUI(m.zero_retention);
    if (m.mic_active != null) updateMicUI(m.mic_active, m.mic_status);
    if (m.voice_fast_action_enabled != null) updateFastVoiceUI(m.voice_fast_action_enabled, m.voice_intents_executed, m.last_voice_intent);
    if (m.teach_mode != null) updateTeachUI(m.teach_mode);
    hydrateHudControls(m);
    if (m.safety_gate) updateSafetyGateUI(m.safety_gate);
    if (m.pending_steer_count != null) document.getElementById('steerBadge').textContent = `${m.pending_steer_count} queued`;
    if (Array.isArray(m.active_recalls)) {
      const rp = document.getElementById('recallPill');
      const rd = document.getElementById('recallDrawer');
      if (rp) rp.textContent = `${m.active_recalls.length} recalls`;
      if (rd) {
        rd.innerHTML = m.active_recalls.length
          ? m.active_recalls.map(r => `<div style="margin-bottom:4px;"><strong style="color:var(--accent);">${esc(r.key)}</strong>: ${esc(r.summary)}</div>`).join('')
          : 'No active SiteMemory recalls yet.';
      }
    }
  } catch (_) {}
});
let streamLive = true;
let streamWs = null;
const stBtn = document.getElementById('streamToggleBtn');
const imgEl = document.getElementById('liveStream');
const canvasEl = document.getElementById('streamCanvas');
const stBadge = document.getElementById('streamStatus');
function connectStreamWs() {
  if (!streamLive || !canvasEl || !('WebSocket' in window)) return;
  try {
    const proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
    streamWs = new WebSocket(proto + location.host + '/ui/ws');
    streamWs.binaryType = 'arraybuffer';
    streamWs.onopen = () => {
      if (imgEl) { imgEl.src = ''; imgEl.style.display = 'none'; }
      canvasEl.style.display = 'block';
      if (stBadge) { stBadge.textContent = 'WS DELTA'; stBadge.className = 'badge running'; }
    };
    let decodeChain = Promise.resolve();
    let pendingFrames = 0;
    let lastSeq = 0;
    let maxEnqueuedSeq = 0;
    streamWs.onmessage = (ev) => {
      const buf = new Uint8Array(ev.data);
      if (buf.length < 10) return;
      const hdr = new DataView(buf.buffer, buf.byteOffset, 10);
      const kind = buf[0], flags = buf[1], seq = hdr.getUint32(6, true);
      const isRedacted = (flags & 1) !== 0;
      if (kind === 2 && !isRedacted && pendingFrames > 2) return;
      if (!isRedacted && seq > 0 && seq <= maxEnqueuedSeq) return;
      if (isRedacted) { maxEnqueuedSeq = 0; } else if (seq > maxEnqueuedSeq) { maxEnqueuedSeq = seq; }
      pendingFrames++;
      decodeChain = decodeChain.then(async () => {
        try {
          if (!isRedacted && seq > 0 && seq <= lastSeq) return;
          const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
          const ctx = canvasEl.getContext('2d');
          if (!ctx) return;
          if (kind === 1 && buf.length > 10) {
            const w = dv.getUint16(2, true), h = dv.getUint16(4, true);
            if (canvasEl.width !== w || canvasEl.height !== h) { canvasEl.width = w; canvasEl.height = h; }
            const bmp = await createImageBitmap(new Blob([buf.subarray(10)], { type: 'image/jpeg' }));
            ctx.drawImage(bmp, 0, 0, w, h); bmp.close();
          } else if (kind === 2 && buf.length >= 11) {
            const pw = dv.getUint16(2, true), ph = dv.getUint16(4, true), count = buf[10];
            if (canvasEl.width !== pw || canvasEl.height !== ph) { canvasEl.width = pw; canvasEl.height = ph; }
            let off = 11;
            for (let i = 0; i < count && off + 10 <= buf.length; i++) {
              const tx = buf[off], ty = buf[off + 1];
              const tw = dv.getUint16(off + 2, true), th = dv.getUint16(off + 4, true);
              const jlen = dv.getUint32(off + 6, true); off += 10;
              if (off + jlen > buf.length) break;
              const bmp = await createImageBitmap(new Blob([buf.subarray(off, off + jlen)], { type: 'image/jpeg' }));
              const dx = Math.floor((tx * pw) / 16), dy = Math.floor((ty * ph) / 16);
              ctx.drawImage(bmp, dx, dy, tw, th);
              bmp.close(); off += jlen;
            }
          }
          lastSeq = isRedacted ? 0 : (seq > 0 ? seq : lastSeq);
        } finally {
          pendingFrames = Math.max(0, pendingFrames - 1);
        }
      }).catch(() => {});
    };
    streamWs.onerror = () => { if (streamWs) streamWs.close(); };
    streamWs.onclose = () => {
      streamWs = null;
      if (streamLive && imgEl && canvasEl) {
        canvasEl.style.display = 'none';
        imgEl.style.display = 'block';
        imgEl.src = '/ui/stream?t=' + Date.now();
        if (stBadge) { stBadge.textContent = 'LIVE MJPEG'; stBadge.className = 'badge running'; }
      }
    };
  } catch (_) {}
}
connectStreamWs();
if (stBtn && imgEl) {
  stBtn.onclick = () => {
    streamLive = !streamLive;
    if (!streamLive) {
      if (streamWs) { streamWs.close(); streamWs = null; }
      imgEl.src = '';
    } else {
      connectStreamWs();
    }
    stBtn.textContent = streamLive ? 'Pause Preview' : 'Resume Preview';
    if (stBadge) { stBadge.textContent = streamLive ? 'LIVE' : 'PAUSED'; stBadge.className = 'badge ' + (streamLive ? 'running' : 'paused'); }
  };
}
const recallPill = document.getElementById('recallPill');
const recallDrawer = document.getElementById('recallDrawer');
if (recallPill && recallDrawer) {
  recallPill.onclick = () => { recallDrawer.style.display = recallDrawer.style.display === 'none' ? 'block' : 'none'; };
}
function pulseStreamOverlay(toolName) {
  const c = document.getElementById('streamOverlay');
  if (!c) return;
  c.width = c.clientWidth || 640; c.height = c.clientHeight || 360;
  const ctx = c.getContext('2d'); if (!ctx) return;
  ctx.clearRect(0, 0, c.width, c.height);
  ctx.strokeStyle = 'rgba(198,132,255,0.85)'; ctx.lineWidth = 2;
  ctx.strokeRect(4, 4, c.width - 8, c.height - 8);
  ctx.fillStyle = 'rgba(15,14,22,0.78)'; ctx.fillRect(10, 10, 160, 22);
  ctx.fillStyle = '#4cf5a8'; ctx.font = '12px ui-monospace, monospace';
  ctx.fillText(String(toolName || 'action').slice(0, 22), 16, 25);
  setTimeout(() => ctx.clearRect(0, 0, c.width, c.height), 900);
}
es.addEventListener('action', ev => { try { const it = JSON.parse(ev.data); pulseStreamOverlay(it.tool); } catch (_) {} });
// [W30-03] / [W32-01] / [W32-02] / [W32-03] Authenticated Export Audit + Fixed Pin Target + Undo Batch
(() => {
  const undoBatchBtn = document.getElementById('undoBatchBtn');
  if (undoBatchBtn) {
    undoBatchBtn.addEventListener('click', () => {
      sendControl({ action: 'rollback_last', scope: 'last_batch', steps: 3 });
    });
  }
  const expBtn = document.getElementById('exportAuditBtn');
  if (expBtn) {
    expBtn.addEventListener('click', async () => {
      try {
        const resp = await fetch('/ui/privacy-audit?download=1', { headers: uiAuthHeaders(), credentials: 'same-origin' });
        if (!resp.ok) {
          const stEl = document.getElementById('stSse');
          if (stEl) stEl.textContent = 'Export failed (HTTP ' + resp.status + ')';
          return;
        }
        const blob = await resp.blob();
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = 'privacy-audit-receipt.json';
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      } catch (_) {}
    });
  }
  const pinBtn = document.getElementById('pinTargetBtn');
  const overlayEl = document.getElementById('streamOverlay');
  let pinMode = false;
  let dragStart = null;
  const clearOverlayBox = () => {
    if (!overlayEl) return;
    const ctx = overlayEl.getContext('2d');
    if (ctx) ctx.clearRect(0, 0, overlayEl.width, overlayEl.height);
  };
  const drawOverlayBox = (x0, y0, x1, y1, r) => {
    if (!overlayEl) return;
    const ow = Math.max(1, Math.round(r.width));
    const oh = Math.max(1, Math.round(r.height));
    if (overlayEl.width !== ow || overlayEl.height !== oh) {
      overlayEl.width = ow;
      overlayEl.height = oh;
    }
    const ctx = overlayEl.getContext('2d');
    if (!ctx) return;
    ctx.clearRect(0, 0, ow, oh);
    ctx.save();
    ctx.strokeStyle = '#38bdf8';
    ctx.lineWidth = 2;
    ctx.setLineDash([6, 4]);
    ctx.fillStyle = 'rgba(56, 189, 248, 0.14)';
    const bx = Math.min(x0, x1);
    const by = Math.min(y0, y1);
    const bw = Math.abs(x1 - x0);
    const bh = Math.abs(y1 - y0);
    ctx.fillRect(bx, by, bw, bh);
    ctx.strokeRect(bx, by, bw, bh);
    ctx.restore();
  };
  const getContainedRect = (el, r) => {
    const meta = window._lastVisionMeta || { origin_x: 0, origin_y: 0, logical_width: 1440, logical_height: 900 };
    const natW = (el.tagName === 'IMG' ? el.naturalWidth : el.width) || meta.logical_width || 1440;
    const natH = (el.tagName === 'IMG' ? el.naturalHeight : el.height) || meta.logical_height || 900;
    const elemRatio = (r.width || 1) / (r.height || 1);
    const natRatio = natW / Math.max(1, natH);
    let drawW = r.width || 1;
    let drawH = r.height || 1;
    let offX = 0;
    let offY = 0;
    if (natRatio > elemRatio) {
      drawH = drawW / natRatio;
      offY = (r.height - drawH) * 0.5;
    } else {
      drawW = drawH * natRatio;
      offX = (r.width - drawW) * 0.5;
    }
    return { offX, offY, drawW: Math.max(1, drawW), drawH: Math.max(1, drawH), meta };
  };
  if (pinBtn) {
    pinBtn.addEventListener('click', () => {
      pinMode = !pinMode;
      pinBtn.textContent = pinMode ? 'Pin Target: ON' : 'Pin Target: OFF';
      pinBtn.classList.toggle('active', pinMode);
      if (pinMode) pollVisionMeta();
      else { dragStart = null; clearOverlayBox(); }
    });
  }
  const attachPointer = (el) => {
    if (!el) return;
    el.addEventListener('pointerdown', (ev) => {
      if (!pinMode) return;
      ev.preventDefault();
      try { el.setPointerCapture(ev.pointerId); } catch (_) {}
      const r = el.getBoundingClientRect();
      dragStart = { x: ev.clientX - r.left, y: ev.clientY - r.top, rect: r };
    });
    el.addEventListener('pointermove', (ev) => {
      if (!pinMode || !dragStart) return;
      ev.preventDefault();
      const r = el.getBoundingClientRect();
      drawOverlayBox(dragStart.x, dragStart.y, ev.clientX - r.left, ev.clientY - r.top, r);
    });
    el.addEventListener('pointercancel', (ev) => {
      try { if (el.hasPointerCapture && el.hasPointerCapture(ev.pointerId)) el.releasePointerCapture(ev.pointerId); } catch (_) {}
      dragStart = null;
      clearOverlayBox();
    });
    el.addEventListener('pointerup', (ev) => {
      if (!pinMode || !dragStart) return;
      ev.preventDefault();
      try { if (el.hasPointerCapture && el.hasPointerCapture(ev.pointerId)) el.releasePointerCapture(ev.pointerId); } catch (_) {}
      const r = el.getBoundingClientRect();
      const ex = ev.clientX - r.left;
      const ey = ev.clientY - r.top;
      const { offX, offY, drawW, drawH, meta } = getContainedRect(el, r);
      const u0 = Math.max(0, Math.min(1, (Math.min(dragStart.x, ex) - offX) / drawW));
      const v0 = Math.max(0, Math.min(1, (Math.min(dragStart.y, ey) - offY) / drawH));
      const u1 = Math.max(0, Math.min(1, (Math.max(dragStart.x, ex) - offX) / drawW));
      const v1 = Math.max(0, Math.min(1, (Math.max(dragStart.y, ey) - offY) / drawH));
      const ox = meta.origin_x || 0;
      const oy = meta.origin_y || 0;
      const sw = meta.logical_width || 1440;
      const sh = meta.logical_height || 900;
      const x0 = Math.round(ox + u0 * sw);
      const y0 = Math.round(oy + v0 * sh);
      const rw = Math.max(24, Math.round((u1 - u0) * sw));
      const rh = Math.max(24, Math.round((v1 - v0) * sh));
      dragStart = null;
      clearOverlayBox();
      sendControl({ steer_region: [x0, y0, rw, rh], steer_region_note: 'Pinned via HUD', steer_region_ttl_ms: 60000, pin_only: true }).catch(() => {});
      pinMode = false;
      if (pinBtn) { pinBtn.textContent = 'Pin Target: OFF'; pinBtn.classList.remove('active'); }
    });
  };
  attachPointer(document.getElementById('streamCanvas'));
  attachPointer(document.getElementById('liveStream'));
})();
</script>
</body>
</html>
"#;

/// The dashboard shows what the agent typed and can pause/stop it, so it is only served to the
/// machine itself: loopback peer, loopback Host header, and no reverse-proxy (Tailscale/Funnel) headers.
pub async fn local_only(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let hd = req.headers();
    let host = hd.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host_name = host.rsplit_once(':').map(|(h, p)| if p.chars().all(|c| c.is_ascii_digit()) { h } else { host }).unwrap_or(host);
    let host_ok = matches!(host_name, "localhost" | "127.0.0.1" | "[::1]");
    let proxied = ["x-forwarded-for", "x-forwarded-host", "forwarded", "tailscale-user-login", "tailscale-funnel-request", "cf-connecting-ip"].iter().any(|h| hd.contains_key(*h));
    if !peer.ip().is_loopback() || !host_ok || proxied {
        return (
            StatusCode::FORBIDDEN,
            [(header::CACHE_CONTROL, "no-store")],
            "the /ui dashboard is only available on this computer (http://127.0.0.1:<port>/ui)",
        )
            .into_response();
    }
    // Enforce CSRF Origin guard for mutating methods BEFORE Axum runs body/Json<T> extractors
    // so cross-origin POSTs with empty or malformed JSON still fail closed with 403, not 422/400.
    if !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) {
        if let Some(orig) = hd.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            if !is_origin_allowed_str(orig, None) {
                return (
                    StatusCode::FORBIDDEN,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({"error": "Cross-origin request blocked by CSRF guard"})),
                )
                    .into_response();
            }
        }
    }
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| header::HeaderValue::from_static("no-store"));
    resp
}


/// `[W39-02]` Adaptive 2-30fps live desktop MJPEG video stream (`GET /ui/vision/stream`)
/// backed directly by `VisionRing` (ScreenCaptureKit on macOS / DXGI on Windows) with 0ms wake.
pub async fn vision_mjpeg_stream(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let Some(_guard) = StreamViewerGuard::try_acquire_mjpeg() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"ok": false, "error": "Too many concurrent video stream viewers"})),
        )
            .into_response();
    };
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, Infallible>>(8);
    tokio::spawn(async move {
        let _viewer = _guard;
        let ring = crate::vision_ring::global_ring();
        let _demand = ring.acquire_demand();
        ring.touch_activity();
        let mut last_seq = 0u64;
        loop {
            if tx.is_closed() {
                break;
            }
            if crate::privacy::global().check_frontmost_sensitive().is_some() {
                tokio::time::sleep(Duration::from_millis(120)).await;
                continue;
            }
            ring.touch_activity();
            if let Some((meta, arc)) = ring.latest_arc_if_fresh(1000) {
                if meta.seq != last_seq {
                    last_seq = meta.seq;
                    #[cfg(target_os = "macos")]
                    let jpg_opt = crate::mac::ffi::encode_bgra_to_jpeg(
                        arc.as_slice(),
                        meta.width,
                        meta.height,
                        meta.width.min(1280),
                        0.72,
                    );
                    #[cfg(not(target_os = "macos"))]
                    let jpg_opt: Option<Vec<u8>> = {
                        let _ = &arc;
                        None
                    };
                    if let Some(jpg) = jpg_opt {
                        let mut part = Vec::with_capacity(jpg.len() + 96);
                        part.extend_from_slice(
                            format!(
                                "--wmcpframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nX-Seq: {}\r\n\r\n",
                                jpg.len(),
                                meta.seq
                            )
                            .as_bytes(),
                        );
                        part.extend_from_slice(&jpg);
                        part.extend_from_slice(b"\r\n");
                        if tx.send(Ok(axum::body::Bytes::from(part))).await.is_err() {
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
    });
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "multipart/x-mixed-replace; boundary=wmcpframe"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        axum::body::Body::from_stream(BytesStream(rx)),
    )
        .into_response()
}

/// `[W39-02]` Continuous live desktop video & frame-diff WebSocket (`GET /ws/live`)
/// delivering adaptive 2-30fps VisionRing keyframes + dirty-tile metadata for streaming multimodal models.
pub async fn ws_live_video_stream(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_ui_auth(&st, &headers, addr, false) {
        return resp;
    }
    let Some(guard) = StreamViewerGuard::try_acquire_ws() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"ok": false, "error": "Too many concurrent /ws/live viewers"})),
        )
            .into_response();
    };
    ws.on_upgrade(move |mut socket| async move {
        let _viewer = guard;
        let ring = crate::vision_ring::global_ring();
        let _demand = ring.acquire_demand();
        ring.touch_activity();
        let hello = json!({
            "type": "live_stream_ready",
            "version": env!("CARGO_PKG_VERSION"),
            "feeder": ring.feeder_status(),
            "adaptive_fps": [2, 30],
        });
        if socket.send(Message::Text(hello.to_string().into())).await.is_err() {
            return;
        }
        let mut last_seq = 0u64;
        loop {
            if crate::privacy::global().check_frontmost_sensitive().is_some() {
                tokio::time::sleep(Duration::from_millis(120)).await;
                continue;
            }
            ring.touch_activity();
            if let Some((meta, arc)) = ring.latest_arc_if_fresh(1000) {
                if meta.seq != last_seq {
                    last_seq = meta.seq;
                    #[cfg(target_os = "macos")]
                    let jpg_opt = crate::mac::ffi::encode_bgra_to_jpeg(
                        arc.as_slice(),
                        meta.width,
                        meta.height,
                        meta.width.min(1280),
                        0.72,
                    );
                    #[cfg(not(target_os = "macos"))]
                    let jpg_opt: Option<Vec<u8>> = {
                        let _ = &arc;
                        None
                    };
                    if let Some(jpg) = jpg_opt {
                        use base64::Engine as _;
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpg);
                        let dirty = meta.diff_from_prev.as_ref().map(|d| d.changed_pixels).unwrap_or(0);
                        let frame_msg = json!({
                            "type": "video_frame",
                            "seq": meta.seq,
                            "ts_ms": meta.timestamp_ms,
                            "width": meta.width,
                            "height": meta.height,
                            "dirty_tiles": dirty,
                            "mime": "image/jpeg",
                            "data_b64": b64,
                        });
                        if socket.send(Message::Text(frame_msg.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            tokio::select! {
                incoming = socket.recv() => {
                    match incoming {
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Ok(Message::Ping(p))) => {
                            let _ = socket.send(Message::Pong(p)).await;
                        }
                        _ => {}
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(33)) => {}
            }
        }
    })
}

/// Cross-platform read-only client-parity conformance emitter (`--emit-conformance-report`).
/// Exercises the REAL compiled `tools_list()`, REAL Axum `local_only` CSRF + `Cache-Control: no-store`
/// + `LocalModelsWarmReq` `deny_unknown_fields` router over ephemeral loopback `127.0.0.1:0`,
/// REAL `live_stream::provider_blueprints`, REAL `zero_gap` voice/popup aborts, REAL
/// `ExactFrameGroundCache` privacy-wipe flush, and REAL `LookaheadWarmer` privacy-wipe flush.
/// Safe on headless macOS, Windows, and Linux CI runners with zero GUI or GPU dependencies.
pub async fn emit_conformance_report_json() -> serde_json::Value {
    use axum::routing::{get, post};

    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };

    // 1. Live MCP tool surface (exact same list served by --stdio and /mcp tools/list)
    let tlist = crate::mcp::tools_list();
    let tools_arr = tlist["tools"].as_array().cloned().unwrap_or_default();
    let desktop_tools: Vec<String> = tools_arr
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();
    let missing_annotations = tools_arr
        .iter()
        .filter(|t| t.get("annotations").is_none())
        .count();

    // 2. Live ephemeral loopback Axum router testing real local_only middleware & JSON extractor
    async fn ok_health() -> (StatusCode, &'static str) {
        (StatusCode::OK, "ok")
    }
    async fn unauth_hub() -> StatusCode {
        StatusCode::UNAUTHORIZED
    }
    async fn ok_ui_get() -> StatusCode {
        StatusCode::OK
    }
    async fn ok_warm(Json(_req): Json<LocalModelsWarmReq>) -> StatusCode {
        StatusCode::OK
    }
    async fn ok_wipe() -> StatusCode {
        StatusCode::OK
    }

    let app = axum::Router::new()
        .route("/health", get(ok_health))
        .route("/hub/status", get(unauth_hub))
        .merge(
            axum::Router::new()
                .route("/ui/diagnostics", get(ok_ui_get))
                .route("/ui/local-models/warm", post(ok_warm))
                .route("/ui/privacy-wipe", post(ok_wipe))
                .layer(axum::middleware::from_fn(local_only)),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral conformance loopback");
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let same_origin = format!("http://127.0.0.1:{port}");

    let health_status = client
        .get(format!("{base}/health"))
        .send()
        .await
        .map(|r| r.status().as_u16())
        .unwrap_or(0);
    let hub_status_unauth = client
        .get(format!("{base}/hub/status"))
        .send()
        .await
        .map(|r| r.status().as_u16())
        .unwrap_or(0);

    async fn probe_vec(
        client: &reqwest::Client,
        method: &str,
        url: String,
        hdrs: &[(&str, &str)],
        body: &'static str,
    ) -> serde_json::Value {
        let mut rb = match method {
            "POST" => client.post(url).body(body),
            _ => client.get(url),
        };
        for (k, v) in hdrs {
            rb = rb.header(*k, *v);
        }
        match rb.send().await {
            Ok(resp) => {
                let st = resp.status().as_u16();
                let cc = resp
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                json!({"status": st, "cache_control": cc})
            }
            Err(_) => json!({"status": 0, "cache_control": ""}),
        }
    }

    let sec_01 = probe_vec(
        &client,
        "POST",
        format!("{base}/ui/local-models/warm"),
        &[("Origin", "https://evil.example"), ("Content-Type", "application/json")],
        r#"{"unknown_field":true}"#,
    )
    .await;
    let sec_02 = probe_vec(
        &client,
        "POST",
        format!("{base}/ui/local-models/warm"),
        &[("Origin", "https://evil.example"), ("Content-Type", "application/json")],
        "{bad-json",
    )
    .await;
    let sec_03 = probe_vec(
        &client,
        "POST",
        format!("{base}/ui/privacy-wipe"),
        &[("Origin", "null"), ("Content-Type", "application/json")],
        "{}",
    )
    .await;
    let sec_04 = probe_vec(
        &client,
        "GET",
        format!("{base}/ui/diagnostics"),
        &[("X-Forwarded-For", "203.0.113.10")],
        "",
    )
    .await;
    let sec_05 = probe_vec(
        &client,
        "POST",
        format!("{base}/ui/local-models/warm"),
        &[("Origin", same_origin.as_str()), ("Content-Type", "application/json")],
        r#"{"bogus_key":1}"#,
    )
    .await;
    let sec_06 = probe_vec(
        &client,
        "POST",
        format!("{base}/ui/local-models/warm"),
        &[("Origin", same_origin.as_str()), ("Content-Type", "application/json")],
        "{malformed-json",
    )
    .await;
    srv.abort();

    // 3. Live wire setup payloads (zero invalid "route" keys on Gemini Live & OpenAI Realtime)
    let bps = crate::pilot::live_stream::provider_blueprints(crate::pilot::eagerness::Eagerness::High);
    let gemini_live = bps.first().cloned().unwrap_or_else(|| json!({}));
    let openai_realtime = bps.get(1).cloned().unwrap_or_else(|| json!({}));

    // 4. Live timed zero-gap voice barge-in + popup hijack + privacy wipe checks
    let zg = crate::pilot::zero_gap::run_zero_gap_selfcheck();
    let fence_ns = zg["fence_ns_per_check"].as_f64().unwrap_or(9999.0);

    crate::pilot::zero_gap::clear_voice_barge_in_fence();
    let t_voice = std::time::Instant::now();
    let _ = crate::pilot::zero_gap::trip_voice_barge_in_fence("conformance_probe");
    let voice_blocked = crate::pilot::zero_gap::pre_step_batch_gate(
        "Click",
        &json!({"text": "Next"}),
        None,
        Some("Safari"),
        Some("Safari"),
        false,
    )
    .is_err();
    let voice_abort_ms = (t_voice.elapsed().as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0;
    crate::pilot::zero_gap::clear_voice_barge_in_fence();

    let t_popup = std::time::Instant::now();
    let popup_blocked = crate::pilot::zero_gap::pre_step_batch_gate(
        "Click",
        &json!({"text": "Continue"}),
        None,
        Some("Safari"),
        Some("UnexpectedModalApp"),
        false,
    )
    .is_err();
    let popup_abort_ms = (t_popup.elapsed().as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0;

    // Populate & flush ExactFrameGroundCache and LookaheadWarmer to prove 0 retained entries
    if let Ok(mut gc) = crate::pilot::ground_cache::global_exact_ground_cache().lock() {
        let k = crate::pilot::ground_cache::ExactGroundKey::from_image_bytes(
            b"conformance-probe-png",
            "continue",
            "conformance-pair",
            1,
            0,
        );
        gc.record(k, r#"{"x":500,"y":500}"#.to_string());
    }
    let _ = crate::pilot::ground_cache::privacy_wipe_global_ground_cache();
    let gc_after = crate::pilot::ground_cache::ground_cache_status_json()["entries"]
        .as_u64()
        .unwrap_or(1);

    if let Ok(mut lw) = crate::pilot::lookahead_warmer::global_lookahead_warmer().lock() {
        let _ = lw.schedule(
            "conformance_next",
            crate::pilot::lookahead_warmer::LookaheadKind::WarmLocalModelAsync,
            1,
            100,
            false,
        );
    }
    let _ = crate::pilot::lookahead_warmer::privacy_wipe_global_lookahead();
    let lw_after = crate::pilot::lookahead_warmer::lookahead_warmer_status_json()["active_count"]
        .as_u64()
        .unwrap_or(1);
    let llama_after = {
        let st = crate::pilot::local_models::warm_supervisor_status_json();
        u64::from(st.get("running").and_then(|v| v.as_bool()).unwrap_or(false))
    };

    json!({
        "platform": platform,
        "version": env!("CARGO_PKG_VERSION"),
        "desktop_tools": desktop_tools,
        "missing_annotations": missing_annotations,
        "http_security": {
            "health_status": health_status,
            "hub_status_unauth": hub_status_unauth,
            "vectors": {
                "SEC-HTTP-01": sec_01,
                "SEC-HTTP-02": sec_02,
                "SEC-HTTP-03": sec_03,
                "SEC-HTTP-04": sec_04,
                "SEC-HTTP-05": sec_05,
                "SEC-HTTP-06": sec_06,
            }
        },
        "cloud_wire_setup": {
            "gemini_live": gemini_live,
            "openai_realtime": openai_realtime,
        },
        "barge_in_metrics": {
            "voice_barge_in_abort_ms": if voice_blocked { voice_abort_ms } else { 9999.0 },
            "popup_curveball_abort_ms": if popup_blocked { popup_abort_ms } else { 9999.0 },
            "precondition_fence_ns": fence_ns,
            "unsafe_misclicks": if voice_blocked && popup_blocked { 0 } else { 1 },
            "unsafe_writes_on_abort": if voice_blocked && popup_blocked { 0 } else { 1 },
            "resident_llama_after_privacy_wipe": llama_after,
            "ground_cache_entries_after_privacy_wipe": gc_after,
            "lookahead_active_after_privacy_wipe": lw_after,
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_ui_control_stop_propagates_manual_abort_and_resume_clears() {
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();

        assert_eq!(
            super::apply_control_action(&ctrl, &flag, "stop"),
            Some(crate::control::RunState::Stopped)
        );
        assert_eq!(ctrl.state(), crate::control::RunState::Stopped);
        assert!(flag.is_aborted());
        assert_eq!(flag.abort_reason(), crate::interrupt::AbortReason::Manual);
        assert!(flag.check().is_err());

        assert_eq!(
            super::apply_control_action(&ctrl, &flag, "resume"),
            Some(crate::control::RunState::Running)
        );
        assert_eq!(ctrl.state(), crate::control::RunState::Running);
        assert!(!flag.is_aborted());
        assert!(flag.check().is_ok());
    }

    use super::*;

    #[test]
    fn ui_html_includes_cute_animations_and_reduced_motion() {
        assert!(UI_HTML.contains("@keyframes pawFloat"));
        assert!(UI_HTML.contains("@keyframes pawPop"));
        assert!(UI_HTML.contains("@keyframes livePulse"));
        assert!(UI_HTML.contains("@keyframes slideIn"));
        assert!(UI_HTML.contains("prefers-reduced-motion"));
        assert!(UI_HTML.contains("/ui/events?token=") && UI_HTML.contains("new EventSource("));
    }

    #[test]
    fn test_ui_html_command_center_controls_and_sse_binding() {
        assert!(UI_HTML.contains(r#"id="steerInput""#));
        assert!(UI_HTML.contains(r#"id="steerBtn""#));
        assert!(UI_HTML.contains(r#"id="speedSel""#));
        assert!(UI_HTML.contains(r#"value="warp""#));
        assert!(UI_HTML.contains(r#"value="fast""#));
        assert!(UI_HTML.contains(r#"value="glide""#));
        assert!(UI_HTML.contains(r#"value="slow""#));
        assert!(UI_HTML.contains(r#"id="privacyBtn""#));
        assert!(UI_HTML.contains(r#"id="wipeBtn""#));
        assert!(UI_HTML.contains(r#"id="voiceInput""#));
        assert!(UI_HTML.contains(r#"id="voiceBtn""#));
        assert!(UI_HTML.contains("fetch('/ui/voice'"));
        assert!(UI_HTML.contains(r#"id="micBtn""#));
        assert!(UI_HTML.contains("mic_toggle"));
        assert!(UI_HTML.contains("updateMicUI"));
        assert!(UI_HTML.contains("m.agent_opened_tabs"));
    }

    #[test]
    fn test_w7_ui_stream_mjpeg_framing_privacy_redaction_and_html_panel() {
        // 1. UI_HTML contains live preview <img>, <canvas> overlay, and Active Recalls drawer
        assert!(UI_HTML.contains("id=\"liveStream\" data-stream-url=\"/ui/stream\""));
        assert!(!UI_HTML.contains("id=\"liveStream\" src=\"/ui/stream\""), "single-slot startup must not open /ui/stream eagerly alongside /ui/ws");
        assert!(UI_HTML.contains("id=\"streamOverlay\""));
        assert!(UI_HTML.contains("id=\"recallPill\""));
        assert!(UI_HTML.contains("id=\"recallDrawer\""));

        // 2. MJPEG multipart framing wraps valid JPEG SOI..EOI bytes
        let sample_jpeg = render_solid_placeholder_jpeg(18, 16, 28);
        assert!(sample_jpeg.len() >= 2 && sample_jpeg[0] == 0xFF && sample_jpeg[1] == 0xD8);
        let part = encode_mjpeg_part(&sample_jpeg);
        let head = String::from_utf8_lossy(&part[..64.min(part.len())]);
        assert!(head.starts_with("--frame\r\nContent-Type: image/jpeg\r\nContent-Length:"));
        assert!(part.ends_with(b"\r\n"));

        // 3. PrivacyGuard redaction substitutes a redacted JPEG frame when a sensitive app is frontmost
        crate::privacy::global().set_test_frontmost_override(Some("1Password"));
        let (redacted_jpeg, is_redacted, seq) = next_preview_jpeg_frame();
        crate::privacy::global().set_test_frontmost_override(None);
        assert!(is_redacted, "Sensitive frontmost app must force PrivacyGuard redaction");
        assert_eq!(seq, 0);
        assert!(redacted_jpeg.len() >= 2 && redacted_jpeg[0] == 0xFF && redacted_jpeg[1] == 0xD8);
    }

    #[test]
    fn test_w9_stream_viewer_cap_cached_placeholder_and_ws_delta_codec() {
        // 1. Viewer cap enforces MAX_STREAM_VIEWERS = 4 and releases cleanly on drop
        assert_eq!(active_stream_viewers(), 0);
        let g1 = StreamViewerGuard::try_acquire().expect("viewer 1");
        let g2 = StreamViewerGuard::try_acquire().expect("viewer 2");
        let g3 = StreamViewerGuard::try_acquire().expect("viewer 3");
        let g4 = StreamViewerGuard::try_acquire().expect("viewer 4");
        assert_eq!(active_stream_viewers(), 4);
        assert!(StreamViewerGuard::try_acquire().is_none(), "5th viewer must be rejected");
        drop((g1, g2, g3, g4));
        assert_eq!(active_stream_viewers(), 0);

        // 2. Placeholder JPEG cache returns identical bytes per RGB triple
        let b1 = render_solid_placeholder_bytes(42, 16, 26);
        let b2 = render_solid_placeholder_bytes(42, 16, 26);
        assert_eq!(b1, b2);
        assert!(b1.len() >= 2 && b1[0] == 0xFF && b1[1] == 0xD8);

        // 3. Binary /ui/ws keyframe & delta-tile codec roundtrip
        let kf = encode_ws_keyframe(true, 960, 540, 7, &b1);
        assert_eq!(decode_ws_frame_header(&kf), Some((WS_FRAME_KEYFRAME, 1, 960, 540)));
        let dt = encode_ws_delta_tiles(960, 540, 42, &[(3, 4, 60, 34, b1.to_vec())]);
        assert_eq!(decode_ws_frame_header(&dt), Some((WS_FRAME_DELTA_TILES, 0, 960, 540)));
        assert_eq!(decode_ws_frame_seq(&dt), Some(42));
        assert_eq!(dt[10], 1);

        // 4. UI_HTML wires /ui/ws canvas with /ui/stream MJPEG fallback
        assert!(UI_HTML.contains(r#"id="streamCanvas""#));
        assert!(UI_HTML.contains("/ui/ws"));
    }

    #[test]
    fn test_teach_step_input_explicit_coords_resolution() {
        let inp: TeachStepInput = serde_json::from_value(serde_json::json!({
            "x": 320,
            "y": 140,
            "w": 120,
            "h": 38,
            "label": "Click Confirm",
            "step_num": 2
        }))
        .expect("parse TeachStepInput");
        let step = resolve_teach_step_input(None, &inp, 1, 3, None).expect("resolve explicit step");
        assert_eq!(step.x, 320);
        assert_eq!(step.y, 140);
        assert_eq!(step.w, 120);
        assert_eq!(step.h, 38);
        assert_eq!(step.label, "Click Confirm");
        assert_eq!(step.step_num, 2);
        assert_eq!(step.total_steps, 3);
    }

    #[test]
    fn test_w11_ws_privacy_mid_frame_lagged_resync_canonical_grid_and_ui() {
        // 1. Mid-frame PrivacyGuard transition NEVER leaks unredacted keyframe/delta
        let benign_jpeg = render_solid_placeholder_bytes(18, 16, 28);
        let unredacted_frame = SharedStreamFrame {
            mjpeg_part: None,
            ws_keyframe: Some(Arc::new(encode_ws_keyframe(false, 960, 540, 12, &benign_jpeg))),
            ws_delta: Some(Arc::new(encode_ws_delta_tiles(960, 540, 12, &[(0, 0, 60, 34, benign_jpeg.to_vec())]))),
            redacted: false,
            seq: 12,
            width: 960,
            height: 540,
        };
        let mut sent_kf = true;
        let mut last_seq = 11u64;
        let pkt = match select_ws_packet_for_viewer(&unredacted_frame, true, &mut sent_kf, &mut last_seq) {
            WsViewerAction::Send(p) => p,
            other => panic!("privacy blackout must emit redacted keyframe, got {other:?}"),
        };
        assert_eq!(decode_ws_frame_header(&pkt), Some((WS_FRAME_KEYFRAME, 1, 320, 180)));
        assert!(!sent_kf, "privacy blackout must reset sent_keyframe");

        // 2. Lagged resync (`sent_keyframe = false`) emits keyframe, NOT delta
        let mut sent_kf2 = false;
        let mut last_seq2 = 5u64;
        let resync_pkt = match select_ws_packet_for_viewer(&unredacted_frame, false, &mut sent_kf2, &mut last_seq2) {
            WsViewerAction::Send(p) => p,
            other => panic!("lagged viewer must receive keyframe resync, got {other:?}"),
        };
        assert_eq!(decode_ws_frame_header(&resync_pkt), Some((WS_FRAME_KEYFRAME, 0, 960, 540)));
        assert!(sent_kf2);
        assert_eq!(last_seq2, 12);

        // 3. Canonical 960px preview tile grid covers non-multiple-of-16 dimensions with zero seam drift
        for (src_w, src_h) in [(1512u32, 982u32), (1366u32, 768u32), (2560u32, 1440u32)] {
            let (pw, ph) = canonical_preview_dims(src_w, src_h);
            assert!(pw <= 960);
            let mut covered_w = 0u32;
            for tx in 0..16u32 {
                let (x0, _, tw, _) = canonical_preview_tile_rect(pw, ph, tx, 0);
                assert_eq!(x0, covered_w, "zero horizontal seam drift at tx={tx}");
                covered_w += tw;
            }
            assert_eq!(covered_w, pw as u32);
            let mut covered_h = 0u32;
            for ty in 0..16u32 {
                let (_, y0, _, th) = canonical_preview_tile_rect(pw, ph, 0, ty);
                assert_eq!(y0, covered_h, "zero vertical seam drift at ty={ty}");
                covered_h += th;
            }
            assert_eq!(covered_h, ph as u32);
        }

        // 4. 100x rapid viewer connect/disconnect stress test returns cleanly to 0
        for _ in 0..100 {
            let g1 = StreamViewerGuard::try_acquire_ws().expect("ws guard");
            let g2 = StreamViewerGuard::try_acquire_mjpeg().expect("mjpeg guard");
            assert_eq!(active_stream_viewers(), 2);
            drop((g1, g2));
        }
        assert_eq!(active_stream_viewers(), 0);
        assert_eq!(ACTIVE_WS_VIEWERS.load(Ordering::Acquire), 0);
        assert_eq!(ACTIVE_MJPEG_VIEWERS.load(Ordering::Acquire), 0);

        // 5. UI_HTML contains SafetyGate controls & ordered WS decode queue
        assert!(UI_HTML.contains(r#"id="safetyGateBtn""#));
        assert!(UI_HTML.contains(r#"id="safetyBanner""#));
        assert!(UI_HTML.contains("let decodeChain = Promise.resolve()"));
    }

    #[test]
    fn test_w13_ws_nonblocking_resync_60px_tile_and_bounded_decode_chain() {
        let benign_jpeg = render_solid_placeholder_bytes(18, 16, 28);
        let delta_only = SharedStreamFrame {
            mjpeg_part: None,
            ws_keyframe: None,
            ws_delta: Some(Arc::new(encode_ws_delta_tiles(960, 540, 20, &[(0, 0, 60, 34, benign_jpeg.to_vec())]))),
            redacted: false,
            seq: 20,
            width: 960,
            height: 540,
        };
        let mut sent_kf = false;
        let mut last_seq = 0u64;
        assert_eq!(
            select_ws_packet_for_viewer(&delta_only, false, &mut sent_kf, &mut last_seq),
            WsViewerAction::NeedBlockingKeyframeResync,
            "delta-only resync must offload to spawn_blocking rather than blocking Tokio worker"
        );
        // Stale seq <= last_seq must be skipped
        let mut sent_kf2 = true;
        let mut last_seq2 = 25u64;
        assert_eq!(
            select_ws_packet_for_viewer(&delta_only, false, &mut sent_kf2, &mut last_seq2),
            WsViewerAction::Skip
        );
        // UI_HTML must bound decodeChain queue and check monotonic seq
        assert!(UI_HTML.contains("let pendingFrames = 0;"));
        assert!(UI_HTML.contains("let lastSeq = 0;"));
        assert!(UI_HTML.contains("if (kind === 2 && !isRedacted && pendingFrames > 2) return;"));
        assert!(UI_HTML.contains("let maxEnqueuedSeq = 0;"));
        assert!(!UI_HTML.contains("}).catch(() => { pendingFrames = Math.max(0, pendingFrames - 1); });"));

        // Verify 60px tile encoding stays 60px wide (not clamped to 64px) on macOS
        #[cfg(target_os = "macos")]
        {
            let bgra = vec![128u8; 960 * 540 * 4];
            let tile = encode_bgra_tile_jpeg(&bgra, 960, 540, 0, 0, 60, 34, 60)
                .expect("60px tile JPEG encode");
            assert!(tile.len() > 20 && tile[0] == 0xFF && tile[1] == 0xD8);
        }
    }

    #[test]
    fn test_w15_linux_encode_bgra_jpeg_bounded_real_pixels() {
        // Verify non-macOS software JPEG encoder encodes actual distinct BGRA pixels
        // rather than returning a static solid dark-purple placeholder (20, 18, 30).
        let (w, h) = (64u32, 32u32);
        let mut red_bgra = vec![0u8; (w * h * 4) as usize];
        let mut green_bgra = vec![0u8; (w * h * 4) as usize];
        for px in red_bgra.chunks_exact_mut(4) {
            px[0] = 10; px[1] = 20; px[2] = 240; px[3] = 255; // bright red in BGRA
        }
        for px in green_bgra.chunks_exact_mut(4) {
            px[0] = 20; px[1] = 235; px[2] = 15; px[3] = 255; // bright green in BGRA
        }
        let jpg_red = encode_bgra_jpeg_bounded_software(&red_bgra, w, h, 64, 16, 0.8)
            .expect("red software JPEG");
        let jpg_green = encode_bgra_jpeg_bounded_software(&green_bgra, w, h, 64, 16, 0.8)
            .expect("green software JPEG");
        let placeholder = render_solid_placeholder_jpeg(20, 18, 30);
        assert!(jpg_red.len() > 20 && jpg_red[0] == 0xFF && jpg_red[1] == 0xD8);
        assert!(jpg_green.len() > 20 && jpg_green[0] == 0xFF && jpg_green[1] == 0xD8);
        assert_ne!(jpg_red, jpg_green, "distinct pixel buffers must produce distinct JPEGs");
        assert_ne!(jpg_red, placeholder, "must not return solid dark-purple placeholder");
    }



    #[test]
    fn test_w21_hud_has_journal_label_and_takeover_toggle() {
        assert!(UI_HTML.contains("id=\"journalTopLabel\""), "HUD must render top /ui/journal entry next to rewind button");
        assert!(UI_HTML.contains("refreshJournalTop"), "HUD must poll /ui/journal");
        assert!(UI_HTML.contains("id=\"takeoverBtn\""), "HUD must expose takeover auto-resume toggle");
        assert!(UI_HTML.contains("set_takeover_mode"), "HUD must wire set_takeover_mode control action");
    }


    #[test]
    fn test_w23_hud_focus_region_and_vision_meta_controls() {
        assert!(UI_HTML.contains("id=\"clearFocusBtn\""), "HUD must expose Clear Focus control");
        assert!(UI_HTML.contains("id=\"pinFocusBtn\""), "HUD must expose Pin Focus control");
        assert!(UI_HTML.contains("id=\"visionMetaBadge\""), "HUD must expose VisionFeeder status badge");
        assert!(UI_HTML.contains("/ui/vision/meta"), "HUD must poll GET /ui/vision/meta");
        assert!(UI_HTML.contains("d.takeover_auto_resume_ms"), "HUD must hydrate takeoverBtn on load");
    }


    #[test]
    fn test_w24_02_teach_step_input_coach_hint_and_hud_controls() {
        let raw = r#"{"x":100,"y":200,"label":"Save","expected_app":"Notes","coach_hint":"Press top bar"}"#;
        let inp: TeachStepInput = serde_json::from_str(raw).expect("parse TeachStepInput");
        let step = resolve_teach_step_input(None, &inp, 1, 2, None).expect("resolve");
        assert_eq!(step.coach_hint.as_deref(), Some("Press top bar"));
        assert_eq!(step.expected_app.as_deref(), Some("Notes"));

        assert!(UI_HTML.contains("smart_vad"));
        assert!(UI_HTML.contains("set_caption_style"));
        assert!(UI_HTML.contains("/ui/session"));
        assert!(UI_HTML.contains("coachAutoBtn"));
    }

#[test]
    fn test_w25_countdown_hud_vision_deltas_cap_and_cross_os_sources() {
        assert!(UI_HTML.contains("Brake-Before-Impact (Auto-Executing)"));
        assert!(UI_HTML.contains("Run Now"));
        assert!(UI_HTML.contains("BRAKE"));
        assert!(UI_HTML.contains("dirty_tiles"));

        // Verify VisionDeltaSubGuard enforces MAX_VISION_DELTA_SUBS = 8 and releases on drop
        let mut guards = Vec::new();
        for _ in 0..MAX_VISION_DELTA_SUBS {
            guards.push(VisionDeltaSubGuard::try_acquire().expect("slot within cap"));
        }
        assert!(
            VisionDeltaSubGuard::try_acquire().is_none(),
            "9th concurrent /ui/vision/deltas subscriber must be rejected"
        );
        guards.clear();
        assert!(
            VisionDeltaSubGuard::try_acquire().is_some(),
            "dropping guards must release subscriber slots"
        );

        // Verify macOS Swift overlay renders BRAKE on dict["mode"] and Linux input deduplicated subprocess helper
        let mac_ov = include_str!("mac/overlay.rs");
        assert!(mac_ov.contains(r#"dict["mode"]"#));
        assert!(mac_ov.contains(r#"badge: "BRAKE""#));
        let linux_in = include_str!("linux/input.rs");
        assert!(!linux_in.contains("fn run_cmd_timeout_stdout"));
        assert!(linux_in.contains("HYPRLAND_INSTANCE_SIGNATURE"));
        assert!(linux_in.contains("SWAYSOCK"));
    }

#[test]
    fn test_w26_hud_hydrates_voice_caption_and_coach_controls() {
        assert!(UI_HTML.contains("function hydrateHudControls(d)"));
        assert!(UI_HTML.contains("document.getElementById('voiceModeSel')"));
        assert!(UI_HTML.contains("document.getElementById('captionStyleSel')"));
        assert!(UI_HTML.contains("document.getElementById('coachAutoBtn')"));
        assert!(UI_HTML.matches("hydrateHudControls(").count() >= 3);
    }
}

#[cfg(test)]
mod w27_ui_tests {
    use super::*;

    #[test]
    fn test_w27_checkpoint_import_bounds_and_hud_nullish_timer() {
        let mut cp = crate::control::PortableCheckpoint {
            id: "ok-cp".into(),
            source_os: "macos".into(),
            source_computer: "mini".into(),
            completed_step_index: 0,
            total_steps: 2,
            target_refs: vec!["Save".into()],
            steer_region: None,
            takeover_delta: None,
            notes: Some("ok".into()),
            guardrails_snapshot: Vec::new(),
            clipboard_text: None,
            created_at_ms: 1,
            ram_only: false,
        };
        assert!(validate_checkpoint_import_bounds(&cp).is_ok());

        cp.notes = Some("x".repeat(4097));
        assert!(validate_checkpoint_import_bounds(&cp).is_err());

        cp.notes = Some("ok".into());
        cp.target_refs = (0..65).map(|i| format!("ref-{i}")).collect();
        assert!(validate_checkpoint_import_bounds(&cp).is_err());

        cp.target_refs = vec!["a".repeat(257)];
        assert!(validate_checkpoint_import_bounds(&cp).is_err());

        assert!(UI_HTML.contains("sg.pending.remaining_ms ?? sg.pending.timeout_ms ?? 3500"));
    }


    #[test]
    fn test_w28_01_post_voice_tier0_fast_path_sub_1ms() {
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();
        let bridge = crate::voice::VoiceBridge::new();
        let t0 = std::time::Instant::now();
        let out = bridge
            .try_handle_tier0_fast(crate::voice::VoiceEventKind::Final, "stop", &ctrl, &flag)
            .expect("Tier-0 stop must match inline fast path");
        let elapsed_us = t0.elapsed().as_micros();
        assert_eq!(out.action, "abort");
        assert!(u128::from(elapsed_us) < crate::util::one_sample_limit_us(1000), "Tier-0 inline abort took {elapsed_us}us (must be < 1000us)");
        assert!(flag.is_aborted());
        assert_eq!(ctrl.state(), crate::control::RunState::Stopped);
    }

    #[test]
    fn test_w28_02_w28_03_hud_select_guard_and_privacy_shield_pill() {
        assert!(UI_HTML.contains("document.activeElement !== el"));
        assert!(UI_HTML.contains(r#"id="privacyShieldPill""#));
        assert!(UI_HTML.contains("function updatePrivacyShieldUI(ps)"));
        let ledger = crate::privacy::global().privacy_shield_ledger_json();
        assert!(ledger.get("redacted_frames_total").is_some());
        assert!(ledger.get("redacted_windows_total").is_some());
        assert!(ledger.get("outbound_comms_gated_total").is_some());
        assert!(ledger.get("outbound_comms_approved_total").is_some());
        assert!(ledger.get("outbound_comms_denied_total").is_some());
    }

}

#[cfg(test)]
mod w29_ui_tests {
    use super::*;

    #[test]
    fn test_w29_02_and_03_hud_includes_speed_profile_barge_in_narrate_and_dvr_macro() {
        assert!(UI_HTML.contains("id=\"speedProfileSel\""));
        assert!(UI_HTML.contains("id=\"bargeInPill\""));
        assert!(UI_HTML.contains("id=\"narrateBtn\""));
        assert!(UI_HTML.contains("id=\"saveDvrMacroBtn\""));
        assert!(UI_HTML.contains("document.activeElement !== sp"));
        assert!(UI_HTML.contains("promote_dvr_macro"));
    }

#[test]
    fn test_w30_02_w30_03_sse_privacy_shield_and_hud_audit_pin_target() {
        let src = include_str!("ui.rs");
        assert!(
            src.contains(r#""privacy_shield": crate::privacy::global().privacy_shield_ledger_json()"#),
            "SSE /ui/events status payload must emit privacy_shield"
        );
        assert!(UI_HTML.contains(r#"id="exportAuditBtn""#));
        assert!(UI_HTML.contains("/ui/privacy-audit?download=1"));
        assert!(UI_HTML.contains(r#"id="pinTargetBtn""#));
        assert!(UI_HTML.contains("steer_region"));
    }


    #[test]
    fn test_w32_01_sse_privacy_shield_and_efficiency_not_in_save_playbook() {
        let ctrl = crate::control::AgentControl::new("dark");
        let payload = build_sse_metrics_payload(
            &ctrl,
            env!("CARGO_PKG_VERSION"),
            false,
            (1, 2, 0, 0),
            (1, 3, 1),
            vec![4, 5],
            None,
        );
        assert!(payload["privacy_shield"].get("redacted_frames_total").is_some());
        assert!(payload["privacy_shield"].get("redacted_windows_total").is_some());
        assert!(payload["privacy_shield"].get("outbound_comms_gated_total").is_some());
        assert!(payload["efficiency"].get("stream_diff_zero_token_ticks").is_some());
        assert!(payload["efficiency"].get("local_actions_saved").is_some());
        assert!(payload["efficiency"].get("estimated_tokens_saved").is_some());

        // Verify post_teach "save_playbook" response no longer carries the misplaced privacy_shield field.
        let src = include_str!("ui.rs");
        let pb_idx = src.find(r#""saved": true,"#).expect("save_playbook response block");
        let pb_slice = &src[pb_idx..pb_idx.saturating_add(260).min(src.len())];
        assert!(
            !pb_slice.contains(r#""privacy_shield""#),
            "save_playbook response must not carry misplaced SSE privacy_shield field"
        );
    }

    #[test]
    fn test_w32_01_w32_02_w32_03_hud_pin_target_auth_export_undo_and_efficiency() {
        // [W32-01] Pin Target attaches to #streamCanvas & #liveStream, never dead #liveCanvas
        assert!(UI_HTML.contains("attachPointer(document.getElementById('streamCanvas'))"));
        assert!(UI_HTML.contains("attachPointer(document.getElementById('liveStream'))"));
        assert!(!UI_HTML.contains("liveCanvas"), "dead #liveCanvas reference must be removed");
        assert!(UI_HTML.contains(r#"draggable="false""#));
        assert!(UI_HTML.contains("ev.preventDefault()"));
        assert!(UI_HTML.contains("window._lastVisionMeta ="));
        assert!(UI_HTML.contains("getContainedRect"));
        assert!(UI_HTML.contains("drawOverlayBox"));
        assert!(UI_HTML.contains("pin_only: true"));

        // [W32-02] Authenticated fetch+Blob audit export (no unauthenticated window.location.href)
        assert!(UI_HTML.contains("fetch('/ui/privacy-audit?download=1'"));
        assert!(UI_HTML.contains("URL.createObjectURL(blob)"));
        assert!(!UI_HTML.contains("window.location.href = '/ui/privacy-audit?download=1'"));

        // [W32-03] Undo Batch button + Session Efficiency pill
        assert!(UI_HTML.contains(r#"id="undoBatchBtn""#));
        assert!(UI_HTML.contains("action: 'rollback_last'"));
        assert!(UI_HTML.contains(r#"id="efficiencyPill""#));
        assert!(UI_HTML.contains("function updateEfficiencyUI(eff)"));
    }


    #[test]
    fn test_w34_01_hud_auth_headers_pin_target_send_control_pointer_capture_and_efficiency_tooltip() {
        assert!(UI_HTML.contains("function uiAuthHeaders(extra)"));
        assert!(UI_HTML.contains("el.setPointerCapture(ev.pointerId)"));
        assert!(UI_HTML.contains("sendControl({ steer_region: [x0, y0, rw, rh]"));
        assert!(UI_HTML.contains("Export failed (HTTP "));
        assert!(UI_HTML.contains("eff.p95_step_ms"));
        assert!(UI_HTML.contains("eff.zero_token_idle_secs"));
    }

    #[test]
    fn test_w35_01_checkpoint_import_bounds_clipboard_16kb() {
        let mut cp = crate::control::PortableCheckpoint {
            id: "cp_clip_bounds".into(),
            source_os: "macos".into(),
            source_computer: "mini".into(),
            completed_step_index: 0,
            total_steps: 1,
            target_refs: vec![],
            steer_region: None,
            takeover_delta: None,
            notes: None,
            guardrails_snapshot: vec![],
            clipboard_text: Some("x".repeat(16_384)),
            created_at_ms: 1,
            ram_only: false,
        };
        assert!(validate_checkpoint_import_bounds(&cp).is_ok());
        cp.clipboard_text = Some("x".repeat(16_385));
        assert!(validate_checkpoint_import_bounds(&cp).is_err());
    }

    #[test]
    fn test_w35_02_hud_send_control_try_catch_and_flight_plan_countdown() {
        assert!(UI_HTML.contains("async function sendControl(payload) {
  try {"));
        assert!(UI_HTML.contains("return { ok: false, error: errMsg };"));
        assert!(UI_HTML.contains("function renderFlightPlanBannerTick()"));
        assert!(UI_HTML.contains("setInterval(renderFlightPlanBannerTick, 1000)"));
    }

    #[tokio::test]
    async fn test_v089_local_only_csrf_origin_rejects_before_json_body_extraction() {
        use axum::routing::post;

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct StrictBody {
            _required_field: String,
        }

        async fn dummy_post(Json(_b): Json<StrictBody>) -> StatusCode {
            StatusCode::OK
        }

        let app = axum::Router::new()
            .route("/ui/test-post", post(dummy_post))
            .layer(axum::middleware::from_fn(local_only));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{}/ui/test-post", addr.port());

        // Cross-origin POST with `{}` (would be 422 if Json extractor ran first) MUST return 403.
        let r_empty = client
            .post(&url)
            .header(header::ORIGIN, "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_empty.status(), reqwest::StatusCode::FORBIDDEN);

        // Cross-origin POST with malformed JSON MUST ALSO return 403, not 400.
        let r_bad = client
            .post(&url)
            .header(header::ORIGIN, "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{not-valid-json")
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad.status(), reqwest::StatusCode::FORBIDDEN);

        // Loopback Origin with `{}` proceeds past CSRF and hits strict Json extraction (422).
        let r_local = client
            .post(&url)
            .header(header::ORIGIN, format!("http://127.0.0.1:{}", addr.port()))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r_local.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

        srv.abort();
    }

    #[test]
    fn test_v093_local_models_warm_req_denies_unknown_fields_and_parses_wait() {
        let ok_default: LocalModelsWarmReq =
            serde_json::from_str(r#"{"action":"warm","ttl_secs":30}"#).unwrap();
        assert_eq!(ok_default.action, "warm");
        assert_eq!(ok_default.ttl_secs, Some(30));
        assert_eq!(ok_default.wait, None);

        let ok_wait: LocalModelsWarmReq =
            serde_json::from_str(r#"{"action":"warm","wait":true}"#).unwrap();
        assert_eq!(ok_wait.wait, Some(true));

        let err = serde_json::from_str::<LocalModelsWarmReq>(
            r#"{"action":"status","unexpected_field":123}"#,
        );
        assert!(err.is_err(), "unknown fields must be rejected by deny_unknown_fields");
    }

    #[tokio::test]
    async fn test_v093_local_models_warm_route_csrf_403_beats_deny_unknown_fields_422() {
        use axum::routing::post;

        async fn echo_warm_req(Json(_req): Json<LocalModelsWarmReq>) -> StatusCode {
            StatusCode::OK
        }

        let app = axum::Router::new()
            .route("/ui/local-models/warm", post(echo_warm_req))
            .layer(axum::middleware::from_fn(local_only));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{}/ui/local-models/warm", addr.port());

        // Cross-origin POST with unknown field MUST still return 403 (CSRF guard runs before Json extractor).
        let r_evil = client
            .post(&url)
            .header(header::ORIGIN, "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"action":"status","unexpected_field":1}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r_evil.status(), reqwest::StatusCode::FORBIDDEN);

        // Same-origin POST with unknown field proceeds past CSRF and fails with 422 (deny_unknown_fields)
        // AND still carries Cache-Control: no-store enforced by local_only middleware.
        let r_422 = client
            .post(&url)
            .header(header::ORIGIN, format!("http://127.0.0.1:{}", addr.port()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"action":"status","unexpected_field":1}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r_422.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            r_422.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // Same-origin malformed JSON fails with 400 AND still carries Cache-Control: no-store.
        let r_400 = client
            .post(&url)
            .header(header::ORIGIN, format!("http://127.0.0.1:{}", addr.port()))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{malformed")
            .send()
            .await
            .unwrap();
        assert_eq!(r_400.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(
            r_400.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // Same-origin valid payload with optional wait=true succeeds with 200.
        let r_ok = client
            .post(&url)
            .header(header::ORIGIN, format!("http://127.0.0.1:{}", addr.port()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"action":"warm","ttl_secs":30,"wait":true}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), reqwest::StatusCode::OK);

        srv.abort();
    }

    #[test]
    fn test_v096_apply_control_action_toggle_pause_symmetry() {
        crate::pilot::zero_gap::clear_voice_barge_in_fence();
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();

        // Running -> toggle_pause -> Paused MUST trip voice barge-in fence symmetrically.
        assert_eq!(
            apply_control_action(&ctrl, &flag, "toggle_pause"),
            Some(RunState::Paused)
        );
        assert!(crate::pilot::zero_gap::is_voice_barge_in_active());

        // Paused -> toggle_pause -> Running MUST clear voice barge-in fence symmetrically.
        assert_eq!(
            apply_control_action(&ctrl, &flag, "toggle_pause"),
            Some(RunState::Running)
        );
        assert!(!crate::pilot::zero_gap::is_voice_barge_in_active());
    }

    #[tokio::test]
    async fn test_v096_emit_conformance_report_matches_shared_contract() {
        let rep = emit_conformance_report_json().await;
        assert_eq!(rep["desktop_tools"].as_array().map(|a| a.len()), Some(25));
        assert_eq!(rep["missing_annotations"], 0);
        assert_eq!(rep["http_security"]["health_status"], 200);
        assert_eq!(rep["http_security"]["hub_status_unauth"], 401);
        for id in ["SEC-HTTP-01", "SEC-HTTP-02", "SEC-HTTP-03", "SEC-HTTP-04", "SEC-HTTP-05", "SEC-HTTP-06"] {
            assert_eq!(rep["http_security"]["vectors"][id]["cache_control"], "no-store");
        }
        assert!(rep["cloud_wire_setup"]["gemini_live"].get("route").is_none());
        assert!(rep["cloud_wire_setup"]["openai_realtime"].get("route").is_none());
        assert_eq!(rep["barge_in_metrics"]["unsafe_misclicks"], 0);
        assert_eq!(rep["barge_in_metrics"]["ground_cache_entries_after_privacy_wipe"], 0);
        assert_eq!(rep["barge_in_metrics"]["lookahead_active_after_privacy_wipe"], 0);
    }

}
