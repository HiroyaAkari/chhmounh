//! TmuxBridge — Rust port of bridge.py's TmuxBridge. Drives one persistent
//! shell via the Mux abstraction (tmux / psmux / plain backends — see mux.rs),
//! marks command regions with printf tokens, watches the pane for the end
//! marker, detects password/confirm/stall prompts, redacts, truncates and
//! logs. Protocol behavior is line-for-line compatible with the Python
//! host; the poll cadence is configurable (CHH_POLL_MS / legacy BB_POLL_MS)
//! with an adaptive default that cuts result latency on quick commands.

use crate::mux::Mux;
use crate::platform;
use crate::redact::{self, redact, truncate};
use crate::util;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: i64 = 120;
pub const MAX_TIMEOUT: i64 = 900;
pub const STALL_AFTER: Duration = Duration::from_secs(30);
pub const PROMPT: &str = "BB$ ";
const ENSURE_SLEEP: Duration = Duration::from_millis(150);
const POST_INTERRUPT_SLEEP: Duration = Duration::from_millis(200);
const ENSURE_BUDGET: Duration = Duration::from_secs(10);
/// Parity cadence when BB_POLL_MS is unset... adaptive: fast short polls right
/// after dispatch, then the classic 100 ms cadence.
const ADAPTIVE_FAST: Duration = Duration::from_millis(15);
const ADAPTIVE_WINDOW: Duration = Duration::from_millis(250);
const PARITY_POLL: Duration = Duration::from_millis(100);

/// v1.6: BB_POLL_MS is read once (the env does not change mid-process; the old
/// code did a getenv + parse on every poll of every run). CHH_POLL_MS wins.
static FIXED_POLL_MS: LazyLock<Option<u64>> =
    LazyLock::new(|| {
        std::env::var("CHH_POLL_MS")
            .or_else(|_| std::env::var("BB_POLL_MS"))
            .ok()
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|ms| *ms > 0)
    });

static ENSURE_REVERIFY: LazyLock<bool> =
    LazyLock::new(|| std::env::var("BB_ENSURE_REVERIFY").map(|v| v == "1").unwrap_or(false));

pub fn poll_interval(elapsed_since_dispatch: Duration) -> Duration {
    if let Some(ms) = *FIXED_POLL_MS {
        return Duration::from_millis(ms);
    }
    if elapsed_since_dispatch < ADAPTIVE_WINDOW {
        ADAPTIVE_FAST
    } else if elapsed_since_dispatch < Duration::from_secs(5) {
        PARITY_POLL
    } else {
        // Chhmounh_V1 CPU cut: long-running commands settle at 250 ms polls
        // instead of spinning at 100 ms forever.
        Duration::from_millis(250)
    }
}

/// Emitted progress events (needs-user) and the final result frame both funnel
/// through this callback, mirroring bridge.py's `emit`.
pub type Emit<'a> = &'a dyn Fn(Value);

pub struct TmuxBridge {
    pub mux: Mux,
    session: std::sync::Mutex<String>,
    pub log_dir: PathBuf,
    stop: Arc<AtomicBool>,
    last_ensure: std::sync::Mutex<Option<Instant>>,
}

impl TmuxBridge {
    pub fn new() -> Result<TmuxBridge, String> {
        // Chhmounh_V1: the Mux layer never fails to find a backend — tmux,
        // the bundled psmux, or the dependency-free plain runner.
        let mux = Mux::detect();
        let session = std::env::var("CHH_SESSION")
            .or_else(|_| std::env::var("BB_SESSION"))
            .unwrap_or_else(|_| "chhmounh".to_string());
        let log_dir = std::env::var("CHH_LOG_DIR")
            .or_else(|_| std::env::var("BB_LOG_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                platform::home_dir().join(".chhmounh").join("logs")
            });
        Ok(TmuxBridge {
            mux,
            session: std::sync::Mutex::new(session),
            log_dir,
            stop: Arc::new(AtomicBool::new(false)),
            last_ensure: std::sync::Mutex::new(None),
        })
    }

    pub fn session(&self) -> String {
        self.session.lock().unwrap().clone()
    }

