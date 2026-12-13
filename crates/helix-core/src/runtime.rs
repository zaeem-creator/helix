//! Concurrency-safe TurnRuntime with per-session isolation and streaming speech chunks.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Instant;

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::agents::AgentCatalog;
use crate::backends::agy::AntigravityBackend;
use crate::backends::{EventSink, IntelligenceBackend, TurnEvent, TurnRequest};
use crate::config::HelixConfig;
use crate::knowledge::KnowledgeStore;
use crate::knowledge::vectors::{Embedder, OllamaEmbedder, hybrid_context_for};
use crate::prompts::{assemble_turn_prompt, build_system_prompt, format_fast_path_reply};
use crate::registry::ToolRegistry;
use crate::router::Router;
use crate::safety::{PendingAction, SafetyGate};
use crate::speech::{SpeechChunker, expects_reply, format_for_imessage, spoken_digest};

const ELSEWHERE_WINDOW_S: f64 = 30.0 * 60.0;

fn affirmative_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:y|yes|yeah|yep|yup|ok|okay|sure|do it|go ahead|confirm(?:ed)?|proceed|send it|approve[d]?|please do|run it)\s*[.!]?\s*$")
            .expect("valid")
    })
}

#[derive(Default)]
pub struct SessionState {
    pub pending: Option<PendingAction>,
    pub turns: usize,
    pub preamble_sent: bool,
    pub last_mode: String,
    pub last_tier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub session_id: String,
    pub channel: String,
    pub reply: String,
    pub spoken: String,
    pub imessage: String,
    pub expects_reply: bool,
    pub model: String,
    pub tier: String,
    pub route_reason: String,
    pub domains: Vec<String>,
    pub tool_events: Vec<String>,
    pub fast_path: String,
    pub confirmed: String,
    pub pending_action: String,
    pub pending_spoken: String,
    pub usage: BTreeMap<String, i64>,
    pub duration_s: f64,
    pub error: String,
}

pub struct TurnRuntime {
    pub config: Arc<HelixConfig>,
    pub registry: Arc<ToolRegistry>,
    pub knowledge: Arc<KnowledgeStore>,
    pub agents: AgentCatalog,
    pub embedder: Option<Arc<dyn Embedder>>,
    pub safety: SafetyGate,
    pub router: Router,
    pub backend: Arc<dyn IntelligenceBackend>,
    sessions: Mutex<BTreeMap<String, Arc<Mutex<SessionState>>>>,
}

impl TurnRuntime {
    pub fn new(
        config: Arc<HelixConfig>,
        registry: Arc<ToolRegistry>,
        knowledge: Arc<KnowledgeStore>,
        backend: Option<Arc<dyn IntelligenceBackend>>,
    ) -> Self {
        let agents = AgentCatalog::load_from_dir(config.data_dir().join("agency-agents"));
        Self::new_with_agents(config, registry, knowledge, backend, agents)
    }

    pub fn new_with_agents(
        config: Arc<HelixConfig>,
        registry: Arc<ToolRegistry>,
        knowledge: Arc<KnowledgeStore>,
        backend: Option<Arc<dyn IntelligenceBackend>>,
        agents: AgentCatalog,
    ) -> Self {
        let safety = SafetyGate::new(registry.clone(), config.clone());
        let router = Router::new(config.clone());
        let backend: Arc<dyn IntelligenceBackend> =
            backend.unwrap_or_else(|| Arc::new(AntigravityBackend::new(config.clone())));
        let is_body = config.node.role.eq_ignore_ascii_case("body");
        let embedder: Option<Arc<dyn Embedder>> = if !is_body
            && !config.knowledge.embedding_endpoint.trim().is_empty()
            && !config.knowledge.embedding_model.trim().is_empty()
        {
            Some(Arc::new(OllamaEmbedder::new(
                config.knowledge.embedding_endpoint.clone(),
                config.knowledge.embedding_model.clone(),
            )))
        } else {
            None
        };
        Self {
            config,
            registry,
            knowledge,
            agents,
            embedder,
            safety,
            router,
            backend,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    pub async fn session_lock(&self, session_id: &str) -> Arc<Mutex<SessionState>> {
        let mut map = self.sessions.lock().await;
        map.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(SessionState::default())))
            .clone()
    }

