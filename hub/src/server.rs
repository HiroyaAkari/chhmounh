//! chh-hub server: threaded WebSocket hub. Loopback-only, token login,
//! agent registry persisted to status.json, JSONL event log (messages.log),
//! ok/warn/limit handoff fan-out, and the memd capture pipeline
//! (buffer -> redacted chunks -> optional summarizer -> memory files).

use crate::mesh::{self, Mesh, MeshConfig};
use crate::redact::redact_text;
use crate::traffic::Traffic;
use crate::ws;
use crate::{token_eq, DETECTOR_STALE_SECS, MAX_FRAME};
use chrono::Local;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufReader, BufWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// One agent entry in status.json. Field names match the live file exactly.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub online: bool,
    pub last_seen: i64,
    pub state: String,
    pub note: String,
    pub det_seen: i64,
}

impl Entry {
    pub fn offline() -> Self {
        Entry { online: false, last_seen: 0, state: "ok".into(), note: String::new(), det_seen: 0 }
    }
    pub fn online_now(state: &str, note: &str) -> Self {
        let now = now_epoch();
        Entry { online: true, last_seen: now, state: state.to_string(), note: note.to_string(), det_seen: now }
    }
}

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// v1.6: reduce a client name to a safe filename component.
fn sanitize_part(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "client".to_string()
    } else {
        cleaned
    }
}

pub fn iso_now() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Health check over a registry: returns (name, problem) pairs, in the live
/// hub's wording. Healthy agents are not listed.
pub fn health_check(entries: &BTreeMap<String, Entry>, now: i64) -> Vec<(String, String)> {
    let mut problems = Vec::new();
    for (name, e) in entries {
        if e.online {
            if e.det_seen == 0 {
                problems.push((name.clone(), "cdb: online but detector never reported".to_string()));
            } else if now - e.det_seen > DETECTOR_STALE_SECS {
                problems.push((name.clone(), "stale: detector silent for 500 s".to_string()));
            }
        }
    }
    problems
}

#[derive(Debug, Clone)]
pub struct HubConfig {
    /// 0 = pick an ephemeral port (tests).
    pub port: u16,
    /// Directory holding status.json and messages.log (default ~/.chhmounh/hub).
    pub dir: PathBuf,
    pub token: String,
    /// memd run dir with buffer.log / memd switches (default <dir>/memd).
    pub memd_run: Option<PathBuf>,
    /// Memory tree root (default ~/.chhmounh/brain); None disables apply.
    pub memd_base: Option<PathBuf>,
    /// Optional summarizer: `sh -c "$MEMD_CMD <chunk>"` must print the modes JSON.
    pub memd_cmd: Option<String>,
    /// v1.1: LAN auto-discovery mesh (see mesh.rs). Disabled by default;
    /// chh-hub enables it unless CHH_MESH=off / --mesh off.
    pub mesh: MeshConfig,
}

pub struct HubHandle {
    pub port: u16,
    /// v1.1: bound mesh TCP port (None when the mesh is disabled).
    pub mesh_port: Option<u16>,
    pub shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    mesh: Option<Arc<Mesh>>,
}

impl HubHandle {
    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Stop the mesh first (its links carry traffic too).
        if let Some(m) = self.mesh.take() {
            m.stop();
        }
        // Wake the accept loop with a dummy connection.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }

