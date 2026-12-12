//! The psmux daemon: loopback TCP server + session registry.
//!
//! Sessions are piped child processes. Each session owns a bounded scrollback
//! (stdout + stderr interleaved) and a stdin handle shared behind a mutex so
//! `send-keys`/special keys can write to it. A reaper updates liveness.

use crate::proto;
use crate::scroll::Scrollback;
use crate::state;
use crate::{random_token, state_dir, token_eq};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SCROLLBACK_CAP: usize = 512 * 1024;

struct Session {
    name: String,
    child: Mutex<Child>,
    scroll: Arc<Mutex<Scrollback>>,
    stdin: Mutex<Option<std::process::ChildStdin>>,
    started: i64,
}

struct Registry {
    sessions: BTreeMap<String, Arc<Session>>,
}

/// Special key bytes recognized by `send-keys` without `-l`.
pub fn key_bytes(key: &str) -> Option<&'static str> {
    match key {
        "Enter" | "Enter\n" | "Return" => Some("\n"),
        "C-c" | "C-C" => Some("\u{3}"),
        "C-d" => Some("\u{4}"),
        "C-z" => Some("\u{1a}"),
        "C-\\" => Some("\u{1c}"),
        "Escape" | "Esc" => Some("\u{1b}"),
        "Tab" => Some("\t"),
        "BTab" => Some("\u{1b}[Z"),
        "Space" => Some(" "),
        "Backspace" | "BSpace" => Some("\u{7f}"),
        _ => None,
    }
}

fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn spawn_session(name: &str, argv: &[String]) -> Result<Session, String> {
    if argv.is_empty() {
        return Err("psmux: new-session needs a program (or use the default shell)".into());
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Detach from the client's process group on unix so killing the caller
    // never takes the session down with it.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe { cmd.process_group(0) };
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        let _ = cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {}", argv[0], e))?;
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    let stdin = child.stdin.take().ok_or("no stdin pipe")?;
    let scroll = Arc::new(Mutex::new(Scrollback::new(SCROLLBACK_CAP)));
    let pump_out = {
        let scroll = scroll.clone();
        std::thread::Builder::new()
            .name(format!("psmux-r-{}", name))
            .spawn(move || pump(stdout, scroll))
            .map_err(|e| e.to_string())?
    };
    let _pump_err = {
        let scroll = scroll.clone();
        std::thread::Builder::new()
            .name(format!("psmux-re-{}", name))
            .spawn(move || pump(stderr, scroll))
            .map_err(|e| e.to_string())?
    };
    let _ = pump_out;
    Ok(Session {
        name: name.to_string(),
        child: Mutex::new(child),
        scroll,
        stdin: Mutex::new(Some(stdin)),
        started: now_epoch(),
    })
}

fn pump<R: Read>(mut stream: R, scroll: Arc<Mutex<Scrollback>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
                if let Ok(mut s) = scroll.lock() {
                    s.push_str(&text);
                }
            }
        }
    }
}

fn write_stdin(session: &Session, bytes: &[u8]) -> Result<(), String> {
    let mut guard = session.stdin.lock().map_err(|_| "stdin poisoned")?;
    match guard.as_mut() {
        Some(w) => w
            .write_all(bytes)
            .and_then(|_| w.flush())
            .map_err(|e| format!("stdin write failed: {}", e)),
        None => Err("session stdin is closed".into()),
    }
}

fn capture(session: &Session) -> String {
    session.scroll.lock().map(|s| s.text().to_string()).unwrap_or_default()
}

fn is_alive(session: &Session) -> bool {
    match session.child.lock() {
        Ok(mut c) => matches!(c.try_wait(), Ok(None)),
        Err(_) => false,
    }
}

/// Serve until `shutdown` op or the listener errors. Blocking; call in a
/// dedicated thread when embedding (see tests).
pub fn serve(dir: &std::path::Path, argv_shell: Option<Vec<String>>) -> std::io::Result<u16> {
    std::fs::create_dir_all(dir)?;
    let token = random_token();
    state::write_token(dir, &token).map_err(std::io::Error::other)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    state::save(
        dir,
        &state::DaemonState { port, token: token.clone(), pid: std::process::id() },
    )
    .map_err(std::io::Error::other)?;
    let registry = Arc::new(Mutex::new(Registry { sessions: BTreeMap::new() }));
    // Optional auto-created default session (used by `psmux start -s NAME`).
    if let Some(argv) = argv_shell {
        let name = std::env::var("PSMUX_BOOT_SESSION").unwrap_or_else(|_| "chhmounh".into());
        if let Ok(sess) = spawn_session(&name, &argv) {
            registry.lock().unwrap().sessions.insert(name, Arc::new(sess));
        }
    }
    eprintln!("psmux: daemon on 127.0.0.1:{} (state: {})", port, dir.display());
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        if !peer.starts_with("127.0.0.1:") && !peer.starts_with("[::1]:") {
            continue;
        }
        let registry = registry.clone();
        let token = token.clone();
        let dir = dir.to_path_buf();
        std::thread::Builder::new()
            .name("psmux-conn".into())
            .spawn(move || {
                let _ = handle_conn(stream, registry, &token, &dir);
            })
            .ok();
    }
    Ok(port)
}

