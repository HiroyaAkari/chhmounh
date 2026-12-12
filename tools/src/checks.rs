//! Environment checks: daily_check, doctor, verify, scope_gate, filter.

use crate::util::{env_dir, now_epoch, on_path};
use std::fs;
use std::path::PathBuf;

/* ---------------- daily_check ---------------- */

pub const TOOL_INVENTORY: [&str; 19] = [
    "tshark", "masscan", "bettercap", "nuclei", "httpx", "subfinder", "amass", "sqlmap", "nikto", "hydra", "hashcat", "whatweb", "gdb", "wfuzz", "radare2", "python3", "cargo", "tmux", "node",
];

pub const WORDLIST_DIRS: [&str; 3] = ["/usr/share/seclists", "/usr/share/wordlists", "~/Downloads/Wordlists/SecLists"];

pub fn daily_check(args: &[String]) {
    let verbose = args.iter().any(|a| a == "--verbose");
    let mut problems = 0usize;

    // 1. agent health
    let reg = crate::agents::load_registry(None);
    let problems_here = chhhub::server::health_check(&reg, now_epoch());
    problems += problems_here.len();
    println!("status: checked {} online agent(s), {} problem(s)", reg.values().filter(|e| e.online).count(), problems_here.len());
    for (n, why) in &problems_here {
        println!("  WARN {}: {}", n, why);
    }

    // 2. board blocked tasks
    let board = env_dir("BB_BOARD_DIR", "~/.chhmounh/board");
    let mut blocked = 0usize;
    if board.exists() {
        if let Ok(entries) = fs::read_dir(&board) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".json") {
                    if let Some(t) = crate::util::read_json(&e.path()) {
                        if t["status"].as_str() == Some("blocked") {
                            blocked += 1;
                            println!("  board {}: blocked - {}", t["id"].as_str().unwrap_or("?"), t["title"].as_str().unwrap_or(""));
                        }
                    }
                }
            }
        }
    }
    problems += blocked;
    println!("board: {} blocked task(s)", blocked);

    // 3. wordlists
    let mut wordlists_found = false;
    for d in WORDLIST_DIRS {
        let p = crate::util::expand_tilde(d);
        if p.is_dir() {
            println!("wordlists: {}", d);
            wordlists_found = true;
            break;
        }
    }
    if !wordlists_found {
        println!("wordlists: no wordlist folder found");
    }

    // 4. tool inventory
    let mut missing = Vec::new();
    for t in TOOL_INVENTORY {
        if !on_path(t) {
            missing.push(t.to_string());
        } else if verbose {
            println!("  ok: {}", t);
        }
    }
    if !missing.is_empty() {
        println!("tools: missing {}", missing.join(" "));
    } else {
        println!("tools: all {} present", TOOL_INVENTORY.len());
    }

    // 5. hub token + dirs
    if !crate::util::home().join(".chhmounh/token").exists() && std::env::var("BB_HUB_TOKEN").map(|t| t.is_empty()).unwrap_or(true) {
        println!("hub: token file missing (~/.chhmounh/hub-token)");
    } else {
        println!("hub: token ok");
    }
    println!("daily check done, {} problem(s)", problems);
}

pub fn doctor() {
    let checks: [(&str, fn() -> bool); 9] = [
        ("tmux", || on_path("tmux")),
        ("node", || on_path("node")),
        ("cargo", || on_path("cargo")),
        ("python3", || on_path("python3")),
        ("token file", || crate::util::home().join(".chhmounh/token").exists()),
        ("chh-hub dir", || crate::util::env_dir2("CHH_HUB_DIR", "BB_HUB_DIR", "~/.chhmounh/hub").exists()),
        // v1.6 additions: the photo path and the AI taps.
        ("eye binary", || on_path("eye")),
        ("aitap config", aitap_config_present),
        ("ai taps keyed", any_tap_keyed),
    ];
    for (name, ok) in checks {
        println!("{}: {}", name, if ok() { "ok" } else { "MISSING" });
    }
    if let Err(e) = hub_ping() {
        println!("hub: {}", e);
    }
}

fn aitap_config_present() -> bool {
    // ok when the config file exists OR at least one tap is keyed
    chhaitap::config_path().exists() || any_tap_keyed()
}

