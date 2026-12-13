//! Gemini terminal coding adapter (`code_git` domain) + `jobs.*` control tools.
//!
//! Runs headless `agy -p "<prompt>" --mode accept-edits --output-format stream-json`
//! inside an optional isolated git worktree (`data/worktrees/<job_id>`).
//!
//! Fixes Jarvis's `code._execute` bugs:
//! - Never marks an exit-0 completed run as failed if the trailing result event was absent.
//! - Saves incremental checkpoints to `JobManager` so restarts preserve last progress.
//! - Refuses to construct `--dangerously-skip-permissions` (guarded in code + tests).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::backends::agy::find_agy_binary;
use crate::config::HelixConfig;
use crate::jobs::JobManager;
use crate::registry::{ToolRegistry, ToolSpec};

const FORBIDDEN_FLAG: &str = "--dangerously-skip-permissions";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(1800);

pub fn build_code_args(prompt: &str, model: &str) -> Result<Vec<String>, String> {
    let mut args = vec![
        "-p".to_string(),
        prompt.to_string(),
        "--mode".to_string(),
        "accept-edits".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--disable-slash-commands".to_string(),
    ];
    if !model.trim().is_empty() {
        args.push("--model".to_string());
        args.push(model.trim().to_string());
    }
    // Check flag tokens only (skip index 1 which is the user prompt)
    if args
        .iter()
        .enumerate()
        .any(|(i, a)| i != 1 && a == FORBIDDEN_FLAG)
    {
        return Err(format!("refusing to pass {FORBIDDEN_FLAG}"));
    }
    Ok(args)
}

async fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn create_worktree(repo: &Path, dest: &Path, job_id: &str) -> Result<PathBuf, String> {
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let branch = format!("helix/job-{job_id}");
    let out = Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            &branch,
            &dest.display().to_string(),
            "HEAD",
        ])
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("worktree_spawn_failed:{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("worktree_failed:{err}"));
    }
    Ok(dest.to_path_buf())
}

fn resolve_repo(cfg: &HelixConfig, raw: &str) -> Option<PathBuf> {
    let p = cfg
        .code
        .repos
        .get(raw)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(raw));
    p.is_dir().then_some(p)
}

