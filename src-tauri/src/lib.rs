mod platform;
mod tools;
mod codex_account;
mod reset_credits;
mod claude_usage;
mod claude_query;
mod claude_web;
#[cfg(windows)]
mod claude_browser;
mod popup_position;

use chrono::{DateTime, Duration as CDuration, Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_notification::NotificationExt as _;
use tauri_plugin_opener::OpenerExt as _;
use tauri_plugin_positioner::{Position, WindowExt as _};

/// A window starts at the moment of the ping, so ping again 2 minutes after the previous window ends
/// (06:00 → 11:02 → 16:04 → 21:06). The margin avoids pinging just before a reset.
const GAP: u32 = 5 * 60 + 2;
const CALL_TIMEOUT: Duration = Duration::from_secs(180);
const PANEL_WIDTH: f64 = 400.0;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    /// Always-on machine (Mac mini, desktop)
    Mini,
    /// Laptop (MacBook, Windows laptop)
    Laptop,
}

#[derive(Serialize, Deserialize, Clone)]
struct ToolResult {
    ok: bool,
    at: i64,
    message: String,
}

/// Outcome of the latest ping round, shown as "✓ 4/4 succeeded"
#[derive(Serialize, Deserialize, Clone)]
struct RunSummary {
    at: i64,
    ok: usize,
    total: usize,
    failed: Vec<String>,
    #[serde(default)]
    origin: Option<RunOrigin>,
    #[serde(default)]
    scheduled_for: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum RunOrigin { Scheduled, Manual, CommandLine }

#[derive(Serialize, Clone)]
struct Progress {
    done: usize,
    total: usize,
    current: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    enabled: bool,
    mode: Mode,
    /// "en" or "ko"
    lang: String,
    /// Minutes after midnight
    work_start: u32,
    first_ping: u32,
    pings_per_day: u32,
    tools_on: HashMap<String, bool>,
    quota_widget: bool,
    widget_pinned: bool,
    widget_compact: bool,
    /// Smallest view: numbers only. widget_compact keeps the view to return to.
    widget_mini: bool,
    /// Browser for the Claude web sign-in window: "chrome" or "edge"
    web_browser: String,
    show_time_in_tray: bool,
    wake_enabled: bool,
    /// Latest slot already handled, so a slot never fires twice
    last_slot: i64,
    results: HashMap<String, ToolResult>,
    last_run: Option<RunSummary>,
    first_run_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: true,
            mode: Mode::Mini,
            lang: "en".into(),
            work_start: 9 * 60,
            first_ping: 6 * 60,
            pings_per_day: 4,
            tools_on: HashMap::new(),
            quota_widget: false,
            widget_pinned: false,
            widget_compact: false,
            widget_mini: false,
            web_browser: "chrome".into(),
            show_time_in_tray: false,
            wake_enabled: false,
            last_slot: Local::now().timestamp(),
            results: HashMap::new(),
            last_run: None,
            first_run_done: false,
        }
    }
}

#[derive(Serialize, Clone, Default)]
struct ToolStatus {
    #[serde(skip)]
    account_generation: u64,
    installed: Option<bool>,
    /// None: no reliable way to check (Antigravity)
    logged_in: Option<bool>,
    /// "installing" | "signing_in" | "awaiting_code" | "verifying"
    busy: Option<String>,
    /// Antigravity sign-in: when the CLI stops waiting for the code (unix seconds), and the URL to reopen
    code_deadline: Option<i64>,
    sign_in_url: Option<String>,
}

/// Quotas are derived only from the providers' actual usage values.
/// If unavailable, percentage stays null rather than showing an estimate.
#[derive(Serialize, Clone)]
struct QuotaWindow {
    remaining_percent: u32,
    resets_at: Option<i64>,
}

/// A weekly limit for one model (Fable on premium seats)
#[derive(Serialize, Clone)]
struct ModelLimit {
    name: String,
    remaining_percent: u32,
    resets_at: Option<i64>,
}

#[derive(Serialize, Clone, Default)]
struct QuotaStatus {
    five_hour: Option<QuotaWindow>,
    weekly: Option<QuotaWindow>,
    checked_at: Option<i64>,
    error: Option<String>,
    refresh_error: Option<String>,
    account_email: Option<String>,
    account_plan: Option<String>,
    account_organization: Option<String>,
    /// Both Claude rows show the same account, so the figures are not independent
    same_account: bool,
    model_limits: Vec<ModelLimit>,
    reset_credits: Option<reset_credits::Summary>,
    source: Option<String>,
}

fn parse_quota(response: &serde_json::Value) -> Result<QuotaStatus, String> {
    let result = response.get("result").ok_or("No quota response")?;
    let bucket = result.get("rateLimitsByLimitId")
        .and_then(|v| v.get("codex"))
        .filter(|v| v.is_object())
        .or_else(|| result.get("rateLimits"))
        .ok_or("No Codex rate-limit bucket")?;
    let mut status = QuotaStatus {
        checked_at: Some(Local::now().timestamp()),
        account_email: response["earlyboltAccount"]["email"].as_str().map(String::from),
        account_plan: response["earlyboltAccount"]["plan_type"].as_str().map(String::from),
        reset_credits: reset_credits::Summary::codex(&result["rateLimitResetCredits"]),
        ..Default::default()
    };
    for key in ["primary", "secondary"] {
        let Some(w) = bucket.get(key) else { continue };
        let Some(window_mins) = w.get("windowDurationMins").and_then(|v| v.as_u64()) else { continue };
        let Some(used) = w.get("usedPercent").and_then(|v| v.as_f64()) else { continue };
        if !used.is_finite() { continue; }
        let item = QuotaWindow {
            remaining_percent: (100.0 - used).clamp(0.0, 100.0).round() as u32,
            resets_at: w.get("resetsAt").and_then(|v| v.as_i64()),
        };
        match window_mins {
            300 => status.five_hour = Some(item),
            10080 => status.weekly = Some(item),
            _ => {} // Do not mislabel a monthly/15-minute window as 5-hour/weekly.
        }
    }
    if status.five_hour.is_none() && status.weekly.is_none() {
        return Err("Codex did not provide a 5-hour or weekly window".into());
    }
    Ok(status)
}

fn parse_claude_quota(response: &serde_json::Value) -> Result<QuotaStatus, String> {
    let checked_at = response.get("checked_at").and_then(|v| v.as_i64())
        .ok_or("Claude usage connection required")?;
    let now = Local::now().timestamp();
    if checked_at <= 0 || checked_at > now + 60 {
        return Err("Claude usage snapshot timestamp is invalid".into());
    }
    let window = |key: &str| -> Option<QuotaWindow> {
        let w = response.get(key)?;
        let used = w.get("utilization")?.as_f64()?;
        if !used.is_finite() || !(0.0..=100.0).contains(&used) { return None; }
        let resets_at = w.get("resets_at").and_then(|v| {
            v.as_i64().or_else(|| v.as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|date| date.timestamp()))
        });
        if resets_at.is_none() && now - checked_at > 3600 { return None; }
        if resets_at.is_some_and(|reset| reset <= now) { return None; }
        Some(QuotaWindow { remaining_percent: (100.0 - used).clamp(0.0, 100.0).round() as u32, resets_at })
    };
    let model_limits = claude_usage::model_limits(&response["model_limits"]).iter().filter_map(|row| {
        let resets_at = row["resets_at"].as_i64();
        if resets_at.is_none() && now - checked_at > 3600 { return None; }
        if resets_at.is_some_and(|reset| reset <= now) { return None; }
        Some(ModelLimit {
            name: row["display_name"].as_str()?.into(),
            remaining_percent: (100.0 - row["utilization"].as_f64()?).clamp(0.0, 100.0).round() as u32,
            resets_at,
        })
    }).collect();
    let status = QuotaStatus {
        five_hour: window("five_hour"), weekly: window("seven_day"), model_limits,
        account_organization: response["organization"].as_str().map(String::from),
        checked_at: Some(checked_at), reset_credits: reset_credits::Summary::claude(&response["reset_credits"]),
        source: response["source"].as_str().map(String::from),
        refresh_error: response["refresh_error"].as_str().map(String::from), ..Default::default()
    };
    if status.five_hour.is_none() && status.weekly.is_none() {
        return Err("Claude did not provide subscription usage windows".into());
    }
    Ok(status)
}

