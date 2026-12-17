//! A normal browser with an Earlybolt-only profile. CDP stays on loopback.
//! Only the Claude usage page is evaluated. No cookie or credential API is used.
use serde_json::{json, Value};
use std::{path::{Path, PathBuf}, process::{Child, Stdio}, time::{Duration, Instant}};
use windows_sys::Win32::Networking::WinHttp::*;

pub const USAGE_URL: &str = "https://claude.ai/settings/usage";

fn wide(value: &str) -> Vec<u16> { value.encode_utf16().chain(Some(0)).collect() }
struct Handle(*mut std::ffi::c_void);
impl Handle {
    fn new(value: *mut std::ffi::c_void) -> Result<Self, String> {
        if value.is_null() { Err("Claude browser connection failed".into()) } else { Ok(Self(value)) }
    }
}
impl Drop for Handle { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }

struct Request { request: Handle, _connection: Handle, _session: Handle }
impl Request {
    fn get(port: u16, path: &str, websocket: bool) -> Result<Self, String> {
        unsafe {
            let session = Handle::new(WinHttpOpen(wide("Earlybolt/ClaudeUsage").as_ptr(), WINHTTP_ACCESS_TYPE_NO_PROXY,
                std::ptr::null(), std::ptr::null(), 0))?;
            WinHttpSetTimeouts(session.0, 1500, 1500, 3000, 3000);
            let connection = Handle::new(WinHttpConnect(session.0, wide("127.0.0.1").as_ptr(), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(connection.0, wide("GET").as_ptr(), wide(path).as_ptr(),
                std::ptr::null(), std::ptr::null(), std::ptr::null(), 0))?;
            if websocket && WinHttpSetOption(request.0, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, std::ptr::null(), 0) == 0 {
                return Err("Claude browser socket upgrade failed".into());
            }
            if WinHttpSendRequest(request.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0
                || WinHttpReceiveResponse(request.0, std::ptr::null_mut()) == 0 { return Err("Claude browser did not respond".into()); }
            let mut status = 0u32;
            let mut size = 4;
            if WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(),
                (&mut status as *mut u32).cast(), &mut size, std::ptr::null_mut()) == 0 || status != if websocket {101} else {200} {
                return Err("Claude browser returned an invalid response".into());
            }
            Ok(Self { request, _connection: connection, _session: session })
        }
    }
    fn json(port: u16, path: &str) -> Result<Value, String> {
        let request = Self::get(port, path, false)?;
        let mut output = Vec::new();
        loop {
            let mut buffer = [0u8; 8192];
            let mut read = 0;
            if unsafe { WinHttpReadData(request.request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read) } == 0 {
                return Err("Could not read Claude browser response".into());
            }
            if read == 0 { break; }
            output.extend_from_slice(&buffer[..read as usize]);
            if output.len() > 262144 { return Err("Claude browser response too large".into()); }
        }
        serde_json::from_slice(&output).map_err(|_| "Invalid Claude browser response".into())
    }
}

fn endpoint_path(url: &str, port: u16) -> Result<String, String> {
    let parsed = tauri::Url::parse(url).map_err(|_| "Invalid browser socket")?;
    if parsed.scheme() != "ws" || parsed.host_str() != Some("127.0.0.1") || parsed.port() != Some(port)
        || !parsed.path().starts_with("/devtools/") || !parsed.username().is_empty()
        || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Refusing a browser socket outside the Earlybolt profile".into());
    }
    Ok(parsed.path().into())
}

fn rpc(port: u16, url: &str, method: &str, params: Value) -> Result<Value, String> {
    let path = endpoint_path(url, port)?;
    let request = Request::get(port, &path, true)?;
    let socket = Handle::new(unsafe { WinHttpWebSocketCompleteUpgrade(request.request.0, 0) })?;
    let timeout = 3000u32;
    unsafe { WinHttpSetOption(socket.0, WINHTTP_OPTION_RECEIVE_TIMEOUT, (&timeout as *const u32).cast(), 4); }
    let payload = serde_json::to_vec(&json!({"id":1,"method":method,"params":params})).map_err(|_| "Invalid browser request")?;
    if unsafe { WinHttpWebSocketSend(socket.0, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE, payload.as_ptr().cast(), payload.len() as u32) } != 0 {
        return Err("Could not send Claude browser request".into());
    }
    let started = Instant::now();
    let mut message = Vec::new();
    while started.elapsed() < Duration::from_secs(10) {
        let mut buffer = [0u8; 8192]; let mut read = 0; let mut kind = 0;
        if unsafe { WinHttpWebSocketReceive(socket.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read, &mut kind) } != 0 {
            return Err("Claude browser request timed out".into());
        }
        if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE { return Err("Claude browser closed".into()); }
        message.extend_from_slice(&buffer[..read as usize]);
        if message.len() > 262144 { return Err("Claude browser response too large".into()); }
        if kind != WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE { continue; }
        if let Ok(response) = serde_json::from_slice::<Value>(&message) {
            if response["id"] == 1 {
                if response.get("error").is_some() { return Err("Claude browser request failed".into()); }
                return Ok(response["result"].clone());
            }
        }
        message.clear();
    }
    Err("Claude browser request timed out".into())
}

