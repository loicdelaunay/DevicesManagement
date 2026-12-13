#!/usr/bin/env bash
# Construit Relais.app (binaire universel arm64 + x86_64) et le .dmg.
#   RELAIS_VERSION=0.1.0 deploy/macos/build-app.sh
# Signature Developer ID et notarisation si ces variables sont définies :
#   APPLE_SIGNING_IDENTITY, APPLE_ID, APPLE_TEAM_ID, APPLE_APP_PASSWORD
# Sinon : signature ad hoc (Gatekeeper demandera une confirmation au premier lancement).
set -euo pipefail
cd "$(dirname "$0")/../.."

VERSION=${RELAIS_VERSION:?RELAIS_VERSION requis}
DIST=dist
APP="$DIST/Relais.app"
mkdir -p "$DIST"

for target in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked -p relais-desktop --target "$target"
done

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create \
    target/aarch64-apple-darwin/release/relais-desktop \
    target/x86_64-apple-darwin/release/relais-desktop \
    -output "$APP/Contents/MacOS/relais-desktop"

# Icône
ICONSET=$(mktemp -d)/Relais.iconset
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
    sips -z $size $size apps/desktop/assets/icon.png --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) apps/desktop/assets/icon.png --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Relais.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Relais</string>
    <key>CFBundleDisplayName</key><string>Relais</string>
    <key>CFBundleIdentifier</key><string>dev.relais.desktop</string>
    <key>CFBundleExecutable</key><string>relais-desktop</string>
    <key>CFBundleIconFile</key><string>Relais</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>CFBundleDevelopmentRegion</key><string>fr</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSHumanReadableCopyright</key><string>Relais contributors — MIT OR Apache-2.0</string>
</dict>
</plist>
PLIST

if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
    codesign --force --deep --options runtime --timestamp -s "$APPLE_SIGNING_IDENTITY" "$APP"
else
    codesign --force --deep -s - "$APP"
fi
codesign --verify --deep --strict "$APP"

DMG="$DIST/Relais-$VERSION-macos-universal.dmg"
STAGE=$(mktemp -d)
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Relais $VERSION" -srcfolder "$STAGE" -ov -format UDZO "$DMG"

if [ -n "${APPLE_SIGNING_IDENTITY:-}" ] && [ -n "${APPLE_ID:-}" ]; then
    codesign --timestamp -s "$APPLE_SIGNING_IDENTITY" "$DMG"
    xcrun notarytool submit "$DMG" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
        --password "$APPLE_APP_PASSWORD" --wait
    xcrun stapler staple "$DMG"
fi
rm -rf "$APP"
ls -la "$DIST"
