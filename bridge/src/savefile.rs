//! Whole-file saver — Rust port of savefile.py with identical security checks,
//! write order (temp -> sha verify -> backup rename -> replace -> verify again),
//! allow-list behavior, audit log and error strings, plus --selftest coverage.

use chrono::Local;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

pub const MAX_BYTES: usize = 20 * 1024 * 1024;
const DEFAULT_SITES: [&str; 4] = ["zai", "mistral", "qwen", "deepseek"];

pub fn home() -> PathBuf {
    // Same lookup as Python's os.path.expanduser("~").
    std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/root"))
}

pub fn default_root() -> PathBuf {
    home().join(".chhmounh").join("files")
}

pub fn default_log() -> PathBuf {
    home().join(".chhmounh").join("saves.log")
}

fn cfg_path() -> PathBuf {
    home().join(".chhmounh").join("save-sites.json")
}

/// mtime-keyed cache of the optional site allow-list override (save-sites.json).
static SITES_CACHE: LazyLock<Mutex<(Option<i128>, Vec<String>)>> =
    LazyLock::new(|| Mutex::new((None, DEFAULT_SITES.iter().map(|s| s.to_string()).collect())));

static SITE_NAME_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z0-9_-]{1,30}$").unwrap());

fn sites() -> Vec<String> {
    let mut cache = SITES_CACHE.lock().unwrap();
    let mtime = fs::metadata(cfg_path())
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128);
    match mtime {
        None => {
            cache.0 = None;
            DEFAULT_SITES.iter().map(|s| s.to_string()).collect()
        }
        Some(m) => {
            if cache.0 == Some(m) {
                return cache.1.clone();
            }
            let parsed = fs::read_to_string(cfg_path())
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| {
                    let list = v.as_array()?;
                    if list.is_empty() {
                        return None;
                    }
                    let names: Vec<String> = list
                        .iter()
                        .map(|x| x.as_str().map(|s| s.to_string()))
                        .collect::<Option<Vec<_>>>()?;
                    if names.iter().all(|n| SITE_NAME_RE.is_match(n)) {
                        Some(names)
                    } else {
                        None
                    }
                });
            let list = parsed.unwrap_or_else(|| DEFAULT_SITES.iter().map(|s| s.to_string()).collect());
            cache.0 = Some(m);
            cache.1 = list.clone();
            list
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{:02x}", b));
    }
    hex
}

/// Split a relative path into safe parts — identical rules to savefile._parts.
fn parts(path: &str) -> Result<Vec<String>, String> {
    if path.is_empty() || path.len() > 200 {
        return Err("bad path".to_string());
    }
    let first = path.chars().next().unwrap();
    if first == '/' || first == '~' || path.contains('\\') || path.chars().any(|c| {
        let n = c as u32;
        n < 32 || n == 127
    }) {
        return Err("bad path chars".to_string());
    }
    let out: Vec<String> = path.split('/').map(|s| s.to_string()).collect();
    for p in &out {
        if p.is_empty() || p == "." || p == ".." || p.chars().count() > 100 {
            return Err(format!("bad path part: '{}'", p));
        }
    }
    Ok(out)
}

/// Create site and subfolders one level at a time, refusing symlinks.
fn build_dir(root: &Path, site: &str, parts: &[String]) -> Result<PathBuf, String> {
    if !sites().iter().any(|s| s == site) {
        return Err("site not allowed".to_string());
    }
    let mut cur = root.to_path_buf();
    fs::create_dir_all(&cur).map_err(|e| e.to_string())?;
    let mut chain: Vec<&str> = vec![site];
    chain.extend(parts[..parts.len().saturating_sub(1)].iter().map(|s| s.as_str()));
    for p in chain {
        cur = cur.join(p);
        match fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err("symlink in path".to_string());
                }
                if !cur.is_dir() {
                    return Err(format!("not a directory: {}", p));
                }
            }
            Err(_) => {
                fs::create_dir(&cur).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(cur)
}

