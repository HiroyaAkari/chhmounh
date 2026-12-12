//! bblock: file-lock tool.
//! run PATH [--wait SECS] -- CMD... | append FILE TEXT... | status PATH | selftest

use crate::util::{env_dir, sha1_hex};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn lock_dir() -> PathBuf {
    env_dir("BBLOCK_DIR", ".chhmounh/locks")
}

pub fn lock_path(path: &str) -> PathBuf {
    lock_dir().join(format!("{}.lock", sha1_hex(path.as_bytes())))
}

pub const EMPTY_SHA1: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";

/// Try to acquire the lock for `path`. Returns the lock file we hold.
/// Busy-waits up to `wait` seconds, then errors with the live wording.
pub fn acquire(path: &str, wait: u64) -> Result<PathBuf, String> {
    let lp = lock_path(path);
    fs::create_dir_all(lp.parent().unwrap()).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(wait);
    loop {
        match fs::OpenOptions::new().write(true).create_new(true).open(&lp) {
            Ok(mut f) => {
                let body = format!("{}\n{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
                let _ = f.write_all(body.as_bytes());
                return Ok(lp);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Stale lock: older than 600 s is considered dead.
                if let Ok(md) = fs::metadata(&lp) {
                    if let Ok(mtime) = md.modified() {
                        let age = SystemTime::now().duration_since(mtime).map(|d| d.as_secs()).unwrap_or(0);
                        if age > 600 {
                            let _ = fs::remove_file(&lp);
                            continue;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err("lock busy".to_string());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn release(lp: &PathBuf) {
    let _ = fs::remove_file(lp);
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("run") => run_locked(&args[1..]),
        Some("append") => append(&args[1..]),
        Some("status") => status(&args[1..]),
        Some("selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb bblock run PATH [--wait SECS] -- CMD... | append FILE TEXT... | status PATH | selftest  (env: BBLOCK_DIR)");
    std::process::exit(2);
}

fn run_locked(args: &[String]) {
    // Grammar: PATH [--wait SECS] -- CMD...
    let mut path: Option<String> = None;
    let mut wait = 10u64;
    let mut cmd: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--wait" {
            wait = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
            i += 2;
            continue;
        }
        if a == "--" {
            cmd = args[i + 1..].to_vec();
            break;
        }
        if path.is_none() {
            path = Some(a.clone());
        }
        i += 1;
    }
    let path = match path {
        Some(p) => p,
        None => usage(),
    };
    if cmd.is_empty() {
        usage();
    }
    let lp = acquire(&path, wait).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let status = Command::new(&cmd[0]).args(&cmd[1..]).status();
    release(&lp);
    match status {
        Ok(s) if s.code().is_some() => std::process::exit(s.code().unwrap()),
        Ok(_) => std::process::exit(0),
        Err(e) => crate::util::die(&format!("{}: {}", cmd[0], e)),
    }
}

fn append(args: &[String]) {
    let file = args.first().cloned().unwrap_or_else(|| usage());
    let text = args[1..].join(" ");
    if text.is_empty() {
        usage();
    }
    let lp = acquire(&file, 5).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let result = crate::util::append_line(&crate::util::expand_tilde(&file), &text);
    release(&lp);
    result.unwrap_or_else(|e| crate::util::die(&e.to_string()));
}

fn status(args: &[String]) {
    let path = args.first().cloned().unwrap_or_else(|| usage());
    let lp = lock_path(&path);
    match fs::read_to_string(&lp) {
        Ok(body) => {
            let pid = body.lines().next().unwrap_or("?").to_string();
            println!("locked by pid {}", pid);
        }
        Err(_) => println!("free"),
    }
}

fn selftest() {
    let dir = tempfile::tempdir().expect("tmp");
    std::env::set_var("BBLOCK_DIR", dir.path());
    let lp = acquire("test.lock", 0).expect("acquire");
    assert_eq!(sha1_hex(b""), EMPTY_SHA1);
    // Second acquire must fail immediately.
    let second = acquire("test.lock", 0);
    assert!(second.is_err() && second.unwrap_err() == "lock busy");
    status(&["test.lock".to_string()]);
    release(&lp);
    let again = acquire("test.lock", 0);
    assert!(again.is_ok());
    release(&again.unwrap());
    // append round trip under the lock.
    let file = dir.path().join("note.md");
    let fstr = file.display().to_string();
    append(&[fstr.clone(), "line".into()]);
    append(&[fstr.clone(), "two".into()]);
    let body = fs::read_to_string(&file).unwrap();
    assert_eq!(body, "line\ntwo\n");
    println!("bblock selftest ok");
}