fn handle_conn(
    mut stream: TcpStream,
    registry: Arc<Mutex<Registry>>,
    token: &str,
    dir: &std::path::Path,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(600)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;

    // --- auth handshake ---
    let first = match proto::read_line(&mut reader)? {
        Some(line) if !line.trim().is_empty() => line,
        _ => return Ok(()),
    };
    let auth = proto::parse(&first).unwrap_or(Value::Null);
    let got = auth.get("token").and_then(|t| t.as_str()).unwrap_or("");
    if auth.get("op").and_then(|o| o.as_str()) != Some(proto::OP_AUTH) || !token_eq(got, token) {
        let _ = writeln!(writer, "{}", proto::reply_err("psmux: auth failed"));
        return Ok(());
    }
    let _ = writeln!(writer, "{}", proto::reply_ok(json!({})));

    // --- request loop ---
    while let Some(line) = proto::read_line(&mut reader)? {
        if line.trim().is_empty() {
            continue;
        }
        let req = match proto::parse(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(writer, "{}", proto::reply_err(&e));
                continue;
            }
        };
        let op = req.get("op").and_then(|o| o.as_str()).unwrap_or("");
        let reply = match op {
            "ping" => {
                let n = registry.lock().map(|r| r.sessions.len()).unwrap_or(0);
                proto::reply_ok(json!({ "pong": true, "sessions": n, "pid": std::process::id() }))
            }
            "new" => {
                let name = req.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                let argv: Vec<String> = req
                    .get("argv")
                    .and_then(|a| a.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                match valid_name(&name) {
                    Err(e) => proto::reply_err(&e),
                    Ok(()) => {
                        let mut reg = registry.lock().unwrap();
                        if reg.sessions.contains_key(&name) {
                            proto::reply_err("psmux: duplicate session")
                        } else {
                            match spawn_session(&name, &argv) {
                                Ok(sess) => {
                                    reg.sessions.insert(name, Arc::new(sess));
                                    proto::reply_ok(json!({}))
                                }
                                Err(e) => proto::reply_err(&e),
                            }
                        }
                    }
                }
            }
            "has" => {
                let name = req.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let has = registry
                    .lock()
                    .map(|r| r.sessions.contains_key(name))
                    .unwrap_or(false);
                proto::reply_ok(json!({ "has": has }))
            }
            "list" => {
                let reg = registry.lock().unwrap();
                let sessions: Vec<Value> = reg
                    .sessions
                    .values()
                    .map(|s| {
                        json!({
                            "name": s.name,
                            "alive": is_alive(s),
                            "started": s.started,
                            "bytes": s.scroll.lock().map(|x| x.bytes()).unwrap_or(0),
                        })
                    })
                    .collect();
                proto::reply_ok(json!({ "sessions": sessions }))
            }
            "send" => {
                let name = req.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let text = req.get("text").and_then(|t| t.as_str()).unwrap_or("");
                with_session(&registry, name, |s| write_stdin(s, text.as_bytes()))
            }
            "key" => {
                let name = req.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let key = req.get("key").and_then(|k| k.as_str()).unwrap_or("");
                let bytes = key_bytes(key).map(|b| b.as_bytes().to_vec());
                with_session_bytes(&registry, name, bytes)
            }
            "capture" => {
                let name = req.get("name").and_then(|n| n.as_str()).unwrap_or("");
                match find(&registry, name) {
                    Some(s) => proto::reply_ok(json!({ "text": capture(&s) })),
                    None => proto::reply_err(&format!("psmux: no session {:?}", name)),
                }
            }
            "kill" => {
                let name = req.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let removed = registry.lock().unwrap().sessions.remove(name);
                if let Some(s) = removed {
                    if let Ok(mut c) = s.child.lock() {
                        let _ = c.kill();
                    }
                    proto::reply_ok(json!({}))
                } else {
                    proto::reply_err(&format!("psmux: no session {:?}", name))
                }
            }
            "shutdown" => {
                let _ = writeln!(writer, "{}", proto::reply_ok(json!({ "bye": true })));
                state::clear(dir);
                std::process::exit(0);
            }
            _ => proto::reply_err("psmux: unknown op"),
        };
        let _ = writeln!(writer, "{}", reply);
        let _ = writer.flush();
    }
    Ok(())
}

fn valid_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err("psmux: session name must be 1..64 [A-Za-z0-9_-]".into())
    }
}

fn find(registry: &Arc<Mutex<Registry>>, name: &str) -> Option<Arc<Session>> {
    registry.lock().unwrap().sessions.get(name).cloned()
}

fn with_session<F: FnOnce(&Session) -> Result<(), String>>(
    registry: &Arc<Mutex<Registry>>,
    name: &str,
    f: F,
) -> String {
    match find(registry, name) {
        Some(s) => match f(&s) {
            Ok(()) => proto::reply_ok(json!({})),
            Err(e) => proto::reply_err(&e),
        },
        None => proto::reply_err(&format!("psmux: no session {:?}", name)),
    }
}

fn with_session_bytes(
    registry: &Arc<Mutex<Registry>>,
    name: &str,
    bytes: Option<Vec<u8>>,
) -> String {
    match bytes {
        Some(bytes) => with_session(registry, name, |s| write_stdin(s, &bytes)),
        None => proto::reply_err("psmux: unknown key name"),
    }
}

/// Default session program when none is passed: POSIX sh on unix, cmd on
/// Windows (PowerShell users can pass it explicitly).
pub fn default_shell_argv() -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd".into()]
    } else {
        vec!["/bin/sh".into()]
    }
}
