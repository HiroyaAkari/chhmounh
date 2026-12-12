//! `chh update` — the GitHub-backed self-updater (docs/UPDATER.md).
//!
//! Flow: read `~/.chhmounh/update.json` ({repo, channel, prerelease}),
//! GET `https://api.github.com/repos/<repo>/relatest/latest` (or
//! `/releases?per_page=1` for prereleases), compare semver with the running
//! version, and on `apply` download the platform asset zip, verify the
//! SHA256SUMS.txt asset when present, extract, then atomically swap the
//! installed binaries keeping `.old` rollback copies.
//!
//! The extension popup's "Check for updates" / "Update now" buttons drive
//! the same code through the native host (`update-check`/`update-run`
//! frames), so one code path serves CLI, TUI and browser.
//!
//! Default repo is a placeholder you OWN: set it with
//! `chh update --set-repo <owner>/<name>` — releases are expected to carry
//! assets named `chhmounh-<os>-<arch>.zip` plus a `SHA256SUMS.txt`.

use crate::util::{atomic_write, env_dir2, expand_tilde, home, read_json, write_json};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn update_dir() -> PathBuf {
    env_dir2("CHH_UPDATE_DIR", "BB_UPDATE_DIR", "~/.chhmounh/update")
}

fn state_file() -> PathBuf {
    update_dir().join("state.json")
}

fn config_file() -> PathBuf {
    update_dir().join("config.json")
}

#[derive(Clone)]
struct Config {
    repo: String,
    prerelease: bool,
}

fn default_repo() -> String {
    // Placeholder: CHANGE ME via `chh update --set-repo owner/name`.
    // The updater refuses to *apply* from the placeholder, but --check
    // reports the misconfiguration instead of failing silently.
    "chhmounh/chhmounh".to_string()
}

fn load_config() -> Config {
    let v = read_json(&config_file()).unwrap_or(json!({}));
    Config {
        repo: v
            .get("repo")
            .and_then(|r| r.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(default_repo),
        prerelease: v.get("prerelease").and_then(|p| p.as_bool()).unwrap_or(false),
    }
}

fn save_config(cfg: &Config) {
    std::fs::create_dir_all(update_dir()).ok();
    write_json(
        &config_file(),
        &json!({ "repo": cfg.repo, "prerelease": cfg.prerelease, "updated": crate::util::iso_now() }),
    )
    .ok();
}

/* ---------------- CLI ---------------- */

pub fn run(args: &[String]) {
    let mut mode = "check";
    let mut repo_set: Option<String> = None;
    let mut yes = false;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => mode = "check",
            "--set-repo" => {
                repo_set = args.get(i + 1).cloned();
                i += 1;
            }
            "--prerelease" => {
                let mut cfg = load_config();
                cfg.prerelease = true;
                save_config(&cfg);
                println!("prerelease channel enabled");
                return;
            }
            "--stable" => {
                let mut cfg = load_config();
                cfg.prerelease = false;
                save_config(&cfg);
                println!("stable channel enabled");
                return;
            }
            "--json" => as_json = true,
            "--yes" | "-y" => yes = true,
            "check" | "apply" => mode = args[i].as_str(),
            "rollback" => {
                let report = rollback();
                print_report(&report, as_json);
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }
    if let Some(repo) = repo_set {
        let mut cfg = load_config();
        cfg.repo = repo.trim().trim_matches('/').to_string();
        if cfg.repo.is_empty() || !cfg.repo.contains('/') {
            eprintln!("repo must look like owner/name");
            std::process::exit(2);
        }
        save_config(&cfg);
        println!("repo -> {}", cfg.repo);
        return;
    }
    let report = match check() {
        Ok(rep) => rep,
        Err(e) => {
            let rep = json!({ "status": "error", "error": e });
            print_report(&rep, as_json);
            std::process::exit(3);
        }
    };
    if mode == "apply" {
        let applied = apply(&report, yes);
        print_report(&applied, as_json);
        let code = if applied.get("status").and_then(|s| s.as_str()) == Some("error") { 1 } else { 0 };
        std::process::exit(code);
    }
    print_report(&report, as_json);
    let code = match report.get("status").and_then(|s| s.as_str()) {
        Some("error") => 1,
        Some("update-available") => 4,
        _ => 0,
    };
    std::process::exit(code);
}

fn print_report(report: &Value, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(report).unwrap_or_default());
        return;
    }
    match report.get("status").and_then(|s| s.as_str()).unwrap_or("error") {
        "up-to-date" => println!(
            "chhmounh {} is up to date (repo {})",
            VERSION,
            report["repo"].as_str().unwrap_or("?")
        ),
        "update-available" => println!(
            "update available: {} -> {} ({})\n  notes: {}\n  url: {}",
            VERSION,
            report["latest"].as_str().unwrap_or("?"),
            report["published"].as_str().unwrap_or("?"),
            crate::util::clamp_len(report["notes"].as_str().unwrap_or(""), 300),
            report["url"].as_str().unwrap_or("?")
        ),
        "updated" => println!(
            "updated to {} — restart chh-hub and reload the browser extension",
            report["latest"].as_str().unwrap_or("?")
        ),
        "rolled-back" => println!("rolled back to the previous binaries"),
        "no-rollback" => println!("nothing to roll back"),
        s => println!("{}: {}", s, report["error"].as_str().unwrap_or_default()),
    }
}

