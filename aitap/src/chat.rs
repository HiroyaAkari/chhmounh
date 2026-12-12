//! Chat Completions client for all AI taps: request building (text + vision),
//! non-streaming and SSE-streaming execution, retries on transient failures.

use crate::sse::{parse_chat_chunk, SseDecoder};
use crate::TapConfig;
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: String,
    pub text: String,
    /// Data URLs (`data:image/jpeg;base64,...`) attached to this message.
    pub images: Vec<String>,
}

impl ChatMessage {
    pub fn user(text: impl Into<String>) -> Self {
        ChatMessage { role: "user".into(), text: text.into(), images: Vec::new() }
    }
    pub fn system(text: impl Into<String>) -> Self {
        ChatMessage { role: "system".into(), text: text.into(), images: Vec::new() }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AskOptions {
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub stream: bool,
    /// Overall deadline for the request (non-stream) / inactivity budget (stream).
    pub timeout: Option<Duration>,
    /// Extra JSON body fields (e.g. response_format for JSON mode).
    pub extra: Value,
}

#[derive(Debug, Clone, Default)]
pub struct AskResult {
    pub text: String,
    pub reasoning: String,
    pub model: String,
    pub usage: Value,
    pub elapsed_ms: u64,
    pub streamed: bool,
}

#[derive(Debug)]
pub enum AskError {
    /// Configuration problem (missing key, bad model).
    Config(String),
    /// Network/transport failure (after retries).
    Network(String),
    /// The provider answered with an error status.
    Provider { status: u16, message: String },
    /// Stream ended without a usable answer.
    Empty,
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AskError::Config(m) => write!(f, "config: {}", m),
            AskError::Network(m) => write!(f, "network: {}", m),
            AskError::Provider { status, message } => write!(f, "provider {}: {}", status, message),
            AskError::Empty => write!(f, "empty reply from tap"),
        }
    }
}

/// Build the OpenAI-compatible request body. Text-only messages use the
/// compact string form; messages with images use the content-parts array.
pub fn build_request(cfg: &TapConfig, messages: &[ChatMessage], opts: &AskOptions) -> Value {
    let msgs: Vec<Value> = messages
        .iter()
        .map(|m| {
            if m.images.is_empty() {
                json!({ "role": m.role, "content": m.text })
            } else {
                let mut parts = vec![json!({ "type": "text", "text": m.text })];
                for url in &m.images {
                    parts.push(json!({ "type": "image_url", "image_url": { "url": url } }));
                }
                json!({ "role": m.role, "content": parts })
            }
        })
        .collect();
    let mut body = json!({
        "model": cfg.model,
        "messages": msgs,
        "stream": opts.stream,
    });
    let obj = body.as_object_mut().unwrap();
    if let Some(mt) = opts.max_tokens {
        obj.insert("max_tokens".into(), json!(mt));
    }
    if let Some(t) = opts.temperature {
        obj.insert("temperature".into(), json!(t));
    }
    if let Value::Object(extra) = &opts.extra {
        for (k, v) in extra {
            obj.insert(k.clone(), v.clone());
        }
    }
    body
}

/// Load an image file into a data URL, converting oversize PNGs to JPEG via
/// the pure-Rust image pipeline (the old imgops.py job). `max_dim` matches
/// the ~1568px sweet spot most vision models use.
pub fn image_to_data_url(path: &std::path::Path, max_dim: u32, quality: u8) -> Result<String, String> {
    let raw = std::fs::read(path).map_err(|e| format!("cannot read image {}: {}", path.display(), e))?;
    let mime = crate::img::detect_mime(&raw).ok_or_else(|| format!("unsupported image format: {}", path.display()))?;
    // Convert when the provider payload would be unwieldy or the format is
    // not widely accepted (webp/gif); jpeg/png pass through when small.
    let needs_convert = raw.len() > 3_500_000 || mime == "image/webp" || mime == "image/gif";
    let oversize = crate::img::dimensions(&raw)
        .map(|(w, h)| w.max(h) > max_dim)
        .unwrap_or(false);
    if !needs_convert && !oversize {
        return Ok(format!("data:{};base64,{}", mime, base64::engine::general_purpose::STANDARD.encode(&raw)));
    }
    let jpeg = crate::img::to_jpeg(&raw, max_dim, quality)?;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&jpeg)
    ))
}