fn bakname(dst: &Path) -> PathBuf {
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut b = dst.with_file_name(format!(
        "{}.bak-{}",
        dst.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        stamp
    ));
    let mut n = 1;
    while b.exists() {
        b = dst.with_file_name(format!(
            "{}.bak-{}-{}",
            dst.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
            stamp, n
        ));
        n += 1;
    }
    b
}

/// Best-effort audit line. A log failure never fails a save.
fn audit(line: &str, log: &Path) {
    if let Some(dir) = log.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{} {}", Local::now().format("%Y-%m-%dT%H:%M:%S"), line);
    }
}

pub struct SaveOutcome {
    pub status: &'static str,
    pub rel_path: String,
    pub bytes: usize,
    pub sha256: String,
    pub backup: Option<String>,
}

/// Save one whole file from raw bytes. Returns a SaveOutcome or an error
/// string matching savefile.py's ValueError messages. `root`/`log` are
/// injectable for tests. Validation order matches Python: size -> sha ->
/// path parts -> site allow-list.
pub fn save_bytes(
    site: Option<&str>,
    path: Option<&str>,
    data: &[u8],
    sha: Option<&str>,
    root: &Path,
    log: &Path,
) -> Result<SaveOutcome, String> {
    let path = match path {
        Some(p) => p,
        None => return Err("bad path".to_string()),
    };
    if data.len() > MAX_BYTES {
        return Err(format!("file too big: {} bytes", data.len()));
    }
    let want = sha256_hex(data);
    if let Some(given) = sha {
        if given != want {
            return Err("sha mismatch in transport".to_string());
        }
    }
    let path_parts = parts(path)?;
    // os.path.realpath(root): resolve if it exists, otherwise normalize literally.
    let root_real = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let dir = build_dir(&root_real, site.unwrap_or(""), &path_parts)?;
    let dst = dir.join(&path_parts[path_parts.len() - 1]);
    if fs::symlink_metadata(&dst)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err("target is a symlink".to_string());
    }
    let mut status = "saved";
    let mut backup: Option<PathBuf> = None;
    if dst.exists() {
        if !dst.is_file() {
            return Err("target is not a file".to_string());
        }
        let existing = fs::read(&dst).map_err(|e| e.to_string())?;
        if sha256_hex(&existing) == want {
            status = "unchanged";
        }
    }
    if status == "saved" {
        let tmp = dst.with_file_name(format!(
            "{}.tmp-{}-{}",
            dst.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let write_result = (|| -> Result<(), String> {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&tmp)
                .map_err(|e| e.to_string())?;
            f.write_all(data).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?; // fsync
            drop(f);
            let back = fs::read(&tmp).map_err(|e| e.to_string())?;
            if sha256_hex(&back) != want {
                return Err("temp verify failed".to_string());
            }
            if dst.exists() {
                let b = bakname(&dst);
                fs::rename(&dst, &b).map_err(|e| e.to_string())?;
                backup = Some(b);
            }
            fs::rename(&tmp, &dst).map_err(|e| e.to_string())?; // os.replace
            let final_data = fs::read(&dst).map_err(|e| e.to_string())?;
            if sha256_hex(&final_data) != want {
                return Err("final verify failed".to_string());
            }
            Ok(())
        })();
        let _ = fs::remove_file(&tmp); // finally: unlink tmp if still present
        write_result?;
    }
    let rel = format!("{}/{}", site.unwrap_or(""), path);
    let backup_suffix = match &backup {
        Some(b) => format!(
            " backup={}",
            b.file_name().and_then(|s| s.to_str()).unwrap_or("")
        ),
        None => String::new(),
    };
    audit(
        &format!(
            "{} {} {}B sha256={}{}",
            status, rel, data.len(), want, backup_suffix
        ),
        log,
    );
    Ok(SaveOutcome {
        status,
        rel_path: rel,
        bytes: data.len(),
        sha256: want,
        backup: backup.map(|b| {
            b.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string()
        }),
    })
}

