use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::config::{resolve_jev_binary, EngramConfig};
use crate::db::Memory;
use crate::redact::truncate_chars;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestJudgment {
    pub save_score: f64,
    pub pain_score: f64,
    pub layer: String, // "profile" | "episode" | "pain" | "ephemeral"
    pub promotion_worthy: bool,
    #[serde(default)]
    pub promotion_prob: f64,
    pub confidence: f64,
    pub judge_kind: String, // "jev" | "local"
    pub reason: String,
    pub fallback_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallScore {
    pub memory_id: String,
    pub relevance: f64,
    pub keep: bool,
    pub judge_kind: String,
}

pub struct JudgeRouter {
    mode: String,
    jev_bin: Option<PathBuf>,
    jev_model: String,
    recall_min: f64,
}

impl JudgeRouter {
    pub fn from_config(cfg: &EngramConfig) -> Self {
        let jev_bin = if cfg.judge_mode == "local" {
            None
        } else {
            resolve_jev_binary(cfg)
        };
        Self {
            mode: cfg.judge_mode.clone(),
            jev_bin,
            jev_model: cfg.jev_model.clone(),
            recall_min: cfg.thresholds.recall_min,
        }
    }

    pub fn active_backend_label(&self) -> &'static str {
        match self.mode.as_str() {
            "local" => "local",
            "jev" => {
                if self.jev_bin.is_some() {
                    "jev"
                } else {
                    "local (jev-missing)"
                }
            }
            _ => {
                if self.jev_bin.is_some() {
                    "jev (auto)"
                } else {
                    "local (auto)"
                }
            }
        }
    }

    pub fn judge_ingest(&self, user_text: &str, assistant_text: &str) -> IngestJudgment {
        if self.mode != "local" {
            if let Some(ref bin) = self.jev_bin {
                match self.call_jev_ingest(bin, user_text, assistant_text) {
                    Ok(j) => return j,
                    Err(err) => {
                        let mut fb = local_judge_ingest(user_text, assistant_text);
                        fb.fallback_warning = Some(format!("jev failed, fell back to local: {}", err));
                        return fb;
                    }
                }
            } else if self.mode == "jev" {
                let mut fb = local_judge_ingest(user_text, assistant_text);
                fb.fallback_warning =
                    Some("judge_mode=jev but typesafe-keychain binary not found; fell back to local".to_string());
                return fb;
            }
        }
        local_judge_ingest(user_text, assistant_text)
    }

    pub fn filter_recall(&self, query: &str, candidates: &[Memory]) -> (Vec<RecallScore>, Option<String>) {
        if candidates.is_empty() {
            return (Vec::new(), None);
        }
        if self.mode != "local" {
            if let Some(ref bin) = self.jev_bin {
                match self.call_jev_recall(bin, query, candidates) {
                    Ok(scores) => return (scores, None),
                    Err(err) => {
                        let local = local_filter_recall(candidates);
                        return (local, Some(format!("jev recall filter failed, used local: {}", err)));
                    }
                }
            }
        }
        (local_filter_recall(candidates), None)
    }

    fn call_jev_ingest(
        &self,
        bin: &PathBuf,
        user_text: &str,
        assistant_text: &str,
    ) -> Result<IngestJudgment, String> {
        let state = json!({
            "user_message": truncate_chars(user_text, 1200),
            "assistant_reply": truncate_chars(assistant_text, 900)
        });
        let req = json!({
            "model": self.jev_model,
            "state": state,
            "questions": {
                "save_worthy": {
                    "type": "noul",
                    "instructions": "Distinguish durable cross-session context from throwaway chatter. Answer yes if remembering the user's preference, design decision, ongoing project context, or lesson from `user_message` and `assistant_reply` will prevent rework or misunderstanding in a future separate session. Answer no for casual greetings, simple acknowledgments, brief option-number picks or turn-order clarifications (e.g. '2 was for the previous turn', 'go ahead'), one-off factual lookups, or transient tool output."
                },
                "pain_signal": {
                    "type": "noul",
                    "instructions": "Does `user_message` strongly correct a mistake, false claim, rule violation, or misunderstanding by the assistant, OR highlight a costly pitfall/constraint that must not be repeated?"
                },
                "layer": {
                    "type": "choice",
                    "instructions": "Classify the primary memory type of this exchange.",
                    "criteria": {
                        "profile": "User's enduring working style, values, preferences, personal philosophy, or recurring habits",
                        "episode": "Ongoing project, active design discussion, recent decision, or multi-session task context",
                        "pain": "Strong correction, critical failure lesson, or high-impact constraint/pitfall",
                        "ephemeral": "One-off chat, brief acknowledgment, or transient info not worth storing"
                    }
                },
                "promotion_worthy": {
                    "type": "noul",
                    "instructions": "Is this a general, repeatable behavioral principle or workflow standard (not a one-time task detail) that could be promoted to a permanent agent rule or skill?"
                }
            }
        });

        let resp = invoke_typesafe_keychain(bin, &req)?;
        let answers = resp
            .get("answers")
            .ok_or_else(|| "missing answers in jev response".to_string())?;

        let save_score = answers
            .pointer("/save_worthy/noul")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let pain_score = answers
            .pointer("/pain_signal/noul")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let layer = answers
            .pointer("/layer/choice")
            .and_then(Value::as_str)
            .unwrap_or("ephemeral")
            .to_string();
        let confidence = answers
            .pointer("/layer/confidence")
            .and_then(Value::as_f64)
            .unwrap_or(save_score);
        let promotion_prob = answers
            .pointer("/promotion_worthy/noul")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);

        Ok(IngestJudgment {
            save_score,
            pain_score,
            layer,
            promotion_worthy: promotion_prob >= 0.90,
            promotion_prob,
            confidence,
            judge_kind: "jev".to_string(),
            reason: format!(
                "jev save={:.2} pain={:.2} promo={:.2}",
                save_score, pain_score, promotion_prob
            ),
            fallback_warning: None,
        })
    }

    fn call_jev_recall(
        &self,
        bin: &PathBuf,
        query: &str,
        candidates: &[Memory],
    ) -> Result<Vec<RecallScore>, String> {
        // Put each candidate text directly inside its own question (avoid positional index drift)
        let mut questions = serde_json::Map::new();
        let capped: Vec<&Memory> = candidates.iter().take(10).collect();
        for (idx, mem) in capped.iter().enumerate() {
            let qid = format!("m_{}", idx);
            let snippet = truncate_chars(&format!("[{}] {}: {}", mem.layer, mem.title, mem.summary), 320);
            questions.insert(
                qid,
                json!({
                    "type": "noul",
                    "instructions": format!(
                        "Is the following stored memory directly relevant and helpful for the current search intent in `query`? Distinguish genuinely useful context from merely sharing an incidental word. Memory: {}",
                        snippet
                    )
                }),
            );
        }

        let req = json!({
            "model": self.jev_model,
            "state": { "query": truncate_chars(query, 400) },
            "questions": questions
        });

        let resp = invoke_typesafe_keychain(bin, &req)?;
        let answers = resp
            .get("answers")
            .ok_or_else(|| "missing answers in jev recall response".to_string())?;

        let mut out = Vec::new();
        for (idx, mem) in capped.iter().enumerate() {
            let ptr = format!("/m_{}/noul", idx);
            let rel = answers.pointer(&ptr).and_then(Value::as_f64).unwrap_or(0.5);
            out.push(RecallScore {
                memory_id: mem.id.clone(),
                relevance: rel,
                keep: rel >= self.recall_min,
                judge_kind: "jev".to_string(),
            });
        }
        Ok(out)
    }
}

