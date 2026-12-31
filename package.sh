#!/bin/sh
set -eu
cd "$(dirname "$0")"
test "$(uname -m)" = arm64
target=aarch64-apple-darwin
cpu=apple-m1
if [ "$(sysctl -n machdep.cpu.brand_string)" = "Apple M4 Max" ]; then cpu=apple-m4; fi
MACOSX_DEPLOYMENT_TARGET=14.0 cargo rustc --target "$target" --bin feonx2apple --locked --release -- -Ctarget-cpu="$cpu"
mkdir -p dist
work=$(mktemp -d dist/stage.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/FEONX2APPLE.app"
mkdir -p "$app/Contents/MacOS"
install -m755 "target/$target/release/feonx2apple" "$app/Contents/MacOS/feonx2apple"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.github.mstits.FEONX2APPLERust</string>
<key>CFBundleName</key><string>FEONX2APPLE</string>
<key>CFBundleExecutable</key><string>feonx2apple</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.2.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign -f -s - --options runtime "$app"
codesign --verify --strict --deep "$app"

# Atomic replacement keeps a usable signed bundle if a build is interrupted.
cargo build --locked --release -p feo-install --bin feo-install
target/release/feo-install publish "$app" dist/FEONX2APPLE.app