#[cfg(test)]
mod quota_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_bucket_takes_priority_and_maps_windows_by_duration() {
        let status = parse_quota(&json!({"result": {
            "rateLimits": {"primary": {"usedPercent": 99, "windowDurationMins": 300}},
            "rateLimitsByLimitId": {"codex": {
                "primary": {"usedPercent": 69, "windowDurationMins": 10080, "resetsAt": 1793266200i64},
                "secondary": {"usedPercent": 28, "windowDurationMins": 300, "resetsAt": 1792846200i64}
            }}
        }})).unwrap();
        let five = status.five_hour.unwrap();
        assert_eq!(five.remaining_percent, 72);
        assert_eq!(five.resets_at, Some(1792846200));
        assert_eq!(status.weekly.unwrap().remaining_percent, 31);
    }

    #[test]
    fn null_bucket_falls_back_to_legacy_rate_limits() {
        let status = parse_quota(&json!({"result": {
            "rateLimitsByLimitId": {"codex": null},
            "rateLimits": {"primary": {"usedPercent": 12.4, "windowDurationMins": 300}}
        }})).unwrap();
        let five = status.five_hour.unwrap();
        assert_eq!(five.remaining_percent, 88);
        assert_eq!(five.resets_at, None);
        assert!(status.weekly.is_none());
    }

    #[test]
    fn percentages_are_clamped_to_valid_bounds() {
        let status = parse_quota(&json!({"result": {"rateLimits": {
            "primary": {"usedPercent": 120, "windowDurationMins": 300},
            "secondary": {"usedPercent": -5, "windowDurationMins": 10080}
        }}})).unwrap();
        assert_eq!(status.five_hour.unwrap().remaining_percent, 0);
        assert_eq!(status.weekly.unwrap().remaining_percent, 100);
    }

    #[test]
    fn missing_usage_and_unknown_windows_are_not_guessed() {
        for bucket in [json!(null), json!({}),
            json!({"primary": {"usedPercent": null, "windowDurationMins": 300}}),
            json!({"primary": {"usedPercent": 25, "windowDurationMins": 15}})
        ] {
            assert!(parse_quota(&json!({"result": {"rateLimits": bucket}})).is_err());
        }
        assert!(parse_quota(&json!({"error": {"message": "not logged in"}})).is_err());
    }

    #[test]
    fn existing_settings_load_with_widget_disabled() {
        let settings: Settings = serde_json::from_value(json!({"lang": "ko"})).unwrap();
        assert!(!settings.quota_widget);
        assert!(!settings.widget_pinned);
        assert!(!settings.widget_compact);
        assert!(!settings.widget_mini);
        assert_eq!(settings.web_browser, "chrome");
        assert_eq!(settings.lang, "ko");
    }

    #[test]
    fn minimal_widget_preference_survives_settings_round_trip() {
        let settings: Settings = serde_json::from_value(json!({"widget_compact":true})).unwrap();
        assert!(settings.widget_compact);
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(restored.widget_compact);
        assert_eq!(restored.first_ping, settings.first_ping);
    }

    #[test]
    fn model_limits_expire_with_their_own_reset_and_show_remaining_percent() {
        let now = Local::now().timestamp();
        let status = parse_claude_quota(&json!({"checked_at":now, "organization":"Example",
            "five_hour":{"utilization":10,"resets_at":now+300},
            "model_limits":[{"display_name":"Fable","utilization":62.4,"resets_at":now+900},
                {"display_name":"Old","utilization":5,"resets_at":now-1}]})).unwrap();
        assert_eq!(status.model_limits.len(), 1);
        assert_eq!(status.model_limits[0].name, "Fable");
        assert_eq!(status.model_limits[0].remaining_percent, 38);
        assert_eq!(status.account_organization.as_deref(), Some("Example"));
    }

    #[test]
    fn one_email_with_a_personal_plan_and_a_company_seat_is_two_accounts() {
        let account = |organization: Option<&str>| QuotaStatus { source: Some("claude_cli".into()),
            account_email: Some("me@example.com".into()), account_organization: organization.map(String::from), ..Default::default() };
        assert!(same_claude_account(&account(Some("Example")), &account(Some("Example"))));
        assert!(!same_claude_account(&account(Some("Personal")), &account(Some("Example"))));
        assert!(!same_claude_account(&account(None), &account(None)));
    }

    #[test]
    fn claude_snapshot_keeps_unexpired_windows_and_rejects_invalid_values() {
        let now = Local::now().timestamp();
        let data = json!({"checked_at": now,
            "five_hour": {"utilization": 23.5, "resets_at": now + 3600},
            "seven_day": {"utilization": 61, "resets_at": now + 86400}
        });
        let status = parse_claude_quota(&data).unwrap();
        assert_eq!(status.five_hour.unwrap().remaining_percent, 77);
        assert_eq!(status.weekly.unwrap().remaining_percent, 39);
        assert_eq!(status.checked_at, Some(now));
        let mut old = data.clone();
        old["checked_at"] = json!(now - 3601);
        assert_eq!(parse_claude_quota(&old).unwrap().five_hour.unwrap().remaining_percent, 77);
        old["five_hour"]["resets_at"] = json!(null);
        assert!(parse_claude_quota(&old).unwrap().five_hour.is_none());
        let mut expired = data;
        expired["five_hour"]["resets_at"] = json!(now - 1);
        assert!(parse_claude_quota(&expired).unwrap().five_hour.is_none());
        assert!(parse_claude_quota(&json!({"checked_at": now, "five_hour": {"utilization": null}})).is_err());
    }
}

fn read_claude_limits(app: &AppHandle, id: &str) -> Result<serde_json::Value, String> {
    let (webs, clis) = (app.state::<claude_web::Clients>(), app.state::<claude_usage::Clients>());
    let (web, cli) = (webs.get(id), clis.get(id));
    if web.enabled() {
        match web.snapshot().and_then(|data| parse_claude_quota(&data).map(|_| data)) {
            Ok(data) => return Ok(data),
            Err(error) => {
                return cli.snapshot().and_then(|data| {
                    parse_claude_quota(&data).map_err(|_| error.clone())?;
                    Ok(data)
                }).map_err(|_| error);
            }
        }
    }
    cli.snapshot()
}

/// Usage of one Claude account together with the account it belongs to.
fn claude_quota(app: &AppHandle, core: &Core, id: &str) -> QuotaStatus {
    let mut quota = read_claude_limits(app, id).and_then(|data| parse_claude_quota(&data))
        .unwrap_or_else(|error| QuotaStatus { error: Some(error), ..Default::default() });
    // The web connection can be signed in differently, so never label its figures with the CLI login.
    if quota.source.as_deref() != Some("claude_web") {
        if let Some(account) = core.claude_accounts.lock().unwrap().get(id).cloned() {
            quota.account_email = account.email;
            quota.account_plan = account.plan;
            quota.account_organization = account.organization;
        }
    }
    quota
}

/// The same person can hold a personal plan and a company seat under one email,
/// so only an identical email and organization count as the same account.
fn same_claude_account(a: &QuotaStatus, b: &QuotaStatus) -> bool {
    a.source == b.source && a.account_email == b.account_email && a.account_organization == b.account_organization
        && a.account_organization.is_some()
}

fn refresh_quotas(app: AppHandle, core: Arc<Core>, force: bool) {
    if !cfg!(windows) { return; }
    let now = Local::now().timestamp();
    let reset_due = claude_usage::IDS.iter().any(|id| !app.state::<claude_web::Clients>().get(id).enabled()
        && app.state::<claude_usage::Clients>().get(id).reset_due(now));
    if !force && !reset_due && now - core.quota_last_refresh.load(Ordering::SeqCst) < 300 { return; }
    if core.quota_refreshing.swap(true, Ordering::SeqCst) { return; }
    core.quota_refresh_after_ping.store(false, Ordering::SeqCst);
    if force { for id in claude_usage::IDS { claude_web::refresh(&app, id); } }
    core.quota_last_refresh.store(now, Ordering::SeqCst);
    thread::spawn(move || {
        let path = platform::user_path();
        for id in ["claude", "claude_b", "codex", "codex_b"] {
            let generation = {
                let statuses = core.status.lock().unwrap();
                let status = statuses.get(id);
                if status.is_some_and(|s| s.busy.as_deref() == Some("signing_in")) { continue; }
                status.map_or(0, |s| s.account_generation)
            };
            if claude_usage::is_claude(id) {
                let webs = app.state::<claude_web::Clients>();
                let web = webs.get(id);
                // Do not start the CLI for a company account that was never connected.
                let signed_out = id == "claude_b" && core.status.lock().unwrap().get(id).and_then(|s| s.logged_in) != Some(true);
                if !signed_out && (!web.enabled() || web.snapshot().and_then(|value| parse_claude_quota(&value)).is_err()) {
                    app.state::<claude_usage::Clients>().get(id).refresh(&path, &core.log_dir);
                }
                let quota = claude_quota(&app, &core, id);
                core.quotas.lock().unwrap().insert(id.into(), quota);
                let _ = app.emit("changed", ());
                continue;
            }
            let result = {
                platform::read_codex_limits(id, &path, &core.log_dir, Duration::from_secs(18)).and_then(|data| parse_quota(&data))
            };
            let mut quota = match result {
                Ok(status) => status,
                Err(e) => QuotaStatus {
                    checked_at: Some(Local::now().timestamp()), error: Some(e), ..Default::default()
                },
            };
            if let Some(account) = codex_account::Profile::at(&platform::home(), id).ok().and_then(|p| p.saved()) {
                quota.account_email = Some(account.email);
                quota.account_plan = account.plan_type;
            }
            // A login may have begun while the request was running. Do not restore old data.
            let mut status = core.status.lock().unwrap();
            let entry = status.entry(id.into()).or_default();
            if entry.busy.as_deref() == Some("signing_in") || entry.account_generation != generation { continue; }
            if quota.error.as_deref().is_some_and(|e| e.starts_with("CODEX_")) {
                entry.logged_in = Some(false);
            } else if quota.error.is_none() {
                entry.logged_in = Some(true);
            }
            core.quotas.lock().unwrap().insert(id.into(), quota);
            drop(status);
            let _ = app.emit("changed", ());
        }
        core.quota_refreshing.store(false, Ordering::SeqCst);
        let _ = app.emit("changed", ());
        if core.quota_refresh_after_ping.swap(false, Ordering::SeqCst) {
            refresh_quotas(app, core, true);
        }
    });
}

