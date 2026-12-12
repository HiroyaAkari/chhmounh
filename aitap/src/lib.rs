//! bbaitap — AI taps for the BrowserBridge system.
//!
//! Every tap speaks the OpenAI-compatible Chat Completions wire format, which
//! all mainstream providers expose (`/chat/completions`): text chat, vision
//! (base64 `image_url` parts) and SSE streaming. This replaces the old
//! browser-tab relay path (qhub/qhand in chhmuonh) with direct API taps, and
//! is what lets the local agent *look at a photo* end to end.
//!
//! Provider selection precedence: CLI flags > config file (~/.config/bb-aitap.json)
//! > environment variables > built-in defaults.

pub mod chat;
pub mod img;
pub mod sse;

use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// One built-in AI tap.
#[derive(Debug, Clone)]
pub struct Provider {
    /// Tap name used on the CLI (`bb aitap ask <name> ...`).
    pub name: &'static str,
    /// Default OpenAI-compatible base URL (no trailing slash).
    pub base_url: &'static str,
    /// Environment variables holding the API key, in priority order.
    /// An empty list means the tap needs no key (e.g. local Ollama).
    pub key_envs: &'static [&'static str],
    /// Suggested default model.
    pub default_model: &'static str,
    /// Known vision-capable models (images are accepted by any model the
    /// provider routes, but these are documented ones).
    pub vision_models: &'static [&'static str],
    /// Human note shown by `bb aitap list`.
    pub note: &'static str,
}

pub static PROVIDERS: LazyLock<Vec<Provider>> = LazyLock::new(|| {
    vec![
        Provider {
            name: "deepseek",
            base_url: "https://api.deepseek.com/v1",
            key_envs: &["DEEPSEEK_API_KEY"],
            default_model: "deepseek-chat",
            vision_models: &[],
            note: "deepseek-chat / deepseek-reasoner (no vision)",
        },
        Provider {
            name: "qwen",
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
            key_envs: &["DASHSCOPE_API_KEY", "QWEN_API_KEY"],
            default_model: "qwen-plus",
            vision_models: &["qwen-vl-max", "qwen-vl-plus"],
            note: "DashScope compatible mode; qwen-vl-* for images",
        },
        Provider {
            name: "mistral",
            base_url: "https://api.mistral.ai/v1",
            key_envs: &["MISTRAL_API_KEY"],
            default_model: "mistral-large-latest",
            vision_models: &["pixtral-12b-2409", "mistral-small-latest"],
            note: "pixtral models accept images",
        },
        Provider {
            name: "kimi",
            base_url: "https://api.moonshot.ai/v1",
            key_envs: &["MOONSHOT_API_KEY", "KIMI_API_KEY"],
            default_model: "kimi-latest",
            vision_models: &["moonshot-v1-8k-vision-preview", "moonshot-v1-32k-vision-preview", "moonshot-v1-128k-vision-preview"],
            note: "Moonshot AI; use the *-vision-preview models for images",
        },
        Provider {
            name: "glm",
            base_url: "https://open.bigmodel.cn/api/paas/v4",
            key_envs: &["ZHIPU_API_KEY", "GLM_API_KEY"],
            default_model: "glm-4.6",
            vision_models: &["glm-4.5v", "glm-4v-plus"],
            note: "Zhipu BigModel; glm-4.5v for images",
        },
        Provider {
            name: "zai",
            base_url: "https://api.z.ai/api/paas/v4",
            key_envs: &["ZAI_API_KEY"],
            default_model: "glm-4.6",
            vision_models: &["glm-4.5v"],
            note: "z.ai international GLM endpoint",
        },
        Provider {
            name: "grok",
            base_url: "https://api.x.ai/v1",
            key_envs: &["XAI_API_KEY", "GROK_API_KEY"],
            default_model: "grok-3",
            vision_models: &["grok-2-vision-1212"],
            note: "xAI; grok-2-vision-* for images",
        },
        Provider {
            name: "openai",
            base_url: "https://api.openai.com/v1",
            key_envs: &["OPENAI_API_KEY"],
            default_model: "gpt-4o-mini",
            vision_models: &["gpt-4o", "gpt-4.1"],
            note: "reference implementation of the wire format",
        },
        Provider {
            name: "groq",
            base_url: "https://api.groq.com/openai/v1",
            key_envs: &["GROQ_API_KEY"],
            default_model: "llama-3.3-70b-versatile",
            vision_models: &["llama-3.2-11b-vision-preview", "meta-llama/llama-4-scout-17m-16e-instruct"],
            note: "fast open models",
        },
        Provider {
            name: "openrouter",
            base_url: "https://openrouter.ai/api/v1",
            key_envs: &["OPENROUTER_API_KEY"],
            default_model: "openrouter/auto",
            vision_models: &["openai/gpt-4o", "anthropic/claude-3.7-sonnet"],
            note: "aggregates most providers via vendor/model ids",
        },
        Provider {
            name: "ollama",
            base_url: "http://127.0.0.1:11434/v1",
            key_envs: &[],
            default_model: "llama3.2",
            vision_models: &["llava", "llama3.2-vision"],
            note: "local, no key; pull a vision model (llava) to send photos",
        },
        Provider {
            name: "custom",
            base_url: "https://example.invalid/v1",
            key_envs: &["CUSTOM_API_KEY"],
            default_model: "",
            vision_models: &[],
            note: "set base_url/model in ~/.config/bb-aitap.json",
        },
    ]
});

