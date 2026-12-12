//! CLI: the tmux-subset surface the bridge drives, mapped onto daemon ops.
//!
//! ```text
//! psmux daemon [DIR]                       run the daemon (state in DIR)
//! psmux start                               ensure a daemon is running
//! psmux new-session -d -s NAME [-x N -y N] [--] ARGV...
//! psmux has-session -t NAME                exit 0/1
//! psmux kill-session -t NAME
//! psmux kill-server
//! psmux send-keys -t NAME [-l] [--] KEY... # Enter / C-c / Escape / Tab special
//! psmux capture-pane -t NAME [-p] [-J] [-S -]
//! psmux list-sessions
//! psmmux --selftest
//! ```

use crate::client;
use crate::daemon;
use crate::{state_dir, token_eq};
use serde_json::{json, Value};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("psmux — portable tmux-style multiplexer for Chhmounh_V1");
    eprintln!("usage:");
    eprintln!("  psmux daemon [DIR]                 run the loopback daemon");
    eprintln!("  psmux start                        ensure the daemon is running");
    eprintln!("  psmux new-session -d -s NAME [opts] [--] ARGV...");
    eprintln!("  psmux has-session -t NAME          exit 0 if the session exists");
    eprintln!("  psmux kill-session -t NAME");
    eprintln!("  psmux kill-server                   stop the daemon");
    eprintln!("  psmux send-keys -t NAME [-l] [--] KEY...");
    eprintln!("  psmux capture-pane -t NAME [-p] [-J] [-S -]");
    eprintln!("  psmux list-sessions");
    eprintln!("  psmux --selftest");
    eprintln!("env: CHH_PSMUX_DIR / PSMUX_DIR (default ~/.chhmounh/psmux)");
    std::process::exit(2);
}

