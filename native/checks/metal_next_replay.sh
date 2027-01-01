#!/bin/sh
# SPDX-License-Identifier: MIT
# Exercise both replay drivers with the same Rust op scanner, indirect record
# generator and restart job builder. Capture the command stream before execution.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/replay.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
install=${FEO_INSTALL:-target/release/feo-install}
nvn="$work/dm/gfx/nvn"
mkdir -p "$nvn"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER:&str=""; static SHADERS:[Shader;1]=[Shader::new(c"unused",c"",b"")];' >"$FEO_MSL_TABLE"
cp native/metal_pass.rs native/metal_commands.rs native/metal_late_indices.rs native/metal_m6_index.rs \
    native/metal_library.rs native/metal_next_replay.rs "$work"
cat >"$work/test.rs" <<'RS'
mod metal_commands;
mod metal_late_indices;
mod metal_m6_index;
#[cfg(port)]
mod metal_library;
#[cfg(port)]
mod metal_next_replay;
RS

cat >"$work/replay.m" <<'OBJC'
#import <Metal/Metal.h>
#import <Foundation/Foundation.h>
#include <stdatomic.h>
#include <assert.h>
#include <inttypes.h>

typedef struct { int prim, first, count, instances, base_instance; uint64_t ind, mdi_cnt; int mdi_i; } p_draw;
typedef struct { int prim, itype, count, base_vertex, base_instance, instances; uint64_t ibuf, ind, mdi_cnt; int mdi_i; } p_draw_idx;
typedef struct { uint32_t on, index; } p_prim_restart;
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
enum { FEO_OP_INDIRECT=1, FEO_OP_WIDE=2, GAME_BARRIER_FULL=1, OP_PRIM_RESTART=48, WS_MDI=7, SUB_HAZ_BUF_READ=3 };
#define MTL_LEN_UNKNOWN UINT64_MAX
static _Atomic unsigned g_big_chunked_n;
static _Atomic uint64_t g_cur_frame;
static uint64_t g_wr_epoch, g_sub_serial, g_vbuf_write_epoch, g_stat_pass;
static const uint8_t *g_exec_next, *g_ret[8];
static const uint64_t *g_rest;
static int g_nrest, g_ret_n, g_nubd, g_blit_ct;
static struct { p_prim_restart restart; } S;
static NSMutableArray<dispatch_block_t> *g_commit_blocks;
static id<MTLDevice> g_dev;
static id<MTL4ArgumentTable> g_ct;
static id<MTL4RenderCommandEncoder> g_enc;
static id<MTLBuffer> buf, latest, g_quad_ib, g_fan_ib;
static uint64_t g_quad_gpu, g_fan_gpu;
static unsigned roundno, seed, sparse_gen, pool_gen, pos, warnings, failures;
static uint64_t trace;
static void trace_word(uint64_t v) { trace = (trace ^ v) * 1099511628211ull; }
#define PD(...) trace_word(10)
#define MLOG(...) trace_word(11)
#define RED_ONCE(n,...) do { trace_word(n); warnings++; } while(0)
#define MDIE(...) abort()

typedef struct { void *buf; uint32_t slot; } vis_slot;
enum { VIS_SLOTS=8192 };
static struct { int fsp_n, fsp_phys, vis, has_vis; uint8_t fsp_layer[8]; } g_rp;
static struct { uint64_t serial; } g_pass;
static __unsafe_unretained id<MTLRenderPipelineState> g_fsp_ps[8], g_enc_pso;
static id g_fsp_map[8], g_fsm_map[8][8], pipelines[3];
static int g_vis_counting, g_vis_need, g_vis_cur, g_nvs, g_vscap;
static uint64_t g_vis_cur_pass;
static uint32_t g_vis_n;
static id<MTLBuffer> g_vis;
static vis_slot *g_vs;
static void *realloc_or_die(void *p, size_t n, const char *why) {
    void *r=realloc(p,n); assert(r); return r;
}
void *feo_res_resize(void *p, size_t n, const char *why) { return realloc_or_die(p,n,why); }
void enc_r_visibility(id en, MTLVisibilityResultMode mode, NSUInteger off) {
    trace_word(51); trace_word(mode); trace_word(off);
}
void enc_r_pso(id en, id ps) { trace_word(52); trace_word([ps unsignedIntValue]); }
void enc_r_draw(id en, MTLPrimitiveType mp, NSUInteger first, NSUInteger count) {
    trace_word(53); trace_word(mp); trace_word(first); trace_word(count);
}
void enc_r_draw_indexed(id en, MTLPrimitiveType mp, NSUInteger n, MTLIndexType ty,
        uint64_t gpu, NSUInteger len, NSUInteger inst, NSInteger base, NSUInteger bi) {
    trace_word(54); trace_word(mp); trace_word(n); trace_word(ty); trace_word(gpu);
    trace_word(len); trace_word(inst); trace_word(base); trace_word(bi);
}
extern int feo_m6_f_indices(const p_draw_idx *, uint64_t, uint64_t *, uint64_t *);
const uint8_t *feo_m6_f_source(uint64_t a, size_t n) { return seed%11 ? buf.contents:NULL; }
int feo_m6_f_gpu(uint64_t a, size_t n, uint64_t *gpu, uint64_t *len) {
    *gpu=0x700000+a; *len=n+128; return seed%13!=0;
}

