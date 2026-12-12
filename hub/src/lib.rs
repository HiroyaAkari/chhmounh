//! chh-hub library: SHA-1 + base64 (for the WebSocket handshake), an RFC 6455
//! frame codec (server + client), capture redaction, and the wire protocol
//! helpers shared by the server and the `bb ask` client.

pub mod b64;
pub mod mesh;
pub mod redact;
pub mod server;
pub mod sha1;
pub mod traffic;
pub mod ws;

use serde_json::Value;

/// Largest single WebSocket text frame we accept or emit (matches the live
/// hub's 1 MB output cut).
pub const MAX_FRAME: usize = 1024 * 1024;

/// Detector-staleness threshold (seconds): a status entry whose detector has
/// not reported for 500 s is stale.
pub const DETECTOR_STALE_SECS: i64 = 500;

/// Login frame every client must send first.
#[derive(Debug, Clone)]
pub struct Login {
    pub name: String,
    pub token: String,
}

/// Parse and validate the first frame from a client. Returns an error string
/// matching the live hub's wording.
pub fn parse_login(frame: &Value) -> Result<Login, String> {
    if frame.get("kind").and_then(|k| k.as_str()) != Some("login") {
        return Err("hub handshake rejected".to_string());
    }
    let name = frame.get("name").and_then(|n| n.as_str()).unwrap_or("").trim().to_string();
    if name.is_empty() || name.len() > 64 {
        return Err("hub rejected the login: bad name".to_string());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err("hub rejected the login: bad name".to_string());
    }
    let token = frame.get("token").and_then(|t| t.as_str()).unwrap_or("").to_string();
    Ok(Login { name, token })
}

/// Constant-time token comparison (no early exit on content; the length is
/// not secret — tokens are fixed-size random values).
pub fn token_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Outbound frame the server delivers to a logged-in agent.
pub fn make_send(from: &str, id: &str, payload: &Value) -> Value {
    serde_json::json!({ "kind": "send", "from": from, "id": id, "payload": payload })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_validation() {
        let ok = parse_login(&serde_json::json!({"kind":"login","name":"agent4","token":"t"}));
        assert!(ok.is_ok());
        assert_eq!(ok.unwrap().name, "agent4");
        assert!(parse_login(&serde_json::json!({"kind":"hello"})).is_err());
        assert!(parse_login(&serde_json::json!({"kind":"login","name":"bad name!","token":"t"})).is_err());
        assert!(parse_login(&serde_json::json!({"kind":"login","name":"","token":"t"})).is_err());
    }

    #[test]
    fn constant_time_token_compare() {
        assert!(token_eq("secret", "secret"));
        assert!(!token_eq("secret", "secreT"));
        assert!(!token_eq("secret", "secret "));
        assert!(!token_eq("", "x"));
        assert!(token_eq("", ""));
    }

    #[test]
    fn send_frame_shape() {
        let f = make_send("agent1", "18", &serde_json::json!({"t":"note","text":"hi"}));
        assert_eq!(f["kind"], "send");
        assert_eq!(f["from"], "agent1");
        assert_eq!(f["id"], "18");
    }
}
