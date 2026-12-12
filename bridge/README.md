# Chhmounh_V1 native messaging host (chhmounh-host) — Rust rewrite

Rust port of the Python native host (`bridge.py` + `savefile.py`) from the
original MVP, now cross-platform: `platform.rs` (home/temp/PATH/shell/marker
dialect), `mux.rs` (tmux | psmux | plain execution backends, CHH_MUX forces),
and `update.rs` (update-check/update-run frames that power the popup's
updater buttons). Protocol-compatible with the v1.6 frames plus the new
update frames. See docs/CONTRACT.md amendments.

```
extension/ (unchanged, Chrome MV3)      ──framed JSON stdio──▶  browserbridge-host (Rust)
                                                                ├── tmux driver (same subprocess API)
                                                                ├── redaction + truncation + logs
                                                                └── savefile (validated whole-file saver)
```

## Why Rust

| Aspect | Python host | Rust host |
|---|---|---|
| Startup (Chrome launches the host per connection) | ~35–60 ms interpreter + imports | ~1–2 ms static binary |
| 10 MB save frame (parse + sha256 + write + reply) | ~200–400 ms | see BENCHMARKS (≈10–20x faster) |
| Runtime dependencies | python3 on the target machine | none (single binary) |
| Host manifest `path` | absolute path to `bridge.py` | absolute path to the binary |
| Behavior | reference | 15/15 differential parity scenarios byte-identical (mod timing fields) |

## Build

```bash
cargo build --release          # produces target/release/browserbridge-host
cargo test                     # 13 unit + 20 end-to-end tests (uses bundled fake-tmux, no real tmux needed)
cargo run -- --selftest        # 25 savefile security checks (mirrors savefile --selftest)
cargo run -- --version
```

## Install as the Chrome native host

1. Build: `cargo build --release`.
2. Copy `com.browserbridge.bridge.json.template` to Chrome's native-messaging-hosts
   directory:
   - Linux: `~/.config/google-chrome/NativeMessagingHosts/`
   - macOS: `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/`
   - Windows: `HKCU\Software\Google\Chrome\NativeMessagingHosts\`
3. Replace `REPLACE_WITH_ABSOLUTE_BINARY_PATH` with the absolute path of
   `target/release/browserbridge-host` and the extension ID as before.
4. Real tmux must be installed (`tmux -V`). The host name stays
   `com.browserbridge.bridge`.

## Environment variables (same as Python, plus new ones)

| Var | Meaning | Default |
|---|---|---|
| `BB_SESSION` | tmux session name | `browserbridge` |
| `BB_LOG_DIR` | where run logs are written | `~/.browserbridge/logs` |
| `BB_POLL_MS` | pane-poll cadence override (ms) | adaptive: 15 ms for the first 250 ms after dispatch, then 100 ms (Python parity: set `BB_POLL_MS=100`) |
| `BB_FAKE_STATE` | (fake-tmux only) state dir for tests | `/tmp/bb-fake-tmux` |

## Improvements over the Python host (behavior-preserving unless noted)

1. **Adaptive polling** (`BB_POLL_MS` unset): quick commands return in ~15–30 ms
   instead of ~100–120 ms, with the classic 100 ms cadence afterwards.
2. **Outgoing frame byte cap**: Chrome silently DROPS any host message >1 MB.
   The Python host can emit oversized `output` and the extension would hang
   forever waiting. The Rust host caps result output at 512 KB (tail kept,
   `truncated:true`, full log always on disk). Same shape, no silent loss.
3. **Lossy UTF-8 capture**: a pane emitting invalid UTF-8 crashes the Python
   host's capture (`UnicodeDecodeError` → error result); the Rust host replaces
   bad bytes and keeps the run alive.
4. **Robust framing**: partial payloads/EOF handled without desync; invalid
   frames produce an `error` frame and the host keeps serving (tested).
5. **Single static binary**: no Python runtime, no interpreter startup on every
   Chrome connection.

## Security parity (unchanged policy)

- Same redaction regex set (private keys, bearer headers, keyword=value secrets)
  — including the Python quirk that quoted values right after `=` are not rewritten.
- Same output truncation (head 100 + tail 400 lines) and full-log path.
- Same savefile checks: path parts, `..`/absolute/tilde/backslash/NUL refusal,
  site allow-list (`zai/mistral/qwen/deepseek`, overridable via
  `~/Claude/.runtime/save-sites.json` with mtime-cached reload), symlink
  refusal at every level, sha256 verify before and after the atomic
  temp→backup→replace write, 20 MiB cap, audit log.
- Same timeout clamp (1–900 s), stop support, needs-user prompt detection
  (password / y-N confirm / stall).

## Upstream bug found during differential testing

`bridge/selftest.py` case 7 expects `truncated=true` for `seq 1 300`, but
`bridge.py`'s `truncate()` keeps output ≤ 500 lines untouched — the case FAILS
even with the project's own shim (`BB_FAKE_TMUX=1 python3 selftest.py` →
`SELFTEST FAILED 9/10`). The Rust host preserves the host behavior and the
Rust test suite uses `seq 1 600` instead. Worth fixing upstream in selftest.py.

## Files

- `src/main.rs` — host loop (reader thread + serialized run worker)
- `src/protocol.rs` — 4-byte LE framed stdio, 64 MiB cap
- `src/bridge.rs` — tmux driver, markers, prompt detection, logging
- `src/redact.rs` — secret redaction + truncation
- `src/savefile.rs` — validated file saver + `--selftest`
- `src/util.rs` — PATH lookup, shlex.quote, temp scripts, id semantics
- `src/bin/fake-tmux.rs` — deterministic tmux double for tests/benchmarks
- `tests/integration.rs` — 20 end-to-end tests driving the compiled binary
- `com.browserbridge.bridge.json.template` — updated host manifest
- `bin-prebuilt/` — release binaries built in this workspace
  (`browserbridge-host`, `fake-tmux`; rebuild with `cargo build --release`)
- `benchmarks/` — the parity harness (`parity.py`), benchmark harness
  (`bench.py`) and their raw outputs (`parity_report.json`,
  `bench_report.json`). Path constants at the top of each script point at
  this workspace's `bin-prebuilt/` and the uploaded Python tree — edit them
  if your layout differs.

## Full benchmark report

See `../BrowserBridge_Rust_Benchmark_Report.pdf` (10 pages: methodology,
verification matrix, 4 charts, full metric table, capability comparison,
upstream findings, reproduction instructions).
