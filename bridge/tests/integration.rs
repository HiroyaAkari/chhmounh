//! End-to-end acceptance tests for the Rust native host.
//!
//! Each test spawns the compiled host binary with the fake-tmux binary first on
//! PATH (no real shell or tmux needed), speaks Chrome Native Messaging frames
//! over pipes, and asserts on the result frames — the same scenarios as
//! bridge/selftest.py, plus save-path and protocol-error coverage.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

struct Host {
    child: Child,
    stdin: ChildStdin,
    replies: mpsc::Receiver<Value>,
    temp: std::path::PathBuf,
}

fn framed(obj: &Value) -> Vec<u8> {
    let data = serde_json::to_vec(obj).unwrap();
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

impl Host {
    /// Spawn the host binary with a hermetic environment: fake tmux first on
    /// PATH, HOME pointed at a fresh temp dir, unique fake-tmux state dir.
    fn spawn(tag: &str) -> Host {
        let host_bin = env!("CARGO_BIN_EXE_chhmounh-host");
        let fake_tmux = env!("CARGO_BIN_EXE_fake-tmux");
        let temp = std::env::temp_dir().join(format!(
            "bb-it-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(temp.join("bin")).unwrap();
        std::fs::create_dir_all(temp.join("state")).unwrap();
        std::fs::create_dir_all(temp.join("logs")).unwrap();
        // Put the fake tmux on PATH as "tmux".
        let tmux_path = temp.join("bin").join("tmux");
        std::fs::copy(fake_tmux, &tmux_path).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmux_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let existing_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin".to_string());
        let mut child = Command::new(host_bin)
            .env("PATH", format!("{}:{}", temp.join("bin").display(), existing_path))
            .env("BB_FAKE_STATE", temp.join("state"))
            .env("BB_SESSION", format!("it_{}", tag))
            .env("BB_LOG_DIR", temp.join("logs"))
            .env("HOME", &temp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn host");
        let stdin = child.stdin.take().unwrap();
        let stdout: ChildStdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            loop {
                let mut header = [0u8; 4];
                if reader.read_exact(&mut header).is_err() {
                    break;
                }
                let size = u32::from_le_bytes(header) as usize;
                let mut payload = vec![0u8; size];
                if reader.read_exact(&mut payload).is_err() {
                    break;
                }
                let v: Value = serde_json::from_slice(&payload).unwrap();
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        Host { child, stdin, replies: rx, temp }
    }

    fn send(&mut self, v: &Value) {
        self.stdin.write_all(&framed(v)).unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&self, timeout: Duration) -> Value {
        self.replies.recv_timeout(timeout).expect("host reply in time")
    }

    fn run(&mut self, id: &str, body: Value, mode: &str, timeout: Option<u64>) -> Value {
        let mut msg = json!({"id": id, "type": "run", "mode": mode, "body": body});
        if let Some(t) = timeout {
            msg["timeout"] = json!(t);
        }
        self.send(&msg);
        // needs-user events may precede the result; drain until the result.
        for _ in 0..8 {
            let v = self.recv(Duration::from_secs(30));
            if v["type"] == "result" {
                return v;
            }
        }
        panic!("no result frame for {}", id);
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.kill();
        let _ = std::fs::remove_dir_all(&self.temp);
    }
}

fn assert_field(result: &Value, key: &str, expected: Value) {
    assert_eq!(result.get(key), Some(&expected), "field {} mismatch in {}", key, result);
}

#[test]
fn ping_round_trip() {
    let mut h = Host::spawn("ping");
    h.send(&json!({"type": "ping", "id": "t10"}));
    let reply = h.recv(Duration::from_secs(5));
    assert_eq!(reply, json!({"type": "pong", "id": "t10"}));
}

#[test]
fn echo_hi_done_exit0_output_hi() {
    let mut h = Host::spawn("echo");
    let r = h.run("t1", json!(["echo hi"]), "lines", None);
    assert_field(&r, "type", json!("result"));
    assert_field(&r, "status", json!("done"));
    assert_field(&r, "exit", json!(0));
    assert_field(&r, "output", json!("hi"));
    assert_field(&r, "truncated", json!(false));
    assert_eq!(r["id"], json!("t1"));
    assert!(r["log"].as_str().unwrap().contains("t1.log"));
    assert!(r["duration"].as_f64().unwrap() >= 0.0);
    assert!(r["log"].as_str().unwrap().len() > 0);
}

#[test]
fn false_command_fails_exit1() {
    let mut h = Host::spawn("false");
    let r = h.run("t2", json!(["false"]), "lines", None);
    assert_field(&r, "status", json!("failed"));
    assert_field(&r, "exit", json!(1));
}

#[test]
fn lines_mode_stops_at_first_failure() {
    let mut h = Host::spawn("stopfail");
    let r = h.run("t3", json!(["true", "false", "echo no"]), "lines", None);
    assert_field(&r, "status", json!("failed"));
    assert_field(&r, "exit", json!(1));
    assert!(!r["output"].as_str().unwrap().contains("no"));
}

#[test]
fn timeout_propagates() {
    let mut h = Host::spawn("timeout");
    let r = h.run("t4", json!(["sleep 5"]), "lines", Some(1));
    assert_field(&r, "status", json!("timeout"));
    assert!(r["exit"].is_null());
}

#[test]
fn password_prompt_emits_needs_user() {
    let mut h = Host::spawn("password");
    let r = h.run("t5", json!(["printf 'Password: '; sleep 40"]), "lines", Some(2));
    assert_field(&r, "status", json!("needs-user"));
}

#[test]
fn password_event_seen() {
    let mut h = Host::spawn("password2");
    h.send(&json!({"id": "t5b", "type": "run", "mode": "lines", "body": ["printf 'Password: '; sleep 40"], "timeout": 2}));
    let mut saw_event = false;
    for _ in 0..4 {
        let v = h.recv(Duration::from_secs(15));
        if v["type"] == "needs-user" {
            assert_eq!(v["kind"], json!("password"));
            assert_eq!(v["id"], json!("t5b"));
            saw_event = true;
        }
        if v["type"] == "result" {
            assert_eq!(v["status"], json!("needs-user"));
            break;
        }
    }
    assert!(saw_event, "expected a needs-user password event");
}

#[test]
fn secrets_are_redacted() {
    let mut h = Host::spawn("redact");
    let r = h.run(
        "t6",
        json!(["echo password=abc123; echo '-----BEGIN RSA PRIVATE KEY-----'; echo FAKEKEY; echo '-----END RSA PRIVATE KEY-----'"]),
        "lines",
        None,
    );
    let out = r["output"].as_str().unwrap();
    assert!(!out.contains("abc123"), "output leaked secret: {}", out);
    assert!(!out.contains("FAKEKEY"), "output leaked key: {}", out);
    assert!(out.contains("REDACTED"));
    // The on-disk log must be redacted too.
    let log = std::fs::read_to_string(r["log"].as_str().unwrap()).unwrap();
    assert!(!log.contains("abc123"));
}

#[test]
fn long_output_truncated_and_logged() {
    // NOTE: bridge.py's own selftest uses `seq 1 300` and expects
    // truncated=true, but 300 lines is under the head(100)+tail(400)=500
    // threshold, so the Python host does NOT truncate it (their selftest
    // fails case 7 with BB_FAKE_TMUX=1). We preserve the host behavior and
    // use 600 lines, which genuinely truncates.
    let mut h = Host::spawn("trunc");
    let r = h.run("t7", json!(["seq 1 600"]), "lines", None);
    assert_field(&r, "truncated", json!(true));
    let out = r["output"].as_str().unwrap();
    let lines: Vec<&str> = out.split('\n').collect();
    assert_eq!(lines.first().unwrap(), &"1");
    assert_eq!(lines.last().unwrap(), &"600");
    assert!(std::path::Path::new(r["log"].as_str().unwrap()).is_file());
    assert_eq!(lines.len(), 100 + 400 + 1);
    assert!(lines[100].contains("truncated"));
}

#[test]
fn script_mode_executes_temp_script() {
    let mut h = Host::spawn("script");
    let r = h.run("t8", json!("cat <<'EOF'\nhello from script\nEOF"), "script", None);
    assert_field(&r, "status", json!("done"));
    assert!(r["output"].as_str().unwrap().contains("hello from script"));
}

#[test]
fn cwd_persists_between_runs() {
    let mut h = Host::spawn("cwd");
    let a = h.run("t9a", json!(["cd /tmp"]), "lines", None);
    assert_field(&a, "status", json!("done"));
    let b = h.run("t9b", json!(["pwd"]), "lines", None);
    assert_field(&b, "cwd", json!("/tmp"));
    assert_field(&b, "output", json!("/tmp"));
}

#[test]
fn pipestatus_reported() {
    let mut h = Host::spawn("pipestatus");
    let r = h.run("t11", json!(["echo hi"]), "lines", None);
    assert_eq!(r["pipestatus"], json!("0"));
}

#[test]
fn stop_during_run_returns_stopped() {
    let mut h = Host::spawn("stop");
    h.send(&json!({"id": "t12", "type": "run", "mode": "lines", "body": ["sleep 5"], "timeout": 30}));
    std::thread::sleep(Duration::from_millis(300));
    h.send(&json!({"type": "stop", "id": "t12"}));
    let mut saw_stopped_ack = false;
    let mut result_status = String::new();
    for _ in 0..4 {
        let v = h.recv(Duration::from_secs(15));
        match v["type"].as_str() {
            Some("stopped") => saw_stopped_ack = true,
            Some("result") => {
                result_status = v["status"].as_str().unwrap().to_string();
                break;
            }
            _ => {}
        }
    }
    assert!(saw_stopped_ack, "stop ack frame missing");
    assert_eq!(result_status, "stopped");
}

#[test]
fn unsupported_message_type_errors() {
    let mut h = Host::spawn("unsupported");
    h.send(&json!({"type": "wat", "id": "t13"}));
    let reply = h.recv(Duration::from_secs(5));
    assert_field(&reply, "type", json!("error"));
    assert_field(&reply, "error", json!("unsupported message type"));
    assert_field(&reply, "id", json!("t13"));
}

#[test]
fn invalid_json_frame_errors_not_crash() {
    let mut h = Host::spawn("badframe");
    // Header promises 10 bytes, payload is garbage.
    self::framed_raw(&mut h.stdin, b"not a json");
    h.send(&json!({"type": "ping", "id": "after"}));
    let mut saw_error = false;
    let mut saw_pong = false;
    for _ in 0..2 {
        let v = h.recv(Duration::from_secs(5));
        if v["type"] == "error" && v["error"].as_str().unwrap().starts_with("invalid message:") {
            saw_error = true;
        }
        if v["type"] == "pong" {
            saw_pong = true;
        }
    }
    assert!(saw_error, "expected invalid-message error frame");
    assert!(saw_pong, "host must keep serving after a bad frame");
}

// Write a raw framed payload with an explicit byte body.
fn framed_raw(stdin: &mut ChildStdin, payload: &[u8]) {
    let mut out = Vec::new();
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    stdin.write_all(&out).unwrap();
    stdin.flush().unwrap();
}

fn save_frame(h: &mut Host, id: &str, site: &str, path: &str, content: &str, sha: Option<&str>) -> Value {
    let mut msg = json!({"type": "save", "id": id, "site": site, "path": path, "content": content});
    if let Some(s) = sha {
        msg["sha256"] = json!(s);
    }
    h.send(&msg);
    h.recv(Duration::from_secs(10))
}

fn save_root(temp: &std::path::Path) -> std::path::PathBuf {
    temp.join(".chhmounh").join("files")
}

#[test]
fn save_new_subdir_utf8_unchanged_backup() {
    let mut h = Host::spawn("save1");
    let r = save_frame(&mut h, "s1", "zai", "a.py", "print(1)\n", None);
    assert_field(&r, "type", json!("saved"));
    assert_field(&r, "status", json!("saved"));
    assert_field(&r, "path", json!("zai/a.py"));
    assert_field(&r, "bytes", json!(9));
    let on_disk = std::fs::read(save_root(&h.temp).join("zai").join("a.py")).unwrap();
    assert_eq!(on_disk, b"print(1)\n");

    let r = save_frame(&mut h, "s2", "mistral", "sub/dir/b.txt", "caf\u{e9}\n", None);
    assert_field(&r, "type", json!("saved"));
    let on_disk = std::fs::read(save_root(&h.temp).join("mistral").join("sub").join("dir").join("b.txt")).unwrap();
    assert_eq!(on_disk, "caf\u{e9}\n".as_bytes());

    let r = save_frame(&mut h, "s3", "zai", "a.py", "print(1)\n", None);
    assert_field(&r, "status", json!("unchanged"));
    assert!(r["backup"].is_null());
    assert_eq!(std::fs::read_dir(save_root(&h.temp).join("zai")).unwrap().count(), 1);

    let r = save_frame(&mut h, "s4", "zai", "a.py", "print(2)\n", Some(&{
        use sha2::{Digest, Sha256};
        let mut d = Sha256::new();
        d.update(b"print(2)\n");
        d.finalize().iter().map(|b| format!("{:02x}", b)).collect::<String>()
    }));
    assert_field(&r, "status", json!("saved"));
    let backup = r["backup"].as_str().unwrap().to_string();
    assert!(backup.starts_with("a.py.bak-"));
    let saved_old = std::fs::read(save_root(&h.temp).join("zai").join(&backup)).unwrap();
    assert_eq!(saved_old, b"print(1)\n");
    let saved_new = std::fs::read(save_root(&h.temp).join("zai").join("a.py")).unwrap();
    assert_eq!(saved_new, b"print(2)\n");
    // Audit log exists and records all four saves.
    let audit = std::fs::read_to_string(h.temp.join(".chhmounh").join("saves.log")).unwrap();
    assert_eq!(audit.lines().filter(|l| !l.contains("REFUSED")).count(), 4);
}

#[test]
fn save_refuses_unsafe_paths_and_sites() {
    let mut h = Host::spawn("save2");
    let cases = vec![
        ("dotdot", ("zai", "../x")),
        ("deep dotdot", ("zai", "a/../../x")),
        ("absolute", ("zai", "/etc/x")),
        ("tilde", ("zai", "~/x")),
        ("backslash", ("zai", "a\\b")),
        ("empty", ("zai", "")),
        ("double slash", ("zai", "a//b")),
        ("nul", ("zai", "a\u{0}b")),
        ("other site", ("kimi", "x")),
        ("site traversal", ("../zai", "x")),
    ];
    for (name, (site, path)) in cases {
        let r = save_frame(&mut h, name, site, path, "x", None);
        assert_field(&r, "type", json!("save-error"));
        assert!(!r["error"].as_str().unwrap().is_empty(), "case {} gave empty error", name);
    }
    // Specific messages match the Python host.
    let r = save_frame(&mut h, "dotdot2", "zai", "../x", "x", None);
    assert_field(&r, "error", json!("bad path part: '..'"));
    let r = save_frame(&mut h, "site2", "kimi", "x", "x", None);
    assert_field(&r, "error", json!("site not allowed"));
    let r = save_frame(&mut h, "sha2", "zai", "c.txt", "x", Some(&"0".repeat(64)));
    assert_field(&r, "error", json!("sha mismatch in transport"));
    assert!(!save_root(&h.temp).join("zai").join("c.txt").exists());

    // Symlinks must be refused and never written through. The zai dir may not
    // exist yet because every earlier save in this test was refused.
    std::fs::create_dir_all(save_root(&h.temp).join("zai")).unwrap();
    let victim = h.temp.join("victim.txt");
    std::fs::write(&victim, "safe").unwrap();
    std::os::unix::fs::symlink(&h.temp, save_root(&h.temp).join("zai").join("lnkdir")).unwrap();
    std::os::unix::fs::symlink(&victim, save_root(&h.temp).join("zai").join("lnkfile.txt")).unwrap();
    let r = save_frame(&mut h, "lnk1", "zai", "lnkdir/pwn.txt", "x", None);
    assert_field(&r, "error", json!("symlink in path"));
    assert!(!h.temp.join("pwn.txt").exists());
    let r = save_frame(&mut h, "lnk2", "zai", "lnkfile.txt", "pwn", None);
    assert_field(&r, "error", json!("target is a symlink"));
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "safe");
}

#[test]
fn run_error_when_nothing_to_run() {
    let mut h = Host::spawn("noop");
    let r = h.run("t14", json!(["", "  "]), "lines", None);
    assert_field(&r, "status", json!("error"));
    assert_field(&r, "output", json!("nothing to run"));
    let r2 = h.run("t15", json!("x"), "wat", None);
    assert_field(&r2, "status", json!("error"));
}

#[test]
fn huge_timeout_is_clamped_and_run_completes() {
    // timeout=5000 must be clamped to 900 without breaking the run; the fake
    // `sleep 2` finishes in ~2s, proving the host handles oversized timeouts.
    let mut h = Host::spawn("clamp");
    let started = std::time::Instant::now();
    let r = h.run("t16", json!(["sleep 2"]), "lines", Some(5000));
    let elapsed = started.elapsed();
    assert_field(&r, "status", json!("done"));
    assert_field(&r, "exit", json!(0));
    assert!(elapsed < Duration::from_secs(30), "clamp failed: {:?}", elapsed);
}

#[test]
fn unknown_command_runs_silently_done() {
    let mut h = Host::spawn("unknown");
    let r = h.run("t17", json!(["some-unknown-cmd --flag"]), "lines", None);
    assert_field(&r, "status", json!("done"));
    assert_field(&r, "exit", json!(0));
    assert_field(&r, "output", json!(""));
}
