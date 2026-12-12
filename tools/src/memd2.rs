//! memd2: memory-keeper mechanics (buffer -> slices -> prompts -> replies).
//! take MODE | build-sum MODE SLICEFILE | apply-sum MODE REPLYFILE
//! build-compact MODE | apply-compact MODE REPLYFILE | redact FILE | tick
//! | --selftest
//!
//! The summarizer backend (live system: Gemini) is pluggable: if MEMD_CMD is
//! set, build commands run `sh -c "$MEMD_CMD <file>"` and print its reply.

use crate::util::{env_dir, now_epoch};
use chhhub::server::{apply_modes_reply, memd_flush};
use std::fs;
use std::path::PathBuf;

fn memd_run() -> PathBuf {
    env_dir("MEMD_RUN", "~/.chhmounh/hub/memd")
}

fn memd_base() -> PathBuf {
    env_dir("MEMD_BASE", "~/.chhmounh/brain")
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("take") => take(&args[1..]),
        Some("build-sum") => build_sum(&args[1..]),
        Some("apply-sum") => apply_sum(&args[1..]),
        Some("build-compact") => build_compact(&args[1..]),
        Some("apply-compact") => apply_compact(&args[1..]),
        Some("redact") => redact_cmd(&args[1..]),
        Some("tick") => tick(),
        Some("--selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb memd2 take MODE | build-sum MODE SLICEFILE | apply-sum MODE REPLYFILE | build-compact MODE | apply-compact MODE REPLYFILE | redact FILE | tick | --selftest");
    std::process::exit(2);
}

fn take(args: &[String]) {
    let mode = args.first().cloned().unwrap_or_else(|| usage());
    let run = memd_run();
    if run.join("disable").exists() {
        println!("disabled");
        return;
    }
    let buffer = run.join("buffer.log");
    let raw = fs::read_to_string(&buffer).unwrap_or_default();
    if raw.trim().is_empty() {
        println!("empty");
        return;
    }
    fs::create_dir_all(run.join("slices")).ok();
    let slice = run.join("slices").join(format!("{}-{}.txt", mode, now_epoch()));
    fs::write(&slice, &raw).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    fs::write(&buffer, "").ok();
    println!("{}", slice.display());
}

fn build_sum(args: &[String]) {
    let mode = args.first().cloned().unwrap_or_else(|| usage());
    let slice = args.get(1).cloned().unwrap_or_else(|| usage());
    let content = fs::read_to_string(&slice).unwrap_or_else(|_| crate::util::die("cannot read slice file"));
    let prompt = format!(
        "You are the memory keeper for a multi-mode assistant. Update the {} mode memory.\n\
         Reply with ONLY this JSON shape: {{\"modes\": {{\"{}\": {{\"short\": \"<2-4 lines>\", \"long_add\": \"<stable facts, one per line>\"}}}}}}\n\
         --- CHAT SLICE START ---\n{}\n--- CHAT SLICE END ---\n",
        mode, mode, content
    );
    emit_prompt(&mode, &prompt, "sum")
}

fn build_compact(args: &[String]) {
    let mode = args.first().cloned().unwrap_or_else(|| usage());
    let base = memd_base();
    let long = fs::read_to_string(base.join("modes").join(&mode).join("long-term.md")).unwrap_or_default();
    let prompt = format!(
        "You are the long-term memory keeper for the {} mode. Compact the long-term memory below: keep stable facts, drop stale detail.\n\
         Reply with ONLY this JSON shape: {{\"modes\": {{\"{}\": {{\"short\": \"\", \"long_add\": \"<new compact long-term memory>\"}}}}}}\n\
         --- CURRENT LONG-TERM START ---\n{}\n--- CURRENT LONG-TERM END ---\n",
        mode, mode, long
    );
    emit_prompt(&mode, &prompt, "compact")
}

fn emit_prompt(mode: &str, prompt: &str, kind: &str) -> ! {
    let run = memd_run();
    fs::create_dir_all(run.join("prompts")).ok();
    let path = run.join("prompts").join(format!("{}-{}-{}.prompt", mode, kind, now_epoch()));
    fs::write(&path, prompt).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    if let Ok(cmd) = std::env::var("MEMD_CMD") {
        let out = std::process::Command::new("sh").arg("-c").arg(format!("{} {}", cmd, path.display())).output();
        match out {
            Ok(o) if o.status.success() => {
                print!("{}", String::from_utf8_lossy(&o.stdout));
                std::process::exit(0);
            }
            _ => crate::util::die("timeout waiting for summarizer"),
        }
    }
    println!("{}", path.display());
    std::process::exit(0);
}

