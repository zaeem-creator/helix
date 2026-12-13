//! Authoritative SQLite + FTS5 Knowledge Base for Helix.
//!
//! Single-writer SQLite store on Core (`data/helix.db`). Uses bundled SQLite with
//! WAL mode and FTS5 porter stemming. Phase 1 adds `sqlite-vec` vectors and Git
//! Markdown export directly on top of this schema.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};
use chrono::Utc;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

pub use super::schema::{
    KnowledgeStats, MEMORY_KINDS, MemoryRecord, ProjectRecord, RememberOutcome, ReminderRecord,
    TopicRecord, TurnRecord, UpsertTopicOutcome,
};

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "you", "your", "that", "this", "with", "what", "when", "was", "are",
    "can", "did", "does", "have", "has", "had", "not", "but", "how", "why", "who", "him", "her",
    "his", "she", "they", "them", "our", "from", "into", "about", "just", "get", "got", "any",
    "all", "out", "of", "is", "in", "on", "at", "to", "it", "as", "be", "by", "or", "an", "am",
    "we", "do", "if", "so", "no", "up", "my", "me", "he", "us", "its", "were", "will", "would",
    "should", "could", "there", "than", "then", "some", "tell", "know", "need", "want", "make",
    "like", "use",
];

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z0-9_]{2,}").expect("valid"))
}

fn slug_bad_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9/_-]+").expect("valid"))
}

fn multi_dash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-+").expect("valid"))
}

pub fn fts_query(text: &str) -> String {
    let stop: HashSet<&str> = STOP_WORDS.iter().copied().collect();
    let mut seen = Vec::new();
    for m in token_re().find_iter(&text.to_lowercase()) {
        let tok = m.as_str();
        if stop.contains(tok) || seen.iter().any(|s: &String| s == tok) {
            continue;
        }
        seen.push(tok.to_string());
        if seen.len() >= 12 {
            break;
        }
    }
    seen.into_iter()
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub fn normalize_slug(raw: &str) -> String {
    let lowered = raw
        .trim()
        .to_lowercase()
        .replace('\\', "/")
        .replace(' ', "-");
    let cleaned = slug_bad_re().replace_all(&lowered, "-");
    let parts: Vec<String> = cleaned
        .split('/')
        .map(|p| {
            multi_dash_re()
                .replace_all(p, "-")
                .trim_matches('-')
                .to_string()
        })
        .filter(|p| !p.is_empty())
        .collect();
    let joined = parts.join("/");
    if joined.len() > 120 {
        joined[..joined.floor_char_boundary(120)]
            .trim_end_matches('-')
            .to_string()
    } else {
        joined
    }
}

fn now_epoch() -> f64 {
    Utc::now().timestamp_millis() as f64 / 1000.0
}

fn new_id(prefix: &str) -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", &raw[..12])
}

