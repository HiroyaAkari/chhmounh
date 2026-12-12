# PSMux — design

PSMux is Chhmounh_V1's bundled session multiplexer. It exists because
"compatible with every machine" cannot depend on tmux being pre-installed
(it is not, on Windows or most server images), and because the bridge needs
exactly one thing from a multiplexer: **a persistent shell session it can
type into and read back**.

## Shapes shipped

| layer | what | where |
| --- | --- | --- |
| `psmux` (Rust) | loopback daemon + piped sessions, tmux-subset CLI | this crate, pure std — builds on Linux/macOS/Windows with zero FFI |
| `psmux.ps1` | same CLI + same wire protocol in pure PowerShell 5.1 | for stock Windows boxes (bootstrap/manual use) |
| plain backend | the session shell itself as a piped child of the host | built into chhmounh-host; the fallback when no mux exists |

Selection (`CHH_MUX` forces; otherwise detect): tmux → psmux → plain
(Windows: psmux → plain).

## The tmux subset (all the bridge emits)

```
new-session -d -s NAME [-x N] [-y N] [--] ARGV...
has-session -t NAME            # exit 0/1
send-keys -t NAME [-l] [--] ...  # Enter / C-c / Escape / Tab special keys
capture-pane -t NAME -p [-J] [-S -]
kill-session -t NAME
list-sessions
kill-server / start / daemon [DIR] / --selftest
```

## Daemon

- One per user, TCP **127.0.0.1 only**, ephemeral port recorded in
  `~/.chhmounh/psmux/daemon.json` with a random token
  (`~/.chhmounh/psmux/token`, 0600). Same posture as chh-hub: loopback +
  constant-time token compare.
- Sessions are **piped child processes** (stdin/stdout/stderr piped, no
  tty). Output pumps into a bounded scrollback (512 KiB, front-dropped at
  newline boundaries, UTF-8 safe). Reader threads per stream; scrollback
  shared behind a mutex.
- `capture-pane` returns the whole scrollback — exactly what the bridge's
  poll loop expects (marker regions are found with `rfind`).
- Clients auto-start a detached daemon when the state file is missing or
  stale (process-group detach on unix; CREATE_NEW_PROCESS_GROUP on
  Windows).

## Wire protocol

JSON lines: first `{"op":"auth","token":...}`, then
`{"op":"ping|new|has|list|send|key|capture|kill|shutdown"}` → one-line JSON
replies. 1 MiB line cap.

## Why pipes (not PTY) and what that means

- The bridge is a machine: no ANSI, no prompt echo to strip, no geometry.
  Marker printf lines flow through pipes cleanly (the run markers are how
  the host detects completion — see bridge/src/bridge.rs).
- Programs that require a real tty (top, vim) see a pipe — use the tmux
  backend for those on Linux/macOS. On Windows, ConPTY integration is the
  natural next step (the real psmux project does exactly that); v1.0
  deliberately ships the portable daemon instead, which needs no FFI and
  is testable on every platform.

## Windows notes (honest)

- The Rust psmux compiles for Windows unchanged (std only) — build with
  `cargo build --release --target x86_64-pc-windows-msvc` or grab the
  release asset. `chhmounh-host` then uses it directly
  (`CHH_MUX=psmux`).
- Without psmux.exe, the host falls back to the **plain backend** — a
  piped PowerShell session inside the host process. The bridge's pwsh
  marker dialect (`CHH_MARKER_DIALECT=pwsh`, default on Windows) emits
  `Write-Output` markers with `$LASTEXITCODE`/`$PWD` so run tracking still
  works. This path is implemented but not yet exercised on real Windows —
  test before relying on it.
- `psmux.ps1` covers manual session management with nothing but built-in
  PowerShell; it is NOT used for the bridge's high-frequency polling
  (a PowerShell process per op costs ~1 s).

## Tests

- `psmux --selftest`: daemon state, auth, new/duplicate/send/Enter/capture
  /has/list/kill round trip on a real `/bin/sh` session.
- `psmux/tests/roundtrip.rs` (5 tests): state file + auth, wrong-token
  rejection, session lifecycle + capture, unknown-session errors, name
  validation.
- The bridge drives psmux end-to-end in the e2e harness (ping → run →
  session reuse → timeout → stop), verified in this build.
