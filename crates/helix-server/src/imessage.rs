//! Mac mini iMessage texting bridge (`~/Library/Messages/chat.db` + `Messages.app`).
//!
//! Lets the user text Helix directly from iPhone Messages and lets Helix send proactive
//! alerts back via iMessage.
//!
//! Setup on Mac mini:
//! 1. Sign a dedicated Apple ID (or your own account) into Messages.app.
//! 2. Grant Full Disk Access to the compiled `helix` binary so it can read `chat.db` read-only.
//! 3. Set `[imessage] enabled = true` and `allowed_senders = ["+1...", "you@icloud.com"]`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OpenFlags, params};
use tokio::process::Command;
use tracing::{info, warn};

use helix_core::runtime::TurnRuntime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingMessage {
    pub rowid: i64,
    pub sender: String,
    pub text: String,
}

pub fn default_chat_db_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Library").join("Messages").join("chat.db"))
}

pub fn normalize_handle(raw: &str) -> String {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.contains('@') {
        trimmed
    } else {
        trimmed
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '+')
            .collect()
    }
}

pub fn is_sender_allowed(sender: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return false;
    }
    let norm = normalize_handle(sender);
    allowed.iter().any(|a| normalize_handle(a) == norm)
}

pub fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\r', "")
        .replace('\n', "\\n")
}

/// Read new incoming iMessages (`is_from_me = 0`) strictly after `after_rowid`.
pub fn poll_chat_db(
    db_path: &Path,
    after_rowid: i64,
    allowed: &[String],
) -> Result<(i64, Vec<IncomingMessage>)> {
    poll_chat_db_since(db_path, after_rowid, 0, allowed)
}

/// Read new incoming iMessages strictly after `after_rowid`, optionally requiring `message.date >= min_apple_date`
/// so background iCloud history sync cannot stall the cursor or trigger replies to old messages.
pub fn poll_chat_db_since(
    db_path: &Path,
    after_rowid: i64,
    min_apple_date: i64,
    allowed: &[String],
) -> Result<(i64, Vec<IncomingMessage>)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let max_id: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(ROWID), ?1) FROM message WHERE ROWID > ?1",
            params![after_rowid],
            |r| r.get(0),
        )
        .unwrap_or(after_rowid);
    if max_id <= after_rowid {
        return Ok((after_rowid, Vec::new()));
    }

    let mut out = Vec::new();
    if min_apple_date > 0 {
        let mut stmt = conn.prepare(
            "SELECT m.ROWID, COALESCE(h.id, ''), COALESCE(m.text, '')
             FROM message m
             LEFT JOIN handle h ON h.ROWID = m.handle_id
             WHERE m.ROWID > ?1 AND m.ROWID <= ?2
               AND m.is_from_me = 0
               AND COALESCE(m.date, 0) >= ?3
               AND m.text IS NOT NULL AND m.text != ''
             ORDER BY m.ROWID ASC",
        )?;
        let mut rows = stmt.query(params![after_rowid, max_id, min_apple_date])?;
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            let sender: String = r.get(1)?;
            let text: String = r.get(2)?;
            if is_sender_allowed(&sender, allowed) && !text.trim().is_empty() {
                out.push(IncomingMessage {
                    rowid,
                    sender,
                    text: text.trim().to_string(),
                });
            }
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT m.ROWID, COALESCE(h.id, ''), COALESCE(m.text, '')
             FROM message m
             LEFT JOIN handle h ON h.ROWID = m.handle_id
             WHERE m.ROWID > ?1 AND m.ROWID <= ?2
               AND m.is_from_me = 0
               AND m.text IS NOT NULL AND m.text != ''
             ORDER BY m.ROWID ASC",
        )?;
        let mut rows = stmt.query(params![after_rowid, max_id])?;
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            let sender: String = r.get(1)?;
            let text: String = r.get(2)?;
            if is_sender_allowed(&sender, allowed) && !text.trim().is_empty() {
                out.push(IncomingMessage {
                    rowid,
                    sender,
                    text: text.trim().to_string(),
                });
            }
        }
    }
    Ok((max_id, out))
}

pub fn latest_rowid(db_path: &Path) -> Result<i64> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let id: i64 = conn
        .query_row("SELECT COALESCE(MAX(ROWID), 0) FROM message", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);
    Ok(id)
}

pub fn latest_rowid_and_date(db_path: &Path) -> Result<(i64, i64)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let pair = conn
        .query_row(
            "SELECT COALESCE(MAX(ROWID), 0), COALESCE(MAX(date), 0) FROM message",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((0, 0));
    Ok(pair)
}

