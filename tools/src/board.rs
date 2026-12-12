//! board: task board under BB_BOARD_DIR (default ~/.chhmounh/board).
//! add "TITLE" [OWNER] | set ID STATUS [NOTE] | list [STATUS] | show ID
//! owner ID AGENT | delete ID | clear | selftest

use crate::util::{env_dir, now_epoch, valid_tag};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

pub const STATUSES: [&str; 5] = ["todo", "doing", "blocked", "done", "dropped"];

fn board_dir() -> PathBuf {
    env_dir("BB_BOARD_DIR", "~/.chhmounh/board")
}

fn checked_dir() -> Result<PathBuf, String> {
    let d = board_dir();
    if d.exists() {
        if d.is_symlink() {
            return Err("board dir is a symlink".to_string());
        }
    } else {
        return Err("board dir does not exist (create it first)".to_string());
    }
    Ok(d)
}

fn valid_owner(owner: &str) -> bool {
    owner == "none" || (owner.starts_with("agent") && owner[5..].parse::<u32>().map(|n| (1..=20).contains(&n)).unwrap_or(false))
}

fn read_task(dir: &PathBuf, id: &str) -> Option<Value> {
    crate::util::read_json(&dir.join(format!("{}.json", id)))
}

fn write_task(dir: &PathBuf, id: &str, task: &Value) -> Result<(), String> {
    crate::util::write_json(&dir.join(format!("{}.json", id)), task)
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("add") => add(&args[1..]),
        Some("set") => set(&args[1..]),
        Some("list") => list(&args[1..]),
        Some("show") => show(&args[1..]),
        Some("owner") => owner(&args[1..]),
        Some("delete") => delete(&args[1..]),
        Some("clear") => clear(),
        Some("selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb board add \"TITLE\" [OWNER] | set ID STATUS [NOTE] | list [STATUS] | show ID | owner ID AGENT | delete ID | clear  (env: BB_BOARD_DIR)");
    std::process::exit(2);
}

fn next_id(dir: &PathBuf) -> String {
    let mut max = 0u32;
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(n) = name.strip_suffix(".json").and_then(|b| b.strip_prefix('T')) {
                if let Ok(v) = n.parse::<u32>() {
                    max = max.max(v);
                }
            }
        }
    }
    format!("T{:03}", max + 1)
}

fn add(args: &[String]) {
    let title = args.first().cloned().unwrap_or_else(|| usage());
    if title.trim().is_empty() {
        crate::util::die("empty title");
    }
    let owner = args.get(1).cloned().unwrap_or_else(|| "none".into());
    if !valid_owner(&owner) {
        crate::util::die("owner must be agent1..agent20 or none");
    }
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let id = next_id(&dir);
    let task = json!({
        "id": id,
        "title": title,
        "owner": owner,
        "status": "todo",
        "note": "",
        "created": now_epoch(),
    });
    write_task(&dir, &id, &task).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("{} {}", id, title);
}

fn set(args: &[String]) {
    let id = args.first().cloned().unwrap_or_else(|| usage());
    let status = args.get(1).cloned().unwrap_or_else(|| usage());
    if !STATUSES.contains(&status.as_str()) {
        crate::util::die(&format!("status must be one of {}", STATUSES.join(", ")));
    }
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let mut task = read_task(&dir, &id).unwrap_or_else(|| crate::util::die("unknown id"));
    task["status"] = json!(status);
    if let Some(note) = args.get(2) {
        task["note"] = json!(note);
    }
    write_task(&dir, &id, &task).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("{} {}", id, task["status"].as_str().unwrap_or("?"));
}

fn list(args: &[String]) {
    let filter = args.first().cloned();
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") && name.starts_with('T') && valid_tag(&name[..name.len() - 5]) {
                ids.push(name[..name.len() - 5].to_string());
            }
        }
    }
    ids.sort();
    for id in ids {
        if let Some(t) = read_task(&dir, &id) {
            let status = t["status"].as_str().unwrap_or("?");
            if let Some(f) = &filter {
                if f != status {
                    continue;
                }
            }
            println!("{}\t{}\t{}\t{}\t{}", id, status, t["owner"].as_str().unwrap_or("none"), t["title"].as_str().unwrap_or(""), t["note"].as_str().unwrap_or(""));
        }
    }
}

fn show(args: &[String]) {
    let id = args.first().cloned().unwrap_or_else(|| usage());
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let t = read_task(&dir, &id).unwrap_or_else(|| crate::util::die("unknown id"));
    println!("{}", serde_json::to_string_pretty(&t).unwrap_or_default());
}

fn owner(args: &[String]) {
    let id = args.first().cloned().unwrap_or_else(|| usage());
    let who = args.get(1).cloned().unwrap_or_else(|| usage());
    if !valid_owner(&who) {
        crate::util::die("owner must be agent1..agent20 or none");
    }
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let mut t = read_task(&dir, &id).unwrap_or_else(|| crate::util::die("unknown id"));
    t["owner"] = json!(who);
    write_task(&dir, &id, &t).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("{} owner {}", id, who);
}

fn delete(args: &[String]) {
    let id = args.first().cloned().unwrap_or_else(|| usage());
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    fs::remove_file(dir.join(format!("{}.json", id))).unwrap_or_else(|_| crate::util::die("unknown id"));
    println!("deleted {}", id);
}

fn clear() {
    let dir = checked_dir().unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let mut n = 0;
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") && name.starts_with('T') {
                let _ = fs::remove_file(e.path());
                n += 1;
            }
        }
    }
    println!("cleared {} task(s)", n);
}

fn selftest() {
    let dir = tempfile::tempdir().expect("tmp").into_path();
    std::env::set_var("BB_BOARD_DIR", dir.join("missing"));
    // missing dir -> Err, no exit
    assert!(checked_dir().is_err());
    std::env::set_var("BB_BOARD_DIR", &dir);
    std::fs::create_dir_all(board_dir()).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    // capture stdout of the helpers is overkill; call and check files instead.
    add(&["write the report".into()]);
    let id = format!("T{:03}", 1);
    assert!(dir.join(format!("{}.json", id)).exists());
    set(&[id.clone(), "blocked".into(), "waiting on creds".into()]);
    let t = read_task(&dir, &id).unwrap();
    assert_eq!(t["status"], "blocked");
    assert_eq!(t["note"], "waiting on creds");
    owner(&[id.clone(), "agent4".into()]);
    assert_eq!(read_task(&dir, &id).unwrap()["owner"], "agent4");
    assert!(valid_owner("agent20"));
    assert!(!valid_owner("agent21"));
    assert!(!valid_owner("agentx"));
    add(&["second".into()]);
    assert!(dir.join("T002.json").exists());
    delete(&[id.clone()]);
    assert!(!dir.join(format!("{}.json", id)).exists());
    clear();
    assert!(!dir.join("T002.json").exists());
    let _ = buf.len();
    println!("board selftest ok");
}
