//! Hub mesh: zero-config LAN auto-discovery between chh-hub instances.
//!
//! Two hubs started on different machines on the same network find each
//! other and link without any user configuration:
//!
//!   * every hub broadcasts a small JSON "beacon" datagram (UDP, default
//!     port 48443) every few seconds and listens for its peers' beacons;
//!   * the beacon carries the hub's random id, display name, mesh TCP port
//!     and mesh token. The token is LAN-scoped: it only authenticates the
//!     dialer-to-listener link (whoever heard the beacon can dial), so the
//!     mesh port is never wider than the LAN itself;
//!   * exactly one side dials (deterministic tie-break: the hub with the
//!     lexicographically GREATER id connects), so two hubs never race into
//!     duplicate links;
//!   * once linked, each hub announces its routing table (local agents plus
//!     transit agents learned from other hubs) and the `route()` fallback in
//!     server.rs forwards frames whose target lives behind a peer hub.
//!     Remote senders are addressed as `name@hub` (e.g. `cli@mylaptop`),
//!     which keeps replies routable back through the mesh.
//!
//! Static peers (`MeshConfig::peers`, env CHH_MESH_PEERS) skip UDP entirely
//! and pin dial targets — used by the tests and by users who want explicit
//! peering. Set CHH_MESH=off (or --mesh off) to disable the mesh; the main
//! client listener stays loopback-only in every mode.
//!
//! State files (all inside the hub dir):
//!   mesh-id      random 16-hex id, created once
//!   mesh-token   random 43-char token, created once
//!   mesh.json    snapshot for tools/UI (peers, reachable agents)

