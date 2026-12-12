# Chhmounh_V1 memory system — design

Goals: nothing is ever lost, recall is instant, CPU cost is ~zero at idle,
and no model is required for the core loop (one is optional for better
summaries).

## Layout (~/.chhmounh/memory/, env CHH_MEMORY_DIR)

```
transcript/<agent>.jsonl   append-only event log; NEVER rewritten in place
facts/<agent>.jsonl        durable, distilled facts (human/agent curated)
summary/<agent>.md         rolling compacted summary (regenerated)
archive/<agent>-<ts>.jsonl raw events folded into a summary (moved, kept)
ingest.offset              how far `memory tick` has consumed messages.log
```

## Event shape

One JSON object per line in the transcript:

```json
{"ts":"2026-12-11T12:00:00Z","agent":"agent1","kind":"prompt",
 "text":"...redacted...","meta":{"src":"chat"}}
```

kinds: `prompt`, `reply`, `run`, `note`, `limit`, `error`, `handoff`,
`chat`, `compact`. Every writer redacts before the write (the same rules
the hub uses), and clamps text to 4000 chars.

Three sources feed the transcript:
1. `chh chat` records every prompt/reply live (meta.src=chat).
2. `chh memory add AGENT KIND TEXT` for manual/agent events.
3. `chh memory tick` ingests the hub's `messages.log` JSONL (offset-tracked,
   rotation-safe: a smaller log resets the offset) — so all routed traffic
   becomes memory without touching the hub's hot path.

## Compaction

`chh memory compact AGENT [--keep N=400] [--ai PROVIDER] [--force]`

- Trigger: events > keep (or `--force`); the nightly `chh memory tick`
  compacts past `3 x keep` (see the systemd timer / Task Scheduler job the
  installers register; macOS gets a cron-style note).
- Split: head (older) / tail (kept).
- Digest: `--ai deepseek` produces a proper LLM summary; otherwise a
  deterministic heuristic (user prompts kept to 120 chars, replies to 100,
  consecutive duplicates collapsed — zero model cost, fully offline).
- The head is moved verbatim to `archive/<agent>-<ts>.jsonl` — nothing is
  ever deleted (the append-only invariant survives compaction, matching the
  research pattern that compaction must never erase the transcript).
- The transcript is atomically rewritten to `compact` pointer event + tail
  (temp file + rename; the archive already holds the head).
- The new `summary/<agent>.md` = fresh digest + the prior summary below it;
  prior summaries remain visible inside the file's history section.

## Recall

`chh memory recall AGENT [REGEX]` prints: summary head (14 lines), all
facts, then up to 40 matching events newest-first. `show AGENT [N]` prints
the summary + last N events. `ls` lists per-agent sizes.

## Why JSONL (and not SQLite/vectors)

- Append-only files survive crashes mid-write (a torn line is skipped, never
  corrupts).
- `grep`/`jq`/`wc -l` work directly — the agent can self-serve memory with
  tools it already has.
- Zero CPU at idle; compaction is the only O(n) pass and it is trigger-gated.
- No model needed; the AI digest is an optional quality upgrade.

## Numbers (this build)

- selftest: 18 events + redaction + facts + compact(keep=4) + archive + recall ≈ instant
- `memory tick` on a 10k-line messages.log: one sequential scan, offset updates atomically.

## Guarantees

- Redaction before persist (secrets never hit disk in clear).
- The transcript is append-only; compaction moves (never deletes) — the
  archive + tail + pointer always reconstruct the full history.
- Caps: 4000 chars per event text; archives keep full fidelity of what was
  already capped at capture time.
