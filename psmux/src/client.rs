//! Client: reads state, authenticates, issues one op per line, and can
//! auto-start a detached daemon when the state file is missing or stale.

use crate::proto;
use crate::state;
use crate::state_dir;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

pub struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

fn connect(port: u16, token: &str, timeout: Duration) -> Result<Client, String> {
    let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let auth = json!({ "op": "auth", "token": token });
    writeln!(writer, "{}", auth).map_err(|e| e.to_string())?;
    writer.flush().ok();
    let line = proto::read_line(&mut reader)
        .map_err(|e| e.to_string())?
        .ok_or("psmux: daemon closed during auth")?;
    let reply = proto::parse(&line)?;
    if reply.get("ok").and_then(|o| o.as_bool()) != Some(true) {
        return Err("psmux: daemon auth rejected".to_string());
    }
    Ok(Client { reader, writer })
}

impl Client {
    pub fn request(&mut self, req: Value) -> Result<Value, String> {
        self.writer
            .set_write_timeout(Some(Duration::from_secs(30)))
            .ok();
        writeln!(self.writer, "{}", req).map_err(|e| e.to_string())?;
        self.writer.flush().map_err(|e| e.to_string())?;
        let line = proto::read_line(&mut self.reader)
            .map_err(|e| e.to_string())?
            .ok_or("psmux: daemon closed the connection")?;
        proto::parse(&line)
    }
}

/// Try to connect + ping a live daemon in `dir`.
fn try_connect(dir: &Path, timeout: Duration) -> Option<Client> {
    let st = state::load(dir)?;
    let mut client = connect(st.port, &st.token, timeout).ok()?;
    let reply = client.request(json!({ "op": "ping" })).ok()?;
    if reply.get("pong").and_then(|p| p.as_bool()) == Some(true) {
        Some(client)
    } else {
        None
    }
}

/// Find or start a daemon and return a live client. Auto-start spawns
/// `current_exe() daemon` detached with the same state dir.
pub fn connect_or_start(dir: &Path) -> Result<Client, String> {
    if let Some(c) = try_connect(dir, Duration::from_millis(600)) {
        return Ok(c);
    }
    start_daemon(dir)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last_err = String::from("psmux: daemon did not come up");
    while Instant::now() < deadline {
        if let Some(c) = try_connect(dir, Duration::from_millis(500)) {
            return Ok(c);
        }
        last_err = state::load(dir)
            .map(|_| format!("psmux: daemon at {} not answering", state::state_file(dir).display()))
            .unwrap_or_else(|| "psmux: daemon did not write its state file".into());
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(last_err)
}

pub fn start_daemon(dir: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon").arg(dir);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe { cmd.process_group(0) };
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x00000008;
        let _ = cmd.creation_flags(DETACHED_PROCESS);
    }
    cmd.spawn().map_err(|e| format!("psmux: could not start daemon: {}", e))?;
    Ok(())
}

/// Read the auth token from the daemon's token file.
pub fn read_token(dir: &Path) -> String {
    std::fs::read_to_string(state::token_file(dir))
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Convenience: connect against the default state dir.
pub fn default_client() -> Result<Client, String> {
    connect_or_start(&state_dir())
}

