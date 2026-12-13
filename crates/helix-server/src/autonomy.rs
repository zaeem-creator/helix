//! 24/7 Autonomous Mission Engine for Helix Core (runs on the always-on M6 Mac mini).
//!
//! Turns Helix from a passive chatbot into a proactive multi-agent chief of staff:
//! 1. Scheduled Reminders & Recurring Agent Missions (checks SQLite `reminders` every minute).
//! 2. Brightspace Study-Prep Autopilot (72h before an assignment/exam, delegates to an Academic/Research
//!    specialist to create a Study Guide, Concept Breakdown, Rubric Checklist & Practice Questions
//!    in Schoolwork Knowledge, then texts the user).
//! 3. Proactive Inbox Triage (checks unread urgent emails when Gmail is connected, drafts replies,
//!    and alerts via iMessage only when something genuinely important arrives).
//! 4. Live Site Watchdog (runs headless Mac mini Chromium checks on the configured `ATRIUM_BASE_URL`
//!    and alerts immediately on errors/outages).
//! 5. Quiet-hours aware iMessage delivery + persistent Autonomy Activity Feed.

use std::collections::HashSet;
use std::path::PathBuf;

use chrono::{Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::info;

use helix_core::adapters::brightspace::{
    load_cache as load_brightspace_cache, upcoming_from_cache as brightspace_upcoming,
};
use helix_core::runtime::TurnRuntime;

use crate::imessage::send_imessage;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutonomyConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_quiet_start")]
    pub quiet_start_hour: u8,
    #[serde(default = "default_quiet_end")]
    pub quiet_end_hour: u8,
    #[serde(default = "default_true")]
    pub reminders_autopilot: bool,
    #[serde(default = "default_true")]
    pub brightspace_study_prep: bool,
    #[serde(default = "default_true")]
    pub atrium_site_watchdog: bool,
    #[serde(default = "default_true")]
    pub email_triage: bool,
}

fn default_true() -> bool {
    true
}
fn default_quiet_start() -> u8 {
    23
}
fn default_quiet_end() -> u8 {
    7
}

impl Default for AutonomyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            quiet_start_hour: 23,
            quiet_end_hour: 7,
            reminders_autopilot: true,
            brightspace_study_prep: true,
            atrium_site_watchdog: true,
            email_triage: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutonomyLogEntry {
    pub timestamp: String,
    pub mission: String,
    pub agent: String,
    pub ok: bool,
    pub summary: String,
    pub topic_slug: String,
    pub imessage_sent: bool,
}

fn config_path(runtime: &TurnRuntime) -> PathBuf {
    runtime.config.data_dir().join("autonomy_config.json")
}

fn log_path(runtime: &TurnRuntime) -> PathBuf {
    runtime.config.data_dir().join("autonomy_log.json")
}

