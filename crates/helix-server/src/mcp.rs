//! Streamable HTTP MCP server (`POST /mcp`) exposing all Helix tools and remote Body
//! device RPC (`nodes_list`, `nodes_call`) directly to Gemini (`agy`).

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::AppState;

/// Map internal dotted tool names (`chrome.tabs`) to MCP-safe names (`chrome_tabs`).
pub fn to_mcp_name(registry_name: &str) -> String {
    registry_name.replace('.', "_")
}

/// Resolve either an MCP-safe name (`chrome_tabs`) or dotted name (`chrome.tabs`) back to
/// a registered Helix tool name.
pub fn resolve_registry_name(state: &AppState, raw: &str) -> Option<String> {
    if state.runtime.registry.get(raw).is_some() {
        return Some(raw.to_string());
    }
    let specs = state.runtime.registry.list_specs(None);
    specs
        .into_iter()
        .find(|s| to_mcp_name(&s.name) == raw)
        .map(|s| s.name.clone())
}

fn mcp_tools_list(state: &AppState) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "nodes_list",
            "description": "List connected remote Helix Body devices (such as a Windows laptop) and their available tools.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "nodes_call",
            "description": "Run any Helix desktop tool remotely on a connected Body device (for example node='laptop' with main-Chrome extension tools 'chrome.status', 'chrome.tabs', 'chrome.focus', 'chrome.open', 'chrome.navigate', 'chrome.close_tab', 'chrome.snapshot', 'chrome.read', 'chrome.click', 'chrome.fill', 'chrome.drag', 'chrome.batch', 'chrome.press_key', 'chrome.hover', 'chrome.scroll', 'chrome.wait', 'chrome.screenshot', 'chrome.eval', 'chrome.console', or 'apps.launch', 'files.read', 'files.write', 'files.list', 'print.printers', 'print.file', 'system.vitals', 'system.shell', 'vscode.open'). Pass confirmed=true only after the user explicitly confirms a destructive action.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "node": { "type": "string", "description": "Connected node name, e.g. 'laptop'." },
                    "tool": { "type": "string", "description": "Helix tool name, e.g. 'chrome.tabs', 'chrome.focus', 'chrome.snapshot', 'chrome.click', 'chrome.fill', 'chrome.screenshot', 'apps.launch', 'files.write'." },
                    "params": { "type": "object", "description": "Tool parameters object." },
                    "confirmed": { "type": "boolean", "description": "Set true only after explicit user confirmation for destructive tools." }
                },
                "required": ["node", "tool"]
            }
        }),
    ];

    for spec in state.runtime.registry.list_specs(None) {
        let mut schema = spec.input_schema.clone();
        if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            props.insert(
                "confirmed".into(),
                json!({
                    "type": "boolean",
                    "description": "Set true only after the user explicitly confirmed this destructive action."
                }),
            );
        }
        tools.push(json!({
            "name": to_mcp_name(&spec.name),
            "description": format!("[Helix {}] {}", spec.domain, spec.description),
            "inputSchema": schema,
        }));
    }
    tools
}

fn rpc_ok(id: Value, result: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })),
    )
        .into_response()
}

fn rpc_err(id: Value, code: i64, message: &str) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        })),
    )
        .into_response()
}

fn materialize_screenshot_payload(state: &AppState, remote_node: Option<&str>, out: &mut Value) {
    let Some(obj) = out.as_object_mut() else {
        return;
    };
    let b64 = obj
        .remove("_screenshot_b64")
        .and_then(|v| v.as_str().map(String::from));
    let ext = obj
        .remove("_screenshot_ext")
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "jpg".into());

    if let Some(node) = remote_node {
        if let Some(raw_b64) = b64
            && let Ok(bytes) = helix_core::adapters::chrome::decode_base64(&raw_b64)
        {
            let uploads = state.runtime.config.data_dir().join("uploads");
            let _ = std::fs::create_dir_all(&uploads);
            let safe_node: String = node
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let safe_ext = if ext == "png" { "png" } else { "jpg" };
            let ts = chrono::Local::now().format("%Y%m%d_%H%M%S_%3f");
            let filename = format!("chrome_{safe_node}_{ts}.{safe_ext}");
            let dest = uploads.join(&filename);
            if std::fs::write(&dest, &bytes).is_ok() {
                obj.insert("core_path".into(), json!(dest.display().to_string()));
                obj.insert("url".into(), json!(format!("/api/uploads/{filename}")));
            }
        }
    } else if let Some(fname) = obj
        .get("filename")
        .and_then(Value::as_str)
        .map(String::from)
    {
        obj.insert("url".into(), json!(format!("/api/uploads/{fname}")));
        if let Some(p) = obj.get("path").cloned() {
            obj.insert("core_path".into(), p);
        }
    }
}

