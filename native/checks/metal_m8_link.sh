#!/bin/sh
# Exercise the actual delegate, queue and layer handoff with the engine's
# stand-in display link and a deterministic clock. No window, GPU or title.
set -eu
cd "$(dirname "$0")/../.."
dir=$(mktemp -d "${TMPDIR:-/tmp}/metal-m8-link.XXXXXXXX")
trap 'rm -rf "$dir"' EXIT
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
src="$nvn/nvn_mtl.m"
stage="$dir/dm/gfx/nvn/nvn_mtl.m"
mkdir -p "$(dirname "$stage")"
cp "$src" "$stage"
for part in formats metal_ops metal_driver_pr25; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$dir"
done
grep -q '^} feo_m8_link = ' "$stage"

# Both sides see the same layout and clocks. Export private test state to
# the Rust driver while keeping function-local statics local.
{
    echo '#import <Metal/Metal.h>'
    echo '#include <stdatomic.h>'
    echo '#include <errno.h>'
    echo '#include <pthread.h>'
    echo '#include "nvn_obj.h"'
    echo '#include "nvn_link_drain.h"'
    echo '#include "nvn_present_history.h"'
    sed -n '/^#import <QuartzCore\/CAMetalDisplayLink.h>/,/^#define CAMetalDisplayLink /p' "$nvn/../tests/t_present_rescue.m"
    sed -n '/^@interface FakeLinkUpdate/,/^@implementation FakeLinkUpdate/{p;}' "$nvn/../tests/t_link_latch_cb.m"
    echo '@end'
    cat <<'PROTOTYPES'
void dm_log(const char *fmt, ...) { va_list args; va_start(args, fmt); vprintf(fmt, args); va_end(args); puts(""); }
uint64_t now_ns(void);
int front_screen_max_fps(void), front_screen_variable_refresh(void);
void *front_metal_layer(void);
void gpu_keep_wake(void), present_ring_free(void), sub_commit_wait(uint64_t);
int fg_on(void);
int test_wait(pthread_cond_t *, pthread_mutex_t *, const struct timespec *);
#define pthread_cond_timedwait test_wait
#define g_gpu feo_gpu_frames
PROTOTYPES
    sed -n '/^static _Atomic int g_gfx_teardown;/p' "$nvn/nvn_teardown_decl.inc"
    sed -n '/^#define MLOG(/p
            /^#define MDIE(/p
            /^static id<MTL4CommandQueue> g_p*q4;/p
            /^static _Atomic uint32_t g_present_qos;/p
            /^static pthread_mutex_t g_pq_mu/,/^static uint64_t g_pq_read;/p
            /^#define GRING /,/^static _Atomic uint64_t g_cur_frame;/p
            /^static nvn_present_history g_present_history =/p
            /^static void pres_seen(.*) {/s/ {.*$/;/p
            /^static void pq_done_catchup_locked(.*) {/,/^}/p
            /^static uint64_t g_fg_shown;/,/^static id<MTLSharedEvent> g_ext_ev;/p
            /^static int present_now(.*) {/s/ {.*$/;/p
            /^static struct timespec link_deadline(.*) {/,/^}/p' "$src"
} | sed -E 's/^static //;s/; static /; /g' >"$dir/common.inc"
sed -n '/^#define PQ 8$/,/^void mtl_present_discard(int on) {/p' "$src" >"$dir/pin.inc"
sed -n '/^#define PQ 8$/,/^uint32_t mtl_present_qos(void);/p
        /^struct timespec feo_late_deadline/,/^}/p' "$stage" >"$dir/port.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings --test -Ctarget-cpu="$cpu" -O native/metal_m8_link.rs -o "$dir/unit"
"$dir/unit"
for version in pin port; do
    {
        cat "$dir/common.inc"
        sed -E '/^static /{s/^static //;s/; static /; /g;}' "$dir/$version.inc"
        sed -n '/^int mtl_link_rate(void) {/p' "$src"
    } >"$dir/$version.m"
    rustc "$@" --edition 2024 -Dwarnings --cfg "$version" -Ctarget-cpu="$cpu" -O \
        --crate-type staticlib -Cpanic=abort native/checks/metal_m8_link.rs -o "$dir/$version.a"
    "${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -mmacosx-version-min=26.0 -Wall -Wextra -Werror \
        -Wno-unused-function -Wno-unused-variable -I"$nvn" -I"$nvn/include" $san \
        "$dir/$version.m" "$dir/$version.a" -framework Foundation -framework CoreFoundation \
        -framework Metal -framework QuartzCore -Wl,-dead_strip -o "$dir/$version"
    for fifo in 0 1; do
        DM_LINK_VTICK=1 DM_PRESENT_FIFO=$fifo "$dir/$version" >"$dir/$version-$fifo.out"
    done
done
for fifo in 0 1; do
    test -s "$dir/pin-$fifo.out"
    cmp "$dir/pin-$fifo.out" "$dir/port-$fifo.out"
done
echo 'Metal display-link callback, layer handoff and classic queue matched pinned presentation histories'
