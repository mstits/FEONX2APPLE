#!/bin/sh
# Compare timing, ownership, region capture and resident-span calculations
# directly with the corresponding functions of the pinned Metal driver.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m8-present.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
src=engine/dm/gfx/nvn/nvn_mtl.m
case ${FEO_SANITIZER:-} in
    "") san=; set -- ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
{
    cat <<'C'
#include <stdint.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <pthread.h>
#include <string.h>
#include <os/lock.h>
typedef size_t NSUInteger;
double g_present_gpu_s, quantiles[3];
#define MLOG(format, which, x, y, z) do { quantiles[0]=(x); quantiles[1]=(y); quantiles[2]=(z); } while (0)
uint64_t g_pq_done, g_pq_read;
int g_pq_inflight, g_classic_busy;
_Atomic int g_link_presenting;
pthread_cond_t g_pq_cv = PTHREAD_COND_INITIALIZER;
os_unfair_lock g_mu = OS_UNFAIR_LOCK_INIT;
uint64_t pool_wired_bytes_locked(uintptr_t, uintptr_t);
C
    sed -n '/^static void present_gpu_note(.* {$/,/^}/p
        /^static void pq_done_catchup_locked(.* {/,/^}/p
        /^typedef struct .*} census_rng;/,/^void mem_census(.* {/{ /^void mem_census(/!p; }' "$src" |
        sed -e 's/^static //' -e 's/pq_done_catchup_locked/ref_catchup/'
    echo 'int ref_slot(uint64_t ticket, int g_fg_owing, uint64_t g_fg_shown) {'
    sed -n '/^    int alloc_i = g_fg_owing/p' "$src"
    echo 'return alloc_i; }'
    echo 'uint64_t ref_luma(const uint8_t *q, NSUInteger w, NSUInteger h, uint8_t *out) { uint64_t sum = 0;'
    sed -n '/uint8_t g\[4096\]; NSUInteger ng = 0;/,/sum += q\[4 \* k\]/p' "$src"
    echo 'memcpy(out, g, ng); return sum; }'
} >"$work/reference.c"
"${CC:-clang}" -std=c11 -O2 -mcpu="$cpu" -Wall -Werror $san -c "$work/reference.c" -o "$work/reference.o"
rustc "$@" --edition=2024 -O --test -Ctarget-cpu="$cpu" -Coverflow-checks=yes -Dwarnings \
    native/metal_m8_present.rs -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check"