fn apply_sum(args: &[String]) {
    match apply_sum_inner(args) {
        Ok(msg) => println!("{}", msg),
        Err(e) => crate::util::die(&e),
    }
}

fn apply_sum_inner(args: &[String]) -> Result<String, String> {
    let reply_path = args.get(1).cloned().ok_or_else(|| "usage: bb memd2 apply-sum MODE REPLYFILE".to_string())?;
    let reply = fs::read_to_string(&reply_path).map_err(|_| "cannot read reply file".to_string())?;
    let touched = apply_modes_reply(&memd_base(), &reply)?;
    if touched.is_empty() {
        return Err("reply has no long_add".to_string());
    }
    Ok(format!("applied {}", touched.join(", ")))
}

fn apply_compact(args: &[String]) {
    let mode = args.first().cloned().unwrap_or_else(|| usage());
    let reply_path = args.get(1).cloned().unwrap_or_else(|| usage());
    let reply = fs::read_to_string(&reply_path).unwrap_or_else(|_| crate::util::die("cannot read reply file"));
    let parsed: serde_json::Value = serde_json::from_str(reply.trim()).unwrap_or_else(|_| crate::util::die("reply has no modes object"));
    let body = parsed["modes"][&mode]["long_add"].as_str().unwrap_or_else(|| crate::util::die("reply has no long_add"));
    let dir = memd_base().join("modes").join(&mode);
    fs::create_dir_all(&dir).ok();
    let long = dir.join("long-term.md");
    if long.exists() {
        fs::create_dir_all(dir.join("archive")).ok();
        let archive = dir.join("archive").join(format!("long-term-{}.md", now_epoch()));
        fs::rename(&long, &archive).ok();
    }
    fs::write(&long, format!("{}\n", body)).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("compact applied to {}", mode);
}

fn redact_cmd(args: &[String]) {
    let text = match args.first().map(String::as_str) {
        Some("-") => {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).unwrap_or_default();
            s
        }
        Some(f) => fs::read_to_string(f).unwrap_or_else(|_| crate::util::die("cannot read file")),
        None => usage(),
    };
    println!("{}", chhhub::redact::redact_text(&text));
}

fn tick() {
    let run = memd_run();
    let base = memd_base();
    let cmd = std::env::var("MEMD_CMD").ok();
    match memd_flush(&run, Some(&base), cmd.as_deref()) {
        Ok(msg) => println!("{}", msg),
        Err(e) => crate::util::die(&e.to_string()),
    }
}

/// boot AGENT MODE [--offset K] [--max-bytes B]: print the mode's memory
/// bundle (global rules + tool registry + persona + active + short-term),
/// paged exactly like bbpage. Read-only: boot never writes memory.
pub fn boot(args: &[String]) {
    let mut offset = 0usize;
    let mut max_bytes = 6000usize;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--offset" => {
                offset = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(0);
                i += 2;
            }
            "--max-bytes" => {
                max_bytes = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(6000);
                i += 2;
            }
            other => {
                pos.push(other.to_string());
                i += 1;
            }
        }
    }
    if pos.len() < 2 {
        eprintln!("usage: bb boot AGENT MODE [--offset K] [--max-bytes B]");
        std::process::exit(2);
    }
    let agent_ok = pos[0].starts_with("agent")
        && pos[0][5..].parse::<u32>().map(|n| (1..=20).contains(&n)).unwrap_or(false);
    if !agent_ok {
        crate::util::die("agent must be agent1..agent20");
    }
    let mode = &pos[1];
    let base = memd_base();
    let read_or = |p: PathBuf| -> String {
        fs::read_to_string(&p).unwrap_or_else(|_| "(none)".to_string())
    };
    let bundle = format!(
        "## Global rules (always loaded)\n{}\n\n## Tool registry\n{}\n\n## Persona ({})\n{}\n\n## Active task\n{}\n\n## Short-term memory\n{}\n",
        read_or(base.join("shared/global-rules.md")),
        read_or(base.join("shared/tool-registry.md")),
        mode,
        read_or(base.join(format!("modes/{}/persona.md", mode))),
        read_or(base.join(format!("modes/{}/active.md", mode))),
        read_or(base.join(format!("modes/{}/short-term.md", mode))),
    );
    let bytes = bundle.as_bytes();
    let total = bytes.len();
    let start = offset.min(total);
    let end = (start + max_bytes).min(total);
    let s = crate::util::char_boundary(bytes, start);
    let e = crate::util::char_boundary(bytes, end);
    print!("{}", String::from_utf8_lossy(&bytes[s..e]));
    if e < total {
        println!(
            "TRUNCATED showing bytes {}-{} of {}, continue with: bb boot {} {} --offset {}",
            s, e, total, pos[0], mode, e
        );
    }
}

