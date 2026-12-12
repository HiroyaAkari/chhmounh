# BrowserBridge CONTRACT v1.3

This is the current, complete contract. It supersedes earlier `@@KEY`, `@@TO-as-command`, ES-module, adapter-translation, and `com.sessionguard.bridge` drafts.

## Frozen decisions

- **D4:** Every JavaScript file beneath `extension/` is a classic-script UMD module: CommonJS `module.exports` for Node tests and `globalThis.BB.<name>` in the browser. The MV3 worker is classic and uses `importScripts`; no `import` or `export` appears in extension source.
- **D8:** `BB.router.createRouter({sid, guard, native:{send}, reply, notify})` is in `extension/background/router.js` and returns `request`, `approve`, `skip`, `setMode`, `stop`, `onNative`, and `getState`.
- **D9:** The manifest permissions are exactly `nativeMessaging` and `storage`. Host coverage is exactly `https://claude.ai/*`, `https://chatgpt.com/*`, and `https://gemini.google.com/*`. No notifications permission is used.
- **D11:** The Native Messaging host is `com.browserbridge.bridge`.
- **D13:** The router passes the guard module through unchanged and calls `guard.check(req.body, req.mode)`. Its result has exactly `{hardStop, reason}`. A hard stop or guard failure is held in both Ask and Auto until `approve(id)`; `skip(id)` replies blocked.
- **D14:** Timeout defaults to 120 seconds and is clamped to `[1, 900]` in both parser and router before native dispatch.
- **D15:** `request()` claims an ID immediately after accepting a nonempty request. A duplicate is dropped without a second tab reply, including while the original is in flight.
- **D16:** Delivery artifacts use `END-OF-FILE <path> <line count>` footers outside executable/JSON syntax. No chat UI text is copied into source files.
- **D17:** Test invocations use an explicit glob, for example `node --test tests/*.test.js`; never a bare tests directory.

## Module map

| Path | Browser global / Node API |
|---|---|
| `extension/content/parser.js` | `BB.parser.parseMessage(preTexts, key)`; compatibility `parse(text, opts)` |
| `extension/content/format.js` | `BB.format.formatResult(result)`, `BB.format.formatHandshake(key)` |
| `extension/background/router.js` | `BB.router.createRouter(deps)` |
| `extension/guard/guard.js` | `BB.guard.check(body, mode)` |
| `bridge/bridge.py` | Native Messaging stdio host |

## Command grammar

A command is exactly one closed fenced block:

```text
```
@@RUN key=<session-key> id=<non-negative integer> timeout=<seconds> mode=<lines|script>
<command body>
@@END
```
```

`agent=` is tolerated for compatibility but does not authorize execution. Header keys are case-insensitive, spaces around `=` and CRLF are accepted, `timeout` defaults to 120 and clamps to 1–900, and `mode` defaults to `lines`. `@@TO` and `@@FROM` are phase-3-only envelopes and never executable.

`parseMessage(preTexts, key)` returns:

```js
{ status: 'ok'|'none'|'multiple'|'invalid', block?, reason? }
```

An ok block is `{kind:'RUN', id, mode, timeout, body}`. Wrong-key/no-command is `none`; multiple RUN blocks is `multiple`; malformed headers, missing terminator, bad id, or missing key is `invalid`.

## Result grammar

```text
@@RESULT id=<id> status=<status>[ exit=<code>][ time=<value>][ cwd=<path>]
<output>
@@END
```

The formatter also accepts legacy `durationMs` and emits `duration=<n>ms` for compatibility. Output trailing newlines are removed. Output above 8192 UTF-8 bytes retains the tail on a character boundary and prepends a dropped-byte marker.

## Router behavior

`request({id, tabId, body, timeout, mode})` is asynchronous. It rejects empty bodies, silently drops a duplicate claimed ID, calls `guard.check(body, mode)`, then:

| Condition | Result |
|---|---|
| guard hard stop or guard exception/rejection | held as `asking`, reason shown, no native dispatch |
| router Ask mode | held as `asking` |
| router Auto mode, clean request | dispatched or FIFO queued |