fn any_tap_keyed() -> bool {
    for p in chhaitap::PROVIDERS.iter() {
        if p.key_envs.is_empty() {
            return true; // ollama-style taps need no key
        }
        if p.key_envs.iter().any(|e| {
            std::env::var(e).map(|v| !v.trim().is_empty()).unwrap_or(false)
        }) {
            return true;
        }
    }
    false
}

/// v1.6: TCP-level hub liveness probe (the hub has no HTTP surface; a plain
/// connect tells us it is listening).
fn hub_ping() -> Result<String, String> {
    let port: u16 = std::env::var("BB_HUB_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8788);
    match std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(500),
    ) {
        Ok(_) => Ok(format!("listening on 127.0.0.1:{}", port)),
        Err(_) => Err(format!("not reachable on 127.0.0.1:{}", port)),
    }
}

/* ---------------- verify ---------------- */

pub fn verify(args: &[String]) {
    if args.iter().any(|a| a == "--selftest") {
        let tmp = tempfile::tempdir().expect("tmp");
        let py = tmp.path().join("ok.py");
        fs::write(&py, "print(1)\n").unwrap();
        let bad_py = tmp.path().join("bad.py");
        fs::write(&bad_py, "def f(:\n").unwrap();
        let js = tmp.path().join("ok.js");
        fs::write(&js, "var x = 1;\n").unwrap();
        let json = tmp.path().join("ok.json");
        fs::write(&json, "{\"a\":1}").unwrap();
        assert!(check_file(py.to_str().unwrap()));
        assert!(!check_file(bad_py.to_str().unwrap()));
        assert!(check_file(js.to_str().unwrap()));
        assert!(check_file(json.to_str().unwrap()));
        println!("verify selftest ok");
        return;
    }
    let path = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| {
        eprintln!("usage: chh verify PATH [--cargo] | --selftest");
        std::process::exit(2);
    });
    if !check_file(&path) {
        std::process::exit(1);
    }
}

/// Syntax/compile check by extension. Returns success.
pub fn check_file(path: &str) -> bool {
    let p = PathBuf::from(path);
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    let status = match ext {
        "py" => std::process::Command::new("python3").arg("-m").arg("py_compile").arg(path).status(),
        "js" => std::process::Command::new("node").arg("--check").arg(path).status(),
        "json" => match fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).map_err(|e| e.to_string())) {
            Ok(_) => return true,
            Err(_) => return false,
        },
        "rs" => {
            let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
            std::process::Command::new("cargo").arg("check").current_dir(dir).status()
        }
        "md" | "txt" | "toml" => return true,
        _ => {
            eprintln!("verify: unknown type for {}", path);
            return false;
        }
    };
    match status {
        Ok(s) => s.success(),
        Err(_) => false,
    }
}

/* ---------------- filter ---------------- */

pub fn filter(args: &[String]) {
    let mut zoom: Option<usize> = None;
    let mut headers = false;
    let mut path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--zoom" => {
                zoom = args.get(i + 1).and_then(|v| v.parse().ok());
                i += 2;
            }
            "--headers" => {
                headers = true;
                i += 1;
            }
            other => {
                path = Some(other.to_string());
                i += 1;
            }
        }
    }
    let path = path.unwrap_or_else(|| {
        eprintln!("usage: chh filter RECORDS.json [--zoom N | --headers N]");
        std::process::exit(2);
    });
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let records: Vec<serde_json::Value> = serde_json::from_str(&raw).or_else(|_| {
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, String>>()
    }).unwrap_or_else(|e| crate::util::die(&format!("not records: {}", e)));
    if records.is_empty() {
        println!("0 records");
        return;
    }
    if headers {
        if let Some(obj) = records[0].as_object() {
            let keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
            println!("{}", keys.join(", "));
        }
        return;
    }
    if let Some(n) = zoom {
        match records.get(n) {
            Some(r) => println!("{}", serde_json::to_string_pretty(r).unwrap_or_default()),
            None => crate::util::die("no such record"),
        }
        return;
    }
    println!("{} record(s)", records.len());
    for (i, r) in records.iter().enumerate() {
        let line = serde_json::to_string(r).unwrap_or_default();
        println!("#{} {}", i, crate::util::clamp_len(&line, 120));
    }
}

