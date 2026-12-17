//! Claude web-account usage through a normal browser and an Earlybolt-only profile.
//! No browser or desktop cookie database, CLI credential, or conversation is read.
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, atomic::{AtomicBool, AtomicI64, Ordering}};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

#[cfg(test)]
const USAGE_URL: &str = "https://claude.ai/settings/usage";

/// One isolated browser profile and snapshot per Claude account.
pub struct Clients([Client; 2]);

impl Clients {
    /// The personal account keeps its original folder, so an existing connection stays valid.
    pub fn new(root: &Path) -> Self {
        Self([Client::new(root.join("claude-web")), Client::new(root.join("claude-web-b"))])
    }
    pub fn get(&self, id: &str) -> &Client { &self.0[usize::from(id == "claude_b")] }
}

/// Edge keeps the folder used before the browser could be chosen, so its sign-in stays valid.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn profile_folder(browser: &str) -> &'static str {
    if browser == "chrome" { "browser-profile-chrome" } else { "browser-profile" }
}

pub struct Client {
    directory: PathBuf,
    enabled: AtomicBool,
    /// The browser this account signed in with. A changed setting applies from the next connection.
    browser_name: Mutex<String>,
    snapshot: Mutex<Option<Value>>,
    error: Mutex<Option<String>>,
    refresh_requested: AtomicBool,
    /// The signed-in web account has more than one organization, e.g. personal and company
    multiple_organizations: AtomicBool,
    #[cfg(windows)]
    browser: Mutex<Option<crate::claude_browser::Browser>>,
    window_open: AtomicBool,
    reopen_after: AtomicI64,
}

#[derive(Serialize)]
pub struct Status {
    enabled: bool,
    checked_at: Option<i64>,
    error: Option<String>,
    window_open: bool,
    multiple_organizations: bool,
    organization: Option<String>,
    browser: String,
}

impl Client {
    pub fn new(directory: PathBuf) -> Self {
        // The marker holds the browser name; older versions wrote "1" and preferred Edge.
        let marker = std::fs::read_to_string(directory.join("enabled")).ok();
        let browser_name = if marker.as_deref() == Some("chrome") { "chrome" } else { "edge" };
        let enabled = marker.is_some();
        let snapshot = std::fs::read(directory.join("usage.json")).ok()
            .filter(|bytes| bytes.len() < 32768)
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| sanitize(&value).ok());
        Self { directory, enabled: AtomicBool::new(enabled), browser_name: Mutex::new(browser_name.into()), snapshot: Mutex::new(snapshot), error: Mutex::new(None),
            refresh_requested: AtomicBool::new(false), multiple_organizations: AtomicBool::new(false), window_open: AtomicBool::new(false), reopen_after: AtomicI64::new(0),
            #[cfg(windows)]
            browser: Mutex::new(None) }
    }

    pub fn enabled(&self) -> bool { self.enabled.load(Ordering::SeqCst) }

    pub fn snapshot(&self) -> Result<Value, String> {
        let error = self.error.lock().unwrap().clone();
        if error.as_deref().is_some_and(|e| e.contains("login required") || e.contains("Select a Claude")) {
            return Err(error.unwrap());
        }
        self.snapshot.lock().unwrap().clone().filter(|value| value["checked_at"].as_i64()
            .is_some_and(|checked| chrono::Utc::now().timestamp() - checked <= 900))
            .ok_or_else(|| error.unwrap_or_else(|| "Claude web usage pending".into()))
    }

    pub fn status(&self) -> Status {
        let enabled = self.enabled();
        let snapshot = enabled.then(|| self.snapshot().ok()).flatten();
        Status { enabled, browser: self.browser_name.lock().unwrap().clone(), checked_at: snapshot.as_ref().and_then(|v| v["checked_at"].as_i64()),
            organization: snapshot.as_ref().and_then(|v| v["organization"].as_str().map(String::from)),
            multiple_organizations: self.multiple_organizations.load(Ordering::SeqCst),
            error: self.error.lock().unwrap().clone(),
            window_open: self.window_open.load(Ordering::SeqCst) }
    }
}

#[cfg(test)]
fn is_usage_page(url: &tauri::Url) -> bool {
    url.scheme() == "https" && url.host_str() == Some("claude.ai") && url.path().trim_end_matches('/') == "/settings/usage"
}

