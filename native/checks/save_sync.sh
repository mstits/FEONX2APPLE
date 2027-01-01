#!/bin/sh
# Compare the public save_sync.h API using only private, synthetic local stores.
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/save-sync.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
host=$PWD/engine/dm/host
fixture=$PWD/native/checks/save_sync.rs
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
san=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -Wall -Werror -Wno-unused-function -O2 -mcpu="$cpu" $san -I"$host" \
    -Xclang -fdump-record-layouts-complete -c "$host/save_sync.c" -o "$tmp/ref.o" > "$tmp/layout"
# Use the same Rust client and front-end callbacks on both sides of the ABI.
build_client() {
    rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort "$fixture"
}
build_client "$@" --cfg save_reference -Clink-arg="$tmp/ref.o" -o "$tmp/reference"
build_client "$@" -o "$tmp/check"
mkdir "$tmp/home"
for binary in reference check; do
    mkdir "$tmp/data"
    if ! env -i HOME="$tmp/home" TMPDIR="$tmp" "$tmp/$binary" "$tmp/data" "$tmp/layout" >"$tmp/$binary.out" 2>"$tmp/$binary.err"; then
        tail -n 20 "$tmp/$binary.err" >&2
        exit 1
    fi
    rm -rf "$tmp/data"
done
diff -u "$tmp/reference.out" "$tmp/check.out"
for record in packed before after; do
    test "$(grep -c "^$record " "$tmp/check.out")" = 224
done
test "$(grep -c "^decision " "$tmp/check.out")" = 448
test "$(grep -c "^commit " "$tmp/check.out")" = 112
echo 'Save sync matched in 224 synthetic archive and lifecycle trials, including lock, rollback and concurrent replacement checks'
echo 'Rust rejected 224 malformed pull journals without changing live saves or backups'
