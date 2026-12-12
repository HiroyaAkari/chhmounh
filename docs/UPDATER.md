# Chhmounh_V1 self-updater — design and publishing

The user asked for an update path: "an updating button so they can get
support when I release a new version — it will fetch from GitHub." This is
that system. One code path serves the CLI, the terminal and the popup
button.

## The three surfaces

1. **CLI**: `chh update --check` / `chh update --yes` / `chh update rollback`
2. **Popup button** (extension): "Check for updates" → "Update now" — the
   worker forwards two new native-host frames:
   `{"type":"update-check"|"update-run","id":...}`; the host spawns
   `chh update --check|--yes --json` (bounded) and returns an
   `update-report` frame; the popup renders it.
3. **Any script/CI**: `chh update --check --json` exits 4 when an update
   exists, 3 on network errors.

## Configuration (~/.chhmounh/update/config.json)

```json
{"repo":"your-github-user/chhmounh","prerelease":false}
```

Set with `chh update --set-repo owner/name` (also `--prerelease` /
`--stable`). The built-in default `chhmounh/chhmounh` is a placeholder: the
updater reports a clear misconfiguration and REFUSES to apply from it, so
nobody accidentally flashes placeholder assets.

## Publishing a release (the owner's checklist)

1. Tag the repo (`v1.0.1`) and produce release artifacts:
   `cargo build --release --workspace` per platform, then zip:
   - `chhmounh-linux-x86_64.zip` (bin: chh, chh-hub, chhmounh-host, psmux, eye)
   - `chhmounh-linux-aarch64.zip`
   - `chhmounh-windows-x86_64.zip` (bin: chh.exe, ...)
   - `chhmounh-macos-x86_64.zip` / `chhmounh-macos-aarch64.zip`
   Each zip must contain a `bin/` directory with the binaries at its root.
2. Attach `SHA256SUMS.txt` (lines: `<sha256>  <asset-name>`) — the updater
   verifies the asset hash against it when present and refuses on mismatch.
3. Publish a GitHub Release with those assets; the tag name (minus `v`) is
   the version compared against the running `chh` build.

## Apply flow

```
check  -> GET api.github.com/repos/<repo>/re/latest (or /releases?per_page=1
          for prereleases); compare semver against the running version
apply  -> download chhmounh-<os>-<arch>.zip to ~/.chhmounh/update/stage/
          verify SHA256SUMS.txt if the release has one
          extract (unzip | python3 -m zipfile | tar | Expand-Archive)
          swap: ~/.local/bin/<name> -> <name>.old, new -> <name>, 0o755
          write ~/.chhmounh/update/state.json
rollback -> reverse the .old renames for every binary
```

- Swaps are per-binary atomic renames; `.old` copies are kept until the
  next update (that IS the rollback).
- After applying, the user restarts `chh-hub` (systemctl --user restart
  chh-hub / relaunch the Windows task) and reloads the extension — the
  report says so.
- Downloads are bounded (256 MiB) and time-limited (600 s); the GitHub API
  call carries a descriptive User-Agent.

## Security properties

- HTTPS to api.github.com and the asset CDN only.
- SHA256 verification whenever the publisher ships SHA256SUMS.txt.
- Placeholder-repo refusal (no silent flashing of someone else's build).
- No auto-install: `--yes` (CLI) or an explicit button press is required.
- Rollback is local, instant, and offline.
