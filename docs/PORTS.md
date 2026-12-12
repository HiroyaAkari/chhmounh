# Ports & merges in v1.6

What was brought into the browserbridge system from `chhmuonh` and `other/`,
and the Python that became Rust.

## Python → Rust

| Was | Now | Notes |
|---|---|---|
| `imgops.py` (embedded `python3 -c "import imgops; make_jpeg/zoom_jpeg/image_size"` in chhmuonh's cloudeye/shotcmd) | `bbaitap::img` + `bb img convert/info/crop/b64` | PNG/JPEG/WebP/GIF/BMP decode, JPEG encode, downscale, crop+scale — pure Rust, drops the python3 and ffmpeg dependencies from the screenshot pipeline |
| `other/qhand/burp.py` (MCP-over-SSE client for Burp) | `bb burp ping/pull/tool` | same wire protocol: GET text/event-stream + `event: endpoint`, JSON-RPC 2.0 POSTs, replies matched by id on the SSE stream |
| `other/qhand/qhub.py` (hub relay to browser tabs) | `bb aitap` (direct API taps) + the existing `bb ask` relay | the tab-relay path stays for extension agents; direct taps cover qwen/deepseek/mistral/kimi/glm/zai/grok/openai/groq/openrouter/ollama |
| `other/qhand/filter.py` | already ported in v1.5 (`bb filter`) | unchanged |

`bench.py`/`microbench.py` stay Python deliberately — they are benchmark
harnesses, not shipped app code.

## chhmuonh functions merged into `bb`

| chhmuonh tool | v1.6 command | What it does |
|---|---|---|
| `shotcmd` + `shotroute` + `shotsend` | `bb shot [--region X,Y,W,H] [--ask PROVIDER]` | capture (eye) → JPEG (Rust) → store → optional AI describe |
| `cloudeye` + `store` + `prompts` | `bb cloudeye add/ask/zoom/show/list/clean` | screenshot store with ids `ce-<ts>-<hex>`, TTL cleanup, zoom crop + re-ask |
| `qhand` | `bb qhand run/ask/zoom/list` | run command → keep raw → AI summary with the UNTRUSTED/nonce-marker anti-injection discipline; 1500-char budget |
| `mem` | `bb mem add/read/status/compact` | per-agent memory notes |
| `batch` | `bb batch FILE [--fail-fast]` | task-file runner |
| `eyectl` | `bb eyectl click X Y / type TEXT / key NAME` | /dev/uinput synthetic input (1920×1080 abs pointer, us-qwerty keymap) |
| `bridge.rs` frame helpers | already in v1.5 bridge | unchanged |

Not merged (intentionally): `burp/burp2` (the 834-line raw HTTP fuzzer —
`bb burp` covers the MCP client part), `cribsolve` (CTF crib solver),
`wimstreams` (WIM forensics), the Tk popup, `keeper/memexec` (the hub memd
already covers capture→chunk→summarize), `hubstate` mailbox (v1.5 hub has its
own protocol).

## b10tools functions merged into `bb`

| b10 binary | v1.6 command | Kept behavior |
|---|---|---|
| `registry` | `bb registry add --name N --text T [--verify-cmd C] [--file F]` / `bb registry has` | ≤40-char names, ≤600-char printable text, 32-hex secret guard, verify-cmd gate, O_EXCL lockfile, duplicate rejection, `- NAME [tag] text` lines |
| `write` | `bb write [--new] [--backup T] [--allow-empty] PATH` (stdin) | symlink refusal, 20 MiB cap, temp → sha verify → rename, `WROTE path len sha256=` |
| `cases` | `bb cases DIR [--facts FILE]` | bounded listing (3500 B budget, ≤5000 files), fact-token existence checks, exit 1 on missing facts |
| `bgrep` | already in v1.5 (`bb bgrep`) | unchanged |

## Upgrades over the originals

- AI path: direct HTTPS taps with streaming and vision instead of typing into
  web chats; per-tap retry/backoff; config-file overrides.
- Image pipeline: no python3/ffmpeg subprocesses; conversions happen in one
  Rust call with symlink-safe writes.
- All new tools follow the house rules: bounded output, atomic writes with
  verification, lock discipline, no secrets in logs.

---

# Chhmounh_V1 map (bb → chh)

Every v1.6 tool still exists under `chh` with the same flags and state
(scripts/install.sh still installs the legacy wrapper names):

| v1.6 (bb ...) | Chhmounh_V1 |
|---|---|
| `bb <tool>` | `chh <tool>` (bbpage bblock bbjob bbsess board setmode memnote hand status watch daily_check doctor verify scope_gate filter bgrep tokmeter tokpanel memd2 boot ask aitap img shot cloudeye qhand burp mem batch eyectl registry write cases) |
| `bb-hub` | `chh-hub` (env: CHH_HUB_PORT/DIR/TOKEN, BB_* still honored) |
| `browserbridge-host` | `chhmounh-host` |
| `com.browserbridge.bridge` | `com.chhmounh.bridge` |
| `~/.bb-hub`, `~/.bb-hub-token`, `~/Claude/...` state | `~/.chhmounh/...` (see docs/CONTRACT.md amendments) |
| `~/.browserbridge/logs` | `~/.chhmounh/logs` |
| — | `chh chat` (terminal chat with the browser AIs / API taps) |
| — | `chh memory` (JSONL transcript/facts/summary + compact/recall/tick) |
| — | `chh fs` (sandboxed per-agent workspace navigation) |
| — | `chh traffic` (hub metrics + backpressure counters) |
| — | `chh update` (GitHub self-updater, rollback, --set-repo) |
| — | `psmux` / `psmux.ps1` (bundled multiplexer) |
