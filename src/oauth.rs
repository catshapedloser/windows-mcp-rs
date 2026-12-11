//! OAuth 2.0 Authorization Server (RFC 8414 metadata, RFC 9728 protected-resource metadata,
//! RFC 7636 PKCE S256, authorization_code + refresh_token grants) for a pre-provisioned
//! confidential client. Authorization is non-interactive: the client secret + PKCE gate token issue.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde_json::{json, Value};

use crate::util::{ct_eq, now, rand_token, sha256_b64url};
use crate::AppState;

const TOKEN_LIFETIME: f64 = 3600.0;
const REFRESH_LIFETIME: f64 = 90.0 * 86400.0;
const CODE_LIFETIME: f64 = 300.0;

struct Code {
    client_id: String,
    redirect_uri: String,
    challenge: String,
    expires: f64,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Persisted {
    /// sha256(token) -> expiry
    access: HashMap<String, f64>,
    refresh: HashMap<String, f64>,
}

pub struct OAuth {
    codes: Mutex<HashMap<String, Code>>,
    tokens: Mutex<Persisted>,
    store_path: std::path::PathBuf,
}

impl OAuth {
    pub fn new(cfg: &crate::config::Config) -> OAuth {
        let store_path = cfg.dir.join("rust-oauth-tokens.json");
        let mut p: Persisted = std::fs::read(&store_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let t = now();
        p.access.retain(|_, e| *e > t);
        p.refresh.retain(|_, e| *e > t);
        OAuth { codes: Mutex::new(HashMap::new()), tokens: Mutex::new(p), store_path }
    }

    fn save(&self, p: &Persisted) {
        if let Ok(b) = serde_json::to_vec(p) {
            let tmp = self.store_path.with_extension("tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(&tmp, &self.store_path);
            }
        }
    }

    pub fn validate(&self, token: &str) -> bool {
        let h = sha256_b64url(token.as_bytes());
        let mut p = self.tokens.lock().unwrap();
        match p.access.get(&h) {
            Some(e) if *e > now() => true,
            Some(_) => {
                p.access.remove(&h);
                false
            }
            None => false,
        }
    }

    fn issue(&self) -> Value {
        let access = rand_token(48);
        let refresh = rand_token(48);
        let mut p = self.tokens.lock().unwrap();
        let t = now();
        p.access.retain(|_, e| *e > t);
        p.refresh.retain(|_, e| *e > t);
        p.access.insert(sha256_b64url(access.as_bytes()), t + TOKEN_LIFETIME);
        p.refresh.insert(sha256_b64url(refresh.as_bytes()), t + REFRESH_LIFETIME);
        self.save(&p);
        json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": TOKEN_LIFETIME as u64,
            "refresh_token": refresh,
        })
    }
}

/// Public base URL for this request: the configured public URL when the request came through
/// the Funnel/reverse proxy, otherwise the Host the client used.
pub fn issuer(state: &AppState, headers: &HeaderMap) -> String {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("127.0.0.1");
    let proxied = headers.contains_key("x-forwarded-for")
        || headers.contains_key("tailscale-funnel-request")
        || headers.contains_key("x-forwarded-host");
    if let Some(pu) = &state.cfg.public_url {
        let pu_host = pu.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
        if proxied || host.eq_ignore_ascii_case(pu_host) {
            return pu.clone();
        }
    }
    let proto = headers.get("x-forwarded-proto").and_then(|h| h.to_str().ok()).unwrap_or("http");
    format!("{proto}://{host}")
}

fn err(status: StatusCode, e: &str, desc: Option<&str>) -> Response {
    let mut v = json!({ "error": e });
    if let Some(d) = desc {
        v["error_description"] = json!(d);
    }
    (status, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
}

pub async fn metadata(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let iss = issuer(&st, &headers);
    Json(json!({
        "issuer": iss,
        "authorization_endpoint": format!("{iss}/oauth/authorize"),
        "token_endpoint": format!("{iss}/oauth/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"],
    }))
    .into_response()
}

pub async fn protected_resource(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let iss = issuer(&st, &headers);
    Json(json!({
        "resource": format!("{iss}/mcp"),
        "authorization_servers": [iss],
        "bearer_methods_supported": ["header"],
        "resource_name": "windows-mcp",
    }))
    .into_response()
}

pub async fn register() -> Response {
    err(
        StatusCode::FORBIDDEN,
        "registration_disabled",
        Some("Dynamic OAuth client registration is disabled. Configure --oauth-client-id and --oauth-client-secret on the server."),
    )
}

fn redirect_allowed(st: &AppState, uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    if u.fragment().is_some() {
        return false;
    }
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    let loopback = host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host == "::1";
    match u.scheme() {
        "http" | "https" if loopback => true,
        "https" => st.cfg.redirect_host_suffixes.iter().any(|s| host == *s || host.ends_with(&format!(".{s}"))),
        _ => false,
    }
}

pub async fn authorize(State(st): State<Arc<AppState>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    if g("response_type") != "code" {
        return err(StatusCode::BAD_REQUEST, "unsupported_response_type", None);
    }
    let challenge = g("code_challenge");
    if challenge.is_empty() {
        return err(StatusCode::BAD_REQUEST, "invalid_request", Some("code_challenge required (PKCE)"));
    }
    let method = q.get("code_challenge_method").cloned().unwrap_or_else(|| "S256".into());
    if method != "S256" {
        return err(StatusCode::BAD_REQUEST, "invalid_request", Some("code_challenge_method must be S256"));
    }
    let redirect_uri = g("redirect_uri");
    if !redirect_allowed(&st, &redirect_uri) {
        eprintln!("oauth: rejected redirect_uri {redirect_uri}");
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("redirect_uri must be loopback or an allowed https host (see [rust].redirect_host_suffixes)"),
        );
    }
    let (Some(cid), Some(_)) = (&st.cfg.client_id, &st.cfg.client_secret) else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "server_error", Some("OAuth requires a configured client ID and secret"));
    };
    if !ct_eq(&g("client_id"), cid) {
        return err(StatusCode::BAD_REQUEST, "invalid_client", None);
    }
    let code = rand_token(32);
    {
        let mut codes = st.oauth.codes.lock().unwrap();
        let t = now();
        codes.retain(|_, c| c.expires > t);
        codes.insert(code.clone(), Code { client_id: cid.clone(), redirect_uri: redirect_uri.clone(), challenge, expires: t + CODE_LIFETIME });
    }
    let mut loc = url::Url::parse(&redirect_uri).unwrap();
    loc.query_pairs_mut().append_pair("code", &code);
    if let Some(s) = q.get("state") {
        if !s.is_empty() {
            loc.query_pairs_mut().append_pair("state", s);
        }
    }
    if let Some(iss) = q.get("__iss") {
        loc.query_pairs_mut().append_pair("iss", iss);
    }
    (StatusCode::FOUND, [(header::LOCATION, loc.to_string()), (header::CACHE_CONTROL, "no-store".to_string())]).into_response()
}

