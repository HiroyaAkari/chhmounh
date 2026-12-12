//! `chh chat` — the opencode-style terminal chat for Chhmounh_V1.
//!
//! Two backends, one UX:
//! * **browser mode** (default): your line travels CLI -> chh-hub ->
//!   extension -> typed into the ChatGPT/Claude/Gemini page; the assistant
//!   reply is captured and streamed back (`chat-delta` frames while
//!   generating, one `chat-reply` frame on completion). Full design in
//!   docs/DESIGN-TRAFFIC.md.
//! * **tap mode** (`--tap provider`): direct OpenAI-compatible API via
//!   chhaitap with SSE streaming — no browser needed.
//!
//! Terminal handling: raw mode via termios (libc) when stdin is a TTY so
//! input and streaming output coexist; falls back to plain line input when
//! stdin is a pipe (scripted use, tests). Every prompt/reply is appended to
//! the JSONL memory system live.
//!
//! Slash commands: /help /agent NAME /tap PROVIDER /mode /mem /fs <cmd...>
//! /history [N] /quit

use crate::memory;
use crate::util::{env_or2, now_epoch};
use chhhub::ws;
use serde_json::{json, Value};
use std::io::BufReader;
use std::net::TcpStream;
use std::time::Duration;

const HELP: &str = r#"
commands:
  /help                 this help
  /agent NAME           talk to a different browser agent (default agent1)
  /tap PROVIDER         switch to direct AI-tap mode (chh aitap list)
  /browser              back to browser-page mode
  /mem [N]              recent memory events for the current agent
  /fs <cmd...>          run a chh fs command (ls, cd, read, ...)
  /history [N]          print the conversation tail (from memory)
  /quit                 exit
"#;

pub fn run(args: &[String]) {
    let mut agent = "agent1".to_string();
    let mut tap: Option<String> = None;
    let mut timeout: u64 = 300;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent" | "-a" => {
                agent = args.get(i + 1).cloned().unwrap_or_default();
                i += 1;
            }
            "--tap" | "-t" => {
                tap = args.get(i + 1).cloned();
                i += 1;
            }
            "--timeout" => {
                timeout = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(300).clamp(10, 900);
                i += 1;
            }
            other => {
                eprintln!("unknown flag: {}", other);
                eprintln!("usage: chh chat [--agent NAME] [--tap PROVIDER] [--timeout SECS]");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let interactive = is_tty(0);
    println!(
        "chh chat — {} mode, agent \"{}\". /help for commands. /quit exits.",
        if tap.is_some() { "tap" } else { "browser" },
        agent
    );
    if !interactive {
        eprintln!("(stdin is not a TTY: line mode; end input with EOF/Ctrl-D)");
    }

    if let Some(provider) = tap.as_ref() {
        return tap_loop(provider, &agent, interactive);
    }
    browser_loop(&agent, timeout, interactive);
}

fn is_tty(fd: i32) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

/* ---------------- shared helpers ---------------- */

fn prompt_line(agent: &str) -> String {
    format!("\x1b[36m{}\x1b[0m> ", agent)
}

/// Read one line from stdin. Raw mode: reads bytes one at a time and renders
/// an editable line (backspace, Ctrl-C aborts, Enter submits). Line mode:
/// plain read_line; None on EOF.
struct Input {
    raw: Option<RawTerm>,
    buffer: String,
}

impl Input {
    fn new(interactive: bool) -> Input {
        let raw = if interactive { RawTerm::enable() } else { None };
        Input { raw, buffer: String::new() }
    }
    /// Returns None on EOF / quit.
    fn read(&mut self) -> Option<String> {
        if self.raw.is_none() {
            let mut line = String::new();
            match std::io::stdin().read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {
                    print!("{}", prompt_line("chh"));
                    let text = line.trim_end_matches('\n').trim_end_matches('\r').to_string();
                    println!("{}", text);
                    return Some(text);
                }
                Err(_) => return None,
            }
        }
        // Raw mode: byte-at-a-time editor.
        self.buffer.clear();
        print!("{}", prompt_line("chh"));
        std::io::Write::flush(&mut std::io::stdout()).ok();
        loop {
            let mut byte = [0u8; 1];
            use std::io::Read;
            if std::io::stdin().read(&mut byte).unwrap_or(0) == 0 {
                println!();
                return None;
            }
            match byte[0] {
                b'\r' | b'\n' => {
                    println!();
                    let text = self.buffer.trim().to_string();
                    return Some(text);
                }
                0x7f | 0x08 => {
                    if self.buffer.pop().is_some() {
                        print!("\x08 \x08");
                        std::io::Write::flush(&mut std::io::stdout()).ok();
                    }
                }
                0x03 => {
                    // Ctrl-C: clear the line; empty line + Ctrl-C exits.
                    if self.buffer.is_empty() {
                        println!("^C");
                        return None;
                    }
                    self.buffer.clear();
                    print!("\r\x1b[K");
                    print!("{}", prompt_line("chh"));
                    std::io::Write::flush(&mut std::io::stdout()).ok();
                }
                0x04 => {
                    println!("^D");
                    return None;
                }
                c if (0x20..0x7f).contains(&c) => {
                    let ch = c as char;
                    self.buffer.push(ch);
                    print!("{}", ch);
                    std::io::Write::flush(&mut std::io::stdout()).ok();
                }
                _ => {} // arrow keys etc: swallow escape sequences byte-wise
            }
        }
    }
    fn close(&mut self) {
        self.raw = None; // RawTerm restores on Drop
    }
}

