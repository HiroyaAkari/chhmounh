//! `bb registry` / `bb write` / `bb cases` — port of the b10tools sidehand
//! layer (v1.6). Built so an agent can persist state and inspect case files
//! with hard output budgets.
//!
//!   bb registry add --name NAME --text TEXT [--verify-cmd CMD] [--file FILE]
//!   bb registry has --name NAME [--file FILE]
//!   bb write [--new] [--backup TOPIC] [--allow-empty] PATH  (content on stdin)
//!   bb cases CASEDIR [--facts FILE]
//!
//! Defaults: registry file ~/.chhmounh/brain/shared/tool-registry.md (the
//! b10tools location; override BB_REGISTRY_FILE).

use crate::util;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

const REGISTRY_DEFAULT: &str = "~/.chhmounh/brain/shared/tool-registry.md";
const REGISTRY_TEXT_MAX: usize = 600;
const WRITE_MAX_INPUT: usize = 20 * 1024 * 1024;
const CASES_MAX_FILES: usize = 5000;
const CASES_LIST_BUDGET: usize = 3500;
const CASES_FACTS_BUDGET: usize = 2000;

pub fn registry(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "add" => registry_add(&args[1..]),
        "has" => registry_has(&args[1..]),
        _ => {
            eprintln!("usage: bb registry add --name NAME --text TEXT [--verify-cmd CMD] [--file FILE] | bb registry has --name NAME");
            std::process::exit(2);
        }
    }
}

fn registry_file(args: &[String]) -> PathBuf {
    let mut file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--file" {
            file = args.get(i + 1).cloned();
            i += 2;
        } else {
            i += 1;
        }
    }
    match file {
        Some(f) => util::expand_tilde(&f),
        None => match std::env::var("BB_REGISTRY_FILE") {
            Ok(v) if !v.is_empty() => util::expand_tilde(&v),
            _ => util::expand_tilde(REGISTRY_DEFAULT),
        },
    }
}

fn registry_add(args: &[String]) {
    let mut name = String::new();
    let mut text = String::new();
    let mut verify: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" => { name = args.get(i + 1).cloned().unwrap_or_default(); i += 2; }
            "--text" => { text = args.get(i + 1).cloned().unwrap_or_default(); i += 2; }
            "--verify-cmd" => { verify = args.get(i + 1).cloned(); i += 2; }
            _ => i += 1,
        }
    }
    if name.is_empty() || text.is_empty() {
        eprintln!("bb registry: --name and --text are required");
        std::process::exit(2);
    }
    if name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        eprintln!("bb registry: bad name (<=40 chars, [A-Za-z0-9._-])");
        std::process::exit(2);
    }
    if text.len() > REGISTRY_TEXT_MAX || !text.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
        eprintln!("bb registry: bad text (<=600 printable ascii chars)");
        std::process::exit(2);
    }
    if contains_secret_hex(&text) {
        eprintln!("bb registry: text looks like it carries a secret (32+ hex run)");
        std::process::exit(2);
    }
    let path = registry_file(args);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    for line in content.lines() {
        if line.starts_with(&format!("- {} ", name)) {
            eprintln!("bb registry: '{}' already registered", name);
            std::process::exit(1);
        }
    }
    let tag = match &verify {
        Some(cmd) => {
            let status = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(cmd)
                .output();
            match status {
                Ok(o) if o.status.success() => "ok",
                Ok(_) => {
                    eprintln!("bb registry: verify-cmd failed");
                    std::process::exit(2);
                }
                Err(e) => {
                    eprintln!("bb registry: verify-cmd spawn failed: {}", e);
                    std::process::exit(2);
                }
            }
        }
        None => "untested",
    };
    let line = format!("- {} [{}] {}\n", name, tag, text);
    write_locked(&path, &line, "registry");
    println!("registered {} [{}]", name, tag);
}

fn registry_has(args: &[String]) {
    let mut name = String::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--name" {
            name = args.get(i + 1).cloned().unwrap_or_default();
            i += 2;
        } else {
            i += 1;
        }
    }
    if name.is_empty() {
        eprintln!("bb registry has: --name required");
        std::process::exit(2);
    }
    let path = registry_file(args);
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    let found = content.lines().any(|l| l.starts_with(&format!("- {} ", name)));
    std::process::exit(if found { 0 } else { 1 });
}

