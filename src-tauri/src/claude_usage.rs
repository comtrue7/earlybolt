//! Read only the documented Claude status-line quota fields, without credentials or network requests.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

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
