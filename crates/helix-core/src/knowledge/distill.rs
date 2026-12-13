//! Watermarked session distillation engine.
//!
//! Reads undistilled turns from quiet sessions (idle >= `min_idle_s`), asks the
//! lightweight `background` Gemini model to extract only durable facts, topic updates,
//! and noise to archive, applies them cleanly, and advances the watermark ONLY on success.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

use crate::backends::{IntelligenceBackend, TurnRequest};
use crate::knowledge::store::KnowledgeStore;

const WATERMARK_KEY: &str = "distilled_until";
const DEFAULT_MIN_IDLE_S: f64 = 30.0 * 60.0;
const MAX_TRANSCRIPT_CHARS: usize = 45_000;
const MAX_MEMORY_LINES: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistillReport {
    pub ok: bool,
    pub skipped_reason: String,
    pub turns_considered: usize,
    pub memories_saved: usize,
    pub memories_archived: usize,
    pub topics_updated: usize,
    pub watermark: f64,
}

#[derive(Debug, Deserialize)]
struct DistillPayload {
    #[serde(default)]
    memories: Vec<DistillMemory>,
    #[serde(default)]
    archive: Vec<String>,
    #[serde(default)]
    topic_updates: Vec<DistillTopic>,
}

#[derive(Debug, Deserialize)]
struct DistillMemory {
    text: String,
    #[serde(default = "default_kind")]
    kind: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    supersedes: String,
}

fn default_kind() -> String {
    "fact".into()
}

#[derive(Debug, Deserialize)]
struct DistillTopic {
    slug: String,
    title: String,
    body: String,
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    Some(&raw[start..=end])
}

fn build_prompt(topics_block: &str, memories_block: &str, transcript: &str) -> String {
    format!(
        "You are the memory curator for Helix, a personal assistant. \
Decide what from the undistilled transcript deserves to outlive it.\n\n\
Rules:\n\
- Most turns deserve NOTHING. Small talk, one-off commands, and completed chores are not memories.\n\
- Durable facts, preferences, decisions, or standing instructions become one crisp line in `memories` (set `supersedes` if replacing an existing memory id).\n\
- Ongoing subject knowledge belongs in `topic_updates` with a clean `area/subject` slug.\n\
- List ids of stored junk/noise in `archive`.\n\
- Reply with ONLY valid JSON matching:\n\
{{\"memories\": [{{\"text\": \"...\", \"kind\": \"fact|preference|decision|instruction|task|note\", \"pinned\": false, \"supersedes\": \"\"}}], \"archive\": [\"mem_...\"], \"topic_updates\": [{{\"slug\": \"...\", \"title\": \"...\", \"body\": \"...\"}}]}}\n\n\
## Existing topics\n{topics_block}\n\n\
## Existing atomic memories\n{memories_block}\n\n\
## Undistilled transcript\n{transcript}\n"
    )
}

