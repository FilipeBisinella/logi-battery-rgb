#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
INSTALL_DIR="$HOME/.local/bin"
BIN_PATH="$INSTALL_DIR/logi-battery-rgb"
PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST_PATH="$PLIST_DIR/local.logi-battery-rgb.plist"
UID_NUM="$(id -u)"

echo "==> Building release binary..."
(cd "$SCRIPT_DIR" && cargo build --release)

mkdir -p "$INSTALL_DIR" "$PLIST_DIR"
cp "$SCRIPT_DIR/target/release/logi-battery-rgb" "$BIN_PATH"
chmod +x "$BIN_PATH"

echo "==> Writing LaunchAgent to $PLIST_PATH..."
"$BIN_PATH" --print-plist "$BIN_PATH" "$@" > "$PLIST_PATH"

# Reload if already running.
launchctl bootout "gui/$UID_NUM/local.logi-battery-rgb" 2>/dev/null || true
launchctl bootstrap "gui/$UID_NUM" "$PLIST_PATH"

echo ""
echo "Installed and started local.logi-battery-rgb."
echo "Logs: /tmp/logi-battery-rgb.log"
echo ""
echo "One-time macOS permission step:"
echo "  System Settings -> Privacy & Security -> Input Monitoring -> +"
echo "  Press Cmd+Shift+G, enter: $BIN_PATH"
echo "  After enabling it, restart the service:"
echo "  launchctl kickstart -k gui/$UID_NUM/local.logi-battery-rgb"
