//! Knowledge base, projects, jobs, specialists, Brightspace, autonomy, and scheduler HTTP API.

use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use helix_core::knowledge::git_export::export_to_git_markdown;
use helix_core::knowledge::store::ProjectRecord;
use helix_core::knowledge::vectors::{
    OllamaEmbedder, hybrid_recall_memories, hybrid_recall_topics,
};

use crate::AppState;
use crate::autonomy;
use crate::scheduler::{
    run_atrium_sentinel, run_local_distillation, run_morning_brief, run_nightly_maintenance,
};

pub(crate) async fn scheduler_status(State(state): State<AppState>) -> Json<Value> {
    let st = state.scheduler.status.lock().await.clone();
    Json(serde_json::to_value(st).unwrap_or_else(|_| json!({})))
}

pub(crate) async fn scheduler_run_nightly(State(state): State<AppState>) -> Json<Value> {
    Json(run_nightly_maintenance(&state.runtime).await)
}

pub(crate) async fn scheduler_run_local_distill(State(state): State<AppState>) -> Json<Value> {
    let res = run_local_distillation(&state.runtime).await;
    let mut st = state.scheduler.status.lock().await;
    st.last_local_distill = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    st.last_local_distill_summary = res.to_string();
    Json(res)
}

pub(crate) async fn scheduler_run_sentinel(State(state): State<AppState>) -> Json<Value> {
    let res = run_atrium_sentinel(&state.runtime, &state.atrium_token, false).await;
    let mut st = state.scheduler.status.lock().await;
    st.last_sentinel_check = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    st.last_sentinel_summary = res.to_string();
    Json(res)
}

pub(crate) async fn scheduler_run_morning_brief(State(state): State<AppState>) -> Json<Value> {
    let res = run_morning_brief(&state.runtime, &state.atrium_token, true).await;
    let mut st = state.scheduler.status.lock().await;
    st.last_morning_brief = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    Json(res)
}

#[derive(Deserialize)]
pub(crate) struct UpsertProjectReq {
    #[serde(default)]
    slug: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    color: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    rules: String,
    #[serde(default)]
    context: String,
    #[serde(default)]
    repo_path: String,
    #[serde(default)]
    topic_prefix: String,
    #[serde(default)]
    default_tier: String,
    #[serde(default = "default_sort_order")]
    sort_order: i64,
}

fn default_sort_order() -> i64 {
    100
}