const CHROME: &str = "Google/Chrome/Application/chrome.exe";
const EDGE: &str = "Microsoft/Edge/Application/msedge.exe";

/// The preferred browser if it is installed, otherwise the other one. Returns its path and name.
pub fn find_browser(preferred: &str) -> Option<(PathBuf, &'static str)> {
    let order = if preferred == "edge" { [(EDGE, "edge"), (CHROME, "chrome")] } else { [(CHROME, "chrome"), (EDGE, "edge")] };
    order.into_iter().find_map(|(relative, name)| ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].into_iter()
        .filter_map(std::env::var_os).map(|root| PathBuf::from(root).join(relative))
        .find(|path| path.is_file()).map(|path| (path, name)))
}

/// The usage page keeps its reset coupons from the time it was loaded, so reload it now and then.
const RELOAD_AFTER: Duration = Duration::from_secs(1800);

/// Claude may keep the usage address, or show Settings as a window over a new chat.
fn is_usage_address(url: &tauri::Url) -> bool {
    url.path().trim_end_matches('/') == "/settings/usage"
        || url.fragment().is_some_and(|f| f.trim_matches('/').starts_with("settings/usage"))
}

pub struct Browser { child: Child, port: u16, socket: String, pub visible: bool, opened_usage: Option<Instant>, loaded: Instant }
impl Browser {
    /// Start the account's browser. Chrome and Edge cannot share a profile, so each has its own folder.
    pub fn start(directory: &Path, preferred: &str, visible: bool) -> Result<(Self, &'static str), String> {
        let (exe, name) = find_browser(preferred).ok_or("Install Google Chrome or Microsoft Edge for Claude web connection")?;
        let browser = Self::launch(&exe, &directory.join(crate::claude_web::profile_folder(name)), visible, USAGE_URL)?;
        Ok((browser, name))
    }