use crate::server::{now_epoch, Hub};
use crate::ws;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const MESH_PORT: u16 = 48443;
/// Beacon + announcement cadence (seconds).
pub const MESH_TICK_SECS: u64 = 5;
/// A peer whose beacon stopped arriving for this long is pruned.
pub const MESH_STALE_SECS: i64 = 60;
/// Max mesh hops before a transit frame is dropped (loop guard).
pub const MESH_MAX_HOPS: u64 = 8;
/// Read timeout on mesh sockets so every mesh thread can notice shutdown.
const MESH_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// One static peer pin: "ip:mesh_port:token[:id]".
#[derive(Debug, Clone)]
pub struct StaticPeer {
    pub addr: SocketAddr,
    pub token: String,
    pub id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MeshConfig {
    pub enabled: bool,
    /// 0 = ephemeral (tests read the bound port back from `Mesh::port`).
    pub port: u16,
    /// UDP beacon destination; None disables the UDP threads (static peers).
    pub beacon: Option<SocketAddr>,
    pub peers: Vec<StaticPeer>,
}

impl Default for MeshConfig {
    fn default() -> Self {
        MeshConfig { enabled: false, port: MESH_PORT, beacon: None, peers: Vec::new() }
    }
}

/// A remote hub we know about (from a beacon, a static pin or a dialed-in
/// link). `link` is the sender half of the live link's writer thread.
#[derive(Debug, Clone)]
struct Peer {
    id: String,
    name: String,
    addr: SocketAddr,
    token: String,
    last_beacon: i64,
    link: Option<mpsc::Sender<String>>,
    linked_at: i64,
}

pub struct Mesh {
    hub: Arc<Hub>,
    cfg: MeshConfig,
    me_id: String,
    me_name: String,
    me_token: String,
    pub port: u16,
    listener: Mutex<Option<TcpListener>>,
    peers: Mutex<BTreeMap<String, Peer>>,
    /// agent name (possibly `x@hub`) -> peer hub id. First-wins.
    routes: Mutex<BTreeMap<String, String>>,
    shutdown: Arc<AtomicBool>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl Mesh {
    /// Identity + TCP listener setup; the listener is bound here so `port`
    /// is real before anyone dials. Threads start in `start()`.
    pub fn new(hub: Arc<Hub>, cfg: MeshConfig) -> std::io::Result<Arc<Mesh>> {
        let dir = hub.cfg.dir.clone();
        std::fs::create_dir_all(&dir)?;
        let me_id = load_or_create(&dir.join("mesh-id"), random_id)?;
        let me_token = load_or_create(&dir.join("mesh-token"), || random_hex(43))?;
        let me_name = sanitize_name(&mesh_display_name(&me_id));
        // Bind with a few retries so two hubs on one machine still mesh.
        let mut port = cfg.port;
        let listener = loop {
            match TcpListener::bind(("0.0.0.0", port)) {
                Ok(l) => break l,
                Err(e) if port == 0 => return Err(e),
                Err(_) if port < cfg.port + 5 => port += 1,
                Err(e) => return Err(e),
            }
        };
        listener.set_nonblocking(true)?;
        let real_port = listener.local_addr()?.port();
        Ok(Arc::new(Mesh {
            hub,
            cfg,
            me_id,
            me_name,
            me_token,
            port: real_port,
            listener: Mutex::new(Some(listener)),
            peers: Mutex::new(BTreeMap::new()),
            routes: Mutex::new(BTreeMap::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
            handles: Mutex::new(Vec::new()),
        }))
    }

    pub fn id(&self) -> &str { &self.me_id }
    pub fn name(&self) -> &str { &self.me_name }

    /// Spawn the accept, beacon/UDP-listen and tick threads.
    pub fn start(self: &Arc<Self>) {
        let listener = self.listener.lock().unwrap().take();
        let mut handles = self.handles.lock().unwrap();
        if let Some(listener) = listener {
            let mesh = Arc::clone(self);
            let shutdown = Arc::clone(&self.shutdown);
            handles.push(thread::spawn(move || mesh.accept_loop(listener, shutdown)));
        }
        if let Some(dest) = self.cfg.beacon {
            let mesh = Arc::clone(self);
            let shutdown = Arc::clone(&self.shutdown);
            handles.push(thread::spawn(move || mesh.beacon_send_loop(dest, shutdown)));
            let mesh = Arc::clone(self);
            let shutdown = Arc::clone(&self.shutdown);
            handles.push(thread::spawn(move || mesh.beacon_listen_loop(dest.port(), shutdown)));
        }
        let mesh = Arc::clone(self);
        let shutdown = Arc::clone(&self.shutdown);
        handles.push(thread::spawn(move || mesh.tick_loop(shutdown)));
    }

    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Drop every link sender so writer threads exit their recv loops.
        {
            let mut peers = self.peers.lock().unwrap();
            for p in peers.values_mut() {
                p.link = None;
            }
        }
        // Wake the accept loop with a dial from ourselves.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let joins: Vec<JoinHandle<()>> = {
            let mut handles = self.handles.lock().unwrap();
            handles.drain(..).collect()
        };
        for j in joins {
            let _ = j.join();
        }
    }

    /// Full mesh state for mesh.json / tools / the popup.
    pub fn snapshot(&self) -> Value {
        let peers = self.peers.lock().unwrap();
        let routes = self.routes.lock().unwrap();
        let mut list = Vec::new();
        for p in peers.values() {
            list.push(json!({
                "id": p.id,
                "name": p.name,
                "addr": p.addr.to_string(),
                "linked": p.link.is_some(),
                "linked_at": p.linked_at,
                "last_beacon": p.last_beacon,
            }));
        }
        json!({
            "enabled": true,
            "id": self.me_id,
            "name": self.me_name,
            "port": self.port,
            "peers": list,
            "agents": routes.keys().cloned().collect::<Vec<_>>(),
        })
    }

    fn beacon_json(&self) -> Value {
        json!({
            "v": 1,
            "app": "chhmounh",
            "id": self.me_id,
            "name": self.me_name,
            "tcp": self.port,
            "token": self.me_token,
        })
    }

