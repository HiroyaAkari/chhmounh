//! In-process daemon tests: state file, session lifecycle, scrollback
//! capture, protocol auth, and the auto-start client path.

use serde_json::{json, Value};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("psmux-it-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct TestDaemon {
    dir: std::path::PathBuf,
    handle: std::thread::JoinHandle<u16>,
}

fn start(tag: &str) -> (TestDaemon, psmux::client::Client) {
    let dir = temp_dir(tag);
    let d2 = dir.clone();
    let handle = std::thread::spawn(move || {
        psmux::daemon::serve(&d2, None).expect("serve");
        0
    });
    // Wait for the state file (daemon bound + wrote it).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while psmux::state::load(&dir).is_none() {
        assert!(std::time::Instant::now() < deadline, "state file never appeared");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let client = psmux::client::connect_or_start(&dir).expect("connect");
    (TestDaemon { dir, handle }, client)
}

fn ok(v: &Value) -> bool {
    v.get("ok").and_then(|o| o.as_bool()).unwrap_or(false)
}

#[test]
fn daemon_writes_state_and_authenticates() {
    let (_d, mut c) = start("state");
    let reply = c.request(json!({ "op": "ping" })).unwrap();
    assert!(ok(&reply));
    assert_eq!(reply.get("pong").and_then(|p| p.as_bool()), Some(true));
}

#[test]
fn wrong_token_is_rejected() {
    let (d, _c) = start("auth");
    let st = psmux::state::load(&d.dir).unwrap();
    let stream = std::net::TcpStream::connect(("127.0.0.1", st.port)).unwrap();
    let mut w = stream.try_clone().unwrap();
    use std::io::Write;
    writeln!(w, "{}", json!({ "op": "auth", "token": "wrong-token-000" })).unwrap();
    let mut r = std::io::BufReader::new(stream);
    let line = psmux::proto::read_line(&mut r).unwrap().unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply.get("ok").and_then(|o| o.as_bool()), Some(false));
}

#[test]
fn session_lifecycle_and_capture() {
    let (_d, mut c) = start("sess");
    let argv = if cfg!(windows) { vec!["cmd".to_string()] } else { vec!["/bin/sh".to_string()] };
    let r = c.request(json!({ "op": "new", "name": "s1", "argv": argv })).unwrap();
    assert!(ok(&r), "new failed: {}", r);
    // duplicate refused
    let dup = c.request(json!({ "op": "new", "name": "s1", "argv": ["/bin/sh"] })).unwrap();
    assert!(!ok(&dup));
    // send + Enter, then capture
    c.request(json!({ "op": "send", "name": "s1", "text": "echo chhmounh-test-line" })).unwrap();
    c.request(json!({ "op": "key", "name": "s1", "key": "Enter" })).unwrap();
    let mut captured = String::new();
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let r = c.request(json!({ "op": "capture", "name": "s1" })).unwrap();
        captured = r.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
        if captured.contains("chhmounh-test-line") {
            break;
        }
    }
    assert!(captured.contains("chhmounh-test-line"), "capture: {:?}", captured);
    // has / list / kill
    let has = c.request(json!({ "op": "has", "name": "s1" })).unwrap();
    assert_eq!(has.get("has").and_then(|h| h.as_bool()), Some(true));
    c.request(json!({ "op": "kill", "name": "s1" })).unwrap();
    let has2 = c.request(json!({ "op": "has", "name": "s1" })).unwrap();
    assert_eq!(has2.get("has").and_then(|h| h.as_bool()), Some(false));
}

#[test]
fn unknown_session_errors_cleanly() {
    let (_d, mut c) = start("missing");
    let r = c.request(json!({ "op": "capture", "name": "ghost" })).unwrap();
    assert!(!ok(&r));
}

#[test]
fn bad_session_name_rejected() {
    let (_d, mut c) = start("badname");
    let r = c
        .request(json!({ "op": "new", "name": "not allowed!", "argv": ["/bin/sh"] }))
        .unwrap();
    assert!(!ok(&r));
}
