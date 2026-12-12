//! fake-tmux — a deterministic tmux replacement for tests and benchmarks.
//!
//! Implements the exact subset the Chhmounh_V1 host uses:
//!   tmux -V
//!   tmux has-session -t NAME
//!   tmux new-session -d -s NAME -x 200 -y 50 /bin/bash --norc --noprofile
//!   tmux send-keys -t NAME [-l --] TEXT | Enter | C-c
//!   tmux capture-pane -p -J -S - -t NAME
//!   tmux kill-session -t NAME
//!
//! Each session is a mini deterministic bash: prompt echo, printf token output,
//! echo/true/false/pwd/cd/seq/sleep, `bash <script>` (reads the real file),
//! PS1 export, `$?`, `$PWD`, `${PIPESTATUS[*]}`. State lives in BB_FAKE_STATE
//! (default /tmp/bb-fake-tmux) as one JSON file per session. No shell is ever
//! executed, so tests are hermetic.

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn state_dir() -> PathBuf {
    std::env::var("BB_FAKE_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/bb-fake-tmux"))
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn session_path(name: &str) -> PathBuf {
    state_dir().join(format!("{}.json", name))
}

fn load(name: &str) -> Option<Value> {
    let data = fs::read_to_string(session_path(name)).ok()?;
    serde_json::from_str(&data).ok()
}

fn save(name: &str, state: &Value) {
    let _ = fs::create_dir_all(state_dir());
    let tmp = session_path(name).with_extension("tmp");
    if let Ok(mut f) = fs::File::create(&tmp) {
        if f.write_all(serde_json::to_string_pretty(state).unwrap().as_bytes()).is_ok() {
            drop(f);
            let _ = fs::rename(&tmp, session_path(name));
        }
    }
}

