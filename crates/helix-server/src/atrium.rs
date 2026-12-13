//! Server-side proxy for an optional admin operations control plane.
//!
//! Keeps `ATRIUM_ADMIN_TOKEN` and `ATRIUM_BASE_URL` strictly server-side on Helix Core
//! (`~/helix/.env`), behind Helix's Tailscale/token auth.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::AppState;

pub type AtriumTokenStore = Arc<RwLock<String>>;

pub fn load_initial_atrium_token(root_dir: &Path) -> AtriumTokenStore {
    let from_env = std::env::var("ATRIUM_ADMIN_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let token = from_env
        .or_else(|| read_env_key(&root_dir.join(".env"), "ATRIUM_ADMIN_TOKEN"))
        .unwrap_or_default();
    Arc::new(RwLock::new(token))
}

pub(crate) fn atrium_base_url(root_dir: &Path) -> Option<String> {
    std::env::var("ATRIUM_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            read_env_key(&root_dir.join(".env"), "ATRIUM_BASE_URL")
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
        })
}

fn read_env_key(path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let prefix = format!("{key}=");
    raw.trim_start_matches('\u{feff}').lines().find_map(|line| {
        line.trim()
            .trim_start_matches('\u{feff}')
            .strip_prefix(&prefix)
            .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_string())
            .filter(|v| !v.is_empty())
    })
}

fn persist_env_key(path: &Path, key: &str, value: Option<&str>) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let prefix = format!("{key}=");
    let mut lines: Vec<String> = existing
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|l| !l.trim().trim_start_matches('\u{feff}').starts_with(&prefix))
        .map(ToString::to_string)
        .collect();
    if let Some(v) = value
        && !v.is_empty()
    {
        lines.push(format!("{key}={v}"));
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    std::fs::write(path, out.as_bytes())
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("Helix-Core/0.1")
        .timeout(Duration::from_secs(25))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn current_token(state: &AppState) -> Option<String> {
    let guard = state.atrium_token.read().await;
    if guard.is_empty() {
        None
    } else {
        Some(guard.clone())
    }
}

/// Fetch live Atrium Audio admin dashboard JSON for the 24/7 Sentinel and Morning Brief.
pub async fn fetch_dashboard_snapshot(
    root_dir: &Path,
    token_store: &AtriumTokenStore,
) -> Result<Value, String> {
    let token = {
        let g = token_store.read().await;
        if g.is_empty() {
            return Err("atrium_token_not_configured".into());
        }
        g.clone()
    };
    let base =
        atrium_base_url(root_dir).ok_or_else(|| "atrium_base_url_not_configured".to_string())?;
    let url = format!("{base}/api/admin/dashboard");
    let resp = http_client()
        .get(&url)
        .header("X-Admin-Token", &token)
        .send()
        .await
        .map_err(|e| format!("atrium_fetch_failed:{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("atrium_http_{}", resp.status().as_u16()));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("atrium_json_failed:{e}"))
}

pub async fn status(State(state): State<AppState>) -> Json<Value> {
    let base_url = atrium_base_url(&state.runtime.config.root_dir).unwrap_or_default();
    let configured = !base_url.is_empty() && current_token(&state).await.is_some();
    Json(json!({
        "ok": true,
        "configured": configured,
        "base_url": base_url,
    }))
}

#[derive(Deserialize)]
pub struct TokenPayload {
    pub token: String,
}

pub async fn set_token(
    State(state): State<AppState>,
    Json(payload): Json<TokenPayload>,
) -> Response {
    let tok = payload.token.trim().to_string();
    if tok.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "token_required" })),
        )
            .into_response();
    }
    let Some(base) = atrium_base_url(&state.runtime.config.root_dir) else {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({ "ok": false, "error": "Set ATRIUM_BASE_URL in .env first." })),
        )
            .into_response();
    };
    let check_url = format!("{base}/api/ops/partners?limit=1");
    let client = http_client();
    let resp = match client
        .get(&check_url)
        .header("x-admin-token", &tok)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("Cannot reach Atrium API: {e}") })),
            )
                .into_response();
        }
    };
    if resp.status() == StatusCode::UNAUTHORIZED {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Atrium rejected that admin token." })),
        )
            .into_response();
    }
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("Atrium returned HTTP {code}: {body}") })),
        )
            .into_response();
    }

    *state.atrium_token.write().await = tok.clone();
    let env_path = state.runtime.config.root_dir.join(".env");
    if let Err(e) = persist_env_key(&env_path, "ATRIUM_ADMIN_TOKEN", Some(&tok)) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("Saved in memory, failed writing .env: {e}") })),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(json!({ "ok": true, "configured": true })),
    )
        .into_response()
}

