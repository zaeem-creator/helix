//! Brightspace (D2L) official Calendar `.ics` feed sync & upcoming deadlines (`deadlines.upcoming`, `brightspace.sync`).
//!
//! Keeps `BRIGHTSPACE_ICS_URL` strictly server-side in `.env`, parses RFC 5545 VEVENT entries,
//! caches upcoming assignments/exams to `data/brightspace_events.json`, and updates the
//! `schoolwork/brightspace-deadlines` living topic in KnowledgeStore.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::HelixConfig;
use crate::knowledge::store::KnowledgeStore;
use crate::registry::{ToolRegistry, ToolSpec};

pub const BRIGHTSPACE_ENV_KEY: &str = "BRIGHTSPACE_ICS_URL";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrightspaceEvent {
    pub uid: String,
    pub summary: String,
    pub course: String,
    pub due_epoch: i64,
    pub due_local: String,
    pub description: String,
    pub location: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrightspaceCache {
    pub synced_at: String,
    pub synced_epoch: i64,
    pub total_events: usize,
    pub events: Vec<BrightspaceEvent>,
}

pub fn read_brightspace_url(root_dir: &Path) -> Option<String> {
    if let Ok(v) = std::env::var(BRIGHTSPACE_ENV_KEY) {
        let t = v.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    let raw = std::fs::read_to_string(root_dir.join(".env")).ok()?;
    let prefix = format!("{BRIGHTSPACE_ENV_KEY}=");
    raw.trim_start_matches('\u{feff}').lines().find_map(|line| {
        line.trim()
            .trim_start_matches('\u{feff}')
            .strip_prefix(&prefix)
            .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_string())
            .filter(|v| !v.is_empty())
    })
}

pub fn save_brightspace_url(root_dir: &Path, url: Option<&str>) -> std::io::Result<()> {
    let env_path = root_dir.join(".env");
    let existing = std::fs::read_to_string(&env_path).unwrap_or_default();
    let prefix = format!("{BRIGHTSPACE_ENV_KEY}=");
    let mut lines: Vec<String> = existing
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|l| !l.trim().trim_start_matches('\u{feff}').starts_with(&prefix))
        .map(ToString::to_string)
        .collect();
    if let Some(v) = url
        && !v.trim().is_empty()
    {
        lines.push(format!("{BRIGHTSPACE_ENV_KEY}={}", v.trim()));
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    std::fs::write(&env_path, out.as_bytes())
}

pub fn cache_path(cfg: &HelixConfig) -> PathBuf {
    cfg.data_dir().join("brightspace_events.json")
}

pub fn load_cache(cfg: &HelixConfig) -> BrightspaceCache {
    std::fs::read_to_string(cache_path(cfg))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn unescape_ics(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\\N", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
        .trim()
        .to_string()
}

fn parse_ics_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let clean = raw.trim();
    if let Some(utc_part) = clean.strip_suffix('Z')
        && let Ok(ndt) = NaiveDateTime::parse_from_str(utc_part, "%Y%m%dT%H%M%S")
    {
        return Some(Utc.from_utc_datetime(&ndt));
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(clean, "%Y%m%dT%H%M%S") {
        return Local
            .from_local_datetime(&ndt)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc));
    }
    if let Ok(nd) = NaiveDate::parse_from_str(clean, "%Y%m%d")
        && let Some(ndt) = nd.and_hms_opt(23, 59, 0)
    {
        return Local
            .from_local_datetime(&ndt)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc));
    }
    None
}

fn extract_course(summary: &str, location: &str) -> String {
    // Brightspace frequently puts course name in LOCATION or at the end/start of SUMMARY
    let loc = location.trim();
    if !loc.is_empty() && loc.len() <= 80 {
        return loc.to_string();
    }
    if let Some((_, right)) = summary.rsplit_once(" - ")
        && right.len() <= 48
    {
        return right.trim().to_string();
    }
    String::new()
}

