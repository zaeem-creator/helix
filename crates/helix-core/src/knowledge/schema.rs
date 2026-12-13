//! Knowledge base record types and shared constants.

use serde::{Deserialize, Serialize};

pub const MEMORY_KINDS: &[&str] = &[
    "fact",
    "preference",
    "decision",
    "instruction",
    "task",
    "note",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub id: String,
    pub session_id: String,
    pub channel: String,
    pub role: String,
    pub text: String,
    pub model: String,
    pub created_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub kind: String,
    pub text: String,
    pub tags: String,
    pub pinned: bool,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicRecord {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub body: String,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub color: String,
    pub icon: String,
    pub rules: String,
    pub context: String,
    pub repo_path: String,
    pub topic_prefix: String,
    pub default_tier: String,
    pub sort_order: i64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReminderRecord {
    pub id: String,
    pub text: String,
    pub due_at: f64,
    pub repeat_hours: i64,
    pub agent_slug: String,
    pub status: String,
    pub created_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeStats {
    pub turns: i64,
    pub memories_active: i64,
    pub memories_total: i64,
    pub topics_active: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RememberOutcome {
    pub ok: bool,
    pub id: String,
    pub duplicate: bool,
    pub updated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertTopicOutcome {
    pub ok: bool,
    pub id: String,
    pub slug: String,
    pub created: bool,
    pub updated: bool,
    pub unchanged: bool,
}
