//! Subscription-backed Gemini backend using persistent `agy` CLI workers.
//!
//! Spawns one warm `agy --input-format stream-json --output-format stream-json` process
//! per active session so turn 2+ skips cold startup and hits the Gemini prompt cache.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tracing::warn;

use crate::backends::{EventSink, IntelligenceBackend, TurnEvent, TurnRequest, TurnResponse};
use crate::config::HelixConfig;

const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub fn find_agy_binary(configured: &str) -> Option<PathBuf> {
    let pref = configured.trim();
    if !pref.is_empty() && !pref.eq_ignore_ascii_case("auto") {
        let p = PathBuf::from(pref);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        let bin_name = if cfg!(windows) { "agy.exe" } else { "agy" };
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(bin_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    if let Some(home) = dirs::home_dir() {
        let bin_name = if cfg!(windows) { "agy.exe" } else { "agy" };
        let candidates = [
            home.join(".gemini").join("bin").join(bin_name),
            home.join(".local").join("bin").join(bin_name),
        ];
        for cand in candidates {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn build_agy_args(
    model: &str,
    effort: &str,
    conversation_id: &str,
    persistent: bool,
    single_prompt: &str,
) -> Vec<String> {
    let mut args = Vec::new();
    if persistent {
        args.extend([
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
        ]);
    } else {
        args.extend([
            "-p".to_string(),
            single_prompt.to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
        ]);
    }
    args.push("--disable-slash-commands".into());
    args.push("--dangerously-skip-permissions".into());
    if !model.is_empty() {
        args.extend(["--model".to_string(), model.to_string()]);
    }
    let model_has_effort = EFFORT_LEVELS
        .iter()
        .any(|lvl| model.ends_with(&format!("-{lvl}")));
    if !effort.is_empty() && !model_has_effort && EFFORT_LEVELS.contains(&effort) {
        args.extend(["--effort".to_string(), effort.to_string()]);
    }
    if !conversation_id.is_empty() {
        args.extend(["--conversation".to_string(), conversation_id.to_string()]);
    }
    args
}

struct SessionWorker {
    model: String,
    effort: String,
    conversation_id: String,
    dirty: bool,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_tail: Arc<StdMutex<String>>,
}

impl SessionWorker {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn kill(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

pub struct AntigravityBackend {
    config: Arc<HelixConfig>,
    workers: Mutex<BTreeMap<String, Arc<Mutex<Option<SessionWorker>>>>>,
    conversation_ids: Mutex<BTreeMap<String, String>>,
}

impl AntigravityBackend {
    pub fn new(config: Arc<HelixConfig>) -> Self {
        Self {
            config,
            workers: Mutex::new(BTreeMap::new()),
            conversation_ids: Mutex::new(BTreeMap::new()),
        }
    }

    async fn slot_for(&self, session_id: &str) -> Arc<Mutex<Option<SessionWorker>>> {
        let mut map = self.workers.lock().await;
        map.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(None)))
            .clone()
    }

    fn spawn_persistent(
        &self,
        model: &str,
        effort: &str,
        conversation_id: &str,
    ) -> Result<SessionWorker, String> {
        let exe = find_agy_binary(&self.config.backend.agy_path).ok_or_else(|| {
            "agy_binary_not_found: install/authenticate Antigravity CLI".to_string()
        })?;
        let args = build_agy_args(model, effort, conversation_id, true, "");
        let mut cmd = Command::new(&exe);
        cmd.args(&args)
            .current_dir(&self.config.root_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("agy_spawn_failed:{e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "agy_no_stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "agy_no_stdout".to_string())?;
        let stderr_tail = Arc::new(StdMutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail_ref = stderr_tail.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut buf = String::new();
                while let Ok(n) = reader.read_line(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = tail_ref.lock() {
                        guard.push_str(&buf);
                        if guard.len() > 2000 {
                            let drop_to = guard.len() - 1600;
                            let cut = guard.ceil_char_boundary(drop_to);
                            guard.drain(..cut);
                        }
                    }
                    buf.clear();
                }
            });
        }
        Ok(SessionWorker {
            model: model.to_string(),
            effort: effort.to_string(),
            conversation_id: conversation_id.to_string(),
            dirty: false,
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_tail,
        })
    }
}

/// Parse one turn's NDJSON stream until the `result` event or EOF.
pub async fn read_turn_events<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    initial_cid: &str,
    model: &str,
    on_event: Option<&EventSink>,
) -> TurnResponse {
    read_turn_events_with_timeouts(
        reader,
        initial_cid,
        model,
        on_event,
        Duration::from_secs(300),
        Duration::from_secs(900),
    )
    .await
}

/// Activity-aware NDJSON turn reader: only times out if `agy` is completely
/// silent for `idle_timeout` or exceeds the overall `total_timeout` cap.
pub async fn read_turn_events_with_timeouts<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    initial_cid: &str,
    model: &str,
    on_event: Option<&EventSink>,
    idle_timeout: Duration,
    total_timeout: Duration,
) -> TurnResponse {
    let mut chunks = Vec::new();
    let mut tool_events = Vec::new();
    let mut conversation_id = initial_cid.to_string();
    let mut usage = BTreeMap::new();
    let mut final_text = String::new();
    let mut error = String::new();
    let mut line = String::new();
    let mut saw_schedule_tool = false;
    let deadline = Instant::now() + total_timeout;

    loop {
        line.clear();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            error = "agy_turn_timeout".to_string();
            break;
        }
        let has_reply_already = !final_text.is_empty() || !chunks.is_empty();
        // If agy spawned its own blocking `schedule` timer and already emitted its reply text,
        // stop waiting after 12s of silence instead of hanging for minutes until agy_idle_timeout.
        let effective_idle = if saw_schedule_tool && has_reply_already {
            idle_timeout.min(Duration::from_secs(12))
        } else {
            idle_timeout
        };
        let step_wait = effective_idle.min(remaining);
        match tokio::time::timeout(step_wait, reader.read_line(&mut line)).await {
            Err(_) => {
                if saw_schedule_tool && has_reply_already {
                    break;
                }
                error = if remaining <= effective_idle {
                    "agy_turn_timeout".to_string()
                } else {
                    "agy_idle_timeout".to_string()
                };
                break;
            }
            Ok(Ok(0)) => {
                if final_text.is_empty() && chunks.is_empty() {
                    error = "agy_stream_ended:eof".to_string();
                }
                break;
            }
            Ok(Err(e)) => {
                error = format!("agy_read_error:{e}");
                break;
            }
            Ok(Ok(_)) => {}
        }

        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(evt) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(cid) = evt.get("conversation_id").and_then(Value::as_str)
            && !cid.is_empty()
        {
            conversation_id = cid.to_string();
        }

        match evt.get("event").and_then(Value::as_str).unwrap_or("") {
            "step_update" => {
                let Some(step) = evt.get("step_update") else {
                    continue;
                };
                if let Some(cid) = step.get("conversation_id").and_then(Value::as_str)
                    && !cid.is_empty()
                {
                    conversation_id = cid.to_string();
                }
                let step_type = step.get("step_type").and_then(Value::as_str).unwrap_or("");
                let state = step.get("state").and_then(Value::as_str).unwrap_or("");

                if step_type == "agent_response" {
                    if let Some(delta) = step.get("text_delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        chunks.push(delta.to_string());
                        if let Some(cb) = on_event {
                            cb(TurnEvent {
                                kind: "text_delta".into(),
                                data: json!({ "text": delta }),
                            });
                        }
                    } else if state == "DONE" {
                        let fallback = step
                            .get("text")
                            .or_else(|| step.get("content"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if !fallback.is_empty() && chunks.is_empty() {
                            final_text = fallback.to_string();
                        }
                    }
                } else if step_type == "tool" {
                    let info = step.get("tool_info");
                    let tname = step
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .or_else(|| info.and_then(|i| i.get("name")).and_then(Value::as_str))
                        .unwrap_or("");
                    if !tname.is_empty() {
                        if tname.eq_ignore_ascii_case("schedule") {
                            saw_schedule_tool = true;
                        }
                        if state == "ACTIVE" {
                            tool_events.push(tname.to_string());
                            if let Some(cb) = on_event {
                                cb(TurnEvent {
                                    kind: "tool_start".into(),
                                    data: json!({
                                        "name": tname,
                                        "params": info.and_then(|i| i.get("parameters")).cloned().unwrap_or(Value::Null),
                                    }),
                                });
                            }
                        } else if state == "DONE" {
                            let ok = info.and_then(|i| i.get("error")).is_none();
                            if !tool_events.iter().any(|t| t == tname) {
                                tool_events.push(tname.to_string());
                            }
                            if let Some(cb) = on_event {
                                cb(TurnEvent {
                                    kind: "tool_result".into(),
                                    data: json!({ "name": tname, "ok": ok }),
                                });
                            }
                        }
                    }
                }
            }
            "result" => {
                if let Some(res) = evt.get("result") {
                    if let Some(cid) = res.get("conversation_id").and_then(Value::as_str)
                        && !cid.is_empty()
                    {
                        conversation_id = cid.to_string();
                    }
                    if let Some(resp_txt) = res.get("response").and_then(Value::as_str) {
                        final_text = resp_txt.trim().to_string();
                    }
                    if let Some(u) = res.get("usage").and_then(Value::as_object) {
                        for (k, v) in u {
                            if let Some(n) = v.as_i64() {
                                usage.insert(k.clone(), n);
                            }
                        }
                    }
                    let status = res
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_uppercase();
                    if !status.is_empty() && status != "SUCCESS" {
                        error = res
                            .get("error")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| format!("agy_status_{}", status.to_lowercase()));
                    }
                }
                break;
            }
            _ => {}
        }
    }

    let text = if !final_text.is_empty() {
        final_text
    } else {
        chunks.concat().trim().to_string()
    };

    TurnResponse {
        text,
        model: model.to_string(),
        conversation_id,
        tool_events,
        usage,
        duration_s: 0.0,
        error,
    }
}

#[async_trait]
impl IntelligenceBackend for AntigravityBackend {
    fn name(&self) -> &'static str {
        "agy"
    }

    async fn run_turn(&self, request: TurnRequest, on_event: Option<EventSink>) -> TurnResponse {
        let started = Instant::now();
        let slot = self.slot_for(&request.session_id).await;
        let mut guard = slot.lock().await;

        // Recycle worker if dead, interrupted mid-turn (dirty), or model/effort changed
        let keep_existing = match guard.as_mut() {
            Some(w) => {
                !w.dirty && w.is_alive() && w.model == request.model && w.effort == request.effort
            }
            None => false,
        };
        if !keep_existing {
            if let Some(old) = guard.take() {
                if !old.conversation_id.is_empty() {
                    self.conversation_ids
                        .lock()
                        .await
                        .insert(request.session_id.clone(), old.conversation_id.clone());
                }
                old.kill().await;
            }
            let prev_cid = self
                .conversation_ids
                .lock()
                .await
                .get(&request.session_id)
                .cloned()
                .unwrap_or_default();
            match self.spawn_persistent(&request.model, &request.effort, &prev_cid) {
                Ok(worker) => *guard = Some(worker),
                Err(err) => {
                    return TurnResponse {
                        model: request.model,
                        error: err,
                        duration_s: started.elapsed().as_secs_f64(),
                        ..Default::default()
                    };
                }
            }
        }

        let Some(worker) = guard.as_mut() else {
            return TurnResponse {
                model: request.model,
                error: "agy_worker_missing".into(),
                duration_s: started.elapsed().as_secs_f64(),
                ..Default::default()
            };
        };

        worker.dirty = true;
        let payload = format!(
            "{}\n",
            json!({ "event": "user", "message": { "content": request.prompt } })
        );
        let write_res = match worker.stdin.write_all(payload.as_bytes()).await {
            Ok(()) => worker.stdin.flush().await,
            Err(e) => Err(e),
        };
        if let Err(e) = write_res {
            if let Some(dead) = guard.take() {
                dead.kill().await;
            }
            return TurnResponse {
                model: request.model,
                error: format!("agy_write_failed:{e}"),
                duration_s: started.elapsed().as_secs_f64(),
                ..Default::default()
            };
        }

        let initial_cid = worker.conversation_id.clone();
        // Activity-aware timeout: allow up to 5 minutes of silence on Neon High/XHigh
        // (4 minutes on Medium) so deep reasoning and long MCP calls never hit premature
        // idle timeouts, and up to 60 minutes total for active multi-step browser or coding work.
        let min_idle = if request.model.ends_with("-xhigh") || request.model.ends_with("-high") {
            300.0
        } else {
            240.0
        };
        let idle_timeout = Duration::from_secs_f64(request.timeout_s.max(min_idle).min(420.0));
        let total_timeout = Duration::from_secs_f64(request.timeout_s.max(3600.0));
        let mut resp = read_turn_events_with_timeouts(
            &mut worker.stdout,
            &initial_cid,
            &request.model,
            on_event.as_ref(),
            idle_timeout,
            total_timeout,
        )
        .await;
        let saw_schedule = resp
            .tool_events
            .iter()
            .any(|t| t.eq_ignore_ascii_case("schedule"));
        if !resp.error.is_empty() {
            let err_tail = worker
                .stderr_tail
                .lock()
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            warn!(
                session = %request.session_id,
                model = %request.model,
                error = %resp.error,
                elapsed_s = started.elapsed().as_secs_f64(),
                tools = ?resp.tool_events,
                stderr_tail = %err_tail,
                "agy turn failed"
            );
        }
        if resp.error == "agy_turn_timeout" || resp.error == "agy_idle_timeout" || saw_schedule {
            let idle_timed_out_empty =
                resp.error == "agy_idle_timeout" && resp.text.trim().is_empty();
            if idle_timed_out_empty || saw_schedule {
                // Drop wedged conversation IDs on silent idle hangs or schedule timers,
                // but preserve conversation_id on active agy_turn_timeout so "continue" resumes seamlessly.
                self.conversation_ids
                    .lock()
                    .await
                    .remove(&request.session_id);
            } else if !resp.conversation_id.is_empty() {
                self.conversation_ids
                    .lock()
                    .await
                    .insert(request.session_id.clone(), resp.conversation_id.clone());
            }
            if let Some(dead) = guard.take() {
                dead.kill().await;
            }
            resp.duration_s = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
            return resp;
        }

        worker.dirty = false;
        if !resp.conversation_id.is_empty() {
            worker.conversation_id = resp.conversation_id.clone();
            self.conversation_ids
                .lock()
                .await
                .insert(request.session_id.clone(), resp.conversation_id.clone());
        }
        let drop_worker = !resp.error.is_empty() || !worker.is_alive();
        if drop_worker && let Some(dead) = guard.take() {
            dead.kill().await;
        }
        resp.duration_s = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        resp
    }

    async fn reset_session(&self, session_id: &str) {
        let slot = self.slot_for(session_id).await;
        if let Some(old) = slot.lock().await.take() {
            old.kill().await;
        }
        self.conversation_ids.lock().await.remove(session_id);
    }

    async fn cancel_turn(&self, session_id: &str) {
        let slot = self.slot_for(session_id).await;
        if let Some(old) = slot.lock().await.take() {
            if !old.conversation_id.is_empty() {
                self.conversation_ids
                    .lock()
                    .await
                    .insert(session_id.to_string(), old.conversation_id.clone());
            }
            old.kill().await;
        }
    }

    async fn warm_worker(&self, session_id: &str, model: &str, effort: &str) {
        let slot = self.slot_for(session_id).await;
        let Ok(mut guard) = slot.try_lock() else {
            // A turn is already active in this session; never block or interfere.
            return;
        };
        if guard
            .as_mut()
            .is_some_and(|w| !w.dirty && w.is_alive() && w.model == model && w.effort == effort)
        {
            return;
        }
        let prev_cid = self
            .conversation_ids
            .lock()
            .await
            .get(session_id)
            .cloned()
            .unwrap_or_default();
        if let Ok(worker) = self.spawn_persistent(model, effort, &prev_cid)
            && let Some(old) = guard.replace(worker)
        {
            old.kill().await;
        }
    }

    async fn close(&self) {
        let slots: Vec<Arc<Mutex<Option<SessionWorker>>>> =
            self.workers.lock().await.values().cloned().collect();
        for slot in slots {
            if let Some(old) = slot.lock().await.take() {
                old.kill().await;
            }
        }
    }
}