/// Pure RFC 5545 `.ics` VEVENT parser (handles line unfolding, UTC/local dates, escaping).
pub fn parse_ics_events(ics_raw: &str) -> Vec<BrightspaceEvent> {
    // Unfold RFC 5545 continuation lines (CRLF or LF followed by space/tab)
    let normalized = ics_raw.replace("\r\n", "\n");
    let mut lines: Vec<String> = Vec::new();
    for line in normalized.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&line[1..]);
            }
        } else {
            lines.push(line.to_string());
        }
    }

    let mut events = Vec::new();
    let mut in_event = false;
    let mut uid = String::new();
    let mut summary = String::new();
    let mut description = String::new();
    let mut location = String::new();
    let mut dtstart = String::new();
    let mut dtend = String::new();

    for line in lines {
        let t = line.trim();
        if t == "BEGIN:VEVENT" {
            in_event = true;
            uid.clear();
            summary.clear();
            description.clear();
            location.clear();
            dtstart.clear();
            dtend.clear();
            continue;
        }
        if t == "END:VEVENT" {
            if in_event && !summary.is_empty() {
                let raw_dt = if !dtend.is_empty() { &dtend } else { &dtstart };
                if let Some(dt) = parse_ics_timestamp(raw_dt) {
                    let due_local = dt
                        .with_timezone(&Local)
                        .format("%a %b %d, %I:%M %p")
                        .to_string();
                    let course = extract_course(&summary, &location);
                    let final_uid = if uid.is_empty() {
                        format!("{}_{}", dt.timestamp(), summary.len())
                    } else {
                        uid.clone()
                    };
                    events.push(BrightspaceEvent {
                        uid: final_uid,
                        summary: summary.clone(),
                        course,
                        due_epoch: dt.timestamp(),
                        due_local,
                        description: if description.len() > 400 {
                            format!(
                                "{}...",
                                &description[..description.floor_char_boundary(400)]
                            )
                        } else {
                            description.clone()
                        },
                        location: location.clone(),
                    });
                }
            }
            in_event = false;
            continue;
        }
        if !in_event {
            continue;
        }
        if let Some((prop, val)) = line.split_once(':') {
            let key = prop.split(';').next().unwrap_or("").to_ascii_uppercase();
            match key.as_str() {
                "UID" => uid = val.trim().to_string(),
                "SUMMARY" => summary = unescape_ics(val),
                "DESCRIPTION" => description = unescape_ics(val),
                "LOCATION" => location = unescape_ics(val),
                "DTSTART" => dtstart = val.trim().to_string(),
                "DTEND" => dtend = val.trim().to_string(),
                _ => {}
            }
        }
    }

    events.sort_by_key(|e| e.due_epoch);
    events
}

pub fn upcoming_from_cache(cache: &BrightspaceCache, days: i64, limit: usize) -> Vec<Value> {
    let now = Utc::now().timestamp();
    let max_ts = now + days.clamp(1, 180) * 86_400;
    cache
        .events
        .iter()
        .filter(|e| e.due_epoch >= now - 3600 && e.due_epoch <= max_ts)
        .take(limit)
        .map(|e| {
            let delta_h = (e.due_epoch - now) as f64 / 3600.0;
            let in_text = if delta_h < 0.0 {
                "due now".to_string()
            } else if delta_h < 24.0 {
                format!("in {:.1}h", delta_h)
            } else {
                format!("in {:.1}d", delta_h / 24.0)
            };
            json!({
                "uid": e.uid,
                "summary": e.summary,
                "course": e.course,
                "due_local": e.due_local,
                "due_epoch": e.due_epoch,
                "due_in": in_text,
                "description": e.description,
            })
        })
        .collect()
}

