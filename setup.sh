#!/bin/sh
set -eu
cd "$(dirname "$0")"
umask 077
base="$HOME/Library/Application Support/NX2AppleRust"
test ! -L "$base"
mkdir -p "$base/Games"
python3.14 tools/engine.py sync
python3.14 -m venv "$base/python"
"$base/python/bin/python3" -I -m pip install --only-binary=:all: lz4==4.4.5 capstone==5.0.9 fonttools==4.69.1 zbic==1.0.1.post1
export PATH="$base/python/bin:$PATH"
python3.14 -B native/build.py "$base"
"$base/python/bin/python3" -I "$base/runtime/scripts/build_ipa_from_nsp.py" --help >/dev/null