    /// Kill any in-flight backend worker for `session_id` (used when user clicks Stop).
    pub async fn cancel_session(&self, session_id: &str) {
        self.backend.cancel_turn(session_id).await;
    }

    /// Pre-warm a specific session's persistent `agy` worker on its appropriate tier.
    pub async fn warm_session(&self, session_id: &str) {
        if !self.config.node.role.eq_ignore_ascii_case("core") {
            return;
        }
        let use_reasoning = session_id
            .strip_prefix("project:")
            .and_then(|slug| self.knowledge.get_project(slug).ok().flatten())
            .is_some_and(|p| p.default_tier.eq_ignore_ascii_case("reasoning"));
        let (model, effort) = if use_reasoning {
            (self.config.router.models.reasoning.clone(), "xhigh")
        } else {
            (self.config.router.models.execution.clone(), "medium")
        };
        self.backend.warm_worker(session_id, &model, effort).await;
    }

    /// Pre-warm persistent `agy` workers and pin local M6 Ollama models in VRAM on Core startup.
    pub async fn warm_core(&self) {
        let exec_model = self.config.router.models.execution.clone();
        let reason_model = self.config.router.models.reasoning.clone();
        self.backend
            .warm_worker("project:general", &exec_model, "medium")
            .await;

        // Also pre-warm up to 2 reasoning-tier projects so coding/engineering turns start hot.
        if let Ok(projects) = self.knowledge.list_projects() {
            let mut warmed = 0usize;
            for p in projects {
                if p.slug == "general" {
                    continue;
                }
                if p.default_tier.eq_ignore_ascii_case("reasoning") {
                    let sid = format!("project:{}", p.slug);
                    self.backend.warm_worker(&sid, &reason_model, "xhigh").await;
                    warmed += 1;
                    if warmed >= 2 {
                        break;
                    }
                }
            }
        }

        if let Some(emb) = &self.embedder {
            let _ = emb.embed("helix warmup").await;
        }

        // Pin gemma3:4b in M6 unified GPU memory for 24h so local summaries/distillation have 0 cold-load lag.
        let endpoint = self
            .config
            .knowledge
            .embedding_endpoint
            .trim()
            .trim_end_matches('/')
            .to_string();
        if !endpoint.is_empty()
            && let Ok(client) = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
        {
            let _ = client
                .post(format!("{endpoint}/api/generate"))
                .json(&serde_json::json!({
                    "model": "gemma3:4b",
                    "prompt": "",
                    "keep_alive": "24h"
                }))
                .send()
                .await;
        }
    }

    fn elsewhere_block(&self, session_id: &str) -> String {
        let now = Utc::now().timestamp_millis() as f64 / 1000.0;
        let rows = self
            .knowledge
            .recent_elsewhere(session_id, now - ELSEWHERE_WINDOW_S, 6)
            .unwrap_or_default();
        if rows.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = rows
            .into_iter()
            .map(|r| {
                let mins = ((now - r.created_at) / 60.0).round().max(0.0) as i64;
                let flat = r.text.split_whitespace().collect::<Vec<_>>().join(" ");
                let snippet = if flat.len() > 200 {
                    format!("{}...", &flat[..flat.floor_char_boundary(200)])
                } else {
                    flat
                };
                format!(
                    "- [{}/{}, {}m ago] {}: {}",
                    r.session_id, r.channel, mins, r.role, snippet
                )
            })
            .collect();
        format!(
            "<elsewhere>\nRecent turns from the user's other devices (use only if referenced):\n{}\n</elsewhere>",
            lines.join("\n")
        )
    }

    fn recent_session_block(&self, session_id: &str, current_text: &str) -> String {
        let mut rows = self
            .knowledge
            .recent_turns(session_id, 9)
            .unwrap_or_default();
        if rows
            .last()
            .is_some_and(|r| r.role == "user" && r.text.trim() == current_text.trim())
        {
            rows.pop();
        }
        let tail: Vec<_> = rows
            .into_iter()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if tail.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = tail
            .into_iter()
            .map(|r| {
                let flat = r.text.split_whitespace().collect::<Vec<_>>().join(" ");
                let snippet = if flat.len() > 500 {
                    format!("{}...", &flat[..flat.floor_char_boundary(500)])
                } else {
                    flat
                };
                format!("- {}: {}", r.role, snippet)
            })
            .collect();
        format!(
            "<recent_conversation>\nPrior turns in this session (rehydrated for continuity after worker start/recovery):\n{}\n</recent_conversation>",
            lines.join("\n")
        )
    }

