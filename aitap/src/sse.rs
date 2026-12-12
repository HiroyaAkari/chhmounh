//! Server-Sent Events parser for OpenAI-compatible chat streaming.
//! Handles the subset every supported tap uses: `data:` payload lines,
//! multi-line `data:` events, `[DONE]` sentinel, and comment/blank lines.

#[derive(Debug, Clone, PartialEq)]
pub enum SseEvent {
    /// One complete `data:` payload (all data lines joined with \n).
    Data(String),
    Done,
}

/// Incremental SSE decoder: feed raw chunks, pull complete events.
#[derive(Default)]
pub struct SseDecoder {
    buf: String,
}

impl SseDecoder {
    pub fn new() -> Self {
        SseDecoder { buf: String::new() }
    }

    pub fn feed(&mut self, chunk: &str) {
        self.buf.push_str(chunk);
    }

    /// Pop the next complete event, if the buffer holds one. An event is a
    /// block terminated by a blank line; `data: [DONE]` maps to SseEvent::Done.
    pub fn next_event(&mut self) -> Option<SseEvent> {
        // Find the event terminator. Some providers stream without the blank
        // line between chunks, so also accept "\n\n" splits only — the
        // OpenAI-compatible wire format always sends them.
        let idx = self.buf.find("\n\n")?;
        let block = self.buf[..idx].to_string();
        self.buf.drain(..idx + 2);
        let mut data_lines: Vec<&str> = Vec::new();
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
            }
            // event:, id:, retry: and comments (":...") are ignored — the
            // taps only need the data payload.
        }
        if data_lines.is_empty() {
            return self.next_event();
        }
        let joined = data_lines.join("\n");
        if joined.trim() == "[DONE]" {
            return Some(SseEvent::Done);
        }
        Some(SseEvent::Data(joined))
    }
}

/// Extract one streaming delta from an OpenAI-compatible chat chunk:
/// choices[0].delta.content, plus reasoning_content when the model emits it.
#[derive(Debug, Default, Clone)]
pub struct ChatDelta {
    pub content: Option<String>,
    pub reasoning: Option<String>,
}

pub fn parse_chat_chunk(payload: &str) -> Option<ChatDelta> {
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    let delta = v.get("choices")?.get(0)?.get("delta")?;
    let content = delta.get("content").and_then(|c| c.as_str()).map(|s| s.to_string());
    let reasoning = delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .and_then(|c| c.as_str())
        .map(|s| s.to_string());
    if content.is_none() && reasoning.is_none() {
        return Some(ChatDelta::default());
    }
    Some(ChatDelta { content, reasoning })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_stream() {
        let mut d = SseDecoder::new();
        d.feed("data: {\"a\":1}\n\ndata: {\"b\":2}\n\ndata: [DONE]\n\n");
        assert_eq!(d.next_event(), Some(SseEvent::Data("{\"a\":1}".into())));
        assert_eq!(d.next_event(), Some(SseEvent::Data("{\"b\":2}".into())));
        assert_eq!(d.next_event(), Some(SseEvent::Done));
        assert_eq!(d.next_event(), None);
    }

    #[test]
    fn handles_split_chunks() {
        let mut d = SseDecoder::new();
        d.feed("data: {\"x\":");
        assert_eq!(d.next_event(), None);
        d.feed("1}\n\n");
        assert_eq!(d.next_event(), Some(SseEvent::Data("{\"x\":1}".into())));
    }

    #[test]
    fn multi_line_data_and_comments() {
        let mut d = SseDecoder::new();
        d.feed(": keepalive\ndata: part1\ndata: part2\n\ndata: [DONE]\n\n");
        assert_eq!(d.next_event(), Some(SseEvent::Data("part1\npart2".into())));
        assert_eq!(d.next_event(), Some(SseEvent::Done));
    }

    #[test]
    fn chat_delta_fields() {
        let d = parse_chat_chunk("{\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}").unwrap();
        assert_eq!(d.content.as_deref(), Some("hi"));
        let r = parse_chat_chunk(
            "{\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}",
        )
        .unwrap();
        assert_eq!(r.reasoning.as_deref(), Some("think"));
        assert!(parse_chat_chunk("{\"choices\":[{\"delta\":{}}]}").is_some());
        assert!(parse_chat_chunk("not json").is_none());
    }
}
