//! tokmeter + tokpanel: token usage meter and its HTTP sidecar.
//! tokmeter est TEXT | add AGENT [LIMIT] | feed AGENT USED [LIMIT]
//!   | status [AGENT] | reset AGENT | --selftest
//! tokpanel [--port 8790]  (serves /api/agents from tokmeter state)

use crate::util::{env_dir, now_epoch};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;

fn meter_dir() -> PathBuf {
    env_dir("TOKMETER_DIR", "~/.chhmounh/tokmeter")
}

fn state_path() -> PathBuf {
    meter_dir().join("overrides.json")
}

type State = BTreeMap<String, Value>;

fn load_state() -> State {
    crate::util::read_json(&state_path())
        .and_then(|v| serde_json::from_value::<State>(v).ok())
        .unwrap_or_default()
}

fn save_state(state: &State) {
    let v = serde_json::to_value(state).unwrap_or(Value::Null);
    crate::util::write_json(&state_path(), &v).unwrap_or_else(|e| crate::util::die(&e.to_string()));
}

/// Character estimate for token metering: ASCII counts 1 per 4 chars,
/// CJK/Khmer and other wide scripts count 2 per char (matches the live
/// "estimate two khmer chars" selftest convention).
pub fn est_units(text: &str) -> u64 {
    let mut units = 0u64;
    for c in text.chars() {
        if is_wide(c) {
            units += 2;
        } else {
            units += 1;
        }
    }
    units / 4 + if units % 4 > 0 { 1 } else { 0 }
}

fn is_wide(c: char) -> bool {
    let u = c as u32;
    (0x1100..=0x11FF).contains(&u)   // hangul jamo
        || (0x2E80..=0xA4CF).contains(&u)   // CJK radicals..yi
        || (0xAC00..=0xD7AF).contains(&u)   // hangul syllables
        || (0xF900..=0xFAFF).contains(&u)   // CJK compat
        || (0xFE30..=0xFE4F).contains(&u)   // CJK compat forms
        || (0xFF00..=0xFF60).contains(&u)   // fullwidth
        || (0x1780..=0x17FF).contains(&u)   // khmer
        || (0x3000..=0x303F).contains(&u)   // CJK punctuation
        || (0x1E00..=0x1EFF).contains(&u) && false // latin ext reserved
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("est") => {
            let text = args[1..].join(" ");
            println!("{}", est_units(&text));
        }
        Some("add") => {
            let agent = args.get(1).cloned().unwrap_or_else(|| usage());
            let limit: u64 = args.get(2).map(|v| v.parse().unwrap_or(2000)).unwrap_or(2000);
            let mut state = load_state();
            state.insert(agent.clone(), json!({ "used": 0, "limit": limit, "updated": now_epoch() }));
            save_state(&state);
            println!("{} 0/{} 0%", agent, limit);
        }
        Some("feed") => {
            let agent = args.get(1).cloned().unwrap_or_else(|| usage());
            let used: u64 = args.get(2).and_then(|v| v.parse::<u64>().ok()).unwrap_or_else(|| usage());
            let limit: u64 = args.get(3).map(|v| v.parse().unwrap_or(2000)).unwrap_or(2000);
            let mut state = load_state();
            state.insert(agent.clone(), json!({ "used": used, "limit": limit, "updated": now_epoch() }));
            save_state(&state);
            status_agent(&state, &agent);
        }
        Some("status") => {
            let state = load_state();
            match args.get(1) {
                Some(agent) => status_agent(&state, agent),
                None => {
                    for agent in state.keys() {
                        status_agent(&state, agent);
                    }
                }
            }
        }
        Some("reset") => {
            let agent = args.get(1).cloned().unwrap_or_else(|| usage());
            let mut state = load_state();
            if let Some(e) = state.get_mut(&agent) {
                e["used"] = json!(0);
                e["updated"] = json!(now_epoch());
                save_state(&state);
                status_agent(&state, &agent);
            } else {
                crate::util::die("unknown agent");
            }
        }
        Some("--selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb tokmeter est TEXT | add AGENT [LIMIT] | feed AGENT USED [LIMIT] | status [AGENT] | reset AGENT | --selftest");
    std::process::exit(2);
}

fn status_agent(state: &State, agent: &str) {
    match state.get(agent) {
        Some(e) => {
            let used = e["used"].as_u64().unwrap_or(0);
            let limit = e["limit"].as_u64().unwrap_or(2000).max(1);
            let pct = used * 100 / limit;
            println!("{} {}/{} {}%", agent, used, limit, pct);
        }
        None => {
            println!("{} stale 0/2000 0%", agent);
        }
    }
}

fn selftest() {
    let tmp = tempfile::tempdir().expect("tmp");
    std::env::set_var("TOKMETER_DIR", tmp.path());
    let mut state = State::new();
    state.insert("agent1".into(), json!({ "used": 234, "limit": 2000, "updated": now_epoch() }));
    save_state(&state);
    let loaded = load_state();
    assert_eq!(loaded["agent1"]["used"], 234);
    assert_eq!(est_units("hello world"), 3); // 11 ascii chars -> ceil(11/4)
    assert_eq!(est_units("你好"), 1);        // two wide chars -> 4 units -> 1
    assert_eq!(est_units("a"), 1);
    assert_eq!(est_units(""), 0);
    println!("tokmeter selftest ok");
}

/* ---------------- tokpanel ---------------- */

pub fn tokpanel(args: &[String]) {
    let mut port = 8790u16;
    if let Some(p) = args.iter().position(|a| a == "--port") {
        port = args.get(p + 1).and_then(|v| v.parse().ok()).unwrap_or(8790);
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| crate::util::die(&format!("bind: {}", e)));
    println!("tokpanel listening on 127.0.0.1:{}", port);
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            handle_http(s);
        }
    }
}

fn handle_http(stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    // Drain headers.
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) if line.trim().is_empty() => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let mut w = stream;
    if request_line.starts_with("GET /api/agents") {
        let state = load_state();
        let now = now_epoch();
        let mut agents = Vec::new();
        for (name, e) in &state {
            let used = e["used"].as_u64().unwrap_or(0);
            let limit = e["limit"].as_u64().unwrap_or(2000).max(1);
            let updated = e["updated"].as_i64().unwrap_or(0);
            let status = if now - updated > 300 { "stale" } else { "ok" };
            agents.push(json!({ "name": name, "percent": used * 100 / limit, "used": used, "limit": limit, "status": status }));
        }
        let body = json!({ "agents": agents }).to_string();
        let _ = write!(&mut w, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
    } else {
        let body = "<!doctype html><html><head><title>Token meter</title></head><body><h1>Token meter</h1><p>GET /api/agents</p></body></html>";
        let _ = write!(&mut w, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
    }
    let _ = w.flush();
}