struct RawTerm {
    saved: libc::termios,
}

impl RawTerm {
    fn enable() -> Option<RawTerm> {
        unsafe {
            let mut saved = std::mem::zeroed::<libc::termios>();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return None;
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            raw.c_oflag |= libc::OPOST; // keep output processing for \n
            if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(RawTerm { saved })
        }
    }
}

impl Drop for RawTerm {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.saved);
        }
    }
}

fn record(agent: &str, kind: &str, text: &str) {
    let meta = json!({ "src": "chat" });
    let _ = memory::append_event(agent, kind, text, meta);
}

/* ---------------- browser mode ---------------- */

struct HubConn {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    rng: u64,
    agent: String,
}

impl HubConn {
    fn open(agent: &str) -> Result<HubConn, String> {
        let port: u16 = env_or2("CHH_HUB_PORT", "BB_HUB_PORT")
            .and_then(|p| p.parse().ok())
            .unwrap_or(8788);
        let token = env_or2("CHH_HUB_TOKEN", "BB_HUB_TOKEN")
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                let p = crate::util::home().join(".chhmounh").join("token");
                std::fs::read_to_string(p)
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            });
        if token.is_empty() {
            return Err("hub token missing (create ~/.chhmounh/token or run the installer)".into());
        }
        let mut stream =
            TcpStream::connect(("127.0.0.1", port)).map_err(|_| "could not connect to chh-hub (is it running?)".to_string())?;
        stream.set_read_timeout(Some(Duration::from_millis(400))).ok();
        let mut rng = ws::rng_seed();
        ws::client_handshake(&mut stream, port, &mut rng).map_err(|e| e.to_string())?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut conn = HubConn { stream, reader, rng, agent: agent.to_string() };
        let _ = conn.send(&json!({ "kind": "login", "name": "cli", "token": token }));
        let reply = conn.recv()?;
        match reply.get("kind").and_then(|k| k.as_str()) {
            Some("login-ok") => Ok(conn),
            Some("error") => Err(reply["error"].as_str().unwrap_or("hub rejected").to_string()),
            _ => Err("hub closed during login".into()),
        }
    }
    fn send(&mut self, frame: &Value) -> Result<(), String> {
        ws::write_text(&mut self.stream, &frame.to_string(), true, &mut self.rng).map_err(|e| e.to_string())
    }
    fn recv(&mut self) -> Result<Value, String> {
        self.stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut sink = std::io::sink();
        loop {
            match ws::read_message(&mut self.reader, &mut sink, false, true, &mut self.rng) {
                Ok(ws::Incoming::Text(raw)) => {
                    return serde_json::from_slice(&raw).map_err(|e| e.to_string())
                }
                Ok(ws::Incoming::Closed) => return Err("hub closed the connection".into()),
                Err(e) => {
                    let lower = e.to_string().to_lowercase();
                    if lower.contains("timed out") || lower.contains("would block") {
                        continue; // heartbeat tick
                    }
                    return Err(e.to_string());
                }
            }
        }
    }
    /// Non-blocking-ish receive with short timeout; None = no frame this tick.
    fn poll(&mut self) -> Option<Value> {
        let mut sink = std::io::sink();
        match ws::read_message(&mut self.reader, &mut sink, false, true, &mut self.rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice(&raw).ok(),
            Ok(ws::Incoming::Closed) => None,
            Err(_) => None, // timeout ticks
        }
    }
}