fn apply_widget_visibility(app: &AppHandle, core: &Arc<Core>, show: bool) {
    {
        let mut settings = core.settings.lock().unwrap();
        settings.quota_widget = show;
        core.save(&settings);
    }
    if let Some(window) = app.get_webview_window("quota_widget") {
        if show {
            let opening = !window.is_visible().unwrap_or(false);
            if !core.settings.lock().unwrap().widget_pinned { place_panel(&window); }
            else { constrain_popup(&window); }
            let _ = window.show();
            let _ = window.set_focus();
            if opening {
                refresh_quotas(app.clone(), core.clone(), true);
                let _ = window.emit("widget-opened", ());
            }
        } else {
            let _ = window.hide();
        }
    }
    let _ = app.emit("changed", ());
}

fn toggle_widget(app: &AppHandle) {
    let core = app.state::<Arc<Core>>().inner().clone();
    let visible = app.get_webview_window("quota_widget").is_some_and(|w| w.is_visible().unwrap_or(false));
    if !visible && Local::now().timestamp_millis() - core.widget_hidden_at.load(Ordering::SeqCst) < 300 { return; }
    apply_widget_visibility(app, &core, !visible);
}

struct Core {
    settings: Mutex<Settings>,
    status: Mutex<HashMap<String, ToolStatus>>,
    quotas: Mutex<HashMap<String, QuotaStatus>>,
    claude_accounts: Mutex<HashMap<String, claude_usage::Account>>,
    quota_refreshing: AtomicBool,
    quota_refresh_after_ping: AtomicBool,
    quota_last_refresh: AtomicI64,
    widget_hotkey: AtomicBool,
    widget_hidden_at: AtomicI64,
    widget_dragging: AtomicBool,
    running: AtomicBool,
    progress: Mutex<Option<Progress>>,
    /// When the panel was hidden by losing focus (ms); keeps that same tray click from reopening it
    hidden_at: AtomicI64,
    config_file: PathBuf,
    log_dir: PathBuf,
    mini_awake: Mutex<Option<platform::Awake>>,
    wake_message: Mutex<String>,
    /// stdin of `agy` while it waits for the pasted authorization code
    agy_stdin: Mutex<Option<std::process::ChildStdin>>,
}

impl Core {
    fn ko(&self) -> bool {
        self.settings.lock().unwrap().lang == "ko"
    }

    fn t(&self, en: &str, ko: &str) -> String {
        if self.ko() { ko.into() } else { en.into() }
    }

    fn save(&self, s: &Settings) {
        if let Some(dir) = self.config_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.config_file, serde_json::to_vec_pretty(s).unwrap_or_default());
    }

    fn log(&self, line: &str) {
        let _ = std::fs::create_dir_all(&self.log_dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.log_dir.join("ping.log")) {
            let _ = writeln!(f, "{}  {line}", Local::now().format("%Y-%m-%d %H:%M:%S"));
        }
    }

    /// Always-on mode: block system sleep while enabled
    fn apply_power(&self) {
        let want = {
            let s = self.settings.lock().unwrap();
            s.enabled && s.mode == Mode::Mini
        };
        // On Windows the scheduler thread applies this every tick (it is per-thread there)
        if cfg!(not(windows)) {
            let mut a = self.mini_awake.lock().unwrap();
            if want && a.is_none() {
                *a = Some(platform::Awake::hold());
            } else if !want {
                *a = None;
            }
        }
    }
}

// MARK: Schedule

fn schedule(s: &Settings) -> Vec<u32> {
    (0..s.pings_per_day.clamp(1, 4)).map(|k| (s.first_ping + k * GAP) % 1440).collect()
}

fn at(day_offset: i64, minutes: u32) -> DateTime<Local> {
    let day = Local::now().date_naive() + CDuration::days(day_offset);
    let naive = day.and_hms_opt(minutes / 60, minutes % 60, 0).unwrap();
    // A time skipped by daylight saving moves one hour later
    Local.from_local_datetime(&naive).earliest()
        .unwrap_or_else(|| Local.from_local_datetime(&(naive + CDuration::hours(1))).earliest().unwrap())
}

fn slots(s: &Settings, offsets: &[i64]) -> Vec<DateTime<Local>> {
    offsets.iter().flat_map(|&o| schedule(s).into_iter().map(move |m| at(o, m))).collect()
}

fn next_slot(s: &Settings) -> Option<DateTime<Local>> {
    let now = Local::now();
    slots(s, &[0, 1]).into_iter().filter(|d| *d > now).min()
}

fn recent_slot(s: &Settings) -> Option<DateTime<Local>> {
    let now = Local::now();
    slots(s, &[-1, 0]).into_iter().filter(|d| *d <= now).max()
}

/// Laptop wake times: 1 minute before each ping
fn wake_times(s: &Settings) -> Vec<u32> {
    schedule(s).iter().map(|m| (m + 1439) % 1440).collect()
}

// MARK: Pinging

fn tick(app: &AppHandle, core: &Arc<Core>) {
    #[cfg(windows)]
    {
        let s = core.settings.lock().unwrap();
        platform::set_thread_awake(s.enabled && s.mode == Mode::Mini);
    }
    let fire = {
        let mut s = core.settings.lock().unwrap();
        let now = Local::now();
        match recent_slot(&s) {
            // Skip slots more than 10 minutes old: opening a window at a random later time would shift the day
            Some(slot) if slot_is_due(s.enabled, core.running.load(Ordering::SeqCst), s.last_slot, slot.timestamp(), now.timestamp()) => {
                s.last_slot = slot.timestamp();
                core.save(&s);
                Some(slot)
            }
            _ => None,
        }
    };
    if let Some(slot) = fire {
        run_all(app, core, RunOrigin::Scheduled, Some(slot.timestamp()));
    }
    update_tray(app, core);
}

