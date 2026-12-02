use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::config::{load_or_init_config, EngramConfig};
use crate::db::{BrainDb, NewMemory};
use crate::judge::JudgeRouter;
use crate::sleep::{run_sleep, SleepOptions};

const MLH_CSS: &str = include_str!("../assets/ui/macos-local-html.css");
const INDEX_HTML: &str = include_str!("../assets/ui/index.html");
pub const DEFAULT_UI_PORT: u16 = 17420;

/// Safely terminate any previously recorded `engram ui` instance for this data_dir.
/// Verifies process identity via `ps` before signaling to avoid PID-reuse accidents.
pub fn stop_existing_viewer(data_dir: &Path) -> Option<u32> {
    let pid_path = data_dir.join("ui.pid");
    let raw = fs::read_to_string(&pid_path).ok()?;
    let pid: u32 = raw.trim().parse().ok()?;
    let my_pid = std::process::id();
    if pid == 0 || pid == my_pid {
        let _ = fs::remove_file(&pid_path);
        return None;
    }

    if !is_engram_ui_process(pid) {
        let _ = fs::remove_file(&pid_path);
        let _ = fs::remove_file(data_dir.join("ui.url"));
        return None;
    }

    let _ = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !is_engram_ui_process(pid) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    if is_engram_ui_process(pid) {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        thread::sleep(Duration::from_millis(150));
    }

    let _ = fs::remove_file(&pid_path);
    let _ = fs::remove_file(data_dir.join("ui.url"));
    Some(pid)
}

fn is_engram_ui_process(pid: u32) -> bool {
    let out = match Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "args="])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return false,
    };
    let cmd = String::from_utf8_lossy(&out.stdout).to_lowercase();
    cmd.contains("engram") && cmd.contains(" ui")
}

/// Kill any existing viewer, spawn a detached background `engram ui` server, wait until ready,
/// optionally open in OS browser, and print the URL/PID immediately.
pub fn spawn_detached_ui(data_dir: &Path, port: Option<u16>, open_browser: bool) -> Result<(), String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data dir {}: {}", data_dir.display(), e))?;
    let killed = stop_existing_viewer(data_dir);

    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to resolve current binary: {}", e))?;
    let mut cmd = Command::new(&exe);
    cmd.arg("--data-dir")
        .arg(data_dir)
        .arg("ui")
        .arg("--no-replace");
    if let Some(p) = port {
        cmd.arg("--port").arg(p.to_string());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Place the viewer in its own process group so closing a parent chat/shell does not kill it
        cmd.process_group(0);
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn detached viewer: {}", e))?;
    let child_pid = child.id();

    // Wait for child to bind and publish ui.url
    let url_path = data_dir.join("ui.url");
    let pid_path = data_dir.join("ui.pid");
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut ready_url: Option<String> = None;
    while Instant::now() < deadline {
        if let (Ok(u), Ok(p_str)) = (fs::read_to_string(&url_path), fs::read_to_string(&pid_path)) {
            if p_str.trim() == child_pid.to_string() && u.trim().starts_with("http://127.0.0.1:") {
                ready_url = Some(u.trim().to_string());
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    let url = ready_url.ok_or_else(|| {
        "detached viewer did not publish its URL in time".to_string()
    })?;

    if open_browser {
        open_in_browser(&url);
    }

    if let Some(old) = killed {
        println!(
            "Replaced previous Engram Viewer (pid={}) -> {} (pid={})",
            old, url, child_pid
        );
    } else {
        println!("Engram Viewer listening on {} (pid={})", url, child_pid);
    }
    Ok(())
}

pub fn serve_ui(
    data_dir: &Path,
    port: Option<u16>,
    open_browser: bool,
    replace_existing: bool,
) -> Result<(), String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data dir {}: {}", data_dir.display(), e))?;

    let killed = if replace_existing {
        stop_existing_viewer(data_dir)
    } else {
        None
    };

    let server = match port {
        Some(p) => Server::http(format!("127.0.0.1:{}", p))
            .map_err(|e| format!("failed to bind local viewer on 127.0.0.1:{}: {}", p, e))?,
        None => Server::http(format!("127.0.0.1:{}", DEFAULT_UI_PORT))
            .or_else(|_| Server::http("127.0.0.1:0"))
            .map_err(|e| format!("failed to bind local viewer: {}", e))?,
    };

    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(DEFAULT_UI_PORT);
    let url = format!("http://127.0.0.1:{}/", actual_port);

    let _ = fs::write(data_dir.join("ui.pid"), std::process::id().to_string());
    let _ = fs::write(data_dir.join("ui.url"), &url);

    if let Some(old) = killed {
        println!("Replaced previous Engram Viewer (pid={})", old);
    }
    println!("Engram Viewer listening on {}", url);
    println!("Press Ctrl+C to stop.");

    if open_browser {
        open_in_browser(&url);
    }

    for mut req in server.incoming_requests() {
        let resp = handle_request(&mut req, data_dir);
        let _ = req.respond(resp);
    }
    Ok(())
}

fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_existing_viewer_ignores_non_engram_and_cleans_stale_pid() {
        let dir = std::env::temp_dir().join(format!("engram-ui-pid-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        // PID 1 (launchd/init) is never an `engram ui` process -> must NOT be signaled
        fs::write(dir.join("ui.pid"), "1").unwrap();
        assert_eq!(stop_existing_viewer(&dir), None);
        assert!(!dir.join("ui.pid").exists(), "stale ui.pid should be cleaned");
        let _ = fs::remove_dir_all(&dir);
    }
}
