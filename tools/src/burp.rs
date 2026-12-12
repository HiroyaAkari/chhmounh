//! `bb burp` — Rust port of the burp.py MCP-over-SSE client (from the qhand
//! toolset). Speaks JSON-RPC 2.0 to Burp's local MCP server: a long-lived GET
//! text/event-stream carries the server's replies, short POSTs carry requests.
//!
//!   bb burp ping [--port N] [--sse PATH]
//!   bb burp pull [--limit N] [--out FILE]
//!   bb burp tool NAME [--json '{"k":"v"}'] [--port N]
//!
//! Server: QH_BURP (port, default 8787), QH_BURP_SSE (GET path, default /sse).

use chhaitap::sse::{SseDecoder, SseEvent};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn port_default() -> String {
    std::env::var("QH_BURP").unwrap_or_else(|_| "8787".to_string())
}

fn sse_path_default() -> String {
    std::env::var("QH_BURP_SSE").unwrap_or_else(|_| "/sse".to_string())
}

struct McpConn {
    stream: TcpStream,
    post_path: String,
    buf: Vec<u8>,
}

impl McpConn {
    fn connect(port: u16, sse_path: &str) -> Result<McpConn, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .map_err(|e| format!("cannot connect to Burp MCP on 127.0.0.1:{}: {}", port, e))?;
        stream.set_read_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\n\r\n",
            sse_path, port
        );
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;
        // Read the HTTP head, then the first SSE events; the server sends an
        // `endpoint` event carrying the POST path.
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("Burp MCP closed the SSE stream before the endpoint event".into());
            }
            buf.extend_from_slice(&chunk[..n]);
            let head_end = find_head_end(&buf);
            if let Some(pos) = head_end {
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                if !head.starts_with("HTTP/1.1 200") {
                    return Err(format!("Burp MCP refused the SSE request: {}", head.lines().next().unwrap_or("")));
                }
                // endpoint event usually arrives immediately after the head
                let body = String::from_utf8_lossy(&buf[pos..]).to_string();
                if body.contains("event: endpoint") && body.contains("\n\n") {
                    break;
                }
            }
            if buf.len() > 256 * 1024 {
                return Err("Burp MCP sent no endpoint event".into());
            }
        }
        let text = String::from_utf8_lossy(&buf).to_string();
        let post_path = extract_endpoint(&text)
            .ok_or("Burp MCP did not announce an endpoint path")?;
        Ok(McpConn { stream, post_path, buf })
    }

    /// POST one JSON-RPC request and wait for the matching reply on the SSE
    /// stream (burp.py semantics: replies arrive on the GET stream).
    fn call(&mut self, method: &str, params: Value, id: u64) -> Result<Value, String> {
        let body = json!({"jsonrpc": "2.0", "id": id.to_string(), "method": method, "params": params});
        let raw = serde_json::to_string(&body).map_err(|e| e.to_string())?;
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            self.post_path,
            raw.len(),
            raw
        );
        self.stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        self.stream.flush().map_err(|e| e.to_string())?;
        // The POST response is 202 Accepted (empty); the JSON-RPC reply comes
        // later on the SSE stream. Drain the POST response, then read SSE.
        let mut post_head = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = self.stream.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("connection closed while waiting for the POST response".into());
            }
            post_head.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_head_end(&post_head) {
                let head = String::from_utf8_lossy(&post_head[..pos]).to_string();
                if !head.contains(" 202") && !head.contains(" 200") {
                    return Err(format!("Burp MCP refused the call: {}", head.lines().next().unwrap_or("")));
                }
                let rest = post_head[pos..].to_vec();
                self.buf.extend_from_slice(&rest);
                break;
            }
        }
        self.wait_reply(id)
    }

    fn wait_reply(&mut self, id: u64) -> Result<Value, String> {
        let mut chunk = [0u8; 4096];
        let mut dec = SseDecoder::new();
        let seed = String::from_utf8_lossy(&self.buf).to_string();
        dec.feed(&seed);
        self.buf.clear();
        loop {
            while let Some(ev) = dec.next_event() {
                if let SseEvent::Data(payload) = ev {
                    if let Ok(v) = serde_json::from_str::<Value>(&payload) {
                        let v_id = v.get("id").map(|i| match i {
                            Value::String(s) => s.parse::<u64>().unwrap_or(u64::MAX),
                            Value::Number(n) => n.as_u64().unwrap_or(u64::MAX),
                            _ => u64::MAX,
                        });
                        if v_id == Some(id) {
                            if let Some(err) = v.get("error") {
                                return Err(format!("MCP error: {}", err));
                            }
                            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                }
            }
            let n = self.stream.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("SSE stream closed before the reply arrived".into());
            }
            dec.feed(&String::from_utf8_lossy(&chunk[..n]));
        }
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn extract_endpoint(text: &str) -> Option<String> {
    // event: endpoint\ndata: /mcp/xxx?sessionId=...
    let mut in_endpoint = false;
    for line in text.lines() {
        if line.trim() == "event: endpoint" {
            in_endpoint = true;
            continue;
        }
        if in_endpoint {
            if let Some(rest) = line.strip_prefix("data: ") {
                return Some(rest.trim().to_string());
            }
        }
    }
    None
}

pub fn run(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "ping" => ping(&args[1..]),
        "pull" => pull(&args[1..]),
        "tool" => tool(&args[1..]),
        "--selftest" => selftest(),
        _ => {
            eprintln!("usage: bb burp ping | pull [--limit N] [--out FILE] | tool NAME [--json '{{...}}']");
            eprintln!("  env: QH_BURP=port (default 8787), QH_BURP_SSE=/sse");
            std::process::exit(2);
        }
    }
}

fn parse_port(args: &[String]) -> (u16, String) {
    let mut port = port_default().parse::<u16>().unwrap_or(8787);
    let mut sse = sse_path_default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => { port = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(port); i += 2; }
            "--sse" => { sse = args.get(i + 1).cloned().unwrap_or(sse); i += 2; }
            _ => i += 1,
        }
    }
    (port, sse)
}

