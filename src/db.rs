use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use ulid::Ulid;

use crate::config::EngramConfig;
use crate::redact::{redact_secrets, truncate_chars};

pub const SCHEMA_VERSION: i64 = 1;

const DDL_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version     INTEGER PRIMARY KEY,
    applied_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS memories (
    id                TEXT PRIMARY KEY,
    layer             TEXT NOT NULL CHECK (layer IN (
                          'profile',
                          'episode',
                          'pain',
                          'promotion_candidate'
                      )),
    scope             TEXT NOT NULL DEFAULT 'global',
    title             TEXT NOT NULL,
    summary           TEXT NOT NULL,
    detail            TEXT NOT NULL DEFAULT '',
    tags_json         TEXT NOT NULL DEFAULT '[]',
    importance        REAL NOT NULL DEFAULT 0.5 CHECK (importance BETWEEN 0.0 AND 1.0),
    pain_score        REAL NOT NULL DEFAULT 0.0 CHECK (pain_score BETWEEN 0.0 AND 1.0),
    confidence        REAL NOT NULL DEFAULT 0.5 CHECK (confidence BETWEEN 0.0 AND 1.0),
    ttl_seconds       INTEGER,
    expires_at        TEXT,
    pinned            INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    access_count      INTEGER NOT NULL DEFAULT 0,
    last_accessed_at  TEXT,
    status            TEXT NOT NULL DEFAULT 'active' CHECK (status IN (
                          'active',
                          'superseded',
                          'forgotten',
                          'promoted'
                      )),
    superseded_by     TEXT REFERENCES memories(id) ON DELETE SET NULL,
    source_host       TEXT NOT NULL DEFAULT 'manual',
    source_session_id TEXT,
    source_ref        TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memories_active_layer
    ON memories(status, layer, scope, expires_at);
CREATE INDEX IF NOT EXISTS idx_memories_expires
    ON memories(status, expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_memories_session
    ON memories(source_host, source_session_id);

CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
    title,
    summary,
    detail,
    tags_json,
    content='memories',
    content_rowid='rowid',
    tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS trg_memories_ai AFTER INSERT ON memories BEGIN
    INSERT INTO memories_fts(rowid, title, summary, detail, tags_json)
    VALUES (new.rowid, new.title, new.summary, new.detail, new.tags_json);
END;

CREATE TRIGGER IF NOT EXISTS trg_memories_ad AFTER DELETE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, title, summary, detail, tags_json)
    VALUES ('delete', old.rowid, old.title, old.summary, old.detail, old.tags_json);
END;

CREATE TRIGGER IF NOT EXISTS trg_memories_au AFTER UPDATE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, title, summary, detail, tags_json)
    VALUES ('delete', old.rowid, old.title, old.summary, old.detail, old.tags_json);
    INSERT INTO memories_fts(rowid, title, summary, detail, tags_json)
    VALUES (new.rowid, new.title, new.summary, new.detail, new.tags_json);
END;

