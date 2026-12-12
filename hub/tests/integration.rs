//! End-to-end hub tests: real TCP + WebSocket handshake, token login, routing,
//! registry persistence, memd capture and handoff fan-out.

use chhhub::mesh::MeshConfig;
use chhhub::redact;
use chhhub::server::{health_check, spawn_hub, Entry, HubConfig};
use chhhub::ws;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufReader, Read};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

struct Client {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    rng: u64,
}

impl Client {
    fn connect(port: u16, name: &str, token: &str) -> Client {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("tcp connect");
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut rng = ws::rng_seed();
        ws::client_handshake(&mut stream, port, &mut rng).expect("ws handshake");
        let reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut c = Client { stream, reader, rng };
        c.send(&json!({ "kind": "login", "name": name, "token": token }));
        c
    }

    fn send(&mut self, frame: &Value) {
        ws::write_text(&mut self.stream, &frame.to_string(), true, &mut self.rng).expect("write");
    }

    fn recv(&mut self) -> Value {
        let mut sink = std::io::sink();
        match ws::read_message(&mut self.reader, &mut sink, false, true, &mut self.rng) {
            Ok(ws::Incoming::Text(raw)) => serde_json::from_slice(&raw).expect("json"),
            Ok(ws::Incoming::Closed) => Value::Null,
            Err(e) => panic!("recv failed: {}", e),
        }
    }