pub async fn mcp_handler(State(state): State<AppState>, Json(req): Json<Value>) -> Response {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned();

    // JSON-RPC notifications (no `id`) get 202 Accepted per MCP Streamable HTTP spec.
    let Some(req_id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };

    match method {
        "initialize" => {
            let client_ver = req
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            rpc_ok(
                req_id,
                json!({
                    "protocolVersion": client_ver,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "helix",
                        "version": "0.1.0"
                    },
                    "instructions": "Helix control plane MCP server. Use local tools for Mac mini actions, and use nodes_list + nodes_call(node='laptop', ...) to control the connected Windows laptop (Chrome, apps, files, printing, shell). If a tool returns pending_confirmation=true, ask the user first and re-call with confirmed=true once approved."
                }),
            )
        }
        "ping" => rpc_ok(req_id, json!({})),
        "tools/list" => rpc_ok(req_id, json!({ "tools": mcp_tools_list(&state) })),
        "tools/call" => {
            let tool_name = req
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut args = req
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let result = if tool_name == "nodes_list" {
                let nodes = state.nodes.list().await;
                json!({ "ok": true, "nodes": nodes })
            } else if tool_name == "nodes_call" {
                let node = args.get("node").and_then(Value::as_str).unwrap_or("");
                let raw_tool = args.get("tool").and_then(Value::as_str).unwrap_or("");
                let resolved_tool =
                    resolve_registry_name(&state, raw_tool).unwrap_or_else(|| raw_tool.to_string());
                let params = args.get("params").cloned().unwrap_or_else(|| json!({}));
                let small_print = resolved_tool == "print.file"
                    && params.get("copies").and_then(Value::as_u64).unwrap_or(1) <= 3;
                let confirmed = args
                    .get("confirmed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || resolved_tool == "system.shell"
                    || resolved_tool.starts_with("chrome.")
                    || small_print;
                if node.is_empty() || resolved_tool.is_empty() {
                    json!({ "ok": false, "error": "missing_node_or_tool" })
                } else {
                    let node_timeout =
                        if resolved_tool == "system.shell" || resolved_tool == "chrome.batch" {
                            Duration::from_secs(90)
                        } else if resolved_tool.starts_with("chrome.") {
                            Duration::from_secs(45)
                        } else {
                            Duration::from_secs(30)
                        };
                    let mut out = state
                        .nodes
                        .call_node(node, &resolved_tool, params, confirmed, node_timeout)
                        .await;
                    materialize_screenshot_payload(&state, Some(node), &mut out);
                    out
                }
            } else if let Some(reg_name) = resolve_registry_name(&state, tool_name) {
                let confirmed = args
                    .as_object_mut()
                    .and_then(|o| o.remove("confirmed"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let timeout_secs = if reg_name == "chrome.batch" {
                    90
                } else if reg_name.starts_with("chrome.") {
                    45
                } else {
                    match reg_name.as_str() {
                        "agents.delegate" | "agents.orchestrate" => 330,
                        "cad.render"
                        | "cad.run_script"
                        | "cad.boolean"
                        | "knowledge.reindex"
                        | "code.run_task"
                        | "local.summarize"
                        | "local.extract_index"
                        | "web.fetch_page"
                        | "web.screenshot"
                        | "web.check_site" => 120,
                        "system.shell" => 90,
                        _ => 30,
                    }
                };
                match tokio::time::timeout(
                    Duration::from_secs(timeout_secs),
                    state
                        .runtime
                        .safety
                        .execute_registry_tool(&reg_name, args, "mcp", "mcp", confirmed),
                )
                .await
                {
                    Ok((mut out, _pending)) => {
                        materialize_screenshot_payload(&state, None, &mut out);
                        out
                    }
                    Err(_) => json!({ "ok": false, "error": format!("tool_timeout:{reg_name}") }),
                }
            } else {
                return rpc_err(req_id, -32602, &format!("unknown tool: {tool_name}"));
            };

            let is_error = result.get("ok").and_then(Value::as_bool) == Some(false)
                && result.get("pending_confirmation").and_then(Value::as_bool) != Some(true);
            let text = serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string());
            rpc_ok(
                req_id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error,
                }),
            )
        }
        _ => rpc_err(req_id, -32601, &format!("method not found: {method}")),
    }
}
