//! bbsess: throwaway tmux sessions (tmux -L <socket>).
//! start NAME [DIR] | send NAME TEXT | key NAME KEY | read NAME [N]
//! list | kill NAME | selftest

use crate::util::valid_tag;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

const SOCKET: &str = "bb";

fn tmux() -> Command {
    let mut c = Command::new("tmux");
    c.arg("-L").arg(std::env::var("BBSESS_SOCK").unwrap_or_else(|_| SOCKET.to_string()));
    c
}

fn session_exists(name: &str) -> bool {
    tmux().args(["has-session", "-t", name]).status().map(|s| s.success()).unwrap_or(false)
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("start") => start(&args[1..]),
        Some("send") => send(&args[1..]),
        Some("key") => key(&args[1..]),
        Some("read") => read(&args[1..]),
        Some("list") => list(),
        Some("kill") => kill(&args[1..]),
        Some("selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb bbsess start NAME [DIR] | send NAME TEXT | key NAME enter|esc|tab|backspace|ctrl+f|ctrl+a | read NAME [N] | list | kill NAME | selftest");
    std::process::exit(2);
}

fn check_name(name: &str) {
    if !valid_tag(name) {
        crate::util::die("bad session name");
    }
}

fn start(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    check_name(&name);
    if session_exists(&name) {
        println!("exists {}", name);
        return;
    }
    let mut cmd = tmux();
    cmd.args(["new-session", "-d", "-s", &name, "-x", "200", "-y", "50"]);
    if let Some(dir) = args.get(1) {
        cmd.arg("-c").arg(dir);
    }
    cmd.args(["/bin/bash", "--norc", "--noprofile"]);
    let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session_exists(&name) {
        if Instant::now() >= deadline {
            crate::util::die("tmux session did not become ready");
        }
        sleep(Duration::from_millis(100));
    }
    if !ok {
        println!("started {} (with warnings)", name);
    } else {
        println!("started {}", name);
    }
}

fn send(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let text = args[1..].join(" ");
    if text.is_empty() {
        usage();
    }
    let ok = tmux().args(["send-keys", "-t", &name, "-l", "--", &text]).status().map(|s| s.success()).unwrap_or(false);
    if !ok {
        crate::util::die("tmux send failed");
    }
    println!("sent");
}

fn key(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let k = args.get(1).cloned().unwrap_or_else(|| usage());
    let tmux_key = match k.as_str() {
        "enter" => "Enter",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "backspace" => "BSpace",
        "ctrl+f" | "ctrl-f" => "C-f",
        "ctrl+a" | "ctrl-a" => "C-a",
        other => crate::util::die(&format!("unknown key: {}", other)),
    };
    let ok = tmux().args(["send-keys", "-t", &name, tmux_key]).status().map(|s| s.success()).unwrap_or(false);
    if !ok {
        crate::util::die("tmux key failed");
    }
    println!("key {}", k);
}

fn read(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let n: i64 = args.get(1).map(|v| v.parse().unwrap_or(50)).unwrap_or(50);
    let out = tmux()
        .args(["capture-pane", "-p", "-J", "-S", &format!("-{}", n), "-t", &name])
        .output()
        .unwrap_or_else(|e| crate::util::die(&e.to_string()));
    print!("{}", String::from_utf8_lossy(&out.stdout));
}

fn list() {
    let out = tmux().args(["list-sessions"]).output().unwrap_or_else(|_| crate::util::die("tmux binary not found in PATH"));
    print!("{}", String::from_utf8_lossy(&out.stdout));
}

fn kill(args: &[String]) {
    let name = args.first().cloned().unwrap_or_else(|| usage());
    let ok = tmux().args(["kill-session", "-t", &name]).status().map(|s| s.success()).unwrap_or(false);
    println!("kill {} -> {}", name, ok);
}

fn selftest() {
    if !crate::util::on_path("tmux") {
        println!("bbsess selftest skip (tmux not found in PATH)");
        return;
    }
    let name = format!("bbtest{}", std::process::id());
    start(&[name.clone(), "/tmp".into()]);
    assert!(session_exists(&name));
    send(&[name.clone(), "echo bb-ok > /tmp/bb-sess-test.txt".into()]);
    key(&[name.clone(), "enter".into()]);
    sleep(Duration::from_millis(400));
    let out = tmux().args(["capture-pane", "-p", "-J", "-S", "-10", "-t", &name]).output().expect("capture");
    assert!(String::from_utf8_lossy(&out.stdout).contains("bb-ok"));
    kill(&[name.clone()]);
    assert!(!session_exists(&name));
    let _ = std::fs::remove_file("/tmp/bb-sess-test.txt");
    println!("bbsess selftest ok");
}
