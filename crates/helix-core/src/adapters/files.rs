//! Recoverable machine-wide file adapter (`files` domain).
//!
//! Safety model:
//! - Refuses OS directories on Windows (`C:/Windows`, `Program Files`, etc.).
//! - Gates credential/secret files (`.env`, `*.key`, `*.pem`, `credentials.json`) via `destructive_when`.
//! - Snapshots previous bytes into `data/file-backups/` before every write, edit, move, or delete
//!   so `files.undo` restores them cleanly.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

const READ_CAP: usize = 400_000;
const MAX_WRITE: usize = 5_000_000;
const LIST_CAP: usize = 1_000;
const SEARCH_FILE_CAP: usize = 2_000;

const PROTECTED_WIN: &[&str] = &[
    "c:/windows",
    "c:/program files",
    "c:/program files (x86)",
    "c:/programdata/microsoft",
    "c:/$recycle.bin",
    "c:/system volume information",
];

const SECRET_EXACT: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    "credentials.json",
    "token.json",
    "google_token.json",
    "id_rsa",
    "id_ed25519",
    ".npmrc",
    ".pypirc",
];

const SECRET_EXTS: &[&str] = &["pem", "key", "pfx", "p12", "keystore"];

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    ".venv-voice",
    "venv",
    "target",
    "dist",
    "build",
    ".next",
    ".cache",
    ".cargo",
    ".rustup",
    ".npm",
    ".gradle",
    ".docker",
    ".gemini",
    ".ollama",
    ".claude",
    ".copilot",
    ".vscode",
    ".vscode-shared",
    ".zsh_sessions",
    ".Trash",
    "Library",
    "Applications",
    "Pictures",
    "Movies",
    "Music",
    "AppData",
    "CloudStorage",
    "Mobile Documents",
];

#[cfg(target_os = "macos")]
fn macos_has_full_disk_access() -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    fs::File::open(home.join("Library/Messages/chat.db")).is_ok()
}

#[cfg(not(target_os = "macos"))]
fn macos_has_full_disk_access() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupEntry {
    id: String,
    ts: String,
    op: String,
    path: String,
    existed: bool,
    backup_file: String,
}

pub fn expand_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    if trimmed == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    PathBuf::from(trimmed)
}

pub fn is_protected(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let norm = path.to_string_lossy().replace('\\', "/").to_lowercase();
    PROTECTED_WIN
        .iter()
        .any(|root| norm == *root || norm.starts_with(&format!("{root}/")))
}

pub fn is_secret_path(path: &Path) -> bool {
    let Some(name) = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_lowercase)
    else {
        return false;
    };
    if SECRET_EXACT.contains(&name.as_str()) || name.starts_with(".env.") {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .is_some_and(|ext| SECRET_EXTS.contains(&ext.as_str()))
}

fn looks_binary(path: &Path) -> bool {
    let Ok(mut fh) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 4096];
    let n = fh.read(&mut buf).unwrap_or(0);
    buf[..n].contains(&0)
}

fn snapshot_before_change(cfg: &HelixConfig, path: &Path, op: &str) -> std::io::Result<String> {
    let bdir = cfg.data_dir().join("file-backups");
    fs::create_dir_all(&bdir)?;
    let id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let existed = path.is_file();
    let backup_file = if existed {
        let dest = bdir.join(format!("{id}.bak"));
        fs::copy(path, &dest)?;
        dest.display().to_string()
    } else {
        String::new()
    };
    let entry = BackupEntry {
        id: id.clone(),
        ts: Utc::now().to_rfc3339(),
        op: op.to_string(),
        path: path.display().to_string(),
        existed,
        backup_file,
    };
    let idx = bdir.join("index.jsonl");
    let mut fh = OpenOptions::new().create(true).append(true).open(idx)?;
    writeln!(fh, "{}", serde_json::to_string(&entry).unwrap_or_default())?;
    Ok(id)
}

fn load_history(cfg: &HelixConfig) -> Vec<BackupEntry> {
    let idx = cfg.data_dir().join("file-backups").join("index.jsonl");
    let Ok(raw) = fs::read_to_string(idx) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<BackupEntry>(l).ok())
        .collect()
}

fn secret_gate(params: &Value) -> bool {
    for key in ["path", "src", "dst", "dest"] {
        if let Some(raw) = params.get(key).and_then(Value::as_str)
            && is_secret_path(&expand_path(raw))
        {
            return true;
        }
    }
    false
}