    /// v1.6: wait for the accept loop to finish (used by the binary run path).
    pub fn join(mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

enum Out {
    Text(String),
    Ping,
}

#[derive(Clone)]
struct Client {
    name: String,
    tx: mpsc::Sender<Out>,
    /// Frames queued but not yet written by the writer thread.
    queued: Arc<std::sync::atomic::AtomicU64>,
}

struct State {
    clients: BTreeMap<String, Client>,
    registry: BTreeMap<String, Entry>,
    seq: u64,
}

pub struct Hub {
    state: Arc<Mutex<State>>,
    pub(crate) cfg: HubConfig,
    /// v1.0: traffic counters (traffic.json snapshot for `chh traffic`).
    pub traffic: Traffic,
    /// v1.1: the LAN mesh, when enabled (set by spawn_hub).
    mesh: Mutex<Option<Arc<Mesh>>>,
    /// v1.6: persistent append handles (no open/close per event or capture).
    log_writer: Mutex<Option<BufWriter<fs::File>>>,
    memd_writer: Mutex<Option<BufWriter<fs::File>>>,
    /// v1.6: bytes appended to memd buffer since the last flush attempt; lets
    /// the accept loop skip the buffer read entirely until a threshold is near.
    memd_bytes: std::sync::atomic::AtomicU64,
    /// v1.6: last time a memd flush actually moved data (drives idle flushes).
    last_memd_flush: Mutex<Instant>,
}

impl Hub {
    /// Load or create the registry from status.json in cfg.dir.
    pub fn new(cfg: HubConfig) -> std::io::Result<Self> {
        fs::create_dir_all(&cfg.dir)?;
        let status_path = cfg.dir.join("status.json");
        let registry: BTreeMap<String, Entry> = if status_path.exists() {
            let raw = fs::read_to_string(&status_path)?;
            serde_json::from_str(&raw).unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        // Whatever was on disk is not connected now.
        let registry = registry
            .into_iter()
            .map(|(k, mut v)| {
                v.online = false;
                (k, v)
            })
            .collect();
        let hub = Hub {
            state: Arc::new(Mutex::new(State { clients: BTreeMap::new(), registry, seq: 0 })),
            cfg,
            traffic: Traffic::new(),
            mesh: Mutex::new(None),
            log_writer: Mutex::new(None),
            memd_writer: Mutex::new(None),
            memd_bytes: std::sync::atomic::AtomicU64::new(0),
            last_memd_flush: Mutex::new(Instant::now()),
        };
        let _ = hub.write_traffic();
        Ok(hub)
    }

    pub fn registry(&self) -> BTreeMap<String, Entry> {
        self.state.lock().unwrap().registry.clone()
    }

    /// v1.1: currently connected local agents (mesh announcements).
    pub fn local_agent_names(&self) -> Vec<String> {
        let st = self.state.lock().unwrap();
        st.clients.keys().cloned().collect()
    }

    /// v1.1: clone the mesh Arc out (never hold this mutex while routing).
    pub fn mesh_of(&self) -> Option<Arc<Mesh>> {
        self.mesh.lock().unwrap().clone()
    }

    /// v1.1: push our agent table to every mesh link (connect/disconnect).
    fn announce_mesh(&self) {
        if let Some(m) = self.mesh_of() {
            m.announce();
        }
    }

    /// v1.1: one frame from a mesh link. `tx` answers the peer directly
    /// (nacks, pongs); `peer_id` is the dialing hub's mesh id.
    pub fn handle_mesh_frame(&self, peer_id: &str, frame: &Value, tx: &std::sync::mpsc::Sender<String>) {
        match frame.get("kind").and_then(|k| k.as_str()) {
            Some("mesh-agents") => {
                let agents = frame.get("agents").and_then(|a| a.as_array()).cloned().unwrap_or_default();
                if let Some(m) = self.mesh_of() {
                    m.learn_routes(peer_id, &agents);
                    m.announce();
                }
            }
            Some("msg") | Some("send") => {
                let to = frame.get("to").and_then(|t| t.as_str()).unwrap_or("hub").to_string();
                let from = frame.get("from").and_then(|f| f.as_str()).unwrap_or("").to_string();
                let id = frame.get("id").map(|v| v.to_string().trim_matches('"').to_string()).unwrap_or_default();
                let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
                let origin = frame.get("origin").and_then(|o| o.as_str()).unwrap_or("").to_string();
                let hops = frame.get("mh").and_then(|h| h.as_u64()).unwrap_or(0);
                if payload.is_null() {
                    let _ = tx.send(serde_json::json!({ "kind": "error", "error": "msg payload is required" }).to_string());
                    return;
                }
                if hops >= mesh::MESH_MAX_HOPS {
                    self.log_event("drop", &[("from", json!(from)), ("to", json!(to)), ("kind", json!("mesh-hops"))]);
                    return;
                }
                if let Some(nack) = self.route_with_hops(&from, &to, &id, &payload, &origin, hops) {
                    let _ = tx.send(nack.to_string());
                }
            }
            Some("ping") => {
                let _ = tx.send(serde_json::json!({ "kind": "pong" }).to_string());
            }
            _ => {}
        }
    }

    /// Write the traffic.json snapshot atomically (30 s cadence + shutdown).
    pub fn write_traffic(&self) -> std::io::Result<()> {
        let path = self.cfg.dir.join("traffic.json");
        let tmp = self.cfg.dir.join("traffic.json.tmp");
        let body = serde_json::to_string_pretty(&self.traffic.snapshot(&iso_now()))
            .unwrap_or_default();
        fs::write(&tmp, body)?;
        fs::rename(&tmp, &path)
    }

    fn persist(&self) {
        let snapshot = {
            let st = self.state.lock().unwrap();
            let mut m = Map::new();
            for (name, e) in &st.registry {
                m.insert(name.clone(), serde_json::to_value(e).unwrap_or(Value::Null));
            }
            Value::Object(m)
        };
        let path = self.cfg.dir.join("status.json");
        let tmp = self.cfg.dir.join("status.json.tmp");
        if fs::write(&tmp, serde_json::to_string_pretty(&snapshot).unwrap_or_default()).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }

    fn log_event(&self, ev: &str, fields: &[(&str, Value)]) {
        let mut line = Map::new();
        line.insert("ts".into(), json!(iso_now()));
        line.insert("ev".into(), json!(ev));
        for (k, v) in fields {
            if !v.is_null() {
                line.insert((*k).into(), v.clone());
            }
        }
        let path = self.cfg.dir.join("messages.log");
        // v1.6: one persistent append handle, flushed per event (the old code
        // did open/append/close per event line).
        let mut guard = self.log_writer.lock().unwrap();
        if guard.is_none() {
            *guard = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .ok()
                .map(BufWriter::new);
        }
        match guard.as_mut() {
            Some(w) => {
                let _ = writeln!(w, "{}", Value::Object(line));
                let _ = w.flush();
            }
            None => {
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
                    let _ = writeln!(f, "{}", Value::Object(line));
                }
            }
        }
    }

    /// Route one outbound payload from `from` to `to`. `to == "hub"` lands in
    /// the memd capture instead of a client. Returns a delivery report frame
    /// for the sender when the target is offline.
    pub fn route(&self, from: &str, to: &str, id: &str, payload: &Value) -> Option<Value> {
        self.route_with_origin(from, to, id, payload, "")
    }

    /// v1.6: route with the client-supplied origin recorded in the fwd event.
    pub fn route_with_origin(&self, from: &str, to: &str, id: &str, payload: &Value, origin: &str) -> Option<Value> {
        self.route_with_hops(from, to, id, payload, origin, 0)
    }

    /// v1.1: route with a mesh hop counter (transit frames carry `mh`;
    /// each mesh forward bumps it, MESH_MAX_HOPS drops loops).
    pub fn route_with_hops(&self, from: &str, to: &str, id: &str, payload: &Value, origin: &str, hops: u64) -> Option<Value> {
        let bytes = serde_json::to_vec(payload).unwrap_or_default().len();
        if to == "hub" {
            self.traffic.record_to_hub(bytes);
            self.capture(from, id, payload);
            self.log_event("fwd", &[("from", json!(from)), ("to", json!("hub")), ("id", json!(id)), ("bytes", json!(bytes)), ("origin", json!(origin))]);
            return None;
        }
        let online = {
            let mut st = self.state.lock().unwrap();
            st.registry.entry(to.to_string()).or_insert_with(Entry::offline);
            st.clients.get(to).cloned()
        };
        match online {
            Some(client) => self.deliver_local(from, to, id, payload, origin, client, bytes),
            None => {
                // v1.1 mesh fallback: no local client — try the mesh before
                // giving up. Explicit routes win (exact `x@hub` match, then
                // the bare name), so same-hostname hubs stay unambiguous.
                let mesh = self.mesh_of();
                if let Some(m) = mesh.as_ref() {
                    if let Some((tx, to_out)) = m.resolve(to) {
                        m.forward(&tx, from, &to_out, id, payload, origin, hops + 1);
                        self.log_event("fwd", &[("from", json!(from)), ("to", json!(to_out)), ("id", json!(id)), ("bytes", json!(bytes)), ("origin", json!(origin)), ("mesh", json!(true))]);
                        return None;
                    }
                    if let Some(base) = m.strip_own_suffix(to) {
                        // `name@<this hub>`: deliver to the bare local name.
                        let client = {
                            let st = self.state.lock().unwrap();
                            st.clients.get(&base).cloned()
                        };
                        if let Some(client) = client {
                            return self.deliver_local(from, &base, id, payload, origin, client, bytes);
                        }
                    }
                }
                self.traffic.record_nack();
                self.log_event("fwd", &[("from", json!(from)), ("to", json!(to)), ("id", json!(id)), ("bytes", json!(bytes)), ("origin", json!(origin))]);
                Some(json!({ "kind": "nack", "to": to, "reason": "hub queued it: agent was offline" }))
            }
        }
    }

    /// v1.1: local delivery extracted from route() — backpressure rules and
    /// queueing are identical for direct and mesh-resolved targets.
    fn deliver_local(&self, from: &str, to: &str, id: &str, payload: &Value, origin: &str, client: Client, bytes: usize) -> Option<Value> {
        // v1.0 backpressure (docs/DESIGN-TRAFFIC.md): at QUEUE_SOFT
        // the hub drops `note` frames; at QUEUE_HARD only run
        // results and chat replies survive. Everything dropped is
        // counted in traffic.json.
        let depth = client.queued.load(Ordering::Relaxed);
        self.traffic.record_queue_depth(depth);
        let ptype = payload.get("t").and_then(|t| t.as_str()).unwrap_or("");
        if depth > crate::traffic::QUEUE_HARD && ptype != "run-result" && ptype != "chat-reply" {
            self.traffic.record_drop(to, "note");
            self.traffic.record_nack();
            self.log_event("drop", &[("from", json!(from)), ("to", json!(to)), ("kind", json!("hard")), ("bytes", json!(bytes))]);
            return Some(json!({ "kind": "nack", "to": to, "reason": "hub backpressure: agent queue saturated" }));
        }
        if depth > crate::traffic::QUEUE_SOFT && ptype == "note" {
            self.traffic.record_drop(to, "note");
            self.log_event("drop", &[("from", json!(from)), ("to", json!(to)), ("kind", json!("note")), ("bytes", json!(bytes))]);
            return None;
        }
        let frame = crate::make_send(from, id, payload);
        let text = frame.to_string();
        let ok = client.tx.send(Out::Text(text.clone())).is_ok();
        if ok {
            client.queued.fetch_add(1, Ordering::Relaxed);
            self.traffic.record_out(to, text.len());
        }
        self.log_event("fwd", &[("from", json!(from)), ("to", json!(to)), ("id", json!(id)), ("bytes", json!(bytes)), ("origin", json!(origin))]);
        if !ok {
            self.mark_offline(to);
        }
        None
    }

    /// memd capture for to:"hub" traffic. `disable` switch stops everything,
    /// `nosum` stops chunk building. v1.6: persistent handle + byte counter.
    fn capture(&self, from: &str, _id: &str, payload: &Value) {
        let run = match &self.cfg.memd_run {
            Some(p) => p.clone(),
            None => self.cfg.dir.join("memd"),
        };
        if run.join("disable").exists() {
            return;
        }
        if fs::create_dir_all(&run).is_err() {
            return;
        }
        let text = match payload.get("t").and_then(|t| t.as_str()) {
            Some("mem") => payload.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string(),
            _ => {
                let mut s = serde_json::to_string(payload).unwrap_or_default();
                if s.len() > 400 {
                    s.truncate(400);
                }
                s
            }
        };
        let line = format!("[{} {}] {}", from, Local::now().format("%H:%M"), redact_text(&text));
        let path = run.join("buffer.log");
        let mut guard = self.memd_writer.lock().unwrap();
        if guard.is_none() {
            *guard = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .ok()
                .map(BufWriter::new);
        }
        match guard.as_mut() {
            Some(w) => {
                if writeln!(w, "{}", line).is_ok() {
                    let _ = w.flush();
                    self.memd_bytes.fetch_add(line.len() as u64 + 1, Ordering::Relaxed);
                }
            }
            None => {
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
                    let _ = writeln!(f, "{}", line);
                    self.memd_bytes.fetch_add(line.len() as u64 + 1, Ordering::Relaxed);
                }
            }
        }
    }

    /// memd tick: flush buffer to a redacted chunk when it is big (12 KB) or
    /// idle (10 min), then optionally run the summarizer and apply the reply.
    /// Called from the hub loop and exposed for `bb memd2 tick`. v1.6: the
    /// cached buffer handle is dropped around the flush so the truncation in
    /// memd_flush cannot leave the handle writing at a stale offset.
    pub fn memd_tick(&self) -> Result<String, String> {
        let run = match &self.cfg.memd_run {
            Some(p) => p.clone(),
            None => self.cfg.dir.join("memd"),
        };
        *self.memd_writer.lock().unwrap() = None;
        let result = memd_flush(&run, self.cfg.memd_base.as_deref(), self.cfg.memd_cmd.as_deref());
        match &result {
            Ok(s) if s.starts_with("chunked") => {
                *self.last_memd_flush.lock().unwrap() = Instant::now();
                self.memd_bytes.store(0, Ordering::Relaxed);
            }
            Ok(s) if s == "empty" => {
                // External tools may have drained the buffer; resync the counter.
                self.memd_bytes.store(0, Ordering::Relaxed);
            }
            _ => {}
        }
        result
    }

    /// v1.6: cheap pre-check so the accept loop can call this every 5 s
    /// without touching the filesystem. A real flush runs on its own thread so
    /// the summarizer subprocess can never stall connection handling.
    pub fn memd_tick_async(self: &Arc<Self>) {
        let bytes = self.memd_bytes.load(Ordering::Relaxed);
        if bytes == 0 {
            return;
        }
        let idle_over = self
            .last_memd_flush
            .lock()
            .unwrap()
            .elapsed()
            >= Duration::from_secs(600);
        if bytes < 12 * 1024 && !idle_over {
            return;
        }
        let hub = Arc::clone(self);
        thread::spawn(move || {
            hub.memd_tick().ok();
        });
    }

    /// v1.6: shot frames — an image payload addressed to the hub is decoded
    /// and stored under <memd-run>/shots/ so photos can travel through the
    /// bridge even though the extension payload set is text-only.
    fn handle_shot(&self, from: &str, id: &str, payload: &Value) -> Value {
        let run = match &self.cfg.memd_run {
            Some(p) => p.clone(),
            None => self.cfg.dir.join("memd"),
        };
        let err = |msg: String| json!({"kind": "send", "from": "hub", "id": id, "payload": {"t": "shot-error", "error": msg}});
        let mime = payload.get("mime").and_then(|m| m.as_str()).unwrap_or("image/png");
        let ext = match mime {
            "image/png" => "png",
            "image/jpeg" | "image/jpg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            other => return err(format!("unsupported mime: {}", other)),
        };
        let data_b64 = match payload.get("data_b64").and_then(|d| d.as_str()) {
            Some(d) => d,
            None => return err("shot payload needs data_b64".to_string()),
        };
        let data = match crate::b64::b64_decode(data_b64) {
            Some(d) if !d.is_empty() => d,
            Some(_) => return err("shot data_b64 is empty".to_string()),
            None => return err("shot data_b64 is not valid base64".to_string()),
        };
        if data.len() > 8 * 1024 * 1024 {
            return err(format!("shot too big: {} bytes", data.len()));
        }
        if fs::create_dir_all(run.join("shots")).is_err() {
            return err("cannot create shots dir".to_string());
        }
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let name = format!("shot-{}-{}.{}", stamp, sanitize_part(from), ext);
        let dest = run.join("shots").join(&name);
        match fs::write(&dest, &data) {
            Ok(()) => {
                self.log_event(
                    "shot",
                    &[
                        ("from", json!(from)),
                        ("id", json!(id)),
                        ("path", json!(dest.to_string_lossy())),
                        ("bytes", json!(data.len())),
                        ("mime", json!(mime)),
                    ],
                );
                json!({
                    "kind": "send", "from": "hub", "id": id,
                    "payload": {"t": "shot-ok", "path": dest.to_string_lossy(), "bytes": data.len(), "mime": mime}
                })
            }
            Err(e) => err(format!("shot write failed: {}", e)),
        }
    }

    fn mark_offline(&self, name: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(e) = st.registry.get_mut(name) {
            e.online = false;
            e.last_seen = now_epoch();
        }
        st.clients.remove(name);
        drop(st);
        self.persist();
        self.log_event("disconnect", &[("name", json!(name))]);
        // v1.1: our reachable-agent set changed — tell the mesh peers.
        self.announce_mesh();
    }

    fn handle_frame(&self, from: &str, frame: &Value) -> Option<Value> {
        match frame.get("kind").and_then(|k| k.as_str()) {
            Some("msg") | Some("send") => {
                let to = frame.get("to").and_then(|t| t.as_str()).unwrap_or("hub").to_string();
                let id = frame.get("id").map(|v| v.to_string().trim_matches('"').to_string()).unwrap_or_default();
                let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
                if payload.is_null() {
                    return Some(json!({ "kind": "error", "error": "msg payload is required" }));
                }
                // v1.6: the origin the extension sends is now carried into the
                // fwd event log (previously it was silently dropped).
                let origin = frame.get("origin").and_then(|o| o.as_str()).unwrap_or("");
                // v1.6: image payloads addressed to the hub are stored locally
                // (the extension payload set stays text-only; this keeps the
                // photo path available to CLI/hub agents).
                if to == "hub" && payload.get("t").and_then(|t| t.as_str()) == Some("shot") {
                    return Some(self.handle_shot(from, &id, &payload));
                }
                self.route_with_origin(from, &to, &id, &payload, origin)
            }
            Some("status") => {
                let state = frame.get("state").and_then(|s| s.as_str()).unwrap_or("ok").to_string();
                let note = frame.get("note").and_then(|n| n.as_str()).unwrap_or("").to_string();
                self.update_status(from, &state, &note)
            }
            Some("ping") => Some(json!({ "kind": "pong" })),
            _ => Some(json!({ "kind": "error", "error": "unknown frame kind" })),
        }
    }

    fn update_status(&self, name: &str, state: &str, note: &str) -> Option<Value> {
        let transitioned = {
            let mut st = self.state.lock().unwrap();
            let now = now_epoch();
            let entry = st.registry.entry(name.to_string()).or_insert_with(Entry::offline);
            let transitioned = entry.state == "ok" && (state == "warn" || state == "limit");
            entry.online = true;
            entry.last_seen = now;
            entry.det_seen = now;
            entry.state = state.to_string();
            entry.note = note.to_string();
            transitioned
        };
        self.persist();
        self.log_event("status", &[("name", json!(name)), ("state", json!(state)), ("note", json!(note))]);
        if transitioned {
            self.log_event("handoff", &[("name", json!(name)), ("state", json!(state)), ("note", json!(note))]);
            let mut st = self.state.lock().unwrap();
            st.seq += 1;
            let frame = crate::make_send(
                "hub",
                &format!("hb-{}", st.seq),
                &json!({ "t": "note", "text": format!("AUTO-HANDOFF from {}: {} {}", name, state, note) }),
            );
            let targets: Vec<(String, mpsc::Sender<Out>)> = st
                .clients
                .iter()
                .filter(|(n, _)| n.as_str() != name)
                .map(|(n, c)| (n.clone(), c.tx.clone()))
                .collect();
            drop(st);
            for (_, tx) in targets {
                let _ = tx.send(Out::Text(frame.to_string()));
            }
        }
        None
    }

    /// Blocking accept loop on a self-bound port. Runs until `shutdown` flips true.
    pub fn serve(self: Arc<Self>, shutdown: Arc<AtomicBool>) -> std::io::Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", self.cfg.port))?;
        self.serve_listener(listener, shutdown)
    }

