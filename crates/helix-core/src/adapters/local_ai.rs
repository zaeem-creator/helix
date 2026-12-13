//! Local M6 Ollama AI Sidecar & automatic document/PDF indexing (`local.*` tools).
//!
//! Runs zero-cost local summarization, PDF/document extraction, and vector indexing
//! directly on the Mac mini's M6 GPU (`qwen3:4b` + `nomic-embed-text`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::adapters::cad3d::find_cad_python;
use crate::config::HelixConfig;
use crate::knowledge::store::KnowledgeStore;
use crate::knowledge::vectors::{OllamaEmbedder, reindex_embeddings};
use crate::registry::{ToolRegistry, ToolSpec};

pub async fn run_local_ai_script(
    cfg: &HelixConfig,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout_secs: u64,
) -> Value {
    let py = find_cad_python(cfg);
    let script = cfg.root_dir.join("scripts").join("local_ai.py");
    if !script.is_file() {
        return json!({ "ok": false, "error": format!("local_ai_script_missing:{}", script.display()) });
    }
    let mut cmd = Command::new(&py);
    cmd.arg(&script)
        .args(args)
        .current_dir(&cfg.root_dir)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "error": format!("local_ai_spawn_failed:{e}") }),
    };

    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes).await;
        drop(stdin);
    }

    match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await {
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
            json!({ "ok": false, "error": format!("local_ai_bad_output: {}", stderr.trim()) })
        }
        Ok(Err(e)) => json!({ "ok": false, "error": format!("local_ai_wait_failed:{e}") }),
        Err(_) => json!({ "ok": false, "error": "local_ai_timeout" }),
    }
}

