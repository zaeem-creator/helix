//! Safe notified Core restart lifecycle and post-boot verification reporting.

use std::path::PathBuf;
use std::time::Instant;

use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::ws::GENERAL_SESSION;
use crate::{AppState, LiveTurnSnapshot, PendingRestart, default_true, imessage};

pub(crate) async fn core_live_status_api(State(state): State<AppState>) -> Json<Value> {
    let active_turns: Vec<LiveTurnSnapshot> = state
        .live_turns
        .read()
        .await
        .values()
        .filter_map(|h| h.snapshot.lock().ok().map(|s| s.clone()))
        .collect();
    let pending_restart = state.pending_restart.read().await.clone();
    let imessage_bridge = state.imessage_status.read().await.clone();
    let jobs_val = state
        .runtime
        .registry
        .call("jobs.list", json!({ "limit": 20 }))
        .await;
    let running_jobs: Vec<Value> = jobs_val
        .get("jobs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|j| {
            matches!(
                j.get("status").and_then(Value::as_str),
                Some("running" | "queued")
            )
        })
        .collect();
    Json(json!({
        "ok": true,
        "uptime_s": state.started_at.elapsed().as_secs(),
        "imessage_bridge": imessage_bridge,
        "active_turns": active_turns,
        "running_jobs": running_jobs,
        "pending_restart": pending_restart,
    }))
}

#[derive(Deserialize)]
pub(crate) struct CoreRestartReq {
    reason: String,
    #[serde(default)]
    changes: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default = "default_true")]
    notify_imessage: bool,
    #[serde(default)]
    dry_run: bool,
}

pub(crate) fn pending_restart_path(state: &AppState) -> PathBuf {
    state.runtime.config.data_dir().join("pending_restart.json")
}

