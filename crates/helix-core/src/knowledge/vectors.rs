//! Local semantic embeddings + pure-Rust cosine similarity + Reciprocal Rank Fusion (RRF).
//!
//! Stores compact little-endian `f32` vectors directly in SQLite (`embeddings` table).
//! Talks to local Ollama (`nomic-embed-text`) with a short timeout and 60s failure backoff
//! so semantic search enhances recall when Ollama is warm and NEVER blocks or fails a turn
//! when offline.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::knowledge::store::{KnowledgeStore, MemoryRecord, TopicRecord};

const RRF_K: f64 = 60.0;
const REPROBE_BACKOFF: Duration = Duration::from_secs(60);

#[async_trait]
pub trait Embedder: Send + Sync {
    fn model_name(&self) -> &str;
    async fn embed(&self, text: &str) -> Option<Vec<f32>>;
}

pub struct OllamaEmbedder {
    endpoint: String,
    model: String,
    client: reqwest::Client,
    last_failure: Mutex<Option<Instant>>,
}

#[derive(Deserialize)]
struct OllamaEmbedResp {
    #[serde(default)]
    embeddings: Vec<Vec<f32>>,
    #[serde(default)]
    embedding: Vec<f32>,
}

impl OllamaEmbedder {
    pub fn new(endpoint: impl Into<String>, model: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1500))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            model: model.into(),
            client,
            last_failure: Mutex::new(None),
        }
    }

    fn is_backed_off(&self) -> bool {
        let guard = self.last_failure.lock().expect("backoff lock");
        guard.is_some_and(|t| t.elapsed() < REPROBE_BACKOFF)
    }

    fn mark_failed(&self) {
        *self.last_failure.lock().expect("backoff lock") = Some(Instant::now());
    }

    fn clear_failure(&self) {
        *self.last_failure.lock().expect("backoff lock") = None;
    }
}

#[async_trait]
impl Embedder for OllamaEmbedder {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn embed(&self, text: &str) -> Option<Vec<f32>> {
        let trimmed = text.trim();
        if trimmed.is_empty() || self.endpoint.is_empty() || self.model.is_empty() {
            return None;
        }
        if self.is_backed_off() {
            return None;
        }
        let clipped = if trimmed.len() > 4000 {
            &trimmed[..trimmed.floor_char_boundary(4000)]
        } else {
            trimmed
        };

        let url = format!("{}/api/embed", self.endpoint);
        let resp = match self
            .client
            .post(&url)
            .json(&json!({ "model": self.model, "input": clipped, "keep_alive": "24h" }))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => {
                self.mark_failed();
                return None;
            }
        };

        let parsed: OllamaEmbedResp = match resp.json().await {
            Ok(p) => p,
            Err(_) => {
                self.mark_failed();
                return None;
            }
        };
        self.clear_failure();
        if let Some(first) = parsed.embeddings.into_iter().next()
            && !first.is_empty()
        {
            return Some(first);
        }
        if !parsed.embedding.is_empty() {
            return Some(parsed.embedding);
        }
        None
    }
}

pub fn encode_vec(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

pub fn decode_vec(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect()
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xd = f64::from(x);
        let yd = f64::from(y);
        dot += xd * yd;
        norm_a += xd * xd;
        norm_b += yd * yd;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        (dot / denom) as f32
    }
}

