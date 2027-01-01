#!/bin/sh
# Replay the pin and staged renderer's real argument planners and buffer
# builders against identical Rust-generated inputs. No Metal device needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_buffers.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
done

extract() {
    # Keep both translations on the staged snapshot layout. Only the
    # named slot fields are used by the pinned lookup implementation.
    awk '
        /^_Static_assert\(sizeof\(ubd_ent\) == 56/ || /^extern uint64_t feo_hz_deferred\(/ ||
            /^const uint8_t \*feo_hz_contents\(/ { print }
        /^static void ubd_read\(/ { emit=1 }
        /^\/\/ Reconstruct \[lo, lo \+ live\)/ { emit=2 }
        /^static uint64_t ub_pad_gpu_copy\(/ || /^typedef struct \{ const uint8_t \*base\[16\]/ { emit=0 }
        /^static int c0_ssbo_base\(/ { emit=1 }
        /^static inline uint64_t bound_handle\(/ { emit=1 }
        /^static inline uint64_t ub_bound\(/ || /^static uint64_t ucb_handle\(/ ||
            /^static inline uint32_t ubq_hash\(/ { print }
        /^static uint64_t g_ubs_made,/ { emit=2 }
        /^static uint32_t g_dispatch_dim\[/ { emit=2 }
        /^\/\/ Prepare any short-bound uniform/ { emit=2 }
        /^enum \{ CBSIZE_WORDS/ { emit=2 }
        /^\/\/ Whether a block of sh can be patched/ { emit=2 }
        /^static int encode_args_\(/ { after_encode=1 }
        /^static inline int args_hu_clean\(/ { after_hu=1 }
        /^\/\/ Whether sh has any binding that accesses/ { emit=2 }
        /^static struct \{ uint64_t epoch, sbgen, asgen, gpu;/ { emit=2 }
        /^static uint64_t g_geo_bind\[/ ||
            / int ub_padded_prepare_sh_slow\(/ || /^static uint64_t cbsize_table\(/ ||
            /^\/\/ The shader lists of the last CBS_FLY/ || /^static inline int args_hu_clean\(/ ||
            / int encode_args_slow\(/ || / int ab_block_live\(/ || / int encode_args_patch_push\(/ { emit=0 }
        emit { print }
        /^}/ {
            if (emit==1) emit=0
            if (after_encode || after_hu) emit=2
            after_encode=after_hu=0
        }
    ' "$1" > "$work/plans.h"
    awk '
        /uint64_t \*page = table.contents;|extern void feo_buffer_pages\(/ { emit=1 }
        emit && /free\(source\);/ { exit }
        emit {print}
    ' "$1" > "$work/pages.h"
    awk '
        /if \(bank == 0 && sh->mesh_kind == 2 && g_mtk_c0_cpu\)|int indirect = sh->mesh_kind == 2 && g_mtk_c0_cpu/ { emit=1 }
        /slots\[aid\] = dgpu;/ { exit }
        emit { print }
    ' "$1" > "$work/dispatch.h"
}

# Only the shader fields touched by these functions, with pinned dimensions.
awk '/^    uint(8|16|32)_t (ub_fix_|dsr_ubo_mask,|ab_sp_tex_ix|ab_push_aid|ab_np,|ab_cbuf_only,|ab_sp_ok,|ab_push_ok,|ab_has_cbsize,|bd_sampu,)/' \
    "$nvn/nvn_mtl.m" > "$work/fields.h"

cat > "$work/fixture.m" <<'OBJC'
#import <Metal/Metal.h>
#include <pthread.h>
#include "nvn_obj.h"
#include "nvn_refl.h"

@interface SampleDevice : NSObject
@end
@implementation SampleDevice
- (void)getDefaultSamplePositions:(MTLSamplePosition *)pos count:(NSUInteger)n {
    for (unsigned i = 0; i < n; ++i)
        pos[i] = (MTLSamplePosition){((i * 3 + n) & 15) / 16.f, ((i * 7 + n) & 15) / 16.f};
}
@end
static SampleDevice *g_dev;
enum { NTEX=256, SBQ_MAX=131072, ZA_LOW=0x100000, GSR_N=8 };
typedef struct {
    nvn_refl rf; uint32_t sb_ro; uint8_t mesh_kind;
    #include "fields.h"
} NvShader;
static struct {
    p_bind_buf ubo[7][16], ssbo[7][16];
    uint64_t tex[7][256], img[7][32], samp[7][128], acceleration[7][32];
    int tex_base, samp_base;
} S;
typedef struct {
    uint64_t addr; uint32_t len, gen; uint64_t gpu;
    uint8_t *cpu; void *buf; uint32_t copy_len; uint8_t state;
} ubq_slot, sbq_slot;
typedef struct { uint64_t done; ubq_slot *slot; uint32_t cap, n, gen; } mtl_ubq, mtl_sbq;
static mtl_ubq *g_ubq_cur_tab, *g_sbq_cur_tab;
static struct { uint64_t lo, hi, fence; } g_gsr[GSR_N];
static pthread_mutex_t g_gsr_mu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_gsr_n, g_fence, g_sbq_gpu, g_sbq_used;
static uint32_t flags;
static int g_res_check_on, g_args_mesh, g_gml_on, g_sbw_over, g_pend_over;
#define bit(n) ((flags >> (n)) & 1u)
#define ubwp_since(a,b,c) bit(0)
#define ubwp_since_exact(a,b,c) bit(1)
static int pend_last(uint64_t a, uint64_t n);
static int pend_hits(uint64_t a, uint64_t n) { return pend_last(a, n) != -1; }
#define sbw_hits_exact(a,b) bit(3)
static int hw_sub_hits(uint64_t a, uint64_t e) { return bit(4); }
static int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) {
    *lo = a; *hi = a + 0x1000; return !bit(5);
}
static int mtl_gpu_addr(uint64_t addr, uint64_t n, void **buf, uint64_t *off, uint64_t *gpu) {
    *gpu = addr + 0x10000000;
    return !(addr & 0x8000) && n <= 4096 * (1 + ((flags >> 8) & 7));
}
#define RED_ONCE(...) ((void)0)
#define dm_sdk_ounce() bit(6)
static struct { uint32_t samples; } g_pass;
static uint64_t g_arena_epoch, g_cbsize_gen[7], g_ssbo_gen[7], g_as_gen[7], g_tex_gen[7], g_samp_gen[7], g_img_gen[7];
static _Alignas(256) uint8_t scratch[DMSH_DRV_SIZE];
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
static unsigned allocations;
static arena_at arena_take_u(size_t n, __unsafe_unretained id<MTLBuffer> *use) {
    *use = nil;
    memset(scratch, 0xab, sizeof scratch);
    return (arena_at){32, scratch, 0x100000 + ++allocations * 4096ull};
}
static unsigned reports;
static int za_wants_text(int aside) { return reports < 4; }
static void za_count(int aside) { reports++; }
static void za_note(const char *w, int aid, uint64_t address) {
    printf("%s %d %llu\n", w, aid, (unsigned long long)address);
    reports++;
}
static uint8_t bytes[128], saved[128], update[128], shadow_bytes[128];
typedef struct { uint64_t lo, hi, phys_lo, phys_hi, gpu; size_t off; struct { uint8_t *contents; } buf; } ubd_ent;
// The staged reader copies into the supplied buffer. Allocating a new
// GPU shadow on this path is an error, including for an empty update.
uint64_t feo_hz_allocate(size_t n, uint8_t **cpu) { abort(); }
static ubd_ent g_ubd[1];
static int g_nubd, g_npend, g_pc_rep_tp = 1;
static uint64_t g_ubo_rc_gen, pool_gen, sparse_gen, g_ubp_ready, waits;
enum { UBQ_MAX = 4096 };
static uint64_t pool_gen_cur(void) { return pool_gen; }
static uint64_t nvn_sparse_gen_fast(void) { return sparse_gen; }
static int pc_tp(void) { return !bit(14); }
static int mtl_ub_snap_mode(void) { return bit(15) ? 2 : 1; }
static int sbw_hits(uint64_t a, uint64_t e) { return bit(16); }
static int ubd_hits(uint64_t a, uint64_t e) { return a < g_ubd[0].hi && e > g_ubd[0].lo; }
static int ubd_covers(uint64_t a, uint64_t e) { return a >= g_ubd[0].lo && e <= g_ubd[0].hi; }
static int pend_last(uint64_t a, uint64_t n) { return bit(2) && g_npend ? 0 : -1; }
static int pend_read_at(int at, uint64_t a, uint64_t n, void *out, int *kind) {
    *kind = 2;
    if (!bit(18)) return 0;
    memset(out, 0x83, n);
    return 1;
}
static int ubp_shadow(uint64_t a, uint64_t e, uint64_t *gpu, const uint8_t **p) {
    *p = shadow_bytes; return bit(19);
}
static int ubp_get(uint64_t a, uint64_t e, uint64_t *gpu, const uint8_t **p) {
    *p = shadow_bytes; return bit(20);
}
static void ubc_wait(uint64_t n) { waits++; }
static int mtl_addr(uint64_t a, uint64_t n, void **buf, uint64_t *off) { return !bit(21); }
static int gw_live(uint64_t a, uint64_t e) { return bit(22); }
int nvn_sparse_read_alias(uint64_t a, uint64_t e) { return bit(23); }
static int nvn_host_readable(uint64_t a, uint64_t n) { return !bit(24); }
#include "plans.h"
#define emit(v) fwrite(&(v), sizeof(v), 1, stdout)
void run_case(unsigned seed, uint32_t mode, nvn_rbind *b, int count, p_bind_buf *buf, uint64_t *handles) {
    if (!g_dev) g_dev = [SampleDevice new];
    flags = mode;
    int st = seed % 5;
    NvShader shader = {0}, *sh = &shader;
    sh->rf.nb = count; sh->rf.b = count ? b : NULL;
    sh->rf.sblen = bit(7); sh->rf.htab = bit(10); sh->rf.tbias_n = bit(11);
    sh->rf.drv_read[0] = bit(12); sh->rf.drv_read[2] = bit(13);
    sh->mesh_kind = seed % 3; sh->sb_ro = flags >> 16;
    uint64_t values[256];
    for (int i = 0; i < 256; i++) values[i] = (i % 3) ? i : handles[i];
    g_res_check_on = seed % 17 == 0; g_args_mesh = bit(9); reports = 0;
    args_check_addresses(&sh->rf, values, 8 * (seed % 257), st);
    ub_fix_init_sh(sh); ab_ix_build(sh); ab_gix_build(sh);
    int results[] = {args_cbuf_only(sh), args_slot_patchable(sh), args_pool_patchable(sh),
        args_need_rmu_build(sh), args_uses_push(sh), args_push_patchable(sh)};
    emit(results); emit(reports);
    fwrite(&sh->ub_fix_short, sizeof *sh - offsetof(NvShader, ub_fix_short), 1, stdout);

    // Probe clean, rejected and colliding snapshots, including cached states.
    ubq_slot slots[16] = {0};
    mtl_ubq tab = {.slot=slots, .cap=16, .n=2, .gen=123};
    g_ubq_cur_tab = g_sbq_cur_tab = &tab;
    uint64_t addr = 0x4000 + ((seed & 15) << 4);
    unsigned at = ubq_hash(addr, 15);
    slots[at] = (ubq_slot){.addr=addr + 16, .gen=123};
    at = (at + 1) & 15;
    slots[at] = (ubq_slot){.addr=addr, .gen=seed % 11 ? 123 : 122, .len=4096, .copy_len=seed % 7 ? 4096 : 63};
    g_npend = 1; g_gml_on = bit(11); g_sbw_over = bit(12); g_pend_over = bit(13);
    memcpy(S.ssbo[5], buf, sizeof S.ssbo[5]);
    for (int i = 0; i < 16; ++i) {
        S.ssbo[5][i].addr = addr + (seed % 4) * 32;
        S.ssbo[5][i].size = (i & 1) ? 0 : 64;
    }
    uint64_t need = seed % 13 == 0 ? 4097 : seed % 23 ? 64 : 0;
    int hits[] = {ubq_find_clean(addr, need) != NULL, ubq_find_clean(addr, need) != NULL,
        sbq_find(sh, addr, need) != NULL, slots[at].state};
    emit(hits); emit(g_gsr_n); emit(g_sbq_used); emit(g_sbq_gpu); emit(g_ubs_sub_gpu);

    // Whole-UBO cache, changes to the pending list, partial snapshots,
    // mapped/unmapped fallback and the no-copy padding probe.
    uint64_t lo = (uintptr_t)bytes;
    memcpy(bytes, handles, 128); memcpy(saved, handles + 16, 128);
    memcpy(update, handles + 32, 128); memcpy(shadow_bytes, handles + 48, 128);
    memset(slots, 0, sizeof slots);
    slots[ubq_hash(lo,15)] = (ubq_slot){.addr=lo,.len=bit(17)?32:128,.gen=123,.copy_len=128,.cpu=saved};
    S.ubo[st][2] = (p_bind_buf){st,2,lo,128};
    g_ubd[0] = (ubd_ent){.lo=lo, .hi=lo + (bit(8) ? 128 : 16), .buf={update}};
    g_nubd = seed % 3 == 0; g_npend = 1;
    ubo_rc_ent *cache = &g_ubo_rc[st][2];
    *cache = (ubo_rc_ent){0};
    for (unsigned i = 0; i < 8; ++i) {
        if (i == 2) { ++g_npend; flags ^= 4; }
        if (i == 3) g_npend = 0;
        if (i == 4) pool_gen++;
        if (i == 5) sparse_gen++;
        if (i == 6) g_ubo_rc_gen++;
        uint64_t v = 0;
        int ok = ubo_read(st, 2, (seed + 16 * i) % 134, (i & 1) ? 8 : 4, &v);
        emit(ok); emit(v); emit(cache->state); emit(cache->pend_n);
    }
    uint8_t pad[128] = {0};
    uint64_t live = seed % 13 ? 128 : 0;
    int probe = ub_pad_cpu_fill(lo, live, bytes, NULL);
    int copied = ub_pad_cpu_fill(lo, live, bytes, pad);
    emit(probe); emit(copied); emit(pad); emit(waits);
    flags = mode;

    // Sparse runs include holes and ranges crossing allocation boundaries.
    const uint8_t *source[31]; uint64_t pages[31] = {0}, count_pages = seed % 31 + 1;
    for (int i = 0; i < 31; ++i)
        source[i] = handles[i] & 1 ? NULL : (const uint8_t *)(uintptr_t)(0x10000 + 4096 * ((seed % 9) + i));
    {
        struct { uint64_t *contents; } table = {pages};
        uint64_t count = count_pages;
        #include "pages.h"
    }
    emit(pages);

    // Alternate generation-only changes and real changes to the size table.
    g_arena_epoch++; g_cbsize_gen[st]++; allocations = 0;
    memcpy(S.ubo[st], buf, sizeof S.ubo[st]);
    __unsafe_unretained id<MTLBuffer> db;
    for (int i = 0; i < 5; ++i) {
        if (i == 2) g_cbsize_gen[st]++;
        if (i == 3) { S.ubo[st][0].addr = 1; S.ubo[st][0].size ^= 4096; g_cbsize_gen[st]++; }
        uint64_t gpu = cbsize_table_u(i == 4 ? -1 : st, &db);
        emit(gpu); fwrite(scratch, 64, 1, stdout);
    }

    // Test every byte, including unused rows, image overlap, separate
    // descriptor tables, sample positions and GPU-written mesh dimensions.
    memcpy(S.ssbo[st], buf, sizeof S.ssbo[st]);
    memcpy(S.tex[st], handles, sizeof S.tex[st]);
    memcpy(S.img[st], handles + 256, sizeof S.img[st]);
    memcpy(S.samp[st], handles + 288, sizeof S.samp[st]);
    memcpy(S.acceleration[st], handles + 416, sizeof S.acceleration[st]);
    S.tex_base = (int32_t)handles[101]; S.samp_base = (int32_t)handles[77];
    g_draw_binst = flags; g_pass.samples = seed % 19;
    g_mtk_c0_cpu = NULL;
    drv0_buf_u(st, &db, NULL); emit(scratch);
    drv2_buf_u(st, bit(16), bit(17), &db); emit(scratch);
    {
        int nvn_stage = 3 + seed % 3;
        sh->mesh_kind = nvn_stage == 5 ? 0 : nvn_stage - 2;
        memcpy(S.ssbo[nvn_stage], buf, sizeof S.ssbo[0]);
        memcpy(S.ubo[nvn_stage], buf, sizeof S.ubo[0]);
        memcpy(S.acceleration[nvn_stage], handles + 416, sizeof S.acceleration[0]);
        memcpy(g_dispatch_dim, handles, 12); memcpy(g_mtk_dim, handles + 12, 12);
        g_mtk_c0_cpu = bit(18) && sh->mesh_kind == 2 ? scratch : NULL;
        int bank = 0; uint64_t dgpu; size_t doff; uint8_t *d, *drv0_cpu = NULL;
        #include "dispatch.h"
        emit(scratch);
    }
}
const uint8_t *build_handles(int dyn, int pool, unsigned index, uint64_t handle) {
    __unsafe_unretained id<MTLBuffer> db;
    S.tex[0][index] = handle;
    drv2_buf_slow(0, dyn, pool, &db);
    return scratch;
}
OBJC

case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    case $side in
        reference) extract "$nvn/nvn_mtl.m" ;;
        port) extract "$stage/nvn_mtl.m" ;;
    esac
    set --
    clang_san=
    if [ -n "$san" ]; then
        if [ "$side" = reference ]; then
            clang_san=$san
            rt=$("${CC:-clang}" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    "${CC:-clang}" $clang_san -mcpu="$cpu" -O2 -Wall -Werror -Wno-ignored-attributes -Wno-unused-function \
        -Wno-unused-variable -Wno-unused-but-set-variable -fobjc-arc -I"$work" -I"$nvn" -I"$nvn/include" \
        -c "$work/fixture.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation native/checks/metal_late_buffers.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
nm -uj "$work/port.o" > "$work/imports"
for name in fixes uniforms pool indices geometry needs_lock uses_push slots push addresses sizes driver handles snapshot storage pages read pad; do
    grep -qx "_feo_buffer_$name" "$work/imports"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal argument plans, uniform reads, snapshots, sparse pages and driver constants matched 4096 synthetic cases'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
