//! Multi-Agent Orchestrator Tools (`agents.*`).
//!
//! Gives Helix full access to all 283 specialist agents from `msitarzewski/agency-agents`:
//! - `agents.list`: Browse divisions and specialists.
//! - `agents.search`: Rank best specialists for a task.
//! - `agents.read`: Load a specialist's full playbook inline.
//! - `agents.delegate`: Spawn an isolated specialist `agy` subagent (sync or tracked background job).
//! - `agents.orchestrate`: Execute a team of 2 to 6 specialists in parallel and return all reports.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::agents::{AgentCatalog, AgentSpec, recommended_model_for_division};
use crate::backends::agy::{build_agy_args, find_agy_binary};
use crate::config::HelixConfig;
use crate::jobs::JobManager;
use crate::registry::{ToolRegistry, ToolSpec};

const MAX_PARALLEL_AGENTS: usize = 6;
const DEFAULT_DELEGATE_TIMEOUT_SECS: u64 = 300;

fn build_specialist_prompt(spec: &AgentSpec, task: &str, context: &str) -> String {
    let body = if spec.body.len() > 14_000 {
        format!("{}...", &spec.body[..spec.body.floor_char_boundary(14_000)])
    } else {
        spec.body.clone()
    };
    let mut prompt = format!(
        "You are operating as a specialist agent delegated by Helix (personal orchestrator).\n\
         Style rules: plain, direct, accurate, short sentences, zero marketing fluff, zero em-dashes.\n\n\
         <specialist_persona slug=\"{}\" name=\"{}\" division=\"{}\">\n{}\n</specialist_persona>\n",
        spec.slug, spec.name, spec.division, body
    );
    if !context.trim().is_empty() {
        prompt.push_str(&format!(
            "\n<shared_context>\n{}\n</shared_context>\n",
            context.trim()
        ));
    }
    prompt.push_str(&format!(
        "\n<delegated_task>\n{}\n</delegated_task>\n\n\
         Deliver a crisp, actionable specialist output for Helix to synthesize for the user.",
        task.trim()
    ));
    prompt
}

async fn run_isolated_specialist(
    cfg: &HelixConfig,
    spec: &AgentSpec,
    task: &str,
    context: &str,
    model_override: Option<&str>,
    work_dir: Option<&PathBuf>,
    timeout_secs: u64,
) -> Value {
    let started = Instant::now();
    let Some(agy_bin) = find_agy_binary(&cfg.backend.agy_path) else {
        return json!({
            "ok": false,
            "agent": spec.slug,
            "name": spec.name,
            "error": "agy_binary_not_found",
        });
    };

    let model = model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            recommended_model_for_division(
                &spec.division,
                &cfg.router.models.reasoning,
                &cfg.router.models.background,
            )
        });
    let prompt = build_specialist_prompt(spec, task, context);
    let args = build_agy_args(&model, "", "", false, &prompt);
    let cwd = work_dir.cloned().unwrap_or_else(|| cfg.root_dir.clone());

    let mut cmd = Command::new(&agy_bin);
    cmd.args(&args)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json!({
                "ok": false,
                "agent": spec.slug,
                "name": spec.name,
                "error": format!("specialist_spawn_failed:{e}"),
            });
        }
    };

    let Some(stdout) = child.stdout.take() else {
        return json!({
            "ok": false,
            "agent": spec.slug,
            "name": spec.name,
            "error": "specialist_no_stdout",
        });
    };

    let mut reader = BufReader::new(stdout).lines();
    let mut chunks = Vec::new();
    let mut final_resp = String::new();
    let mut steps = 0usize;

    let read_fut = async {
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            let Ok(evt) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            match evt.get("event").and_then(Value::as_str).unwrap_or("") {
                "step_update" => {
                    if let Some(st) = evt.get("step_update") {
                        let stype = st.get("step_type").and_then(Value::as_str).unwrap_or("");
                        if stype == "agent_response" {
                            if let Some(d) = st.get("text_delta").and_then(Value::as_str) {
                                chunks.push(d.to_string());
                            }
                        } else if stype == "tool" {
                            steps += 1;
                        }
                    }
                }
                "result" => {
                    if let Some(r) = evt
                        .get("result")
                        .and_then(|x| x.get("response"))
                        .and_then(Value::as_str)
                    {
                        final_resp = r.trim().to_string();
                    }
                }
                _ => {}
            }
        }
    };

    let timed_out = tokio::time::timeout(Duration::from_secs(timeout_secs), read_fut)
        .await
        .is_err();
    if timed_out {
        let _ = child.kill().await;
    }
    let exit_code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
    let output = if !final_resp.is_empty() {
        final_resp
    } else {
        chunks.concat().trim().to_string()
    };

    json!({
        "ok": !timed_out && (exit_code == 0 || !output.is_empty()),
        "agent": spec.slug,
        "name": spec.name,
        "division": spec.division,
        "model": model,
        "steps": steps,
        "elapsed_s": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "error": if timed_out { "specialist_timeout" } else if exit_code != 0 && output.is_empty() { "specialist_failed" } else { "" },
        "output": output,
    })
}

