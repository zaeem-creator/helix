//! WebSocket handlers for live chat sessions and persistent Core/Body node mesh RPC.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{RwLock, broadcast, mpsc};

use helix_core::backends::TurnEvent;

use crate::mesh::ConnectedNodeInfo;
use crate::routes::uploads::{build_project_files_context, build_turn_attachments_context};
use crate::{AppState, LiveStep, LiveTurnHandle, LiveTurnSnapshot};

pub(crate) const GENERAL_SESSION: &str = "project:general";
const GENERAL_IDLE_RESET_SECS: f64 = 4.0 * 3600.0;

#[derive(Deserialize)]
pub(crate) struct WsQuery {
    #[serde(default = "default_session")]
    session: String,
    #[serde(default)]
    fresh_general: Option<u8>,
}

fn default_session() -> String {
    "dashboard".into()
}

async fn maybe_expire_general_session(state: &AppState, session: &str) {
    if session != GENERAL_SESSION {
        return;
    }
    if let Ok(Some(last_ts)) = state.runtime.knowledge.last_turn_at(GENERAL_SESSION) {
        let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
        if now - last_ts >= GENERAL_IDLE_RESET_SECS {
            state.runtime.reset_session(GENERAL_SESSION).await;
        }
    }
}

fn infer_device_from_ua(ua: &str) -> (&'static str, &'static str, &'static str) {
    let low = ua.to_lowercase();
    if low.contains("iphone") {
        ("iphone", "ios", "mobile_browser")
    } else if low.contains("ipad") {
        ("ipad", "ipados", "tablet_browser")
    } else if low.contains("android") {
        ("android", "android", "mobile_browser")
    } else if low.contains("windows") {
        if low.contains("tauri") {
            ("laptop", "windows", "desktop_app")
        } else {
            ("laptop", "windows", "web_browser")
        }
    } else if low.contains("macintosh") || low.contains("mac os x") {
        ("mac", "macos", "web_browser")
    } else if low.contains("linux") {
        ("linux", "linux", "web_browser")
    } else {
        ("browser", "unknown", "web_browser")
    }
}

