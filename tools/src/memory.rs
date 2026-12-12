//! Chhmounh_V1 memory system — append-only JSONL + compaction
//! (docs/DESIGN-MEMORY.md).
//!
//! Layout under `~/.chhmounh/memory/` (env `CHH_MEMORY_DIR`):
//! * `transcript/<agent>.jsonl` — append-only event log; the file is never
//!   rewritten in place. Every prompt, reply, run, limit and error lands
//!   here as one JSON line, redacted before write.
//! * `facts/<agent>.jsonl` — durable distilled facts (manual or AI-curated).
//! * `summary/<agent>.md` — rolling compacted summary; the previous version
//!   is archived, never deleted.
//! * `archive/<agent>-<ts>.jsonl` — raw events that were folded into a
//!   summary (compaction moves them; nothing is ever lost).
//! * `ingest.offset` — how far `memory tick` has consumed
//!   `~/.chhmounh/hub/messages.log`.
//!
//! Compaction is trigger-based: `compact` runs when the transcript exceeds
//! `--keep` events (default 400 tail kept) and archives the rest with an
//! AI-written or heuristic summary. `chh memory tick` = ingest + threshold
//! check, designed for the nightly systemd timer / Task Scheduler job the
//! installers register.

use crate::util::{append_line, atomic_write, clamp_len, env_dir2, expand_tilde, home, iso_now, now_epoch};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_KEEP: usize = 400;

pub fn memory_dir() -> PathBuf {
    env_dir2("CHH_MEMORY_DIR", "BB_MEMORY_DIR", "~/.chhmounh/memory")
}

fn transcript_path(agent: &str) -> PathBuf {
    memory_dir().join("transcript").join(format!("{}.jsonl", safe_name(agent)))
}

fn facts_path(agent: &str) -> PathBuf {
    memory_dir().join("facts").join(format!("{}.jsonl", safe_name(agent)))
}

fn summary_path(agent: &str) -> PathBuf {
    memory_dir().join("summary").join(format!("{}.md", safe_name(agent)))
}

fn archive_dir() -> PathBuf {
    memory_dir().join("archive")
}

fn safe_name(agent: &str) -> String {
    let cleaned: String = agent
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "main".into()
    } else {
        cleaned
    }
}

/// Redact before anything is persisted (same rules as the hub's memd layer).
fn redact(text: &str) -> String {
    chhhub::redact::redact_text(text)
}

/// One append-only event line (public: chat and other tools record live).
pub fn append_event(agent: &str, kind: &str, text: &str, meta: Value) -> Result<(), String> {
    event(agent, kind, text, meta)
}

fn event(agent: &str, kind: &str, text: &str, meta: Value) -> Result<(), String> {
    let line = json!({
        "ts": iso_now(),
        "agent": safe_name(agent),
        "kind": kind,
        "text": redact(&clamp_len(text, 4000)),
        "meta": meta,
    });
    append_line(&transcript_path(agent), &line.to_string())
}

/* ---------------- CLI ---------------- */

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("add") => add(&args[1..]),
        Some("show") => show(&args[1..]),
        Some("recall") => recall(&args[1..]),
        Some("facts") => facts(&args[1..]),
        Some("compact") => compact(&args[1..]),
        Some("tick") => tick(&args[1..]),
        Some("ls") | Some("list") => list_agents(),
        Some("selftest") | Some("--selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("chh memory — Chhmounh_V1 JSONL memory system");
    eprintln!("usage:");
    eprintln!("  chh memory add AGENT KIND TEXT        kinds: prompt reply run note limit error");
    eprintln!("  chh memory show AGENT [N]            summary + last N events (default 12)");
    eprintln!("  chh memory recall AGENT [REGEX]      summary + facts + matching events");
    eprintln!("  chh memory facts AGENT add TEXT");
    eprintln!("  chh memory facts AGENT show");
    eprintln!("  chh memory compact AGENT [--keep N] [--ai PROVIDER] [--force]");
    eprintln!("  chh memory tick                      ingest hub messages.log + maybe compact");
    eprintln!("  chh memory ls                        agents + sizes");
    std::process::exit(2);
}

fn add(args: &[String]) {
    let (agent, kind) = (args.first().cloned().unwrap_or_default(), args.get(1).cloned().unwrap_or_default());
    let text = args.get(2..).map(|rest| rest.join(" ")).unwrap_or_default();
    if agent.is_empty() || text.trim().is_empty() {
        usage();
    }
    match kind.as_str() {
        "prompt" | "reply" | "run" | "note" | "limit" | "error" | "handoff" | "chat" => {}
        _ => usage(),
    }
    event(&agent, &kind, &text, json!({ "src": "cli" }))
        .unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("added {} event to {}", kind, safe_name(&agent));
}