fn slot_is_due(enabled: bool, running: bool, last_slot: i64, slot: i64, now: i64) -> bool {
    enabled && !running && slot > last_slot && (0..600).contains(&(now - slot))
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    #[test]
    fn default_schedule_keeps_all_four_cli_calls_and_the_ten_minute_grace() {
        let settings = Settings::default();
        assert_eq!(schedule(&settings), vec![360, 662, 964, 1266]);
        let slot = 1_792_800_000;
        assert!(slot_is_due(true, false, slot - 1, slot, slot));
        assert!(slot_is_due(true, false, slot - 1, slot, slot + 13));
        assert!(slot_is_due(true, false, slot - 1, slot, slot + 599));
        assert!(!slot_is_due(true, false, slot - 1, slot, slot + 600));
        assert!(!slot_is_due(true, false, slot - 1, slot, slot - 1));
    }

    #[test]
    fn disabled_busy_and_completed_slots_never_run_twice() {
        let slot = 1_792_800_000;
        assert!(!slot_is_due(false, false, slot - 1, slot, slot + 13));
        assert!(!slot_is_due(true, true, slot - 1, slot, slot + 13));
        assert!(!slot_is_due(true, false, slot, slot, slot + 13));
        assert!(!slot_is_due(true, false, slot + 1, slot, slot + 13));
    }

    #[test]
    fn previous_run_history_loads_without_guessing_how_it_was_started() {
        let prior: RunSummary = serde_json::from_str(r#"{"at":123,"ok":3,"total":3,"failed":[]}"#).unwrap();
        assert_eq!(prior.origin, None);
        assert_eq!(prior.scheduled_for, None);
        let new = RunSummary {origin: Some(RunOrigin::Scheduled), scheduled_for: Some(120), ..prior};
        let saved = serde_json::to_value(new).unwrap();
        assert_eq!(saved["origin"], "scheduled");
        assert_eq!(saved["scheduled_for"], 120);
    }
}

fn check_tools(core: &Core, path: &str) {
    let home = platform::home();
    for t in tools::all() {
        let installed = platform::find_exe(tools::binary(t.id), path).is_some();
        let mut logged_in = if !installed {
            Some(false)
        } else {
            match t.id {
                "claude" | "claude_b" => {
                    let (_, out) = platform::run_tool_for_id(&["claude".into(), "auth".into(), "status".into(), "--json".into()],
                                                      path, &core.log_dir, Duration::from_secs(20), t.id);
                    let account = serde_json::from_str::<serde_json::Value>(&out).ok()
                        .and_then(|value| claude_usage::Account::parse(&value));
                    let signed = account.is_some();
                    {
                        let mut accounts = core.claude_accounts.lock().unwrap();
                        match account {
                            Some(account) => { accounts.insert(t.id.into(), account); }
                            None => { accounts.remove(t.id); }
                        }
                    }
                    // Reuse an existing CLI sign-in without opening another login flow.
                    if t.id == "claude" && signed && !claude_usage::connection_status(t.id).configured() {
                        let _ = claude_usage::install(&claude_usage::config_dir());
                    }
                    Some(signed)
                }
                "codex" | "codex_b" => Some(platform::run_tool_for_id(
                    &["codex".into(), "login".into(), "status".into()],
                    path, &core.log_dir, Duration::from_secs(20), t.id).0),
                "grok" => Some(home.join(".grok").join("auth.json").exists()),
                // The token file is where macOS/Linux keep it; elsewhere fall back to the last ping result
                "agy" => {
                    let token = home.join(".gemini").join("antigravity-cli").join("antigravity-oauth-token");
                    let pinged_ok = core.settings.lock().unwrap().results.get("agy").map(|r| r.ok);
                    Some(token.exists() || pinged_ok == Some(true))
                }
                _ => None,
            }
        };
        if matches!(t.id, "codex" | "codex_b") && core.quotas.lock().unwrap().get(t.id)
            .and_then(|q| q.error.as_deref()).is_some_and(|e| e.starts_with("CODEX_")) {
            logged_in = Some(false);
        }
        let mut st = core.status.lock().unwrap();
        let e = st.entry(t.id.into()).or_default();
        e.installed = Some(installed);
        e.logged_in = logged_in;
    }
}

fn run_all(app: &AppHandle, core: &Arc<Core>, origin: RunOrigin, scheduled_for: Option<i64>) {
    if core.running.swap(true, Ordering::SeqCst) {
        return;
    }
    let _awake = platform::Awake::hold();
    let path = platform::user_path();
    let trigger = match (origin, scheduled_for.and_then(|at| Local.timestamp_opt(at, 0).single())) {
        (RunOrigin::Scheduled, Some(slot)) => format!("scheduled {}", slot.format("%H:%M")),
        (RunOrigin::Scheduled, None) => "scheduled".into(),
        (RunOrigin::Manual, _) => "manual".into(),
        (RunOrigin::CommandLine, _) => "command line".into(),
    };
    core.log(&format!("── {trigger}"));

    let on = core.settings.lock().unwrap().tools_on.clone();
    let targets: Vec<_> = tools::all().into_iter()
        .filter(|t| on.get(t.id).copied().unwrap_or(tools::on_by_default(t.id)) && platform::find_exe(tools::binary(t.id), &path).is_some()
            && !core.status.lock().unwrap().get(t.id).is_some_and(|s| s.busy.is_some()))
        .collect();
    let total = targets.len();
    let mut failed = Vec::new();

    for (i, t) in targets.iter().enumerate() {
        *core.progress.lock().unwrap() = Some(Progress { done: i, total, current: t.name.into() });
        update_tray(app, core);
        let _ = app.emit("changed", ());

        let start = std::time::Instant::now();
        let run = |cmds: &Vec<Vec<String>>| {
            let mut last = (true, String::new());
            for c in cmds {
                last = platform::run_tool_for_id(c, &path, &core.log_dir, CALL_TIMEOUT, t.id);
                if !last.0 {
                    break;
                }
            }
            last
        };
        let mut r = run(&t.light);
        if !r.0 {
            r = run(&t.plain);
        }
        // Keep the "ok" reply if present, otherwise the last line (usually the error)
        let lines: Vec<&str> = r.1.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let msg: String = lines.iter().rev().find(|l| l.eq_ignore_ascii_case("ok")).or(lines.last())
            .copied().unwrap_or("").chars().take(200).collect();
        core.log(&format!("{:<11} {}  {}s  {}", t.name, if r.0 { "OK  " } else { "FAIL" }, start.elapsed().as_secs(), msg));
        if !r.0 {
            failed.push(t.name.to_string());
        }
        let mut s = core.settings.lock().unwrap();
        s.results.insert(t.id.into(), ToolResult { ok: r.0, at: Local::now().timestamp(), message: msg });
        core.save(&s);
    }

    {
        let mut s = core.settings.lock().unwrap();
        s.last_run = Some(RunSummary { at: Local::now().timestamp(), ok: total - failed.len(), total, failed: failed.clone(),
            origin: Some(origin), scheduled_for });
        core.save(&s);
    }
    *core.progress.lock().unwrap() = None;
    check_tools(core, &path);
    core.running.store(false, Ordering::SeqCst);
    // A ping can finish while another refresh is in flight. Query again after it completes.
    core.quota_refresh_after_ping.store(true, Ordering::SeqCst);
    refresh_quotas(app.clone(), core.clone(), true);

    if !failed.is_empty() {
        let body = core.t(&format!("Ping failed: {} — check the sign-in", failed.join(", ")),
                          &format!("호출 실패: {} — 로그인 상태를 확인하세요", failed.join(", ")));
        let _ = app.notification().builder().title("Earlybolt").body(body).show();
    }
    update_tray(app, core);
    let _ = app.emit("changed", ());
}

// MARK: Tray

fn tray_icon(core: &Core) -> Image<'static> {
    let (enabled, failed) = {
        let s = core.settings.lock().unwrap();
        (s.enabled, s.last_run.as_ref().map(|r| !r.failed.is_empty()).unwrap_or(false))
    };
    // macOS: monochrome template for the menu bar / Windows: color icon for the taskbar
    let bytes: &[u8] = match (cfg!(target_os = "macos"), enabled, failed) {
        (true, false, _) => include_bytes!("../icons/tray-mac-off.png"),
        (true, true, true) => include_bytes!("../icons/tray-mac-warn.png"),
        (true, true, false) => include_bytes!("../icons/tray-mac-on.png"),
        (false, false, _) => include_bytes!("../icons/tray-win-off.png"),
        (false, true, true) => include_bytes!("../icons/tray-win-warn.png"),
        (false, true, false) => include_bytes!("../icons/tray-win-on.png"),
    };
    Image::from_bytes(bytes).expect("tray icon")
}

fn tray_menu(app: &AppHandle, core: &Core) -> tauri::Result<Menu<tauri::Wry>> {
    Menu::with_items(app, &[
        &MenuItem::with_id(app, "open", core.t("Open Earlybolt", "Earlybolt 열기"), true, None::<&str>)?,
        &MenuItem::with_id(app, "run", core.t("Ping now", "지금 호출"), true, None::<&str>)?,
        &MenuItem::with_id(app, "widget", core.t("AI quota widget", "AI 잔여량 위젯"), true, None::<&str>)?,
        &MenuItem::with_id(app, "guide", core.t("Guide", "설명"), true, None::<&str>)?,
        &MenuItem::with_id(app, "quit", core.t("Quit", "종료"), true, None::<&str>)?,
    ])
}

fn update_tray(app: &AppHandle, core: &Arc<Core>) {
    let Some(tray) = app.tray_by_id("main") else { return };
    let (enabled, show_time, next) = {
        let s = core.settings.lock().unwrap();
        (s.enabled, s.show_time_in_tray, next_slot(&s))
    };
    let progress = core.progress.lock().unwrap().clone();
    let next_txt = next.map(|d| d.format("%H:%M").to_string()).unwrap_or_default();
    let tip = if !enabled {
        core.t("Earlybolt · Off", "Earlybolt · 꺼짐")
    } else if let Some(p) = &progress {
        format!("Earlybolt · {}/{} {}", p.done + 1, p.total, p.current)
    } else {
        core.t(&format!("Earlybolt · Next ping {next_txt}"), &format!("Earlybolt · 다음 호출 {next_txt}"))
    };
    let _ = tray.set_icon(Some(tray_icon(core)));
    let _ = tray.set_icon_as_template(cfg!(target_os = "macos"));
    let _ = tray.set_tooltip(Some(&tip));
    #[cfg(target_os = "macos")]
    {
        let title = match (&progress, enabled && show_time) {
            (Some(p), _) => Some(format!("{}/{}", p.done + 1, p.total)),
            (None, true) => Some(next_txt),
            _ => None,
        };
        let _ = tray.set_title(title);
    }
    let _ = show_time;
}