// The recorder accepts the exact selectors sent by the replay driver. No
// commands are submitted with synthetic GPU addresses.
@interface Recorder : NSObject
@end
@implementation Recorder
- (void)setColorAttachmentMap:(id)m { trace_word(55); trace_word([m unsignedIntValue]); }
- (void)setVertexAmplificationCount:(NSUInteger)n viewMappings:(const MTLVertexAmplificationViewMapping *)v {
    assert(n==1 && !v->viewportArrayIndexOffset);
    trace_word(56); trace_word(v->renderTargetArrayIndexOffset);
}
- (void)setArgumentTable:(id)table { assert(table); trace_word(table==g_ct ? 20:21); }
- (void)setComputePipelineState:(id<MTLComputePipelineState>)ps { assert(ps); trace_word(22); }
@end
static id recorder;
static id<MTL4ComputeCommandEncoder> enc_c_begin(void) { trace_word(23); return recorder; }
static id<MTL4ComputeCommandEncoder> dispatch_enc(void) { trace_word(24); return recorder; }
static void enc_c_end(id ce) { assert(ce == recorder); trace_word(25); }
void enc_c_dispatch(id ce, MTLSize a, MTLSize b) {
    assert(ce == recorder && a.height==1 && b.depth==1);
    trace_word(26); trace_word(a.width); trace_word(b.width);
}
static void at_addr(id t, uint64_t gpu, NSUInteger slot, const char *why, int aside) {
    assert(t && !slot && !aside); trace_word(27); trace_word(gpu);
}
static void args_dirty_all(void) { trace_word(28); }
static void enc_close_blit(void) { trace_word(29); }
static void rp_end_at(const char *fn, int line) { trace_word(30); g_enc=nil; }
#define rp_end() rp_end_at(__func__, __LINE__)
static void ubd_land(void) { trace_word(31); }
static void quad_ib_make(void) { trace_word(32); }
static void fan_ib_make(void) { trace_word(33); }
static void res_add(id b) { trace_word(34); latest=b; }
static void feo_m1_resident(void *p) { res_add((__bridge id)p); }
static void res_commit(void) { trace_word(35); }
static void defer_obj_release(id b) { assert(b); trace_word(36); }
static int gpu_read_wait(int site) {
    assert(site==WS_MDI); trace_word(37);
    if (seed & 32) g_vbuf_write_epoch++;
    if (seed & 64) g_sub_serial++;
    return seed % 9 != 0;
}
static void sub_haz_span(uint64_t addr, uint64_t len, unsigned flags) { trace_word(len); trace_word(flags); }
int drw_hits(uint64_t a, uint64_t len) { trace_word(38); return seed & 2; }
int drw_hits_backing(uint64_t a, uint64_t len) { trace_word(39); return seed & 4; }
int drw_valid(void) { trace_word(40); return seed & 1; }
int nvn_sparse_alias(uint64_t a, uint64_t end) { trace_word(end-a); return seed & 8; }
int nvn_host_readable(uint64_t a, uint64_t len) { trace_word(len); return seed % (len==4 ? 13:11)!=0; }
int mtl_addr_known(uint64_t a, uint64_t len) { trace_word(len); return seed%7!=0; }
uint64_t nvn_sparse_gen(void) { return sparse_gen; }
uint64_t pool_gen_cur(void) { return pool_gen; }
uint64_t nvn_sparse_backing_span(uint64_t a, uint64_t n) { return a; }
uint64_t nvn_vpool_mapped_span(uint64_t a) { trace_word(41); return seed%5 ? 4096*(seed%8+1) : 0; }
const uint8_t **nvn_sparse_buffer_pages(uint64_t a, uint64_t *len, uint64_t end) {
    trace_word(42);
    if (seed % 17 == 0) return NULL;
    if (seed % 19 == 0) { *len=UINT64_C(1)<<46; return calloc(1,8); }
    if (seed & 1) *len-=1100;
    unsigned count=(*len+(a&4095)+4095)>>12;
    const uint8_t **p=calloc(count, sizeof(*p));
    for (unsigned i=0;i<count;i++) if ((i+seed)%4) p[i]=(void *)((a&~4095ull)+i*4096);
    return p;
}
int mtl_gpu_addr(uint64_t a, uint64_t n, void **b, uint64_t *off, uint64_t *gpu) {
    if (seed%23==0) return 0;
    *b=(__bridge void *)buf; *off=a&4095; *gpu=0x400000+a; return 1;
}
static int mtl_gpu_addr_why(uint64_t a,uint64_t n,void **b,uint64_t *o,uint64_t *g,const char *s) {
    return mtl_gpu_addr(a,n,b,o,g);
}
static int ib_gpu_addr(uint64_t a,uint64_t n,uint64_t *gpu,void *other) {
    *gpu=0x400000+a; return seed%29!=0;
}
static int pend_hits(uint64_t a, uint64_t n) { return seed&2; }
static int big_ind_should_resolve(uint64_t a) { return seed&1; }
void big_prepare_addr(uint64_t a, const char *why) { trace_word(43); trace_word(a); }
static const uint8_t *index_cpu_view_(const p_draw_idx *i,int mode) { return (void *)(uintptr_t)(seed&1); }
static arena_at arena_take_u(size_t n, __unsafe_unretained id<MTLBuffer> *b) {
    size_t off=pos;
    pos+=(n+15)&~15ul;
    assert(pos<=buf.length);
    *b=buf; trace_word(n);
    return (arena_at){off, (uint8_t *)buf.contents+off, 0x900000+off};
}
static arena_at arena_take(size_t n, __strong id<MTLBuffer> *out) {
    __unsafe_unretained id<MTLBuffer> b;
    arena_at a=arena_take_u(n,&b); *out=b; return a;
}
static id<MTLLibrary> host_lib(const char *name, NSError **err) {
    trace_word(44);
    if (failures) return nil;
    NSString *file=[NSString stringWithFormat:@"engine/dm/gfx/msl/%s.metal",name];
    NSString *src=[NSString stringWithContentsOfFile:file encoding:NSUTF8StringEncoding error:err];
    assert(src);
    id<MTLLibrary> l=[g_dev newLibraryWithSource:src options:nil error:err];
    if (!l) NSLog(@"%@",*err);
    assert(l); return l;
}
static id<MTLComputePipelineState> dev_cps(id<MTLFunction> f, NSError **e) {
    trace_word(45);
    id p=[g_dev newComputePipelineStateWithFunction:f error:e];
    assert(p); return p;
}
void *feo_m1_compile(int k, id f, id n, id v, NSError **e) {
    assert(!k && !n && !v); return (__bridge_retained void *)dev_cps(f,e);
}
static id rec_table(id t) { assert(t); trace_word(46); return t; }
static void *feo_m1_record(void *p) { return (__bridge_retained void *)rec_table((__bridge id)p); }

