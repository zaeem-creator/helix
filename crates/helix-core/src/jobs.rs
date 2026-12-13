//! Persistent, checkpointed background JobManager over SQLite (`helix.db`).
//!
//! Improvements over Jarvis:
//! - Stores structured `checkpoint_json` so long jobs record incremental milestones.
//! - Marks in-flight jobs cleanly as `interrupted` on restart while preserving their
//!   last checkpoint and partial summary for inspection or retry.
//! - Tracks cancellation tokens cleanly per job ID.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub status: String, // queued | running | done | failed | cancelled | interrupted
    pub params: Value,
    pub progress_pct: f64,
    pub progress_note: String,
    pub checkpoint: Value,
    pub result: Value,
    pub origin_session: String,
    pub created_at: String,
    pub updated_at: String,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn new_job_id() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    raw[..12].to_string()
}

#[derive(Clone)]
pub struct JobManager {
    db_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    cancels: Arc<Mutex<BTreeMap<String, watch::Sender<bool>>>>,
}

impl JobManager {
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

            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                params_json TEXT NOT NULL DEFAULT '{}',
                progress_pct REAL NOT NULL DEFAULT 0.0,
                progress_note TEXT NOT NULL DEFAULT '',
                checkpoint_json TEXT NOT NULL DEFAULT '{}',
                result_json TEXT NOT NULL DEFAULT '{}',
                origin_session TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_created ON jobs(created_at DESC);
            ",
        )?;
        Ok(Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
            cancels: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Mark jobs left in `queued`/`running` across a process restart as `interrupted`.
    pub fn recover_orphans(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("jobs db lock");
        let n = conn.execute(
            "UPDATE jobs SET status='interrupted', progress_note='interrupted by restart (checkpoint preserved)', updated_at=?1
             WHERE status IN ('queued', 'running')",
            params![now_iso()],
        )?;
        Ok(n)
    }

    pub fn create(
        &self,
        kind: &str,
        params: Value,
        origin_session: &str,
    ) -> Result<(String, watch::Receiver<bool>)> {
        let id = new_job_id();
        let now = now_iso();
        let conn = self.conn.lock().expect("jobs db lock");
        conn.execute(
            "INSERT INTO jobs (id, kind, status, params_json, progress_pct, progress_note, checkpoint_json, result_json, origin_session, created_at, updated_at)
             VALUES (?1,?2,'queued',?3,0.0,'queued','{}','{}',?4,?5,?6)",
            params![id, kind, params.to_string(), origin_session, now, now],
        )?;
        let (tx, rx) = watch::channel(false);
        self.cancels
            .lock()
            .expect("cancel map")
            .insert(id.clone(), tx);
        Ok((id, rx))
    }

    pub fn mark_running(&self, id: &str, note: &str) -> Result<()> {
        let conn = self.conn.lock().expect("jobs db lock");
        conn.execute(
            "UPDATE jobs SET status='running', progress_note=?1, updated_at=?2 WHERE id=?3",
            params![note, now_iso(), id],
        )?;
        Ok(())
    }

    pub fn checkpoint(&self, id: &str, pct: f64, note: &str, checkpoint: Value) -> Result<()> {
        let conn = self.conn.lock().expect("jobs db lock");
        conn.execute(
            "UPDATE jobs SET progress_pct=?1, progress_note=?2, checkpoint_json=?3, updated_at=?4 WHERE id=?5",
            params![pct.clamp(0.0, 100.0), note, checkpoint.to_string(), now_iso(), id],
        )?;
        Ok(())
    }

    pub fn finish(&self, id: &str, status: &str, result: Value) -> Result<()> {
        let pct = if status == "done" { 100.0 } else { 0.0 };
        let conn = self.conn.lock().expect("jobs db lock");
        conn.execute(
            "UPDATE jobs SET status=?1, progress_pct=CASE WHEN ?2 > 0 THEN ?2 ELSE progress_pct END, result_json=?3, updated_at=?4 WHERE id=?5",
            params![status, pct, result.to_string(), now_iso(), id],
        )?;
        self.cancels.lock().expect("cancel map").remove(id);
        Ok(())
    }

    pub fn cancel(&self, id: &str) -> Result<bool> {
        if let Some(tx) = self.cancels.lock().expect("cancel map").remove(id) {
            let _ = tx.send(true);
        }
        let conn = self.conn.lock().expect("jobs db lock");
        let changed = conn.execute(
            "UPDATE jobs SET status='cancelled', progress_note='cancelled by user', updated_at=?1
             WHERE id=?2 AND status IN ('queued', 'running')",
            params![now_iso(), id],
        )?;
        Ok(changed > 0)
    }

    pub fn get(&self, id: &str) -> Result<Option<JobRecord>> {
        let conn = self.conn.lock().expect("jobs db lock");
        conn.query_row(
            "SELECT id, kind, status, params_json, progress_pct, progress_note, checkpoint_json, result_json, origin_session, created_at, updated_at
             FROM jobs WHERE id = ?1 LIMIT 1",
            params![id],
            row_to_job,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list(&self, limit: i64) -> Result<Vec<JobRecord>> {
        let conn = self.conn.lock().expect("jobs db lock");
        let mut stmt = conn.prepare(
            "SELECT id, kind, status, params_json, progress_pct, progress_note, checkpoint_json, result_json, origin_session, created_at, updated_at
             FROM jobs ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], row_to_job)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    let params_s: String = r.get(3)?;
    let cp_s: String = r.get(6)?;
    let res_s: String = r.get(7)?;
    Ok(JobRecord {
        id: r.get(0)?,
        kind: r.get(1)?,
        status: r.get(2)?,
        params: serde_json::from_str(&params_s).unwrap_or_else(|_| json!({})),
        progress_pct: r.get(4)?,
        progress_note: r.get(5)?,
        checkpoint: serde_json::from_str(&cp_s).unwrap_or_else(|_| json!({})),
        result: serde_json::from_str(&res_s).unwrap_or_else(|_| json!({})),
        origin_session: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}