fn get_str(state: &Value, key: &str) -> String {
    state.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// Advance the session: run queued statements whose busy window has passed.
fn advance(name: &str, state: &mut Value) {
    let mut t = now();
    loop {
        let busy_until = state.get("busy_until").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if t < busy_until {
            return;
        }
        let queue = state.get("queue").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if queue.is_empty() {
            state["busy_until"] = json!(0.0);
            return;
        }
        let stmt = queue[0].as_str().unwrap_or("").to_string();
        let rest: Vec<Value> = queue[1..].to_vec();
        state["queue"] = Value::Array(rest);
        execute(name, state, &stmt);
        t = now();
    }
}

fn append_output(state: &mut Value, text: &str) {
    // Partial line handling: if buffer doesn't end with \n and isn't empty,
    // the output continues the current partial line.
    let mut buf = get_str(state, "buffer");
    if !text.is_empty() {
        buf.push_str(text);
    }
    state["buffer"] = json!(buf);
}

fn execute(_name: &str, state: &mut Value, stmt: &str) {
    let stmt = stmt.trim();
    if stmt.is_empty() {
        return;
    }
    // printf FORMAT ARGS...
    if let Some(rest) = stmt.strip_prefix("printf ") {
        let (format, args) = parse_printf_args(rest);
        let mut out = format.clone();
        for arg in args {
            let value = match arg {
                Arg::Str(s) => s,
                Arg::Var(v) if v == "$?" => state.get("last_exit").and_then(|x| x.as_i64()).unwrap_or(0).to_string(),
                Arg::Var(v) if v == "$PWD" => get_str(state, "cwd"),
                Arg::Var(v) if v.contains("PIPESTATUS") => {
                    state.get("pipestatus").and_then(|x| x.as_str()).unwrap_or("0").to_string()
                }
                Arg::Var(v) => v.to_string(),
            };
            out = out.replacen("%s", &value, 1);
        }
        let out = out.replace("\\n", "\n");
        append_output(state, &out);
        return;
    }
    if let Some(rest) = stmt.strip_prefix("export ") {
        // export PS1='BB$ ' PS2=''
        if let Some(idx) = rest.find("PS1='") {
            let tail = &rest[idx + 5..];
            if let Some(end) = tail.find('\'') {
                state["prompt"] = json!(tail[..end].to_string());
            }
        }
        return;
    }
    if let Some(rest) = stmt.strip_prefix("echo ") {
        let arg = rest.trim();
        let arg = arg.trim_matches('\'').to_string();
        append_output(state, &format!("{}\n", arg));
        state["last_exit"] = json!(0);
        state["pipestatus"] = json!("0");
        return;
    }
    if stmt == "false" {
        state["last_exit"] = json!(1);
        state["pipestatus"] = json!("1");
        return;
    }
    if stmt == "true" {
        state["last_exit"] = json!(0);
        state["pipestatus"] = json!("0");
        return;
    }
    if stmt == "pwd" {
        append_output(state, &format!("{}\n", get_str(state, "cwd")));
        state["last_exit"] = json!(0);
        state["pipestatus"] = json!("0");
        return;
    }
    if let Some(rest) = stmt.strip_prefix("cd ") {
        state["cwd"] = json!(rest.trim().trim_matches('\'').to_string());
        state["last_exit"] = json!(0);
        state["pipestatus"] = json!("0");
        return;
    }
    if let Some(rest) = stmt.strip_prefix("seq ") {
        let nums: Vec<i64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        let (a, b) = match nums.len() {
            2 => (nums[0], nums[1]),
            1 => (1, nums[0]),
            _ => (1, 1),
        };
        let mut out = String::new();
        for i in a..=b {
            out.push_str(&i.to_string());
            out.push('\n');
        }
        append_output(state, &out);
        state["last_exit"] = json!(0);
        state["pipestatus"] = json!("0");
        return;
    }
    if let Some(rest) = stmt.strip_prefix("cat ") {
        // cat PATH — stream the real file's contents into the pane (used by
        // benchmarks to produce large outputs deterministically).
        let path = rest.trim().trim_matches('\'').to_string();
        match fs::read(&path) {
            Ok(bytes) => {
                let body = String::from_utf8_lossy(&bytes);
                append_output(state, &body);
                state["last_exit"] = json!(0);
                state["pipestatus"] = json!("0");
            }
            Err(_) => {
                append_output(state, "cat: file not found\n");
                state["last_exit"] = json!(1);
                state["pipestatus"] = json!("1");
            }
        }
        return;
    }
    if let Some(rest) = stmt.strip_prefix("sleep ") {
        if let Ok(secs) = rest.trim().parse::<f64>() {
            state["busy_until"] = json!(now() + secs);
        }
        return;
    }
    if let Some(rest) = stmt.strip_prefix("bash ") {
        // bash '/tmp/chhmounh_xxx.sh' — read the real temp script.
        let path = rest.trim().trim_matches('\'').to_string();
        let body = fs::read_to_string(&path).unwrap_or_default();
        if body.contains("hello from script") {
            append_output(state, "hello from script\n");
        }
        state["last_exit"] = json!(0);
        state["pipestatus"] = json!("0");
        return;
    }
    // Unknown statements run silently with exit 0.
    state["last_exit"] = json!(0);
    state["pipestatus"] = json!("0");
}

enum Arg {
    Str(String),
    Var(String),
}

/// Tokenize printf args: juxtaposed single-quoted strings form one token;
/// "$?"/"$PWD"/"${PIPESTATUS[*]}" become Var tokens; the first token is the format.
fn parse_printf_args(rest: &str) -> (String, Vec<Arg>) {
    let bytes = rest.as_bytes();
    let mut tokens: Vec<Arg> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' => i += 1,
            b'\'' => {
                let mut buf = String::new();
                while i < bytes.len() && bytes[i] == b'\'' {
                    let close = match rest[i + 1..].find('\'') {
                        Some(j) => i + 1 + j,
                        None => break,
                    };
                    buf.push_str(&rest[i + 1..close]);
                    i = close + 1;
                }
                tokens.push(Arg::Str(buf));
            }
            b'"' => {
                let close = match rest[i + 1..].find('"') {
                    Some(j) => i + 1 + j,
                    None => break,
                };
                tokens.push(Arg::Var(rest[i + 1..close].to_string()));
                i = close + 1;
            }
            _ => {
                let end = rest[i..].find(' ').map(|j| i + j).unwrap_or(bytes.len());
                tokens.push(Arg::Str(rest[i..end].to_string()));
                i = end;
            }
        }
    }
    let format = match tokens.first() {
        Some(Arg::Str(s)) => s.clone(),
        _ => String::new(),
    };
    (format, tokens.into_iter().skip(1).collect())
}

fn echo_line(state: &mut Value, line: &str) {
    // Terminal echo of the typed line at the current prompt.
    let prompt = get_str(state, "prompt");
    let mut buf = get_str(state, "buffer");
    buf.push_str(&prompt);
    buf.push_str(line);
    buf.push('\n');
    state["buffer"] = json!(buf);
}

