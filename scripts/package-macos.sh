#!/usr/bin/env bash
# Package Logi Battery RGB into a native macOS .app bundle and drag-to-Applications .dmg.
# Used both for local developer builds and by GitHub Actions Releases.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
VERSION="$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$REPO_DIR/Cargo.toml")"
VERSION="${VERSION:-0.2.0}"

BINARY_PATH=""
OUT_DIR="$REPO_DIR/dist"
DMG_NAME="Logi-Battery-RGB.dmg"
MAKE_DMG=1

while [ $# -gt 0 ]; do
    case "$1" in
        --binary)
            BINARY_PATH="$2"
            shift 2
            ;;
        --out-dir)
            OUT_DIR="$2"
            shift 2
            ;;
        --dmg-name)
            DMG_NAME="$2"
            shift 2
            ;;
        --no-dmg)
            MAKE_DMG=0
            shift
            ;;
        -h|--help)
            cat <<USAGE
Usage: $0 [OPTIONS]
  --binary <PATH>    Prebuilt binary to bundle (default: builds cargo --release)
  --out-dir <DIR>    Output directory (default: ./dist)
  --dmg-name <NAME>  Output .dmg filename (default: Logi-Battery-RGB.dmg)
  --no-dmg           Only build Logi Battery RGB.app (skip creating .dmg)
USAGE
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

if [ -z "$BINARY_PATH" ]; then
    echo "==> Building release binary..."
    (cd "$REPO_DIR" && cargo build --release)
    BINARY_PATH="$REPO_DIR/target/release/logi-battery-rgb"
fi

if [ ! -f "$BINARY_PATH" ]; then
    echo "Binary not found: $BINARY_PATH" >&2
    exit 1
fi

mkdir -p "$OUT_DIR"
STAGING=""
cleanup() {
    if [ -n "$STAGING" ] && [ -d "$STAGING" ]; then
        rm -rf "$STAGING"
    fi
}
trap cleanup EXIT

if [ "$MAKE_DMG" -eq 1 ]; then
    STAGING="$(mktemp -d "${TMPDIR:-/tmp}/logi-battery-rgb-dmg.XXXXXX")"
    APP_BUNDLE="$STAGING/Logi Battery RGB.app"
else
    APP_BUNDLE="$OUT_DIR/Logi Battery RGB.app"
    rm -rf "$APP_BUNDLE"
fi
mkdir -p "$APP_BUNDLE/Contents/MacOS" "$APP_BUNDLE/Contents/Resources"

cp "$BINARY_PATH" "$APP_BUNDLE/Contents/MacOS/logi-battery-rgb"
chmod 755 "$APP_BUNDLE/Contents/MacOS/logi-battery-rgb"

if [ -f "$REPO_DIR/assets/AppIcon.icns" ]; then
    cp "$REPO_DIR/assets/AppIcon.icns" "$APP_BUNDLE/Contents/Resources/AppIcon.icns"
fi

cat > "$APP_BUNDLE/Contents/Info.plist" <<EOF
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
plutil -lint "$APP_BUNDLE/Contents/Info.plist" > /dev/null

# Ad-hoc sign the bundle so macOS 13+ SMAppService ("Launch at Login") accepts it.
echo "==> Ad-hoc signing $APP_BUNDLE..."
codesign --force --deep --sign - "$APP_BUNDLE"

echo "==> Built app bundle: $APP_BUNDLE"

if [ "$MAKE_DMG" -eq 1 ]; then
    DMG_PATH="$OUT_DIR/$DMG_NAME"
    ln -s /Applications "$STAGING/Applications"

    echo "==> Creating drag-and-drop DMG at $DMG_PATH..."
    rm -f "$DMG_PATH"
    hdiutil create \
        -volname "Logi Battery RGB" \
        -srcfolder "$STAGING" \
        -ov \
        -format UDZO \
        "$DMG_PATH" > /dev/null

    echo "==> Built DMG: $DMG_PATH"
fi