    /// Record a beacon: refresh the peer table; the tick loop dials.
    pub fn note_beacon(&self, source_ip: &str, v: &Value) {
        if v.get("app").and_then(|a| a.as_str()) != Some("chhmounh") {
            return;
        }
        let Some(id) = v.get("id").and_then(|i| i.as_str()) else { return };
        if id.is_empty() || id.len() > 64 || id == self.me_id {
            return; // malformed, or our own beacon looped back
        }
        let Some(port) = v.get("tcp").and_then(|p| p.as_u64()) else { return };
        if port == 0 || port > 65535 {
            return;
        }
        let Ok(addr) = format!("{}:{}", source_ip, port).parse::<SocketAddr>() else { return };
        let name = sanitize_name(v.get("name").and_then(|n| n.as_str()).unwrap_or("hub"));
        let token = v.get("token").and_then(|t| t.as_str()).unwrap_or("").to_string();
        {
            let mut peers = self.peers.lock().unwrap();
            let now = now_epoch();
            let entry = peers.entry(id.to_string()).or_insert(Peer {
                id: id.to_string(),
                name: name.clone(),
                addr,
                token: token.clone(),
                last_beacon: 0,
                link: None,
                linked_at: 0,
            });
            entry.name = name;
            entry.addr = addr;
            if !token.is_empty() {
                entry.token = token;
            }
            entry.last_beacon = now;
        }
        let _ = self.write_state();
    }

    /// Tie-break: only the hub with the GREATER id dials, so exactly one
    /// link exists between any pair. Unknown-id pins dial optimistically.
    fn should_dial(&self, peer_id: &str) -> bool {
        peer_id.is_empty() || self.me_id.as_str() > peer_id
    }

    /// Dial a peer (own thread): handshake, login, announce, then a read
    /// loop that feeds transit frames into the shared router.
    fn dial_peer(self: Arc<Self>, peer_id: String) {
        let peer = match self.peers.lock().unwrap().get(&peer_id).cloned() {
            Some(p) => p,
            None => return,
        };
        if peer.link.is_some() || peer.token.is_empty() || !self.should_dial(&peer.id) {
            return;
        }
        let Ok(mut stream) = TcpStream::connect(peer.addr) else { return };
        let _ = stream.set_read_timeout(Some(MESH_READ_TIMEOUT));
        let mut rng = ws::rng_seed();
        if ws::client_handshake(&mut stream, peer.addr.port(), &mut rng).is_err() {
            return;
        }
        // Login with the RECEIVER's mesh token (learned from its beacon).
        let login = json!({
            "kind": "login",
            "name": format!("mesh.{}", self.me_id),
            "token": peer.token,
            "mesh": true,
        });
        if ws::write_text(&mut stream, &login.to_string(), true, &mut rng).is_err() {
            return;
        }
        // login-ok must come back before we take the link.
        let Ok(reader_stream) = stream.try_clone() else { return };
        let mut reader = BufReader::new(reader_stream);
        let Ok(pong_stream) = stream.try_clone() else { return };
        let mut pong = pong_stream;
        match ws::read_message(&mut reader, &mut pong, false, true, &mut rng) {
            Ok(ws::Incoming::Text(raw)) => {
                let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                if v.get("kind").and_then(|k| k.as_str()) != Some("login-ok") {
                    return;
                }
            }
            _ => return,
        }
        let (tx, rx) = mpsc::channel::<String>();
        if !self.link_up(&peer_id, tx.clone(), peer.addr) {
            return; // a link already exists (race with the peer dialing us)
        }
        self.send_table(&tx);
        // Writer thread (client side masks frames).
        {
            let mut writer_stream = match stream.try_clone() {
                Ok(s) => s,
                Err(_) => {
                    self.link_down(&peer_id);
                    return;
                }
            };
            let shutdown = Arc::clone(&self.shutdown);
            thread::spawn(move || {
                let mut rng2 = ws::rng_seed();
                while let Ok(text) = rx.recv() {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    if ws::write_text(&mut writer_stream, &text, true, &mut rng2).is_err() {
                        break;
                    }
                }
            });
        }
        self.read_loop(reader, pong, rng, &peer_id, &tx, true);
        self.link_down(&peer_id);
        let _ = self.write_state();
    }

