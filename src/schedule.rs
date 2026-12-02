use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LAUNCHD_LABEL: &str = "dev.engram.sleep";

pub fn plist_path() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "cannot resolve home directory".to_string())?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", LAUNCHD_LABEL)))
}

pub fn log_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "cannot resolve home directory".to_string())?;
    Ok(home.join("Library/Logs/engram"))
}

pub fn render_plist(
    exe_path: &Path,
    data_dir: &Path,
    logs_dir: &Path,
    interval_secs: u64,
    max_sessions: usize,
) -> String {
    let exe = xml_escape(&exe_path.display().to_string());
    let data = xml_escape(&data_dir.display().to_string());
    let out_log = xml_escape(&logs_dir.join("sleep.log").display().to_string());
    let err_log = xml_escape(&logs_dir.join("sleep.err.log").display().to_string());
    let interval = interval_secs.max(300);
    let max_s = max_sessions.max(1);

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>--data-dir</string>
    <string>{data}</string>
    <string>sleep</string>
    <string>--max-sessions</string>
    <string>{max_s}</string>
  </array>
  <key>StartInterval</key>
  <integer>{interval}</integer>
  <key>RunAtLoad</key>
  <false/>
  <key>ProcessType</key>
  <string>Background</string>
  <key>Nice</key>
  <integer>10</integer>
  <key>StandardOutPath</key>
  <string>{out_log}</string>
  <key>StandardErrorPath</key>
  <string>{err_log}</string>
</dict>
</plist>
"#,
        label = LAUNCHD_LABEL,
        exe = exe,
        data = data,
        max_s = max_s,
        interval = interval,
        out_log = out_log,
        err_log = err_log,
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "macos")]
fn current_uid() -> Result<String, String> {
    let out = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|e| format!("failed to run id -u: {}", e))?;
    if !out.status.success() {
        return Err("id -u failed".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(target_os = "macos")]
pub fn install(data_dir: &Path, interval_secs: u64, max_sessions: usize) -> Result<(), String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("failed to resolve current binary path: {}", e))?;
    let plist = plist_path()?;
    let logs = log_dir()?;

    if let Some(parent) = plist.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&logs).map_err(|e| e.to_string())?;

    let content = render_plist(&exe, data_dir, &logs, interval_secs, max_sessions);
    fs::write(&plist, content)
        .map_err(|e| format!("failed to write {}: {}", plist.display(), e))?;

    let uid = current_uid()?;
    let domain = format!("gui/{}", uid);
    let target = format!("{}/{}", domain, LAUNCHD_LABEL);

    // Bootout previous instance if loaded (ignore error if not loaded)
    let _ = Command::new("launchctl")
        .args(["bootout", &target])
        .output();

    let boot = Command::new("launchctl")
        .args(["bootstrap", &domain, &plist.display().to_string()])
        .output()
        .map_err(|e| format!("failed to run launchctl bootstrap: {}", e))?;
    if !boot.status.success() {
        return Err(format!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&boot.stderr).trim()
        ));
    }

    println!(
        "Installed and loaded {} (interval={}s, max_sessions={}, plist={})",
        LAUNCHD_LABEL,
        interval_secs.max(300),
        max_sessions.max(1),
        plist.display()
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn install(_data_dir: &Path, _interval_secs: u64, _max_sessions: usize) -> Result<(), String> {
    Err("automatic launchd scheduling is macOS-only; configure a systemd user timer or cron job calling `engram sleep`".to_string())
}

#[cfg(target_os = "macos")]
pub fn uninstall() -> Result<(), String> {
    let plist = plist_path()?;
    let uid = current_uid()?;
    let target = format!("gui/{}/{}", uid, LAUNCHD_LABEL);

    let _ = Command::new("launchctl")
        .args(["bootout", &target])
        .output();

    if plist.exists() {
        fs::remove_file(&plist)
            .map_err(|e| format!("failed to remove {}: {}", plist.display(), e))?;
    }
    println!("Uninstalled {} ({})", LAUNCHD_LABEL, plist.display());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn uninstall() -> Result<(), String> {
    Err("automatic launchd scheduling is macOS-only".to_string())
}

#[cfg(target_os = "macos")]
pub fn status(as_json: bool) -> Result<(), String> {
    let plist = plist_path()?;
    let logs = log_dir()?;
    let uid = current_uid()?;
    let target = format!("gui/{}/{}", uid, LAUNCHD_LABEL);

    let out = Command::new("launchctl")
        .args(["print", &target])
        .output()
        .map_err(|e| format!("failed to run launchctl print: {}", e))?;
    let loaded = out.status.success();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let state = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("state ="))
        .map(|l| l.trim().to_string())
        .unwrap_or_else(|| if loaded { "loaded".to_string() } else { "not loaded".to_string() });

    let last_log = fs::read_to_string(logs.join("sleep.log"))
        .ok()
        .and_then(|s| s.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string));

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "label": LAUNCHD_LABEL,
                "plist": plist.display().to_string(),
                "plist_exists": plist.exists(),
                "loaded": loaded,
                "state": state,
                "log_path": logs.join("sleep.log").display().to_string(),
                "last_log_line": last_log
            }))
            .unwrap_or_default()
        );
    } else {
        println!("Label        : {}", LAUNCHD_LABEL);
        println!("Plist        : {} (exists={})", plist.display(), plist.exists());
        println!("Loaded       : {} ({})", loaded, state);
        println!("Log          : {}", logs.join("sleep.log").display());
        if let Some(l) = last_log {
            println!("Last log     : {}", l);
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn status(_as_json: bool) -> Result<(), String> {
    Err("launchd status is macOS-only".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_plist_with_escaped_paths() {
        let xml = render_plist(
            Path::new("/opt/engram/bin/engram"),
            Path::new("/tmp/a&b/data"),
            Path::new("/tmp/logs"),
            3600,
            20,
        );
        assert!(xml.contains("<string>dev.engram.sleep</string>"));
        assert!(xml.contains("<string>/tmp/a&amp;b/data</string>"));
        assert!(xml.contains("<integer>3600</integer>"));
        assert!(xml.contains("<string>Background</string>"));
    }
}