/// Save one whole file from text content — the historical text path (used by
/// the extension's @@FILE offers). Validation order matches Python:
/// content type -> size -> sha -> path parts -> site allow-list.
pub fn save(
    site: Option<&str>,
    path: Option<&str>,
    content: Option<&str>,
    sha: Option<&str>,
    root: &Path,
    log: &Path,
) -> Result<SaveOutcome, String> {
    let content = match content {
        Some(c) => c,
        None => return Err("content must be text".to_string()),
    };
    save_bytes(site, path, content.as_bytes(), sha, root, log)
}

/// v1.6: host entry point for image frames (`type:"snap"`). `content` is
/// base64 (bare, or a `data:` URL); the same site/path/sha/size checks apply
/// to the decoded bytes, so a snap can never bypass the savefile security
/// model. The extension never sends this type today; it exists so photo
/// transport works end-to-end from any hub/CLI client without a Rust change
/// later.
pub fn handle_image(message: &Value, root: &Path, log: &Path) -> Value {
    let mid = message.get("id").cloned().unwrap_or(Value::Null);
    let site = message.get("site").and_then(|v| v.as_str());
    let path = message.get("path").and_then(|v| v.as_str());
    let raw = message.get("content").and_then(|v| v.as_str());
    let sha = message.get("sha256").and_then(|v| v.as_str());
    let message_mime = message.get("mime").and_then(|v| v.as_str()).unwrap_or("");
    let result = match raw {
        None => Err("content must be base64 text".to_string()),
        Some(raw) => decode_image_payload(raw)
            .map(|(data, url_mime)| (data, url_mime.unwrap_or_else(|| message_mime.to_string())))
            .and_then(|(data, mime)| save_bytes(site, path, &data, sha, root, log).map(|out| (out, mime))),
    };
    match result {
        Ok((out, mime)) => {
            let mut m = Map::new();
            m.insert("type".into(), json!("snap-ok"));
            m.insert("id".into(), mid);
            m.insert("status".into(), json!(out.status));
            m.insert("path".into(), json!(out.rel_path));
            m.insert("bytes".into(), json!(out.bytes));
            m.insert("sha256".into(), json!(out.sha256));
            m.insert("backup".into(), out.backup.map(Value::String).unwrap_or(Value::Null));
            if !mime.is_empty() {
                m.insert("mime".into(), json!(mime));
            }
            Value::Object(m)
        }
        Err(e) => {
            audit(
                &format!(
                    "REFUSED-SNAP {}/{} {}",
                    site.unwrap_or("None"),
                    path.unwrap_or("None"),
                    e
                ),
                log,
            );
            json!({"type": "snap-error", "id": mid, "error": e})
        }
    }
}

/// Accepts bare base64 or a `data:<mime>;base64,<payload>` URL. Returns the
/// decoded bytes plus the mime carried by the data URL (if any).
fn decode_image_payload(raw: &str) -> Result<(Vec<u8>, Option<String>), String> {
    if let Some(rest) = raw.strip_prefix("data:") {
        let idx = rest.find(";base64,").ok_or("content must be base64 text")?;
        let mime = Some(rest[..idx].to_string());
        let payload = &rest[idx + ";base64,".len()..];
        let data = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload)
            .map_err(|_| "invalid base64 in content".to_string())?;
        Ok((data, mime))
    } else {
        let data = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, raw)
            .map_err(|_| "invalid base64 in content".to_string())?;
        Ok((data, None))
    }
}