fn read_events(path: &Path) -> Vec<Value> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

fn show(args: &[String]) {
    let agent = args.first().cloned().unwrap_or_else(|| usage());
    let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(12);
    let events = read_events(&transcript_path(&agent));
    print_summary(&agent);
    let start = events.len().saturating_sub(n);
    for e in &events[start..] {
        println!(
            "{}\t{}\t{}",
            e["ts"].as_str().unwrap_or("?"),
            e["kind"].as_str().unwrap_or("?"),
            clamp_len(e["text"].as_str().unwrap_or(""), 160)
        );
    }
    println!(
        "--- {} event(s) total (showing last {})",
        events.len(),
        events.len().saturating_sub(start)
    );
}

fn recall(args: &[String]) {
    let agent = args.first().cloned().unwrap_or_else(|| usage());
    let pattern = args.get(1).map(|s| s.as_str()).filter(|s| !s.is_empty());
    print_summary(&agent);
    let fact_lines: Vec<Value> = read_events(&facts_path(&agent));
    for f in &fact_lines {
        println!("fact\t{}\t{}", f["ts"].as_str().unwrap_or("?"), f["text"].as_str().unwrap_or(""));
    }
    let events = read_events(&transcript_path(&agent));
    let re = pattern.and_then(|p| regex::Regex::new(p).ok());
    let mut shown = 0;
    if let Some(re) = &re {
        for e in events.iter().rev() {
            if shown >= 40 {
                break;
            }
            let text = e["text"].as_str().unwrap_or("");
            if re.is_match(text) {
                shown += 1;
                println!(
                    "match\t{}\t{}\t{}",
                    e["ts"].as_str().unwrap_or("?"),
                    e["kind"].as_str().unwrap_or("?"),
                    clamp_len(text, 200)
                );
            }
        }
    }
    println!(
        "--- {} fact(s), {} event(s){}",
        fact_lines.len(),
        events.len(),
        if re.is_some() { format!(", {} match(es) shown", shown) } else { String::new() }
    );
}

fn facts(args: &[String]) {
    let agent = args.first().cloned().unwrap_or_else(|| usage());
    match args.get(1).map(String::as_str) {
        Some("add") => {
            let text = args.get(2..).map(|r| r.join(" ")).unwrap_or_default();
            if text.trim().is_empty() {
                usage();
            }
            let line = json!({ "ts": iso_now(), "text": redact(&clamp_len(&text, 1000)) });
            append_line(&facts_path(&agent), &line.to_string())
                .unwrap_or_else(|e| crate::util::die(&e.to_string()));
            println!("fact added");
        }
        Some("show") | None => {
            for f in read_events(&facts_path(&agent)) {
                println!("{}\t{}", f["ts"].as_str().unwrap_or("?"), f["text"].as_str().unwrap_or(""));
            }
        }
        _ => usage(),
    }
}

fn print_summary(agent: &str) {
    let path = summary_path(agent);
    match fs::read_to_string(&path) {
        Ok(s) if !s.trim().is_empty() => {
            println!("=== summary ({} lines, {} B) ===", s.lines().count(), s.len());
            for line in s.lines().take(14) {
                println!("| {}", line);
            }
            let rest = s.lines().count().saturating_sub(14);
            if rest > 0 {
                println!("| ... (+{} more lines: chh memory compact see full)", rest);
            }
        }
        _ => println!("=== no summary yet (compact will create one) ==="),
    }
}

/* ---------------- compaction ---------------- */

