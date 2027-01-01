#!/bin/sh
# Validate Rust output against the pinned upstream SPIR-V generator.
set -eu
cd "$(dirname "$0")/../.."
runtime=${1:-"$HOME/Library/Application Support/NX2AppleRust/runtime"}
tree=$(cd "$runtime" && pwd -P)
if [ "$(native/id.sh)" != "$(cat "$tree/.feo-revision")" ]; then
    echo 'Run setup to install a matching runtime.' >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export LC_ALL=C
rustc --edition=2024 -O -C target-cpu="$(cat "$tree/.feo-cpu")" native/checks/spirv.rs -o "$work/generate"
"$work/generate" "$work"
# SHA-256 of the 256 unmodified Spv.Generator outputs from the previous
# differential harness (filenames 0.spv ... 255.spv, bytewise sort).
cat "$work"/*.spv >"$work/all"
digest=$(/usr/bin/shasum -a 256 "$work/all")
if [ "${digest%% *}" != a0493d957c2ac0e96deb9568aff3e596d5426b841a207fc52dd669eb50b5fe5b ]; then
    echo 'SPIR-V generator differs from the pinned reference' >&2
    exit 1
fi
echo 'SPIR-V generation matched 256 synthetic compute modules byte for byte'
if command -v spirv-val >/dev/null; then
    for file in "$work"/*.spv; do
        spirv-val --target-env vulkan1.1 "$file"
    done
    echo 'All 256 modules validated against Vulkan 1.1'
fi
