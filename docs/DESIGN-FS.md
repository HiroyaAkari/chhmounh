# Chhmounh_V1 filesystem access — design (chh fs)

Question answered: *how can the agent access other folders and move
around?* — with an explicit, jailed, per-agent workspace.

## Model

Each agent has a workspace = **(root, cwd)** stored in
`~/.chhmounh/workspace.json` (env `CHH_WORKSPACE`):

```json
{"agents":{"main":{"root":"/home/you","cwd":"/projects/demo"}}}
```

- `root` is the jail (default `$HOME`, or `CHH_FS_ROOT`, or
  `chh fs set-root DIR`).
- `cwd` is a **virtual path**: `/` is the workspace root itself. `cd` is
  state, not a process chdir — it persists per agent and survives restarts.
- Resolution is **chroot-style**: `/etc` and `../../etc` resolve *inside*
  the jail (root/etc). You cannot name anything outside the root — the
  lexical normalizer clamps `..` at the jail boundary, and a final
  `starts_with(root)` check is defense in depth (it also catches
  non-normalizable inputs).
- The same root validates `CHH_FS_ROOT` for the bridge, so what an agent
  can browse is exactly what it can execute in.

## Commands

```
chh fs [--agent NAME] pwd | ls [path] | cd path | tree [path] [depth]
       read FILE [offset] [len] | head FILE [n] | tail FILE [n]
       write FILE [--new]        # stdin, ≤20 MiB, sha256 reported
       stat path | find GLOB [root] | rooms | root | set-root DIR
```

- `--agent` scopes the workspace (agents never share a cwd).
- `rooms` lists every workspace (root+cwd per agent).

## Safety rules

1. **Jail**: chroot-clamped resolution; absolute paths are virtual (rooted
   at the jail), never host-absolute.
2. **Deny list**: `.ssh`, `id_rsa`, `id_ed25519`, `authorized_keys`,
   `/etc/shadow`, `/etc/sudoers`, `.aws/credentials`, `.gnupg`,
   `~/.chhmounh/token`, `~/.chhmounh/psmux/token` — read AND write refuse.
3. **Symlinks**: reads refuse symlink targets; writes refuse to write
   through symlinks (the bridge savefile rules, applied to browsing).
4. **Caps**: reads 20 MiB (offset/len slices beyond), writes 20 MiB,
   listing 200 entries + hint, tree/find budgets (400/800 nodes, depth 6).
5. **Writes**: temp-file + atomic rename, sha256 reported, `--new` refuses
   existing files. No truncation surprises.

## The persistent session advantage

Because the mux session (`tmux`/`psmux`/plain) is a real shell that
survives between runs, `cd` inside commands also persists naturally. The
two mechanisms compose: `chh fs` is the *guarded, agent-visible* view;
the shell's own cwd is the *execution* view. `chh fs cd X && chh run ...`
is the intended pairing (runs inherit their shell's directory).

## Selftest

`chh fs --selftest` (runs in `chh --selftest`): jail clamping (`/etc` →
root/etc), `..` clamping, cd persistence, deny-list, glob matching.
