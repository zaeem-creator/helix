//! Helix Axum HTTP and WebSocket server.
//!
//! Hosts the desktop/mobile web app, Knowledge and CAD Studio APIs, fail-closed
//! Tailscale authentication, persistent Core/Body node mesh, wake arbitration,
//! Streamable HTTP MCP server, 24/7 autonomy scheduler, and macOS iMessage bridge.

pub mod ambient;
pub mod atrium;
pub mod auth;
pub mod autonomy;
pub mod imessage;
pub mod mcp;
pub mod mesh;
pub mod restart;
pub mod routes;
pub mod scheduler;
pub mod ws;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{RwLock, broadcast};
use tracing::info;

use helix_core::runtime::TurnRuntime;

use crate::auth::{
    AuthOutcome, attach_token_cookie, check_auth, configured_token, unauthorized_response,
};
use crate::mesh::{NodeHub, WakeArbitrator, WakeClaim};
use crate::scheduler::{SchedulerState, run_core_scheduler};

pub use crate::ws::build_device_context;

pub(crate) fn default_true() -> bool {
    true
}

const APP_HTML: &str = include_str!("../assets/app.html");
const ATRIUM_ADMIN_JS: &str = include_str!("../assets/atrium_admin.js");
const CAD_STUDIO_JS: &str = include_str!("../assets/cad_studio.js");
const APPLE_TOUCH_ICON: &[u8] = include_bytes!("../assets/apple-touch-icon.png");

#[derive(Clone, Debug, Serialize)]
pub struct LiveStep {
    pub name: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LiveTurnSnapshot {
    pub session: String,
    pub started_at_ms: i64,
    pub tier: String,
    pub model: String,
    pub phase: String,
    pub current_tool: String,
    pub steps: Vec<LiveStep>,
    pub partial_text: String,
    pub user_preview: String,
}

pub struct LiveTurnHandle {
    pub snapshot: Arc<std::sync::Mutex<LiveTurnSnapshot>>,
    pub cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    pub handle: tokio::task::JoinHandle<()>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingRestart {
    pub session_id: String,
    pub reason: String,
    pub changes: String,
    pub requested_at: String,
    #[serde(default = "default_true")]
    pub notify_imessage: bool,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone)]
pub struct AppState {
    pub runtime: Arc<TurnRuntime>,
    pub nodes: NodeHub,
    pub wake: WakeArbitrator,
    pub scheduler: SchedulerState,
    pub atrium_token: atrium::AtriumTokenStore,
    pub remote_token: String,
    pub started_at: Instant,
    pub ws_tx: broadcast::Sender<String>,
    pub live_turns: Arc<RwLock<HashMap<String, LiveTurnHandle>>>,
    pub pending_restart: Arc<RwLock<Option<PendingRestart>>>,
    pub imessage_status: Arc<RwLock<String>>,
    pub ambient: ambient::AmbientCache,
}

impl AppState {
    pub fn new(runtime: Arc<TurnRuntime>, remote_token: String) -> Self {
        let atrium_token = atrium::load_initial_atrium_token(&runtime.config.root_dir);
        let (ws_tx, _) = broadcast::channel(256);
        let init_im = if cfg!(target_os = "macos") && runtime.config.imessage.enabled {
            "starting".to_string()
        } else {
            "disabled".to_string()
        };
        Self {
            runtime,
            nodes: NodeHub::new(),
            wake: WakeArbitrator::new(80),
            scheduler: SchedulerState::default(),
            atrium_token,
            remote_token,
            started_at: Instant::now(),
            ws_tx,
            live_turns: Arc::new(RwLock::new(HashMap::new())),
            pending_restart: Arc::new(RwLock::new(None)),
            imessage_status: Arc::new(RwLock::new(init_im)),
            ambient: ambient::new_ambient_cache(),
        }
    }

    pub fn broadcast_json(&self, frame: Value) {
        let _ = self.ws_tx.send(frame.to_string());
    }
}

async fn auth_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let outcome = check_auth(peer, req.headers(), req.uri(), &state.remote_token);
    let secure = req
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"));

