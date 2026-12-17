//! OS-specific bits: finding PATH, running commands, keeping awake, wake schedules, sign-in terminals

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

pub fn widget_pointer_down() -> bool {
    #[cfg(windows)]
    { unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) < 0 } }
    #[cfg(not(windows))]
    { false }
}

#[cfg(windows)]
pub fn widget_pointer_position() -> Option<(i32, i32)> {
    let mut point = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point) } == 0 {
        None
    } else { Some((point.x, point.y)) }
}

#[cfg(windows)]
pub fn watch_widget_hotkey(on_press: impl Fn() + Send + 'static) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        const ID: i32 = 0x4542;
        let registered = unsafe { RegisterHotKey(std::ptr::null_mut(), ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x51) } != 0;
        let _ = sender.send(registered);
        if !registered { return; }
        let mut message: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
            if message.message == WM_HOTKEY && message.wParam == ID as usize { on_press(); }
        }
        unsafe { UnregisterHotKey(std::ptr::null_mut(), ID); }
    });
    match receiver.recv_timeout(Duration::from_secs(2)) {
        Ok(true) => Ok(()),
        _ => Err("Ctrl+Alt+Q is already in use".into()),
    }
}

pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    PathBuf::from(std::env::var(var).unwrap_or_default())
}

/// A Command that never flashes a console window on Windows
pub fn command(exe: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(exe);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

// MARK: PATH

/// The app runs outside a terminal, so rebuild the PATH the user has in their shell.
/// Recomputed every time so a CLI installed a moment ago is found.
pub fn user_path() -> String {
    let mut parts: Vec<String> = Vec::new();
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let mut c = command(&shell);
        c.args(["-lic", r#"printf "__PATH__%s\n" "$PATH""#]);
        if let Some((_, out)) = run_with_timeout(c, Duration::from_secs(15)) {
            if let Some(p) = out.lines().filter_map(|l| l.split_once("__PATH__").map(|x| x.1)).last() {
                parts.push(p.to_string());
            }
        }
        let h = home().display().to_string();
        for d in ["/opt/homebrew/bin", "/usr/local/bin", &format!("{h}/.local/bin"), &format!("{h}/.grok/bin"),
                  &format!("{h}/.npm-global/bin"), &format!("{h}/.bun/bin"), "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            parts.push(d.to_string());
        }
        parts.join(":")
    }
    #[cfg(windows)]
    {
        // Installers update the user PATH in the registry; our own process PATH is stale, so read the registry
        for key in [r"HKCU\Environment", r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment"] {
            let mut c = command("reg");
            c.args(["query", key, "/v", "Path"]);
            if let Some((_, out)) = run_with_timeout(c, Duration::from_secs(10)) {
                for line in out.lines() {
                    if let Some(i) = line.find("REG_") {
                        let rest = &line[i..];
                        if let Some(v) = rest.splitn(2, char::is_whitespace).nth(1) {
                            parts.push(expand_env(v.trim()));
                        }
                    }
                }
            }
        }
        parts.push(std::env::var("PATH").unwrap_or_default());
        let h = home().display().to_string();
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let roaming = std::env::var("APPDATA").unwrap_or_default();
        for d in [format!(r"{h}\.local\bin"), format!(r"{local}\Programs\OpenAI\Codex\bin"),
                  format!(r"{h}\.grok\bin"), format!(r"{local}\agy\bin"), format!(r"{roaming}\npm")] {
            parts.push(d);
        }
        parts.join(";")
    }
}

#[cfg(windows)]
fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) => {
                let name = &after[..b];
                out.push_str(&std::env::var(name).unwrap_or_else(|_| format!("%{name}%")));
                rest = &after[b + 1..];
            }
            None => {
                out.push_str(&rest[a..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Look up an executable on PATH (with .exe/.cmd/.bat on Windows)
pub fn find_exe(name: &str, path: &str) -> Option<PathBuf> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    for dir in path.split(sep).filter(|d| !d.is_empty()) {
        for ext in exts {
            let p = Path::new(dir).join(format!("{name}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

// MARK: Running commands

pub(crate) fn kill_tree(child: &mut Child) {
    let pid = child.id().to_string();
    #[cfg(not(windows))]
    let _ = command("/usr/bin/pkill").args(["-TERM", "-P", &pid]).status();
    #[cfg(windows)]
    let _ = command("taskkill").args(["/T", "/F", "/PID", &pid]).status();
    let _ = child.kill();
}

/// Run while collecting stdout+stderr; on timeout kill the child and its children
pub fn run_with_timeout(mut c: Command, timeout: Duration) -> Option<(bool, String)> {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().ok()?;
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let t1 = thread::spawn(move || { let mut s = String::new(); let _ = so.read_to_string(&mut s); s });
    let t2 = thread::spawn(move || { let mut s = String::new(); let _ = se.read_to_string(&mut s); s });
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if start.elapsed() > timeout => {
                kill_tree(&mut child);
                let _ = child.wait();
                break false;
            }
            Ok(None) => thread::sleep(Duration::from_millis(200)),
            Err(_) => break false,
        }
    };
    let out = format!("{}{}", t1.join().unwrap_or_default(), t2.join().unwrap_or_default());
    Some((ok, out))
}

/// Resolve argv[0] on PATH and run it
pub fn run_tool(argv: &[String], path: &str, cwd: &Path, timeout: Duration) -> (bool, String) {
    let Some(exe) = find_exe(&argv[0], path) else {
        return (false, format!("{} not found", argv[0]));
    };
    // Spawning fails if the working directory does not exist yet (fresh install)
    let _ = std::fs::create_dir_all(cwd);
    let mut c = command(exe);
    c.args(&argv[1..]).env("PATH", path).current_dir(cwd);
    run_with_timeout(c, timeout).unwrap_or((false, "failed to start".into()))
}


pub fn run_tool_for_id(
    argv: &[String], path: &str, cwd: &Path, timeout: Duration, id: &str,
) -> (bool, String) {
    if id == "claude_b" {
        let Some(exe) = find_exe("claude", path) else { return (false, "claude not found".into()) };
        let _ = std::fs::create_dir_all(cwd);
        let mut c = command(exe);
        c.args(&argv[1..]).env("PATH", path).current_dir(cwd);
        crate::claude_usage::configure(id, &mut c);
        return run_with_timeout(c, timeout).unwrap_or((false, "failed to start".into()));
    }
    if !cfg!(windows) || !matches!(id, "codex" | "codex_b") {
        return run_tool(argv, path, cwd, timeout);
    }
    let Some(exe) = find_exe("codex", path) else {
        return (false, "codex not found".into());
    };
    let _ = std::fs::create_dir_all(cwd);
    let profile = match crate::codex_account::Profile::open(id) {
        Ok(profile) => profile,
        Err(e) => return (false, e),
    };
    // Scheduled pings must use the bound account too, never just the current login.
    if argv.get(1).is_some_and(|arg| arg == "exec") {
        if let Err(e) = read_codex_account(id, path, cwd, timeout.min(Duration::from_secs(18)), false) {
            return (false, e);
        }
    }
    let mut c = command(exe);
    profile.configure(&mut c);
    c.args(&argv[1..]).env("PATH", path).current_dir(cwd);
    run_with_timeout(c, timeout).unwrap_or((false, "failed to start".into()))
}

#[cfg(windows)]
pub fn open_codex_login_terminal(id: &str, path: &str, ko: bool) -> Result<Child, String> {
    let profile = crate::codex_account::Profile::open(id)?;
    let exe = find_exe("codex", path).ok_or("Codex CLI not installed")?;
    let folder = profile.folder.display().to_string().replace('\'', "''");
    let slot = if id == "codex" { "A" } else { "B" };
    let msg = if ko {
        format!("Codex {slot}: 이 행에 연결할 계정으로 로그인하세요. 다른 행과 Codex 앱 로그인은 유지됩니다.")
    } else {
        format!("Codex {slot}: sign in to the account for this slot. The other slot and Codex app keep their logins.")
    };
    // Exit after the CLI completes so completion is reliable and no idle terminal remains.
    let ps = format!(
        "$env:Path = '{}'; $env:CODEX_HOME = '{}'; $env:CODEX_SQLITE_HOME = '{}'; Remove-Item Env:CODEX_AUTH_JSON,Env:CODEX_API_KEY,Env:OPENAI_API_KEY -ErrorAction SilentlyContinue; Write-Host '{}' -ForegroundColor Cyan; & '{}' -c \"cli_auth_credentials_store='file'\" login; exit $LASTEXITCODE",
        path.replace('\'', "''"), folder, folder, msg.replace('\'', "''"), exe.display().to_string().replace('\'', "''")
    );
    Command::new("powershell")
        .args(["-NoProfile", "-Command", &ps])
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn().map_err(|e| e.to_string())
}

#[cfg(windows)]
pub fn wait_codex_login(mut child: Child, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err("CODEX_SIGN_IN_REQUIRED: Sign-in was cancelled or failed".into()),
            Err(e) => { kill_tree(&mut child); let _ = child.wait(); return Err(e.to_string()); }
            Ok(None) if started.elapsed() >= timeout => {
                kill_tree(&mut child); let _ = child.wait();
                return Err("CODEX_SIGN_IN_REQUIRED: Sign-in timed out; reconnect this slot".into());
            }
            Ok(None) => thread::sleep(Duration::from_millis(500)),
        }
    }
}

/// Only non-secret account metadata and rate limits are read through the official CLI.
pub fn read_codex_limits(
    id: &str, path: &str, cwd: &Path, timeout: Duration,
) -> Result<serde_json::Value, String> {
    let profile = crate::codex_account::Profile::open(id)?;
    let (account, limits) = codex_rpc(&profile, path, cwd, timeout, true)?;
    let mut response = limits.ok_or("No Codex quota response")?;
    response["earlyboltAccount"] = serde_json::to_value(account).map_err(|e| e.to_string())?;
    Ok(response)
}

pub fn read_codex_account(
    id: &str, path: &str, cwd: &Path, timeout: Duration, reconnect: bool,
) -> Result<crate::codex_account::Account, String> {
    let profile = crate::codex_account::Profile::open(id)?;
    let (account, _) = codex_rpc(&profile, path, cwd, timeout, false)?;
    profile.verify(&account, reconnect)?;
    Ok(account)
}

fn codex_rpc(
    profile: &crate::codex_account::Profile, path: &str, cwd: &Path, timeout: Duration, quota: bool,
) -> Result<(crate::codex_account::Account, Option<serde_json::Value>), String> {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    let exe = find_exe("codex", path).ok_or("Codex CLI not installed")?;
    std::fs::create_dir_all(cwd).map_err(|e| e.to_string())?;
    profile.ensure()?;
    let mut c = command(exe);
    profile.configure(&mut c);
    c.arg("app-server")
        .env("PATH", path)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = c.spawn().map_err(|e| format!("Could not start Codex: {e}"))?;
    let result = (|| {
        let mut input = child.stdin.take().ok_or("No app-server stdin")?;
        let output = child.stdout.take().ok_or("No app-server stdout")?;
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                    if sender.send(value).is_err() {
                        return;
                    }
                }
            }
        });
        let started = Instant::now();
        let receive = |id| -> Result<serde_json::Value, String> {
            loop {
                let response = receiver.recv_timeout(timeout.saturating_sub(started.elapsed()))
                    .map_err(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => "Codex quota request timed out".to_string(),
                        mpsc::RecvTimeoutError::Disconnected => "Codex app-server closed before responding".to_string(),
                    })?;
                if response.get("id").and_then(|v| v.as_i64()) != Some(id) {
                    continue;
                }
                if let Some(err) = response.get("error") {
                    return Err(format!("Codex app-server: {}", err.get("message")
                        .and_then(|v| v.as_str()).unwrap_or("rate limits unavailable")));
                }
                return Ok(response);
            }
        };
        let initialize = serde_json::json!({
            "method": "initialize", "id": 1,
            "params": { "clientInfo": {
                "name": "earlybolt", "title": "Earlybolt",
                "version": env!("CARGO_PKG_VERSION")
            }}
        });
        writeln!(input, "{initialize}").map_err(|e| e.to_string())?;
        input.flush().map_err(|e| e.to_string())?;
        receive(1)?;
        input.write_all(concat!(
            "{\"method\":\"initialized\",\"params\":{}}\n",
            "{\"method\":\"account/read\",\"id\":5,\"params\":{\"refreshToken\":false}}\n"
        ).as_bytes()).map_err(|e| e.to_string())?;
        input.flush().map_err(|e| e.to_string())?;
        let account = crate::codex_account::Account::parse(&receive(5)?)?;
        if !quota { return Ok((account, None)); }
        profile.verify(&account, false)?;
        writeln!(input, "{}", serde_json::json!({"method":"account/rateLimits/read","id":6})).map_err(|e| e.to_string())?;
        input.flush().map_err(|e| e.to_string())?;
        let limits = receive(6)?;
        let account_id = limits["result"]["accountId"].as_str().filter(|s| !s.is_empty()).map(String::from);
        // Reject a login change that happened while the quota request was in flight.
        writeln!(input, "{}", serde_json::json!({"method":"account/read","id":7,"params":{"refreshToken":false}})).map_err(|e| e.to_string())?;
        input.flush().map_err(|e| e.to_string())?;
        let mut after = crate::codex_account::Account::parse(&receive(7)?)?;
        after.account_id = account_id;
        if !account.same_user(&after) {
            return Err("CODEX_ACCOUNT_MISMATCH: Account changed during quota refresh; reconnect this slot".into());
        }
        profile.verify(&after, false)?;
        Ok((after, Some(limits)))
    })();
    kill_tree(&mut child);
    let _ = child.wait();
    result
}


