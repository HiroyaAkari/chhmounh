//! bbjob: background job runner.
//! start NAME -- CMD... | list | kill NAME | wait NAME [SECS] | tail NAME [N]
//! run NAME [--wait S] [--tail N] -- CMD... | selftest

use crate::util::{atomic_write, env_dir, valid_tag};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

fn jobs_dir() -> PathBuf {
    env_dir("BBJOBS_DIR", "~/.chhmounh/jobs")
}

fn job_dir(name: &str) -> PathBuf {
    if !valid_tag(name) {
        crate::util::die("bad job name: use 1-40 chars of A-Za-z0-9_-");
    }
    jobs_dir().join(name)
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("start") => start(&args[1..]),
        Some("list") => list(),
        Some("kill") => kill(&args[1..]),
        Some("wait") => wait(&args[1..]),
        Some("tail") => tail(&args[1..]),
        Some("run") => run_cmd(&args[1..]),
        Some("selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb bbjob start NAME -- CMD... | list | kill NAME | wait NAME [SECS] | tail NAME [N] | run NAME [--wait S] [--tail N] -- CMD... | selftest  (env: BBJOBS_DIR)");
    std::process::exit(2);
}

/// Spawn a detached job via sh so redirection + the exit marker survive us.
fn spawn_job(name: &str, cmd: &[String]) -> Result<PathBuf, String> {
    if !valid_tag(name) {
        return Err("bad job name: use 1-40 chars of A-Za-z0-9_-".to_string());
    }
    let dir = job_dir(name);
    if dir.exists() {
        return Err("job already exists".to_string());
    }
    fs::create_dir_all(&dir).map_err(|e| format!("create: {}", e))?;
    if cmd.is_empty() {
        return Err("empty command".to_string());
    }
    // Run the command via "$@" so quoting stays intact; the exit marker is
    // written even when the command exits nonzero.
    let script = "\"$@\"\nrc=$?\nprintf '%s' \"$rc\" > exit.tmp\nmv exit.tmp exit\n";
    let out_path = dir.join("out.log");
    let out = fs::File::create(&out_path).map_err(|e| format!("out.log: {}", e))?;
    let err = out.try_clone().map_err(|e| format!("out.log: {}", e))?;
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .arg("sh")
        .args(cmd)
        .current_dir(&dir) // exit.tmp/exit land in the job dir
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn: {}", e))?;
    atomic_write(&dir.join("pid"), &format!("{}\n", child.id())).ok();
    atomic_write(&dir.join("cmd"), &format!("{}\n", cmd.join(" "))).ok();
    Ok(dir)
}

fn split_cmd(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut flags: Vec<String> = Vec::new();
    let mut cmd: Vec<String> = Vec::new();
    let mut after = false;
    for a in args {
        if after {
            cmd.push(a.clone());
        } else if a == "--" {
            after = true;
        } else {
            flags.push(a.clone());
        }
    }
    (flags, cmd)
}

fn start(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let (flags, cmd) = split_cmd(&args[1..]);
    if !flags.is_empty() {
        usage();
    }
    let dir = spawn_job(&name, &cmd).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("started {} in {}", name, dir.display());
}

fn list() {
    let dir = jobs_dir();
    if !dir.exists() {
        return;
    }
    let mut names: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name().to_string_lossy().to_string();
        if e.path().join("exit").exists() {
            let rc = fs::read_to_string(e.path().join("exit")).unwrap_or_default().trim().to_string();
            println!("{}\tdone\texit={}", name, rc);
        } else {
            println!("{}\trunning", name);
        }
    }
}

fn kill(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let dir = job_dir(&name);
    let pid = fs::read_to_string(dir.join("pid")).unwrap_or_default().trim().to_string();
    if pid.is_empty() {
        crate::util::die("no pid recorded");
    }
    let s = Command::new("kill").arg(&pid).status();
    println!("kill {} -> {}", pid, s.map(|st| st.success()).unwrap_or(false));
}

fn wait(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let secs: u64 = args.get(1).map(|v| v.parse().unwrap_or(60)).unwrap_or(60);
    let dir = job_dir(&name);
    let exit_path = dir.join("exit");
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !exit_path.exists() {
        if Instant::now() >= deadline {
            println!("timeout");
            std::process::exit(3);
        }
        sleep(Duration::from_millis(100));
    }
    println!("exit={}", fs::read_to_string(&exit_path).unwrap_or_default().trim());
}

fn tail(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let n: usize = args.get(1).map(|v| v.parse().unwrap_or(20)).unwrap_or(20);
    let dir = job_dir(&name);
    let log = fs::read_to_string(dir.join("out.log")).unwrap_or_default();
    let lines: Vec<&str> = log.lines().collect();
    let start = lines.len().saturating_sub(n);
    for l in &lines[start..] {
        println!("{}", l);
    }
}

fn run_cmd(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let mut wait_secs = 60u64;
    let mut tail_n = 20usize;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--wait" => {
                wait_secs = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
                i += 2;
            }
            "--tail" => {
                tail_n = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
                i += 2;
            }
            "--" => {
                rest.extend(args[i + 1..].iter().cloned());
                break;
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }
    spawn_job(&name, &rest).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    wait(&[name.clone(), wait_secs.to_string()]);
    tail(&[name, tail_n.to_string()]);
}

fn selftest() {
    let dir = tempfile::tempdir().expect("tmp");
    std::env::set_var("BBJOBS_DIR", dir.path());
    run_cmd(&[
        "j1".into(),
        "--wait".into(),
        "10".into(),
        "--tail".into(),
        "5".into(),
        "--".into(),
        "/bin/sh".into(),
        "-c".into(),
        "echo hi-from-job; exit 3".into(),
    ]);
    let exit = fs::read_to_string(dir.path().join("j1").join("exit")).unwrap_or_default();
    assert_eq!(exit.trim(), "3");
    let log = fs::read_to_string(dir.path().join("j1").join("out.log")).unwrap();
    assert!(log.contains("hi-from-job"), "{}", log);
    // duplicate name refused
    let dup = spawn_job("j1", &["true".into()]);
    assert!(dup.is_err() && dup.unwrap_err() == "job already exists");
    // bad name refused
    let bad = spawn_job("../evil", &["true".into()]);
    assert!(bad.is_err());
    println!("bbjob selftest ok");
}
