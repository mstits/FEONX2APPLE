#!/bin/sh
# Exercise the installed Metal replay-page adapters without any GPU work.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_write.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
src=engine/dm/gfx/nvn/nvn_mtl.m
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$src" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Compile the actual page-table code with the engine's interval routines
# and lock. The fixture supplies the snapshot enablement and watermark.
extract() {
    awk '
        /^void \*feo_pending_resize\(/ { print }
        /^typedef struct .*lo, hi, fence; } gwi_ent;/ { emit = 1 }
        /^enum { SBW_INIT/ { emit = 0 }
        /^enum { GW_BITS/ { emit = 1 }
        /^static uint64_t g_ubp_made/ { emit = 0 }
        /^static inline unsigned gw_slot_b/ { emit = 1 }
        /^\/\/ ---------- Submit-time uniform snapshots/ { emit = 0 }
        /^\/\/ For submit-time uniform copies/ { emit = 1 }
        /^\/\/ The records the host writes/ { emit = 0 }
        /^\/\/ Coalesce contiguous, duplicate, and overlapping GPU write spans/ { emit = 1 }
        /^\/\/ The submission.s GPU writes go into the page tables/ { emit = 0 }
        /^    if \(nsp > 1\)/ {
            print "static int merge(int nsp, int sorted) {"
            emit = 1
        }
        /^    int nw = 0;/ && emit {
            print "    return nsp; }"
            emit = 0
        }
        /^static uint64_t gw_set_fence\(/ { emit = 1 }
        /^static uint64_t gw_fence_since\(/ { exit }
        emit { print }
    ' "$1" > "$work/writes.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -I"$work" native/checks/metal_write.c "$@"
}
extract "$src"
compile $san -o "$work/reference"
extract "$stage/nvn_mtl.m"
compile -c -o "$work/fixture.o"
# Fault-inject the page and span allocators. Each executable links the sanitizer
# runtime for its own implementation language.
sed '/^    fn calloc(/i\
    #[link_name = "test_calloc"]
/^    fn realloc(/i\
    #[link_name = "test_realloc"]
' native/metal_write.rs > "$work/port.rs"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_pending.rs"] mod metal_pending;
#[path="$work/port.rs"] mod metal_write;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal write tracking matched 256 synthetic sessions, rehash, mask gaps, set overflow, span merging and allocation failure'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$side"
    done
fi