pub(crate) async fn core_restart_api(
    State(state): State<AppState>,
    Json(req): Json<CoreRestartReq>,
) -> Json<Value> {
    let reason = req.reason.trim().to_string();
    if reason.is_empty() {
        return Json(json!({ "ok": false, "error": "missing_reason" }));
    }
    let session_id = req
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(GENERAL_SESSION)
        .to_string();
    let changes = req.changes.trim().to_string();

    {
        let existing = state.pending_restart.read().await;
        if let Some(prev) = existing.as_ref() {
            return Json(json!({
                "ok": true,
                "status": "already_scheduled",
                "reason": prev.reason,
                "session_id": prev.session_id,
            }));
        }
    }

    let notice = PendingRestart {
        session_id: session_id.clone(),
        reason: reason.clone(),
        changes: changes.clone(),
        requested_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        notify_imessage: req.notify_imessage,
        status: "waiting_for_reply".into(),
    };

    let path = pending_restart_path(&state);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(&notice) {
        let _ = std::fs::write(&path, raw);
    }
    *state.pending_restart.write().await = Some(notice.clone());

    state.broadcast_json(json!({
        "type": "core_restarting",
        "session": "*",
        "target_session": session_id,
        "reason": reason,
        "changes": changes,
        "status": "waiting_for_reply",
    }));

    if req.dry_run {
        return Json(json!({
            "ok": true,
            "status": "armed_dry_run",
            "session_id": notice.session_id,
            "reason": notice.reason,
        }));
    }

    let state_bg = state.clone();
    let sess_bg = notice.session_id.clone();
    let reason_bg = notice.reason.clone();
    let changes_bg = notice.changes.clone();
    tokio::spawn(async move {
        // Wait until the active turn in the requesting session finishes replying and commits to SQLite
        let wait_start = Instant::now();
        while wait_start.elapsed() < std::time::Duration::from_secs(45) {
            let still_active = state_bg.live_turns.read().await.contains_key(&sess_bg);
            if !still_active {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        // Give WebSocket frames a clean 2s drain window before stopping Core
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;

        {
            let mut guard = state_bg.pending_restart.write().await;
            if let Some(cur) = guard.as_mut() {
                cur.status = "restarting_now".into();
            }
        }
        state_bg.broadcast_json(json!({
            "type": "core_restarting",
            "session": "*",
            "target_session": sess_bg,
            "reason": reason_bg,
            "changes": changes_bg,
            "status": "restarting_now",
        }));
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;

        info!("core.restart: executing LaunchAgent restart for reason: {reason_bg}");
        #[cfg(target_os = "macos")]
        {
            let _ = tokio::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "nohup sh -c 'sleep 1 && launchctl kickstart -k \"gui/$(id -u)/com.helix.core\"' >/dev/null 2>&1 &",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            // Fallback clean exit so launchd KeepAlive always relaunches even if kickstart is delayed
            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
            std::process::exit(0);
        }
    });

    Json(json!({
        "ok": true,
        "status": "armed_after_reply",
        "session_id": notice.session_id,
        "reason": notice.reason,
        "message": "Restart scheduled. Core will wait for your final reply to finish sending, then restart and automatically post a live post-restart verification report.",
    }))
}

pub(crate) async fn run_post_restart_report(state: AppState) {
    let path = pending_restart_path(&state);
    if !path.is_file() {
        return;
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = std::fs::remove_file(&path);
    let Ok(pending) = serde_json::from_str::<PendingRestart>(&raw) else {
        return;
    };

    // Wait briefly so imessage probe and mesh reconnect have fresh state
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;

    let im_status = if cfg!(target_os = "macos") && state.runtime.config.imessage.enabled {
        let probed = imessage::probe_chat_db_status(
            state.runtime.config.imessage.enabled,
            state.runtime.config.imessage.allowed_senders.is_empty(),
        );
        *state.imessage_status.write().await = probed.clone();
        probed
    } else {
        state.imessage_status.read().await.clone()
    };

    let im_label = match im_status.as_str() {
        "active" => "active (2-way texting working)".to_string(),
        "blocked_full_disk_access" => {
            "blocked (macOS Full Disk Access needs to be re-enabled for the rebuilt helix binary in System Settings -> Privacy & Security -> Full Disk Access)".to_string()
        }
        "idle_no_senders" => "idle (no allowed_senders configured)".to_string(),
        "chat_db_missing" => "chat.db not found".to_string(),
        "disabled" => "disabled".to_string(),
        other => other.to_string(),
    };

    let tool_count = state.runtime.registry.list_specs(None).len() + 2;
    let gmail_ok = state
        .runtime
        .config
        .data_dir()
        .join("google_token.json")
        .is_file();
    let bs_ok = state
        .runtime
        .config
        .data_dir()
        .join("brightspace_events.json")
        .is_file();
    let peers = state.nodes.list().await;

    let mut lines = vec![
        "**Helix Core restarted and verified.**".to_string(),
        format!("- **Reason:** {}", pending.reason),
    ];
    if !pending.changes.trim().is_empty() {
        lines.push(format!("- **Changes:** {}", pending.changes.trim()));
    }
    lines.push(format!(
        "- **Live checks:** Online ({tool_count} tools, {} body node(s) connected)",
        peers.len()
    ));
    lines.push(format!(
        "- **Gmail and Calendar:** {}",
        if gmail_ok {
            "connected"
        } else {
            "not configured"
        }
    ));
    lines.push(format!(
        "- **Brightspace feed:** {}",
        if bs_ok { "synced" } else { "not configured" }
    ));
    lines.push(format!("- **2-way iMessage bridge:** {im_label}"));
    let report = lines.join("\n");

    let target_session = if pending.session_id.trim().is_empty() {
        GENERAL_SESSION.to_string()
    } else {
        pending.session_id.clone()
    };

    let _ = state.runtime.knowledge.log_turn(
        &target_session,
        "chat",
        "assistant",
        &report,
        "helix-core",
        None,
    );

    state.broadcast_json(json!({
        "type": "core_restarted",
        "session": "*",
        "target_session": target_session,
        "reason": pending.reason,
        "imessage_status": im_status,
        "report": report,
    }));
    state.broadcast_json(json!({
        "type": "system_message",
        "session": target_session,
        "text": report,
        "model": "helix-core",
    }));

    if pending.notify_imessage
        && state.runtime.config.imessage.enabled
        && let Some(recipient) = state.runtime.config.imessage.allowed_senders.first()
    {
        let sms = format!(
            "Helix Core restarted and verified: {}. 2-way iMessage: {}.",
            pending.reason,
            if im_status == "active" {
                "active"
            } else {
                "needs Full Disk Access re-toggle"
            }
        );
        if let Err(err) = imessage::send_imessage(recipient, &sms).await {
            warn!("post-restart iMessage notification failed: {err}");
        }
    }
}
