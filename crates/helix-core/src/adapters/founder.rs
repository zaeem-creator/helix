//! Founder Ops native HTTP adapters: Cloudflare, Stripe, and GitHub (`founder_ops` & `code_git`).
//!
//! - Direct HTTP calls (no middleman OAuth round trips).
//! - Stripe uses proper bracket form-encoding (`metadata[key]=val`).
//! - Non-GET `cloudflare.api` and `stripe.api` calls are gated via fail-closed `destructive_when`.
//! - Every tool degrades cleanly when credentials are absent (`*_not_configured`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::registry::{ToolRegistry, ToolSpec};

const CF_API: &str = "https://api.cloudflare.com/client/v4";
const STRIPE_API: &str = "https://api.stripe.com/v1";
const GH_API: &str = "https://api.github.com";

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .user_agent("Helix/0.1")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn env_key(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

/// Flatten nested JSON objects/arrays into Stripe's bracket form-encoding pairs.
pub fn flatten_stripe_form(val: &Value, prefix: &str, out: &mut Vec<(String, String)>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}[{k}]")
                };
                flatten_stripe_form(v, &next, out);
            }
        }
        Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                flatten_stripe_form(v, &format!("{prefix}[{i}]"), out);
            }
        }
        Value::Null => {}
        Value::Bool(b) => out.push((prefix.to_string(), if *b { "true" } else { "false" }.into())),
        Value::String(s) => out.push((prefix.to_string(), s.clone())),
        other => out.push((prefix.to_string(), other.to_string())),
    }
}

fn is_non_get(params: &Value) -> bool {
    params
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .trim()
        .to_uppercase()
        != "GET"
}

