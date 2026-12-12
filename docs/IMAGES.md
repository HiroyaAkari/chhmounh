# The photo path (v1.6) — sending images through the bridge

**The problem being fixed:** in v1.5 the bridge could only move text. When
the AI wanted to *look at* something — a screenshot, a photo, a terminal
state — the picture had to leave the system and be pasted into a chat by
hand, and none of the layers (native host, hub, tools) had an image payload.

v1.6 gives every layer of the bridge an image path. **The `extension/` folder
is untouched byte-for-byte** (its text-only payload contract with the chat
tabs stays exactly as it is), so the image path lives entirely on the Rust
side, where it is useful today.

## Layer by layer

| Layer | v1.5 | v1.6 |
|---|---|---|
| Native messaging host (`browserbridge-host`) | `run/ping/save/stop`, `save` content text-only | + **`snap` frame**: `{type:"snap", id, site, path, mime?, content:<base64 or data-URL>}` → saved through the full savefile security model (site allow-list, path-part checks, 20 MiB cap, sha256, temp→verify→backup→rename, symlink refusal), reply `{type:"snap-ok", path, bytes, sha256, mime}` |
| Hub (`bb-hub`) | text payloads only | + **`shot` payload**: `{"kind":"msg","to":"hub","id":I,"payload":{"t":"shot","mime":"image/png","data_b64":"..."}}` → hub decodes, stores under `<memd-run>/shots/shot-<ts>-<from>.<ext>`, logs a `shot` event, acks `{t:"shot-ok", path, bytes}`; invalid base64/unsupported mime/too big (>8 MiB) → `{t:"shot-error"}` |
| Tools (`bb`) | — | `chh img convert/info/crop/b64`, `chh shot`, `chh cloudeye add/ask/zoom/show/list/clean` |
| AI taps (`bbaitap`) | — | vision requests: base64 `image_url` parts, auto-downscale/JPEG conversion, 12 provider taps |
| eye (screenshots) | gdbus + tesseract + ffmpeg crop | unchanged capture; crops/downscales now possible without ffmpeg via `chh img` |

## End-to-end: "AI, look at this photo"

```sh
# 1. capture (if it is a screen): the eye tool or any PNG/JPEG on disk
bb shot                       # → id, orig path, jpg path (pure-Rust JPEG q82)
bb shot --ask grok            # capture + describe via a vision tap

# 2. store + ask later
bb cloudeye add shot.png --describe --site mistral --model pixtral-12b-2409
bb cloudeye ask ce-20260101-101010-ab12 "what error is shown?"
bb cloudeye zoom ce-20260101-101010-ab12 100 200 300 300   # crop + re-ask

# 3. push a photo through the hub (stored + acked; any hub client can fetch it)
echo '{"kind":"msg","to":"hub","id":"p1","payload":{"t":"shot","mime":"image/png","data_b64":"..."}}' | ...your ws client...

# 4. push a photo to the native host (same security model as @@FILE saves)
{"type":"snap","id":"n1","site":"deepseek","path":"shots/case.png","content":"<base64>"}

# 5. ask a vision model directly about any image
chh aitap ask qwen "read the code in this photo" --image photo.png --model qwen-vl-max
```

## Why the extension stays text-only

The extension's hub payload set (`prompt/run/open/note`) is a frozen contract
(see docs/CONTRACT.md): the background worker validates payload kinds and
refuses anything else, and content scripts would need new UI to display an
image inside a chat tab. Touching it would change behavior the user asked us
not to change. Instead:

- the hub **stores** incoming photos and acks them, so photos reliably reach
  disk through the bridge even while tab delivery needs an extension update;
- the native host accepts `snap` frames, so a future extension build (or any
  local process speaking native messaging) can push photos with **zero Rust
  changes**;
- the AI taps give the agent direct vision today, without a browser tab in
  the path at all.

## Image discipline (security)

- Hub shots: decoded bytes ≤ 8 MiB, mime allow-list (png/jpeg/webp/gif),
  filename derived from a sanitized client name + timestamp (no user strings
  in paths), stored inside the memd run dir.
- Host snaps: the full savefile model applies to the decoded bytes — same
  site allow-list, path-part validation, symlink refusal, size cap, sha
  verification, audit log (`REFUSED-SNAP` lines for rejected frames).
- Vision parts: images are converted locally (never executed), downscale to
  ≤1568 px longest edge before upload, and data URLs are built in-process.

## Tests

- bridge: `snap` selftest matrix (save, data-URL, bad base64, traversal
  refusal, site refusal, binary round trip) + integration suite unchanged.
- hub: `shot_frames_are_stored_and_acked` integration test (store + ack +
  invalid-base64 rejection) and b64 decoder round-trip unit tests.
- aitap: vision request shape + a fake-provider e2e test carrying an image
  part.
