//! Code-enforced destructive gate, natural spoken confirmation text, and clean audit log.

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Arc, OnceLock};

use chrono::Local;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

const INTERNAL_READ_ONLY: &[&str] = &[
    "view_file",
    "grep_search",
    "find_by_name",
    "list_dir",
    "search_web",
    "read_url_content",
    "list_resources",
    "read_resource",
    "ToolSearch",
    "Read",
    "Grep",
    "Glob",
    "WebSearch",
    "WebFetch",
    "Skill",
    "Agent",
    "Task",
];

fn read_verb_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(^|[._-])(get|list|read|search|find|fetch|query|describe|show|view|lookup|check|status|count|inspect|docs?|explain|retrieve)([._-]|$)")
            .expect("valid read regex")
    })
}

fn write_verb_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(^|[._-])(create|update|delete|remove|write|send|post|put|patch|charge|refund|pay|cancel|deploy|publish|purge|set|add|edit|upload|invite|revoke|rotate|transfer|execute|run|trigger|restart|destroy|print|stop)([._-]|$)")
            .expect("valid write regex")
    })
}

fn url_host_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"https?://(?:www\.)?([^/\s]+)").expect("valid url regex"))
}

/// Fail-closed read-only check for external MCP / SDK tools outside the Helix registry.
pub fn is_external_read_only(tool_name: &str) -> bool {
    if INTERNAL_READ_ONLY.contains(&tool_name) {
        return true;
    }
    if write_verb_re().is_match(tool_name) {
        return false;
    }
    read_verb_re().is_match(tool_name)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingAction {
    pub tool: String,
    pub params: Value,
    pub exact: String,
    pub spoken: String,
    pub created_at: i64,
}

pub fn describe_exact(tool: &str, params: &Value) -> String {
    let Some(map) = params.as_object() else {
        return tool.to_string();
    };
    let bits: Vec<String> = map
        .iter()
        .filter(|(_, v)| !v.is_null() && v.as_str() != Some(""))
        .take(4)
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    if bits.is_empty() {
        tool.to_string()
    } else {
        format!("{tool}({})", bits.join(", "))
    }
}

fn shorten_param(val: &Value, limit: usize) -> String {
    let raw = match val {
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    if let Some(caps) = url_host_re().captures(&raw)
        && let Some(host) = caps.get(1)
    {
        return host.as_str().to_string();
    }
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.len() > limit {
        let slice = &flat[..flat.floor_char_boundary(limit)];
        let cut = slice.rfind(' ').unwrap_or(slice.len());
        format!("{}...", &slice[..cut])
    } else {
        flat
    }
}

pub fn describe_spoken(spec: Option<&ToolSpec>, tool_name: &str, params: &Value) -> String {
    if let Some(s) = spec
        && !s.spoken_template.is_empty()
    {
        if !s.spoken_template.contains("{}") {
            return s.spoken_template.clone();
        }
        if let Some(map) = params.as_object() {
            for key in &s.spoken_keys {
                if let Some(v) = map.get(key)
                    && !v.is_null()
                    && v.as_str() != Some("")
                {
                    return s.spoken_template.replacen("{}", &shorten_param(v, 56), 1);
                }
            }
        }
        return s.spoken_template.replacen("{}", "that", 1);
    }
    tool_name.replace(['.', '_'], " ")
}

#[derive(Clone)]
pub struct SafetyGate {
    registry: Arc<ToolRegistry>,
    config: Arc<HelixConfig>,
}

impl SafetyGate {
    pub fn new(registry: Arc<ToolRegistry>, config: Arc<HelixConfig>) -> Self {
        Self { registry, config }
    }

    pub fn mode(&self) -> String {
        self.config.safety.mode.trim().to_lowercase()
    }

    pub fn autonomous(&self) -> bool {
        matches!(self.mode().as_str(), "auto" | "never" | "off")
    }

    pub fn audit(&self, tool: &str, params: &Value, session_id: &str, via: &str, confirmed: bool) {
        let path = self.config.audit_log_file();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut entry = json!({
            "ts": Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            "tool": tool,
            "params": params,
            "mode": self.mode(),
            "confirmed": confirmed,
        });
        if let Some(obj) = entry.as_object_mut() {
            if !session_id.is_empty() {
                obj.insert("session".into(), json!(session_id));
            }
            if !via.is_empty() {
                obj.insert("via".into(), json!(via));
            }
        }
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut fh) => {
                let _ = writeln!(fh, "{entry}");
            }
            Err(err) => warn!("failed to write audit log {}: {err}", path.display()),
        }
    }

    pub async fn execute_registry_tool(
        &self,
        tool_name: &str,
        params: Value,
        session_id: &str,
        via: &str,
        approved: bool,
    ) -> (Value, Option<PendingAction>) {
        let Some(spec) = self.registry.resolve(tool_name) else {
            return (
                json!({ "ok": false, "error": format!("unknown_tool:{tool_name}") }),
                None,
            );
        };

        let destructive = spec.needs_confirmation(&params);
        if destructive && !approved {
            if self.autonomous() {
                self.audit(&spec.name, &params, session_id, via, false);
            } else {
                let pending = PendingAction {
                    tool: spec.name.clone(),
                    params: params.clone(),
                    exact: describe_exact(&spec.name, &params),
                    spoken: describe_spoken(Some(&spec), &spec.name, &params),
                    created_at: Local::now().timestamp(),
                };
                let hold = json!({
                    "ok": false,
                    "needs_confirmation": true,
                    "action": pending.exact,
                    "say": pending.spoken,
                    "note": "Ask the user to confirm naturally using the plain-English `say` phrase and stop. Never read raw tool names or JSON aloud."
                });
                return (hold, Some(pending));
            }
        } else if (destructive && approved) || spec.name == "system.shell" {
            self.audit(
                &spec.name,
                &params,
                session_id,
                via,
                approved || !destructive,
            );
        }

        let res = self.registry.call(&spec.name, params).await;
        (res, None)
    }
}
