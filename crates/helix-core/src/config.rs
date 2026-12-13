//! Typed configuration and `.env` loader for Helix.
//!
//! Structure lives in `config.toml`; secrets live in `.env` (or process env).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantConfig {
    pub name: String,
    pub wake_words: Vec<String>,
    pub timezone: String,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        Self {
            name: "Helix".into(),
            wake_words: vec!["hey helix".into()],
            timezone: "America/Indianapolis".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PeerAddr {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    pub role: String, // "core" | "body"
    pub name: String,
    pub core_url: String,
    pub peers: BTreeMap<String, PeerAddr>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            role: "body".into(),
            name: String::new(),
            core_url: String::new(),
            peers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackendConfig {
    pub provider: String, // "agy" | "gemini_api"
    pub agy_path: String,
    pub persistent_workers: bool,
    pub turn_timeout_s: f64,
    pub mcp_port: u16,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            provider: "agy".into(),
            agy_path: "auto".into(),
            persistent_workers: true,
            turn_timeout_s: 180.0,
            mcp_port: 7710,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RouterModelsConfig {
    pub execution: String,
    pub reasoning: String,
    pub background: String,
}

impl Default for RouterModelsConfig {
    fn default() -> Self {
        Self {
            execution: "gemini-4-neon-medium".into(),
            reasoning: "gemini-4-neon-xhigh".into(),
            background: "gemini-4-neon-high".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RouterConfig {
    pub enabled: bool,
    pub force_tier: String,
    pub models: RouterModelsConfig,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            force_tier: String::new(),
            models: RouterModelsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub mode: String, // "ask" | "auto"
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self { mode: "ask".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KnowledgeConfig {
    pub db_path: String,
    pub git_export_dir: String,
    pub git_auto_push: bool,
    pub embedding_endpoint: String,
    pub embedding_model: String,
    pub distill_hour_local: u8,
}

impl Default for KnowledgeConfig {
    fn default() -> Self {
        Self {
            db_path: "data/helix.db".into(),
            git_export_dir: String::new(),
            git_auto_push: false,
            embedding_endpoint: "http://127.0.0.1:11434".into(),
            embedding_model: "nomic-embed-text".into(),
            distill_hour_local: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    pub mode: String, // "local" | "live"
    pub hotkey: String,
    pub wake_word_enabled: bool,
    pub wake_threshold: f32,
    pub wake_frames: u32,
    pub end_of_speech_ms: u32,
    pub follow_up_window_s: f32,
    pub streaming_tts: bool,
    pub models_url: String,
    pub tts_voice: String,
    pub tts_speed: f32,
    pub stt_model: String,
    pub vad_threshold: f32,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            mode: "local".into(),
            hotkey: "ctrl_r".into(),
            wake_word_enabled: true,
            wake_threshold: 0.65,
            wake_frames: 2,
            end_of_speech_ms: 650,
            follow_up_window_s: 9.0,
            streaming_tts: true,
            models_url: "http://127.0.0.1:7720".into(),
            tts_voice: "bm_george".into(),
            tts_speed: 1.1,
            stt_model: "mlx-community/whisper-large-v3-turbo".into(),
            vad_threshold: 0.5,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeConfig {
    pub repos: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 7700,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IMessageConfig {
    pub enabled: bool,
    pub allowed_senders: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HelixConfig {
    pub assistant: AssistantConfig,
    pub node: NodeConfig,
    pub backend: BackendConfig,
    pub router: RouterConfig,
    pub safety: SafetyConfig,
    pub knowledge: KnowledgeConfig,
    pub voice: VoiceConfig,
    pub code: CodeConfig,
    pub server: ServerConfig,
    pub imessage: IMessageConfig,
    #[serde(skip)]
    pub root_dir: PathBuf,
}

impl Default for HelixConfig {
    fn default() -> Self {
        Self {
            assistant: AssistantConfig::default(),
            node: NodeConfig::default(),
            backend: BackendConfig::default(),
            router: RouterConfig::default(),
            safety: SafetyConfig::default(),
            knowledge: KnowledgeConfig::default(),
            voice: VoiceConfig::default(),
            code: CodeConfig::default(),
            server: ServerConfig::default(),
            imessage: IMessageConfig::default(),
            root_dir: default_root_dir(),
        }
    }
}

pub fn default_root_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("HELIX_HOME") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

impl HelixConfig {
    pub fn load(root: Option<&Path>) -> Result<Self> {
        let base = root.map(Path::to_path_buf).unwrap_or_else(default_root_dir);

        let env_file = base.join(".env");
        if env_file.is_file() {
            let _ = dotenvy::from_path(&env_file);
        }

        let cfg_file = base.join("config.toml");
        let mut cfg = if cfg_file.is_file() {
            let raw = std::fs::read_to_string(&cfg_file)
                .with_context(|| format!("failed reading {}", cfg_file.display()))?;
            toml::from_str::<HelixConfig>(&raw)
                .with_context(|| format!("failed parsing {}", cfg_file.display()))?
        } else {
            HelixConfig::default()
        };
        cfg.root_dir = base;
        Ok(cfg)
    }

    pub fn for_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root.into(),
            ..Self::default()
        }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root_dir.join("data")
    }

    pub fn db_file(&self) -> PathBuf {
        let p = PathBuf::from(&self.knowledge.db_path);
        if p.is_absolute() {
            p
        } else {
            self.root_dir.join(p)
        }
    }

    pub fn audit_log_file(&self) -> PathBuf {
        self.data_dir().join("actions.log")
    }
}
