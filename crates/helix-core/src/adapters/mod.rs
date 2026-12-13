//! Built-in Helix tool adapters (core, knowledge, files, desktop/media, code/jobs, founder ops, Chrome CDP).

pub mod agents;
pub mod brightspace;
pub mod browser_worker;
pub mod cad3d;
pub mod chrome;
pub mod code;
pub mod desktop;
pub mod files;
pub mod founder;
pub mod local_ai;
pub mod mail_cal;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::agents::AgentCatalog;
use crate::config::HelixConfig;
use crate::jobs::JobManager;
use crate::knowledge::git_export::export_to_git_markdown;
use crate::knowledge::inbox::ingest_path;
use crate::knowledge::store::{KnowledgeStore, MEMORY_KINDS};
use crate::knowledge::vectors::{
    OllamaEmbedder, hybrid_recall_memories, hybrid_recall_topics, reindex_embeddings,
};
use crate::registry::{ToolRegistry, ToolSpec};

pub fn register_all_tools(
    registry: &mut ToolRegistry,
    config: Arc<HelixConfig>,
    knowledge: Arc<KnowledgeStore>,
    jobs: Arc<JobManager>,
    agent_catalog: AgentCatalog,
) {
    register_builtin_tools(registry, config.clone(), knowledge.clone());
    files::register_files_tools(registry, config.clone());
    desktop::register_desktop_tools(registry, config.clone());
    code::register_code_and_jobs_tools(registry, config.clone(), jobs.clone());
    agents::register_agent_tools(registry, config.clone(), agent_catalog, jobs);
    brightspace::register_brightspace_tools(registry, config.clone(), knowledge.clone());
    founder::register_founder_tools(registry);
    chrome::register_chrome_tools(registry, config.clone());
    browser_worker::register_browser_worker_tools(registry, config.clone());
    local_ai::register_local_ai_tools(registry, config.clone(), knowledge);
    mail_cal::register_mail_cal_tools(registry, config.clone());
    cad3d::register_cad_tools(registry, config);
}

