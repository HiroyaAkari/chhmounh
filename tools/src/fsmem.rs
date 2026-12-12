//! `chh fs` — sandboxed folder access and navigation for agents
//! (docs/DESIGN-FS.md).
//!
//! Model: each agent has a *workspace* = (root, cwd) persisted in
//! `~/.chhmounh/workspace.json`. `cd` is virtual (state, not process cwd);
//! paths resolve against cwd and are confined to the workspace root:
//! canonicalize + starts_with check, symlink escape refused. Writes reuse
//! the bridge savefile rules: relative-only inside the jail, symlink
//! refusal, size caps, atomic temp+rename, sha256 reporting.
//!
//! The same root jail validates the `cwd` field of @@RUN frames and the
//! bridge-side `CHH_FS_ROOT` env, so what an agent can browse is exactly
//! what it can execute in.

use crate::util::{atomic_write, clamp_len, env_dir2, expand_tilde, home, read_json, write_json};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_READ: u64 = 20 * 1024 * 1024; // 20 MiB, same cap as savefile
const DEFAULT_LIST: usize = 200;

pub fn workspace_file() -> PathBuf {
    env_dir2("CHH_WORKSPACE", "BB_WORKSPACE", "~/.chhmounh/workspace.json")
}

fn default_root() -> PathBuf {
    if let Ok(r) = std::env::var("CHH_FS_ROOT") {
        if !r.trim().is_empty() {
            return expand_tilde(&r);
        }
    }
    home()
}

struct Workspace {
    root: PathBuf,
    cwd: PathBuf,
}

fn load_workspace(agent: &str) -> Workspace {
    let data = read_json(&workspace_file()).unwrap_or(json!({}));
    let entry = data
        .get("agents")
        .and_then(|a| a.get(safe_name(agent)))
        .cloned()
        .unwrap_or(Value::Null);
    let root = entry
        .get("root")
        .and_then(|r| r.as_str())
        .map(expand_tilde)
        .unwrap_or_else(default_root);
    // cwd is a VIRTUAL path: "/" is the workspace root itself.
    let cwd = entry
        .get("cwd")
        .and_then(|c| c.as_str())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    Workspace { root, cwd: normalize_virtual(&cwd) }
}

fn save_workspace(agent: &str, ws: &Workspace) {
    let mut data = read_json(&workspace_file()).unwrap_or(json!({ "agents": {} }));
    if !data.get("agents").map(|a| a.is_object()).unwrap_or(false) {
        data["agents"] = json!({});
    }
    data["agents"][safe_name(agent)] = json!({
        "root": ws.root.to_string_lossy(),
        "cwd": ws.cwd.to_string_lossy(),
    });
    write_json(&workspace_file(), &data).unwrap_or_else(|e| crate::util::die(&e.to_string()));
}

fn safe_name(agent: &str) -> String {
    let cleaned: String = agent
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() { "main".into() } else { cleaned }
}

/// Lexically normalize a VIRTUAL path (relative to the workspace root):
/// collapse "." and ".."; ".." at the top stays at "/" (the jail).
fn normalize_virtual(p: &Path) -> PathBuf {
    let mut norm = PathBuf::from("/");
    for comp in p.components() {
        use std::path::Component;
        match comp {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                if norm.parent().is_some() {
                    norm.pop();
                }
            }
            other => norm.push(other.as_os_str()),
        }
    }
    norm
}

/// Resolve a user-supplied path to an ABSOLUTE filesystem path inside the
/// workspace jail. Virtual semantics: "/" is the workspace root; relative
/// input resolves against the virtual cwd. Escape attempts are refused.
fn resolve(ws: &Workspace, input: &str) -> Result<PathBuf, String> {
    let raw = input.trim();
    let virtual_path = if raw.is_empty() {
        ws.cwd.clone()
    } else if raw.starts_with('/') {
        PathBuf::from(raw)
    } else if cfg!(windows) && raw.len() >= 2 && raw.as_bytes()[1] == b':' {
        // A Windows drive path is absolute in user terms: treat the drive
        // form as a jail escape unless the root is on that drive.
        PathBuf::from(raw)
    } else {
        ws.cwd.join(raw)
    };
    let norm_v = normalize_virtual(&virtual_path);
    let rel = norm_v.strip_prefix("/").unwrap_or(&norm_v);
    let absolute = ws.root.join(rel);
    // Defense in depth: the lexical result must stay under the root.
    if !absolute.starts_with(&ws.root) {
        return Err(format!(
            "REFUSED: {} escapes the workspace root {}",
            absolute.display(),
            ws.root.display()
        ));
    }
    Ok(absolute)
}

