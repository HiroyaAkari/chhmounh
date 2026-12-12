//! Zero-config hub discovery for the extension: answers `hello` frames with
//! the hub connection info (port + token) plus a live snapshot (online
//! agents, mesh peers, traffic counters) read from the hub's state files.
//!
//! This kills the "paste ~/.bb-hub-token into the popup" step: the popup
//! asks the service worker, the worker asks this host over native
//! messaging, and the host answers with what the installer already wrote:
//!
//!   ~/.chhmounh/token     (install.sh / install.ps1 generate it)
//!   ~/.chhmounh/hub/      (status.json / mesh.json / traffic.json)
//!
//! Frames in:  {"type":"hello","id":...}
//! Frames out: {"type":"hello-ok","id":...,
//!              "hub":{"port":8788,"token":"...","dir":"..."},
//!              "agents":[...online names...],
//!              "mesh":{"enabled":true,"peers":[{name,addr,linked}...],
//!                       "agents":["cli@other-laptop",...]},
//!              "traffic":{"in":N,"out":N,"nacked":N,"dropped":N},
//!              "version":"1.1.0"}
//!
//! Nothing is invented: missing files simply report empty lists and
//! `hub.installed:false` so the UI can show the "run the installer" state.

use serde_json::{json, Value};
use std::path::PathBuf;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn hub_dir() -> PathBuf {
    std::env::var("CHH_HUB_DIR")
        .or_else(|_| std::env::var("BB_HUB_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::platform::home_dir().join(".chhmounh").join("hub"))
}

fn token_file() -> PathBuf {
    std::env::var("CHH_TOKEN_FILE")
        .or_else(|_| std::env::var("BB_TOKEN_FILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::platform::home_dir().join(".chhmounh").join("token"))
}

/// The token the hub actually logs in with (mirrors chh-hub main.rs:
/// env override first, then the token file the installer wrote).
fn hub_token() -> Option<String> {
    if let Ok(t) = std::env::var("CHH_HUB_TOKEN").or_else(|_| std::env::var("BB_HUB_TOKEN")) {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    std::fs::read_to_string(token_file())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn hub_port() -> u16 {
    std::env::var("CHH_HUB_PORT")
        .or_else(|_| std::env::var("BB_HUB_PORT"))
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8788)
}

fn read_json(path: PathBuf) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

fn online_agents(status: &Value) -> Vec<String> {
    status
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, e)| e.get("online").and_then(|o| o.as_bool()).unwrap_or(false))
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Traffic counters keep their live-file names; absent file = zeros.
fn traffic_summary(dir: &PathBuf) -> Value {
    let t = read_json(dir.join("traffic.json"));
    let pick = |key: &str| -> u64 {
        t.get(key).and_then(|v| v.as_u64()).unwrap_or(0)
    };
    json!({
        "in": pick("in"),
        "out": pick("out"),
        "nacked": pick("nacked"),
        "dropped": pick("dropped"),
    })
}

pub fn handle_hello(message: &Value) -> Value {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let dir = hub_dir();
    let token = hub_token();
    let status = read_json(dir.join("status.json"));
    let mesh = read_json(dir.join("mesh.json"));

    // Mesh peers: name/addr/linked + the remote agents they route to.
    let peers: Vec<Value> = mesh
        .get("peers")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    let mesh_agents: Vec<String> = mesh
        .get("agents")
        .and_then(|a| a.as_array())
        .map(|list| list.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();

    json!({
        "type": "hello-ok",
        "id": id,
        "version": VERSION,
        "hub": {
            "port": hub_port(),
            "token": token.clone(),
            "dir": dir.to_string_lossy(),
            "installed": token.is_some(),
        },
        "agents": online_agents(&status),
        "mesh": {
            "enabled": mesh.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false),
            "name": mesh.get("name").and_then(|n| n.as_str()).unwrap_or(""),
            "port": mesh.get("port").and_then(|p| p.as_u64()).unwrap_or(0),
            "peers": peers,
            "agents": mesh_agents,
        },
        "traffic": traffic_summary(&dir),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_reports_hub_shape() {
        let reply = handle_hello(&json!({"type":"hello","id":"h1"}));
        assert_eq!(reply["type"], "hello-ok");
        assert_eq!(reply["id"], "h1");
        assert!(reply["hub"]["port"].is_number());
        // Without a token file configured the hub reports not-installed
        // (this test env has neither env var nor ~/.chhmounh/token).
        let installed = reply["hub"]["installed"].as_bool().unwrap_or(false);
        assert_eq!(installed, hub_token().is_some());
        assert!(reply["agents"].is_array());
        assert!(reply["mesh"]["peers"].is_array());
    }

    #[test]
    fn online_agents_filter() {
        let status = json!({"agent1": {"online": true}, "agent2": {"online": false}});
        let names = online_agents(&status);
        assert_eq!(names, vec!["agent1".to_string()]);
    }
}