pub(crate) async fn projects_list(State(state): State<AppState>) -> Json<Value> {
    match state.runtime.knowledge.list_projects() {
        Ok(list) => {
            let enriched: Vec<Value> = list
                .into_iter()
                .map(|p| {
                    let topic_count = if p.topic_prefix.is_empty() {
                        0
                    } else {
                        state
                            .runtime
                            .knowledge
                            .list_topics_by_prefix(&p.topic_prefix, 50)
                            .map(|t| t.len())
                            .unwrap_or(0)
                    };
                    let mut v = serde_json::to_value(&p).unwrap_or_else(|_| json!({}));
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("topic_count".into(), json!(topic_count));
                    }
                    v
                })
                .collect();
            Json(json!({ "ok": true, "projects": enriched }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

pub(crate) async fn projects_get(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> (StatusCode, Json<Value>) {
    match state.runtime.knowledge.get_project(&slug) {
        Ok(Some(p)) => {
            let topics = if p.topic_prefix.is_empty() {
                Vec::new()
            } else {
                state
                    .runtime
                    .knowledge
                    .list_topics_by_prefix(&p.topic_prefix, 30)
                    .unwrap_or_default()
                    .into_iter()
                    .map(
                        |t| json!({ "slug": t.slug, "title": t.title, "updated_at": t.updated_at }),
                    )
                    .collect()
            };
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "project": p, "topics": topics })),
            )
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "project_not_found" })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

pub(crate) async fn projects_upsert(
    State(state): State<AppState>,
    Json(req): Json<UpsertProjectReq>,
) -> (StatusCode, Json<Value>) {
    let rec = ProjectRecord {
        slug: req.slug,
        name: req.name,
        description: req.description,
        color: req.color,
        icon: req.icon,
        rules: req.rules,
        context: req.context,
        repo_path: req.repo_path,
        topic_prefix: req.topic_prefix,
        default_tier: req.default_tier,
        sort_order: req.sort_order,
        updated_at: 0.0,
    };
    match state.runtime.knowledge.upsert_project(&rec) {
        Ok(saved) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "project": saved })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

pub(crate) async fn projects_update(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Json(mut req): Json<UpsertProjectReq>,
) -> (StatusCode, Json<Value>) {
    req.slug = slug;
    projects_upsert(State(state), Json(req)).await
}

pub(crate) async fn projects_delete(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Json<Value> {
    match state.runtime.knowledge.delete_project(&slug) {
        Ok(deleted) => Json(json!({ "ok": true, "deleted": deleted, "slug": slug })),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

pub(crate) async fn jobs_list(State(state): State<AppState>) -> Json<Value> {
    let out = state
        .runtime
        .registry
        .call("jobs.list", json!({ "limit": 30 }))
        .await;
    Json(out)
}

pub(crate) async fn jobs_get(State(state): State<AppState>, Path(id): Path<String>) -> Json<Value> {
    let out = state
        .runtime
        .registry
        .call("jobs.get", json!({ "job_id": id }))
        .await;
    Json(out)
}

pub(crate) async fn jobs_cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<Value> {
    let out = state
        .runtime
        .registry
        .call("jobs.cancel", json!({ "job_id": id }))
        .await;
    Json(out)
}

pub(crate) async fn code_repos(State(state): State<AppState>) -> Json<Value> {
    let out = state.runtime.registry.call("code.repos", json!({})).await;
    Json(out)
}

#[derive(Deserialize)]
pub(crate) struct CodeRunReq {
    repo: String,
    prompt: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default = "default_true")]
    worktree: bool,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    notify_imessage: bool,
}

fn default_true() -> bool {
    true
}

pub(crate) async fn code_run_task(
    State(state): State<AppState>,
    Json(req): Json<CodeRunReq>,
) -> Json<Value> {
    let mut payload = json!({
        "repo": req.repo,
        "prompt": req.prompt,
        "worktree": req.worktree,
        "notify_imessage": req.notify_imessage,
    });
    if let Some(m) = req.model
        && !m.trim().is_empty()
    {
        payload["model"] = json!(m);
    }
    if let Some(mode) = req.mode
        && !mode.trim().is_empty()
    {
        payload["mode"] = json!(mode);
    }
    let out = state.runtime.registry.call("code.run_task", payload).await;
    Json(out)
}

// Specialist Agents & Brightspace API

#[derive(Deserialize)]
pub(crate) struct AgentsQuery {
    #[serde(default)]
    division: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn agents_list_api(
    State(state): State<AppState>,
    Query(q): Query<AgentsQuery>,
) -> Json<Value> {
    let div = (!q.division.trim().is_empty()).then_some(q.division.trim());
    let query = (!q.q.trim().is_empty()).then_some(q.q.trim());
    let limit = q.limit.unwrap_or(300).min(400);
    Json(json!({
        "ok": true,
        "total": state.runtime.agents.count(),
        "divisions": state.runtime.agents.divisions(),
        "agents": state.runtime.agents.list(div, query, limit),
    }))
}

pub(crate) async fn agents_get_api(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> (StatusCode, Json<Value>) {
    match state.runtime.agents.get(&slug) {
        Some(spec) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "slug": spec.slug,
                "name": spec.name,
                "division": spec.division,
                "division_label": spec.division_label,
                "description": spec.description,
                "color": spec.color,
                "emoji": spec.emoji,
                "vibe": spec.vibe,
                "body": spec.body,
            })),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "agent_not_found" })),
        ),
    }
}

pub(crate) async fn agents_sync_api(State(state): State<AppState>) -> Json<Value> {
    let dir = state.runtime.agents.root_dir().to_path_buf();
    let git_out = tokio::process::Command::new("git")
        .args(["-C", &dir.display().to_string(), "pull", "--ff-only"])
        .output()
        .await;
    let total = state.runtime.agents.reload();
    match git_out {
        Ok(o) if o.status.success() => Json(json!({
            "ok": true,
            "total": total,
            "git": String::from_utf8_lossy(&o.stdout).trim(),
        })),
        Ok(o) => Json(json!({
            "ok": true,
            "total": total,
            "git": String::from_utf8_lossy(&o.stderr).trim(),
        })),
        Err(e) => Json(json!({ "ok": true, "total": total, "git_error": e.to_string() })),
    }
}

