//! End-to-end tests against a fake OpenAI-compatible provider (plain std
//! TcpListener HTTP/1.1, no external deps): non-streaming replies, SSE
//! streaming, error statuses and the transient-retry path.

use chhaitap::chat::{ask, AskOptions, ChatMessage};
use chhaitap::TapConfig;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;

struct FakeProvider {
    port: u16,
    dir: PathBuf,
}

impl Drop for FakeProvider {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One-shot scripted provider: `script` is a list of raw HTTP responses
/// returned in order (connection closes after each).
fn start_provider(script: Vec<String>) -> FakeProvider {
    let dir = std::env::temp_dir().join(format!(
        "bbaitap-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for response in script {
            let (mut stream, _) = match listener.accept() {
                Ok(x) => x,
                Err(_) => return,
            };
            // Consume the request headers + body.
            let mut buf = [0u8; 65536];
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
        // Hold the listener a moment for client reuse, then drop.
        thread::sleep(std::time::Duration::from_millis(200));
    });
    FakeProvider { port, dir }
}

fn http_json(status_line: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status_line,
        body.len(),
        body
    )
}

fn tap_config(port: u16) -> TapConfig {
    TapConfig {
        name: "fake".into(),
        base_url: format!("http://127.0.0.1:{}", port),
        api_key: "test-key".into(),
        model: "fake-model".into(),
        headers: Default::default(),
    }
}

#[test]
fn nonstream_ask_and_error_paths() {
    let body = serde_json::json!({
        "model": "fake-model",
        "choices": [{"message": {"role": "assistant", "content": "hello from fake"}}],
        "usage": {"total_tokens": 7}
    })
    .to_string();
    let provider = start_provider(vec![
        http_json("200 OK", &body),
        http_json("401 Unauthorized", r#"{"error":{"message":"bad key"}}"#),
        http_json("500 Server Error", r#"{"error":{"message":"boom"}}"#),
        http_json("200 OK", &body), // retry succeeds
    ]);
    let cfg = tap_config(provider.port);
    let msgs = vec![ChatMessage::user("ping")];
    let opts = AskOptions { timeout: Some(std::time::Duration::from_secs(10)), ..Default::default() };

    let res = ask(&cfg, &msgs, &opts, &|_| {}, &|_| {}).unwrap();
    assert_eq!(res.text, "hello from fake");
    assert_eq!(res.model, "fake-model");
    assert_eq!(res.usage["total_tokens"], 7);
    assert!(!res.streamed);

    let err = ask(&cfg, &msgs, &opts, &|_| {}, &|_| {}).unwrap_err();
    match err {
        chhaitap::chat::AskError::Provider { status, message } => {
            assert_eq!(status, 401);
            assert_eq!(message, "bad key");
        }
        other => panic!("expected provider error, got {:?}", other),
    }

    // 500 then success: transient retry path
    let res = ask(&cfg, &msgs, &opts, &|_| {}, &|_| {}).unwrap();
    assert_eq!(res.text, "hello from fake");
}

#[test]
fn streaming_ask_collects_deltas() {
    let sse = "data: {\"model\":\"fake-model\",\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\n\n\
               data: {\"choices\":[{\"delta\":{\"content\":\"llo\"}}]}\n\n\
               data: {\"choices\":[{\"delta\":{}}]}\n\n\
               data: [DONE]\n\n";
    // Proper chunked framing: one chunk with the full SSE body, then the
    // zero-length terminator chunk.
    let chunked = format!("{:x}\r\n{}\r\n0\r\n\r\n", sse.len(), sse);
    let body = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{}",
        chunked
    );
    let provider = start_provider(vec![body]);
    let cfg = tap_config(provider.port);
    let msgs = vec![ChatMessage::user("say hi")];
    let opts = AskOptions { stream: true, timeout: Some(std::time::Duration::from_secs(10)), ..Default::default() };
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    let res = ask(&cfg, &msgs, &opts, &move |d| sink.lock().unwrap().push(d.to_string()), &|_| {}).unwrap();
    assert_eq!(res.text, "hello");
    assert!(res.streamed);
    assert_eq!(*seen.lock().unwrap(), vec!["he".to_string(), "llo".to_string()]);
}

#[test]
fn reasoning_only_reply_falls_back() {
    // deepseek-reasoner style: empty content, reasoning_content present.
    let body = serde_json::json!({
        "model": "fake-reasoner",
        "choices": [{"message": {"content": "", "reasoning_content": "because 2+2=4"}}],
    })
    .to_string();
    let provider = start_provider(vec![http_json("200 OK", &body)]);
    let cfg = tap_config(provider.port);
    let res = ask(&cfg, &[ChatMessage::user("2+2?")], &AskOptions::default(), &|_| {}, &|_| {}).unwrap();
    assert_eq!(res.text, "because 2+2=4");
    assert_eq!(res.reasoning, "because 2+2=4");
}

#[test]
fn vision_request_carries_image_part() {
    // The fake provider records nothing, but a 200 with a vision-shaped body
    // proves the request goes through end to end (shape itself is unit-tested).
    let body = serde_json::json!({
        "choices": [{"message": {"content": "a tiny red square"}}],
    })
    .to_string();
    let provider = start_provider(vec![http_json("200 OK", &body)]);
    let cfg = tap_config(provider.port);
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut user = ChatMessage::user("what is this?");
    user.images.push(format!(
        "data:image/png;base64,{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png)
    ));
    let res = ask(&cfg, &[user], &AskOptions::default(), &|_| {}, &|_| {}).unwrap();
    assert_eq!(res.text, "a tiny red square");
}