    #[allow(dead_code)]
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// Run the multiplexer with args and (optionally) raise on non-zero exit
    /// like tmux(). Dispatches to tmux / psmux / plain through the Mux layer.
    fn tmux(&self, args: &[&str], check: bool) -> Result<crate::mux::MuxOutput, String> {
        let label = self.mux.backend.label();
        let out = self.mux.exec(args).map_err(|e| format!("{} {} failed: {}", label, args.join(" "), e))?;
        if check && !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("{} {} failed: {}", label, args.join(" "), stderr));
        }
        Ok(out)
    }

    fn send_line(&self, line: &str) -> Result<(), String> {
        if !line.is_empty() {
            self.tmux(&["send-keys", "-t", &self.session(), "-l", "--", line], true)?;
        }
        self.tmux(&["send-keys", "-t", &self.session(), "Enter"], true)?;
        Ok(())
    }

    /// capture-pane -p -J -S -: full pane as text. Lossy UTF-8 so a pane with
    /// stray binary bytes cannot kill a run (Python would raise and error out).
    fn capture(&self) -> Result<String, String> {
        let out = self.tmux(
            &["capture-pane", "-p", "-J", "-S", "-", "-t", &self.session()],
            true,
        )?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn ensure(&self) -> Result<(), String> {
        // Improvement over Python (default ON): when the session was verified
        // within the last 2 seconds and still exists, skip the 150 ms settle
        // sleep and the PS1/ready-token re-verify. BB_ENSURE_REVERIFY=1
        // restores the Python per-run behavior exactly.
        if !*ENSURE_REVERIFY {
            let recent = *self.last_ensure.lock().unwrap();
            if let Some(t) = recent {
                if t.elapsed() < Duration::from_secs(2) {
                    let has = self.tmux(&["has-session", "-t", &self.session()], false)?;
                    if has.success {
                        return Ok(());
                    }
                }
            }
        }
        let has = self.tmux(&["has-session", "-t", &self.session()], false)?;
        if !has.success {
            let session = self.session();
            let mut args: Vec<String> = vec![
                "new-session".into(), "-d".into(), "-s".into(), session.clone(),
                "-x".into(), "200".into(), "-y".into(), "50".into(),
            ];
            for word in platform::session_shell_argv() {
                args.push(word);
            }
            let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            self.tmux(&arg_refs, true)?;
        }
        std::thread::sleep(ENSURE_SLEEP);
        if platform::marker_dialect() == "pwsh" {
            // PowerShell: piped shells print no prompt; a ready line suffices.
            let token = format!("CHH_READY_{}", uuid::Uuid::new_v4().simple());
            self.send_line(&format!("Write-Output '{}'", token))?;
            let until = Instant::now() + ENSURE_BUDGET;
            while Instant::now() < until {
                if self.capture()?.contains(&token) {
                    *self.last_ensure.lock().unwrap() = Some(Instant::now());
                    return Ok(());
                }
                std::thread::sleep(PARITY_POLL);
            }
            return Err("session did not become ready".into());
        }
        self.send_line(&format!("export PS1='{}' PS2=''", PROMPT))?;
        let token = format!("CHH_READY_{}", uuid::Uuid::new_v4().simple());
        self.send_line(&format!("printf '%s\\n' {}", util::shlex_quote(&token)))?;
        let until = Instant::now() + ENSURE_BUDGET;
        while Instant::now() < until {
            if self.capture()?.contains(&token) {
                *self.last_ensure.lock().unwrap() = Some(Instant::now());
                return Ok(());
            }
            std::thread::sleep(PARITY_POLL);
        }
        Err("session did not become ready".to_string())
    }

    pub fn interrupt(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.mux.interrupt(&self.session());
    }

    fn marker(kind: &str) -> (String, String, String) {
        let token = format!("<<CHH_{}_{}>>", kind, uuid::Uuid::new_v4().simple());
        let mid = token.len() / 2;
        (token.clone(), token[..mid].to_string(), token[mid..].to_string())
    }

    /// Strip echoed command lines and prompt residue from a captured region.
    /// v1.6: operates on borrowed slices and only allocates for kept lines.
    pub fn strip_region(region: &str, sent: &[String]) -> String {
        let sent: Vec<&str> = sent.iter().map(|s| s.trim_end()).filter(|s| !s.trim().is_empty()).collect();
        let mut output: Vec<&str> = Vec::new();
        for line in region.split('\n') {
            let mut line = line.trim_end_matches('\r').trim_end();
            for command in sent.iter() {
                if line.ends_with(*command) {
                    line = line[..line.len() - command.len()].trim_end();
                    break;
                }
            }
            if !line.is_empty() && line != PROMPT.trim_end() {
                output.push(line);
            }
        }
        output.join("\n")
    }

    /// v1.6: parse one end-marker line WITHOUT building a regex per run.
    /// Reimplements the historical end_re on a single line:
    ///   `<end>:(\d+):(.*?)(?: ::PS=([0-9 ]*))?[ \t]*$`
    /// Returns (exit, cwd, pipestatus). `line` must have its trailing newline
    /// removed. None when the line does not parse (the poll loop keeps going).
    pub fn parse_end_line(line: &str, end: &str) -> Option<(i64, String, Option<String>)> {
        let tok = line.find(end)?;
        let rest = &line[tok + end.len()..];
        let rest = rest.strip_prefix(':')?;
        let digits_end = rest.find(|c: char| !c.is_ascii_digit())?;
        if digits_end == 0 {
            return None;
        }
        let exit = rest[..digits_end].parse::<i64>().ok()?;
        let after = rest[digits_end..].strip_prefix(':')?;
        // Exact reduction of the historical lazy regex `(.*?)(?: ::PS=([0-9 ]*))?[ \t]*$`:
        // the last " ::PS=" occurrence wins when its tail is all digits/spaces/tabs
        // (the first valid split == the last occurrence, since tails nest); when no
        // occurrence validates, the group does not participate and the middle
        // absorbs everything but trailing spaces/tabs.
        let (cwd, pipestatus) = match after.rfind(" ::PS=") {
            Some(idx) => {
                let ps = &after[idx + " ::PS=".len()..];
                if ps.chars().all(|c| c.is_ascii_digit() || c == ' ' || c == '\t') {
                    (&after[..idx], Some(ps.to_string()))
                } else {
                    (after.trim_end_matches([' ', '\t']), None)
                }
            }
            None => (after.trim_end_matches([' ', '\t']), None),
        };
        // Historical code applied .trim() to the captured cwd group.
        Some((exit, cwd.trim().to_string(), pipestatus.filter(|s| !s.is_empty())))
    }

    /// First end-marker match in `after`, returning (token byte offset, exit,
    /// cwd, pipestatus) — the exact equivalent of the historical
    /// `end_re.captures(after)` on the first matching line.
    fn find_end(after: &str, end: &str) -> Option<(usize, i64, String, Option<String>)> {
        let mut offset = 0usize;
        for line in after.split_inclusive('\n') {
            let clean = line.strip_suffix('\n').unwrap_or(line);
            if let Some(found) = clean.find(end) {
                if let Some((exit, cwd, ps)) = Self::parse_end_line(clean, end) {
                    // Historical run_one joined pipestatus with commas.
                    let ps = ps.map(|p| p.trim().replace(' ', ","));
                    return Some((offset + found, exit, cwd, ps));
                }
            }
            offset += line.len();
        }
        None
    }

    fn run_one(
        &self,
        command: &str,
        timeout: Duration,
        emit: Emit,
        request_id: &str,
    ) -> Result<RunOutcome, String> {
        let (start, s1, s2) = Self::marker("S");
        let (end, e1, e2) = Self::marker("E");
        let (start_line, end_line) = if platform::marker_dialect() == "pwsh" {
            // PowerShell dialect: Write-Output markers, $LASTEXITCODE + $PWD.
            // PIPESTATUS does not exist; the parser treats a literal as n/a.
            (
                format!("Write-Output '{}''{}'", s1, s2),
                format!("Write-Output ('{}''{}:' + $LASTEXITCODE + ':' + $PWD + ' ::PS=n/a')", e1, e2),
            )
        } else {
            (
                format!("printf '%s\\n' '{}''{}'", s1, s2),
                format!(
                    "printf '%s:%s:%s ::PS=%s\\n' '{}''{}' \"$?\" \"$PWD\" \"${{PIPESTATUS[*]}}\"",
                    e1, e2
                ),
            )
        };
        let sent = vec![start_line.clone(), command.to_string(), end_line.clone()];
        self.send_line(&start_line)?;
        self.send_line(command)?;
        self.send_line(&end_line)?;
        let until = Instant::now() + timeout;
        let mut last: Option<String> = None;
        let mut changed = Instant::now();
        let dispatched = Instant::now();
        let mut notified = false;
        loop {
            let now = Instant::now();
            if now >= until {
                break;
            }
            if self.stop.load(Ordering::SeqCst) {
                std::thread::sleep(ENSURE_SLEEP);
                let pane = self.capture()?;
                let pos = pane.rfind(&start);
                let region = pos.map(|p| &pane[p + start.len()..]).unwrap_or("");
                return Ok(RunOutcome {
                    status: "stopped".into(),
                    exit: None,
                    cwd: None,
                    pipestatus: None,
                    output: Self::strip_region(region, &sent),
                });
            }
            let pane = self.capture()?;
            let pos = pane.rfind(&start);
            if let Some(pos) = pos {
                let after = &pane[pos + start.len()..];
                if let Some((whole, exit, cwd, pipestatus)) = Self::find_end(after, &end) {
                    let output = Self::strip_region(&after[..whole], &sent);
                    return Ok(RunOutcome {
                        status: "done".into(),
                        exit: Some(exit),
                        cwd: Some(cwd),
                        pipestatus,
                        output,
                    });
                }
                if Some(after) != last.as_deref() {
                    last = Some(after.to_string());
                    changed = Instant::now();
                } else if !notified {
                    let shown = Self::strip_region(after, &sent);
                    let last_line = shown.lines().last().unwrap_or("");
                    let stall_threshold = STALL_AFTER.min(
                        Duration::from_secs(2).max(timeout / 2),
                    );
                    let kind = if redact::is_password_line(last_line) {
                        Some("password")
                    } else if redact::is_confirm_line(last_line) {
                        Some("confirm")
                    } else if now.duration_since(changed) >= stall_threshold {
                        Some("stall")
                    } else {
                        None
                    };
                    if let Some(kind) = kind {
                        notified = true;
                        let message: String = if last_line.is_empty() {
                            "no output change detected".to_string()
                        } else {
                            last_line.chars().take(160).collect()
                        };
                        emit(json!({
                            "type": "needs-user",
                            "id": request_id,
                            "kind": kind,
                            "message": message,
                        }));
                    }
                }
            }
            let interval = poll_interval(now.duration_since(dispatched));
            std::thread::sleep(interval);
        }
        // Timeout path: try to interrupt, wait briefly, return what we have.
        let _ = self.tmux(&["send-keys", "-t", &self.session(), "C-c"], false);
        std::thread::sleep(POST_INTERRUPT_SLEEP);
        let pane = self.capture()?;
        let pos = pane.rfind(&start);
        let region = pos.map(|p| &pane[p + start.len()..]).unwrap_or("");
        Ok(RunOutcome {
            status: if notified { "needs-user" } else { "timeout" }.into(),
            exit: None,
            cwd: None,
            pipestatus: None,
            output: Self::strip_region(region, &sent),
        })
    }

    fn write_log(&self, request_id: &str, text: &str, status: &str) -> Result<String, String> {
        // v1.6: the log dir is created once per process (a stat+mkdir syscall
        // set per run was measurable in the run loop); failures retry next run.
        static LOG_DIR_READY: AtomicBool = AtomicBool::new(false);
        if !LOG_DIR_READY.load(Ordering::Relaxed) {
            std::fs::create_dir_all(&self.log_dir).map_err(|e| e.to_string())?;
            LOG_DIR_READY.store(true, Ordering::Relaxed);
        }
        let mut safe: String = request_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
            .collect();
        if safe.is_empty() {
            safe = "run".to_string();
        }
        let path = self.log_dir.join(format!("{}.log", safe));
        std::fs::write(
            &path,
            format!("# Chhmounh_V1 log\n# id={} status={}\n\n{}", request_id, status, text),
        )
        .map_err(|e| e.to_string())?;
        Ok(path.to_string_lossy().into_owned())
    }

    pub fn run(&self, message: &Value, emit: Emit) -> Result<Value, String> {
        let began = Instant::now();
        self.stop.store(false, Ordering::SeqCst);
        let request_id = util::run_id_string(message.get("id"));
        let timeout_raw = match message.get("timeout") {
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
            _ => None,
        };
        let timeout_secs = timeout_raw.unwrap_or(DEFAULT_TIMEOUT).clamp(1, MAX_TIMEOUT);
        let timeout = Duration::from_secs(timeout_secs as u64);
        let raw = message.get("body").cloned().unwrap_or(Value::Null);
        let run_mode = message.get("mode").and_then(|v| v.as_str()).unwrap_or("lines");
        let mut script_path: Option<PathBuf> = None;
        let commands: Vec<String> = match run_mode {
            "lines" => match &raw {
                Value::Array(items) => items
                    .iter()
                    .map(util::py_str)
                    .filter(|c| !c.trim().is_empty())
                    .collect(),
                other => util::py_str(other)
                    .split('\n')
                    .map(|s| s.to_string())
                    .filter(|c| !c.trim().is_empty())
                    .collect(),
            },
            "script" => {
                let body = util::py_str(&raw);
                let path = util::temp_script(&body)?;
                script_path = Some(path.clone());
                vec![format!("bash {}", util::shlex_quote(&path.to_string_lossy()))]
            }
            _ => Vec::new(),
        };
        if commands.is_empty() {
            let _ = script_path;
            return Ok(Self::result(request_id, "error", None, None, "nothing to run", false, "", began));
        }
        if let Some(sess) = message.get("session").map(util::py_str) {
            let cleaned: String = sess.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            let cleaned = cleaned.chars().take(30).collect::<String>();
            if !cleaned.is_empty() {
                self.set_session(&cleaned);
            }
        }
        self.ensure()?;
        let deadline = began + timeout;
        let mut chunks: Vec<String> = Vec::new();
        let mut status = "done".to_string();
        let mut exit_code: Option<i64> = None;
        let mut cwd: Option<String> = None;
        let mut pipestatus: Option<String> = None;
        let run_loop = (|| -> Result<(), String> {
            for command in &commands {
                let now = Instant::now();
                if now >= deadline {
                    status = "timeout".into();
                    return Ok(());
                }
                let remaining = deadline - now;
                let answer = self.run_one(command, remaining, emit, &request_id)?;
                chunks.push(answer.output.clone());
                if answer.cwd.is_some() {
                    cwd = answer.cwd.clone();
                }
                if answer.pipestatus.is_some() {
                    pipestatus = answer.pipestatus.clone();
                }
                if answer.status != "done" {
                    status = answer.status.clone();
                    return Ok(());
                }
                exit_code = answer.exit;
                if exit_code != Some(0) {
                    status = "failed".into();
                    return Ok(());
                }
            }
            Ok(())
        })();
        if let Some(script) = &script_path {
            let _ = std::fs::remove_file(script);
        }
        run_loop?;
        let text = redact(chunks.join("\n").trim_matches('\n')).trim_matches('\n').to_string();
        let log = self.write_log(&request_id, &text, &status)?;
        let (output, was_truncated) = truncate(&text, &log);
        let mut res = Self::result(request_id, &status, exit_code, cwd, &output, was_truncated, &log, began);
        res["pipestatus"] = json!(pipestatus.unwrap_or_else(|| "n/a".to_string()));
        Ok(res)
    }

    fn set_session(&self, session: &str) {
        // Mirrors Python: the session override persists for later runs.
        *self.session.lock().unwrap() = session.to_string();
    }

    fn result(
        request_id: String,
        status: &str,
        exit_code: Option<i64>,
        cwd: Option<String>,
        output: &str,
        truncated: bool,
        log: &str,
        began: Instant,
    ) -> Value {
        let duration = began.elapsed().as_secs_f64();
        let rounded = (duration * 1000.0).round() / 1000.0;
        let mut m = Map::new();
        m.insert("type".into(), json!("result"));
        m.insert("id".into(), json!(request_id));
        m.insert("status".into(), json!(status));
        m.insert("exit".into(), exit_code.map(|e| json!(e)).unwrap_or(Value::Null));
        m.insert("cwd".into(), cwd.map(|c| json!(c)).unwrap_or(Value::Null));
        m.insert("output".into(), json!(output));
        m.insert("truncated".into(), json!(truncated));
        m.insert("log".into(), json!(log));
        m.insert("duration".into(), serde_json::Number::from_f64(rounded).map(Value::Number).unwrap_or(Value::Null));
        Value::Object(m)
    }
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub status: String,
    pub exit: Option<i64>,
    pub cwd: Option<String>,
    pub pipestatus: Option<String>,
    pub output: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: &str = "<<BB_E_abc123>>";

    /// Oracle: the historical per-run regex, kept to prove parse_end_line's
    /// equivalence (v1.6 removed the per-run Regex::new from the hot path).
    fn regex_oracle(after: &str) -> Option<(i64, String, Option<String>)> {
        use regex::Regex;
        let end_re = Regex::new(&format!(
            r"(?m){}:(\d+):(.*?)(?: ::PS=([0-9 ]*))?[ \t]*$",
            regex::escape(END)
        ))
        .unwrap();
        end_re.captures(after).map(|m| {
            let exit = m.get(1).and_then(|g| g.as_str().parse::<i64>().ok());
            let cwd = m.get(2).map(|g| g.as_str().trim().to_string());
            let ps = m
                .get(3)
                .map(|g| g.as_str().trim().replace(' ', ","))
                .filter(|s| !s.is_empty());
            (exit.unwrap_or(0), cwd.unwrap_or_default(), ps)
        })
    }

    fn manual(after: &str) -> Option<(i64, String, Option<String>)> {
        TmuxBridge::find_end(after, END).map(|(_, e, c, p)| (e, c, p))
    }

    #[test]
    fn parse_end_matches_regex_oracle() {
        let corpus = [
            format!("{}:0:/workspace ::PS=0\n", END),
            format!("{}:2:/workspace ::PS=0 1\n", END),
            format!("{}:0:/home/u/w space ::PS=0\n", END),
            format!("{}:1:/tmp\n", END),
            format!("{}:0:\n", END),
            format!("before\n{}:0:/w ::PS=0\nafter\n", END),
            format!("{}:0:/w ::PS=\n", END),
            format!("{}:x:/w\n", END),
            format!("{}:/w\n", END),
            format!("{}:0:/w ::PS=abc\n", END),
            format!("{}:0:/a ::PS=2 ::PS=0 0\n", END),
            format!("no marker here\n"),
            format!("{}:0:/w ::PS=0", END), // no trailing newline
            format!("{}:007:/deep/dir ::PS=1 2 3\n", END),
        ];
        for line in corpus {
            assert_eq!(manual(&line), regex_oracle(&line), "mismatch for {:?}", line);
        }
    }

    #[test]
    fn parse_end_requires_marker() {
        assert!(manual("nothing:0:/w ::PS=0\n").is_none());
    }

    #[test]
    fn strip_region_borrows() {
        let sent = vec!["printf x".to_string(), "echo hi".to_string()];
        let out = TmuxBridge::strip_region("BB$\nprintf x\necho hi\nresult line\nBB$", &sent);
        assert_eq!(out, "result line");
        // echo-suffix stripping still works when the prompt glued to the command
        let out = TmuxBridge::strip_region("BB$echo hi", &sent);
        assert_eq!(out, "");
    }

    #[test]
    fn shlex_quote_safe_paths() {
        assert_eq!(util::shlex_quote("/tmp/a b.sh"), "'/tmp/a b.sh'");
        assert_eq!(util::shlex_quote("plain-path_1.2"), "plain-path_1.2");
    }
}
