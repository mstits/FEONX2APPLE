#!/bin/sh
# SPDX-License-Identifier: MIT
# Compare the pinned dependency and face-replay loops with the installed
# callbacks. The synthetic descriptors below never open a Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/face_replay.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
# This fixture extracts the Objective-C wide_run and trst_run bodies.
# metal_next_replay exercises their Rust replacements against this stage.
for part in formats metal_ops metal_driver_pr25; do
    "$install" adapt "$part" "$work"
done

# Use the pinned cursor as the reference and the real Rust cursor for the
# port. Replace only ARC annotations and property syntax on CPU test records.
extract() {
    awk '
        /^typedef struct .*\} op_cursor;/ {print}
        /^static int op_next\(op_cursor / {part=1}
        /^static int fsm_taken_has\(/ || /^_Static_assert\(FSM_MAX ==/ {part=2}
        /^static void fsm_attach\(/ {part=0}
        /^static void fsm_run\(.*\) \{/ || /^int feo_m6_f_encode\(/ {part=1}
        /^static int ubd_buffer_texture_hit\(/ || /^_Static_assert\(NVN_RB_SAMPU ==/ {part=3}
        /^\/\/ Draws of an indirect-count multi-draw/ {part=0}
        /^int feo_lc_fetch\(.*\) \{/ || /^uint64_t feo_lc_address\(.*\) \{/ {part=1}
        part {print}
        part==1 && /^}/ {part=0}
    ' "$1/nvn_mtl.m" | sed -E \
        -e 's/__unsafe_unretained |__bridge //g' \
        -e 's/id<MTLTexture>/Surface */g' \
        -e 's/tex\.(usage|sampleCount|textureType|arrayLength|width|height|mipmapLevelCount)/tex->\1/g' \
        -e 's/id<MTL4RenderCommandEncoder>/void */g' \
        -e 's/id<MTLRenderPipelineState>/Pipeline/g' >"$work/scan.h"
}

cat >"$work/fixture.c" <<'C'
#include <assert.h>
#include <stddef.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/param.h>
#include "nvn_obj.h"
#include "nvn_refl.h"

enum { FSM_MAX = 7, FSM_TAKEN = 64, NTEX = 256, VIS_SLOTS = 8192, MTLTextureTypeTextureBuffer = 9,
       MTLTextureType2DArray = 3, MTLTextureTypeCube = 5, MTLTextureTypeCubeArray = 6, MTLTextureUsageRenderTarget = 4 };
typedef size_t NSUInteger;
typedef uint32_t MTLPixelFormat;
typedef void *Pipeline;
#define NSUIntegerMax SIZE_MAX
#define nil NULL
#define PD(...) ((void)0)
#define fsm_on() 1
#define mtl_pf_bytes(format) (format)
#define prog_resolve() ((void)0)
#define state_restore_caches() ((void)0)
#define prog_get(p) (p)
#define ua_prepare_prog(...) ((void)0)
#define image_prepare(...) ((void)0)
#define vbuf_prepare(...) ((void)0)
#define bound_handle(x) (x)
#define ucb_handle_addr(x) (x)
#define vs_streams(rf) streams
#define args_cbuf_only(s) ((s)->rf.nb < 8)
#define ubp_check_on() 0
#define ubp_check(...) ((void)0)
static _Atomic uint64_t g_cur_frame;
static uint64_t g_ubp_ready, g_stat_pass;
static void mdi_wait(void) { abort(); }
void feo_hz_wait(uint64_t ready) { abort(); }
void dm_log(const char *format, ...) { abort(); }
#define fbc_gen_load() atomic_load(&g_fbc_gen)
#define nvn_sparse_gen_fast() atomic_load(&g_nvn_vp_gen)

static uint64_t trace;
static void note(uint64_t v) { trace = (trace ^ v) * 0x100000001b3ull; }
typedef struct {
    nvn_refl rf;
    nvn_rbind table[32];
    int stage, ab_hu_mask;
    uint32_t *cb_ext;
    uint64_t ubdt_agen, ubdt_fgen, ubsc_ver, ubsc_sgen, ubsc_agen, ubsc_ugen, ubsc_fgen;
    uint8_t ubsc_use_env, ubd_nu, ubd_ix[23], lists[2][256], lengths[2];
} NvShader;
typedef struct { NvShader *sh[6]; } NvProg;
typedef struct { int ok, gone; tex_t t; } Registry;
static Registry g_treg[32];
static int g_ntreg=32, g_rmu, g_nubd, g_ubd_has_alias, g_nrtmd, g_nlc;
static uint32_t streams;
static uint16_t g_vbuf_ubd_clean;
static uint64_t g_args_gen[7], g_args_ugen[7], g_args_ubd_ugen[7], g_ubo_sgen[7][16];
static uint64_t g_ubd_sparse_gen, g_ubd_ver, g_ubd_hitn, g_ubd_env_lo, g_ubd_env_hi;
static uint64_t g_vbuf_ubd_ver, g_vbuf_ubd_sgen, g_ubp_refused;
static _Atomic uint64_t g_fbc_gen, g_nvn_vp_gen;
static struct {
    NvProg *prog;
    poly_st poly;
    int tf_on, rast_discard;
    NVNbufferRange vbuf[16];
    p_bind_buf ubo[7][16], ssbo[7][16];
    uint64_t tex[7][NTEX];
    uint8_t push[2][2048];
} S;
const nvn_fmt_info g_nvn_fmt_lut[256] = {[1]={4,1,1}};
static void os_unfair_lock_lock(int *p) { assert(!*p); *p=1; note(11); }
static void os_unfair_lock_unlock(int *p) { assert(*p); *p=0; note(12); }
static uint64_t cb_len(NvShader *s, int r, uint64_t n) {
    uint32_t e = s->cb_ext ? s->cb_ext[r] : 0;
    return e && e<n ? e : n;
}
static int sh_tex_list(NvShader *s, const uint8_t **out) { *out=s->lists[0]; return s->lengths[0]; }
static int sh_buf_list(NvShader *s, const uint8_t **out) { *out=s->lists[1]; return s->lengths[1]; }
static int bound_tex_id(uint64_t h) { return (int)(h%36)-1; }
static int ubo_tex_id(uint64_t h) { return bound_tex_id(h); }
static uint64_t bound_tex(int st, int reg) { return st*3+reg+1; }
static uint64_t bound_img(int st, int reg) { return st+reg+3; }
static uint32_t ubo_handle(int st, int reg, int off) { return st+reg+(off>>3); }
static uint32_t ubo_bind_handle(int st, const nvn_rbind *b) { return st+2+b->reg; }
static uint32_t push_handle(int st, int off) { return st+(off>>3)+4; }
static uint64_t c2_handle(int st, int off) { return st+(off>>3)+5; }
static int ubo_read(int st, int reg, int off, size_t size, void *out) {
    assert(size==8);
    uint64_t value=S.ubo[st][reg].addr+off;
    memcpy(out,&value,size);
    return 1;
}
int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) {
    *lo = a & ~511ull; *hi=*lo+512; return !(a & 0x800);
}
int nvn_sparse_alias(uint64_t a, uint64_t b) { return a < 0x9000 && b > 0x8e00; }
static int rtmd_hits_range(uint64_t lo, uint64_t hi) {
    note(lo); note(hi); return lo < 0x3300 && hi > 0x3200;
}
static int rtmd_overlaps_tex(const tex_t *t) { return t->serial%7==2; }
static int rtmd_overlaps_alias(const tex_t *t) { return t->serial%5==2; }
static int ubd_hits(uint64_t lo, uint64_t hi) {
    note(lo); note(hi);
    int hit = lo < g_ubd_env_hi && hi > g_ubd_env_lo;
    g_ubd_hitn += hit;
    return hit;
}
static int ubd_covers(uint64_t lo, uint64_t hi) { return lo >= g_ubd_env_lo && hi <= g_ubd_env_hi; }
static int ubd_alias_hits(uint64_t lo, uint64_t hi) { return g_ubd_has_alias && nvn_sparse_alias(lo,hi); }
static int ubd_overlaps_phys(uint64_t lo, uint64_t hi) { return ubd_hits(lo,hi) || ubd_alias_hits(lo,hi); }
static int ubp_get(uint64_t lo, uint64_t hi, uint64_t *gpu, const uint8_t **cpu) {
    *gpu=lo; *cpu=NULL; return (lo^hi)&32;
}

typedef struct { const uint8_t *op; p_set_rt rt; NSUInteger level, slice; uint64_t ser;
                 int n; uint8_t layer[8]; Pipeline ps[8]; } fsm_draw;
typedef struct { size_t usage, sampleCount, textureType, arrayLength, width, height, mipmapLevelCount; } Surface;
static struct { p_set_rt rt; int has_rt; p_scissor sc; int has_sc; } R;
static struct { int on,n; uint32_t fmt; } g_fsp_plan;
static struct { int fsp_n, fsp_phys; uint8_t fsp_layer[8]; } g_rp;
static Pipeline g_fsp_ps[8];
static fsm_draw g_fsm[FSM_MAX];
static const uint8_t *g_fsm_taken[FSM_TAKEN], *g_exec_next, *g_ret[8];
static const uint64_t *g_rest;
static int g_fsm_ntaken, g_fsm_np, g_fsm_na, g_fsm_drain, g_ret_n, g_nrest, g_pso_dirty, g_dss_dirty;
static uint64_t g_fsm_taken_sub, g_fsm_moved, g_sub_serial;
static int g_vis_counting, g_vis_need=1;
static uint32_t g_vis_n;
static Surface surfaces[32];
static Surface *tex_made(const tex_t *t) { return &surfaces[t->serial-1]; }
static size_t mip_extent(size_t n, size_t l) { return MAX(n>>l,1); }
static int state_op(unsigned op, const void *a) {
    if (op != OP_SCISSOR) return 0;
    memcpy(&R.sc,a,sizeof R.sc);
    R.has_sc=1;
    return 1;
}
static void fsp_plan(NvProg *p, const p_draw *d, const p_draw_idx *i) {
    g_fsp_plan.on=R.rt.color[0]->serial%9!=0;
    g_fsp_plan.n=R.rt.n;
    g_fsp_plan.fmt=R.rt.color[0]->d.format;
    g_fsp_ps[0]=(Pipeline)R.rt.color[0];
    note(g_fsp_plan.fmt);
}
static int fsm_encode(void *encoder, NvProg *p, const p_draw *d, const p_draw_idx *x) {
    assert(encoder && p && (!!d != !!x));
    note(g_rp.fsp_n); note(g_rp.fsp_phys); note(g_rp.fsp_layer[0]);
    note(((tex_t *)g_fsp_ps[0])->serial); note(d ? d->count : x->count);
    return (int)(R.rt.color[0]->serial%11) > 1 ? 1 : (int)(R.rt.color[0]->serial%11)-1;
}
#include "scan.h"
C
cat >>"$work/fixture.c" <<'C'
static NvShader shaders[6];
static NvProg program;
static uint32_t extent[16];
static void reset(unsigned seed) {
    trace=seed;
    memset(&S,0,sizeof S);
    memset(shaders,0,sizeof shaders);
    memset(&R,0,sizeof R);
    for (int i=0;i<6;i++) {
        program.sh[i]=&shaders[i];
        shaders[i].stage=i;
        shaders[i].rf.b=shaders[i].table;
        shaders[i].cb_ext=extent;
    }
    for (int i=0;i<32;i++) {
        Registry *r=&g_treg[i];
        r->ok=i!=28;
        r->gone=i==30;
        r->t=(tex_t){.serial=(uint64_t)i+1,.L.size=256,.mem=(uint8_t *)(uintptr_t)(0x2000+256*i),
                     .d={.target=(i%3)?NVN_TEXTURE_TARGET_BUFFER:4,.width=64,.format=1}};
    }
    S.prog=&program;
}
static void conflicts(unsigned seed) {
    reset(seed);
    static const uint8_t kinds[]={1,3,4,5,6,12,13,14,16,17,19,22,24,28,30,31,33,43,45};
    NvShader *sh=&shaders[seed%6];
    sh->rf.nb=(seed%31==0)?25:1+(seed%4==2);
    for (int i=0;i<sh->rf.nb;i++) {
        nvn_rbind *b=&sh->rf.b[i];
        int kind=sh->rf.nb>2?1:kinds[(seed+3*i)%sizeof kinds];
        *b=(nvn_rbind){.kind=kind,.reg=(seed/3+i)%18,.rw=(seed/4)%2,.dtt=(seed%2)?9:0,
            .f1d=seed%7==0,.n=seed%5==0?2+(seed%4):0,.off=(seed%8)*8,.soff=(seed%3)?0:9,.sreg=(seed/4)%16};
        if (kind!=1 && kind!=6 && kind!=12 && kind!=14 && kind!=16 && kind!=28 && kind!=33)
            sh->lists[0][sh->lengths[0]++]=i;
        if (kind==1 || kind==6 || kind==12 || kind==13 || kind==14 || kind==16 ||
            kind==28 || kind==30 || kind==31 || kind==33)
            sh->lists[1][sh->lengths[1]++]=i;
    }
    g_ubd_ver=seed+10;
    g_nubd=1;
    g_vbuf_ubd_clean=0;
    g_ubd_hitn=g_ubp_refused=0;
    g_fbc_gen=seed+1;
    g_ubd_has_alias=seed%13==1;
    g_ubd_sparse_gen=g_nvn_vp_gen=seed%3;
    g_ubd_env_lo=0x2000+256*((seed/7)%24);
    g_ubd_env_hi=g_ubd_env_lo+128;
    streams=1u<<(seed%16);
    for (int i=0;i<16;i++) {
        extent[i]=(seed+i)%2?0:64;
        S.vbuf[i]=(NVNbufferRange){0x4000+i*256u,128};
    }
    if (seed%11==0) S.vbuf[seed%16]=(NVNbufferRange){g_ubd_env_lo,32};
    for (int st=0;st<7;st++) {
        g_args_gen[st]=100+st;
        g_args_ugen[st]=g_args_ubd_ugen[st]=20;
        for (int i=0;i<16;i++) {
            g_ubo_sgen[st][i]=10;
            uint64_t base=seed%9==0?UINT64_MAX-32:(0x2000+256*((seed+i)%24));
            S.ubo[st][i]=(p_bind_buf){st,i,base,seed%4==0?0:256};
            S.ssbo[st][i]=(p_bind_buf){st,i,base,seed%3==0?0:64};
            S.tex[st][128+i]=seed+i;
        }
    }
    p_draw_idx x={.count=seed%15,.itype=(seed%5)-1,.ibuf=seed%10?0x4800:UINT64_MAX-16,
                  .ind=seed%7?0:0x3200,.mdi_cnt=seed%9?0:0x3200};
    p_draw d={.ind=seed%4?0:UINT64_MAX-4};
    for (int k=0;k<6;k++) {
        if (k==2) {
            int reg=sh->rf.b[0].reg%16;
            S.ubo[sh->stage][reg].addr=g_ubd_env_lo+32;
            g_ubo_sgen[sh->stage][reg]=++g_args_ugen[sh->stage];
            g_args_ubd_ugen[sh->stage]++;
        }
        if (k==3) g_fbc_gen++;
        if (k==4) g_nvn_vp_gen++;
        if (k==5) g_args_gen[sh->stage]++;
        note(ubd_conflict_sh(sh,sh->stage));
        note(ubd_conflict(&program,k%2?&d:NULL,k%2?NULL:&x));
        note(rtmd_conflict_prog(&program,k%2?&d:NULL,k%2?NULL:&x));
        note(ubd_conflict_cs(&shaders[5],x.ind));
        note(rtmd_conflict_cs(&shaders[5],x.ind));
        note(sh->ubdt_agen); note(sh->ubdt_fgen); note(sh->ubsc_ver); note(sh->ubsc_sgen);
        note(sh->ubsc_agen); note(sh->ubsc_ugen); note(sh->ubsc_fgen); note(sh->ubsc_use_env);
        note(sh->ubd_nu); note(g_ubd_hitn); note(g_ubp_refused); note(g_vbuf_ubd_clean);
        assert(!g_rmu);
    }
}
static _Alignas(8) uint8_t commands[8192];
static size_t used;
static const uint8_t *append(uint32_t op, const void *src, size_t n) {
    const uint8_t *p=commands+used;
    op_hdr h={op,(uint32_t)(8+n)};
    assert(used+h.size<=sizeof commands && !(h.size%8));
    memcpy(commands+used,&h,8);
    if (n) memcpy(commands+used+8,src,n);
    used+=h.size;
    return p;
}
static p_set_rt target(int i,int n,int level) {
    p_set_rt t={.n=n};
    for (int j=0;j<n;j++) {
        t.color[j]=&g_treg[i].t;
        t.has_cview[j]=1;
        t.cview[j]=(view_t){.set_levels=1,.set_layers=1,.base_level=level,.min_layer=(j+i)%n};
    }
    return t;
}
static unsigned joined;
static void faces(unsigned seed) {
    reset(seed);
    int n=2+seed%7;
    int fmt=1<<(seed%5);
    used=0; g_sub_serial=seed+1; g_vis_counting=seed%2;
    g_vis_n=seed%7?10:VIS_SLOTS-1;
    g_nrtmd=seed%3==1; g_nubd=0; g_fsm_moved=0; g_dss_dirty=g_pso_dirty=0;
    for (int i=0;i<32;i++) {
        surfaces[i]=(Surface){4,1,3,12,128,128,8};
        g_treg[i].t.d.format=fmt;
    }
    for (int i=2;i<6;i++) program.sh[i]=NULL;
    shaders[0].rf.nb=1;
    shaders[0].rf.b[0]=(nvn_rbind){.kind=NVN_RB_CBUF,.reg=0};
    S.ubo[0][0]=(p_bind_buf){0,0,seed%5?0x6000:0x2400,256};
    if (seed%13==0) shaders[0].rf.bindless=1;
    if (seed%17==0) S.vbuf[0]=(NVNbufferRange){0x8e80,64};
    if (seed%19==0) g_treg[0].t.mem=(uint8_t *)(uintptr_t)(UINT64_MAX-100);
    if (seed%23==0) S.rast_discard=1;
    R.has_rt=1;
    R.rt=target(0,n,1);
    g_fsp_plan.on=1; g_fsp_plan.n=n; g_fsp_plan.fmt=fmt;
    const uint8_t *draws[16];
    p_draw d={.prim=4,.count=3,.instances=1};
    for (int i=1;i<=16;i++) {
        p_set_rt t=target(i,n,1);
        if ((seed+i)%5==0) t.cview[0].set_format=1;
        if ((seed+i)%11==0) t.cview[1]=t.cview[0];
        if ((seed+i)%13==0) t.cview[0].min_layer=15;
        if ((seed+i)%17==0) surfaces[i].width=256;
        if ((seed+i)%19==0) g_treg[i].t.mem=g_treg[0].t.mem;
        if ((seed+i)%23==0) t.color[1]=NULL;
        if ((seed+i)%29==0) t.depth=&g_treg[31].t;
        if ((seed+i)%31==0) g_treg[i].t.d.format=32;
        if ((seed+i)%37==0) surfaces[i].sampleCount=4;
        if ((seed+i)%41==0) append(OP_UPDATE_UB,NULL,0);
        if ((seed+i)%43==0) append(OP_BARRIER,NULL,0);
        if ((seed+i)%47==0) append(OP_MULTI_DRAW,NULL,0);
        if ((seed+i)%53==0) append(OP_REPORT_COUNTER,NULL,0);
        append(OP_SET_RT,&t,sizeof t);
        p_scissor sc={-1,0,(seed+i)%7?128:1,128};
        append(OP_SCISSOR,&sc,sizeof sc);
        p_draw_idx x={.prim=4,.count=3+i,.instances=1,.itype=(seed+i)%3,.ibuf=0x7000};
        draws[i-1]=i%2?append(OP_DRAW,&d,24):append(OP_DRAW_IDX,&x,32);
    }
    append(OP_END,NULL,0);
    g_exec_next=commands;
    fsm_plan(&program,&d,NULL);
    note(g_fsm_np); note(g_fsm_drain);
    for (int i=0;i<g_fsm_np;i++) {
        fsm_draw *m=&g_fsm[i];
        note(m->op-commands); note(m->ser); note(m->level); note(m->slice); note(m->n);
        for (int k=0;k<8;k++) note(m->layer[k]);
    }
    joined+=g_fsm_np;
    g_fsm_na=g_fsm_np;
    fsm_run(&program);
    note(g_fsm_ntaken); note(g_fsm_moved); note(g_pso_dirty); note(g_dss_dirty);
    note(g_fsp_plan.fmt); note(R.rt.color[0]->serial);
    for (int i=0;i<16;i++) note(fsm_take(draws[i]));
    assert(!g_fsm_ntaken && !g_rmu);
}
int main(void) {
    for (unsigned seed=0;seed<1024;seed++) {
        conflicts(seed);
        printf("%u updates %llx\n",seed,(unsigned long long)trace);
        faces(seed);
        printf("%u faces %llx\n",seed,(unsigned long long)trace);
    }
    assert(joined>1024);
    return 0;
}
C

case ${FEO_SANITIZER:-} in
    "") san=; set -- ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -I"$nvn" -I"$nvn/include" "$work/fixture.c" "$@"
}
extract "$nvn"
compile $san -o "$work/ref"
extract "$stage"
grep -q 'feo_m6_i_state =' "$work/scan.h"
grep -q 'feo_m6_f_state =' "$work/scan.h"
compile -c -o "$work/driver.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/driver.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_commands.rs"] mod commands;
#[path="$PWD/native/metal_m6_index.rs"] mod index;
RS
unset DM_NVN_UBP_CHECK
"$work/ref" >"$work/reference"
"$work/port" >"$work/actual"
cmp "$work/reference" "$work/actual"
echo "Metal deferred writes, shader generations and joined face draws matched 1024 synthetic submissions"

# Reuse the existing synthetic arena and linked command streams. Restrict the
# trace to conversion, widening and restart, so changes to the sparse map and
# indirect resolver do not influence the batch comparison.
unset DM_NVN_IXCLOG
sed -e '/^static void sparse_cases(/,/^}/d' -e '/^static void indirect_cases(/,/^}/d' \
    -e '/^        sparse_cases(/d' -e '/^        indirect_cases(/d' \
    native/checks/metal_late_indices.m >"$work/batches.m"
run_batches() {
    name=$1
    dir=$2
    shift 2
    awk '
        /^#define GAME_BARRIER_FULL / {print}
        /^static const uint8_t \*g_exec_next;/ {emit=1}
        /^static void draw\(const p_draw \*dw, const p_draw_idx \*di\);/ {emit=0}
        /^#define IXC_MAX / {emit=1}
        /^\/\/ The face-split pass/ {emit=0}
        /^static void wide_run\(.*\) \{/ {emit=1}
        /^(extern|static inline) int ix_has_index\(/ {emit=0}
        /^static const trst_ent \*trst_run\(.*\) \{/ {emit=1}
        /^\/\/ Diagnostic DM_NVN_UBP_CHECK/ {exit}
        emit && /^    static id<MTLComputePipelineState> ps.*static int failed;/ {
            if (/ps\[2\]/) print "    id<MTLComputePipelineState> ps[2] = {nil,nil};"
            else print "    id<MTLComputePipelineState> ps = nil;"
            print "    id<MTL4ArgumentTable> at = nil;"
            load=1
        }
        load && /if \(!at\) \{ failed = 1;/ {load=0; next}
        emit && !load {print}
    ' "$dir/nvn_mtl.m" >"$work/indices.inc"
    if [ "$name" = port ]; then grep -q 'feo_m6_ix_batch(g_wide' "$work/indices.inc"; fi
    "${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -fblocks -Wall -Wextra -Werror \
        -Wno-unused-function -Wno-unused-variable -I"$nvn" -I"$nvn/include" \
        -c "$work/batches.m" -o "$work/batches.o"
    # Preserve the original test source and run its same linked streams.
    sed -e "s|\"../metal_|\"$PWD/native/metal_|g" \
        native/checks/metal_late_indices.rs >"$work/batches.rs"
    printf '\n#[cfg(port)]\n#[path="%s/native/metal_m6_index.rs"] mod index;\n' "$PWD" >>"$work/batches.rs"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --cfg "$name" -Clink-arg="$work/batches.o" -l framework=Foundation \
        "$work/batches.rs" -o "$work/$name"
    "$work/$name" > "$work/$name.bin"
}
run_batches reference "$nvn" "$@"
run_batches port "$stage" "$@"
cmp "$work/reference.bin" "$work/port.bin"
echo "Index batch lookahead, restart hits, arena jobs and invalidation matched 320 streams"