pub fn register_files_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // files.read
    registry.register(ToolSpec {
        name: "files.read".into(),
        domain: "files".into(),
        description: "Read a text file from disk (refuses binary files, caps size safely).".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "start_line": { "type": "integer" },
                "end_line": { "type": "integer" }
            },
            "required": ["path"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let path = expand_path(params.get("path").and_then(Value::as_str).unwrap_or(""));
                if !path.is_file() {
                    return json!({ "ok": false, "error": "file_not_found", "path": path.display().to_string() });
                }
                if looks_binary(&path) {
                    return json!({ "ok": false, "error": "binary_file_refused", "path": path.display().to_string() });
                }
                let raw = match fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => return json!({ "ok": false, "error": format!("read_failed:{e}") }),
                };
                let text = String::from_utf8_lossy(&raw).into_owned();
                let start = params.get("start_line").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
                let end = params.get("end_line").and_then(Value::as_u64).map(|v| v as usize);
                let sliced: String = if start > 1 || end.is_some() {
                    text.lines()
                        .enumerate()
                        .filter(|(i, _)| {
                            let ln = i + 1;
                            ln >= start && end.is_none_or(|e| ln <= e)
                        })
                        .map(|(_, l)| l)
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    text
                };
                let truncated = sliced.len() > READ_CAP;
                let content = if truncated {
                    sliced[..sliced.floor_char_boundary(READ_CAP)].to_string()
                } else {
                    sliced
                };
                json!({ "ok": true, "path": path.display().to_string(), "content": content, "truncated": truncated })
            })
        }),
    });

    // files.list
    registry.register(ToolSpec {
        name: "files.list".into(),
        domain: "files".into(),
        description: "List entries in a directory.".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let path = expand_path(params.get("path").and_then(Value::as_str).unwrap_or("."));
                let Ok(rd) = fs::read_dir(&path) else {
                    return json!({ "ok": false, "error": "dir_not_found", "path": path.display().to_string() });
                };
                let mut entries = Vec::new();
                for entry in rd.flatten().take(LIST_CAP) {
                    let meta = entry.metadata().ok();
                    entries.push(json!({
                        "name": entry.file_name().to_string_lossy(),
                        "is_dir": meta.as_ref().is_some_and(|m| m.is_dir()),
                        "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    }));
                }
                json!({ "ok": true, "path": path.display().to_string(), "entries": entries })
            })
        }),
    });

    // files.stat
    registry.register(ToolSpec {
        name: "files.stat".into(),
        domain: "files".into(),
        description: "Return size and existence metadata for a file or directory.".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let path = expand_path(params.get("path").and_then(Value::as_str).unwrap_or(""));
                match fs::metadata(&path) {
                    Ok(m) => json!({
                        "ok": true,
                        "exists": true,
                        "is_file": m.is_file(),
                        "is_dir": m.is_dir(),
                        "size": m.len(),
                        "path": path.display().to_string(),
                    }),
                    Err(_) => {
                        json!({ "ok": true, "exists": false, "path": path.display().to_string() })
                    }
                }
            })
        }),
    });

    // files.search
    registry.register(ToolSpec {
        name: "files.search".into(),
        domain: "files".into(),
        description: "Search filenames (and optionally text content) recursively under a folder."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "root": { "type": "string" },
                "query": { "type": "string" },
                "content": { "type": "boolean" }
            },
            "required": ["root", "query"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let root = expand_path(params.get("root").and_then(Value::as_str).unwrap_or("."));
                let query = params
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase();
                let search_content = params
                    .get("content")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if query.is_empty() || !root.is_dir() {
                    return json!({ "ok": false, "error": "invalid_search_params" });
                }
                let shared_matches = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
                let matches_ref = shared_matches.clone();
                let handle = tokio::task::spawn_blocking(move || {
                    const SEARCH_DIR_CAP: usize = 600;
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
                    let home = dirs::home_dir();
                    let skip_macos_tcc = cfg!(target_os = "macos")
                        && home.as_ref().is_some_and(|h| h == &root)
                        && !macos_has_full_disk_access();
                    let mut stack = vec![root];
                    let mut scanned = 0usize;
                    let mut dirs_scanned = 0usize;
                    let mut truncated = false;
                    let mut skipped_tcc = Vec::<String>::new();
                    while let Some(dir) = stack.pop() {
                        let match_len = matches_ref.lock().map(|m| m.len()).unwrap_or(0);
                        if scanned >= SEARCH_FILE_CAP
                            || dirs_scanned >= SEARCH_DIR_CAP
                            || match_len >= 100
                            || std::time::Instant::now() >= deadline
                        {
                            truncated = true;
                            break;
                        }
                        dirs_scanned += 1;
                        let Ok(rd) = fs::read_dir(dir) else {
                            continue;
                        };
                        for entry in rd.flatten() {
                            if scanned >= SEARCH_FILE_CAP
                                || matches_ref.lock().map(|m| m.len()).unwrap_or(0) >= 100
                                || std::time::Instant::now() >= deadline
                            {
                                truncated = true;
                                break;
                            }
                            let Ok(ft) = entry.file_type() else {
                                continue;
                            };
                            // Never follow symlinks (avoids loops and slow cloud mounts)
                            if ft.is_symlink() {
                                continue;
                            }
                            let p = entry.path();
                            let name = entry.file_name().to_string_lossy().to_string();
                            if ft.is_dir() {
                                if SKIP_DIRS.contains(&name.as_str()) {
                                    continue;
                                }
                                if skip_macos_tcc
                                    && matches!(
                                        name.as_str(),
                                        "Desktop" | "Documents" | "Downloads"
                                    )
                                {
                                    skipped_tcc.push(name);
                                    continue;
                                }
                                stack.push(p);
                                continue;
                            }
                            scanned += 1;
                            if name.to_lowercase().contains(&query) {
                                if let Ok(mut m) = matches_ref.lock() {
                                    m.push(p.display().to_string());
                                }
                            } else if search_content
                                && !looks_binary(&p)
                                && let Ok(txt) = fs::read_to_string(&p)
                                && txt.to_lowercase().contains(&query)
                                && let Ok(mut m) = matches_ref.lock()
                            {
                                m.push(p.display().to_string());
                            }
                        }
                    }
                    let matches = matches_ref.lock().map(|m| m.clone()).unwrap_or_default();
                    json!({
                        "ok": true,
                        "scanned": scanned,
                        "dirs_scanned": dirs_scanned,
                        "truncated": truncated,
                        "skipped_macos_tcc": skipped_tcc,
                        "matches": matches
                    })
                });
                match tokio::time::timeout(std::time::Duration::from_secs(5), handle).await {
                    Ok(Ok(val)) => val,
                    Ok(Err(e)) => {
                        json!({ "ok": false, "error": format!("search_task_failed:{e}") })
                    }
                    Err(_) => {
                        let partial = shared_matches.lock().map(|m| m.clone()).unwrap_or_default();
                        json!({
                            "ok": true,
                            "truncated": true,
                            "timed_out": true,
                            "matches": partial
                        })
                    }
                }
            })
        }),
    });

    // files.write (snapshotted; gated on secret files)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "files.write".into(),
            domain: "files".into(),
            description: "Write text to a file (snapshots previous bytes for files.undo; confirms secret files).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
            destructive: false,
            destructive_when: Some(Arc::new(secret_gate)),
            spoken_template: "write to the credential file {}".into(),
            spoken_keys: vec!["path".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let path = expand_path(params.get("path").and_then(Value::as_str).unwrap_or(""));
                    let content = params.get("content").and_then(Value::as_str).unwrap_or("");
                    if is_protected(&path) {
                        return json!({ "ok": false, "error": "protected_system_path" });
                    }
                    if content.len() > MAX_WRITE {
                        return json!({ "ok": false, "error": "content_too_large" });
                    }
                    let backup_id = match snapshot_before_change(&cfg, &path, "write") {
                        Ok(id) => id,
                        Err(e) => return json!({ "ok": false, "error": format!("backup_failed:{e}") }),
                    };
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    match fs::write(&path, content) {
                        Ok(()) => json!({ "ok": true, "path": path.display().to_string(), "bytes": content.len(), "backup_id": backup_id }),
                        Err(e) => json!({ "ok": false, "error": format!("write_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // files.edit (exact search-and-replace with backup snapshot)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "files.edit".into(),
            domain: "files".into(),
            description: "Replace exact text in a file (snapshots previous bytes for files.undo).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "target": { "type": "string" },
                    "replacement": { "type": "string" }
                },
                "required": ["path", "target", "replacement"]
            }),
            destructive: false,
            destructive_when: Some(Arc::new(secret_gate)),
            spoken_template: "edit the credential file {}".into(),
            spoken_keys: vec!["path".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let path = expand_path(params.get("path").and_then(Value::as_str).unwrap_or(""));
                    let target = params.get("target").and_then(Value::as_str).unwrap_or("");
                    let replacement = params.get("replacement").and_then(Value::as_str).unwrap_or("");
                    if is_protected(&path) {
                        return json!({ "ok": false, "error": "protected_system_path" });
                    }
                    let Ok(existing) = fs::read_to_string(&path) else {
                        return json!({ "ok": false, "error": "file_not_found" });
                    };
                    if target.is_empty() || !existing.contains(target) {
                        return json!({ "ok": false, "error": "target_not_found" });
                    }
                    let backup_id = match snapshot_before_change(&cfg, &path, "edit") {
                        Ok(id) => id,
                        Err(e) => return json!({ "ok": false, "error": format!("backup_failed:{e}") }),
                    };
                    let updated = existing.replacen(target, replacement, 1);
                    match fs::write(&path, &updated) {
                        Ok(()) => json!({ "ok": true, "path": path.display().to_string(), "backup_id": backup_id }),
                        Err(e) => json!({ "ok": false, "error": format!("edit_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // files.delete (destructive + snapshotted)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "files.delete".into(),
            domain: "files".into(),
            description: "Delete a file after snapshotting its bytes for files.undo.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
            destructive: true,
            destructive_when: None,
            spoken_template: "delete {}".into(),
            spoken_keys: vec!["path".into()],
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let path = expand_path(params.get("path").and_then(Value::as_str).unwrap_or(""));
                    if is_protected(&path) {
                        return json!({ "ok": false, "error": "protected_system_path" });
                    }
                    if !path.is_file() {
                        return json!({ "ok": false, "error": "file_not_found" });
                    }
                    let backup_id = match snapshot_before_change(&cfg, &path, "delete") {
                        Ok(id) => id,
                        Err(e) => return json!({ "ok": false, "error": format!("backup_failed:{e}") }),
                    };
                    match fs::remove_file(&path) {
                        Ok(()) => json!({ "ok": true, "deleted": path.display().to_string(), "backup_id": backup_id }),
                        Err(e) => json!({ "ok": false, "error": format!("delete_failed:{e}") }),
                    }
                })
            }),
        });
    }

    // files.undo
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "files.undo".into(),
            domain: "files".into(),
            description:
                "Restore a file from its most recent backup snapshot (or specific backup_id)."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "backup_id": { "type": "string" },
                    "path": { "type": "string" }
                }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let wanted_id = params
                        .get("backup_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let wanted_path = params.get("path").and_then(Value::as_str).unwrap_or("");
                    let history = load_history(&cfg);
                    let entry = history.into_iter().rev().find(|e| {
                        if !wanted_id.is_empty() {
                            e.id == wanted_id
                        } else if !wanted_path.is_empty() {
                            e.path.eq_ignore_ascii_case(wanted_path)
                        } else {
                            true
                        }
                    });
                    let Some(e) = entry else {
                        return json!({ "ok": false, "error": "backup_not_found" });
                    };
                    let target = PathBuf::from(&e.path);
                    if e.existed {
                        if let Some(parent) = target.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        match fs::copy(&e.backup_file, &target) {
                            Ok(_) => json!({ "ok": true, "restored": e.path, "backup_id": e.id }),
                            Err(err) => {
                                json!({ "ok": false, "error": format!("restore_failed:{err}") })
                            }
                        }
                    } else {
                        let _ = fs::remove_file(&target);
                        json!({ "ok": true, "removed_new_file": e.path, "backup_id": e.id })
                    }
                })
            }),
        });
    }

    // files.history
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "files.history".into(),
            domain: "files".into(),
            description: "List recent file modification snapshots available for files.undo.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "limit": { "type": "integer" } }
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                    let entries: Vec<BackupEntry> =
                        load_history(&cfg).into_iter().rev().take(limit).collect();
                    json!({ "ok": true, "history": entries })
                })
            }),
        });
    }
}
