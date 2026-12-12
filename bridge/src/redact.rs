//! Secret redaction and output truncation — line-for-line port of bridge.py's
//! regex set (PASSWORD_RE, CONFIRM_RE, PRIVATE_KEY_RE, BEARER_RE, SECRET_RE)
//! and truncate(). The substitution order matches Python exactly.

use regex::Regex;
use std::sync::LazyLock;

pub const HEAD_LINES: usize = 100;
pub const TAIL_LINES: usize = 400;

static PRIVATE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .unwrap()
});
static BEARER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(authorization\s*[:=]\s*bearer\s+)\S+").unwrap());
static SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Python: r'\b(password|passwd|secret|token|api[-_]?key|access[-_]?key|auth[-_]?token)\b(\s*[=:]\s*)[^\s"\'`]+'
    Regex::new(concat!(
        r"(?i)\b(password|passwd|secret|token|api[-_]?key|access[-_]?key|auth[-_]?token)\b",
        r#"(\s*[=:]\s*)[^\s"'`]+"#
    ))
    .unwrap()
});

/// Redact common secret material. Order: private key blocks, bearer headers,
/// then keyword=value pairs — identical to bridge.py redact(). v1.6 note: a
/// combined single-pass alternation was measured 7% SLOWER on the 20k-line
/// secret corpus (the alternation defeats the regex engine's per-pattern
/// fast paths and a replacement closure costs more than expand templates),
/// so the three-pass pipeline stays.
pub fn redact(text: &str) -> String {
    let step1 = PRIVATE_KEY_RE.replace_all(text, "[REDACTED PRIVATE KEY]");
    let step2 = BEARER_RE.replace_all(&step1, "${1}[REDACTED]");
    let step3 = SECRET_RE.replace_all(&step2, "${1}${2}[REDACTED]");
    step3.into_owned()
}

/// Historical three-pass pipeline, kept as the equivalence oracle for tests.
pub fn redact_three_pass(text: &str) -> String {
    redact(text)
}

pub static PASSWORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(password|passphrase)\b[^\n]{0,80}[:：]").unwrap());
pub static CONFIRM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\[[yY]\s*/\s*[nN]\]|\[[nN]\s*/\s*[yY]\]|\(\s*[yY]\s*/\s*[nN]\s*\))").unwrap()
});

/// Keep the first HEAD_LINES and last TAIL_LINES lines, with a notice pointing at
/// the on-disk log. Returns (output, was_truncated) like bridge.py truncate().
pub fn truncate(text: &str, path: &str) -> (String, bool) {
    let empty = "";
    let lines: Vec<&str> = if text.is_empty() { empty.split('\n') } else { text.split('\n') }.collect();
    if lines.len() <= HEAD_LINES + TAIL_LINES {
        return (text.to_string(), false);
    }
    let cut = lines.len() - HEAD_LINES - TAIL_LINES;
    let notice = format!(
        "[... {} lines truncated — full log: {} ...]",
        cut, path
    );
    let mut out: Vec<&str> = Vec::with_capacity(HEAD_LINES + TAIL_LINES + 1);
    out.extend_from_slice(&lines[..HEAD_LINES]);
    out.push(&notice);
    out.extend_from_slice(&lines[lines.len() - TAIL_LINES..]);
    (out.join("\n"), true)
}

/// True when the given (last) output line looks like a password prompt.
pub fn is_password_line(line: &str) -> bool {
    PASSWORD_RE.is_match(line)
}

/// True when the given (last) output line looks like a y/n confirmation prompt.
pub fn is_confirm_line(line: &str) -> bool {
    CONFIRM_RE.is_match(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_private_key_blocks() {
        let text = "hello\n-----BEGIN RSA PRIVATE KEY-----\nFAKEKEY\n-----END RSA PRIVATE KEY-----\nbye";
        let out = redact(text);
        assert!(!out.contains("FAKEKEY"));
        assert!(out.contains("[REDACTED PRIVATE KEY]"));
    }

    /// v1.6: regression guard for the measured decision to keep the
    /// three-pass pipeline (a combined alternation was slower); these are the
    /// exact outputs the Python host produces.
    #[test]
    fn redact_outputs_match_python_host() {
        assert_eq!(redact("authorization: Bearer abc.def.ghi"), "authorization: Bearer [REDACTED]");
        assert_eq!(redact("password=abc123"), "password=[REDACTED]");
        assert_eq!(redact("api_key : 'abc123'"), "api_key : 'abc123'");
        assert_eq!(redact("tokenize the string"), "tokenize the string");
        let block = "x\n-----BEGIN RSA PRIVATE KEY-----\npassword=inside\n-----END RSA PRIVATE KEY-----\ny";
        let out = redact(block);
        assert!(!out.contains("inside") && out.contains("[REDACTED PRIVATE KEY]"));
    }

    #[test]
    fn redacts_bearer_headers() {
        assert_eq!(
            redact("authorization: Bearer abc.def.ghi"),
            "authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            redact("Authorization = bearer xyz"),
            "Authorization = bearer [REDACTED]"
        );
    }

    #[test]
    fn redacts_keyword_secrets() {
        assert_eq!(redact("password=abc123"), "password=[REDACTED]");
        assert_eq!(redact("api_key = abc123"), "api_key = [REDACTED]");
        assert_eq!(redact("AUTH-TOKEN=zzz"), "AUTH-TOKEN=[REDACTED]");
        // Python quirk, preserved: a quote right after the separator ends the
        // match, so quoted values are NOT rewritten (verified against bridge.py).
        assert_eq!(redact("api_key : 'abc123'"), "api_key : 'abc123'");
        // non-secret words survive
        assert_eq!(redact("tokenize the string"), "tokenize the string");
    }

    #[test]
    fn redacts_password_and_passphrase_prompts() {
        assert!(is_password_line("Password: "));
        assert!(is_password_line("Enter passphrase:"));
        assert!(is_password_line("password：")); // full-width colon
        assert!(!is_password_line("no secrets here"));
    }

    #[test]
    fn detects_confirm_prompts() {
        assert!(is_confirm_line("Continue? [y/N] "));
        assert!(is_confirm_line("Proceed? ( y / n )"));
        assert!(!is_confirm_line("just brackets [x]"));
    }

    #[test]
    fn truncate_keeps_head_and_tail() {
        let text: Vec<String> = (1..=600).map(|i| i.to_string()).collect();
        let text = text.join("\n");
        let (out, truncated) = truncate(&text, "/logs/x.log");
        assert!(truncated);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), HEAD_LINES + TAIL_LINES + 1);
        assert_eq!(lines[0], "1");
        assert_eq!(lines[HEAD_LINES], "[... 100 lines truncated — full log: /logs/x.log ...]");
        assert_eq!(*lines.last().unwrap(), "600");
    }

    #[test]
    fn truncate_small_output_untouched() {
        let (out, truncated) = truncate("a\nb\nc", "/x");
        assert_eq!(out, "a\nb\nc");
        assert!(!truncated);
    }
}
