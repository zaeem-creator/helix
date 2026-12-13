//! Chrome browser adapter (`browser_chrome` domain).
//!
//! Routes all `chrome.*` tools exclusively through the Manifest V3 Helix Browser Bridge
//! Chrome extension over the local `/ws/chrome` WebSocket. Never attaches to external
//! `DevToolsActivePort` remote debugging or launches separate Chrome profiles.

pub mod bridge;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

pub use bridge::extension_bridge;

const EXT_CMD_TIMEOUT: Duration = Duration::from_secs(15);
const EXT_RECONNECT_WAIT: Duration = Duration::from_millis(3500);

/// Decode standard or URL-safe base64 into raw bytes (ignores ASCII whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }

    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::with_capacity((cleaned.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in cleaned {
        if b == b'=' {
            break;
        }
        let v = val(b).ok_or_else(|| format!("invalid_base64_byte:{b}"))?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn target_selector_schema_props() -> Value {
    json!({
        "target_id": { "type": "string", "description": "Optional tab target_id from chrome.tabs. Omit to use the active tab." },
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

fn disconnected_error() -> Value {
    json!({
        "ok": false,
        "error": "chrome_extension_disconnected",
        "transport": "chrome_extension",
        "hint": "The Helix Browser Bridge Chrome extension is not connected. Open Chrome and check that the Helix Browser Bridge extension shows ON."
    })
}

async fn call_extension(action: &str, params: &Value, timeout: Duration) -> Value {
    let bridge = extension_bridge();
    if !bridge.wait_connected(EXT_RECONNECT_WAIT).await {
        return disconnected_error();
    }
    match bridge.call(action, params.clone(), timeout).await {
        Ok(val) => val,
        Err(e) if e == "chrome_extension_disconnected" => disconnected_error(),
        Err(e) => json!({ "ok": false, "error": e, "transport": "chrome_extension" }),
    }
}

fn register_ext_tool(
    registry: &mut ToolRegistry,
    name: &'static str,
    action: &'static str,
    description: &'static str,
    input_schema: Value,
    timeout: Duration,
) {
    registry.register(ToolSpec {
        name: name.into(),
        domain: "browser_chrome".into(),
        description: description.into(),
        input_schema,
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(move |params| {
            Box::pin(async move { call_extension(action, &params, timeout).await })
        }),
    });
}

// Tool Registration

pub fn register_chrome_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // 1. chrome.status
    registry.register(ToolSpec {
        name: "chrome.status".into(),
        domain: "browser_chrome".into(),
        description: "Check whether the Helix Browser Bridge Chrome extension is connected and report open tab count.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                let bridge = extension_bridge();
                if bridge.wait_connected(Duration::from_millis(1200)).await {
                    let ver = bridge.version().await;
                    let tabs_res = bridge.call("tabs", json!({}), Duration::from_secs(4)).await;
                    let tab_count = tabs_res
                        .ok()
                        .and_then(|v| v.get("tab_count").and_then(Value::as_u64))
                        .unwrap_or(0);
                    json!({
                        "ok": true,
                        "running": true,
                        "connected": true,
                        "transport": "chrome_extension",
                        "source": "helix_chrome_extension",
                        "extension_version": ver,
                        "tab_count": tab_count,
                    })
                } else {
                    json!({
                        "ok": true,
                        "running": false,
                        "connected": false,
                        "transport": "chrome_extension",
                        "source": "helix_chrome_extension",
                        "hint": "Helix Browser Bridge Chrome extension is disconnected. Open Chrome and verify the extension badge shows ON."
                    })
                }
            })
        }),
    });

    // 2. chrome.tabs
    register_ext_tool(
        registry,
        "chrome.tabs",
        "tabs",
        "List all open tabs in the user's main Chrome browser via the Helix extension (index, target_id, title, url, active).",
        json!({ "type": "object", "properties": {} }),
        EXT_CMD_TIMEOUT,
    );

    // 3. chrome.focus
    register_ext_tool(
        registry,
        "chrome.focus",
        "focus",
        "Bring a Chrome tab to the foreground and set it as Helix's active browser target (by target_id, tab index, url_contains, or title_contains).",
        json!({ "type": "object", "properties": target_selector_schema_props() }),
        EXT_CMD_TIMEOUT,
    );

    // 4. chrome.open
    register_ext_tool(
        registry,
        "chrome.open",
        "open",
        "Open a URL in a new foreground tab in the user's main Chrome browser and set it as active.",
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "Full URL to open (e.g. 'https://...')." },
                "wait_ms": { "type": "integer", "description": "Optional brief wait after open (default 1200, max 8000)." }
            },
            "required": ["url"]
        }),
        Duration::from_secs(20),
    );

    // 5. chrome.close_tab
    register_ext_tool(
        registry,
        "chrome.close_tab",
        "close_tab",
        "Close a specific Chrome tab by target_id, tab index, url_contains, or title_contains.",
        json!({ "type": "object", "properties": target_selector_schema_props() }),
        EXT_CMD_TIMEOUT,
    );

    // 6. chrome.navigate
    register_ext_tool(
        registry,
        "chrome.navigate",
        "navigate",
        "Navigate the active (or specified) Chrome tab to a URL, or run back/forward/reload.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "url": { "type": "string", "description": "Destination URL to navigate to." },
                "action": { "type": "string", "enum": ["back", "forward", "reload"], "description": "Optional history/reload action instead of url." }
            }))
        }),
        Duration::from_secs(20),
    );

    // 7. chrome.snapshot
    register_ext_tool(
        registry,
        "chrome.snapshot",
        "snapshot",
        "Capture a fast, compact interactive DOM snapshot of the active Chrome tab (numbered uid elements like h1, h2 including canvas bounds for chrome.click/chrome.fill/chrome.drag, shadow DOM and same-origin iframes, scroll state, and text excerpt).",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "filter": { "type": "string", "description": "Optional case-insensitive filter string to narrow elements on dense apps." },
                "viewport_only": { "type": "boolean", "description": "If true, only list elements currently inside the visible viewport." },
                "compact": { "type": "boolean", "description": "Return token-efficient compact element lines (default true). Set false for full JSON objects." },
                "max_elements": { "type": "integer", "description": "Max interactive elements to return (default 160, max 400)." },
                "text_chars": { "type": "integer", "description": "Max visible text excerpt chars (default 2200, 0 to omit, max 16000)." }
            }))
        }),
        Duration::from_secs(20),
    );

    // 8. chrome.read
    register_ext_tool(
        registry,
        "chrome.read",
        "read",
        "Read clean visible text (including same-origin iframes) from the active or specified Chrome tab.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "max_chars": { "type": "integer", "description": "Max characters to return (default 16000, max 40000)." }
            }))
        }),
        EXT_CMD_TIMEOUT,
    );

    // 9. chrome.click
    register_ext_tool(
        registry,
        "chrome.click",
        "click",
        "Click an element in Chrome using real trusted mouse events by uid (from chrome.snapshot), CSS selector, visible text, or (x, y) viewport coordinates.",
        json!({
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
        EXT_CMD_TIMEOUT,
    );

    // 10. chrome.fill
    register_ext_tool(
        registry,
        "chrome.fill",
        "fill",
        "Focus and fill an input, textarea, select dropdown, or contenteditable editor by uid, selector, or label (or the currently focused element) using trusted text insertion.",
        json!({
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
        EXT_CMD_TIMEOUT,
    );

    // 11. chrome.press_key
    register_ext_tool(
        registry,
        "chrome.press_key",
        "press_key",
        "Send a real keyboard press (Enter, Tab, Escape, Backspace, Delete, ArrowUp/Down/Left/Right, or character with ctrl/shift/alt/meta) to the active Chrome tab.",
        json!({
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
        EXT_CMD_TIMEOUT,
    );

    // 12. chrome.hover
    register_ext_tool(
        registry,
        "chrome.hover",
        "hover",
        "Move the mouse cursor over an element (uid, selector, text, or x/y) to reveal hover menus or tooltips.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "uid": { "type": "string" },
                "selector": { "type": "string" },
                "text": { "type": "string" },
                "x": { "type": "number" },
                "y": { "type": "number" }
            }))
        }),
        EXT_CMD_TIMEOUT,
    );

    // 13. chrome.scroll
    register_ext_tool(
        registry,
        "chrome.scroll",
        "scroll",
        "Scroll the active Chrome page or a specific scrollable container by uid or CSS selector (direction: down/up/top/bottom or dx/dy pixels).",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "uid": { "type": "string", "description": "Optional element uid to scroll inside or scroll into view." },
                "direction": { "type": "string", "enum": ["down", "up", "top", "bottom"] },
                "dx": { "type": "integer", "description": "Horizontal scroll delta in pixels." },
                "dy": { "type": "integer", "description": "Vertical scroll delta in pixels (positive = down)." },
                "selector": { "type": "string", "description": "Optional CSS selector of an inner scrollable container." }
            }))
        }),
        EXT_CMD_TIMEOUT,
    );

    // 14. chrome.wait
    register_ext_tool(
        registry,
        "chrome.wait",
        "wait",
        "Wait for visible text, a CSS selector, a URL substring, or a short delay (ms) in the active Chrome tab.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "text": { "type": "string", "description": "Wait until this text appears on the page." },
                "selector": { "type": "string", "description": "Wait until this CSS selector exists." },
                "url_match": { "type": "string", "description": "Wait until location.href contains this string." },
                "ms": { "type": "integer", "description": "Fixed delay in milliseconds (capped at 10000)." },
                "timeout_ms": { "type": "integer", "description": "Max wait timeout for condition (default 8000, max 15000)." }
            }))
        }),
        Duration::from_secs(20),
    );

    // 15. chrome.screenshot
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "chrome.screenshot".into(),
            domain: "browser_chrome".into(),
            description: "Capture a visual screenshot of the active Chrome tab via the Helix extension. Pass annotate=true for Set-of-Mark numbered uid overlays on interactive controls.".into(),
            input_schema: json!({
                "type": "object",
                "properties": merge_props(json!({
                    "full_page": { "type": "boolean", "description": "Capture beyond viewport if true (default false)." },
                    "annotate": { "type": "boolean", "description": "Temporarily draw numbered uid badges (h1, h2, ...) over visible interactive controls and return matching compact labels (default false)." },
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
                    let mut ext_res =
                        call_extension("screenshot", &params, Duration::from_secs(20)).await;
                    if ext_res.get("ok").and_then(Value::as_bool) != Some(true) {
                        return ext_res;
                    }
                    let Some(b64) = ext_res
                        .as_object_mut()
                        .and_then(|o| o.remove("data"))
                        .and_then(|v| v.as_str().map(String::from))
                    else {
                        return json!({ "ok": false, "error": "screenshot_missing_data" });
                    };
                    let bytes = match decode_base64(&b64) {
                        Ok(b) => b,
                        Err(e) => return json!({ "ok": false, "error": e }),
                    };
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
                    ext_res
                })
            }),
        });
    }

    // 16. chrome.eval
    register_ext_tool(
        registry,
        "chrome.eval",
        "eval",
        "Run JavaScript (with awaitPromise and userGesture) inside the active or specified Chrome tab via the Helix extension.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "expression": { "type": "string", "description": "JavaScript expression or IIFE to evaluate." }
            })),
            "required": ["expression"]
        }),
        Duration::from_secs(20),
    );

    // 17. chrome.drag
    register_ext_tool(
        registry,
        "chrome.drag",
        "drag",
        "Perform a smooth trusted mouse drag-and-drop from a source control/point to a destination control/point or relative (dx, dy) offset (ideal for diagram palettes, canvases, sliders, and drag-drop editors).",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "from_uid": { "type": "string", "description": "Source element uid from chrome.snapshot." },
                "from_selector": { "type": "string", "description": "Source CSS selector." },
                "from_text": { "type": "string", "description": "Source visible text/label." },
                "from_x": { "type": "number", "description": "Source viewport X coordinate." },
                "from_y": { "type": "number", "description": "Source viewport Y coordinate." },
                "to_uid": { "type": "string", "description": "Destination element uid." },
                "to_selector": { "type": "string", "description": "Destination CSS selector." },
                "to_text": { "type": "string", "description": "Destination visible text/label." },
                "to_x": { "type": "number", "description": "Destination viewport X coordinate." },
                "to_y": { "type": "number", "description": "Destination viewport Y coordinate." },
                "dx": { "type": "number", "description": "Relative horizontal drag delta from start point." },
                "dy": { "type": "number", "description": "Relative vertical drag delta from start point." },
                "steps": { "type": "integer", "description": "Interpolation steps (default 12, range 3..40)." }
            }))
        }),
        Duration::from_secs(20),
    );

    // 18. chrome.batch
    register_ext_tool(
        registry,
        "chrome.batch",
        "batch",
        "Execute up to 30 sequential browser actions (click, fill, drag, press_key, hover, scroll, wait, navigate, eval, snapshot, read) in ONE tool call with zero LLM round-trips between steps. Optionally appends a final compact snapshot.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "steps": {
                    "type": "array",
                    "description": "Ordered list of step objects, each with an 'action' ('click', 'fill', 'drag', 'press_key', 'hover', 'scroll', 'wait', 'navigate', 'eval', 'snapshot', 'read', 'focus') plus that action's parameters.",
                    "items": { "type": "object" }
                },
                "stop_on_error": { "type": "boolean", "description": "Stop immediately if a step fails (default true)." },
                "final_snapshot": { "type": "boolean", "description": "Append a compact viewport snapshot after the last step (default false)." },
                "snapshot_viewport_only": { "type": "boolean", "description": "Restrict final_snapshot to visible viewport elements (default true)." }
            })),
            "required": ["steps"]
        }),
        Duration::from_secs(75),
    );

    // 19. chrome.console
    register_ext_tool(
        registry,
        "chrome.console",
        "console",
        "Read buffered console logs, warnings, errors, and uncaught exceptions from the active Chrome tab.",
        json!({
            "type": "object",
            "properties": merge_props(json!({
                "level": { "type": "string", "enum": ["all", "warning", "error"], "description": "Minimum severity filter (default 'all')." },
                "attach": { "type": "boolean", "description": "Attach debugger listener if not already attached so future console messages buffer (default false)." },
                "clear": { "type": "boolean", "description": "Clear the buffer after reading (default false)." }
            }))
        }),
        EXT_CMD_TIMEOUT,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_standard_base64() {
        assert_eq!(decode_base64("SGVsbG8gV29ybGQh").unwrap(), b"Hello World!");
        assert_eq!(decode_base64("SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(decode_base64("").unwrap(), b"");
    }

    #[tokio::test]
    async fn extension_bridge_routes_exclusively_and_fails_cleanly_when_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(HelixConfig::for_root(dir.path()));
        let mut reg = ToolRegistry::new();
        register_chrome_tools(&mut reg, cfg);

        // chrome.launch is intentionally absent in extension-only mode.
        assert!(reg.get("chrome.launch").is_none());
        assert!(reg.get("chrome.tabs").is_some());
        assert!(reg.get("chrome.batch").is_some());
        assert!(reg.get("chrome.drag").is_some());
        assert!(reg.get("chrome.console").is_some());

        let bridge = extension_bridge();
        assert!(!bridge.is_connected());

        // When connected, tool calls dispatch directly through the extension bridge.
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

        let out = reg.call("chrome.tabs", json!({})).await;
        assert_eq!(out["ok"], true);
        assert_eq!(out["tab_count"], 2);
        responder.await.unwrap();

        bridge.detach(seq).await;
        assert!(!bridge.is_connected());

        // When disconnected, chrome.status reports extension_disconnected without touching CDP.
        let st = reg.call("chrome.status", json!({})).await;
        assert_eq!(st["ok"], true);
        assert_eq!(st["connected"], false);
        assert_eq!(st["transport"], "chrome_extension");
    }
}
