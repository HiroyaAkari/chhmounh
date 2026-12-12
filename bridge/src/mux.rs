//! Mux — the multiplexer backend abstraction behind TmuxBridge.
//!
//! Backends, in detection order:
//! 1. **tmux** (Linux/macOS) — the v1.x execution model, unchanged.
//! 2. **psmux** — the bundled portable multiplexer (same CLI surface).
//! 3. **plain** — zero-dependency fallback: the session shell itself runs as
//!    a piped child of the host process (no multiplexer at all). Output is
//!    accumulated in memory; C-c maps to a child SIGINT/kill.
//!
//! `CHH_MUX` (or legacy `BB_MUX`) forces a backend: "tmux" | "psmux" |
//! "plain". The bridge tests fake tmux by putting a `tmux` binary first on
//! PATH, which detection still honors.

use crate::platform;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// Portable subprocess result for mux operations (no platform-specific
/// ExitStatus construction).
pub struct MuxOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub success: bool,
}

impl MuxOutput {
    fn from_output(out: &std::process::Output) -> MuxOutput {
        MuxOutput {
            stdout: out.stdout.clone(),
            stderr: out.stderr.clone(),
            success: out.status.success(),
        }
    }
    fn fake(stdout: &[u8], success: bool) -> MuxOutput {
        MuxOutput { stdout: stdout.to_vec(), stderr: Vec::new(), success }
    }
}

const PLAIN_SCROLLBACK_CAP: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Backend {
    Tmux(String),
    Psmux(String),
    Plain,
}

impl Backend {
    pub fn label(&self) -> &'static str {
        match self {
            Backend::Tmux(_) => "tmux",
            Backend::Psmux(_) => "psmux",
            Backend::Plain => "plain",
        }
    }
}

pub struct Mux {
    pub backend: Backend,
    plain: Mutex<PlainSession>,
}

struct PlainSession {
    child: Option<Child>,
    stdin: Option<std::process::ChildStdin>,
    scroll: Arc<Mutex<String>>,
}

impl Default for PlainSession {
    fn default() -> Self {
        PlainSession { child: None, stdin: None, scroll: Arc::new(Mutex::new(String::new())) }
    }
}

impl Mux {
    /// Detect a backend: explicit env override, then tmux, then psmux, then
    /// plain. Never fails — plain always works.
    pub fn detect() -> Mux {
        let forced = std::env::var("CHH_MUX")
            .or_else(|_| std::env::var("BB_MUX"))
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let backend = if forced == "tmux" {
            Backend::Tmux("tmux".into())
        } else if forced == "psmux" {
            Backend::Psmux(platform::which("psmux").unwrap_or_else(|| "psmux".into()))
        } else if forced == "plain" {
            Backend::Plain
        } else if !forced.is_empty() {
            // Unknown value: treat as a binary name (e.g. a custom tmux path).
            Backend::Tmux(forced)
        } else if cfg!(windows) {
            // Windows first choice: the bundled psmux; plain if not built.
            match platform::which("psmux") {
                Some(path) => Backend::Psmux(path),
                None => Backend::Plain,
            }
        } else {
            match platform::which("tmux") {
                Some(path) => Backend::Tmux(path),
                None => match platform::which("psmux") {
                    Some(path) => Backend::Psmux(path),
                    None => Backend::Plain,
                },
            }
        };
        Mux { backend, plain: Mutex::new(PlainSession::default()) }
    }

    /// Execute one tmux-style operation. `args` are exactly the argv shapes
    /// TmuxBridge emits. Returns a process-Output-shaped result so the
    /// existing `check`/stdout plumbing is untouched.
    pub fn exec(&self, args: &[&str]) -> Result<MuxOutput, String> {
        match &self.backend {
            Backend::Tmux(bin) | Backend::Psmux(bin) => {
                let out = Command::new(bin)
                    .args(args)
                    .output()
                    .map_err(|e| format!("{} {} failed: {}", bin, args.join(" "), e))?;
                Ok(MuxOutput::from_output(&out))
            }
            Backend::Plain => self.plain_exec(args),
        }
    }

