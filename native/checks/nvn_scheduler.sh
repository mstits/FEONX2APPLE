#!/bin/sh
# The fixture runs real mutexes with deterministic dispatch and condition
# wakeups. Only the synthetic executable links the pinned reference code.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_scheduler.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
sed -n '
    /^typedef struct acq_wait acq_wait_t;/p
    /^static pthread_mutex_t g_susp_mu = /,/^__thread _Atomic int dm_host_work;/p
    /^static _Atomic uint64_t g_frame;/,/^uint64_t dm_nvn_frame_count(void) {/p
    /^struct acq_wait {/,/^static pthread_cond_t acq_cv = /p
' "$pkg/hle_nvn.c" > "$work/state.inc"
sed -n '/^const SCHEDULER_DET: /,/^static int fps_step_cap(void);/p' installer/src/nvn_runtime.rs |
    sed '1s/.*r#"//' >> "$work/state.inc"
sed -n '/^_Static_assert(sizeof(acq_wait_t)/,/^void feo_nvn_scheduler_sleep(/p' \
    installer/src/nvn_runtime.rs > "$work/accessors.inc"
sed -n '
    /^static void gfx_enter(void) {/,/^void dm_gfx_quit_begin(void) {/ {
        /^__attribute__((weak))/!p
    }
    /^static uint64_t det_pace_ns(void) {/,/^NVN(nvnWindowAcquireTexture,/ {
        /^NVN(/!p
    }
' "$pkg/hle_nvn.c" | sed -E 's/^static (void|uint64_t) nvn_acq_/\1 nvn_acq_/' > "$work/reference.inc"
sed -n '
    /^int feo_nvn_sync_acquire(/,/^}/p
    /^void feo_nvn_acquire_unref(/p
    /^void feo_nvn_acquire_pace(/,/^}/p
    /^void feo_nvn_host_work(/p
    /^uint64_t feo_nvn_present_period(/p
    /^void feo_nvn_present_row(/p
    /^int feo_nvn_pc_fps_step_cap(/p
' installer/src/nvn_objects.rs >> "$work/reference.inc"

sed -n '/^static int rt_on(void) {/,/^static void sleep_until_ns(uint64_t dl) {/ {
    /^static void sleep_until_ns/!p
}' "$pkg/hle_nvn.c" > "$work/rt.inc"
sed -n '/^_Static_assert(sizeof(rt_thr)/,/^uint64_t feo_nvn_rt_cycles(/p' \
    installer/src/nvn_runtime.rs > "$work/rt_accessors.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort --cfg test \
    --crate-type=staticlib native/checks/nvn_scheduler.rs -o "$work/scheduler.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_scheduler.c "$work/scheduler.a" -o "$work/check"
DM_RT=1 DM_RT_FRAME=1 DM_RT_COMP=auto "$work/check"
DM_RT=1 DM_RT_FRAME=1 DM_RT_COMP=4 "$work/check" rt
DM_RT=1 DM_RT_FRAME=0 DM_RT_COMP=auto "$work/check" rt
DM_RT=0 DM_RT_FRAME=1 DM_RT_COMP=auto "$work/check" rt