fn compact(args: &[String]) {
    let mut agent = String::new();
    let mut keep = DEFAULT_KEEP;
    let mut ai: Option<String> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--keep" => {
                keep = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_KEEP);
                i += 1;
            }
            "--ai" => {
                ai = args.get(i + 1).cloned();
                i += 1;
            }
            "--force" => force = true,
            other => agent = other.to_string(),
        }
        i += 1;
    }
    if agent.is_empty() {
        usage();
    }
    let path = transcript_path(&agent);
    let events = read_events(&path);
    if events.len() <= keep && !force {
        println!("{} events, at or below keep={} — nothing to compact", events.len(), keep);
        return;
    }
    let split = events.len().saturating_sub(keep);
    let (head, tail) = events.split_at(split);

    // Build the new summary: prior summary + AI or heuristic digest of head.
    let prior = fs::read_to_string(summary_path(&agent)).unwrap_or_default();
    let digest = ai
        .map(|provider| ai_summary(&agent, &prior, head, &provider))
        .unwrap_or_else(|| heuristic_summary(head));
    let summary = format!(
        "# {} — rolling summary ({} events folded)\n\n{}\n\n---\nprior summary:\n{}\n",
        safe_name(&agent),
        head.len(),
        digest,
        if prior.trim().is_empty() { "(none)" } else { &prior }
    );

    // Archive the head verbatim (never deleted), keep the tail + pointer.
    let archive = archive_dir().join(format!(
        "{}-{}.jsonl",
        safe_name(&agent),
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(archive_dir()).ok();
    let mut body = String::new();
    for e in head {
        body.push_str(&e.to_string());
        body.push('\n');
    }
    fs::write(&archive, body).map_err(|e| e.to_string())
        .unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let mut new_tail = String::new();
    new_tail.push_str(
        &json!({
            "ts": iso_now(),
            "agent": safe_name(&agent),
            "kind": "compact",
            "text": format!("compacted {} events into summary; archive: {}", head.len(), archive.display()),
            "meta": { "archived": head.len(), "keep": keep },
        })
        .to_string(),
    );
    new_tail.push('\n');
    for e in tail {
        new_tail.push_str(&e.to_string());
        new_tail.push('\n');
    }
    // Atomic rewrite: temp file + rename (the archive already holds the head).
    let tmp = path.with_extension("jsonl.new");
    {
        let mut f = fs::File::create(&tmp).map_err(|e| e.to_string()).unwrap();
        f.write_all(new_tail.as_bytes()).ok();
    }
    fs::rename(&tmp, &path).map_err(|e| e.to_string()).unwrap();
    atomic_write(&summary_path(&agent), &summary).ok();
    println!(
        "compacted: {} -> archive ({} events), kept {} tail, summary updated ({} B)",
        archive.display(),
        head.len(),
        tail.len(),
        summary.len()
    );
}

/// Heuristic (no-model) digest: user asks kept short, replies one-liners,
/// runs one-liners; consecutive duplicate texts collapse.
fn heuristic_summary(events: &[Value]) -> String {
    let mut out = String::new();
    let mut last: String = String::new();
    for e in events {
        let kind = e["kind"].as_str().unwrap_or("?");
        let text = e["text"].as_str().unwrap_or("");
        if text == last {
            continue; // collapse duplicates
        }
        last = text.to_string();
        let width = if kind == "prompt" { 120 } else { 100 };
        out.push_str(&format!("- [{}] {}\n", kind, clamp_len(text, width)));
    }
    if out.is_empty() {
        out.push_str("(no events)\n");
    }
    out
}

/// AI digest via an aitap provider (optional; works offline without it).
fn ai_summary(agent: &str, prior: &str, events: &[Value], provider: &str) -> String {
    let cfg = match chhaitap::resolve(provider, None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("chh memory: ai provider {} unavailable ({}), using heuristic digest", provider, e);
            return heuristic_summary(events);
        }
    };
    let corpus: String = events
        .iter()
        .map(|e| format!("[{}] {}", e["kind"].as_str().unwrap_or("?"), clamp_len(e["text"].as_str().unwrap_or(""), 400)))
        .collect::<Vec<_>>()
        .join("\n");
    let messages = vec![
        chhaitap::chat::ChatMessage::system(
            "You distill an agent's event log into a terse memory summary. Keep facts, decisions, open issues. Max 60 lines. Plain text.",
        ),
        chhaitap::chat::ChatMessage::user(format!(
            "Prior summary:\n{}\n\nEvents:\n{}\n\nWrite the updated rolling summary.",
            if prior.trim().is_empty() { "(none)" } else { prior },
            clamp_len(&corpus, 12000)
        )),
    ];
    let opts = chhaitap::chat::AskOptions {
        timeout: Some(std::time::Duration::from_secs(90)),
        ..Default::default()
    };
    match chhaitap::chat::ask(&cfg, &messages, &opts, &|_| {}, &|_| {}) {
        Ok(r) if !r.text.trim().is_empty() => r.text,
        _ => {
            eprintln!("chh memory: ai digest failed; using heuristic");
            heuristic_summary(events)
        }
    }
    .replace("\r\n", "\n")
    .to_string()
}

/* ---------------- tick (ingest + threshold) ---------------- */

