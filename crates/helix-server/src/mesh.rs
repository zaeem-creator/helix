//! Persistent Core <-> Body WebSocket node mesh and same-room wake-word arbitration.
//!
//! Improvements over Jarvis:
//! - Bodies keep ONE persistent authenticated WebSocket open to Core (`/ws/node`) instead of
//!   reconnecting per turn, allowing Core to call Windows laptop tools cleanly over Tailscale.
//! - Same-room wake-word arbitration (`WakeArbitrator`) settles competing "hey helix" triggers
//!   within 80 ms so the Mac mini and Windows laptop never both answer at once.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tracing::{info, warn};
use uuid::Uuid;

use helix_core::runtime::TurnRuntime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedNodeInfo {
    pub name: String,
    pub platform: String,
    pub tool_count: usize,
    pub tools: Vec<String>,
}

struct NodeHandle {
    info: ConnectedNodeInfo,
    tx: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<BTreeMap<String, oneshot::Sender<Value>>>>,
}

#[derive(Default, Clone)]
pub struct NodeHub {
    nodes: Arc<Mutex<BTreeMap<String, NodeHandle>>>,
}

impl NodeHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(
        &self,
        info: ConnectedNodeInfo,
        tx: mpsc::UnboundedSender<String>,
    ) -> Arc<Mutex<BTreeMap<String, oneshot::Sender<Value>>>> {
        let pending = Arc::new(Mutex::new(BTreeMap::new()));
        let handle = NodeHandle {
            info: info.clone(),
            tx,
            pending: pending.clone(),
        };
        self.nodes.lock().await.insert(info.name.clone(), handle);
        info!(
            "mesh: node '{}' connected ({}, {} tools)",
            info.name, info.platform, info.tool_count
        );
        pending
    }

    pub async fn unregister(&self, name: &str) {
        if self.nodes.lock().await.remove(name).is_some() {
            info!("mesh: node '{}' disconnected", name);
        }
    }

    pub async fn list(&self) -> Vec<ConnectedNodeInfo> {
        self.nodes
            .lock()
            .await
            .values()
            .map(|h| h.info.clone())
            .collect()
    }

    /// Invoke a tool on a connected Body over its persistent WebSocket link.
    pub async fn call_node(
        &self,
        node_name: &str,
        tool: &str,
        params: Value,
        confirmed: bool,
        timeout: Duration,
    ) -> Value {
        let (tx, pending) = {
            let map = self.nodes.lock().await;
            let Some(h) = map.get(node_name) else {
                return json!({ "ok": false, "error": format!("node_offline:{node_name}") });
            };
            (h.tx.clone(), h.pending.clone())
        };

        let req_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let (otx, orx) = oneshot::channel();
        pending.lock().await.insert(req_id.clone(), otx);

        let frame = json!({
            "type": "rpc_call",
            "id": req_id,
            "tool": tool,
            "params": params,
            "confirmed": confirmed,
        });
        if tx.send(frame.to_string()).is_err() {
            pending.lock().await.remove(&req_id);
            return json!({ "ok": false, "error": format!("node_send_failed:{node_name}") });
        }

        match tokio::time::timeout(timeout, orx).await {
            Ok(Ok(val)) => val,
            Ok(Err(_)) => json!({ "ok": false, "error": "node_rpc_dropped" }),
            Err(_) => {
                pending.lock().await.remove(&req_id);
                json!({ "ok": false, "error": "node_rpc_timeout" })
            }
        }
    }
}

// Room Wake-Word Arbitration

#[derive(Debug, Clone, Deserialize)]
pub struct WakeClaim {
    pub node: String,
    pub rms_db: f32,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeDecision {
    pub winner: String,
    pub accepted: bool,
    pub window_ms: u64,
}

struct ActiveWindow {
    started: Instant,
    best_node: String,
    best_score: f32,
}

#[derive(Clone)]
pub struct WakeArbitrator {
    window: Duration,
    state: Arc<Mutex<Option<ActiveWindow>>>,
}

impl WakeArbitrator {
    pub fn new(window_ms: u64) -> Self {
        Self {
            window: Duration::from_millis(window_ms),
            state: Arc::new(Mutex::new(None)),
        }
    }

