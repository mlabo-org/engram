use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::config::{expand_tilde, resolve_antigravity_brain_dir, EngramConfig, ScopeRule};
use crate::redact::{clean_compact_text, sanitize_text, truncate_chars};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSource {
    pub host: String,
    pub session_id: String,
    pub path: PathBuf,
    pub file_size_bytes: i64,
    pub file_mtime_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCandidate {
    pub host: String,
    pub session_id: String,
    pub step_index: i64,
    pub line_number: i64,
    pub timestamp: String,
    pub user_text: String,
    pub assistant_text: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
}

pub fn discover_sources(cfg: &EngramConfig, host_filter: Option<&str>) -> Vec<SessionSource> {
    let mut sources = Vec::new();

    let want_agy = host_filter.is_none()
        || host_filter == Some("all")
        || host_filter == Some("antigravity");
    if want_agy && cfg.ingest.antigravity_enabled {
        if let Some(brain_dir) = resolve_antigravity_brain_dir(cfg) {
            sources.extend(discover_antigravity_sessions(&brain_dir));
        }
    }

    // Opt-in adapters for Claude Code / Codex (disabled by default; user must explicitly enable in config.json)
    let want_claude =
        host_filter.is_none() || host_filter == Some("all") || host_filter == Some("claude");
    if want_claude && cfg.ingest.claude_enabled {
        if let Some(ref dir_str) = cfg.ingest.claude_projects_dir {
            let dir = expand_tilde(dir_str);
            if dir.exists() {
                sources.extend(discover_generic_jsonl_sessions("claude", &dir));
            }
        }
    }

    let want_codex =
        host_filter.is_none() || host_filter == Some("all") || host_filter == Some("codex");
    if want_codex && cfg.ingest.codex_enabled {
        if let Some(ref dir_str) = cfg.ingest.codex_sessions_dir {
            let dir = expand_tilde(dir_str);
            if dir.exists() {
                sources.extend(discover_generic_jsonl_sessions("codex", &dir));
            }
        }
    }

    // Newest modified sessions first
    sources.sort_by(|a, b| b.file_mtime_unix.cmp(&a.file_mtime_unix));
    sources
}

fn discover_antigravity_sessions(brain_dir: &Path) -> Vec<SessionSource> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(brain_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let session_id = entry.file_name().to_string_lossy().to_string();
        let transcript = dir.join(".system_generated/logs/transcript.jsonl");
        if let Ok(meta) = fs::metadata(&transcript) {
            if meta.is_file() {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                out.push(SessionSource {
                    host: "antigravity".to_string(),
                    session_id,
                    path: transcript,
                    file_size_bytes: meta.len() as i64,
                    file_mtime_unix: mtime,
                });
            }
        }
    }
    out
}

fn discover_generic_jsonl_sessions(host: &str, root: &Path) -> Vec<SessionSource> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                if let Ok(meta) = fs::metadata(&p) {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let sid = p
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    out.push(SessionSource {
                        host: host.to_string(),
                        session_id: sid,
                        path: p,
                        file_size_bytes: meta.len() as i64,
                        file_mtime_unix: mtime,
                    });
                }
            }
        }
    }
    out
}