    /// Accept loop on a pre-bound listener (spawn_hub uses this so the port
    /// it reports is exactly the port being served). v1.6: the memd tick is
    /// throttled to every 5 s (the old loop read buffer.log 20x per second).
    pub fn serve_listener(self: Arc<Self>, listener: TcpListener, shutdown: Arc<AtomicBool>) -> std::io::Result<()> {
        listener.set_nonblocking(true)?;
        let mut last_memd_tick = Instant::now();
        let mut last_traffic_tick = Instant::now();
        loop {
            if shutdown.load(Ordering::SeqCst) {
                let _ = self.write_traffic();
                return Ok(());
            }
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let hub = Arc::clone(&self);
                    let shutdown = Arc::clone(&shutdown);
                    thread::spawn(move || {
                        hub.client_session(stream, shutdown);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(50));
                    if last_memd_tick.elapsed() >= Duration::from_secs(5) {
                        last_memd_tick = Instant::now();
                        self.memd_tick_async();
                    }
                    if last_traffic_tick.elapsed() >= Duration::from_secs(30) {
                        last_traffic_tick = Instant::now();
                        let _ = self.write_traffic();
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    fn client_session(&self, mut stream: TcpStream, shutdown: Arc<AtomicBool>) {
        if ws::server_handshake(&mut stream).is_err() {
            return;
        }
        let mut rng = ws::rng_seed();
        let writer = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let (tx, rx) = mpsc::channel::<Out>();
        let queued = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writer_queued = Arc::clone(&queued);
        // Writer thread: owns the cloned stream. v1.6: batches everything
        // currently queued into a single write+flush (under load this turns
        // N flush syscalls into one). v1.0: decrements the queue-depth
        // counter per drained frame so routing sees live backpressure.
        thread::spawn(move || {
            let mut w = writer;
            let mut batch: Vec<u8> = Vec::with_capacity(4096);
            'outer: while let Ok(first) = rx.recv() {
                batch.clear();
                let mut taken = 0usize; /* exact count of drained frames */
                for out in std::iter::once(first).chain(rx.try_recv().into_iter()) {
                    match out {
                        Out::Text(t) => {
                            batch.extend_from_slice(&ws::encode_frame(0x1, t.as_bytes(), true, false, &mut rng));
                        }
                        Out::Ping => {
                            batch.extend_from_slice(&ws::encode_frame(0x9, b"hb", true, false, &mut rng));
                        }
                    }
                    taken += 1;
                    if batch.len() > 512 * 1024 {
                        break;
                    }
                    if taken >= 64 {
                        break;
                    }
                }
                if w.write_all(&batch).is_err() {
                    break 'outer;
                }
                let _ = w.flush();
                writer_queued.fetch_sub(taken as u64, Ordering::Relaxed);
            }
            let _ = ws::write_close(&mut w, 1000, false, &mut rng);
        });

        // Login: first frame must carry a valid token.
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let login = match ws::read_message(&mut reader, &mut stream, true, false, &mut rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null),
            _ => return,
        };
        let login = match crate::parse_login(&login) {
            Ok(l) => l,
            Err(reason) => {
                let _ = ws::write_text(&mut stream, &json!({ "kind": "error", "error": reason }).to_string(), false, &mut rng);
                let _ = ws::write_close(&mut stream, 1008, false, &mut rng);
                return;
            }
        };
        if !token_eq(&login.token, &self.cfg.token) {
            let _ = ws::write_text(&mut stream, &json!({ "kind": "error", "error": "hub rejected the login" }).to_string(), false, &mut rng);
            let _ = ws::write_close(&mut stream, 1008, false, &mut rng);
            return;
        }
        let name = login.name;
        {
            let mut st = self.state.lock().unwrap();
            if st.clients.contains_key(&name) {
                drop(st);
                let _ = ws::write_text(&mut stream, &json!({ "kind": "error", "error": "hub rejected the login: name in use" }).to_string(), false, &mut rng);
                let _ = ws::write_close(&mut stream, 1008, false, &mut rng);
                return;
            }
            st.clients.insert(
                name.clone(),
                Client { name: name.clone(), tx: tx.clone(), queued: Arc::clone(&queued) },
            );
            let now = now_epoch();
            let entry = st.registry.entry(name.clone()).or_insert_with(Entry::offline);
            entry.online = true;
            entry.last_seen = now;
        }
        self.persist();
        self.log_event("connect", &[("name", json!(name))]);
        // v1.1: announce the new local agent to every mesh peer.
        self.announce_mesh();
        let _ = ws::write_text(&mut stream, &json!({ "kind": "login-ok", "hub": "chh-hub" }).to_string(), false, &mut rng);

        // Heartbeat thread for this connection. Pings enter the same queue
        // (the writer decrements the depth counter for every item it drains,
        // so pings must increment it too or the counter underflows).
        {
            let tx = tx.clone();
            let shutdown = Arc::clone(&shutdown);
            let hb_queued = Arc::clone(&queued);
            thread::spawn(move || {
                while !shutdown.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_secs(30));
                    hb_queued.fetch_add(1, Ordering::Relaxed);
                    if tx.send(Out::Ping).is_err() {
                        hb_queued.fetch_sub(1, Ordering::Relaxed);
                        break;
                    }
                }
            });
        }

        // Read loop.
        loop {
            match ws::read_message(&mut reader, &mut stream, true, false, &mut rng) {
                Ok(ws::Incoming::Text(raw)) => {
                    if raw.len() > MAX_FRAME {
                        continue;
                    }
                    self.traffic.record_in(&name, raw.len());
                    {
                        let mut st = self.state.lock().unwrap();
                        if let Some(e) = st.registry.get_mut(&name) {
                            e.last_seen = now_epoch();
                        }
                    }
                    let frame: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                    if let Some(reply) = self.handle_frame(&name, &frame) {
                        let _ = tx.send(Out::Text(reply.to_string()));
                    }
                }
                Ok(ws::Incoming::Closed) | Err(_) => break,
            }
        }
        self.mark_offline(&name);
    }
}