pub fn register_agent_tools(
    registry: &mut ToolRegistry,
    config: Arc<HelixConfig>,
    catalog: AgentCatalog,
    jobs: Arc<JobManager>,
) {
    // agents.list
    {
        let cat = catalog.clone();
        registry.register(ToolSpec {
            name: "agents.list".into(),
            domain: "agents".into(),
            description: "List available specialist divisions and agents from the installed Agency Agents catalog (283 specialists).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "division": { "type": "string", "description": "Optional division id (e.g. engineering, design, marketing, security, product, testing, sales, academic, finance, research)." },
                    "limit": { "type": "integer", "description": "Max agents to return (default 40)." }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cat = cat.clone();
                Box::pin(async move {
                    let div = params.get("division").and_then(Value::as_str);
                    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(40).min(150) as usize;
                    json!({
                        "ok": true,
                        "total_agents": cat.count(),
                        "divisions": cat.divisions(),
                        "agents": cat.list(div, None, limit),
                    })
                })
            }),
        });
    }

    // agents.search
    {
        let cat = catalog.clone();
        registry.register(ToolSpec {
            name: "agents.search".into(),
            domain: "agents".into(),
            description: "Search the 283 specialist agents by task, skill, or role to find the best experts to delegate to.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "division": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["query"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cat = cat.clone();
                Box::pin(async move {
                    let q = params.get("query").and_then(Value::as_str).unwrap_or("");
                    let div = params.get("division").and_then(Value::as_str);
                    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(8).min(30) as usize;
                    json!({
                        "ok": true,
                        "query": q,
                        "matches": cat.list(div, Some(q), limit),
                    })
                })
            }),
        });
    }

    // agents.read
    {
        let cat = catalog.clone();
        registry.register(ToolSpec {
            name: "agents.read".into(),
            domain: "agents".into(),
            description: "Read a specialist agent's full instructions and playbook by slug so you can apply its methodology directly.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "description": "Agent slug or exact name (e.g. 'engineering-software-architect')." }
                },
                "required": ["agent"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cat = cat.clone();
                Box::pin(async move {
                    let slug = params.get("agent").and_then(Value::as_str).unwrap_or("");
                    match cat.get(slug) {
                        Some(spec) => json!({
                            "ok": true,
                            "slug": spec.slug,
                            "name": spec.name,
                            "division": spec.division,
                            "description": spec.description,
                            "vibe": spec.vibe,
                            "body": spec.body,
                        }),
                        None => json!({ "ok": false, "error": format!("agent_not_found:{slug}") }),
                    }
                })
            }),
        });
    }

    // agents.delegate
    {
        let cfg = config.clone();
        let cat = catalog.clone();
        let jm = jobs.clone();
        registry.register(ToolSpec {
            name: "agents.delegate".into(),
            domain: "agents".into(),
            description: "Spawn an isolated specialist agent (from the 283-agent catalog) on its own agy worker to execute a focused task and return its deliverable.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "description": "Specialist agent slug (e.g. 'engineering-security-engineer', 'marketing-growth-hacker')." },
                    "task": { "type": "string", "description": "Specific actionable brief for this specialist." },
                    "context": { "type": "string", "description": "Optional shared context, constraints, or relevant file paths." },
                    "repo": { "type": "string", "description": "Optional repo key from config.toml or directory path." },
                    "model": { "type": "string", "description": "Optional model override (defaults to gemini-4-neon-xhigh for engineering/design/deep work and gemini-4-neon-high for lighter divisions)." },
                    "background": { "type": "boolean", "description": "Set true to run asynchronously as a tracked job in Coding & Tasks." }
                },
                "required": ["agent", "task"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                let cat = cat.clone();
                let jm = jm.clone();
                Box::pin(async move {
                    let slug = params.get("agent").and_then(Value::as_str).unwrap_or("");
                    let task = params.get("task").and_then(Value::as_str).unwrap_or("").trim();
                    if task.is_empty() {
                        return json!({ "ok": false, "error": "missing_task" });
                    }
                    let Some(spec) = cat.get(slug) else {
                        return json!({
                            "ok": false,
                            "error": format!("agent_not_found:{slug}"),
                            "suggestions": cat.search(slug, None, 5),
                        });
                    };
                    let context = params.get("context").and_then(Value::as_str).unwrap_or("").to_string();
                    let model = params.get("model").and_then(Value::as_str).map(str::to_string);
                    let work_dir = params
                        .get("repo")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .and_then(|raw| {
                            let p = cfg.code.repos.get(raw).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(raw));
                            p.is_dir().then_some(p)
                        });
                    let background = params.get("background").and_then(Value::as_bool).unwrap_or(false);

                    if background {
                        let Ok((job_id, _rx)) = jm.create(&format!("agent:{}", spec.slug), params.clone(), "") else {
                            return json!({ "ok": false, "error": "job_create_failed" });
                        };
                        let jid = job_id.clone();
                        let task_s = task.to_string();
                        tokio::spawn(async move {
                            let _ = jm.mark_running(&jid, &format!("running specialist {}", spec.name));
                            let res = run_isolated_specialist(
                                &cfg,
                                &spec,
                                &task_s,
                                &context,
                                model.as_deref(),
                                work_dir.as_ref(),
                                600,
                            )
                            .await;
                            let status = if res.get("ok").and_then(Value::as_bool) == Some(true) {
                                "done"
                            } else {
                                "failed"
                            };
                            let _ = jm.finish(&jid, status, res);
                        });
                        return json!({
                            "ok": true,
                            "background": true,
                            "job_id": job_id,
                            "agent": slug,
                        });
                    }

                    run_isolated_specialist(
                        &cfg,
                        &spec,
                        task,
                        &context,
                        model.as_deref(),
                        work_dir.as_ref(),
                        DEFAULT_DELEGATE_TIMEOUT_SECS,
                    )
                    .await
                })
            }),
        });
    }

    // agents.orchestrate (parallel multi-agent team execution!)
    {
        let cfg = config;
        let cat = catalog;
        registry.register(ToolSpec {
            name: "agents.orchestrate".into(),
            domain: "agents".into(),
            description: "Run a team of 2 to 6 specialist agents in parallel on distinct slices of a complex goal and return all specialist deliverables for synthesis.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "goal": { "type": "string", "description": "Overall goal shared with all specialists." },
                    "context": { "type": "string", "description": "Optional shared context, repo paths, or constraints." },
                    "repo": { "type": "string", "description": "Optional repo key or path." },
                    "tasks": {
                        "type": "array",
                        "description": "List of specialist assignments to execute in parallel (max 6).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "agent": { "type": "string" },
                                "task": { "type": "string" },
                                "model": { "type": "string" }
                            },
                            "required": ["agent", "task"]
                        }
                    }
                },
                "required": ["goal", "tasks"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                let cat = cat.clone();
                Box::pin(async move {
                    let started = Instant::now();
                    let goal = params.get("goal").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let shared_ctx = params.get("context").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let full_ctx = if shared_ctx.is_empty() {
                        format!("Overall goal: {goal}")
                    } else {
                        format!("Overall goal: {goal}\n\n{shared_ctx}")
                    };
                    let work_dir = params
                        .get("repo")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .and_then(|raw| {
                            let p = cfg.code.repos.get(raw).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(raw));
                            p.is_dir().then_some(p)
                        });

                    let Some(items) = params.get("tasks").and_then(Value::as_array) else {
                        return json!({ "ok": false, "error": "missing_tasks_array" });
                    };
                    if items.is_empty() {
                        return json!({ "ok": false, "error": "empty_tasks_array" });
                    }

                    let mut resolved: Vec<(AgentSpec, String, Option<String>)> = Vec::new();
                    let mut missing = Vec::new();
                    for item in items.iter().take(MAX_PARALLEL_AGENTS) {
                        let slug = item.get("agent").and_then(Value::as_str).unwrap_or("");
                        let task = item.get("task").and_then(Value::as_str).unwrap_or("").trim();
                        let model = item.get("model").and_then(Value::as_str).map(str::to_string);
                        if task.is_empty() {
                            continue;
                        }
                        if let Some(spec) = cat.get(slug) {
                            resolved.push((spec, task.to_string(), model));
                        } else {
                            missing.push(slug.to_string());
                        }
                    }

                    if resolved.is_empty() {
                        return json!({
                            "ok": false,
                            "error": "no_valid_agents_resolved",
                            "missing_agents": missing,
                        });
                    }

                    let futs = resolved.into_iter().map(|(spec, task, model)| {
                        let cfg_c = cfg.clone();
                        let ctx_c = full_ctx.clone();
                        let wd_c = work_dir.clone();
                        async move {
                            run_isolated_specialist(
                                &cfg_c,
                                &spec,
                                &task,
                                &ctx_c,
                                model.as_deref(),
                                wd_c.as_ref(),
                                DEFAULT_DELEGATE_TIMEOUT_SECS,
                            )
                            .await
                        }
                    });
                    let results = join_all(futs).await;
                    let succeeded = results
                        .iter()
                        .filter(|r| r.get("ok").and_then(Value::as_bool) == Some(true))
                        .count();

                    json!({
                        "ok": succeeded > 0,
                        "goal": goal,
                        "dispatched": results.len(),
                        "succeeded": succeeded,
                        "missing_agents": missing,
                        "elapsed_s": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                        "results": results,
                    })
                })
            }),
        });
    }
}
