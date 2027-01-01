#!/bin/sh
# Exercise the pinned SDK observers and Rust callbacks with synthetic frames,
# profiles, page maps and files. Both runs see the same trial sequence.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-regions.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Expose only the pinned observers' table, bitmaps and lifecycle state.
# No observer definitions are changed. ASan needs CC matching nightly's LLVM.
host=engine/dm/host
cc=${CC:-clang}
sed -E '
    /^static .*g_alias; static size_t g_alias_cap;/s/static //g
    /^static .*g_(alias_bits|alias_exposed|mem_ready|monolith_calls|monolith_reserved|snowdrop_large_pages|re_va_size|re_gpu_cap)[ ;]/s/^static //
    /^static void .*regions_thread\(/s/^static //
    /^static void region_table_clear\(/s/^static //
' "$host/hle_svc.c" >"$work/hle_svc.c"
sed '/^static .*g_gf_stop;/s/^static //' "$host/hle_svc_teardown_decl.inc" >"$work/hle_svc_teardown_decl.inc"
sed '/^static void region_table_clear(/s/^static //' "$host/hle_svc_teardown.inc" >"$work/hle_svc_teardown.inc"
"$cc" -O2 -mcpu="$cpu" $san -Wall -Werror -Wno-unused-function -I"$host" \
    -DDM_LOG_IMPL -DDM_GAME_PROFILE_IMPL -Dsleep=finish_snapshot \
    -Xclang -fdump-record-layouts-complete -c "$work/hle_svc.c" -o "$work/fixture.o" >"$work/layout"
"$cc" -E -P -x c -I"$host" -include "$host/dm.h" /dev/null >"$work/headers"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/checks/regions.rs -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-dead_strip \
    -lframework=CoreFoundation -o "$work/check"
cd "$work"
./check abi
for fault in 0 1 2 3 4; do
    for native in 0 1; do
        status=0
        env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" ./check "$native" "$fault" >"$native.out" || status=$?
        if [ "$fault" = 0 ]; then
            test "$status" = 0
        else
            test "$status" = 91
        fi
    done
    cmp 0.out 1.out
done
echo 'regions: 256 profile and bitmap trials, all 9 gates, lifecycle and fatal diagnostics matched'
