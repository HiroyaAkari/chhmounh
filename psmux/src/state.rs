//! Daemon state file (`daemon.json`: port + token + pid) written atomically.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn state_file(dir: &Path) -> PathBuf {
    dir.join("daemon.json")
}

pub fn token_file(dir: &Path) -> PathBuf {
    dir.join("token")
}

/// Persisted daemon descriptor.
#[derive(Debug, Clone)]
pub struct DaemonState {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

pub fn load(dir: &Path) -> Option<DaemonState> {
    let raw = std::fs::read_to_string(state_file(dir)).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    Some(DaemonState {
        port: v.get("port")?.as_u64()? as u16,
        token: v.get("token")?.as_str()?.to_string(),
        pid: v.get("pid")?.as_u64()? as u32,
    })
}

pub fn save(dir: &Path, state: &DaemonState) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let body = json!({
        "port": state.port,
        "token": state.token,
        "pid": state.pid,
    });
    let tmp = dir.join(format!(".daemon.json.{}", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(body.to_string().as_bytes()).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, state_file(dir)).map_err(|e| e.to_string())
}

pub fn clear(dir: &Path) {
    let _ = std::fs::remove_file(state_file(dir));
}

/// Write the auth token file with 0600 perms where available.
pub fn write_token(dir: &Path, token: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = token_file(dir);
    let tmp = dir.join(".token.tmp");
    std::fs::write(&tmp, token.as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}