/// Direct HTTP call to local Ollama `/api/generate` (used for morning briefs & local distillation).
pub async fn ollama_generate(
    endpoint: &str,
    model: &str,
    prompt: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let url = format!("{}/api/generate", endpoint.trim_end_matches('/'));
    let mut payload = json!({
        "model": model,
        "prompt": prompt,
        "stream": false,
        "keep_alive": "24h",
        "options": { "temperature": 0.2, "num_ctx": 8192 }
    });
    if model.starts_with("qwen3") {
        payload["think"] = json!(false);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("ollama_request_failed:{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("ollama_http_{}", resp.status().as_u16()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("ollama_json_error:{e}"))?;
    Ok(body
        .get("response")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string())
}

/// Extract text from an uploaded PDF/text/code file, summarize locally on M6 Ollama,
/// upsert a searchable topic in KnowledgeStore, and compute embeddings.
pub async fn index_uploaded_file(
    cfg: &HelixConfig,
    kb: &KnowledgeStore,
    project_slug: &str,
    display_name: &str,
    file_path: &Path,
) -> Value {
    let ext = file_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let indexable = matches!(
        ext.as_str(),
        "pdf"
            | "txt"
            | "md"
            | "markdown"
            | "csv"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "py"
            | "rs"
            | "js"
            | "ts"
            | "tsx"
            | "html"
            | "css"
            | "sql"
            | "log"
    );
    if !indexable {
        return json!({ "ok": true, "skipped": true, "reason": "non_text_extension" });
    }
    let p_str = file_path.display().to_string();
    let extracted = run_local_ai_script(
        cfg,
        &["extract-text", "--path", &p_str, "--max-chars", "24000"],
        None,
        45,
    )
    .await;
    if extracted.get("ok").and_then(Value::as_bool) != Some(true) {
        return extracted;
    }
    let raw_text = extracted.get("text").and_then(Value::as_str).unwrap_or("");
    if raw_text.trim().is_empty() {
        return json!({ "ok": true, "skipped": true, "reason": "empty_text" });
    }

    let summary_res = run_local_ai_script(cfg, &["summarize", "--path", &p_str], None, 90).await;
    let summary = summary_res
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let safe_stem: String = display_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let safe_stem = safe_stem.trim_matches('-');
    let slug_prefix = if project_slug.trim().is_empty() {
        "uploads"
    } else {
        project_slug.trim()
    };
    let slug = format!(
        "{slug_prefix}/file-{}",
        if safe_stem.is_empty() {
            "doc"
        } else {
            safe_stem
        }
    );

    let excerpt = if raw_text.len() > 6000 {
        format!("{}...", &raw_text[..raw_text.floor_char_boundary(6000)])
    } else {
        raw_text.to_string()
    };
    let mut body = format!("Source file: `{p_str}`\n\n");
    if !summary.is_empty() {
        body.push_str("## Local M6 Summary\n");
        body.push_str(&summary);
        body.push_str("\n\n");
    }
    body.push_str("## Extracted Content\n");
    body.push_str(&excerpt);

    let title = format!("File: {display_name}");
    if let Err(e) = kb.upsert_topic(&slug, &title, &body, None, None) {
        return json!({ "ok": false, "error": format!("topic_upsert_failed:{e}") });
    }

    let embedder = OllamaEmbedder::new(
        cfg.knowledge.embedding_endpoint.clone(),
        cfg.knowledge.embedding_model.clone(),
    );
    let embedded = reindex_embeddings(kb, &embedder).await.ok();
    json!({
        "ok": true,
        "slug": slug,
        "title": title,
        "chars": raw_text.len(),
        "has_summary": !summary.is_empty(),
        "reindexed": embedded.map(|(e, s)| json!({ "embedded": e, "skipped": s })),
    })
}

pub fn register_local_ai_tools(
    registry: &mut ToolRegistry,
    config: Arc<HelixConfig>,
    knowledge: Arc<KnowledgeStore>,
) {
    // local.summarize
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "local.summarize".into(),
            domain: "knowledge".into(),
            description: "Summarize long text, logs, code, or a PDF/document locally on the Mac mini M6 GPU via Ollama (zero cloud quota).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional absolute path to a PDF, text, Markdown, CSV, JSON, or code file." },
                    "text": { "type": "string", "description": "Optional raw text to summarize." },
                    "focus": { "type": "string", "description": "Optional focus question or topic." },
                    "model": { "type": "string", "description": "Ollama model name (default gemma3:4b)." }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let path = params.get("path").and_then(Value::as_str).unwrap_or("");
                    let text = params.get("text").and_then(Value::as_str).unwrap_or("");
                    let focus = params.get("focus").and_then(Value::as_str).unwrap_or("");
                    let model = params.get("model").and_then(Value::as_str).unwrap_or("gemma3:4b");
                    let mut args = vec!["summarize", "--model", model];
                    if !path.is_empty() {
                        args.extend(["--path", path]);
                    }
                    if !text.is_empty() {
                        args.extend(["--text", text]);
                    }
                    if !focus.is_empty() {
                        args.extend(["--focus", focus]);
                    }
                    run_local_ai_script(&cfg, &args, None, 90).await
                })
            }),
        });
    }

    // local.extract_index
    {
        let cfg = config;
        let kb = knowledge;
        registry.register(ToolSpec {
            name: "local.extract_index".into(),
            domain: "knowledge".into(),
            description: "Extract text from a PDF or document, summarize it locally on M6 Ollama, save it to Knowledge Base, and embed it with nomic-embed-text.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path to file on Mac mini." },
                    "project": { "type": "string", "description": "Project slug prefix (default 'uploads')." }
                },
                "required": ["path"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                let kb = kb.clone();
                Box::pin(async move {
                    let raw = params.get("path").and_then(Value::as_str).unwrap_or("").trim();
                    let p = PathBuf::from(raw);
                    if !p.is_file() {
                        return json!({ "ok": false, "error": format!("file_not_found:{raw}") });
                    }
                    let proj = params.get("project").and_then(Value::as_str).unwrap_or("uploads");
                    let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("document");
                    index_uploaded_file(&cfg, &kb, proj, name, &p).await
                })
            }),
        });
    }
}
