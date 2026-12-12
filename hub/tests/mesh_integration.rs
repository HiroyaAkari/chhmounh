//! Mesh integration tests: two hubs on loopback discover each other through
//! static pins (the deterministic test path for the UDP beacon flow), link
//! automatically, exchange agent tables, and route frames both ways with
//! `name@hub` addressing — zero manual wiring.

use chhhub::mesh::{parse_static_peer, MeshConfig};
use chhhub::server::{spawn_hub, HubConfig};
use chhhub::ws;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufReader, Read};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Client {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    rng: u64,
}

impl Client {
    fn connect(port: u16, name: &str, token: &str) -> Client {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("tcp connect");
        stream.set_read_timeout(Some(Duration::from_millis(250))).unwrap();
        let mut rng = ws::rng_seed();
        ws::client_handshake(&mut stream, port, &mut rng).expect("ws handshake");
        let reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut c = Client { stream, reader, rng };
        c.send(&json!({ "kind": "login", "name": name, "token": token }));
        // login-ok must arrive before the routing starts.
        assert_eq!(c.recv_blocking()["kind"], "login-ok");
        c
    }

    fn send(&mut self, frame: &Value) {
        let _ = ws::write_text(&mut self.stream, &frame.to_string(), true, &mut self.rng);
    }

    /// One non-blocking attempt (250 ms timeout): None when nothing arrived.
    fn recv_poll(&mut self) -> Option<Value> {
        let mut sink = std::io::sink();
        match ws::read_message(&mut self.reader, &mut sink, false, true, &mut self.rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice(&raw).ok(),
            _ => None,
        }
    }