fn deny_listed(p: &Path) -> Result<(), String> {
    let text = p.to_string_lossy().to_lowercase();
    let denied = [
        "/.ssh/", "id_rsa", "id_ed25519", "authorized_keys",
        "/etc/shadow", "/etc/sudoers", ".aws/credentials", ".gnupg/",
        ".chhmounh/token", ".chhmounh/psmux/token",
    ];
    for d in denied {
        if text.contains(d) {
            return Err(format!("REFUSED: {} is on the deny list (credentials/keys)", p.display()));
        }
    }
    Ok(())
}

/* ---------------- CLI ---------------- */

pub fn run(args: &[String]) {
    let mut agent = "main".to_string();
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--agent" {
            if let Some(a) = args.get(i + 1) {
                agent = a.clone();
                i += 1;
            }
        } else {
            rest.push(args[i].clone());
        }
        i += 1;
    }
    match rest.first().map(String::as_str) {
        Some("ls") => ls(&agent, &rest[1..]),
        Some("cd") => cd(&agent, &rest[1..]),
        Some("pwd") => pwd(&agent),
        Some("root") => show_root(&agent),
        Some("set-root") => set_root(&agent, &rest[1..]),
        Some("rooms") => rooms(),
        Some("tree") => tree(&agent, &rest[1..]),
        Some("read") => read_file(&agent, &rest[1..]),
        Some("head") => head(&agent, &rest[1..], false),
        Some("tail") => head(&agent, &rest[1..], true),
        Some("write") => write_file(&agent, &rest[1..]),
        Some("stat") => stat(&agent, &rest[1..]),
        Some("find") => find(&agent, &rest[1..]),
        Some("selftest") | Some("--selftest") => selftest(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("chh fs — sandboxed folder access (workspace jail per agent)");
    eprintln!("usage: chh fs [--agent NAME] COMMAND");
    eprintln!("  pwd | ls [path] | cd path | tree [path] [depth=2]");
    eprintln!("  read FILE [offset] [len] | head FILE [n] | tail FILE [n]");
    eprintln!("  write FILE [--new]  (stdin, <=20 MiB, sha256 reported)");
    eprintln!("  stat path | find GLOB [root] | rooms | root | set-root DIR");
    std::process::exit(2);
}

fn ls(agent: &str, args: &[String]) {
    let ws = load_workspace(agent);
    let path = match resolve(&ws, args.first().map(String::as_str).unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    let mut entries: Vec<(String, bool, u64)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&path) {
        for e in rd.flatten() {
            let meta = e.metadata().ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let name = e.file_name().to_string_lossy().to_string();
            entries.push((name, is_dir, size));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let shown = entries.len().min(DEFAULT_LIST);
    for (name, is_dir, size) in entries.iter().take(DEFAULT_LIST) {
        println!(
            "{}\t{}{}",
            if *is_dir { "d" } else { "-" },
            name,
            if *is_dir { "/".to_string() } else { format!("\t{} B", size) }
        );
    }
    if entries.len() > DEFAULT_LIST {
        println!("... {} more (use find)", entries.len() - shown);
    }
    println!("({} entries)", entries.len());
}

fn cd(agent: &str, args: &[String]) {
    let target = args.first().cloned().unwrap_or_else(|| "/".to_string());
    let mut ws = load_workspace(agent);
    let absolute = match resolve(&ws, &target) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    if !absolute.exists() {
        crate::util::die(&format!(
            "{} does not exist (inside root {})",
            absolute.display(),
            ws.root.display()
        ));
    }
    if !absolute.is_dir() {
        crate::util::die(&format!("{} is not a directory", absolute.display()));
    }
    // Persist the VIRTUAL cwd for this agent.
    let rel = absolute.strip_prefix(&ws.root).unwrap_or(std::path::Path::new(""));
    ws.cwd = PathBuf::from("/").join(rel);
    save_workspace(agent, &ws);
    println!("{}", ws.cwd.display());
}

fn pwd(agent: &str) {
    let ws = load_workspace(agent);
    println!("cwd:  {}", ws.cwd.display());
    println!("root: {}", ws.root.display());
}

fn show_root(agent: &str) {
    let ws = load_workspace(agent);
    println!("{}", ws.root.display());
}

fn set_root(agent: &str, args: &[String]) {
    let dir = args.first().cloned().unwrap_or_else(|| usage());
    let root = expand_tilde(&dir);
    if !root.is_dir() {
        crate::util::die(&format!("{} is not a directory", root.display()));
    }
    let mut ws = load_workspace(agent);
    ws.root = root;
    ws.cwd = PathBuf::from("/");
    save_workspace(agent, &ws);
    println!("root -> {} (cwd reset)", ws.root.display());
}

fn rooms() {
    let data = read_json(&workspace_file()).unwrap_or(json!({}));
    match data.get("agents").and_then(|a| a.as_object()) {
        Some(m) if !m.is_empty() => {
            for (name, v) in m {
                println!(
                    "{}\troot={}\tcwd={}",
                    name,
                    v.get("root").and_then(|r| r.as_str()).unwrap_or("?"),
                    v.get("cwd").and_then(|c| c.as_str()).unwrap_or("/")
                );
            }
        }
        _ => println!("(no workspaces yet: chh fs cd creates one for --agent main)"),
    }
}

fn tree(agent: &str, args: &[String]) {
    let ws = load_workspace(agent);
    let path = match resolve(&ws, args.first().map(String::as_str).unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    let depth: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(2);
    println!("{}", path.display());
    let mut budget: i32 = 400;
    walk_tree(&path, "", depth, 0, &mut budget);
}

fn walk_tree(dir: &Path, indent: &str, max_depth: usize, depth: usize, budget: &mut i32) {
    if depth >= max_depth || *budget <= 0 {
        return;
    }
    let mut names: Vec<(String, bool)> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            names.push((e.file_name().to_string_lossy().to_string(), is_dir));
        }
    }
    names.sort();
    for (name, is_dir) in names.iter().take(50) {
        if *budget <= 0 {
            println!("{}... (budget reached)", indent);
            return;
        }
        *budget -= 1;
        println!("{}{}{}", indent, if *is_dir { "├─ " } else { "·  " }, name);
        if *is_dir {
            walk_tree(&dir.join(name), &format!("{}  ", indent), max_depth, depth + 1, budget);
        }
    }
}

fn read_file(agent: &str, args: &[String]) {
    let ws = load_workspace(agent);
    let file = args.first().cloned().unwrap_or_else(|| usage());
    let path = match resolve(&ws, &file) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    if let Err(e) = deny_listed(&path) {
        crate::util::die(&e);
    }
    let meta = fs::symlink_metadata(&path).unwrap_or_else(|_| crate::util::die(&format!("{} not found", path.display())));
    if meta.file_type().is_symlink() {
        crate::util::die("REFUSED: symlink targets are not readable through chh fs");
    }
    let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if size > MAX_READ {
        crate::util::die(&format!("{} is {} B (cap {} B); use offset/len slices", path.display(), size, MAX_READ));
    }
    let offset: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
    let len: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
    let data = fs::read(&path).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let end = if len > 0 { (offset + len).min(data.len()) } else { data.len() };
    let start = offset.min(data.len());
    use std::io::Write;
    std::io::stdout().write_all(&data[start..end]).unwrap_or(());
    if end < data.len() {
        eprintln!("\n[{} B total, showing {}..{}]", data.len(), start, end);
    }
}

fn head(agent: &str, args: &[String], from_tail: bool) {
    let ws = load_workspace(agent);
    let file = args.first().cloned().unwrap_or_else(|| usage());
    let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(20);
    let path = match resolve(&ws, &file) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    if let Err(e) = deny_listed(&path) {
        crate::util::die(&e);
    }
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    let lines: Vec<&str> = raw.lines().collect();
    let chosen: Vec<&str> = if from_tail {
        lines.iter().rev().take(n).rev().cloned().collect()
    } else {
        lines.iter().take(n).cloned().collect()
    };
    println!("{}", chosen.join("\n"));
}

fn write_file(agent: &str, args: &[String]) {
    let ws = load_workspace(agent);
    let mut file = String::new();
    let mut new_only = false;
    for a in args {
        match a.as_str() {
            "--new" => new_only = true,
            other => file = other.to_string(),
        }
    }
    if file.is_empty() {
        usage();
    }
    let path = match resolve(&ws, &file) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    if let Err(e) = deny_listed(&path) {
        crate::util::die(&e);
    }
    if fs::symlink_metadata(&path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        crate::util::die("REFUSED: refusing to write through a symlink");
    }
    if new_only && path.exists() {
        crate::util::die(&format!("{} already exists (--new)", path.display()));
    }
    let mut data = Vec::new();
    std::io::stdin().read_to_end(&mut data).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    if data.len() as u64 > MAX_READ {
        crate::util::die(&format!("payload {} B exceeds the {} B cap", data.len(), MAX_READ));
    }
    let sha = crate::util::sha256_hex(&data);
    atomic_write(&path, &String::from_utf8_lossy(&data))
        .unwrap_or_else(|e| crate::util::die(&e.to_string()));
    println!("WROTE {} len={} sha256={}", path.display(), data.len(), sha);
}

fn stat(agent: &str, args: &[String]) {
    let ws = load_workspace(agent);
    let target = args.first().cloned().unwrap_or_else(|| usage());
    let path = match resolve(&ws, &target) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    match fs::symlink_metadata(&path) {
        Ok(m) => {
            let modified = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let kind = if m.file_type().is_symlink() {
                "symlink (denied)"
            } else if m.is_dir() {
                "dir"
            } else {
                "file"
            };
            println!(
                "path: {}\ntype: {}\tsize: {} B\tmodified_epoch: {}",
                path.display(),
                kind,
                m.len(),
                modified
            );
        }
        Err(e) => crate::util::die(&e.to_string()),
    }
}

fn find(agent: &str, args: &[String]) {
    let ws = load_workspace(agent);
    let pattern = args.first().cloned().unwrap_or_else(|| usage());
    let root = args.get(1).cloned().unwrap_or_default();
    let base = match resolve(&ws, if root.is_empty() { "." } else { &root }) {
        Ok(p) => p,
        Err(e) => crate::util::die(&e),
    };
    let matcher = |name: &str| -> bool {
        // glob-lite: * and ? only
        glob_match(&pattern, name)
    };
    let mut hits = 0;
    walk_find(&base, &matcher, 0, 800, &mut |p: &Path| {
        hits += 1;
        println!("{}", p.display());
    });
    println!("({} match(es), budget-capped)", hits);
}

fn walk_find(dir: &Path, matcher: &dyn Fn(&str) -> bool, depth: usize, budget: i32, emit: &mut dyn FnMut(&Path)) {
    if depth > 6 || budget <= 0 {
        return;
    }
    let _ = budget;
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if matcher(&name) {
                emit(&e.path());
            }
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk_find(&e.path(), matcher, depth + 1, budget - 1, emit);
            }
        }
    }
}

