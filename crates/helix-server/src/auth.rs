//! Tailscale-aware, fail-closed authentication for Helix Server.
//!
//! - Direct local requests (loopback socket AND zero proxy/Tailscale headers) pass freely so the
//!   local Tauri HUD works with zero setup.
//! - Any request arriving through `tailscale serve`, a reverse proxy, or a non-loopback IP
//!   MUST present `HELIX_REMOTE_TOKEN` via:
//!     1. `Authorization: Bearer <token>`
//!     2. `Cookie: helix_token=<token>`
//!     3. `?token=<token>` (sets a 1-year HttpOnly cookie on GET)
//! - Fail-closed: if `HELIX_REMOTE_TOKEN` is unset, all remote/proxied requests receive 401.

use std::net::SocketAddr;

use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

pub const TOKEN_COOKIE: &str = "helix_token";
pub const TOKEN_ENV: &str = "HELIX_REMOTE_TOKEN";
const COOKIE_MAX_AGE: u64 = 60 * 60 * 24 * 365;

const PROXY_HEADERS: &[&str] = &[
    "tailscale-user-login",
    "tailscale-user-name",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-real-ip",
    "forwarded",
    "cf-connecting-ip",
    "cf-ray",
];

pub fn configured_token() -> String {
    std::env::var(TOKEN_ENV)
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn is_proxied(headers: &HeaderMap) -> bool {
    PROXY_HEADERS.iter().any(|h| headers.contains_key(*h))
}

pub fn is_direct_local(peer: Option<SocketAddr>, headers: &HeaderMap) -> bool {
    if is_proxied(headers) {
        return false;
    }
    peer.is_some_and(|addr| addr.ip().is_loopback())
}

fn extract_query_token(uri: &Uri) -> Option<String> {
    let q = uri.query()?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "token"
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == TOKEN_COOKIE
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    AllowedLocal,
    AllowedToken { set_cookie: bool },
    Denied,
}

pub fn check_auth(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    uri: &Uri,
    expected_token: &str,
) -> AuthOutcome {
    if is_direct_local(peer, headers) {
        return AuthOutcome::AllowedLocal;
    }
    if expected_token.is_empty() {
        return AuthOutcome::Denied;
    }
    if let Some(tok) = extract_bearer_token(headers)
        && constant_time_eq(&tok, expected_token)
    {
        return AuthOutcome::AllowedToken { set_cookie: false };
    }
    if let Some(tok) = extract_query_token(uri)
        && constant_time_eq(&tok, expected_token)
    {
        return AuthOutcome::AllowedToken { set_cookie: true };
    }
    if let Some(tok) = extract_cookie_token(headers)
        && constant_time_eq(&tok, expected_token)
    {
        return AuthOutcome::AllowedToken { set_cookie: false };
    }
    AuthOutcome::Denied
}

pub fn attach_token_cookie(resp: &mut Response, token: &str, secure: bool) {
    let sec = if secure { "; Secure" } else { "" };
    let val = format!(
        "{TOKEN_COOKIE}={token}; Path=/; Max-Age={COOKIE_MAX_AGE}; HttpOnly; SameSite=Lax{sec}"
    );
    if let Ok(hv) = HeaderValue::from_str(&val) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
}

pub fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        "Unauthorized: provide HELIX_REMOTE_TOKEN via Bearer header, cookie, or ?token=...",
    )
        .into_response()
}