#include "driver.inc"

static void check_count(void) {
    static uint8_t bytes[64];
    uint64_t a=(uintptr_t)(bytes + (seed&3));
    uint32_t count=seed%12;
    memcpy((void *)a,&count,4);
    uint32_t record[]={seed%31, seed%3, seed%101, -seed, seed>>3};
    if (roundno%27==0) record[0]=UINT32_MAX;
    memcpy(bytes+25,record,20);
    p_draw_idx d={.itype=(int)(seed%5)-1, .ind=(uintptr_t)(bytes+25), .mdi_cnt=(seed&16)?a:0,
        .mdi_i=(int)(seed%8)-1, .ibuf=seed%37 ? 0x10000:UINT64_MAX-1}, out={0};
    for(int j=0;j<3;j++) {
        trace_word(big_ind_resolve(&d,&out)); trace_word(out.count); trace_word(out.ibuf); trace_word(out.base_vertex);
        if (j==1) g_vbuf_write_epoch++;
    }
    trace_word(mdi_count(a)); trace_word(mdi_live(a,-1)); trace_word(mdi_count(a));
    trace_word(g_mdi_epoch); trace_word(g_mdi_sub); trace_word(g_mdi_wr); trace_word(g_mdi_waits); trace_word(warnings);
}

static void check_pages(void) {
    uint64_t addr=roundno%29 ? 0x100000+((seed%12)<<12)+(seed%7)*401 : 0;
    for(int i=0;i<3;i++) {
        uint64_t gpu=0; uint32_t off=99, n=0;
        if (i==2 && (seed&32)) pool_gen++;
        int got=sib_pages_for(addr,&gpu,&off,&n);
        trace_word(got); trace_word(off); trace_word(n);
        if (got) {
            unsigned k=(((addr>>12)*0x9E3779B97F4A7C15ull)>>60);
            id<MTLBuffer> t=g_sib_maps[k].pages;
            assert(gpu && t.gpuAddress==gpu && n*8==t.length);
            for(unsigned j=0;j<n;j++) trace_word(((uint64_t *)t.contents)[j]);
        }
    }
}
static void check_compute(void) {
    unsigned off=seed%8*16;
    p_draw_idx d={.prim=(seed&16)?7:6, .count=seed%103+4, .itype=seed%3,
        .ibuf=0x13000+off, .ind=0x16000+off, .instances=seed%4+1};
    p_draw a={.prim=7,.ind=d.ind+0x400};
    S.restart=(p_prim_restart){1,seed%11};
    pos=0; g_big_chunked_n=seed&2;
    g_enc=(seed&1)?recorder:nil;
    ixc_run(NULL,&d); ixc_run(&a,NULL);
    g_enc=recorder; ixc_run(NULL,&d);
    d.ind=0; d.itype=0;
    g_enc=(seed&8)?recorder:nil; wide_run(&d);
    g_enc=recorder; wide_run(&d);
    d.prim=seed&4 ? 4:8;
    const trst_ent *e=trst_run(&d);
    trace_word(e?e->args:0); trace_word(e?e->gpu:0);
    trst_run(&d); trst_prescan(); trst_prescan();
    trace_word(g_ixc_n); trace_word(g_wide_n); trace_word(g_trst_n); trace_word(pos);
    trace_word(g_ixc_wr); trace_word(g_wide_wr); trace_word(g_trst_wr);
    trace_word(g_ixc_runs); trace_word(g_wide_runs); trace_word(g_trst_runs);
    trace_word(g_ixc_splits); trace_word(g_wide_splits); trace_word(g_trst_splits);
    trace_word(g_trst_draws); trace_word(g_wide_draws);
    g_pass.serial=roundno;
    g_rp.fsp_n=1+seed%8; g_rp.fsp_phys=(seed>>5)%8;
    g_rp.vis=seed&1; g_rp.has_vis=seed%7;
    g_vis_counting=seed%5; g_vis_need=seed%11;
    g_vis_n=roundno%9 ? seed%40 : 8191;
    for(int j=0; j<8; j++) {
        g_fsp_ps[j]=((seed>>j)&1)?pipelines[j%3]:nil;
        g_rp.fsp_layer[j]=(seed>>j)%16;
    }
    fsp_encode(recorder, MTLPrimitiveTypeTriangle,&a,NULL);
    d.itype=seed%3; d.base_vertex=-(int)(seed%20); d.base_instance=seed%15;
    fsp_encode(recorder, MTLPrimitiveTypeTriangleStrip,NULL,&d);
    trace_word(g_vis_n); trace_word(g_vis_cur); trace_word(g_vis_cur_pass);
    trace_word(g_nvs); trace_word(g_vscap); trace_word(g_rp.vis);
    trace_word(g_blit_ct); trace_word(g_commit_blocks.count);
    [g_commit_blocks removeAllObjects];
}
int main(int argc, char **argv) {
    @autoreleasepool {
        failures=argc>1;
        g_dev=MTLCreateSystemDefaultDevice();
        recorder=[Recorder new]; g_ct=recorder;
        if(g_dev) {
            buf=[g_dev newBufferWithLength:1<<20 options:MTLResourceStorageModeShared];
            g_quad_ib=g_fan_ib=buf; g_quad_gpu=0x1100000; g_fan_gpu=0x1200000;
            g_commit_blocks=[NSMutableArray array];
            g_vis=buf;
            for(int j=0;j<3;j++) pipelines[j]=@(j+1);
            for(int i=0;i<8;i++) {
                g_fsp_map[i]=@(i);
                for(int j=1;j<8;j++) g_fsm_map[j][i]=@(8*j+i);
            }
        }
        seed=871;
        for(roundno=1;roundno<=512;roundno++) @autoreleasepool {
            seed=seed*1664525u+1013904223u;
            if(seed&2) g_wr_epoch++;
            if(seed&4) g_vbuf_write_epoch++;
            if(seed%31==0) g_sub_serial++;
            sparse_gen=seed%13 ? roundno/8+1:0;
            check_count();
            if(g_dev) { check_pages(); check_compute(); }
            printf("%u %016" PRIx64 "\n",roundno,trace);
        }
        if(g_dev && !failures) assert(g_wide_runs>200 && g_ixc_runs>200 && g_trst_runs>200);
        if(failures) assert(!(g_ixc_runs|g_wide_runs|g_trst_runs));
        if(g_dev) assert(g_nvs>200);
        for(int j=0;j<g_nvs;j++) {
            assert((__bridge id)g_vs[j].buf==g_vis);
            CFRelease(g_vs[j].buf);
        }
        free(g_vs);
        if(!g_dev) fprintf(stderr,"Metal device unavailable, count and indirect resolution only\n");
    }
}
OBJC