    match outcome {
        AuthOutcome::Denied => unauthorized_response(),
        AuthOutcome::AllowedLocal => next.run(req).await,
        AuthOutcome::AllowedToken { set_cookie } => {
            let mut resp = next.run(req).await;
            if set_cookie {
                attach_token_cookie(&mut resp, &state.remote_token, secure);
            }
            resp
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/", get(index_page))
        .route("/mobile", get(index_page))
        .route("/manifest.webmanifest", get(manifest))
        .route("/apple-touch-icon.png", get(apple_touch_icon))
        .route("/assets/atrium_admin.js", get(atrium_admin_js))
        .route("/assets/cad_studio.js", get(cad_studio_js))
        .route("/ws", get(ws::chat_ws_handler))
        .route("/ws/node", get(ws::node_ws_handler))
        .route("/ws/chrome", get(ws::chrome_ws_handler))
        .route("/mcp", post(mcp::mcp_handler))
        .route("/api/nodes", get(list_nodes))
        .route("/api/ambient", get(ambient_status))
        .route("/api/core/status", get(restart::core_live_status_api))
        .route("/api/core/restart", post(restart::core_restart_api))
        .route("/api/wake/claim", post(wake_claim))
        .route("/api/scheduler", get(routes::knowledge::scheduler_status))
        .route(
            "/api/scheduler/run-nightly",
            post(routes::knowledge::scheduler_run_nightly),
        )
        .route(
            "/api/scheduler/run-local-distill",
            post(routes::knowledge::scheduler_run_local_distill),
        )
        .route(
            "/api/scheduler/run-sentinel",
            post(routes::knowledge::scheduler_run_sentinel),
        )
        .route(
            "/api/scheduler/morning-brief",
            post(routes::knowledge::scheduler_run_morning_brief),
        )
        .route("/api/voice/health", get(routes::voice::voice_models_health))
        .route("/api/voice/tts", post(routes::voice::voice_tts_proxy))
        .route("/api/voice/stt", post(routes::voice::voice_stt_proxy))
        .route(
            "/api/projects",
            get(routes::knowledge::projects_list).post(routes::knowledge::projects_upsert),
        )
        .route(
            "/api/projects/{slug}",
            get(routes::knowledge::projects_get)
                .put(routes::knowledge::projects_update)
                .delete(routes::knowledge::projects_delete),
        )
        .route(
            "/api/projects/{slug}/files",
            get(routes::uploads::project_files_list)
                .post(routes::uploads::project_files_upload)
                .layer(DefaultBodyLimit::max(routes::uploads::MAX_UPLOAD_BYTES)),
        )
        .route(
            "/api/projects/{slug}/files/{id}",
            get(routes::uploads::project_files_serve).delete(routes::uploads::project_files_delete),
        )
        .route(
            "/api/uploads",
            post(routes::uploads::upload_file)
                .layer(DefaultBodyLimit::max(routes::uploads::MAX_UPLOAD_BYTES)),
        )
        .route(
            "/api/uploads/{id}",
            get(routes::uploads::upload_serve).delete(routes::uploads::upload_delete),
        )
        .route("/api/jobs", get(routes::knowledge::jobs_list))
        .route("/api/jobs/{id}", get(routes::knowledge::jobs_get))
        .route(
            "/api/jobs/{id}/cancel",
            post(routes::knowledge::jobs_cancel),
        )
        .route("/api/code/repos", get(routes::knowledge::code_repos))
        .route("/api/code/run", post(routes::knowledge::code_run_task))
        .route("/api/agents", get(routes::knowledge::agents_list_api))
        .route("/api/agents/sync", post(routes::knowledge::agents_sync_api))
        .route("/api/agents/{slug}", get(routes::knowledge::agents_get_api))
        .route(
            "/api/brightspace/status",
            get(routes::knowledge::brightspace_status_api),
        )
        .route(
            "/api/brightspace/url",
            post(routes::knowledge::brightspace_set_url_api)
                .delete(routes::knowledge::brightspace_clear_url_api),
        )
        .route(
            "/api/brightspace/sync",
            post(routes::knowledge::brightspace_sync_api),
        )
        .route(
            "/api/autonomy",
            get(routes::knowledge::autonomy_get_api).put(routes::knowledge::autonomy_put_api),
        )
        .route(
            "/api/autonomy/run/{mission}",
            post(routes::knowledge::autonomy_run_api),
        )
        .route(
            "/api/reminders",
            get(routes::knowledge::reminders_list_api).post(routes::knowledge::reminders_add_api),
        )
        .route(
            "/api/reminders/{id}",
            delete(routes::knowledge::reminders_delete_api),
        )
        .route("/api/cad/models", get(routes::cad::cad_models_list))
        .route("/api/cad/model/{name}", get(routes::cad::cad_model_get))
        .route("/api/cad/mesh/{name}", get(routes::cad::cad_mesh_binary))
        .route("/api/cad/scene", post(routes::cad::cad_scene_save))
        .route("/api/cad/script", post(routes::cad::cad_run_script_api))
        .route("/api/cad/boolean", post(routes::cad::cad_boolean_api))
        .route("/api/cad/dfm", post(routes::cad::cad_dfm_api))
        .route("/api/cad/render", post(routes::cad::cad_render_api))
        .route(
            "/api/cad/renders/{file}",
            get(routes::cad::cad_render_image),
        )
        .route("/api/cad/transform", post(routes::cad::cad_transform_mesh))
        .route(
            "/api/cad/upload/{name}",
            post(routes::cad::cad_upload_file)
                .layer(DefaultBodyLimit::max(routes::uploads::MAX_UPLOAD_BYTES)),
        )
        .route(
            "/api/cad/download/{name}",
            get(routes::cad::cad_download_file),
        )
        .route("/api/knowledge/stats", get(routes::knowledge::kb_stats))
        .route("/api/knowledge/topics", get(routes::knowledge::kb_topics))
        .route(
            "/api/knowledge/topic",
            get(routes::knowledge::kb_read_topic).put(routes::knowledge::kb_save_topic),
        )
        .route(
            "/api/knowledge/memories",
            get(routes::knowledge::kb_memories).post(routes::knowledge::kb_remember),
        )
        .route(
            "/api/knowledge/memories/{id}",
            delete(routes::knowledge::kb_archive_memory),
        )
        .route("/api/knowledge/recall", get(routes::knowledge::kb_recall))
        .route("/api/knowledge/export", post(routes::knowledge::kb_export))
        .route("/api/atrium/status", get(atrium::status))
        .route(
            "/api/atrium/token",
            post(atrium::set_token).delete(atrium::clear_token),
        )
        .route("/api/atrium/dashboard", get(atrium::dashboard))
        .route("/api/atrium/research-export", get(atrium::research_export))
        .route("/api/atrium/comp", post(atrium::comp_licence))
        .route("/api/atrium/ops/{*rest}", any(atrium::ops_proxy))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state)
}

async fn healthz(State(state): State<AppState>) -> Json<Value> {
    let stats = state.runtime.knowledge.stats().ok();
    let peers = state.nodes.list().await;
    let active_turns: Vec<LiveTurnSnapshot> = state
        .live_turns
        .read()
        .await
        .values()
        .filter_map(|h| h.snapshot.lock().ok().map(|s| s.clone()))
        .collect();
    let pending_restart = state.pending_restart.read().await.clone();
    let imessage_bridge = state.imessage_status.read().await.clone();
    Json(json!({
        "ok": true,
        "assistant": state.runtime.config.assistant.name,
        "role": state.runtime.config.node.role,
        "node": state.runtime.config.node.name,
        "uptime_s": state.started_at.elapsed().as_secs(),
        "connected_nodes": peers.len(),
        "imessage_bridge": imessage_bridge,
        "active_turns": active_turns,
        "pending_restart": pending_restart,
        "knowledge": stats,
    }))
}

async fn index_page() -> impl IntoResponse {
    (
        [("Cache-Control", "no-cache, must-revalidate")],
        Html(APP_HTML),
    )
}

async fn atrium_admin_js() -> impl IntoResponse {
    (
        [
            ("Content-Type", "application/javascript; charset=utf-8"),
            ("Cache-Control", "no-cache, must-revalidate"),
        ],
        ATRIUM_ADMIN_JS,
    )
}

async fn cad_studio_js() -> impl IntoResponse {
    (
        [
            ("Content-Type", "application/javascript; charset=utf-8"),
            ("Cache-Control", "no-cache, must-revalidate"),
        ],
        CAD_STUDIO_JS,
    )
}

async fn apple_touch_icon() -> impl IntoResponse {
    (
        [
            ("Content-Type", "image/png"),
            ("Cache-Control", "public, max-age=86400"),
        ],
        APPLE_TOUCH_ICON,
    )
}

async fn manifest() -> impl IntoResponse {
    (
        [("Content-Type", "application/manifest+json")],
        Json(json!({
            "name": "Helix",
            "short_name": "Helix",
            "start_url": "/",
            "scope": "/",
            "display": "standalone",
            "orientation": "portrait-primary",
            "background_color": "#070708",
            "theme_color": "#070708",
            "icons": [
                {
                    "src": "/apple-touch-icon.png",
                    "sizes": "180x180",
                    "type": "image/png",
                    "purpose": "any"
                }
            ]
        })),
    )
}

async fn list_nodes(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "ok": true, "nodes": state.nodes.list().await }))
}

