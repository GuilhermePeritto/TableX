#!/bin/sh
# Builds dist/TableX.app (release, this Mac's architecture), signs it and
# packs it into dist/TableX-<version>.dmg (drag to Applications) and
# dist/TableX-<version>-mac.zip (what the in-app updater downloads).
#
#   scripts/bundle-macos.sh
#   TABLEX_UNIVERSAL=1 scripts/bundle-macos.sh     # Apple Silicon + Intel (releases)
#   TABLEX_SIGN_IDENTITY="Apple Development: ..." scripts/bundle-macos.sh
#
# Without an identity the app is signed ad hoc, identified by its bundle id
# so the Screen Recording / Accessibility permissions survive rebuilds.
# With a certificate (list them with `security find-identity -v -p
# codesigning`) the signature is a real one.
set -eu

cd "$(dirname "$0")/.."
CARGO="${CARGO:-$HOME/.cargo/bin/cargo}"
[ -x "$CARGO" ] || CARGO=cargo

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=dist/TableX.app

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
if [ "${TABLEX_UNIVERSAL:-0}" = "1" ]; then
    for t in aarch64-apple-darwin x86_64-apple-darwin; do
        "$CARGO" build --release -p tablex --target "$t"
    done
    lipo -create -output "$APP/Contents/MacOS/TableX" \
        target/aarch64-apple-darwin/release/tablex target/x86_64-apple-darwin/release/tablex
else
    "$CARGO" build --release -p tablex
    cp target/release/tablex "$APP/Contents/MacOS/TableX"
fi
cp app/assets/icon/TableX.icns "$APP/Contents/Resources/TableX.icns"

# Microphone driver (AudioServerPlugIn "TableX"), always Apple Silicon +
# Intel. The app installs it into /Library/Audio/Plug-Ins/HAL when asked.
# (The CI compiles it with the same command: keep them in step.)
DRIVER="$APP/Contents/Resources/TableXAudio.driver"
mkdir -p "$DRIVER/Contents/MacOS"
cp mac-driver/Info.plist "$DRIVER/Contents/Info.plist"
clang -Wall -Wextra -Werror -O2 -bundle -arch arm64 -arch x86_64 -mmacosx-version-min=13.0 \
    -framework CoreAudio -framework CoreFoundation \
    -o "$DRIVER/Contents/MacOS/TableXAudio" mac-driver/TableXAudio.c
codesign --force --sign - "$DRIVER"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>TableX</string>
    <key>CFBundleDisplayName</key><string>TableX</string>
    <key>CFBundleIdentifier</key><string>app.tablex.TableX</string>
    <key>CFBundleExecutable</key><string>TableX</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIconFile</key><string>TableX</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>O TableX encontra e conecta outros dispositivos na sua rede local.</string>
    <key>NSBonjourServices</key>
    <array><string>_tablex._udp</string></array>
    <key>NSMicrophoneUsageDescription</key>
    <string>O TableX envia o microfone deste computador para o dispositivo controlado.</string>
</dict>
</plist>
EOF

IDENTITY="${TABLEX_SIGN_IDENTITY:--}"
if [ "$IDENTITY" = "-" ]; then
    # Ad hoc signatures are identified by the exact build (cdhash), so macOS
    # would forget the permissions at every rebuild. Identify the app by its
    # bundle id instead: permissions granted once keep working.
    codesign --force --deep --sign - \
        --requirements '=designated => identifier "app.tablex.TableX"' "$APP"
else
    codesign --force --deep --sign "$IDENTITY" "$APP"
fi
codesign --verify --strict "$APP"

# Disk image: the app plus a link to /Applications to drag it onto.
DMG="dist/TableX-$VERSION.dmg"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "TableX" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMG"
if [ "$IDENTITY" != "-" ]; then
    codesign --force --sign "$IDENTITY" "$DMG"
fi

# Zip for the updater (keeps the signature and the bundle as one folder).
ZIP="dist/TableX-$VERSION-mac.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"

echo
echo "Pronto: $APP"
echo "Instalador: $DMG"
if [ "$IDENTITY" = "-" ]; then
    echo "Assinado ad hoc (identificado por app.tablex.TableX)."
fi