for version in metal_driver_pr25 metal_driver; do
    cp engine/dm/gfx/nvn/nvn_mtl.m "$nvn/"
    for part in formats metal_ops "$version"; do "$install" adapt "$part" "$work"; done
    awk '
        /^static uint64_t sp_pages_n\(/ {print}
        /^#define IXC_MAX 128/ || /^(static|extern) void wide_run\(/ || /^static uint64_t g_mdi_waits,/ || /^extern void feo_ix_pages\(/ {p=1}
        /^\/\/ The face-split pass.s draw/ || /^static int trst_prepared\(/ || /^\/\/ Diagnostic DM_NVN_UBP_CHECK/ || /^\/\/ ---------- Indirect-count multi-draws masked/ || /^typedef struct .*ib, jobs, curs;/ {p=0}
        /^static void fsp_encode\(/ || /^static void feo_replay_face_error\(/ {p=1}
        /^\/\/ Face-split draws merged by level/ {p=0}
        /^static const trst_ent \*trst_run\(/ || /^static arena_at feo_replay_arena\(/ {p=1}
        p {print}
    ' "$nvn/nvn_mtl.m" >"$work/driver.inc"
    flags=
    if [ "$version" = metal_driver ]; then
        flags='--cfg port --cfg feo_host_msl'
        grep -q 'feo_replay_compute =' "$work/driver.inc"
        grep -q 'feo_replay_pages =' "$work/driver.inc"
    else
        grep -q '^static void ixc_run' "$work/driver.inc"
    fi
    rustc --edition=2024 --crate-type staticlib -Cpanic=abort -Copt-level=3 -Ccodegen-units=1 -Dwarnings \
        -Ctarget-cpu="${FEO_CPU:-native}" $flags "$work/test.rs" -o "$work/replay.a"
    xcrun clang -O2 -fobjc-arc -mmacosx-version-min=26.0 -Wl,-dead_strip \
        "$work/replay.m" "$work/replay.a" -framework Foundation -framework Metal -o "$work/driver"
    DM_NVN_IXCLOG=12 "$work/driver" >"$work/$version"
    "$work/driver" failure >>"$work/$version"
done
cmp "$work/metal_driver_pr25" "$work/metal_driver"
echo 'Metal replay matched 512 varied rounds plus pipeline-failure replay'