/// Apply a memd reply JSON ({"modes": {mode: {short, long_add}}}) to the
/// memory tree: short -> short-term.md, long_add -> long-term.md.
/// Returns the list of modes touched.
pub fn apply_modes_reply(base: &Path, reply: &str) -> Result<Vec<String>, String> {
    let parsed: Value = serde_json::from_str(reply.trim()).map_err(|e| format!("reply has no modes object: {}", e))?;
    let modes = parsed.get("modes").and_then(|m| m.as_object()).ok_or("reply has no modes object")?;
    let mut touched = Vec::new();
    for (mode, body) in modes {
        let short = body.get("short").and_then(|s| s.as_str()).unwrap_or("");
        let long_add = body.get("long_add").and_then(|s| s.as_str()).unwrap_or("");
        if short.is_empty() && long_add.is_empty() {
            continue;
        }
        let dir = base.join("modes").join(mode);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        if !short.is_empty() {
            append_file(&dir.join("short-term.md"), &format!("{}\n", short))?;
        }
        if !long_add.is_empty() {
            append_file(&dir.join("long-term.md"), &format!("{}\n", long_add))?;
        }
        touched.push(mode.clone());
    }
    Ok(touched)
}

fn append_file(path: &Path, text: &str) -> Result<(), String> {
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

/// memd flush rules, shared by the hub loop and `bb memd2 tick`:
/// buffer >= 12 KB or idle >= 10 min -> redacted chunk in pending/; if a
/// summarizer command is configured it runs and the modes reply is applied.
pub fn memd_flush(run: &Path, base: Option<&Path>, cmd: Option<&str>) -> Result<String, String> {
    if run.join("disable").exists() {
        return Ok("disabled".to_string());
    }
    if run.join("nosum").exists() {
        return Ok("nosum".to_string());
    }
    let buffer = run.join("buffer.log");
    let raw = fs::read_to_string(&buffer).unwrap_or_default();
    if raw.trim().is_empty() {
        return Ok("empty".to_string());
    }
    let idle_secs: i64 = match fs::metadata(&buffer) {
        Ok(md) => {
            let mtime = md.modified().map_err(|e| e.to_string())?;
            std::time::SystemTime::now().duration_since(mtime).map(|d| d.as_secs() as i64).unwrap_or(0)
        }
        Err(_) => return Ok("empty".to_string()),
    };
    if raw.len() < 12 * 1024 && idle_secs < 600 {
        return Ok("waiting".to_string());
    }
    fs::create_dir_all(run.join("pending")).map_err(|e| e.to_string())?;
    let chunk = run.join("pending").join(format!(
        "c{}-{}.txt",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        std::process::id()
    ));
    let redacted = redact_text(&raw);
    fs::write(&chunk, &redacted).map_err(|e| e.to_string())?;
    fs::write(&buffer, "").map_err(|e| e.to_string())?;

    if let (Some(cmd), Some(base)) = (cmd, base) {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{} {}", cmd, chunk.display()))
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let reply = String::from_utf8_lossy(&o.stdout).to_string();
                let rpath = chunk.with_extension("txt.reply");
                fs::write(&rpath, &reply).map_err(|e| e.to_string())?;
                let applied = apply_modes_reply(base, &reply).map_err(|e| e.to_string())?;
                let _ = fs::create_dir_all(run.join("done"));
                let _ = fs::rename(&chunk, run.join("done").join(chunk.file_name().unwrap_or_default()));
                Ok(format!("chunked {} applied {:?}", chunk.display(), applied))
            }
            _ => {
                let _ = fs::create_dir_all(run.join("failed"));
                let _ = fs::rename(&chunk, run.join("failed").join(chunk.file_name().unwrap_or_default()));
                Err("timeout waiting for summarizer".to_string())
            }
        }
    } else {
        Ok(format!("chunked {}", chunk.display()))
    }
}

