#!/bin/sh
set -eu
cd "$(dirname "$0")"
test "$(uname -m)" = arm64
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --locked --release
app=dist/FEONX2APPLE.app
mkdir -p "$app/Contents/MacOS"
install -m755 target/release/nx2apple "$app/Contents/MacOS/nx2apple"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.github.mstits.FEONX2APPLERust</string>
<key>CFBundleName</key><string>FEONX2APPLE</string>
<key>CFBundleExecutable</key><string>nx2apple</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign -f -s - --options runtime "$app"
codesign --verify --strict --deep "$app"