fn sanitize(value: &Value) -> Result<Value, String> {
    let now = chrono::Utc::now().timestamp();
    let checked_at = value.get("checked_at").and_then(Value::as_i64).filter(|v| *v > 0 && *v <= now + 60)
        .ok_or("Invalid Claude web usage timestamp")?;
    let mut result = json!({"checked_at": checked_at, "source": "claude_web"});
    let mut found = false;
    for key in ["five_hour", "seven_day"] {
        let Some(window) = value.get(key) else { continue };
        let Some(used) = window.get("utilization").and_then(Value::as_f64).filter(|v| v.is_finite() && (0.0..=100.0).contains(v)) else { continue };
        let Some(reset) = window.get("resets_at").and_then(Value::as_i64).filter(|v| *v > checked_at) else { continue };
        result[key] = json!({"utilization": used, "resets_at": reset});
        found = true;
    }
    if !found { return Err("Claude web usage windows unavailable".into()); }
    if let Some(credits) = crate::reset_credits::Summary::claude(&value["reset_credits"]) {
        result["reset_credits"] = serde_json::to_value(credits).map_err(|_| "Invalid Claude reset coupons")?;
    }
    let models = crate::claude_usage::model_limits(&value["model_limits"]);
    if !models.is_empty() { result["model_limits"] = json!(models); }
    if let Some(name) = value["organization"].as_str().and_then(crate::claude_usage::clean_label) {
        result["organization"] = json!(name);
    }
    Ok(result)
}

// Browser operations must never block the synchronous IPC/UI thread.
pub async fn off_ui<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|_| "Claude connection task failed".to_string())?
}

pub fn connect(app: &AppHandle, id: &str, preferred: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let clients = app.state::<Clients>();
        let client = clients.get(id);
        let mut slot = client.browser.lock().unwrap();
        if let Some(browser) = slot.as_mut() { browser.close()?; }
        *slot = None;
        let (browser, name) = crate::claude_browser::Browser::start(&client.directory, preferred, true)?;
        *slot = Some(browser);
        *client.browser_name.lock().unwrap() = name.into();
        std::fs::write(client.directory.join("enabled"), name).map_err(|_| "Could not save Claude connection")?;
        client.enabled.store(true, Ordering::SeqCst);
        client.window_open.store(true, Ordering::SeqCst);
        client.refresh_requested.store(true, Ordering::SeqCst);
        *client.snapshot.lock().unwrap() = None;
        let _ = std::fs::remove_file(client.directory.join("usage.json"));
        *client.error.lock().unwrap() = Some("Claude web usage pending".into());
        drop(slot);
        let _ = app.emit("changed", ());
        Ok(())
    }
    #[cfg(not(windows))]
    { let _ = (app, id, preferred); Err("Claude browser connection is available on Windows".into()) }
}

pub fn close(app: &AppHandle, id: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let clients = app.state::<Clients>();
        let client = clients.get(id);
        let mut slot = client.browser.lock().unwrap();
        if let Some(browser) = slot.as_mut() { browser.close()?; }
        *slot = None;
        client.window_open.store(false, Ordering::SeqCst);
        client.reopen_after.store(chrono::Utc::now().timestamp() + 300, Ordering::SeqCst);
        drop(slot);
        let _ = app.emit("changed", ());
    }
    Ok(())
}

pub fn use_cli(app: &AppHandle, id: &str) -> Result<(), String> {
    let clients = app.state::<Clients>();
    let client = clients.get(id);
    client.enabled.store(false, Ordering::SeqCst);
    close(app, id)?;
    match std::fs::remove_file(client.directory.join("enabled")) {
        Ok(()) => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(_) => return Err("Could not save the Claude Code connection preference".into()),
    }
    *client.error.lock().unwrap() = None;
    Ok(())
}

/// Close the hidden browsers on exit. A slow browser must not keep the app's windows on screen,
/// so both accounts close in parallel and the wait is bounded.
pub fn shutdown(app: &AppHandle) {
    for client in &app.state::<Clients>().0 { client.enabled.store(false, Ordering::SeqCst); }
    #[cfg(windows)]
    {
        let (done, finished) = std::sync::mpsc::channel();
        for id in crate::claude_usage::IDS {
            let (app, done) = (app.clone(), done.clone());
            std::thread::spawn(move || {
                let browser = app.state::<Clients>().get(id).browser.lock().unwrap().take();
                if let Some(mut browser) = browser { let _ = browser.close(); }
                let _ = done.send(());
            });
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        for _ in crate::claude_usage::IDS {
            if finished.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).is_err() { break; }
        }
    }
}

pub fn refresh(app: &AppHandle, id: &str) {
    app.state::<Clients>().get(id).refresh_requested.store(true, Ordering::SeqCst);
}