/// Run an official install script (macOS: bash, Windows: PowerShell)
pub fn run_installer(sh: &str, ps1: &str, path: &str) -> (bool, String) {
    #[cfg(not(windows))]
    let c = {
        let _ = ps1;
        let mut c = command("/bin/bash");
        c.args(["-c", sh]);
        c
    };
    #[cfg(windows)]
    let c = {
        let _ = sh;
        let mut c = command("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", ps1]);
        c
    };
    let mut c = c;
    // Keep the Codex installer from asking questions
    c.env("PATH", path).env("CODEX_NON_INTERACTIVE", "1");
    run_with_timeout(c, Duration::from_secs(600)).unwrap_or((false, "could not run the installer".into()))
}

/// Run a sign-in command in a visible terminal (the CLI prints its browser sign-in prompts there)
pub fn open_login_terminal(id: &str, login: &str, path: &str, ko: bool) -> Result<(), String> {
    let msg = if ko {
        "Earlybolt: 브라우저에서 로그인을 마치면 이 창은 닫아도 됩니다."
    } else {
        "Earlybolt: finish signing in in your browser, then you can close this window."
    };
    #[cfg(not(windows))]
    {
        let _ = id;
        let script = format!("export PATH='{}'; clear; echo '{msg}'; echo; {login}", path.replace('\'', ""));
        let r = command("/usr/bin/osascript")
            .args(["-e", &format!("tell application \"Terminal\" to do script \"{}\"", script.replace('"', "\\\"")),
                   "-e", "tell application \"Terminal\" to activate"])
            .status();
        r.map(|_| ()).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    {
        // Antigravity prints a link and waits for a code instead of opening the browser
        let extra = if !login.starts_with("agy") { "" } else if ko {
            "Write-Host '아래 링크를 Ctrl+클릭해 로그인하고, 브라우저에 표시된 코드를 60초 안에 여기 붙여넣으세요.' -ForegroundColor Yellow; "
        } else {
            "Write-Host 'Ctrl+click the link below, sign in, then paste the code shown in the browser here within 60 seconds.' -ForegroundColor Yellow; "
        };
        // The browser may still be signed in to the personal account, so say which one is needed.
        let account = match (id, ko) {
            ("claude_b", true) => "Write-Host '회사용 Claude 계정으로 로그인하세요. 브라우저에 개인 계정이 보이면 계정을 바꾼 뒤 승인하세요.' -ForegroundColor Cyan; ",
            ("claude_b", false) => "Write-Host 'Sign in with your company Claude account. If the browser shows your personal account, switch accounts first.' -ForegroundColor Cyan; ",
            _ => "",
        };
        let ps = format!("$env:Path = '{}'; Write-Host '{msg}'; {account}{extra}Write-Host ''; {login}", path.replace('\'', "''"));
        let mut terminal = Command::new("powershell");
        crate::claude_usage::configure(id, &mut terminal);
        terminal
            .args(["-NoExit", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps])
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

// MARK: Keeping awake

/// Prevents system sleep while alive (the display may still turn off)
pub struct Awake {
    #[cfg(not(windows))]
    child: Option<Child>,
}

impl Awake {
    pub fn hold() -> Awake {
        #[cfg(not(windows))]
        {
            let pid = std::process::id().to_string();
            Awake { child: command("/usr/bin/caffeinate").args(["-i", "-w", &pid]).spawn().ok() }
        }
        #[cfg(windows)]
        {
            set_thread_awake(true);
            Awake {}
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(not(windows))]
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        #[cfg(windows)]
        set_thread_awake(false);
    }
}

/// On Windows this is per-thread, so call it from the long-lived scheduler thread
#[cfg(windows)]
pub fn set_thread_awake(on: bool) {
    use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS });
    }
}

