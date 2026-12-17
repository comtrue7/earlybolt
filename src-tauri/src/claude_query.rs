//! Read-only Claude CLI control protocol, matching the official Agent SDK get_usage call.
//! No user prompt, credential file, transcript scan or model request is involved.
//! get_usage is experimental; unsupported CLIs return an explicit error for the fallback UI.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub fn read(id: &str, path: &str, cwd: &Path, timeout: Duration) -> Result<Value, String> {
    let exe = crate::platform::find_exe("claude", path).ok_or("CLAUDE_CLI_MISSING")?;
    std::fs::create_dir_all(cwd).map_err(|_| "CLAUDE_USAGE_START_FAILED")?;
    let mut command = crate::platform::command(exe);
    command.args([
        "--print", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
        "--no-session-persistence", "--tools", "", "--strict-mcp-config", "--setting-sources", "",
        "--settings", r#"{"disableAllHooks":true}"#, "--disable-slash-commands",
    ]).env("PATH", path).current_dir(cwd);
    crate::claude_usage::configure(id, &mut command);
    query(command, timeout).and_then(|value| sanitize(&value, chrono::Utc::now().timestamp()))
}

fn query(mut command: Command, timeout: Duration) -> Result<Value, String> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|_| "CLAUDE_USAGE_START_FAILED")?;
    let result = (|| {
        let mut input = child.stdin.take().ok_or("CLAUDE_USAGE_START_FAILED")?;
        let output = child.stdout.take().ok_or("CLAUDE_USAGE_START_FAILED")?;
        let (send, receive) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            loop {
                // Bound each frame. Do not retain arbitrary CLI output or account metadata.
                let mut line = Vec::new();
                let mut limited = std::io::Read::take(&mut reader, 1024 * 1024 + 1);
                match limited.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(n) if n > 1024 * 1024 => break,
                    _ => (),
                }
                if let Ok(frame) = serde_json::from_slice::<Value>(&line) {
                    if frame["type"] == "control_response" && send.send(frame).is_err() { break; }
                }
            }
        });
        let started = Instant::now();
        let mut request = |id: &str, body: Value| -> Result<Value, String> {
            writeln!(input, "{}", json!({"type":"control_request", "request_id":id, "request":body}))
                .and_then(|_| input.flush()).map_err(|_| "CLAUDE_USAGE_CLOSED")?;
            loop {
                let frame = receive.recv_timeout(timeout.saturating_sub(started.elapsed()))
                    .map_err(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => "CLAUDE_USAGE_TIMEOUT",
                        mpsc::RecvTimeoutError::Disconnected => "CLAUDE_USAGE_CLOSED",
                    })?;
                let response = &frame["response"];
                if response["request_id"] != id { continue; }
                if response["subtype"] != "success" { return Err("CLAUDE_USAGE_UNAVAILABLE".into()); }
                return Ok(response["response"].clone());
            }
        };
        request("earlybolt-init", json!({"subtype":"initialize"}))?;
        request("earlybolt-usage", json!({"subtype":"get_usage", "skip_behaviors":true}))
    })();
    // EOF closes the read-only session normally. Bound cleanup if an old CLI does not exit.
    let finish = Instant::now();
    while child.try_wait().ok().flatten().is_none() && finish.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if child.try_wait().ok().flatten().is_none() { crate::platform::kill_tree(&mut child); }
    let _ = child.wait();
    result
}