pub async fn clear_token(State(state): State<AppState>) -> Response {
    *state.atrium_token.write().await = String::new();
    let env_path = state.runtime.config.root_dir.join(".env");
    let _ = persist_env_key(&env_path, "ATRIUM_ADMIN_TOKEN", None);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "configured": false })),
    )
        .into_response()
}

async fn forward_json(
    state: &AppState,
    method: Method,
    upstream_path: &str,
    query: Option<&str>,
    body: Option<Bytes>,
) -> Response {
    let Some(tok) = current_token(state).await else {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({ "ok": false, "error": "atrium_token_not_configured" })),
        )
            .into_response();
    };
    let Some(base) = atrium_base_url(&state.runtime.config.root_dir) else {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({ "ok": false, "error": "atrium_base_url_not_configured" })),
        )
            .into_response();
    };
    let url = match query {
        Some(q) if !q.is_empty() => format!("{base}{upstream_path}?{q}"),
        _ => format!("{base}{upstream_path}"),
    };

    let req_method = match method {
        Method::GET => reqwest::Method::GET,
        Method::POST => reqwest::Method::POST,
        Method::PATCH => reqwest::Method::PATCH,
        Method::PUT => reqwest::Method::PUT,
        Method::DELETE => reqwest::Method::DELETE,
        _ => {
            return (
                StatusCode::METHOD_NOT_ALLOWED,
                Json(json!({ "ok": false, "error": "method_not_allowed" })),
            )
                .into_response();
        }
    };

    let client = http_client();
    let mut rb = client
        .request(req_method, &url)
        .header("x-admin-token", tok);
    if let Some(b) = body
        && !b.is_empty()
    {
        rb = rb
            .header("content-type", "application/json")
            .body(b.to_vec());
    }

    match rb.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let ct = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let bytes = resp.bytes().await.unwrap_or_default();
            let mut out = Response::new(axum::body::Body::from(bytes));
            *out.status_mut() = status;
            if let Ok(hv) = HeaderValue::from_str(&ct) {
                out.headers_mut().insert(header::CONTENT_TYPE, hv);
            }
            out
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("Atrium upstream error: {e}") })),
        )
            .into_response(),
    }
}

pub async fn dashboard(State(state): State<AppState>) -> Response {
    forward_json(&state, Method::GET, "/api/admin/dashboard", None, None).await
}

pub async fn research_export(State(state): State<AppState>, req: Request) -> Response {
    let query = req.uri().query().map(ToString::to_string);
    let mut resp = forward_json(
        &state,
        Method::GET,
        "/api/admin/research-export",
        query.as_deref(),
        None,
    )
    .await;
    if resp.status().is_success() {
        resp.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"atrium-research-export.ndjson\""),
        );
    }
    resp
}

pub async fn comp_licence(State(state): State<AppState>, Json(mut body): Json<Value>) -> Response {
    let Some(tok) = current_token(&state).await else {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({ "ok": false, "error": "atrium_token_not_configured" })),
        )
            .into_response();
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("token".into(), json!(tok));
    }
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
    forward_json(&state, Method::POST, "/api/comp", None, Some(bytes)).await
}

pub async fn ops_proxy(
    State(state): State<AppState>,
    AxumPath(rest): AxumPath<String>,
    req: Request,
) -> Response {
    // Prevent path traversal outside /api/ops/
    if rest.contains("..") || rest.starts_with('/') {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid_ops_path" })),
        )
            .into_response();
    }
    let method = req.method().clone();
    let query = req.uri().query().map(ToString::to_string);
    let body = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .ok();
    let path = format!("/api/ops/{rest}");
    forward_json(&state, method, &path, query.as_deref(), body).await
}
