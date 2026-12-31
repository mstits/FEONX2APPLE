#!/bin/sh
# Compare the generated table, Mach-O lookup, assembly gates, register
# adapters and guest memory on the same synthetic inputs in two processes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-arm32.XXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cargo build -q --locked --release -p feo-install --bin feo-compile
compiler=$PWD/target/release/feo-compile
(cd "$host" && "$compiler" arm32 "$work/arm32_bridges_gen.h")
export FEO_ARM32_BRIDGES="$work/arm32_bridges_gen.rs"
compile() {
    "$cc" -I"$host" -I"$work" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function $san "$@"
}
compile -c "$host/arm32_entry.S" -o "$work/entry.o"
compile native/checks/arm32.c "$host/hle_arm32.c" "$work/entry.o" -Wl,-dead_strip -o "$work/reference"
# Nightly rustc supplies its own ASan runtime. Keep the shared C callback
# object independent of Apple Clang's runtime when linking this side.
san=
compile -DRUST_HOST -c native/checks/arm32.c -o "$work/fixture.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    - -Clink-arg="$work/fixture.o" -Clink-arg="$work/entry.o" -o "$work/native" <<'RS'
#![no_main]
#[path = "native/arm32.rs"] mod arm32;
RS
cd "$work"
ulimit -c 0
for side in reference native; do
    for mode in normal early slot pool trap insn branch; do
        status=0
        set --
        if [ "$mode" != normal ]; then set -- "$mode"; fi
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "./$side" "$@" \
            >"$side.$mode.out" 2>"$side.$mode.log" || status=$?
        expected=86
        if [ "$mode" = normal ]; then expected=0; fi
        if [ "$status" != "$expected" ]; then
            tail -25 "$side.$mode.log" >&2; exit 1
        fi
        sed '/reserved 4 GiB guest window at /d' "$side.$mode.log" >"$side.$mode.norm"
        if [ "$side" = native ]; then
            cmp "reference.$mode.out" "native.$mode.out"
            cmp "reference.$mode.norm" "native.$mode.norm"
        fi
    done
done
test "$(grep -c 'UNBRIDGED HLE:' native.normal.log)" -eq 2
tail -1 native.normal.out
