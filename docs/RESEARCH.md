# Research notes — Chhmounh_V1

What we studied before rebuilding BrowserBridge v1.6 into Chhmounh_V1, and
what was adopted (or rejected and why). Sources were read during the
2026-12-11 design session.

## 1. opencode (sst/anomalyco) — the reference UX

Read: opencode.ai docs (intro/CLI/providers), DataCamp "What is OpenCode?",
HN threads.

Findings:
- Architecture: a local **server** with thin clients (TUI, desktop, web,
  SDK) over HTTP; `opencode serve` / `opencode attach`. Nothing is global.
- **Session compaction** is automatic; sessions live on disk under the data
  dir; `/undo` rides on git-style snapshots. Transcripts are append-only.
- Build/Plan permission split (Tab), `/init` → AGENTS.md project memory,
  subagents with their own model + tool permissions, MCP servers.
- Provider list via Models.dev; free tool, you bring your own keys.

Adopted into Chhmounh_V1:
- **The chat-first terminal UX**: `chh chat` is the opencode-shaped surface —
  but instead of calling provider APIs, the default backend talks to the
  *browser AI pages* you already pay for, through the extension. `--tap`
  switches to direct API mode (the classic opencode path).
- **Append-only transcript + compaction** as the memory model (see §5).
- Slash commands (`/help /agent /tap /mem /fs /history /quit`).
- The client/server split already existed here as CLI/hub/extension; we kept
  it (loopback WS instead of HTTP — tighter, zero deps).

Rejected: opencode's HTTP server (the loopback WS hub already existed and
has lower surface); session-per-directory semantics (Chhmounh agents are
name-based, matching the v1.6 registry).

## 2. Cross-browser Manifest V3

Read: Mozilla's "Manifest V3 in Firefox" posts, extensionworkshop.com MV3
migration guide, MDN native messaging docs, MS Edge native messaging docs,
Chrome for Developers native messaging reference.

Findings:
- Firefox supports MV3 alongside MV2; its MV3 uses **event-page
  `background.scripts`** (no `service_worker`), and `importScripts` is not
  available there. Chrome/Edge/Brave use `background.service_worker`.
- Firefox native-messaging host manifests use **`allowed_extensions`**
  (gecko id) instead of `allowed_origins` (extension id).
- `browser_specific_settings.gecko.id` is required for a persistent Firefox
  identity.
- Firefox supports the `chrome.*` namespace for most APIs (with callbacks),
  which makes a namespace shim (`compat.js`) sufficient for code sharing.
- Native host manifest locations per OS/browser (all honored by the
  installers):
  - Linux: `~/.config/google-chrome|chromium|microsoft-edge|BraveSoftware/Brave-Browser/NativeMessagingHosts`,
    Firefox: `~/.mozilla/native-messaging-hosts`
  - macOS: `~/Library/Application Support/<browser>/NativeMessagingHosts`
  - Windows: HKCU registry keys per browser (`...\NativeMessagingHosts\<name>`)

Adopted: `compat.js` shim + `importScripts` guard in worker.js;
`manifest.firefox.json` with gecko id `chhmounh@chhmounh.local`; installers
write manifests/registry keys for **Chrome, Chromium, Edge, Brave, Firefox**
on all three OSes; the Chromium manifest pins the extension ID with an RSA
`key` so allow-lists are stable across machines.

## 3. PSMux — tmux on Windows

Read: the psmux project (github.com/psmux/psmux — "native Windows terminal
multiplexer built in Rust, uses ConPTY, speaks the tmux command language"),
its Reddit/Spiceworks coverage, superuser tmux-alternative threads.

Findings:
- A native Windows tmux needs ConPTY; the real psmux is exactly that.
- Most machines have **no** tmux and no multiplexer pre-installed, so any
  "works everywhere" story must bundle one (or avoid needing one).

Adopted (two-layer, both bundled):
- **psmux (Rust, this repo)**: a portable tmux-subset multiplexer with a
  loopback daemon + piped session processes. Pure `std` + `libc`-free
  client code — the same source builds on Linux/macOS/Windows with no FFI,
  so Linux users without tmux are covered too, and the host can drive it
  with the exact same command shapes it uses for tmux.
- **psmux.ps1**: a pure-PowerShell fallback (works on stock Windows
  PowerShell 5.1) for bootstrap/manual use.
- On Windows without a built psmux.exe the bridge falls back to the **plain
  backend** (the session shell itself as a piped child of the host — zero
  multiplexer needed, still fast). ConPTY remains future work for
  interactive Windows programs.

## 4. CPU efficiency: polling vs event-driven

Read: the v1.6 PERF.md measurements (adaptive polling, batched hub writes,
single-pass redaction), agent-harness memory/compaction write-ups
(compaction cliff, trimming-vs-summarization).

Adopted:
- Extension: MutationObserver stays the primary driver; the safety interval
  was halved (900→1800 ms) and **skips work entirely while the tab is
  hidden** (memcap + limitwatch pause; capture resumes on visibility).
- Bridge: poll cadence now settles at 250 ms after 5 s (was fixed 100 ms
  after 250 ms) — long commands stop spinning.
- Hub: writes are batched (v1.6) + the memd tick is throttled to 5 s (v1.6)
  + traffic.json snapshots every 30 s; queue-depth counters are exact (a
  regression test pins this — see the queue-accounting test in
  hub/tests/integration.rs).

## 5. Agent memory

Read: "Memory compaction in agent harnesses" (append-only JSONL, never
erased; summaries as derived views), the compaction-cliff paper
(type-blind summarization loses structure), the LocalLLaMA "NOW.md /
MEMORY.md" pattern, OpenAI's agent memory trimming/compaction demos.

Adopted (docs/DESIGN-MEMORY.md): append-only
`transcript/<agent>.jsonl` (never rewritten in place), distilled
`facts/<agent>.jsonl`, a regenerated `summary/<agent>.md` whose previous
versions and folded raw events are archived (never deleted), trigger-based
compaction with a model-free heuristic digest by default and an optional AI
digest (`--ai provider`), and a nightly systemd timer / Task Scheduler job.

## 6. Updaters

Read: standard GitHub Releases flows (asset download, `latest` API),
opencode's curl/brew/npm install scripts.

Adopted (docs/UPDATER.md): `chh update --check|--apply|--set-repo` driven by
the Releases API; SHA256SUMS.txt verification when present; atomic swaps
keeping `.old` rollback copies; the extension popup "Check for updates /
Update now" buttons ride the same code through two new native-host frames.
Repo is user-configurable — the placeholder refuses to apply until set.
