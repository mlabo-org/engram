use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EngramConfig {
    /// Judge mode: "auto" (use Jev if available, else local), "jev", or "local"
    pub judge_mode: String,
    /// Optional explicit command path for typesafe-keychain
    pub jev_command: Option<String>,
    /// Jev model alias
    pub jev_model: String,
    /// Thresholds for hippocampal gatekeeping (0.0..1.0)
    pub thresholds: ThresholdConfig,
    /// TTL defaults in seconds
    pub ttl: TtlConfig,
    /// Retention period for forgotten memories before permanent deletion (days)
    pub trash_retention_days: i64,
    /// Brief output budget
    pub brief_max_chars: usize,
    pub brief_max_items: usize,
    /// Log ingestor sources and scope inference rules
    pub ingest: IngestConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThresholdConfig {
    /// Minimum score to save as tentative episode
    pub save_min: f64,
    /// Minimum score to save as strong long-TTL memory
    pub strong_min: f64,
    /// Minimum pain score for promoting to the `pain` layer (long retention)
    pub pain_min: f64,
    /// Minimum pain score when the semantic judge explicitly classified `layer == "pain"`
    pub pain_layer_min: f64,
    /// Minimum pain score for single-shot promotion queue entry
    pub promotion_pain_min: f64,
    /// Minimum promotion probability for profile-layer auto-enqueue on ingest
    pub promotion_prob_min: f64,
    /// Minimum relevance score when filtering recall hits via Jev
    pub recall_min: f64,
    /// Minimum access count before an active memory becomes a promotion candidate
    pub promote_access_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtlConfig {
    pub episode_tentative_secs: i64,
    pub episode_strong_secs: i64,
    pub profile_secs: i64,
    pub pain_secs: i64,
    pub reinforce_bonus_secs: i64,
    pub max_ttl_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeRule {
    pub keyword: String,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IngestConfig {
    pub antigravity_enabled: bool,
    pub antigravity_brain_dir: Option<String>,
    pub claude_enabled: bool,
    pub claude_projects_dir: Option<String>,
    pub codex_enabled: bool,
    pub codex_sessions_dir: Option<String>,
    /// Maximum sessions to process per sleep run (0 = unlimited)
    pub max_sessions_per_run: usize,
    /// Maximum candidate turns to judge per session per run
    pub max_candidates_per_session: usize,
    /// Optional user-defined keyword -> scope mapping (portable; empty by default)
    pub scope_rules: Vec<ScopeRule>,
}

impl Default for ThresholdConfig {
    fn default() -> Self {
        Self {
            save_min: 0.68,
            strong_min: 0.90,
            pain_min: 0.75,
            pain_layer_min: 0.68,
            promotion_pain_min: 0.80,
            promotion_prob_min: 0.90,
            recall_min: 0.55,
            promote_access_count: 3,
        }
    }
}

impl Default for TtlConfig {
    fn default() -> Self {
        Self {
            episode_tentative_secs: 14 * 86_400, // 14 days
            episode_strong_secs: 60 * 86_400,    // 60 days
            profile_secs: 90 * 86_400,           // 90 days
            pain_secs: 180 * 86_400,             // 180 days
            reinforce_bonus_secs: 14 * 86_400,   // +14 days per recall
            max_ttl_secs: 180 * 86_400,          // cap 180 days
        }
    }
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            antigravity_enabled: true,
            antigravity_brain_dir: None,
            claude_enabled: false,
            claude_projects_dir: None,
            codex_enabled: false,
            codex_sessions_dir: None,
            max_sessions_per_run: 50,
            max_candidates_per_session: 12,
            scope_rules: Vec::new(),
        }
    }
}

impl Default for EngramConfig {
    fn default() -> Self {
        Self {
            judge_mode: "auto".to_string(),
            jev_command: None,
            jev_model: "jev-latest".to_string(),
            thresholds: ThresholdConfig::default(),
            ttl: TtlConfig::default(),
            trash_retention_days: 30,
            brief_max_chars: 960,
            brief_max_items: 8,
            ingest: IngestConfig::default(),
        }
    }
}

pub fn resolve_data_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(env_dir) = std::env::var("ENGRAM_DATA_DIR") {
        if !env_dir.trim().is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    if let Some(base) = dirs::data_dir() {
        return base.join("engram");
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".local/share/engram");
    }
    PathBuf::from(".engram-data")
}

pub fn load_or_init_config(data_dir: &Path) -> Result<EngramConfig, String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data dir {}: {}", data_dir.display(), e))?;
    let cfg_path = data_dir.join("config.json");
    if cfg_path.exists() {
        let raw = fs::read_to_string(&cfg_path)
            .map_err(|e| format!("failed to read {}: {}", cfg_path.display(), e))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("invalid config JSON {}: {}", cfg_path.display(), e))
    } else {
        let cfg = EngramConfig::default();
        let pretty = serde_json::to_string_pretty(&cfg)
            .map_err(|e| format!("failed to serialize default config: {}", e))?;
        fs::write(&cfg_path, pretty)
            .map_err(|e| format!("failed to write {}: {}", cfg_path.display(), e))?;
        Ok(cfg)
    }
}

pub fn resolve_antigravity_brain_dir(cfg: &EngramConfig) -> Option<PathBuf> {
    if let Some(ref custom) = cfg.ingest.antigravity_brain_dir {
        let p = expand_tilde(custom);
        if p.exists() {
            return Some(p);
        }
    }
    let home = dirs::home_dir()?;
    let default_path = home.join(".gemini/antigravity/brain");
    if default_path.exists() {
        Some(default_path)
    } else {
        None
    }
}

pub fn resolve_jev_binary(cfg: &EngramConfig) -> Option<PathBuf> {
    if let Some(ref custom) = cfg.jev_command {
        let p = expand_tilde(custom);
        return if p.exists() { Some(p) } else { None };
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("typesafe-keychain");
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let candidates = [
            home.join(".agents/skills/typesafe-ai/bin/darwin-arm64/typesafe-keychain"),
            home.join(".agents/skills/typesafe-ai/bin/darwin-x86_64/typesafe-keychain"),
            home.join(".agents/skills/typesafe-ai/bin/linux-x86_64/typesafe-keychain"),
            home.join(".local/bin/typesafe-keychain"),
        ];
        for cand in candidates {
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}