fn place_panel(w: &tauri::WebviewWindow) {
    // TrayCenter anchors the window's bottom above the tray, rather than its top at the icon.
    let pos = Position::TrayCenter;
    // Before the first tray click the tray position is unknown; fall back to a screen corner
    if w.move_window(pos).is_err() {
        let _ = w.move_window(if cfg!(target_os = "macos") { Position::TopRight } else { Position::BottomRight });
    }
    constrain_popup(w);
}

fn constrain_popup(w: &tauri::WebviewWindow) {
    if !cfg!(windows) { return; }
    let Some(monitor) = w.current_monitor().ok().flatten()
        .or_else(|| w.primary_monitor().ok().flatten()) else { return };
    let (Ok(position), Ok(size)) = (w.outer_position(), w.outer_size()) else { return };
    let area = monitor.work_area();
    let inset = (12.0 * monitor.scale_factor()).ceil() as u32;
    let next = tauri::PhysicalPosition::new(
        popup_position::constrain_axis(position.x, size.width, area.position.x, area.size.width, inset),
        popup_position::constrain_axis(position.y, size.height, area.position.y, area.size.height, inset),
    );
    if next != position { let _ = w.set_position(next); }
}

fn toggle_panel(app: &AppHandle) {
    let Some(w) = app.get_webview_window("panel") else { return };
    let core = app.state::<Arc<Core>>();
    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
        return;
    }
    // If focus loss just hid it, this click was meant to close it
    if Local::now().timestamp_millis() - core.hidden_at.load(Ordering::SeqCst) < 300 {
        return;
    }
    place_panel(&w);
    let _ = w.show();
    let _ = w.set_focus();
    let _ = app.emit("panel-shown", ());
}