fn update_result(client: &Client, response: &Value) -> Result<bool, String> {
    if response["status"] == "ready" {
        let mut snapshot = sanitize(&response["snapshot"])?;
        client.multiple_organizations.store(response["multiple_organizations"] == true, Ordering::SeqCst);
        let mut current = client.snapshot.lock().unwrap();
        // A page that just opened has not drawn its coupons yet; keep the known ones until it has.
        if response["resets_pending"] == true {
            if let Some(previous) = current.as_ref().filter(|old| old["organization"] == snapshot["organization"]) {
                if !previous["reset_credits"].is_null() { snapshot["reset_credits"] = previous["reset_credits"].clone(); }
            }
        }
        let changed = current.as_ref() != Some(&snapshot);
        if changed {
            std::fs::write(client.directory.join("usage.json"), serde_json::to_vec(&snapshot).map_err(|_| "Invalid Claude usage")?)
                .map_err(|_| "Could not save Claude usage")?;
            *current = Some(snapshot);
        }
        drop(current);
        let recovered = client.error.lock().unwrap().take().is_some();
        return Ok(changed || recovered);
    }
    let message = match response["status"].as_str() {
        Some("waiting") => "Claude web usage pending",
        Some("login_required") => "Claude web login required",
        Some("select_organization") => "Select a Claude organization on the usage page",
        Some("rate_limited") => "Claude web rate limited; retry in five minutes",
        Some("no_usage_windows") => "Claude web did not provide subscription usage windows",
        _ => "Claude web usage request failed",
    }.to_string();
    let mut error = client.error.lock().unwrap();
    let changed = error.as_ref() != Some(&message);
    *error = Some(message);
    Ok(changed)
}