fn sanitize(response: &Value, now: i64) -> Result<Value, String> {
    if response["rate_limits_available"] != true { return Err("CLAUDE_PLAN_USAGE_UNAVAILABLE".into()); }
    let mut snapshot = json!({"checked_at":now, "source":"claude_cli"});
    let mut found = false;
    for key in ["five_hour", "seven_day"] {
        let window = &response["rate_limits"][key];
        let Some(used) = window["utilization"].as_f64().filter(|n| n.is_finite() && (0.0..=100.0).contains(n)) else { continue };
        let reset = match &window["resets_at"] {
            Value::Null => None,
            Value::String(s) => Some(chrono::DateTime::parse_from_rfc3339(s).map_err(|_| "CLAUDE_USAGE_INVALID")?.timestamp()),
            value => Some(value.as_i64().filter(|n| *n > 0).ok_or("CLAUDE_USAGE_INVALID")?),
        };
        snapshot[key] = json!({"utilization":used, "resets_at":reset});
        found = true;
    }
    let models = crate::claude_usage::model_limits(&response["rate_limits"]["model_scoped"]);
    if !models.is_empty() { snapshot["model_limits"] = json!(models); }
    if found { Ok(snapshot) } else { Err("CLAUDE_USAGE_UNAVAILABLE".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_snapshot_uses_server_windows_without_private_fields() {
        let value = sanitize(&json!({"rate_limits_available":true, "subscription_type":"pro",
            "behaviors":{"private":"DO-NOT-COPY"}, "rate_limits":{
                "five_hour":{"utilization":1.5,"resets_at":"2026-10-25T01:59:59.560913+00:00"},
                "seven_day":{"utilization":84,"resets_at":"2026-10-28T12:59:59+00:00"},
                "model_scoped":[{"display_name":"Fable","utilization":30,"resets_at":"2026-10-28T12:59:59+00:00"}]}}), 1792860000).unwrap();
        assert_eq!(value["model_limits"][0]["display_name"], "Fable");
        assert_eq!(value["model_limits"][0]["utilization"], 30.0);
        assert_eq!(value["five_hour"]["utilization"], 1.5);
        assert_eq!(value["five_hour"]["resets_at"], 1792893599_i64);
        assert_eq!(value["checked_at"], 1792860000);
        assert_eq!(value["source"], "claude_cli");
        assert!(!value.to_string().contains("private"));
        assert!(!value.to_string().contains("subscription_type"));
    }

    #[test]
    fn unavailable_usage_never_invents_full_quota_or_a_reset_time() {
        assert!(sanitize(&json!({"rate_limits_available":true,"rate_limits":null}),1).is_err());
        assert!(sanitize(&json!({"rate_limits_available":false}),1).is_err());
        assert!(sanitize(&json!({"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":101}}}),1).is_err());
        let empty = sanitize(&json!({"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":0,"resets_at":null}}}),1).unwrap();
        assert!(empty["five_hour"]["resets_at"].is_null());
    }

    #[test]
    fn transport_requests_usage_without_a_model_message_and_handles_failure() {
        for mode in ["ok", "error", "closed", "timeout"] {
            let mut command = crate::platform::command(std::env::current_exe().unwrap());
            command.args(["--ignored", "--exact", "claude_query::tests::fake_claude", "--nocapture"])
                .env("EARLYBOLT_FAKE_CLAUDE", mode);
            let result = query(command, if mode == "timeout" {Duration::from_millis(500)} else {Duration::from_secs(10)});
            if mode == "ok" {
                assert_eq!(result.unwrap()["rate_limits"]["five_hour"]["utilization"], 25);
            } else {
                assert_eq!(result.unwrap_err(), match mode {
                    "error" => "CLAUDE_USAGE_UNAVAILABLE", "timeout" => "CLAUDE_USAGE_TIMEOUT", _ => "CLAUDE_USAGE_CLOSED",
                });
            }
        }
    }

    #[test]
    #[ignore = "Child-process fixture, launched by the transport test"]
    fn fake_claude() {
        let mode = std::env::var("EARLYBOLT_FAKE_CLAUDE").unwrap();
        for (index, line) in std::io::stdin().lock().lines().enumerate() {
            let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
            assert_eq!(request["type"], "control_request");
            assert_eq!(request["request"]["subtype"], if index == 0 {"initialize"} else {"get_usage"});
            if index == 1 {
                assert_eq!(request["request"]["skip_behaviors"], true);
                if mode == "closed" { return; }
                if mode == "timeout" { std::thread::sleep(Duration::from_secs(20)); return; }
            }
            println!("{}", json!({"type":"control_response", "response":{
                "subtype":if mode == "error" {"error"} else {"success"}, "request_id":request["request_id"],
                "response":{"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":25,"resets_at":null}}}}}));
            std::io::stdout().flush().unwrap();
        }
    }

    #[test]
    #[ignore = "Explicit live read-only check with the user's existing Claude CLI login"]
    fn live_read_only_usage() {
        let value = read("claude", &crate::platform::user_path(), &std::env::temp_dir().join("earlybolt-usage-check"), Duration::from_secs(25)).unwrap();
        println!("Sanitized usage: {value}");
        assert!(value["five_hour"].is_object() || value["seven_day"].is_object());
    }
}