    /// Blocking receive (5 s timeout per attempt).
    fn recv_blocking(&mut self) -> Value {
        self.stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut sink = std::io::sink();
        let out = match ws::read_message(&mut self.reader, &mut sink, false, true, &mut self.rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice(&raw).expect("json"),
            _ => Value::Null,
        };
        self.stream.set_read_timeout(Some(Duration::from_millis(250))).unwrap();
        out
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("chh-mesh-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn write(path: &PathBuf, text: &str) {
    fs::write(path, text).unwrap();
}

/// Poll a JSON file until it parses and `pred` passes (None on timeout).
fn poll_file<T>(path: &PathBuf, secs: u64, pred: impl Fn(&Value) -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(out) = pred(&v) {
                    return Some(out);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    None
}

#[test]
fn two_hubs_link_and_route_across() {
    // Deterministic ids: "zzzz1111" > "aaaa0000", so hub B dials hub A.
    let dir_a = temp_dir("a");
    let dir_b = temp_dir("b");
    write(&dir_a.join("mesh-id"), "aaaa0000");
    write(&dir_a.join("mesh-token"), "mtok-a");
    write(&dir_b.join("mesh-id"), "zzzz1111");
    write(&dir_b.join("mesh-token"), "mtok-b");

    // Hub A: mesh with an ephemeral TCP port; no beacon, no pins.
    let hub_a = spawn_hub(HubConfig {
        port: 0,
        dir: dir_a.clone(),
        token: "ta".into(),
        memd_run: None,
        memd_base: None,
        memd_cmd: None,
        mesh: MeshConfig { enabled: true, port: 0, beacon: None, peers: Vec::new() },
    })
    .expect("spawn a");
    let mesh_port_a = hub_a.mesh_port.expect("a mesh bound");

    // Hub B: a static pin pointing at A's mesh port (with A's token + id).
    let pin = parse_static_peer(&format!("127.0.0.1:{}:mtok-a:aaaa0000", mesh_port_a)).unwrap();
    let hub_b = spawn_hub(HubConfig {
        port: 0,
        dir: dir_b.clone(),
        token: "tb".into(),
        memd_run: None,
        memd_base: None,
        memd_cmd: None,
        mesh: MeshConfig { enabled: true, port: 0, beacon: None, peers: vec![pin] },
    })
    .expect("spawn b");

    // Agents: alice on hub A, cli on hub B.
    let mut alice = Client::connect(hub_a.port, "alice", "ta");
    let mut cli = Client::connect(hub_b.port, "cli", "tb");

    // Wait for the link to come up (B's mesh.json reports a linked peer).
    let linked = poll_file(&dir_b.join("mesh.json"), 20, |v| {
        v["peers"]
            .as_array()
            .and_then(|list| list.first())
            .filter(|p| p["linked"] == true)
            .map(|_| ())
    });
    assert!(linked.is_some(), "mesh link did not come up in 20 s (mesh.json: {:?})",
        fs::read_to_string(dir_b.join("mesh.json")).ok());

    // B must have learned A's agent "alice" from the announcements.
    let learned = poll_file(&dir_b.join("mesh.json"), 10, |v| {
        v["agents"].as_array().map(|a| a.iter().any(|x| x == "alice")).filter(|&x| x).map(|_| ())
    });
    assert!(learned.is_some(), "B did not learn alice (mesh.json: {:?})",
        fs::read_to_string(dir_b.join("mesh.json")).ok());

    // cli -> alice across the mesh. Retry sends until alice sees the frame
    // (announcements and the first send can race).
    let mut got = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while got.is_none() && Instant::now() < deadline {
        cli.send(&json!({ "kind": "msg", "to": "alice", "id": "m1", "payload": { "t": "note", "text": "hi from the other machine" } }));
        for _ in 0..4 {
            if let Some(v) = alice.recv_poll() {
                if v.get("kind").and_then(|k| k.as_str()) == Some("send") {
                    got = Some(v);
                    break;
                }
            } else {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
    let got = got.expect("alice never received the mesh-routed frame");
    assert_eq!(got["id"], "m1");
    assert_eq!(got["payload"]["text"], "hi from the other machine");
    let from = got["from"].as_str().unwrap().to_string();
    assert!(from.starts_with("cli@"), "remote sender must be suffixed, got {}", from);

    // alice replies to `cli@<hub B>` — routed back across the mesh.
    alice.send(&json!({ "kind": "msg", "to": from, "id": "m2", "payload": { "t": "note", "text": "re: hello alice here" } }));
    let mut back = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while back.is_none() && Instant::now() < deadline {
        if let Some(v) = cli.recv_poll() {
            if v.get("kind").and_then(|k| k.as_str()) == Some("send") {
                back = Some(v);
            }
        } else {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    let back = back.expect("cli never received the reply");
    assert_eq!(back["payload"]["text"], "re: hello alice here");
    assert!(back["from"].as_str().unwrap().starts_with("alice@"), "reply sender must be suffixed, got {}", back["from"]);

    hub_a.stop();
    hub_b.stop();
    let _ = fs::remove_dir_all(dir_a);
    let _ = fs::remove_dir_all(dir_b);
}

#[test]
fn mesh_login_with_wrong_token_is_refused() {
    let dir_a = temp_dir("auth-a");
    let dir_b = temp_dir("auth-b");
    write(&dir_a.join("mesh-id"), "aaaa0000");
    write(&dir_a.join("mesh-token"), "mtok-a");
    write(&dir_b.join("mesh-id"), "zzzz1111");
    write(&dir_b.join("mesh-token"), "mtok-b");

    let hub_a = spawn_hub(HubConfig {
        port: 0,
        dir: dir_a.clone(),
        token: "ta".into(),
        memd_run: None,
        memd_base: None,
        memd_cmd: None,
        mesh: MeshConfig { enabled: true, port: 0, beacon: None, peers: Vec::new() },
    })
    .expect("spawn a");
    let mesh_port_a = hub_a.mesh_port.expect("a mesh bound");

    // B pins A with a WRONG token: the link must never come up.
    let pin = parse_static_peer(&format!("127.0.0.1:{}:wrong-token:aaaa0000", mesh_port_a)).unwrap();
    let hub_b = spawn_hub(HubConfig {
        port: 0,
        dir: dir_b.clone(),
        token: "tb".into(),
        memd_run: None,
        memd_base: None,
        memd_cmd: None,
        mesh: MeshConfig { enabled: true, port: 0, beacon: None, peers: vec![pin] },
    })
    .expect("spawn b");

    let linked = poll_file(&dir_b.join("mesh.json"), 8, |v| {
        v["peers"].as_array().and_then(|l| l.first()).filter(|p| p["linked"] == true).map(|_| ())
    });
    assert!(linked.is_none(), "a link came up despite a wrong mesh token");

    hub_a.stop();
    hub_b.stop();
    let _ = fs::remove_dir_all(dir_a);
    let _ = fs::remove_dir_all(dir_b);
}
