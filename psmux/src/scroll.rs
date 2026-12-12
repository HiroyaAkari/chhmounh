//! Bounded scrollback: a byte string capped at `cap` bytes; when exceeded the
//! front is dropped up to a newline boundary (never mid-UTF-8). This is the
//! "capture-pane" history the bridge polls.

pub struct Scrollback {
    buf: String,
    cap: usize,
    dropped: u64,
}

impl Scrollback {
    pub fn new(cap: usize) -> Scrollback {
        Scrollback { buf: String::new(), cap, dropped: 0 }
    }

    pub fn push_str(&mut self, chunk: &str) {
        self.buf.push_str(chunk);
        if self.buf.len() > self.cap {
            let keep = self.cap / 2;
            let cut = self.buf.len() - keep;
            // Advance to the next newline after `cut`, then one past it.
            let mut boundary = cut;
            while boundary < self.buf.len() && self.buf.as_bytes()[boundary] != b'\n' {
                boundary += 1;
            }
            if boundary < self.buf.len() {
                boundary += 1;
            }
            // Avoid slicing mid-UTF-8: walk forward on continuation bytes.
            while boundary < self.buf.len() && (self.buf.as_bytes()[boundary] & 0xC0) == 0x80 {
                boundary += 1;
            }
            let dropped = self.buf.drain(..boundary).count();
            self.dropped += dropped as u64;
        }
    }

    pub fn text(&self) -> &str {
        &self.buf
    }

    pub fn bytes(&self) -> usize {
        self.buf.len()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_on_newline_boundaries() {
        let mut s = Scrollback::new(1024);
        for i in 0..200 {
            s.push_str(&format!("line {} aaaaaaaaaaaaaaaaaaaaaaaaaa\n", i));
        }
        assert!(s.bytes() <= 1024);
        assert!(s.dropped() > 0);
        assert!(s.text().ends_with("line 199 aaaaaaaaaaaaaaaaaaaaaaaaaa\n"));
        assert!(s.text().starts_with("line ")); // never mid-utf8/newline
    }

    #[test]
    fn keeps_small_buffers_verbatim() {
        let mut s = Scrollback::new(1024);
        s.push_str("hello\n");
        assert_eq!(s.text(), "hello\n");
        assert_eq!(s.dropped(), 0);
    }

    #[test]
    fn utf8_never_sliced_mid_char() {
        let mut s = Scrollback::new(600);
        let unit = "ភ្នំ✨data✨line\n"; // khmer + emoji, multi-byte
        for _ in 0..200 {
            s.push_str(unit);
        }
        assert!(s.bytes() <= 600);
        let t = s.text();
        assert!(t.ends_with("line\n"));
        assert!(t.is_char_boundary(t.len()));
    }
}