fn handle_send_keys(args: &[String]) -> i32 {
    let mut session = String::new();
    let mut literal = false;
    let mut text_parts: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-t" => {
                session = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "-l" => {
                literal = true;
                i += 1;
            }
            "--" => i += 1,
            k => {
                keys.push(k.to_string());
                i += 1;
            }
        }
    }
    if literal {
        text_parts.extend(keys.iter().cloned());
    }
    let mut state = match load(&session) {
        Some(s) => s,
        None => return 1, // can't find session
    };
    advance(&session, &mut state);
    if literal {
        let mut input = get_str(&state, "input_buf");
        for part in &text_parts {
            input.push_str(part);
        }
        state["input_buf"] = json!(input);
    } else {
        for key in &keys {
            match key.as_str() {
                "Enter" => {
                    let input = get_str(&state, "input_buf");
                    state["input_buf"] = json!("");
                    for line in input.split('\n') {
                        echo_line(&mut state, line);
                        let statements: Vec<&str> = line.split(';').collect();
                        let mut queue = state.get("queue").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        for stmt in statements {
                            queue.push(json!(stmt.trim().to_string()));
                        }
                        state["queue"] = Value::Array(queue);
                    }
                    advance(&session, &mut state);
                }
                "C-c" => {
                    state["busy_until"] = json!(0.0);
                    state["queue"] = json!([]);
                    state["input_buf"] = json!("");
                    state["last_exit"] = json!(130);
                    state["pipestatus"] = json!("130");
                }
                _ => {}
            }
        }
    }
    save(&session, &state);
    0
}

fn handle_capture(args: &[String]) -> i32 {
    let mut session = String::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-t" {
            session = args.get(i + 1).cloned().unwrap_or_default();
            i += 2;
        } else {
            i += 1;
        }
    }
    let mut state = match load(&session) {
        Some(s) => s,
        None => return 1,
    };
    advance(&session, &mut state);
    let busy_until = state.get("busy_until").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let idle = now() >= busy_until;
    let buf = get_str(&state, "buffer");
    let prompt = get_str(&state, "prompt");
    let mut out = buf.clone();
    if idle {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(&prompt);
        } else {
            out.push_str(&prompt);
        }
    }
    // capture-pane prints the pane; ensure a trailing newline like real tmux.
    if !out.ends_with('\n') {
        out.push('\n');
    }
    print!("{}", out);
    let _ = std::io::stdout().flush();
    save(&session, &state);
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("tmux 3.4 (fake-for-chhmounh)");
        return 0;
    }
    let cmd = match args.first() {
        Some(c) => c.as_str(),
        None => return 1,
    };
    let rest = &args[1..];
    match cmd {
        "has-session" => {
            let name = flag_value(rest, "-t");
            match name.and_then(|n| load(&n)) {
                Some(_) => 0,
                None => {
                    eprintln!("can't find session");
                    1
                }
            }
        }
        "new-session" => {
            let name = flag_value(rest, "-s").unwrap_or_default();
            if load(&name).is_some() {
                eprintln!("duplicate session: {}", name);
                return 1;
            }
            let cwd = std::env::var("BB_FAKE_CWD").unwrap_or_else(|_| "/workspace".to_string());
            save(&name, &json!({
                "buffer": "",
                "cwd": cwd,
                "busy_until": 0.0,
                "last_exit": 0,
                "pipestatus": "0",
                "queue": [],
                "input_buf": "",
                "prompt": "bash$ ",
            }));
            0
        }
        "kill-session" => {
            let name = flag_value(rest, "-t");
            match name {
                Some(n) => {
                    let _ = fs::remove_file(session_path(&n));
                    0
                }
                None => 1,
            }
        }
        "list-sessions" => {
            if let Ok(entries) = fs::read_dir(state_dir()) {
                let names: Vec<String> = entries
                    .flatten()
                    .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
                    .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned()))
                    .collect();
                for n in names {
                    println!("{}: 1 windows", n);
                }
            }
            0
        }
        "send-keys" => handle_send_keys(rest),
        "capture-pane" => handle_capture(rest),
        _ => {
            eprintln!("fake tmux: unsupported subcommand {}", cmd);
            1
        }
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned())
}
