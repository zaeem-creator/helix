//! 24/7 Mac mini Core ambient state cache (`<live_state>`).
//!
//! Periodically refreshes read-only calendar, unread Gmail headers, Brightspace deadlines,
//! and Atrium KPIs in the background (zero cloud tokens, zero turn latency) so Helix can
//! answer situational questions immediately without spending multiple MCP round-trips.

use std::sync::Arc;
use std::time::Duration;

use chrono::Local;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tracing::debug;

use helix_core::adapters::brightspace::{
    load_cache as load_brightspace_cache, upcoming_from_cache as brightspace_upcoming,
};

use crate::AppState;

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Default, Serialize)]
pub struct AmbientSnapshot {
    pub updated_at: String,
    pub calendar_48h: Vec<String>,
    pub gmail_unread: Option<u64>,
    pub gmail_top: Vec<String>,
    pub deadlines_7d: Vec<String>,
    pub atrium_summary: String,
}

pub type AmbientCache = Arc<RwLock<AmbientSnapshot>>;

pub fn new_ambient_cache() -> AmbientCache {
    Arc::new(RwLock::new(AmbientSnapshot::default()))
}

pub async fn refresh_once(state: &AppState) -> AmbientSnapshot {
    let mut snap = AmbientSnapshot {
        updated_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        ..Default::default()
    };

    // 1. Brightspace deadlines (instant local JSON cache)
    let bs_cache = load_brightspace_cache(&state.runtime.config);
    for item in brightspace_upcoming(&bs_cache, 7, 6) {
        let sum = item["summary"].as_str().unwrap_or("Item");
        let course = item["course"].as_str().unwrap_or("");
        let due_in = item["due_in"].as_str().unwrap_or("");
        let due_local = item["due_local"].as_str().unwrap_or("");
        if course.is_empty() {
            snap.deadlines_7d
                .push(format!("{sum} ({due_local}, {due_in})"));
        } else {
            snap.deadlines_7d
                .push(format!("[{course}] {sum} ({due_local}, {due_in})"));
        }
    }

    // 2. Latest Atrium Sentinel KPIs (instant local JSON file written by scheduler)
    let sentinel_path = state.runtime.config.data_dir().join("sentinel_state.json");
    if let Ok(raw) = std::fs::read_to_string(&sentinel_path)
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
    {
        let users = v.get("users_total").and_then(Value::as_i64).unwrap_or(0);
        let paid = v.get("active_paid").and_then(Value::as_i64).unwrap_or(0);
        let mrr = v.get("mrr_cents").and_then(Value::as_i64).unwrap_or(0) as f64 / 100.0;
        let healthy = v.get("healthy").and_then(Value::as_bool).unwrap_or(true);
        if users > 0 || paid > 0 {
            snap.atrium_summary =
                format!("users={users}, active_paid={paid}, mrr=${mrr:.2}, healthy={healthy}");
        }
    }

    // 3. Google Calendar next 48h + Gmail unread summary in parallel (only if Google token exists)
    if state
        .runtime
        .config
        .data_dir()
        .join("google_token.json")
        .is_file()
    {
        let (cal_res, gmail_res) = tokio::join!(
            state
                .runtime
                .registry
                .call("calendar.events", json!({ "days": 2, "max_results": 6 })),
            state.runtime.registry.call(
                "gmail.summary",
                json!({ "max_results": 5, "query": "in:inbox is:unread" })
            ),
        );

        if cal_res.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(events) = cal_res.get("events").and_then(Value::as_array)
        {
            for ev in events.iter().take(6) {
                let title = ev["summary"].as_str().unwrap_or("Untitled");
                let start = ev["start"].as_str().unwrap_or("");
                if !title.is_empty() {
                    snap.calendar_48h.push(format!("{start}: {title}"));
                }
            }
        }

        if gmail_res.get("ok").and_then(Value::as_bool) == Some(true) {
            snap.gmail_unread = gmail_res.get("unread_count").and_then(Value::as_u64);
            if let Some(msgs) = gmail_res.get("messages").and_then(Value::as_array) {
                for m in msgs.iter().take(5) {
                    let from = m["from"].as_str().unwrap_or("").trim();
                    let subj = m["subject"].as_str().unwrap_or("(no subject)").trim();
                    let short_from = from
                        .split('<')
                        .next()
                        .unwrap_or(from)
                        .trim()
                        .trim_matches('"');
                    snap.gmail_top.push(format!("{short_from}: {subj}"));
                }
            }
        }
    }

    *state.ambient.write().await = snap.clone();
    debug!(
        "ambient: refreshed live_state (cal={}, gmail_unread={:?}, deadlines={})",
        snap.calendar_48h.len(),
        snap.gmail_unread,
        snap.deadlines_7d.len()
    );
    snap
}

/// Spawn the 24/7 Core background refresher (initial warm after 6s, then every 5 min).
pub async fn run_ambient_refresher(state: AppState) {
    tokio::time::sleep(Duration::from_secs(6)).await;
    let _ = refresh_once(&state).await;
    let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let _ = refresh_once(&state).await;
    }
}

/// Format a concise `<live_state>` block for injection into Core turns (0 ms, reads in-memory cache).
pub async fn format_live_state_block(state: &AppState) -> String {
    if !state.runtime.config.node.role.eq_ignore_ascii_case("core") {
        return String::new();
    }
    let snap = state.ambient.read().await.clone();
    let nodes = state.nodes.list().await;

    let mut lines: Vec<String> = Vec::new();
    if nodes.is_empty() {
        lines.push("- Connected Body devices: none currently online".into());
    } else {
        let names: Vec<String> = nodes
            .iter()
            .map(|n| format!("{} ({}, {} tools)", n.name, n.platform, n.tool_count))
            .collect();
        lines.push(format!("- Connected Body devices: {}", names.join(", ")));
    }

    if !snap.calendar_48h.is_empty() {
        lines.push(format!(
            "- Calendar (next 48h): {}",
            snap.calendar_48h.join(" | ")
        ));
    }
    if let Some(unread) = snap.gmail_unread {
        if snap.gmail_top.is_empty() {
            lines.push(format!("- Gmail unread: {unread}"));
        } else {
            lines.push(format!(
                "- Gmail unread ({unread}): {}",
                snap.gmail_top.join(" | ")
            ));
        }
    }
    if !snap.deadlines_7d.is_empty() {
        lines.push(format!(
            "- Brightspace deadlines (next 7d): {}",
            snap.deadlines_7d.join(" | ")
        ));
    }
    if !snap.atrium_summary.is_empty() {
        lines.push(format!("- Atrium Sentinel KPIs: {}", snap.atrium_summary));
    }

    if lines.is_empty() {
        return String::new();
    }
    let ts = if snap.updated_at.is_empty() {
        Local::now().format("%Y-%m-%d %H:%M").to_string()
    } else {
        snap.updated_at
    };
    format!(
        "<live_state updated=\"{ts}\">\nBackground Core snapshot (use live tools if the user asks for full bodies, mutations, or real-time changes):\n{}\n</live_state>",
        lines.join("\n")
    )
}
