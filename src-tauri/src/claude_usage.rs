//! Combine read-only CLI usage queries with the existing status-line bridge fallback.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Default)]
pub struct Client {
    latest: Mutex<Latest>,
}

#[derive(Default)]
struct Latest {
    snapshot: Option<Value>,
    error: Option<String>,
    attempted_at: i64,
}

impl Client {
    pub fn refresh(&self, path: &str, cwd: &Path) {
        let result = crate::claude_query::read(path, cwd, std::time::Duration::from_secs(25));
        let mut latest = self.latest.lock().unwrap();
        latest.attempted_at = chrono::Utc::now().timestamp();
        match result {
            Ok(snapshot) => { latest.snapshot = Some(snapshot); latest.error = None; }
            Err(error) => { latest.error = Some(error); }
        }
    }

    pub fn snapshot(&self) -> Result<Value, String> {
        let latest = self.latest.lock().unwrap();
        select_snapshot(&latest, read_limits().ok())
    }

    // Check shortly after a known reset, with a retry floor to avoid a request loop.
    pub fn reset_due(&self, now: i64) -> bool {
        let latest = self.latest.lock().unwrap();
        now - latest.attempted_at >= 60 && latest.snapshot.as_ref().is_some_and(|snapshot|
            ["five_hour", "seven_day"].iter().any(|key| snapshot[key]["resets_at"].as_i64()
                .is_some_and(|reset| reset <= now)))
    }
}

fn select_snapshot(latest: &Latest, bridge: Option<Value>) -> Result<Value, String> {
    let mut value = match (&latest.snapshot, bridge) {
        (Some(direct), Some(bridge)) if bridge["checked_at"].as_i64() > direct["checked_at"].as_i64() => bridge,
        (Some(direct), _) => direct.clone(),
        (None, Some(bridge)) => bridge,
        (None, None) => return Err(latest.error.clone().unwrap_or_else(|| "Waiting for Claude Code usage response".into())),
    };
    if value["source"].is_null() { value["source"] = json!("claude_code"); }
    // A cached value remains visibly stale on failures; never stamp it as freshly queried.
    if let Some(error) = &latest.error { value["refresh_error"] = json!(error); }
    Ok(value)
}

#[derive(serde::Serialize)]
pub struct ConnectionStatus {
    configured: bool,
    received_at: Option<i64>,
    missing_limits: bool,
}

impl ConnectionStatus {
    pub fn configured(&self) -> bool { self.configured }
}

pub fn connection_status() -> ConnectionStatus {
    connection_status_at(&config_dir())
}

fn connection_status_at(dir: &Path) -> ConnectionStatus {
    let configured = std::fs::read(dir.join("settings.json")).ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|s| s.get("statusLine")?.get("command")?.as_str().map(str::to_owned))
        .is_some_and(|command| command.contains(&dir.join("earlybolt").join("statusline.ps1").display().to_string())
            && dir.join("earlybolt").join("statusline.ps1").is_file());
    let received = std::fs::read(dir.join("earlybolt/connection.json")).ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    ConnectionStatus {
        configured,
        received_at: received.as_ref().and_then(|v| v.get("received_at")?.as_i64()),
        missing_limits: received.as_ref().and_then(|v| v.get("missing_limits")?.as_bool()).unwrap_or(false),
    }
}

pub fn upgrade_managed_bridge() {
    if connection_status().configured { let _ = install(&config_dir()); }
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| crate::platform::home().join(".claude"))
}

pub fn read_limits() -> Result<Value, String> {
    let bytes = std::fs::read(config_dir().join("earlybolt").join("usage.json"))
        .map_err(|_| if connection_status().configured { "Waiting for Claude Code usage response" } else { "Claude usage connection required" })?;
    if bytes.len() > 65536 { return Err("Claude usage snapshot is invalid".into()); }
    serde_json::from_slice(&bytes).map_err(|_| "Claude usage snapshot is invalid".into())
}