fn open_guide(app: &AppHandle) {
    // Menu bar apps are not activated by default, so the window could open behind others
    #[cfg(target_os = "macos")]
    let _ = app.show();
    if let Some(w) = app.get_webview_window("guide") {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let title = app.state::<Arc<Core>>().t("Earlybolt Guide", "Earlybolt 설명");
    let app = app.clone();
    // Never build a window on the caller's thread: from a command or a menu event WebView2 deadlocks
    // the UI thread on Windows, and then no Earlybolt window can be closed or moved any more.
    thread::spawn(move || {
        if let Ok(w) = WebviewWindowBuilder::new(&app, "guide", WebviewUrl::App("guide.html".into()))
            .title(title)
            .inner_size(640.0, 760.0)
            .center()
            .build()
        {
            let _ = w.set_focus();
        }
    });
}

// MARK: State for the UI

#[derive(Serialize)]
struct ToolDto {
    id: &'static str,
    name: &'static str,
    on: bool,
    installed: Option<bool>,
    logged_in: Option<bool>,
    busy: Option<String>,
    code_deadline: Option<i64>,
    sign_in_url: Option<String>,
    result: Option<ToolResult>,
}

#[derive(Serialize)]
struct StateDto {
    os: &'static str,
    lang: String,
    now: i64,
    enabled: bool,
    mode: Mode,
    work_start: u32,
    first_ping: u32,
    recommended_first: u32,
    pings_per_day: u32,
    schedule: Vec<u32>,
    next_slot: Option<i64>,
    current_window: Option<(i64, i64)>,
    running: bool,
    progress: Option<Progress>,
    last_run: Option<RunSummary>,
    show_time_in_tray: bool,
    wake_enabled: bool,
    wake_message: String,
    autostart: bool,
    tools: Vec<ToolDto>,
    quotas: HashMap<String, QuotaStatus>,
    quota_widget: bool,
    widget_pinned: bool,
    widget_compact: bool,
    widget_mini: bool,
    web_browser: String,
    widget_hotkey: bool,
    quota_refreshing: bool,
    claude_connection: HashMap<&'static str, claude_usage::ConnectionStatus>,
    claude_web: HashMap<&'static str, claude_web::Status>,
    version: String,
}

#[tauri::command]
fn get_state(app: AppHandle, core: State<Arc<Core>>) -> StateDto {
    if cfg!(windows) {
        let [mut personal, mut company] = claude_usage::IDS.map(|id| claude_quota(&app, &core, id));
        if same_claude_account(&personal, &company) {
            personal.same_account = true;
            company.same_account = true;
        }
        let mut quotas = core.quotas.lock().unwrap();
        quotas.insert("claude".into(), personal);
        quotas.insert("claude_b".into(), company);
    }
    let s = core.settings.lock().unwrap().clone();
    let st = core.status.lock().unwrap().clone();
    let now = Local::now();
    let current = recent_slot(&s).filter(|d| now < *d + CDuration::hours(5))
        .map(|d| (d.timestamp(), (d + CDuration::hours(5)).timestamp()));
    StateDto {
        os: if cfg!(windows) { "windows" } else { "macos" },
        lang: s.lang.clone(),
        now: now.timestamp(),
        enabled: s.enabled,
        mode: s.mode,
        work_start: s.work_start,
        first_ping: s.first_ping,
        recommended_first: (s.work_start + 1440 - 180) % 1440,
        pings_per_day: s.pings_per_day,
        schedule: schedule(&s),
        next_slot: next_slot(&s).map(|d| d.timestamp()),
        current_window: current,
        running: core.running.load(Ordering::SeqCst),
        progress: core.progress.lock().unwrap().clone(),
        last_run: s.last_run.clone(),
        show_time_in_tray: s.show_time_in_tray,
        wake_enabled: s.wake_enabled,
        wake_message: core.wake_message.lock().unwrap().clone(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        quotas: core.quotas.lock().unwrap().clone(),
        quota_widget: s.quota_widget,
        widget_pinned: s.widget_pinned,
        widget_compact: s.widget_compact,
        widget_mini: s.widget_mini,
        web_browser: s.web_browser.clone(),
        widget_hotkey: core.widget_hotkey.load(Ordering::SeqCst),
        quota_refreshing: core.quota_refreshing.load(Ordering::SeqCst),
        claude_connection: claude_usage::IDS.into_iter().map(|id| (id, claude_usage::connection_status(id))).collect(),
        claude_web: claude_usage::IDS.into_iter().map(|id| (id, app.state::<claude_web::Clients>().get(id).status())).collect(),
        tools: tools::all().into_iter().map(|t| {
            let ts = st.get(t.id).cloned().unwrap_or_default();
            ToolDto {
                id: t.id,
                name: t.name,
                on: s.tools_on.get(t.id).copied().unwrap_or(tools::on_by_default(t.id)),
                installed: ts.installed,
                logged_in: ts.logged_in,
                busy: ts.busy,
                code_deadline: ts.code_deadline,
                sign_in_url: ts.sign_in_url,
                result: s.results.get(t.id).cloned(),
            }
        }).collect(),
        version: app.package_info().version.to_string(),
    }
}

/// Merge only the fields the UI changed
#[tauri::command]
fn update_settings(app: AppHandle, core: State<Arc<Core>>, patch: serde_json::Value) {
    let core = core.inner().clone();
    let (schedule_changed, rewake, lang_changed) = {
        let mut s = core.settings.lock().unwrap();
        let before = (s.enabled, s.first_ping, s.pings_per_day);
        let lang_before = s.lang.clone();
        let mut v = serde_json::to_value(&*s).unwrap();
        if let (Some(obj), Some(p)) = (v.as_object_mut(), patch.as_object()) {
            for (k, val) in p {
                if k == "tools_on" {
                    if let (Some(dst), Some(src)) = (obj.get_mut(k).and_then(|x| x.as_object_mut()), val.as_object()) {
                        for (tk, tv) in src {
                            dst.insert(tk.clone(), tv.clone());
                        }
                    }
                } else if obj.contains_key(k) {
                    obj.insert(k.clone(), val.clone());
                }
            }
        }
        if let Ok(n) = serde_json::from_value::<Settings>(v) {
            *s = n;
        }
        let changed = before != (s.enabled, s.first_ping, s.pings_per_day);
        // After turning on or changing the schedule, start from the next slot rather than right now
        if changed {
            s.last_slot = Local::now().timestamp();
        }
        core.save(&s);
        (changed, cfg!(windows) && s.wake_enabled && s.mode == Mode::Laptop, lang_before != s.lang)
    };
    core.apply_power();
    // Windows can re-register wake tasks without admin rights, so keep them in sync automatically
    if schedule_changed && rewake {
        let times = wake_times(&core.settings.lock().unwrap());
        let msg = platform::set_wake(&times, true, core.ko()).unwrap_or_else(|e| e);
        *core.wake_message.lock().unwrap() = msg;
    }
    if lang_changed {
        if let (Some(tray), Ok(menu)) = (app.tray_by_id("main"), tray_menu(&app, &core)) {
            let _ = tray.set_menu(Some(menu));
        }
        if let Some(w) = app.get_webview_window("guide") {
            let _ = w.set_title(&core.t("Earlybolt Guide", "Earlybolt 설명"));
        }
        let _ = app.emit("changed", ());
    }
    update_tray(&app, &core);
}

#[tauri::command]
fn run_now(app: AppHandle, core: State<Arc<Core>>) {
    let core = core.inner().clone();
    thread::spawn(move || run_all(&app, &core, RunOrigin::Manual, None));
}

#[tauri::command]
fn refresh_tools(app: AppHandle, core: State<Arc<Core>>) {
    let core = core.inner().clone();
    thread::spawn(move || {
        check_tools(&core, &platform::user_path());
        let _ = app.emit("changed", ());
    });
}

fn set_busy(core: &Core, id: &str, busy: Option<&str>) {
    core.status.lock().unwrap().entry(id.into()).or_default().busy = busy.map(String::from);
}

#[tauri::command]
fn install_tool(app: AppHandle, core: State<Arc<Core>>, id: String) {
    let core = core.inner().clone();
    let Some(t) = tools::all().into_iter().find(|t| t.id == id) else { return };
    set_busy(&core, t.id, Some("installing"));
    let _ = app.emit("changed", ());
    thread::spawn(move || {
        let (ok, out) = platform::run_installer(t.install_sh, t.install_ps1, &platform::user_path());
        let tail: String = out.lines().rev().take(3).collect::<Vec<_>>().join(" / ");
        core.log(&format!("{:<11} install {}  {}", t.name, if ok { "done" } else { "FAILED" }, tail));
        set_busy(&core, t.id, None);
        check_tools(&core, &platform::user_path());
        if !ok {
            let body = core.t(&format!("Could not install {}. See the log.", t.name),
                              &format!("{} 설치에 실패했어요. 기록을 확인하세요.", t.name));
            let _ = app.notification().builder().title("Earlybolt").body(body).show();
        }
        let _ = app.emit("changed", ());
    });
}

#[tauri::command]
fn login_tool(app: AppHandle, core: State<Arc<Core>>, id: String) -> Result<(), String> {
    let core = core.inner().clone();
    let t = tools::all().into_iter().find(|t| t.id == id).ok_or("unknown tool")?;
    #[cfg(windows)]
    if matches!(t.id, "codex" | "codex_b") {
        if core.running.load(Ordering::SeqCst) { return Err(core.t("Wait for the current ping to finish", "호출이 끝난 뒤 계정을 연결하세요")); }
        {
            let mut statuses = core.status.lock().unwrap();
            let status = statuses.entry(id.clone()).or_default();
            if status.busy.is_some() { return Ok(()); }
            status.busy = Some("signing_in".into());
            status.account_generation += 1;
            core.quotas.lock().unwrap().remove(&id);
        }
        let child = match platform::open_codex_login_terminal(&id, &platform::user_path(), core.ko()) {
            Ok(child) => child,
            Err(error) => { set_busy(&core, &id, None); return Err(error); }
        };
        let _ = app.emit("changed", ());
        thread::spawn(move || {
            let result = platform::wait_codex_login(child, Duration::from_secs(300))
                .and_then(|_| platform::read_codex_account(&id, &platform::user_path(), &core.log_dir, Duration::from_secs(18), true));
            let success = result.is_ok();
            if let Err(error) = result {
                let account = codex_account::Profile::at(&platform::home(), &id).ok().and_then(|p| p.saved());
                core.quotas.lock().unwrap().insert(id.clone(), QuotaStatus {
                    error: Some(error), checked_at: Some(Local::now().timestamp()),
                    account_email: account.as_ref().map(|a| a.email.clone()),
                    account_plan: account.and_then(|a| a.plan_type), ..Default::default()
                });
            }
            {
                let mut statuses = core.status.lock().unwrap();
                let status = statuses.entry(id).or_default();
                status.busy = None;
                status.logged_in = Some(success);
            }
            core.quota_last_refresh.store(0, Ordering::SeqCst);
            if success { refresh_quotas(app.clone(), core.clone(), true); }
            let _ = app.emit("changed", ());
        });
        return Ok(());
    }
    // Windows has no `script` for a pseudo-terminal, so it uses the visible terminal like the others
    if t.id == "agy" && cfg!(not(windows)) {
        return agy_sign_in(app, core);
    }
    platform::open_login_terminal(t.id, t.login, &platform::user_path(), core.ko())?;
    if claude_usage::is_claude(t.id) { app.state::<claude_usage::Clients>().get(t.id).clear(); }
    set_busy(&core, t.id, Some("signing_in"));
    let _ = app.emit("changed", ());
    // Watch for the sign-in to complete for up to 5 minutes
    thread::spawn(move || {
        for _ in 0..60 {
            thread::sleep(Duration::from_secs(5));
            check_tools(&core, &platform::user_path());
            if core.status.lock().unwrap().get(t.id).and_then(|s| s.logged_in) == Some(true) {
                break;
            }
            let _ = app.emit("changed", ());
        }
        set_busy(&core, t.id, None);
        if t.id == "claude" && core.status.lock().unwrap().get(t.id).and_then(|s| s.logged_in) == Some(true) {
            let _ = claude_usage::install(&claude_usage::config_dir());
        }
        let _ = app.emit("changed", ());
        if claude_usage::is_claude(t.id) { refresh_quotas(app, core, true); }
    });
    Ok(())
}

/// Antigravity prints a Google sign-in URL instead of opening the browser, then waits ~60 s for the
/// browser to finish or for the authorization code to be pasted back. It only starts that flow on a
/// terminal (a piped stdin makes it fail at once), so on macOS run it under a pseudo-terminal via
/// `script`, open the URL for the user, and forward the code typed into the panel.
fn agy_sign_in(app: AppHandle, core: Arc<Core>) -> Result<(), String> {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let path = platform::user_path();
    let exe = platform::find_exe("agy", &path).ok_or("agy not found")?;
    let _ = std::fs::create_dir_all(&core.log_dir);
    let mut child = platform::command("/usr/bin/script")
        .arg("-q").arg("/dev/null").arg(exe).args(["-p", "ok"])
        .env("PATH", &path)
        .current_dir(&core.log_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    *core.agy_stdin.lock().unwrap() = child.stdin.take();
    set_busy(&core, "agy", Some("signing_in"));
    let _ = app.emit("changed", ());

    // Watch both streams for the sign-in URL
    for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                   child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>)].into_iter().flatten() {
        let (app, core) = (app.clone(), core.clone());
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let Some(i) = line.find("https://accounts.google.com") else { continue };
                // Terminal output: stop at whitespace or the next escape sequence
                let url: String = line[i..].chars().take_while(|c| !c.is_whitespace() && *c != '\x1b').collect();
                {
                    let mut st = core.status.lock().unwrap();
                    let e = st.entry("agy".into()).or_default();
                    e.busy = Some("awaiting_code".into());
                    e.code_deadline = Some(Local::now().timestamp() + 60);
                    e.sign_in_url = Some(url.clone());
                }
                let _ = app.opener().open_url(&url, None::<&str>);
                let _ = app.emit("changed", ());
            }
        });
    }

    // Wait for agy to finish (signed in, timed out or failed), with a hard stop after 3 minutes
    thread::spawn(move || {
        let start = std::time::Instant::now();
        let ok = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.success(),
                Ok(None) if start.elapsed() > Duration::from_secs(180) => {
                    let _ = child.kill();
                    break false;
                }
                Ok(None) => thread::sleep(Duration::from_millis(300)),
                Err(_) => break false,
            }
        };
        *core.agy_stdin.lock().unwrap() = None;
        {
            let mut st = core.status.lock().unwrap();
            let e = st.entry("agy".into()).or_default();
            e.busy = None;
            e.code_deadline = None;
            e.sign_in_url = None;
        }
        check_tools(&core, &platform::user_path());
        let signed_in = core.status.lock().unwrap().get("agy").and_then(|s| s.logged_in) == Some(true);
        core.log(&format!("Antigravity sign-in {}", if ok && signed_in { "done" } else { "FAILED" }));
        if !(ok && signed_in) {
            let body = core.t("Antigravity sign-in didn't finish. Try again and paste the code within 60 seconds.",
                              "Antigravity 로그인이 끝나지 않았어요. 다시 시도하고 60초 안에 코드를 붙여넣어 주세요.");
            let _ = app.notification().builder().title("Earlybolt").body(body).show();
        }
        let _ = app.emit("changed", ());
    });
    Ok(())
}

