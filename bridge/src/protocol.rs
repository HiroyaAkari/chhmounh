//! Native Messaging frame protocol: 4-byte little-endian length prefix + UTF-8 JSON payload.
//! Mirrors bridge.py read_message/write_message, including the 64 MiB incoming cap.

use std::io::{Read, Write};

/// Same cap as bridge.py: MAX_FRAME = 64 * 1024 * 1024.
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum FrameError {
    /// Payload was shorter than its header promised (treated as EOF, like Python).
    Truncated,
    /// Frame larger than the negotiated cap.
    Oversized,
    /// Payload was not valid UTF-8 / not valid JSON.
    Invalid(String),
}

pub struct FrameWriter<W: Write> {
    inner: W,
    /// Reused serialization buffer (v1.6: no per-frame allocation).
    scratch: Vec<u8>,
    /// Reused frame buffer (header + payload).
    frame: Vec<u8>,
}

impl<W: Write> FrameWriter<W> {
    pub fn new(inner: W) -> Self {
        FrameWriter { inner, scratch: Vec::new(), frame: Vec::new() }
    }

    /// Serialize `value` and write one framed message; flushes before returning
    /// so Chrome sees the message immediately (mirrors write_message's flush).
    /// v1.6: both the serialization and the framed buffer are reused across
    /// calls, so steady-state writes make no heap allocations.
    pub fn write(&mut self, value: &serde_json::Value) -> std::io::Result<()> {
        self.scratch.clear();
        serde_json::to_writer(&mut self.scratch, value).expect("json serialization cannot fail");
        self.frame.clear();
        self.frame.reserve(4 + self.scratch.len());
        self.frame.extend_from_slice(&(self.scratch.len() as u32).to_le_bytes());
        self.frame.extend_from_slice(&self.scratch);
        self.inner.write_all(&self.frame)?;
        self.inner.flush()
    }
}

/// Read one framed message from `reader`. Returns Ok(None) on clean EOF,
/// Err(FrameError::Oversized) on oversized headers, Err otherwise.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            // Python: `header = stream.read(4); if not header or len(header) != 4: return None`
            // A zero-byte read is a clean close; a partial header is also treated as EOF.
            return Ok(None);
        }
        Err(e) => return Err(FrameError::Invalid(e.to_string())),
    }
    let size = u32::from_le_bytes(header) as usize;
    if size > MAX_FRAME {
        return Err(FrameError::Oversized);
    }
    let mut payload = vec![0u8; size];
    match reader.read_exact(&mut payload) {
        Ok(()) => {}
        Err(_) => return Err(FrameError::Truncated),
    }
    Ok(Some(payload))
}

/// Parse a payload into JSON. Empty payloads are rejected like Python's json.loads.
pub fn parse_payload(payload: &[u8]) -> Result<serde_json::Value, FrameError> {
    serde_json::from_slice(payload)
        .map_err(|e| FrameError::Invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn framing_round_trip() {
        let payload = json!({"id": "t10", "type": "ping"});
        let mut buf = Vec::new();
        {
            let mut w = FrameWriter::new(&mut buf);
            w.write(&payload).unwrap();
        }
        // 4-byte little-endian header
        let expected_len = serde_json::to_vec(&payload).unwrap().len();
        assert_eq!(&buf[..4], &(expected_len as u32).to_le_bytes());
        let mut slice: &[u8] = &buf;
        let got = read_frame(&mut slice).unwrap().unwrap();
        assert_eq!(parse_payload(&got).unwrap(), payload);
        // stream must be fully consumed
        assert!(read_frame(&mut slice).unwrap().is_none());
    }

    #[test]
    fn oversized_frame_rejected() {
        let big = (MAX_FRAME as u32 + 1).to_le_bytes();
        let mut slice: &[u8] = &big;
        match read_frame(&mut slice) {
            Err(FrameError::Oversized) => {}
            other => panic!("expected Oversized, got {:?}", other.map(|o| o.map(|v| v.len()))),
        }
    }

    #[test]
    fn partial_frame_is_eof() {
        let mut slice: &[u8] = &[1, 2, 3];
        assert!(read_frame(&mut slice).unwrap().is_none());
    }
}
