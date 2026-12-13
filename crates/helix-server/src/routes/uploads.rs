//! File uploads, MIME handling, project file sandbox, and turn attachment context.

use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;

pub(crate) const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct UploadQuery {
    #[serde(default)]
    name: String,
}

fn uploads_dir(cfg: &helix_core::config::HelixConfig) -> PathBuf {
    let dir = cfg.data_dir().join("uploads");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn project_files_dir(cfg: &helix_core::config::HelixConfig, slug: &str) -> PathBuf {
    let safe_slug: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let safe_slug = safe_slug.trim_matches('-');
    let safe_slug = if safe_slug.is_empty() {
        "general"
    } else {
        safe_slug
    };
    let dir = uploads_dir(cfg).join("projects").join(safe_slug);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn sanitize_upload_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("file").trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').trim_matches('_');
    if cleaned.is_empty() {
        "upload.bin".to_string()
    } else if cleaned.len() > 120 {
        cleaned[cleaned.len() - 120..].to_string()
    } else {
        cleaned.to_string()
    }
}

fn is_valid_upload_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn guess_mime(filename: &str) -> &'static str {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "txt" | "log" | "env" | "gitignore" => "text/plain; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "json" | "jsonl" => "application/json; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "ts" | "tsx" | "jsx" => "text/javascript; charset=utf-8",
        "py" | "rs" | "go" | "c" | "cpp" | "h" | "hpp" | "java" | "sh" | "ps1" | "sql" | "toml"
        | "yaml" | "yml" | "xml" => "text/plain; charset=utf-8",
        "stl" | "obj" | "step" | "stp" | "3mf" => "model/stl",
        _ => "application/octet-stream",
    }
}

fn is_extractable_doc_ext(filename: &str) -> bool {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "pdf" | "docx")
}

fn extracted_sidecar_path(path: &std::path::Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".extracted.txt");
    PathBuf::from(os)
}

fn spawn_doc_preextract(cfg: std::sync::Arc<helix_core::config::HelixConfig>, path: PathBuf) {
    tokio::spawn(async move {
        let path_str = path.display().to_string();
        let res = helix_core::adapters::local_ai::run_local_ai_script(
            &cfg,
            &["extract-text", "--path", &path_str, "--max-chars", "24000"],
            None,
            25,
        )
        .await;
        if res.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(txt) = res.get("text").and_then(Value::as_str)
            && !txt.trim().is_empty()
        {
            let _ = std::fs::write(extracted_sidecar_path(&path), txt);
        }
    });
}

fn is_inline_text_ext(filename: &str) -> bool {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "js"
            | "mjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "py"
            | "rs"
            | "go"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "java"
            | "sh"
            | "ps1"
            | "sql"
            | "log"
            | "ini"
            | "cfg"
    )
}

fn display_name_from_id(id: &str) -> String {
    // Format is "<epoch_ms>_<rand4>_<original_name>"
    let mut parts = id.splitn(3, '_');
    let _ts = parts.next();
    let _rnd = parts.next();
    parts.next().unwrap_or(id).to_string()
}

fn make_upload_id(raw_name: &str) -> (String, String) {
    let safe_name = sanitize_upload_filename(raw_name);
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let rnd = &uuid::Uuid::new_v4().simple().to_string()[..6];
    (format!("{ts_ms}_{rnd}_{safe_name}"), safe_name)
}

pub(crate) async fn upload_file(
    State(state): State<AppState>,
    Query(q): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    if body.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "empty_file" })),
        );
    }
    if body.len() > MAX_UPLOAD_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "ok": false, "error": "file_too_large_max_50mb" })),
        );
    }
    let raw_name = if q.name.trim().is_empty() {
        "upload.bin"
    } else {
        q.name.trim()
    };
    let (id, safe_name) = make_upload_id(raw_name);
    let dst = uploads_dir(&state.runtime.config).join(&id);
    if let Err(e) = std::fs::write(&dst, &body) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        );
    }
    let mime = guess_mime(&safe_name);
    let is_image = mime.starts_with("image/") && mime != "image/svg+xml";
    let is_text = is_inline_text_ext(&safe_name);
    if is_extractable_doc_ext(&safe_name) {
        spawn_doc_preextract(state.runtime.config.clone(), dst.clone());
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "id": id,
            "name": safe_name,
            "path": dst.display().to_string(),
            "url": format!("/api/uploads/{id}"),
            "bytes": body.len(),
            "mime": mime,
            "is_image": is_image,
            "is_text": is_text,
        })),
    )
}