fn browser_loop(agent: &str, timeout_secs: u64, interactive: bool) {
    let mut conn = match HubConn::open(agent) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("chh chat: {} — start it with `chh-hub` or the installer service", e);
            std::process::exit(1);
        }
    };
    let mut input = Input::new(interactive);
    let mut agent = agent.to_string();
    let mut seq: u64 = 0;
    println!("connected to chh-hub. Say something, or /help.");
    while let Some(line) = input.read() {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('/') {
            match slash_command(&line, &mut agent, &mut input) {
                Some(()) => continue,
                None => break,
            }
        }
        seq += 1;
        let id = format!("chat-{}", seq);
        let ok = conn
            .send(&json!({
                "kind": "msg", "to": agent, "id": id, "origin": "chat",
                "payload": { "t": "chat", "text": line, "reply": true },
            }))
            .is_ok();
        if !ok {
            eprintln!("(hub connection lost; reconnecting)");
            conn = match HubConn::open(&agent) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("reconnect failed: {}", e);
                    break;
                }
            };
        }
        record(&agent, "prompt", &line);
        println!(
            "\x1b[33m{} …\x1b[0m (waiting up to {} s; Ctrl-C cancels the wait)",
            agent, timeout_secs
        );
        match wait_reply(&mut conn, &id, &agent, timeout_secs, &mut input) {
            Reply::Done(text) => {
                record(&agent, "reply", &text);
                println!("\n\x1b[32m{}\x1b[0m", text);
            }
            Reply::Timeout => println!("\x1b[31m(timeout: no reply within {} s — is the agent/browser page up?)\x1b[0m", timeout_secs),
            Reply::Error(e) => println!("\x1b[31m({})\x1b[0m", e),
            Reply::Cancelled => println!("\x1b[31m(cancelled)\x1b[0m"),
        }
    }
    input.close();
    println!("bye");
}

enum Reply {
    Done(String),
    Timeout,
    Error(String),
    Cancelled,
}

/// Wait for chat-delta / chat-reply / error frames, streaming deltas live.
/// Ctrl-C during the wait cancels (returns Cancelled) without killing chat.
fn wait_reply(conn: &mut HubConn, id: &str, agent: &str, timeout_secs: u64, input: &mut Input) -> Reply {
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
    let mut shown = String::new();
    let interactive = input.raw.is_some();
    let mut cancelled = false;
    loop {
        if std::time::Instant::now() >= deadline {
            return Reply::Timeout;
        }
        // In raw mode, check for Ctrl-C between frames.
        if interactive {
            if cancelled {
                return Reply::Cancelled;
            }
        }
        if let Some(frame) = conn.poll() {
            let kind = frame.get("kind").and_then(|k| k.as_str()).unwrap_or("");
            let matches_id = frame.get("id").and_then(|i| i.as_str()) == Some(id);
            let payload = &frame["payload"];
            match kind {
                "send" if matches_id => match payload.get("t").and_then(|t| t.as_str()).unwrap_or("") {
                    "chat-delta" => {
                        let delta = payload.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        print!("{}", delta);
                        std::io::Write::flush(&mut std::io::stdout()).ok();
                        shown.push_str(delta);
                    }
                    "chat-reply" => {
                        let text = payload.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                        if text.len() > shown.len() {
                            print!("{}", &text[shown.len().min(text.len())..]);
                            std::io::Write::flush(&mut std::io::stdout()).ok();
                        }
                        return Reply::Done(if shown.is_empty() { text } else { shown });
                    }
                    "error" => return Reply::Error(payload.get("error").and_then(|e| e.as_str()).unwrap_or("error").to_string()),
                    _ => {}
                },
                "nack" | "error" => {
                    let msg = frame.get("reason").or(frame.get("error")).and_then(|e| e.as_str()).unwrap_or("hub error");
                    return Reply::Error(msg.to_string());
                }
                _ => {}
            }
            continue;
        }
        // No frame this tick: in raw mode, poll a Ctrl-C byte.
        if interactive {
            let mut byte = [0u8; 1];
            use std::io::Read;
            set_nonblocking_stdin(true);
            let n = std::io::stdin().read(&mut byte).unwrap_or(0);
            set_nonblocking_stdin(false);
            if n == 1 && byte[0] == 0x03 {
                print!("\n(cancelled; type /quit to exit)\n");
                return Reply::Cancelled;
            }
        }
        let _ = agent; // agent only affects labels
    }
}