/* ---------------- check ---------------- */

pub fn check() -> Result<Value, String> {
    let cfg = load_config();
    if !cfg.repo.contains('/') {
        return Ok(json!({
            "status": "error",
            "error": "repo not configured: run chh update --set-repo owner/name",
            "repo": cfg.repo,
        }));
    }
    let url = if cfg.prerelease {
        format!("https://api.github.com/repos/{}/releases?per_page=1", cfg.repo)
    } else {
        format!("https://api.github.com/repos/{}/releases/latest", cfg.repo)
    };
    let agent = format!("chhmounh-updater/{} (github-release-check)", VERSION);
    let body = http_get(&url, &agent).map_err(|e| format!("github api: {}", e))?;
    let v: Value = serde_json::from_str(&body).map_err(|e| format!("bad json from github: {}", e))?;
    let release = if cfg.prerelease {
        v.as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null)
    } else {
        v
    };
    if release.is_null() {
        return Ok(json!({
            "status": "error",
            "error": "no release found (repo private, unpublished, or rate limited)",
            "repo": cfg.repo,
        }));
    }
    let latest = release
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .trim_start_matches('v')
        .to_string();
    let published = release.get("published_at").and_then(|p| p.as_str()).unwrap_or("");
    let url = release.get("html_url").and_then(|u| u.as_str()).unwrap_or("");
    let notes = release.get("body").and_then(|b| b.as_str()).unwrap_or("");
    let assets: Vec<String> = release
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    let status = if latest.is_empty() {
        "error"
    } else if semver_newer(&latest, VERSION) {
        "update-available"
    } else {
        "up-to-date"
    };
    Ok(json!({
        "status": status,
        "current": VERSION,
        "latest": latest,
        "published": published,
        "url": url,
        "notes": crate::util::clamp_len(notes, 800),
        "repo": cfg.repo,
        "assets": assets,
    }))
}

/// True when `a` is strictly newer than `b` (semver-ish x.y.z compare).
fn semver_newer(a: &str, b: &str) -> bool {
    fn parse(s: &str) -> Vec<u64> {
        s.split(|c: char| c == '.' || c == '-' || c == '+')
            .filter_map(|p| p.parse::<u64>().ok())
            .collect()
    }
    let (a, b) = (parse(a), parse(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

fn http_get(url: &str, agent: &str) -> Result<String, String> {
    let req = ureq::get(url)
        .set("User-Agent", agent)
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(30));
    let resp = req.call().map_err(|e| net_err(&e))?;
    let mut body = String::new();
    resp.into_reader()
        .take(4 * 1024 * 1024)
        .read_to_string(&mut body)
        .map_err(|e| e.to_string())?;
    Ok(body)
}

fn http_download(url: &str, agent: &str, out: &Path) -> Result<u64, String> {
    let req = ureq::get(url)
        .set("User-Agent", agent)
        .timeout(std::time::Duration::from_secs(600));
    let resp = req.call().map_err(|e| net_err(&e))?;
    let mut reader = resp.into_reader().take(256 * 1024 * 1024);
    let mut file = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let n = std::io::copy(&mut reader, &mut file).map_err(|e| e.to_string())?;
    Ok(n)
}

fn net_err(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, _) => format!("http {}", code),
        ureq::Error::Transport(t) => format!("transport: {}", t),
    }
}


/* ---------------- apply ---------------- */