#[derive(Clone)]
pub struct KnowledgeStore {
    db_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl KnowledgeStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed creating {}", parent.display()))?;
        }
        let conn = Connection::open(&db_path)
            .with_context(|| format!("failed opening {}", db_path.display()))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS turns (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                channel TEXT NOT NULL DEFAULT 'chat',
                role TEXT NOT NULL,
                text TEXT NOT NULL,
                model TEXT NOT NULL DEFAULT '',
                created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(session_id, created_at);
            CREATE VIRTUAL TABLE IF NOT EXISTS turns_fts
                USING fts5(turn_id UNINDEXED, body, tokenize='porter unicode61');

            CREATE TABLE IF NOT EXISTS memories (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                text TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT 'user',
                session_id TEXT NOT NULL DEFAULT '',
                pinned INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'active',
                superseded_by TEXT NOT NULL DEFAULT '',
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts
                USING fts5(mem_id UNINDEXED, body, tokenize='porter unicode61');

            CREATE TABLE IF NOT EXISTS topics (
                id TEXT PRIMARY KEY,
                slug TEXT UNIQUE NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS topics_fts
                USING fts5(topic_id UNINDEXED, title, body, tokenize='porter unicode61');

            CREATE TABLE IF NOT EXISTS topic_revisions (
                id TEXT PRIMARY KEY,
                topic_id TEXT NOT NULL,
                slug TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                saved_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_topic_rev ON topic_revisions(topic_id, saved_at);

            CREATE TABLE IF NOT EXISTS embeddings (
                item_id TEXT NOT NULL,
                item_kind TEXT NOT NULL,
                model TEXT NOT NULL,
                text_hash TEXT NOT NULL,
                vec BLOB NOT NULL,
                updated_at REAL NOT NULL,
                PRIMARY KEY (item_id, item_kind, model)
            );
            CREATE INDEX IF NOT EXISTS idx_emb_kind_model ON embeddings(item_kind, model);

            CREATE TABLE IF NOT EXISTS distill_state (
                key TEXT PRIMARY KEY,
                value REAL NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session_resets (
                session_id TEXT PRIMARY KEY,
                reset_at REAL NOT NULL
            );

            CREATE TABLE IF NOT EXISTS inbox_ingested (
                file_key TEXT PRIMARY KEY,
                content_hash TEXT NOT NULL,
                ingested_at REAL NOT NULL
            );

            CREATE TABLE IF NOT EXISTS projects (
                slug TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                color TEXT NOT NULL DEFAULT '#38bdf8',
                icon TEXT NOT NULL DEFAULT 'folder',
                rules TEXT NOT NULL DEFAULT '',
                context TEXT NOT NULL DEFAULT '',
                repo_path TEXT NOT NULL DEFAULT '',
                topic_prefix TEXT NOT NULL DEFAULT '',
                default_tier TEXT NOT NULL DEFAULT '',
                sort_order INTEGER NOT NULL DEFAULT 100,
                updated_at REAL NOT NULL
            );

            CREATE TABLE IF NOT EXISTS reminders (
                id TEXT PRIMARY KEY,
                text TEXT NOT NULL,
                due_at REAL NOT NULL,
                repeat_hours INTEGER NOT NULL DEFAULT 0,
                agent_slug TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_reminders_due ON reminders(status, due_at);
            ",
        )?;
        let store = Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
        };
        let _ = store.seed_default_projects();
        Ok(store)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn log_turn(
        &self,
        session_id: &str,
        channel: &str,
        role: &str,
        text: &str,
        model: &str,
        created_at: Option<f64>,
    ) -> Result<String> {
        let tid = new_id("trn");
        let ts = created_at.unwrap_or_else(now_epoch);
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO turns (id, session_id, channel, role, text, model, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![tid, session_id, channel, role, text, model, ts],
        )?;
        conn.execute(
            "INSERT INTO turns_fts (turn_id, body) VALUES (?1,?2)",
            params![tid, text],
        )?;
        Ok(tid)
    }

    pub fn log_turns_bulk(&self, turns: &[(String, String, String, String, f64)]) -> Result<usize> {
        let mut conn = self.conn.lock().expect("db lock");
        let tx = conn.transaction()?;
        let mut count = 0usize;
        {
            let mut ins = tx.prepare(
                "INSERT INTO turns (id, session_id, channel, role, text, model, created_at) VALUES (?1,?2,?3,?4,?5,'',?6)",
            )?;
            let mut fts = tx.prepare("INSERT INTO turns_fts (turn_id, body) VALUES (?1,?2)")?;
            for (sid, ch, role, text, ts) in turns {
                let tid = new_id("trn");
                ins.execute(params![tid, sid, ch, role, text, ts])?;
                fts.execute(params![tid, text])?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn reset_session_history(&self, session_id: &str) -> Result<f64> {
        let now = now_epoch();
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT OR REPLACE INTO session_resets (session_id, reset_at) VALUES (?1, ?2)",
            params![session_id, now],
        )?;
        Ok(now)
    }

    pub fn last_turn_at(&self, session_id: &str) -> Result<Option<f64>> {
        let conn = self.conn.lock().expect("db lock");
        let reset_at: f64 = conn
            .query_row(
                "SELECT reset_at FROM session_resets WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .unwrap_or(0.0);
        let max_ts: Option<f64> = conn.query_row(
            "SELECT MAX(created_at) FROM turns WHERE session_id = ?1 AND created_at > ?2",
            params![session_id, reset_at],
            |r| r.get(0),
        )?;
        Ok(max_ts)
    }

    pub fn recent_turns(&self, session_id: &str, limit: i64) -> Result<Vec<TurnRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let reset_at: f64 = conn
            .query_row(
                "SELECT reset_at FROM session_resets WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .unwrap_or(0.0);
        let mut stmt = conn.prepare(
            "SELECT id, session_id, channel, role, text, model, created_at
             FROM turns WHERE session_id = ?1 AND created_at > ?2
             ORDER BY created_at DESC LIMIT ?3",
        )?;
        let mut rows = stmt
            .query_map(params![session_id, reset_at, limit], |r| {
                Ok(TurnRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    channel: r.get(2)?,
                    role: r.get(3)?,
                    text: r.get(4)?,
                    model: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    pub fn recent_elsewhere(
        &self,
        session_id: &str,
        since_ts: f64,
        limit: i64,
    ) -> Result<Vec<TurnRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT id, session_id, channel, role, text, model, created_at
             FROM turns WHERE session_id != ?1 AND created_at >= ?2
             ORDER BY created_at DESC LIMIT ?3",
        )?;
        let mut rows = stmt
            .query_map(params![session_id, since_ts, limit], |r| {
                Ok(TurnRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    channel: r.get(2)?,
                    role: r.get(3)?,
                    text: r.get(4)?,
                    model: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn remember(
        &self,
        text: &str,
        kind: &str,
        tags: &str,
        source: &str,
        session_id: &str,
        pinned: bool,
        supersedes: &str,
        mem_id: Option<&str>,
        created_at: Option<f64>,
        updated_at: Option<f64>,
    ) -> Result<RememberOutcome> {
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return Ok(RememberOutcome {
                ok: false,
                id: String::new(),
                duplicate: false,
                updated: false,
            });
        }
        let kind_clean = if MEMORY_KINDS.contains(&kind) {
            kind
        } else {
            "note"
        };
        let now = updated_at.unwrap_or_else(now_epoch);
        let conn = self.conn.lock().expect("db lock");

        if let Some(id) = mem_id
            && !id.is_empty()
        {
            let exists: Option<String> = conn
                .query_row(
                    "SELECT id FROM memories WHERE id = ?1 LIMIT 1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                conn.execute(
                    "UPDATE memories SET kind=?1, text=?2, tags=?3, pinned=?4, updated_at=?5 WHERE id=?6",
                    params![kind_clean, cleaned, tags, i64::from(pinned), now, id],
                )?;
                conn.execute("DELETE FROM memories_fts WHERE mem_id = ?1", params![id])?;
                conn.execute(
                    "INSERT INTO memories_fts (mem_id, body) VALUES (?1,?2)",
                    params![id, format!("{cleaned} {tags}")],
                )?;
                return Ok(RememberOutcome {
                    ok: true,
                    id: id.to_string(),
                    duplicate: false,
                    updated: true,
                });
            }
        }

        let dup: Option<String> = conn
            .query_row(
                "SELECT id FROM memories WHERE text = ?1 AND status = 'active' LIMIT 1",
                params![cleaned],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(dup_id) = dup {
            conn.execute(
                "UPDATE memories SET updated_at=?1, pinned=MAX(pinned, ?2) WHERE id=?3",
                params![now, i64::from(pinned), dup_id],
            )?;
            return Ok(RememberOutcome {
                ok: true,
                id: dup_id,
                duplicate: true,
                updated: false,
            });
        }

        let mid = mem_id
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| new_id("mem"));
        let created = created_at.unwrap_or(now).min(now);
        conn.execute(
            "INSERT INTO memories (id, kind, text, tags, source, session_id, pinned, status, superseded_by, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,'active','',?8,?9)",
            params![mid, kind_clean, cleaned, tags, source, session_id, i64::from(pinned), created, now],
        )?;
        conn.execute(
            "INSERT INTO memories_fts (mem_id, body) VALUES (?1,?2)",
            params![mid, format!("{cleaned} {tags}")],
        )?;
        if !supersedes.is_empty() && supersedes != mid {
            conn.execute(
                "UPDATE memories SET status='superseded', superseded_by=?1, updated_at=?2 WHERE id=?3 AND status='active'",
                params![mid, now, supersedes],
            )?;
        }
        Ok(RememberOutcome {
            ok: true,
            id: mid,
            duplicate: false,
            updated: false,
        })
    }

    pub fn recall_memories(&self, query: &str, limit: i64) -> Result<Vec<MemoryRecord>> {
        let q = fts_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT m.id, m.kind, m.text, m.tags, m.pinned, m.updated_at
             FROM memories_fts
             JOIN memories m ON m.id = memories_fts.mem_id
             WHERE memories_fts MATCH ?1 AND m.status = 'active'
             ORDER BY (bm25(memories_fts) - (m.pinned * 1.0)) ASC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![q, limit], |r| {
                Ok(MemoryRecord {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    text: r.get(2)?,
                    tags: r.get(3)?,
                    pinned: r.get::<_, i64>(4)? != 0,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_topic(
        &self,
        slug: &str,
        title: &str,
        body: &str,
        created_at: Option<f64>,
        updated_at: Option<f64>,
    ) -> Result<UpsertTopicOutcome> {
        let norm = normalize_slug(slug);
        if norm.is_empty() {
            return Ok(UpsertTopicOutcome {
                ok: false,
                id: String::new(),
                slug: String::new(),
                created: false,
                updated: false,
                unchanged: false,
            });
        }
        let now = updated_at.unwrap_or_else(now_epoch);
        let conn = self.conn.lock().expect("db lock");
        let existing: Option<(String, String, String)> = conn
            .query_row(
                "SELECT id, title, body FROM topics WHERE slug = ?1 LIMIT 1",
                params![norm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        if let Some((tid, old_title, old_body)) = existing {
            if old_title == title && old_body == body {
                return Ok(UpsertTopicOutcome {
                    ok: true,
                    id: tid,
                    slug: norm,
                    created: false,
                    updated: false,
                    unchanged: true,
                });
            }
            conn.execute(
                "INSERT INTO topic_revisions (id, topic_id, slug, title, body, saved_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![new_id("rev"), tid, norm, old_title, old_body, now],
            )?;
            conn.execute(
                "UPDATE topics SET title=?1, body=?2, status='active', updated_at=?3 WHERE id=?4",
                params![title, body, now, tid],
            )?;
            conn.execute("DELETE FROM topics_fts WHERE topic_id = ?1", params![tid])?;
            conn.execute(
                "INSERT INTO topics_fts (topic_id, title, body) VALUES (?1,?2,?3)",
                params![tid, title, body],
            )?;
            return Ok(UpsertTopicOutcome {
                ok: true,
                id: tid,
                slug: norm,
                created: false,
                updated: true,
                unchanged: false,
            });
        }

        let tid = new_id("top");
        let created = created_at.unwrap_or(now).min(now);
        conn.execute(
            "INSERT INTO topics (id, slug, title, body, status, created_at, updated_at) VALUES (?1,?2,?3,?4,'active',?5,?6)",
            params![tid, norm, title, body, created, now],
        )?;
        conn.execute(
            "INSERT INTO topics_fts (topic_id, title, body) VALUES (?1,?2,?3)",
            params![tid, title, body],
        )?;
        Ok(UpsertTopicOutcome {
            ok: true,
            id: tid,
            slug: norm,
            created: true,
            updated: false,
            unchanged: false,
        })
    }

    pub fn list_topics(&self) -> Result<Vec<TopicRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT id, slug, title, body, updated_at FROM topics WHERE status='active' ORDER BY slug ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(TopicRecord {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn read_topic(&self, slug: &str) -> Result<Option<TopicRecord>> {
        let norm = normalize_slug(slug);
        let conn = self.conn.lock().expect("db lock");
        conn.query_row(
            "SELECT id, slug, title, body, updated_at FROM topics WHERE slug = ?1 AND status='active' LIMIT 1",
            params![norm],
            |r| {
                Ok(TopicRecord {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn recall_topics(&self, query: &str, limit: i64) -> Result<Vec<TopicRecord>> {
        let q = fts_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT t.id, t.slug, t.title, t.body, t.updated_at
             FROM topics_fts
             JOIN topics t ON t.id = topics_fts.topic_id
             WHERE topics_fts MATCH ?1 AND t.status = 'active'
             ORDER BY bm25(topics_fts) ASC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![q, limit], |r| {
                Ok(TopicRecord {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn context_for(
        &self,
        query: &str,
        max_memories: i64,
        max_topic_chars: usize,
    ) -> Result<String> {
        let mems = self
            .recall_memories(query, max_memories)
            .unwrap_or_default();
        let topics = self.recall_topics(query, 1).unwrap_or_default();
        let mut sections = Vec::new();
        if !mems.is_empty() {
            let lines: Vec<String> = mems
                .iter()
                .map(|m| format!("- [{}] ({}) {}", m.kind, m.id, m.text))
                .collect();
            sections.push(format!("Atomic memories:\n{}", lines.join("\n")));
        }
        if let Some(top) = topics.first() {
            let trimmed = top.body.trim();
            let body = if trimmed.len() > max_topic_chars {
                let cut = trimmed.floor_char_boundary(max_topic_chars);
                format!("{}\n...(truncated)", &trimmed[..cut])
            } else {
                trimmed.to_string()
            };
            sections.push(format!(
                "Topic note ({} - {}):\n{body}",
                top.slug, top.title
            ));
        }
        Ok(sections.join("\n\n"))
    }

    pub fn stats(&self) -> Result<KnowledgeStats> {
        let conn = self.conn.lock().expect("db lock");
        Ok(KnowledgeStats {
            turns: conn.query_row("SELECT COUNT(*) FROM turns", [], |r| r.get(0))?,
            memories_active: conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE status='active'",
                [],
                |r| r.get(0),
            )?,
            memories_total: conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?,
            topics_active: conn.query_row(
                "SELECT COUNT(*) FROM topics WHERE status='active'",
                [],
                |r| r.get(0),
            )?,
        })
    }

    pub fn list_active_memories(&self) -> Result<Vec<MemoryRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT id, kind, text, tags, pinned, updated_at
             FROM memories WHERE status = 'active'
             ORDER BY pinned DESC, updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MemoryRecord {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    text: r.get(2)?,
                    tags: r.get(3)?,
                    pinned: r.get::<_, i64>(4)? != 0,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_memory(&self, id: &str) -> Result<Option<MemoryRecord>> {
        let conn = self.conn.lock().expect("db lock");
        conn.query_row(
            "SELECT id, kind, text, tags, pinned, updated_at FROM memories WHERE id = ?1 AND status = 'active' LIMIT 1",
            params![id],
            |r| {
                Ok(MemoryRecord {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    text: r.get(2)?,
                    tags: r.get(3)?,
                    pinned: r.get::<_, i64>(4)? != 0,
                    updated_at: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn archive_memory(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db lock");
        let changed = conn.execute(
            "UPDATE memories SET status = 'archived', updated_at = ?1 WHERE id = ?2 AND status = 'active'",
            params![now_epoch(), id],
        )?;
        Ok(changed > 0)
    }

    pub fn get_topic_by_id(&self, id: &str) -> Result<Option<TopicRecord>> {
        let conn = self.conn.lock().expect("db lock");
        conn.query_row(
            "SELECT id, slug, title, body, updated_at FROM topics WHERE id = ?1 AND status = 'active' LIMIT 1",
            params![id],
            |r| {
                Ok(TopicRecord {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    // embeddings

    pub fn has_embedding(&self, item_id: &str, model: &str, text_hash: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db lock");
        let existing: Option<String> = conn
            .query_row(
                "SELECT text_hash FROM embeddings WHERE item_id = ?1 AND model = ?2 LIMIT 1",
                params![item_id, model],
                |r| r.get(0),
            )
            .optional()?;
        Ok(existing.as_deref() == Some(text_hash))
    }

    pub fn save_embedding(
        &self,
        item_id: &str,
        item_kind: &str,
        model: &str,
        text_hash: &str,
        vec_bytes: &[u8],
    ) -> Result<()> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO embeddings (item_id, item_kind, model, text_hash, vec, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(item_id, item_kind, model) DO UPDATE SET
               text_hash = excluded.text_hash,
               vec = excluded.vec,
               updated_at = excluded.updated_at",
            params![item_id, item_kind, model, text_hash, vec_bytes, now_epoch()],
        )?;
        Ok(())
    }

    pub fn load_embeddings(&self, item_kind: &str, model: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn
            .prepare("SELECT item_id, vec FROM embeddings WHERE item_kind = ?1 AND model = ?2")?;
        let rows = stmt
            .query_map(params![item_kind, model], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // distillation & inbox

    pub fn watermark_get(&self, key: &str) -> Result<f64> {
        let conn = self.conn.lock().expect("db lock");
        let val: Option<f64> = conn
            .query_row(
                "SELECT value FROM distill_state WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.unwrap_or(0.0))
    }

    pub fn watermark_set(&self, key: &str, value: f64) -> Result<()> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO distill_state (key, value) VALUES (?1,?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn turns_after(&self, after_ts: f64, until_ts: f64) -> Result<Vec<TurnRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT id, session_id, channel, role, text, model, created_at
             FROM turns WHERE created_at > ?1 AND created_at <= ?2
             ORDER BY created_at ASC",
        )?;
        let rows = stmt
            .query_map(params![after_ts, until_ts], |r| {
                Ok(TurnRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    channel: r.get(2)?,
                    role: r.get(3)?,
                    text: r.get(4)?,
                    model: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn inbox_seen(&self, file_key: &str, content_hash: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db lock");
        let existing: Option<String> = conn
            .query_row(
                "SELECT content_hash FROM inbox_ingested WHERE file_key = ?1",
                params![file_key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(existing.as_deref() == Some(content_hash))
    }

    pub fn mark_inbox_seen(&self, file_key: &str, content_hash: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO inbox_ingested (file_key, content_hash, ingested_at) VALUES (?1,?2,?3)
             ON CONFLICT(file_key) DO UPDATE SET content_hash = excluded.content_hash, ingested_at = excluded.ingested_at",
            params![file_key, content_hash, now_epoch()],
        )?;
        Ok(())
    }

    fn seed_default_projects(&self) -> Result<()> {
        let count: i64 = {
            let conn = self.conn.lock().expect("db lock");
            conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?
        };
        if count > 0 {
            return Ok(());
        }
        let now = now_epoch();
        let defaults = [
            ProjectRecord {
                slug: "general".into(),
                name: "General".into(),
                description: "Daily assistant, devices, and quick tasks".into(),
                color: "#ff6b35".into(),
                icon: "sparkles".into(),
                rules: "Lead with the direct answer. Keep replies concise and plain.".into(),
                context: "Primary assistant workspace across Core, desktop, and mobile.".into(),
                repo_path: "helix".into(),
                topic_prefix: "".into(),
                default_tier: "".into(),
                sort_order: 10,
                updated_at: now,
            },
            ProjectRecord {
                slug: "engineering".into(),
                name: "Engineering".into(),
                description: "Software, hardware, CAD, and systems architecture".into(),
                color: "#c084fc".into(),
                icon: "waveform".into(),
                rules: "Verify builds with clippy and tests before finishing.".into(),
                context: "Primary engineering and code workspace.".into(),
                repo_path: "helix".into(),
                topic_prefix: "engineering".into(),
                default_tier: "reasoning".into(),
                sort_order: 20,
                updated_at: now,
            },
            ProjectRecord {
                slug: "research".into(),
                name: "Research".into(),
                description: "Study guides, notes, deadlines, and deep synthesis".into(),
                color: "#10b981".into(),
                icon: "graduation".into(),
                rules: "Explain reasoning step by step and verify citations.".into(),
                context: "Workspace for coursework, papers, and long-form research.".into(),
                repo_path: "".into(),
                topic_prefix: "research".into(),
                default_tier: "".into(),
                sort_order: 30,
                updated_at: now,
            },
        ];
        for p in &defaults {
            self.upsert_project(p)?;
        }
        Ok(())
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT slug, name, description, color, icon, rules, context, repo_path,
                    topic_prefix, default_tier, sort_order, updated_at
             FROM projects ORDER BY sort_order ASC, name ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ProjectRecord {
                    slug: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    color: r.get(3)?,
                    icon: r.get(4)?,
                    rules: r.get(5)?,
                    context: r.get(6)?,
                    repo_path: r.get(7)?,
                    topic_prefix: r.get(8)?,
                    default_tier: r.get(9)?,
                    sort_order: r.get(10)?,
                    updated_at: r.get(11)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_project(&self, slug: &str) -> Result<Option<ProjectRecord>> {
        let norm = normalize_slug(slug);
        if norm.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().expect("db lock");
        let rec = conn
            .query_row(
                "SELECT slug, name, description, color, icon, rules, context, repo_path,
                        topic_prefix, default_tier, sort_order, updated_at
                 FROM projects WHERE slug = ?1",
                params![norm],
                |r| {
                    Ok(ProjectRecord {
                        slug: r.get(0)?,
                        name: r.get(1)?,
                        description: r.get(2)?,
                        color: r.get(3)?,
                        icon: r.get(4)?,
                        rules: r.get(5)?,
                        context: r.get(6)?,
                        repo_path: r.get(7)?,
                        topic_prefix: r.get(8)?,
                        default_tier: r.get(9)?,
                        sort_order: r.get(10)?,
                        updated_at: r.get(11)?,
                    })
                },
            )
            .optional()?;
        Ok(rec)
    }

    pub fn upsert_project(&self, p: &ProjectRecord) -> Result<ProjectRecord> {
        let slug = normalize_slug(if p.slug.trim().is_empty() {
            &p.name
        } else {
            &p.slug
        });
        anyhow::ensure!(!slug.is_empty(), "project slug/name cannot be empty");
        let now = now_epoch();
        let clean = ProjectRecord {
            slug: slug.clone(),
            name: if p.name.trim().is_empty() {
                slug.clone()
            } else {
                p.name.trim().to_string()
            },
            description: p.description.trim().to_string(),
            color: if p.color.trim().is_empty() {
                "#38bdf8".into()
            } else {
                p.color.trim().to_string()
            },
            icon: if p.icon.trim().is_empty() {
                "folder".into()
            } else {
                p.icon.trim().to_string()
            },
            rules: p.rules.trim().to_string(),
            context: p.context.trim().to_string(),
            repo_path: p.repo_path.trim().to_string(),
            topic_prefix: normalize_slug(&p.topic_prefix),
            default_tier: p.default_tier.trim().to_string(),
            sort_order: p.sort_order,
            updated_at: now,
        };
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO projects
                (slug, name, description, color, icon, rules, context, repo_path, topic_prefix, default_tier, sort_order, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(slug) DO UPDATE SET
                name = excluded.name,
                description = excluded.description,
                color = excluded.color,
                icon = excluded.icon,
                rules = excluded.rules,
                context = excluded.context,
                repo_path = excluded.repo_path,
                topic_prefix = excluded.topic_prefix,
                default_tier = excluded.default_tier,
                sort_order = excluded.sort_order,
                updated_at = excluded.updated_at",
            params![
                clean.slug,
                clean.name,
                clean.description,
                clean.color,
                clean.icon,
                clean.rules,
                clean.context,
                clean.repo_path,
                clean.topic_prefix,
                clean.default_tier,
                clean.sort_order,
                clean.updated_at
            ],
        )?;
        Ok(clean)
    }

    pub fn delete_project(&self, slug: &str) -> Result<bool> {
        let norm = normalize_slug(slug);
        if norm.is_empty() || norm == "general" {
            return Ok(false);
        }
        let conn = self.conn.lock().expect("db lock");
        let n = conn.execute("DELETE FROM projects WHERE slug = ?1", params![norm])?;
        Ok(n > 0)
    }

    pub fn list_topics_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<TopicRecord>> {
        let p = normalize_slug(prefix);
        if p.is_empty() {
            return Ok(Vec::new());
        }
        let like_pat = format!("{p}/%");
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT id, slug, title, body, updated_at
             FROM topics
             WHERE status = 'active' AND (slug = ?1 OR slug LIKE ?2)
             ORDER BY updated_at DESC
             LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![p, like_pat, limit as i64], |r| {
                Ok(TopicRecord {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    title: r.get(2)?,
                    body: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Build a compact `<project>` prompt block carrying the active project's rules,
    /// context, linked repo, and top matching topic summaries.
    pub fn project_context_block(&self, slug: &str) -> String {
        let Ok(Some(proj)) = self.get_project(slug) else {
            return String::new();
        };
        let mut lines = vec![format!(
            "<project slug=\"{}\" name=\"{}\">",
            proj.slug, proj.name
        )];
        if !proj.description.is_empty() {
            lines.push(format!("Description: {}", proj.description));
        }
        if !proj.repo_path.is_empty() {
            lines.push(format!("Default coding repo: {}", proj.repo_path));
        }
        if !proj.rules.is_empty() {
            lines.push(format!("Project rules (MUST follow):\n{}", proj.rules));
        }
        if !proj.context.is_empty() {
            lines.push(format!("Project context:\n{}", proj.context));
        }
        if !proj.topic_prefix.is_empty()
            && let Ok(topics) = self.list_topics_by_prefix(&proj.topic_prefix, 4)
            && !topics.is_empty()
        {
            lines.push("Linked project docs:".into());
            for t in topics {
                let flat = t.body.split_whitespace().collect::<Vec<_>>().join(" ");
                let snippet = if flat.len() > 220 {
                    format!("{}...", &flat[..flat.floor_char_boundary(220)])
                } else {
                    flat
                };
                lines.push(format!("- [{}] {}: {}", t.slug, t.title, snippet));
            }
        }
        lines.push("</project>".into());
        lines.join("\n")
    }

    pub fn add_reminder(
        &self,
        text: &str,
        due_at: f64,
        repeat_hours: i64,
        agent_slug: &str,
    ) -> Result<ReminderRecord> {
        let id = new_id("rem");
        let created_at = now_epoch();
        let clean = text.trim().to_string();
        let agent = agent_slug.trim().trim_start_matches('@').to_lowercase();
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO reminders (id, text, due_at, repeat_hours, agent_slug, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![id, clean, due_at, repeat_hours.max(0), agent, created_at],
        )?;
        Ok(ReminderRecord {
            id,
            text: clean,
            due_at,
            repeat_hours: repeat_hours.max(0),
            agent_slug: agent,
            status: "pending".into(),
            created_at,
        })
    }

    pub fn list_reminders(&self, include_done: bool) -> Result<Vec<ReminderRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let sql = if include_done {
            "SELECT id, text, due_at, repeat_hours, agent_slug, status, created_at
             FROM reminders ORDER BY due_at ASC LIMIT 60"
        } else {
            "SELECT id, text, due_at, repeat_hours, agent_slug, status, created_at
             FROM reminders WHERE status = 'pending' ORDER BY due_at ASC LIMIT 60"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ReminderRecord {
                    id: r.get(0)?,
                    text: r.get(1)?,
                    due_at: r.get(2)?,
                    repeat_hours: r.get(3)?,
                    agent_slug: r.get(4)?,
                    status: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn due_reminders(&self, now_ts: f64) -> Result<Vec<ReminderRecord>> {
        let conn = self.conn.lock().expect("db lock");
        let mut stmt = conn.prepare(
            "SELECT id, text, due_at, repeat_hours, agent_slug, status, created_at
             FROM reminders WHERE status = 'pending' AND due_at <= ?1
             ORDER BY due_at ASC LIMIT 20",
        )?;
        let rows = stmt
            .query_map(params![now_ts], |r| {
                Ok(ReminderRecord {
                    id: r.get(0)?,
                    text: r.get(1)?,
                    due_at: r.get(2)?,
                    repeat_hours: r.get(3)?,
                    agent_slug: r.get(4)?,
                    status: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn complete_reminder(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db lock");
        let n = conn.execute(
            "UPDATE reminders SET status = 'done' WHERE id = ?1",
            params![id],
        )?;
        Ok(n > 0)
    }

    pub fn advance_repeating_reminder(&self, id: &str, next_due: f64) -> Result<bool> {
        let conn = self.conn.lock().expect("db lock");
        let n = conn.execute(
            "UPDATE reminders SET due_at = ?2 WHERE id = ?1",
            params![id, next_due],
        )?;
        Ok(n > 0)
    }
}
