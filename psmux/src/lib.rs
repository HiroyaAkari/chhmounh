//! PSMux library. Modules:
//! * `proto`  — line protocol + shared constants
//! * `state`  — daemon state file (port/token/pid) + token generation
//! * `scroll` — bounded scrollback buffer
//! * `daemon` — loopback TCP server + session registry
//! * `client` — client connection helper (auth + request)
//! * `cli`    — tmux-subset argv parsing and dispatch

pub mod cli;
pub mod client;
pub mod daemon;
pub mod proto;
pub mod scroll;
pub mod state;

use std::path::PathBuf;

/// Default state directory: `~/.chhmounh/psmux` (env `CHH_PSMUX_DIR` or
/// legacy `PSMUX_DIR` overrides, expanded under the user home).
pub fn state_dir() -> PathBuf {
    for env in ["CHH_PSMUX_DIR", "PSMUX_DIR"] {
        if let Ok(v) = std::env::var(env) {
            if !v.trim().is_empty() {
                return expand_home(&v);
            }
        }
    }
    home().join(".chhmounh").join("psmux")
}

pub fn home() -> PathBuf {
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    if let Ok(h) = std::env::var("USERPROFILE") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    PathBuf::from(".")
}

pub fn expand_home(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        home().join(rest)
    } else if p == "~" {
        home()
    } else {
        PathBuf::from(p)
    }
}

/// Random token: 32 bytes from the OS when possible, otherwise a
/// nanos/pid-seeded xorshift chain (loopback threat model only).
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    let mut ok = false;
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            // Bounded read: /dev/urandom never EOFs, so fs::read() would hang.
            if f.read_exact(&mut bytes).is_ok() {
                ok = true;
            }
        }
    }
    if !ok {
        let mut s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e3779b97f4a7c15)
            ^ ((std::process::id() as u64) << 32);
        for b in bytes.iter_mut() {
            // splitmix64
            s = s.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            *b = ((z ^ (z >> 31)) & 0xff) as u8;
        }
    }
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Constant-time equality (same helper family as chh-hub).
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