#[derive(Deserialize)]
pub(crate) struct BrightspaceUrlReq {
    url: String,
}

pub(crate) async fn brightspace_status_api(State(state): State<AppState>) -> Json<Value> {
    let configured =
        helix_core::adapters::brightspace::read_brightspace_url(&state.runtime.config.root_dir)
            .is_some();
    let cache = helix_core::adapters::brightspace::load_cache(&state.runtime.config);
    let upcoming = helix_core::adapters::brightspace::upcoming_from_cache(&cache, 14, 15);
    Json(json!({
        "ok": true,
        "configured": configured,
        "synced_at": cache.synced_at,
        "total_events": cache.total_events,
        "upcoming": upcoming,
    }))
}

pub(crate) async fn brightspace_set_url_api(
    State(state): State<AppState>,
    Json(req): Json<BrightspaceUrlReq>,
) -> (StatusCode, Json<Value>) {
    let url = req.url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "URL must start with https://" })),
        );
    }
    if let Err(e) = helix_core::adapters::brightspace::save_brightspace_url(
        &state.runtime.config.root_dir,
        Some(url),
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        );
    }
    let sync = helix_core::adapters::brightspace::sync_brightspace_feed(
        &state.runtime.config,
        &state.runtime.knowledge,
    )
    .await;
    (StatusCode::OK, Json(sync))
}

pub(crate) async fn brightspace_clear_url_api(State(state): State<AppState>) -> Json<Value> {
    let _ = helix_core::adapters::brightspace::save_brightspace_url(
        &state.runtime.config.root_dir,
        None,
    );
    Json(json!({ "ok": true, "configured": false }))
}

pub(crate) async fn brightspace_sync_api(State(state): State<AppState>) -> Json<Value> {
    Json(
        helix_core::adapters::brightspace::sync_brightspace_feed(
            &state.runtime.config,
            &state.runtime.knowledge,
        )
        .await,
    )
}

// 24/7 Autonomy & Reminders API

pub(crate) async fn autonomy_get_api(State(state): State<AppState>) -> Json<Value> {
    let cfg = autonomy::load_autonomy_config(&state.runtime);
    let log = autonomy::load_autonomy_log(&state.runtime);
    let reminders = state
        .runtime
        .knowledge
        .list_reminders(false)
        .unwrap_or_default();
    let gmail_installed = state
        .runtime
        .config
        .data_dir()
        .join("google_token.json")
        .is_file()
        || dirs::home_dir()
            .map(|h| {
                h.join(".gemini")
                    .join("config")
                    .join("plugins")
                    .join("gmail")
            })
            .is_some_and(|p| p.is_dir());
    Json(json!({
        "ok": true,
        "config": cfg,
        "quiet_now": autonomy::is_quiet_hours(&cfg),
        "gmail_plugin_installed": gmail_installed,
        "reminders": reminders,
        "log": log,
    }))
}

