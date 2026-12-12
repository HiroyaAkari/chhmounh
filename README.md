# Chhmounh_V1

**Chhmounh_V1** is a rebuild of the BrowserBridge v1.6 system: a terminal
front-end (like opencode) whose models are the **AI chat pages you already
have open in your browser** — ChatGPT, Claude, Gemini, LMArena — driven
through a browser extension and a native Rust host, with no API keys needed
for the browser path.

It runs on **Linux, macOS and Windows**, in **Chrome, Edge, Brave and
Firefox**, and ships everything bundled: binaries, installers, the portable
**PSMux** multiplexer (Rust + a pure-PowerShell fallback for stock Windows
boxes), and a **GitHub self-updater** (CLI + a button in the extension
popup).

```
 you ──> chh chat ──> chh-hub (loopback WS) ──> extension ──> ChatGPT/Claude/Gemini/LMArena page
                        │    ╲                │
                        │     ╲ LAN mesh (v1.1): hubs that see each other
                        │      ╲ link automatically — agents as name@hub
                        │                            │
                        │                            └─ @@RUN (approval-gated) ──> chhmounh-host
                        └─ traffic metrics, JSONL memory, handoffs      (tmux | psmux | plain)
```

## What's in v1.0 (vs BrowserBridge v1.6)

| Area | v1.6 (before) | Chhmounh_V1 |
| --- | --- | --- |
| Platforms | Linux only (tmux required) | Linux + macOS + Windows; tmux / **psmux** / plain execution backends |
| Browsers | Chrome only | Chrome, Edge, Brave (MV3 service worker) + Firefox (event page, `manifest.firefox.json`) |
| Front-end | CLI tools only | `chh chat` — opencode-style terminal chat that **streams replies from the browser AI pages** (or direct API taps with `--tap`) |
| Memory | memd capture pipeline | Crafted JSONL memory system: append-only transcripts, facts, rolling summaries, `compact` + nightly timer, `recall` (docs/DESIGN-MEMORY.md) |
| Traffic | implicit routing | Explicit traffic system: metrics (`chh traffic`), priority backpressure, jittered reconnects, lossless run/chat classes (docs/DESIGN-TRAFFIC.md) |
| Folder access | none | `chh fs` — chroot-style workspace jail per agent: `ls/cd/pwd/tree/read/write/find/stat` (docs/DESIGN-FS.md) |
| Multiplexer | tmux (external dep) | bundled **psmux** (pure Rust, loopback daemon) + `psmux.ps1` (pure PowerShell) — see docs/DESIGN-PSMUX.md |
| Updater | none | `chh update` from GitHub releases + **popup button**; `.old` rollback, SHA256SUMS verification (docs/UPDATER.md) |
| CPU | fixed polling | hidden-tab capture paused, slower safety intervals, 250 ms settle on long runs, event-driven capture, batched hub writes |

## What's new in v1.1

| Area | v1.0 | v1.1 |
| --- | --- | --- |
| Service worker | **load error** — `importScripts('compat.js', …)` resolved against `background/`, where the file does not exist (Chrome status code 15 on every OS) | fixed to `../compat.js`; Firefox event-page path fixed too (`guard/guard.js`); every manifest ref verified present |
| Setup | token + port typed by hand into the popup | **zero-config**: the native host answers a `hello` frame with the token/port the installer wrote; the extension links itself (Advanced panel still allows overrides) |
| Multi-machine | one hub, one machine | **LAN mesh auto-discovery** — hubs broadcast UDP beacons, link on sight (tie-break dialer), and route frames between machines as `name@hub` (docs/DESIGN-MESH.md) |
| Popup | plain form UI | **HUD redesign**: live link status with glowing indicator, AGENTS/MSGS/MESH resource chips, quest-style pending-command card, peer list, session key, friendly stateful updater |
| Updater button | text status line | one-tap flow: check → "vX available + notes" → progress → done, with restart hints (docs/UPDATER.md) |

Everything security-relevant from v1.6 is preserved: approval-gated runs
(Ask/Auto), the 15-rule guard, timeout clamps, constant-time token auth,
loopback-only listeners, double redaction, @@FILE popup offers, and the
"the hub can never reach the native host" invariant.

## Install

**Linux / macOS** (from this directory):

```sh
scripts/install.sh          # binaries -> ~/.local/bin, native-host manifests for
                            # Chrome/Chromium/Edge/Brave/Firefox, token, services
```

**Windows** (from this directory, no admin needed — HKCU only):

```
scripts\install.cmd         # or: powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

The Windows installer writes registry manifests for Chrome, Edge, Brave and
Firefox, puts `psmux.ps1` on the machine, schedules the hub at logon, and
uses the same extension.

Then load the extension: `chrome://extensions` → Developer mode → *Load
unpacked* → select `extension/`. Firefox:
`about:debugging` → *Load Temporary Add-on* (see `extension/manifest.firefox.json`,
which carries the gecko id + event-page background). The extension ID is
pinned by the `key` in the manifest, so the native-host allow-list works out
of the box on every machine.

From v1.1 there is **nothing else to configure**: the extension asks the
native host for the hub token/port itself and links automatically. Windows
may show a one-time firewall prompt for the hub's LAN mesh port (48443) —
decline it if you only use one machine, allow it if you want the hubs on
your network to find each other.

