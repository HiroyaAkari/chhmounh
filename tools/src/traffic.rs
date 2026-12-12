//! `chh traffic` — reads the hub's live traffic metrics snapshot
//! (`~/.chhmounh/hub/traffic.json`, written by chh-hub every flush) and
//! prints rates, per-agent counters and drops. See docs/DESIGN-TRAFFIC.md
//! for the full traffic-system design.

use crate::util::{env_dir2, iso_now, read_json};
use serde_json::Value;
use std::time::{Duration, Instant};

fn traffic_file() -> std::path::PathBuf {
    env_dir2("CHH_HUB_DIR", "BB_HUB_DIR", "~/.chhmounh/hub").join("traffic.json")
}

pub fn run(args: &[String]) {
    let mut watch = false;
    let mut interval: u64 = 5;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--watch" => watch = true,
            "--json" => {}
            "--interval" => {
                interval = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(5).max(1);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    if watch {
        let started = Instant::now();
        let mut prev_in: u64 = 0;
        let mut prev_out: u64 = 0;
        let mut prev_at = Instant::now();
        loop {
            let snap = read_json(&traffic_file()).unwrap_or(Value::Null);
            let (fin, fout) = (
                snap.get("frames_in").and_then(|v| v.as_u64()).unwrap_or(0),
                snap.get("frames_out").and_then(|v| v.as_u64()).unwrap_or(0),
            );
            let dt = prev_at.elapsed().as_secs_f64().max(0.001);
            println!(
                "{}\tin={:.1}/s out={:.1}/s\trouted={} drops={} queue_max={}",
                iso_now(),
                (fin.saturating_sub(prev_in)) as f64 / dt,
                (fout.saturating_sub(prev_out)) as f64 / dt,
                snap.get("routed").and_then(|v| v.as_u64()).unwrap_or(0),
                snap.get("dropped").and_then(|v| v.as_u64()).unwrap_or(0),
                snap.get("max_queue").and_then(|v| v.as_u64()).unwrap_or(0),
            );
            prev_in = fin;
            prev_out = fout;
            prev_at = Instant::now();
            std::thread::sleep(Duration::from_secs(interval));
            if started.elapsed() > Duration::from_secs(86400) {
                break; // safety stop after a day
            }
        }
    } else {
        print_snapshot();
    }
}

fn print_snapshot() {
    let snap = match read_json(&traffic_file()) {
        Some(v) if !v.is_null() => v,
        _ => {
            println!("no traffic.json yet — is chh-hub running? (default ~/.chhmounh/hub/traffic.json)");
            return;
        }
    };
    println!("chhmounh traffic — {}", snap.get("updated").and_then(|u| u.as_str()).unwrap_or("?"));
    println!(
        "  frames in/out:   {} / {}",
        snap.get("frames_in").and_then(|v| v.as_u64()).unwrap_or(0),
        snap.get("frames_out").and_then(|v| v.as_u64()).unwrap_or(0),
    );
    println!(
        "  bytes in/out:    {} / {}",
        snap.get("bytes_in").and_then(|v| v.as_u64()).unwrap_or(0),
        snap.get("bytes_out").and_then(|v| v.as_u64()).unwrap_or(0),
    );
    println!(
        "  routed/to-hub:   {} / {}",
        snap.get("routed").and_then(|v| v.as_u64()).unwrap_or(0),
        snap.get("to_hub").and_then(|v| v.as_u64()).unwrap_or(0),
    );
    println!(
        "  nack/dropped:    {} / {} (mem drops: {})",
        snap.get("nack").and_then(|v| v.as_u64()).unwrap_or(0),
        snap.get("dropped").and_then(|v| v.as_u64()).unwrap_or(0),
        snap.get("drops_mem").and_then(|v| v.as_u64()).unwrap_or(0),
    );
    println!(
        "  peak queue:      {} frames, uptime {} s",
        snap.get("max_queue").and_then(|v| v.as_u64()).unwrap_or(0),
        snap.get("uptime").and_then(|v| v.as_u64()).unwrap_or(0),
    );
    if let Some(agents) = snap.get("agents").and_then(|a| a.as_object()) {
        println!("  agents:");
        for (name, a) in agents {
            println!(
                "    {:<12} in={:<6} out={:<6} drops={}",
                name,
                a.get("in").and_then(|v| v.as_u64()).unwrap_or(0),
                a.get("out").and_then(|v| v.as_u64()).unwrap_or(0),
                a.get("drops").and_then(|v| v.as_u64()).unwrap_or(0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_missing_file_gracefully() {
        std::env::set_var("CHH_HUB_DIR", "/tmp/chh-traffic-missing");
        super::print_snapshot(); // must not panic
        std::env::remove_var("CHH_HUB_DIR");
    }
}