    /// Accept loop for dialed-IN peers (one thread per link).
    fn accept_loop(self: Arc<Self>, listener: TcpListener, shutdown: Arc<AtomicBool>) {
        while !shutdown.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, addr)) => {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let mesh = Arc::clone(&self);
                    let shutdown2 = Arc::clone(&shutdown);
                    thread::spawn(move || mesh.serve_link(stream, addr, shutdown2));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(200));
                }
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    /// Serve one dialed-in mesh link: handshake, token check, announce,
    /// then a read loop feeding the router. We are the SERVER here: peer
    /// frames arrive masked, our replies unmasked. One BufReader spans the
    /// login AND the read loop so no buffered frame is lost between them.
    fn serve_link(self: Arc<Self>, mut stream: TcpStream, addr: SocketAddr, shutdown: Arc<AtomicBool>) {
        let mut rng = ws::rng_seed();
        if ws::server_handshake(&mut stream).is_err() {
            return;
        }
        let _ = stream.set_read_timeout(Some(MESH_READ_TIMEOUT));
        let mut reader = match stream.try_clone() {
            Ok(s) => BufReader::new(s),
            Err(_) => return,
        };
        let mut pong_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        // Login: peer frames masked (peer_masks=true), our auto-pongs
        // unmasked (self_masks=false).
        let login = match ws::read_message(&mut reader, &mut pong_stream, true, false, &mut rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null),
            _ => return,
        };
        drop(pong_stream);
        if login.get("mesh").and_then(|m| m.as_bool()) != Some(true) {
            return;
        }
        let Some(peer_id) = login
            .get("name")
            .and_then(|n| n.as_str())
            .map(|n| n.strip_prefix("mesh.").unwrap_or(""))
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty() && s.len() <= 64)
        else {
            return;
        };
        let token = login.get("token").and_then(|t| t.as_str()).unwrap_or("");
        if !crate::token_eq(token, &self.me_token) {
            let _ = ws::write_text(&mut stream, &json!({"kind":"error","error":"mesh login rejected"}).to_string(), false, &mut rng);
            return;
        }
        let _ = ws::write_text(&mut stream, &json!({"kind":"login-ok","mesh":true,"id":self.me_id,"name":self.me_name}).to_string(), false, &mut rng);
        let (tx, rx) = mpsc::channel::<String>();
        if !self.link_up(&peer_id, tx.clone(), addr) {
            return; // duplicate link
        }
        self.send_table(&tx);
        // Writer thread (server frames unmasked).
        {
            let mut writer_stream = match stream.try_clone() {
                Ok(s) => s,
                Err(_) => {
                    self.link_down(&peer_id);
                    return;
                }
            };
            let shutdown2 = Arc::clone(&shutdown);
            thread::spawn(move || {
                let mut rng2 = ws::rng_seed();
                while let Ok(text) = rx.recv() {
                    if shutdown2.load(Ordering::SeqCst) {
                        break;
                    }
                    if ws::write_text(&mut writer_stream, &text, false, &mut rng2).is_err() {
                        break;
                    }
                }
            });
        }
        // `stream` doubles as the auto-pong socket inside read_loop; the
        // BufReader `reader` (created before login) carries any frames the
        // peer sent right after login-ok.
        self.read_loop(reader, stream, rng, &peer_id, &tx, false);
        self.link_down(&peer_id);
        let _ = self.write_state();
    }

    /// Shared read loop for both link sides: transit frames go to the hub
    /// router; pings are answered inline by read_message's auto-pong.
    /// `client_side` selects the mask directions (client frames are masked,
    /// server frames are not).
    fn read_loop(
        self: &Arc<Self>,
        mut reader: BufReader<TcpStream>,
        mut pong: TcpStream,
        mut rng: u64,
        peer_id: &str,
        tx: &mpsc::Sender<String>,
        client_side: bool,
    ) {
        let peer_masks = !client_side; // server reading client frames -> masked
        let self_masks = client_side; // client pong replies must be masked
        loop {
            if self.shutdown.load(Ordering::SeqCst) {
                return;
            }
            match ws::read_message(&mut reader, &mut pong, peer_masks, self_masks, &mut rng) {
                Ok(ws::Incoming::Text(raw)) => {
                    if raw.len() > crate::MAX_FRAME {
                        continue;
                    }
                    let frame: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                    self.hub.handle_mesh_frame(peer_id, &frame, tx);
                }
                Ok(ws::Incoming::Closed) | Err(_) => return,
            }
        }
    }

    /// Broadcast our beacon every tick.
    fn beacon_send_loop(self: Arc<Self>, dest: SocketAddr, shutdown: Arc<AtomicBool>) {
        let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return };
        let _ = sock.set_broadcast(true);
        let payload = self.beacon_json().to_string();
        while !shutdown.load(Ordering::SeqCst) {
            let _ = sock.send_to(payload.as_bytes(), dest);
            self.sleep_interruptible(&shutdown, MESH_TICK_SECS);
        }
    }

    /// Listen for peer beacons on the beacon port and feed note_beacon.
    fn beacon_listen_loop(self: Arc<Self>, port: u16, shutdown: Arc<AtomicBool>) {
        let Ok(sock) = UdpSocket::bind(("0.0.0.0", port)) else { return };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
        let mut buf = [0u8; 2048];
        while !shutdown.load(Ordering::SeqCst) {
            match sock.recv_from(&mut buf) {
                Ok((n, from)) => {
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        self.note_beacon(&from.ip().to_string(), &v);
                    }
                }
                Err(_) => continue,
            }
        }
    }

    /// Periodic ticker: announce tables on links, refresh mesh.json, prune
    /// stale peers, dial beaconed/static peers (tie-break rules).
    fn tick_loop(self: Arc<Self>, shutdown: Arc<AtomicBool>) {
        // Seed static peers into the table.
        for p in &self.cfg.peers {
            let id = p.id.clone().unwrap_or_default();
            self.peers.lock().unwrap().entry(id.clone()).or_insert(Peer {
                id,
                name: "hub".into(),
                addr: p.addr,
                token: p.token.clone(),
                last_beacon: now_epoch(),
                link: None,
                linked_at: 0,
            });
        }
        while !shutdown.load(Ordering::SeqCst) {
            self.announce();
            // Prune stale beacon peers (static pins are kept).
            let stale: Vec<String> = {
                let peers = self.peers.lock().unwrap();
                let now = now_epoch();
                peers
                    .values()
                    .filter(|p| {
                        p.link.is_none()
                            && now - p.last_beacon > MESH_STALE_SECS
                            && !self.is_static(p)
                    })
                    .map(|p| p.id.clone())
                    .collect()
            };
            for id in stale {
                self.peers.lock().unwrap().remove(&id);
                self.link_down(&id);
            }
            // Dial peers the tie-break selects.
            let candidates: Vec<(String, bool)> = {
                let peers = self.peers.lock().unwrap();
                peers
                    .values()
                    .filter(|p| p.link.is_none() && !p.token.is_empty())
                    .map(|p| (p.id.clone(), self.should_dial(&p.id)))
                    .collect()
            };
            for (id, dial) in candidates {
                if dial {
                    let mesh = Arc::clone(&self);
                    thread::spawn(move || mesh.dial_peer(id));
                }
            }
            let _ = self.write_state();
            self.sleep_interruptible(&shutdown, MESH_TICK_SECS);
        }
    }

    fn sleep_interruptible(&self, shutdown: &AtomicBool, secs: u64) {
        let mut slept = 0;
        while slept < secs * 1000 {
            if shutdown.load(Ordering::SeqCst) {
                return;
            }
            thread::sleep(Duration::from_millis(250));
            slept += 250;
        }
    }

    fn is_static(&self, peer: &Peer) -> bool {
        self.cfg.peers.iter().any(|p| p.addr == peer.addr)
    }

    /// Register a live link; creates the peer entry if a dialed-in peer is
    /// unknown. Duplicate links are rejected.
    fn link_up(&self, peer_id: &str, tx: mpsc::Sender<String>, addr: SocketAddr) -> bool {
        let mut peers = self.peers.lock().unwrap();
        let now = now_epoch();
        match peers.get_mut(peer_id) {
            Some(p) if p.link.is_some() => false,
            Some(p) => {
                p.link = Some(tx);
                p.linked_at = now;
                true
            }
            None => {
                peers.insert(
                    peer_id.to_string(),
                    Peer {
                        id: peer_id.to_string(),
                        name: "hub".into(),
                        addr,
                        token: String::new(),
                        last_beacon: now,
                        link: Some(tx),
                        linked_at: now,
                    },
                );
                true
            }
        }
    }

    fn link_down(&self, peer_id: &str) {
        {
            let mut peers = self.peers.lock().unwrap();
            if let Some(p) = peers.get_mut(peer_id) {
                p.link = None;
            }
        }
        // Routes learned from this peer must go.
        let mut routes = self.routes.lock().unwrap();
        let dead: Vec<String> = routes
            .iter()
            .filter(|(_, v)| v.as_str() == peer_id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in dead {
            routes.remove(&k);
        }
    }

    /// Learn a routing table from a peer: names it can reach (its locals +
    /// its transit). First-wins: names we already know — or serve locally —
    /// are never re-pointed.
    pub fn learn_routes(&self, peer_id: &str, agents: &[Value]) {
        let locals = self.hub.local_agent_names();
        {
            let mut routes = self.routes.lock().unwrap();
            let owned: Vec<String> = routes
                .iter()
                .filter(|(_, v)| v.as_str() == peer_id)
                .map(|(k, _)| k.clone())
                .collect();
            for g in &owned {
                if !agents.iter().any(|a| a.as_str() == Some(g.as_str())) {
                    routes.remove(g);
                }
            }
            for a in agents {
                if let Some(name) = a.as_str() {
                    if name.is_empty() || name.len() > 96 || locals.contains(&name.to_string()) {
                        continue;
                    }
                    routes.entry(name.to_string()).or_insert_with(|| peer_id.to_string());
                }
            }
        }
        let _ = self.write_state();
    }

    /// Our announcement table: local agents + transit routes.
    fn table(&self) -> Vec<String> {
        let mut names = self.hub.local_agent_names();
        let routes = self.routes.lock().unwrap();
        for k in routes.keys() {
            if !names.contains(k) {
                names.push(k.clone());
            }
        }
        names
    }

    fn send_table(&self, tx: &mpsc::Sender<String>) {
        let names = self.table();
        let frame = json!({ "kind": "mesh-agents", "from": self.me_id, "agents": names });
        let _ = tx.send(frame.to_string());
    }

    /// Send our table to every live link (client connect/disconnect hook).
    pub fn announce(&self) {
        let links: Vec<mpsc::Sender<String>> = {
            let peers = self.peers.lock().unwrap();
            peers.values().filter_map(|p| p.link.clone()).collect()
        };
        for tx in links {
            self.send_table(&tx);
        }
    }

    /// If `to` is `<name>@<our-own-hub>`, return the bare local name.
    pub fn strip_own_suffix(&self, to: &str) -> Option<String> {
        let (base, hub) = to.rsplit_once('@')?;
        if hub == self.me_name || hub == self.me_id {
            Some(base.to_string())
        } else {
            None
        }
    }

    /// Route lookup for server.rs's fallback: returns the link sender and
    /// the target name to carry in the transit frame (unchanged `to`).
    /// Exact remote names win, then the base name of a `x@hub` address.
    pub fn resolve(&self, to: &str) -> Option<(mpsc::Sender<String>, String)> {
        if to == "hub" {
            return None;
        }
        let peers = self.peers.lock().unwrap();
        let routes = self.routes.lock().unwrap();
        let find = |name: &str| -> Option<mpsc::Sender<String>> {
            routes.get(name).and_then(|pid| peers.get(pid)).and_then(|p| p.link.clone())
        };
        if let Some(tx) = find(to) {
            return Some((tx, to.to_string()));
        }
        if let Some((base, _)) = to.rsplit_once('@') {
            if let Some(tx) = find(base) {
                return Some((tx, to.to_string()));
            }
        }
        None
    }

    /// Forward a transit frame over a link (server.rs fallback path).
    pub fn forward(&self, tx: &mpsc::Sender<String>, from: &str, to: &str, id: &str, payload: &Value, origin: &str, hops: u64) {
        let suffixed = if from.contains('@') { from.to_string() } else { format!("{}@{}", from, self.me_name) };
        let frame = json!({
            "kind": "msg",
            "to": to,
            "from": suffixed,
            "id": id,
            "origin": origin,
            "mh": hops,
            "payload": payload,
        });
        let text = frame.to_string();
        self.hub.traffic.record_out(to, text.len());
        let _ = tx.send(text);
    }

    /// Write mesh.json atomically.
    fn write_state(&self) -> std::io::Result<()> {
        let dir = &self.hub.cfg.dir;
        let body = self.snapshot().to_string();
        let tmp = dir.join("mesh.json.tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, dir.join("mesh.json"))
    }
}

/* ---------- helpers ---------- */

fn load_or_create(path: &std::path::Path, gen: impl FnOnce() -> String) -> std::io::Result<String> {
    if let Ok(s) = std::fs::read_to_string(path) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return Ok(s);
        }
    }
    let value = gen();
    std::fs::write(path, &value)?;
    Ok(value)
}