#[tauri::command]
fn reopen_sign_in(app: AppHandle, core: State<Arc<Core>>) {
    let url = core.status.lock().unwrap().get("agy").and_then(|s| s.sign_in_url.clone());
    if let Some(url) = url {
        let _ = app.opener().open_url(url, None::<&str>);
    }
}

/// The authorization code the user pasted from the browser (Antigravity sign-in)
#[tauri::command]
fn submit_code(app: AppHandle, core: State<Arc<Core>>, code: String) -> Result<(), String> {
    let code = code.trim();
    if code.is_empty() {
        return Err("empty code".into());
    }
    let mut stdin = core.agy_stdin.lock().unwrap();
    let pipe = stdin.as_mut().ok_or("sign-in is no longer waiting for a code")?;
    // A carriage return is Enter on a terminal (and is read as a newline in line mode)
    write!(pipe, "{code}\r").map_err(|e| e.to_string())?;
    let _ = pipe.flush();
    drop(stdin);
    set_busy(&core, "agy", Some("verifying"));
    let _ = app.emit("changed", ());
    Ok(())
}

#[tauri::command]
fn set_wake(core: State<Arc<Core>>, on: bool) -> String {
    let times = wake_times(&core.settings.lock().unwrap());
    let r = platform::set_wake(&times, on, core.ko());
    let msg = r.clone().unwrap_or_else(|e| e);
    if r.is_ok() {
        let mut s = core.settings.lock().unwrap();
        s.wake_enabled = on;
        core.save(&s);
    }
    *core.wake_message.lock().unwrap() = msg.clone();
    msg
}

#[tauri::command]
fn set_autostart(app: AppHandle, on: bool) {
    let a = app.autolaunch();
    let _ = if on { a.enable() } else { a.disable() };
}

#[tauri::command]
fn open_log(app: AppHandle, core: State<Arc<Core>>) {
    let file = core.log_dir.join("ping.log");
    if !file.exists() {
        core.log("log started");
    }
    let _ = app.opener().open_path(file.display().to_string(), None::<&str>);
}

#[tauri::command]
fn show_guide(app: AppHandle) {
    open_guide(&app);
}

/// The panel sizes itself to its content (Home and Settings differ in height)
#[tauri::command]
fn fit_panel(app: AppHandle, height: f64) {
    if let Some(w) = app.get_webview_window("panel") {
        // Taller content than the screen scrolls inside the panel
        let limit = w.current_monitor().ok().flatten().map(|monitor|
            monitor.work_area().size.height as f64 / monitor.scale_factor() - 24.0).unwrap_or(900.0).max(300.0);
        let _ = w.set_size(LogicalSize::new(PANEL_WIDTH, height.clamp(200.0, limit)));
        // On Windows the panel sits above the taskbar, so re-anchor it after the height changes
        if cfg!(windows) && w.is_visible().unwrap_or(false) {
            place_panel(&w);
        }
    }
}

#[tauri::command]
fn hide_panel(app: AppHandle) {
    if let Some(w) = app.get_webview_window("panel") {
        let _ = w.hide();
    }
}

#[tauri::command]
fn refresh_quota(app: AppHandle, core: State<Arc<Core>>) {
    refresh_quotas(app, core.inner().clone(), true);
}

#[tauri::command]
fn set_widget_visible(app: AppHandle, core: State<Arc<Core>>, show: bool) {
    apply_widget_visibility(&app, core.inner(), show);
}

#[tauri::command]
fn set_widget_pinned(app: AppHandle, core: State<Arc<Core>>, pinned: bool) {
    {
        let mut settings = core.settings.lock().unwrap();
        settings.widget_pinned = pinned;
        core.save(&settings);
    }
    if pinned { apply_widget_visibility(&app, core.inner(), true); }
    let _ = app.emit("changed", ());
}

#[tauri::command]
fn connect_claude_usage() -> Result<(), String> {
    claude_usage::install(&claude_usage::config_dir())
}

#[tauri::command]
async fn reuse_claude_connection(app: AppHandle, id: String) -> Result<(), String> {
    if !claude_usage::is_claude(&id) { return Err("Unknown Claude account".into()); }
    claude_web::off_ui(move || {
        // The status-line bridge belongs to the personal profile; the company one is queried directly.
        if id == "claude" { claude_usage::install(&claude_usage::config_dir())?; }
        claude_web::use_cli(&app, &id)?;
        let core = app.state::<Arc<Core>>().inner().clone();
        refresh_quotas(app.clone(), core, true);
        let _ = app.emit("changed", ());
        Ok(())
    }).await
}

#[tauri::command]
async fn connect_claude_web(app: AppHandle, id: String) -> Result<(), String> {
    if !claude_usage::is_claude(&id) { return Err("Unknown Claude account".into()); }
    let browser = app.state::<Arc<Core>>().settings.lock().unwrap().web_browser.clone();
    claude_web::off_ui(move || claude_web::connect(&app, &id, &browser)).await
}

#[tauri::command]
async fn close_claude_web(app: AppHandle, id: String) -> Result<(), String> {
    if !claude_usage::is_claude(&id) { return Err("Unknown Claude account".into()); }
    claude_web::off_ui(move || claude_web::close(&app, &id)).await
}

#[tauri::command]
fn fit_quota_widget(app: AppHandle, height: f64, width: f64) {
    if !height.is_finite() || !width.is_finite() { return; }
    if let Some(window) = app.get_webview_window("quota_widget") {
        let limit = window.current_monitor().ok().flatten().map(|monitor|
            (monitor.work_area().size.height as f64 / monitor.scale_factor() - 24.0).max(300.0)).unwrap_or(720.0);
        let (width, height) = (width.clamp(180.0, 416.0), height.clamp(120.0, limit));
        let _ = window.set_size(LogicalSize::new(width, height));
        // Windows can add room for a title bar that this window does not have. Ask again without it,
        // because an empty strip is obvious in the smallest view.
        if let (Ok(actual), Ok(scale)) = (window.inner_size(), window.scale_factor()) {
            let extra = f64::from(actual.height) / scale - height;
            if extra > 2.0 && extra < 60.0 { let _ = window.set_size(LogicalSize::new(width, height - extra)); }
        }
        constrain_popup(&window);
    }
}