    fn plain_exec(&self, args: &[&str]) -> Result<MuxOutput, String> {
        let op = args.first().copied().unwrap_or("");
        match op {
            "has-session" => {
                let name = flag_value(args, "-t");
                let mut guard = self.plain.lock().map_err(|_| "plain mux poisoned")?;
                let has = guard
                    .child
                    .as_mut()
                    .map(|c| matches!(c.try_wait(), Ok(None)))
                    .unwrap_or(false);
                let _ = name; // single implicit session
                Ok(MuxOutput::fake(&[], has))
            }
            "new-session" => {
                // Shape: new-session -d -s NAME [-x N -y N] [--] SHELL_ARGV...
                // Flags are consumed; any remaining words are the session
                // program (tmux-style trailing command).
                let mut shell_argv: Vec<String> = Vec::new();
                let mut after_sep = false;
                let mut i = 1;
                while i < args.len() {
                    let a = args[i];
                    if after_sep {
                        shell_argv.push(a.to_string());
                    } else if a == "--" {
                        after_sep = true;
                    } else {
                        match a {
                            "-d" | "-p" => {}
                            "-x" | "-y" | "-s" => {
                                i += 1; // consume the flag's value
                            }
                            _ => shell_argv.push(a.to_string()),
                        }
                    }
                    i += 1;
                }
                if shell_argv.is_empty() {
                    shell_argv = platform::session_shell_argv();
                }
                self.plain_spawn(&shell_argv)
            }
            "send-keys" => {
                // Shapes: send-keys -t S -l -- TEXT | send-keys -t S KEY
                let literal = args.iter().any(|a| *a == "-l");
                let sep = args.iter().position(|a| *a == "--");
                let tail_start = sep.map(|i| i + 1).unwrap_or(2);
                let tail: Vec<&str> = args[tail_start..].to_vec();
                let mut guard = self.plain.lock().map_err(|_| "plain mux poisoned")?;
                let stdin = match guard.stdin.as_mut() {
                    Some(w) => w,
                    None => return Err("plain mux: session stdin closed".into()),
                };
                if literal {
                    let text = tail.join(" ");
                    stdin
                        .write_all(text.as_bytes())
                        .and_then(|_| stdin.flush())
                        .map_err(|e| e.to_string())?;
                } else {
                    for key in tail {
                        let bytes: &[u8] = match key {
                            "Enter" | "Return" => b"\n",
                            "C-c" => b"\x03",
                            "Escape" => b"\x1b",
                            "Tab" => b"\t",
                            "Backspace" => b"\x7f",
                            other => {
                                stdin
                                    .write_all(other.as_bytes())
                                    .and_then(|_| stdin.flush())
                                    .map_err(|e| e.to_string())?;
                                continue;
                            }
                        };
                        stdin
                            .write_all(bytes)
                            .and_then(|_| stdin.flush())
                            .map_err(|e| e.to_string())?;
                    }
                }
                Ok(MuxOutput::fake(&[], true))
            }
            "capture-pane" => {
                let guard = self.plain.lock().map_err(|_| "plain mux poisoned")?;
                let text = guard
                    .scroll
                    .lock()
                    .map(|s| s.clone())
                    .unwrap_or_default();
                Ok(MuxOutput::fake(text.as_bytes(), true))
            }
            "kill-session" => {
                let mut guard = self.plain.lock().map_err(|_| "plain mux poisoned")?;
                if let Some(mut c) = guard.child.take() {
                    let _ = c.kill();
                }
                guard.stdin = None;
                Ok(MuxOutput::fake(&[], true))
            }
            _ => Err(format!("plain mux: unsupported op {:?}", op)),
        }
    }