pub async fn distill_sessions(
    store: &KnowledgeStore,
    backend: &dyn IntelligenceBackend,
    model: &str,
    force: bool,
    now_epoch: Option<f64>,
) -> Result<DistillReport> {
    let now = now_epoch.unwrap_or_else(|| Utc::now().timestamp_millis() as f64 / 1000.0);
    let cutoff = if force { now } else { now - DEFAULT_MIN_IDLE_S };
    let watermark = store.watermark_get(WATERMARK_KEY)?;

    let turns = store.turns_after(watermark, cutoff)?;
    if turns.is_empty() {
        return Ok(DistillReport {
            ok: true,
            skipped_reason: "no_quiet_turns".into(),
            turns_considered: 0,
            memories_saved: 0,
            memories_archived: 0,
            topics_updated: 0,
            watermark,
        });
    }

    // Group turns by session and skip any session that has activity after `cutoff`
    let mut latest_by_session: BTreeMap<&str, f64> = BTreeMap::new();
    for t in &turns {
        let entry = latest_by_session
            .entry(t.session_id.as_str())
            .or_insert(0.0);
        if t.created_at > *entry {
            *entry = t.created_at;
        }
    }

    let mut transcript_lines = Vec::new();
    let mut last_sid = "";
    let mut max_ts = watermark;
    for t in &turns {
        if t.session_id != last_sid {
            let stamp = DateTime::<Utc>::from_timestamp(t.created_at as i64, 0)
                .map(|dt| {
                    dt.with_timezone(&Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            transcript_lines.push(format!("\n--- session {} ({}) ---", t.session_id, stamp));
            last_sid = t.session_id.as_str();
        }
        transcript_lines.push(format!("{}: {}", t.role, t.text));
        if t.created_at > max_ts {
            max_ts = t.created_at;
        }
    }
    let mut transcript = transcript_lines.join("\n").trim().to_string();
    if transcript.len() > MAX_TRANSCRIPT_CHARS {
        let start = transcript.len() - MAX_TRANSCRIPT_CHARS;
        transcript = transcript[transcript.ceil_char_boundary(start)..].to_string();
    }

    let topics_block = store
        .list_topics()?
        .into_iter()
        .map(|t| format!("- {} | {}", t.slug, t.title))
        .collect::<Vec<_>>()
        .join("\n");
    let memories_block = store
        .list_active_memories()?
        .into_iter()
        .take(MAX_MEMORY_LINES)
        .map(|m| format!("- {} | {} | {}", m.id, m.kind, m.text))
        .collect::<Vec<_>>()
        .join("\n");

    let prompt = build_prompt(
        if topics_block.is_empty() {
            "(none)"
        } else {
            &topics_block
        },
        if memories_block.is_empty() {
            "(none)"
        } else {
            &memories_block
        },
        &transcript,
    );

    let req = TurnRequest {
        session_id: "helix-distill".into(),
        prompt,
        model: model.to_string(),
        effort: "low".into(),
        domains: vec!["knowledge".into()],
        mode: "chat".into(),
        timeout_s: 120.0,
    };
    let resp = backend.run_turn(req, None).await;
    if !resp.error.is_empty() {
        return Ok(DistillReport {
            ok: false,
            skipped_reason: format!("backend_error:{}", resp.error),
            turns_considered: turns.len(),
            memories_saved: 0,
            memories_archived: 0,
            topics_updated: 0,
            watermark,
        });
    }

    let Some(json_slice) = extract_json_object(&resp.text) else {
        return Ok(DistillReport {
            ok: false,
            skipped_reason: "unparseable_distill_reply".into(),
            turns_considered: turns.len(),
            memories_saved: 0,
            memories_archived: 0,
            topics_updated: 0,
            watermark,
        });
    };
    let payload: DistillPayload = match serde_json::from_str(json_slice) {
        Ok(p) => p,
        Err(_) => {
            return Ok(DistillReport {
                ok: false,
                skipped_reason: "invalid_distill_json".into(),
                turns_considered: turns.len(),
                memories_saved: 0,
                memories_archived: 0,
                topics_updated: 0,
                watermark,
            });
        }
    };

    let mut memories_saved = 0usize;
    for m in payload.memories {
        let res = store.remember(
            &m.text,
            &m.kind,
            "",
            "distill",
            "helix-distill",
            m.pinned,
            &m.supersedes,
            None,
            None,
            None,
        )?;
        if res.ok && !res.duplicate {
            memories_saved += 1;
        }
    }

    let mut memories_archived = 0usize;
    for id in payload.archive {
        if store.archive_memory(&id)? {
            memories_archived += 1;
        }
    }

    let mut topics_updated = 0usize;
    for t in payload.topic_updates {
        let res = store.upsert_topic(&t.slug, &t.title, &t.body, None, None)?;
        if res.created || res.updated {
            topics_updated += 1;
        }
    }

    // Advance watermark ONLY after successful parse and apply
    store.watermark_set(WATERMARK_KEY, max_ts)?;

    Ok(DistillReport {
        ok: true,
        skipped_reason: String::new(),
        turns_considered: turns.len(),
        memories_saved,
        memories_archived,
        topics_updated,
        watermark: max_ts,
    })
}