pub fn start(app: &AppHandle) {
    #[cfg(not(windows))]
    let _ = app;
    #[cfg(windows)]
    for (index, id) in crate::claude_usage::IDS.into_iter().enumerate() {
        let app = app.clone();
        std::thread::spawn(move || loop {
            let clients = app.state::<Clients>();
            let client = clients.get(id);
            if client.enabled() {
                let outcome = (|| -> Result<bool, String> {
                    let mut slot = client.browser.lock().unwrap();
                    if slot.as_mut().is_some_and(|browser| !browser.running()) {
                        *slot = None;
                        client.window_open.store(false, Ordering::SeqCst);
                        client.reopen_after.store(chrono::Utc::now().timestamp() + 300, Ordering::SeqCst);
                    }
                    if slot.is_none() && chrono::Utc::now().timestamp() >= client.reopen_after.load(Ordering::SeqCst) {
                        let name = client.browser_name.lock().unwrap().clone();
                        *slot = Some(crate::claude_browser::Browser::start(&client.directory, &name, false)?.0);
                    }
                    let Some(browser) = slot.as_mut() else { return Ok(false) };
                    let response = browser.collect(client.refresh_requested.swap(false, Ordering::SeqCst))?;
                    let mut changed = update_result(client, &response)?;
                    if response["status"] == "ready" && browser.visible
                        // With several organizations the user checks the selected one, then closes the window.
                        && response["multiple_organizations"] != true {
                        browser.close()?;
                        *slot = None;
                        client.window_open.store(false, Ordering::SeqCst);
                        client.reopen_after.store(chrono::Utc::now().timestamp() + 2, Ordering::SeqCst);
                        changed = true;
                    }
                    Ok(changed)
                })();
                let changed = match outcome {
                    Ok(changed) => changed,
                    Err(message) => {
                        client.reopen_after.store(chrono::Utc::now().timestamp() + 300, Ordering::SeqCst);
                        let mut error = client.error.lock().unwrap();
                        let changed = error.as_ref() != Some(&message);
                        *error = Some(message);
                        changed
                    }
                };
                if changed { let _ = app.emit("changed", ()); }
            }
            std::thread::sleep(Duration::from_millis(3000 + 200 * index as u64));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connection_work_runs_off_the_calling_thread_and_returns_errors() {
        let caller = std::thread::current().id();
        let worker = tauri::async_runtime::block_on(off_ui(|| Ok(std::thread::current().id()))).unwrap();
        assert_ne!(caller, worker);
        assert_eq!(tauri::async_runtime::block_on(off_ui(|| Err::<(), _>("failure".into()))).unwrap_err(), "failure");
    }
    #[test]
    fn stale_or_signed_out_web_snapshots_are_not_presented_as_connected() {
        let directory = std::env::temp_dir().join(format!("earlybolt-web-snapshot-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let client = Client::new(directory.clone());
        *client.snapshot.lock().unwrap() = Some(json!({"checked_at":chrono::Utc::now().timestamp()}));
        assert!(client.snapshot().is_ok());
        assert!(client.status().checked_at.is_none());
        client.enabled.store(true, Ordering::SeqCst);
        assert!(client.status().checked_at.is_some());
        *client.error.lock().unwrap() = Some("Claude web login required".into());
        assert!(client.snapshot().is_err());
        *client.error.lock().unwrap() = None;
        *client.snapshot.lock().unwrap() = Some(json!({"checked_at":chrono::Utc::now().timestamp()-901}));
        assert!(client.snapshot().is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn accounts_keep_separate_profiles_and_the_first_keeps_its_original_folder() {
        let clients = Clients::new(Path::new("root"));
        assert!(clients.get("claude").directory.ends_with("claude-web"));
        assert!(clients.get("claude_b").directory.ends_with("claude-web-b"));
        clients.get("claude_b").enabled.store(true, Ordering::SeqCst);
        assert!(!clients.get("claude").enabled());
    }
    #[test]
    fn a_connection_remembers_its_browser_and_older_ones_stay_on_edge() {
        assert_ne!(profile_folder("chrome"), profile_folder("edge"));
        let directory = std::env::temp_dir().join(format!("earlybolt-browser-name-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        assert!(!Client::new(directory.clone()).enabled());
        for (marker, browser) in [("1", "edge"), ("edge", "edge"), ("chrome", "chrome")] {
            std::fs::write(directory.join("enabled"), marker).unwrap();
            let client = Client::new(directory.clone());
            assert!(client.enabled());
            assert_eq!(client.status().browser, browser);
        }
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn coupons_survive_a_reload_but_not_an_organization_change_or_a_finished_page() {
        let directory = std::env::temp_dir().join(format!("earlybolt-coupons-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let client = Client::new(directory.clone());
        let now = chrono::Utc::now().timestamp();
        let response = |org: &str, credits: Value, pending: bool| json!({"status":"ready","resets_pending":pending,
            "snapshot":{"checked_at":now,"organization":org,"five_hour":{"utilization":5,"resets_at":now+300},
                "model_limits":[{"display_name":"Fable","utilization":12,"resets_at":now+900}],"reset_credits":credits}});
        let count = || client.snapshot().unwrap()["reset_credits"]["available_count"].as_u64();
        update_result(&client, &response("Example", json!({"available_count":2,"credits":null}), false)).unwrap();
        assert_eq!(count(), Some(2));
        assert_eq!(client.snapshot().unwrap()["model_limits"][0]["display_name"], "Fable");
        update_result(&client, &response("Example", Value::Null, true)).unwrap();
        assert_eq!(count(), Some(2));
        update_result(&client, &response("Other", Value::Null, true)).unwrap();
        assert_eq!(count(), None);
        update_result(&client, &response("Other", json!({"available_count":1}), false)).unwrap();
        update_result(&client, &response("Other", Value::Null, false)).unwrap();
        assert_eq!(count(), None);
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn only_the_exact_https_usage_page_is_collected() {
        assert!(is_usage_page(&USAGE_URL.parse().unwrap()));
        for url in ["https://claude.ai/chat/123", "https://claude.ai.evil.test/settings/usage", "http://claude.ai/settings/usage"] {
            assert!(!is_usage_page(&url.parse().unwrap()));
        }
    }
    #[test]
    fn snapshot_copies_only_valid_usage_fields() {
        let now = chrono::Utc::now().timestamp();
        let clean = sanitize(&json!({"checked_at":now,"token":"DO-NOT-COPY","conversation":"PRIVATE",
            "five_hour":{"utilization":0,"resets_at":now+300,"cookie":"DO-NOT-COPY"},
            "seven_day":{"utilization":101,"resets_at":now+600}})).unwrap();
        assert_eq!(clean["five_hour"]["utilization"], 0.0);
        assert!(clean.get("seven_day").is_none());
        assert!(!clean.to_string().contains("DO-NOT-COPY"));
        assert!(!clean.to_string().contains("PRIVATE"));
        assert!(sanitize(&json!({"checked_at":now,"five_hour":{"utilization":null}})).is_err());
    }

    #[test]
    fn successful_recollection_clears_login_error_even_for_an_unchanged_snapshot() {
        let directory = std::env::temp_dir().join(format!("earlybolt-reconnect-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let client = Client::new(directory.clone());
        let now = chrono::Utc::now().timestamp();
        let response = json!({"status":"ready","snapshot":{"checked_at":now,"five_hour":{"utilization":5,"resets_at":now+300}}});
        update_result(&client, &response).unwrap();
        *client.error.lock().unwrap() = Some("Claude web login required".into());
        assert!(update_result(&client, &response).unwrap());
        assert!(client.snapshot().is_ok());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
