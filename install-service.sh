#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
INSTALL_DIR="$HOME/.local/bin"
BIN_PATH="$INSTALL_DIR/logi-battery-rgb"
PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST_PATH="$PLIST_DIR/local.logi-battery-rgb.plist"
LOG_DIR="$HOME/Library/Logs"
UID_NUM="$(id -u)"

TMP_PLIST=""
TMP_BIN=""
cleanup() {
    rm -f "$TMP_PLIST" "$TMP_BIN"
}
trap cleanup EXIT

echo "==> Building release binary..."
(cd "$SCRIPT_DIR" && cargo build --release)

BUILT_BIN="$SCRIPT_DIR/target/release/logi-battery-rgb"

mkdir -p "$INSTALL_DIR" "$PLIST_DIR" "$LOG_DIR"

# Validate flags and render plist before touching the running service or files.
TMP_PLIST="$(mktemp "$PLIST_DIR/.local.logi-battery-rgb.plist.XXXXXX")"
"$BUILT_BIN" --print-plist "$BIN_PATH" "$@" > "$TMP_PLIST"
plutil -lint "$TMP_PLIST" > /dev/null

# Stop any running instance first so it receives SIGTERM and releases 0x8071
# RGB control cleanly, and so we never overwrite a mapped binary in place.
launchctl bootout "gui/$UID_NUM/local.logi-battery-rgb" 2>/dev/null || true

# Wait for the old job to finish unloading (up to ~6s, covering the 5s HID++
# release deadline) so `launchctl bootstrap` doesn't race with shutdown.
for _ in $(seq 1 30); do
    if ! launchctl print "gui/$UID_NUM/local.logi-battery-rgb" >/dev/null 2>&1; then
        break
    fi
    sleep 0.2
done

# Stage to a new inode and atomically replace to avoid macOS code-signature
# vnode cache issues on Apple Silicon.
TMP_BIN="$(mktemp "$INSTALL_DIR/.logi-battery-rgb.XXXXXX")"
cp "$BUILT_BIN" "$TMP_BIN"
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$BIN_PATH"
TMP_BIN=""

echo "==> Installing LaunchAgent to $PLIST_PATH..."
mv -f "$TMP_PLIST" "$PLIST_PATH"
TMP_PLIST=""

launchctl bootstrap "gui/$UID_NUM" "$PLIST_PATH"

echo ""
echo "Installed and started local.logi-battery-rgb."
echo "Logs: $LOG_DIR/logi-battery-rgb.log (auto-rotated, 1 MiB x 3 backups)"
echo ""
echo "Note: USB LIGHTSPEED receivers work on macOS with no privacy permissions."
echo "Only if your device isn't detected (e.g., Bluetooth-direct or keyboards):"
echo "  System Settings -> Privacy & Security -> Input Monitoring -> +"
echo "  Press Cmd+Shift+G, enter: $BIN_PATH"
echo "  Then restart: launchctl kickstart -k gui/$UID_NUM/local.logi-battery-rgb"