fn invoke_typesafe_keychain(bin: &PathBuf, payload: &Value) -> Result<Value, String> {
    let mut child = Command::new(bin)
        .args(["evaluate", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {}", bin.display(), e))?;

    if let Some(mut stdin) = child.stdin.take() {
        let bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        stdin
            .write_all(&bytes)
            .map_err(|e| format!("failed writing stdin to jev: {}", e))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for jev: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "exit {:?}: {} {}",
            output.status.code(),
            stderr.trim(),
            stdout.trim()
        ));
    }

    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("invalid json from typesafe-keychain: {}", e))
}

/// Level 0: zero-dependency local deterministic heuristic judge.
pub fn local_judge_ingest(user_text: &str, assistant_text: &str) -> IngestJudgment {
    let u = user_text.trim();
    let u_len = u.chars().count();
    let combined = format!("{}\n{}", u, assistant_text);

    // Very short acknowledgments are ephemeral
    if u_len < 12 {
        return IngestJudgment {
            save_score: 0.15,
            pain_score: 0.0,
            layer: "ephemeral".to_string(),
            promotion_worthy: false,
            promotion_prob: 0.0,
            confidence: 0.85,
            judge_kind: "local".to_string(),
            reason: "local: short utterance (<12 chars)".to_string(),
            fallback_warning: None,
        };
    }

    let pain_kw = [
        "間違", "嘘", "やめろ", "禁止", "絶対", "守れ", "ダメ", "違反", "違う", "やり直", "地雷",
        "never ", "don't ", "must not", "wrong", "mistake",
    ];
    let profile_kw = [
        "俺のスタイル", "原理主義", "好き", "嫌い", "好み", "方針", "スタンス", "基本", "いつも",
        "prefer", "my style", "always ", "philosophy",
    ];
    let design_kw = [
        "仕様", "設計", "アーキテクチャ", "スキーマ", "SQLite", "sqlite", "プラグイン", "スキル",
        "公開前提", "運用", "ルール", "メモリ", "海馬", "TTL", "MCP", "architecture", "schema",
        "design", "spec",
    ];

    let pain_hits = pain_kw.iter().filter(|k| u.contains(*k)).count();
    let profile_hits = profile_kw.iter().filter(|k| u.contains(*k)).count();
    let design_hits = design_kw.iter().filter(|k| combined.contains(*k)).count();

    let mut save_score: f64 = 0.35;
    if u_len >= 40 {
        save_score += 0.15;
    }
    if u_len >= 100 {
        save_score += 0.10;
    }
    save_score += (design_hits.min(3) as f64) * 0.14;
    save_score += (profile_hits.min(2) as f64) * 0.18;
    save_score += (pain_hits.min(2) as f64) * 0.18;
    save_score = save_score.clamp(0.0, 0.96);

    let pain_score = if pain_hits >= 2 {
        0.90
    } else if pain_hits == 1 {
        0.65
    } else {
        0.05
    };

    let layer = if pain_score >= 0.85 {
        "pain"
    } else if profile_hits >= 1 && save_score >= 0.60 {
        "profile"
    } else if save_score >= 0.60 {
        "episode"
    } else {
        "ephemeral"
    }
    .to_string();

    let promotion_worthy = pain_score >= 0.85 || (profile_hits >= 2 && design_hits >= 1);

    IngestJudgment {
        save_score,
        pain_score,
        layer,
        promotion_worthy,
        promotion_prob: if promotion_worthy { 0.90 } else { 0.0 },
        confidence: 0.65,
        judge_kind: "local".to_string(),
        reason: format!(
            "local heuristic: len={} design={} profile={} pain={}",
            u_len, design_hits, profile_hits, pain_hits
        ),
        fallback_warning: None,
    }
}

fn local_filter_recall(candidates: &[Memory]) -> Vec<RecallScore> {
    candidates
        .iter()
        .map(|m| RecallScore {
            memory_id: m.id.clone(),
            relevance: m.importance,
            keep: true,
            judge_kind: "local".to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_judge_filters_short_and_scores_profile() {
        let short = local_judge_ingest("ありがとう", "どういたしまして");
        assert!(short.save_score < 0.60);
        assert_eq!(short.layer, "ephemeral");

        let prof = local_judge_ingest(
            "俺のスタイルはぐへへへ原理主義で、反復作業はSQLiteとRustで構造化する方針が好きだ",
            "了解しました、設計に反映します",
        );
        assert!(prof.save_score >= 0.60);
        assert_eq!(prof.layer, "profile");
    }
}
