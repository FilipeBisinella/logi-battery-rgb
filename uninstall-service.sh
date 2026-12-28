#!/usr/bin/env bash
set -euo pipefail

PLIST_PATH="$HOME/Library/LaunchAgents/local.logi-battery-rgb.plist"
BIN_PATH="$HOME/.local/bin/logi-battery-rgb"
UID_NUM="$(id -u)"

launchctl bootout "gui/$UID_NUM/local.logi-battery-rgb" 2>/dev/null || true
rm -f "$PLIST_PATH" "$BIN_PATH"
echo "Uninstalled local.logi-battery-rgb."
