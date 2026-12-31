#!/bin/sh
# Link the same synthetic clients against the pinned dispatcher and the Rust
# host. Each side gets its own guest reservation and temporary file directory.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-svc.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -I"$host/tests/memory_profile" \
        -I"$host" -DDM_GAME_MEM_ALIAS_ALIGN=0x200000 "$@"
}
compile $san -DREFERENCE native/checks/svc.c "$host/hle_svc.c" -framework CoreFoundation -o "$work/ref"
compile -c native/checks/svc.c -o "$work/clients.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/svc.rs -Clink-arg="$work/clients.o" -lframework=CoreFoundation -o "$work/rust"
if [ -z "$san" ]; then
    compile -DREFERENCE -DDM_GAME_MEM_39BIT=1 native/checks/svc.c "$host/hle_svc.c" \
        -framework CoreFoundation -o "$work/low"
fi
cd "$work"
compare() {
    reference=$1
    expected=$2
    shift 2
    for side in "$reference" rust; do
        status=0
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_ALIAS_SIZE=0x10000000 \
            DM_STACK_SIZE=0x1400000 DM_GUEST_FILE_DIR="$work" DM_GUEST_FILE_CHUNK=64M \
            "$@" "./$side" > "$side.out" 2>"$side.log" || status=$?
        if [ "$status" != "$expected" ]; then tail -16 "$side.log" >&2; exit 1; fi
    done
    diff -u "$reference.out" rust.out
    if [ "$expected" = 0 ]; then
        test "$(grep -c '^trial ' rust.out)" = 256
        test "$(grep -c '^fragment ' rust.out)" = 384
        if [ "${1:-}" != TEST_ARM32=1 ]; then test "$(grep -c '^errors ' rust.out)" = 256; fi
    fi
}
compare ref 0
compare ref 0 TEST_OUNCE=1 DM_PROGRAM_ID=123abc DM_GUEST_FILE=1 DM_GUEST_FILE_PUNCH=0
compare ref 0 DM_GUEST_FILE=1 DM_GUEST_FILE_PUNCH=1 DM_ALIAS_WINDOWS=64 DM_REGIONS="$work/regions.tsv"
if [ -z "$san" ]; then compare low 0 TEST_LOW=1; fi
compare ref 0 TEST_ARM32=1
compare ref 71 TEST_EXIT=1
compare ref 42 TEST_BREAK=1
echo 'SVC matched 256 mapping and 384 fragmentation rounds per layout, 256 invalid-input trials, thread dispatch and teardown.'
