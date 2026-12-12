# AI taps (v1.6) — `chh aitap`

AI taps are **direct API adapters** to mainstream AI providers. They replace
the old browser-tab relay path (chhmuonh's qhub/qhand, which typed into web
chats) with the OpenAI-compatible Chat Completions wire format that all of
these providers expose, and they make the **vision path possible end to end**:
a photo goes from disk → JPEG (pure Rust) → base64 data URL → the tap.

## One-liner tour

```sh
chh aitap list                                  # taps + key status
chh aitap models mistral                        # default + vision models
chh aitap ping deepseek                         # 8-token health round trip
chh aitap ask deepseek "summarize this log" --system "be brief"
chh aitap ask qwen "what's on screen?" --image shot.jpg --model qwen-vl-max
chh aitap ask mistral "answer in JSON" --json --model pixtral-12b-2409
chh aitap ask ollama "..." --stream             # token-by-token output
chh aitap shot grok --image latest.png          # screenshot describe one-shot
bb qhand run "nmap -sV target" --ai deepseek --kind audit   # run + summarize
```

## Provider table

| tap | base URL | API key env | default model | vision models |
|---|---|---|---|---|
| `deepseek` | `https://api.deepseek.com/v1` | `DEEPSEEK_API_KEY` | `deepseek-chat` | — (no vision) |
| `qwen` | `https://dashscope.aliyuncs.com/compatible-mode/v1` | `DASHSCOPE_API_KEY` or `QWEN_API_KEY` | `qwen-plus` | `qwen-vl-max`, `qwen-vl-plus` |
| `mistral` | `https://api.mistral.ai/v1` | `MISTRAL_API_KEY` | `mistral-large-latest` | `pixtral-12b-2409` |
| `kimi` | `https://api.moonshot.ai/v1` | `MOONSHOT_API_KEY` or `KIMI_API_KEY` | `kimi-latest` | `moonshot-v1-*-vision-preview` |
| `glm` | `https://open.bigmodel.cn/api/paas/v4` | `ZHIPU_API_KEY` or `GLM_API_KEY` | `glm-4.6` | `glm-4.5v`, `glm-4v-plus` |
| `zai` | `https://api.z.ai/api/paas/v4` | `ZAI_API_KEY` | `glm-4.6` | `glm-4.5v` |
| `grok` | `https://api.x.ai/v1` | `XAI_API_KEY` or `GROK_API_KEY` | `grok-3` | `grok-2-vision-1212` |
| `openai` | `https://api.openai.com/v1` | `OPENAI_API_KEY` | `gpt-4o-mini` | `gpt-4o`, `gpt-4.1` |
| `groq` | `https://api.groq.com/openai/v1` | `GROQ_API_KEY` | `llama-3.3-70b-versatile` | vision-capable OpenAI models |
| `openrouter` | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `openrouter/auto` | routed models |
| `ollama` | `http://127.0.0.1:11434/v1` | none | `llama3.2` | `llava`, `llama3.2-vision` |
| `custom` | set in config | `CUSTOM_API_KEY` | set in config | — |

Model IDs rotate — the defaults above are documented suggestions, and
`--model` always overrides. Endpoints are the providers' stable OpenAI-
compatible URLs.

## Configuration precedence

CLI flag → `~/.config/bb-aitap.json` (or `$BB_AITAP_CONFIG`) → environment
variables → built-in defaults. The config file:

```json
{
  "providers": {
    "deepseek": { "api_key": "sk-...", "model": "deepseek-reasoner" },
    "custom":   { "base_url": "http://127.0.0.1:9000/v1", "api_key": "...", "model": "my-model" }
  }
}
```

`chmod 600` the file — it carries keys. Keys never appear in logs; errors are
printed without the Authorization header.

## Behavior notes

- **Streaming**: `--stream` prints tokens as they arrive and the reasoning
  stream (deepseek-reasoner style `reasoning_content`) to stderr. When a
  reply carries reasoning only, the reasoning text is the answer.
- **Vision**: `--image` accepts png/jpg/webp/gif/bmp. Files over ~3.5 MB or a
  longest edge over 1568 px are downscaled and converted to JPEG q82 by the
  pure-Rust pipeline (`bbaitap::img`) — the old embedded-python `imgops`
  step is gone.
- **Retries**: 429/5xx and transient network failures retry twice with 1 s/2 s
  backoff; 4xx (auth, bad request) fail fast with exit code 4.
- **Exit codes**: 0 ok, 2 config, 3 network, 4 provider error, 5 empty reply.
- **Multi-turn**: `--history chat.jsonl` appends both turns and replays the
  file as prior messages; JSONL lines are `{"role":"...","content":"..."}`.
- **JSON mode**: `--json` requests `response_format: {"type":"json_object"}`
  and prints one JSON line with text/usage/elapsed.
- `chh qhand` keeps the anti-injection discipline of the original: untrusted
  command output is wrapped in per-call nonce markers, summaries are labeled
  UNTRUSTED, and `@@` bridge markers in output are split before any model
  sees them.

## Tests

`cargo test -p bbaitap` covers the SSE parser, provider resolution, config
file override, image conversion, and four end-to-end tests against a fake
OpenAI-compatible HTTP server (non-stream, stream, error+retry, vision part,
reasoning-only fallback).
