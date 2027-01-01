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
build_client() {
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
        native/checks/svc.rs -lframework=CoreFoundation
}
# dm.h supplies its normal weak variadic logger on the Rust side. Dump
# Clang's pinned record layouts so the client can check both module ABIs.
compile $san -DDM_ARM32_IMPL -include dm.h -x c -Xclang -fdump-record-layouts-complete \
    -c /dev/null -o "$work/logger.o" > "$work/layout"
compile -include arm32.h -x c -dM -E /dev/null >> "$work/layout"
compile $san -DREFERENCE -c "$host/hle_svc.c" -o "$work/ref.o"
build_client "$@" --cfg svc_reference -Clink-arg="$work/ref.o" -o "$work/ref"
build_client "$@" -Clink-arg="$work/logger.o" -o "$work/rust"
if [ -z "$san" ]; then
    compile -DREFERENCE -DDM_GAME_MEM_39BIT=1 -c "$host/hle_svc.c" -o "$work/low.o"
    build_client "$@" --cfg svc_reference -Clink-arg="$work/low.o" -o "$work/low"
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
            "$@" "./$side" "$work/layout" > "$side.out" 2>"$side.log" || status=$?
        if [ "$status" != "$expected" ]; then tail -16 "$side.log" >&2; exit 1; fi
    done
    diff -u "$reference.out" rust.out
    if [ "$expected" = 0 ]; then
        test "$(grep -c '^trial ' rust.out)" = 256
        test "$(grep -c '^fragment ' rust.out)" = 384
        if [ "${1:-}" != TEST_ARM32=1 ]; then test "$(grep -c '^errors ' rust.out)" = 256; fi
    elif [ "$expected" = 42 ]; then
        printf 'crash\n' | cmp - rust.out
    elif [ "$expected" = 71 ]; then
        test ! -s rust.out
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