fn selftest() {
    let tmp = tempfile::tempdir().expect("tmp").into_path();
    let run = tmp.join("memd");
    let base = tmp.join("brain");
    std::env::set_var("MEMD_RUN", &run);
    std::env::set_var("MEMD_BASE", &base);
    std::env::remove_var("MEMD_CMD");

    // kill switch: disable stops everything.
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("disable"), "").unwrap();
    assert_eq!(memd_flush(&run, Some(&base), None).unwrap(), "disabled");
    fs::remove_file(run.join("disable")).unwrap();
    // nosum pauses chunking.
    fs::write(run.join("nosum"), "").unwrap();
    assert_eq!(memd_flush(&run, Some(&base), None).unwrap(), "nosum");
    fs::remove_file(run.join("nosum")).unwrap();
    // empty buffer -> empty.
    assert_eq!(memd_flush(&run, Some(&base), None).unwrap(), "empty");
    // small + fresh buffer -> waiting.
    fs::write(run.join("buffer.log"), "[agent4 12:54] USER: hi\n").unwrap();
    assert_eq!(memd_flush(&run, Some(&base), None).unwrap(), "waiting");

    // force a chunk by making the buffer big; content must come out redacted.
    let secret = format!("key=abc123 {} real text\n", "d".repeat(40));
    fs::write(run.join("buffer.log"), secret.repeat(1000)).unwrap();
    let msg = memd_flush(&run, Some(&base), None).unwrap();
    assert!(msg.starts_with("chunked"), "{}", msg);
    let chunk = msg.trim_start_matches("chunked ").to_string();
    let body = fs::read_to_string(&chunk).unwrap();
    assert!(body.contains("key=[REDACTED]"), "{}", body);
    assert!(!body.contains("abc123"));
    // buffer was emptied by the flush.
    assert!(fs::read_to_string(run.join("buffer.log")).unwrap().trim().is_empty());

    // apply a modes reply into the memory tree.
    fs::write(
        run.join("r1.reply"),
        r#"{"modes": {"builder": {"short": "did X", "long_add": "fact one\nfact two"}, "ctf": {"short": "", "long_add": ""}}}"#,
    )
    .unwrap();
    apply_sum(&["builder".into(), run.join("r1.reply").display().to_string()]);
    let short = fs::read_to_string(base.join("modes").join("builder").join("short-term.md")).unwrap();
    let long = fs::read_to_string(base.join("modes").join("builder").join("long-term.md")).unwrap();
    assert!(short.contains("did X"));
    assert!(long.contains("fact one"));
    // ctf skipped (empty body).
    assert!(!base.join("modes").join("ctf").exists());

    // compact: archives old long-term and writes the new one.
    fs::write(
        run.join("r2.reply"),
        r#"{"modes": {"builder": {"short": "", "long_add": "compacted facts"}}}"#,
    )
    .unwrap();
    apply_compact(&["builder".into(), run.join("r2.reply").display().to_string()]);
    let long2 = fs::read_to_string(base.join("modes").join("builder").join("long-term.md")).unwrap();
    assert!(long2.contains("compacted facts"));
    assert!(base.join("modes").join("builder").join("archive").exists());

    // malformed replies rejected with the live wording (no process exit).
    fs::write(run.join("r3.reply"), "{}").unwrap();
    let bad = apply_sum_inner(&["builder".into(), run.join("r3.reply").display().to_string()]);
    assert_eq!(bad.unwrap_err(), "reply has no modes object");
    println!("memd2 selftest ok");
}
