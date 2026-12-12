//! Minimal RFC 6455 WebSocket codec (server + client) over std TcpStream.
//! Supports text frames, fragmentation, ping/pong and close; frame size is
//! capped at MAX_FRAME. No TLS, no extensions — the hub is loopback-only.

use crate::b64::b64_encode;
use crate::sha1::sha1;
use crate::MAX_FRAME;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub fn accept_key(client_key: &str) -> String {
    b64_encode(&sha1(format!("{}{}", client_key, WS_GUID).as_bytes()))
}

fn xorshift_next(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn mask_key(state: &mut u64) -> [u8; 4] {
    let n = xorshift_next(state) as u32;
    n.to_be_bytes()
}

/// Encode one frame. `mask` must be true for client->server frames.
pub fn encode_frame(opcode: u8, data: &[u8], fin: bool, mask: bool, state: &mut u64) -> Vec<u8> {
    assert!(data.len() <= MAX_FRAME, "frame too large");
    let mut out = Vec::with_capacity(data.len() + 14);
    out.push((if fin { 0x80 } else { 0x00 }) | (opcode & 0x0f));
    let mask_bit = if mask { 0x80 } else { 0x00 };
    let len = data.len();
    if len < 126 {
        out.push(mask_bit | len as u8);
    } else if len <= 0xffff {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    if mask {
        let key = mask_key(state);
        out.extend_from_slice(&key);
        for (i, b) in data.iter().enumerate() {
            out.push(b ^ key[i % 4]);
        }
    } else {
        out.extend_from_slice(data);
    }
    out
}

pub fn write_frame<W: Write>(w: &mut W, opcode: u8, data: &[u8], fin: bool, mask: bool, state: &mut u64) -> io::Result<()> {
    w.write_all(&encode_frame(opcode, data, fin, mask, state))
}

pub fn write_text<W: Write>(w: &mut W, text: &str, mask: bool, state: &mut u64) -> io::Result<()> {
    write_frame(w, 0x1, text.as_bytes(), true, mask, state)
}

pub fn write_ping<W: Write>(w: &mut W, data: &[u8], mask: bool, state: &mut u64) -> io::Result<()> {
    write_frame(w, 0x9, data, true, mask, state)
}

pub fn write_pong<W: Write>(w: &mut W, data: &[u8], mask: bool, state: &mut u64) -> io::Result<()> {
    write_frame(w, 0xA, data, true, mask, state)
}

pub fn write_close<W: Write>(w: &mut W, code: u16, mask: bool, state: &mut u64) -> io::Result<()> {
    write_frame(w, 0x8, &code.to_be_bytes(), true, mask, state)
}

/// One decoded data message; control frames are consumed internally.
pub enum Incoming {
    Text(Vec<u8>),
    /// Peer sent a close frame (or the TCP stream ended cleanly).
    Closed,
}

/// Read a complete (possibly fragmented) text message. Auto-answers pings
/// through `w`. `peer_masks`: whether the peer must mask (true for
/// server-side reads of client frames). `self_masks`: whether OUR control
/// replies are masked (true on the client side of a connection).
pub fn read_message<R: Read, W: Write>(
    r: &mut BufReader<R>,
    w: &mut W,
    peer_masks: bool,
    self_masks: bool,
    state: &mut u64,
) -> io::Result<Incoming> {
    let mut assembled: Vec<u8> = Vec::new();
    loop {
        let (fin, opcode, payload) = match read_frame(r, peer_masks)? {
            Some(f) => f,
            None => return Ok(Incoming::Closed),
        };
        match opcode {
            0x1 | 0x2 => {
                assembled.extend_from_slice(&payload);
                if fin {
                    return Ok(Incoming::Text(assembled));
                }
            }
            0x0 => {
                assembled.extend_from_slice(&payload);
                if fin {
                    return Ok(Incoming::Text(assembled));
                }
            }
            0x8 => {
                let _ = write_close(w, 1000, self_masks, state);
                let _ = w.flush();
                return Ok(Incoming::Closed);
            }
            0x9 => {
                write_pong(w, &payload, self_masks, state)?;
                w.flush()?;
            }
            0xA => { /* unsolicited pong: ignore */ }
            _ => { /* unknown opcode: ignore */ }
        }
    }
}

/// Read one frame. Returns Ok(None) on stream EOF before a header.
fn read_frame<R: Read>(r: &mut BufReader<R>, peer_masks: bool) -> io::Result<Option<(bool, u8, Vec<u8>)>> {
    let mut head = [0u8; 2];
    match r.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0f;
    let masked = head[1] & 0x80 != 0;
    if peer_masks && !masked {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "client frame not masked"));
    }
    let len7 = (head[1] & 0x7f) as usize;
    let len = match len7 {
        126 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            u64::from_be_bytes(b) as usize
        }
        n => n,
    };
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "hub frame too large"));
    }
    let mut key = [0u8; 4];
    if masked {
        r.read_exact(&mut key)?;
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= key[i % 4];
        }
    }
    Ok(Some((fin, opcode, payload)))
}