/// Parse new lines starting after `from_line_offset` (1-indexed line count already processed).
/// Returns (candidates, new_last_line_offset, new_last_step_index).
pub fn extract_candidates(
    src: &SessionSource,
    from_line_offset: i64,
    max_candidates: usize,
    scope_rules: &[ScopeRule],
) -> Result<(Vec<TurnCandidate>, i64, i64), String> {
    let file = File::open(&src.path)
        .map_err(|e| format!("failed to open {}: {}", src.path.display(), e))?;
    let reader = BufReader::new(file);

    let mut line_num: i64 = 0;
    let mut max_step: i64 = -1;
    let mut current_user: Option<(i64, i64, String, String)> = None; // (step, line, ts, text)
    let mut current_assistant: String = String::new();
    let mut assistant_locked = false;
    let mut candidates: Vec<TurnCandidate> = Vec::new();

    for line_res in reader.lines() {
        line_num += 1;
        let line = match line_res {
            Ok(l) => l,
            Err(_) => continue,
        };
        if line_num <= from_line_offset {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        let step = v.get("step_index").and_then(Value::as_i64).unwrap_or(line_num);
        if step > max_step {
            max_step = step;
        }

        // Do not let post-Stop-hook meta explanations overwrite the substantive assistant reply
        if src.host == "antigravity"
            && v.get("type").and_then(Value::as_str) == Some("SYSTEM_MESSAGE")
            && v.get("content")
                .and_then(Value::as_str)
                .map(|c| c.contains("Stop hook blocked termination"))
                .unwrap_or(false)
        {
            if !current_assistant.is_empty() {
                assistant_locked = true;
            }
            continue;
        }

        let (role, text, ts) = extract_normalized_message(&src.host, &v);
        match role {
            Some("user") => {
                // Flush previous pair if any
                if let Some((u_step, u_line, u_ts, u_text)) = current_user.take() {
                    if let Some(cand) =
                        build_candidate(src, u_step, u_line, u_ts, u_text, &current_assistant, scope_rules)
                    {
                        candidates.push(cand);
                    }
                    current_assistant.clear();
                }
                assistant_locked = false;
                if !text.is_empty() {
                    current_user = Some((step, line_num, ts, text));
                }
            }
            Some("assistant") => {
                if current_user.is_some() && !assistant_locked && !text.is_empty() {
                    current_assistant = text;
                }
            }
            _ => {}
        }
    }

    // Flush final pair
    if let Some((u_step, u_line, u_ts, u_text)) = current_user.take() {
        if let Some(cand) =
            build_candidate(src, u_step, u_line, u_ts, u_text, &current_assistant, scope_rules)
        {
            candidates.push(cand);
        }
    }

    // Keep the most informative / recent candidates up to cap
    if max_candidates > 0 && candidates.len() > max_candidates {
        let skip = candidates.len() - max_candidates;
        candidates = candidates.into_iter().skip(skip).collect();
    }

    Ok((candidates, line_num, max_step))
}

fn extract_normalized_message(host: &str, v: &Value) -> (Option<&'static str>, String, String) {
    let ts = v
        .get("created_at")
        .or_else(|| v.get("timestamp"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if host == "antigravity" {
        let source = v.get("source").and_then(Value::as_str).unwrap_or("");
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        if source == "USER_EXPLICIT" && kind == "USER_INPUT" {
            let raw = v.get("content").and_then(Value::as_str).unwrap_or("");
            return (Some("user"), sanitize_text(raw), ts);
        }
        if source == "MODEL" && kind == "PLANNER_RESPONSE" {
            let raw = v.get("content").and_then(Value::as_str).unwrap_or("");
            if !raw.trim().is_empty() {
                return (Some("assistant"), sanitize_text(raw), ts);
            }
        }
        return (None, String::new(), ts);
    }

    // Generic JSONL fallback (Claude Code / Codex opt-in adapters)
    let role = v
        .get("role")
        .or_else(|| v.pointer("/message/role"))
        .or_else(|| v.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let content = v
        .get("content")
        .or_else(|| v.pointer("/message/content"))
        .and_then(|c| {
            if let Some(s) = c.as_str() {
                Some(s.to_string())
            } else if let Some(arr) = c.as_array() {
                let texts: Vec<&str> = arr
                    .iter()
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .collect();
                Some(texts.join("\n"))
            } else {
                None
            }
        })
        .unwrap_or_default();

    match role {
        "user" => (Some("user"), sanitize_text(&content), ts),
        "assistant" => (Some("assistant"), sanitize_text(&content), ts),
        _ => (None, String::new(), ts),
    }
}

fn build_candidate(
    src: &SessionSource,
    step_index: i64,
    line_number: i64,
    timestamp: String,
    user_text: String,
    assistant_text: &str,
    scope_rules: &[ScopeRule],
) -> Option<TurnCandidate> {
    let clean_u = user_text.trim();
    if clean_u.chars().count() < 10 {
        return None;
    }

    let first_line_raw = clean_u
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("http://") && !l.starts_with("https://"))
        .unwrap_or(clean_u);

    let compact_u = clean_compact_text(clean_u);
    let compact_first = clean_compact_text(first_line_raw);
    if compact_first.chars().count() < 6 {
        return None;
    }
    let title = truncate_chars(&compact_first, 56);

    let a_first_raw = assistant_text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```") && !l.starts_with("---"))
        .unwrap_or("");
    let compact_a = clean_compact_text(a_first_raw);

    // Keep summary natural from the start of the sentence; build_brief avoids duplicating title
    let summary = if compact_a.is_empty() {
        truncate_chars(&compact_u, 220)
    } else {
        truncate_chars(
            &format!("{} → {}", truncate_chars(&compact_u, 110), truncate_chars(&compact_a, 100)),
            220,
        )
    };

    let scope = infer_scope(&compact_u, assistant_text, scope_rules);
    let tags = infer_tags(&compact_u, assistant_text);

    Some(TurnCandidate {
        host: src.host.clone(),
        session_id: src.session_id.clone(),
        step_index,
        line_number,
        timestamp,
        user_text: truncate_chars(clean_u, 1500),
        assistant_text: truncate_chars(assistant_text, 1200),
        scope,
        title,
        summary,
        tags,
    })
}

fn infer_scope(u: &str, a: &str, rules: &[ScopeRule]) -> String {
    let text = format!("{} {}", u, a);
    let lower = text.to_lowercase();

    // 1. User-configured scope rules (portable, empty by default)
    for rule in rules {
        if !rule.keyword.is_empty() && lower.contains(&rule.keyword.to_lowercase()) {
            return rule.scope.clone();
        }
    }

    // 2. Generic dynamic detection from common repo/plugin path patterns (no personal names hardcoded)
    static PATH_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = PATH_RE.get_or_init(|| {
        regex::Regex::new(r"(?:/plugins/|/projects/|/repos/|/workspace/)([a-z0-9][a-z0-9._-]{1,40})").unwrap()
    });
    if let Some(cap) = re.captures(&lower) {
        if let Some(name) = cap.get(1) {
            return format!("project:{}", name.as_str());
        }
    }

    "global".to_string()
}

fn infer_tags(u: &str, a: &str) -> Vec<String> {
    let text = format!("{} {}", u, a).to_lowercase();
    let candidates = [
        ("sqlite", "sqlite"),
        ("rust", "rust"),
        ("mcp", "mcp"),
        ("jev", "jev"),
        ("hook", "hook"),
        ("ttl", "ttl"),
        ("plugin", "plugin"),
        ("skill", "skill"),
        ("html", "html"),
        ("海馬", "hippocampus"),
        ("記憶", "memory"),
        ("設計", "design"),
        ("ブログ", "blog"),
    ];
    let mut out = Vec::new();
    for (needle, tag) in candidates {
        if text.contains(needle) && !out.iter().any(|t| t == tag) {
            out.push(tag.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn preserves_substantive_reply_across_stop_hook_followup() {
        let dir = std::env::temp_dir().join(format!("engram-ingest-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("transcript.jsonl");
        let mut f = File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-02T00:00:00Z","content":"<USER_REQUEST>\n早朝4時は活動時間なので実行時刻を変更したよ\n</USER_REQUEST>"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-02T00:00:05Z","content":"了解しました、早朝4時を避ける運用を反映します。"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":2,"source":"SYSTEM_SDK","type":"SYSTEM_MESSAGE","created_at":"2026-12-02T00:00:06Z","content":"<SYSTEM_MESSAGE>\nStop hook blocked termination: 止めました\n</SYSTEM_MESSAGE>"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-02T00:00:07Z","content":"補足です。許可境界のためここで止めています。"}}"#
        )
        .unwrap();

        let src = SessionSource {
            host: "antigravity".to_string(),
            session_id: "sess-1".to_string(),
            path: path.clone(),
            file_size_bytes: 0,
            file_mtime_unix: 0,
        };
        let (cands, _, _) = extract_candidates(&src, 0, 10, &[]).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(cands.len(), 1);
        assert!(cands[0].assistant_text.contains("早朝4時を避ける"));
        assert!(!cands[0].assistant_text.contains("補足です"));
    }
}