/// Host entry point: one save frame in, one reply frame out.
pub fn handle(message: &Value, root: &Path, log: &Path) -> Value {
    let mid = message.get("id").cloned().unwrap_or(Value::Null);
    let site = message.get("site").and_then(|v| v.as_str());
    let path = message.get("path").and_then(|v| v.as_str());
    let content = message.get("content").and_then(|v| v.as_str());
    let sha = message.get("sha256").and_then(|v| v.as_str());
    // Python wraps save() in try/except Exception: any rejection becomes save-error.
    let result = save(site, path, content, sha, root, log);
    match result {
        Ok(out) => {
            let mut m = Map::new();
            m.insert("status".into(), json!(out.status));
            m.insert("path".into(), json!(out.rel_path));
            m.insert("bytes".into(), json!(out.bytes));
            m.insert("sha256".into(), json!(out.sha256));
            m.insert("backup".into(), out.backup.map(Value::String).unwrap_or(Value::Null));
            m.insert("type".into(), json!("saved"));
            m.insert("id".into(), mid);
            Value::Object(m)
        }
        Err(e) => {
            audit(
                &format!(
                    "REFUSED {}/{} {}",
                    site.unwrap_or("None"),
                    path.unwrap_or("None"),
                    e
                ),
                log,
            );
            json!({"type": "save-error", "id": mid, "error": e})
        }
    }
}