fn tick(args: &[String]) {
    let force_compact = args.iter().any(|a| a == "--compact");
    let hub_dir = env_dir2("CHH_HUB_DIR", "BB_HUB_DIR", "~/.chhmounh/hub");
    let log = hub_dir.join("messages.log");
    let offset_path = memory_dir().join("ingest.offset");
    if !log.exists() {
        println!("no hub message log at {} — nothing to ingest", log.display());
        return;
    }
    let size = match fs::metadata(&log) {
        Ok(m) => m.len() as usize,
        Err(_) => 0,
    };
    let mut offset: usize = fs::read_to_string(&offset_path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if offset > size {
        offset = 0; // log rotated / truncated: start over
    }
    let raw = fs::read_to_string(&log).unwrap_or_default();
    let tail = &raw[offset.min(raw.len())..];
    let mut ingested = 0;
    let mut agents: Vec<String> = Vec::new();
    for line in tail.lines() {
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let from = v.get("from").and_then(|f| f.as_str()).unwrap_or("").to_string();
        let payload = &v["payload"];
        let text = payload.get("text").and_then(|t| t.as_str()).unwrap_or("");
        if from.is_empty() || text.is_empty() {
            continue;
        }
        let kind = match payload.get("t").and_then(|t| t.as_str()).unwrap_or("") {
            "mem" => "reply",
            "prompt" | "chat" => "prompt",
            "run-result" => "run",
            "note" => "note",
            "error" => "error",
            _ => "chat",
        };
        let agent = if from == "hub" || from == "cli" {
            v.get("to").and_then(|t| t.as_str()).unwrap_or("main").to_string()
        } else {
            from
        };
        if !agents.contains(&agent) {
            agents.push(agent.clone());
        }
        let _ = event(&agent, kind, text, json!({ "src": "hub", "hub_id": v.get("id").cloned().unwrap_or(Value::Null) }));
        ingested += 1;
    }
    // Persist new offset.
    atomic_write(&offset_path, &format!("{}\n", raw.len())).ok();
    println!("ingested {} event(s) for {} agent(s)", ingested, agents.len().max(1));
    // Threshold check per agent.
    for agent in agents {
        let n = read_events(&transcript_path(&agent)).len();
        if n > DEFAULT_KEEP * 3 || force_compact {
            compact(&[agent]);
        } else {
            println!("{}: {} events (compact at {})", agent, n, DEFAULT_KEEP * 3);
        }
    }
}

fn list_agents() {
    let dir = memory_dir().join("transcript");
    if !dir.exists() {
        println!("(no transcripts yet)");
        return;
    }
    let mut entries: Vec<(String, usize, u64)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) == Some("jsonl") {
                let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string();
                let lines = fs::read_to_string(&path).unwrap_or_default().lines().count();
                let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                entries.push((name, lines, bytes));
            }
        }
    }
    if entries.is_empty() {
        println!("(no transcripts yet)");
        return;
    }
    entries.sort();
    for (name, lines, bytes) in entries {
        println!("{}\t{} events\t{} B", name, lines, bytes);
    }
}

/* ---------------- selftest ---------------- */

fn selftest() {
    let dir = expand_tilde("/tmp").join(format!("chh-mem-selftest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    std::env::set_var("CHH_MEMORY_DIR", &dir);
    let agent = "selftest";
    // add events
    for i in 0..6 {
        event(agent, "prompt", &format!("question number {}", i), json!({}))
            .unwrap_or_else(|e| crate::util::die(&e.to_string()));
        event(agent, "reply", &format!("answer number {}", i), json!({}))
            .unwrap_or_else(|e| crate::util::die(&e.to_string()));
        event(agent, "run", &format!("nmap -sV target-{} password=hunter2", i), json!({}))
            .unwrap_or_else(|e| crate::util::die(&e.to_string()));
    }
    // redaction must have scrubbed the password
    let raw = fs::read_to_string(transcript_path(agent)).unwrap();
    assert!(raw.contains("password=[REDACTED]"), "redaction failed: {}", raw);
    // facts
    append_line(&facts_path(agent), &json!({ "ts": iso_now(), "text": "prefers concise answers" }).to_string()).unwrap();
    // compact with keep=4 -> archive + tail
    compact(&[agent.into(), "--keep".into(), "4".into(), "--force".into()]);
    let after = read_events(&transcript_path(agent));
    assert!(after.len() <= 6, "tail too large: {}", after.len());
    assert!(after[0]["kind"] == "compact", "pointer event missing");
    let summary = fs::read_to_string(summary_path(agent)).unwrap();
    assert!(summary.contains("rolling summary"), "bad summary: {}", &summary[..summary.len().min(80)]);
    // archive exists
    assert!(fs::read_dir(archive_dir()).unwrap().next().is_some(), "archive empty");
    // show/recall do not crash (they print to stdout)
    show(&[agent.into(), "3".into()]);
    recall(&[agent.into()]);
    list_agents();
    let _ = fs::remove_dir_all(&dir);
    std::env::remove_var("CHH_MEMORY_DIR");
    println!("ok: memory selftest (append, redact, compact, archive, recall)");
}

#[allow(dead_code)]
fn unused_home() -> PathBuf {
    home()
}

#[allow(dead_code)]
fn unused_now_epoch() -> i64 {
    now_epoch()
}