    pub async fn ask(
        &self,
        session_id: &str,
        text: &str,
        channel: &str,
        origin_note: &str,
        on_event: Option<EventSink>,
    ) -> TurnOutcome {
        let sess_arc = self.session_lock(session_id).await;
        let mut sess = sess_arc.lock().await;
        let started = Instant::now();

        let _ = self
            .knowledge
            .log_turn(session_id, channel, "user", text, "", None);

        // 1. Pending destructive confirmation scoped strictly to THIS session
        if let Some(pending) = sess.pending.take()
            && affirmative_re().is_match(text)
        {
            if let Some(cb) = &on_event {
                cb(TurnEvent {
                    kind: "tool_start".into(),
                    data: json!({ "name": pending.tool, "params": pending.params }),
                });
            }
            let (res, _) = self
                .safety
                .execute_registry_tool(&pending.tool, pending.params, session_id, "", true)
                .await;
            let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(cb) = &on_event {
                cb(TurnEvent {
                    kind: "tool_result".into(),
                    data: json!({ "name": pending.tool, "ok": ok }),
                });
            }
            let reply = if ok {
                format!("Done. {} completed.", pending.spoken)
            } else {
                let err = res
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("failed")
                    .replace('_', " ");
                format!("That failed: {err}.")
            };
            let _ = self
                .knowledge
                .log_turn(session_id, channel, "assistant", &reply, "", None);
            return pack_outcome(
                session_id,
                channel,
                reply,
                String::new(),
                "confirmation".into(),
                String::new(),
                Vec::new(),
                vec![pending.tool.clone()],
                String::new(),
                pending.tool,
                None,
                BTreeMap::new(),
                started.elapsed().as_secs_f64(),
                String::new(),
            );
        }

        // 2. Zero-token fast path (only when target tool is registered)
        let available = self.registry.names();
        let mut decision = self.router.route(text, Some(&available));
        let project_slug = session_id.strip_prefix("project:");

        // Upgrade execution -> reasoning when the project defaults to reasoning or when
        // continuing an active reasoning turn (prevents mid-task downgrades and cold worker respawns).
        if decision.tier == "execution"
            && !matches!(
                decision.reason.as_str(),
                "greeting" | "background inbox check" | "quick command" | "empty request"
            )
            && self.config.router.force_tier.trim().is_empty()
        {
            let project_wants_reasoning = project_slug
                .and_then(|slug| self.knowledge.get_project(slug).ok().flatten())
                .is_some_and(|p| p.default_tier.eq_ignore_ascii_case("reasoning"));
            let word_count = text.split_whitespace().count();
            let sticky_continuation = sess.last_tier == "reasoning" && word_count <= 12;
            if project_wants_reasoning || sticky_continuation {
                decision.tier = "reasoning".into();
                decision.model = self.config.router.models.reasoning.clone();
                decision.effort = "xhigh".into();
                decision.reason = if sticky_continuation {
                    "sticky reasoning continuation".into()
                } else {
                    "project default tier".into()
                };
            }
        }

        let (suggested_agents, agent_block) = if decision.tier == "fast_path" {
            (Vec::new(), String::new())
        } else {
            self.agents.turn_orchestration_block(text, project_slug)
        };
        if !suggested_agents.is_empty() && !decision.domains.iter().any(|d| d == "agents") {
            decision.domains.push("agents".into());
        }
        if let Some(cb) = &on_event {
            let agent_names: Vec<&str> = suggested_agents.iter().map(|a| a.name.as_str()).collect();
            cb(TurnEvent {
                kind: "route".into(),
                data: json!({
                    "tier": decision.tier,
                    "model": decision.model,
                    "reason": decision.reason,
                    "domains": decision.domains,
                    "suggested_agents": agent_names,
                }),
            });
        }

        if decision.tier == "fast_path" && !decision.fast_tool.is_empty() {
            if let Some(cb) = &on_event {
                cb(TurnEvent {
                    kind: "tool_start".into(),
                    data: json!({ "name": decision.fast_tool, "params": decision.fast_params }),
                });
            }
            let (res, new_pending) = self
                .safety
                .execute_registry_tool(
                    &decision.fast_tool,
                    decision.fast_params.clone(),
                    session_id,
                    "",
                    false,
                )
                .await;
            sess.pending = new_pending.clone();
            let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(cb) = &on_event {
                cb(TurnEvent {
                    kind: "tool_result".into(),
                    data: json!({ "name": decision.fast_tool, "ok": ok }),
                });
            }
            let reply = format_fast_path_reply(&decision.fast_tool, &res);
            if channel == "voice"
                && let Some(cb) = &on_event
            {
                cb(TurnEvent {
                    kind: "speech_chunk".into(),
                    data: json!({ "text": reply }),
                });
            }
            let _ = self
                .knowledge
                .log_turn(session_id, channel, "assistant", &reply, "", None);
            return pack_outcome(
                session_id,
                channel,
                reply,
                String::new(),
                "fast_path".into(),
                decision.reason,
                decision.domains,
                vec![decision.fast_tool.clone()],
                decision.fast_tool,
                String::new(),
                new_pending,
                BTreeMap::new(),
                started.elapsed().as_secs_f64(),
                String::new(),
            );
        }

        // 3. Build turn prompt with hybrid FTS5 + semantic recall & cross-device context
        let memory_ctx =
            hybrid_context_for(&self.knowledge, self.embedder.as_deref(), text, 6, 1800)
                .await
                .unwrap_or_default();
        let elsewhere_ctx = self.elsewhere_block(session_id);
        let needs_preamble = !sess.preamble_sent || sess.last_mode != channel;
        let preamble = if needs_preamble {
            build_system_prompt(
                &self.config,
                &self.registry,
                channel,
                Some(&decision.domains),
            )
        } else {
            String::new()
        };
        let recent_ctx = if !sess.preamble_sent {
            self.recent_session_block(session_id, text)
        } else {
            String::new()
        };

        let project_ctx = project_slug
            .map(|slug| self.knowledge.project_context_block(slug))
            .unwrap_or_default();
        let mut origin_parts: Vec<&str> = Vec::new();
        if !project_ctx.is_empty() {
            origin_parts.push(&project_ctx);
        }
        if !recent_ctx.is_empty() {
            origin_parts.push(&recent_ctx);
        }
        if !agent_block.is_empty() {
            origin_parts.push(&agent_block);
        }
        if !origin_note.is_empty() {
            origin_parts.push(origin_note);
        }
        let combined_origin = origin_parts.join("\n\n");

        let prompt = assemble_turn_prompt(
            text,
            channel,
            &memory_ctx,
            &elsewhere_ctx,
            &combined_origin,
            &preamble,
        );

        // Stream clause-level speech chunks on voice turns
        let chunker = if channel == "voice" && self.config.voice.streaming_tts {
            Some(Arc::new(StdMutex::new(SpeechChunker::default())))
        } else {
            None
        };

        let wrapped_sink: Option<EventSink> = match (&on_event, &chunker) {
            (Some(cb), Some(ch)) => {
                let cb = cb.clone();
                let ch = ch.clone();
                Some(Arc::new(move |evt: TurnEvent| {
                    cb(evt.clone());
                    if evt.kind == "text_delta"
                        && let Some(delta) = evt.data.get("text").and_then(|v| v.as_str())
                    {
                        let pieces = ch.lock().expect("chunker lock").feed(delta);
                        for piece in pieces {
                            cb(TurnEvent {
                                kind: "speech_chunk".into(),
                                data: json!({ "text": piece }),
                            });
                        }
                    }
                }))
            }
            (Some(cb), None) => Some(cb.clone()),
            _ => None,
        };

        let req = TurnRequest {
            session_id: session_id.to_string(),
            prompt,
            model: decision.model.clone(),
            effort: decision.effort.clone(),
            domains: decision.domains.clone(),
            mode: channel.to_string(),
            timeout_s: self.config.backend.turn_timeout_s,
        };
        let mut resp = self.backend.run_turn(req, wrapped_sink.clone()).await;

        // If a persistent worker was wedged or dropped cleanly before producing any output or
        // side effects, recover once on a fresh worker with recent SQLite context rehydrated.
        let retryable_empty = resp.text.trim().is_empty()
            && resp.tool_events.is_empty()
            && matches!(
                resp.error.as_str(),
                "agy_idle_timeout" | "agy_stream_ended:eof"
            )
            || (resp.text.trim().is_empty()
                && resp.tool_events.is_empty()
                && resp.error.starts_with("agy_write_failed:"));
        if retryable_empty {
            sess.preamble_sent = false;
            let retry_preamble = build_system_prompt(
                &self.config,
                &self.registry,
                channel,
                Some(&decision.domains),
            );
            let retry_recent = self.recent_session_block(session_id, text);
            let mut retry_parts: Vec<&str> = Vec::new();
            if !project_ctx.is_empty() {
                retry_parts.push(&project_ctx);
            }
            if !retry_recent.is_empty() {
                retry_parts.push(&retry_recent);
            }
            if !agent_block.is_empty() {
                retry_parts.push(&agent_block);
            }
            if !origin_note.is_empty() {
                retry_parts.push(origin_note);
            }
            let retry_prompt = assemble_turn_prompt(
                text,
                channel,
                &memory_ctx,
                &elsewhere_ctx,
                &retry_parts.join("\n\n"),
                &retry_preamble,
            );
            let retry_req = TurnRequest {
                session_id: session_id.to_string(),
                prompt: retry_prompt,
                model: decision.model.clone(),
                effort: decision.effort.clone(),
                domains: decision.domains.clone(),
                mode: channel.to_string(),
                timeout_s: self.config.backend.turn_timeout_s,
            };
            resp = self.backend.run_turn(retry_req, wrapped_sink).await;
        }

        if let (Some(cb), Some(ch)) = (&on_event, &chunker) {
            let tail = ch.lock().expect("chunker lock").flush();
            for piece in tail {
                cb(TurnEvent {
                    kind: "speech_chunk".into(),
                    data: json!({ "text": piece }),
                });
            }
        }

        if resp.error.is_empty() {
            sess.preamble_sent = true;
            sess.last_mode = channel.to_string();
            sess.last_tier = decision.tier.clone();
            sess.turns += 1;
        } else if resp.error == "agy_idle_timeout" || resp.error == "agy_turn_timeout" {
            sess.preamble_sent = false;
        }

        let reply = if !resp.text.is_empty() {
            resp.text
        } else if !resp.error.is_empty() {
            format!("Backend error: {}", resp.error)
        } else {
            "I didn't get a reply. Try asking again.".into()
        };

        let _ =
            self.knowledge
                .log_turn(session_id, channel, "assistant", &reply, &resp.model, None);

        pack_outcome(
            session_id,
            channel,
            reply,
            resp.model,
            decision.tier,
            decision.reason,
            decision.domains,
            resp.tool_events,
            String::new(),
            String::new(),
            sess.pending.clone(),
            resp.usage,
            started.elapsed().as_secs_f64(),
            resp.error,
        )
    }