/// One chat completion. When `opts.stream` is true, `on_delta` receives every
/// content token as it arrives (reasoning deltas go to `on_reasoning`).
pub fn ask(
    cfg: &TapConfig,
    messages: &[ChatMessage],
    opts: &AskOptions,
    on_delta: &dyn Fn(&str),
    on_reasoning: &dyn Fn(&str),
) -> Result<AskResult, AskError> {
    let began = std::time::Instant::now();
    let body = build_request(cfg, messages, opts);
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let mut retries = 0;
    loop {
        let outcome = attempt(cfg, &url, &body, opts, on_delta, on_reasoning);
        match outcome {
            Ok(res) => {
                return Ok(AskResult { elapsed_ms: began.elapsed().as_millis() as u64, ..res });
            }
            Err(AskError::Provider { status, message }) if is_transient(status) && retries < 2 => {
                retries += 1;
                std::thread::sleep(Duration::from_millis(1000 * retries as u64));
                eprintln!("bb aitap: retry {}/2 after provider {} ({})", retries, status, message);
            }
            Err(AskError::Network(m)) if retries < 2 && is_transient_network(&m) => {
                retries += 1;
                std::thread::sleep(Duration::from_millis(1000 * retries as u64));
                eprintln!("bb aitap: retry {}/2 after network issue ({})", retries, m);
            }
            Err(e) => return Err(e),
        }
    }
}

fn is_transient(status: u16) -> bool {
    status == 429 || status == 500 || status == 502 || status == 503 || status == 504
}

fn is_transient_network(msg: &str) -> bool {
    msg.contains("timed out") || msg.contains("timeout") || msg.contains("connection closed")
}

fn attempt(
    cfg: &TapConfig,
    url: &str,
    body: &Value,
    opts: &AskOptions,
    on_delta: &dyn Fn(&str),
    on_reasoning: &dyn Fn(&str),
) -> Result<AskResult, AskError> {
    let mut agent = ureq::AgentBuilder::new();
    let timeout = opts.timeout.unwrap_or(Duration::from_secs(300));
    agent = agent.timeout(timeout);
    if opts.stream {
        // For streaming the timeout applies per-read; give the whole stream
        // a generous total budget separately.
        agent = agent.timeout_read(timeout);
    }
    let agent = agent.build();
    let mut req = agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {}", cfg.api_key));
    for (k, v) in &cfg.headers {
        req = req.set(k, v);
    }
    let payload = serde_json::to_vec(body).map_err(|e| AskError::Config(e.to_string()))?;
    let resp = req
        .send_bytes(&payload)
        .map_err(|e| map_ureq_error(e))?;
    let status = resp.status();
    if status >= 400 {
        let text = resp.into_string().unwrap_or_default();
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .map(|e| {
                        e.get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or(&text)
                            .to_string()
                    })
            })
            .unwrap_or_else(|| text.chars().take(300).collect());
        return Err(AskError::Provider { status, message });
    }
    if opts.stream {
        stream_response(resp, on_delta, on_reasoning)
    } else {
        let text = resp.into_string().map_err(|e| AskError::Network(e.to_string()))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| AskError::Provider { status, message: format!("invalid JSON reply: {}", e) })?;
        let choice = v
            .get("choices")
            .and_then(|c| c.get(0))
            .ok_or(AskError::Empty)?;
        let msg = choice.get("message").cloned().unwrap_or(Value::Null);
        let content = msg
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let reasoning = msg
            .get("reasoning_content")
            .or_else(|| msg.get("reasoning"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let model = v.get("model").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let usage = v.get("usage").cloned().unwrap_or(Value::Null);
        let final_text = if content.trim().is_empty() && !reasoning.trim().is_empty() {
            reasoning.clone()
        } else {
            content
        };
        if final_text.trim().is_empty() {
            return Err(AskError::Empty);
        }
        Ok(AskResult { text: final_text, reasoning, model, usage, streamed: false, ..Default::default() })
    }
}

