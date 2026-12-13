//! Specialist Agent Catalog & Fast Orchestrator Matcher (`data/agency-agents/`).
//!
//! Loads all specialist agents from `msitarzewski/agency-agents` (`divisions.json` +
//! YAML-frontmatter Markdown files), indexes them in memory, and scores the best
//! matching specialists for any turn in < 1 ms without bloating the system prompt.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const NON_DIVISION_DIRS: &[&str] = &[
    ".git",
    ".github",
    "examples",
    "integrations",
    "scripts",
    "strategy",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DivisionInfo {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub color: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSpec {
    pub slug: String,
    pub division: String,
    pub division_label: String,
    pub name: String,
    pub description: String,
    pub color: String,
    pub emoji: String,
    pub vibe: String,
    pub path: String,
    #[serde(skip_serializing)]
    pub body: String,
    #[serde(skip)]
    tokens: HashSet<String>,
    #[serde(skip)]
    name_tokens: HashSet<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentSummary {
    pub slug: String,
    pub division: String,
    pub division_label: String,
    pub name: String,
    pub description: String,
    pub color: String,
    pub emoji: String,
    pub vibe: String,
    pub score: f64,
}

impl AgentSpec {
    pub fn summary(&self, score: f64) -> AgentSummary {
        AgentSummary {
            slug: self.slug.clone(),
            division: self.division.clone(),
            division_label: self.division_label.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            color: self.color.clone(),
            emoji: self.emoji.clone(),
            vibe: self.vibe.clone(),
            score,
        }
    }
}

#[derive(Clone, Default)]
pub struct AgentCatalog {
    root_dir: PathBuf,
    inner: Arc<RwLock<CatalogData>>,
}

#[derive(Default)]
struct CatalogData {
    divisions: Vec<DivisionInfo>,
    agents: Vec<AgentSpec>,
    by_slug: BTreeMap<String, usize>,
}

fn tokenize(text: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the",
        "and",
        "for",
        "with",
        "that",
        "this",
        "from",
        "your",
        "into",
        "over",
        "about",
        "have",
        "will",
        "would",
        "could",
        "should",
        "what",
        "when",
        "where",
        "which",
        "they",
        "them",
        "their",
        "there",
        "then",
        "than",
        "also",
        "just",
        "make",
        "need",
        "want",
        "help",
        "please",
        "helix",
        "agent",
        "agents",
        "expert",
        "specialist",
        "focused",
        "specializing",
        "using",
        "used",
        "more",
        "most",
        "some",
        "very",
        "like",
        "good",
        "best",
        "how",
        "can",
    ];
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2 && !STOP.contains(w))
        .map(str::to_string)
        .collect()
}

fn parse_frontmatter(raw: &str) -> Option<(BTreeMap<String, String>, String)> {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let rest = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))?;
    let end_idx = rest.find("\n---").or_else(|| rest.find("\r\n---"))?;
    let fm_str = &rest[..end_idx];
    let after = &rest[end_idx..];
    let body = after
        .trim_start_matches('\r')
        .trim_start_matches('\n')
        .trim_start_matches("---")
        .trim_start_matches('\r')
        .trim_start_matches('\n')
        .to_string();

    let mut map = BTreeMap::new();
    for line in fm_str.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key, val);
            }
        }
    }
    if !map.contains_key("name") {
        return None;
    }
    Some((map, body))
}

fn walk_md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for ent in entries {
        let p = ent.path();
        if p.is_dir() {
            walk_md_files(&p, out);
        } else if p
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            out.push(p);
        }
    }
}

