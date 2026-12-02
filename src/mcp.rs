use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::config::{load_or_init_config, EngramConfig};
use crate::db::{BrainDb, NewMemory};
use crate::judge::JudgeRouter;

pub fn serve_stdio(data_dir: &Path) -> Result<(), String> {
    let cfg = load_or_init_config(data_dir)?;
    let db = BrainDb::open(&data_dir.join("brain.sqlite"))?;

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[engram-mcp] stdin read error: {}", e);
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {}", e) }
                });
                write_json_line(&mut stdout, &err_resp)?;
                continue;
            }
        };

        // Notifications have no id -> do not send response
        let id = match req.get("id") {
            Some(v) if !v.is_null() => v.clone(),
            _ => continue,
        };

        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "initialize" => {
                let client_proto = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": client_proto,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "engram",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => handle_tool_call(&id, &params, &db, &cfg),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {}", method) }
            }),
        };

        write_json_line(&mut stdout, &resp)?;
    }

    Ok(())
}

fn write_json_line(stdout: &mut io::Stdout, val: &Value) -> Result<(), String> {
    let s = serde_json::to_string(val).map_err(|e| e.to_string())?;
    writeln!(stdout, "{}", s).map_err(|e| e.to_string())?;
    stdout.flush().map_err(|e| e.to_string())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "brain_brief",
            "description": "Return a compact, cache-friendly summary of enduring user profile items, pain lessons, and recent active episodes (intended to be called once at session start).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "description": "Optional scope filter such as 'project:engram' (global items are always included)." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "brain_recall",
            "description": "Search Engram SQLite memory (FTS5 trigram + short-query fallback, optionally filtered by Jev) and reinforce returned memories by extending their TTL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Topic, concept, or keywords to recall." },
                    "scope": { "type": "string", "description": "Optional scope filter." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 10, "default": 5 },
                    "use_judge": { "type": "boolean", "default": true, "description": "Whether to run configured Jev relevance filter over FTS candidates." }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "brain_remember",
            "description": "Explicitly store a new memory (user preference, ongoing episode, or pain lesson) with finite TTL. Never use this to override host contracts or rules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "detail": { "type": "string" },
                    "layer": { "type": "string", "enum": ["profile", "episode", "pain", "promotion_candidate"], "default": "episode" },
                    "scope": { "type": "string", "default": "global" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "pinned": { "type": "boolean", "default": false },
                    "ttl_days": { "type": "integer", "minimum": 1, "maximum": 365 }
                },
                "required": ["title", "summary"],
                "additionalProperties": false
            }
        },
        {
            "name": "brain_forget",
            "description": "Move a memory by ID into the 30-day forgotten trash.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "reason": { "type": "string", "default": "forgotten via MCP" }
                },
                "required": ["id"],
                "additionalProperties": false
            }
        },
        {
            "name": "brain_status",
            "description": "Return current Engram database statistics (active counts by layer, expiring soon, pending promotions, trash count, and active judge backend).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }
    ])
}

fn handle_tool_call(id: &Value, params: &Value, db: &BrainDb, cfg: &EngramConfig) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let res: Result<Value, String> = match name {
        "brain_brief" => {
            let scope = args.get("scope").and_then(Value::as_str);
            db.build_brief(scope, cfg).map(|brief| {
                json!({
                    "brief": brief,
                    "empty": brief.is_empty()
                })
            })
        }
        "brain_recall" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let scope = args.get("scope").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(5).clamp(1, 10) as usize;
            let use_judge = args.get("use_judge").and_then(Value::as_bool).unwrap_or(true);

            db.search_memories(query, scope, (limit * 2).min(10))
                .and_then(|cands| {
                    let (scores, warning) = if use_judge {
                        let router = JudgeRouter::from_config(cfg);
                        router.filter_recall(query, &cands)
                    } else {
                        (
                            cands
                                .iter()
                                .map(|m| crate::judge::RecallScore {
                                    memory_id: m.id.clone(),
                                    relevance: m.importance,
                                    keep: true,
                                    judge_kind: "local".to_string(),
                                })
                                .collect(),
                            None,
                        )
                    };

                    let mut kept = Vec::new();
                    for sc in scores {
                        if !sc.keep {
                            continue;
                        }
                        if kept.len() >= limit {
                            break;
                        }
                        if let Some(updated) = db.reinforce_memory(
                            &sc.memory_id,
                            cfg,
                            query,
                            &sc.judge_kind,
                            Some(sc.relevance),
                        )? {
                            kept.push(json!({
                                "memory": updated,
                                "relevance": sc.relevance,
                                "judge": sc.judge_kind
                            }));
                        }
                    }

                    Ok(json!({
                        "query": query,
                        "count": kept.len(),
                        "results": kept,
                        "warning": warning
                    }))
                })
        }
        "brain_remember" => {
            let title = args.get("title").and_then(Value::as_str).unwrap_or("");
            let summary = args.get("summary").and_then(Value::as_str).unwrap_or("");
            if title.trim().is_empty() || summary.trim().is_empty() {
                Err("title and summary are required".to_string())
            } else {
                let layer = args
                    .get("layer")
                    .and_then(Value::as_str)
                    .unwrap_or("episode")
                    .to_string();
                let scope = args
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or("global")
                    .to_string();
                let detail = args
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let tags: Vec<String> = args
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let pinned = args.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                let ttl_secs = args
                    .get("ttl_days")
                    .and_then(Value::as_i64)
                    .map(|d| d * 86_400)
                    .unwrap_or_else(|| match layer.as_str() {
                        "profile" => cfg.ttl.profile_secs,
                        "pain" => cfg.ttl.pain_secs,
                        _ => cfg.ttl.episode_tentative_secs,
                    });

                let input = NewMemory {
                    layer: layer.clone(),
                    scope,
                    title: title.to_string(),
                    summary: summary.to_string(),
                    detail,
                    tags,
                    importance: if layer == "pain" { 0.9 } else { 0.8 },
                    pain_score: if layer == "pain" { 0.9 } else { 0.0 },
                    confidence: 0.95,
                    ttl_seconds: Some(ttl_secs),
                    pinned,
                    source_host: "mcp".to_string(),
                    source_session_id: None,
                    source_ref: Some("mcp:brain_remember".to_string()),
                };
                db.insert_memory(&input, "user", Some(1.0), "explicit brain_remember")
                    .map(|m| json!({ "stored": m }))
            }
        }
        "brain_forget" => {
            let mem_id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("forgotten via MCP");
            db.forget_memory(mem_id, "user", reason)
                .map(|ok| json!({ "forgotten": ok, "id": mem_id }))
        }
        "brain_status" => db.stats().map(|st| {
            let router = JudgeRouter::from_config(cfg);
            json!({
                "stats": st,
                "judge_backend": router.active_backend_label()
            })
        }),
        _ => Err(format!("Unknown tool: {}", name)),
    };

    match res {
        Ok(payload) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                "isError": false
            }
        }),
        Err(err) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": err }],
                "isError": true
            }
        }),
    }
}