fn ping(args: &[String]) {
    let (port, sse) = parse_port(args);
    let mut conn = McpConn::connect(port, &sse).unwrap_or_else(|e| {
        eprintln!("bb burp: {}", e);
        std::process::exit(3);
    });
    match conn.call("ping", json!({}), 1) {
        Ok(res) => println!("pong: {}", res),
        Err(_) => {
            // ping may not be a tool; try tools/list as the health probe
            match conn.call("tools/list", json!({}), 2) {
                Ok(res) => println!("tools: {}", res),
                Err(e) => {
                    eprintln!("bb burp: {}", e);
                    std::process::exit(3);
                }
            }
        }
    }
}

fn pull(args: &[String]) {
    let (port, sse) = parse_port(args);
    let mut limit: u64 = 200;
    let mut out: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => { limit = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(200); i += 2; }
            "--out" => { out = args.get(i + 1).cloned(); i += 2; }
            _ => i += 1,
        }
    }
    let mut conn = McpConn::connect(port, &sse).unwrap_or_else(|e| {
        eprintln!("bb burp: {}", e);
        std::process::exit(3);
    });
    let res = conn
        .call("tools/call", json!({"name": "get_proxy_history", "arguments": {"limit": limit}}), 10)
        .or_else(|_| conn.call("tools/call", json!({"name": "get_proxy_history", "arguments": {}}), 11))
        .unwrap_or_else(|e| {
            eprintln!("bb burp: get_proxy_history failed: {}", e);
            std::process::exit(4);
        });
    let content = res
        .get("content")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_else(|| res.to_string());
    match out {
        Some(path) => {
            let p = crate::util::expand_tilde(&path);
            std::fs::write(&p, &content).unwrap_or_else(|e| {
                eprintln!("bb burp: cannot write {}: {}", p.display(), e);
                std::process::exit(2);
            });
            println!("pulled {} bytes -> {}", content.len(), p.display());
        }
        None => println!("{}", content),
    }
}

fn tool(args: &[String]) {
    let (port, sse) = parse_port(args);
    let mut name: Option<String> = None;
    let mut json_args: Value = json!({});
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                let raw = args.get(i + 1).cloned().unwrap_or_default();
                json_args = serde_json::from_str(&raw).unwrap_or_else(|e| {
                    eprintln!("bb burp: --json is not valid JSON: {}", e);
                    std::process::exit(2);
                });
                i += 2;
            }
            _ => {
                if name.is_none() {
                    name = Some(args[i].clone());
                }
                i += 1;
            }
        }
    }
    let name = name.unwrap_or_else(|| {
        eprintln!("usage: bb burp tool NAME [--json '{{...}}']");
        std::process::exit(2);
    });
    let mut conn = McpConn::connect(port, &sse).unwrap_or_else(|e| {
        eprintln!("bb burp: {}", e);
        std::process::exit(3);
    });
    let res = conn
        .call("tools/call", json!({"name": name, "arguments": json_args}), 20)
        .unwrap_or_else(|e| {
            eprintln!("bb burp: {}", e);
            std::process::exit(4);
        });
    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
}

fn selftest() {
    // endpoint extraction + id matching against a canned SSE transcript
    let transcript = "HTTP/1.1 200 OK\r\n\r\nevent: endpoint\ndata: /mcp/abc123?sessionId=s1\n\n";
    assert_eq!(extract_endpoint(transcript).unwrap(), "/mcp/abc123?sessionId=s1");
    assert!(extract_endpoint("event: message\ndata: {}").is_none());
    let v: Value = serde_json::from_str(r#"{"jsonrpc":"2.0","id":"42","result":{"ok":true}}"#).unwrap();
    let id = v.get("id").and_then(|i| i.as_str()).and_then(|s| s.parse::<u64>().ok());
    assert_eq!(id, Some(42));
    println!("burp selftest ok");
}
