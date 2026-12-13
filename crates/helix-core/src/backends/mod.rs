//! Pluggable intelligence backends for Helix.

pub mod agy;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub session_id: String,
    pub prompt: String,
    pub model: String,
    pub effort: String,
    pub domains: Vec<String>,
    pub mode: String,
    pub timeout_s: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnEvent {
    pub kind: String, // "route" | "text_delta" | "tool_start" | "tool_result" | "speech_chunk"
    pub data: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnResponse {
    pub text: String,
    pub model: String,
    pub conversation_id: String,
    pub tool_events: Vec<String>,
    pub usage: BTreeMap<String, i64>,
    pub duration_s: f64,
    pub error: String,
}

pub type EventSink = Arc<dyn Fn(TurnEvent) + Send + Sync>;

#[async_trait]
pub trait IntelligenceBackend: Send + Sync {
    fn name(&self) -> &'static str;

    async fn run_turn(&self, request: TurnRequest, on_event: Option<EventSink>) -> TurnResponse;

    async fn reset_session(&self, session_id: &str);

    /// Abort any in-flight worker process for this session while keeping conversation_id.
    async fn cancel_turn(&self, _session_id: &str) {}

    /// Optionally pre-spawn a warm persistent worker for low first-turn latency.
    async fn warm_worker(&self, _session_id: &str, _model: &str, _effort: &str) {}

    async fn close(&self);
}
