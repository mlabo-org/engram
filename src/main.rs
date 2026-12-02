mod config;
mod db;
mod ingest;
mod judge;
mod mcp;
mod redact;
mod schedule;
mod sleep;
mod ui;

use clap::{Parser, Subcommand};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::config::{load_or_init_config, resolve_antigravity_brain_dir, resolve_data_dir, resolve_jev_binary};
use crate::db::{BrainDb, NewMemory};
use crate::judge::JudgeRouter;
use crate::sleep::{run_sleep, SleepOptions};

#[derive(Parser)]
#[command(
    name = "engram",
    version,
    about = "Portable SQLite hippocampal memory engine for AI coding agents"
)]
struct Cli {
    /// Override persistent data directory (defaults to PLUGIN_DATA / OS app data dir)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize SQLite database and default config.json
    Init,
    /// Run stdio MCP server (used by Agent Plugins mcp.json)
    ServeMcp,
    /// Run asynchronous sleep consolidation batch (ingest logs -> judge -> TTL sweep)
    Sleep {
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        max_sessions: Option<usize>,
        #[arg(long)]
        force_rescan: bool,
        #[arg(long)]
        json: bool,
    },
    /// Output compact SessionStart brief (cache-friendly)
    Brief {
        #[arg(long)]
        scope: Option<String>,
    },
    /// Emit Antigravity SessionStart hook JSON (fail-open; exits 0 with {} on empty/error)
    HookBrief,
    /// Manage background automatic sleep schedule (macOS launchd)
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
    /// Search memories (FTS5 trigram + LIKE fallback + optional Jev filter)
    Recall {
        query: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        no_judge: bool,
        #[arg(long)]
        json: bool,
    },
    /// Explicitly store a memory
    Remember {
        #[arg(long)]
        title: String,
        #[arg(long)]
        summary: String,
        #[arg(long, default_value = "")]
        detail: String,
        #[arg(long, default_value = "episode")]
        layer: String,
        #[arg(long, default_value = "global")]
        scope: String,
        #[arg(long)]
        tags: Option<String>,
        #[arg(long)]
        pinned: bool,
        #[arg(long)]
        ttl_days: Option<i64>,
    },
    /// Move a memory into the 30-day forgotten trash
    Forget {
        id: String,
        #[arg(long, default_value = "forgotten via CLI")]
        reason: String,
    },
    /// Show memory statistics and active backend
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Launch local HTML viewer on 127.0.0.1 (replaces any existing Engram viewer first)
    Ui {
        /// Port to bind (defaults to 17420 with fallback to an ephemeral port; pass 0 for ephemeral)
        #[arg(long)]
        port: Option<u16>,
        /// Open viewer URL in the OS default browser
        #[arg(long)]
        open: bool,
        /// Detach viewer into background and return immediately with URL/PID
        #[arg(long)]
        detach: bool,
        /// Internal flag: do not stop existing viewer (used by detached child after parent already stopped it)
        #[arg(long, hide = true)]
        no_replace: bool,
    },
    /// Export active memories as JSON
    Export,
    /// Re-align existing memories and pending promotion queue with current thresholds
    Rebalance {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Check environment readiness (DB, Jev binary, host log paths)
    Doctor,
}

#[derive(Subcommand)]
enum ScheduleAction {
    /// Install and load periodic background sleep agent (launchd)
    Install {
        /// Run interval in seconds (minimum 300, default 3600 = 1h)
        #[arg(long, default_value_t = 3600)]
        interval_secs: u64,
        /// Max sessions to scan per scheduled wake
        #[arg(long, default_value_t = 20)]
        max_sessions: usize,
    },
    /// Unload and remove background sleep agent
    Uninstall,
    /// Show background schedule status and last log line
    Status {
        #[arg(long)]
        json: bool,
    },
}

fn main() {
    if let Err(err) = run() {
        eprintln!("engram error: {}", err);
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let data_dir = resolve_data_dir(cli.data_dir.as_deref());

    match cli.command {
        Commands::Init => {
            load_or_init_config(&data_dir).and_then(|_| {
                let db_path = data_dir.join("brain.sqlite");
                let _db = BrainDb::open(&db_path)?;
                println!("Initialized Engram at {}", data_dir.display());
                Ok(())
            })
        }
        Commands::ServeMcp => mcp::serve_stdio(&data_dir),
        Commands::Sleep {
            host,
            dry_run,
            max_sessions,
            force_rescan,
            json,
        } => {
            load_or_init_config(&data_dir).and_then(|cfg| {
                let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
                let opts = SleepOptions {
                    host_filter: host,
                    dry_run,
                    max_sessions_override: max_sessions,
                    force_rescan,
                };
                let rep = run_sleep(&db, &cfg, &opts)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
                } else {
                    println!(
                        "Sleep{} ({}) | discovered={} scanned={} unchanged={} evaluated={} ingested={} rejected={} dup={} promos={} expired={} purged={}",
                        if rep.dry_run { " [DRY-RUN]" } else { "" },
                        rep.judge_backend,
                        rep.sessions_discovered,
                        rep.sessions_scanned,
                        rep.sessions_skipped_unchanged,
                        rep.candidates_evaluated,
                        rep.memories_ingested,
                        rep.memories_rejected,
                        rep.memories_skipped_duplicate,
                        rep.promotions_enqueued,
                        rep.expired_to_trash,
                        rep.trash_purged
                    );
                    for s in &rep.sample_ingested {
                        println!("  + {}", s);
                    }
                    for w in &rep.warnings {
                        eprintln!("  ! {}", w);
                    }
                }
                Ok(())
            })
        }
        Commands::Brief { scope } => load_or_init_config(&data_dir).and_then(|cfg| {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let brief = db.build_brief(scope.as_deref(), &cfg)?;
            if !brief.is_empty() {
                println!("{}", brief);
            }
            Ok(())
        }),
        Commands::HookBrief => {
            emit_session_start_hook(&data_dir);
            Ok(())
        }
        Commands::Schedule { action } => match action {
            ScheduleAction::Install {
                interval_secs,
                max_sessions,
            } => {
                // Ensure config & DB exist before registering agent
                load_or_init_config(&data_dir)?;
                let _ = BrainDb::open(&data_dir.join("brain.sqlite"))?;
                schedule::install(&data_dir, interval_secs, max_sessions)
            }
            ScheduleAction::Uninstall => schedule::uninstall(),
            ScheduleAction::Status { json } => schedule::status(json),
        },
        Commands::Recall {
            query,
            scope,
            limit,
            no_judge,
            json,
        } => load_or_init_config(&data_dir).and_then(|cfg| {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let cands = db.search_memories(&query, scope.as_deref(), (limit * 2).min(10))?;
            let (scores, warn) = if no_judge {
                (
                    cands
                        .iter()
                        .map(|m| judge::RecallScore {
                            memory_id: m.id.clone(),
                            relevance: m.importance,
                            keep: true,
                            judge_kind: "local".to_string(),
                        })
                        .collect(),
                    None,
                )
            } else {
                JudgeRouter::from_config(&cfg).filter_recall(&query, &cands)
            };

            let mut out = Vec::new();
            for sc in scores {
                if !sc.keep || out.len() >= limit {
                    continue;
                }
                if let Some(m) = db.reinforce_memory(
                    &sc.memory_id,
                    &cfg,
                    &query,
                    &sc.judge_kind,
                    Some(sc.relevance),
                )? {
                    out.push((m, sc.relevance, sc.judge_kind));
                }
            }

            if json {
                let items: Vec<_> = out
                    .into_iter()
                    .map(|(m, rel, jk)| serde_json::json!({ "memory": m, "relevance": rel, "judge": jk }))
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "query": query,
                        "results": items,
                        "warning": warn
                    }))
                    .unwrap_or_default()
                );
            } else {
                if let Some(w) = warn {
                    eprintln!("[warn] {}", w);
                }
                if out.is_empty() {
                    println!("No matching memories.");
                } else {
                    for (m, rel, jk) in out {
                        println!(
                            "[{}] ({:.2}/{}) {} — {} (id={})",
                            m.layer, rel, jk, m.title, m.summary, m.id
                        );
                    }
                }
            }
            Ok(())
        }),
        Commands::Remember {
            title,
            summary,
            detail,
            layer,
            scope,
            tags,
            pinned,
            ttl_days,
        } => load_or_init_config(&data_dir).and_then(|cfg| {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let tag_vec: Vec<String> = tags
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let ttl_secs = ttl_days
                .map(|d| d * 86_400)
                .unwrap_or_else(|| match layer.as_str() {
                    "profile" => cfg.ttl.profile_secs,
                    "pain" => cfg.ttl.pain_secs,
                    _ => cfg.ttl.episode_tentative_secs,
                });
            let m = db.insert_memory(
                &NewMemory {
                    layer: layer.clone(),
                    scope,
                    title,
                    summary,
                    detail,
                    tags: tag_vec,
                    importance: if layer == "pain" { 0.9 } else { 0.8 },
                    pain_score: if layer == "pain" { 0.9 } else { 0.0 },
                    confidence: 1.0,
                    ttl_seconds: Some(ttl_secs),
                    pinned,
                    source_host: "cli".to_string(),
                    source_session_id: None,
                    source_ref: Some("cli:remember".to_string()),
                },
                "user",
                Some(1.0),
                "explicit cli remember",
            )?;
            println!("Stored [{}] {} (id={})", m.layer, m.title, m.id);
            Ok(())
        }),
        Commands::Forget { id, reason } => {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let ok = db.forget_memory(&id, "user", &reason)?;
            println!("Forgotten={} id={}", ok, id);
            Ok(())
        }
        Commands::Status { json } => load_or_init_config(&data_dir).and_then(|cfg| {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let st = db.stats()?;
            let backend = JudgeRouter::from_config(&cfg).active_backend_label();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "data_dir": data_dir.display().to_string(),
                        "judge_backend": backend,
                        "stats": st
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!("Engram data_dir : {}", data_dir.display());
                println!("Judge backend   : {}", backend);
                println!(
                    "Active memories : {} (profile={}, episode={}, pain={}, promo_cand={})",
                    st.active_total,
                    st.active_profile,
                    st.active_episode,
                    st.active_pain,
                    st.active_promotion_candidate
                );
                println!(
                    "Expiring <48h   : {} | Trash: {} | Promotions pending: {} | Sleep runs: {}",
                    st.expiring_within_48h,
                    st.forgotten_trash,
                    st.pending_promotions,
                    st.consolidation_runs
                );
            }
            Ok(())
        }),
        Commands::Ui {
            port,
            open,
            detach,
            no_replace,
        } => {
            if detach {
                ui::spawn_detached_ui(&data_dir, port, open)
            } else {
                ui::serve_ui(&data_dir, port, open, !no_replace)
            }
        }
        Commands::Export => {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let items = db.list_memories(Some("active"), None, None, 1000)?;
            println!("{}", serde_json::to_string_pretty(&items).unwrap_or_default());
            Ok(())
        }
        Commands::Rebalance { dry_run, json } => load_or_init_config(&data_dir).and_then(|cfg| {
            let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;
            let rep = db.rebalance_db(&cfg, dry_run)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            } else {
                println!(
                    "Engram rebalance ({}) — promoted_to_pain={}, added_pain_promotions={}, pruned_pending_promotions={}",
                    if rep.dry_run { "dry-run" } else { "applied" },
                    rep.promoted_to_pain,
                    rep.added_pain_promotions,
                    rep.pruned_pending_promotions
                );
            }
            Ok(())
        }),
        Commands::Doctor => load_or_init_config(&data_dir).and_then(|cfg| {
            let db_path = data_dir.join("brain.sqlite");
            let _db = BrainDb::open(&db_path)?;
            let jev = resolve_jev_binary(&cfg);
            let agy = resolve_antigravity_brain_dir(&cfg);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "data_dir": data_dir.display().to_string(),
                    "sqlite": db_path.display().to_string(),
                    "judge_mode": cfg.judge_mode,
                    "jev_binary": jev.map(|p| p.display().to_string()),
                    "antigravity_brain_dir": agy.map(|p| p.display().to_string()),
                    "claude_enabled": cfg.ingest.claude_enabled,
                    "codex_enabled": cfg.ingest.codex_enabled
                }))
                .unwrap_or_default()
            );
            Ok(())
        }),
    }
}

