//! Single-writer Git-backed Markdown exporter (replaces OneDrive + Obsidian dual-writes).
//!
//! Exports active topics and memories from `helix.db` into plain Markdown files with
//! deterministic YAML frontmatter, skips identical writes to avoid churn, prunes
//! retired notes, and commits cleanly to a local Git repository (with optional push).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::knowledge::store::{KnowledgeStore, MemoryRecord, TopicRecord};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReport {
    pub ok: bool,
    pub export_dir: String,
    pub written: usize,
    pub unchanged: usize,
    pub pruned: usize,
    pub committed: bool,
    pub pushed: bool,
    pub commit_message: String,
}

fn iso_date(epoch: f64) -> String {
    DateTime::<Utc>::from_timestamp(epoch as i64, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".into())
}

fn yaml_escape(s: &str) -> String {
    let flat = s.replace('\n', " ").replace('"', "\\\"");
    format!("\"{flat}\"")
}

fn render_memory(m: &MemoryRecord) -> String {
    format!(
        "---\nid: {}\nkind: {}\npinned: {}\ntags: {}\nupdated: {}\n---\n\n{}\n",
        yaml_escape(&m.id),
        yaml_escape(&m.kind),
        m.pinned,
        yaml_escape(&m.tags),
        yaml_escape(&iso_date(m.updated_at)),
        m.text.trim()
    )
}

fn render_topic(t: &TopicRecord) -> String {
    format!(
        "---\nid: {}\nslug: {}\ntitle: {}\nupdated: {}\n---\n\n# {}\n\n{}\n",
        yaml_escape(&t.id),
        yaml_escape(&t.slug),
        yaml_escape(&t.title),
        yaml_escape(&iso_date(t.updated_at)),
        t.title.trim(),
        t.body.trim()
    )
}

fn render_index(topics: &[TopicRecord], memories: &[MemoryRecord]) -> String {
    let mut lines = vec![
        "# Helix Knowledge Base".to_string(),
        String::new(),
        format!(
            "Exported cleanly from `helix.db` ({} active topics, {} active memories).",
            topics.len(),
            memories.len()
        ),
        String::new(),
        "## Topics".to_string(),
        String::new(),
        "| Slug | Title | Updated |".to_string(),
        "|---|---|---|".to_string(),
    ];
    for t in topics {
        lines.push(format!(
            "| [{}](topics/{}.md) | {} | {} |",
            t.slug,
            t.slug,
            t.title.replace('|', "/"),
            iso_date(t.updated_at)
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn write_if_changed(path: &Path, content: &str) -> Result<bool> {
    if let Ok(existing) = std::fs::read_to_string(path)
        && existing == content
    {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content).with_context(|| format!("failed writing {}", path.display()))?;
    Ok(true)
}

fn collect_md_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_md_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(bool, String)> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .with_context(|| format!("failed spawning git {:?}", args))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text.trim().to_string()))
}

pub fn export_to_git_markdown(
    store: &KnowledgeStore,
    export_dir: &Path,
    auto_commit: bool,
    auto_push: bool,
) -> Result<ExportReport> {
    std::fs::create_dir_all(export_dir)
        .with_context(|| format!("failed creating {}", export_dir.display()))?;

    let topics = store.list_topics()?;
    let memories = store.list_active_memories()?;

    let mut expected: BTreeSet<PathBuf> = BTreeSet::new();
    let mut written = 0usize;
    let mut unchanged = 0usize;

    for t in &topics {
        let mut rel = PathBuf::from("topics");
        for seg in t.slug.split('/') {
            rel.push(seg);
        }
        rel.set_extension("md");
        let abs = export_dir.join(&rel);
        expected.insert(abs.clone());
        if write_if_changed(&abs, &render_topic(t))? {
            written += 1;
        } else {
            unchanged += 1;
        }
    }

    for m in &memories {
        let abs = export_dir
            .join("memories")
            .join(&m.kind)
            .join(format!("{}.md", m.id));
        expected.insert(abs.clone());
        if write_if_changed(&abs, &render_memory(m))? {
            written += 1;
        } else {
            unchanged += 1;
        }
    }

    let index_path = export_dir.join("README.md");
    expected.insert(index_path.clone());
    if write_if_changed(&index_path, &render_index(&topics, &memories))? {
        written += 1;
    } else {
        unchanged += 1;
    }

    // Prune stale Markdown files under topics/ and memories/
    let mut pruned = 0usize;
    for sub in ["topics", "memories"] {
        let sub_dir = export_dir.join(sub);
        let mut existing_files = Vec::new();
        collect_md_files(&sub_dir, &mut existing_files);
        for file in existing_files {
            if !expected.contains(&file) && std::fs::remove_file(&file).is_ok() {
                pruned += 1;
            }
        }
    }

    let mut committed = false;
    let mut pushed = false;
    let mut commit_message = String::new();

    if auto_commit {
        if !export_dir.join(".git").exists() {
            let _ = run_git(export_dir, &["init"]);
            let _ = run_git(export_dir, &["config", "user.name", "Helix"]);
            let _ = run_git(export_dir, &["config", "user.email", "helix@local"]);
        }
        let _ = run_git(export_dir, &["add", "-A"]);
        let (_, status_out) = run_git(export_dir, &["status", "--porcelain"])?;
        if !status_out.is_empty() {
            commit_message = format!(
                "helix: sync knowledge ({} written, {} pruned)",
                written, pruned
            );
            let (ok, _) = run_git(export_dir, &["commit", "-m", &commit_message])?;
            committed = ok;
            if committed && auto_push {
                let (push_ok, _) = run_git(export_dir, &["push"])?;
                pushed = push_ok;
            }
        }
    }

    Ok(ExportReport {
        ok: true,
        export_dir: export_dir.display().to_string(),
        written,
        unchanged,
        pruned,
        committed,
        pushed,
        commit_message,
    })
}