// MARK: Laptop wake schedule

/// `times` are minutes after midnight. macOS supports one repeating wake per day, so only the first is used.
pub fn set_wake(times: &[u32], on: bool, ko: bool) -> Result<String, String> {
    let t = |en: &str, k: &str| if ko { k.to_string() } else { en.to_string() };
    #[cfg(not(windows))]
    {
        let first = times.first().copied().unwrap_or(0);
        let cmd = if on {
            format!("pmset repeat wakeorpoweron MTWRFSU {:02}:{:02}:00", first / 60, first % 60)
        } else {
            "pmset repeat cancel".into()
        };
        let st = command("/usr/bin/osascript")
            .args(["-e", &format!("do shell script \"{cmd}\" with administrator privileges")])
            .status()
            .map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(t("Not set (cancelled)", "설정하지 못했어요 (취소됨)"));
        }
        let hm = format!("{:02}:{:02}", first / 60, first % 60);
        Ok(if on { t(&format!("Wakes daily at {hm}"), &format!("매일 {hm}에 자동으로 깨어납니다")) }
           else { t("Wake schedule removed", "자동 깨우기를 해제했어요") })
    }
    #[cfg(windows)]
    {
        // Task Scheduler: a no-op task that wakes the PC before each ping (no admin rights needed)
        let name = r"Earlybolt\Wake";
        let _ = command("schtasks").args(["/Delete", "/TN", name, "/F"]).status();
        if !on {
            return Ok(t("Wake schedule removed", "자동 깨우기를 해제했어요"));
        }
        let triggers: String = times.iter().map(|m| format!(
            "<CalendarTrigger><StartBoundary>2026-01-01T{:02}:{:02}:00</StartBoundary><Enabled>true</Enabled>\
             <ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay></CalendarTrigger>", m / 60, m % 60)).collect();
        let xml = format!(r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Earlybolt: wakes the PC 1 minute before each scheduled ping</Description></RegistrationInfo>
  <Triggers>{triggers}</Triggers>
  <Principals><Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <WakeToRun>true</WakeToRun>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>false</StartWhenAvailable>
    <ExecutionTimeLimit>PT5M</ExecutionTimeLimit>
    <Hidden>true</Hidden>
  </Settings>
  <Actions Context="Author"><Exec><Command>cmd.exe</Command><Arguments>/c exit</Arguments></Exec></Actions>
</Task>"#);
        // schtasks requires UTF-16 XML
        let file = std::env::temp_dir().join("earlybolt-wake.xml");
        let mut bytes = vec![0xFF, 0xFE];
        for u in xml.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
        let (ok, out) = run_with_timeout(
            { let mut c = command("schtasks"); c.args(["/Create", "/TN", name, "/XML", &file.display().to_string(), "/F"]); c },
            Duration::from_secs(20),
        ).unwrap_or((false, String::new()));
        let _ = std::fs::remove_file(&file);
        if ok {
            Ok(t(&format!("Wakes 1 min before each ping ({}×/day)", times.len()),
                 &format!("호출 1분 전마다 PC를 깨웁니다 (하루 {}회)", times.len())))
        } else {
            Err(t(&format!("Task Scheduler failed: {}", out.trim()), &format!("작업 스케줄러 등록 실패: {}", out.trim())))
        }
    }
}