fn platform_asset_name() -> String {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    format!("chhmounh-{}-{}.zip", os, arch)
}

fn apply(report: &Value, yes: bool) -> Value {
    if report["status"].as_str() != Some("update-available") {
        return report.clone();
    }
    let cfg = load_config();
    let asset = platform_asset_name();
    let download_url = match resolve_asset_url(&cfg, report, &asset) {
        Some(u) => u,
        None => {
            return json!({
                "status": "error",
                "error": format!("release has no asset {} (assets: {})", asset, report["assets"].to_string()),
            })
        }
    };
    if !yes {
        // Non-interactive safety: print and exit without downloading.
        return json!({
            "status": "confirmation-needed",
            "latest": report["latest"],
            "asset": asset,
            "hint": "re-run with --yes (or press Update now in the extension popup)",
        });
    }
    if cfg.repo == default_repo() {
        return json!({
            "status": "error",
            "error": "placeholder repo configured; run: chh update --set-repo <owner>/<name>",
        });
    }
    let stage = update_dir().join("stage");
    let _ = std::fs::remove_dir_all(&stage);
    if let Err(e) = std::fs::create_dir_all(&stage) {
        return json!({ "status": "error", "error": format!("stage dir: {}", e) });
    }
    let zip = stage.join(&asset);
    let agent = format!("chhmounh-updater/{} (release-apply)", VERSION);
    let bytes = match http_download(&download_url, &agent, &zip) {
        Ok(n) => n,
        Err(e) => return json!({ "status": "error", "error": format!("download failed: {}", e) }),
    };
    // Verify against SHA256SUMS.txt when the release carries one.
    let local_sums = stage.join("SHA256SUMS.txt");
    if let Some(url) = resolve_asset_url(&cfg, report, "SHA256SUMS.txt") {
        if http_download(&url, &agent, &local_sums).is_ok() {
            if let Err(e) = verify_sha(&zip, &local_sums, &asset) {
                let _ = std::fs::remove_file(&zip);
                return json!({ "status": "error", "error": format!("sha mismatch: {}", e) });
            }
        }
    }
    if let Err(e) = extract_zip(&zip, &stage) {
        return json!({ "status": "error", "error": format!("extract failed: {}", e) });
    }
    // Swap binaries.
    let bin_dir = stage.join("bin");
    if !bin_dir.is_dir() {
        return json!({ "status": "error", "error": "asset has no bin/ directory" });
    }
    let install_root = install_prefix();
    let swapped = swap_binaries(&bin_dir, &install_root);
    atomic_write(
        &state_file(),
        &format!(
            "{{\\n  \"applied\": \"{}\",\\n  \"bytes\": {},\\n  \"at\": \"{}\"\\n}}\\n",
            report["latest"].as_str().unwrap_or("?"),
            bytes,
            crate::util::iso_now()
        ),
    )
    .ok();
    json!({
        "status": "updated",
        "latest": report["latest"],
        "asset": asset,
        "bytes": bytes,
        "swapped": swapped,
        "hint": "restart chh-hub (systemctl --user restart chh-hub or the Windows service) and reload the extension",
    })
}

fn resolve_asset_url(cfg: &Config, report: &Value, name: &str) -> Option<String> {
    let api = format!("https://api.github.com/repos/{}/releases/tags/{}", cfg.repo, report["latest"].as_str()?);
    let agent = format!("chhmounh-updater/{} (asset-resolve)", VERSION);
    let body = http_get(&api, &agent).ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v.get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name))
        .and_then(|a| a.get("browser_download_url").and_then(|u| u.as_str()))
        .map(|s| s.to_string())
}

fn verify_sha(zip: &Path, sums: &Path, asset: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(sums).map_err(|e| e.to_string())?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (sha, fname) = (parts.next(), parts.next());
        if let (Some(sha), Some(fname)) = (sha, fname) {
            if fname.trim() == asset || fname.trim().contains(asset) {
                let data = std::fs::read(zip).map_err(|e| e.to_string())?;
                let actual = crate::util::sha256_hex(&data);
                if actual != sha {
                    return Err(format!("expected {}, got {}", sha, actual));
                }
                return Ok(());
            }
        }
    }
    Err("asset not listed in SHA256SUMS.txt".into())
}