pub fn find_provider(name: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.name == name)
}

/// Runtime tap configuration after precedence resolution.
#[derive(Debug, Clone)]
pub struct TapConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// Extra headers (e.g. openrouter's HTTP-Referer).
    pub headers: BTreeMap<String, String>,
}

/// Resolve one provider's config: config file > env > built-in defaults.
pub fn resolve(name: &str, model_override: Option<&str>) -> Result<TapConfig, String> {
    let builtin = find_provider(name)
        .ok_or_else(|| format!("unknown tap '{}'; run `bb aitap list`", name))?;
    let file = file_overrides().get(name).cloned();
    let base_url = file
        .as_ref()
        .and_then(|f| f.base_url.clone())
        .unwrap_or_else(|| builtin.base_url.to_string());
    let api_key = file
        .as_ref()
        .and_then(|f| f.api_key.clone())
        .or_else(|| {
            builtin
                .key_envs
                .iter()
                .find_map(|e| std::env::var(e).ok().filter(|v| !v.trim().is_empty()))
                .map(|v| v.trim().to_string())
        })
        .unwrap_or_default();
    let model = model_override
        .map(|m| m.to_string())
        .or_else(|| file.as_ref().and_then(|f| f.model.clone()))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| builtin.default_model.to_string());
    let mut headers = file.as_ref().and_then(|f| f.headers.clone()).unwrap_or_default();
    if name == "openrouter" && !headers.contains_key("X-Title") {
        headers.insert("X-Title".into(), "chhmounh-bb".into());
    }
    let cfg = TapConfig { name: name.to_string(), base_url, api_key, model, headers };
    if cfg.base_url.is_empty() || cfg.model.is_empty() {
        return Err(format!("tap '{}' has no base_url/model configured", name));
    }
    if builtin.key_envs.is_empty() || name == "ollama" {
        return Ok(cfg);
    }
    if cfg.api_key.is_empty() {
        return Err(format!(
            "tap '{}' needs an API key: set {} (or ~/.config/bb-aitap.json)",
            name,
            builtin.key_envs.join(" or ")
        ));
    }
    Ok(cfg)
}

/// Config-file tap overrides (parsed manually — the crate depends only on
/// serde_json, not serde's derive macros).
#[derive(Debug, Clone, Default)]
struct FileProvider {
    base_url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
    headers: Option<BTreeMap<String, String>>,
}

pub fn config_path() -> std::path::PathBuf {
    std::env::var("BB_AITAP_CONFIG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| {
                    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
                    std::path::PathBuf::from(home).join(".config")
                })
                .join("bb-aitap.json")
        })
}

fn file_overrides() -> BTreeMap<String, FileProvider> {
    let path = config_path();
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    if raw.trim().is_empty() {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
        if let Some(providers) = v.get("providers").and_then(|p| p.as_object()) {
            for (name, body) in providers {
                let fp = FileProvider {
                    base_url: body.get("base_url").and_then(|x| x.as_str()).map(|s| s.to_string()),
                    api_key: body.get("api_key").and_then(|x| x.as_str()).map(|s| s.to_string()),
                    model: body.get("model").and_then(|x| x.as_str()).map(|s| s.to_string()),
                    headers: body.get("headers").and_then(|x| x.as_object()).map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    }),
                };
                out.insert(name.clone(), fp);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_table_covers_the_asked_taps() {
        for name in ["qwen", "deepseek", "mistral", "kimi", "glm", "zai", "grok", "ollama"] {
            assert!(find_provider(name).is_some(), "missing tap {}", name);
        }
        assert!(find_provider("nope").is_none());
    }

    #[test]
    fn resolve_uses_env_then_errors_cleanly() {
        let cfg = resolve("ollama", None).unwrap();
        assert_eq!(cfg.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(resolve("deepseek", None).unwrap_err().contains("DEEPSEEK_API_KEY"), true);
        std::env::set_var("DEEPSEEK_API_KEY", "test-key");
        let cfg = resolve("deepseek", Some("deepseek-reasoner")).unwrap();
        assert_eq!(cfg.model, "deepseek-reasoner");
        assert_eq!(cfg.api_key, "test-key");
        std::env::remove_var("DEEPSEEK_API_KEY");
        assert!(resolve("unknown-tap", None).is_err());
    }

    #[test]
    fn config_file_overrides() {
        let dir = std::env::temp_dir().join(format!("bbaitap-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aitap.json");
        std::fs::write(
            &path,
            r#"{"providers":{"deepseek":{"base_url":"http://127.0.0.1:9/v1","api_key":"cfg-key","model":"custom-model"}}}"#,
        )
        .unwrap();
        std::env::set_var("BB_AITAP_CONFIG", &path);
        let cfg = resolve("deepseek", None).unwrap();
        assert_eq!(cfg.base_url, "http://127.0.0.1:9/v1");
        assert_eq!(cfg.model, "custom-model");
        assert_eq!(cfg.api_key, "cfg-key");
        std::env::remove_var("BB_AITAP_CONFIG");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
