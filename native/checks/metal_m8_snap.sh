#!/bin/sh
# Compare snapshot waits, copy geometry and keeper decisions to nxnative.
# --metal additionally runs real Metal 4 copies of generated pixels.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-snap.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
hardware=0
case ${1:-} in
    "") ;;
    --metal) hardware=1 ;;
    *) echo "Usage: metal_m8_snap.sh [--metal]" >&2; exit 2 ;;
esac
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
pkg=engine/dm/gfx/nvn
src=$pkg/nvn_mtl.m
# Replace the two message sends with deterministic event callbacks. The
# timeout arithmetic, lock ordering and all branches are the original code.
{
    cat <<'C'
#include <stdint.h>
#include <pthread.h>
#include <stdatomic.h>
#include "nvn_gpu_keep.h"
static pthread_mutex_t g_pq_mu = PTHREAD_MUTEX_INITIALIZER, g_gk_mu = PTHREAD_MUTEX_INITIALIZER;
static _Atomic uint64_t g_snap_next, g_cur_frame;
static _Atomic int g_present_discard;
static struct { _Atomic uint64_t ticket, ev; } g_snap[2];
static int g_snap_n = 2;
static uint64_t g_pq_done, g_pq_read;
extern int probe_fg(void), probe_copy(uint64_t, uint64_t), probe_ticket(uint64_t, uint64_t, int);
extern uint64_t probe_clock(void), probe_signaled(void);
extern void probe_warn(void), probe_blocked(int);
extern double probe_gpu(uint64_t);
#define fg_on probe_fg
#define mtl_snap_on() 1
#define now_ns probe_clock
#define mtl_gpu_ms probe_gpu
#define present_wait_timeout probe_ticket
#define RED_ONCE(...) probe_warn()
#define ws_t0() 0ull
#define ws_on() 1
#define ws_put(site, start, blocked) probe_blocked(blocked)
C
    sed -n '
        /^static int snap_slot_free(/p
        /^int mtl_snap_acquire_wait_timeout(/,/^}/p
        /^static const char \*gk_pressure_name(/,/^}/p
        /^static double gk_gpu_ms(/,/^}/p
    ' "$src" | sed -E '
        s/\[g_snap_ev waitUntilSignaledValue:ev timeoutMS:([a-z0-9]+)\]/probe_copy(ev, \1)/g
        s/g_snap_ev.signaledValue/probe_signaled()/g
        s/mtl_snap_acquire_wait_timeout/ref_wait_timeout/g
        s/^static const char \*gk_pressure_name/const char *ref_pressure_name/'
    cat <<'C'
int ref_wait(uint64_t ticket, uint64_t done, uint64_t read, uint64_t event, uint64_t timeout) {
    g_snap[0].ticket = ticket; g_snap[0].ev = event;
    g_pq_done = done; g_pq_read = read;
    return ref_wait_timeout(timeout, NULL);
}
double ref_load(uint64_t frame) { g_cur_frame = frame; return gk_gpu_ms(); }
int ref_step(nvn_gpu_keep *k, uint64_t now, double gpu, int allowed) {
    return nvn_gpu_keep_step(k, now, gpu, allowed);
}
int ref_note(nvn_gpu_keep *k, double period, uint64_t now, int vrr, int cap_fps) {
#define g_gk (*k)
C
    sed -n '/^static void gpu_keep_note(double period).*present_now, each present/,/^}/ {
        /double cap_period =/,/vrr_was = vrr;/p
    }' "$src"
    cat <<'C'
    pthread_mutex_unlock(&g_gk_mu);
    return wake | ((now_longer && !vrr) << 1);
}
void ref_plan(uint64_t *size, uint64_t *cr, int fgc, int scaled, int *whole) {
    struct { uint64_t width, height; } raw = {size[0], size[1]};
    uint64_t tw = size[2], th = size[3];
C
    sed -n '/^    int sub = fgc && !scaled /,/^    if (whole) \*whole = scaled || sub;/p' "$src"
    echo '    size[2] = tw; size[3] = th; }'
} >"$work/reference.c"
"${CC:-clang}" -mcpu="$cpu" -std=c11 -Wall -Wextra -Werror -O2 $san \
    -I"$pkg" -c "$work/reference.c" -o "$work/reference.o"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' >"$FEO_MSL_TABLE"
{
    cat native/metal_m8_snap.rs
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/gpu_keep.rs"] mod gpu_keep;'
    echo '#[path="native/checks/metal_m8_snap.rs"] mod check;'
    echo 'fn main() { check::run(); }'
} | rustc "$@" --edition 2024 --cfg feo_host_msl -O -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Coverflow-checks=yes -Dwarnings -Clink-arg="$work/reference.o" \
    -lframework=Metal -lframework=Foundation - -o "$work/check"
MTL_DEBUG_LAYER=1 "$work/check" "$hardware"