/// Port of `savefile --selftest`: runs every check in a temp folder, touching
/// nothing real. Prints PASS/FAIL lines and returns the failure count.
pub fn selftest() -> i32 {
    let t = std::env::temp_dir().join(format!("savefile-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()));
    let root = t.join("spec");
    let log = t.join("log.txt");
    fs::create_dir_all(&root).unwrap();
    let mut failures: Vec<String> = Vec::new();

    macro_rules! check {
        ($name:expr, $cond:expr) => {
            if $cond {
                println!("PASS {}", $name);
            } else {
                println!("FAIL {}", $name);
                failures.push($name.to_string());
            }
        };
    }
    macro_rules! refused {
        ($site:expr, $path:expr, $content:expr) => {
            save($site, $path, $content, None, &root, &log).is_err()
        };
    }
    macro_rules! rd {
        ($($p:expr),*) => {{
            let mut p = root.clone();
            $(p = p.join($p);)*
            fs::read(&p).unwrap()
        }};
    }

    let r = save(Some("zai"), Some("a.py"), Some("print(1)\n"), None, &root, &log).unwrap();
    check!("save new", r.status == "saved" && rd!("zai", "a.py") == b"print(1)\n");

    save(Some("mistral"), Some("sub/dir/b.txt"), Some("caf\u{e9}\n"), None, &root, &log).unwrap();
    check!("subdir and utf8", rd!("mistral", "sub", "dir", "b.txt") == "caf\u{e9}\n".as_bytes());

    let r = save(Some("zai"), Some("a.py"), Some("print(1)\n"), None, &root, &log).unwrap();
    let zai_count = fs::read_dir(root.join("zai")).unwrap().count();
    check!("same sha unchanged", r.status == "unchanged" && r.backup.is_none() && zai_count == 1);

    let r = save(Some("zai"), Some("a.py"), Some("print(2)\n"), Some(&sha256_hex(b"print(2)\n")), &root, &log).unwrap();
    check!("overwrite keeps backup",
        r.backup.is_some()
            && rd!("zai", r.backup.as_ref().unwrap()) == b"print(1)\n"
            && rd!("zai", "a.py") == b"print(2)\n");

    let cases: Vec<(&str, Option<&str>, Option<&str>, Option<&str>)> = vec![
        ("dotdot", Some("zai"), Some("../x"), Some("x")),
        ("deep dotdot", Some("zai"), Some("a/../../x"), Some("x")),
        ("absolute", Some("zai"), Some("/etc/x"), Some("x")),
        ("tilde", Some("zai"), Some("~/x"), Some("x")),
        ("backslash", Some("zai"), Some("a\\b"), Some("x")),
        ("empty", Some("zai"), Some(""), Some("x")),
        ("double slash", Some("zai"), Some("a//b"), Some("x")),
        ("nul", Some("zai"), Some("a\u{0}b"), Some("x")),
        ("other site", Some("kimi"), Some("x"), Some("x")),
        ("site traversal", Some("../zai"), Some("x"), Some("x")),
        ("site none", None, Some("x"), Some("x")),
    ];
    for (name, site, path, content) in cases {
        check!(format!("refuse {}", name), refused!(site, path, content));
    }
    check!("refuse sha mismatch",
        save(Some("zai"), Some("c.txt"), Some("x"), Some(&"0".repeat(64)), &root, &log).is_err()
            && !root.join("zai").join("c.txt").exists());

    // Non-string content: Python passes b"x" directly and gets "content must be
    // text". From JSON, a missing/null content reaches save() as None.
    check!("refuse content bytes", refused!(Some("zai"), Some("x"), None));

    // too big: shrink via a small content over an injected limit is not possible
    // here without touching MAX_BYTES; replicate by checking the error path with
    // a 20 MiB + 1 content.
    let big = "x".repeat(MAX_BYTES + 1);
    check!("refuse too big", refused!(Some("zai"), Some("big.txt"), Some(big.as_str())));

    let victim = t.join("victim.txt");
    fs::write(&victim, "safe").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&t, root.join("zai").join("lnkdir")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("zai").join("lnkfile.txt")).unwrap();
    }
    check!("refuse symlink dir", refused!(Some("zai"), Some("lnkdir/pwn.txt"), Some("x"))
        && !t.join("pwn.txt").exists());
    check!("refuse symlink file", refused!(Some("zai"), Some("lnkfile.txt"), Some("pwn"))
        && fs::read_to_string(&victim).unwrap() == "safe");
    check!("no cross folder", !root.join("zai").join("sub").exists());

    let h = handle(&json!({"type": "save", "id": "7", "site": "mistral", "path": "h.txt", "content": "hi"}), &root, &log);
    check!("handle saved", h["type"] == "saved" && h["id"] == "7" && h["bytes"] == 2);
    let h = handle(&json!({"type": "save", "id": "8", "site": "gemini", "path": "h.txt", "content": "hi"}), &root, &log);
    check!("handle error", h["type"] == "save-error" && h["id"] == "8");

    // v1.6: snap frames (base64 images through the same security model).
    let png_bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    let h = handle_image(&json!({"type":"snap","id":"s1","site":"deepseek","path":"shots/one.png","mime":"image/png","content":b64}), &root, &log);
    check!("snap saved",
        h["type"] == "snap-ok" && h["bytes"] == png_bytes.len()
            && rd!("deepseek", "shots", "one.png") == png_bytes.as_slice());
    let h = handle_image(&json!({"type":"snap","id":"s2","site":"deepseek","path":"shots/two.png","content":format!("data:image/png;base64,{}", b64)}), &root, &log);
    check!("snap data-url",
        h["type"] == "snap-ok" && h["mime"] == "image/png"
            && rd!("deepseek", "shots", "two.png") == png_bytes.as_slice());
    let h = handle_image(&json!({"type":"snap","id":"s3","site":"deepseek","path":"shots/x.png","content":"!!!not-base64!!!"}), &root, &log);
    check!("snap bad b64", h["type"] == "snap-error");
    let h = handle_image(&json!({"type":"snap","id":"s4","site":"deepseek","path":"../x.png","content":b64}), &root, &log);
    check!("snap traversal refused", h["type"] == "snap-error");
    let h = handle_image(&json!({"type":"snap","id":"s5","site":"badsite","path":"x.png","content":b64}), &root, &log);
    check!("snap site refused", h["type"] == "snap-error");
    check!("snap binary roundtrip", rd!("deepseek", "shots", "one.png") != b"text".as_slice());

    let no_temp = fs::read_dir(&root).unwrap().all(|e| match e {
        Err(_) => true,
        Ok(e) => !e.file_name().to_string_lossy().contains(".tmp-"),
    });
    check!("no temp leftovers", no_temp);
    let log_lines = fs::read_to_string(&log).unwrap().lines().count();
    check!("log lines", log_lines >= 5);

    let _ = fs::remove_dir_all(&t);
    if failures.is_empty() {
        println!("SELFTEST ok");
        0
    } else {
        println!("SELFTEST FAIL {}", failures.len());
        1
    }
}

/// Test/benchmark hook: the historical three-pass redact pipeline.
pub fn selftest_oracle_redact(text: &str) -> String {
    crate::redact::redact_three_pass(text)
}
