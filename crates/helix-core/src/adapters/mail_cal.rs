//! Direct Gmail and Google Calendar adapter (`mail_cal` domain).
//!
//! Uses `data/google_token.json` OAuth credentials via `scripts/google_mail_cal.py`
//! with automatic token refresh and code-enforced safety confirmation on outbound
//! sends and destructive mutations.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::adapters::cad3d::find_cad_python;
use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

pub async fn run_google_mail_cal(cfg: &HelixConfig, action: &str, params: &Value) -> Value {
    let py = find_cad_python(cfg);
    let script = cfg.root_dir.join("scripts").join("google_mail_cal.py");
    if !script.is_file() {
        return json!({
            "ok": false,
            "error": format!("google_mail_cal_script_missing:{}", script.display()),
        });
    }
    let token_path = cfg.data_dir().join("google_token.json");
    let req = json!({
        "action": action,
        "token_path": token_path.display().to_string(),
        "params": params,
    });
    let payload = serde_json::to_vec(&req).unwrap_or_default();

    let mut cmd = Command::new(&py);
    cmd.arg(&script)
        .current_dir(&cfg.root_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "error": format!("mail_cal_spawn_failed:{e}") }),
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload).await;
        drop(stdin);
    }

    match tokio::time::timeout(Duration::from_secs(25), child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines().rev() {
                let t = line.trim();
                if t.starts_with('{')
                    && let Ok(v) = serde_json::from_str::<Value>(t)
                {
                    return v;
                }
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            json!({ "ok": false, "error": format!("mail_cal_bad_output:{}", stderr.trim()) })
        }
        Ok(Err(e)) => json!({ "ok": false, "error": format!("mail_cal_wait_failed:{e}") }),
        Err(_) => json!({ "ok": false, "error": "mail_cal_timeout" }),
    }
}

