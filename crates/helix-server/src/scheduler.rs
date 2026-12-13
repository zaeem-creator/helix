//! 24/7 Helix Core Scheduler and Watchers (runs on the always-on M6 Mac mini).
//!
//! Runs continuously inside Helix Core:
//! - Watches `data/inbox/` every 2 minutes for dropped Markdown notes/folders and auto-ingests + Git exports.
//! - Hourly local M6 Ollama memory distillation (`qwen3:4b` + `nomic-embed-text`, zero cloud tokens).
//! - Hourly Atrium Ops Sentinel: checks live Atrium Audio dashboard metrics and alerts via iMessage only on real changes.
//! - Daily 8:00 AM local Morning Brief synthesized on local M6 Ollama and delivered via iMessage.
//! - Nightly maintenance pass at `config.knowledge.distill_hour_local` (default 3:00 AM):
//!   deep distill -> reindex local embeddings -> commit Git Markdown export.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tracing::{info, warn};

use helix_core::adapters::brightspace::{
    load_cache as load_brightspace_cache, read_brightspace_url, sync_brightspace_feed,
    upcoming_from_cache as brightspace_upcoming,
};
use helix_core::adapters::local_ai::{ollama_generate, run_local_ai_script};
use helix_core::knowledge::distill::distill_sessions;
use helix_core::knowledge::git_export::export_to_git_markdown;
use helix_core::knowledge::inbox::ingest_path;
use helix_core::knowledge::vectors::{OllamaEmbedder, reindex_embeddings};
use helix_core::runtime::TurnRuntime;

use crate::atrium::{AtriumTokenStore, fetch_dashboard_snapshot};
use crate::autonomy::{
    is_quiet_hours, load_autonomy_config, run_atrium_site_watchdog, run_brightspace_study_prep,
    run_due_reminders, run_email_triage,
};
use crate::imessage::send_imessage;

const NIGHTLY_KEY: &str = "last_nightly_epoch";
const LOCAL_DISTILL_KEY: &str = "last_local_distill_epoch";
const LOCAL_DISTILL_WATERMARK: &str = "local_distilled_until";
const SENTINEL_KEY: &str = "last_sentinel_epoch";
const BRIGHTSPACE_SYNC_KEY: &str = "last_brightspace_sync_epoch";
const SITE_WATCHDOG_KEY: &str = "last_site_watchdog_epoch";
const EMAIL_TRIAGE_KEY: &str = "last_email_triage_epoch";
const MORNING_BRIEF_KEY: &str = "last_morning_brief_epoch";
const MORNING_BRIEF_HOUR_LOCAL: u32 = 8;

#[derive(Debug, Clone, Default, Serialize)]
pub struct SchedulerStatus {
    pub active: bool,
    pub distill_hour_local: u8,
    pub morning_brief_hour_local: u8,
    pub last_inbox_scan: String,
    pub last_local_distill: String,
    pub last_local_distill_summary: String,
    pub last_sentinel_check: String,
    pub last_sentinel_summary: String,
    pub last_morning_brief: String,
    pub last_nightly_run: String,
    pub last_nightly_summary: String,
}

