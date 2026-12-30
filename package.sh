#!/bin/sh
set -eu
cd "$(dirname "$0")"
test "$(uname -m)" = arm64
export MACOSX_DEPLOYMENT_TARGET=14.0
cpu=apple-m1
if [ "$(sysctl -n machdep.cpu.brand_string)" = "Apple M4 Max" ]; then cpu=apple-m4; fi
cargo rustc --bin feonx2apple --locked --release -- -Ctarget-cpu="$cpu"
mkdir -p dist
work=$(mktemp -d dist/stage.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/FEONX2APPLE.app"
mkdir -p "$app/Contents/MacOS"
install -m755 target/release/feonx2apple "$app/Contents/MacOS/feonx2apple"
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
python3 -I - "$app" dist/FEONX2APPLE.app <<'PYTHON'
import ctypes
import os
import sys
source, target = map(os.fsencode, sys.argv[1:])
if os.path.lexists(target):
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.renamex_np(source, target, 2):  # RENAME_SWAP
        raise OSError(ctypes.get_errno(), "Could not exchange app bundles")
else:
    os.rename(source, target)
PYTHON
