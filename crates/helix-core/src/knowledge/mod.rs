//! Authoritative SQLite + FTS5 + local-vector Knowledge Base, Git export, Inbox, and Distillation.

pub mod distill;
pub mod git_export;
pub mod inbox;
pub mod migrate;
pub mod schema;
pub mod store;
pub mod vectors;

pub use store::{
    KnowledgeStats, KnowledgeStore, MemoryRecord, TopicRecord, TurnRecord, normalize_slug,
};