pub async fn sync_brightspace_feed(cfg: &HelixConfig, kb: &KnowledgeStore) -> Value {
    let Some(url) = read_brightspace_url(&cfg.root_dir) else {
        return json!({
            "ok": false,
            "configured": false,
            "error": "brightspace_ics_url_not_configured",
        });
    };
    let client = reqwest::Client::builder()
        .user_agent("Helix-Core/0.1")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => return json!({ "ok": false, "error": format!("brightspace_fetch_failed:{e}") }),
    };
    if !resp.status().is_success() {
        return json!({
            "ok": false,
            "error": format!("brightspace_http_{}", resp.status().as_u16()),
        });
    }
    let body = match resp.text().await {
        Ok(t) => t,
        Err(e) => return json!({ "ok": false, "error": format!("brightspace_read_failed:{e}") }),
    };
    if !body.contains("BEGIN:VCALENDAR") {
        return json!({ "ok": false, "error": "invalid_ics_feed_response" });
    }

    let events = parse_ics_events(&body);
    let cache = BrightspaceCache {
        synced_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        synced_epoch: Utc::now().timestamp(),
        total_events: events.len(),
        events,
    };
    let _ = std::fs::create_dir_all(cfg.data_dir());
    if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
        let _ = std::fs::write(cache_path(cfg), bytes);
    }

    let upcoming_14 = upcoming_from_cache(&cache, 14, 25);
    let mut md = format!("# Brightspace Deadlines (Synced {})\n\n", cache.synced_at);
    if upcoming_14.is_empty() {
        md.push_str("No upcoming assignments or exams in the next 14 days.\n");
    } else {
        for item in &upcoming_14 {
            let sum = item["summary"].as_str().unwrap_or("");
            let course = item["course"].as_str().unwrap_or("");
            let due = item["due_local"].as_str().unwrap_or("");
            let rel = item["due_in"].as_str().unwrap_or("");
            if course.is_empty() {
                md.push_str(&format!("- **{sum}** ({due}, {rel})\n"));
            } else {
                md.push_str(&format!("- **[{course}] {sum}** ({due}, {rel})\n"));
            }
        }
    }
    let _ = kb.upsert_topic(
        "schoolwork/brightspace-deadlines",
        "Brightspace Upcoming Deadlines",
        &md,
        None,
        None,
    );

    json!({
        "ok": true,
        "configured": true,
        "synced_at": cache.synced_at,
        "total_events": cache.total_events,
        "upcoming_14d_count": upcoming_14.len(),
        "upcoming": upcoming_14,
    })
}

pub fn register_brightspace_tools(
    registry: &mut ToolRegistry,
    config: Arc<HelixConfig>,
    knowledge: Arc<KnowledgeStore>,
) {
    // deadlines.upcoming (also wired into router fast-path for "what's due" / "deadlines")
    {
        let cfg = config.clone();
        let kb = knowledge.clone();
        registry.register(ToolSpec {
            name: "deadlines.upcoming".into(),
            domain: "mail_cal".into(),
            description: "List upcoming Brightspace assignments, quizzes, and exams from the synced calendar feed.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "days": { "type": "integer", "description": "Lookahead window in days (default 14)." },
                    "refresh": { "type": "boolean", "description": "Force live ICS refresh first." }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                let kb = kb.clone();
                Box::pin(async move {
                    let days = params.get("days").and_then(Value::as_i64).unwrap_or(14);
                    let refresh = params.get("refresh").and_then(Value::as_bool).unwrap_or(false);
                    let mut cache = load_cache(&cfg);
                    let stale = Utc::now().timestamp() - cache.synced_epoch > 1800;
                    if (refresh || stale || cache.events.is_empty())
                        && read_brightspace_url(&cfg.root_dir).is_some()
                    {
                        let _ = sync_brightspace_feed(&cfg, &kb).await;
                        cache = load_cache(&cfg);
                    }
                    if read_brightspace_url(&cfg.root_dir).is_none() && cache.events.is_empty() {
                        return json!({
                            "ok": false,
                            "error": "brightspace_not_configured: paste your Brightspace Calendar Subscribe ICS URL in Helix System settings",
                        });
                    }
                    let upcoming = upcoming_from_cache(&cache, days, 20);
                    json!({
                        "ok": true,
                        "synced_at": cache.synced_at,
                        "days": days,
                        "count": upcoming.len(),
                        "deadlines": upcoming,
                    })
                })
            }),
        });
    }

    // brightspace.sync
    {
        let cfg = config;
        let kb = knowledge;
        registry.register(ToolSpec {
            name: "brightspace.sync".into(),
            domain: "mail_cal".into(),
            description: "Force a live sync of the Brightspace Calendar ICS feed and update the Schoolwork deadlines note.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let cfg = cfg.clone();
                let kb = kb.clone();
                Box::pin(async move { sync_brightspace_feed(&cfg, &kb).await })
            }),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::parse_ics_events;

    #[test]
    fn parses_folded_brightspace_ics_events() {
        let sample = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:evt-1\r\nSUMMARY:HW 4 Signal Processing - ECE 301\r\nDESCRIPTION:Submit PDF on\r\n  Brightspace before midnight\\, show all work.\r\nLOCATION:ECE 301\r\nDTSTART:20261210T045900Z\r\nDTEND:20261210T045900Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let events = parse_ics_events(sample);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].uid, "evt-1");
        assert_eq!(events[0].course, "ECE 301");
        assert!(
            events[0]
                .description
                .contains("Brightspace before midnight, show all work.")
        );
    }
}
