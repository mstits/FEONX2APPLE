#!/bin/sh
# Exercise both encoders against identical generation changes and mapped
# resources. The synthetic leaves record arena, lock and binding effects.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_bind.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
nvn=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
stage="$work/dm/gfx/nvn"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" --test native/metal_m5_bind.rs -o "$work/unit"
"$work/unit"
mkdir -p "$stage"
for side in metal_driver_pr23 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$side"; do
        "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
    done
    cp "$stage/nvn_mtl.m" "$work/$side.m"
done
# The live class layout is used on each side, including intervening ivars.
awk '
    /^    uint64_t sbufu_addr\[8\]/ {print "typedef struct {"; emit=1}
    /^@interface NvShader / {emit=1}
    /^@implementation NvShader/ {exit}
    emit {print}
    /^} sh_ab_rw;/ {emit=0}
' "$work/metal_driver_pr23.m" > "$work/fields.h"
cat > "$work/fixture.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "fields.h"
@implementation NvShader
@end

enum {NTEX=256, DMY_NT=10, SBQ_MAX=131072, SBW_GPU=1, SAMP_POOL_ZERO=-1};
#define MTL_LEN_UNKNOWN UINT64_MAX
#define AP_B
#define AP_E(x)
#define MDIE(...) abort()
#define za_shader(...)
#define cbs_note(...)
typedef struct { uint64_t scene, parameters, errors, instance_sbt, bank0, bank3, vft; uint8_t image_class[8]; } rt_argument_values;
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
typedef struct {
    __unsafe_unretained id<MTLBuffer> buf;
    uint64_t lo, hi, base, gpu, blen;
    int whole_ord;
} pc_ent;
static struct {
    p_bind_buf ubo[7][16], ssbo[7][16]; uint8_t push[2][2048];
    uint64_t tex[7][256], samp[7][128], img[7][32]; int tex_base, samp_base;
} S;
static struct { uint64_t serial; uint32_t samples; } g_pass;
static uint64_t g_arena_epoch, g_ubs_gen, g_cbgen, g_hu_gen, g_sbuf_epoch, g_args_sparse_seen;
static uint64_t g_psnap_gen, g_draw_seq, g_fb_pool_seq, g_args_seq, g_push_gen[2], g_mtk_c0_gpu, g_geo_bind[5];
static uint8_t *g_mtk_c0_cpu; static uint32_t g_mtk_dim[3], g_draw_binst;
static NSUInteger g_args_mesh;
static int g_fb_n, g_fb_rebind, g_res_check_on, g_args_geo_only, g_args_sblen_keep, g_ks_watch, g_pend_over, g_sbw_over;
static _Atomic int g_border_any, g_has_rect_tex;
static uint64_t g_img_gen[7], g_as_gen[7], g_args_gen[7], g_args_bind_gen[7], g_args_ugen[7], g_cbsize_gen[7], g_tex_gen[7], g_samp_gen[7], g_ssbo_gen[7], g_args_other_gen[7];
static uint64_t g_ubo_sgen[7][16], g_ssbo_sgen[7][16], g_tex_sgen[7][256], g_samp_sgen[7][128], g_args_wrote[7];
static uint64_t g_stat_args_patch, g_stat_args_reuse, g_dummy_tex_rid[10][4], g_srid_g[512];
static int g_pc_rep_tp, g_rmu; static void *g_sbq_cur_tab;
static id<FEO_AB_ENCODER> g_enc;
static id<MTLBuffer> object;
static _Alignas(16) uint8_t arena[32768], old[512], lengths[768];
static uint64_t calls[128]; static unsigned used, count, flags;
static int bit(int i) { return (flags >> i) & 1; }
static void note(uint64_t v) { if (count >= 128) abort(); calls[count++] = v; }
static arena_at arena_take_u(size_t n, __unsafe_unretained id<MTLBuffer> *buf) {
    size_t off = used; used += n; if (used > sizeof arena) abort();
    *buf = object; note(n); return (arena_at){off, arena + off, 0x200000 + off};
}
static NSUInteger shader_arg_len(NvShader *sh) { return sizeof old; }
static void bind_args(id en, int st, int v, id b, uint64_t gpu, size_t off, NSUInteger ai) {
    if (g_rmu || b != object) abort(); note(gpu); note(off); note(st); note(v);
}
static uint64_t cbuf_slot_u(NvShader *sh, int st, const nvn_rbind *b, uint64_t g, __unsafe_unretained id *buf) {
    note(b->reg); return (bit(8) ? 0 : 0x223000) + g + b->reg*16;
}
static uint64_t cbsize_table_u(int st, __unsafe_unretained id *buf) { note(74); return 0x457000; }
static id<MTLBuffer> gmem_map_for_encode(void) { return nil; }
static void gmem_slot_note(uint64_t *p, void *unused) { note(240); *p = 0x123456; }
static uint64_t pool_gen_cur(void) { return 53; }
static void za_check(uint64_t v, const char *w, long slot) { if (v < 0x100000) note(123+slot); }
static int dm_sdk_ounce(void) { return bit(17); }
static int passdump(void) { return 0; }
static void gmem_discover(NvShader *sh, int st) { note(42); }
static void args_sync_dirty(void) { note(43); }
static void sbw_note(uint64_t addr, uint64_t len, int kind) { note(addr); note(len); }
#define os_unfair_lock_lock(p) do { if (g_rmu++) abort(); note(90); } while (0)
#define os_unfair_lock_unlock(p) do { if (--g_rmu) abort(); note(91); } while (0)
static uint64_t pool_gpu(int sampler, int dtt, int dpf, int base, __unsafe_unretained id *buf) {
    if (!g_rmu) abort();
    if (bit(19)) g_enc = nil;
    ++g_psnap_gen;
    return bit(5) ? 0 : 0x100000 + base + sampler;
}
static int border_keep_on(void) { return bit(16); }
static int bound_tex_id(uint64_t t) { return (int)t; }
static uint64_t bound_tex(int stage, int reg) { return reg + 1; }
static uint64_t tex_fast_rid_meta(int tid, void **tv, uint8_t *tt, uint32_t *pf) {
    if (!g_rmu) abort();
    if (bit(9)) g_enc = nil;
    *tv = bit(11) ? NULL : (__bridge void *)object; *tt = bit(3) ? 0 : 2; *pf = 1;
    return tid + 233;
}
static int treg_fam_valid(int tid, id t) { return !bit(12); }
static int mtl_pf_dpf(MTLPixelFormat format) { return NVN_DPF_FLOAT; }
static uint64_t bound_handle(uint64_t h) { return h; }
static int bound_samp_id(uint64_t h) { return (int)(h >> 20); }
static void *samp_fast(int id_) { if(!g_rmu) abort(); return (__bridge void *)object; }
static uint64_t samp_rid(int sid) { return sid + 500; }
static uint64_t dummy_samp_rid(void) { return 103; }
static int samp_tex_id(NvShader *sh, int st, const nvn_rbind *b) { return b->reg + 1; }
static int treg_is_rect(int tid) { return bit(18); }
static int nvn_aniso_tex(unsigned levels) { return bit(17); }
static unsigned treg_levels(int tid) { return 1; }
static void aniso_lone_log(NvShader *sh, int st, int sid) { note(sid); }
static uint64_t dummy_buf_gpu(void) { return 0x100200; }
static int pc_tp(void) { return 1; }
static int pc_holds(const pc_ent *p, uint64_t addr, uint64_t n) { return 0; }
static const pc_ent *pc_get(uint64_t addr, uint64_t n) { return NULL; }
static const pc_ent *vbp_lookup_ref(uint64_t gen, uint64_t addr, uint64_t n, uint64_t *gpu) { return NULL; }
static void vbp_insert_addr(uint64_t gen, uint64_t addr, const pc_ent *p) { abort(); }
static int mtl_lookup_why_ex(uint64_t a, uint64_t n, const char *why, void **buf, uint64_t *off, uint64_t *gpu, uint64_t *len, int *whole) {
    note(a); note(n); if (bit(2) && n > 32) return 0;
    *buf = (__bridge void *)object; *off = a & 127; *gpu = a + 0x600000; *len = bit(4) ? 36 : 4096;
    if (whole) *whole = bit(21); return 1;
}
static int mtl_gpu_addr_len(uint64_t a, uint64_t n, void **buf, uint64_t *off, uint64_t *gpu, uint64_t *len) {
    return mtl_lookup_why_ex(a,n,NULL,buf,off,gpu,len,NULL);
}
static int mtl_gpu_addr_len_why(uint64_t a, uint64_t n, void **buf, uint64_t *off, uint64_t *gpu, uint64_t *len, const char *why) {
    return mtl_lookup_why_ex(a,n,why,buf,off,gpu,len,NULL);
}
static int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) { *hi = a + 20; return bit(7); }
static void sb_note(NvShader *sh, const nvn_rbind *b, const p_bind_buf *u, uint64_t room) { note(room); if (bit(12)) sh->sb_live = 1; }
static void sb_note_addr(NvShader *sh, const nvn_rbind *b, uint64_t a, int hit, int whole) { note(a); note(hit); note(whole); if (bit(12)) sh->sb_live = 1; }
static int mtl_sb_snap_on(void) { return bit(17); }
typedef struct { void *buf; uint64_t gpu, len; } sbq_slot;
static sbq_slot *sbq_find(NvShader *sh, uint64_t addr, uint64_t size) { static sbq_slot s; s=(sbq_slot){(__bridge void *)object,0x400000,256}; return bit(20) && g_sbq_cur_tab ? &s : NULL; }
static uint64_t sbuf_sparse(uint32_t *t, const nvn_rbind *b, uint64_t a, uint64_t size, uint64_t room) { note(79); return bit(13); }
static uint64_t sbw_len(uint64_t n, void *buf, uint64_t off) { return n ? n : 2048; }
static uint64_t ucb_handle_addr(uint64_t v) { return v >> 45 ? (v & ((1ull << 45) - 1)) << 4 : v; }
extern void feo_buffer_handles(uint8_t *, const uint64_t *, const uint64_t *, const uint64_t *, int, int, int, int);
static uint64_t g_stat_args_enc, g_ubo_rc_gen, g_stat_pass; static _Atomic uint64_t g_cur_frame;
static uint64_t g_c0_dim_off;
static int g_kd_force; static _Atomic int g_red_once[166];
static id<MTLBuffer> g_c0_dim_buf, g_gml_last;
static void *g_mtk_c0_buf;
typedef struct { const uint8_t *base[16]; uint64_t sz[16]; uint16_t probed; } ubo_local_rc;
#define PD(...) ((void)0)
#define RED_ONCE(...) ((void)0)
#define MLOG(...) ((void)0)
static int sw_on(int setting) { return setting; }
static int sb_fits_mode(void) { return bit(15); }
static int mtl_gpu_addr(uint64_t a, uint64_t n, void **mb, uint64_t *off, uint64_t *gpu) { return 0; }
uint64_t mtl_as_bound_address(unsigned st, unsigned reg) { return st * 32 + reg; }
int mtl_as_acquire(uint64_t a, nvn_as_binding *b) { b->resource_id = a | 0x12000; return 1; }
static void res_check(id r, const char *key, int reg) { note(145+reg); }
static void c1_ensure(NvShader *sh) {}
static void ubo_local_read(ubo_local_rc *rc, int st, int reg, int off, size_t n, void *out) {
    uint64_t addr = bit(8) ? 0 : 0x700020;
    memcpy(out,&addr,n);
}
int nvn_vpool_unmapped(uint64_t addr) { return 0; }
static void dm_gfx_addr_note(uint64_t a, char *dst, size_t n) {}
static uint64_t gml_take(id map) { return 0x800000; }
static uint64_t support_gpu(void) { return 0x800010; }
static uint64_t zero_bank_gpu(void) { return 0x800020; }
static id support_buf(void) { return object; }
static id dummy_buf(void) { return object; }
static id zero_bank(void) { return object; }
static void buffer_fill_c0(uint8_t *d, int stage, int mesh, uint32_t samples, int indirect) { memset(d, stage+1,DMSH_DRV_SIZE); }
static void args_check_addresses(const nvn_refl *rf, const uint64_t *slots, size_t bytes, int stage) { note(891); }
int feo_m5_sample(NvShader *sh, int st, const nvn_rbind *b, void *samples) {
    switch (b->kind) {
        case NVN_RB_SAMPT: case NVN_RB_SAMP: case NVN_RB_SAMPI: case NVN_RB_TEX:
        case NVN_RB_TEXP: case NVN_RB_SAMPP: note(238+b->kind); return 1;
        default: return 0;
    }
}
static int encode_args_full(__unsafe_unretained id<FEO_AB_ENCODER> en, __unsafe_unretained NvShader *sh, int stage, int vertex, const rt_argument_values *rt);
#include "encoder.h"

