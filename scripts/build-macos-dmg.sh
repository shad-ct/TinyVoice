#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"

APP_NAME="TinyVoice"
BUNDLE_ID="dev.shadCT.tinyvoice"
VERSION="$(node -p "require('./package.json').version")"
ARCH="$(uname -m)"

OUT_DIR="$ROOT_DIR/dist-macos"
mkdir -p "$OUT_DIR"
STAGING="$(mktemp -d "$OUT_DIR/.build.XXXXXXXX")"
trap 'rm -rf "$STAGING"' EXIT
APP_BUNDLE="$STAGING/${APP_NAME}.app"
SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
DMG_PATH="$OUT_DIR/${APP_NAME}_${VERSION}_${ARCH}.dmg"
BINARY="$ROOT_DIR/src-tauri/target/release/tinyvoice"

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
  echo "==> Building frontend..."
  pnpm run build
  echo "==> Building Rust release binary (${ARCH})..."
  cargo build --release --manifest-path src-tauri/Cargo.toml --features custom-protocol --locked
fi

if [[ ! -f "$BINARY" ]]; then
  echo "ERROR: Release binary not found at $BINARY" >&2
  exit 1
fi

echo "==> Assembling ${APP_NAME}.app bundle..."
mkdir -p "$APP_BUNDLE/Contents/MacOS"
mkdir -p "$APP_BUNDLE/Contents/Resources"

cp "$BINARY" "$APP_BUNDLE/Contents/MacOS/$APP_NAME"
chmod +x "$APP_BUNDLE/Contents/MacOS/$APP_NAME"

# Copy app icon
cp "$ROOT_DIR/src-tauri/icons/icon.icns" "$APP_BUNDLE/Contents/Resources/icon.icns"

# Copy bundled resources (tray icons, etc.)
if [[ -d "$ROOT_DIR/src-tauri/resources" ]]; then
  cp -R "$ROOT_DIR/src-tauri/resources" "$APP_BUNDLE/Contents/Resources/resources"
fi

# Write PkgInfo
printf 'APPL????' > "$APP_BUNDLE/Contents/PkgInfo"

# Write complete macOS Info.plist
cat > "$APP_BUNDLE/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>English</string>
  <key>CFBundleDisplayName</key>
  <string>${APP_NAME}</string>
  <key>CFBundleExecutable</key>
  <string>${APP_NAME}</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${APP_NAME}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>CSResourcesFileMapped</key>
  <true/>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.productivity</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>LSRequiresCarbon</key>
  <false/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>TinyVoice needs microphone access for private, offline on-device voice dictation. Audio never leaves your Mac.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>TinyVoice uses accessibility events to paste dictated text into your active application.</string>
  <key>NSHumanReadableCopyright</key>
  <string>Copyright © Shad C T. Licensed under GPL-3.0-or-later.</string>
</dict>
</plist>
EOF

echo "==> Validating Info.plist..."
plutil -lint "$APP_BUNDLE/Contents/Info.plist"

# Use the same identity across releases when available so macOS can
# recognize the updated app. Fall back to ad-hoc signing for local builds.
echo "==> Signing ${APP_NAME}.app..."
codesign --force --sign "$SIGNING_IDENTITY" "$APP_BUNDLE"
codesign --verify --deep --strict --verbose=2 "$APP_BUNDLE"

if [[ "${SKIP_DMG:-0}" == "1" ]]; then
  ditto "$APP_BUNDLE" "$OUT_DIR/${APP_NAME}.app"
  APP_BUNDLE="$OUT_DIR/${APP_NAME}.app"
  echo ""
  echo "DONE (SKIP_DMG=1)!"
  echo "  App bundle: $APP_BUNDLE"
  exit 0
fi

echo "==> Creating DMG installer (${DMG_PATH})..."
DMG_STAGING="$STAGING"
ln -s /Applications "$DMG_STAGING/Applications"

hdiutil create \
  -volname "${APP_NAME} ${VERSION}" \
  -srcfolder "$DMG_STAGING" \
  -ov \
  -format UDZO \
  -imagekey zlib-level=9 \
  "$DMG_PATH"

echo "==> Verifying DMG..."
hdiutil verify "$DMG_PATH"

echo ""
echo "DONE!"
echo "  DMG file:   $DMG_PATH"
ls -lh "$DMG_PATH"