pub fn build_device_context(frame: &Value, ua: &str) -> String {
    let (ua_dev, ua_plat, ua_client) = infer_device_from_ua(ua);
    let info = frame.get("device_info");
    let raw_origin = frame
        .get("origin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let device = info
        .and_then(|d| d.get("device").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(raw_origin)
        .unwrap_or(ua_dev);
    let platform = info
        .and_then(|d| d.get("platform").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ua_plat);
    let client = info
        .and_then(|d| d.get("client").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ua_client);
    let viewport = info
        .and_then(|d| d.get("viewport").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("");
    let is_mobile = info
        .and_then(|d| d.get("mobile").and_then(Value::as_bool))
        .unwrap_or_else(|| matches!(platform, "ios" | "android") || device == "iphone");

    let guidance = match (platform, device, is_mobile) {
        ("windows", _, _) | (_, "laptop", false) => {
            "The user is messaging from their Windows laptop (Body node=\"laptop\"). \"Here\", \"this computer\", \"my screen\", \"open this\", \"give it to me\", and local apps/Chrome/files/printing refer to the Windows laptop: use nodes_call(node=\"laptop\", ...) for local actions there or attach downloadable links via /api/uploads. Thinking, memory, Gmail, Calendar, Brightspace, CAD, and Core shell run on the Mac mini as usual."
        }
        ("ios", "iphone", _) | (_, "iphone", _) | ("android", _, true) | (_, _, true) => {
            "The user is messaging from a mobile phone (small portrait screen). Keep responses compact and scannable (avoid wide multi-column tables). Do not try to open desktop apps on the phone screen; provide clickable links or downloadable /api/uploads attachments. Only call nodes_call(node=\"laptop\", ...) if the laptop is specifically mentioned."
        }
        ("ipados", _, _) | (_, "ipad", _) => {
            "The user is messaging from an iPad. Provide clickable links or downloadable /api/uploads attachments rather than trying to open desktop windows locally unless the laptop or Mac is specified."
        }
        ("macos", _, _) | (_, "mac", _) => {
            "The user is messaging from macOS (Mac mini Core). Local macOS tools, Chrome, apps, and files run directly on this machine."
        }
        _ => {
            "The user is messaging from a web browser. Use Core tools on Mac mini and call nodes_call(node=\"laptop\", ...) whenever asked to act on the Windows laptop."
        }
    };

    if viewport.is_empty() {
        format!(
            "<device from=\"{device}\" platform=\"{platform}\" client=\"{client}\">{guidance}</device>"
        )
    } else {
        format!(
            "<device from=\"{device}\" platform=\"{platform}\" client=\"{client}\" viewport=\"{viewport}\">{guidance}</device>"
        )
    }
}

pub(crate) async fn chat_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<WsQuery>,
) -> Response {
    let fresh_general = q.fresh_general == Some(1);
    let ua = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    ws.on_upgrade(move |socket| handle_chat_ws(socket, state, q.session, fresh_general, ua))
}

async fn send_session_snapshot(
    state: &AppState,
    out_tx: &mpsc::UnboundedSender<String>,
    session: &str,
) {
    if let Ok(turns) = state.runtime.knowledge.recent_turns(session, 50) {
        let frame = json!({ "type": "history", "session": session, "turns": turns });
        let _ = out_tx.send(frame.to_string());
    }
    let active_snap = state
        .live_turns
        .read()
        .await
        .get(session)
        .and_then(|h| h.snapshot.lock().ok().map(|s| s.clone()));
    if let Some(snap) = active_snap {
        let frame = json!({
            "type": "turn_resume",
            "session": session,
            "turn": snap,
        });
        let _ = out_tx.send(frame.to_string());
    }
    if let Some(pending) = state.pending_restart.read().await.clone() {
        let frame = json!({
            "type": "core_restarting",
            "session": "*",
            "target_session": pending.session_id,
            "reason": pending.reason,
            "changes": pending.changes,
            "status": pending.status,
        });
        let _ = out_tx.send(frame.to_string());
    }
}

async fn abort_live_turn(state: &AppState, session: &str) {
    let removed = state.live_turns.write().await.remove(session);
    if let Some(handle) = removed {
        handle
            .cancel_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        handle.handle.abort();
    }
    let rt = state.runtime.clone();
    let sess = session.to_string();
    tokio::spawn(async move {
        rt.cancel_session(&sess).await;
    });
}

async fn handle_chat_ws(
    socket: WebSocket,
    state: AppState,
    default_session: String,
    fresh_general: bool,
    user_agent: String,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let watched_session = Arc::new(RwLock::new(default_session.clone()));
    let watched_for_writer = watched_session.clone();
    let mut bcast_rx = state.ws_tx.subscribe();

    let writer = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(20));
        keepalive.tick().await;
        loop {
            tokio::select! {
                maybe = out_rx.recv() => {
                    let Some(msg) = maybe else { break; };
                    if ws_tx.send(Message::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                bcast = bcast_rx.recv() => {
                    match bcast {
                        Ok(msg) => {
                            let allow = serde_json::from_str::<Value>(&msg)
                                .ok()
                                .and_then(|v| v.get("session").and_then(Value::as_str).map(str::to_string))
                                .is_none_or(|s| {
                                    s.is_empty() || s == "*" || {
                                        watched_for_writer
                                            .try_read()
                                            .map(|cur| *cur == s)
                                            .unwrap_or(false)
                                    }
                                });
                            if allow && ws_tx.send(Message::Text(msg.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = keepalive.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    if fresh_general && !state.live_turns.read().await.contains_key(GENERAL_SESSION) {
        state.runtime.reset_session(GENERAL_SESSION).await;
    } else if !state.live_turns.read().await.contains_key(&default_session) {
        maybe_expire_general_session(&state, &default_session).await;
    }

    // Immediately push synced session history + any live in-progress turn / restart banner
    send_session_snapshot(&state, &out_tx, &default_session).await;

    while let Some(Ok(msg)) = ws_rx.next().await {
        let Message::Text(raw) = msg else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let kind = frame.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "reset_session" {
            let target_sess = frame
                .get("session")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(GENERAL_SESSION)
                .to_string();
            abort_live_turn(&state, &target_sess).await;
            state.runtime.reset_session(&target_sess).await;
            let _ = out_tx.send(
                json!({ "type": "history", "session": target_sess, "turns": [] }).to_string(),
            );
            continue;
        }
        if kind == "cancel" {
            let cur_watched = watched_session.read().await.clone();
            let cancel_sess = frame
                .get("session")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(cur_watched);
            abort_live_turn(&state, &cancel_sess).await;
            state.broadcast_json(json!({ "type": "cancelled", "session": cancel_sess }));
            continue;
        }
        if kind == "switch_session" {
            let next_sess = frame
                .get("session")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&default_session)
                .to_string();
            *watched_session.write().await = next_sess.clone();
            if !state.live_turns.read().await.contains_key(&next_sess) {
                maybe_expire_general_session(&state, &next_sess).await;
            }
            send_session_snapshot(&state, &out_tx, &next_sess).await;
            if state.runtime.config.node.role.eq_ignore_ascii_case("core") {
                let rt_warm = state.runtime.clone();
                let sess_warm = next_sess;
                tokio::spawn(async move {
                    rt_warm.warm_session(&sess_warm).await;
                });
            }
            continue;
        }
        if kind != "chat" {
            continue;
        }
        let raw_text = frame
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let session = frame
            .get("session")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&default_session)
            .to_string();
        *watched_session.write().await = session.clone();

        // Abort any stale running turn in this same session before starting the new turn
        if state.live_turns.read().await.contains_key(&session) {
            abort_live_turn(&state, &session).await;
        }

        maybe_expire_general_session(&state, &session).await;
        let channel = frame
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or("chat")
            .to_string();
        let (att_ctx, att_md) = build_turn_attachments_context(
            &state.runtime.config,
            frame.get("attachments").and_then(Value::as_array),
        );
        if raw_text.is_empty() && att_ctx.is_empty() {
            continue;
        }
        let text = match (raw_text.is_empty(), att_md.is_empty()) {
            (false, true) => raw_text.clone(),
            (true, false) => format!("{att_md}\n\nPlease inspect the attached file(s)."),
            (false, false) => format!("{att_md}\n\n{raw_text}"),
            (true, true) => continue,
        };
        let mut origin_parts: Vec<String> = Vec::new();
        let dev_ctx = build_device_context(&frame, &user_agent);
        if !dev_ctx.is_empty() {
            origin_parts.push(dev_ctx);
        }
        let live_ctx = crate::ambient::format_live_state_block(&state).await;
        if !live_ctx.is_empty() {
            origin_parts.push(live_ctx);
        }
        if let Some(slug) = session.strip_prefix("project:") {
            let pfiles = build_project_files_context(&state.runtime.config, slug);
            if !pfiles.is_empty() {
                origin_parts.push(pfiles);
            }
        }
        if !att_ctx.is_empty() {
            origin_parts.push(att_ctx);
        }
        let origin = origin_parts.join("\n");

        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let user_preview: String = raw_text.chars().take(120).collect();
        let snapshot = Arc::new(std::sync::Mutex::new(LiveTurnSnapshot {
            session: session.clone(),
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            tier: "routing".into(),
            model: String::new(),
            phase: "thinking".into(),
            current_tool: String::new(),
            steps: Vec::new(),
            partial_text: String::new(),
            user_preview,
        }));

        let ws_evt = state.ws_tx.clone();
        let flag_evt = cancelled.clone();
        let snap_evt = snapshot.clone();
        let sess_evt = session.clone();
        let sink = Arc::new(move |evt: TurnEvent| {
            if flag_evt.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let payload = match evt.kind.as_str() {
                "route" => {
                    if let Ok(mut s) = snap_evt.lock() {
                        s.tier = evt.data["tier"].as_str().unwrap_or("").to_string();
                        s.model = evt.data["model"].as_str().unwrap_or("").to_string();
                        s.phase = "thinking".into();
                    }
                    json!({
                        "type": "route",
                        "session": sess_evt,
                        "tier": evt.data["tier"],
                        "model": evt.data["model"],
                        "reason": evt.data["reason"],
                        "suggested_agents": evt.data.get("suggested_agents").cloned().unwrap_or_else(|| json!([])),
                    })
                }
                "tool_start" => {
                    let tname = evt.data["name"].as_str().unwrap_or("tool").to_string();
                    let tparams = evt.data.get("params").cloned();
                    if let Ok(mut s) = snap_evt.lock() {
                        s.phase = "executing".into();
                        s.current_tool = tname.clone();
                        s.steps.push(LiveStep {
                            name: tname.clone(),
                            status: "running".into(),
                            params: tparams.clone(),
                        });
                    }
                    json!({
                        "type": "tool_start",
                        "session": sess_evt,
                        "name": tname,
                        "params": tparams.unwrap_or(Value::Null),
                    })
                }
                "tool_result" => {
                    let tname = evt.data["name"].as_str().unwrap_or("tool").to_string();
                    let ok = evt.data["ok"].as_bool().unwrap_or(true);
                    if let Ok(mut s) = snap_evt.lock() {
                        s.current_tool.clear();
                        if let Some(step) = s
                            .steps
                            .iter_mut()
                            .rev()
                            .find(|st| st.name == tname && st.status == "running")
                        {
                            step.status = if ok { "ok".into() } else { "err".into() };
                        }
                    }
                    json!({
                        "type": "tool_result",
                        "session": sess_evt,
                        "name": tname,
                        "ok": ok,
                    })
                }
                "text_delta" => {
                    let delta = evt.data["text"].as_str().unwrap_or("");
                    if let Ok(mut s) = snap_evt.lock() {
                        s.phase = "streaming".into();
                        s.partial_text.push_str(delta);
                    }
                    json!({ "type": "delta", "session": sess_evt, "text": delta })
                }
                "speech_chunk" => json!({
                    "type": "speech_chunk",
                    "session": sess_evt,
                    "text": evt.data["text"],
                }),
                _ => return,
            };
            let _ = ws_evt.send(payload.to_string());
        });

        let state_run = state.clone();
        let flag_done = cancelled.clone();
        let sess_run = session.clone();
        let handle = tokio::spawn(async move {
            let outcome = state_run
                .runtime
                .ask(&sess_run, &text, &channel, &origin, Some(sink))
                .await;
            {
                let mut map = state_run.live_turns.write().await;
                let matches_self = map
                    .get(&sess_run)
                    .is_some_and(|h| Arc::ptr_eq(&h.cancel_flag, &flag_done));
                if matches_self {
                    map.remove(&sess_run);
                }
            }
            if flag_done.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let reply_frame = json!({
                "type": "reply",
                "session": outcome.session_id,
                "text": outcome.reply,
                "spoken": outcome.spoken,
                "expects_reply": outcome.expects_reply,
                "model": outcome.model,
                "tier": outcome.tier,
                "duration_s": outcome.duration_s,
                "pending_action": outcome.pending_action,
                "pending_spoken": outcome.pending_spoken,
                "error": outcome.error,
            });
            state_run.broadcast_json(reply_frame);
        });

        state.live_turns.write().await.insert(
            session,
            LiveTurnHandle {
                snapshot,
                cancel_flag: cancelled,
                handle,
            },
        );
    }

    // IMPORTANT: Do NOT abort live_turns on WebSocket disconnect.
    // Turns stay alive on Core across page refreshes, iOS app switches, and brief network drops,
    // and automatically re-attach with `turn_resume` when the client reconnects.
    drop(out_tx);
    let _ = writer.await;
}

// Persistent Node Mesh WS

pub(crate) async fn node_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> Response {
    ws.on_upgrade(move |socket| handle_node_ws(socket, state))
}

async fn handle_node_ws(socket: WebSocket, state: AppState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let writer = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(20));
        keepalive.tick().await;
        loop {
            tokio::select! {
                maybe = out_rx.recv() => {
                    let Some(msg) = maybe else { break; };
                    if ws_tx.send(Message::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                _ = keepalive.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    type PendingRpcMap =
        Arc<tokio::sync::Mutex<BTreeMap<String, tokio::sync::oneshot::Sender<Value>>>>;

    let mut registered_name = String::new();
    let mut pending_map: Option<PendingRpcMap> = None;

    while let Some(Ok(msg)) = ws_rx.next().await {
        let Message::Text(raw) = msg else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        match frame.get("type").and_then(Value::as_str).unwrap_or("") {
            "hello" => {
                let name = frame
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("node")
                    .to_string();
                let platform = frame
                    .get("platform")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let tools: Vec<String> = frame
                    .get("tools")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let info = ConnectedNodeInfo {
                    name: name.clone(),
                    platform,
                    tool_count: tools.len(),
                    tools,
                };
                pending_map = Some(state.nodes.register(info, out_tx.clone()).await);
                registered_name = name;
            }
            "rpc_result" => {
                if let Some(pm) = &pending_map
                    && let Some(id) = frame.get("id").and_then(Value::as_str)
                    && let Some(tx) = pm.lock().await.remove(id)
                {
                    let _ = tx.send(frame.get("result").cloned().unwrap_or_else(|| json!({})));
                }
            }
            _ => {}
        }
    }

    if !registered_name.is_empty() {
        state.nodes.unregister(&registered_name).await;
    }
    drop(out_tx);
    let _ = writer.await;
}

/// Persistent WebSocket endpoint (`/ws/chrome`) for the Manifest V3 Helix Chrome Extension.
pub(crate) async fn chrome_ws_handler(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(handle_chrome_ws)
}

async fn handle_chrome_ws(socket: WebSocket) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let writer = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(20));
        keepalive.tick().await;
        loop {
            tokio::select! {
                msg = out_rx.recv() => {
                    let Some(msg) = msg else { break; };
                    if ws_tx.send(Message::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                _ = keepalive.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let bridge = helix_core::adapters::chrome::extension_bridge();
    let mut conn_seq: Option<u64> = None;

    while let Some(Ok(msg)) = ws_rx.next().await {
        let Message::Text(raw) = msg else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        match frame.get("type").and_then(Value::as_str).unwrap_or("") {
            "hello" => {
                let ver = frame
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("1.0")
                    .to_string();
                let seq = bridge.attach(out_tx.clone(), ver).await;
                conn_seq = Some(seq);
                let _ = out_tx.send(json!({ "type": "welcome", "ok": true }).to_string());
            }
            "ping" => {
                if conn_seq.is_none() {
                    let seq = bridge.attach(out_tx.clone(), "1.0".into()).await;
                    conn_seq = Some(seq);
                }
                let _ = out_tx.send(json!({ "type": "pong" }).to_string());
            }
            "rpc_result" => {
                if let Some(id) = frame.get("id").and_then(Value::as_str) {
                    let res = frame.get("result").cloned().unwrap_or_else(|| json!({}));
                    bridge.handle_result(id, res).await;
                }
            }
            _ => {}
        }
    }

    if let Some(seq) = conn_seq {
        bridge.detach(seq).await;
    }
    drop(out_tx);
    let _ = writer.await;
}
