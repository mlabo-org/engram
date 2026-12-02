use serde_json::{json, Value};
use std::io::Read;
use std::path::Path;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::config::{load_or_init_config, EngramConfig};
use crate::db::{BrainDb, NewMemory};
use crate::judge::JudgeRouter;
use crate::sleep::{run_sleep, SleepOptions};

const MLH_CSS: &str = include_str!("../assets/ui/macos-local-html.css");
const INDEX_HTML: &str = include_str!("../assets/ui/index.html");

pub fn serve_ui(data_dir: &Path, port: u16, open_browser: bool) -> Result<(), String> {
    let bind_addr = format!("127.0.0.1:{}", port);
    let server = Server::http(&bind_addr)
        .map_err(|e| format!("failed to bind local viewer on {}: {}", bind_addr, e))?;
    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port);
    let url = format!("http://127.0.0.1:{}/", actual_port);

    println!("Engram Viewer listening on {}", url);
    println!("Press Ctrl+C to stop.");

    if open_browser {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(&url).spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
        }
    }

    for mut req in server.incoming_requests() {
        let resp = handle_request(&mut req, data_dir);
        let _ = req.respond(resp);
    }
    Ok(())
}

fn handle_request(req: &mut Request, data_dir: &Path) -> Response<std::io::Cursor<Vec<u8>>> {
    let url_raw = req.url().to_string();
    let (path, query_str) = url_raw.split_once('?').unwrap_or((&url_raw, ""));
    let method = req.method().clone();

    if method == Method::Get && path == "/" {
        return html_response(INDEX_HTML);
    }
    if method == Method::Get && path == "/macos-local-html.css" {
        return css_response(MLH_CSS);
    }

    // Require custom header on mutating API calls to block cross-site form/fetch CSRF
    if method == Method::Post {
        let has_hdr = req.headers().iter().any(|h| {
            h.field.as_str().as_str().eq_ignore_ascii_case("x-engram-client")
                && h.value.as_str() == "ui"
        });
        if !has_hdr {
            return json_response(403, &json!({ "error": "missing X-Engram-Client header" }));
        }
    }

    let cfg = match load_or_init_config(data_dir) {
        Ok(c) => c,
        Err(e) => return json_response(500, &json!({ "error": e })),
    };
    let db = match BrainDb::open(&data_dir.join("brain.sqlite")) {
        Ok(d) => d,
        Err(e) => return json_response(500, &json!({ "error": e })),
    };

    match (method, path) {
        (Method::Get, "/api/overview") => {
            let stats = match db.stats() {
                Ok(s) => s,
                Err(e) => return json_response(500, &json!({ "error": e })),
            };
            let router = JudgeRouter::from_config(&cfg);
            json_response(
                200,
                &json!({
                    "stats": stats,
                    "judge_backend": router.active_backend_label(),
                    "data_dir": data_dir.display().to_string(),
                    "config": {
                        "judge_mode": cfg.judge_mode,
                        "thresholds": cfg.thresholds,
                        "ttl": cfg.ttl,
                        "trash_retention_days": cfg.trash_retention_days
                    }
                }),
            )
        }
        (Method::Get, "/api/memories") => {
            let params = parse_query(query_str);
            let status = params.get("status").map(String::as_str).unwrap_or("active");
            let layer = params
                .get("layer")
                .map(String::as_str)
                .filter(|s| !s.is_empty() && *s != "all");
            let q = params.get("q").map(String::as_str).unwrap_or("").trim();

            let res = if !q.is_empty() && status == "active" {
                db.search_memories(q, None, 100)
            } else {
                db.list_memories(Some(status), layer, None, 200)
            };
            match res {
                Ok(mut items) => {
                    if let Some(ly) = layer {
                        items.retain(|m| m.layer == ly);
                    }
                    json_response(200, &json!({ "items": items }))
                }
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        (Method::Get, "/api/promotions") => match db.list_promotions(None) {
            Ok(items) => json_response(200, &json!({ "items": items })),
            Err(e) => json_response(500, &json!({ "error": e })),
        },
        (Method::Get, "/api/audit") => {
            let events = db.list_events(120).unwrap_or_default();
            let runs = db.list_consolidation_runs(40).unwrap_or_default();
            json_response(200, &json!({ "events": events, "runs": runs }))
        }
        (Method::Post, "/api/memories") => {
            let body = match read_json_body(req) {
                Ok(v) => v,
                Err(e) => return json_response(400, &json!({ "error": e })),
            };
            handle_create_memory(&db, &cfg, &body)
        }
        (Method::Post, "/api/memories/update") => {
            let body = match read_json_body(req) {
                Ok(v) => v,
                Err(e) => return json_response(400, &json!({ "error": e })),
            };
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            let title = body.get("title").and_then(Value::as_str).unwrap_or("");
            let summary = body.get("summary").and_then(Value::as_str).unwrap_or("");
            if id.trim().is_empty() || title.trim().is_empty() || summary.trim().is_empty() {
                return json_response(400, &json!({ "error": "id, title, and summary are required" }));
            }
            let detail = body.get("detail").and_then(Value::as_str).unwrap_or("");
            let layer = body.get("layer").and_then(Value::as_str).unwrap_or("episode");
            let scope = body.get("scope").and_then(Value::as_str).unwrap_or("global");
            match db.update_memory_text(id, title, summary, detail, layer, scope) {
                Ok(ok) => json_response(200, &json!({ "ok": ok })),
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        (Method::Post, "/api/memories/pin") => {
            let body = match read_json_body(req) {
                Ok(v) => v,
                Err(e) => return json_response(400, &json!({ "error": e })),
            };
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            let pinned = body.get("pinned").and_then(Value::as_bool).unwrap_or(false);
            match db.set_pinned(id, pinned) {
                Ok(ok) => json_response(200, &json!({ "ok": ok })),
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        (Method::Post, "/api/memories/forget") => {
            let body = match read_json_body(req) {
                Ok(v) => v,
                Err(e) => return json_response(400, &json!({ "error": e })),
            };
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            let reason = body
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("forgotten in viewer");
            match db.forget_memory(id, "user", reason) {
                Ok(ok) => json_response(200, &json!({ "ok": ok })),
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        (Method::Post, "/api/memories/restore") => {
            let body = match read_json_body(req) {
                Ok(v) => v,
                Err(e) => return json_response(400, &json!({ "error": e })),
            };
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            match db.restore_memory(id, &cfg) {
                Ok(ok) => json_response(200, &json!({ "ok": ok })),
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        (Method::Post, "/api/promotions/resolve") => {
            let body = match read_json_body(req) {
                Ok(v) => v,
                Err(e) => return json_response(400, &json!({ "error": e })),
            };
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            let approve = body.get("approve").and_then(Value::as_bool).unwrap_or(false);
            match db.resolve_promotion(id, approve) {
                Ok(ok) => json_response(200, &json!({ "ok": ok })),
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        (Method::Post, "/api/sweep") => match db.sweep_expired(cfg.trash_retention_days) {
            Ok((expired, purged)) => {
                json_response(200, &json!({ "expired_to_trash": expired, "trash_purged": purged }))
            }
            Err(e) => json_response(500, &json!({ "error": e })),
        },
        (Method::Post, "/api/sleep") => {
            let body = read_json_body(req).unwrap_or_else(|_| json!({}));
            let dry_run = body.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            let limit = body
                .get("max_sessions")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            let opts = SleepOptions {
                host_filter: None,
                dry_run,
                max_sessions_override: limit,
                force_rescan: false,
            };
            match run_sleep(&db, &cfg, &opts) {
                Ok(rep) => json_response(200, &serde_json::to_value(rep).unwrap_or_default()),
                Err(e) => json_response(500, &json!({ "error": e })),
            }
        }
        _ => json_response(404, &json!({ "error": "not found" })),
    }
}

fn handle_create_memory(
    db: &BrainDb,
    cfg: &EngramConfig,
    body: &Value,
) -> Response<std::io::Cursor<Vec<u8>>> {
    let title = body.get("title").and_then(Value::as_str).unwrap_or("");
    let summary = body.get("summary").and_then(Value::as_str).unwrap_or("");
    if title.trim().is_empty() || summary.trim().is_empty() {
        return json_response(400, &json!({ "error": "title and summary are required" }));
    }
    let layer = body
        .get("layer")
        .and_then(Value::as_str)
        .unwrap_or("episode")
        .to_string();
    let scope = body
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("global")
        .to_string();
    let detail = body
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pinned = body.get("pinned").and_then(Value::as_bool).unwrap_or(false);
    let ttl_days = body.get("ttl_days").and_then(Value::as_i64);
    let ttl_secs = ttl_days.map(|d| d * 86_400).unwrap_or_else(|| match layer.as_str() {
        "profile" => cfg.ttl.profile_secs,
        "pain" => cfg.ttl.pain_secs,
        _ => cfg.ttl.episode_tentative_secs,
    });
    let tags: Vec<String> = body
        .get("tags")
        .and_then(Value::as_str)
        .map(|s| {
            s.split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let input = NewMemory {
        layer: layer.clone(),
        scope,
        title: title.to_string(),
        summary: summary.to_string(),
        detail,
        tags,
        importance: if layer == "pain" { 0.9 } else { 0.8 },
        pain_score: if layer == "pain" { 0.9 } else { 0.0 },
        confidence: 1.0,
        ttl_seconds: Some(ttl_secs),
        pinned,
        source_host: "ui".to_string(),
        source_session_id: None,
        source_ref: Some("ui:manual".to_string()),
    };
    match db.insert_memory(&input, "user", Some(1.0), "created in viewer") {
        Ok(m) => json_response(200, &json!({ "item": m })),
        Err(e) => json_response(500, &json!({ "error": e })),
    }
}

const MAX_BODY_BYTES: u64 = 256 * 1024;

fn read_json_body(req: &mut Request) -> Result<Value, String> {
    let mut raw = String::new();
    req.as_reader()
        .take(MAX_BODY_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|e| e.to_string())?;
    if raw.len() as u64 > MAX_BODY_BYTES {
        return Err("request body exceeds 256 KiB limit".to_string());
    }
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&raw).map_err(|e| format!("invalid json body: {}", e))
}

fn parse_query(q: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn html_response(body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
    Response::from_string(body).with_header(hdr)
}

fn css_response(body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let hdr = Header::from_bytes(&b"Content-Type"[..], &b"text/css; charset=utf-8"[..]).unwrap();
    Response::from_string(body).with_header(hdr)
}

fn json_response(status: u16, val: &Value) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    let hdr =
        Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap();
    Response::from_string(body)
        .with_status_code(StatusCode(status))
        .with_header(hdr)
}
