//! bbpage: paged-output store for big command output.
//! cap TAG [LIMIT] | get TAG OFFSET [LEN] | list | selftest

use crate::util::{atomic_write, char_boundary, env_dir, valid_tag};
use std::fs;

pub const DEFAULT_LIMIT: usize = 6000;
pub const DEFAULT_SLICE: usize = 6000;

fn page_dir() -> std::path::PathBuf {
    env_dir("BBPAGE_DIR", ".chhmounh/pages")
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("cap") => cap(&args[1..]),
        Some("get") => get(&args[1..]),
        Some("list") => list(),
        Some("selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: bb bbpage cap TAG [LIMIT] | get TAG OFFSET [LEN] | list | selftest  (env: BBPAGE_DIR)");
    std::process::exit(2);
}

/// Store `content` under `tag` and return the exact stdout cap() would print.
pub fn store(dir: &std::path::Path, tag: &str, content: &str, limit: usize) -> String {
    if !valid_tag(tag) {
        crate::util::die("bad tag: use 1-40 chars of A-Za-z0-9_-");
    }
    let path = dir.join(tag);
    atomic_write(&path, content).unwrap_or_else(|e| crate::util::die(&format!("write: {}", e)));
    let bytes = content.as_bytes();
    if bytes.len() <= limit {
        return content.to_string();
    }
    let cut = char_boundary(bytes, limit);
    format!(
        "{}TRUNCATED showing bytes 0-{} of {}, full output saved, fetch the rest with: bb bbpage get {} {}\n",
        String::from_utf8_lossy(&bytes[..cut]),
        cut,
        bytes.len(),
        tag,
        cut
    )
}

/// Load `offset..offset+len` and return the exact stdout get() would print.
pub fn load(dir: &std::path::Path, tag: &str, offset: usize, len: usize) -> Option<String> {
    let content = fs::read(dir.join(tag)).ok()?;
    let total = content.len();
    let start = offset.min(total);
    let end = (start + len).min(total);
    let cut_start = char_boundary(&content, start);
    let cut_end = char_boundary(&content, end);
    let body = String::from_utf8_lossy(&content[cut_start..cut_end]).to_string();
    let tail = if cut_end >= total {
        "END OF FILE".to_string()
    } else {
        format!("END OF SLICE next offset {}", cut_end)
    };
    Some(format!("bytes {}-{} of {}\n{}{}\n", start, cut_end, total, body, tail))
}

fn cap(args: &[String]) {
    let tag = args.first().cloned().unwrap_or_else(|| usage());
    let limit: usize = args.get(1).map(|v| v.parse().unwrap_or(DEFAULT_LIMIT)).unwrap_or(DEFAULT_LIMIT);
    let mut content = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut content).unwrap_or_else(|e| crate::util::die(&format!("stdin: {}", e)));
    print!("{}", store(&page_dir(), &tag, &content, limit));
}

fn get(args: &[String]) {
    let tag = args.first().cloned().unwrap_or_else(|| usage());
    let offset: usize = args.get(1).map(|v| v.parse().unwrap_or(0)).unwrap_or(0);
    let len: usize = args.get(2).map(|v| v.parse().unwrap_or(DEFAULT_SLICE)).unwrap_or(DEFAULT_SLICE);
    match load(&page_dir(), &tag, offset, len) {
        Some(out) => print!("{}", out),
        None => crate::util::die("no such tag"),
    }
}

fn list() {
    let dir = page_dir();
    if !dir.exists() {
        return;
    }
    let mut names: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
    names.sort_by_key(|e| e.file_name());
    for e in names {
        if let Ok(md) = e.metadata() {
            if md.is_file() {
                println!("{}\t{}", e.file_name().to_string_lossy(), md.len());
            }
        }
    }
}

fn selftest() {
    let dir = tempfile::tempdir().expect("tmp").into_path();
    let big = "x".repeat(DEFAULT_LIMIT + 100);
    let out = store(&dir, "t1", &big, DEFAULT_LIMIT);
    assert!(out.contains("TRUNCATED showing bytes 0-6000 of 6100"), "{}", out);
    assert!(out.contains("bb bbpage get t1 6000"), "{}", out);
    let small = store(&dir, "t2", "hello", DEFAULT_LIMIT);
    assert_eq!(small, "hello");
    let slice = load(&dir, "t1", 6000, 6000).unwrap();
    assert!(slice.starts_with("bytes 6000-6100 of 6100"));
    assert!(slice.contains("END OF FILE"));
    let mid = load(&dir, "t1", 0, 50).unwrap();
    assert!(mid.contains("END OF SLICE next offset 50"));
    assert!(valid_tag("A-Z_09-ok"));
    assert!(!valid_tag("../evil"));
    assert!(!valid_tag(""));
    assert!(!valid_tag(&"a".repeat(41)));
    // UTF-8 boundary: cutting inside a multi-byte char must not panic.
    let uni = "é".repeat(5000); // 2 bytes each -> 10000 bytes
    let out = store(&dir, "t3", &uni, 5999);
    assert!(out.contains("TRUNCATED showing bytes 0-6000 of 10000"), "{}", out);
    println!("bbpage selftest ok");
}
