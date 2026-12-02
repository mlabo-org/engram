use chrono::Utc;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::config::EngramConfig;
use crate::db::{BrainDb, ConsolidationRun, NewMemory};
use crate::ingest::{discover_sources, extract_candidates};
use crate::judge::JudgeRouter;

#[derive(Debug, Clone)]
pub struct SleepOptions {
    pub host_filter: Option<String>,
    pub dry_run: bool,
    pub max_sessions_override: Option<usize>,
    pub force_rescan: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SleepReport {
    pub dry_run: bool,
    pub judge_backend: String,
    pub sessions_discovered: usize,
    pub sessions_scanned: usize,
    pub sessions_skipped_unchanged: usize,
    pub candidates_evaluated: usize,
    pub memories_ingested: usize,
    pub memories_rejected: usize,
    pub memories_skipped_duplicate: usize,
    pub promotions_enqueued: usize,
    pub expired_to_trash: usize,
    pub trash_purged: usize,
    pub warnings: Vec<String>,
    pub sample_ingested: Vec<String>,
}

pub fn run_sleep(
    db: &BrainDb,
    cfg: &EngramConfig,
    opts: &SleepOptions,
) -> Result<SleepReport, String> {
    let router = JudgeRouter::from_config(cfg);
    let sources = discover_sources(cfg, opts.host_filter.as_deref());
    let max_sessions = opts
        .max_sessions_override
        .unwrap_or(cfg.ingest.max_sessions_per_run);

    let mut report = SleepReport {
        dry_run: opts.dry_run,
        judge_backend: router.active_backend_label().to_string(),
        sessions_discovered: sources.len(),
        sessions_scanned: 0,
        sessions_skipped_unchanged: 0,
        candidates_evaluated: 0,
        memories_ingested: 0,
        memories_rejected: 0,
        memories_skipped_duplicate: 0,
        promotions_enqueued: 0,
        expired_to_trash: 0,
        trash_purged: 0,
        warnings: Vec::new(),
        sample_ingested: Vec::new(),
    };

    for src in sources.into_iter() {
        if max_sessions > 0 && report.sessions_scanned >= max_sessions {
            break;
        }

        let prev = db.get_consolidation_run(&src.host, &src.session_id)?;
        let from_offset = if opts.force_rescan {
            0
        } else if let Some(ref run) = prev {
            if run.status == "ok"
                && run.file_size_bytes == src.file_size_bytes
                && run.file_mtime_unix == src.file_mtime_unix
            {
                report.sessions_skipped_unchanged += 1;
                continue;
            }
            if src.file_size_bytes < run.file_size_bytes {
                0
            } else {
                run.last_line_offset
            }
        } else {
            0
        };

        report.sessions_scanned += 1;

        let (candidates, new_line_offset, new_step_index) = match extract_candidates(
            &src,
            from_offset,
            cfg.ingest.max_candidates_per_session,
            &cfg.ingest.scope_rules,
        ) {
            Ok(v) => v,
            Err(err) => {
                report.warnings.push(format!("{}: {}", src.session_id, err));
                continue;
            }
        };

        let mut had_fallback = false;
        for cand in candidates {
            report.candidates_evaluated += 1;

            if db.exists_similar_summary(&cand.summary, Some(&cand.session_id))? {
                report.memories_skipped_duplicate += 1;
                continue;
            }

            let j = router.judge_ingest(&cand.user_text, &cand.assistant_text);
            if let Some(ref warn) = j.fallback_warning {
                had_fallback = true;
                if report.warnings.len() < 10 {
                    report.warnings.push(warn.clone());
                }
            }

            let is_pain = j.pain_score >= cfg.thresholds.pain_min
                || (j.layer == "pain" && j.pain_score >= cfg.thresholds.pain_layer_min);
            let is_strong = j.save_score >= cfg.thresholds.strong_min;
            let is_save = j.save_score >= cfg.thresholds.save_min;

            if (!is_save && !is_pain) || (j.layer == "ephemeral" && !is_pain) {
                report.memories_rejected += 1;
                if !opts.dry_run {
                    let _ = db.log_event(
                        None,
                        "rejected",
                        &j.judge_kind,
                        Some(j.save_score),
                        &format!("{} | {}", j.reason, cand.title),
                        &serde_json::json!({ "session_id": cand.session_id }).to_string(),
                    );
                }
                continue;
            }

            let (final_layer, ttl_secs) = if is_pain {
                ("pain".to_string(), cfg.ttl.pain_secs)
            } else if j.layer == "profile" {
                ("profile".to_string(), cfg.ttl.profile_secs)
            } else if is_strong {
                ("episode".to_string(), cfg.ttl.episode_strong_secs)
            } else {
                ("episode".to_string(), cfg.ttl.episode_tentative_secs)
            };

            let promote_on_ingest = (is_pain && j.pain_score >= cfg.thresholds.promotion_pain_min)
                || (final_layer == "profile"
                    && j.promotion_prob >= cfg.thresholds.promotion_prob_min);

            let detail = format!("User:\n{}\n\nAssistant:\n{}", cand.user_text, cand.assistant_text);
            let source_ref = format!("{}#L{}", src.path.display(), cand.line_number);

            if opts.dry_run {
                report.memories_ingested += 1;
                if report.sample_ingested.len() < 8 {
                    report.sample_ingested.push(format!(
                        "[{}] ({:.2}/{}) {}",
                        final_layer, j.save_score, j.judge_kind, cand.title
                    ));
                }
                if promote_on_ingest {
                    report.promotions_enqueued += 1;
                }
                continue;
            }

            let new_mem = NewMemory {
                layer: final_layer.clone(),
                scope: cand.scope.clone(),
                title: cand.title.clone(),
                summary: cand.summary.clone(),
                detail,
                tags: cand.tags.clone(),
                importance: j.save_score.max(j.pain_score),
                pain_score: j.pain_score,
                confidence: j.confidence,
                ttl_seconds: Some(ttl_secs),
                pinned: false,
                source_host: cand.host.clone(),
                source_session_id: Some(cand.session_id.clone()),
                source_ref: Some(source_ref),
            };

            let inserted = db.insert_memory(&new_mem, &j.judge_kind, Some(j.save_score), &j.reason)?;
            report.memories_ingested += 1;
            if report.sample_ingested.len() < 8 {
                report.sample_ingested.push(format!(
                    "[{}] ({:.2}/{}) {}",
                    inserted.layer, j.save_score, j.judge_kind, inserted.title
                ));
            }

            if promote_on_ingest {
                let target_kind = if is_pain { "rule" } else { "skill" };
                let target_hint = if is_pain {
                    "GEMINI.md / AGENTS.md"
                } else {
                    "skills/<target>/SKILL.md"
                };
                db.ensure_promotion_candidate(
                    &inserted.id,
                    target_kind,
                    target_hint,
                    &format!("- [{}] {}", inserted.title, inserted.summary),
                )?;
                report.promotions_enqueued += 1;
            }
        }

        if !opts.dry_run {
            // Do NOT advance checkpoint when external judge failed/fell back, so recovery can re-judge cleanly
            let (saved_offset, saved_step, saved_size, saved_mtime) = if had_fallback {
                (
                    from_offset,
                    prev.as_ref().map(|p| p.last_step_index).unwrap_or(-1),
                    prev.as_ref().map(|p| p.file_size_bytes).unwrap_or(0),
                    prev.as_ref().map(|p| p.file_mtime_unix).unwrap_or(0),
                )
            } else {
                (
                    new_line_offset,
                    new_step_index,
                    src.file_size_bytes,
                    src.file_mtime_unix,
                )
            };
            let run = ConsolidationRun {
                id: prev
                    .map(|p| p.id)
                    .unwrap_or_else(|| Ulid::new().to_string()),
                host: src.host.clone(),
                session_id: src.session_id.clone(),
                source_path: src.path.display().to_string(),
                last_line_offset: saved_offset,
                last_step_index: saved_step,
                file_size_bytes: saved_size,
                file_mtime_unix: saved_mtime,
                status: if had_fallback { "partial" } else { "ok" }.to_string(),
                error_message: if had_fallback {
                    Some("judge fallback occurred; checkpoint held for retry".to_string())
                } else {
                    None
                },
                processed_at: Utc::now().to_rfc3339(),
            };
            db.upsert_consolidation_run(&run)?;
        }
    }

    if !opts.dry_run {
        let (expired, purged) = db.sweep_expired(cfg.trash_retention_days)?;
        report.expired_to_trash = expired;
        report.trash_purged = purged;
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;

    #[test]
    fn holds_checkpoint_when_jev_judge_falls_back() {
        let dir = std::env::temp_dir().join(format!("engram-sleep-test-{}", std::process::id()));
        let brain_dir = dir.join("brain");
        let sess_dir = brain_dir.join("sess-fb/.system_generated/logs");
        fs::create_dir_all(&sess_dir).unwrap();
        let tr = sess_dir.join("transcript.jsonl");
        let mut f = File::create(&tr).unwrap();
        writeln!(
            f,
            r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-02T00:00:00Z","content":"<USER_REQUEST>\n俺のスタイルは反復作業をSQLiteで構造化する設計方針が好きだ\n</USER_REQUEST>"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-02T00:00:05Z","content":"設計方針を反映します。"}}"#
        )
        .unwrap();

        let db = BrainDb::open_in_memory().unwrap();
        let mut cfg = EngramConfig::default();
        cfg.judge_mode = "jev".to_string();
        cfg.jev_command = Some("/nonexistent/typesafe-keychain-missing".to_string());
        cfg.ingest.antigravity_brain_dir = Some(brain_dir.display().to_string());

        let rep = run_sleep(
            &db,
            &cfg,
            &SleepOptions {
                host_filter: Some("antigravity".to_string()),
                dry_run: false,
                max_sessions_override: Some(5),
                force_rescan: false,
            },
        )
        .unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert!(!rep.warnings.is_empty());
        let run = db.get_consolidation_run("antigravity", "sess-fb").unwrap().unwrap();
        assert_eq!(run.status, "partial");
        assert_eq!(run.last_line_offset, 0, "checkpoint must not advance on fallback");
    }
}
