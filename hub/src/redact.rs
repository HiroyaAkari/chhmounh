//! Capture redaction for hub memory (memd). Applied when a to:"hub" message
//! lands in the buffer, so stored chat chunks never carry session keys,
//! bearer tokens, private keys or long hex blobs. Same spirit as the bridge
//! host's redaction layer and memcap.js's first pass.

use regex::Regex;
use std::sync::OnceLock;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("hub redact regex")
}

fn patterns() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        vec![
            re(r#"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----"#),
            re(r#"(?i)authorization:\s*bearer\s+\S+"#),
            re(r#"(?i)\b(password|passwd|secret|token|api[-_]?key|access[-_]?key|auth[-_]?token)\b(\s*[=:]\s*)\S+"#),
            re(r#"(?i)\bkey\s*=\s*[^\s]+"#),
            re(r#"\b[0-9a-f]{32,}\b"#),
        ]
    })
}

pub fn redact_text(text: &str) -> String {
    let mut s = String::from(text);
    let pats = patterns();
    s = pats[0].replace_all(&s, "[REDACTED PRIVATE KEY]").into_owned();
    s = pats[1].replace_all(&s, "authorization: bearer [REDACTED]").into_owned();
    s = pats[2].replace_all(&s, "$1$2[REDACTED]").into_owned();
    s = pats[3].replace_all(&s, "key=[REDACTED]").into_owned();
    s = pats[4].replace_all(&s, "[REDACTED]").into_owned();
    s
}

/// Control characters (except tab/newline/CR) are rejected from capture.
pub fn has_control_chars(text: &str) -> bool {
    text.chars().any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_keys_tokens_and_hex() {
        let out = redact_text("run @@RUN key=abc123 id=4");
        assert!(out.contains("key=[REDACTED]"), "{}", out);
        assert!(!out.contains("abc123"));
        let out = redact_text("password: hunter2");
        assert!(out.contains("[REDACTED]") && !out.contains("hunter2"));
        let out = redact_text("id deadbeefdeadbeefdeadbeefdeadbeef here");
        assert!(!out.contains("deadbeef"));
        let out = redact_text("Authorization: Bearer sk-live-123");
        assert!(!out.contains("sk-live-123"));
        let out = redact_text("-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----");
        assert!(out.contains("[REDACTED PRIVATE KEY]"));
        let clean = redact_text("normal text stays");
        assert_eq!(clean, "normal text stays");
    }

    #[test]
    fn control_char_detection() {
        assert!(has_control_chars("bad \u{7} char"));
        assert!(!has_control_chars("fine \n text\tok\r"));
    }
}