/// Spawn the hub on a background thread. `cfg.port == 0` picks a free port.
/// v1.1: also binds and starts the LAN mesh when cfg.mesh.enabled.
pub fn spawn_hub(cfg: HubConfig) -> std::io::Result<HubHandle> {
    // Bind early so callers learn the real port and never race a re-bind.
    let listener = TcpListener::bind(("127.0.0.1", cfg.port))?;
    let port = listener.local_addr()?.port();
    let mesh_cfg = cfg.mesh.clone();
    let hub = Arc::new(Hub::new(cfg)?);
    let mut mesh_port = None;
    let mut mesh_handle = None;
    if mesh_cfg.enabled {
        match Mesh::new(Arc::clone(&hub), mesh_cfg) {
            Ok(m) => {
                mesh_port = Some(m.port);
                m.start();
                *hub.mesh.lock().unwrap() = Some(Arc::clone(&m));
                mesh_handle = Some(m);
            }
            Err(e) => {
                eprintln!("chh-hub: mesh disabled ({}); continuing loopback-only", e);
            }
        }
    }
    let shutdown = Arc::new(AtomicBool::new(false));
    let hub_for_thread = Arc::clone(&hub);
    let shutdown_for_thread = Arc::clone(&shutdown);
    let join = thread::spawn(move || {
        let _ = hub_for_thread.serve_listener(listener, shutdown_for_thread);
    });
    Ok(HubHandle { port, mesh_port, shutdown, join: Some(join), mesh: mesh_handle })
}