/* ---------------- scope_gate ---------------- */

fn scope_dir() -> PathBuf {
    env_dir("SCOPE_DIR", "~/.chhmounh/scope")
}

pub fn is_private_ip(host: &str) -> bool {
    if host == "localhost" || host == "::1" || host.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.octets()[0] == 169 && v4.octets()[1] == 254,
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
        };
    }
    false
}

pub fn scope_check(target: &str, scope_file: &std::path::Path) -> Result<(), String> {
    let host = normalize_target(target)?;
    if is_private_ip(&host) {
        return Err(format!("REFUSED: {} is a private address", host));
    }
    let scope = fs::read_to_string(scope_file).unwrap_or_default();
    for line in scope.lines() {
        let entry = line.trim().to_lowercase();
        if entry.is_empty() || entry.starts_with('#') {
            continue;
        }
        if let Some(suffix) = entry.strip_prefix("*.") {
            if host == suffix || host.ends_with(&format!(".{}", suffix)) {
                return Ok(());
            }
        } else if entry == host {
            return Ok(());
        }
    }
    Err(format!("REFUSED: {} is not in scope", host))
}

fn normalize_target(target: &str) -> Result<String, String> {
    let mut t = target.trim().to_lowercase();
    for prefix in ["https://", "http://"] {
        if let Some(rest) = t.strip_prefix(prefix) {
            t = rest.to_string();
        }
    }
    let host = t.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return Err("REFUSED: no valid host in target".to_string());
    }
    Ok(host.to_string())
}

pub fn scope_gate(args: &[String]) {
    let dir = scope_dir();
    let scope_file = dir.join("scope.txt");
    match args.first().map(String::as_str) {
        Some("show") => {
            println!("{}", fs::read_to_string(&scope_file).unwrap_or_default());
        }
        Some("check") => {
            let target = args.get(1).cloned().unwrap_or_else(|| usage_scope());
            match scope_check(&target, &scope_file) {
                Ok(()) => println!("ALLOWED"),
                Err(e) => {
                    println!("{}", e);
                    std::process::exit(2);
                }
            }
        }
        Some("run") => {
            let target = args.get(1).cloned().unwrap_or_else(|| usage_scope());
            let cmd: Vec<String> = args[2..].iter().filter(|a| a.as_str() != "--").cloned().collect();
            if cmd.is_empty() {
                usage_scope();
            }
            if let Err(e) = scope_check(&target, &scope_file) {
                println!("{}", e);
                std::process::exit(2);
            }
            println!("ALLOWED");
            let status = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status();
            let code = status.ok().and_then(|s| s.code()).unwrap_or(1);
            fs::create_dir_all(&dir).ok();
            crate::util::append_line(&dir.join("scope.log"), &format!("{} target={} cmd={} exit={}", crate::util::iso_now(), target, cmd.join(" "), code)).ok();
            std::process::exit(code);
        }
        Some("--selftest") => scope_selftest(),
        _ => usage_scope(),
    }
}

fn usage_scope() -> ! {
    eprintln!("usage: chh scope_gate check TARGET | run TARGET -- CMD... | show | --selftest  (env: SCOPE_DIR)");
    std::process::exit(2);
}

fn scope_selftest() {
    let tmp = tempfile::tempdir().expect("tmp");
    let scope = tmp.path().join("scope.txt");
    fs::write(&scope, "*.target.com\nexample.org\n# comment\n").unwrap();
    assert!(scope_check("https://www.target.com/x", &scope).is_ok());
    assert!(scope_check("target.com", &scope).is_ok());
    assert!(scope_check("example.org:8443", &scope).is_ok());
    assert!(scope_check(".evil.com", &scope).is_err());
    assert!(scope_check("evil.com", &scope).is_err());
    assert!(scope_check("192.168.1.50/24", &scope).is_err());
    assert!(scope_check("127.0.0.1", &scope).is_err());
    assert!(scope_check("10.0.0.5", &scope).is_err());
    assert!(scope_check("", &scope).is_err());
    // wildcard must not match the bare TLD trick
    assert!(scope_check("not-target.com", &scope).is_err());
    println!("scope_gate selftest ok");
}
