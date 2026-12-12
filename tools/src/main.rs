//! chh multi-call tool — the Chhmounh_V1 CLI.
//! usage: chh TOOL [ARGS]
//! v1.0 additions: chat (terminal chat with browser AIs), memory (JSONL
//! transcript + compaction), fs (sandboxed navigation), traffic (hub
//! metrics), update (GitHub self-updater).
//! legacy tools: bbpage bblock bbjob bbsess board setmode memnote hand
//!        status watch daily_check doctor verify scope_gate filter bgrep
//!        tokmeter tokpanel memd2 boot ask + aitap img shot cloudeye qhand
//!        burp mem batch eyectl registry write cases
//! (bridge-host is the separate chhmounh-host binary; the hub is chh-hub.)

mod agents;
mod aitap;
mod b10;
mod bblock;
mod bbpage;
mod bbsess;
mod bbjob;
mod bgrep;
mod board;
mod burp;
mod chat;
mod checks;
mod fsmem;
mod imgcmd;
mod merged;
mod memd2;
mod memory;
mod qhand;
mod shot;
mod tokmeter;
mod traffic;
mod update;
mod util;

use std::process::exit;

fn usage() -> ! {
    eprintln!("usage: chh TOOL [ARGS]");
    eprintln!("  v1.0:      chat memory fs traffic update");
    eprintln!("  core:      bbpage bblock bbjob bbsess board setmode memnote hand status watch daily_check doctor verify scope_gate filter bgrep tokmeter tokpanel memd2 boot ask");
    eprintln!("  ai:        aitap img shot cloudeye qhand burp");
    eprintln!("  merged:    mem batch eyectl registry write cases");
    eprintln!("  (global flag: --max-bytes N)");
    exit(2);
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
    }
    // Global clamp flag (kept for compatibility with the live launcher).
    if argv.iter().any(|a| a == "--max-bytes") {
        let pos = argv.iter().position(|a| a == "--max-bytes").unwrap();
        argv.remove(pos);
        if pos < argv.len() && argv[pos].parse::<usize>().is_ok() {
            argv.remove(pos);
        }
    }
    let tool = argv.remove(0);
    let args = argv;
    match tool.as_str() {
        "bbpage" => bbpage::run(&args),
        "bblock" => bblock::run(&args),
        "bbjob" => bbjob::run(&args),
        "bbsess" => bbsess::run(&args),
        "board" => board::run(&args),
        "setmode" => agents::setmode(&args),
        "memnote" => agents::memnote(&args),
        "hand" => agents::hand(&args),
        "status" => agents::status(&args),
        "watch" => agents::watch(&args),
        "ask" => agents::ask(&args),
        "memd2" => memd2::run(&args),
        "boot" => memd2::boot(&args),
        "daily_check" => checks::daily_check(&args),
        "doctor" => checks::doctor(),
        "verify" => checks::verify(&args),
        "scope_gate" => checks::scope_gate(&args),
        "filter" => checks::filter(&args),
        "bgrep" => bgrep::run(&args),
        "tokmeter" => tokmeter::run(&args),
        "tokpanel" => tokmeter::tokpanel(&args),
        "aitap" => aitap::run(&args),
        "img" => imgcmd::run(&args),
        "shot" => shot::run(&args),
        "cloudeye" => shot::cloudeye(&args),
        "qhand" => qhand::run(&args),
        "burp" => burp::run(&args),
        "mem" => merged::mem(&args),
        "batch" => merged::batch(&args),
        "eyectl" => merged::eyectl(&args),
        "registry" => b10::registry(&args),
        "write" => b10::write_cmd(&args),
        "cases" => b10::cases(&args),
        "chat" => chat::run(&args),
        "memory" => memory::run(&args),
        "fs" => fsmem::run(&args),
        "traffic" => traffic::run(&args),
        "update" => update::run(&args),
        "--selftest" => selftest_all(),
        _ => usage(),
    }
}

/// `bb --selftest`: run every tool's selftest in one go.
fn selftest_all() {
    let mut failed = Vec::new();
    macro_rules! try_tool {
        ($name:expr, $body:expr) => {
            match std::panic::catch_unwind(|| {
                $body;
            }) {
                Ok(_) => println!("ok: {}", $name),
                Err(_) => failed.push($name),
            }
        };
    }
    let tmp = std::env::temp_dir().join(format!("bb-all-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    std::env::set_var("BBPAGE_DIR", tmp.join("bbpage"));
    std::env::set_var("BBLOCK_DIR", tmp.join("locks"));
    std::env::set_var("BBJOBS_DIR", tmp.join("jobs"));
    std::env::set_var("BB_HUB_DIR", tmp.join("hub"));
    std::env::set_var("TOKMETER_DIR", tmp.join("tok"));
    std::env::set_var("MEMD_RUN", tmp.join("memd"));
    std::env::set_var("MEMD_BASE", tmp.join("brain"));
    std::env::set_var("SCOPE_DIR", tmp.join("scope"));
    std::fs::create_dir_all(tmp.join("board")).ok();
    std::env::set_var("BB_BOARD_DIR", tmp.join("board"));

    try_tool!("bbpage", bbpage::run(&["selftest".into()]));
    try_tool!("bblock", bblock::run(&["selftest".into()]));
    try_tool!("bbjob", bbjob::run(&["selftest".into()]));
    try_tool!("bbsess", bbsess::run(&["selftest".into()]));
    try_tool!("board", board::run(&["selftest".into()]));
    try_tool!("memd2", memd2::run(&["--selftest".into()]));
    try_tool!("verify", checks::verify(&["--selftest".into()]));
    try_tool!("scope_gate", checks::scope_gate(&["--selftest".into()]));
    try_tool!("tokmeter", tokmeter::run(&["--selftest".into()]));
    try_tool!("img", imgcmd::run(&["--selftest".into()]));
    try_tool!("cloudeye", shot::cloudeye(&["--selftest".into()]));
    try_tool!("qhand", qhand::run(&["--selftest".into()]));
    try_tool!("burp", burp::run(&["--selftest".into()]));
    try_tool!("mem", merged::mem(&["--selftest".into()]));
    try_tool!("memory", memory::run(&["selftest".into()]));
    try_tool!("fs", fsmem::run(&["--selftest".into()]));
    try_tool!("chat", { std::env::set_var("CHH_HUB_PORT", "1"); chat::selftest(); });
    try_tool!("update", update::selftest());

    if failed.is_empty() {
        println!("chh selftest ok");
    } else {
        eprintln!("chh selftest FAILED: {}", failed.join(", "));
        exit(1);
    }
}
