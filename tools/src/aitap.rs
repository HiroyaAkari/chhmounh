//! `bb aitap` — direct AI taps (v1.6): qwen, deepseek, mistral, kimi, glm,
//! zai, grok, openai, groq, openrouter, ollama, custom. OpenAI-compatible
//! chat completions with streaming + vision, replacing the browser-tab relay
//! path (chhmuonh's qhub/qhand) for direct-API workflows.
//!
//!   bb aitap list
//!   bb aitap models [PROVIDER]
//!   bb aitap ping [PROVIDER] [--model M]
//!   bb aitap ask PROVIDER "PROMPT" [--image FILE]... [--model M] [--system S]
//!                    [--max-tokens N] [--temperature F] [--timeout S]
//!                    [--stream] [--json] [--save FILE] [--max-dim PX]
//!   bb aitap shot PROVIDER --image FILE [--prompt TEXT]   (vision one-shot)

use chhaitap::chat::{ask, image_to_data_url, AskOptions, AskError, ChatMessage};
use chhaitap::{find_provider, resolve, PROVIDERS};
use std::time::Duration;

fn usage() -> ! {
    eprintln!("usage: bb aitap list | models [PROVIDER] | ping [PROVIDER] [--model M] | ask PROVIDER \"PROMPT\" [options] | shot PROVIDER --image FILE [--prompt TEXT]");
    eprintln!("  ask options: --image FILE (repeatable) --model M --system S --max-tokens N --temperature F");
    eprintln!("               --timeout S --stream --json --save FILE --max-dim PX (default 1568)");
    std::process::exit(2);
}

pub fn run(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "list" => list(),
        "models" => models(args.get(1).map(|s| s.as_str())),
        "ping" => ping(&args[1..]),
        "ask" => ask_cmd(&args[1..]),
        "shot" => shot_cmd(&args[1..]),
        "--help" | "-h" | "help" => usage(),
        _ => {
            // Convenience: `bb aitap deepseek "prompt"` == ask deepseek ...
            if find_provider(cmd).is_some() {
                let mut rest = vec![cmd.to_string()];
                rest.extend(args[1..].iter().cloned());
                ask_cmd(&rest);
            }
            usage();
        }
    }
}

fn key_state(p: &chhaitap::Provider) -> &'static str {
    if p.key_envs.is_empty() {
        return "no-key-needed";
    }
    let present = p.key_envs.iter().any(|e| {
        std::env::var(e).map(|v| !v.trim().is_empty()).unwrap_or(false)
    });
    if present {
        "key-ok"
    } else {
        eprintln!("key missing (set {})", p.key_envs.join(" or "));
        "key-missing"
    }
}

fn list() {
    println!("{:<12} {:<10} {}", "tap", "key", "models / note");
    for p in PROVIDERS.iter() {
        let key = key_state(p);
        println!(
            "{:<12} {:<10} {} — {}",
            p.name,
            key,
            p.default_model,
            p.note
        );
    }
    println!("\nconfig file: {}", chhaitap::config_path().display());
}

fn models(name: Option<&str>) {
    match name {
        Some(n) => {
            let p = find_provider(n).unwrap_or_else(|| {
                eprintln!("unknown tap '{}'", n);
                std::process::exit(2);
            });
            println!("default: {}", p.default_model);
            if p.vision_models.is_empty() {
                println!("vision:  (none documented for this tap)");
            } else {
                println!("vision:  {}", p.vision_models.join(", "));
            }
        }
        None => {
            for p in PROVIDERS.iter() {
                println!("{}: default={} vision={}", p.name, p.default_model, p.vision_models.join(","));
            }
        }
    }
}

fn exit_for(e: &AskError) -> ! {
    eprintln!("bb aitap: {}", e);
    std::process::exit(match e {
        AskError::Config(_) => 2,
        AskError::Network(_) => 3,
        AskError::Provider { .. } => 4,
        AskError::Empty => 5,
    });
}

fn ping(args: &[String]) {
    let (provider, model) = parse_provider_model(args);
    let provider = provider.unwrap_or_else(|| "ollama".to_string());
    let cfg = match resolve(&provider, model.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bb aitap: {}", e);
            std::process::exit(2);
        }
    };
    let opts = AskOptions {
        max_tokens: Some(8),
        timeout: Some(Duration::from_secs(30)),
        ..Default::default()
    };
    let began = std::time::Instant::now();
    let res = ask(
        &cfg,
        &[ChatMessage::user("Reply with the single word: pong")],
        &opts,
        &|_| {},
        &|_| {},
    );
    match res {
        Ok(r) => {
            println!(
                "pong: {} model={} {} ms reply={}",
                provider,
                r.model,
                r.elapsed_ms,
                chhaitap::chat::clamp(&r.text, 80)
            );
        }
        Err(e) => exit_for(&e),
    }
    let _ = began;
}

fn parse_provider_model(args: &[String]) -> (Option<String>, Option<String>) {
    let mut provider = None;
    let mut model = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--model" => {
                model = args.get(i + 1).cloned();
                i += 2;
            }
            _ => {
                if provider.is_none() {
                    provider = Some(args[i].clone());
                }
                i += 1;
            }
        }
    }
    (provider, model)
}

