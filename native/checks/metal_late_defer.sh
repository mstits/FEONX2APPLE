#!/bin/sh
# The pinned and installed replay code see the same CPU-only queue and
# synthetic descriptor table. No Metal device or shader library is opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_late_defer.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
grep -q 'extern int feo_csh_compute(' "$stage/nvn_mtl.m"

# The same pinned target and storage helpers serve both sides. Strip ARC
# annotations only on the CPU fixture's fake shader and buffer objects.
awk '
    /^static int rt_slot_same\(/ || /^static uint8_t rt_dup_omit\(/ ||
    /^static int tex_storage_overlap(_direct)?\(.*\{/ ||
    /^static void rt_sub\(.*\{/ || /^static int nvn_fmt_bc\(/ ||
    /^static uint64_t ucb_handle_addr\(.*\{/ { emit=1 }
    emit { print }
    /^}/ || /^static int nvn_fmt_bc\(/ || /^static uint64_t ucb_handle_addr\(.*\{/ { emit=0 }
' "$nvn/nvn_mtl.m" | sed -e 's/^static int tex_storage_overlap(/EXPORT int tex_storage_overlap(/' \
    -e 's/^static uint8_t rt_dup_omit(/EXPORT uint8_t rt_dup_omit(/' >"$work/helpers.h"
awk '
    /^typedef struct .* (ds_cc_ent|col_cc_ent);/ { print }
    /^static inline int col_cc_eq\(/ { emit=1 }
    /^}$/ { if (emit) print; emit=0; next }
    /^    p_set_rt rt; int has_rt;/ { print "static struct {"; emit=1 }
    /^\/\/ DM_NVN_LAZY_CLEAR=0/ { emit=1 }
    /^void mtl_lc_stats/ { emit=0 }
    emit { print }
    /^} R;/ { emit=0 }
' "$nvn/nvn_mtl.m" >"$work/types.h"
extract() {
    awk '
        /^static void lc_fixup_ptrs\(/ || /^_Static_assert\(LC_MAX ==/ { emit=1 }
        /^static void lc_land_group\(/ || /^void feo_lc_encode\(/ { emit=1 }
        /^\/\/ The operations a waiting clear/ { emit=0 }
        /^typedef struct .* csh_rng;/ || /^enum .*CSH_RN =/ { print }
        /^static int csh_add\(/ || /^_Static_assert\(sizeof\(csh_rng\)/ { emit=1 }
        /^\/\/ Whether a dispatch comes before/ { emit=0 }
        emit { print }
    ' "$1/nvn_mtl.m" | sed -e 's/__unsafe_unretained //g' -e 's/id<MTLBuffer>/void */g' -e 's/id<MTLTexture>/uint64_t/g' >"$work/replay.h"
}

cat >"$work/bridge.c" <<'C'
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/param.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#ifdef PIN
#define API(name) pin_##name
#define nvn_sparse_ranges_overlap pin_sparse_ranges_overlap
#define EXPORT static
#else
#define API(name) port_##name
#define EXPORT
#endif
#define nil NULL
#define MTLTextureTypeTextureBuffer 9
typedef struct { double red, green, blue, alpha; } MTLClearColor;
typedef struct { int stage, builtin; uint32_t sb_ro; nvn_refl rf; } NvShader;
typedef struct { NvShader *sh[6]; } NvProg;
static struct {
    chmask_st chmask;
    int tf_on, rast_discard;
    NVNbufferRange vbuf[16];
    p_bind_buf ubo[6][16], ssbo[6][16];
    uint8_t push[2][256];
} S;
static int g_nlc, g_lc_landing, g_enc, g_cb = 1, g_rmu;
static uint64_t g_fb_bar;
static uint64_t *trace;
#define PUT(x) do { uint64_t value_=(uint64_t)(x); *trace++=value_; } while (0)
#include "types.h"

EXPORT int nvn_sparse_alias(uint64_t a, uint64_t b) { return a < 0xa000 && b > 0x9800; }
EXPORT int nvn_sparse_ranges_overlap(uint64_t a, uint64_t n, uint64_t b, uint64_t m) {
    return n && m && (a ^ b) == 0x8000;
}
EXPORT int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) {
    *lo = a & ~4095ull; *hi = *lo + 4096; return !!(a & 0x2000);
}
#include "helpers.h"

static void os_unfair_lock_lock(int *l) { assert(!*l); *l=1; }
static void os_unfair_lock_unlock(int *l) { assert(*l); *l=0; }
static int tex_from_storage(const tex_t *t) { return !!(t->d.flags & 1); }
static int gsb_target(const tex_t *t) { return !!(t->d.flags & 2); }
static ds_cc_ent depth;
static col_cc_ent color;
static uint64_t tex_get(uint64_t serial) { PUT(0xcafe); PUT(serial); return serial; }
static int obj_is_tex(uint64_t t) { return t!=0; }
static int ds_cc_elig(uint64_t t) { return t%11!=0; }
static int fam_is_valid(uint64_t t) { return t%13!=0; }
static int bcrt_is(uint64_t t) { return t%17==0; }
static int col_cc_elig(uint64_t t) { return t%19!=0; }
static ds_cc_ent *ds_cc_find(uint64_t t,int create) { assert(!create); return t%7 ? &depth : NULL; }
static col_cc_ent *col_cc_find(uint64_t t,int create) { assert(!create); return t%5 ? &color : NULL; }
static void observe(const p_set_rt *rt, const uint8_t *clear, const MTLClearColor *cc, const uint64_t *bars,
                    int d, int s, double z, uint32_t stencil) {
    PUT(rt->n); PUT(d); PUT(s); PUT(z); PUT(stencil);
    for (int k=0;k<9;k++) {
        const tex_t *t=k==8 ? rt->depth : rt->color[k];
        PUT(t ? t->serial : 0); PUT(t ? t->mem : 0); PUT(t ? t->L.size : 0);
        if (k<8) { PUT(clear[k]); PUT(cc[k].red); PUT(cc[k].alpha); PUT(bars[k]); }
    }
}
static void rp_end(void) { g_enc=0; }
static void rp_begin_ex(int clear) {
    assert(clear && g_lc_landing && !g_rmu);
    PUT(0xface); PUT(g_nlc);
    observe(&R.rt,R.clear_c,R.cc,R.clear_c_bar,R.clear_d,R.clear_s,R.cd,R.cs);
    g_enc=1;
}
static struct { int ok; tex_t t; } g_treg[16];
static const int g_ntreg=16;
typedef struct { uint32_t n; uint32_t *copy; uint64_t *ser; } htab_snap;
static htab_snap *g_htab_last;
static void htab_gpu(int st,const nvn_rbind *b,void **pb) {
    (void)b;(void)pb; assert(g_rmu && st<6);
}
static uint64_t bound_tex(int st,int reg) { return (st+reg)%20; }
static uint64_t bound_img(int st,int reg) { return (st+reg+4)%20; }
static int bound_tex_id(uint64_t h) { return (int)h-1; }
static int ubo_tex_id(uint32_t h) { return (int)(h%20)-1; }
static uint32_t ubo_handle(int st,int reg,int off) { return st+reg+off/8; }
static uint32_t ubo_bind_handle(int st,const nvn_rbind *b) { return st+b->reg+3; }
static uint32_t push_handle(int st,int off) { return st+off/8+1; }
static int ubo_read(int st,int reg,int off,size_t size,void *out) {
    uint64_t a=S.ubo[st][reg].addr+off; assert(size==8); memcpy(out,&a,8); return 1;
}
#include "replay.h"

void API(step)(uint32_t op,const uint64_t *in,uint64_t *out) {
    trace=out+1;
    if (!op) {
        g_nlc=0; g_lc_taken=g_lc_landed=0;
        memset(&R,0,sizeof R); memset(&S,0,sizeof S);
    }
    g_fb_bar=in[0]; S.chmask.mask=(uint32_t)in[1];
    g_enc=in[2]&1;
    g_cb=!(in[29]&128);
    color=(col_cc_ent){.cc={in[5],0,0,in[6]},.ok=!(in[29]&1)};
    if (in[29]&2) color.cc.green=-0.0;
    depth=(ds_cc_ent){.dval=in[5],.sval=in[6],.d_ok=!(in[29]&4),.s_ok=!(in[29]&8),
                       .d_dw=in[29]&16,.s_dh=in[29]&32};
    for (int k=0;k<16;k++) {
        const uint64_t *v=in+32+8*k;
        tex_t *t=&g_treg[k].t;
        t->serial=v[0]; t->mem=(uint8_t *)v[1]; t->L.size=v[2];
        t->d.target=v[3]; t->d.format=v[4]; t->d.flags=v[5];
        t->d.depth=v[6]; t->d.height=v[7]; g_treg[k].ok=!!v[0];
    }
    if (op<=2 || op==9 || op==10 || op==12) {
        memset(&R,0,sizeof R);
        R.rt.n=(int)in[3]; R.dup_prefer=in[4];
        for (int k=0;k<9;k++) {
            const uint64_t *v=in+160+8*k;
            const tex_t *t=v[0]<16 ? &g_treg[v[0]].t : NULL;
            view_t view={.set_levels=v[1]&1,.set_layers=(v[1]>>1)&1,.set_format=(v[1]>>2)&1,
                         .base_level=v[2],.min_layer=v[3],.nlayers=v[4],.format=v[5],.set_target=(v[1]>>3)&1,.target=in[30]};
            if (t) PUT(rt_view_layers(t,&view,v[1]!=0,v[2],v[3]));
            if(k==8) {
                R.rt.depth=t; R.rt.dview=view; R.rt.has_dview=!!v[1];
                R.clear_d=v[6]&1; R.clear_s=(v[6]>>1)&1; R.cd=in[5]; R.cs=in[6];
            } else {
                R.rt.color[k]=t; R.rt.cview[k]=view; R.rt.has_cview[k]=!!v[1];
                R.clear_c[k]=v[6]; R.clear_c_bar[k]=v[7]; R.cc[k]=(MTLClearColor){in[5]+k,0,0,in[6]+k};
            }
        }
    }
    nvn_rbind b[16]={0};
    for(int k=0;k<16;k++) {
        const uint64_t *v=in+232+12*k;
        b[k]=(nvn_rbind){.kind=v[0],.rw=v[1],.reg=v[2],.off=v[3],.n=v[4],.dtt=v[5]};
        S.vbuf[k]=(NVNbufferRange){v[6],v[7]};
        for (int j=0;j<6;j++) {
            S.ssbo[j][k]=(p_bind_buf){j,k,v[8],v[9]};
            S.ubo[j][k]=(p_bind_buf){j,k,v[10],v[11]};
        }
    }
    memcpy(S.push[0],in+424,256); memcpy(S.push[1],in+456,256);
    uint32_t copy[40]={0}; uint64_t ser[20]={0};
    for (int k=0;k<20;k++) { copy[2*k]=in[488+k]; ser[k]=in[508+k]; }
    htab_snap ht={in[7],copy,ser}; g_htab_last=&ht;
    int st=in[8];
    NvShader sh={.stage=in[9],.builtin=in[10],.sb_ro=in[11],
                 .rf={.b=b,.nb=in[12],.dyn=in[13],.pool=in[14],.bindless=in[15]}};
    NvProg prog={0}; prog.sh[st]=&sh;
    switch(op) {
        case 0: break;
        case 1: lc_push(); break;
        case 2: lc_take_rt(in[16]); break;
        case 3: lc_land(); break;
        case 4: lc_land_tex(&g_treg[in[17]].t); break;
        case 5: lc_land_storage_range(in[18],in[19]); break;
        case 6: lc_land_storage_backed(); break;
        case 7: PUT(lc_stage_conflicts(&sh,st)); break;
        case 8: PUT(lc_resolve_stage_ex(&sh,st,in[20])); break;
        case 9: lc_take(in[21] ? NULL : &prog); break;
        case 10: {
            p_draw d={.ind=in[22],.mdi_cnt=in[23]};
            p_draw_idx di={.ind=in[22],.mdi_cnt=in[23],.ibuf=in[24],.count=(int)in[25]};
            p_dispatch dp={.ind=in[26]};
            csh_rng reads[CSH_RN],writes[CSH_RN];
            int nr=in[27],nw=0,depth=0;
            for(int i=0;i<nr;i++) reads[i]=(csh_rng){0x1000+128*i,0x1080+128*i};
            PUT(csh_draw_reads(&prog,in[28]?NULL:&d,in[28]?&di:NULL,reads,&nr));
            PUT(csh_cs(&sh,&dp,writes,&nw,&depth));
            PUT(depth); PUT(nr); PUT(nw); PUT(csh_hit(reads,nr,writes,nw));
            for(int k=in[27];k<nr;k++){ PUT(reads[k].lo); PUT(reads[k].hi); }
            for(int k=0;k<nw;k++){ PUT(writes[k].lo); PUT(writes[k].hi); }
            break;
        }
        case 11: lc_resolve_prog(in[21] ? NULL : &prog); break;
        case 12: lc_compact(); break;
        default: assert(0);
    }
    assert(!g_rmu && !g_lc_landing && g_nlc>=0 && g_nlc<=64);
    PUT(g_lc_taken); PUT(g_lc_landed); PUT(g_nlc);
    observe(&R.rt,R.clear_c,R.cc,R.clear_c_bar,R.clear_d,R.clear_s,R.cd,R.cs);
    for(int i=0;i<g_nlc;i++){
        const lc_group *g=&g_lc[i];
        for(int k=0;k<8;k++) assert(g->rt.color[k]==(g->clear_c[k]?&g->ctex[k]:NULL));
        assert(g->rt.depth==((g->clear_d || g->clear_s)?&g->dtex:NULL));
        PUT(g->bar);
        observe(&g->rt,g->clear_c,g->cc,g->clear_c_bar,g->clear_d,g->clear_s,g->cd,g->cs);
    }
    out[0]=trace-out;
}
C
compile() {
    "${CC:-clang}" -Wall -Wextra -Werror -Wno-unused-function -O2 -mcpu="$cpu" -I"$nvn" -I"$nvn/include" \
        $sanitize_c -c "$work/bridge.c" "$@"
}
set --
sanitize_c=""
case ${FEO_SANITIZER:-} in
    "") ;;
    address) sanitize_c="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
extract "$nvn"
compile -DPIN -o "$work/reference.o"
extract "$stage"
compile -o "$work/port.o"
rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings native/checks/metal_late_defer.rs \
    -Clink-arg="$work/reference.o" -Clink-arg="$work/port.o" -o "$work/check"
"$work/check"