    /// Record a wake claim, wait out the short arbitration window, and report whether this node won.
    pub async fn claim(&self, claim: WakeClaim) -> WakeDecision {
        // Composite score prefers clearer mic energy + higher wake confidence
        let score = claim.confidence * 100.0 + claim.rms_db;
        let wait_for = {
            let mut guard = self.state.lock().await;
            let now = Instant::now();
            let expired = guard
                .as_ref()
                .is_none_or(|w| now.duration_since(w.started) > self.window * 2);
            if expired {
                *guard = Some(ActiveWindow {
                    started: now,
                    best_node: claim.node.clone(),
                    best_score: score,
                });
                self.window
            } else if let Some(w) = guard.as_mut() {
                if score > w.best_score {
                    w.best_score = score;
                    w.best_node = claim.node.clone();
                }
                self.window.saturating_sub(now.duration_since(w.started))
            } else {
                self.window
            }
        };

        if !wait_for.is_zero() {
            tokio::time::sleep(wait_for).await;
        }

        let winner = self
            .state
            .lock()
            .await
            .as_ref()
            .map(|w| w.best_node.clone())
            .unwrap_or_else(|| claim.node.clone());
        WakeDecision {
            accepted: winner == claim.node,
            winner,
            window_ms: self.window.as_millis() as u64,
        }
    }
}

// Thin Body Persistent Client

pub fn core_ws_url(core_http_url: &str) -> String {
    let base = core_http_url.trim().trim_end_matches('/');
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws/node")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws/node")
    } else {
        format!("wss://{base}/ws/node")
    }
}

/// Keeps a persistent reconnecting WebSocket from a Thin Body (`laptop`) to Core (`core-node`).
pub async fn run_body_connector(runtime: Arc<TurnRuntime>, core_url: String, token: String) {
    let url = core_ws_url(&core_url);
    let node_name = if runtime.config.node.name.is_empty() {
        "body".to_string()
    } else {
        runtime.config.node.name.clone()
    };

    loop {
        let Ok(mut req) = url.as_str().into_client_request() else {
            warn!("mesh body: invalid core URL {url}");
            return;
        };
        if !token.is_empty()
            && let Ok(hv) = format!("Bearer {token}").parse()
        {
            req.headers_mut().insert("Authorization", hv);
        }

        match tokio_tungstenite::connect_async(req).await {
            Ok((ws, _)) => {
                info!("mesh body: connected to Core at {url}");
                let (mut write, mut read) = ws.split();
                let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
                let writer = tokio::spawn(async move {
                    while let Some(frame) = out_rx.recv().await {
                        if write.send(frame).await.is_err() {
                            break;
                        }
                    }
                });

                let tools: Vec<String> = runtime.registry.names().into_iter().collect();
                let hello = json!({
                    "type": "hello",
                    "name": node_name,
                    "platform": std::env::consts::OS,
                    "tools": tools,
                });
                if out_tx
                    .send(Message::Text(hello.to_string().into()))
                    .is_err()
                {
                    writer.abort();
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }

                while let Some(Ok(msg)) = read.next().await {
                    match msg {
                        Message::Ping(data) => {
                            let _ = out_tx.send(Message::Pong(data));
                        }
                        Message::Close(_) => break,
                        Message::Text(txt) => {
                            let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
                                continue;
                            };
                            if frame.get("type").and_then(Value::as_str) == Some("rpc_call") {
                                let req_id = frame
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let tool = frame
                                    .get("tool")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let params =
                                    frame.get("params").cloned().unwrap_or_else(|| json!({}));
                                let confirmed = frame
                                    .get("confirmed")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                let rt = runtime.clone();
                                let tx = out_tx.clone();
                                tokio::spawn(async move {
                                    let (result, _) = rt
                                        .safety
                                        .execute_registry_tool(
                                            &tool, params, "core-rpc", "core", confirmed,
                                        )
                                        .await;
                                    let reply = json!({
                                        "type": "rpc_result",
                                        "id": req_id,
                                        "result": result,
                                    });
                                    let _ = tx.send(Message::Text(reply.to_string().into()));
                                });
                            }
                        }
                        _ => {}
                    }
                }
                writer.abort();
                warn!("mesh body: connection to Core dropped; reconnecting in 5s");
            }
            Err(e) => {
                warn!("mesh body: Core unreachable ({e}); retrying in 10s");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