pub fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(|s| s.as_str()) {
        None => usage(),
        Some("--selftest") => {
            std::process::exit(selftest());
        }
        Some("daemon") => {
            let dir = argv
                .get(1)
                .map(|d| PathBuf::from(d))
                .unwrap_or_else(state_dir);
            match daemon::serve(&dir, None) {
                Ok(_) => unreachable!("serve returns only on listener error"),
                Err(e) => {
                    eprintln!("psmux: daemon error: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("start") => {
            let dir = state_dir();
            match client::connect_or_start(&dir) {
                Ok(mut c) => match c.request(json!({ "op": "ping" })) {
                    Ok(r) => {
                        println!("psmux: daemon ok ({} sessions)", r.get("sessions").and_then(|n| n.as_i64()).unwrap_or(0));
                    }
                    Err(e) => {
                        eprintln!("psmux: {}", e);
                        std::process::exit(1);
                    }
                },
                Err(e) => {
                    eprintln!("psmux: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some(cmd) => {
            let dir = state_dir();
            let mut cli = match client::connect_or_start(&dir) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("psmux: {}", e);
                    std::process::exit(1);
                }
            };
            let code = dispatch(cmd, &argv[1..], &mut cli);
            std::process::exit(code);
        }
    }
}

fn reply_ok(r: &Value) -> bool {
    r.get("ok").and_then(|o| o.as_bool()).unwrap_or(false)
}

fn dispatch(cmd: &str, rest: &[String], cli: &mut client::Client) -> i32 {
    match cmd {
        "new-session" => {
            let mut name = String::new();
            let mut argv: Vec<String> = Vec::new();
            let mut after_sep = false;
            let mut i = 0;
            while i < rest.len() {
                let a = &rest[i];
                if after_sep {
                    argv.push(a.clone());
                } else {
                    match a.as_str() {
                        "-d" | "-x" | "-y" | "-p" => {
                            // -x/-y take a value; -d is a flag.
                            if a == "-x" || a == "-y" {
                                i += 1; // skip the geometry value
                            }
                        }
                        "-s" => {
                            if i + 1 < rest.len() {
                                name = rest[i + 1].clone();
                                i += 1;
                            }
                        }
                        "--" => after_sep = true,
                        _ => argv.push(a.clone()), // trailing command words (tmux-style)
                    }
                }
                i += 1;
            }
            if argv.is_empty() {
                argv = daemon::default_shell_argv();
            }
            match cli.request(json!({ "op": "new", "name": name, "argv": argv })) {
                Ok(r) => {
                    if reply_ok(&r) {
                        0
                    } else {
                        eprintln!("psmux: {}", r.get("error").and_then(|e| e.as_str()).unwrap_or("error"));
                        1
                    }
                }
                Err(e) => {
                    eprintln!("psmux: {}", e);
                    1
                }
            }
        }
        "has-session" => {
            let name = flag_value(rest, "-t").unwrap_or_default();
            match cli.request(json!({ "op": "has", "name": name })) {
                Ok(r) => {
                    if r.get("has").and_then(|h| h.as_bool()) == Some(true) {
                        0
                    } else {
                        1
                    }
                }
                Err(_) => 1,
            }
        }
        "kill-session" => {
            let name = flag_value(rest, "-t").unwrap_or_default();
            op_and_report(cli, json!({ "op": "kill", "name": name }))
        }
        "kill-server" => {
            let _ = cli.request(json!({ "op": "shutdown" }));
            0
        }
        "send-keys" => {
            let name = flag_value(rest, "-t").unwrap_or_default();
            let literal = rest.iter().any(|a| a == "-l");
            let sep = rest.iter().position(|a| a == "--");
            let keys_start = sep.unwrap_or(0);
            let keys: Vec<&String> = rest
                .iter()
                .skip(keys_start + if sep.is_some() { 1 } else { 0 })
                .filter(|a| *a != "-l" && *a != "-t" && *a != &name && *a != "--")
                .collect();
            if literal {
                let text = keys.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(" ");
                let mut code = 0;
                if !text.is_empty() {
                    code = op_and_report(cli, json!({ "op": "send", "name": name, "text": text }));
                }
                code
            } else {
                // tmux semantics without -l: each argument is a key name; bare
                // words go as literal text without Enter.
                let mut code = 0;
                for key in keys {
                    let op = if daemon::key_bytes(key).is_some() {
                        json!({ "op": "key", "name": name, "key": key })
                    } else {
                        json!({ "op": "send", "name": name, "text": key })
                    };
                    code = op_and_report(cli, op);
                    if code != 0 {
                        break;
                    }
                }
                code
            }
        }
        "capture-pane" => {
            let name = flag_value(rest, "-t").unwrap_or_default();
            match cli.request(json!({ "op": "capture", "name": name })) {
                Ok(r) => {
                    if reply_ok(&r) {
                        let text = r.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        print!("{}", text);
                        0
                    } else {
                        eprintln!(
                            "psmux: {}",
                            r.get("error").and_then(|e| e.as_str()).unwrap_or("error")
                        );
                        1
                    }
                }
                Err(e) => {
                    eprintln!("psmux: {}", e);
                    1
                }
            }
        }
        "list-sessions" => match cli.request(json!({ "op": "list" })) {
            Ok(r) => {
                if let Some(sessions) = r.get("sessions").and_then(|s| s.as_array()) {
                    for s in sessions {
                        let name = s.get("name").and_then(|n| n.as_str()).unwrap_or("?");
                        let alive = if s.get("alive").and_then(|a| a.as_bool()) == Some(true) {
                            "alive"
                        } else {
                            "exited"
                        };
                        let bytes = s.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0);
                        println!("{}: {} bytes ({})", name, bytes, alive);
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("psmux: {}", e);
                1
            }
        },
        _ => usage(),
    }
}

fn flag_value(rest: &[String], flag: &str) -> Option<String> {
    let mut i = 0;
    while i < rest.len() {
        if &rest[i] == flag {
            return rest.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

fn op_and_report(cli: &mut client::Client, req: Value) -> i32 {
    match cli.request(req) {
        Ok(r) => {
            if reply_ok(&r) {
                0
            } else {
                eprintln!("psmux: {}", r.get("error").and_then(|e| e.as_str()).unwrap_or("error"));
                1
            }
        }
        Err(e) => {
            eprintln!("psmux: {}", e);
            1
        }
    }
}

/// In-process selftest: daemon on a temp dir, create a shell session, send a
/// line, capture the output, verify key protocol + scrollback behavior.
fn selftest() -> i32 {
    let dir = std::env::temp_dir().join(format!("psmux-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let handle = std::thread::spawn({
        let dir = dir.clone();
        move || {
            let _ = daemon::serve(&dir, None);
        }
    });
    let mut failures = 0;
    let mut check = |name: &str, ok: bool, detail: &str| {
        if ok {
            println!("ok: {}", name);
        } else {
            failures += 1;
            eprintln!("FAIL: {} ({})", name, detail);
        }
    };

    // wait for the state file
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while crate::state::load(&dir).is_none() {
        if std::time::Instant::now() > deadline {
            eprintln!("FAIL: daemon state file never appeared");
            return 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut cli = match client::connect_or_start(&dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("FAIL: connect: {}", e);
            return 1;
        }
    };

    // ping
    match cli.request(json!({ "op": "ping" })) {
        Ok(r) => check("ping", reply_ok(&r) && r.get("pong") == Some(&json!(true)), "no pong"),
        Err(e) => check("ping", false, &e),
    }

    // new session running a POSIX sh (or cmd on windows)
    let argv: Vec<String> = if cfg!(windows) { vec!["cmd".into()] } else { vec!["/bin/sh".into()] };
    match cli.request(json!({ "op": "new", "name": "selftest", "argv": argv }) ) {
        Ok(r) => check("new-session", reply_ok(&r), &r.to_string()),
        Err(e) => check("new-session", false, &e),
    }

    // duplicate session must be refused
    let dup = cli.request(json!({ "op": "new", "name": "selftest", "argv": ["/bin/sh"] }));
    check("duplicate refused", dup.map(|r| !reply_ok(&r)).unwrap_or(true), "dup allowed");

    // send a line + Enter, wait for output
    let line = "echo chhmounh-psmux-ok";
    let _ = cli.request(json!({ "op": "send", "name": "selftest", "text": line }));
    let _ = cli.request(json!({ "op": "key", "name": "selftest", "key": "Enter" }));
    std::thread::sleep(std::time::Duration::from_millis(700));
    match cli.request(json!({ "op": "capture", "name": "selftest" })) {
        Ok(r) => {
            let text = r.get("text").and_then(|t| t.as_str()).unwrap_or("");
            check("capture", text.contains("chhmounh-psmux-ok"), text);
        }
        Err(e) => check("capture", false, &e),
    }

    // has / list / kill
    let has = cli.request(json!({ "op": "has", "name": "selftest" }));
    check("has-session", has.map(|r| r.get("has") == Some(&json!(true))).unwrap_or(false), "no has");
    let list = cli.request(json!({ "op": "list" }));
    check(
        "list-sessions",
        list.map(|r| {
            r.get("sessions")
                .and_then(|s| s.as_array())
                .map(|a| a.len() == 1)
                .unwrap_or(false)
        })
        .unwrap_or(false),
        "bad list",
    );
    let _ = cli.request(json!({ "op": "kill", "name": "selftest" }));
    let has2 = cli.request(json!({ "op": "has", "name": "selftest" }));
    check("kill-session", has2.map(|r| r.get("has") == Some(&json!(false))).unwrap_or(false), "still there");

    // token equality helper still behaves
    check("token_eq", token_eq("abc", "abc") && !token_eq("abc", "abd"), "eq");

    let _ = cli.request(json!({ "op": "shutdown" }));
    // The daemon exits via process::exit; give it a moment.
    std::thread::sleep(std::time::Duration::from_millis(300));
    drop(handle);

    if failures == 0 {
        println!("psmux selftest ok");
        0
    } else {
        eprintln!("psmux selftest FAILED: {} check(s)", failures);
        1
    }
}
