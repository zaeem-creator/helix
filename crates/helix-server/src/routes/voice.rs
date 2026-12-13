//! Local voice-models HTTP proxy (health, TTS, STT).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;

pub(crate) async fn voice_models_health(
    State(state): State<AppState>,
) -> (StatusCode, Json<Value>) {
    let base = state
        .runtime
        .config
        .voice
        .models_url
        .trim()
        .trim_end_matches('/');
    if base.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "voice_models_unconfigured" })),
        );
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap_or_default();
    match client.get(format!("{base}/health")).send().await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => (StatusCode::OK, Json(v)),
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": e.to_string() })),
            ),
        },
        Ok(r) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "status": r.status().as_u16() })),
        ),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct VoiceTtsReq {
    text: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
}

pub(crate) async fn voice_tts_proxy(
    State(state): State<AppState>,
    Json(req): Json<VoiceTtsReq>,
) -> Response {
    let base = state
        .runtime
        .config
        .voice
        .models_url
        .trim()
        .trim_end_matches('/');
    if base.is_empty() || req.text.trim().is_empty() {
        return (StatusCode::SERVICE_UNAVAILABLE, "voice_tts_unavailable").into_response();
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    let payload = json!({
        "text": req.text,
        "voice": req.voice.unwrap_or_else(|| state.runtime.config.voice.tts_voice.clone()),
        "speed": req.speed.unwrap_or(state.runtime.config.voice.tts_speed),
    });
    match client
        .post(format!("{base}/tts"))
        .json(&payload)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.bytes().await {
            Ok(wav) => (
                StatusCode::OK,
                [("Content-Type", "audio/wav"), ("Cache-Control", "no-store")],
                wav,
            )
                .into_response(),
            Err(_) => (StatusCode::BAD_GATEWAY, "tts_read_failed").into_response(),
        },
        _ => (StatusCode::SERVICE_UNAVAILABLE, "tts_backend_unavailable").into_response(),
    }
}

pub(crate) async fn voice_stt_proxy(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    let base = state
        .runtime
        .config
        .voice
        .models_url
        .trim()
        .trim_end_matches('/');
    if base.is_empty() || body.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "stt_unavailable" })),
        );
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap_or_default();
    match client
        .post(format!("{base}/stt"))
        .header("Content-Type", "audio/wav")
        .body(body)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => (StatusCode::OK, Json(v)),
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": e.to_string() })),
            ),
        },
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "stt_backend_unavailable" })),
        ),
    }
}