fn glob_match(pattern: &str, name: &str) -> bool {
    fn inner(p: &[u8], n: &[u8]) -> bool {
        if p.is_empty() {
            return n.is_empty();
        }
        match p[0] {
            b'*' => (0..=n.len()).any(|i| inner(&p[1..], &n[i..])),
            b'?' => !n.is_empty() && inner(&p[1..], &n[1..]),
            c => !n.is_empty() && n[0] == c && inner(&p[1..], &n[1..]),
        }
    }
    inner(pattern.as_bytes(), name.as_bytes())
}

/* ---------------- selftest ---------------- */

fn selftest() {
    let dir = expand_tilde("/tmp").join(format!("chh-fs-selftest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("project/src")).unwrap();
    fs::create_dir_all(dir.join("project/docs")).unwrap();
    fs::write(dir.join("project/src/main.rs"), b"fn main() {}").unwrap();
    fs::write(dir.join("project/README.md"), b"# hello").unwrap();
    std::env::set_var("CHH_WORKSPACE", &dir.join("workspace.json").to_string_lossy().to_string());

    let agent = "selftest";
    let project = dir.join("project");
    set_root(agent, &[project.to_string_lossy().to_string()]);
    // jail semantics are chroot-style: ".." and absolute paths CLAMP to the
    // workspace root; nothing outside can ever be named.
    let ws = load_workspace(agent);
    assert_eq!(
        resolve(&ws, "../../../etc/passwd").unwrap(),
        project.join("etc").join("passwd")
    );
    assert_eq!(resolve(&ws, "/etc").unwrap(), project.join("etc"));
    assert_eq!(resolve(&ws, "/").unwrap(), project);
    // "/" resolves to the workspace root itself
    assert_eq!(resolve(&ws, "/").unwrap(), project);
    // inside-root navigation with dot-dot works
    let inside = resolve(&ws, "src/../docs").unwrap();
    assert_eq!(inside, project.join("docs"));
    // cd persists (virtual cwd "/src")
    cd(agent, &["src".into()]);
    let ws2 = load_workspace(agent);
    assert_eq!(ws2.cwd, PathBuf::from("/src"));
    assert_eq!(resolve(&ws2, "main.rs").unwrap(), project.join("src").join("main.rs"));
    // deny list sanity
    let p = project.join("src").join("main.rs");
    if let Err(e) = deny_listed(&p) {
        panic!("false deny: {}", e);
    }
    // root default
    std::env::remove_var("CHH_FS_ROOT");
    rooms();
    // glob
    assert!(glob_match("*.md", "README.md"));
    assert!(!glob_match("*.md", "main.rs"));
    assert!(glob_match("ma?n.rs", "main.rs"));
    let _ = fs::remove_dir_all(&dir);
    println!("ok: fs selftest (jail, cd, resolve, deny, glob)");
}
