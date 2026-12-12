//! Cross-platform helpers: home dir, temp dir, PATH separator, executable
//! check, session shell, and the marker dialect used to bracket runs.
//!
//! Chhmounh_V1 supports every host: Linux, macOS, Windows. Where the v2
//! bridge assumed POSIX (`/bin/bash`, `:`-PATH, `HOME`), this module picks
//! the right values per platform at runtime, with env overrides
//! (`CHH_SESSION_SHELL`) for exotic setups.

use std::path::PathBuf;

pub fn home_dir() -> PathBuf {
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
    // Last resort on unix daemons; on Windows this is rare.
    PathBuf::from(if cfg!(windows) { "\\" } else { "/root" })
}

pub fn temp_dir() -> PathBuf {
    for env in ["TMPDIR", "TEMP", "TMP"] {
        if let Ok(v) = std::env::var(env) {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
    }
    std::env::temp_dir()
}

pub fn path_separator() -> char {
    if cfg!(windows) {
        ';'
    } else {
        ':'
    }
}

/// Session shell used for `new-session`: bash (norc) on unix, PowerShell
/// with a clean profile on Windows. Override with CHH_SESSION_SHELL
/// (space-separated argv, e.g. "powershell -NoProfile").
pub fn session_shell_argv() -> Vec<String> {
    if let Ok(raw) = std::env::var("CHH_SESSION_SHELL") {
        let argv: Vec<String> = raw
            .split_whitespace()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !argv.is_empty() {
            return argv;
        }
    }
    if cfg!(windows) {
        vec!["powershell".into(), "-NoProfile".into(), "-NoLogo".into()]
    } else {
        vec!["/bin/bash".into(), "--norc".into(), "--noprofile".into()]
    }
}

/// Marker dialect for run_one's bracketing printfs.
/// - posix:   printf '%s\n' 'X'; end line uses "$?" "$PWD" "${PIPESTATUS[*]}"
/// - pwsh:    Write-Output 'X'; end line uses $LASTEXITCODE and $PWD
pub fn marker_dialect() -> &'static str {
    if let Ok(d) = std::env::var("CHH_MARKER_DIALECT") {
        if d == "pwsh" || d == "posix" {
            return d.leak();
        }
    }
    if cfg!(windows) {
        "pwsh"
    } else {
        "posix"
    }
}

/// Which-like lookup honoring the platform PATH separator.
pub fn which(binary: &str) -> Option<String> {
    if binary.contains('/') || binary.contains('\\') {
        let p = PathBuf::from(binary);
        return if is_executable(&p) { Some(binary.to_string()) } else { None };
    }
    let path = std::env::var("PATH").ok()?;
    for dir in path.split(path_separator()) {
        if dir.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(dir).join(binary);
        if is_executable(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn is_executable(p: &std::path::Path) -> bool {
    match std::fs::metadata(p) {
        Ok(m) => {
            if !m.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                m.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                // Windows: any file ending in an executable extension counts.
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                name.ends_with(".exe") || name.ends_with(".cmd") || name.ends_with(".bat") || name.ends_with(".ps1")
            }
        }
        Err(_) => false,
    }
}
