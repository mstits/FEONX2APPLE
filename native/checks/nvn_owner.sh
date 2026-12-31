#!/bin/sh
# Mock replay hooks against nxnative. Pass --metal to also run the native
# owner suite with real view, heap and buffer objects on both backends.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_owner.XXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
host=engine/dm/host
case ${1:-} in
    "") hardware=0 ;;
    --metal) hardware=1 ;;
    *) echo 'Usage: nvn_owner.sh [--metal]' >&2; exit 2 ;;
esac
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -Wall -Werror -Wno-unused-function \
        -I"$work" -I"$host" -I"$nvn" -I"$nvn/include" "$@"
}
# Exercise the actual renderer call site with synthetic present hooks.
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
"$install" adapt formats "$work"
"$install" adapt metal_ops "$work"
sed -n '/^void mtl_ext_tex_release(/,/^}/p' "$stage/nvn_mtl.m" > "$work/ext_release.inc"
compile $san -c "$nvn/nvn_owner.m" -o "$work/ref.o"
compile $san -c "$nvn/nvn_tex.c" -o "$work/tex.o"
cat > "$work/test.rs" <<RS
#![no_main]
#[allow(dead_code)]
#[path="$PWD/native/layout.rs"] mod layout;
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/nvn_owner.rs"] mod nvn_owner;
RS
compare() {
    compile $san "$1" "$work/ref.o" "$work/tex.o" -framework Foundation -framework Metal -o "$work/ref"
    # Keep clang's and Rust's sanitizer runtimes in separate binaries.
    compile -c "$1" -o "$work/fixture.o"
    shift
    rustc "$@" --edition 2024 -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort -O \
        -Clink-arg="$work/fixture.o" -lframework=Foundation -lframework=Metal \
        -lframework=CoreFoundation -lobjc "$work/test.rs" -o "$work/port"
    "$work/ref" > "$work/ref.out"
    "$work/port" > "$work/port.out"
    cmp "$work/ref.out" "$work/port.out"
}
compare native/checks/nvn_owner.m "$@"
echo 'NVN ownership matched 256 synthetic sessions, external image retirement, ghost eviction, program caches, aliases and views'
if [ "$hardware" = 1 ]; then
    compare engine/dm/gfx/tests/t_serial_owner.m "$@"
    cat "$work/port.out"
fi
