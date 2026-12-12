//! Line protocol shared between the psmux daemon and clients.
//!
//! First client line: `{"op":"auth","token":"..."}`. Then one JSON request
//! per line; every reply is a single-line JSON object with at least `ok`.

use serde_json::{json, Value};

/// Largest single protocol line we accept (1 MiB, mirroring the hub).
pub const MAX_LINE: usize = 1024 * 1024;

pub const OP_AUTH: &str = "auth";

/// Read one JSON line from a buffered reader (bounded).
pub fn read_line<R: std::io::BufRead>(r: &mut R) -> std::io::Result<Option<String>> {
    let mut buf = Vec::with_capacity(128);
    loop {
        let mut byte = [0u8; 1];
        match r.read(&mut byte) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                break;
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if buf.len() >= MAX_LINE {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "psmux: protocol line too long",
                    ));
                }
                buf.push(byte[0]);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some(String::from_utf8_lossy(&buf).trim_end().to_string()))
}

pub fn parse(line: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(line).map_err(|e| format!("bad json: {}", e))
}

pub fn reply_ok(extra: Value) -> String {
    let mut merged = json!({ "ok": true });
    if let (Value::Object(base), Value::Object(more)) = (&mut merged, extra) {
        for (k, v) in more {
            base.insert(k, v);
        }
    }
    serde_json::to_string(&merged).unwrap_or("{\"ok\":true}".into())
}

pub fn reply_err(error: &str) -> String {
    serde_json::to_string(&json!({ "ok": false, "error": error })).unwrap()
}