#[derive(Clone, Default)]
pub struct SchedulerState {
    pub status: Arc<Mutex<SchedulerStatus>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SentinelSnapshot {
    users_total: i64,
    active_paid: i64,
    mrr_cents: i64,
    healthy: bool,
}

async fn notify_owner_imessage(runtime: &TurnRuntime, text: &str) -> bool {
    if !cfg!(target_os = "macos") || !runtime.config.imessage.enabled {
        return false;
    }
    let Some(recipient) = runtime.config.imessage.allowed_senders.first() else {
        return false;
    };
    match send_imessage(recipient, text).await {
        Ok(()) => true,
        Err(e) => {
            warn!("scheduler: imessage notify failed: {e}");
            false
        }
    }
}

/// Zero-cloud-token hourly distillation powered by local M6 Ollama `qwen3:4b` + `nomic-embed-text`.
pub async fn run_local_distillation(runtime: &TurnRuntime) -> Value {
    let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    let cutoff = now - 15.0 * 60.0;
    let watermark = runtime
        .knowledge
        .watermark_get(LOCAL_DISTILL_WATERMARK)
        .unwrap_or(0.0);
    let turns = match runtime.knowledge.turns_after(watermark, cutoff) {
        Ok(t) => t,
        Err(e) => return json!({ "ok": false, "error": format!("turns_query_failed:{e}") }),
    };

    let mut saved = 0usize;
    let mut max_ts = watermark;
    if !turns.is_empty() {
        let mut lines = Vec::new();
        for t in &turns {
            lines.push(format!("[{}] {}: {}", t.session_id, t.role, t.text));
            if t.created_at > max_ts {
                max_ts = t.created_at;
            }
        }
        let payload = lines.join("\n");
        let res = run_local_ai_script(
            &runtime.config,
            &["distill-turns", "--model", "gemma3:4b"],
            Some(payload.as_bytes()),
            90,
        )
        .await;
        if res.get("ok").and_then(Value::as_bool) != Some(true) {
            return res;
        }
        if let Some(mems) = res.get("memories").and_then(Value::as_array) {
            for m in mems {
                let text = m.get("text").and_then(Value::as_str).unwrap_or("").trim();
                let kind = m.get("kind").and_then(Value::as_str).unwrap_or("fact");
                let tags = m.get("tags").and_then(Value::as_str).unwrap_or("local-m6");
                if !text.is_empty()
                    && let Ok(out) = runtime.knowledge.remember(
                        text,
                        kind,
                        tags,
                        "local-m6-distill",
                        "",
                        false,
                        "",
                        None,
                        None,
                        None,
                    )
                    && out.ok
                    && !out.duplicate
                {
                    saved += 1;
                }
            }
        }
        if max_ts > watermark {
            let _ = runtime
                .knowledge
                .watermark_set(LOCAL_DISTILL_WATERMARK, max_ts);
        }
    }

    let emb = OllamaEmbedder::new(
        runtime.config.knowledge.embedding_endpoint.clone(),
        runtime.config.knowledge.embedding_model.clone(),
    );
    let reindexed = reindex_embeddings(&runtime.knowledge, &emb).await.ok();
    let _ = runtime.knowledge.watermark_set(LOCAL_DISTILL_KEY, now);

    json!({
        "ok": true,
        "turns_checked": turns.len(),
        "memories_saved": saved,
        "reindexed": reindexed.map(|(e, s)| json!({ "embedded": e, "skipped": s })),
    })
}

/// Hourly Ops Sentinel: alerts the owner via iMessage only when metrics change or health fails.
pub async fn run_atrium_sentinel(
    runtime: &TurnRuntime,
    atrium_token: &AtriumTokenStore,
    send_alerts: bool,
) -> Value {
    let now = chrono::Utc::now().timestamp() as f64;
    let _ = runtime.knowledge.watermark_set(SENTINEL_KEY, now);

    let state_path = runtime.config.data_dir().join("sentinel_state.json");
    let prev: Option<SentinelSnapshot> = std::fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    match fetch_dashboard_snapshot(&runtime.config.root_dir, atrium_token).await {
        Ok(dash) => {
            let users_total = dash
                .pointer("/totals/users")
                .or_else(|| dash.pointer("/kpis/users_total"))
                .or_else(|| dash.get("users_total"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let active_paid = dash
                .pointer("/totals/active_paid")
                .or_else(|| dash.pointer("/kpis/active_paid"))
                .or_else(|| dash.get("active_paid"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let mrr_cents = dash
                .pointer("/totals/mrr_cents")
                .or_else(|| dash.pointer("/kpis/mrr_cents"))
                .or_else(|| dash.get("mrr_cents"))
                .and_then(Value::as_i64)
                .unwrap_or(0);

            let current = SentinelSnapshot {
                users_total,
                active_paid,
                mrr_cents,
                healthy: true,
            };

            let mut alerts: Vec<String> = Vec::new();
            if let Some(p) = &prev {
                if !p.healthy {
                    alerts.push("Atrium Audio API recovered and is healthy again.".into());
                }
                if current.active_paid > p.active_paid {
                    alerts.push(format!(
                        "New Atrium paid subscriber! Active paid: {} (+{}), MRR: ${:.2}.",
                        current.active_paid,
                        current.active_paid - p.active_paid,
                        current.mrr_cents as f64 / 100.0
                    ));
                }
                if current.users_total > p.users_total {
                    alerts.push(format!(
                        "Atrium users grew to {} (+{}).",
                        current.users_total,
                        current.users_total - p.users_total
                    ));
                }
            }

            if let Ok(bytes) = serde_json::to_vec_pretty(&current) {
                let _ = std::fs::write(&state_path, bytes);
            }

            let mut alerted = false;
            if send_alerts && !alerts.is_empty() {
                let msg = format!("Atrium Sentinel: {}", alerts.join(" "));
                alerted = notify_owner_imessage(runtime, &msg).await;
            }

            json!({
                "ok": true,
                "healthy": true,
                "users_total": users_total,
                "active_paid": active_paid,
                "mrr_usd": (mrr_cents as f64 / 100.0),
                "alerts": alerts,
                "imessage_sent": alerted,
            })
        }
        Err(err) => {
            let mut alerted = false;
            let was_healthy = prev.as_ref().is_none_or(|p| p.healthy);
            if send_alerts
                && was_healthy
                && err != "atrium_token_not_configured"
                && err != "atrium_base_url_not_configured"
            {
                let msg = format!("Atrium Sentinel alert: dashboard health check failed ({err}).");
                alerted = notify_owner_imessage(runtime, &msg).await;
                let failed_state = SentinelSnapshot {
                    healthy: false,
                    ..prev.unwrap_or_default()
                };
                if let Ok(bytes) = serde_json::to_vec_pretty(&failed_state) {
                    let _ = std::fs::write(&state_path, bytes);
                }
            }
            json!({
                "ok": false,
                "healthy": false,
                "error": err,
                "imessage_sent": alerted,
            })
        }
    }
}

/// Generate a concise Morning Brief on local M6 Ollama `qwen3:4b` and deliver via iMessage.
pub async fn run_morning_brief(
    runtime: &TurnRuntime,
    atrium_token: &AtriumTokenStore,
    send_imessage_flag: bool,
) -> Value {
    let now = chrono::Utc::now().timestamp() as f64;
    let _ = runtime.knowledge.watermark_set(MORNING_BRIEF_KEY, now);

    let atrium_snap = fetch_dashboard_snapshot(&runtime.config.root_dir, atrium_token)
        .await
        .ok();
    let pinned = runtime
        .knowledge
        .list_active_memories()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.pinned)
        .take(6)
        .map(|m| format!("- {}", m.text))
        .collect::<Vec<_>>()
        .join("\n");

    let stats = runtime.knowledge.stats().ok();
    let bs_cache = load_brightspace_cache(&runtime.config);
    let bs_upcoming = brightspace_upcoming(&bs_cache, 3, 8);
    let cal_today = runtime
        .registry
        .call("calendar.events", json!({ "days": 2, "max_results": 10 }))
        .await;
    let gmail_snap = runtime
        .registry
        .call(
            "gmail.summary",
            json!({ "max_results": 5, "query": "in:inbox is:unread" }),
        )
        .await;
    let raw_context = json!({
        "date": Local::now().format("%A, %B %d").to_string(),
        "calendar_next_48h": cal_today.get("events"),
        "gmail_unread_count": gmail_snap.get("unread_count"),
        "gmail_top_unread": gmail_snap.get("messages"),
        "atrium_dashboard": atrium_snap.map(|d| json!({
            "totals": d.get("totals"),
            "kpis": d.get("kpis"),
        })),
        "brightspace_deadlines_72h": bs_upcoming,
        "knowledge_stats": stats,
        "pinned_notes": pinned,
    });

    let prompt = format!(
        "Write a crisp 4-6 line morning brief for the user from Helix based strictly on this live data. \
         Be plain and direct. Short sentences. No fluff and no em-dashes.\n\n{}",
        serde_json::to_string_pretty(&raw_context).unwrap_or_default()
    );

    let brief_text = match ollama_generate(
        &runtime.config.knowledge.embedding_endpoint,
        "gemma3:4b",
        &prompt,
        60,
    )
    .await
    {
        Ok(t) if !t.is_empty() => t,
        _ => format!(
            "Morning brief ({}): Helix Core is online. Knowledge has {} active memories and {} topics.",
            Local::now().format("%b %d"),
            stats.as_ref().map(|s| s.memories_active).unwrap_or(0),
            stats.as_ref().map(|s| s.topics_active).unwrap_or(0),
        ),
    };

    let sent = if send_imessage_flag {
        notify_owner_imessage(runtime, &brief_text).await
    } else {
        false
    };

    json!({
        "ok": true,
        "brief": brief_text,
        "imessage_sent": sent,
    })
}

/// Execute one full nightly maintenance pass: distill -> reindex -> Git export.
pub async fn run_nightly_maintenance(runtime: &TurnRuntime) -> Value {
    let model = runtime.config.router.models.background.clone();
    let distill = distill_sessions(
        &runtime.knowledge,
        runtime.backend.as_ref(),
        &model,
        false,
        None,
    )
    .await
    .ok();

    let emb = OllamaEmbedder::new(
        runtime.config.knowledge.embedding_endpoint.clone(),
        runtime.config.knowledge.embedding_model.clone(),
    );
    let reindexed = reindex_embeddings(&runtime.knowledge, &emb).await.ok();

    let export_dir = {
        let s = runtime.config.knowledge.git_export_dir.trim();
        if s.is_empty() {
            runtime.config.data_dir().join("knowledge-export")
        } else {
            PathBuf::from(s)
        }
    };
    let exported = export_to_git_markdown(
        &runtime.knowledge,
        &export_dir,
        true,
        runtime.config.knowledge.git_auto_push,
    )
    .ok();

    let now_epoch = chrono::Utc::now().timestamp() as f64;
    let _ = runtime.knowledge.watermark_set(NIGHTLY_KEY, now_epoch);

    json!({
        "ok": true,
        "distill": distill,
        "reindexed": reindexed.map(|(e, s)| json!({ "embedded": e, "skipped": s })),
        "export": exported,
    })
}

/// Check if at least 20 hours have elapsed since the last nightly run and current hour matches.
pub fn should_run_nightly(
    last_epoch: f64,
    now_epoch: f64,
    current_hour: u32,
    target_hour: u8,
) -> bool {
    if current_hour != u32::from(target_hour) {
        return false;
    }
    (now_epoch - last_epoch) >= 20.0 * 3600.0
}

pub async fn run_core_scheduler(
    runtime: Arc<TurnRuntime>,
    state: SchedulerState,
    atrium_token: AtriumTokenStore,
    ws_tx: tokio::sync::broadcast::Sender<String>,
) {
    let target_hour = runtime.config.knowledge.distill_hour_local;
    {
        let mut st = state.status.lock().await;
        st.active = true;
        st.distill_hour_local = target_hour;
        st.morning_brief_hour_local = MORNING_BRIEF_HOUR_LOCAL as u8;
    }
    info!(
        "scheduler: started on Core (hourly local M6 distill + Atrium sentinel, {:02}:00 morning brief, {:02}:00 nightly)",
        MORNING_BRIEF_HOUR_LOCAL, target_hour
    );

    let inbox_dir = runtime.config.data_dir().join("inbox");
    let _ = std::fs::create_dir_all(&inbox_dir);

    let mut tick_count: u64 = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        tick_count += 1;

        let auto_cfg = load_autonomy_config(&runtime);

        // 0. Every 60s: fire due reminders, Helix self-wakeups, & recurring specialist agent missions
        if auto_cfg.enabled && auto_cfg.reminders_autopilot {
            let _ = run_due_reminders(&runtime, &auto_cfg, Some(&ws_tx)).await;
        }

        // 1. Automated Knowledge Inbox watcher (every 2 minutes)
        if tick_count.is_multiple_of(2) && inbox_dir.is_dir() {
            let kb = runtime.knowledge.clone();
            let dir_c = inbox_dir.clone();
            if let Ok(Ok(rep)) =
                tokio::task::spawn_blocking(move || ingest_path(&kb, &dir_c, false)).await
            {
                let mut st = state.status.lock().await;
                st.last_inbox_scan = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
                if rep.topics_created > 0 || rep.topics_updated > 0 || rep.memories_added > 0 {
                    info!(
                        "scheduler: inbox ingested {} topics, {} updates, {} memories",
                        rep.topics_created, rep.topics_updated, rep.memories_added
                    );
                    drop(st);
                    let export_dir = {
                        let s = runtime.config.knowledge.git_export_dir.trim();
                        if s.is_empty() {
                            runtime.config.data_dir().join("knowledge-export")
                        } else {
                            PathBuf::from(s)
                        }
                    };
                    let _ = export_to_git_markdown(
                        &runtime.knowledge,
                        &export_dir,
                        true,
                        runtime.config.knowledge.git_auto_push,
                    );
                }
            }
        }

        let local_now = Local::now();
        let now_epoch = chrono::Utc::now().timestamp() as f64;

        // 2. Hourly Local M6 Ollama Distillation + Vector Embedding (zero cloud quota)
        let last_local = runtime
            .knowledge
            .watermark_get(LOCAL_DISTILL_KEY)
            .unwrap_or(0.0);
        if now_epoch - last_local >= 3600.0 {
            let summary = run_local_distillation(&runtime).await;
            let mut st = state.status.lock().await;
            st.last_local_distill = local_now.format("%Y-%m-%d %H:%M:%S").to_string();
            st.last_local_distill_summary = summary.to_string();
        }

        // 3. Hourly Atrium Ops Sentinel
        let last_sent = runtime.knowledge.watermark_get(SENTINEL_KEY).unwrap_or(0.0);
        if now_epoch - last_sent >= 3600.0 {
            let summary = run_atrium_sentinel(&runtime, &atrium_token, true).await;
            let mut st = state.status.lock().await;
            st.last_sentinel_check = local_now.format("%Y-%m-%d %H:%M:%S").to_string();
            st.last_sentinel_summary = summary.to_string();
        }

        // 3b. Every 30 min: Brightspace ICS sync + 1-time 24h due reminders via iMessage
        let last_bs = runtime
            .knowledge
            .watermark_get(BRIGHTSPACE_SYNC_KEY)
            .unwrap_or(0.0);
        if now_epoch - last_bs >= 1800.0 && read_brightspace_url(&runtime.config.root_dir).is_some()
        {
            let _ = runtime
                .knowledge
                .watermark_set(BRIGHTSPACE_SYNC_KEY, now_epoch);
            let res = sync_brightspace_feed(&runtime.config, &runtime.knowledge).await;
            if res.get("ok").and_then(Value::as_bool) == Some(true) {
                let cache = load_brightspace_cache(&runtime.config);
                let due_24h = brightspace_upcoming(&cache, 1, 10);
                let notified_path = runtime.config.data_dir().join("brightspace_notified.json");
                let mut seen: std::collections::HashSet<String> =
                    std::fs::read_to_string(&notified_path)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default();
                let mut new_alerts = Vec::new();
                for item in due_24h {
                    let uid = item["uid"].as_str().unwrap_or("").to_string();
                    if !uid.is_empty() && seen.insert(uid) {
                        let sum = item["summary"].as_str().unwrap_or("Assignment");
                        let due = item["due_local"].as_str().unwrap_or("");
                        let rel = item["due_in"].as_str().unwrap_or("");
                        new_alerts.push(format!("{sum} ({due}, {rel})"));
                    }
                }
                if !new_alerts.is_empty() {
                    let msg = format!("Brightspace due within 24h: {}", new_alerts.join("; "));
                    let _ = notify_owner_imessage(&runtime, &msg).await;
                    if let Ok(bytes) = serde_json::to_vec(&seen) {
                        let _ = std::fs::write(&notified_path, bytes);
                    }
                }
                if auto_cfg.enabled && auto_cfg.brightspace_study_prep {
                    let _ = run_brightspace_study_prep(&runtime, &auto_cfg).await;
                }
            }
        }

        // 3c. Every 2 hours: Atrium Audio live site headless Chromium watchdog
        let last_wd = runtime
            .knowledge
            .watermark_get(SITE_WATCHDOG_KEY)
            .unwrap_or(0.0);
        if auto_cfg.enabled && auto_cfg.atrium_site_watchdog && now_epoch - last_wd >= 7200.0 {
            let _ = runtime
                .knowledge
                .watermark_set(SITE_WATCHDOG_KEY, now_epoch);
            let _ = run_atrium_site_watchdog(&runtime, &auto_cfg).await;
        }

        // 3d. Every 30 min (waking hours only, when Gmail OAuth token or plugin is connected): Email Triage
        let last_mail = runtime
            .knowledge
            .watermark_get(EMAIL_TRIAGE_KEY)
            .unwrap_or(0.0);
        let gmail_installed = runtime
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
        if auto_cfg.enabled
            && auto_cfg.email_triage
            && gmail_installed
            && !is_quiet_hours(&auto_cfg)
            && now_epoch - last_mail >= 1800.0
        {
            let _ = runtime.knowledge.watermark_set(EMAIL_TRIAGE_KEY, now_epoch);
            let _ = run_email_triage(&runtime, &auto_cfg).await;
        }

        // 4. Daily 8:00 AM Local Morning Brief via M6 Ollama + iMessage
        let last_brief = runtime
            .knowledge
            .watermark_get(MORNING_BRIEF_KEY)
            .unwrap_or(0.0);
        if should_run_nightly(
            last_brief,
            now_epoch,
            local_now.hour(),
            MORNING_BRIEF_HOUR_LOCAL as u8,
        ) {
            info!("scheduler: generating daily morning brief via local M6 Ollama");
            let _ = run_morning_brief(&runtime, &atrium_token, true).await;
            let mut st = state.status.lock().await;
            st.last_morning_brief = local_now.format("%Y-%m-%d %H:%M:%S").to_string();
        }

        // 5. Nightly maintenance window
        let last_epoch = runtime.knowledge.watermark_get(NIGHTLY_KEY).unwrap_or(0.0);
        if should_run_nightly(last_epoch, now_epoch, local_now.hour(), target_hour) {
            info!("scheduler: running nightly maintenance pass");
            let summary = run_nightly_maintenance(&runtime).await;
            let mut st = state.status.lock().await;
            st.last_nightly_run = local_now.format("%Y-%m-%d %H:%M:%S").to_string();
            st.last_nightly_summary = summary.to_string();
            if summary["ok"] != true {
                warn!("scheduler: nightly pass reported issue: {summary}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::should_run_nightly;

    #[test]
    fn nightly_gate_respects_hour_and_cooldown() {
        let base = 1_700_000_000.0;
        // Wrong hour never runs.
        assert!(!should_run_nightly(0.0, base, 2, 3));
        // Matching hour with no previous run runs.
        assert!(should_run_nightly(0.0, base, 3, 3));
        // Within 20-hour cooldown does not double-run.
        assert!(!should_run_nightly(base - 3600.0, base, 3, 3));
        assert!(!should_run_nightly(base - 19.0 * 3600.0, base, 3, 3));
        // At or after 20-hour cooldown runs again.
        assert!(should_run_nightly(base - 20.0 * 3600.0, base, 3, 3));
    }
}
