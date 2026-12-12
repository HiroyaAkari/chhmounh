# Chhmounh_V1 traffic system — design

"Traffic" = every byte that moves between the terminal, the hub, the
extension and the AI pages. The design goal: make the path **fast and
reliable under load**, observable, and CPU-cheap when idle.

## The four legs

```
 chh chat / CLI ──WS──> chh-hub ──WS──> extension worker ──tabs──> AI page
        (1)                (2)                (3)                 (4)
                                    │
                                    └─ native frames ──> chhmounh-host ──> mux ──> shell
```

1. **CLI leg**: `chh chat` keeps ONE logged-in WS connection; frames are
   newline-JSON; read timeouts are heartbeat ticks, not failures.
2. **Hub leg**: loopback-only, token (constant-time), batching writer
   (≤64 frames / ≤512 KiB per write syscall), 30 s pings, per-agent
   registry persisted to status.json.
3. **Extension leg**: service worker (Chromium) / event page (Firefox);
   offline queue is bounded (100 frames, drop-oldest) with
   **full-jitter exponential reconnect** (1 s → 30 s, ×2, ×[0.5,1)) so a
   hub restart does not cause a reconnect thundering herd.
4. **Page leg**: MutationObserver-driven capture (the interval is only a
   safety net, 1800 ms, skipped while the tab is hidden); chat replies
   stream as deltas while the model types, then one final frame.

## Chat protocol (new in v1.0)

```
CLI -> hub     {"kind":"msg","to":AGENT,"id":"chat-N","origin":"chat",
                "payload":{"t":"chat","text":...,"reply":true}}
hub -> worker  same frame (validated: text ≤ 4000, tab optional)
worker -> page {type:'bb:chat-send', id, text}
page  -> worker {type:'bb:chat-reply', delta:true|false, text}   (deltas ≤ 4000)
worker -> hub   {"to":from,"id":chat-N,"payload":{"t":"chat-delta"|"chat-reply","text":...}}
hub   -> CLI    routed send frame with the same id
```

Reliability: 300 s deadline per exchange, dedupe of identical deltas, the
final `chat-reply` wins over deltas, nack/error frames surface in the
terminal, and every prompt/reply is recorded in the memory transcript.

## Backpressure (priority classes)

Per-connection outbound queue depth is tracked exactly (writer decrements
per drained frame; heartbeat pings count too — there is a regression test
pinning the arithmetic).

| depth | behavior |
| --- | --- |
| ≤ 1024 (QUEUE_SOFT) | everything delivered |
| > 1024 | `note` frames are dropped and counted (best-effort class) |
| > 4096 (QUEUE_HARD) | only `run-result` and `chat-reply` survive; senders get `nack: hub backpressure: agent queue saturated` |

Lossless classes by design: **run results** and **chat final replies**.
Deltas and notes are best-effort — dropping an old delta is safe because the
final reply supersedes it. To:"hub" mem-captures during buffer floods are
dropped past the same soft threshold instead of growing buffer.log.

## Metrics

The hub maintains atomics (frames/bytes in/out, routed, to_hub, nack,
dropped + drop kinds, peak queue depth, per-agent table, uptime) and writes
an atomic `traffic.json` snapshot every 30 s and on shutdown.
`chh traffic` prints it; `chh traffic --watch N` shows live rates.

## CPU posture

- Idle hub: accept-loop tick only; the memd tick is throttled to 5 s and
  gated by an in-memory byte counter; snapshot every 30 s. Measured idle
  CPU: 0.
- Bridge: adaptive polling 15 ms → 100 ms → 250 ms (after 5 s); no
  per-poll env parsing.
- Extension: observer-first; intervals are safety nets and sleep while the
  tab is hidden.
- No compression on any leg: frames are ≤ 1 MiB on loopback, where
  compressing costs more CPU than the loopback saves.

## Measured (bench2.py, this build)

| metric | value |
| --- | --- |
| startup → pong | 1.11 ms (median) |
| steady ping/pong (64 B) | 1.08 ms |
| full `echo` run | 5.45 ms (median) |
| hub routing | 30,375 msg/s (2000 frames, 0.066 s) |
| hub RSS | 1.77 MB |
| hub idle CPU | 0 |

## Failure semantics

- CLI lose hub → error printed, reconnect on next send, exit 1 on login
  failure.
- extension lose hub → bounded offline queue, jittered reconnect, queue
  flushed newest-first after login-ok (drop-oldest under pressure).
- hub lose agent → sender gets `nack: agent was offline` (kept wording).
- page never answers → 300 s timeout in `chh chat`, surfaced in the
  terminal; the exchange is still recorded as a prompt event.
- any leg drops → visible in `traffic.json` (`dropped`, `drops_note`,
  `drops_mem`, `max_queue`) and in the hub's messages.log `drop` events.
