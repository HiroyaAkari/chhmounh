//! `bb shot` + `bb cloudeye` — the screenshot photo path (v1.6). Port of the
//! chhmuonh shotcmd/cloudeye/store/prompt layers, with two upgrades: the JPEG
//! conversion that used embedded python (`imgops.py`) is now pure Rust
//! (chhaitap::img), and the AI describe step uses the direct AI taps instead of
//! the browser-tab relay.
//!
//!   bb shot [--region X,Y,W,H] [--out DIR]                  capture + store + print paths
//!   bb shot --ask PROVIDER [--prompt TEXT]                  capture + describe via AI tap
//!   bb cloudeye add FILE [--site PROVIDER] [--describe]     store an image, optional AI summary
//!   bb cloudeye ask ID "question"                           ask about a stored shot
//!   bb cloudeye zoom ID X Y W H [--scale S]                 crop + ask
//!   bb cloudeye show ID | list | clean [--ttl SECS]

use crate::util;
use chhaitap::chat::{ask, image_to_data_url, AskOptions, ChatMessage};
use chhaitap::img;
use serde_json::json;
use std::path::PathBuf;
use std::process::Command;

fn shots_dir() -> PathBuf {
    util::env_dir("BB_CLOUDEYE_DIR", "~/.chhmounh/cloudeye")
}

fn eye_binary() -> String {
    std::env::var("BB_EYE_BIN").unwrap_or_else(|_| "eye".to_string())
}

/// Capture via the `eye` tool (xdg-desktop-portal screenshot). Returns the
/// path of the captured PNG.
fn eye_capture(region: Option<(u32, u32, u32, u32)>) -> Result<PathBuf, String> {
    let bin = eye_binary();
    let mut cmd = Command::new(&bin);
    match region {
        Some((x, y, w, h)) => {
            cmd.arg("crop").arg(x.to_string()).arg(y.to_string()).arg(w.to_string()).arg(h.to_string());
        }
        None => {
            cmd.arg("shot");
        }
    }
    let out = cmd.output().map_err(|e| format!("cannot run {}: {}", bin, e))?;
    if !out.status.success() {
        return Err(format!(
            "eye capture failed ({}): {} {}",
            out.status,
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // eye prints the saved path on stdout; fall back to its latest.png.
    let printed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !printed.is_empty() && std::path::Path::new(&printed).exists() {
        return Ok(PathBuf::from(printed));
    }
    let latest = util::home().join(".chhmounh/cloudeye").join("latest.png");
    if latest.exists() {
        return Ok(latest);
    }
    Err("eye captured nothing".to_string())
}

fn new_id() -> String {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let rand: u32 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("ce-{}-{:04x}", stamp, rand & 0xffff)
}

/// Store one image; returns (id, orig_path, jpg_path, meta_path).
fn store_image(bytes: &[u8], source_label: &str) -> Result<(String, PathBuf, PathBuf, PathBuf), String> {
    if img::detect_mime(bytes).is_none() {
        return Err("not a supported image (png/jpeg/webp/gif/bmp)".to_string());
    }
    let dir = shots_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let id = new_id();
    let orig = dir.join(format!("{}.orig", id));
    let jpg = dir.join(format!("{}.jpg", id));
    let meta = dir.join(format!("{}.json", id));
    img::write_file(&orig, bytes)?;
    let jpeg = img::to_jpeg(bytes, 1568, 82)?;
    img::write_file(&jpg, &jpeg)?;
    util::write_json(
        &meta,
        &json!({
            "id": id,
            "ts": util::iso_now(),
            "epoch": util::now_epoch(),
            "source": source_label,
            "orig_bytes": bytes.len(),
            "jpg_bytes": jpeg.len(),
            "dimensions": img::dimensions(bytes).map(|d| vec![d.0, d.1]).unwrap_or_default(),
            "sha256": util::sha256_hex(bytes),
        }),
    )?;
    Ok((id, orig, jpg, meta))
}

fn load_meta(id: &str) -> Result<serde_json::Value, String> {
    if id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err("bad id".to_string());
    }
    let meta = shots_dir().join(format!("{}.json", id));
    util::read_json(&meta).ok_or_else(|| format!("no stored shot {}", id))
}

fn ask_vision(provider: &str, model: Option<&str>, image_path: &PathBuf, prompt: &str) -> Result<String, String> {
    let cfg = chhaitap::resolve(provider, model)
        .map_err(|e| format!("tap config: {}", e))?;
    let data_url = image_to_data_url(image_path, 1568, 82)?;
    let mut user = ChatMessage::user(prompt.to_string());
    user.images.push(data_url);
    let opts = AskOptions { timeout: Some(std::time::Duration::from_secs(300)), ..Default::default() };
    let res = ask(&cfg, &[user], &opts, &|_| {}, &|_| {})
        .map_err(|e| format!("tap ask failed: {}", e))?;
    Ok(res.text)
}

pub fn run(args: &[String]) {
    let mut ask_provider: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut region: Option<(u32, u32, u32, u32)> = None;
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ask" => { ask_provider = Some(args[i + 1].clone()); i += 2; }
            "--prompt" => { prompt = Some(args[i + 1].clone()); i += 2; }
            "--model" => { model = Some(args[i + 1].clone()); i += 2; }
            "--region" => {
                let raw = args.get(i + 1).cloned().unwrap_or_default();
                let parts: Vec<u32> = raw.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                if parts.len() != 4 {
                    eprintln!("bb shot: --region expects X,Y,W,H");
                    std::process::exit(2);
                }
                region = Some((parts[0], parts[1], parts[2], parts[3]));
                i += 2;
            }
            _ => {
                eprintln!("bb shot: unknown arg {}", args[i]);
                std::process::exit(2);
            }
        }
    }
    let captured = eye_capture(region).unwrap_or_else(|e| {
        eprintln!("bb shot: {}", e);
        std::process::exit(3);
    });
    let bytes = std::fs::read(&captured).unwrap_or_else(|e| {
        eprintln!("bb shot: cannot read {}: {}", captured.display(), e);
        std::process::exit(3);
    });
    let (id, orig, jpg, _meta) = store_image(&bytes, &captured.display().to_string()).unwrap_or_else(|e| {
        eprintln!("bb shot: {}", e);
        std::process::exit(3);
    });
    println!("id: {}", id);
    println!("orig: {}", orig.display());
    println!("jpg: {} ({} bytes)", jpg.display(), std::fs::metadata(&jpg).map(|m| m.len()).unwrap_or(0));
    if let Some(provider) = ask_provider {
        let p = prompt.unwrap_or_else(default_describe_prompt);
        match ask_vision(&provider, model.as_deref(), &jpg, &p) {
            Ok(text) => {
                println!("--- {} ---", provider);
                println!("{}", util::clamp_len(&text, 4000));
                let sum = shots_dir().join(format!("{}.sum", id));
                let _ = std::fs::write(&sum, &text);
            }
            Err(e) => {
                eprintln!("bb shot: {}", e);
                std::process::exit(4);
            }
        }
    }
}