At most one native run is active. The native run record is:

```js
{ v: 1, type: 'run', sid, id, mode: 'lines'|'script', timeout, body }
```

`approve(id)` dispatches one held request. `skip(id)` returns a blocked result to its originating tab. `stop()` clears pending/queued work, sends `{v:1,type:'stop'}`, and holds later work until an approval releases the latch. `onNative()` handles `started`, `needs-user`, `result`, `error`, `log`, and `pong`.

## Guard table

| Rule id | Required stop |
|---|---|
| `rm-root` | recursive force delete of `/`, `~`, `$HOME`, or top-level system paths |
| `mkfs` | filesystem/partition tooling |
| `dd-device` | `dd` to a block device |
| `remote-shell` | `curl`/`wget` output piped to an interpreter |
| `power` | shutdown, reboot, poweroff, halt, init 0/6 |
| `fork-bomb` | shell fork bomb |
| `etc-write` | writes under `/etc` |
| `rm-no-preserve-root` | `rm --no-preserve-root` |
| `chmod-root` | recursive permission/owner changes on system roots |
| `device-redirect` | redirect to a block device |
| `kill-all` | kill-all process commands |
| `secret-exfil` | credential material plus network command |
| `protected-file` | protected system files, authorized_keys, cron |
| `git-force-push` | forced main/master rewrite |
| `read-only` | mutations in read-only modes |

## D13–D15 closure

The current router calls the direct guard signature, holds hard stops and guard failures, clamps router timeouts, and claims accepted IDs before queueing. The deterministic router tests are green for these cases.

## v1.5 additions: bb-hub, relay, capture, limits, file offers

These layers sit beside the native-run contract. The invariant: **the hub cannot reach the native host**. Hub-originated runs re-enter the same `router.request` path (guard + Ask/Auto + timeout clamps) as page-originated runs.

### Hub wire protocol (`hub/`, port 8788, loopback only)

- Login: first frame must be `{"kind":"login","name":"<agent1..20|cli>","token":"..."}`. Token comparison is constant-time. Replies: `{"kind":"login-ok","hub":"bb-hub"}` or `{"kind":"error","error":"hub rejected the login[...]"}`.
- Deliver: `{"kind":"send","from":F,"id":I,"payload":P}` to a logged-in agent.
- Agent→X: `{"kind":"msg","to":X,"id":I,"origin":"r:hub:<tab>"|"mem:<site>","payload":P}`. `to:"hub"` lands in the memd capture instead of a client.
- Offline target: sender gets `{"kind":"nack","to":X,"reason":"hub queued it: agent was offline"}`.
- Detector status: `{"kind":"status","state":"ok|warn|limit","note":"≤120 chars"}` updates status.json (`online,last_seen,state,note,det_seen`) and, on an ok→warn/limit transition, fans out `{"kind":"send","from":"hub","id":"hb-N","payload":{"t":"note","text":"AUTO-HANDOFF from <agent>: <state> <note>"}}` to all other online agents.
- Events: `messages.log` JSONL `{"ts","ev":"connect|disconnect|fwd|status|handoff|memd_*",...}`.
- Payload kinds accepted by the extension: `prompt` (text≤1500, optional tab), `run` (body≤1500, timeout 1–900, mode lines|script), `open` (allowed-site URLs only), `note` (text≤1500). Anything else is refused with `unknown payload kind`.

### memd capture rules

- `disable` switch file stops capture entirely; `nosum` stops chunk building.
- Capture redacts before storage: private keys, `authorization: bearer`, `password/secret/token/api-key = value`, `key=<value>`, 32+ hex runs.
- Flush: buffer ≥ 12 KB or idle ≥ 10 min → redacted chunk `c<ms>-<pid>.txt` in `pending/`; optional `MEMD_CMD` summarizer replies `{"modes":{mode:{short,long_add}}}` → `short` appends to `modes/<mode>/short-term.md`, `long_add` to `long-term.md`; `apply-compact` archives the old long-term first.

### Extension additions

