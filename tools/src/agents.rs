//! Agent-facing tools: setmode, memnote, hand, status, watch, ask.

use crate::util::{env_dir, iso_now, now_epoch};
use chhhub::server::{health_check, Entry};
use chhhub::ws;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::BufReader;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

pub const MODES: [&str; 7] = ["ctf", "builder", "auditor", "psychology", "designer", "leader", "maintainer"];

fn hub_dir() -> PathBuf {
    crate::util::env_dir2("CHH_HUB_DIR", "BB_HUB_DIR", "~/.chhmounh/hub")
}

fn hub_token() -> String {
    std::env::var("CHH_HUB_TOKEN")
        .or_else(|_| std::env::var("BB_HUB_TOKEN"))
        .ok()
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.trim().to_string())
        .unwrap_or_else(|| {
        fs::read_to_string(home_token_file())
            .unwrap_or_default()
            .trim()
            .to_string()
    })
}

fn home_token_file() -> PathBuf {
    crate::util::home().join(".chhmounh/token")
}

fn hub_port() -> u16 {
    std::env::var("CHH_HUB_PORT")
        .or_else(|_| std::env::var("BB_HUB_PORT"))
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8788)
}

pub fn modes_path() -> PathBuf {
    hub_dir().join("modes.json")
}

/* ---------------- setmode ---------------- */

pub fn setmode(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("show") => show_modes(),
        Some("clear") => clear_mode(&args[1..]),
        _ => set_mode(args),
    }
}

fn show_modes() {
    match crate::util::read_json(&modes_path()) {
        Some(Value::Object(m)) => {
            for (k, v) in m {
                println!("{}\t{}", k, v.as_str().unwrap_or("?"));
            }
        }
        _ => println!("(no modes set)"),
    }
}

fn clear_mode(args: &[String]) {
    let agent = args.first().cloned().unwrap_or_else(|| usage_setmode());
    let path = modes_path();
    let mut m = match crate::util::read_json(&path) {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    m.remove(&agent);
    crate::util::write_json(&path, &Value::Object(m)).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("cleared {}", agent);
}

fn set_mode(args: &[String]) {
    let agent = args.first().cloned().unwrap_or_else(|| usage_setmode());
    let mode = args.get(1).cloned().unwrap_or_else(|| usage_setmode());
    if !MODES.contains(&mode.as_str()) {
        crate::util::die(&format!("mode must be one of {}", MODES.join(", ")));
    }
    let path = modes_path();
    let mut m = match crate::util::read_json(&path) {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    m.insert(agent.clone(), json!(mode));
    crate::util::write_json(&path, &Value::Object(m)).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("{} -> {}", agent, mode);
}

fn usage_setmode() -> ! {
    eprintln!("usage: bb setmode AGENT MODE | clear AGENT | show   (modes: {})", MODES.join(", "));
    std::process::exit(2);
}

/* ---------------- memnote ---------------- */

pub fn memnote(args: &[String]) {
    let entry = args.join(" ");
    if entry.trim().is_empty() {
        crate::util::die("empty note");
    }
    let path = hub_dir().join("memnotes.log");
    crate::util::append_line(&path, &format!("{} {}", iso_now(), entry)).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("noted");
}

/* ---------------- hand ---------------- */

pub fn hand(args: &[String]) {
    let path = hub_dir().join("hand.json");
    match args.first().map(String::as_str) {
        None | Some("list") => {
            match crate::util::read_json(&path) {
                Some(v) => println!("current: {}", v["current"].as_str().unwrap_or("none")),
                None => println!("current: none"),
            }
        }
        Some("clear") => {
            let _ = fs::remove_file(&path);
            println!("cleared");
        }
        Some(name) => {
            let v = json!({ "current": name, "since": now_epoch() });
            crate::util::write_json(&path, &v).unwrap_or_else(|e| crate::util::die(&e.to_string()));
            println!("hand -> {}", name);
        }
    }
}

/* ---------------- status ---------------- */

pub fn load_registry(path: Option<&PathBuf>) -> BTreeMap<String, Entry> {
    let p = path.cloned().unwrap_or_else(|| hub_dir().join("status.json"));
    crate::util::read_json(&p)
        .and_then(|v| serde_json::from_value::<BTreeMap<String, Entry>>(v).ok())
        .unwrap_or_default()
}

pub fn status(args: &[String]) {
    let mut file: Option<PathBuf> = None;
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            other => file = Some(PathBuf::from(other)),
        }
    }
    let reg = load_registry(file.as_ref());
    let now = now_epoch();
    let mut online = 0usize;
    for (name, e) in &reg {
        if e.online {
            online += 1;
        }
        if as_json {
            println!("{}", json!({ "name": name, "online": e.online, "state": e.state, "note": e.note, "last_seen": e.last_seen, "det_seen": e.det_seen }));
        } else {
            println!("{}\t{}\t{}\t{}", name, if e.online { "online" } else { "offline" }, e.state, e.note);
        }
    }
    let problems = health_check(&reg, now);
    for (name, why) in &problems {
        println!("WARN {}: {}", name, why);
    }
    println!("checked {} online agent(s), {} problem(s)", online, problems.len());
}

