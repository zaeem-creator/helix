//! Automated Knowledge Inbox ingester.
//!
//! Drop a Markdown file or folder (such as `Jarvis memory update 2026-11-18`) into
//! `data/inbox/` or point `helix knowledge ingest <path>` at it. Helix cleanly:
//! - Extracts `## Facts worth keeping` bullet lists from README manifests as atomic memories.
//! - Merges `*- add.md` operational update files into their target topic note idempotently.
//! - Imports new Markdown notes as clean hierarchical living topics (stripping date prefixes).
//! - Tracks content hashes in SQLite so re-runs skip already-ingested files cleanly.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::knowledge::store::{KnowledgeStore, normalize_slug};
use crate::knowledge::vectors::text_fingerprint;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxReport {
    pub ok: bool,
    pub source: String,
    pub files_scanned: usize,
    pub files_skipped_unchanged: usize,
    pub topics_created: usize,
    pub topics_updated: usize,
    pub memories_added: usize,
    pub slugs: Vec<String>,
}

fn date_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}[\s_-]+").expect("valid"))
}

fn add_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s*[-_]\s*add$").expect("valid"))
}

fn h1_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^#\s+(.+)$").expect("valid"))
}

fn strip_frontmatter(raw: &str) -> (Option<String>, Option<String>, String) {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with("---") {
        return (None, None, raw.to_string());
    }
    let rest = &trimmed[3..];
    let Some(end_idx) = rest.find("\n---") else {
        return (None, None, raw.to_string());
    };
    let fm = &rest[..end_idx];
    let body = rest[end_idx + 4..].trim_start().to_string();
    let mut title = None;
    let mut slug = None;
    for line in fm.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if !val.is_empty() {
                if key == "title" {
                    title = Some(val);
                } else if key == "slug" {
                    slug = Some(val);
                }
            }
        }
    }
    (title, slug, body)
}

fn extract_facts_section(body: &str) -> Vec<String> {
    let mut in_facts = false;
    let mut bullets: Vec<String> = Vec::new();
    let mut current = String::new();

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            if in_facts {
                break;
            }
            if trimmed.to_lowercase().contains("facts worth keeping")
                || trimmed.to_lowercase().contains("memories")
            {
                in_facts = true;
            }
            continue;
        }
        if !in_facts {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            if !current.is_empty() {
                bullets.push(current.trim().to_string());
            }
            current = rest.trim().to_string();
        } else if !trimmed.is_empty() && !current.is_empty() {
            current.push(' ');
            current.push_str(trimmed);
        } else if trimmed.is_empty() && !current.is_empty() {
            bullets.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.is_empty() {
        bullets.push(current.trim().to_string());
    }
    bullets
}

fn collect_inbox_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if matches!(
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_lowercase)
                .as_deref(),
            Some("md" | "txt")
        ) {
            out.push(path.to_path_buf());
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        collect_inbox_files(&p, out);
    }
}

fn derive_slug_and_mode(base: &Path, file: &Path, fm_slug: Option<String>) -> (String, bool) {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("note");
    let is_merge = add_suffix_re().is_match(stem);

    if let Some(s) = fm_slug {
        return (normalize_slug(&s), is_merge);
    }

    let rel = file.strip_prefix(base).unwrap_or(file);
    let mut segs: Vec<String> = Vec::new();
    if let Some(parent) = rel.parent() {
        for comp in parent.components() {
            let s = comp.as_os_str().to_string_lossy().to_string();
            let cleaned = s.replace("Operations updates", "operations");
            if !cleaned.is_empty() {
                segs.push(cleaned);
            }
        }
    }
    let clean_stem = add_suffix_re().replace(stem, "");
    let clean_stem = date_prefix_re().replace(&clean_stem, "");
    segs.push(clean_stem.trim().to_string());
    (normalize_slug(&segs.join("/")), is_merge)
}

fn derive_title(file: &Path, fm_title: Option<String>, body: &str) -> String {
    if let Some(t) = fm_title {
        return t;
    }
    if let Some(caps) = h1_re().captures(body)
        && let Some(m) = caps.get(1)
    {
        return m.as_str().trim().to_string();
    }
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled");
    let clean = add_suffix_re().replace(stem, "");
    let clean = date_prefix_re().replace(&clean, "");
    clean.trim().to_string()
}

pub fn ingest_path(store: &KnowledgeStore, source: &Path, dry_run: bool) -> Result<InboxReport> {
    if !source.exists() {
        anyhow::bail!("inbox source does not exist: {}", source.display());
    }
    let mut files = Vec::new();
    collect_inbox_files(source, &mut files);
    let base = if source.is_dir() {
        source
    } else {
        source.parent().unwrap_or(source)
    };

    let mut report = InboxReport {
        ok: true,
        source: source.display().to_string(),
        files_scanned: files.len(),
        files_skipped_unchanged: 0,
        topics_created: 0,
        topics_updated: 0,
        memories_added: 0,
        slugs: Vec::new(),
    };

    for file in files {
        let raw = std::fs::read_to_string(&file)
            .with_context(|| format!("failed reading {}", file.display()))?;
        let rel_key = file
            .strip_prefix(base)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let hash = text_fingerprint(&raw);
        if store.inbox_seen(&rel_key, &hash)? {
            report.files_skipped_unchanged += 1;
            continue;
        }

        let (fm_title, fm_slug, body) = strip_frontmatter(&raw);
        let lower_name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();

        // README manifests: extract durable fact bullets into atomic memories
        if lower_name.starts_with("readme") {
            let facts = extract_facts_section(&body);
            for fact in facts {
                if dry_run {
                    report.memories_added += 1;
                    continue;
                }
                let res = store.remember(
                    &fact, "fact", "inbox", "inbox", "", false, "", None, None, None,
                )?;
                if res.ok && !res.duplicate {
                    report.memories_added += 1;
                }
            }
            if !dry_run {
                store.mark_inbox_seen(&rel_key, &hash)?;
            }
            continue;
        }

        let (slug, is_merge) = derive_slug_and_mode(base, &file, fm_slug);
        if slug.is_empty() {
            continue;
        }
        let title = derive_title(&file, fm_title, &body);
        let cleaned_body = body.trim().to_string();
        if cleaned_body.is_empty() {
            continue;
        }

        if dry_run {
            if store.read_topic(&slug)?.is_some() {
                report.topics_updated += 1;
            } else {
                report.topics_created += 1;
            }
            report.slugs.push(slug);
            continue;
        }

        let final_body = if is_merge {
            if let Some(existing) = store.read_topic(&slug)? {
                if existing.body.contains(&cleaned_body) {
                    existing.body
                } else {
                    format!("{}\n\n---\n\n{}", cleaned_body, existing.body.trim())
                }
            } else {
                cleaned_body
            }
        } else {
            cleaned_body
        };

        let res = store.upsert_topic(&slug, &title, &final_body, None, None)?;
        if res.created {
            report.topics_created += 1;
        } else if res.updated {
            report.topics_updated += 1;
        }
        report.slugs.push(slug);
        store.mark_inbox_seen(&rel_key, &hash)?;
    }

    Ok(report)
}