#[cfg(unix)]
fn set_nonblocking_stdin(on: bool) {
    unsafe {
        let mut flags = libc::fcntl(0, libc::F_GETFL);
        if on {
            flags |= libc::O_NONBLOCK;
        } else {
            flags &= !libc::O_NONBLOCK;
        }
        libc::fcntl(0, libc::F_SETFL, flags);
    }
}

#[cfg(not(unix))]
fn set_nonblocking_stdin(_on: bool) {}

/// Returns Some(()) to continue, None to quit.
fn slash_command(line: &str, agent: &mut String, _input: &mut Input) -> Option<()> {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    match cmd {
        "/help" | "/h" | "/?" => print!("{}", HELP),
        "/quit" | "/exit" | "/q" => return None,
        "/agent" => {
            *agent = parts.next().unwrap_or("agent1").to_string();
            println!("talking to {}", agent);
        }
        "/browser" => println!("already in browser mode"),
        "/tap" => {
            println!("switching backends mid-session is not supported; restart with --tap PROVIDER");
        }
        "/mem" => {
            let n: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(8);
            memory::run(&["show".into(), agent.clone(), n.to_string()]);
        }
        "/history" => {
            let n: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(10);
            memory::run(&["show".into(), agent.clone(), n.to_string()]);
        }
        "/fs" => {
            let rest: Vec<String> = parts.map(|s| s.to_string()).collect();
            if rest.is_empty() {
                println!("usage: /fs ls | /fs cd DIR | /fs read FILE ...");
            } else {
                crate::fsmem::run(&rest);
            }
        }
        other => println!("unknown command {} — /help", other),
    }
    Some(())
}

/* ---------------- tap mode ---------------- */

fn tap_loop(provider: &str, agent: &str, interactive: bool) {
    let cfg = match chhaitap::resolve(provider, None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("chh chat: tap \"{}\" not usable: {} — see `chh aitap list`", provider, e);
            std::process::exit(2);
        }
    };
    println!(
        "provider: {} model: {} base: {}",
        cfg.name, cfg.model, cfg.base_url
    );
    let mut history: Vec<chhaitap::chat::ChatMessage> = Vec::new();
    let mut input = Input::new(interactive);
    let mut agent = agent.to_string();
    while let Some(line) = input.read() {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('/') {
            match slash_command(&line, &mut agent, &mut input) {
                Some(()) => continue,
                None => break,
            }
        }
        record(&agent, "prompt", &line);
        history.push(chhaitap::chat::ChatMessage::user(line));
        let opts = chhaitap::chat::AskOptions {
            stream: true,
            timeout: Some(Duration::from_secs(180)),
            ..Default::default()
        };
        print!("\x1b[32m");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let collected = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let collected_writer = collected.clone();
        let result = chhaitap::chat::ask(
            &cfg,
            &history,
            &opts,
            &move |delta| {
                if let Ok(mut c) = collected_writer.lock() {
                    c.push_str(delta);
                }
                print!("{}", delta);
                let _ = std::io::Write::flush(&mut std::io::stdout());
            },
            &|_| {},
        );
        let collected = collected.lock().map(|c| c.clone()).unwrap_or_default();
        println!("\x1b[0m");
        match result {
            Ok(r) => {
                let text = if r.text.is_empty() { collected.clone() } else { r.text };
                record(&agent, "reply", &text);
                history.push({
                let mut m = chhaitap::chat::ChatMessage::user(text);
                m.role = "assistant".into();
                m
            });
            }
            Err(e) => {
                eprintln!("\x1b[31mtap error: {}\x1b[0m", tap_error(&e));
                history.pop();
            }
        }
    }
    input.close();
    println!("bye");
}

fn tap_error(e: &chhaitap::chat::AskError) -> String {
    use chhaitap::chat::AskError;
    match e {
        AskError::Config(m) => format!("config: {}", m),
        AskError::Network(m) => format!("network: {}", m),
        AskError::Provider { status, message } => format!("provider {}: {}", status, message),
        AskError::Empty => "empty stream".into(),
    }
}

/* ---------------- selftest (line mode over pipes) ---------------- */

pub fn selftest() {
    // Non-interactive tap path with a bogus provider must fail cleanly.
    let cfg = chhaitap::resolve("definitely-not-a-provider", None);
    assert!(cfg.is_err());
    // The hub connection path fails cleanly without a hub.
    match HubConn::open("agent1") {
        Ok(_) => panic!("a hub was listening during selftest?"),
        Err(err) => assert!(!err.is_empty()),
    }
    println!("ok: chat selftest (tap resolution, hub connection failure path)");
}

#[allow(dead_code)]
fn unused_now_epoch() -> i64 {
    now_epoch()
}
