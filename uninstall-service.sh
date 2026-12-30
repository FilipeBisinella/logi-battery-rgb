#!/usr/bin/env bash
set -euo pipefail

PLIST_PATH="$HOME/Library/LaunchAgents/local.logi-battery-rgb.plist"
BIN_PATH="$HOME/.local/bin/logi-battery-rgb"
UID_NUM="$(id -u)"

launchctl bootout "gui/$UID_NUM/local.logi-battery-rgb" 2>/dev/null || true
if [ -x "$BIN_PATH" ]; then
    "$BIN_PATH" --quit-running 2>/dev/null || true
fi

rm -f "$PLIST_PATH" "$BIN_PATH"
rm -rf "/Applications/Logi Battery RGB.app" 2>/dev/null || true
rm -rf "$HOME/Applications/Logi Battery RGB.app"

echo "Uninstalled Logi Battery RGB."
echo "Config & ETA stats were kept in: $HOME/Library/Application Support/logi-battery-rgb"
echo "Logs were kept in:               $HOME/Library/Logs/logi-battery-rgb.log*"