pub fn register_builtin_tools(
    registry: &mut ToolRegistry,
    config: Arc<HelixConfig>,
    knowledge: Arc<KnowledgeStore>,
) {
    // core.status
    {
        let cfg = config.clone();
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "core.status".into(),
            domain: "core".into(),
            description: "Return Helix node status, active backend provider, safety mode, and knowledge counts.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let cfg = cfg.clone();
                let kb = kb.clone();
                Box::pin(async move {
                    let stats = kb.stats().ok();
                    json!({
                        "ok": true,
                        "assistant": cfg.assistant.name,
                        "role": cfg.node.role,
                        "node_name": cfg.node.name,
                        "provider": cfg.backend.provider,
                        "safety_mode": cfg.safety.mode,
                        "stats": stats,
                    })
                })
            }),
        });
    }

    // core.restart
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "core.restart".into(),
            domain: "core".into(),
            description: "Safely schedule a Helix Core restart AFTER your current reply finishes sending. Immediately notifies the user in the UI before restart, waits for your final reply to commit, restarts com.helix.core, and automatically posts a live post-restart verification report back into chat (and iMessage). Always use this instead of raw launchctl kickstart.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "reason": { "type": "string", "description": "Short plain summary of why Core is restarting (shown to the user before and after restart)." },
                    "changes": { "type": "string", "description": "Summary of the code changes and verification checks (clippy, tests, release build) that passed." },
                    "session_id": { "type": "string", "description": "Chat session to post the verified post-restart report into (default: project:general)." },
                    "notify_imessage": { "type": "boolean", "description": "Whether to also text the user a short confirmation once Core is back online (default: true)." }
                },
                "required": ["reason", "changes"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let reason = params.get("reason").and_then(Value::as_str).unwrap_or("").trim();
                    let changes = params.get("changes").and_then(Value::as_str).unwrap_or("").trim();
                    if reason.is_empty() {
                        return json!({ "ok": false, "error": "missing_reason" });
                    }
                    let session_id = params
                        .get("session_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("project:general");
                    let notify_imessage = params
                        .get("notify_imessage")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let url = format!("http://127.0.0.1:{}/api/core/restart", cfg.server.port);
                    let client = reqwest::Client::builder()
                        .timeout(std::time::Duration::from_secs(5))
                        .build()
                        .unwrap_or_default();
                    let payload = json!({
                        "reason": reason,
                        "changes": changes,
                        "session_id": session_id,
                        "notify_imessage": notify_imessage,
                    });
                    match client.post(&url).json(&payload).send().await {
                        Ok(resp) => resp
                            .json::<Value>()
                            .await
                            .unwrap_or_else(|e| json!({ "ok": false, "error": format!("restart_decode_failed:{e}") })),
                        Err(e) => json!({ "ok": false, "error": format!("core_restart_http_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.remember
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "knowledge.remember".into(),
            domain: "knowledge".into(),
            description: "Store a durable fact, preference, decision, or standing instruction in the Helix Knowledge Base.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "kind": { "type": "string", "enum": MEMORY_KINDS },
                    "tags": { "type": "string" },
                    "pinned": { "type": "boolean" },
                    "supersedes": { "type": "string" }
                },
                "required": ["text"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let text = params.get("text").and_then(Value::as_str).unwrap_or("");
                    let kind = params.get("kind").and_then(Value::as_str).unwrap_or("fact");
                    let tags = params.get("tags").and_then(Value::as_str).unwrap_or("");
                    let pinned = params.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                    let supersedes = params.get("supersedes").and_then(Value::as_str).unwrap_or("");
                    match kb.remember(text, kind, tags, "user", "", pinned, supersedes, None, None, None) {
                        Ok(res) => serde_json::to_value(res).unwrap_or_else(|_| json!({ "ok": true })),
                        Err(e) => json!({ "ok": false, "error": format!("remember_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.recall (hybrid FTS5 + local semantic vectors)
    {
        let kb = knowledge.clone();
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "knowledge.recall".into(),
            domain: "knowledge".into(),
            description:
                "Search Helix memories and living topic notes using hybrid FTS5 + semantic recall."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["query"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                let cfg = cfg.clone();
                Box::pin(async move {
                    let query = params.get("query").and_then(Value::as_str).unwrap_or("");
                    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(8) as usize;
                    let embedder = OllamaEmbedder::new(
                        cfg.knowledge.embedding_endpoint.clone(),
                        cfg.knowledge.embedding_model.clone(),
                    );
                    let mems = hybrid_recall_memories(&kb, Some(&embedder), query, limit)
                        .await
                        .unwrap_or_default();
                    let topics: Vec<Value> = hybrid_recall_topics(&kb, Some(&embedder), query, 2)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| json!({ "slug": t.slug, "title": t.title }))
                        .collect();
                    json!({ "ok": true, "memories": mems, "topics": topics })
                })
            }),
        });
    }

    // knowledge.topics
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "knowledge.topics".into(),
            domain: "knowledge".into(),
            description: "List all active living topic documents in Helix.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let kb = kb.clone();
                Box::pin(async move {
                    match kb.list_topics() {
                        Ok(list) => {
                            let items: Vec<Value> = list
                                .into_iter()
                                .map(|t| json!({ "id": t.id, "slug": t.slug, "title": t.title, "updated_at": t.updated_at }))
                                .collect();
                            json!({ "ok": true, "topics": items })
                        }
                        Err(e) => json!({ "ok": false, "error": format!("topics_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.read_topic
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "knowledge.read_topic".into(),
            domain: "knowledge".into(),
            description: "Read the full Markdown body of a living topic document by slug.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "slug": { "type": "string" } },
                "required": ["slug"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let slug = params.get("slug").and_then(Value::as_str).unwrap_or("");
                    match kb.read_topic(slug) {
                        Ok(Some(doc)) => json!({ "ok": true, "topic": doc }),
                        Ok(None) => json!({ "ok": false, "error": "topic_not_found" }),
                        Err(e) => json!({ "ok": false, "error": format!("read_topic_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.update_topic
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "knowledge.update_topic".into(),
            domain: "knowledge".into(),
            description:
                "Create or update a living topic document (previous revision is snapshotted)."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" }
                },
                "required": ["slug", "title", "body"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let slug = params.get("slug").and_then(Value::as_str).unwrap_or("");
                    let title = params.get("title").and_then(Value::as_str).unwrap_or("");
                    let body = params.get("body").and_then(Value::as_str).unwrap_or("");
                    match kb.upsert_topic(slug, title, body, None, None) {
                        Ok(res) => {
                            serde_json::to_value(res).unwrap_or_else(|_| json!({ "ok": true }))
                        }
                        Err(e) => {
                            json!({ "ok": false, "error": format!("update_topic_failed:{e}") })
                        }
                    }
                })
            }),
        });
    }

    // knowledge.stats
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "knowledge.stats".into(),
            domain: "knowledge".into(),
            description: "Return counts of turns, active memories, and active topics.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let kb = kb.clone();
                Box::pin(async move {
                    match kb.stats() {
                        Ok(s) => json!({
                            "ok": true,
                            "turns": s.turns,
                            "memories_active": s.memories_active,
                            "memories_total": s.memories_total,
                            "topics_active": s.topics_active,
                        }),
                        Err(e) => json!({ "ok": false, "error": format!("stats_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.archive
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "knowledge.archive".into(),
            domain: "knowledge".into(),
            description: "Archive a noisy or obsolete atomic memory by id (reversible in SQLite)."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let id = params.get("id").and_then(Value::as_str).unwrap_or("");
                    match kb.archive_memory(id) {
                        Ok(archived) => json!({ "ok": true, "id": id, "archived": archived }),
                        Err(e) => json!({ "ok": false, "error": format!("archive_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.ingest
    {
        let kb = knowledge.clone();
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "knowledge.ingest".into(),
            domain: "knowledge".into(),
            description: "Ingest Markdown notes, operational updates, or README fact drops into the Helix Knowledge Base.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                let cfg = cfg.clone();
                Box::pin(async move {
                    let p = params
                        .get("path")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| cfg.data_dir().join("inbox"));
                    let dry = params.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
                    match ingest_path(&kb, &p, dry) {
                        Ok(rep) => serde_json::to_value(rep).unwrap_or_else(|_| json!({ "ok": true })),
                        Err(e) => json!({ "ok": false, "error": format!("ingest_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.export_git
    {
        let kb = knowledge.clone();
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "knowledge.export_git".into(),
            domain: "knowledge".into(),
            description:
                "Export active topics and memories to the single-writer Git-backed Markdown mirror."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "dir": { "type": "string" },
                    "commit": { "type": "boolean" },
                    "push": { "type": "boolean" }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                let cfg = cfg.clone();
                Box::pin(async move {
                    let dir = params
                        .get("dir")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(PathBuf::from)
                        .or_else(|| {
                            let s = cfg.knowledge.git_export_dir.trim();
                            (!s.is_empty()).then(|| PathBuf::from(s))
                        })
                        .unwrap_or_else(|| cfg.data_dir().join("knowledge-export"));
                    let commit = params
                        .get("commit")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let push = params
                        .get("push")
                        .and_then(Value::as_bool)
                        .unwrap_or(cfg.knowledge.git_auto_push);
                    match export_to_git_markdown(&kb, &dir, commit, push) {
                        Ok(rep) => {
                            serde_json::to_value(rep).unwrap_or_else(|_| json!({ "ok": true }))
                        }
                        Err(e) => json!({ "ok": false, "error": format!("export_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // knowledge.reindex
    {
        let kb = knowledge.clone();
        let cfg = config;
        registry.register(ToolSpec {
            name: "knowledge.reindex".into(),
            domain: "knowledge".into(),
            description:
                "Compute local embeddings for any active memories and topics missing vectors."
                    .into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let kb = kb.clone();
                let cfg = cfg.clone();
                Box::pin(async move {
                    let embedder = OllamaEmbedder::new(
                        cfg.knowledge.embedding_endpoint.clone(),
                        cfg.knowledge.embedding_model.clone(),
                    );
                    match reindex_embeddings(&kb, &embedder).await {
                        Ok((embedded, skipped)) => json!({
                            "ok": true,
                            "model": cfg.knowledge.embedding_model,
                            "embedded": embedded,
                            "skipped": skipped,
                        }),
                        Err(e) => json!({ "ok": false, "error": format!("reindex_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // reminders.add (one-shot or recurring iMessage reminder OR scheduled specialist/Helix follow-up mission)
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "reminders.add".into(),
            domain: "core".into(),
            description: "Schedule a reminder, recurring specialist mission, or autonomous Helix self-wakeup follow-up on Mac mini Core (delivers to chat + iMessage when due). Always use this with agent='helix:<session_id>' (e.g. 'helix:project:atrium') instead of blocking timers when waiting on builds, CI runs, or delayed follow-ups.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Reminder message or autonomous follow-up task instructions." },
                    "in_minutes": { "type": "number", "description": "Fire N minutes from now (minimum 0.5)." },
                    "due_iso": { "type": "string", "description": "Optional RFC3339 or YYYY-MM-DD HH:MM local timestamp." },
                    "repeat_hours": { "type": "integer", "description": "0 for one-shot, 24 for daily, 168 for weekly." },
                    "agent": { "type": "string", "description": "Optional: pass 'helix' or 'helix:<session_id>' (e.g. 'helix:project:atrium') to wake up Helix itself with full Mac/laptop tools and post results back into that chat, OR pass any specialist slug from the 283-agent catalog." }
                },
                "required": ["text"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let text = params.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    if text.is_empty() {
                        return json!({ "ok": false, "error": "missing_text" });
                    }
                    let now = chrono::Utc::now().timestamp() as f64;
                    let due_at = if let Some(mins) = params.get("in_minutes").and_then(Value::as_f64) {
                        now + (mins.max(0.5) * 60.0)
                    } else if let Some(iso) = params.get("due_iso").and_then(Value::as_str) {
                        chrono::DateTime::parse_from_rfc3339(iso.trim())
                            .map(|d| d.timestamp() as f64)
                            .or_else(|_| {
                                chrono::NaiveDateTime::parse_from_str(iso.trim(), "%Y-%m-%d %H:%M")
                                    .ok()
                                    .and_then(|ndt| chrono::TimeZone::from_local_datetime(&chrono::Local, &ndt).earliest())
                                    .map(|dt| dt.timestamp() as f64)
                                    .ok_or(())
                            })
                            .unwrap_or(now + 3600.0)
                    } else {
                        now + 3600.0
                    };
                    let repeat_h = params.get("repeat_hours").and_then(Value::as_i64).unwrap_or(0);
                    let agent = params.get("agent").and_then(Value::as_str).unwrap_or("");
                    match kb.add_reminder(text, due_at, repeat_h, agent) {
                        Ok(rec) => json!({ "ok": true, "reminder": rec }),
                        Err(e) => json!({ "ok": false, "error": format!("reminder_add_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // reminders.list
    {
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "reminders.list".into(),
            domain: "core".into(),
            description:
                "List pending (or all) scheduled reminders and autonomous recurring missions."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": { "include_done": { "type": "boolean" } }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let inc = params
                        .get("include_done")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    match kb.list_reminders(inc) {
                        Ok(list) => json!({ "ok": true, "reminders": list }),
                        Err(e) => {
                            json!({ "ok": false, "error": format!("reminder_list_failed:{e}") })
                        }
                    }
                })
            }),
        });
    }

    // reminders.complete
    {
        let kb = knowledge;
        registry.register(ToolSpec {
            name: "reminders.complete".into(),
            domain: "core".into(),
            description: "Mark a scheduled reminder or recurring mission as done/cancelled by id."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let kb = kb.clone();
                Box::pin(async move {
                    let id = params.get("id").and_then(Value::as_str).unwrap_or("");
                    match kb.complete_reminder(id) {
                        Ok(ok) => json!({ "ok": ok, "id": id }),
                        Err(e) => {
                            json!({ "ok": false, "error": format!("reminder_complete_failed:{e}") })
                        }
                    }
                })
            }),
        });
    }
}
