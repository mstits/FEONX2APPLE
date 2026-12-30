#!/bin/sh
set -eu
cd "$(dirname "$0")"
umask 077
base="$HOME/Library/Application Support/NX2AppleRust"
mkdir -p "$base/Games"
test ! -L "$base"
python3.14 tools/engine.py sync
if [ ! -e "$base/engine" ]; then
    temp="$(mktemp -d "$base/setup.XXXXXX")"
    python3.14 tools/engine.py tree --out "$temp"
    mv "$temp" "$base/engine"
fi
grep -Fqx "$(sed -n 's/^const ENGINE: \&str = "\(.*\)";$/\1/p' src/jobs.rs)" "$base/engine/.engine-id" || {
    echo 'Existing engine differs. Move it aside and run setup again.' >&2
    exit 1
}
python3.14 -m venv "$base/python"
"$base/python/bin/python3" -I -m pip install --only-binary=:all: lz4==4.4.5 capstone==5.0.9 fonttools==4.69.1 zbic==1.0.1.post1
"$base/python/bin/python3" -I "$base/engine/scripts/build_ipa_from_nsp.py" --help >/dev/null