Prebuilt Linux x86_64 binaries are in `bin/` (`chh`, `chh-hub`,
`chhmounh-host`, `psmux`, `eye`). For other platforms build once:
`cargo build --release --workspace` (Windows: add
`rustup target add x86_64-pc-windows-msvc`).

## Using it

```sh
chh chat                          # terminal chat with the browser AIs (default agent1)
chh chat --tap deepseek            # direct API-tap mode (SSE streaming, no browser)
chh chat --agent claude_agent      # talk to a different hub agent
chh chat --agent agent1@other-laptop  # …or to an agent on ANOTHER machine — the
                                      # hubs link themselves over the LAN
                                      # (docs/DESIGN-MESH.md)

chh fs ls | chh fs cd project      # sandboxed folder navigation (workspace jail)
chh fs read src/main.rs 0 400       # slices; write via stdin, sha256 reported

chh memory show agent1             # summary + recent events
chh memory compact agent1 --keep 200
chh memory recall agent1 "regex"   # summary + facts + matching events

chh traffic                        # hub metrics snapshot (frames, drops, queues)
chh traffic --watch 5              # live rates

chh update --check                 # compare against GitHub releases
chh update --set-repo you/chhmounh # point at YOUR repo, then:
chh update --yes                   # download + verify + atomic swap (keeps .old)
chh update rollback               # put the old binaries back
```

The legacy v1.6 tool names still work (`bbpage`, `bblock`, `board`,
`scope_gate`, `tokmeter`, …) — see docs/PORTS.md for the `bb` → `chh` map.

## Build & test

```sh
cargo build --release --workspace    # chh, chh-hub, chhmounh-host, psmux, eye
cargo test --workspace               # 96 tests (v1.1: +mesh +hubinfo)
node --test tests/*.test.js          # 71 extension-module tests
./target/release/chh --selftest      # 17 tool selftests
./target/release/psmux --selftest
./target/release/chhmounh-host --selftest
npm run check                        # node --check every extension JS
```

Performance (same machine, same harness as v1.6 — docs/PERF.md):
startup→pong 1.11 ms, full `echo` run 5.45 ms, hub routing 30,375 msg/s,
hub RSS 1.77 MB, chh-hub idle CPU 0.

## Layout

```
extension/        Chrome/Edge/Brave + Firefox manifests, background, content,
                  adapters (chatgpt/claude/gemini/arena), guard, popup
bridge/           chhmounh-host: native messaging host (Rust)
                  mux.rs = tmux|psmux|plain backends, platform.rs = OS layer,
                  update.rs = updater frames, hubinfo.rs = zero-config hello
                  frames (hub token/port/agents/mesh to the extension)
hub/              chh-hub: loopback WebSocket router + traffic metrics + memd
                  + mesh.rs = LAN auto-discovery between hubs (v1.1)
tools/            chh: the CLI — chat, memory, fs, traffic, update + the
                  v1.6 toolset (bbpage bblock bbjob board scope_gate ...)
psmux/            psmux (Rust, pure std) + psmux.ps1 (PowerShell fallback)
eye/              screen-eye (screenshot + OCR)
scripts/          install.sh, install.ps1/.cmd, systemd/launchd/task files
tests/            node --test suites for the extension modules
benchmarks/       bench2.py + microbench.py + captured JSON reports
docs/             RESEARCH.md, DESIGN-*.md, UPDATER.md, PERF.md, CONTRACT.md, PORTS.md
bin/              prebuilt linux x86_64 release binaries
```

## Security model (carried over, extended in coverage)

- Every command run — page-originated **or hub-originated** — passes the same
  router: guard verdicts, Ask/Auto approval, claimed ids, 1–900 s clamps.
  The hub never talks to the native host directly.
- chh-hub and psmux are loopback-only, token-authenticated (constant-time
  compare), and reject duplicate agent names.
- memcap never backfills page history; secrets are redacted twice before
  storage (page and hub); the memory system redacts again at write.
- A page cannot trigger a file write: @@FILE blocks only create popup
  offers; the savefile layer re-validates site allow-list, path parts, size
  and sha. `chh fs` confines every path to the agent's workspace root.
- The updater verifies SHA256SUMS.txt when the release carries it, refuses to
  apply from an unconfigured placeholder repo, and always keeps `.old`
  rollback copies.

## Known limits (honest list)

- Windows support is source-complete and ships an installer, but the Rust
  binaries must be cross-compiled or downloaded from a release (no .exe in
  this zip); on machines without them the bridge falls back to the plain
  backend and psmux.ps1. PowerShell markers are implemented but untested on
  real Windows (docs/DESIGN-PSMUX.md).
- `chh chat --tap` needs API keys (~/.config/bb-aitap.json); the browser
  path needs you to be logged in to the chat sites.
- Firefox event-page backgrounds are slightly different from service
  workers (no `importScripts`); compat.js + the importScripts guard handle
  it, but daily-drive it before relying on it.
- psmux sessions are piped (no PTY): interactive full-screen programs
  (top, vim) behave as if piped — use the tmux backend for those on
  Linux/macOS.
