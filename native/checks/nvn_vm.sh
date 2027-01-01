#!/bin/sh
# The pinned mapper and Rust operate on the same synthetic reservations,
# shared tables and Metal callbacks. Suppress actual OS remaps on both sides.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_vm.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
sed -n '
    /^static void \*grow_pool_table(/,/^}/p
    /^typedef struct .*NVNmemoryPool \*phys;.*} map_req;/p
    /^enum { VPT_LEAF =/,/^static const vpte \*vpt_get(/p
    /^void nvn_vpool_note(/,/^static void vunmap_run(int all) {/p
    /^static void vunmap_run(int all) {/,/^}/ { /^static void vunmap_run(int all) {/!p; }
    /^static void vshadow_snap_drop(/,/^}/p
    /^static size_t vshadow_first(/,/^}/p
    /^void nvn_shadow_sub_begin(/,/^static void wb_locked(/ {
        /^static void wb_locked(/!p
    }
    /^static int vpool_map(/,/^}/p
' "$pkg/hle_nvn.c" > "$work/reference.inc"
sed -n '/^static __attribute__((unused)) void nvn_vp_teardown_extra(void) {/,/^}/p' \
    "$pkg/hle_nvn.c" > "$work/shutdown.inc"
echo 'void ref_reset(void) {' >> "$work/shutdown.inc"
sed -n '/^    os_unfair_lock_lock(&g_vp_mu);/,/^    os_unfair_lock_unlock(&g_vp_mu);/p' \
    "$pkg/hle_nvn_teardown.inc" >> "$work/shutdown.inc"
echo '}' >> "$work/shutdown.inc"
sed -n '/^const struct feo_nvn_map_bindings {/,/^} feo_nvn_map_state = /p' \
    installer/src/nvn_objects.rs > "$work/bindings.inc"
sed -n '/^_Static_assert(sizeof(struct vpool)/,/^uint64_t feo_nvn_vm_app_pool(/p' \
    installer/src/nvn_runtime.rs >> "$work/bindings.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Only declarations, macro substitutions and access to static symbols
# belong in this bridge. The test and generated cases run in Rust.
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-sign-compare -Wno-unused-function -Wno-unused-variable -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host -x c -c -o "$work/reference.o" - <<'C'
#include <mach/mach.h>
#include <os/lock.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <sys/mman.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_obj.h"
#include "nvn_mtl.h"
static _Atomic uint64_t g_unaddr_gen;
#undef DM_GAME_APP_POOL
#define DM_GAME_APP_POOL (8ull << 20)
extern void fixture_log(const char *);
void dm_log(const char *format, ...) {
    char text[512]; va_list args; va_start(args, format);
    vsnprintf(text, sizeof text, format, args); va_end(args); fixture_log(text);
}
extern void *fixture_mmap(void *, size_t, int, int, int, off_t);
extern int fixture_munmap(void *, size_t);
extern int fixture_mprotect(void *, size_t, int);
extern kern_return_t fixture_remap(vm_map_t, vm_address_t *, vm_size_t, vm_address_t,
    int, vm_map_t, vm_address_t, boolean_t, vm_prot_t *, vm_prot_t *, vm_inherit_t);
extern int feo_nvn_map_shadow(void *,const void *,const uint8_t *);
extern void fixture_shadow_free(void *);
extern void fixture_shadow_cut(void *,uint64_t,uint64_t);
#define mmap fixture_mmap
#define munmap fixture_munmap
#define mprotect fixture_mprotect
#define vm_remap fixture_remap
#define vshadow_map feo_nvn_map_shadow
#define vshadow_cut fixture_shadow_cut
#define nvn_shadow_sub_begin ref_begin
#define nvn_shadow_sub_end ref_end
#define nvn_shadow_gen ref_gen
#define nvn_shadow_active ref_active
#define nvn_shadow_stats ref_stats
#define nvn_shadow_arm ref_arm
#define nvn_shadow_arm_gml ref_batch
#define nvn_shadow_trim ref_trim
#define nvn_vpool_note ref_note
#define nvn_vpool_unmapped ref_unmapped
#include "reference.inc"
static void vshadow_free(struct vshadow *e) { fixture_shadow_free(e); }
#include "bindings.inc"
#include "shutdown.inc"
uint8_t *ref_reserve(pool_t *o) { return vpool_reserve(o); }
void ref_release(pool_t *o) { vpool_release(o); }
void ref_taken(pool_t *o) { vpool_taken(o); }
int ref_map(struct vpool *v, const map_req *r) { return vpool_map(v,r); }
void ref_collect(void) { vunmap_run(0); }
C
rustc "$@" --edition 2024 --cfg feo_host_msl --cfg feo_nvn_vm_fixture --test -Dwarnings -O -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/reference.o" native/nvn_map.rs -o "$work/check"
"$work/check"