    fn plain_spawn(&self, shell_argv: &[String]) -> Result<MuxOutput, String> {
        if shell_argv.is_empty() {
            return Err("plain mux: no session shell".into());
        }
        let mut cmd = Command::new(&shell_argv[0]);
        cmd.args(&shell_argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {}", shell_argv[0], e))?;
        let stdout = child.stdout.take().ok_or("no stdout pipe")?;
        let stderr = child.stderr.take().ok_or("no stderr pipe")?;
        let stdin = child.stdin.take().ok_or("no stdin pipe")?;
        let scroll = Arc::new(Mutex::new(String::new()));
        let scroll_out = scroll.clone();
        let scroll_err = scroll.clone();
        std::thread::Builder::new()
            .name("chh-plain-read-out".into())
            .spawn(move || pump(stdout, scroll_out))
            .map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("chh-plain-read-err".into())
            .spawn(move || pump(stderr, scroll_err))
            .map_err(|e| e.to_string())?;
        let mut guard = self.plain.lock().map_err(|_| "plain mux poisoned")?;
        // Kill any previous session child before replacing it.
        if let Some(mut old) = guard.child.take() {
            let _ = old.kill();
        }
        guard.child = Some(child);
        guard.stdin = Some(stdin);
        guard.scroll = scroll;
        Ok(MuxOutput::fake(&[], true))
    }

    /// Interrupt the current run. Plain mode: SIGINT (unix) / kill
    /// (Windows) the session child; multiplexer modes: C-c key.
    pub fn interrupt(&self, session: &str) {
        match &self.backend {
            Backend::Tmux(bin) | Backend::Psmux(bin) => {
                let _ = Command::new(bin)
                    .args(["send-keys", "-t", session, "C-c"])
                    .output();
            }
            Backend::Plain => {
                if let Ok(mut guard) = self.plain.lock() {
                    if let Some(child) = guard.child.as_mut() {
                        #[cfg(unix)]
                        {
                            // SIGINT the process group leader (bash runs the
                            // current command as a child).
                            use std::os::unix::process::CommandExt as _;
                            let _ = Command::new("kill")
                                .args(["-INT", "-"])
                                .arg(format!("{}", child.id()))
                                .status();
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = child.kill();
                        }
                    }
                }
            }
        }
    }
}

fn pump<R: Read>(mut stream: R, scroll: Arc<Mutex<String>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
                if let Ok(mut s) = scroll.lock() {
                    s.push_str(&text);
                    if s.len() > PLAIN_SCROLLBACK_CAP {
                        // Drop the front half at a newline boundary.
                        let cut = s.len() - PLAIN_SCROLLBACK_CAP / 2;
                        let mut boundary = cut;
                        while boundary < s.len() && s.as_bytes()[boundary] != b'\n' {
                            boundary += 1;
                        }
                        if boundary < s.len() {
                            boundary += 1;
                        }
                        let rest = s.split_off(boundary);
                        *s = rest;
                    }
                }
            }
        }
    }
}

fn flag_value(args: &[&str], flag: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            return args.get(i + 1).map(|s| s.to_string());
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_respects_env_override() {
        std::env::set_var("CHH_MUX", "plain");
        let mux = Mux::detect();
        assert_eq!(mux.backend, Backend::Plain);
        std::env::remove_var("CHH_MUX");
    }

    #[cfg(unix)]
    #[test]
    fn plain_backend_runs_a_shell_session() {
        std::env::set_var("CHH_MUX", "plain");
        let mux = Mux::detect();
        // new-session with bash; ensure markers flow through pipes.
        let argv: Vec<&str> = vec![
            "new-session", "-d", "-s", "t1", "-x", "200", "-y", "50",
            "/bin/bash", "--norc", "--noprofile",
        ];
        mux.exec(&argv).expect("new-session");
        mux.exec(&["send-keys", "-t", "t1", "-l", "--", "echo plain-mux-ok"]).expect("send");
        mux.exec(&["send-keys", "-t", "t1", "Enter"]).expect("enter");
        let mut text = String::new();
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let out = mux.exec(&["capture-pane", "-p", "-J", "-S", "-", "-t", "t1"]).unwrap();
            text = String::from_utf8_lossy(&out.stdout).into_owned();
            if text.contains("plain-mux-ok") {
                break;
            }
        }
        assert!(text.contains("plain-mux-ok"), "capture: {:?}", text);
        // has-session + kill-session
        let has = mux.exec(&["has-session", "-t", "t1"]).unwrap();
        assert!(has.success);
        mux.exec(&["kill-session", "-t", "t1"]).unwrap();
        std::env::remove_var("CHH_MUX");
    }
}