CREATE TABLE IF NOT EXISTS memory_events (
    id           TEXT PRIMARY KEY,
    memory_id    TEXT REFERENCES memories(id) ON DELETE CASCADE,
    event_type   TEXT NOT NULL CHECK (event_type IN (
                     'ingested', 'rejected', 'recalled', 'reinforced',
                     'ttl_extended', 'superseded', 'forgotten', 'restored',
                     'promoted', 'edited', 'pinned', 'unpinned'
                 )),
    judge_kind   TEXT NOT NULL,
    score        REAL,
    reason       TEXT NOT NULL DEFAULT '',
    payload_json TEXT NOT NULL DEFAULT '{}',
    created_at   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_events_memory
    ON memory_events(memory_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_memory_events_time
    ON memory_events(created_at DESC);

CREATE TABLE IF NOT EXISTS consolidation_runs (
    id               TEXT PRIMARY KEY,
    host             TEXT NOT NULL,
    session_id       TEXT NOT NULL,
    source_path      TEXT NOT NULL,
    last_line_offset INTEGER NOT NULL DEFAULT 0,
    last_step_index  INTEGER NOT NULL DEFAULT -1,
    file_size_bytes  INTEGER NOT NULL DEFAULT 0,
    file_mtime_unix  INTEGER NOT NULL DEFAULT 0,
    status           TEXT NOT NULL CHECK (status IN ('ok', 'partial', 'failed')),
    error_message    TEXT,
    processed_at     TEXT NOT NULL,
    UNIQUE(host, session_id)
);

CREATE TABLE IF NOT EXISTS promotion_queue (
    id            TEXT PRIMARY KEY,
    memory_id     TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    target_kind   TEXT NOT NULL CHECK (target_kind IN ('rule', 'skill')),
    target_hint   TEXT NOT NULL DEFAULT '',
    proposal_text TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'dismissed')),
    created_at    TEXT NOT NULL,
    resolved_at   TEXT
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub layer: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub detail: String,
    pub tags: Vec<String>,
    pub importance: f64,
    pub pain_score: f64,
    pub confidence: f64,
    pub ttl_seconds: Option<i64>,
    pub expires_at: Option<String>,
    pub pinned: bool,
    pub access_count: i64,
    pub last_accessed_at: Option<String>,
    pub status: String,
    pub superseded_by: Option<String>,
    pub source_host: String,
    pub source_session_id: Option<String>,
    pub source_ref: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMemory {
    pub layer: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub detail: String,
    pub tags: Vec<String>,
    pub importance: f64,
    pub pain_score: f64,
    pub confidence: f64,
    pub ttl_seconds: Option<i64>,
    pub pinned: bool,
    pub source_host: String,
    pub source_session_id: Option<String>,
    pub source_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEvent {
    pub id: String,
    pub memory_id: Option<String>,
    pub event_type: String,
    pub judge_kind: String,
    pub score: Option<f64>,
    pub reason: String,
    pub payload_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromotionItem {
    pub id: String,
    pub memory_id: String,
    pub memory_title: String,
    pub memory_summary: String,
    pub target_kind: String,
    pub target_hint: String,
    pub proposal_text: String,
    pub status: String,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidationRun {
    pub id: String,
    pub host: String,
    pub session_id: String,
    pub source_path: String,
    pub last_line_offset: i64,
    pub last_step_index: i64,
    pub file_size_bytes: i64,
    pub file_mtime_unix: i64,
    pub status: String,
    pub error_message: Option<String>,
    pub processed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbStats {
    pub active_total: i64,
    pub active_profile: i64,
    pub active_episode: i64,
    pub active_pain: i64,
    pub active_promotion_candidate: i64,
    pub expiring_within_48h: i64,
    pub forgotten_trash: i64,
    pub superseded_total: i64,
    pub promoted_total: i64,
    pub pending_promotions: i64,
    pub total_events: i64,
    pub consolidation_runs: i64,
}

pub struct BrainDb {
    conn: Connection,
}

impl BrainDb {
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create db dir {}: {}", parent.display(), e))?;
        }
        let conn = Connection::open(db_path)
            .map_err(|e| format!("failed to open sqlite {}: {}", db_path.display(), e))?;
        Self::init_conn(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| format!("failed to set sqlite pragmas: {}", e))?;

        conn.execute_batch(DDL_V1)
            .map_err(|e| format!("failed to apply DDL v1: {}", e))?;

        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, ?2)",
            params![SCHEMA_VERSION, now],
        )
        .map_err(|e| format!("failed to record schema version: {}", e))?;

        Ok(Self { conn })
    }

    pub fn insert_memory(
        &self,
        input: &NewMemory,
        judge_kind: &str,
        judge_score: Option<f64>,
        reason: &str,
    ) -> Result<Memory, String> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Ulid::new().to_string();

        let layer = normalize_layer(&input.layer);
        let scope = if input.scope.trim().is_empty() {
            "global".to_string()
        } else {
            input.scope.trim().to_string()
        };
        let title = truncate_chars(&redact_secrets(input.title.trim()), 120);
        let summary = truncate_chars(&redact_secrets(input.summary.trim()), 320);
        let detail = redact_secrets(input.detail.trim());
        let tags_json = serde_json::to_string(&input.tags).unwrap_or_else(|_| "[]".to_string());

        let expires_at = if input.pinned {
            None
        } else {
            input
                .ttl_seconds
                .map(|secs| (now + Duration::seconds(secs.max(60))).to_rfc3339())
        };

        self.conn
            .execute(
                "INSERT INTO memories (
                    id, layer, scope, title, summary, detail, tags_json,
                    importance, pain_score, confidence, ttl_seconds, expires_at,
                    pinned, access_count, last_accessed_at, status, superseded_by,
                    source_host, source_session_id, source_ref, created_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11, ?12,
                    ?13, 0, NULL, 'active', NULL,
                    ?14, ?15, ?16, ?17, ?18
                 )",
                params![
                    id,
                    layer,
                    scope,
                    title,
                    summary,
                    detail,
                    tags_json,
                    input.importance.clamp(0.0, 1.0),
                    input.pain_score.clamp(0.0, 1.0),
                    input.confidence.clamp(0.0, 1.0),
                    input.ttl_seconds,
                    expires_at,
                    if input.pinned { 1 } else { 0 },
                    input.source_host,
                    input.source_session_id,
                    input.source_ref,
                    now_str,
                    now_str
                ],
            )
            .map_err(|e| format!("failed to insert memory: {}", e))?;

        self.log_event(
            Some(&id),
            "ingested",
            judge_kind,
            judge_score,
            reason,
            &serde_json::json!({ "layer": layer, "scope": scope }).to_string(),
        )?;

        self.get_memory(&id)?
            .ok_or_else(|| "inserted memory not found".to_string())
    }

    pub fn log_event(
        &self,
        memory_id: Option<&str>,
        event_type: &str,
        judge_kind: &str,
        score: Option<f64>,
        reason: &str,
        payload_json: &str,
    ) -> Result<(), String> {
        let id = Ulid::new().to_string();
        let now = Utc::now().to_rfc3339();
        self.conn
            .execute(
                "INSERT INTO memory_events (id, memory_id, event_type, judge_kind, score, reason, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, memory_id, event_type, judge_kind, score, reason, payload_json, now],
            )
            .map_err(|e| format!("failed to log event: {}", e))?;
        Ok(())
    }

    pub fn get_memory(&self, id: &str) -> Result<Option<Memory>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, layer, scope, title, summary, detail, tags_json,
                        importance, pain_score, confidence, ttl_seconds, expires_at,
                        pinned, access_count, last_accessed_at, status, superseded_by,
                        source_host, source_session_id, source_ref, created_at, updated_at
                 FROM memories WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_row(params![id], row_to_memory)
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn list_memories(
        &self,
        status: Option<&str>,
        layer: Option<&str>,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Memory>, String> {
        let now_str = Utc::now().to_rfc3339();
        let mut sql = String::from(
            "SELECT id, layer, scope, title, summary, detail, tags_json,
                    importance, pain_score, confidence, ttl_seconds, expires_at,
                    pinned, access_count, last_accessed_at, status, superseded_by,
                    source_host, source_session_id, source_ref, created_at, updated_at
             FROM memories WHERE 1=1",
        );
        let mut vals: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(st) = status {
            sql.push_str(" AND status = ?");
            vals.push(rusqlite::types::Value::Text(st.to_string()));
            if st == "active" {
                // Respect TTL even before sleep sweep has moved expired rows to trash
                sql.push_str(" AND (pinned = 1 OR expires_at IS NULL OR expires_at > ?)");
                vals.push(rusqlite::types::Value::Text(now_str));
            }
        }
        if let Some(ly) = layer {
            sql.push_str(" AND layer = ?");
            vals.push(rusqlite::types::Value::Text(ly.to_string()));
        }
        if let Some(sc) = scope {
            sql.push_str(" AND (scope = ? OR scope = 'global')");
            vals.push(rusqlite::types::Value::Text(sc.to_string()));
        }
        sql.push_str(" ORDER BY pinned DESC, importance DESC, updated_at DESC LIMIT ?");
        vals.push(rusqlite::types::Value::Integer(limit.max(1) as i64));

        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), row_to_memory)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 3-stage hybrid search: FTS5 trigram AND -> FTS5 trigram OR -> LIKE fallback.
    /// Automatically excludes expired (unpinned) active rows even before sweep runs.
    pub fn search_memories(
        &self,
        query: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Memory>, String> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_memories(Some("active"), None, scope, limit);
        }

        let now_str = Utc::now().to_rfc3339();
        let tokens: Vec<&str> = trimmed
            .split(|c: char| c.is_whitespace() || c == '　')
            .filter(|t| !t.is_empty())
            .collect();
        let trigram_terms: Vec<String> = tokens
            .iter()
            .filter(|t| t.chars().count() >= 3)
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect();

        let mut results: Vec<Memory> = Vec::new();

        if !trigram_terms.is_empty() {
            // Stage 1: strict AND across multi-term queries for precision
            let strict_q = trigram_terms.join(" AND ");
            results = self.run_fts_query(&strict_q, &now_str, scope, limit);

            // Stage 2: relax to OR only if strict AND found nothing and multiple terms exist
            if results.is_empty() && trigram_terms.len() > 1 {
                let relaxed_q = trigram_terms.join(" OR ");
                results = self.run_fts_query(&relaxed_q, &now_str, scope, limit);
            }
        }

        // Stage 3: LIKE fallback for short (<3 chars) queries or empty FTS hit
        if results.is_empty() {
            let escaped = trimmed
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let pattern = format!("%{}%", escaped);
            let mut sql = String::from(
                "SELECT id, layer, scope, title, summary, detail, tags_json,
                        importance, pain_score, confidence, ttl_seconds, expires_at,
                        pinned, access_count, last_accessed_at, status, superseded_by,
                        source_host, source_session_id, source_ref, created_at, updated_at
                 FROM memories
                 WHERE status = 'active'
                   AND (pinned = 1 OR expires_at IS NULL OR expires_at > ?1)
                   AND (title LIKE ?2 ESCAPE '\\' OR summary LIKE ?2 ESCAPE '\\'
                        OR detail LIKE ?2 ESCAPE '\\' OR tags_json LIKE ?2 ESCAPE '\\')",
            );
            let mut vals: Vec<rusqlite::types::Value> = vec![
                rusqlite::types::Value::Text(now_str),
                rusqlite::types::Value::Text(pattern),
            ];
            if let Some(sc) = scope {
                sql.push_str(" AND (scope = ?3 OR scope = 'global')");
                vals.push(rusqlite::types::Value::Text(sc.to_string()));
                sql.push_str(" ORDER BY pinned DESC, importance DESC, updated_at DESC LIMIT ?4");
            } else {
                sql.push_str(" ORDER BY pinned DESC, importance DESC, updated_at DESC LIMIT ?3");
            }
            vals.push(rusqlite::types::Value::Integer(limit.max(1) as i64));

            let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(vals.iter()), row_to_memory)
                .map_err(|e| e.to_string())?;
            for r in rows {
                results.push(r.map_err(|e| e.to_string())?);
            }
        }

        Ok(results)
    }

    fn run_fts_query(
        &self,
        fts_query: &str,
        now_str: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Vec<Memory> {
        let mut sql = String::from(
            "SELECT m.id, m.layer, m.scope, m.title, m.summary, m.detail, m.tags_json,
                    m.importance, m.pain_score, m.confidence, m.ttl_seconds, m.expires_at,
                    m.pinned, m.access_count, m.last_accessed_at, m.status, m.superseded_by,
                    m.source_host, m.source_session_id, m.source_ref, m.created_at, m.updated_at
             FROM memories_fts f
             JOIN memories m ON m.rowid = f.rowid
             WHERE memories_fts MATCH ?1
               AND m.status = 'active'
               AND (m.pinned = 1 OR m.expires_at IS NULL OR m.expires_at > ?2)",
        );
        let mut vals: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Text(fts_query.to_string()),
            rusqlite::types::Value::Text(now_str.to_string()),
        ];
        if let Some(sc) = scope {
            sql.push_str(" AND (m.scope = ?3 OR m.scope = 'global')");
            vals.push(rusqlite::types::Value::Text(sc.to_string()));
            sql.push_str(" ORDER BY bm25(memories_fts), m.importance DESC LIMIT ?4");
        } else {
            sql.push_str(" ORDER BY bm25(memories_fts), m.importance DESC LIMIT ?3");
        }
        vals.push(rusqlite::types::Value::Integer(limit.max(1) as i64));

        let mut out = Vec::new();
        if let Ok(mut stmt) = self.conn.prepare(&sql) {
            if let Ok(rows) =
                stmt.query_map(rusqlite::params_from_iter(vals.iter()), row_to_memory)
            {
                for r in rows.flatten() {
                    out.push(r);
                }
            }
        }
        out
    }

    /// Reinforce memory on recall: bump access_count, extend TTL logarithmically, enqueue promotion if threshold reached.
    pub fn reinforce_memory(
        &self,
        id: &str,
        cfg: &EngramConfig,
        query: &str,
        judge_kind: &str,
        score: Option<f64>,
    ) -> Result<Option<Memory>, String> {
        let Some(mem) = self.get_memory(id)? else {
            return Ok(None);
        };
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let new_access = mem.access_count + 1;

        let new_expires = if mem.pinned {
            None
        } else {
            let base_exp = mem
                .expires_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(now);
            let base = if base_exp < now { now } else { base_exp };
            let cap = now + Duration::seconds(cfg.ttl.max_ttl_secs);
            let extended = base + Duration::seconds(cfg.ttl.reinforce_bonus_secs);
            Some(if extended > cap { cap } else { extended }.to_rfc3339())
        };

        self.conn
            .execute(
                "UPDATE memories
                 SET access_count = ?1, last_accessed_at = ?2, expires_at = ?3, updated_at = ?2
                 WHERE id = ?4",
                params![new_access, now_str, new_expires, id],
            )
            .map_err(|e| format!("failed to reinforce memory: {}", e))?;

        self.log_event(
            Some(id),
            "recalled",
            judge_kind,
            score,
            &format!("recalled by query: {}", truncate_chars(query, 80)),
            &serde_json::json!({ "access_count": new_access }).to_string(),
        )?;

        if new_access >= cfg.thresholds.promote_access_count && mem.status == "active" {
            self.ensure_promotion_candidate(
                id,
                "rule",
                "GEMINI.md / AGENTS.md",
                &format!("- [{}] {}", mem.title, mem.summary),
            )?;
        }

        self.get_memory(id)
    }

    pub fn ensure_promotion_candidate(
        &self,
        memory_id: &str,
        target_kind: &str,
        target_hint: &str,
        proposal_text: &str,
    ) -> Result<(), String> {
        // Do not re-enqueue if already pending, approved, or explicitly dismissed by user
        let exists: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM promotion_queue WHERE memory_id = ?1",
                params![memory_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if exists > 0 {
            return Ok(());
        }
        let id = Ulid::new().to_string();
        let now = Utc::now().to_rfc3339();
        let kind = if target_kind == "skill" { "skill" } else { "rule" };
        self.conn
            .execute(
                "INSERT INTO promotion_queue (id, memory_id, target_kind, target_hint, proposal_text, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
                params![id, memory_id, kind, target_hint, proposal_text, now],
            )
            .map_err(|e| format!("failed to insert promotion candidate: {}", e))?;
        Ok(())
    }

    pub fn forget_memory(&self, id: &str, actor: &str, reason: &str) -> Result<bool, String> {
        let now = Utc::now().to_rfc3339();
        let changed = self
            .conn
            .execute(
                "UPDATE memories SET status = 'forgotten', pinned = 0, updated_at = ?1 WHERE id = ?2 AND status != 'forgotten'",
                params![now, id],
            )
            .map_err(|e| e.to_string())?;
        if changed > 0 {
            self.log_event(Some(id), "forgotten", actor, None, reason, "{}")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn restore_memory(&self, id: &str, cfg: &EngramConfig) -> Result<bool, String> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let expires = (now + Duration::seconds(cfg.ttl.episode_tentative_secs)).to_rfc3339();
        let changed = self
            .conn
            .execute(
                "UPDATE memories SET status = 'active', expires_at = ?1, updated_at = ?2 WHERE id = ?3 AND status = 'forgotten'",
                params![expires, now_str, id],
            )
            .map_err(|e| e.to_string())?;
        if changed > 0 {
            self.log_event(Some(id), "restored", "user", None, "restored from trash", "{}")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<bool, String> {
        let now = Utc::now().to_rfc3339();
        let changed = if pinned {
            self.conn
                .execute(
                    "UPDATE memories SET pinned = 1, expires_at = NULL, updated_at = ?1 WHERE id = ?2",
                    params![now, id],
                )
                .map_err(|e| e.to_string())?
        } else {
            let exp = (Utc::now() + Duration::days(30)).to_rfc3339();
            self.conn
                .execute(
                    "UPDATE memories SET pinned = 0, expires_at = ?1, updated_at = ?2 WHERE id = ?3",
                    params![exp, now, id],
                )
                .map_err(|e| e.to_string())?
        };
        if changed > 0 {
            self.log_event(
                Some(id),
                if pinned { "pinned" } else { "unpinned" },
                "user",
                None,
                if pinned { "pinned by user" } else { "unpinned by user" },
                "{}",
            )?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn update_memory_text(
        &self,
        id: &str,
        title: &str,
        summary: &str,
        detail: &str,
        layer: &str,
        scope: &str,
    ) -> Result<bool, String> {
        let now = Utc::now().to_rfc3339();
        let ly = normalize_layer(layer);
        let changed = self
            .conn
            .execute(
                "UPDATE memories
                 SET title = ?1, summary = ?2, detail = ?3, layer = ?4, scope = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![
                    truncate_chars(&redact_secrets(title.trim()), 120),
                    truncate_chars(&redact_secrets(summary.trim()), 320),
                    redact_secrets(detail.trim()),
                    ly,
                    scope.trim(),
                    now,
                    id
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed > 0 {
            self.log_event(Some(id), "edited", "user", None, "edited in UI/CLI", "{}")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Sweep expired active memories to 'forgotten' and purge old trash.
    pub fn sweep_expired(&self, trash_retention_days: i64) -> Result<(usize, usize), String> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM memories
                 WHERE status = 'active' AND pinned = 0
                   AND expires_at IS NOT NULL AND expires_at < ?1",
            )
            .map_err(|e| e.to_string())?;
        let expired_ids: Vec<String> = stmt
            .query_map(params![now_str], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();

        for id in &expired_ids {
            self.forget_memory(id, "local", "TTL expired")?;
        }

        let cutoff = (now - Duration::days(trash_retention_days.max(1))).to_rfc3339();
        let purged = self
            .conn
            .execute(
                "DELETE FROM memories WHERE status = 'forgotten' AND updated_at < ?1",
                params![cutoff],
            )
            .map_err(|e| e.to_string())?;

        Ok((expired_ids.len(), purged))
    }

    pub fn exists_similar_summary(&self, summary: &str, source_session_id: Option<&str>) -> Result<bool, String> {
        let norm = summary.trim();
        let count: i64 = if let Some(sid) = source_session_id {
            self.conn
                .query_row(
                    "SELECT COUNT(*) FROM memories WHERE status = 'active' AND (summary = ?1 OR (source_session_id = ?2 AND summary = ?1))",
                    params![norm, sid],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?
        } else {
            self.conn
                .query_row(
                    "SELECT COUNT(*) FROM memories WHERE status = 'active' AND summary = ?1",
                    params![norm],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?
        };
        Ok(count > 0)
    }

    /// Build a compact SessionStart brief (bounded by max_chars and max_items to preserve prompt cache).
    pub fn build_brief(&self, scope: Option<&str>, cfg: &EngramConfig) -> Result<String, String> {
        let profiles = self.list_memories(Some("active"), Some("profile"), scope, 4)?;
        let pains = self.list_memories(Some("active"), Some("pain"), scope, 2)?;
        let episodes = self.list_memories(Some("active"), Some("episode"), scope, 4)?;

        let mut lines: Vec<String> = Vec::new();
        let mut count = 0usize;
        for m in profiles.into_iter().chain(pains).chain(episodes) {
            if count >= cfg.brief_max_items {
                break;
            }
            let title_clean = m.title.trim_end_matches("...").trim();
            let line = if !title_clean.is_empty() && m.summary.starts_with(title_clean) {
                format!("- [{}] {}", m.layer, m.summary)
            } else {
                format!("- [{}] {}: {}", m.layer, m.title, m.summary)
            };
            lines.push(line);
            count += 1;
        }
        if lines.is_empty() {
            return Ok(String::new());
        }
        let body = lines.join("\n");
        Ok(truncate_chars(&body, cfg.brief_max_chars))
    }

    pub fn list_events(&self, limit: usize) -> Result<Vec<MemoryEvent>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, memory_id, event_type, judge_kind, score, reason, payload_json, created_at
                 FROM memory_events ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit.max(1) as i64], |r| {
                Ok(MemoryEvent {
                    id: r.get(0)?,
                    memory_id: r.get(1)?,
                    event_type: r.get(2)?,
                    judge_kind: r.get(3)?,
                    score: r.get(4)?,
                    reason: r.get(5)?,
                    payload_json: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_promotions(&self, status: Option<&str>) -> Result<Vec<PromotionItem>, String> {
        let mut sql = String::from(
            "SELECT p.id, p.memory_id, m.title, m.summary, p.target_kind, p.target_hint,
                    p.proposal_text, p.status, p.created_at, p.resolved_at
             FROM promotion_queue p
             JOIN memories m ON m.id = p.memory_id",
        );
        let mut vals: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(st) = status {
            sql.push_str(" WHERE p.status = ?1");
            vals.push(rusqlite::types::Value::Text(st.to_string()));
        }
        sql.push_str(" ORDER BY p.created_at DESC LIMIT 100");
        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals.iter()), |r| {
                Ok(PromotionItem {
                    id: r.get(0)?,
                    memory_id: r.get(1)?,
                    memory_title: r.get(2)?,
                    memory_summary: r.get(3)?,
                    target_kind: r.get(4)?,
                    target_hint: r.get(5)?,
                    proposal_text: r.get(6)?,
                    status: r.get(7)?,
                    created_at: r.get(8)?,
                    resolved_at: r.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn resolve_promotion(&self, promo_id: &str, approve: bool) -> Result<bool, String> {
        let now = Utc::now().to_rfc3339();
        let memory_id: Option<String> = self
            .conn
            .query_row(
                "SELECT memory_id FROM promotion_queue WHERE id = ?1",
                params![promo_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(mem_id) = memory_id else {
            return Ok(false);
        };
        let status = if approve { "approved" } else { "dismissed" };
        self.conn
            .execute(
                "UPDATE promotion_queue SET status = ?1, resolved_at = ?2 WHERE id = ?3",
                params![status, now, promo_id],
            )
            .map_err(|e| e.to_string())?;
        if approve {
            self.conn
                .execute(
                    "UPDATE memories SET status = 'promoted', updated_at = ?1 WHERE id = ?2",
                    params![now, mem_id],
                )
                .map_err(|e| e.to_string())?;
            self.log_event(
                Some(&mem_id),
                "promoted",
                "user",
                None,
                "approved promotion candidate",
                "{}",
            )?;
        }
        Ok(true)
    }

    pub fn get_consolidation_run(
        &self,
        host: &str,
        session_id: &str,
    ) -> Result<Option<ConsolidationRun>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, host, session_id, source_path, last_line_offset, last_step_index,
                        file_size_bytes, file_mtime_unix, status, error_message, processed_at
                 FROM consolidation_runs WHERE host = ?1 AND session_id = ?2",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_row(params![host, session_id], |r| {
            Ok(ConsolidationRun {
                id: r.get(0)?,
                host: r.get(1)?,
                session_id: r.get(2)?,
                source_path: r.get(3)?,
                last_line_offset: r.get(4)?,
                last_step_index: r.get(5)?,
                file_size_bytes: r.get(6)?,
                file_mtime_unix: r.get(7)?,
                status: r.get(8)?,
                error_message: r.get(9)?,
                processed_at: r.get(10)?,
            })
        })
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn upsert_consolidation_run(&self, run: &ConsolidationRun) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO consolidation_runs (
                    id, host, session_id, source_path, last_line_offset, last_step_index,
                    file_size_bytes, file_mtime_unix, status, error_message, processed_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(host, session_id) DO UPDATE SET
                    source_path = excluded.source_path,
                    last_line_offset = excluded.last_line_offset,
                    last_step_index = excluded.last_step_index,
                    file_size_bytes = excluded.file_size_bytes,
                    file_mtime_unix = excluded.file_mtime_unix,
                    status = excluded.status,
                    error_message = excluded.error_message,
                    processed_at = excluded.processed_at",
                params![
                    run.id,
                    run.host,
                    run.session_id,
                    run.source_path,
                    run.last_line_offset,
                    run.last_step_index,
                    run.file_size_bytes,
                    run.file_mtime_unix,
                    run.status,
                    run.error_message,
                    run.processed_at
                ],
            )
            .map_err(|e| format!("failed to upsert consolidation run: {}", e))?;
        Ok(())
    }

    pub fn list_consolidation_runs(&self, limit: usize) -> Result<Vec<ConsolidationRun>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, host, session_id, source_path, last_line_offset, last_step_index,
                        file_size_bytes, file_mtime_unix, status, error_message, processed_at
                 FROM consolidation_runs ORDER BY processed_at DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit.max(1) as i64], |r| {
                Ok(ConsolidationRun {
                    id: r.get(0)?,
                    host: r.get(1)?,
                    session_id: r.get(2)?,
                    source_path: r.get(3)?,
                    last_line_offset: r.get(4)?,
                    last_step_index: r.get(5)?,
                    file_size_bytes: r.get(6)?,
                    file_mtime_unix: r.get(7)?,
                    status: r.get(8)?,
                    error_message: r.get(9)?,
                    processed_at: r.get(10)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn stats(&self) -> Result<DbStats, String> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let soon = (now + Duration::hours(48)).to_rfc3339();
        let count_q = |sql: &str| -> Result<i64, String> {
            self.conn
                .query_row(sql, [], |r| r.get(0))
                .map_err(|e| e.to_string())
        };
        let count_active = |extra_where: &str| -> Result<i64, String> {
            let sql = format!(
                "SELECT COUNT(*) FROM memories
                 WHERE status = 'active'
                   AND (pinned = 1 OR expires_at IS NULL OR expires_at > ?1) {}",
                extra_where
            );
            self.conn
                .query_row(&sql, params![now_str], |r| r.get(0))
                .map_err(|e| e.to_string())
        };
        let expiring: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memories
                 WHERE status = 'active' AND pinned = 0
                   AND expires_at IS NOT NULL AND expires_at > ?1 AND expires_at < ?2",
                params![now_str, soon],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;

        Ok(DbStats {
            active_total: count_active("")?,
            active_profile: count_active("AND layer = 'profile'")?,
            active_episode: count_active("AND layer = 'episode'")?,
            active_pain: count_active("AND layer = 'pain'")?,
            active_promotion_candidate: count_active("AND layer = 'promotion_candidate'")?,
            expiring_within_48h: expiring,
            forgotten_trash: count_q("SELECT COUNT(*) FROM memories WHERE status = 'forgotten'")?,
            superseded_total: count_q("SELECT COUNT(*) FROM memories WHERE status = 'superseded'")?,
            promoted_total: count_q("SELECT COUNT(*) FROM memories WHERE status = 'promoted'")?,
            pending_promotions: count_q(
                "SELECT COUNT(*) FROM promotion_queue WHERE status = 'pending'",
            )?,
            total_events: count_q("SELECT COUNT(*) FROM memory_events")?,
            consolidation_runs: count_q("SELECT COUNT(*) FROM consolidation_runs")?,
        })
    }
}

fn normalize_layer(raw: &str) -> String {
    match raw.trim() {
        "profile" | "episode" | "pain" | "promotion_candidate" => raw.trim().to_string(),
        _ => "episode".to_string(),
    }
}

fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    let tags_raw: String = r.get(6)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
    let pinned_int: i64 = r.get(12)?;
    Ok(Memory {
        id: r.get(0)?,
        layer: r.get(1)?,
        scope: r.get(2)?,
        title: r.get(3)?,
        summary: r.get(4)?,
        detail: r.get(5)?,
        tags,
        importance: r.get(7)?,
        pain_score: r.get(8)?,
        confidence: r.get(9)?,
        ttl_seconds: r.get(10)?,
        expires_at: r.get(11)?,
        pinned: pinned_int != 0,
        access_count: r.get(13)?,
        last_accessed_at: r.get(14)?,
        status: r.get(15)?,
        superseded_by: r.get(16)?,
        source_host: r.get(17)?,
        source_session_id: r.get(18)?,
        source_ref: r.get(19)?,
        created_at: r.get(20)?,
        updated_at: r.get(21)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_memory(title: &str, summary: &str, ttl: Option<i64>) -> NewMemory {
        NewMemory {
            layer: "profile".to_string(),
            scope: "global".to_string(),
            title: title.to_string(),
            summary: summary.to_string(),
            detail: "構造化で怠けるための仕組みを好む".to_string(),
            tags: vec!["philosophy".to_string(), "sqlite".to_string()],
            importance: 0.9,
            pain_score: 0.1,
            confidence: 0.9,
            ttl_seconds: ttl,
            pinned: false,
            source_host: "manual".to_string(),
            source_session_id: None,
            source_ref: None,
        }
    }

    #[test]
    fn fts_japanese_trigram_and_short_like_fallback() {
        let db = BrainDb::open_in_memory().unwrap();
        db.insert_memory(
            &sample_memory("ぐへへへ原理主義", "一度きりの作業には時間をかけず反復作業を構造化する", Some(3600)),
            "local",
            Some(0.92),
            "test",
        )
        .unwrap();

        // 3+ Japanese chars -> FTS5 trigram
        let hits = db.search_memories("原理主義", None, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "ぐへへへ原理主義");

        // 2 chars -> LIKE fallback
        let short_hits = db.search_memories("反復", None, 5).unwrap();
        assert_eq!(short_hits.len(), 1);
    }

    #[test]
    fn reinforce_triggers_promotion_and_forget_restore_works() {
        let db = BrainDb::open_in_memory().unwrap();
        let cfg = EngramConfig::default();
        let m = db
            .insert_memory(&sample_memory("海馬設計", "SQLiteでTTL管理", Some(3600)), "local", None, "seed")
            .unwrap();

        for _ in 0..3 {
            db.reinforce_memory(&m.id, &cfg, "SQLite", "local", Some(0.8))
                .unwrap();
        }
        let promos = db.list_promotions(Some("pending")).unwrap();
        assert_eq!(promos.len(), 1);

        assert!(db.forget_memory(&m.id, "user", "test forget").unwrap());
        assert_eq!(db.get_memory(&m.id).unwrap().unwrap().status, "forgotten");
        assert!(db.restore_memory(&m.id, &cfg).unwrap());
        assert_eq!(db.get_memory(&m.id).unwrap().unwrap().status, "active");
    }

    #[test]
    fn expired_memories_hidden_before_sweep_and_dismissed_promotion_not_requeued() {
        let db = BrainDb::open_in_memory().unwrap();
        let cfg = EngramConfig::default();
        let m = db
            .insert_memory(&sample_memory("期限テスト", "期限切れ確認用の記憶", Some(60)), "local", None, "seed")
            .unwrap();

        // Force expires_at into the past directly
        db.conn
            .execute(
                "UPDATE memories SET expires_at = '2020-01-01T00:00:00Z' WHERE id = ?1",
                params![m.id],
            )
            .unwrap();
        assert!(db.search_memories("期限切れ", None, 5).unwrap().is_empty());
        assert!(db.build_brief(None, &cfg).unwrap().is_empty());
        assert_eq!(db.stats().unwrap().active_total, 0);

        // Dismissed promotion should not be re-enqueued on further recalls
        let m2 = db
            .insert_memory(&sample_memory("昇格テスト", "却下後は再提案しない", Some(3600)), "local", None, "seed")
            .unwrap();
        for _ in 0..3 {
            db.reinforce_memory(&m2.id, &cfg, "昇格", "local", Some(0.8)).unwrap();
        }
        let promos = db.list_promotions(Some("pending")).unwrap();
        assert_eq!(promos.len(), 1);
        db.resolve_promotion(&promos[0].id, false).unwrap();
        db.reinforce_memory(&m2.id, &cfg, "昇格", "local", Some(0.8)).unwrap();
        assert!(db.list_promotions(Some("pending")).unwrap().is_empty());
    }
}