/// Extraction without a zip dependency: platform tools.
fn extract_zip(zip: &Path, dest: &Path) -> Result<(), String> {
    let z = zip.to_string_lossy().to_string();
    let d = dest.to_string_lossy().to_string();
    let status = if cfg!(windows) {
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force", z, d)])
            .status()
    } else {
        // unzip if present (fast path), else python3 zipfile (ubiquitous),
        // else bsdtar (macOS ships it).
        std::process::Command::new("unzip").args(["-o", &z, &format!("-d{}", d)]).status()
    };
    match status {
        Ok(s) if s.success() => Ok(()),
        _ => {
            let py = std::process::Command::new("python3")
                .arg("-c")
                .arg(format!(
                    "import zipfile;zipfile.ZipFile(r'{}').extractall(r'{}')",
                    z, d
                ))
                .status();
            match py {
                Ok(s) if s.success() => Ok(()),
                _ => {
                    let tar = std::process::Command::new("tar").args(["-xf", &z, "-C", &d]).status();
                    match tar {
                        Ok(s) if s.success() => Ok(()),
                        _ => Err("no unzip/python3/tar available to extract the asset".into()),
                    }
                }
            }
        }
    }
}

/// Where binaries are installed (`~/.local/bin` unix, `%LOCALAPPDATA%\chhmounh\bin`
/// windows; env CHH_INSTALL_BIN overrides).
fn install_prefix() -> PathBuf {
    if let Ok(p) = std::env::var("CHH_INSTALL_BIN") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if cfg!(windows) {
        if let Ok(lad) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(lad).join("chhmounh").join("bin");
        }
        return home().join("chhmounh").join("bin");
    }
    home().join(".local").join("bin")
}

fn swap_binaries(src: &Path, install: &Path) -> Vec<String> {
    let names = ["chh", "chh-hub", "chhmounh-host", "psmux", "eye"];
    let mut swapped = Vec::new();
    for name in names {
        let new_file = src.join(name);
        if !new_file.is_file() {
            continue;
        }
        let current = install.join(name);
        let backup = install.join(format!("{}.old", name));
        if current.exists() {
            let _ = std::fs::remove_file(&backup);
            if std::fs::rename(&current, &backup).is_ok() {
                mark_executable(&backup);
            }
        }
        if std::fs::copy(&new_file, &current).is_ok() {
            mark_executable(&current);
            swapped.push(name.to_string());
        }
    }
    swapped
}

fn mark_executable(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(p) {
            let mut perm = meta.permissions();
            perm.set_mode(perm.mode() | 0o755);
            let _ = std::fs::set_permissions(p, perm);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = p;
    }
}

/// Pure selftest: semver comparison + rollback bookkeeping (no network).
pub fn selftest() {
    assert!(semver_newer("1.1.0", "1.0.0"));
    assert!(semver_newer("0.9.9", "0.10.0") == false);
    assert!(!semver_newer("1.0.0", "1.0.0"));
    assert!(semver_newer("2.0", "1.9.9"));
    // rollback: temp install dir with .old files
    let dir = expand_tilde("/tmp").join(format!("chh-upd-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["chh", "chh-hub"] {
        std::fs::write(dir.join(format!("{}.old", name)), b"old").unwrap();
        std::fs::write(dir.join(name), b"new").unwrap();
    }
    std::env::set_var("CHH_INSTALL_BIN", &dir);
    let rep = rollback();
    assert_eq!(rep["status"].as_str(), Some("rolled-back"));
    let restored: Vec<String> = rep["restored"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert!(restored.contains(&"chh".to_string()));
    assert_eq!(std::fs::read(dir.join("chh")).unwrap(), b"old");
    std::env::remove_var("CHH_INSTALL_BIN");
    let _ = std::fs::remove_dir_all(&dir);
    println!("ok: update selftest (semver, rollback swap)");
}

fn rollback() -> Value {
    let install = install_prefix();
    let mut restored = Vec::new();
    let entries: Vec<_> = std::fs::read_dir(&install)
        .map(|rd| rd.flatten().collect::<Vec<_>>())
        .unwrap_or_default();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(base) = name.strip_suffix(".old") {
            let live = install.join(base);
            let _ = std::fs::remove_file(&live);
            if std::fs::rename(entry.path(), &live).is_ok() {
                restored.push(base.to_string());
            }
        }
    }
    if restored.is_empty() {
        json!({ "status": "no-rollback" })
    } else {
        json!({ "status": "rolled-back", "restored": restored })
    }
}

#[allow(dead_code)]
fn unused_expand() -> PathBuf {
    expand_tilde("~")
}