- `background/hub-bg.js`: WebSocket client, bounded queue (100 frames, newest-first flush), reconnect backoff 1s→30s.
- `content/memcap.js`: claude.ai only, 3s poll over the newest 30 messages, **no history backfill**, redacts keys/long hex/code blocks before `{type:"bb:mem"}`.
- `content/limitwatch.js`: 5s scan, 2-scan confirm, 3-scan clear, 60s repeat, `{"type":"bb:limit","state","note"}`.
- `content/filecmd.js`: parses `@@FILE path=... [sha256=...] ... @@END` blocks and surfaces offers; a save happens only on a popup click, and the native host's savefile layer re-validates site/path/size/sha.
- Content scripts cover claude.ai, chatgpt.com, gemini.google.com and lmarena.ai (the last was in browser.js's allow-list since the MVP but missing from the manifest; now fixed).

### Reconstruction note

The live 5_system hub sources (hub.py/hub_auto.py/hub_mem2.py) were not present in the archive (only .pyc + logs). The Rust hub is a behavioral reconstruction from status.json samples, messages.log events, memd chunk/reply pairs, and strings embedded in the chhmuonh binary. `bb ask`, the relay origins (`r:hub:<tab>`, `mem:<site>`) and the handoff wording follow the live system exactly.

END-OF-FILE docs/CONTRACT.md

## v1.6 additions: AI taps, image frames, merged tools

Backward compatible with v1.3/v1.5 everywhere. `extension/` is untouched.

### Native host (`browserbridge-host` 1.6.0)

- New inbound message `{"type":"snap","id","site","path","mime?","content","sha256?"}`
  where content is bare base64 or a `data:<mime>;base64,<payload>` URL.
  The savefile security model applies to the decoded bytes (same site
  allow-list, path parts, 20 MiB cap, sha, temp→verify→backup→rename,
  symlink refusal). Replies: `{"type":"snap-ok","id","status","path","bytes",
  "sha256","backup","mime"?}` or `{"type":"snap-error","id","error"}`.
  Audit lines use the `REFUSED-SNAP` prefix. Reader-thread inline handling,
  same as `save`. `--bench-redact [iters]` runs the redaction microbenchmark.
- Perf notes: reused frame buffers (no per-message allocation), no per-run
  regex compiles (end-marker parser is oracle-tested), env caches, one-shot
  log-dir creation, borrowed-slice region stripping. `redact()` stays the
  three-pass pipeline (a combined single-pass was measured slower).

### Hub (`bb-hub` 1.6.0)

- New payload `{"t":"shot","mime","data_b64"}` on `msg/send` frames with
  `to:"hub"`: hub decodes (std alphabet, whitespace tolerated), stores to
  `<memd-run>/shots/shot-<YYYYmmdd-HHMMSS>-<from>.<ext>`, logs a `shot`
  event, and acks `{"kind":"send","from":"hub","id":I,"payload":{"t":
  "shot-ok","path","bytes","mime"}}`. Errors → `{"t":"shot-error","error"}`.
  Caps: 8 MiB decoded; mime allow-list png/jpeg/webp/gif. Filenames embed a
  sanitized client name — never raw user strings.
- `origin` from msg frames is now recorded in `fwd` log events (was dropped).
- messages.log and memd buffer.log use persistent append handles (format
  unchanged); memd buffer tick throttled to 5 s with an in-memory byte
  counter; real flushes run on their own thread; the per-connection writer
  batches queued frames (≤64 or ≤512 KB per flush). memd rules unchanged.
- `bb-hub` announces the bound port on stdout as well as stderr, and
  `--port 0` now announces the actual ephemeral port.

### AI taps (`bbaitap` 1.6.0, `bb aitap`)

- OpenAI-compatible chat completions taps: deepseek, qwen, mistral, kimi,
  glm, zai, grok, openai, groq, openrouter, ollama, custom (config file).
- Subcommands: `list | models [P] | ping [P] | ask P "..." [opts] | shot P
  --image F [--prompt S]`. Options: `--image` (repeatable, auto-downscale +
  JPEG q82 over 1568 px/3.5 MB), `--model --system --max-tokens
  --temperature --timeout --max-dim --stream --json --save --history`.
- Streaming = SSE `data:` lines, `choices[0].delta.content`; reasoning
  streams to stderr; reasoning-only replies fall back to the reasoning text.
- Retries: 429/5xx/timeouts twice (1 s, 2 s). Exit codes: 0/2/3/4/5.
- Config precedence: CLI > `~/.config/bb-aitap.json` (BB_AITAP_CONFIG) >
  env (per-tap, see docs/AITAPS.md) > built-ins. Keys never logged.

### Merged tools (bbtools 1.6.0)

- `bb img convert|info|crop|b64` (pure-Rust image pipeline; symlink-safe
  writes), `bb shot`, `bb cloudeye add|ask|zoom|show|list|clean`,
  `bb qhand run|ask|zoom|list` (nonce-marked UNTRUSTED summaries),
  `bb burp ping|pull|tool` (MCP-over-SSE; env QH_BURP/QH_BURP_SSE),
  `bb mem add|read|status|compact`, `bb batch`, `bb eyectl click|type|key`
  (/dev/uinput), `bb registry add|has`, `bb write`, `bb cases`.
- `bb doctor` additionally reports eye/aitap/hub checks.

---

# Chhmounh_V1 amendments (v1.0)

New frames and rules added on top of the v1.5/v1.6 contracts above. All
v1.6 invariants hold: approval-gated runs, guard verdicts, timeout clamps,
loopback-only listeners, constant-time tokens, the hub-never-reaches-host
invariant, double redaction.

## 1. New native-host frame types

- `{"type":"update-check","id":...}` →
  `{"type":"update-report","id":...,"status":"ok|up-to-date|update-available|error|confirmation-needed","current":...,"latest":...,...}`
  — the host spawns `chh update --check --json` and forwards the report.
- `{"type":"update-run","id":...}` → same report shape after
  `chh update --json --yes`.
- `run` frames gain nothing: the persistent session carries cwd naturally
  (`chh fs` is the guarded view; see docs/DESIGN-FS.md).

## 2. New hub payload kinds (validated by relay-bg.js)

- `chat`: `{t:'chat', text ≤ 4000, tab?, reply?}` — terminal chat lines from
  `chh chat`. Delivery mirrors `prompt` (explicit tab or first allowed
  tab). The content script answers with `bb:chat-reply` (delta or final),
  which the worker routes back to the sender as payload `t:'chat-delta'`
  or `'chat-reply'` with the same hub id.
- Delivery classes for backpressure (docs/DESIGN-TRAFFIC.md):
  run-result and chat-reply are lossless; note and mem are best-effort
  past queue thresholds (1024/4096).

## 3. Extension surface

- `compat.js` shim guarantees the `chrome` namespace on Firefox.
- `manifest.json` (Chromium family) pins the extension ID with an RSA `key`
  (id `dediondjoepcjcgoialbllbdlomfkedp`); `manifest.firefox.json` is the
  gecko variant (id `chhmounh@chhmounh.local`, event-page background).
- Popup messages added: `bb:update-check`, `bb:update-apply` (answered
  asynchronously by the update-report frame).
- Page→worker messages added: `bb:chat-reply` (delta/final).
- Native host name: `com.chhmounh.bridge`.

## 4. State layout (~/.chhmounh)

`token` (hub), `hub/` (status, messages.log, memd, traffic.json),
`memory/` (transcript/facts/summary/archive), `workspace.json`,
`update/` (config/stage/state), `psmux/` (daemon state), `logs/`,
plus the tool dirs (board, jobs, pages, locks, tokmeter, cloudeye, qhand,
scope, brain, mem, files). Env names: `CHH_*` preferred, all legacy
`BB_*` names still honored (CHH wins when both are set).

## 5. Multiplexer contract

The host drives tmux, psmux or plain through one argv surface (the exact
tmux subset); `CHH_MUX` forces, otherwise detect. Marker prefixes are
`<<CHH_S_*>>`/`<<CHH_E_*>>`; the pwsh dialect (Windows default) uses
Write-Output markers with `$LASTEXITCODE`/`$PWD`.