#define EMIT(value) fwrite(&(value),sizeof(value),1,stdout)
void run_case(unsigned mode, int st, uint32_t bits, nvn_rbind *bindings, int n) {
    @autoreleasepool {
        if (!object) object = (id)[NSObject new];
        g_enc = (id)object;
        NvShader *sh = [NvShader new];
        sh->rf.b = bindings; sh->rf.nb = n;
        used = count = 0; flags = bits;
        memset(calls,0,sizeof calls); memset(arena,0xe3,sizeof arena); memset(old,0,sizeof old);
        memset(lengths,0x72,sizeof lengths);
        memset(g_push_cache,0,sizeof g_push_cache);
        memset(g_drv0_cache,0,sizeof g_drv0_cache);
        memset(g_drv2_cache,0,sizeof g_drv2_cache);
        g_stat_args_patch = g_stat_args_reuse = g_stat_args_enc = 0;
        g_args_wrote[st] = 0; g_args_seq = 23;
        g_ubs_gen = sh->ab_ubs_gen = 32; g_hu_gen = sh->ab_hu_dgen = 55; sh->ab_hu_pgen = 53;
        g_psnap_gen = sh->ab_pgen = 43; g_pass.serial = sh->ab_pass = 28;
        g_arena_epoch = sh->ab_epoch = 12; g_cbgen = sh->ab_cbgen = 67;
        g_draw_seq = 12; g_fb_pool_seq = bit(24) ? 12 : 0;
        sh->ab_buf = object; sh->ab_gpu = 0x122000; sh->ab_cpu = old; sh->ab_off = 36;
        sh_ab_rw rw = { .sbufu_addr={31}, .sbufu_len={19}, .sbufp_addr={38}, .sbufp_len={40}, .sbufp_reg={2} };
        sh->ab_rw = &rw; sh->ab_sbufp_rw_n=1;
        sh->ab_sbufu_rw_n = mode == 3 ? 0 : bit(22);
        sh->ab_sblen_cpu = (uint32_t *)lengths; sh->ab_sblen_epoch = g_arena_epoch;
        g_sbq_cur_tab = old;
        g_args_geo_only = mode == 5; g_args_mesh = g_args_geo_only && bit(0);
        g_args_gen[st] = 11; sh->ab_gen=3;
        g_args_ugen[st] = 5; sh->ab_ugen = bit(6) || mode==1 || mode==5 ? 3 : 5;
        g_cbsize_gen[st] = bit(4); sh->ab_cbs_epoch=g_arena_epoch;
        sh->ab_bind_gen = 7; g_args_bind_gen[st] = mode==4 || mode==5 ? 8 : 7;
        sh->ab_push_gen = 9; g_push_gen[st==5] = mode==3 ? 10 : 9;
        sh->ab_tgen=sh->ab_sgen=sh->ab_sbgen=3;
        g_tex_gen[st] = g_samp_gen[st] = g_ssbo_gen[st] = 7;
        sh->rf.pool = mode==2; if (mode==2) ++g_psnap_gen;
        sh->rf.drv_read[0] = mode==1 && bit(5);
        g_draw_binst = bit(7) ? 64 : 0;
        sh->rf.sblen = (mode==3 || mode==5) && bit(10);
        sh->ab_sblen_skipped = sh->rf.sblen && bit(11);
        sh->ab_sblen_aid = 9;
        sh->rf.sblen_fits = bit(17); sh->rf.border = bit(12); g_border_any = bit(14); g_has_rect_tex = bit(15);
        sh->rf.ngptr = bit(26); g_fb_n = bit(13); g_res_check_on = (bits & 0x7c000000) == 0;
        if (mode==0) {
            ++g_pass.serial; sh->ab_epoch += bit(1);
            sh->ab_ubs_gen += bit(2); sh->ab_used_sbq = bit(3);
            sh->ab_hu_dgen += bit(4); sh->ab_sbufp_rw_over = bit(5);
            sh->ab_gmem_aid = bit(6)?255:1; sh->ab_cbgen += bit(7); sh->rf.htab = bit(8);
        }
        for (int j=0;j<16;j++) {
            g_ubo_sgen[st][j] = (bits >> j) & 7;
            g_ssbo_sgen[st][j] = (bits >> (j+1)) & 7;
            g_tex_sgen[st][j] = (bits >> (j+2)) & 7;
            g_samp_sgen[st][j] = (bits >> (j+4)) & 7;
            S.tex[st][j] = (uint64_t)(j+1)<<20; S.samp[st][j] = (uint64_t)(j+2)<<20;
            S.ssbo[st][j] = (p_bind_buf){.addr=bit(16)?0:0x30020+j, .size=bit(14)?0:96};
            S.ubo[st][j] = S.ssbo[st][j];
        }
        if (mode>=6) {
            sh->ab_buf = nil;
            sh->rf.sblen = mode==6 || mode==9;
            sh->rf.tbias_n = mode==8 ? 4 : 0;
            sh->rf.dyn = bit(7); sh->rf.pool = bit(8);
            sh->rf.drv_read[0]=mode==8; sh->rf.drv_read[2]=mode==8;
            sh->mesh_kind = mode==8 && bit(13) ? 1 : 0;
            sh->sb_ro = bit(3) ? 4 : 0;
        }
        uint64_t pushed = bit(0)?0:bit(1)?((1ull<<51) | 0x30001):0x30004;
        memcpy(S.push[st==5]+7,&pushed,8);
        const rt_argument_values rt = {71,72,73,74,75,76,77,{0}};
        int ok = (mode==7) ? encode_args_full(g_enc,sh,st,0,&rt) : bit(25) ? encode_args(g_enc,sh,st,1) : encode_args_full(g_enc,sh,st,1,NULL);
        if (g_rmu) abort();
        EMIT(ok); EMIT(count); EMIT(calls); EMIT(used);
        fwrite(arena,1,used,stdout);
        EMIT(g_stat_args_enc); EMIT(g_stat_args_patch); EMIT(g_stat_args_reuse); EMIT(g_args_wrote[st]);
        EMIT(sh->ab_gpu); EMIT(sh->ab_off); EMIT(sh->ab_pgen); EMIT(sh->ab_ugen);
        EMIT(sh->ab_gen); EMIT(sh->ab_bind_gen); EMIT(sh->ab_push_gen); EMIT(sh->ab_cbs_gen);
        EMIT(sh->ab_binst); EMIT(sh->ab_sbgen); EMIT(sh->ab_sbufu_rw_n); EMIT(rw);
        fwrite(sh->ab_sp_tex_ix,1,180,stdout);
        fwrite(&sh->ab_cbuf_only,1,29,stdout);
    }
}
OBJC
for side in metal_driver_pr23 metal_driver; do
    awk -v side="$side" '
        (side=="metal_driver_pr23" && /^static inline void sblen_put_len\(/) || /^extern uint8_t feo_buffer_uniforms\(/ {single=1}
        single {print; if (/^}/) single=0}
        /^extern uint8_t feo_buffer_pool\(/ || /^typedef struct \{ uint8_t count, length_slot, lengths_ok;/ {emit=1}
        /^_Static_assert\(DMSH_DRV_SIZE/ {emit=0}
        /^static __attribute__\(\(noinline\)\) uint64_t drv0_buf_slow/ || /^static struct \{ uint64_t epoch, tgen, sgen, igen, gpu;/ {emit=1}
        /^\/\/ Allow-list for incremental push-constant/ || /^\/\/ Replay state for incremental argument encoding/ {emit=1}
        /^static id<MTLBuffer> g_quad_ib;/ {exit}
        /} else if \(b->kind == NVN_RB_SAMPU && b->n\) \{/ {samples=1; print "        } else if (feo_m5_sample(sh,nvn_stage,b,NULL)) {"}
        /} else if \(b->kind == NVN_RB_SBUFP \|\| b->kind == NVN_RB_UBOP\) \{/ {samples=0}
        samples {next}
        emit {print}
    ' "$work/$side.m" > "$work/encoder.h"
    set --
    clang_san=
    if [ -n "$san" ]; then
        if [ "$side" = metal_driver_pr23 ]; then
            clang_san=$san
            rt=$("${CC:-clang}" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    encoder=MTLCommandEncoder
    if [ "$side" = metal_driver ]; then encoder=MTL4CommandEncoder; fi
    "${CC:-clang}" $clang_san -DFEO_AB_ENCODER="$encoder" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Werror -Wno-ignored-attributes -Wno-unused-function \
        -Wno-unused-variable -Wno-unused-but-set-variable -I"$work" -I"$nvn" -I"$nvn/include" -c "$work/fixture.m" -o "$work/$side.o"
    if [ "$side" = metal_driver ]; then
        set -- "$@" --cfg port
        nm -uj "$work/$side.o" | grep -qx '_feo_m5_ab_encode'
    fi
    rustc "$@" --edition 2024 -Dwarnings -O -Cpanic=abort -Ctarget-cpu="$cpu" -Clink-arg="$work/$side.o" \
        -lobjc -lframework=Foundation native/checks/metal_m5_bind.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/metal_driver_pr23.out" "$work/metal_driver.out"
echo 'Metal argument encoding matched PR23 on 4,096 incremental scenarios and 4,096 fresh blocks'