pub async fn token(State(st): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let ct = headers.get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).unwrap_or("");
    let mut p: HashMap<String, String> = if ct.contains("application/json") {
        match serde_json::from_slice::<HashMap<String, Value>>(&body) {
            Ok(m) => m.into_iter().map(|(k, v)| (k, v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))).collect(),
            Err(_) => return err(StatusCode::BAD_REQUEST, "invalid_request", None),
        }
    } else {
        url::form_urlencoded::parse(&body).into_owned().collect()
    };
    // client_secret_basic
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()) {
        if let Some(b) = auth.strip_prefix("Basic ") {
            if let Ok(dec) = base64::engine::general_purpose::STANDARD.decode(b.trim()) {
                if let Ok(s) = String::from_utf8(dec) {
                    if let Some((id, sec)) = s.split_once(':') {
                        let id = url::form_urlencoded::parse(format!("a={id}").as_bytes()).next().map(|x| x.1.into_owned()).unwrap_or_default();
                        let sec = url::form_urlencoded::parse(format!("a={sec}").as_bytes()).next().map(|x| x.1.into_owned()).unwrap_or_default();
                        p.entry("client_id".into()).or_insert(id);
                        p.entry("client_secret".into()).or_insert(sec);
                    }
                }
            }
        }
    }
    let g = |k: &str| p.get(k).cloned().unwrap_or_default();
    let (Some(cid), Some(csec)) = (&st.cfg.client_id, &st.cfg.client_secret) else {
        return err(StatusCode::UNAUTHORIZED, "invalid_client", None);
    };
    let client_ok = ct_eq(&g("client_id"), cid) && ct_eq(&g("client_secret"), csec);
    match g("grant_type").as_str() {
        "authorization_code" => {
            let code = st.oauth.codes.lock().unwrap().remove(&g("code"));
            let Some(code) = code else {
                return err(StatusCode::BAD_REQUEST, "invalid_grant", Some("unknown code"));
            };
            if !ct_eq(&code.client_id, &g("client_id")) {
                return err(StatusCode::BAD_REQUEST, "invalid_grant", Some("client_id mismatch"));
            }
            if p.contains_key("redirect_uri") && code.redirect_uri != g("redirect_uri") {
                return err(StatusCode::BAD_REQUEST, "invalid_grant", Some("redirect_uri mismatch"));
            }
            if now() > code.expires {
                return err(StatusCode::BAD_REQUEST, "invalid_grant", Some("code expired"));
            }
            if !ct_eq(&sha256_b64url(g("code_verifier").as_bytes()), &code.challenge) {
                return err(StatusCode::BAD_REQUEST, "invalid_grant", Some("PKCE verification failed"));
            }
            if !client_ok {
                return err(StatusCode::UNAUTHORIZED, "invalid_client", None);
            }
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(st.oauth.issue())).into_response()
        }
        "refresh_token" => {
            if !client_ok {
                return err(StatusCode::UNAUTHORIZED, "invalid_client", None);
            }
            let h = sha256_b64url(g("refresh_token").as_bytes());
            let valid = {
                let mut t = st.oauth.tokens.lock().unwrap();
                matches!(t.refresh.remove(&h), Some(e) if e > now())
            };
            if !valid {
                return err(StatusCode::BAD_REQUEST, "invalid_grant", Some("unknown or expired refresh_token"));
            }
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(st.oauth.issue())).into_response()
        }
        _ => err(StatusCode::BAD_REQUEST, "unsupported_grant_type", None),
    }
}

/// Returns None when authorized, or the 401 response to send.
pub fn check_bearer(st: &AppState, headers: &HeaderMap) -> Option<Response> {
    let tok = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")))
        .map(|s| s.trim());
    if let Some(t) = tok {
        if let Some(k) = &st.cfg.auth_key {
            if ct_eq(t, k) {
                return None;
            }
        }
        let mut key_ok = false;
        for k in &st.cfg.api_keys {
            key_ok |= ct_eq(t, k); // no early exit: constant time over all keys
        }
        if key_ok {
            return None;
        }
        if st.oauth.validate(t) {
            return None;
        }
    }
    let iss = issuer(st, headers);
    let www = format!("Bearer resource_metadata=\"{iss}/.well-known/oauth-protected-resource/mcp\"");
    Some(
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, www)],
            Json(json!({"error": "Unauthorized"})),
        )
            .into_response(),
    )
}