pub fn install(dir: &Path) -> Result<(), String> {
    let folder = dir.join("earlybolt");
    let settings_path = dir.join("settings.json");
    let original = match std::fs::read(&settings_path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err("Could not read Claude settings".into()),
    };
    let mut settings: Value = match &original {
        Some(bytes) => serde_json::from_slice(bytes).map_err(|_| "Claude settings are not valid JSON")?,
        None => json!({}),
    };
    if !settings.is_object() { return Err("Claude settings are not a JSON object".into()); }
    std::fs::create_dir_all(&folder).map_err(|_| "Could not create Claude usage connection")?;
    let script_path = folder.join("statusline.ps1");
    let command = format!("powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File \"{}\"", script_path.display());
    let existing = settings.get("statusLine").cloned();
    let already_installed = existing.as_ref().and_then(|v| v.get("command")).and_then(Value::as_str) == Some(command.as_str());
    if !already_installed {
        if let Some(previous) = &existing {
            if previous.get("type").and_then(Value::as_str) != Some("command") {
                return Err("Unsupported existing Claude status line; settings were kept".into());
            }
        }
        if let Some(bytes) = &original {
            let backup = folder.join("settings-before-earlybolt.json");
            if !backup.exists() { std::fs::write(backup, bytes).map_err(|_| "Could not back up Claude settings")?; }
        }
        if let Some(previous) = existing {
            std::fs::write(folder.join("previous-statusline.json"), serde_json::to_vec(&previous).unwrap())
                .map_err(|_| "Could not preserve existing Claude status line")?;
        }
    }
    std::fs::write(&script_path, include_str!("claude_statusline.ps1")).map_err(|_| "Could not install Claude usage bridge")?;
    if !already_installed {
        if std::fs::read(&settings_path).ok() != original { return Err("Claude settings changed; please connect again".into()); }
        if !settings["statusLine"].is_object() { settings["statusLine"] = json!({}); }
        settings["statusLine"]["type"] = json!("command");
        settings["statusLine"]["command"] = json!(command);
        std::fs::write(settings_path, serde_json::to_vec_pretty(&settings).unwrap()).map_err(|_| "Could not update Claude settings")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_query_replaces_stale_statusline_and_preserves_real_checked_time_on_error() {
        let mut latest = Latest {snapshot:Some(json!({"checked_at":200,"source":"claude_cli",
            "five_hour":{"utilization":12,"resets_at":800}})), error:None, attempted_at:200};
        let old = json!({"checked_at":100,"five_hour":{"utilization":1,"resets_at":400}});
        assert_eq!(select_snapshot(&latest,Some(old.clone())).unwrap()["five_hour"]["resets_at"],800);
        latest.error = Some("CLAUDE_USAGE_TIMEOUT".into());
        latest.attempted_at = 500;
        let cached = select_snapshot(&latest,Some(old)).unwrap();
        assert_eq!(cached["checked_at"],200);
        assert_eq!(cached["refresh_error"],"CLAUDE_USAGE_TIMEOUT");
        let newer = json!({"checked_at":600,"five_hour":{"utilization":25,"resets_at":900}});
        assert_eq!(select_snapshot(&latest,Some(newer)).unwrap()["source"],"claude_code");
    }

    #[test]
    fn reset_polling_waits_for_expiry_and_rate_limits_retries() {
        let client = Client {latest:Mutex::new(Latest {snapshot:Some(json!({
            "five_hour":{"resets_at":200}})),attempted_at:100,error:None})};
        assert!(!client.reset_due(199));
        assert!(client.reset_due(200));
        client.latest.lock().unwrap().attempted_at = 200;
        assert!(!client.reset_due(259));
        assert!(client.reset_due(260));
    }
    #[test]
    fn connection_preserves_existing_settings_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("earlybolt-bridge-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let original = json!({"model": "sonnet", "statusLine": {"type": "command", "command": "echo previous"}});
        std::fs::write(dir.join("settings.json"), serde_json::to_vec(&original).unwrap()).unwrap();
        install(&dir).unwrap();
        install(&dir).unwrap();
        assert!(connection_status_at(&dir).configured);
        assert!(connection_status_at(&dir).received_at.is_none());
        std::fs::write(dir.join("earlybolt/connection.json"), br#"{"received_at":123,"missing_limits":true}"#).unwrap();
        let connection = connection_status_at(&dir);
        assert_eq!(connection.received_at, Some(123));
        assert!(connection.missing_limits);
        let settings: Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        let previous: Value = serde_json::from_slice(&std::fs::read(dir.join("earlybolt/previous-statusline.json")).unwrap()).unwrap();
        assert_eq!(settings["model"], "sonnet");
        assert_eq!(previous, original["statusLine"]);
        assert!(dir.join("earlybolt/settings-before-earlybolt.json").is_file());
        assert!(!dir.join(".credentials.json").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