pub fn load_autonomy_config(runtime: &TurnRuntime) -> AutonomyConfig {
    std::fs::read_to_string(config_path(runtime))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_autonomy_config(runtime: &TurnRuntime, cfg: &AutonomyConfig) -> std::io::Result<()> {
    let _ = std::fs::create_dir_all(runtime.config.data_dir());
    let bytes = serde_json::to_vec_pretty(cfg).unwrap_or_default();
    std::fs::write(config_path(runtime), bytes)
}

pub fn load_autonomy_log(runtime: &TurnRuntime) -> Vec<AutonomyLogEntry> {
    std::fs::read_to_string(log_path(runtime))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn append_autonomy_log(runtime: &TurnRuntime, entry: AutonomyLogEntry) {
    let mut entries = load_autonomy_log(runtime);
    entries.insert(0, entry);
    entries.truncate(60);
    let _ = std::fs::create_dir_all(runtime.config.data_dir());
    if let Ok(bytes) = serde_json::to_vec_pretty(&entries) {
        let _ = std::fs::write(log_path(runtime), bytes);
    }
}

pub fn is_quiet_hours(cfg: &AutonomyConfig) -> bool {
    let h = Local::now().hour() as u8;
    if cfg.quiet_start_hour > cfg.quiet_end_hour {
        h >= cfg.quiet_start_hour || h < cfg.quiet_end_hour
    } else {
        h >= cfg.quiet_start_hour && h < cfg.quiet_end_hour
    }
}

async fn maybe_text_owner(
    runtime: &TurnRuntime,
    cfg: &AutonomyConfig,
    text: &str,
    critical: bool,
) -> bool {
    if !cfg!(target_os = "macos") || !runtime.config.imessage.enabled {
        return false;
    }
    if !critical && is_quiet_hours(cfg) {
        return false;
    }
    let Some(recipient) = runtime.config.imessage.allowed_senders.first() else {
        return false;
    };
    send_imessage(recipient, text).await.is_ok()
}

/// Fire any due SQLite reminders, Helix self-wakeups (`agent="helix"` or `"helix:<session>"`),
/// or recurring autonomous specialist missions.
pub async fn run_due_reminders(
    runtime: &TurnRuntime,
    cfg: &AutonomyConfig,
    ws_tx: Option<&tokio::sync::broadcast::Sender<String>>,
) -> Value {
    let now = Utc::now().timestamp() as f64;
    let due = match runtime.knowledge.due_reminders(now) {
        Ok(list) => list,
        Err(e) => return json!({ "ok": false, "error": e.to_string() }),
    };
    if due.is_empty() {
        return json!({ "ok": true, "fired": 0 });
    }

    let mut fired = 0usize;
    for rem in due {
        // Advance or complete first so a restart cannot double-fire
        if rem.repeat_hours > 0 {
            let next_due = now + (rem.repeat_hours as f64) * 3600.0;
            let _ = runtime
                .knowledge
                .advance_repeating_reminder(&rem.id, next_due);
        } else {
            let _ = runtime.knowledge.complete_reminder(&rem.id);
        }

        let agent_trimmed = rem.agent_slug.trim();
        let is_helix_wakeup = agent_trimmed.eq_ignore_ascii_case("helix")
            || agent_trimmed.to_lowercase().starts_with("helix:");

        let (summary, agent_used, topic_slug, ok) = if is_helix_wakeup {
            let target_session = agent_trimmed
                .split_once(':')
                .map(|(_, s)| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("project:general")
                .to_string();
            let origin = format!(
                "<device from=\"scheduler\" platform=\"macos\" client=\"autonomy\">Autonomous scheduled follow-up triggered by Helix Core for session `{target_session}`. Execute the requested check or action using your full Mac mini and laptop tools, and summarize the outcome plainly for the user. If more waiting is required, schedule another `reminders_add(agent=\"helix:{target_session}\", in_minutes=...)` instead of blocking.</device>"
            );
            let outcome = runtime
                .ask(&target_session, &rem.text, "chat", &origin, None)
                .await;
            let ok = outcome.error.is_empty();
            let reply_text = outcome.reply.clone();
            if let Some(tx) = ws_tx
                && !reply_text.is_empty()
            {
                let _ = tx.send(
                    json!({
                        "type": "system_message",
                        "session": target_session,
                        "text": reply_text,
                        "model": outcome.model,
                    })
                    .to_string(),
                );
            }
            let flat = reply_text.split_whitespace().collect::<Vec<_>>().join(" ");
            let clipped = if flat.len() > 260 {
                format!("{}...", &flat[..flat.floor_char_boundary(260)])
            } else {
                flat
            };
            (
                clipped,
                format!("helix:{target_session}"),
                String::new(),
                ok,
            )
        } else if !agent_trimmed.is_empty() {
            let res = runtime
                .registry
                .call(
                    "agents.delegate",
                    json!({
                        "agent": agent_trimmed,
                        "task": rem.text,
                        "context": "Triggered autonomously by Helix scheduled mission. Be concise and actionable.",
                    }),
                )
                .await;
            let ok = res.get("ok").and_then(Value::as_bool) == Some(true);
            let out = res
                .get("output")
                .and_then(Value::as_str)
                .unwrap_or("Completed scheduled mission.")
                .to_string();
            let slug = format!("autonomy/mission-{}", rem.id);
            let title_short: String = rem.text.chars().take(60).collect();
            let _ = runtime.knowledge.upsert_topic(
                &slug,
                &format!("Autonomous Mission: {title_short}"),
                &out,
                None,
                None,
            );
            let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
            let clipped = if flat.len() > 260 {
                format!("{}...", &flat[..flat.floor_char_boundary(260)])
            } else {
                flat
            };
            (clipped, agent_trimmed.to_string(), slug, ok)
        } else {
            (
                format!("Reminder: {}", rem.text),
                "helix".into(),
                String::new(),
                true,
            )
        };

        let msg = if agent_used == "helix" || agent_used.starts_with("helix:") {
            summary.clone()
        } else {
            format!("Helix ({agent_used}): {summary}")
        };
        let sent = maybe_text_owner(runtime, cfg, &msg, true).await;
        append_autonomy_log(
            runtime,
            AutonomyLogEntry {
                timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                mission: "scheduled_reminder".into(),
                agent: agent_used,
                ok,
                summary,
                topic_slug,
                imessage_sent: sent,
            },
        );
        fired += 1;
    }

    json!({ "ok": true, "fired": fired })
}

/// Brightspace Study-Prep Autopilot: 72h before a deadline, delegates to an Academic/Research
/// specialist to prepare a Study Guide, Concept Breakdown, Rubric Checklist, and Practice Questions.
pub async fn run_brightspace_study_prep(runtime: &TurnRuntime, cfg: &AutonomyConfig) -> Value {
    let cache = load_brightspace_cache(&runtime.config);
    let upcoming = brightspace_upcoming(&cache, 3, 8);
    if upcoming.is_empty() {
        return json!({ "ok": true, "prepared": 0, "reason": "no_deadlines_within_72h" });
    }

    let done_path = runtime.config.data_dir().join("study_prep_done.json");
    let mut done_uids: HashSet<String> = std::fs::read_to_string(&done_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Pick best academic/research specialist available in the 283-agent catalog
    let chosen_agent = runtime
        .agents
        .search(
            "academic study guide tutor research exam prep",
            Some("academic"),
            1,
        )
        .into_iter()
        .next()
        .or_else(|| {
            runtime
                .agents
                .search("research study breakdown", None, 1)
                .into_iter()
                .next()
        })
        .map(|a| a.slug)
        .unwrap_or_else(|| "research-research-analyst".into());

    let mut prepared = 0usize;
    for item in upcoming.into_iter().take(2) {
        let uid = item["uid"].as_str().unwrap_or("").to_string();
        if uid.is_empty() || done_uids.contains(&uid) {
            continue;
        }
        let title = item["summary"].as_str().unwrap_or("Assignment");
        let course = item["course"].as_str().unwrap_or("Schoolwork");
        let due_local = item["due_local"].as_str().unwrap_or("");
        let desc = item["description"].as_str().unwrap_or("");

        let task = format!(
            "Prepare a concise, practical Study & Execution Prep Guide for the user (do NOT write a submittable assignment solution; help them master and complete it fast).\n\
             Course: {course}\n\
             Item: {title}\n\
             Due: {due_local}\n\
             Details: {desc}\n\n\
             Include:\n\
             1. Core concepts & formulas to review\n\
             2. Step-by-step work plan and time estimate\n\
             3. Common pitfalls / rubric checklist\n\
             4. 3 quick self-check practice questions"
        );

        let res = runtime
            .registry
            .call(
                "agents.delegate",
                json!({
                    "agent": chosen_agent,
                    "task": task,
                }),
            )
            .await;

        let ok = res.get("ok").and_then(Value::as_bool) == Some(true);
        let body = res
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if ok && !body.is_empty() {
            let safe_uid: String = uid
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(28)
                .collect();
            let slug = format!("schoolwork/prep-{}", safe_uid.to_lowercase());
            let _ = runtime.knowledge.upsert_topic(
                &slug,
                &format!("Study Prep: {title} ({course})"),
                &format!("Due: {due_local}\nPrepared by: `@{chosen_agent}`\n\n{body}"),
                None,
                None,
            );
            done_uids.insert(uid);
            if let Ok(bytes) = serde_json::to_vec(&done_uids) {
                let _ = std::fs::write(&done_path, bytes);
            }
            let notice = format!(
                "Helix prepared a study guide for {title} ({course}, due {due_local}). Check Schoolwork -> Knowledge."
            );
            let sent = maybe_text_owner(runtime, cfg, &notice, false).await;
            append_autonomy_log(
                runtime,
                AutonomyLogEntry {
                    timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    mission: "brightspace_study_prep".into(),
                    agent: chosen_agent.clone(),
                    ok: true,
                    summary: format!("Prepared study guide for {title} ({course})"),
                    topic_slug: slug,
                    imessage_sent: sent,
                },
            );
            prepared += 1;
        }
    }

    json!({ "ok": true, "prepared": prepared, "agent": chosen_agent })
}

/// 3. 24/7 Headless Website Watchdog (mobile health check on Mac mini using `ATRIUM_BASE_URL`).
pub async fn run_atrium_site_watchdog(runtime: &TurnRuntime, cfg: &AutonomyConfig) -> Value {
    let Some(site_url) = crate::atrium::atrium_base_url(&runtime.config.root_dir) else {
        return json!({ "ok": true, "skipped": "ATRIUM_BASE_URL not configured" });
    };
    let mobile = runtime
        .registry
        .call(
            "web.check_site",
            json!({ "url": site_url, "viewport": "mobile" }),
        )
        .await;
    let healthy = mobile.get("healthy").and_then(Value::as_bool) == Some(true);
    let status = mobile.get("status").and_then(Value::as_i64).unwrap_or(0);
    let errs = mobile
        .get("console_errors")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let overflow = mobile
        .get("horizontal_overflow")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let summary = if healthy {
        format!("{site_url} mobile healthy (HTTP {status}, 0 console errors, overflow={overflow}).")
    } else {
        format!(
            "ALERT: {site_url} check failed (HTTP {status}, {errs} console errors, overflow={overflow})."
        )
    };

    let sent = if !healthy {
        maybe_text_owner(runtime, cfg, &format!("Helix Watchdog: {summary}"), true).await
    } else {
        false
    };

    append_autonomy_log(
        runtime,
        AutonomyLogEntry {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            mission: "atrium_site_watchdog".into(),
            agent: "mac-browser-worker".into(),
            ok: healthy,
            summary: summary.clone(),
            topic_slug: String::new(),
            imessage_sent: sent,
        },
    );

    json!({
        "ok": true,
        "healthy": healthy,
        "status": status,
        "console_errors": errs,
        "horizontal_overflow": overflow,
        "imessage_sent": sent,
        "summary": summary,
    })
}

/// Proactive Email Triage: checks unread important emails via Helix's connected Gmail adapter
/// (or plugin), saves a crisp triage note + reply drafts, and texts only if urgent.
pub async fn run_email_triage(runtime: &TurnRuntime, cfg: &AutonomyConfig) -> Value {
    let prompt = "Check unread emails from the last 4 hours using `gmail_search` (query: `in:inbox is:unread newer_than:4h`) if Gmail is connected on this Mac mini. \
                  Ignore newsletters, promos, automated receipts, and spam. \
                  If Gmail is not connected, reply strictly with JSON: {\"available\":false,\"urgent\":[]}. \
                  Otherwise reply strictly with JSON: {\"available\":true,\"urgent\":[{\"from\":\"...\",\"subject\":\"...\",\"why\":\"...\",\"draft\":\"...\"}],\"summary\":\"...\"}.";
    let outcome = runtime
        .ask("autonomy:email-triage", prompt, "chat", "", None)
        .await;
    let raw = outcome.reply.trim();
    let parsed = raw
        .find('{')
        .and_then(|s| raw.rfind('}').map(|e| &raw[s..=e]))
        .and_then(|slice| serde_json::from_str::<Value>(slice).ok());

    let Some(data) = parsed else {
        return json!({ "ok": false, "error": "triage_unparseable", "raw": raw.chars().take(200).collect::<String>() });
    };
    if data.get("available").and_then(Value::as_bool) != Some(true) {
        return json!({
            "ok": true,
            "available": false,
            "note": "Sign into the Gmail plugin on your Mac mini to activate autonomous inbox triage.",
        });
    }

    let urgent = data
        .get("urgent")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let summary = data
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("Inbox checked.")
        .to_string();

    let mut topic_slug = String::new();
    let mut sent = false;
    if !urgent.is_empty() {
        topic_slug = "inbox/triage-latest".into();
        let mut md = format!(
            "# Urgent Email Triage ({})\n\n{}\n\n",
            Local::now().format("%Y-%m-%d %H:%M"),
            summary
        );
        let mut lines = Vec::new();
        for u in urgent.iter().take(5) {
            let from = u["from"].as_str().unwrap_or("");
            let subj = u["subject"].as_str().unwrap_or("");
            let why = u["why"].as_str().unwrap_or("");
            let draft = u["draft"].as_str().unwrap_or("");
            md.push_str(&format!(
                "## {subj}\n- From: {from}\n- Why: {why}\n- Suggested reply: {draft}\n\n"
            ));
            lines.push(format!("{from}: {subj}"));
        }
        let _ = runtime.knowledge.upsert_topic(
            &topic_slug,
            "Urgent Email Triage & Drafts",
            &md,
            None,
            None,
        );
        let text = format!(
            "Helix Inbox ({} urgent): {}. Drafts saved in Knowledge.",
            urgent.len(),
            lines.join(" | ")
        );
        sent = maybe_text_owner(runtime, cfg, &text, false).await;
    }

    append_autonomy_log(
        runtime,
        AutonomyLogEntry {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            mission: "email_triage".into(),
            agent: "helix-triage".into(),
            ok: true,
            summary: format!("{} urgent item(s): {}", urgent.len(), summary),
            topic_slug,
            imessage_sent: sent,
        },
    );

    info!("autonomy: email triage checked ({} urgent)", urgent.len());
    json!({
        "ok": true,
        "available": true,
        "urgent_count": urgent.len(),
        "summary": summary,
        "imessage_sent": sent,
    })
}