/// Stable lightweight FNV-1a hash used to skip re-embedding unchanged text.
pub fn text_fingerprint(text: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Merge lexical (FTS5) IDs and semantic (vector) IDs using Reciprocal Rank Fusion.
pub fn rrf_merge(lexical_ids: &[String], semantic_ids: &[String], limit: usize) -> Vec<String> {
    let mut scores: HashMap<&str, f64> = HashMap::new();
    for (idx, id) in lexical_ids.iter().enumerate() {
        *scores.entry(id.as_str()).or_insert(0.0) += 1.0 / (RRF_K + (idx + 1) as f64);
    }
    for (idx, id) in semantic_ids.iter().enumerate() {
        *scores.entry(id.as_str()).or_insert(0.0) += 1.0 / (RRF_K + (idx + 1) as f64);
    }
    let mut ranked: Vec<(&str, f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(id, _)| id.to_string())
        .collect()
}

/// Embed any active memories and topics whose fingerprint is missing or stale.
pub async fn reindex_embeddings(
    store: &KnowledgeStore,
    embedder: &dyn Embedder,
) -> Result<(usize, usize)> {
    let model = embedder.model_name();
    let mut embedded = 0usize;
    let mut skipped = 0usize;

    for mem in store.list_active_memories()? {
        let content = format!("{} {}", mem.text, mem.tags);
        let fp = text_fingerprint(&content);
        if store.has_embedding(&mem.id, model, &fp)? {
            skipped += 1;
            continue;
        }
        if let Some(vec) = embedder.embed(&content).await {
            store.save_embedding(&mem.id, "memory", model, &fp, &encode_vec(&vec))?;
            embedded += 1;
        } else {
            break;
        }
    }

    for top in store.list_topics()? {
        let content = format!("{}\n{}", top.title, top.body);
        let fp = text_fingerprint(&content);
        if store.has_embedding(&top.id, model, &fp)? {
            skipped += 1;
            continue;
        }
        if let Some(vec) = embedder.embed(&content).await {
            store.save_embedding(&top.id, "topic", model, &fp, &encode_vec(&vec))?;
            embedded += 1;
        } else {
            break;
        }
    }

    Ok((embedded, skipped))
}

/// Hybrid memory search combining FTS5 lexical hits + local vector similarity via RRF.
pub async fn hybrid_recall_memories(
    store: &KnowledgeStore,
    embedder: Option<&dyn Embedder>,
    query: &str,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    let lexical = store
        .recall_memories(query, (limit * 2) as i64)
        .unwrap_or_default();
    let Some(emb) = embedder else {
        return Ok(lexical.into_iter().take(limit).collect());
    };
    let Some(qvec) = emb.embed(query).await else {
        return Ok(lexical.into_iter().take(limit).collect());
    };

    let stored = store.load_embeddings("memory", emb.model_name())?;
    if stored.is_empty() {
        return Ok(lexical.into_iter().take(limit).collect());
    }

    let mut scored: Vec<(String, f32)> = stored
        .into_iter()
        .map(|(id, blob)| {
            let v = decode_vec(&blob);
            (id, cosine_similarity(&qvec, &v))
        })
        .filter(|(_, sim)| *sim > 0.25)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));

    let lex_ids: Vec<String> = lexical.iter().map(|m| m.id.clone()).collect();
    let sem_ids: Vec<String> = scored
        .into_iter()
        .take(limit * 2)
        .map(|(id, _)| id)
        .collect();
    let merged_ids = rrf_merge(&lex_ids, &sem_ids, limit);

    let mut by_id: HashMap<String, MemoryRecord> =
        lexical.into_iter().map(|m| (m.id.clone(), m)).collect();
    let mut out = Vec::with_capacity(merged_ids.len());
    for id in merged_ids {
        if let Some(m) = by_id.remove(&id) {
            out.push(m);
        } else if let Some(m) = store.get_memory(&id)? {
            out.push(m);
        }
    }
    Ok(out)
}

/// Hybrid topic search combining FTS5 + local vector similarity via RRF.
pub async fn hybrid_recall_topics(
    store: &KnowledgeStore,
    embedder: Option<&dyn Embedder>,
    query: &str,
    limit: usize,
) -> Result<Vec<TopicRecord>> {
    let lexical = store
        .recall_topics(query, (limit * 2) as i64)
        .unwrap_or_default();
    let Some(emb) = embedder else {
        return Ok(lexical.into_iter().take(limit).collect());
    };
    let Some(qvec) = emb.embed(query).await else {
        return Ok(lexical.into_iter().take(limit).collect());
    };

    let stored = store.load_embeddings("topic", emb.model_name())?;
    if stored.is_empty() {
        return Ok(lexical.into_iter().take(limit).collect());
    }

    let mut scored: Vec<(String, f32)> = stored
        .into_iter()
        .map(|(id, blob)| {
            let v = decode_vec(&blob);
            (id, cosine_similarity(&qvec, &v))
        })
        .filter(|(_, sim)| *sim > 0.25)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));

    let lex_ids: Vec<String> = lexical.iter().map(|t| t.id.clone()).collect();
    let sem_ids: Vec<String> = scored
        .into_iter()
        .take(limit * 2)
        .map(|(id, _)| id)
        .collect();
    let merged_ids = rrf_merge(&lex_ids, &sem_ids, limit);

    let mut by_id: HashMap<String, TopicRecord> =
        lexical.into_iter().map(|t| (t.id.clone(), t)).collect();
    let mut out = Vec::with_capacity(merged_ids.len());
    for id in merged_ids {
        if let Some(t) = by_id.remove(&id) {
            out.push(t);
        } else if let Some(t) = store.get_topic_by_id(&id)? {
            out.push(t);
        }
    }
    Ok(out)
}

/// Build the combined recall block for a turn using hybrid FTS5 + semantic retrieval.
pub async fn hybrid_context_for(
    store: &KnowledgeStore,
    embedder: Option<&dyn Embedder>,
    query: &str,
    max_memories: usize,
    max_topic_chars: usize,
) -> Result<String> {
    let mems = hybrid_recall_memories(store, embedder, query, max_memories)
        .await
        .unwrap_or_default();
    let topics = hybrid_recall_topics(store, embedder, query, 1)
        .await
        .unwrap_or_default();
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