pub(crate) async fn autonomy_put_api(
    State(state): State<AppState>,
    Json(cfg): Json<autonomy::AutonomyConfig>,
) -> Json<Value> {
    match autonomy::save_autonomy_config(&state.runtime, &cfg) {
        Ok(()) => Json(json!({ "ok": true, "config": cfg })),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

pub(crate) async fn autonomy_run_api(
    State(state): State<AppState>,
    Path(mission): Path<String>,
) -> Json<Value> {
    let cfg = autonomy::load_autonomy_config(&state.runtime);
    let res = match mission.as_str() {
        "reminders" => autonomy::run_due_reminders(&state.runtime, &cfg, Some(&state.ws_tx)).await,
        "study_prep" => autonomy::run_brightspace_study_prep(&state.runtime, &cfg).await,
        "site_watchdog" => autonomy::run_atrium_site_watchdog(&state.runtime, &cfg).await,
        "email_triage" => autonomy::run_email_triage(&state.runtime, &cfg).await,
        _ => json!({ "ok": false, "error": format!("unknown_mission:{mission}") }),
    };
    Json(res)
}

pub(crate) async fn reminders_list_api(State(state): State<AppState>) -> Json<Value> {
    let list = state
        .runtime
        .knowledge
        .list_reminders(false)
        .unwrap_or_default();
    Json(json!({ "ok": true, "reminders": list }))
}

pub(crate) async fn reminders_add_api(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> Json<Value> {
    Json(state.runtime.registry.call("reminders.add", req).await)
}

pub(crate) async fn reminders_delete_api(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<Value> {
    Json(
        state
            .runtime
            .registry
            .call("reminders.complete", json!({ "id": id }))
            .await,
    )
}

pub(crate) async fn kb_stats(State(state): State<AppState>) -> Json<Value> {
    match state.runtime.knowledge.stats() {
        Ok(s) => Json(serde_json::to_value(s).unwrap_or_else(|_| json!({}))),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

pub(crate) async fn kb_topics(State(state): State<AppState>) -> Json<Value> {
    match state.runtime.knowledge.list_topics() {
        Ok(list) => {
            let items: Vec<Value> = list
                .into_iter()
                .map(|t| json!({ "id": t.id, "slug": t.slug, "title": t.title, "updated_at": t.updated_at }))
                .collect();
            Json(json!({ "ok": true, "topics": items }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
pub(crate) struct SlugQuery {
    slug: String,
}

pub(crate) async fn kb_read_topic(
    State(state): State<AppState>,
    Query(q): Query<SlugQuery>,
) -> (StatusCode, Json<Value>) {
    match state.runtime.knowledge.read_topic(&q.slug) {
        Ok(Some(doc)) => (StatusCode::OK, Json(json!({ "ok": true, "topic": doc }))),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "topic_not_found" })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct SaveTopicReq {
    slug: String,
    title: String,
    body: String,
}

pub(crate) async fn kb_save_topic(
    State(state): State<AppState>,
    Json(req): Json<SaveTopicReq>,
) -> Json<Value> {
    match state
        .runtime
        .knowledge
        .upsert_topic(&req.slug, &req.title, &req.body, None, None)
    {
        Ok(res) => Json(serde_json::to_value(res).unwrap_or_else(|_| json!({ "ok": true }))),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

pub(crate) async fn kb_memories(State(state): State<AppState>) -> Json<Value> {
    match state.runtime.knowledge.list_active_memories() {
        Ok(mems) => Json(json!({ "ok": true, "memories": mems })),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
pub(crate) struct RememberReq {
    text: String,
    #[serde(default = "default_fact")]
    kind: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    pinned: bool,
}

fn default_fact() -> String {
    "fact".into()
}

pub(crate) async fn kb_remember(
    State(state): State<AppState>,
    Json(req): Json<RememberReq>,
) -> Json<Value> {
    match state.runtime.knowledge.remember(
        &req.text, &req.kind, &req.tags, "web-ui", "", req.pinned, "", None, None, None,
    ) {
        Ok(res) => Json(serde_json::to_value(res).unwrap_or_else(|_| json!({ "ok": true }))),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

pub(crate) async fn kb_archive_memory(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<Value> {
    match state.runtime.knowledge.archive_memory(&id) {
        Ok(archived) => Json(json!({ "ok": true, "id": id, "archived": archived })),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
pub(crate) struct RecallQuery {
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    8
}

pub(crate) async fn kb_recall(
    State(state): State<AppState>,
    Query(req): Query<RecallQuery>,
) -> Json<Value> {
    let cfg = &state.runtime.config;
    let emb = OllamaEmbedder::new(
        cfg.knowledge.embedding_endpoint.clone(),
        cfg.knowledge.embedding_model.clone(),
    );
    let mems = hybrid_recall_memories(&state.runtime.knowledge, Some(&emb), &req.q, req.limit)
        .await
        .unwrap_or_default();
    let topics: Vec<Value> = hybrid_recall_topics(&state.runtime.knowledge, Some(&emb), &req.q, 4)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|t| json!({ "id": t.id, "slug": t.slug, "title": t.title }))
        .collect();
    Json(json!({ "ok": true, "memories": mems, "topics": topics }))
}

pub(crate) async fn kb_export(State(state): State<AppState>) -> Json<Value> {
    let cfg = &state.runtime.config;
    let dir = {
        let s = cfg.knowledge.git_export_dir.trim();
        if s.is_empty() {
            cfg.data_dir().join("knowledge-export")
        } else {
            PathBuf::from(s)
        }
    };
    match export_to_git_markdown(
        &state.runtime.knowledge,
        &dir,
        true,
        cfg.knowledge.git_auto_push,
    ) {
        Ok(rep) => Json(serde_json::to_value(rep).unwrap_or_else(|_| json!({ "ok": true }))),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}