fn default_describe_prompt() -> String {
    "Describe this screenshot factually: application, visible text, numbers and any errors. Do not guess at unreadable text.".to_string()
}

pub fn cloudeye(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "add" => ce_add(&args[1..]),
        "ask" => ce_ask(&args[1..]),
        "zoom" => ce_zoom(&args[1..]),
        "show" => ce_show(args.get(1).map(|s| s.as_str()).unwrap_or_else(|| usage_ce())),
        "list" => ce_list(),
        "clean" => ce_clean(&args[1..]),
        "--selftest" => ce_selftest(),
        _ => usage_ce(),
    }
}

fn usage_ce() -> ! {
    eprintln!("usage: bb cloudeye add FILE [--site PROVIDER] [--describe] | ask ID \"question\" | zoom ID X Y W H [--scale S] | show ID | list | clean [--ttl SECS]");
    std::process::exit(2);
}

fn ce_add(args: &[String]) {
    let mut file: Option<String> = None;
    let mut site = String::from("ollama");
    let mut describe = false;
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--site" => { site = args.get(i + 1).cloned().unwrap_or_else(|| usage_ce()); i += 2; }
            "--model" => { model = Some(args[i + 1].clone()); i += 2; }
            "--describe" => { describe = true; i += 1; }
            _ => { if file.is_none() { file = Some(args[i].clone()); } i += 1; }
        }
    }
    let file = file.unwrap_or_else(|| usage_ce());
    let bytes = std::fs::read(util::expand_tilde(&file)).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: cannot read {}: {}", file, e);
        std::process::exit(2);
    });
    let (id, orig, jpg, _meta) = store_image(&bytes, &file).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: {}", e);
        std::process::exit(2);
    });
    println!("id: {}", id);
    println!("orig: {}", orig.display());
    println!("jpg: {}", jpg.display());
    if describe {
        match ask_vision(&site, model.as_deref(), &jpg, &default_describe_prompt()) {
            Ok(text) => {
                let sum = shots_dir().join(format!("{}.sum", id));
                let _ = std::fs::write(&sum, &text);
                println!("sum: {}", util::clamp_len(&text, 1500));
            }
            Err(e) => {
                eprintln!("bb cloudeye: describe failed: {}", e);
                std::process::exit(4);
            }
        }
    }
}

fn ce_ask(args: &[String]) {
    let mut id = String::new();
    let mut question = String::new();
    let mut site = String::from("ollama");
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--site" => { site = args[i + 1].clone(); i += 2; }
            "--model" => { model = Some(args[i + 1].clone()); i += 2; }
            _ => {
                if id.is_empty() { id = args[i].clone(); }
                else if question.is_empty() { question = args[i].clone(); }
                i += 1;
            }
        }
    }
    if id.is_empty() || question.is_empty() {
        usage_ce();
    }
    let _meta = load_meta(&id).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: {}", e);
        std::process::exit(2);
    });
    let jpg = shots_dir().join(format!("{}.jpg", id));
    match ask_vision(&site, model.as_deref(), &jpg, &question) {
        Ok(text) => println!("{}", text),
        Err(e) => {
            eprintln!("bb cloudeye: {}", e);
            std::process::exit(4);
        }
    }
}