/* ---------------- watch ---------------- */

pub fn watch(args: &[String]) {
    let mut once = false;
    let mut interval = std::env::var("BB_WATCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30u64);
    let mut file: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--once" => once = true,
            "--interval" => {
                interval = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(30);
                i += 1;
            }
            other => file = Some(PathBuf::from(other)),
        }
        i += 1;
    }
    let mut last: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let reg = load_registry(file.as_ref());
        let problems = health_check(&reg, now_epoch());
        for (name, why) in &problems {
            let key = format!("{}:{}", name, why);
            if last.get(name).map(|p| p != &key).unwrap_or(true) {
                println!("{}", json!({ "ts": iso_now(), "ev": "status", "name": name, "state": "problem", "note": why }));
            }
            last.insert(name.clone(), key);
        }
        // Healthy again transitions.
        for name in reg.keys() {
            if !problems.iter().any(|(n, _)| n == name) && last.contains_key(name) {
                println!("{}", json!({ "ts": iso_now(), "ev": "status", "name": name, "state": "ok", "note": "" }));
                last.remove(name);
            }
        }
        if once {
            break;
        }
        std::thread::sleep(Duration::from_secs(interval));
    }
}

/* ---------------- ask (hub client) ---------------- */

struct HubConn {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    rng: u64,
}

impl HubConn {
    fn open(port: u16, token: &str, name: &str) -> Result<HubConn, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|_| "timeout before connecting to the hub".to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut rng = ws::rng_seed();
        ws::client_handshake(&mut stream, port, &mut rng).map_err(|e| e.to_string())?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut c = HubConn { stream, reader, rng };
        let _ = c.send(&json!({ "kind": "login", "name": name, "token": token }));
        let reply = c.recv_map()?;
        match reply.get("kind").and_then(|k| k.as_str()) {
            Some("login-ok") => Ok(c),
            Some("error") => Err(reply["error"].as_str().unwrap_or("hub rejected the login").to_string()),
            _ => Err("hub closed the connection during login".to_string()),
        }
    }
    fn send(&mut self, frame: &Value) -> Result<(), String> {
        ws::write_text(&mut self.stream, &frame.to_string(), true, &mut self.rng).map_err(|e| e.to_string())
    }
    fn recv_map(&mut self) -> Result<Value, String> {
        let mut sink = std::io::sink();
        match ws::read_message(&mut self.reader, &mut sink, false, true, &mut self.rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice(&raw).map_err(|e| e.to_string()),
            Ok(ws::Incoming::Closed) => Err("hub closed the connection".to_string()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn set_timeout(&mut self, secs: u64) {
        self.stream.set_read_timeout(Some(Duration::from_secs(secs))).ok();
    }
}

pub fn ask(args: &[String]) {
    let agent = args.first().cloned().unwrap_or_else(|| {
        eprintln!("usage: bb ask AGENT PROMPT [TIMEOUT_SECONDS]");
        std::process::exit(2);
    });
    let prompt = args.get(1).cloned().unwrap_or_else(|| {
        eprintln!("usage: bb ask AGENT PROMPT [TIMEOUT_SECONDS]");
        std::process::exit(2);
    });
    let timeout: u64 = args.get(2).map(|v| v.parse().unwrap_or(120)).unwrap_or(120);
    if timeout == 0 {
        crate::util::die("timeout must be a number > 0");
    }
    let port = hub_port();
    let token = hub_token();
    if token.is_empty() {
        crate::util::die("hub token file is empty/unreadable");
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout);
    let mut conn = HubConn::open(port, &token, "cli").unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let id = format!("cli-{}", now_epoch());
    conn.send(&json!({ "kind": "msg", "to": agent, "id": id, "payload": { "t": "prompt", "text": prompt } }))
        .unwrap_or_else(|e| crate::util::die(&e.to_string()));
    loop {
        if std::time::Instant::now() >= deadline {
            println!("timeout waiting for {}", agent);
            std::process::exit(3);
        }
        conn.set_timeout(1);
        match conn.recv_map() {
            Ok(frame) => {
                let kind = frame.get("kind").and_then(|k| k.as_str()).unwrap_or("");
                if kind == "nack" || kind == "error" {
                    println!("{}", frame["reason"].as_str().or(frame["error"].as_str()).unwrap_or("hub error"));
                    std::process::exit(1);
                }
                let matches_id = frame["id"].as_str().map(|i| i == id).unwrap_or(false);
                if kind == "send" && matches_id && frame["from"].as_str() == Some(agent.as_str()) {
                    let payload = &frame["payload"];
                    if payload["t"] == "run-result" {
                        println!("{}", serde_json::to_string_pretty(payload).unwrap_or_default());
                    } else {
                        println!("{}", payload["text"].as_str().unwrap_or(&payload.to_string()));
                    }
                    return;
                }
            }
            Err(e) => {
                // 1 s read timeouts are the poll heartbeat, not failures.
                let lower = e.to_lowercase();
                if lower.contains("timed out") || lower.contains("would block") || lower.contains("temporarily unavailable") {
                    continue;
                }
                println!("{}", e);
                std::process::exit(1);
            }
        }
    }
}
