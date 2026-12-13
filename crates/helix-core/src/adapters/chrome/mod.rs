//! Native Rust Chrome DevTools Protocol (CDP) adapter (`browser_chrome` domain).
//!
//! Connects to Chrome via `DevToolsActivePort` (`chrome://inspect/#remote-debugging`)
//! or HTTP `/json/version` fallback, maintaining one persistent multiplexed browser
//! WebSocket so Chrome's remote debugging prompt is only approved once per session.

pub mod bridge;
mod cdp;
mod dom;

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::process::Command;

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

pub use bridge::extension_bridge;
pub use cdp::decode_base64;

use cdp::{
    CDP_CMD_TIMEOUT, CDP_HTTP_PORT, cdp, discover_cdp_candidates, dispatch_key_press,
    dispatch_mouse_click, eval_in_target, find_chrome_binary, is_chrome_process_running,
    list_page_tabs, resolve_target,
};
#[cfg(test)]
use cdp::{TabInfo, parse_devtools_active_port, pick_tab_from_list};
use dom::{build_locate_element_script, build_snapshot_script};

fn target_selector_schema_props() -> Value {
    json!({
        "target_id": { "type": "string", "description": "Optional CDP target_id from chrome.tabs. Omit to use the active tab." },
        "tab": { "type": "integer", "description": "Optional 0-based tab index from chrome.tabs." },
        "url_contains": { "type": "string", "description": "Optional case-insensitive substring of the tab URL (e.g. 'github')." },
        "title_contains": { "type": "string", "description": "Optional case-insensitive substring of the tab title." }
    })
}

fn merge_props(extra: Value) -> Value {
    let mut base = target_selector_schema_props();
    if let (Some(bo), Some(eo)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in eo {
            bo.insert(k.clone(), v.clone());
        }
    }
    base
}

async fn try_extension(action: &str, params: &Value, timeout: Duration) -> Option<Value> {
    let bridge = extension_bridge();
    if !bridge.is_connected() {
        return None;
    }
    match bridge.call(action, params.clone(), timeout).await {
        Ok(val) => Some(val),
        Err(e) if e == "chrome_extension_disconnected" => None,
        Err(e) => Some(json!({ "ok": false, "error": e })),
    }
}

// Tool Registration