pub(crate) async fn upload_serve(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if !is_valid_upload_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid_upload_id").into_response();
    }
    let p = uploads_dir(&state.runtime.config).join(&id);
    match std::fs::read(&p) {
        Ok(bytes) => {
            let mime = guess_mime(&id);
            let orig = display_name_from_id(&id);
            let disp = if mime.starts_with("image/")
                || mime == "application/pdf"
                || mime.starts_with("text/")
            {
                format!("inline; filename=\"{orig}\"")
            } else {
                format!("attachment; filename=\"{orig}\"")
            };
            (
                StatusCode::OK,
                [
                    ("Content-Type", mime.to_string()),
                    ("Content-Disposition", disp),
                    ("Cache-Control", "private, max-age=86400".to_string()),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "upload_not_found").into_response(),
    }
}

pub(crate) async fn upload_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    if !is_valid_upload_id(&id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid_upload_id" })),
        );
    }
    let p = uploads_dir(&state.runtime.config).join(&id);
    let _ = std::fs::remove_file(extracted_sidecar_path(&p));
    match std::fs::remove_file(&p) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "upload_not_found" })),
        ),
    }
}

pub(crate) async fn project_files_list(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Json<Value> {
    let dir = project_files_dir(&state.runtime.config, &slug);
    let mut files: Vec<Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        entries.reverse();
        for ent in entries {
            let Ok(meta) = ent.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let id = ent.file_name().to_string_lossy().to_string();
            let name = display_name_from_id(&id);
            let mime = guess_mime(&name);
            files.push(json!({
                "id": id,
                "name": name,
                "bytes": meta.len(),
                "mime": mime,
                "is_image": mime.starts_with("image/") && mime != "image/svg+xml",
                "url": format!("/api/projects/{slug}/files/{id}"),
                "path": ent.path().display().to_string(),
            }));
        }
    }
    Json(json!({ "ok": true, "slug": slug, "files": files }))
}

pub(crate) async fn project_files_upload(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    if body.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "empty_file" })),
        );
    }
    if body.len() > MAX_UPLOAD_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "ok": false, "error": "file_too_large_max_50mb" })),
        );
    }
    let raw_name = if q.name.trim().is_empty() {
        "file.bin"
    } else {
        q.name.trim()
    };
    let (id, safe_name) = make_upload_id(raw_name);
    let dst = project_files_dir(&state.runtime.config, &slug).join(&id);
    if let Err(e) = std::fs::write(&dst, &body) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        );
    }
    let mime = guess_mime(&safe_name);
    // Automatically extract & semantically index uploaded project docs/PDFs on M6 Ollama in background
    {
        let cfg_bg = state.runtime.config.clone();
        let kb_bg = state.runtime.knowledge.clone();
        let slug_bg = slug.clone();
        let name_bg = safe_name.clone();
        let dst_bg = dst.clone();
        tokio::spawn(async move {
            let _ = helix_core::adapters::local_ai::index_uploaded_file(
                &cfg_bg, &kb_bg, &slug_bg, &name_bg, &dst_bg,
            )
            .await;
        });
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "id": id,
            "name": safe_name,
            "bytes": body.len(),
            "mime": mime,
            "is_image": mime.starts_with("image/") && mime != "image/svg+xml",
            "url": format!("/api/projects/{slug}/files/{id}"),
            "path": dst.display().to_string(),
        })),
    )
}

pub(crate) async fn project_files_serve(
    State(state): State<AppState>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    if !is_valid_upload_id(&id) {
        return (StatusCode::BAD_REQUEST, "invalid_file_id").into_response();
    }
    let p = project_files_dir(&state.runtime.config, &slug).join(&id);
    match std::fs::read(&p) {
        Ok(bytes) => {
            let mime = guess_mime(&id);
            let orig = display_name_from_id(&id);
            (
                StatusCode::OK,
                [
                    ("Content-Type", mime.to_string()),
                    (
                        "Content-Disposition",
                        format!("inline; filename=\"{orig}\""),
                    ),
                    ("Cache-Control", "private, max-age=86400".to_string()),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "file_not_found").into_response(),
    }
}

pub(crate) async fn project_files_delete(
    State(state): State<AppState>,
    Path((slug, id)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if !is_valid_upload_id(&id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid_file_id" })),
        );
    }
    let p = project_files_dir(&state.runtime.config, &slug).join(&id);
    match std::fs::remove_file(&p) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "file_not_found" })),
        ),
    }
}