fn ce_zoom(args: &[String]) {
    let mut id = String::new();
    let mut nums: Vec<u32> = Vec::new();
    let mut scale: u32 = 2;
    let mut question = String::from("Zoomed region of the previous screenshot. Transcribe and describe exactly what is visible.");
    let mut site = String::from("ollama");
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--scale" => { scale = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(2); i += 2; }
            "--question" => { question = args[i + 1].clone(); i += 2; }
            "--site" => { site = args[i + 1].clone(); i += 2; }
            "--model" => { model = Some(args[i + 1].clone()); i += 2; }
            _ => {
                if id.is_empty() && !args[i].parse::<u32>().is_ok() {
                    id = args[i].clone();
                } else if let Ok(n) = args[i].parse::<u32>() {
                    if nums.len() < 4 {
                        nums.push(n);
                    }
                }
                i += 1;
            }
        }
    }
    if id.is_empty() || nums.len() != 4 {
        usage_ce();
    }
    load_meta(&id).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: {}", e);
        std::process::exit(2);
    });
    let orig = shots_dir().join(format!("{}.orig", id));
    let bytes = std::fs::read(&orig).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: cannot read {}: {}", orig.display(), e);
        std::process::exit(2);
    });
    let crop = img::crop(&bytes, nums[0], nums[1], nums[2], nums[3], scale, 85).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: {}", e);
        std::process::exit(2);
    });
    let crop_id = format!("{}-z{}{}{}{}", id, nums[0], nums[1], nums[2], nums[3]);
    let crop_path = shots_dir().join(format!("{}.jpg", crop_id));
    img::write_file(&crop_path, &crop).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: {}", e);
        std::process::exit(2);
    });
    println!("zoom id: {}", crop_id);
    match ask_vision(&site, model.as_deref(), &crop_path, &question) {
        Ok(text) => println!("{}", util::clamp_len(&text, 1500)),
        Err(e) => {
            eprintln!("bb cloudeye: {}", e);
            std::process::exit(4);
        }
    }
}

fn ce_show(id: &str) {
    let meta = load_meta(id).unwrap_or_else(|e| {
        eprintln!("bb cloudeye: {}", e);
        std::process::exit(2);
    });
    println!("{}", serde_json::to_string_pretty(&meta).unwrap_or_default());
    let sum = shots_dir().join(format!("{}.sum", id));
    if let Ok(text) = std::fs::read_to_string(&sum) {
        println!("--- summary ---\n{}", util::clamp_len(&text, 1500));
    }
}

fn ce_list() {
    let dir = shots_dir();
    let mut entries: Vec<(String, u64)> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().trim_end_matches(".json").to_string();
                    let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                    Some((name, size))
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort();
    if entries.is_empty() {
        println!("(no stored shots in {})", dir.display());
        return;
    }
    for (name, _size) in entries {
        println!("{}", name);
    }
}

fn ce_clean(args: &[String]) {
    let mut ttl: i64 = 86400;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--ttl" {
            ttl = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(86400);
            i += 2;
        } else {
            i += 1;
        }
    }
    let dir = shots_dir();
    let now = util::now_epoch();
    let mut removed = 0usize;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.ends_with(".json") {
                continue;
            }
            let meta = util::read_json(&e.path());
            let epoch = meta
                .as_ref()
                .and_then(|m| m.get("epoch"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if epoch > 0 && now - epoch > ttl {
                let base = name.trim_end_matches(".json").to_string();
                for suffix in [".json", ".orig", ".jpg", ".sum"] {
                    let _ = std::fs::remove_file(dir.join(format!("{}{}", base, suffix)));
                }
                removed += 1;
            }
        }
    }
    println!("cleaned {} shot(s) older than {}s", removed, ttl);
}

fn ce_selftest() {
    let dir = std::env::temp_dir().join(format!("bb-ce-selftest-{}", std::process::id()));
    std::env::set_var("BB_CLOUDEYE_DIR", &dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = img::make_png_gradient(48, 32);
    let (id, orig, jpg, meta_path) = store_image(&png, "selftest").expect("store");
    assert!(orig.exists() && jpg.exists() && meta_path.exists());
    assert!(load_meta(&id).is_ok());
    let zoom = img::crop(&png, 0, 0, 16, 16, 2, 85).expect("crop");
    assert!(!zoom.is_empty());
    ce_clean(&["--ttl".into(), "0".into()]);
    let _ = std::fs::remove_dir_all(&dir);
    println!("cloudeye selftest ok");
}