/// Server-side handshake on a fresh TcpStream. Returns (rest-of-stream,
/// client key). Reads the HTTP request, answers 101.
pub fn server_handshake<S: Read + Write>(stream: &mut S) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    // Read until CRLFCRLF (requests are tiny).
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty handshake")),
            Ok(_) => {
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") || buf.ends_with(b"\n\n") {
                    break;
                }
                if buf.len() > 8192 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "hub handshake rejected"));
                }
            }
            Err(e) => return Err(e),
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut key = None;
    const KEY_HEADER: &str = "sec-websocket-key:";
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(idx) = lower.find(KEY_HEADER) {
            // slice the ORIGINAL line (base64 is case-sensitive)
            key = Some(line[idx + KEY_HEADER.len()..].trim().to_string());
        }
        if lower.starts_with("upgrade:") && !lower.contains("websocket") {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "hub handshake rejected"));
        }
    }
    let key = key.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "hub handshake rejected"))?;
    let accept = accept_key(&key);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()?;
    Ok(key)
}

/// Client-side handshake. `stream` must be freshly connected.
pub fn client_handshake<S: Read + Write>(stream: &mut S, port: u16, state: &mut u64) -> io::Result<()> {
    // 16 random bytes, base64: the mask RNG doubles as our entropy source.
    let mut raw = [0u8; 16];
    for b in raw.iter_mut() {
        *b = (xorshift_next(state) & 0xff) as u8;
    }
    let key = b64_encode(&raw);
    let request = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        port, key
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut status_ok = false;
    let mut accept_ok = false;
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with("HTTP/1.1 ") {
            status_ok = trimmed.starts_with("HTTP/1.1 101");
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(idx) = lower.find("sec-websocket-accept:") {
            // slice from the original line: base64 is case-sensitive
            accept_ok = accept_key(&key) == trimmed[idx + "sec-websocket-accept:".len()..].trim();
        }
    }
    let _ = reader;
    if !status_ok {
        return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "hub handshake rejected"));
    }
    if !accept_ok {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "hub handshake rejected"));
    }
    Ok(())
}

pub fn rng_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15);
    nanos ^ (std::process::id() as u64).rotate_left(32) | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip_unmasked() {
        let mut state = 12345u64;
        let data = b"hello hub".to_vec();
        let enc = encode_frame(0x1, &data, true, false, &mut state);
        let mut r = std::io::Cursor::new(enc);
        let mut reader = BufReader::new(&mut r);
        let mut sink = std::io::sink();
        match read_message(&mut reader, &mut sink, false, false, &mut state).unwrap() {
            Incoming::Text(t) => assert_eq!(t, data),
            Incoming::Closed => panic!("expected text"),
        }
    }

    #[test]
    fn frame_roundtrip_masked_large() {
        let mut state = 999u64;
        let data: Vec<u8> = (0..100_000).map(|i| (i % 251) as u8).collect();
        let enc = encode_frame(0x1, &data, true, true, &mut state);
        let mut r = std::io::Cursor::new(enc);
        let mut reader = BufReader::new(&mut r);
        let mut sink = std::io::sink();
        match read_message(&mut reader, &mut sink, true, false, &mut state).unwrap() {
            Incoming::Text(t) => assert_eq!(t, data),
            Incoming::Closed => panic!("expected text"),
        }
    }

    
    #[test]
    fn handshake_roundtrip_over_tcp() {
        use std::net::TcpListener;
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            server_handshake(&mut sock).unwrap()
        });
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut state = rng_seed();
        client_handshake(&mut stream, port, &mut state).unwrap();
        let server_key = t.join().unwrap();
        assert!(server_key.len() >= 16);
    }

    #[test]
    fn ping_is_answered_and_fragments_assemble() {
        let mut state = 7u64;
        let mut wire = Vec::new();
        wire.extend_from_slice(&encode_frame(0x1, b"frag-", false, false, &mut state));
        wire.extend_from_slice(&encode_frame(0x9, b"ping!", true, false, &mut state));
        wire.extend_from_slice(&encode_frame(0x0, b"ment", true, false, &mut state));
        let mut r = std::io::Cursor::new(wire);
        let mut reader = BufReader::new(&mut r);
        let mut replies = Vec::new();
        struct Sink<'a>(&'a mut Vec<u8>);
        impl<'a> Write for Sink<'a> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut s = Sink(&mut replies);
        match read_message(&mut reader, &mut s, false, false, &mut state).unwrap() {
            Incoming::Text(t) => assert_eq!(t, b"frag-ment".to_vec()),
            Incoming::Closed => panic!("expected text"),
        }
        // pong frame (opcode 0xA) present for the ping.
        assert!(replies.len() > 4 && replies[0] == 0x8a);
    }

    #[test]
    fn oversize_frame_rejected() {
        let mut state = 3u64;
        let mut enc = Vec::new();
        enc.push(0x81);
        enc.push(127);
        enc.extend_from_slice(&((MAX_FRAME as u64) + 1).to_be_bytes());
        let mut r = std::io::Cursor::new(enc);
        let mut reader = BufReader::new(&mut r);
        let mut sink = std::io::sink();
        assert!(read_message(&mut reader, &mut sink, false, false, &mut state).is_err());
    }
}