fn ask_cmd(args: &[String]) {
    let mut provider = String::new();
    let mut prompt = String::new();
    let mut images: Vec<String> = Vec::new();
    let mut model: Option<String> = None;
    let mut system: Option<String> = None;
    let mut opts = AskOptions::default();
    let mut save: Option<String> = None;
    let mut json_out = false;
    let mut max_dim: u32 = 1568;
    let mut history: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--model" => { model = args.get(i + 1).cloned(); i += 2; }
            "--system" => { system = args.get(i + 1).cloned(); i += 2; }
            "--image" => {
                let path = args.get(i + 1).cloned().unwrap_or_else(|| usage());
                let p = std::path::PathBuf::from(chhaitap::chat::expand_tilde(&path));
                let url = image_to_data_url(&p, max_dim, 82).unwrap_or_else(|e| {
                    eprintln!("bb aitap: {}", e);
                    std::process::exit(2);
                });
                images.push(url);
                i += 2;
            }
            "--max-tokens" => {
                opts.max_tokens = args.get(i + 1).and_then(|v| v.parse().ok());
                i += 2;
            }
            "--temperature" => {
                opts.temperature = args.get(i + 1).and_then(|v| v.parse().ok());
                i += 2;
            }
            "--timeout" => {
                opts.timeout = args.get(i + 1).and_then(|v| v.parse().ok()).map(Duration::from_secs);
                i += 2;
            }
            "--max-dim" => {
                max_dim = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(1568);
                i += 2;
            }
            "--stream" => { opts.stream = true; i += 1; }
            "--json" => { json_out = true; opts.extra = serde_json::json!({"response_format": {"type": "json_object"}}); i += 1; }
            "--save" => { save = args.get(i + 1).cloned(); i += 2; }
            "--history" => { history = args.get(i + 1).cloned(); i += 2; }
            _ => {
                if provider.is_empty() {
                    provider = a.to_string();
                } else if prompt.is_empty() {
                    prompt = a.to_string();
                }
                i += 1;
            }
        }
    }
    if provider.is_empty() {
        usage();
    }
    if find_provider(&provider).is_none() && chhaitap::config_path().exists() {
        // custom taps from the config file are allowed
    } else if find_provider(&provider).is_none() {
        eprintln!("bb aitap: unknown tap '{}'; run `bb aitap list`", provider);
        std::process::exit(2);
    }
    if prompt.is_empty() && images.is_empty() {
        eprintln!("bb aitap: empty prompt (pass a prompt and/or --image)");
        std::process::exit(2);
    }
    let cfg = match resolve(&provider, model.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bb aitap: {}", e);
            std::process::exit(2);
        }
    };
    let mut messages: Vec<ChatMessage> = Vec::new();
    if let Some(s) = system {
        messages.push(ChatMessage::system(s));
    }
    // Multi-turn: --history FILE.jsonl carries {"role","content"} lines.
    if let Some(hf) = &history {
        let hp = std::path::PathBuf::from(chhaitap::chat::expand_tilde(hf));
        if let Ok(raw) = std::fs::read_to_string(&hp) {
            for line in raw.lines().filter(|l| !l.trim().is_empty()) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    let role = v.get("role").and_then(|r| r.as_str()).unwrap_or("user").to_string();
                    let content = v.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string();
                    if !content.is_empty() {
                        let mut m = ChatMessage::user(content);
                        m.role = role;
                        messages.push(m);
                    }
                }
            }
        }
    }
    let mut user = ChatMessage::user(prompt.clone());
    user.images = images;
    messages.push(user);

    let result = if opts.stream {
        let res = ask(&cfg, &messages, &opts, &|d| print!("{}", d), &|r| eprint!("{}", r));
        if res.is_ok() {
            println!();
        }
        res
    } else {
        ask(&cfg, &messages, &opts, &|_| {}, &|_| {})
    };
    match result {
        Ok(res) => {
            if json_out {
                let out = serde_json::json!({
                    "tap": cfg.name,
                    "model": if res.model.is_empty() { cfg.model.clone() } else { res.model },
                    "text": res.text,
                    "usage": res.usage,
                    "elapsed_ms": res.elapsed_ms,
                });
                println!("{}", out);
            }
            if !json_out {
                // non-stream mode prints here; stream mode already printed
                println!("{}", res.text);
            }
            if let Some(sp) = &save {
                let path = std::path::PathBuf::from(chhaitap::chat::expand_tilde(sp));
                let _ = std::fs::write(&path, &res.text);
            }
            if let Some(hf) = &history {
                let hp = std::path::PathBuf::from(chhaitap::chat::expand_tilde(hf));
                let mut lines = std::fs::read_to_string(&hp).unwrap_or_default();
                lines.push_str(&serde_json::json!({"role":"user","content":prompt}).to_string());
                lines.push('\n');
                lines.push_str(&serde_json::json!({"role":"assistant","content":res.text}).to_string());
                lines.push('\n');
                let _ = std::fs::write(&hp, lines);
            }
        }
        Err(e) => exit_for(&e),
    }
}

fn shot_cmd(args: &[String]) {
    let mut provider = String::new();
    let mut image: Option<String> = None;
    let mut prompt = String::from("Describe this image factually: objects, text, numbers and any state visible. If it is a terminal screenshot, transcribe the last lines.");
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--image" => { image = args.get(i + 1).cloned(); i += 2; }
            "--prompt" => { prompt = args.get(i + 1).cloned().unwrap_or_else(|| usage()); i += 2; }
            "--model" => { model = args.get(i + 1).cloned(); i += 2; }
            _ => {
                if provider.is_empty() {
                    provider = args[i].clone();
                }
                i += 1;
            }
        }
    }
    let image = match image {
        Some(p) => p,
        None => {
            eprintln!("bb aitap shot: --image FILE is required");
            std::process::exit(2);
        }
    };
    let mut rest = vec![provider, image.clone(), prompt];
    if let Some(m) = model {
        rest.push("--model".into());
        rest.push(m);
    }
    // Reuse ask_cmd: image + prompt is exactly a vision ask.
    ask_cmd(&rest);
}