pub fn register_mail_cal_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // gmail.summary (also backs the router fast-path `check my email` / `inbox`)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "gmail.summary".into(),
            domain: "mail_cal".into(),
            description: "Fetch the user's Gmail inbox unread count and the latest inbox messages (sender, subject, date, snippet, unread status).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "max_results": { "type": "integer", "description": "Number of recent messages to return (default 10, max 25)." },
                    "query": { "type": "string", "description": "Optional Gmail search filter (default 'in:inbox')." }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "gmail.summary", &params).await })
            }),
        });
    }

    // gmail.search
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "gmail.search".into(),
            domain: "mail_cal".into(),
            description: "Search Gmail messages using standard Gmail query syntax (e.g. 'from:alice', 'is:unread', 'subject:invoice newer_than:7d').".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Gmail query string." },
                    "max_results": { "type": "integer", "description": "Max messages to return (default 15, max 40)." }
                },
                "required": ["query"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "gmail.search", &params).await })
            }),
        });
    }

    // gmail.read
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "gmail.read".into(),
            domain: "mail_cal".into(),
            description: "Read the full plain-text body and headers of a Gmail message (`message_id`) or entire conversation thread (`thread_id`).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string", "description": "Gmail message ID." },
                    "thread_id": { "type": "string", "description": "Gmail thread ID to read all messages in the thread." },
                    "max_chars": { "type": "integer", "description": "Max body characters per message (default 12000)." }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "gmail.read", &params).await })
            }),
        });
    }

    // gmail.draft (safe: saves a draft in Gmail without sending)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "gmail.draft".into(),
            domain: "mail_cal".into(),
            description: "Create a Gmail draft (new email or threaded reply via `reply_to_message_id`) without sending it.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "Recipient email address (optional when `reply_to_message_id` is set)." },
                    "subject": { "type": "string", "description": "Email subject (optional when replying)." },
                    "body": { "type": "string", "description": "Plain-text email body." },
                    "cc": { "type": "string" },
                    "bcc": { "type": "string" },
                    "reply_to_message_id": { "type": "string", "description": "Message ID being replied to (auto-populates thread and headers)." },
                    "thread_id": { "type": "string" }
                },
                "required": ["body"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "gmail.draft", &params).await })
            }),
        });
    }

    // gmail.send (destructive: requires user confirmation)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "gmail.send".into(),
            domain: "mail_cal".into(),
            description: "Send an email or existing Gmail draft (`draft_id`). Always requires user confirmation first.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "Recipient email address." },
                    "subject": { "type": "string", "description": "Email subject." },
                    "body": { "type": "string", "description": "Plain-text email body." },
                    "cc": { "type": "string" },
                    "bcc": { "type": "string" },
                    "reply_to_message_id": { "type": "string", "description": "Message ID to reply to in-thread." },
                    "draft_id": { "type": "string", "description": "Optional existing draft ID to send." }
                }
            }),
            destructive: true,
            destructive_when: None,
            spoken_template: "send that email to {}".into(),
            spoken_keys: vec!["to".into(), "draft_id".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "gmail.send", &params).await })
            }),
        });
    }

    // gmail.modify (destructive only when trashing; archive/read/star non-destructive or trash gated)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "gmail.modify".into(),
            domain: "mail_cal".into(),
            description: "Archive, mark read/unread, star, label, or trash a Gmail message.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string" },
                    "archive": { "type": "boolean", "description": "Remove from INBOX." },
                    "mark_read": { "type": "boolean" },
                    "mark_unread": { "type": "boolean" },
                    "star": { "type": "boolean" },
                    "trash": { "type": "boolean", "description": "Move message to Trash (requires confirmation)." },
                    "add_labels": { "type": "array", "items": { "type": "string" } },
                    "remove_labels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["message_id"]
            }),
            destructive: false,
            destructive_when: Some(Arc::new(|p: &Value| {
                p.get("trash").and_then(Value::as_bool) == Some(true)
            })),
            spoken_template: "move email {} to trash".into(),
            spoken_keys: vec!["message_id".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "gmail.modify", &params).await })
            }),
        });
    }

    // calendar.calendars
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "calendar.calendars".into(),
            domain: "mail_cal".into(),
            description: "List connected Google Calendars and their IDs.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(
                    async move { run_google_mail_cal(&cfg, "calendar.calendars", &params).await },
                )
            }),
        });
    }

    // calendar.events
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "calendar.events".into(),
            domain: "mail_cal".into(),
            description: "List upcoming or date-bounded Google Calendar events across connected calendars.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "time_min": { "type": "string", "description": "Start date `YYYY-MM-DD` or ISO-8601 timestamp (defaults to start of today)." },
                    "time_max": { "type": "string", "description": "End date `YYYY-MM-DD` or ISO-8601 timestamp (defaults to `days` ahead)." },
                    "days": { "type": "integer", "description": "Number of days ahead from today when `time_max` is omitted (default 7)." },
                    "query": { "type": "string", "description": "Optional text filter." },
                    "calendar_id": { "type": "string", "description": "Specific calendar ID (omit to query all selected calendars)." },
                    "include_holidays": { "type": "boolean", "description": "Include US Holidays calendar (default false)." },
                    "max_results": { "type": "integer", "description": "Max events to return (default 40)." }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "calendar.events", &params).await })
            }),
        });
    }

    // calendar.create
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "calendar.create".into(),
            domain: "mail_cal".into(),
            description: "Create an event on Google Calendar. Requires confirmation when inviting external attendees.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "Event title." },
                    "start": { "type": "string", "description": "Start ISO-8601 datetime (e.g. `2026-12-07T14:00:00`) or `YYYY-MM-DD` for all-day." },
                    "end": { "type": "string", "description": "End ISO-8601 datetime or `YYYY-MM-DD` (defaults to +1 hour or +1 day)." },
                    "location": { "type": "string" },
                    "description": { "type": "string" },
                    "attendees": { "type": "array", "items": { "type": "string" }, "description": "Optional attendee email addresses." },
                    "calendar_id": { "type": "string", "description": "Calendar ID (default `primary`)." },
                    "time_zone": { "type": "string", "description": "IANA timezone (defaults to Mac mini local timezone)." }
                },
                "required": ["summary", "start"]
            }),
            destructive: false,
            destructive_when: Some(Arc::new(|p: &Value| {
                p.get("attendees")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            })),
            spoken_template: "create calendar invite {}".into(),
            spoken_keys: vec!["summary".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "calendar.create", &params).await })
            }),
        });
    }

    // calendar.update
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "calendar.update".into(),
            domain: "mail_cal".into(),
            description: "Update an existing Google Calendar event's title, time, location, or description.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "string" },
                    "summary": { "type": "string" },
                    "start": { "type": "string" },
                    "end": { "type": "string" },
                    "location": { "type": "string" },
                    "description": { "type": "string" },
                    "calendar_id": { "type": "string", "description": "Calendar ID (default `primary`)." }
                },
                "required": ["event_id"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "calendar.update", &params).await })
            }),
        });
    }

    // calendar.delete (destructive: requires confirmation)
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "calendar.delete".into(),
            domain: "mail_cal".into(),
            description: "Delete an event from Google Calendar (requires confirmation).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "string" },
                    "calendar_id": { "type": "string", "description": "Calendar ID (default `primary`)." }
                },
                "required": ["event_id"]
            }),
            destructive: true,
            destructive_when: None,
            spoken_template: "delete calendar event {}".into(),
            spoken_keys: vec!["event_id".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move { run_google_mail_cal(&cfg, "calendar.delete", &params).await })
            }),
        });
    }
}