fn contains_secret_hex(text: &str) -> bool {
    let mut run = 0;
    for c in text.chars() {
        if c.is_ascii_hexdigit() {
            run += 1;
            if run >= 32 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// O_EXCL lockfile with bounded retries, released on drop (b10tools registry).
fn write_locked(path: &Path, line: &str, topic: &str) {
    let lock = path.with_extension(format!("{}.lock", topic));
    let mut attempts = 0;
    let fd = loop {
        attempts += 1;
        let fd = unsafe {
            libc::open(
                format!("{}\0", lock.display()).as_ptr() as *const i8,
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
                0o600,
            )
        };
        if fd >= 0 {
            break fd;
        }
        if attempts > 50 {
            eprintln!("bb: locked ({} busy)", lock.display());
            std::process::exit(1);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    struct Guard(i32, PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { libc::close(self.0) };
            let _ = std::fs::remove_file(&self.1);
        }
    }
    let _guard = Guard(fd, lock);
    if !path.exists() {
        std::fs::write(path, "").ok();
    }
    util::append_line(path, line.trim_end()).unwrap_or_else(|e| {
        eprintln!("bb: append failed: {}", e);
        std::process::exit(2);
    });
}

pub fn write_cmd(args: &[String]) {
    let mut path: Option<String> = None;
    let mut new = false;
    let mut backup: Option<String> = None;
    let mut allow_empty = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--new" => { new = true; i += 1; }
            "--backup" => { backup = args.get(i + 1).cloned(); i += 2; }
            "--allow-empty" => { allow_empty = true; i += 1; }
            _ => { if path.is_none() { path = Some(args[i].clone()); } i += 1; }
        }
    }
    let path = path.unwrap_or_else(|| {
        eprintln!("usage: bb write [--new] [--backup TOPIC] [--allow-empty] PATH  (content on stdin)");
        std::process::exit(2);
    });
    let dst = util::expand_tilde(&path);
    if std::fs::symlink_metadata(&dst).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        eprintln!("bb write: target is a symlink");
        std::process::exit(2);
    }
    if new && dst.exists() {
        eprintln!("bb write: --new and {} already exists", dst.display());
        std::process::exit(2);
    }
    let mut content = Vec::new();
    std::io::stdin().read_to_end(&mut content).unwrap_or_else(|e| {
        eprintln!("bb write: stdin read failed: {}", e);
        std::process::exit(2);
    });
    if content.len() > WRITE_MAX_INPUT {
        eprintln!("bb write: input too big ({} bytes)", content.len());
        std::process::exit(2);
    }
    if content.is_empty() && !allow_empty {
        eprintln!("bb write: empty content (use --allow-empty to force)");
        std::process::exit(2);
    }
    if let Some(topic) = &backup {
        if dst.exists() {
            let bak = dst.with_file_name(format!(
                "{}.bak-{}",
                dst.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                topic
            ));
            std::fs::copy(&dst, &bak).ok();
        }
    }
    let want = util::sha256_hex(&content);
    let tmp = dst.with_file_name(format!(".{}.tmp-{}", dst.file_name().and_then(|s| s.to_str()).unwrap_or("f"), std::process::id()));
    std::fs::write(&tmp, &content).unwrap_or_else(|e| {
        eprintln!("bb write: temp write failed: {}", e);
        std::process::exit(2);
    });
    let back = std::fs::read(&tmp).unwrap_or_default();
    if util::sha256_hex(&back) != want {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("bb write: temp verify failed");
        std::process::exit(2);
    }
    std::fs::rename(&tmp, &dst).unwrap_or_else(|e| {
        eprintln!("bb write: rename failed: {}", e);
        std::process::exit(2);
    });
    println!("WROTE {} len={} sha256={}", dst.display(), content.len(), want);
}

pub fn cases(args: &[String]) {
    let mut dir: Option<String> = None;
    let mut facts: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--facts" => { facts = args.get(i + 1).cloned(); i += 2; }
            _ => { if dir.is_none() { dir = Some(args[i].clone()); } i += 1; }
        }
    }
    let dir = dir.unwrap_or_else(|| {
        eprintln!("usage: bb cases CASEDIR [--facts FILE]");
        std::process::exit(2);
    });
    let root = util::expand_tilde(&dir);
    if !root.is_dir() {
        eprintln!("bb cases: {} is not a directory", root.display());
        std::process::exit(2);
    }
    // inventory with magic sniffing, output-budgeted (b10tools cases.rs)
    let mut files: Vec<(String, u64)> = Vec::new();
    collect_files(&root, &root, &mut files);
    files.sort();
    let mut out = String::new();
    let mut count = 0;
    for (rel, size) in &files {
        let line = format!("{} {}\n", rel, size);
        if out.len() + line.len() > CASES_LIST_BUDGET {
            let _ = count;
            out.push_str(&format!("... ({} more files)\n", files.len() - count));
            break;
        }
        out.push_str(&line);
        count += 1;
    }
    print!("{}", out);
    if let Some(fpath) = facts {
        let raw = std::fs::read_to_string(util::expand_tilde(&fpath)).unwrap_or_default();
        let fact_block: String = raw
            .lines()
            .filter(|l| l.contains('V') || l.contains("fact"))
            .take(40)
            .collect::<Vec<_>>()
            .join("\n");
        let block = if fact_block.len() > CASES_FACTS_BUDGET {
            fact_block.chars().take(CASES_FACTS_BUDGET).collect::<String>()
        } else {
            fact_block
        };
        let mut missing = 0usize;
        let names: BTreeSet<String> = files.iter().map(|(r, _)| r.clone()).collect();
        println!("--- facts ---");
        // A fact token is a path-like word (contains '/'); check it against the
        // case inventory, then against the facts directory and the filesystem.
        for line in block.lines() {
            for token in line.split_whitespace() {
                let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != '.' && c != '_' && c != '-');
                if !token.contains('/') || token.starts_with('/') {
                    continue;
                }
                let facts_parent = Path::new(&fpath).parent().map(|p| p.to_path_buf());
                let in_facts_dir = facts_parent
                    .map(|p| p.join(token).exists())
                    .unwrap_or(false);
                if names.contains(token) || Path::new(&root).join(token).exists() || in_facts_dir {
                    println!("FACT OK {}", token);
                } else {
                    println!("FACT MISSING {}", token);
                    missing += 1;
                }
            }
        }
        if missing > 0 {
            std::process::exit(1);
        }
    }
}

fn collect_files(root: &Path, cur: &Path, out: &mut Vec<(String, u64)>) {
    if out.len() >= CASES_MAX_FILES {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(cur) {
        for e in rd.filter_map(|e| e.ok()) {
            let path = e.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if meta.is_dir() {
                collect_files(root, &path, out);
            } else {
                out.push((rel, meta.len()));
            }
            if out.len() >= CASES_MAX_FILES {
                return;
            }
        }
    }
}
