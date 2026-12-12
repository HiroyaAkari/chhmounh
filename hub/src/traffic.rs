//! Hub traffic metrics (docs/DESIGN-TRAFFIC.md): atomics for every counter,
//! a per-agent table, and an atomic `traffic.json` snapshot the CLI reads
//! (`chh traffic`). Backpressure policy lives in server.rs routing: past
//! QUEUE_SOFT the hub drops low-priority frames (notes), past QUEUE_HARD it
//! refuses everything but run results and chat replies.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

pub const QUEUE_SOFT: u64 = 1024;
pub const QUEUE_HARD: u64 = 4096;

#[derive(Default)]
struct AgentStat {
    in_frames: AtomicU64,
    out_frames: AtomicU64,
    drops: AtomicU64,
}

pub struct Traffic {
    start: Instant,
    frames_in: AtomicU64,
    frames_out: AtomicU64,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    routed: AtomicU64,
    to_hub: AtomicU64,
    nack: AtomicU64,
    dropped: AtomicU64,
    drops_note: AtomicU64,
    drops_mem: AtomicU64,
    max_queue: AtomicU64,
    agents: Mutex<BTreeMap<String, AgentStat>>,
}

impl Traffic {
    pub fn new() -> Traffic {
        Traffic {
            start: Instant::now(),
            frames_in: AtomicU64::new(0),
            frames_out: AtomicU64::new(0),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            routed: AtomicU64::new(0),
            to_hub: AtomicU64::new(0),
            nack: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            drops_note: AtomicU64::new(0),
            drops_mem: AtomicU64::new(0),
            max_queue: AtomicU64::new(0),
            agents: Mutex::new(BTreeMap::new()),
        }
    }

    fn agent_stat(&self, name: &str) {
        let mut map = self.agents.lock().unwrap();
        map.entry(name.to_string()).or_insert_with(AgentStat::default);
    }

    pub fn record_in(&self, name: &str, bytes: usize) {
        self.frames_in.fetch_add(1, Ordering::Relaxed);
        self.bytes_in.fetch_add(bytes as u64, Ordering::Relaxed);
        self.agent_stat(name);
        let map = self.agents.lock().unwrap();
        if let Some(a) = map.get(name) {
            a.in_frames.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_out(&self, name: &str, bytes: usize) {
        self.frames_out.fetch_add(1, Ordering::Relaxed);
        self.bytes_out.fetch_add(bytes as u64, Ordering::Relaxed);
        self.routed.fetch_add(1, Ordering::Relaxed);
        self.agent_stat(name);
        let map = self.agents.lock().unwrap();
        if let Some(a) = map.get(name) {
            a.out_frames.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_to_hub(&self, bytes: usize) {
        self.to_hub.fetch_add(1, Ordering::Relaxed);
        self.routed.fetch_add(1, Ordering::Relaxed);
        self.bytes_in.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn record_nack(&self) {
        self.nack.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_drop(&self, name: &str, kind: &str) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        match kind {
            "note" => {
                self.drops_note.fetch_add(1, Ordering::Relaxed);
            }
            "mem" => {
                self.drops_mem.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        self.agent_stat(name);
        let map = self.agents.lock().unwrap();
        if let Some(a) = map.get(name) {
            a.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_queue_depth(&self, depth: u64) {
        let mut cur = self.max_queue.load(Ordering::Relaxed);
        while depth > cur {
            match self
                .max_queue
                .compare_exchange(cur, depth, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Snapshot as the traffic.json payload.
    pub fn snapshot(&self, updated: &str) -> serde_json::Value {
        let agents: serde_json::Map<String, serde_json::Value> = self
            .agents
            .lock()
            .unwrap()
            .iter()
            .map(|(name, a)| {
                (
                    name.clone(),
                    serde_json::json!({
                        "in": a.in_frames.load(Ordering::Relaxed),
                        "out": a.out_frames.load(Ordering::Relaxed),
                        "drops": a.drops.load(Ordering::Relaxed),
                    }),
                )
            })
            .collect();
        serde_json::json!({
            "updated": updated,
            "uptime": self.start.elapsed().as_secs(),
            "frames_in": self.frames_in.load(Ordering::Relaxed),
            "frames_out": self.frames_out.load(Ordering::Relaxed),
            "bytes_in": self.bytes_in.load(Ordering::Relaxed),
            "bytes_out": self.bytes_out.load(Ordering::Relaxed),
            "routed": self.routed.load(Ordering::Relaxed),
            "to_hub": self.to_hub.load(Ordering::Relaxed),
            "nack": self.nack.load(Ordering::Relaxed),
            "dropped": self.dropped.load(Ordering::Relaxed),
            "drops_note": self.drops_note.load(Ordering::Relaxed),
            "drops_mem": self.drops_mem.load(Ordering::Relaxed),
            "max_queue": self.max_queue.load(Ordering::Relaxed),
            "agents": serde_json::Value::Object(agents),
        })
    }
}
