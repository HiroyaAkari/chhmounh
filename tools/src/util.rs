//! Shared helpers for the bb multi-call tool.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    for env in ["HOME", "USERPROFILE"] {
        if let Ok(h) = std::env::var(env) {
            if !h.is_empty() {
                return PathBuf::from(h);
            }
        }
    }
    PathBuf::from(".")
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        home().join(rest)
    } else if p == "~" {
        home()
    } else {
        PathBuf::from(p)
    }
}

/// Env-overridable directory, expanded under home for relative defaults.
pub fn env_dir(env: &str, default_rel: &str) -> PathBuf {
    match std::env::var(env) {
        Ok(v) if !v.trim().is_empty() => expand_tilde(&v),
        _ => expand_tilde(default_rel),
    }
}

/// Chhmounh_V1 env lookup: prefer CHH_* names, fall back to the legacy BB_*
/// names so v1.6 scripts and tests keep working.
pub fn env_dir2(chh_env: &str, bb_env: &str, default_rel: &str) -> PathBuf {
    for env in [chh_env, bb_env] {
        if let Ok(v) = std::env::var(env) {
            if !v.trim().is_empty() {
                return expand_tilde(&v);
            }
        }
    }
    expand_tilde(default_rel)
}

/// Same preference order for scalar values.
pub fn env_or2(chh_env: &str, bb_env: &str) -> Option<String> {
    for env in [chh_env, bb_env] {
        if let Ok(v) = std::env::var(env) {
            if !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn iso_now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn clock_hm() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// Atomic write: temp file in the same dir, then rename.
pub fn atomic_write(path: &Path, data: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)
}

pub fn read_json(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let pretty = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    atomic_write(path, &format!("{}\n", pretty)).map_err(|e| e.to_string())
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn sha1_hex(data: &[u8]) -> String {
    sha1::Sha1::from(data).digest().to_string()
}

/// Validate a tag/name against the bridge tag charset: A-Za-z0-9_- , 1..40.
pub fn valid_tag(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Cut a byte offset forward to a UTF-8 char boundary.
pub fn char_boundary(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len() && (bytes[idx] & 0xC0) == 0x80 {
        idx += 1;
    }
    idx
}

/// Append one line, creating parent dirs.
pub fn append_line(path: &Path, line: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
    writeln!(f, "{}", line).map_err(|e| e.to_string())
}

/// Which-like PATH lookup.
pub fn on_path(bin: &str) -> bool {
    let sep = if cfg!(windows) { ';' } else { ':' };
    std::env::var("PATH").unwrap_or_default().split(sep).any(|dir| {
        let p = Path::new(dir).join(bin);
        p.is_file()
    })
}

/// Cap a string to n chars (char-boundary safe) with an ellipsis.
pub fn clamp_len(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn die(msg: &str) -> ! {
    eprintln!("error: {}", msg);
    std::process::exit(1);
}