pub fn register_code_and_jobs_tools(
    registry: &mut ToolRegistry,
    config: Arc<HelixConfig>,
    jobs: Arc<JobManager>,
) {
    // jobs.list
    {
        let jm = jobs.clone();
        registry.register(ToolSpec {
            name: "jobs.list".into(),
            domain: "core".into(),
            description: "List recent and active background jobs with progress and checkpoints."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": { "limit": { "type": "integer" } }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let jm = jm.clone();
                Box::pin(async move {
                    let limit = params.get("limit").and_then(Value::as_i64).unwrap_or(20);
                    match jm.list(limit) {
                        Ok(list) => json!({ "ok": true, "jobs": list }),
                        Err(e) => json!({ "ok": false, "error": format!("jobs_list_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // jobs.get
    {
        let jm = jobs.clone();
        registry.register(ToolSpec {
            name: "jobs.get".into(),
            domain: "core".into(),
            description: "Inspect a single background job by job_id.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let jm = jm.clone();
                Box::pin(async move {
                    let id = params.get("job_id").and_then(Value::as_str).unwrap_or("");
                    match jm.get(id) {
                        Ok(Some(job)) => json!({ "ok": true, "job": job }),
                        Ok(None) => json!({ "ok": false, "error": "job_not_found" }),
                        Err(e) => json!({ "ok": false, "error": format!("jobs_get_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // jobs.cancel
    {
        let jm = jobs.clone();
        registry.register(ToolSpec {
            name: "jobs.cancel".into(),
            domain: "core".into(),
            description: "Cancel an active background job by job_id.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let jm = jm.clone();
                Box::pin(async move {
                    let id = params.get("job_id").and_then(Value::as_str).unwrap_or("");
                    match jm.cancel(id) {
                        Ok(cancelled) => {
                            json!({ "ok": true, "job_id": id, "cancelled": cancelled })
                        }
                        Err(e) => {
                            json!({ "ok": false, "error": format!("jobs_cancel_failed:{e}") })
                        }
                    }
                })
            }),
        });
    }

    // code.repos
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "code.repos".into(),
            domain: "code_git".into(),
            description: "List configured repositories Helix may work in.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let cfg = cfg.clone();
                Box::pin(async move { json!({ "ok": true, "repos": cfg.code.repos }) })
            }),
        });
    }

    // code.run_task (Gemini terminal coding via headless agy + optional git worktree)
    {
        let cfg = config;
        let jm = jobs;
        registry.register(ToolSpec {
            name: "code.run_task".into(),
            domain: "code_git".into(),
            description: "Submit a background Gemini terminal coding task (agy --mode accept-edits) in a repo, optionally isolated in a git worktree.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "prompt": { "type": "string" },
                    "model": { "type": "string" },
                    "worktree": { "type": "boolean" },
                    "mode": { "type": "string", "enum": ["coding", "research"] },
                    "notify_imessage": { "type": "boolean" }
                },
                "required": ["repo", "prompt"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                let jm = jm.clone();
                Box::pin(async move {
                    let repo_key = params.get("repo").and_then(Value::as_str).unwrap_or("").trim();
                    let prompt = params.get("prompt").and_then(Value::as_str).unwrap_or("").trim();
                    if repo_key.is_empty() || prompt.is_empty() {
                        return json!({ "ok": false, "error": "missing_repo_or_prompt" });
                    }
                    let Some(repo_dir) = resolve_repo(&cfg, repo_key) else {
                        return json!({ "ok": false, "error": "repo_not_found", "repo": repo_key });
                    };
                    let Some(agy_bin) = find_agy_binary(&cfg.backend.agy_path) else {
                        return json!({ "ok": false, "error": "agy_cli_unavailable" });
                    };
                    let model = params
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&cfg.router.models.reasoning)
                        .to_string();
                    let use_worktree = params.get("worktree").and_then(Value::as_bool).unwrap_or(false);
                    let mode = params.get("mode").and_then(Value::as_str).unwrap_or("coding").to_string();
                    let notify_imessage = params
                        .get("notify_imessage")
                        .and_then(Value::as_bool)
                        .unwrap_or_else(|| repo_key.eq_ignore_ascii_case("helix"));
                    let effective_prompt = if mode == "research" {
                        format!(
                            "Research task (do not edit repo source files unless explicitly requested). Produce a structured, evidence-backed report with citations and clear recommendations:\n\n{prompt}"
                        )
                    } else {
                        prompt.to_string()
                    };

                    let Ok((job_id, mut cancel_rx)) = jm.create("code.run_task", params.clone(), "") else {
                        return json!({ "ok": false, "error": "job_create_failed" });
                    };

                    let job_id_bg = job_id.clone();
                    let prompt_bg = effective_prompt;
                    let model_bg = model.clone();
                    let cfg_bg = cfg.clone();
                    let jm_bg = jm.clone();
                    let repo_label = repo_key.to_string();
                    let mode_bg = mode.clone();

                    tokio::spawn(async move {
                        let _ = jm_bg.mark_running(&job_id_bg, "preparing workspace");
                        let work_dir = if use_worktree && repo_dir.join(".git").exists() {
                            let wt_dest = cfg_bg.data_dir().join("worktrees").join(&job_id_bg);
                            match create_worktree(&repo_dir, &wt_dest, &job_id_bg).await {
                                Ok(p) => p,
                                Err(err) => {
                                    let _ = jm_bg.finish(&job_id_bg, "failed", json!({ "ok": false, "error": err }));
                                    return;
                                }
                            }
                        } else {
                            repo_dir.clone()
                        };

                        let args = match build_code_args(&prompt_bg, &model_bg) {
                            Ok(a) => a,
                            Err(e) => {
                                let _ = jm_bg.finish(&job_id_bg, "failed", json!({ "ok": false, "error": e }));
                                return;
                            }
                        };

                        let mut cmd = Command::new(&agy_bin);
                        cmd.args(&args)
                            .current_dir(&work_dir)
                            .stdin(Stdio::null())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped())
                            .kill_on_drop(true);

                        let Ok(mut child) = cmd.spawn() else {
                            let _ = jm_bg.finish(&job_id_bg, "failed", json!({ "ok": false, "error": "agy_spawn_failed" }));
                            return;
                        };
                        let Some(stdout) = child.stdout.take() else {
                            let _ = jm_bg.finish(&job_id_bg, "failed", json!({ "ok": false, "error": "agy_no_stdout" }));
                            return;
                        };

                        let mut reader = BufReader::new(stdout).lines();
                        let mut streamed_text = String::new();
                        let mut final_response = String::new();
                        let mut steps = 0usize;
                        let mut cancelled = false;

                        let run_loop = async {
                            loop {
                                tokio::select! {
                                    _ = cancel_rx.changed() => {
                                        if *cancel_rx.borrow() {
                                            cancelled = true;
                                            let _ = child.kill().await;
                                            break;
                                        }
                                    }
                                    line = reader.next_line() => {
                                        let Ok(Some(raw)) = line else {
                                            break;
                                        };
                                        let trimmed = raw.trim();
                                        if !trimmed.starts_with('{') {
                                            continue;
                                        }
                                        let Ok(evt) = serde_json::from_str::<Value>(trimmed) else {
                                            continue;
                                        };
                                        match evt.get("event").and_then(Value::as_str).unwrap_or("") {
                                            "step_update" => {
                                                steps += 1;
                                                if let Some(step) = evt.get("step_update") {
                                                    if let Some(delta) = step.get("text_delta").and_then(Value::as_str) {
                                                        streamed_text.push_str(delta);
                                                    }
                                                    let note = step
                                                        .get("tool_name")
                                                        .and_then(Value::as_str)
                                                        .map(|t| format!("running {t}"))
                                                        .unwrap_or_else(|| format!("step {steps}"));
                                                    let pct = (steps as f64 * 4.0).min(92.0);
                                                    let _ = jm_bg.checkpoint(
                                                        &job_id_bg,
                                                        pct,
                                                        &note,
                                                        json!({ "steps": steps, "work_dir": work_dir.display().to_string() }),
                                                    );
                                                }
                                            }
                                            "result" => {
                                                if let Some(r) = evt.get("result").and_then(|x| x.get("response")).and_then(Value::as_str) {
                                                    final_response = r.trim().to_string();
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        };

                        let timed_out = tokio::time::timeout(DEFAULT_TIMEOUT, run_loop).await.is_err();
                        if timed_out {
                            let _ = child.kill().await;
                        }
                        let exit_code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
                        let diffstat = git_output(&work_dir, &["diff", "--stat"]).await.unwrap_or_default();
                        let summary = if !final_response.is_empty() {
                            final_response
                        } else {
                            streamed_text.trim().to_string()
                        };

                        if cancelled {
                            let _ = jm_bg.finish(&job_id_bg, "cancelled", json!({ "ok": false, "error": "cancelled", "summary": summary }));
                        } else if timed_out {
                            let _ = jm_bg.finish(&job_id_bg, "failed", json!({ "ok": false, "error": "timeout", "summary": summary, "diffstat": diffstat }));
                        } else if exit_code == 0 {
                            // Never fail an exit-0 completed run even if a trailing result event was absent
                            let _ = jm_bg.finish(
                                &job_id_bg,
                                "done",
                                json!({
                                    "ok": true,
                                    "exit_code": 0,
                                    "mode": mode_bg,
                                    "steps": steps,
                                    "work_dir": work_dir.display().to_string(),
                                    "diffstat": diffstat,
                                    "summary": summary,
                                }),
                            );
                            if notify_imessage {
                                send_job_imessage_notice(&cfg_bg, &repo_label, &mode_bg, "done", &summary).await;
                            }
                        } else {
                            let _ = jm_bg.finish(
                                &job_id_bg,
                                "failed",
                                json!({
                                    "ok": false,
                                    "mode": mode_bg,
                                    "error": format!("agy_exit_{exit_code}"),
                                    "steps": steps,
                                    "diffstat": diffstat,
                                    "partial_summary": summary,
                                }),
                            );
                            if notify_imessage {
                                send_job_imessage_notice(&cfg_bg, &repo_label, &mode_bg, "failed", &summary).await;
                            }
                        }
                    });

                    json!({
                        "ok": true,
                        "job_id": job_id,
                        "repo": repo_key,
                        "mode": mode,
                        "model": model,
                        "worktree": use_worktree,
                        "notify_imessage": notify_imessage,
                    })
                })
            }),
        });
    }
}

async fn send_job_imessage_notice(
    cfg: &HelixConfig,
    repo: &str,
    mode: &str,
    status: &str,
    summary: &str,
) {
    if !cfg!(target_os = "macos") || !cfg.imessage.enabled {
        return;
    }
    let Some(recipient) = cfg.imessage.allowed_senders.first() else {
        return;
    };
    let short = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped = if short.len() > 260 {
        format!("{}...", &short[..short.floor_char_boundary(260)])
    } else {
        short
    };
    let msg = format!("Helix {mode} job ({repo}) {status}: {clipped}");
    let esc_r = recipient.replace('\\', "\\\\").replace('"', "\\\"");
    let esc_m = msg
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ");
    let script = format!(
        "tell application \"Messages\"\nset targetService to 1st account whose service type = iMessage\nset targetBuddy to participant \"{esc_r}\" of targetService\nsend \"{esc_m}\" to targetBuddy\nend tell"
    );
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new("osascript")
            .args(["-e", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;
}