fn title_case_slug(s: &str) -> String {
    s.split('-')
        .filter(|p| !p.is_empty())
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().to_string() + ch.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl AgentCatalog {
    pub fn load_from_dir(dir: impl AsRef<Path>) -> Self {
        let cat = Self {
            root_dir: dir.as_ref().to_path_buf(),
            inner: Arc::new(RwLock::new(CatalogData::default())),
        };
        cat.reload();
        cat
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn reload(&self) -> usize {
        let mut div_meta: BTreeMap<String, (String, String, String)> = BTreeMap::new();
        let div_json = self.root_dir.join("divisions.json");
        if let Ok(raw) = std::fs::read_to_string(&div_json)
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
            && let Some(obj) = parsed.get("divisions").and_then(Value::as_object)
        {
            for (k, v) in obj {
                let label = v
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| title_case_slug(k));
                let icon = v
                    .get("icon")
                    .and_then(Value::as_str)
                    .unwrap_or("Cpu")
                    .to_string();
                let color = v
                    .get("color")
                    .and_then(Value::as_str)
                    .unwrap_or("#ff6b35")
                    .to_string();
                div_meta.insert(k.clone(), (label, icon, color));
            }
        }

        let mut agents = Vec::new();
        let mut by_slug = BTreeMap::new();
        let mut div_counts: BTreeMap<String, usize> = BTreeMap::new();

        if let Ok(rd) = std::fs::read_dir(&self.root_dir) {
            let mut top_dirs: Vec<_> = rd.flatten().collect();
            top_dirs.sort_by_key(|e| e.file_name());
            for ent in top_dirs {
                let path = ent.path();
                if !path.is_dir() {
                    continue;
                }
                let div = ent.file_name().to_string_lossy().to_string();
                if div.starts_with('.') || NON_DIVISION_DIRS.contains(&div.as_str()) {
                    continue;
                }
                if !div_meta.is_empty() && !div_meta.contains_key(&div) {
                    continue;
                }
                let (div_label, _icon, div_color) = div_meta
                    .get(&div)
                    .cloned()
                    .unwrap_or_else(|| (title_case_slug(&div), "Cpu".into(), "#ff6b35".into()));

                let mut files = Vec::new();
                walk_md_files(&path, &mut files);
                for file in files {
                    let Ok(raw) = std::fs::read_to_string(&file) else {
                        continue;
                    };
                    let Some((fm, body)) = parse_frontmatter(&raw) else {
                        continue;
                    };
                    let slug = file
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("agent")
                        .to_lowercase();
                    if by_slug.contains_key(&slug) {
                        continue;
                    }
                    let name = fm
                        .get("name")
                        .cloned()
                        .unwrap_or_else(|| title_case_slug(&slug));
                    let description = fm.get("description").cloned().unwrap_or_default();
                    let vibe = fm.get("vibe").cloned().unwrap_or_default();
                    let emoji = fm.get("emoji").cloned().unwrap_or_default();
                    let color = fm
                        .get("color")
                        .filter(|c| c.starts_with('#'))
                        .cloned()
                        .unwrap_or_else(|| div_color.clone());

                    let name_tokens = tokenize(&format!("{slug} {name} {div} {div_label}"));
                    let tokens = tokenize(&format!(
                        "{slug} {name} {div} {div_label} {description} {vibe}"
                    ));

                    let idx = agents.len();
                    by_slug.insert(slug.clone(), idx);
                    *div_counts.entry(div.clone()).or_insert(0) += 1;
                    agents.push(AgentSpec {
                        slug,
                        division: div.clone(),
                        division_label: div_label.clone(),
                        name,
                        description,
                        color,
                        emoji,
                        vibe,
                        path: file.display().to_string(),
                        body,
                        tokens,
                        name_tokens,
                    });
                }
            }
        }

        let mut divisions = Vec::new();
        for (div_id, count) in div_counts {
            let (label, icon, color) = div_meta
                .get(&div_id)
                .cloned()
                .unwrap_or_else(|| (title_case_slug(&div_id), "Cpu".into(), "#ff6b35".into()));
            divisions.push(DivisionInfo {
                id: div_id,
                label,
                icon,
                color,
                count,
            });
        }

        let total = agents.len();
        let mut guard = self.inner.write().expect("agent catalog lock");
        guard.divisions = divisions;
        guard.agents = agents;
        guard.by_slug = by_slug;
        total
    }

    pub fn count(&self) -> usize {
        self.inner.read().expect("agent catalog lock").agents.len()
    }

    pub fn divisions(&self) -> Vec<DivisionInfo> {
        self.inner
            .read()
            .expect("agent catalog lock")
            .divisions
            .clone()
    }

    pub fn get(&self, slug: &str) -> Option<AgentSpec> {
        let key = slug.trim().trim_start_matches('@').to_lowercase();
        let guard = self.inner.read().expect("agent catalog lock");
        if let Some(&idx) = guard.by_slug.get(&key) {
            return guard.agents.get(idx).cloned();
        }
        // Fallback: match by exact agent name (case-insensitive)
        guard
            .agents
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(&key) || a.slug.ends_with(&format!("-{key}")))
            .cloned()
    }

    pub fn list(
        &self,
        division: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> Vec<AgentSummary> {
        let q = query.unwrap_or("").trim();
        let div = division.unwrap_or("").trim().to_lowercase();
        if !q.is_empty() {
            let mut hits = self.search(
                q,
                if div.is_empty() {
                    None
                } else {
                    Some(div.as_str())
                },
                limit,
            );
            if !hits.is_empty() {
                return hits;
            }
            // Substring fallback for partial words in UI search box
            let ql = q.to_lowercase();
            let guard = self.inner.read().expect("agent catalog lock");
            hits = guard
                .agents
                .iter()
                .filter(|a| div.is_empty() || a.division == div)
                .filter(|a| {
                    a.name.to_lowercase().contains(&ql)
                        || a.slug.contains(&ql)
                        || a.description.to_lowercase().contains(&ql)
                })
                .take(limit)
                .map(|a| a.summary(1.0))
                .collect();
            return hits;
        }
        let guard = self.inner.read().expect("agent catalog lock");
        guard
            .agents
            .iter()
            .filter(|a| div.is_empty() || a.division == div)
            .take(limit)
            .map(|a| a.summary(0.0))
            .collect()
    }

    /// Detect explicit `@agent-slug` mentions in user text.
    pub fn extract_explicit_mentions(&self, text: &str) -> Vec<AgentSpec> {
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        for raw_word in text.split_whitespace() {
            if let Some(after) = raw_word.strip_prefix('@') {
                let cleaned = after
                    .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                    .to_lowercase();
                if cleaned.len() >= 3
                    && seen.insert(cleaned.clone())
                    && let Some(spec) = self.get(&cleaned)
                {
                    found.push(spec);
                }
            }
        }
        found
    }

    /// Weighted lexical + phrase scorer across all 283 agents (< 1 ms).
    pub fn search(&self, query: &str, division: Option<&str>, limit: usize) -> Vec<AgentSummary> {
        let guard = self.inner.read().expect("agent catalog lock");
        if guard.agents.is_empty() {
            return Vec::new();
        }
        let ql = query.to_lowercase();
        let q_tokens = tokenize(query);
        if q_tokens.is_empty() {
            return Vec::new();
        }
        let div_filter = division.unwrap_or("").trim().to_lowercase();

        let mut scored: Vec<(f64, usize)> = Vec::new();
        for (idx, a) in guard.agents.iter().enumerate() {
            if !div_filter.is_empty() && a.division != div_filter {
                continue;
            }
            let mut score = 0.0;
            let name_lc = a.name.to_lowercase();
            if ql.contains(&a.slug) {
                score += 18.0;
            }
            if name_lc.len() >= 4 && ql.contains(&name_lc) {
                score += 15.0;
            }
            for tok in &q_tokens {
                if a.name_tokens.contains(tok) {
                    score += 3.2;
                } else if a.tokens.contains(tok) {
                    score += 1.4;
                }
            }
            if score > 0.0 {
                scored.push((score, idx));
            }
        }

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored
            .into_iter()
            .take(limit)
            .map(|(sc, idx)| guard.agents[idx].summary((sc * 10.0).round() / 10.0))
            .collect()
    }

    /// Suggest up to `limit` high-confidence specialist agents for an active turn,
    /// returning empty on casual small talk so simple turns stay fast.
    pub fn suggest_for_turn(
        &self,
        user_text: &str,
        project_slug: Option<&str>,
        limit: usize,
    ) -> Vec<AgentSummary> {
        let words = user_text.split_whitespace().count();
        let explicit = self.extract_explicit_mentions(user_text);
        if !explicit.is_empty() {
            return explicit
                .into_iter()
                .take(limit)
                .map(|a| a.summary(25.0))
                .collect();
        }
        if words < 4 {
            return Vec::new();
        }
        let mut hits = self.search(user_text, None, limit * 2);
        // Gentle contextual boost for known projects
        if let Some(proj) = project_slug {
            for h in &mut hits {
                let boost = match proj {
                    "atrium"
                        if matches!(
                            h.division.as_str(),
                            "engineering" | "product" | "marketing" | "security" | "testing"
                        ) =>
                    {
                        0.8
                    }
                    "randomly-selected"
                        if matches!(
                            h.division.as_str(),
                            "design" | "marketing" | "paid-media" | "product"
                        ) =>
                    {
                        0.9
                    }
                    "schoolwork"
                        if matches!(
                            h.division.as_str(),
                            "academic" | "research" | "engineering"
                        ) =>
                    {
                        0.9
                    }
                    _ => 0.0,
                };
                h.score = ((h.score + boost) * 10.0).round() / 10.0;
            }
            hits.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        // Only surface specialists when match confidence is genuinely strong
        hits.into_iter()
            .filter(|h| h.score >= 4.2)
            .take(limit)
            .collect()
    }

    /// Build a compact orchestrator hint block for the current turn prompt.
    pub fn turn_orchestration_block(
        &self,
        user_text: &str,
        project_slug: Option<&str>,
    ) -> (Vec<AgentSummary>, String) {
        let explicit = self.extract_explicit_mentions(user_text);
        if !explicit.is_empty() {
            let mut blocks = Vec::new();
            let mut summaries = Vec::new();
            for spec in explicit.into_iter().take(2) {
                summaries.push(spec.summary(25.0));
                let body_trim = if spec.body.len() > 6000 {
                    format!("{}...", &spec.body[..spec.body.floor_char_boundary(6000)])
                } else {
                    spec.body.clone()
                };
                blocks.push(format!(
                    "<active_specialist slug=\"{}\" name=\"{}\" division=\"{}\">\n{}\n</active_specialist>",
                    spec.slug, spec.name, spec.division, body_trim
                ));
            }
            return (summaries, blocks.join("\n\n"));
        }

        let suggested = self.suggest_for_turn(user_text, project_slug, 4);
        if suggested.is_empty() {
            return (Vec::new(), String::new());
        }
        let lines: Vec<String> = suggested
            .iter()
            .map(|a| {
                format!(
                    "- `{}` [{}] ({}): {}",
                    a.slug, a.division, a.name, a.description
                )
            })
            .collect();
        let block = format!(
            "<suggested_specialists total_catalog=\"{}\">\nRelevant specialist agents for this request (use `agents_read` to adopt one inline, `agents_delegate` to run one isolated specialist, or `agents_orchestrate` to run multiple specialists in parallel when multi-disciplinary work is needed):\n{}\n</suggested_specialists>",
            self.count(),
            lines.join("\n")
        );
        (suggested, block)
    }
}

/// Choose the right Neon tier for a delegated specialist agent (xhigh for deep/technical divisions, high for lighter divisions).
pub fn recommended_model_for_division(
    division: &str,
    reasoning_model: &str,
    background_model: &str,
) -> String {
    match division {
        "engineering" | "security" | "testing" | "product" | "finance" | "research"
        | "academic" | "spatial-computing" | "gis" | "healthcare" | "game-development"
        | "design" | "specialized" => reasoning_model.to_string(),
        _ => {
            if background_model.is_empty() {
                reasoning_model.to_string()
            } else {
                background_model.to_string()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AgentCatalog;
    use tempfile::tempdir;

    #[test]
    fn catalog_loads_frontmatter_and_matches_specialists() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("divisions.json"),
            r##"{"divisions":{"engineering":{"label":"Engineering","icon":"Code","color":"#3B82F6"},"security":{"label":"Security","icon":"Shield","color":"#EF4444"}}}"##,
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("engineering")).unwrap();
        std::fs::create_dir_all(dir.path().join("security")).unwrap();
        std::fs::write(
            dir.path().join("engineering/engineering-software-architect.md"),
            "---\nname: Software Architect\ndescription: System design, architecture trade-offs, and scalable backend services.\nvibe: Pragmatic.\n---\n# Body\nDesign cleanly.",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("security/security-engineer.md"),
            "---\nname: Security Engineer\ndescription: Threat modeling, auth review, vulnerability auditing, and hardening.\n---\n# Security\nFail closed.",
        )
        .unwrap();

        let cat = AgentCatalog::load_from_dir(dir.path());
        assert_eq!(cat.count(), 2);
        assert_eq!(cat.divisions().len(), 2);

        let hits = cat.suggest_for_turn(
            "Review our backend architecture trade-offs and system design",
            None,
            3,
        );
        assert!(!hits.is_empty());
        assert_eq!(hits[0].slug, "engineering-software-architect");

        let (explicit, block) =
            cat.turn_orchestration_block("@security-engineer audit our auth tokens", None);
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].slug, "security-engineer");
        assert!(block.contains("<active_specialist"));
    }
}
