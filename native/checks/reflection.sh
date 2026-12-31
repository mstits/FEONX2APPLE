#!/bin/sh
# Call the pinned and Rust readers from the same Foundation objects.
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
nvn=$PWD/engine/dm/gfx/nvn
case ${FEO_SANITIZER:-} in
    "") san=; set -- ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -fobjc-arc -Dnvn_refl_from_json=reference \
    -c "$nvn/nvn_refl.m" -o "$work/reference.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib native/reflection.rs -o "$work/reflection.a"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -fobjc-arc -I"$nvn" native/checks/reflection.m \
    "$work/reference.o" "$work/reflection.a" -framework Foundation -framework CoreFoundation \
    -framework Metal -Wl,-dead_strip -o "$work/check"
"$work/check"
