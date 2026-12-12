//! Small shared helpers: PATH lookup (shutil.which equivalent), shlex.quote,
//! Python-style str() coercion for JSON values, temp-script creation and
//! run-id selection semantics (message.get('id') or uuid4().hex[:12]).

use std::path::PathBuf;
use std::io::Write;

pub fn home_dir() -> PathBuf {
    crate::platform::home_dir()
}

/// shutil.which(): search PATH for an executable file (platform-aware).
pub fn which(binary: &str) -> Option<String> {
    crate::platform::which(binary)
}

/// shlex.quote(): wrap in single quotes unless the string is shlex-safe.
/// Matches Python's shlex._find_unsafe charset: [A-Za-z0-9_@%+=:,./-] is safe.
/// v1.6: a direct character scan (the old regex build cost dominated this
/// helper on every send-keys dispatch).
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let unsafe_found = s.chars().any(|c| {
        !(c.is_alphanumeric() || c == '_' || matches!(c, '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-'))
    });
    if unsafe_found {
        format!("'{}'", s.replace('\'', r"'\''"))
    } else {
        s.to_string()
    }
}

/// Python str() semantics for the JSON values this protocol uses:
/// strings as-is, integers without decimals, floats via repr-ish formatting,
/// true/false/None as Python literals, objects/arrays as JSON text.
pub fn py_str(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                py_float(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        serde_json::Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

fn py_float(f: f64) -> String {
    // Close enough to Python repr for the values this protocol carries.
    if f == f.trunc() && f.abs() < 1e15 {
        format!("{:.1}", f)
    } else {
        format!("{}", f)
    }
}

/// Python: `str(message.get('id') or uuid.uuid4().hex[:12])`
/// Empty string / 0 / false / null / missing -> fresh uuid; anything else -> str().
pub fn run_id_string(value: Option<&serde_json::Value>) -> String {
    let truthy = match value {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => {
            n.as_f64().map(|f| f != 0.0).unwrap_or(false)
        }
        Some(serde_json::Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    };
    if truthy {
        py_str(value.unwrap())
    } else {
        uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
    }
}

/// Write `body` to a fresh 0600 temp file named chhmounh_*.sh and return
/// its path — tempfile.mkstemp equivalent used by script mode.
pub fn temp_script(body: &str) -> Result<PathBuf, String> {
    let dir = crate::platform::temp_dir();
    let ext = if cfg!(windows) { "ps1" } else { "sh" };
    let payload = if body.ends_with('\n') { body.to_string() } else { format!("{}\n", body) };
    for _ in 0..64 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = dir.join(format!("chhmounh_{}_{}.{}", std::process::id(), nanos, ext));
        match open_private(&candidate) {
            Ok(mut f) => {
                f.write_all(payload.as_bytes()).map_err(|e| e.to_string())?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not create temp script".to_string())
}

/// Create-new a private file (0600 on unix, default ACLs on Windows).
fn open_private(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new().write(true).create_new(true).open(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shlex_quote_matches_python() {
        // python3 -c "import shlex; print(shlex.quote('/tmp/x.sh'))" -> /tmp/x.sh
        assert_eq!(shlex_quote("/tmp/chhmounh_abc.sh"), "/tmp/chhmounh_abc.sh");
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("has space"), "'has space'");
        assert_eq!(shlex_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn run_id_defaults_to_uuid_when_falsy() {
        for v in [
            serde_json::Value::Null,
            serde_json::json!(0),
            serde_json::json!(""),
        ] {
            let id = run_id_string(Some(&v));
            assert_eq!(id.len(), 12);
            assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        }
        assert_eq!(run_id_string(Some(&serde_json::json!(42))), "42");
        assert_eq!(run_id_string(Some(&serde_json::json!("t1"))), "t1");
    }

    #[test]
    fn which_finds_real_binary() {
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-binary-zz").is_none());
    }
}
