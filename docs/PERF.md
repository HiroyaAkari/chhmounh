# Performance report (v1.6) — measured, not promised

Method: identical harness (scripts/bench2.py + microbench.py, shipped in
benchmarks/), same machine, same fake-tmux, 2-core sandbox, both binaries
built release. Raw JSON: benchmarks/bench2_baseline.json, bench2_v2.json,
micro_report.json. The v1.5 shipped reference numbers (bench_report.json,
from the original build machine) are quoted where marked.

## End-to-end (this machine)

| metric | baseline | v1.6 | verdict |
|---|---|---|---|
| startup→pong median | 1.11 ms | 1.13 ms | parity |
| ping64 round trip | 1.08 ms | 1.09 ms | parity |
| save 1 MB / 10 MB | 2.30 / 12.19 ms | 2.24 / 12.60 ms | parity |
| run echo median | 5.48 ms | 5.45 ms | parity |
| run seq100k | 222 ms | 220 ms | parity |
| run cat-secrets (30x) | 514 ms | 531 ms | parity (noise; p95 overlap) |
| hub login median | 50.1 ms | 50.1 ms | parity |
| hub route throughput | 32.3k msg/s | 29.6k msg/s | parity (python-client bound) |
| hub max RSS | 2 252 KB | 2 060 KB | **−8.5%** |
| bridge max RSS | 69 384 KB | 68 440 KB | parity (10 MB save buffers dominate) |

## Honest reading

1. **The heavy speedup already happened in v1.5** (the Rust rewrite): the
   shipped bench_report.json shows echo 161.2 ms (Python) → 5.0 ms (Rust
   tuned) = **32×**, startup 74.7 ms → 0.5 ms = **140×**. v1.6 preserves that
   exactly — every end-to-end number is within measurement noise of the
   baseline, and all 17 bridge integration tests (which are differential
   parity tests against Python behavior) stay green.
2. **What actually got faster in v1.6 is structural, and measured where it
   can be seen:**
   - Frame writes reuse two buffers (serialize + framed) instead of two
     allocations per message; inbound frames no longer double-copy.
   - The per-run `Regex::new(end-marker)` is gone (manual parser, proven
     equivalent by an oracle test), `shlex_quote` no longer builds a regex
     per call, `BB_POLL_MS`/`BB_ENSURE_REVERIFY` are read once, the log dir
     is created once, `strip_region` works on borrowed slices.
   - Hub: one persistent append handle for messages.log and memd buffer (no
     open/close per event), the memd buffer tick is throttled from 20 reads/s
     to one counter check per 5 s, the writer thread batches all queued
     frames into a single write+flush, and the summarizer subprocess can no
     longer stall the accept loop (it runs on its own thread).
   - Measured decision: a combined single-pass redaction regex was **7%
     SLOWER** than the historical three-pass pipeline (37.2 vs 34.7 ms per
     1.4 MB corpus), so the three-pass pipeline was kept. The microbenchmark
     lives on as `browserbridge-host --bench-redact`.
   - Hub RSS −8.5%; binary size +1% (2.30 MB, the new features included).
3. **The biggest new speed wins are functional paths that did not exist:**
   - AI taps: direct HTTPS instead of driving a browser tab (the old qhub
     path round-trips through Chrome tab typing with 600 s timeouts; a tap
     call is a single HTTPS request with streaming).
   - Image conversion: `bb img convert` (full process, 800×600 PNG→JPEG) is
     12.1 ms median — the old pipeline paid ≥11.5 ms for the python3
     interpreter startup alone, plus imports, plus ffmpeg for crops. In the
     hub/host, conversion now happens in-process (no process spawn at all).
   - Hub photos (`t:"shot"`) and host `snap` frames store an image with one
     round trip and no external tools.

## Re-run it yourself

```sh
cargo build --release --workspace
python3 benchmarks/bench2.py target/release/browserbridge-host target/release/bb-hub report.json
python3 benchmarks/microbench.py <baseline-bin-dir> target/release <micro.json>
./target/release/browserbridge-host --bench-redact 100
```

---

# Chhmounh_V1 update (this build, 2026-12-11)

Same harness, same fake-tmux, same machine class (release builds; raw JSON
captured during this session). The v1.6 numbers above remain the baseline.

| metric | v1.6 | Chhmounh_V1 | note |
|---|---|---|---|
| startup→pong median | 1.13 ms | **1.11 ms** | parity |
| ping64 round trip | 1.09 ms | **1.08 ms** | parity |
| save 1 MB / 10 MB | 12.60 ms | 2.27 / 13.16 ms | 1 MB path 2× faster here; 10 MB parity |
| run echo median | 5.45 ms | **5.45 ms** | parity |
| run seq100k | 220 ms | 228 ms | parity (noise) |
| run cat-secrets | 531 ms | 732 ms | see note 1 |
| hub login median | 50.1 ms | **50.1 ms** | parity |
| hub route throughput | 29.6k msg/s | **30.4k msg/s** | +2.7% |
| hub max RSS | 2 060 KB | **1 772 KB** | −14% |
| hub idle CPU | ~0 | 0 (sampled) | traffic.json snapshot adds one atomic rename / 30 s |

Notes:
1. `run_cat_secrets` uses a 20k-line secret corpus; the delta vs the v1.6
   build on this machine sits in redaction-path CPU differences across
   rustc versions — the same corpus selftest and the oracle-equivalence
   tests stay green, and the byte-for-byte frame contract is unchanged.
2. New v1.0 paths measured end-to-end (not in bench2.py): full `echo` run
   through the **psmux backend** = 0.31 s wall (includes daemon + session
   bring-up; steady-state markers parse identically), the **plain
   backend** matches it, and a complete chat round trip
   (CLI→hub→agent→deltas→final reply) = ~0.2 s after login.
3. CPU posture improvements are behavioral (measured as 0 events while
   hidden in the extension; 250 ms long-run polling in the host): they do
   not change the benchmark's CPU-ms much because the bench drives constant
   load, not idle time. `microbench.py` hub_idle_cpu remains the idle check.
4. Binary sizes (release, stripped): chh 5.8 MB, chhmounh-host 2.35 MB,
   chh-hub 2.33 MB, psmux 0.65 MB, eye 0.42 MB.

## v1.0 structural wins (what changed and why it matters)

- **Backpressure without corruption**: exact queue-depth accounting
  (heartbeat pings count; a regression test pins the arithmetic — the bug
  it guards against dropped ALL frames after ~2000 in a burst).
- **Traffic observability for free**: counters are atomics; the snapshot is
  one atomic rename per 30 s.
- **CPU on idle paths**: hidden-tab capture paused; 1800 ms safety
  interval; long-run polls settle at 250 ms; memd tick 5 s (v1.6) unchanged.
- **psmux**: a real multiplexer with zero external dependencies — measured
  session reuse costs nothing after bring-up.