async fn ambient_status(State(state): State<AppState>) -> Json<Value> {
    let snap = state.ambient.read().await.clone();
    Json(json!({ "ok": true, "ambient": snap }))
}

async fn wake_claim(State(state): State<AppState>, Json(claim): Json<WakeClaim>) -> Json<Value> {
    let decision = state.wake.claim(claim).await;
    Json(serde_json::to_value(decision).unwrap_or_else(|_| json!({ "accepted": false })))
}

/// Start the Helix server on `host:port`, along with Body mesh connector or Mac mini iMessage bridge.
pub async fn serve(runtime: Arc<TurnRuntime>, host: &str, port: u16) -> anyhow::Result<()> {
    let token = configured_token();
    let state = AppState::new(runtime.clone(), token.clone());
    let app = build_router(state.clone());

    // If this machine is a Body with a configured Core URL, open the persistent mesh link
    if runtime.config.node.role.eq_ignore_ascii_case("body")
        && !runtime.config.node.core_url.trim().is_empty()
    {
        let rt_c = runtime.clone();
        let url = runtime.config.node.core_url.clone();
        let tok = token.clone();
        tokio::spawn(async move {
            mesh::run_body_connector(rt_c, url, tok).await;
        });
    }

    // If this machine is Mac mini Core, launch pre-warming, 24/7 scheduler + optional iMessage bridge
    if runtime.config.node.role.eq_ignore_ascii_case("core") {
        let rt_w = runtime.clone();
        tokio::spawn(async move {
            rt_w.warm_core().await;
        });
        let amb_state = state.clone();
        tokio::spawn(async move {
            ambient::run_ambient_refresher(amb_state).await;
        });
        let rt_s = runtime.clone();
        let sched_state = state.scheduler.clone();
        let atrium_tok = state.atrium_token.clone();
        let ws_s = state.ws_tx.clone();
        tokio::spawn(async move {
            run_core_scheduler(rt_s, sched_state, atrium_tok, ws_s).await;
        });
        if runtime.config.imessage.enabled {
            let rt_c = runtime.clone();
            let im_st = state.imessage_status.clone();
            tokio::spawn(async move {
                imessage::run_imessage_bridge_with_status(rt_c, im_st).await;
            });
        }
    }

    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!("Helix server listening on http://{addr}");
    println!("Helix server ready at http://{addr} (Phone PWA: /mobile)");
    if runtime.config.node.role.eq_ignore_ascii_case("core") {
        let post_state = state.clone();
        tokio::spawn(async move {
            restart::run_post_restart_report(post_state).await;
        });
    }
    if token.is_empty() {
        println!(
            "Note: HELIX_REMOTE_TOKEN is unset; remote Tailscale requests will be denied (fail-closed)."
        );
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::{HeaderMap, HeaderValue, Uri};
    use rusqlite::Connection;
    use tempfile::tempdir;

    use crate::auth::{AuthOutcome, check_auth};
    use crate::imessage::{escape_applescript, is_sender_allowed, poll_chat_db};
    use crate::mesh::{WakeArbitrator, WakeClaim};
    use crate::{AppState, build_router};
    use helix_core::boot_runtime;
    use helix_core::config::HelixConfig;

    #[test]
    fn auth_fails_closed_for_proxied_and_tailscale_requests() {
        let local_peer = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5555));
        let empty_headers = HeaderMap::new();
        let uri: Uri = "/mobile".parse().unwrap();

        // Direct loopback allowed with zero token
        assert_eq!(
            check_auth(local_peer, &empty_headers, &uri, ""),
            AuthOutcome::AllowedLocal
        );

        // Tailscale Serve adds Tailscale-User-Login / X-Forwarded-For -> never treated as local
        let mut ts_headers = HeaderMap::new();
        ts_headers.insert(
            "tailscale-user-login",
            HeaderValue::from_static("user@tailnet"),
        );
        assert_eq!(
            check_auth(local_peer, &ts_headers, &uri, ""),
            AuthOutcome::Denied
        );
        assert_eq!(
            check_auth(local_peer, &ts_headers, &uri, "secret123"),
            AuthOutcome::Denied
        );

        // Query token succeeds and requests setting 1-year cookie
        let authed_uri: Uri = "/mobile?token=secret123".parse().unwrap();
        assert_eq!(
            check_auth(local_peer, &ts_headers, &authed_uri, "secret123"),
            AuthOutcome::AllowedToken { set_cookie: true }
        );

        // Bearer header succeeds
        ts_headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer secret123"),
        );
        assert_eq!(
            check_auth(local_peer, &ts_headers, &uri, "secret123"),
            AuthOutcome::AllowedToken { set_cookie: false }
        );
    }

    #[tokio::test]
    async fn wake_arbitrator_picks_strongest_mic_in_same_room() {
        let arb = WakeArbitrator::new(60);
        let (mac_res, laptop_res) = tokio::join!(
            arb.claim(WakeClaim {
                node: "mac".into(),
                rms_db: -28.0,
                confidence: 0.72,
            }),
            arb.claim(WakeClaim {
                node: "laptop".into(),
                rms_db: -14.0,
                confidence: 0.88,
            }),
        );
        assert_eq!(mac_res.winner, "laptop");
        assert!(!mac_res.accepted);
        assert_eq!(laptop_res.winner, "laptop");
        assert!(laptop_res.accepted);
    }

    #[test]
    fn imessage_bridge_filters_senders_and_escapes_applescript() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("chat.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
            CREATE TABLE message (ROWID INTEGER PRIMARY KEY, handle_id INTEGER, is_from_me INTEGER, text TEXT);
            INSERT INTO handle VALUES (1, '+1 (555) 555-0100');
            INSERT INTO handle VALUES (2, '+19998887777');
            INSERT INTO message VALUES (10, 1, 0, 'check my inbox');
            INSERT INTO message VALUES (11, 1, 1, 'my own outgoing reply');
            INSERT INTO message VALUES (12, 2, 0, 'stranger spam');
            ",
        )
        .unwrap();
        drop(conn);

        let allowed = vec!["+15555550100".to_string()];
        assert!(is_sender_allowed("+1 (555) 555-0100", &allowed));
        let (cursor, msgs) = poll_chat_db(&db, 0, &allowed).unwrap();
        assert_eq!(cursor, 12);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text, "check my inbox");
        assert_eq!(
            escape_applescript("hi \"user\"\nline2"),
            "hi \\\"user\\\"\\nline2"
        );
    }

    #[tokio::test]
    async fn server_healthz_knowledge_api_and_mobile_page_work_end_to_end() {
        let dir = tempdir().unwrap();
        let cfg = HelixConfig::for_root(dir.path());
        let rt = Arc::new(boot_runtime(cfg).unwrap());
        let state = AppState::new(rt, "tok-test".into());
        let app = build_router(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let base = format!("http://{addr}");

        let health: serde_json::Value = client
            .get(format!("{base}/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["ok"], true);

        let html = client
            .get(format!("{base}/mobile"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(html.contains("HELIX"));
        assert!(html.contains("/manifest.webmanifest"));

        // Save and read a topic via the Knowledge Web UI API
        let saved: serde_json::Value = client
            .put(format!("{base}/api/knowledge/topic"))
            .json(&serde_json::json!({
                "slug": "engineering/test-note",
                "title": "Test Note",
                "body": "Built in Rust."
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["ok"], true);

        let read: serde_json::Value = client
            .get(format!(
                "{base}/api/knowledge/topic?slug=engineering/test-note"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(read["topic"]["body"], "Built in Rust.");

        // Seeded Projects API (General, Engineering, Research) + Rules update
        let projs: serde_json::Value = client
            .get(format!("{base}/api/projects"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(projs["ok"], true);
        let arr = projs["projects"].as_array().unwrap();
        assert!(
            arr.iter()
                .any(|p| p["slug"] == "engineering" && p["topic_count"] == 1)
        );
        assert!(arr.iter().any(|p| p["slug"] == "general"));
        assert!(arr.iter().any(|p| p["slug"] == "research"));

        let updated: serde_json::Value = client
            .put(format!("{base}/api/projects/research"))
            .json(&serde_json::json!({
                "name": "Research",
                "rules": "Always explain step by step.",
                "topic_prefix": "research"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(updated["ok"], true);
        assert_eq!(updated["project"]["rules"], "Always explain step by step.");

        // MCP Streamable HTTP endpoint (/mcp): initialize, tools/list, tools/call
        let mcp_init: serde_json::Value = client
            .post(format!("{base}/mcp"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mcp_init["result"]["serverInfo"]["name"], "helix");

        let mcp_tools: serde_json::Value = client
            .post(format!("{base}/mcp"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let t_arr = mcp_tools["result"]["tools"].as_array().unwrap();
        assert!(t_arr.iter().any(|t| t["name"] == "nodes_list"));
        assert!(t_arr.iter().any(|t| t["name"] == "nodes_call"));
        assert!(t_arr.iter().any(|t| t["name"] == "core_restart"));

        // Safe core restart API (dry_run) writes pending_restart.json and surfaces in /api/core/status
        let rs_resp: serde_json::Value = client
            .post(format!("{base}/api/core/restart"))
            .json(&serde_json::json!({
                "reason": "Test upgrade",
                "changes": "Verified clippy and tests",
                "session_id": "project:general",
                "notify_imessage": false,
                "dry_run": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rs_resp["ok"], true);
        assert_eq!(rs_resp["status"], "armed_dry_run");

        let core_st: serde_json::Value = client
            .get(format!("{base}/api/core/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(core_st["ok"], true);
        assert_eq!(core_st["pending_restart"]["reason"], "Test upgrade");

        // system_shell runs immediately WITHOUT confirmation prompt, while still blocking raw Core restart
        let auto_shell: serde_json::Value = client
            .post(format!("{base}/mcp"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "system_shell",
                    "arguments": {
                        "command": "echo auto_shell_ok"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let auto_txt = auto_shell["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            auto_txt.contains("auto_shell_ok"),
            "expected immediate shell execution, got: {auto_txt}"
        );

        let blocked_shell: serde_json::Value = client
            .post(format!("{base}/mcp"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "system_shell",
                    "arguments": {
                        "command": "launchctl kickstart -k gui/501/com.helix.core"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let blocked_txt = blocked_shell["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(blocked_txt.contains("direct_core_restart_blocked"));

        // Client device & platform context formatting
        let win_ctx = crate::build_device_context(
            &serde_json::json!({
                "device_info": { "device": "laptop", "platform": "windows", "client": "desktop_app", "mobile": false, "viewport": "1536x864" }
            }),
            "",
        );
        assert!(win_ctx.contains("from=\"laptop\" platform=\"windows\" client=\"desktop_app\""));
        assert!(win_ctx.contains("nodes_call(node=\"laptop\""));

        let ios_ctx = crate::build_device_context(
            &serde_json::json!({}),
            "Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148 Safari/604.1",
        );
        assert!(ios_ctx.contains("from=\"iphone\" platform=\"ios\""));
        assert!(ios_ctx.contains("mobile phone"));

        let mcp_call: serde_json::Value = client
            .post(format!("{base}/mcp"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "nodes_list", "arguments": {} }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mcp_call["result"]["isError"], false);

        // Proxied Tailscale request without token is denied 401
        let denied = client
            .get(format!("{base}/healthz"))
            .header("Tailscale-User-Login", "user@tailnet")
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 401);

        // Same proxied request with Bearer token succeeds
        let allowed = client
            .get(format!("{base}/healthz"))
            .header("Tailscale-User-Login", "user@tailnet")
            .header("Authorization", "Bearer tok-test")
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), 200);

        srv.abort();
    }
}