/// Stop pre-release builds (WoongToken / AIWindowPing scripts) so the same slot is not pinged twice
pub fn cleanup_legacy() {
    #[cfg(target_os = "macos")]
    {
        let uid = command("/usr/bin/id").arg("-u").output().ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        let la = home().join("Library/LaunchAgents");
        for label in ["com.woongtoken.app", "com.aiwindowping.agent"] {
            let _ = command("/bin/launchctl").args(["bootout", &format!("gui/{uid}/{label}")]).status();
            let _ = std::fs::remove_file(la.join(format!("{label}.plist")));
        }
        let _ = command("/usr/bin/pkill").args(["-x", "WoongToken"]).status();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    // Re-enter this test executable as a fake CLI. It never accesses real credentials.
    #[test]
    #[ignore]
    fn mock_codex_app_server() {
        use std::io::{BufRead, Write};
        let mode = std::env::var("EARLYBOLT_MOCK_MODE").unwrap();
        let mut lines = std::io::stdin().lock().lines();
        let mut next = || serde_json::from_str::<serde_json::Value>(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(next()["method"], "initialize");
        if mode == "disconnect" { return; }
        if mode == "timeout" { thread::sleep(Duration::from_secs(3)); return; }
        if mode == "init_error" {
            println!("{}", serde_json::json!({"id": 1, "error": {"message": "initialization rejected"}}));
            std::io::stdout().flush().unwrap();
            return;
        }
        println!("{}", serde_json::json!({"method": "notice", "params": {}}));
        println!("{}", serde_json::json!({"id": 1, "result": {}}));
        std::io::stdout().flush().unwrap();
        assert_eq!(next()["method"], "initialized");
        assert_eq!(next()["method"], "account/read");
        let expected_home = std::env::var("EARLYBOLT_TEST_PROFILE").unwrap();
        assert_eq!(std::env::var("CODEX_HOME").unwrap(), expected_home);
        assert_eq!(std::env::var("CODEX_SQLITE_HOME").unwrap(), expected_home);
        let email = if mode == "wrong_account" { "switched@example.com" } else { "original@example.com" };
        let account_response = |id, email: &str| serde_json::json!({"id":id,"result":{"account":{
            "type":"chatgpt","email":email,"planType":"plus"
        }}});
        println!("{}", account_response(5, email));
        std::io::stdout().flush().unwrap();
        assert_eq!(next()["method"], "account/rateLimits/read");
        let response = if mode == "quota_error" {
            serde_json::json!({"id": 6, "error": {"message": "not logged in"}})
        } else {
            serde_json::json!({"id": 6, "result": {"rateLimits": {
                "primary": {"usedPercent": 28, "windowDurationMins": 300}
            }}})
        };
        println!("{response}");
        std::io::stdout().flush().unwrap();
        if mode == "quota_error" { return; }
        assert_eq!(next()["method"], "account/read");
        println!("{}", account_response(7, if mode == "switch_during_refresh" { "switched@example.com" } else { email }));
        std::io::stdout().flush().unwrap();
    }

    #[test]
    fn quota_rpc_handles_handshake_errors_and_timeouts() {
        let folder = std::env::temp_dir().join(format!("earlybolt-rpc-test-{}-{}",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&folder).unwrap();
        let exe = std::env::current_exe().unwrap();
        let profile = crate::codex_account::Profile::at(&folder, "codex").unwrap();
        for (mode, expected) in [("ok", None), ("init_error", Some("initialization rejected")),
            ("quota_error", Some("not logged in")), ("disconnect", Some("closed before responding")),
            ("timeout", Some("timed out")), ("wrong_account", Some("CODEX_ACCOUNT_MISMATCH")),
            ("switch_during_refresh", Some("CODEX_ACCOUNT_MISMATCH"))] {
            std::fs::write(folder.join("codex.cmd"), format!(
                "@echo off\r\nset \"EARLYBOLT_MOCK_MODE={mode}\"\r\nset \"EARLYBOLT_TEST_PROFILE={}\"\r\n\"{}\" --ignored --exact platform::tests::mock_codex_app_server --nocapture --quiet\r\n",
                profile.folder.display(), exe.display())).unwrap();
            let timeout = if mode == "timeout" { Duration::from_millis(500) } else { Duration::from_secs(10) };
            let result = codex_rpc(&profile, &folder.display().to_string(), &folder, timeout, true);
            if let Some(expected) = expected {
                assert!(result.unwrap_err().contains(expected), "mode: {mode}");
            } else {
                let (account, limits) = result.unwrap();
                assert_eq!(account.email, "original@example.com");
                assert_eq!(limits.unwrap()["result"]["rateLimits"]["primary"]["usedPercent"], 28);
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