pub fn register_founder_tools(registry: &mut ToolRegistry) {
    // cloudflare.zones
    registry.register(ToolSpec {
        name: "cloudflare.zones".into(),
        domain: "founder_ops".into(),
        description: "List Cloudflare DNS zones.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                let tok = env_key("CLOUDFLARE_API_TOKEN");
                if tok.is_empty() {
                    return json!({ "ok": false, "error": "cloudflare_not_configured" });
                }
                let resp = http_client()
                    .get(format!("{CF_API}/zones"))
                    .bearer_auth(&tok)
                    .send()
                    .await;
                match resp {
                    Ok(r) => match r.json::<Value>().await {
                        Ok(data) if data.get("success").and_then(Value::as_bool) == Some(true) => {
                            let zones: Vec<Value> = data["result"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|z| json!({ "id": z["id"], "name": z["name"], "status": z["status"] }))
                                .collect();
                            json!({ "ok": true, "zones": zones })
                        }
                        Ok(data) => json!({ "ok": false, "error": "cloudflare_error", "detail": data["errors"] }),
                        Err(e) => json!({ "ok": false, "error": format!("cloudflare_bad_response:{e}") }),
                    },
                    Err(e) => json!({ "ok": false, "error": format!("cloudflare_unreachable:{e}") }),
                }
            })
        }),
    });

    // cloudflare.api (generic REST endpoint; non-GET gated)
    registry.register(ToolSpec {
        name: "cloudflare.api".into(),
        domain: "founder_ops".into(),
        description: "Call any Cloudflare v4 REST endpoint (GET read-only; POST/PUT/PATCH/DELETE destructive).".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"] },
                "path": { "type": "string" },
                "body": { "type": "object" }
            },
            "required": ["path"]
        }),
        destructive: false,
        destructive_when: Some(Arc::new(is_non_get)),
        spoken_template: "modify Cloudflare at {}".into(),
        spoken_keys: vec!["path".into()],
        handler: Arc::new(|params| {
            Box::pin(async move {
                let tok = env_key("CLOUDFLARE_API_TOKEN");
                if tok.is_empty() {
                    return json!({ "ok": false, "error": "cloudflare_not_configured" });
                }
                let method_s = params
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET")
                    .trim()
                    .to_uppercase();
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches('/');
                if path.is_empty() {
                    return json!({ "ok": false, "error": "missing_path" });
                }
                let Ok(method) = reqwest::Method::from_bytes(method_s.as_bytes()) else {
                    return json!({ "ok": false, "error": "invalid_method" });
                };
                let mut req = http_client()
                    .request(method, format!("{CF_API}/{path}"))
                    .bearer_auth(&tok);
                if let Some(body) = params.get("body")
                    && !body.is_null()
                {
                    req = req.json(body);
                }
                match req.send().await {
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let data: Value = r.json().await.unwrap_or_else(|_| json!({}));
                        let ok = data.get("success").and_then(Value::as_bool).unwrap_or(false);
                        json!({ "ok": ok, "status": status, "result": data.get("result"), "errors": data.get("errors") })
                    }
                    Err(e) => json!({ "ok": false, "error": format!("cloudflare_unreachable:{e}") }),
                }
            })
        }),
    });

    // stripe.balance
    registry.register(ToolSpec {
        name: "stripe.balance".into(),
        domain: "founder_ops".into(),
        description: "Return current available and pending Stripe balance.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                let key = env_key("STRIPE_API_KEY");
                if key.is_empty() {
                    return json!({ "ok": false, "error": "stripe_not_configured" });
                }
                match http_client()
                    .get(format!("{STRIPE_API}/balance"))
                    .bearer_auth(&key)
                    .send()
                    .await
                {
                    Ok(r) => {
                        let ok = r.status().is_success();
                        let data: Value = r.json().await.unwrap_or_else(|_| json!({}));
                        json!({ "ok": ok, "balance": data })
                    }
                    Err(e) => json!({ "ok": false, "error": format!("stripe_unreachable:{e}") }),
                }
            })
        }),
    });

    // stripe.api (generic REST endpoint with bracket form-encoding; non-GET gated)
    registry.register(ToolSpec {
        name: "stripe.api".into(),
        domain: "founder_ops".into(),
        description: "Call any Stripe v1 REST endpoint (GET read-only; POST/DELETE destructive)."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "method": { "type": "string", "enum": ["GET", "POST", "DELETE"] },
                "path": { "type": "string" },
                "payload": { "type": "object" },
                "query": { "type": "object" }
            },
            "required": ["path"]
        }),
        destructive: false,
        destructive_when: Some(Arc::new(is_non_get)),
        spoken_template: "run a Stripe write on {}".into(),
        spoken_keys: vec!["path".into()],
        handler: Arc::new(|params| {
            Box::pin(async move {
                let key = env_key("STRIPE_API_KEY");
                if key.is_empty() {
                    return json!({ "ok": false, "error": "stripe_not_configured" });
                }
                let method_s = params
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET")
                    .trim()
                    .to_uppercase();
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches('/');
                if path.is_empty() {
                    return json!({ "ok": false, "error": "missing_path" });
                }
                let Ok(method) = reqwest::Method::from_bytes(method_s.as_bytes()) else {
                    return json!({ "ok": false, "error": "invalid_method" });
                };
                let mut req = http_client()
                    .request(method, format!("{STRIPE_API}/{path}"))
                    .bearer_auth(&key);
                if let Some(q) = params.get("query")
                    && !q.is_null()
                {
                    let mut pairs = Vec::new();
                    flatten_stripe_form(q, "", &mut pairs);
                    req = req.query(&pairs);
                }
                if let Some(p) = params.get("payload")
                    && !p.is_null()
                {
                    let mut pairs = Vec::new();
                    flatten_stripe_form(p, "", &mut pairs);
                    req = req.form(&pairs);
                }
                match req.send().await {
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let ok = r.status().is_success();
                        let data: Value = r.json().await.unwrap_or_else(|_| json!({}));
                        json!({ "ok": ok, "status": status, "result": data })
                    }
                    Err(e) => json!({ "ok": false, "error": format!("stripe_unreachable:{e}") }),
                }
            })
        }),
    });

    // github.status
    registry.register(ToolSpec {
        name: "github.status".into(),
        domain: "code_git".into(),
        description: "Fetch open PRs and recent commits for a GitHub repo slug (owner/repo).".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "repo": { "type": "string" } },
            "required": ["repo"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let repo = params.get("repo").and_then(Value::as_str).unwrap_or("").trim();
                if !repo.contains('/') {
                    return json!({ "ok": false, "error": "invalid_repo_slug" });
                }
                let tok = env_key("GITHUB_TOKEN");
                let client = http_client();
                let mut req = client.get(format!("{GH_API}/repos/{repo}/pulls?state=open&per_page=10"));
                if !tok.is_empty() {
                    req = req.bearer_auth(&tok);
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => {
                        let prs: Vec<Value> = r
                            .json::<Value>()
                            .await
                            .ok()
                            .and_then(|v| v.as_array().cloned())
                            .unwrap_or_default()
                            .into_iter()
                            .map(|p| json!({ "number": p["number"], "title": p["title"], "user": p["user"]["login"] }))
                            .collect();
                        json!({ "ok": true, "repo": repo, "open_prs": prs })
                    }
                    Ok(r) => json!({ "ok": false, "error": format!("github_http_{}", r.status().as_u16()) }),
                    Err(e) => json!({ "ok": false, "error": format!("github_unreachable:{e}") }),
                }
            })
        }),
    });
}