/// Random hex via /dev/urandom with a time/pid fallback (cross-platform).
fn random_hex(n: usize) -> String {
    use std::io::Read;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let mut buf = vec![0u8; (n + 1) / 2];
        if f.read_exact(&mut buf).is_ok() {
            let mut s: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
            s.truncate(n);
            return s;
        }
    }
    // Windows / fallback: xorshift over time+pid.
    let mut x = ws::rng_seed();
    let mut out = String::with_capacity(n);
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{:02x}", (x & 0xff) as u8));
    }
    out.truncate(n);
    out
}

fn random_id() -> String {
    random_hex(16)
}

fn sanitize_name(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in s.chars() {
        if out.len() >= 24 {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
            prev_dash = c == '-';
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "hub".into()
    } else {
        out
    }
}

/// Display name: env override > hostname > /etc/hostname > hub-<id tail>.
fn mesh_display_name(id: &str) -> String {
    if let Ok(n) = std::env::var("CHH_MESH_NAME") {
        if !n.trim().is_empty() {
            return n;
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(n) = std::env::var(key) {
            let n = n.trim().to_string();
            if !n.is_empty() {
                return n;
            }
        }
    }
    if let Ok(n) = std::fs::read_to_string("/etc/hostname") {
        let n = n.trim().to_string();
        if !n.is_empty() {
            return n;
        }
    }
    format!("hub-{}", &id[id.len().saturating_sub(4)..])
}

/// Parse "ip:port:token[:id]" static peer pins.
pub fn parse_static_peer(spec: &str) -> Option<StaticPeer> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let addr: SocketAddr = format!("{}:{}", parts[0], parts[1]).parse().ok()?;
    Some(StaticPeer {
        addr,
        token: parts[2].to_string(),
        id: parts.get(3).map(|s| s.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_peer_parsing() {
        let p = parse_static_peer("127.0.0.1:49001:tok:abcd").unwrap();
        assert_eq!(p.addr.port(), 49001);
        assert_eq!(p.token, "tok");
        assert_eq!(p.id.as_deref(), Some("abcd"));
        assert!(parse_static_peer("nope").is_none());
        assert!(parse_static_peer("127.0.0.1:x:tok").is_none());
    }

    #[test]
    fn random_hex_shapes() {
        assert_eq!(random_hex(16).len(), 16);
        assert_eq!(random_hex(43).len(), 43);
        assert!(random_hex(16).chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn names_are_sanitized() {
        assert_eq!(sanitize_name("my laptop!"), "my-laptop");
        assert_eq!(sanitize_name(""), "hub");
        assert_eq!(sanitize_name("abcdefghijklmnopqrstuvwxyz"), "abcdefghijklmnopqrstuvwx");
    }
}
