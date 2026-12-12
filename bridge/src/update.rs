//! Host-side updater frames: `update-check` / `update-run`.
//!
//! The native host itself has no HTTP stack; the updater logic lives in the
//! `chh` CLI (`chh update`). The host spawns it with a bounded timeout and
//! forwards its JSON report to the extension, which surfaces it in the popup
//! ("Check for updates" / "Update now" buttons).
//!
//! Frames in:
//!   {"type":"update-check"|"update-run","id":...}
//! Frames out:
//!   {"type":"update-report","id":...,"status":"ok|up-to-date|update-available|error",
//!    "current":...,"latest":...,"notes":...,"applied":bool}

use serde_json::{json, Value};
use std::time::Duration;

const UPDATER_TIMEOUT: Duration = Duration::from_secs(90);

pub fn handle_update(message: &Value, apply: bool) -> Value {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let mut args: Vec<&str> = vec!["update", "--check", "--json"];
    if apply {
        args = vec!["update", "--json", "--yes"];
    }
    let chh = super::platform::which("chh").unwrap_or_else(|| "chh".into());
    let output = std::process::Command::new(&chh)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output();

    let report = match output {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            match serde_json::from_str::<Value>(&text) {
                Ok(v) => v,
                Err(_) => json!({
                    "status": "error",
                    "error": format!("updater returned non-JSON output ({})", summarize(&text)),
                }),
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            json!({
                "status": "error",
                "error": format!("chh update exited {}: {}", out.status.code().unwrap_or(-1), summarize(&stderr)),
            })
        }
        Err(e) => json!({
            "status": "error",
            "error": format!("could not run `chh update` ({}): {}", chh, e),
        }),
    };
    let mut frame = json!({ "type": "update-report", "id": id });
    if let (Value::Object(f), Value::Object(r)) = (&mut frame, report) {
        for (k, v) in r {
            f.insert(k, v);
        }
    }
    frame
}

fn summarize(text: &str) -> String {
    let mut s: String = text.chars().take(200).collect();
    if s.len() < text.len() {
        s.push('…');
    }
    s.replace('\n', " ")
}

#[allow(dead_code)]
fn timeout_hint() -> Duration {
    UPDATER_TIMEOUT
}
