//! Clean, fast, read-only migrator from legacy `jarvis.db` into Helix `helix.db`.
//!
//! Drops OneDrive sync conflict-storm topics (`*-laptop-*`, `*-mac-mini-*`, `conflict-copy`),
//! superseded rows, and diagnostic test sessions. Batches turn inserts in one transaction.

use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::Result;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::knowledge::store::{KnowledgeStore, normalize_slug};

const HUMAN_SESSIONS: &[&str] = &["dashboard", "voice", "mobile"];

fn conflict_slug_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:-(?:laptop|desktop|mac-mini)|mac-mini|conflict(?:ed)?-copy)")
            .expect("valid")
    })
}

pub fn is_conflict_slug(slug: &str) -> bool {
    conflict_slug_re().is_match(slug)
}

pub fn is_human_session(session_id: &str) -> bool {
    let sid = session_id.trim().to_lowercase();
    if HUMAN_SESSIONS.contains(&sid.as_str()) {
        return true;
    }
    if let Some((_, inner)) = sid.split_once(':') {
        return HUMAN_SESSIONS.contains(&inner);
    }
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationReport {
    pub ok: bool,
    pub dry_run: bool,
    pub source: String,
    pub memories_imported: usize,
    pub memories_skipped: usize,
    pub topics_imported: usize,
    pub topics_superseded_dropped: usize,
    pub topics_conflict_dropped: usize,
    pub turns_imported: usize,
    pub turns_skipped: usize,
}

fn table_set(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<HashSet<_>, _>>()?;
    Ok(names)
}

fn col_set(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<HashSet<_>, _>>()?;
    Ok(cols)
}

pub fn migrate_from_jarvis(
    source_db: &Path,
    target: &KnowledgeStore,
    include_turns: bool,
    dry_run: bool,
) -> Result<MigrationReport> {
    if !source_db.is_file() {
        anyhow::bail!("source database not found: {}", source_db.display());
    }

    let src = Connection::open_with_flags(source_db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tables = table_set(&src)?;

    let mut report = MigrationReport {
        ok: true,
        dry_run,
        source: source_db.display().to_string(),
        memories_imported: 0,
        memories_skipped: 0,
        topics_imported: 0,
        topics_superseded_dropped: 0,
        topics_conflict_dropped: 0,
        turns_imported: 0,
        turns_skipped: 0,
    };

    // 1. Active atomic memories
    if tables.contains("memories") {
        let cols = col_set(&src, "memories")?;
        let where_clause = if cols.contains("status") {
            "WHERE status = 'active'"
        } else {
            ""
        };
        let mut stmt = src.prepare(&format!(
            "SELECT id, kind, text, COALESCE(tags,''), COALESCE(source,'jarvis'), COALESCE(session_id,''), COALESCE(pinned,0), COALESCE(created_at,0), COALESCE(updated_at,0)
             FROM memories {where_clause}"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let text: String = r.get(2)?;
            let tags: String = r.get(3)?;
            let source: String = r.get(4)?;
            let session_id: String = r.get(5)?;
            let pinned: i64 = r.get(6)?;
            let created_at: f64 = r.get(7)?;
            let updated_at: f64 = r.get(8)?;

            if text.trim().is_empty() || text.to_lowercase().contains("test-vault-stall-check") {
                report.memories_skipped += 1;
                continue;
            }
            if dry_run {
                report.memories_imported += 1;
                continue;
            }
            let res = target.remember(
                &text,
                &kind,
                &tags,
                &source,
                &session_id,
                pinned != 0,
                "",
                Some(&id),
                (created_at > 0.0).then_some(created_at),
                (updated_at > 0.0).then_some(updated_at),
            )?;
            if res.ok {
                report.memories_imported += 1;
            } else {
                report.memories_skipped += 1;
            }
        }
    }

    // 2. Clean active topics only (drop conflict copies & superseded ghosts)
    if tables.contains("topics") {
        let cols = col_set(&src, "topics")?;
        let status_expr = if cols.contains("status") {
            "COALESCE(status, 'active')"
        } else {
            "'active'"
        };
        let mut stmt = src.prepare(&format!(
            "SELECT slug, title, body, COALESCE(created_at,0), COALESCE(updated_at,0), {status_expr} FROM topics"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let title: String = r.get(1)?;
            let body: String = r.get(2)?;
            let created_at: f64 = r.get(3)?;
            let updated_at: f64 = r.get(4)?;
            let status: String = r.get(5)?;

            if status.to_lowercase() != "active" {
                report.topics_superseded_dropped += 1;
                continue;
            }
            if is_conflict_slug(&slug) {
                report.topics_conflict_dropped += 1;
                continue;
            }
            let norm = normalize_slug(&slug);
            if norm.is_empty() {
                report.topics_conflict_dropped += 1;
                continue;
            }
            if dry_run {
                report.topics_imported += 1;
                continue;
            }
            let res = target.upsert_topic(
                &norm,
                if title.trim().is_empty() {
                    &norm
                } else {
                    &title
                },
                &body,
                (created_at > 0.0).then_some(created_at),
                (updated_at > 0.0).then_some(updated_at),
            )?;
            if res.ok {
                report.topics_imported += 1;
            }
        }
    }

    // 3. Human conversation turns (batched in one SQLite transaction for instant speed)
    if include_turns && tables.contains("turns") {
        let mut stmt = src.prepare(
            "SELECT session_id, role, text, COALESCE(created_at,0) FROM turns ORDER BY created_at ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut batch = Vec::new();
        while let Some(r) = rows.next()? {
            let sid: String = r.get(0)?;
            let role: String = r.get(1)?;
            let text: String = r.get(2)?;
            let ts: f64 = r.get(3)?;
            if !is_human_session(&sid)
                || (role != "user" && role != "assistant")
                || text.trim().is_empty()
            {
                report.turns_skipped += 1;
                continue;
            }
            let ch = if sid.ends_with("voice") {
                "voice"
            } else {
                "chat"
            }
            .to_string();
            batch.push((sid, ch, role, text, ts));
        }
        if dry_run {
            report.turns_imported = batch.len();
        } else if !batch.is_empty() {
            report.turns_imported = target.log_turns_bulk(&batch)?;
        }
    }

    Ok(report)
}