pub(crate) fn build_project_files_context(
    cfg: &helix_core::config::HelixConfig,
    slug: &str,
) -> String {
    let dir = project_files_dir(cfg, slug);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return String::new();
    };
    let mut lines = Vec::new();
    for ent in rd.flatten().take(25) {
        let Ok(meta) = ent.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let id = ent.file_name().to_string_lossy().to_string();
        let name = display_name_from_id(&id);
        let mime = guess_mime(&name);
        lines.push(format!(
            "- {} ({}, {} bytes): {}",
            name,
            mime,
            meta.len(),
            ent.path().display()
        ));
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "<project_files slug=\"{slug}\">\nUploaded reference files for this project (use read_file on these paths when relevant):\n{}\n</project_files>",
        lines.join("\n")
    )
}

pub(crate) fn build_turn_attachments_context(
    cfg: &helix_core::config::HelixConfig,
    raw_atts: Option<&Vec<Value>>,
) -> (String, String) {
    let Some(atts) = raw_atts else {
        return (String::new(), String::new());
    };
    if atts.is_empty() {
        return (String::new(), String::new());
    }
    let dir = uploads_dir(cfg);
    let mut ctx_lines = Vec::new();
    let mut inline_blocks = Vec::new();
    let mut md_badges = Vec::new();
    let mut inline_budget: usize = 32 * 1024;

    for item in atts.iter().take(12) {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_valid_upload_id(id) {
            continue;
        }
        let path = dir.join(id);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(sanitize_upload_filename)
            .unwrap_or_else(|| display_name_from_id(id));
        let mime = guess_mime(&name);
        let is_img = mime.starts_with("image/") && mime != "image/svg+xml";
        let bytes = meta.len();
        let abs_path = path.display().to_string();

        ctx_lines.push(format!(
            "- name=\"{name}\" mime=\"{mime}\" bytes={bytes} path=\"{abs_path}\""
        ));

        if is_img {
            md_badges.push(format!("![{name}](/api/uploads/{id})"));
        } else {
            md_badges.push(format!("[Attachment: {name}](/api/uploads/{id})"));
        }

        if is_inline_text_ext(&name)
            && bytes <= 16 * 1024
            && inline_budget > 0
            && let Ok(text_body) = std::fs::read_to_string(&path)
        {
            let take = text_body.len().min(inline_budget.min(12 * 1024));
            let slice = &text_body[..text_body.floor_char_boundary(take)];
            inline_budget = inline_budget.saturating_sub(slice.len());
            inline_blocks.push(format!(
                "<attached_file name=\"{name}\" path=\"{abs_path}\">\n{slice}\n</attached_file>"
            ));
        } else if is_extractable_doc_ext(&name)
            && inline_budget > 0
            && let Ok(extracted) = std::fs::read_to_string(extracted_sidecar_path(&path))
            && !extracted.trim().is_empty()
        {
            let take = extracted.len().min(inline_budget.min(14 * 1024));
            let slice = &extracted[..extracted.floor_char_boundary(take)];
            inline_budget = inline_budget.saturating_sub(slice.len());
            inline_blocks.push(format!(
                "<attached_file_text name=\"{name}\" path=\"{abs_path}\">\n{slice}\n</attached_file_text>"
            ));
        }
    }

    if ctx_lines.is_empty() {
        return (String::new(), String::new());
    }

    let mut ctx = format!(
        "<attachments>\nThe user attached the following file(s) to this message. Call read_file on the absolute path(s) to inspect images, PDFs, audio, video, or large files directly before answering. For 3D CAD files (.stl, .obj, .step, .3mf), you can also run cad_dfm_check, cad_inspect, or cad_render on the path.\n{}\n</attachments>",
        ctx_lines.join("\n")
    );
    if !inline_blocks.is_empty() {
        ctx.push('\n');
        ctx.push_str(&inline_blocks.join("\n"));
    }
    (ctx, md_badges.join("\n"))
}