    fn launch(exe: &Path, profile: &Path, visible: bool, url: &str) -> Result<Self, String> {
        std::fs::create_dir_all(profile).map_err(|_| "Could not create Earlybolt browser profile")?;
        let reservation = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|_| "Could not reserve a browser connection port")?;
        let port = reservation.local_addr().map_err(|_| "Could not read browser connection port")?.port();
        let mut command = crate::platform::command(exe);
        command.arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--remote-debugging-port={port}"))
            .args(["--remote-debugging-address=127.0.0.1", "--no-first-run", "--no-default-browser-check", "--disable-background-mode", "--disable-extensions"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if visible { command.arg("--new-window"); } else { command.arg("--headless=new"); }
        command.arg(url);
        drop(reservation);
        let mut child = command.spawn().map_err(|_| "Could not start the Claude browser")?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(12) {
            // Edge's launcher can exit successfully after handing off to its browser process.
            let _ = child.try_wait();
            if let Ok(version) = Request::json(port, "/json/version") {
                if let Some(socket) = version["webSocketDebuggerUrl"].as_str().filter(|s| endpoint_path(s, port).is_ok()) {
                    return Ok(Self {child, port, socket:socket.into(), visible, opened_usage: None, loaded: Instant::now()});
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill(); let _ = child.wait();
        Err("Claude browser startup timed out".into())
    }

    pub fn running(&mut self) -> bool {
        let _ = self.child.try_wait();
        Request::json(self.port, "/json/version").is_ok_and(|version| version["webSocketDebuggerUrl"] == self.socket)
    }

    pub fn identity_matches(&self) -> bool {
        Request::json(self.port, "/json/version").is_ok_and(|version| version["webSocketDebuggerUrl"] == self.socket)
    }

    pub fn collect(&mut self, force: bool) -> Result<Value, String> {
        if !self.identity_matches() { return Err("Claude browser connection changed; reconnect the web account".into()); }
        let targets = Request::json(self.port, "/json/list")?;
        let pages = targets.as_array().ok_or("No Claude browser pages")?;
        for page in pages.iter().filter(|page| page["type"] == "page") {
            let Some(url) = page["url"].as_str().and_then(|s| tauri::Url::parse(s).ok()) else { continue };
            if url.scheme() != "https" || url.host_str() != Some("claude.ai") { continue; }
            let Some(socket) = page["webSocketDebuggerUrl"].as_str() else { continue };
            let mut overlay = false;
            if !is_usage_address(&url) {
                if !matches!(url.path(), "/" | "/new" | "/welcome") { continue; }
                // Open the usage page once. If Claude then shows it over a new chat, read it there
                // instead of navigating in a loop.
                match self.opened_usage.map(|at| at.elapsed()) {
                    Some(elapsed) if elapsed < Duration::from_secs(5) => return Ok(json!({"status":"waiting"})),
                    Some(elapsed) if elapsed < RELOAD_AFTER => overlay = true,
                    _ => {
                        rpc(self.port, socket, "Page.navigate", json!({"url":USAGE_URL}))?;
                        self.opened_usage = Some(Instant::now());
                        self.loaded = Instant::now();
                        return Ok(json!({"status":"waiting"}));
                    }
                }
            } else if !self.visible && self.loaded.elapsed() >= RELOAD_AFTER {
                rpc(self.port, socket, "Page.navigate", json!({"url":USAGE_URL}))?;
                self.loaded = Instant::now();
                return Ok(json!({"status":"waiting"}));
            }
            let script = collector_expression(force, overlay);
            let response = rpc(self.port, socket, "Runtime.evaluate", json!({"expression":script,"returnByValue":true,"timeout":5000}))?;
            let Some(raw) = response["result"]["value"].as_str() else { return Ok(json!({"status":"waiting"})); };
            return serde_json::from_str(raw).map_err(|_| "Invalid Claude usage response".into());
        }
        Ok(json!({"status":"login_required"}))
    }

    pub fn close(&mut self) -> Result<(), String> {
        if !self.running() { return Ok(()); }
        let _ = rpc(self.port, &self.socket, "Browser.close", json!({}));
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if !self.running() { return Ok(()); }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("Close the Earlybolt browser window before reconnecting".into())
    }
}
impl Drop for Browser { fn drop(&mut self) { if self.running() { let _ = self.close(); } } }

fn collector_expression(force: bool, overlay: bool) -> String {
    let overlay = if overlay { "window.__earlyboltUsageOverlay=true;" } else { "" };
    let prefix = if force { "if(window.__earlyboltUsageState&&!window.__earlyboltUsageState.busy&&window.__earlyboltUsageState.result.status!=='rate_limited')window.__earlyboltUsageState.next=0;" } else { "" };
    format!("{overlay}{prefix}{}", include_str!("claude_web_usage.js"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_owned_loopback_socket_is_accepted() {
        assert!(endpoint_path("ws://127.0.0.1:1234/devtools/page/ABC",1234).is_ok());
        for url in ["ws://127.0.0.1:9999/devtools/page/ABC", "ws://evil.test:1234/devtools/page/ABC",
            "wss://127.0.0.1:1234/devtools/page/ABC", "ws://127.0.0.1:1234/other", "ws://user@127.0.0.1:1234/devtools/page/ABC"] {
            assert!(endpoint_path(url,1234).is_err());
        }
    }
    #[test]
    fn normal_browser_transport_can_evaluate_and_close_a_fresh_hidden_profile() {
        let (exe, _) = find_browser("chrome").expect("A browser is required for the Windows integration test");
        let profile = std::env::temp_dir().join(format!("earlybolt-browser-test-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        let mut browser = Browser::launch(&exe, &profile, false, "about:blank").unwrap();
        let pages = Request::json(browser.port, "/json/list").unwrap();
        let page = pages.as_array().unwrap().iter().find(|p| p["type"] == "page").unwrap();
        let response = rpc(browser.port,page["webSocketDebuggerUrl"].as_str().unwrap(),"Runtime.evaluate",json!({"expression":"JSON.stringify({alive:true})","returnByValue":true})).unwrap();
        assert_eq!(response["result"]["value"], "{\"alive\":true}");
        let popup = rpc(browser.port,page["webSocketDebuggerUrl"].as_str().unwrap(),"Runtime.evaluate",json!({
            "expression":"(()=>{const popup=window.open('about:blank','earlybolt-auth-test');const linked=!!popup&&popup.opener===window;if(popup)popup.close();return linked})()",
            "returnByValue":true,"userGesture":true
        })).unwrap();
        assert_eq!(popup["result"]["value"],true,"Authentication popups must retain their opener");
        // Exercise a popup -> consent -> opener message round trip, without accounts or network.
        let consent = rpc(browser.port,page["webSocketDebuggerUrl"].as_str().unwrap(),"Runtime.evaluate",json!({
            "expression":"new Promise(resolve=>{const popup=window.open('about:blank','earlybolt-consent');const timer=setTimeout(()=>resolve(false),3000);addEventListener('message',function receive(event){if(event.source===popup&&event.data==='consent-finished'){removeEventListener('message',receive);clearTimeout(timer);popup.close();resolve(true)}});popup.document.body.innerHTML=\"<button id=accept onclick=\\\"window.opener.postMessage('consent-finished','*')\\\">Accept</button>\";popup.document.getElementById('accept').click()})",
            "returnByValue":true,"userGesture":true,"awaitPromise":true
        })).unwrap();
        assert_eq!(consent["result"]["value"],true,"Consent must return to the original browser page");
        browser.close().unwrap();
        assert!(!browser.running());
        drop(browser);
        // The temporary profile contains no real account. Browser processes can release files later.
        let _ = std::fs::remove_dir_all(profile);
    }
}