    pub async fn reset_session(&self, session_id: &str) {
        self.sessions.lock().await.remove(session_id);
        self.backend.reset_session(session_id).await;
        let _ = self.knowledge.reset_session_history(session_id);
    }

    pub async fn close(&self) {
        self.backend.close().await;
    }
}

#[allow(clippy::too_many_arguments)]
fn pack_outcome(
    session_id: &str,
    channel: &str,
    reply: String,
    model: String,
    tier: String,
    route_reason: String,
    domains: Vec<String>,
    tool_events: Vec<String>,
    fast_path: String,
    confirmed: String,
    pending: Option<PendingAction>,
    usage: BTreeMap<String, i64>,
    duration_s: f64,
    error: String,
) -> TurnOutcome {
    let spoken = spoken_digest(&reply, 75);
    let imessage = format_for_imessage(&reply, 1200);
    let asks_back = expects_reply(&spoken);
    let (pending_action, pending_spoken) = match pending {
        Some(p) => (p.exact, p.spoken),
        None => (String::new(), String::new()),
    };
    TurnOutcome {
        session_id: session_id.to_string(),
        channel: channel.to_string(),
        reply,
        spoken,
        imessage,
        expects_reply: asks_back,
        model,
        tier,
        route_reason,
        domains,
        tool_events,
        fast_path,
        confirmed,
        pending_action,
        pending_spoken,
        usage,
        duration_s: (duration_s * 1000.0).round() / 1000.0,
        error,
    }
}