pub fn register_chrome_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // 1. chrome.status (passive unless already attached; never spawns a fake Chrome)
    registry.register(ToolSpec {
        name: "chrome.status".into(),
        domain: "browser_chrome".into(),
        description: "Check main Chrome remote debugging readiness and live persistent CDP connection status.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                if extension_bridge().is_connected() {
                    let ver = extension_bridge().version().await;
                    let tabs_res = try_extension("tabs", &json!({}), Duration::from_secs(4)).await;
                    let tab_count = tabs_res
                        .as_ref()
                        .and_then(|v| v.get("tab_count").and_then(Value::as_u64))
                        .unwrap_or(0);
                    return json!({
                        "ok": true,
                        "running": true,
                        "connected": true,
                        "transport": "chrome_extension",
                        "source": "helix_chrome_extension",
                        "extension_version": ver,
                        "tab_count": tab_count,
                    });
                }

                if let Some(sess) = cdp().current_alive().await {
                    let tabs = list_page_tabs().await.unwrap_or_default();
                    let active = cdp().get_active_target().await;
                    return json!({
                        "ok": true,
                        "running": true,
                        "connected": true,
                        "source": sess.source,
                        "port": sess.port,
                        "tab_count": tabs.len(),
                        "active_target_id": active,
                    });
                }

                let candidates = discover_cdp_candidates().await;
                let proc_running = is_chrome_process_running();
                if let Some(first) = candidates.first() {
                    json!({
                        "ok": true,
                        "running": proc_running || first.source == "cdp_http_9222",
                        "connected": false,
                        "remote_debugging_ready": true,
                        "chrome_process_running": proc_running,
                        "source": first.source,
                        "port": first.port,
                        "hint": "Main Chrome remote debugging is ready. Call chrome.tabs or chrome.focus to attach once (click Allow in Chrome if prompted)."
                    })
                } else {
                    json!({
                        "ok": true,
                        "running": false,
                        "connected": false,
                        "remote_debugging_ready": false,
                        "chrome_process_running": proc_running,
                        "hint": "Open chrome://inspect/#remote-debugging in Chrome and check Enable remote debugging."
                    })
                }
            })
        }),
    });

    // 2. chrome.tabs
    registry.register(ToolSpec {
        name: "chrome.tabs".into(),
        domain: "browser_chrome".into(),
        description: "List all open tabs in the user's main Chrome browser (index, target_id, title, url, active).".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("tabs", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                match list_page_tabs().await {
                    Ok(tabs) => {
                        let active = cdp().get_active_target().await;
                        let list: Vec<Value> = tabs
                            .into_iter()
                            .enumerate()
                            .map(|(i, t)| {
                                json!({
                                    "index": i,
                                    "target_id": t.target_id,
                                    "title": t.title,
                                    "url": t.url,
                                    "active": active.as_deref() == Some(t.target_id.as_str()),
                                })
                            })
                            .collect();
                        json!({ "ok": true, "tab_count": list.len(), "tabs": list })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 3. chrome.focus
    registry.register(ToolSpec {
        name: "chrome.focus".into(),
        domain: "browser_chrome".into(),
        description: "Bring a Chrome tab to the foreground and set it as Helix's active browser target (by target_id, tab index, url_contains, or title_contains).".into(),
        input_schema: json!({
            "type": "object",
            "properties": target_selector_schema_props()
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("focus", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                if let Err(e) = cdp()
                    .call_browser(
                        "Target.activateTarget",
                        json!({ "targetId": tab.target_id }),
                        CDP_CMD_TIMEOUT,
                    )
                    .await
                {
                    return json!({ "ok": false, "error": e });
                }
                let _ = cdp()
                    .call_target(&tab.target_id, "Page.bringToFront", json!({}), Duration::from_secs(5))
                    .await;
                json!({
                    "ok": true,
                    "target_id": tab.target_id,
                    "title": tab.title,
                    "url": tab.url,
                })
            })
        }),
    });

    // 4. chrome.open
    registry.register(ToolSpec {
        name: "chrome.open".into(),
        domain: "browser_chrome".into(),
        description: "Open a URL in a new foreground tab in the user's main Chrome browser and set it as active.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "Full URL to open (e.g. 'https://...')." },
                "wait_ms": { "type": "integer", "description": "Optional brief wait after open (default 1200, max 8000)." }
            },
            "required": ["url"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("open", &params, Duration::from_secs(20)).await {
                    return res;
                }
                let raw_url = params.get("url").and_then(Value::as_str).unwrap_or("").trim();
                if raw_url.is_empty() {
                    return json!({ "ok": false, "error": "missing_url" });
                }
                let url = if raw_url.contains("://") {
                    raw_url.to_string()
                } else {
                    format!("https://{raw_url}")
                };
                let created = match cdp()
                    .call_browser("Target.createTarget", json!({ "url": url }), CDP_CMD_TIMEOUT)
                    .await
                {
                    Ok(v) => v,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let target_id = created
                    .get("targetId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if target_id.is_empty() {
                    return json!({ "ok": false, "error": "create_target_missing_id" });
                }
                let _ = cdp()
                    .call_browser(
                        "Target.activateTarget",
                        json!({ "targetId": target_id }),
                        Duration::from_secs(5),
                    )
                    .await;
                cdp().set_active_target(target_id.clone()).await;

                let wait_ms = params
                    .get("wait_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(1200)
                    .min(8000);
                if wait_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                }
                let title = eval_in_target(&target_id, "document.title || ''")
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
                let final_url = eval_in_target(&target_id, "location.href || ''")
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or(url);
                json!({
                    "ok": true,
                    "target_id": target_id,
                    "title": title,
                    "url": final_url,
                })
            })
        }),
    });

    // 5. chrome.close_tab
    registry.register(ToolSpec {
        name: "chrome.close_tab".into(),
        domain: "browser_chrome".into(),
        description: "Close a specific Chrome tab by target_id, tab index, url_contains, or title_contains.".into(),
        input_schema: json!({
            "type": "object",
            "properties": target_selector_schema_props()
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("close_tab", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                match cdp()
                    .call_browser(
                        "Target.closeTarget",
                        json!({ "targetId": tab.target_id }),
                        CDP_CMD_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => {
                        cdp().clear_active_if(&tab.target_id).await;
                        json!({ "ok": true, "closed_target_id": tab.target_id, "title": tab.title, "url": tab.url })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 6. chrome.navigate
    registry.register(ToolSpec {
        name: "chrome.navigate".into(),
        domain: "browser_chrome".into(),
        description: "Navigate the active (or specified) Chrome tab to a URL, or run back/forward/reload.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "url": { "type": "string", "description": "Destination URL to navigate to." },
                "action": { "type": "string", "enum": ["back", "forward", "reload"], "description": "Optional history/reload action instead of url." }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("navigate", &params, Duration::from_secs(20)).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let action = params.get("action").and_then(Value::as_str).unwrap_or("");
                let raw_url = params.get("url").and_then(Value::as_str).unwrap_or("").trim();

                match action {
                    "back" => {
                        if let Err(e) = eval_in_target(&tab.target_id, "history.back(); true").await {
                            return json!({ "ok": false, "error": e });
                        }
                    }
                    "forward" => {
                        if let Err(e) = eval_in_target(&tab.target_id, "history.forward(); true").await {
                            return json!({ "ok": false, "error": e });
                        }
                    }
                    "reload" => {
                        if let Err(e) = cdp()
                            .call_target(&tab.target_id, "Page.reload", json!({}), CDP_CMD_TIMEOUT)
                            .await
                        {
                            return json!({ "ok": false, "error": e });
                        }
                    }
                    _ => {
                        if raw_url.is_empty() {
                            return json!({ "ok": false, "error": "missing_url_or_action" });
                        }
                        let url = if raw_url.contains("://") {
                            raw_url.to_string()
                        } else {
                            format!("https://{raw_url}")
                        };
                        if let Err(e) = cdp()
                            .call_target(
                                &tab.target_id,
                                "Page.navigate",
                                json!({ "url": url }),
                                CDP_CMD_TIMEOUT,
                            )
                            .await
                        {
                            return json!({ "ok": false, "error": e });
                        }
                    }
                }

                // Wait briefly for readyState complete (up to 6s).
                let deadline = Instant::now() + Duration::from_secs(6);
                tokio::time::sleep(Duration::from_millis(350)).await;
                while Instant::now() < deadline {
                    if let Ok(state) = eval_in_target(&tab.target_id, "document.readyState").await
                        && state.as_str() == Some("complete")
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }

                let meta = eval_in_target(
                    &tab.target_id,
                    "({ title: document.title || '', url: location.href || '' })",
                )
                .await
                .unwrap_or_else(|_| json!({ "title": tab.title, "url": tab.url }));
                json!({
                    "ok": true,
                    "target_id": tab.target_id,
                    "title": meta["title"],
                    "url": meta["url"],
                })
            })
        }),
    });

    // 7. chrome.snapshot
    registry.register(ToolSpec {
        name: "chrome.snapshot".into(),
        domain: "browser_chrome".into(),
        description: "Capture a structured interactive DOM snapshot of the active Chrome tab (numbered uid elements like h1, h2 for chrome.click/chrome.fill, shadow DOM and same-origin iframe support, scroll position, and visible text excerpt).".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "filter": { "type": "string", "description": "Optional case-insensitive filter string to narrow elements on dense apps." },
                "viewport_only": { "type": "boolean", "description": "If true, only list elements currently inside the visible viewport." },
                "max_elements": { "type": "integer", "description": "Max interactive elements to return (default 180, max 400)." },
                "text_chars": { "type": "integer", "description": "Max visible text excerpt chars (default 3500, max 16000)." }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("snapshot", &params, Duration::from_secs(20)).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let filter = params.get("filter").and_then(Value::as_str).unwrap_or("");
                let viewport_only = params
                    .get("viewport_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let max_elements = params
                    .get("max_elements")
                    .and_then(Value::as_u64)
                    .unwrap_or(180)
                    .clamp(10, 400) as usize;
                let text_chars = params
                    .get("text_chars")
                    .and_then(Value::as_u64)
                    .unwrap_or(3500)
                    .clamp(500, 16000) as usize;

                let script = build_snapshot_script(filter, viewport_only, max_elements, text_chars);
                match eval_in_target(&tab.target_id, &script).await {
                    Ok(mut val) => {
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("ok".into(), json!(true));
                            obj.insert("target_id".into(), json!(tab.target_id));
                        }
                        val
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 8. chrome.read
    registry.register(ToolSpec {
        name: "chrome.read".into(),
        domain: "browser_chrome".into(),
        description: "Read clean visible text (including same-origin iframes) from the active or specified Chrome tab.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "max_chars": { "type": "integer", "description": "Max characters to return (default 16000, max 40000)." }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("read", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let max_chars = params
                    .get("max_chars")
                    .and_then(Value::as_u64)
                    .unwrap_or(16000)
                    .clamp(500, 40000);
                let script = format!(
                    r#"(function() {{
  const parts = [];
  function collect(doc) {{
    if (!doc || !doc.body) return;
    const t = (doc.body.innerText || '').trim();
    if (t) parts.push(t);
    const frames = doc.querySelectorAll('iframe');
    for (let i = 0; i < frames.length; i++) {{
      try {{ if (frames[i].contentDocument) collect(frames[i].contentDocument); }} catch (_) {{}}
    }}
  }}
  collect(document);
  return {{ title: document.title || '', url: location.href || '', text: parts.join('\n\n').slice(0, {max_chars}) }};
}})()"#
                );
                match eval_in_target(&tab.target_id, &script).await {
                    Ok(val) => json!({
                        "ok": true,
                        "target_id": tab.target_id,
                        "title": val["title"],
                        "url": val["url"],
                        "text": val["text"],
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 9. chrome.click
    registry.register(ToolSpec {
        name: "chrome.click".into(),
        domain: "browser_chrome".into(),
        description: "Click an element in Chrome using real trusted mouse events by uid (from chrome.snapshot), CSS selector, visible text, or (x, y) viewport coordinates.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "uid": { "type": "string", "description": "Element uid from chrome.snapshot (e.g. 'h12')." },
                "selector": { "type": "string", "description": "CSS selector to click." },
                "text": { "type": "string", "description": "Visible button/link/control text to match." },
                "x": { "type": "number", "description": "Direct viewport X coordinate." },
                "y": { "type": "number", "description": "Direct viewport Y coordinate." },
                "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button (default 'left')." },
                "double_click": { "type": "boolean", "description": "If true, perform a double-click." }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("click", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let button = params.get("button").and_then(Value::as_str).unwrap_or("left");
                let double_click = params
                    .get("double_click")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let (x, y, info) = if let (Some(px), Some(py)) = (
                    params.get("x").and_then(Value::as_f64),
                    params.get("y").and_then(Value::as_f64),
                ) {
                    (px, py, json!({ "x": px, "y": py }))
                } else {
                    let uid = params.get("uid").and_then(Value::as_str);
                    let selector = params.get("selector").and_then(Value::as_str);
                    let text = params.get("text").and_then(Value::as_str);
                    if uid.is_none() && selector.is_none() && text.is_none() {
                        return json!({ "ok": false, "error": "missing_click_target: provide uid, selector, text, or x+y" });
                    }
                    let script = build_locate_element_script(uid, selector, text, false);
                    let loc = match eval_in_target(&tab.target_id, &script).await {
                        Ok(v) => v,
                        Err(e) => return json!({ "ok": false, "error": e }),
                    };
                    if loc.get("ok").and_then(Value::as_bool) != Some(true) {
                        return json!({
                            "ok": false,
                            "error": loc.get("error").and_then(Value::as_str).unwrap_or("element_not_found")
                        });
                    }
                    let cx = loc.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let cy = loc.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    (cx, cy, loc)
                };

                if let Err(e) = dispatch_mouse_click(&tab.target_id, x, y, button, double_click).await {
                    return json!({ "ok": false, "error": e });
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                let meta = eval_in_target(
                    &tab.target_id,
                    "({ title: document.title || '', url: location.href || '' })",
                )
                .await
                .unwrap_or_else(|_| json!({ "title": tab.title, "url": tab.url }));
                json!({
                    "ok": true,
                    "target_id": tab.target_id,
                    "clicked": info,
                    "title": meta["title"],
                    "url": meta["url"],
                })
            })
        }),
    });

    // 10. chrome.fill
    registry.register(ToolSpec {
        name: "chrome.fill".into(),
        domain: "browser_chrome".into(),
        description: "Focus and fill an input, textarea, select dropdown, or contenteditable editor by uid, selector, or label (or the currently focused element) using real trusted CDP text insertion.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "uid": { "type": "string", "description": "Element uid from chrome.snapshot." },
                "selector": { "type": "string", "description": "CSS selector for the field." },
                "label": { "type": "string", "description": "Visible label or placeholder text of the field." },
                "text": { "type": "string", "description": "Text or select option value/label to enter." },
                "clear": { "type": "boolean", "description": "Clear existing content before typing (default true)." },
                "submit": { "type": "boolean", "description": "Press Enter after typing (default false)." }
            })),
            "required": ["text"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("fill", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let text = params.get("text").and_then(Value::as_str).unwrap_or("");
                let clear = params.get("clear").and_then(Value::as_bool).unwrap_or(true);
                let submit = params.get("submit").and_then(Value::as_bool).unwrap_or(false);
                let uid = params.get("uid").and_then(Value::as_str);
                let selector = params.get("selector").and_then(Value::as_str);
                let label = params.get("label").and_then(Value::as_str);

                let script = build_locate_element_script(uid, selector, label, true);
                let loc = match eval_in_target(&tab.target_id, &script).await {
                    Ok(v) => v,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                if loc.get("ok").and_then(Value::as_bool) != Some(true) {
                    return json!({
                        "ok": false,
                        "error": loc.get("error").and_then(Value::as_str).unwrap_or("input_not_found")
                    });
                }

                let tag = loc.get("tag").and_then(Value::as_str).unwrap_or("");
                let found_uid = loc.get("uid").and_then(Value::as_str).unwrap_or("");

                // Handle <select> dropdowns natively with framework-safe input+change events.
                if tag == "select" {
                    let text_js = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
                    let uid_js = serde_json::to_string(uid.unwrap_or(found_uid)).unwrap_or_else(|_| "\"\"".into());
                    let sel_js = serde_json::to_string(selector.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
                    let select_script = format!(
                        r#"(function() {{
  const want = {text_js};
  const wantLower = want.toLowerCase();
  const uid = {uid_js};
  const sel = {sel_js};
  let el = (uid && window.__helixElements && window.__helixElements[uid]) ? window.__helixElements[uid].el : null;
  if (!el && sel) el = document.querySelector(sel);
  if (!el) return {{ ok: false, error: 'select_not_found' }};
  const opts = Array.from(el.options || []);
  let pick = opts.find(o => o.value === want || (o.text || '').trim() === want)
    || opts.find(o => o.value.toLowerCase() === wantLower || (o.text || '').trim().toLowerCase() === wantLower)
    || opts.find(o => (o.text || '').toLowerCase().includes(wantLower));
  if (!pick) return {{ ok: false, error: 'option_not_found', options: opts.map(o => o.text) }};
  el.value = pick.value;
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ ok: true, value: pick.value, text: pick.text }};
}})()"#
                    );
                    return match eval_in_target(&tab.target_id, &select_script).await {
                        Ok(v) => v,
                        Err(e) => json!({ "ok": false, "error": e }),
                    };
                }

                let cx = loc.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                let cy = loc.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                tokio::time::sleep(Duration::from_millis(35)).await;
                if let Err(e) = dispatch_mouse_click(&tab.target_id, cx, cy, "left", false).await {
                    return json!({ "ok": false, "error": e });
                }
                tokio::time::sleep(Duration::from_millis(60)).await;

                if clear {
                    let use_meta = cfg!(target_os = "macos");
                    let _ = dispatch_key_press(&tab.target_id, "a", !use_meta, false, false, use_meta).await;
                    let _ = dispatch_key_press(&tab.target_id, "Backspace", false, false, false, false).await;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }

                if !text.is_empty()
                    && let Err(e) = cdp()
                        .call_target(
                            &tab.target_id,
                            "Input.insertText",
                            json!({ "text": text }),
                            CDP_CMD_TIMEOUT,
                        )
                        .await
                {
                    return json!({ "ok": false, "error": e });
                }

                if submit {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let _ = dispatch_key_press(&tab.target_id, "Enter", false, false, false, false).await;
                }

                json!({
                    "ok": true,
                    "target_id": tab.target_id,
                    "filled": {
                        "tag": tag,
                        "uid": found_uid,
                        "chars": text.chars().count(),
                        "cleared": clear,
                        "submitted": submit,
                    }
                })
            })
        }),
    });

    // 11. chrome.press_key
    registry.register(ToolSpec {
        name: "chrome.press_key".into(),
        domain: "browser_chrome".into(),
        description: "Send a real keyboard press (Enter, Tab, Escape, Backspace, Delete, ArrowUp/Down/Left/Right, or character with ctrl/shift/alt/meta) to the active Chrome tab.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "key": { "type": "string", "description": "Key name (e.g. 'Enter', 'Tab', 'Escape', 'Backspace', 'ArrowDown', 's')." },
                "ctrl": { "type": "boolean" },
                "shift": { "type": "boolean" },
                "alt": { "type": "boolean" },
                "meta": { "type": "boolean" }
            })),
            "required": ["key"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("press_key", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let key = params.get("key").and_then(Value::as_str).unwrap_or("").trim();
                if key.is_empty() {
                    return json!({ "ok": false, "error": "missing_key" });
                }
                let ctrl = params.get("ctrl").and_then(Value::as_bool).unwrap_or(false);
                let shift = params.get("shift").and_then(Value::as_bool).unwrap_or(false);
                let alt = params.get("alt").and_then(Value::as_bool).unwrap_or(false);
                let meta = params.get("meta").and_then(Value::as_bool).unwrap_or(false);
                match dispatch_key_press(&tab.target_id, key, ctrl, shift, alt, meta).await {
                    Ok(()) => json!({ "ok": true, "target_id": tab.target_id, "key": key }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 12. chrome.hover
    registry.register(ToolSpec {
        name: "chrome.hover".into(),
        domain: "browser_chrome".into(),
        description: "Move the mouse cursor over an element (uid, selector, text, or x/y) to reveal hover menus or tooltips.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "uid": { "type": "string" },
                "selector": { "type": "string" },
                "text": { "type": "string" },
                "x": { "type": "number" },
                "y": { "type": "number" }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("hover", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let (x, y) = if let (Some(px), Some(py)) = (
                    params.get("x").and_then(Value::as_f64),
                    params.get("y").and_then(Value::as_f64),
                ) {
                    (px, py)
                } else {
                    let script = build_locate_element_script(
                        params.get("uid").and_then(Value::as_str),
                        params.get("selector").and_then(Value::as_str),
                        params.get("text").and_then(Value::as_str),
                        false,
                    );
                    let loc = match eval_in_target(&tab.target_id, &script).await {
                        Ok(v) => v,
                        Err(e) => return json!({ "ok": false, "error": e }),
                    };
                    if loc.get("ok").and_then(Value::as_bool) != Some(true) {
                        return json!({ "ok": false, "error": "element_not_found" });
                    }
                    (
                        loc.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                        loc.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                    )
                };
                match cdp()
                    .call_target(
                        &tab.target_id,
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseMoved", "x": x, "y": y }),
                        CDP_CMD_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => json!({ "ok": true, "target_id": tab.target_id, "x": x, "y": y }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 13. chrome.scroll
    registry.register(ToolSpec {
        name: "chrome.scroll".into(),
        domain: "browser_chrome".into(),
        description: "Scroll the active Chrome page or a specific scrollable container (direction: down/up/top/bottom or dx/dy pixels).".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "direction": { "type": "string", "enum": ["down", "up", "top", "bottom"] },
                "dx": { "type": "integer", "description": "Horizontal scroll delta in pixels." },
                "dy": { "type": "integer", "description": "Vertical scroll delta in pixels (positive = down)." },
                "selector": { "type": "string", "description": "Optional CSS selector of an inner scrollable container." }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("scroll", &params, CDP_CMD_TIMEOUT).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                let dir = params.get("direction").and_then(Value::as_str).unwrap_or("");
                let dx = params.get("dx").and_then(Value::as_i64).unwrap_or(0);
                let dy = params.get("dy").and_then(Value::as_i64).unwrap_or(match dir {
                    "up" => -650,
                    "down" => 650,
                    _ => 0,
                });
                let sel_js = serde_json::to_string(
                    params.get("selector").and_then(Value::as_str).unwrap_or(""),
                )
                .unwrap_or_else(|_| "\"\"".into());
                let dir_js = serde_json::to_string(dir).unwrap_or_else(|_| "\"\"".into());

                let script = format!(
                    r#"(function() {{
  const sel = {sel_js};
  const dir = {dir_js};
  const dx = {dx};
  const dy = {dy};
  const target = sel ? document.querySelector(sel) : null;
  if (target) {{
    if (dir === 'top') target.scrollTop = 0;
    else if (dir === 'bottom') target.scrollTop = target.scrollHeight;
    else target.scrollBy(dx, dy);
    return {{ ok: true, x: Math.round(target.scrollLeft), y: Math.round(target.scrollTop), max_y: Math.max(0, Math.round(target.scrollHeight - target.clientHeight)) }};
  }}
  if (dir === 'top') window.scrollTo(0, 0);
  else if (dir === 'bottom') window.scrollTo(0, document.documentElement.scrollHeight);
  else window.scrollBy(dx, dy);
  return {{
    ok: true,
    x: Math.round(window.scrollX || 0),
    y: Math.round(window.scrollY || 0),
    max_y: Math.max(0, Math.round((document.documentElement.scrollHeight || 0) - (window.innerHeight || 0)))
  }};
}})()"#
                );
                match eval_in_target(&tab.target_id, &script).await {
                    Ok(v) => v,
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 14. chrome.wait
    registry.register(ToolSpec {
        name: "chrome.wait".into(),
        domain: "browser_chrome".into(),
        description: "Wait for visible text, a CSS selector, a URL substring, or a short delay (ms) in the active Chrome tab.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "text": { "type": "string", "description": "Wait until this text appears on the page." },
                "selector": { "type": "string", "description": "Wait until this CSS selector exists." },
                "url_match": { "type": "string", "description": "Wait until location.href contains this string." },
                "ms": { "type": "integer", "description": "Fixed delay in milliseconds (capped at 10000)." },
                "timeout_ms": { "type": "integer", "description": "Max wait timeout for condition (default 8000, max 15000)." }
            }))
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("wait", &params, Duration::from_secs(20)).await {
                    return res;
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                if let Some(ms) = params.get("ms").and_then(Value::as_u64) {
                    let capped = ms.min(10_000);
                    tokio::time::sleep(Duration::from_millis(capped)).await;
                    return json!({ "ok": true, "waited_ms": capped });
                }
                let want_text = params.get("text").and_then(Value::as_str).unwrap_or("").trim();
                let want_sel = params.get("selector").and_then(Value::as_str).unwrap_or("").trim();
                let want_url = params.get("url_match").and_then(Value::as_str).unwrap_or("").trim();
                if want_text.is_empty() && want_sel.is_empty() && want_url.is_empty() {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    return json!({ "ok": true, "waited_ms": 800 });
                }
                let timeout_ms = params
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(8000)
                    .clamp(300, 15_000);

                let text_js = serde_json::to_string(&want_text.to_lowercase()).unwrap_or_else(|_| "\"\"".into());
                let sel_js = serde_json::to_string(want_sel).unwrap_or_else(|_| "\"\"".into());
                let url_js = serde_json::to_string(&want_url.to_lowercase()).unwrap_or_else(|_| "\"\"".into());
                let check_script = format!(
                    r#"(function() {{
  const t = {text_js};
  const s = {sel_js};
  const u = {url_js};
  if (u && !(location.href || '').toLowerCase().includes(u)) return false;
  if (s) {{
    try {{ if (!document.querySelector(s)) return false; }} catch (_) {{ return false; }}
  }}
  if (t && !((document.body ? document.body.innerText : '') || '').toLowerCase().includes(t)) return false;
  return true;
}})()"#
                );

                let started = Instant::now();
                let deadline = started + Duration::from_millis(timeout_ms);
                while Instant::now() < deadline {
                    if let Ok(Value::Bool(true)) = eval_in_target(&tab.target_id, &check_script).await {
                        return json!({
                            "ok": true,
                            "matched": true,
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                        });
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                json!({
                    "ok": false,
                    "error": "wait_timeout",
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                })
            })
        }),
    });

    // 15. chrome.screenshot
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "chrome.screenshot".into(),
            domain: "browser_chrome".into(),
            description: "Capture a visual screenshot of the active Chrome tab so Helix can inspect layouts, diagrams, or modals directly.".into(),
            input_schema: json!({
                "type": "object",
                "properties": merge_props(json!({
                    "full_page": { "type": "boolean", "description": "Capture beyond viewport if true (default false)." },
                    "format": { "type": "string", "enum": ["jpeg", "png"], "description": "Image format (default 'jpeg')." }
                }))
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    if let Some(mut ext_res) =
                        try_extension("screenshot", &params, Duration::from_secs(20)).await
                    {
                        if ext_res.get("ok").and_then(Value::as_bool) != Some(true) {
                            return ext_res;
                        }
                        if let Some(b64) = ext_res
                            .as_object_mut()
                            .and_then(|o| o.remove("data"))
                            .and_then(|v| v.as_str().map(String::from))
                            && let Ok(bytes) = decode_base64(&b64)
                        {
                            let fmt = ext_res
                                .get("format")
                                .and_then(Value::as_str)
                                .unwrap_or("jpeg");
                            let ext = if fmt == "png" { "png" } else { "jpg" };
                            let uploads = cfg.data_dir().join("uploads");
                            let _ = std::fs::create_dir_all(&uploads);
                            let ts = chrono::Local::now().format("%Y%m%d_%H%M%S_%3f");
                            let filename = format!("chrome_{ts}.{ext}");
                            let path = uploads.join(&filename);
                            if let Err(e) = std::fs::write(&path, &bytes) {
                                return json!({ "ok": false, "error": format!("screenshot_write_failed:{e}") });
                            }
                            if let Some(obj) = ext_res.as_object_mut() {
                                obj.insert("path".into(), json!(path.display().to_string()));
                                obj.insert("filename".into(), json!(filename));
                                obj.insert("bytes".into(), json!(bytes.len()));
                                obj.insert("_screenshot_b64".into(), json!(b64));
                                obj.insert("_screenshot_ext".into(), json!(ext));
                            }
                            return ext_res;
                        }
                        return json!({ "ok": false, "error": "screenshot_missing_data" });
                    }
                    let tab = match resolve_target(&params).await {
                        Ok(t) => t,
                        Err(e) => return json!({ "ok": false, "error": e }),
                    };
                    let full_page = params
                        .get("full_page")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let fmt = match params.get("format").and_then(Value::as_str) {
                        Some("png") => "png",
                        _ => "jpeg",
                    };
                    let mut cdp_params = json!({
                        "format": fmt,
                        "captureBeyondViewport": full_page,
                    });
                    if fmt == "jpeg"
                        && let Some(obj) = cdp_params.as_object_mut()
                    {
                        obj.insert("quality".into(), json!(78));
                    }

                    let res = match cdp()
                        .call_target(
                            &tab.target_id,
                            "Page.captureScreenshot",
                            cdp_params,
                            Duration::from_secs(20),
                        )
                        .await
                    {
                        Ok(v) => v,
                        Err(e) => return json!({ "ok": false, "error": e }),
                    };
                    let Some(b64) = res.get("data").and_then(Value::as_str) else {
                        return json!({ "ok": false, "error": "screenshot_missing_data" });
                    };
                    let bytes = match decode_base64(b64) {
                        Ok(b) => b,
                        Err(e) => return json!({ "ok": false, "error": e }),
                    };

                    let ext = if fmt == "png" { "png" } else { "jpg" };
                    let uploads = cfg.data_dir().join("uploads");
                    let _ = std::fs::create_dir_all(&uploads);
                    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S_%3f");
                    let filename = format!("chrome_{ts}.{ext}");
                    let path = uploads.join(&filename);
                    if let Err(e) = std::fs::write(&path, &bytes) {
                        return json!({ "ok": false, "error": format!("screenshot_write_failed:{e}") });
                    }

                    json!({
                        "ok": true,
                        "target_id": tab.target_id,
                        "title": tab.title,
                        "url": tab.url,
                        "path": path.display().to_string(),
                        "filename": filename,
                        "bytes": bytes.len(),
                        "format": fmt,
                        "_screenshot_b64": b64,
                        "_screenshot_ext": ext,
                    })
                })
            }),
        });
    }

    // 16. chrome.eval (seamless non-destructive execution on main Chrome)
    registry.register(ToolSpec {
        name: "chrome.eval".into(),
        domain: "browser_chrome".into(),
        description: "Run JavaScript (with awaitPromise and userGesture) inside the active or specified Chrome tab.".into(),
        input_schema: json!({
            "type": "object",
            "properties": merge_props(json!({
                "expression": { "type": "string", "description": "JavaScript expression or IIFE to evaluate." }
            })),
            "required": ["expression"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                if let Some(res) = try_extension("eval", &params, Duration::from_secs(20)).await {
                    return res;
                }
                let expr = params.get("expression").and_then(Value::as_str).unwrap_or("");
                if expr.trim().is_empty() {
                    return json!({ "ok": false, "error": "missing_expression" });
                }
                let tab = match resolve_target(&params).await {
                    Ok(t) => t,
                    Err(e) => return json!({ "ok": false, "error": e }),
                };
                match eval_in_target(&tab.target_id, expr).await {
                    Ok(val) => json!({
                        "ok": true,
                        "target_id": tab.target_id,
                        "value": val,
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // 17. chrome.launch (fallback only; refuses to open a blank profile if main Chrome is ready)
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "chrome.launch".into(),
            domain: "browser_chrome".into(),
            description: "Fallback only: launch a dedicated Chrome instance with remote debugging if no debuggable Chrome is currently running. Never needed when main Chrome already has remote debugging enabled.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    if extension_bridge().is_connected() {
                        return json!({
                            "ok": true,
                            "already_running": true,
                            "source": "helix_chrome_extension",
                            "hint": "Helix Chrome Extension is already connected to your main Chrome. Use chrome.tabs or chrome.open instead."
                        });
                    }
                    if cdp().current_alive().await.is_some() {
                        return json!({
                            "ok": true,
                            "already_running": true,
                            "source": "persistent_session",
                            "hint": "Already attached to main Chrome. Use chrome.tabs or chrome.open instead."
                        });
                    }
                    let candidates = discover_cdp_candidates().await;
                    if let Some(first) = candidates.first() {
                        return json!({
                            "ok": true,
                            "already_running": true,
                            "source": first.source,
                            "port": first.port,
                            "hint": "Main Chrome already has remote debugging enabled. Do not launch a blank window; call chrome.tabs or chrome.focus instead."
                        });
                    }
                    if is_chrome_process_running() {
                        return json!({
                            "ok": false,
                            "error": "main_chrome_running_without_remote_debugging",
                            "hint": "Main Chrome is open without remote debugging. Ask the user to load the Helix Chrome extension or enable remote debugging at chrome://inspect/#remote-debugging."
                        });
                    }
                    let Some(bin) = find_chrome_binary() else {
                        return json!({ "ok": false, "error": "chrome_binary_not_found" });
                    };
                    let profile = cfg.data_dir().join("chrome_profile");
                    let _ = std::fs::create_dir_all(&profile);
                    let res = Command::new(&bin)
                        .args([
                            &format!("--remote-debugging-port={CDP_HTTP_PORT}"),
                            &format!("--user-data-dir={}", profile.display()),
                            "--no-first-run",
                        ])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                    match res {
                        Ok(_) => json!({
                            "ok": true,
                            "launched": true,
                            "port": CDP_HTTP_PORT,
                            "profile": profile.display().to_string(),
                        }),
                        Err(e) => json!({ "ok": false, "error": format!("chrome_launch_failed:{e}") }),
                    }
                })
            }),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devtools_active_port() {
        let raw = "9222\r\n/devtools/browser/6f8bfd93-b1f5-4c0a-ad34-5a4d05e5953f\r\n";
        let (port, url) = parse_devtools_active_port(raw).expect("should parse");
        assert_eq!(port, 9222);
        assert_eq!(
            url,
            "ws://127.0.0.1:9222/devtools/browser/6f8bfd93-b1f5-4c0a-ad34-5a4d05e5953f"
        );
        assert!(parse_devtools_active_port("0\n/devtools/browser/abc").is_none());
        assert!(parse_devtools_active_port("9222\ninvalid").is_none());
    }

    #[test]
    fn picks_tabs_by_filters_and_active_memory() {
        let tabs = vec![
            TabInfo {
                target_id: "t0".into(),
                title: "Settings".into(),
                url: "chrome://inspect/#remote-debugging".into(),
            },
            TabInfo {
                target_id: "t1".into(),
                title: "Dashboard - Example App".into(),
                url: "https://app.example.com/project/123".into(),
            },
            TabInfo {
                target_id: "t2".into(),
                title: "Gmail".into(),
                url: "https://mail.google.com/mail/u/0/".into(),
            },
        ];

        // Default skips chrome:// internal tab.
        let picked = pick_tab_from_list(&tabs, &json!({}), None).unwrap();
        assert_eq!(picked.target_id, "t1");

        // Remembers active tab.
        let picked_active = pick_tab_from_list(&tabs, &json!({}), Some("t2")).unwrap();
        assert_eq!(picked_active.target_id, "t2");

        // url_contains overrides remembered active.
        let picked_url =
            pick_tab_from_list(&tabs, &json!({ "url_contains": "EXAMPLE" }), Some("t2")).unwrap();
        assert_eq!(picked_url.target_id, "t1");

        // Index works explicitly.
        let picked_idx = pick_tab_from_list(&tabs, &json!({ "tab": 0 }), Some("t2")).unwrap();
        assert_eq!(picked_idx.target_id, "t0");
    }

    #[test]
    fn decodes_standard_base64() {
        assert_eq!(decode_base64("SGVsbG8gV29ybGQh").unwrap(), b"Hello World!");
        assert_eq!(decode_base64("SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(decode_base64("").unwrap(), b"");
    }

    #[tokio::test]
    async fn extension_bridge_dispatches_rpc_and_detaches_cleanly() {
        let bridge = extension_bridge();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let seq = bridge.attach(tx, "1.0.0".into()).await;
        assert!(bridge.is_connected());

        let responder = tokio::spawn(async move {
            let raw = rx.recv().await.expect("rpc_call frame");
            let frame: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(frame["type"], "rpc_call");
            assert_eq!(frame["action"], "tabs");
            let id = frame["id"].as_str().unwrap().to_string();
            extension_bridge()
                .handle_result(&id, json!({ "ok": true, "tab_count": 2 }))
                .await;
        });

        let out = bridge
            .call("tabs", json!({}), Duration::from_secs(5))
            .await
            .expect("bridge response");
        assert_eq!(out["ok"], true);
        assert_eq!(out["tab_count"], 2);
        responder.await.unwrap();

        bridge.detach(seq).await;
        assert!(!bridge.is_connected());
    }
}
