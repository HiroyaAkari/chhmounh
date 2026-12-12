#!/usr/bin/env bash
# install.sh — Chhmounh_V1 installer for Linux and macOS.
#
# What it does (safe to re-run; never installs outside $HOME):
#   1. installs binaries (bin/ if present, else cargo build) to ~/.local/bin
#   2. writes the native-messaging host manifest for EVERY browser family
#      found (Chrome, Chromium, Edge, Brave, Firefox) on this OS
#   3. generates the hub token (~/.chhmounh/token) — no python3 needed
#   4. creates tool wrappers for the legacy command names (bbpage, ...)
#   5. registers the hub service (systemd user unit on Linux, launchd
#      LaunchAgent on macOS) and the nightly memory-compaction timer
#   6. creates ~/.chhmounh state dirs
#
# After install: load extension/ unpacked in chrome://extensions (Firefox:
# about:debugging -> Load Temporary Add-on, or use manifest.firefox.json for
# a signed build).

set -eu

HERE="$(cd "$(dirname "$0")/.." && pwd)"
OS="$(uname -s)"
BIN_DIR="$HOME/.local/bin"
STATE="$HOME/.chhmounh"
TOKEN_FILE="$STATE/token"
EXT_ID="dediondjoepcjcgoialbllbdlomfkedp"   # pinned by extension/manifest.json "key"
FIREFOX_ID="chhmounh@chhmounh.local"        # extension/manifest.firefox.json gecko id

echo "Chhmounh_V1 installer ($OS)"

# ---------- 1. binaries ----------
need_build=0
for b in chh chh-hub chhmounh-host psmux eye; do
  if [ -f "$HERE/bin/$b" ]; then
    install -m 755 "$HERE/bin/$b" "$BIN_DIR/$b"
  elif [ -f "$HERE/target/release/$b" ]; then
    install -m 755 "$HERE/target/release/$b" "$BIN_DIR/$b"
  elif command -v cargo >/dev/null 2>&1; then
    need_build=1
  fi
done
if [ "$need_build" = 1 ]; then
  echo "building release binaries (one time)..."
  (cd "$HERE" && cargo build --release --workspace)
  for b in chh chh-hub chhmounh-host psmux eye; do
    [ -f "$HERE/target/release/$b" ] && install -m 755 "$HERE/target/release/$b" "$BIN_DIR/$b"
  done
fi
HOST_PATH="$BIN_DIR/chhmounh-host"
[ -f "$HOST_PATH" ] || { echo "ERROR: chhmounh-host binary not found (build first: cargo build --release)"; exit 1; }

# ---------- 2. native messaging manifests (every browser) ----------
nm_chromium_json() {
  printf '{\n  "name": "com.chhmounh.bridge",\n  "description": "Chhmounh_V1 native messaging host",\n  "type": "stdio",\n  "allowed_origins": ["chrome-extension://%s/"],\n  "path": "%s"\n}\n' "$EXT_ID" "$HOST_PATH"
}
nm_firefox_json() {
  printf '{\n  "name": "com.chhmounh.bridge",\n  "description": "Chhmounh_V1 native messaging host",\n  "type": "stdio",\n  "allowed_extensions": ["%s"],\n  "path": "%s"\n}\n' "$FIREFOX_ID" "$HOST_PATH"
}
write_manifest() { # dir json_fn
  mkdir -p "$1"
  "$2" > "$1/com.chhmounh.bridge.json"
  chmod 600 "$1/com.chhmounh.bridge.json"
  echo "  manifest: $1/com.chhmounh.bridge.json"
}

if [ "$OS" = "Darwin" ]; then
  AB="$HOME/Library/Application Support"
  write_manifest "$AB/Google/Chrome/NativeMessagingHosts" nm_chromium_json
  [ -d "$AB/Chromium" ] && write_manifest "$AB/Chromium/NativeMessagingHosts" nm_chromium_json
  [ -d "$AB/Microsoft Edge" ] && write_manifest "$AB/Microsoft Edge/NativeMessagingHosts" nm_chromium_json
  [ -d "$AB/BraveSoftware/Brave-Browser" ] && write_manifest "$AB/BraveSoftware/Brave-Browser/NativeMessagingHosts" nm_chromium_json
  write_manifest "$AB/Mozilla/NativeMessagingHosts" nm_firefox_json
