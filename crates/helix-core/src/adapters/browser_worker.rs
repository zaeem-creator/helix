//! Dedicated Headless Browser Worker on Mac mini (`web.*` tools via Playwright Chromium).
//!
//! Lets Helix inspect JS-rendered websites, capture desktop/iPhone screenshots, and audit
//! site health silently on the Mac mini without touching the user's Windows laptop.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

pub fn find_web_python(cfg: &HelixConfig) -> PathBuf {
    let candidates = [
        cfg.root_dir.join(".venv-web").join("bin").join("python"),
        cfg.root_dir
            .join(".venv-web")
            .join("Scripts")
            .join("python.exe"),
    ];
    for c in candidates {
        if c.is_file() {
            return c;
        }
    }
    PathBuf::from(if cfg!(windows) { "python" } else { "python3" })
}

async fn run_browser_script(cfg: &HelixConfig, args: &[&str], timeout_secs: u64) -> Value {
    let py = find_web_python(cfg);
    let script = cfg.root_dir.join("scripts").join("mac_browser.py");
    if !script.is_file() {
        return json!({ "ok": false, "error": format!("browser_script_missing:{}", script.display()) });
    }
    let mut cmd = Command::new(&py);
    cmd.arg(&script)
        .args(args)
        .current_dir(&cfg.root_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines().rev() {
                let t = line.trim();
                if t.starts_with('{')
                    && let Ok(v) = serde_json::from_str::<Value>(t)
                {
                    return v;
                }
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            json!({ "ok": false, "error": format!("browser_bad_output: {}", stderr.trim()) })
        }
        Ok(Err(e)) => json!({ "ok": false, "error": format!("browser_spawn_failed:{e}") }),
        Err(_) => json!({ "ok": false, "error": "browser_timeout" }),
    }
}

pub fn register_browser_worker_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // web.fetch_page
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "web.fetch_page".into(),
            domain: "browser_chrome".into(),
            description: "Render any URL in headless Chromium on the Mac mini and return readable text, title, links, HTTP status, and console errors.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "viewport": { "type": "string", "enum": ["desktop", "mobile"] },
                    "wait_ms": { "type": "integer" }
                },
                "required": ["url"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let url = params.get("url").and_then(Value::as_str).unwrap_or("");
                    let vp = params.get("viewport").and_then(Value::as_str).unwrap_or("desktop");
                    let wait = params.get("wait_ms").and_then(Value::as_u64).unwrap_or(800).to_string();
                    run_browser_script(&cfg, &["fetch", "--url", url, "--viewport", vp, "--wait-ms", &wait], 45).await
                })
            }),
        });
    }

    // web.screenshot
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "web.screenshot".into(),
            domain: "browser_chrome".into(),
            description: "Capture a desktop (1440x900) or mobile iPhone (440x956) PNG screenshot of any URL using headless Chromium on the Mac mini.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "viewport": { "type": "string", "enum": ["desktop", "mobile"] },
                    "full_page": { "type": "boolean" }
                },
                "required": ["url"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let url = params.get("url").and_then(Value::as_str).unwrap_or("");
                    let vp = params.get("viewport").and_then(Value::as_str).unwrap_or("desktop");
                    let full = params.get("full_page").and_then(Value::as_bool).unwrap_or(false);
                    let uploads = cfg.data_dir().join("uploads");
                    let _ = std::fs::create_dir_all(&uploads);
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    let rnd = &uuid::Uuid::new_v4().simple().to_string()[..6];
                    let fname = format!("{ts}_{rnd}_web_{vp}.png");
                    let out = uploads.join(&fname);
                    let out_s = out.display().to_string();
                    let mut args = vec!["screenshot", "--url", url, "--viewport", vp, "--out", &out_s];
                    if full {
                        args.push("--full-page");
                    }
                    let mut res = run_browser_script(&cfg, &args, 45).await;
                    if res.get("ok").and_then(Value::as_bool) == Some(true)
                        && let Some(obj) = res.as_object_mut()
                    {
                        obj.insert("image_url".into(), json!(format!("/api/uploads/{fname}")));
                        obj.insert("markdown".into(), json!(format!("![{vp} screenshot](/api/uploads/{fname})")));
                    }
                    res
                })
            }),
        });
    }

    // web.check_site
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "web.check_site".into(),
            domain: "browser_chrome".into(),
            description: "Audit a live website on Mac mini headless Chromium for HTTP status, load time, console errors, failed network requests, broken images, and horizontal overflow.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "viewport": { "type": "string", "enum": ["desktop", "mobile"] }
                },
                "required": ["url"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let url = params.get("url").and_then(Value::as_str).unwrap_or("");
                    let vp = params.get("viewport").and_then(Value::as_str).unwrap_or("desktop");
                    run_browser_script(&cfg, &["check", "--url", url, "--viewport", vp], 45).await
                })
            }),
        });
    }
}
