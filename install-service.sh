#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
VERSION="$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$SCRIPT_DIR/Cargo.toml")"
VERSION="${VERSION:-0.2.0}"

# Prefer /Applications when writable so Spotlight indexes the app cleanly;
# otherwise fall back to ~/Applications (zero sudo required).
if [ -n "${APP_DIR:-}" ]; then
    TARGET_APPS_DIR="$APP_DIR"
elif [ -w "/Applications" ]; then
    TARGET_APPS_DIR="/Applications"
else
    TARGET_APPS_DIR="$HOME/Applications"
fi

APP_NAME="Logi Battery RGB.app"
APP_BUNDLE="$TARGET_APPS_DIR/$APP_NAME"
APP_BIN="$APP_BUNDLE/Contents/MacOS/logi-battery-rgb"

BIN_DIR="$HOME/.local/bin"
BIN_LINK="$BIN_DIR/logi-battery-rgb"
PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST_PATH="$PLIST_DIR/local.logi-battery-rgb.plist"
LOG_DIR="$HOME/Library/Logs"
UID_NUM="$(id -u)"

TMP_PLIST=""
TMP_APP=""
cleanup() {
    rm -f "$TMP_PLIST"
    if [ -n "$TMP_APP" ] && [ -d "$TMP_APP" ]; then
        rm -rf "$TMP_APP"
    fi
}
trap cleanup EXIT

echo "==> Building release binary..."
(cd "$SCRIPT_DIR" && cargo build --release)

BUILT_BIN="$SCRIPT_DIR/target/release/logi-battery-rgb"

mkdir -p "$TARGET_APPS_DIR" "$BIN_DIR" "$PLIST_DIR" "$LOG_DIR"

# Validate flags and render plist before touching the running service or app bundle.
TMP_PLIST="$(mktemp "$PLIST_DIR/.local.logi-battery-rgb.plist.XXXXXX")"
"$BUILT_BIN" --print-plist "$APP_BIN" "$@" > "$TMP_PLIST"
plutil -lint "$TMP_PLIST" > /dev/null

# Stop any running LaunchAgent or standalone instance so it releases 0x8071 RGB
# control cleanly and no mapped binary is overwritten in place.
launchctl bootout "gui/$UID_NUM/local.logi-battery-rgb" 2>/dev/null || true
"$BUILT_BIN" --quit-running 2>/dev/null || true

# Wait for the old LaunchAgent job to finish unloading (up to ~6s, covering the
# 5s HID++ release deadline) so `launchctl bootstrap` doesn't race with shutdown.
for _ in $(seq 1 30); do
    if ! launchctl print "gui/$UID_NUM/local.logi-battery-rgb" >/dev/null 2>&1; then
        break
    fi
    sleep 0.2
done

# Assemble the .app bundle into a staging directory on the same filesystem,
# then swap into place atomically (avoids Apple Silicon vnode cache issues).
TMP_APP="$(mktemp -d "$TARGET_APPS_DIR/.logi-battery-rgb.app.XXXXXX")"
mkdir -p "$TMP_APP/Contents/MacOS" "$TMP_APP/Contents/Resources"
cp "$BUILT_BIN" "$TMP_APP/Contents/MacOS/logi-battery-rgb"
chmod 755 "$TMP_APP/Contents/MacOS/logi-battery-rgb"
if [ -f "$SCRIPT_DIR/assets/AppIcon.icns" ]; then
    cp "$SCRIPT_DIR/assets/AppIcon.icns" "$TMP_APP/Contents/Resources/AppIcon.icns"
fi

cat > "$TMP_APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Logi Battery RGB</string>
    <key>CFBundleExecutable</key>
    <string>logi-battery-rgb</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>local.logi-battery-rgb</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Logi Battery RGB</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF
plutil -lint "$TMP_APP/Contents/Info.plist" > /dev/null

echo "==> Installing app bundle to $APP_BUNDLE..."
rm -rf "$APP_BUNDLE"
mv "$TMP_APP" "$APP_BUNDLE"
TMP_APP=""
touch "$APP_BUNDLE"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_BUNDLE" 2>/dev/null || true

# Symlink CLI entrypoint so `logi-battery-rgb --show-tray` / `--demo` work in terminal.
ln -sfn "$APP_BIN" "$BIN_LINK"

echo "==> Installing LaunchAgent to $PLIST_PATH..."
mv -f "$TMP_PLIST" "$PLIST_PATH"
TMP_PLIST=""

launchctl bootstrap "gui/$UID_NUM" "$PLIST_PATH"

echo ""
echo "Installed and started Logi Battery RGB ($APP_BUNDLE)."
echo "CLI symlink: $BIN_LINK"
echo "Config:      $HOME/Library/Application Support/logi-battery-rgb/config.toml"
echo "Logs:        $LOG_DIR/logi-battery-rgb.log (auto-rotated, 1 MiB x 3 backups)"
echo ""
echo "Tip: Hide the menu bar icon anytime from its menu. To show it again:"
echo "  - Open \"Logi Battery RGB\" from Spotlight / Applications, or"
echo "  - Run: logi-battery-rgb --show-tray"
echo ""
echo "Note: USB LIGHTSPEED receivers work on macOS with no privacy permissions."
echo "Only if your device isn't detected (e.g., Bluetooth-direct or keyboards):"
echo "  System Settings -> Privacy & Security -> Input Monitoring -> +"
echo "  Select: $APP_BUNDLE"
echo "  Then restart: launchctl kickstart -k gui/$UID_NUM/local.logi-battery-rgb"