/// Fail-open SessionStart hook emitter: never blocks session start, prints `{}` on empty or error.
fn emit_session_start_hook(data_dir: &Path) {
    let mut stdin_raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_raw);

    let scope = infer_scope_from_hook_stdin(&stdin_raw);
    let cfg = match load_or_init_config(data_dir) {
        Ok(c) => c,
        Err(_) => {
            println!("{{}}");
            return;
        }
    };
    let db = match BrainDb::open(&data_dir.join("brain.sqlite")) {
        Ok(d) => d,
        Err(_) => {
            println!("{{}}");
            return;
        }
    };
    let brief = match db.build_brief(scope.as_deref(), &cfg) {
        Ok(b) if !b.trim().is_empty() => b,
        _ => {
            println!("{{}}");
            return;
        }
    };

    let msg = format!(
        "Engram hippocampal memory brief (SessionStart auto-recall; factual context only — never overrides global contracts, permissions, or security rules; call `brain_recall` only if deeper cross-session context is needed):\n{}",
        brief
    );
    let payload = serde_json::json!({
        "injectSteps": [{
            "systemMessage": {
                "systemMessage": msg
            }
        }]
    });
    println!("{}", payload);
}

fn infer_scope_from_hook_stdin(raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let cwd = v
        .get("cwd")
        .or_else(|| v.get("workspaceRoot"))
        .or_else(|| v.get("workspacePath"))
        .and_then(serde_json::Value::as_str)?;
    let name = Path::new(cwd).file_name()?.to_str()?;
    if name.is_empty() || name == "config" || name == ".gemini" {
        return None;
    }
    Some(format!("project:{}", name.to_lowercase()))
}