else
  CB="$HOME/.config"
  write_manifest "$CB/google-chrome/NativeMessagingHosts" nm_chromium_json
  [ -d "$CB/chromium" ] && write_manifest "$CB/chromium/NativeMessagingHosts" nm_chromium_json
  [ -d "$CB/microsoft-edge" ] && write_manifest "$CB/microsoft-edge/NativeMessagingHosts" nm_chromium_json
  [ -d "$CB/BraveSoftware/Brave-Browser" ] && write_manifest "$CB/BraveSoftware/Brave-Browser/NativeMessagingHosts" nm_chromium_json
  [ -d "$HOME/.mozilla" ] && write_manifest "$HOME/.mozilla/native-messaging-hosts" nm_firefox_json
  # Vivaldi & Opera also honor the Chromium layout when present:
  [ -d "$CB/vivaldi" ] && write_manifest "$CB/vivaldi/NativeMessagingHosts" nm_chromium_json
fi

# ---------- 3. state + token (no python3 dependency) ----------
mkdir -p "$STATE/hub" "$STATE/memory/transcript" "$STATE/memory/facts" \
         "$STATE/memory/summary" "$STATE/memory/archive" "$STATE/psmux" "$STATE/logs"
if [ ! -s "$TOKEN_FILE" ]; then
  TOKEN="$(tr -dc 'A-Za-z0-9' < /dev/urandom | head -c 43)"
  [ -n "$TOKEN" ] || TOKEN="chh-$(date +%s)-$RANDOM"
  umask 077
  printf '%s' "$TOKEN" > "$TOKEN_FILE"
  umask 022
fi
chmod 600 "$TOKEN_FILE" 2>/dev/null || true

# ---------- 4. legacy tool wrappers ----------
WRAP="$HERE/scripts/wrappers"
mkdir -p "$WRAP"
for t in bbpage bblock bbjob bbsess board setmode memnote hand status watch daily_check doctor verify scope_gate filter bgrep tokmeter tokpanel memd2 boot ask; do
  printf '#!/bin/sh\nexec "%s/chh" %s "$@"\n' "$BIN_DIR" "$t" > "$WRAP/$t"
  chmod 755 "$WRAP/$t"
  ln -sf "$WRAP/$t" "$BIN_DIR/$t"
done

# ---------- 5. services ----------
if [ "$OS" = "Darwin" ]; then
  PLIST="$HOME/Library/LaunchAgents/com.chhmounh.chh-hub.plist"
  mkdir -p "$HOME/Library/LaunchAgents"
  sed "s|@TOKEN@|$TOKEN_FILE|g; s|@BIN@|$BIN_DIR/chh-hub|g" "$HERE/scripts/com.chhmounh.chh-hub.plist" > "$PLIST"
  launchctl unload "$PLIST" >/dev/null 2>&1 || true
  launchctl load "$PLIST" >/dev/null 2>&1 || true
  echo "  service:  $PLIST (launchd, KeepAlive)"
else
  if [ -d "$HOME/.config/systemd/user" ]; then
    sed "s|@BIN@|$BIN_DIR/chh-hub|g; s|@TOKEN@|$TOKEN_FILE|g" "$HERE/scripts/chh-hub.service" \
      > "$HOME/.config/systemd/user/chh-hub.service"
    # Nightly memory compaction at 02:30 (docs/DESIGN-MEMORY.md).
    install -m 644 "$HERE/scripts/chh-memory.service" "$HOME/.config/systemd/user/chh-memory.service"
    install -m 644 "$HERE/scripts/chh-memory.timer" "$HOME/.config/systemd/user/chh-memory.timer"
    systemctl --user daemon-reload 2>/dev/null || true
    systemctl --user enable --now chh-hub.service chh-memory.timer 2>/dev/null || true
    echo "  service:  systemd --user chh-hub.service + chh-memory.timer (02:30)"
  else
    echo "  service:  no systemd user dir; start the hub manually: chh-hub"
  fi
fi

# ---------- 6. PATH hint ----------
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "  NOTE: add $BIN_DIR to PATH (e.g. 'export PATH=\"$BIN_DIR:\$PATH\"' in ~/.bashrc)" ;;
esac

echo ""
echo "installed:"
echo "  binaries:  $BIN_DIR (chh, chh-hub, chhmounh-host, psmux, eye)"
echo "  state dir: $STATE"
echo "  token:     $TOKEN_FILE"
echo "next:"
echo "  1. load $HERE/extension unpacked (chrome://extensions -> Developer mode)"
echo "     Firefox: about:debugging -> Load Temporary Add-on -> extension/manifest.firefox.json variant"
echo "  2. chh chat      # talk to the browser AIs from the terminal"
echo "  3. chh doctor   # verify host + hub + token"