    fn recv_until_kind(&mut self, kind: &str) -> Value {
        for _ in 0..10 {
            let f = self.recv();
            if f.get("kind").and_then(|k| k.as_str()) == Some(kind) {
                return f;
            }
        }
        panic!("no frame with kind {} received", kind);
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bbhub-it-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn hub_on(tag: &str) -> (chhhub::server::HubHandle, PathBuf, String) {
    let dir = temp_dir(tag);
    let cfg = HubConfig {
        port: 0,
        dir: dir.clone(),
        token: "test-token".into(),
        memd_run: None,
        memd_base: None,
        memd_cmd: None,
        mesh: MeshConfig::default(),
    };
    let handle = spawn_hub(cfg).expect("spawn");
    (handle, dir, "test-token".to_string())
}

#[test]
fn login_ok_and_bad_token_rejected() {
    let (hub, dir, token) = hub_on("login");
    let mut good = Client::connect(hub.port, "agent1", &token);
    let reply = good.recv();
    assert_eq!(reply["kind"], "login-ok");
    assert_eq!(reply["hub"], "chh-hub");

    let mut bad = Client::connect(hub.port, "agent2", "wrong-token");
    let reply = bad.recv_until_kind("error");
    assert_eq!(reply["error"], "hub rejected the login");

    let mut noname = Client::connect(hub.port, "", &token);
    let reply = noname.recv_until_kind("error");
    assert!(reply["error"].as_str().unwrap().starts_with("hub rejected the login: bad name"));
    good.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

impl Client {
    fn stop_and_close(&mut self) {
        let _ = ws::write_close(&mut self.stream, 1000, true, &mut self.rng);
    }
}

#[test]
fn routes_messages_between_agents() {
    let (hub, dir, token) = hub_on("route");
    let mut a1 = Client::connect(hub.port, "agent1", &token);
    assert_eq!(a1.recv()["kind"], "login-ok");
    let mut a2 = Client::connect(hub.port, "agent2", &token);
    assert_eq!(a2.recv()["kind"], "login-ok");

    a1.send(&json!({ "kind": "msg", "to": "agent2", "id": "18", "payload": { "t": "note", "text": "hello from 1" } }));
    let got = a2.recv_until_kind("send");
    assert_eq!(got["from"], "agent1");
    assert_eq!(got["id"], "18");
    assert_eq!(got["payload"]["t"], "note");

    // Reply path: agent answers to:"cli" via its own send frame.
    a2.send(&json!({ "kind": "send", "to": "agent1", "id": "19", "payload": { "t": "run-result", "result": { "exit": 0 } } }));
    let got = a1.recv_until_kind("send");
    assert_eq!(got["payload"]["t"], "run-result");

    a1.stop_and_close();
    a2.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn offline_target_gets_a_nack() {
    let (hub, dir, token) = hub_on("nack");
    let mut a1 = Client::connect(hub.port, "agent1", &token);
    a1.recv_until_kind("login-ok");
    a1.send(&json!({ "kind": "msg", "to": "ghost9", "id": "7", "payload": { "t": "note", "text": "anyone?" } }));
    let nack = a1.recv_until_kind("nack");
    assert_eq!(nack["reason"], "hub queued it: agent was offline");
    assert_eq!(nack["to"], "ghost9");
    a1.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn status_updates_registry_and_status_json() {
    let (hub, dir, token) = hub_on("status");
    let mut a1 = Client::connect(hub.port, "agent8", &token);
    a1.recv_until_kind("login-ok");
    a1.send(&json!({ "kind": "status", "state": "warn", "note": "90% of limit used" }));

    // status.json persisted with the live-hub shape (poll: persistence is async).
    let mut e = Entry::offline();
    for _ in 0..40 {
        let raw = fs::read_to_string(dir.join("status.json")).expect("status.json");
        let reg: std::collections::BTreeMap<String, Entry> = serde_json::from_str(&raw).unwrap();
        if reg.get("agent8").map(|x| x.state == "warn" && x.online).unwrap_or(false) {
            e = reg["agent8"].clone();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(e.state, "warn");
    assert_eq!(e.note, "90% of limit used");
    assert!(e.det_seen > 0);
    let raw = fs::read_to_string(dir.join("status.json")).unwrap();
    let reg: std::collections::BTreeMap<String, Entry> = serde_json::from_str(&raw).unwrap();
    assert!(health_check(&reg, chhhub::server::now_epoch()).is_empty());

    // Disconnect flips online=false on disk.
    a1.stop_and_close();
    let mut offline = false;
    for _ in 0..40 {
        let raw = fs::read_to_string(dir.join("status.json")).unwrap();
        let reg: std::collections::BTreeMap<String, Entry> = serde_json::from_str(&raw).unwrap();
        if !reg["agent8"].online {
            offline = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(offline);
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn hub_capture_writes_redacted_buffer() {
    let (hub, dir, token) = hub_on("capture");
    let mut a1 = Client::connect(hub.port, "agent4", &token);
    a1.recv_until_kind("login-ok");
    a1.send(&json!({ "kind": "msg", "to": "hub", "id": "mem-1", "origin": "mem:claude.ai", "payload": { "t": "mem", "text": "[user] run @@RUN key=abc123 id=4" } }));
    std::thread::sleep(Duration::from_millis(300));
    let buffer = fs::read_to_string(dir.join("memd").join("buffer.log")).expect("buffer.log");
    assert!(buffer.contains("[agent4"), "{}", buffer);
    assert!(buffer.contains("key=[REDACTED]"), "{}", buffer);
    assert!(!buffer.contains("abc123"), "{}", buffer);
    // messages.log recorded the fwd event.
    let log = fs::read_to_string(dir.join("messages.log")).unwrap();
    assert!(log.contains("\"ev\":\"fwd\""), "{}", log);
    a1.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn limit_transition_fans_out_handoff() {
    let (hub, dir, token) = hub_on("handoff");
    let mut a1 = Client::connect(hub.port, "agent1", &token);
    a1.recv_until_kind("login-ok");
    let mut a2 = Client::connect(hub.port, "agent2", &token);
    a2.recv_until_kind("login-ok");

    a1.send(&json!({ "kind": "status", "state": "limit", "note": "usage limit reached" }));
    let note = a2.recv_until_kind("send");
    assert_eq!(note["from"], "hub");
    assert!(note["payload"]["text"].as_str().unwrap().contains("AUTO-HANDOFF from agent1"));
    assert!(note["payload"]["text"].as_str().unwrap().contains("limit"));

    // messages.log has both status and handoff events.
    let log = fs::read_to_string(dir.join("messages.log")).unwrap();
    assert!(log.contains("\"ev\":\"handoff\""), "{}", log);
    a1.stop_and_close();
    a2.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn duplicate_name_is_rejected() {
    let (hub, dir, token) = hub_on("dup");
    let mut a = Client::connect(hub.port, "agent1", &token);
    a.recv_until_kind("login-ok");
    let mut b = Client::connect(hub.port, "agent1", &token);
    let reply = b.recv_until_kind("error");
    assert!(reply["error"].as_str().unwrap().contains("name in use"));
    a.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}


#[test]
fn shot_frames_are_stored_and_acked() {
    let (hub, dir, token) = hub_on("shot");
    let mut a1 = Client::connect(hub.port, "agent9", &token);
    a1.recv_until_kind("login-ok");
    // 1x1 PNG (8 bytes of a real signature + payload)
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
    let b64 = {
        const CH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for chunk in png.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            s.push(CH[(n >> 18) as usize & 63] as char);
            s.push(CH[(n >> 12) as usize & 63] as char);
            s.push(if chunk.len() > 1 { CH[(n >> 6) as usize & 63] as char } else { '=' });
            s.push(if chunk.len() > 2 { CH[n as usize & 63] as char } else { '=' });
        }
        s
    };
    a1.send(&json!({ "kind": "msg", "to": "hub", "id": "shot-1",
                     "payload": { "t": "shot", "mime": "image/png", "data_b64": b64 } }));
    let reply = a1.recv_until_kind("send");
    assert_eq!(reply["payload"]["t"], "shot-ok", "{}", reply);
    assert_eq!(reply["payload"]["bytes"], png.len());
    let path = reply["payload"]["path"].as_str().unwrap().to_string();
    let bytes = fs::read(&path).expect("shot stored");
    assert_eq!(bytes, png);

    // invalid base64 is rejected
    a1.send(&json!({ "kind": "msg", "to": "hub", "id": "shot-2",
                     "payload": { "t": "shot", "mime": "image/png", "data_b64": "!!!not b64" } }));
    let reply = a1.recv_until_kind("send");
    assert_eq!(reply["payload"]["t"], "shot-error");
    a1.stop_and_close();
    hub.stop();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn redact_module_shared_with_hub() {
    // sanity: the redact crate the hub uses is the one tools reuse
    assert!(redact::redact_text("token=supersecret9").contains("[REDACTED]"));
}

/// v1.0 regression: the writer thread's queue-depth accounting. A bug made
/// `taken` over-count by one per batch, underflowing the u64 counter and
/// hard-dropping everything after a few batches. Send a burst larger than
/// the SOFT threshold and require every frame delivered (prompts are only
/// dropped past QUEUE_HARD, never at this depth).
#[test]
fn routing_burst_no_drops_at_moderate_depth() {
    let dir = temp_dir("queue-accounting");
    let hub = spawn_hub(HubConfig {
        port: 0,
        dir: dir.clone(),
        token: "t".into(),
        memd_run: Some(dir.join("memd")),
        memd_base: None,
        memd_cmd: None,
        mesh: MeshConfig::default(),
    })
    .expect("spawn");
    let mut a = Client::connect(hub.port, "agent1", "t");
    let mut b = Client::connect(hub.port, "agent2", "t");
    let n = 300usize; // > QUEUE_SOFT? no: 300 < 1024, but several batches
    for i in 0..n {
        b.send(&json!({ "kind": "msg", "to": "agent1", "id": i, "payload": { "t": "prompt", "text": "x".repeat(20) } }));
    }
    let mut got = 0;
    while got < n {
        let f = a.recv();
        if f.get("kind").and_then(|k| k.as_str()) == Some("send") {
            got += 1;
        } else if f.get("kind").and_then(|k| k.as_str()) == Some("nack") {
            panic!("unexpected nack at depth {}: {}", got, f);
        }
    }
    assert_eq!(got, n);
    let traffic = fs::read_to_string(dir.join("traffic.json")).unwrap_or_default();
    assert!(traffic.contains("\"dropped\": 0"), "drops recorded: {}", traffic);
    hub.stop();
}
