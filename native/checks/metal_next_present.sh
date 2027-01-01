#!/bin/sh
# Cross-check queue decisions against nxnative. --metal exercises real
# asynchronous callbacks and synthetic buffer writes on both Metal APIs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-next-present.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
case ${1:-} in
    "") hardware=0 ;;
    --metal) hardware=1 ;;
    *) echo "Usage: metal_next_present.sh [--metal]" >&2; exit 2 ;;
esac
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

src=engine/dm/gfx/nvn/nvn_mtl.m
adapter=installer/src/metal_next_present.rs
{
    cat <<'C'
#import <Metal/Metal.h>
#import <os/lock.h>
#include <stdatomic.h>
#include <pthread.h>
static pthread_mutex_t g_pq_mu = PTHREAD_MUTEX_INITIALIZER, g_link_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_pq_cv = PTHREAD_COND_INITIALIZER, g_link_cv = PTHREAD_COND_INITIALIZER;
static id<MTLSharedEvent> g_snap_ev, g_pring_ev;
static id<MTL4CommandQueue> g_q4;
static dispatch_group_t g_present_readbacks;
static id<MTLDevice> g_dev;
static int g_sdw_mode, g_sdw_depth, g_classic, g_dm_present_link;
static _Atomic int g_covered, g_present_discard, g_link_mode, g_red_once[165];
static _Atomic double g_link_vperiod;
static uint64_t g_pq_in, g_pq_done, g_stall_t0, g_link_tick_ns;
static uint64_t g_present_history, current;
static os_unfair_lock g_res_commit_mu = OS_UNFAIR_LOCK_INIT;
typedef struct { unsigned char bytes[224]; } pq_item;
static pq_item g_pq[8];
static struct timespec base;
uint64_t now_ns(void) { return current; }
void set_state(int mode, int discard, uint64_t done, uint64_t tick, uint64_t now, struct timespec t) {
    g_link_mode = mode; g_present_discard = discard; g_pq_done = done;
    g_link_tick_ns = tick; current = now; base = t;
}
void set_gpu(id<MTL4CommandQueue> q, id<MTLSharedEvent> event) {
    g_q4 = q; g_snap_ev = event; g_pring_ev = event;
    g_present_readbacks = q ? dispatch_group_create() : nil;
}
#define clock_gettime(id,ts) (*(ts) = base)
C
    sed -n '
        /^#define STALL_NS /p
        /^int mtl_link_silent(/p
        /^int mtl_link_rate(/p
        /^static struct timespec link_deadline(.* {$/,/^}/p
        /^int mtl_present_texture_ready(/,/^}/p
        /^static inline uint64_t commit_now(/p
        /^static inline uint64_t q4_commit_elapsed(/,/^}/p
    ' "$src" | sed -e 's/^static struct timespec link_deadline/struct timespec ref_deadline/' \
        -e 's/^int mtl_/int ref_/'
    # Exercise the adapter tables themselves with the shared test state.
    sed -n '/^const FEEDBACK: .*const struct {$/,/^};/p' "$adapter" |
        sed 's/^const FEEDBACK: .*const struct {$/const struct {/'
    sed -n '/^const WAITS:/,/^"#;/p' "$adapter" | sed -n '/^const struct {$/,/^};/p'
    cat <<'C'
// Exercise the real watchdog formatter with separate scalar values.
static uint64_t g_stat_pass, g_stat_draw, g_stat_args_enc, g_stat_args_reuse, g_stat_args_patch;
static uint64_t g_vbuf_resolve, g_vbuf_reuse, g_vbuf_set, g_vbuf_skip, g_vbuf_copies, g_vbuf_copy_bytes;
static uint64_t g_bw_load, g_bw_store, g_pass_full_rw, g_udc_saved_bytes, g_alloc_shares, g_alloc_waits, g_alloc_grown;
static int g_alloc_n, g_rb_started, g_rb_busy, g_rb_sleeping, g_pq_inflight, g_link_owns_layer;
static _Atomic uint64_t g_fence, g_done, g_fb_done, g_rx_queued, g_ubc_head, g_ubc_done;
static _Atomic int g_up_pending, g_up_alloc_busy[3], g_rx_held, g_rx_drain, g_present_suspended, g_sub_thread_set;
static _Atomic uint32_t g_ubc_sleeping, g_ubc_waiting;
static uint64_t g_alloc_fence[3], g_pq_read, report;
static unsigned g_up_seq;
static void *g_rb_head;
static id g_cb, g_up_cb;
static char logbuf[1024];
static void cbs_fly_report_trylock(uint64_t ticket) { report = ticket; }
void dm_log(const char *fmt, ...) {
    va_list args; va_start(args, fmt); vsnprintf(logbuf, sizeof(logbuf), fmt, args); va_end(args);
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
C
    sed -n '/^const STATS: .*const struct {$/,/^};/p' "$adapter" |
        sed 's/^const STATS: .*const struct {$/const struct {/'
    sed -n '/^void mtl_wait_state_dump(void) {$/,/^}/p' "$src" |
        sed 's/^void mtl_wait_state_dump/void ref_wait_state_dump/'
    cat <<'C'
extern void mtl_wait_state_dump(void);
int check_dump(uint64_t n) {
    int mask = n & 255;
    g_done = n; g_fence = n ^ 1; g_fb_done = n + 2;
    for (int j = 0; j < 3; j++) { g_alloc_fence[j] = n + 5 + j; g_up_alloc_busy[j] = mask + j; }
    g_up_pending = mask - 1; g_up_seq = n; g_rb_started = mask + 3;
    g_rb_head = mask & 1 ? &g_rb_head : NULL; g_rb_busy = mask + 4; g_rb_sleeping = mask + 5;
    g_rx_held = mask + 6; g_rx_drain = mask + 7; g_rx_queued = n + 8;
    g_ubc_head = n + 9; g_ubc_done = n + 10; g_ubc_sleeping = mask + 11; g_ubc_waiting = mask + 12;
    g_pq_in = n + 13; g_pq_read = n + 14; g_pq_done = n + 15; g_pq_inflight = mask + 16;
    g_link_owns_layer = mask + 17; g_present_suspended = mask + 18; g_sub_thread_set = mask + 19;
    g_cb = (mask & 2) ? @"main" : nil; g_up_cb = (mask & 4) ? @"upload" : nil;
    report = 0; ref_wait_state_dump();
    char ref[sizeof logbuf]; strcpy(ref, logbuf); uint64_t expected = report;
    logbuf[0] = 0; report = 0; mtl_wait_state_dump();
    return !strcmp(ref, logbuf) && expected == report;
}
extern void feo_m8_submit(id, id, id, id, id, const void *, int, void (^)(int));
static _Atomic int removed;
void feo_m8_fx_remove(id buffer) {
    if (buffer) atomic_fetch_add(&removed, 1);
}
void feo_m8_display_lost(id error, const char *site) {
    fprintf(stderr, "%s: %s\n", site, [[error description] UTF8String]); abort();
}
// Use a native stack block and let Metal's handler outlive this call.
void submit_nested(id cb, id al, id buf, int kind, int *result, dispatch_semaphore_t sem) {
    struct { __unsafe_unretained id scaler, input, output; } state = {nil, nil, nil};
    atomic_store(&removed, 0);
    feo_m8_submit(cb, al, buf, buf, nil, &state, kind, ^(int value) {
        *result = atomic_load(&removed) == 1 ? value : -1;
        dispatch_semaphore_signal(sem);
    });
}
C
} >"$work/ref.m"
"${CC:-clang}" -mcpu="$cpu" -std=gnu11 -fobjc-arc -Wall -Wextra -Werror -O2 $san \
    -c "$work/ref.m" -o "$work/ref.o"
{
    cat native/metal_next_present.rs
    echo '#[path="native/checks/metal_next_present.rs"] mod check;'
    echo 'fn main() { check::run(); }'
} | rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Coverflow-checks=yes -Dwarnings -Clink-arg="$work/ref.o" \
    -lframework=Metal -lframework=Foundation - -o "$work/check"
MTL_DEBUG_LAYER=1 "$work/check" "$hardware"