/// Send an iMessage reply via macOS `Messages.app` AppleScript.
pub async fn send_imessage(recipient: &str, text: &str) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("imessage_macos_only".into());
    }
    let script = format!(
        "tell application \"Messages\"\n\
           set targetService to 1st account whose service type = iMessage\n\
           set targetBuddy to participant \"{}\" of targetService\n\
           send \"{}\" to targetBuddy\n\
         end tell",
        escape_applescript(recipient),
        escape_applescript(text)
    );
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new("osascript")
            .args(["-e", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| "imessage_send_timeout".to_string())?
    .map_err(|e| format!("imessage_spawn_failed:{e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Synchronously probe whether the Mac mini iMessage `chat.db` is currently readable.
pub fn probe_chat_db_status(enabled: bool, allowed_empty: bool) -> String {
    if !cfg!(target_os = "macos") || !enabled {
        return "disabled".into();
    }
    if allowed_empty {
        return "idle_no_senders".into();
    }
    let Some(db_path) = default_chat_db_path() else {
        return "chat_db_missing".into();
    };
    if !db_path.is_file() {
        return "chat_db_missing".into();
    }
    match latest_rowid_and_date(&db_path) {
        Ok(_) => "active".into(),
        Err(_) => "blocked_full_disk_access".into(),
    }
}

/// Background polling loop on Mac mini Core for two-way iMessage texting with Helix.
pub async fn run_imessage_bridge(runtime: Arc<TurnRuntime>) {
    let status = Arc::new(tokio::sync::RwLock::new(String::from("starting")));
    run_imessage_bridge_with_status(runtime, status).await;
}

/// Background polling loop that also updates a shared status string for `/healthz` and post-restart checks.
pub async fn run_imessage_bridge_with_status(
    runtime: Arc<TurnRuntime>,
    status: Arc<tokio::sync::RwLock<String>>,
) {
    if !cfg!(target_os = "macos") || !runtime.config.imessage.enabled {
        *status.write().await = "disabled".into();
        return;
    }
    let allowed = runtime.config.imessage.allowed_senders.clone();
    if allowed.is_empty() {
        *status.write().await = "idle_no_senders".into();
        warn!("imessage: enabled in config but allowed_senders is empty; bridge stays idle");
        return;
    }
    let Some(db_path) = default_chat_db_path() else {
        *status.write().await = "chat_db_missing".into();
        return;
    };
    if !db_path.is_file() {
        *status.write().await = "chat_db_missing".into();
        warn!("imessage: chat.db not found at {}", db_path.display());
        return;
    }

    let mut attempts: u64 = 0;
    let (mut cursor, min_date) = loop {
        match latest_rowid_and_date(&db_path) {
            Ok(pair) => {
                *status.write().await = "active".into();
                break pair;
            }
            Err(e) => {
                *status.write().await = "blocked_full_disk_access".into();
                if attempts == 0 || attempts.is_multiple_of(20) {
                    warn!(
                        "imessage: cannot read chat.db yet (grant Full Disk Access to helix binary), retrying every 15s: {e}"
                    );
                }
                attempts += 1;
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    };
    info!(
        "imessage: bridge active from ROWID {cursor} (min_date {min_date}) for {} sender(s)",
        allowed.len()
    );

    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let poll = {
            let p = db_path.clone();
            let a = allowed.clone();
            tokio::task::spawn_blocking(move || poll_chat_db_since(&p, cursor, min_date, &a)).await
        };
        let Ok(Ok((next_cursor, messages))) = poll else {
            continue;
        };
        cursor = next_cursor;
        for msg in messages {
            info!(
                "imessage: received from {} (rowid {})",
                msg.sender, msg.rowid
            );
            let outcome = runtime
                .ask(
                    "imessage",
                    &msg.text,
                    "imessage",
                    "<device from=\"imessage\" platform=\"ios\" client=\"imessage\">The user is texting Helix via iMessage on iPhone. Keep replies brief, plain text, and mobile-scannable (no markdown tables or code blocks; give short summaries or direct links). Do not try to open desktop windows unless explicitly asked to open something on the laptop or Mac.</device>",
                    None,
                )
                .await;
            if let Err(err) = send_imessage(&msg.sender, &outcome.imessage).await {
                warn!("imessage: failed sending reply to {}: {err}", msg.sender);
            }
        }
    }
}