#[tauri::command]
fn open_claude_usage(app: AppHandle) -> Result<(), String> {
    app.opener().open_url("https://claude.ai/settings/usage", None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_home(app: AppHandle) {
    open_panel_view(&app, "home");
}

#[tauri::command]
fn open_settings(app: AppHandle) {
    open_panel_view(&app, "settings");
}

fn open_panel_view(app: &AppHandle, view: &str) {
    if let Some(window) = app.get_webview_window("panel") {
        place_panel(&window);
        let _ = window.show();
        let _ = window.set_focus();
        let _ = window.emit("show-view", view);
    }
}

#[tauri::command]
fn drag_widget(app: AppHandle, core: State<Arc<Core>>, x: f64, y: f64) {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 { return; }
    // The title area, or anywhere in the smallest view, which has no title area
    if y > 44.0 && !core.settings.lock().unwrap().widget_mini { return; }
    if let Some(w) = app.get_webview_window("quota_widget") {
        if core.widget_dragging.swap(true, Ordering::SeqCst) { return; }
        #[cfg(windows)]
        let origin = match (w.outer_position(), w.scale_factor()) {
            (Ok(position), Ok(scale)) => (position, (
                position.x.saturating_add((x * scale).round() as i32),
                position.y.saturating_add((y * scale).round() as i32),
            )),
            _ => { core.widget_dragging.store(false, Ordering::SeqCst); return; }
        };
        #[cfg(not(windows))]
        {
            if w.start_dragging().is_err() {
                core.widget_dragging.store(false, Ordering::SeqCst);
                return;
            }
        }
        let core = core.inner().clone();
        thread::spawn(move || {
            // Move in physical pixels while held, without entering Windows' focus-changing move loop.
            loop {
                #[cfg(windows)]
                if let Some(pointer) = platform::widget_pointer_position() {
                    let _ = w.set_position(tauri::PhysicalPosition::new(
                        origin.0.x.saturating_add(pointer.0.saturating_sub(origin.1.0)),
                        origin.0.y.saturating_add(pointer.1.saturating_sub(origin.1.1)),
                    ));
                }
                // Include the release position even when IPC arrives after a fast drag.
                if !platform::widget_pointer_down() { break; }
                thread::sleep(Duration::from_millis(16));
            }
            thread::sleep(Duration::from_millis(100));
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Some(w) = handle.get_webview_window("quota_widget") {
                    constrain_popup(&w);
                    if w.is_visible().unwrap_or(false) { let _ = w.set_focus(); }
                }
                core.widget_dragging.store(false, Ordering::SeqCst);
            });
        });
    }
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

// MARK: Startup

pub fn run() {
    // For testing: `earlybolt --run-once` pings once without UI and exits
    let run_once = std::env::args().any(|a| a == "--run-once");
    // Development (EARLYBOLT_DEV): never register the build folder as a login item
    let dev = std::env::var("EARLYBOLT_DEV").is_ok();

    let mut builder = tauri::Builder::default();
    if !run_once {
        // Launching again toggles the panel; `earlybolt --settings` opens it on Settings
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if args.iter().any(|a| a == "--settings") {
                if let Some(w) = app.get_webview_window("panel") {
                    if !w.is_visible().unwrap_or(false) {
                        toggle_panel(app);
                    }
                }
                let _ = app.emit("show-view", "settings");
            } else {
                if cfg!(windows) { toggle_widget(app); } else { toggle_panel(app); }
            }
        }));
    }
    builder
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            get_state, update_settings, run_now, refresh_tools, install_tool, login_tool, submit_code, reopen_sign_in, fit_quota_widget,
            set_wake, set_autostart, open_log, show_guide, fit_panel, hide_panel,
            refresh_quota, set_widget_visible, set_widget_pinned, connect_claude_usage, reuse_claude_connection, connect_claude_web, close_claude_web, open_claude_usage, open_home, open_settings, drag_widget, quit
        ])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let config_file = app.path().app_config_dir()?.join("settings.json");
            app.manage(claude_web::Clients::new(&app.path().app_config_dir()?));
            app.manage(claude_usage::Clients::default());
            let log_dir = app.path().app_log_dir()?;
            let mut settings: Settings = std::fs::read(&config_file).ok()
                .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            if !settings.widget_pinned { settings.quota_widget = false; }
            let core = Arc::new(Core {
                settings: Mutex::new(settings),
                status: Mutex::new(HashMap::new()),
                quotas: Mutex::new(HashMap::new()),
                claude_accounts: Mutex::new(HashMap::new()),
                quota_refreshing: AtomicBool::new(false),
                quota_refresh_after_ping: AtomicBool::new(false),
                quota_last_refresh: AtomicI64::new(0),
                widget_hotkey: AtomicBool::new(false),
                widget_hidden_at: AtomicI64::new(0),
                widget_dragging: AtomicBool::new(false),
                running: AtomicBool::new(false),
                progress: Mutex::new(None),
                hidden_at: AtomicI64::new(0),
                config_file,
                log_dir,
                mini_awake: Mutex::new(None),
                wake_message: Mutex::new(String::new()),
                agy_stdin: Mutex::new(None),
            });
            app.manage(core.clone());

            // Upgrade only an already connected Earlybolt status line.
            if cfg!(windows) { claude_usage::upgrade_managed_bridge(); }

            if run_once {
                let handle = app.handle().clone();
                thread::spawn(move || {
                    run_all(&handle, &core, RunOrigin::CommandLine, None);
                    let log = std::fs::read_to_string(core.log_dir.join("ping.log")).unwrap_or_default();
                    let lines: Vec<&str> = log.lines().collect();
                    println!("{}", lines[lines.len().saturating_sub(6)..].join("\n"));
                    handle.exit(0);
                });
                return Ok(());
            }

            platform::cleanup_legacy();
            if cfg!(windows) { claude_web::start(app.handle()); }

            // Development only: start the Antigravity sign-in right away to test that flow
            if dev && std::env::var("EARLYBOLT_DEV_AGY_SIGN_IN").is_ok() {
                let _ = agy_sign_in(app.handle().clone(), core.clone());
            }

            TrayIconBuilder::with_id("main")
                .icon(tray_icon(&core))
                .icon_as_template(cfg!(target_os = "macos"))
                .menu(&tray_menu(app.handle(), &core)?)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => toggle_panel(app),
                    "run" => {
                        let (app, core) = (app.clone(), app.state::<Arc<Core>>().inner().clone());
                        thread::spawn(move || run_all(&app, &core, RunOrigin::Manual, None));
                    }
                    "widget" => {
                        toggle_widget(app);
                    }
                    "guide" => open_guide(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        if cfg!(windows) { toggle_widget(tray.app_handle()); } else { toggle_panel(tray.app_handle()); }
                    }
                })
                .build(app)?;

            #[cfg(windows)]
            {
                let handle = app.handle().clone();
                let registered = platform::watch_widget_hotkey(move || toggle_widget(&handle)).is_ok();
                core.widget_hotkey.store(registered, Ordering::SeqCst);
            }

            if let Some(window) = app.get_webview_window("quota_widget") {
                let handle = app.handle().clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::Resized(_) = event {
                        if let Some(window) = handle.get_webview_window("quota_widget") { constrain_popup(&window); }
                    }
                    if let WindowEvent::Focused(false) = event {
                        let core = handle.state::<Arc<Core>>().inner().clone();
                        let handle = handle.clone();
                        thread::spawn(move || {
                            // Windows can report lost focus while entering its native move loop.
                            thread::sleep(Duration::from_millis(180));
                            while core.widget_dragging.load(Ordering::SeqCst) || platform::widget_pointer_down() {
                                thread::sleep(Duration::from_millis(50));
                            }
                            let app = handle.clone();
                            let _ = handle.run_on_main_thread(move || {
                                let pinned = core.settings.lock().unwrap().widget_pinned;
                                if !pinned && !core.widget_dragging.load(Ordering::SeqCst) && !platform::widget_pointer_down() {
                                    if let Some(w) = app.get_webview_window("quota_widget") {
                                        if w.is_visible().unwrap_or(false) && !w.is_focused().unwrap_or(true) {
                                            core.widget_hidden_at.store(Local::now().timestamp_millis(), Ordering::SeqCst);
                                            apply_widget_visibility(&app, &core, false);
                                        }
                                    }
                                }
                            });
                        });
                    }
                });
            }

            // Clicking outside closes the panel
            if let Some(w) = app.get_webview_window("panel") {
                let handle = app.handle().clone();
                w.on_window_event(move |e| {
                    if let WindowEvent::Resized(_) = e {
                        if let Some(window) = handle.get_webview_window("panel") { constrain_popup(&window); }
                    }
                    if let WindowEvent::Focused(false) = e {
                        if let Some(w) = handle.get_webview_window("panel") {
                            let _ = w.hide();
                        }
                        handle.state::<Arc<Core>>().hidden_at.store(Local::now().timestamp_millis(), Ordering::SeqCst);
                    }
                });
            }

            core.apply_power();
            let show_widget = cfg!(windows) && core.settings.lock().unwrap().quota_widget;
            if show_widget {
                apply_widget_visibility(app.handle(), &core, true);
            }

            // First launch: turn on launch-at-login and show the guide
            let first = !core.settings.lock().unwrap().first_run_done;
            if first {
                if !dev {
                    let _ = app.autolaunch().enable();
                }
                let mut s = core.settings.lock().unwrap();
                s.first_run_done = true;
                core.save(&s);
                drop(s);
                open_guide(app.handle());
            }

            // Scheduler: check for due slots every 20 seconds
            let handle = app.handle().clone();
            let c = core.clone();
            thread::spawn(move || {
                {
                    let settings = c.settings.lock().unwrap();
                    c.log(&format!("scheduler started: version={}, enabled={}, next={}",
                        handle.package_info().version, settings.enabled,
                        next_slot(&settings).map(|slot| slot.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()));
                }
                check_tools(&c, &platform::user_path());
                let _ = handle.emit("changed", ());
                loop {
                    tick(&handle, &c);
                    refresh_quotas(handle.clone(), c.clone(), false);
                    thread::sleep(Duration::from_secs(20));
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to start Earlybolt")
        .run(|app, e| {
            if let tauri::RunEvent::Exit = e {
                // Take the windows off the screen first; closing the hidden browsers can take seconds.
                for window in app.webview_windows().values() { let _ = window.hide(); }
                claude_web::shutdown(app);
            }
            // A tray app keeps running after its windows close
            if let tauri::RunEvent::ExitRequested { api, code: None, .. } = e {
                api.prevent_exit();
            }
        });
}
