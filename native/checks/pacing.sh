#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cpu=${FEO_CPU:-native}
repo=$PWD
nvn="$tmp/dm/gfx/nvn"
tests="$tmp/dm/gfx/tests"
mkdir -p "$nvn" "$tests"
for name in nvn_pace.h nvn_link_latch.h nvn_link_drain.h; do
    cp "engine/dm/gfx/nvn/$name" "$nvn/"
    # Only the function bodies are needed. Split definitions and one-line
    # helpers both retain their original text under distinct reference names.
    awk '/^static inline/ {in_fn=1} in_fn {print} /^}/ || /^static inline.*}$/ {in_fn=0}' \
        "$nvn/$name" | sed -E 's/(nvn_[a-z_]+)\(/ref_\1(/g'
done > "$tmp/reference.h"
"$repo/target/release/feo-install" adapt pacing "$tmp"
if "$repo/target/release/feo-install" adapt pacing "$tmp" 2>/dev/null; then
    echo 'Modified header accepted' >&2
    exit 1
fi
for name in t_pace.c t_link_latch.c t_link_drain.c; do
    cp "engine/dm/gfx/tests/$name" "$tests/"
done
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib native/pacing.rs -o "$tmp/pacing.a"
for test in "$tmp"/dm/gfx/tests/*.c native/checks/pacing.c; do
    clang -mcpu="$cpu" -O2 -Wall -Werror -I"$tmp/dm/gfx/nvn" -I"$tmp" "$test" "$tmp/pacing.a" -o "$tmp/check"
    "$tmp/check"
done