fn stream_response(
    resp: ureq::Response,
    on_delta: &dyn Fn(&str),
    on_reasoning: &dyn Fn(&str),
) -> Result<AskResult, AskError> {
    let mut reader = resp.into_reader();
    let mut dec = SseDecoder::new();
    let mut buf = [0u8; 8192];
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut model = String::new();
    let mut usage = Value::Null;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                dec.feed(&String::from_utf8_lossy(&buf[..n]));
                while let Some(ev) = dec.next_event() {
                    match ev {
                        crate::sse::SseEvent::Done => {
                            return finish_stream(text, reasoning, model, usage, true);
                        }
                        crate::sse::SseEvent::Data(payload) => {
                            if let Ok(v) = serde_json::from_str::<Value>(&payload) {
                                if let Some(m) = v.get("model").and_then(|m| m.as_str()) {
                                    if model.is_empty() {
                                        model = m.to_string();
                                    }
                                }
                                if let Some(u) = v.get("usage") {
                                    if !u.is_null() {
                                        usage = u.clone();
                                    }
                                }
                            }
                            if let Some(delta) = parse_chat_chunk(&payload) {
                                if let Some(c) = &delta.content {
                                    text.push_str(c);
                                    on_delta(c);
                                }
                                if let Some(r) = &delta.reasoning {
                                    reasoning.push_str(r);
                                    on_reasoning(r);
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => return Err(AskError::Network(e.to_string())),
        }
    }
    finish_stream(text, reasoning, model, usage, true)
}

fn finish_stream(
    text: String,
    reasoning: String,
    model: String,
    usage: Value,
    streamed: bool,
) -> Result<AskResult, AskError> {
    let final_text = if text.trim().is_empty() && !reasoning.trim().is_empty() {
        reasoning.clone()
    } else {
        text
    };
    if final_text.trim().is_empty() {
        return Err(AskError::Empty);
    }
    Ok(AskResult { text: final_text, reasoning, model, usage, streamed, ..Default::default() })
}

fn map_ureq_error(e: ureq::Error) -> AskError {
    match e {
        ureq::Error::Status(code, resp) => {
            let text = resp.into_string().unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .map(|e2| {
                            e2.get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or(&text)
                                .to_string()
                        })
                })
                .unwrap_or_else(|| text.chars().take(300).collect());
            AskError::Provider { status: code, message }
        }
        ureq::Error::Transport(t) => AskError::Network(t.to_string()),
    }
}

/// CLI helpers shared with the `bb aitap` front end.
pub fn clamp(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn expand_tilde(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        format!("{}/{}", home, rest)
    } else {
        p.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shape_text_and_vision() {
        let cfg = TapConfig {
            name: "deepseek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "k".into(),
            model: "deepseek-chat".into(),
            headers: Default::default(),
        };
        let msgs = vec![
            ChatMessage::system("be brief"),
            ChatMessage::user("look at this"),
        ];
        let opts = AskOptions { max_tokens: Some(64), temperature: Some(0.2), stream: true, ..Default::default() };
        let body = build_request(&cfg, &msgs, &opts);
        assert_eq!(body["model"], "deepseek-chat");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 64);
        assert_eq!(body["messages"][0]["content"], "be brief");

        let mut user = ChatMessage::user("what is this?");
        user.images.push("data:image/jpeg;base64,QUJD".into());
        let body = build_request(&cfg, &[user], &AskOptions::default());
        let parts = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,QUJD");
    }

    #[test]
    fn transient_classification() {
        assert!(is_transient(429) && is_transient(503));
        assert!(!is_transient(401) && !is_transient(400));
    }
}
