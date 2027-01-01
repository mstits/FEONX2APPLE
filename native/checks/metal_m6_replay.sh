#!/bin/sh
# Compare the actual state decoder, texture alias scan, and attachment
# finalization. No app, device, assets or guest address space are needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_replay.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
for part in metal_driver_pr23 metal_driver; do
    tree="$work/$part.stage"
    stage="$tree/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    for pass in formats metal_ops "$part"; do "$install" adapt "$pass" "$tree"; done
    cp "$stage/nvn_mtl.m" "$work/$part.m"
done
before="$work/metal_driver_pr23.m"

# The callbacks represent the outside world. Use the real payloads and
# state layouts, including their padding, on both sides.
awk '
    /^typedef struct .* (sd_att|col_cc_ent|ds_cc_ent);/ {print}
    /^    int mode; .*rp_begin_ex clear_only/ {print "typedef struct {"; out=1}
    /^enum [{] ED_SREF/ {out=1}
    /^    uint32_t st_vmask/ {
        print "static struct { const prog_t *prog; p_prim_restart restart; p_bind_buf ssbo[7][16]; uint64_t img[7][32];"
        out=1
    }
    out {print}
    /^} nvn_rp_state_t;|^} S;|^       ED_ALL_DYN/ {out=0}
' "$before" > "$work/state.h"
sed -n '/^static inline void bh_fresh(/,/^}/p' "$before" > "$work/reads.h"
sed -n '/^typedef struct .* ubo_local_rc;/,/^static inline .* uint32_t ubo_handle(/p' "$before" | sed '$d' >> "$work/reads.h"
cat > "$work/bridge.m" <<'OBJC'
#import <Metal/Metal.h>
#include <sys/sysctl.h>
#include <unistd.h>
#import <os/lock.h>
#include <assert.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "state.h"
static uint64_t events;
static void event(uint64_t v) { events = events * 65537 + v; }
#define PD(...) ((void)0)
static uint64_t g_stat_pass;
static void MLOG(const char *format, ...) { (void)format; }
#define RED_ONCE(...) event(991)
#define PSO_DIRTY() event(992)
static int passdump(void) { return 0; }
static int g_dss_dirty, g_bindings;
typedef int feo_bindings;
static unsigned g_ed_dirty;
static uint64_t g_push_gen[2], g_args_seq, g_args_gen[7], g_args_ngen[7], g_args_ugen[7], g_ubo_sgen[7][16];
static void args_dirty(int x) { event(993+x); }
static void args_dirty_all(void) { event(1000); }
static void observed(const void *a) { event(*(const uint32_t *)a); }
static struct { p_set_rt rt; p_scissor sc; int has_sc, has_rt; } R;
static void state_scissor(const void *a) { R.sc=*(const p_scissor *)a; R.has_sc=1; }
static void state_bind_program(const void *a) { S.prog=((const p_bind_program *)a)->prog; }
#define state_bind_state observed
#define state_bind_vattr observed
#define state_bind_vstream observed
#define state_bind_tex1 observed
int nvn_dpool_base(const void *p, int tex) { return ((uintptr_t)p & 255) + tex; }
void feo_bind_vertex(void *b, unsigned slot, int n, const NVNbufferRange *r, int batch) {
    event(slot); event(n); event(batch); event(r->address); event(r->size);
}
void feo_bind_ubo(void *b,int st,int i,uint64_t addr,uint64_t size) { event(st); event(i); event(addr); event(size); }
void feo_bind_ssbo(void *b,int st,int i,uint64_t addr,uint64_t size) { event(1); feo_bind_ubo(b,st,i,addr,size); }
void feo_bind_handles(void *b,int st,int i,int n,const uint64_t *h,int sampler) {
    event(st); event(i); event(n); event(sampler);
    for (int k=0;k<n;k++) event(h[k]);
}
static int resource_range_fits(int st,int first,int n,int slots) {
    return (unsigned)st<7 && first>=0 && n>=0 && first<=slots && n<=slots-first;
}

@interface Encoder : NSObject @end
@implementation Encoder
- (void)setDepthStoreAction:(NSUInteger)a { event(16+a); }
- (void)setStencilStoreAction:(NSUInteger)a { event(18+a); }
- (void)setColorStoreAction:(NSUInteger)a atIndex:(NSUInteger)i { event(2*i+a); }
@end
static id<MTL4RenderCommandEncoder> g_enc;
static nvn_rp_state_t g_rp;
static int g_nsd, g_sd_dup_mask, g_sd_pend;
static sd_att g_sd[10];
static uint64_t g_stat_draw, g_ua_rp_draws, g_bw_store, g_udc_saved_bytes, g_sd_n_all, g_sd_n_dead, g_sd_dead_bytes;
static ds_cc_ent depth;
static col_cc_ent color;
static void fb_snap_invalidate(uint64_t serial) { event(32+serial); }
static void fam_mark_valid(id t) { event(48); }
static void fb_pool_note_depth_write(id t) { event(49); }
static ds_cc_ent *ds_cc_find(id t,int create) { event(50+create); return &depth; }
static col_cc_ent *col_cc_find(id t,int create) { event(52); return &color; }
static void col_cc_inv(id t) { event(53); color.ok=0; }

@interface NvShader : NSObject { @public
    nvn_refl rf; int has_pull, layer_out; uint32_t result;
    int stage, dsr_n, dsr_ubo_bad, dsr_ubo_mask;
    uint8_t *dsr_idx;
OBJC
grep '^    uint64_t dsr_c_pass,' "$before" >> "$work/bridge.m"
cat >> "$work/bridge.m" <<'OBJC'
} @end
@implementation NvShader @end
@interface NvProg : NSObject { @public NvShader *sh[5]; } @end
@implementation NvProg @end
static inline void sh_lists(NvShader *s) {}

static struct { uint64_t serial; uint32_t cfmt[8],dfmt,sfmt,samples; uint8_t dup_omit; } g_pass;
static struct { tex_t t; int ok; } g_treg[256];
static os_unfair_lock g_rmu = OS_UNFAIR_LOCK_INIT;
static int g_ntreg=256, g_samples_fb_left;
static const char *g_dsr_why;
static int g_pend_over,g_sbw_over,g_pass_swrite,g_nrtm,g_nbcrt,g_nbcp,g_npend,g_nubd;
static uint64_t g_fb_bar,g_pass_fb_bar,g_ubo_rc_gen,g_ubd_ver;
static _Atomic uint64_t g_reg_gen,g_ser_gen,g_prog_ser_gen;
static uint32_t mode;
static const uint64_t *words;

static int rt_texu_on(void) { return !!(mode&1); }
static int fb_mode(void) { return !!(mode&2); }
static int fb_depth_on(void) { return !!(mode&4); }
static int tex_slot0_id(void) { return mode&8 ? S.tex_base : -1; }
static uint64_t bound_handle(uint64_t h) { return h; }
static int bound_tex_id(uint64_t h) { return h ? (int)(h&255) : -1; }
static uint64_t c2_handle(int st,unsigned off) { return words[off/8%512]; }
static uint64_t bound_img(int st,int reg) { return (unsigned)reg<32 ? words[reg] : 0; }
static uint64_t bound_tex(int st,int reg) { return (unsigned)reg<256 ? words[reg] : 0; }
static int ubo_tex_id(uint32_t h) { return !h ? -1 : h&0xfffff ? (int)(h&0xfffff)+S.tex_base : tex_slot0_id(); }
static uint64_t nvn_sparse_gen_fast(void) { return mode>>4; }
static uint64_t pool_gen_cur(void) { return mode>>3; }
int nvn_sparse_alias(uint64_t lo,uint64_t hi) { return !!(mode&16) && (lo&512); }
int nvn_sparse_read_alias(uint64_t lo,uint64_t hi) { return !!(mode&32) && (lo&1024); }
static int dsr_pool_span(uint64_t addr,uint64_t *lo,uint64_t *hi) { *lo=addr; *hi=addr+1024; return !!(mode&64); }
static uint64_t ucb_handle_addr(uint64_t v) { return v>>45 ? (v & ((1ull<<45)-1))<<4 : v; }
static const uint8_t *ubo_rc_base(int stage,int reg,uint64_t *size) {
    *size = 4096;
    return mode&128 ? (const uint8_t *)words : NULL;
}
static int ubo_read(int st,int reg,int off,size_t n,void *out) {
    if (reg>=16 || off+n>4096) { memset(out,0,n); return 0; }
    memcpy(out,(const uint8_t *)words+off,n);
    return 1;
}
#include "reads.h"
#include "replay.h"
#define MDIE(...) abort()
static uint64_t g_bp_lib_n, g_bp_lib_ns, g_pt_pred_n, g_pt_pred_ns;
static _Atomic uint32_t g_depth_dev_gen;
static NSMutableDictionary *g_shmap, *g_shcache;
static int hybrid_on(void) { return mode&1; }
static int serial_get(uint64_t key) { return key%11==0; }
static int program_depth_zero(const prog_t *p) { return !!p->depth; }
int prog_key(const prog_t *p,unsigned index,uint8_t key[8]) {
    uint64_t id = (p->serial%7*3+index)*0x91b34c87e590ab21ull;
    memcpy(key,&id,8); return 1;
}
static int stage_of(NSString *s) { return s.intValue; }
static NSString *shmap_stage_only(NSString *s) { int k=[s characterAtIndex:0]%7; return k==6 ? nil : @(k).stringValue; }
static NSString *shcache_key(NSString *key,int st,int zero) {
    return zero && (st==0 || st==2 || st==4) ? [key stringByAppendingString:@"#z"] : key;
}
static uint64_t bp_now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
static NvShader *shader_load_z(NSString *key,int stage,int layer,int zero,uint32_t gen) {
    if ([key characterAtIndex:1]=='c') return nil;
    NvShader *s=[NvShader new]; s->stage=stage; s->has_pull=1;
    s->result=gen + stage + 7*zero; return s;
}
static void pull_load(NvShader *s) { s->result+=31; }
static void progpf_first(NSString *key) {
    NvShader *s=g_shcache[key];
    printf("%s/%u\n", key.UTF8String, s->result);
}

@interface PsoPredictBudget : NSObject @end
@implementation PsoPredictBudget @end
@interface TestTarget : NSObject
@property NSUInteger sampleCount, pixelFormat;
@end
@implementation TestTarget @end
static NvProg *program;
static NvProg *prog_get(const prog_t *p) { return program; }
static id<MTLTexture> tex_made(const tex_t *t) {
    if (!(t->serial%19)) return nil;
    TestTarget *x=[TestTarget new]; x.sampleCount=(t->serial&1)+1;
    x.pixelFormat=(int[]){80,252,253,260}[t->serial%4];
    return (id)x;
}
static uint32_t rt_view_fmt_predict(const tex_t *t,id<MTLTexture> m,const view_t *v,int active) { return m.pixelFormat; }
static int nvn_fmt_bc(int format) { return format==1; }
extern uint8_t rt_dup_omit(const p_set_rt *,uint8_t);
extern uint8_t rt_dup_next_omit(const p_set_rt *,uint8_t,uint8_t);
static int rt_dup_has(const p_set_rt *rt) { return rt->n>1 && rt_dup_omit(rt,0)!=0; }
static uint8_t rt_draw_write_slots(const p_set_rt *rt,NvShader *s) { return mode>>8; }
static int g_pso_dirty, g_pso_pred, g_comp4;
static uint8_t g_pso_icb, g_pso_bc;
static uint64_t g_pp_kicked;
static _Atomic uint64_t g_pp_admit;
static int g_pso,g_pso_warm,g_pso_hy,g_pso_hy_warm,g_pp_easy,g_pp_looked;
typedef struct { uint32_t color[8], d, s, samples, bias_clamp, border, sparse, sb_checked, gmem_wide; uint64_t pad[45]; } pso_key;
typedef int pbase_key;
enum { PSO_PREDICT_BUDGET=2 };
static uint8_t bias_clamp_mode_for(NvProg *p,int c,int d,int stats) { return !!(mode&8) && !c && d; }
static void pso_key_fill(pso_key *k,NvShader *v,NvShader *f,const uint32_t *cf,uint32_t d,uint32_t s,uint32_t samples,int l) {
    assert(g_pso_pred && !g_pso_icb);
    memset(k,0,sizeof(*k)); memcpy(k->color,cf,32);
    k->d=d; k->s=s; k->samples=samples; k->bias_clamp=g_pso_bc;
}
static int pso_key_keeps_src1_mrt(const pso_key *k,NvShader *f) { return 0; }
static void pso_key_drop_mrt_for_dual(pso_key *k) { abort(); }
static int pso_gen_peek(int *a,int *b,const pso_key *k) { return (mode&64) && k->d==252; }
static int hm_get_id(int *table,const void *k) { return *table; }
static void hm_put_id(int *table,const void *k,id val) { *table=1; }
static int pso_base_made_d(const pso_key *k,NvShader *v,NvShader *f,MTLRenderPipelineDescriptor **d,pbase_key *bk,int *ok) {
    if (mode&4) { *ok=1; *bk=1; *d=(id)[NSObject new]; }
    return mode%29==0;
}
static id hybrid_get(const pso_key *k,NvShader *v,NvShader *f) { return mode%13==0 ? v : nil; }
static int predict_observed(const pso_key *k,int how) {
    event(how); event(k->bias_clamp); event(k->d); event(k->s); event(k->samples);
    for (int i=0;i<8;i++) event(k->color[i]);
    g_pp_kicked++;
    return mode%17!=0;
}
typedef struct { uint32_t v, f; } sb_pair;
static _Atomic uint64_t g_bgl_n, g_bgl_done, g_bgl_found, g_bgl_ns, lookup_misses;
static id pso_build_ex_sb(id d, uint64_t off, sb_pair mask, NSError **e, int compile, int *archived) {
    assert(d && !compile && !archived && mask.v+1==mask.f);
    return off&1 ? [NSObject new] : nil;
}
static void hy_base_kick_sb(id d,uint64_t off,sb_pair mask) { lookup_misses++; }
static int pso_pend_kick_d(const pso_key *k,id d,int spec,id budget) {
    assert(d && budget && k->d==spec);
    return k->s%3!=0;
}
#include "lookup.h"
void fixture_lookup(uint32_t seed) {
    @autoreleasepool {
        int spec=1+(seed&1);
        pso_key k={.d=spec,.s=seed};
        sb_pair mask={seed,seed+1};
        pso_bg_look(&k,(id)[NSObject new],seed&2?(id)[NSObject new]:nil,seed>>2,seed>>3,mask,spec,[PsoPredictBudget new]);
    }
}
void fixture_join(void) {
    for (int i=0;i<5000 && g_bgl_done!=g_bgl_n;i++) usleep(1000);
    assert(g_bgl_n==512 && g_bgl_done==g_bgl_n);
    printf("%llu/%llu/%llu\n", (uint64_t)g_bgl_found, (uint64_t)g_pp_admit, (uint64_t)lookup_misses);
}
#define pso_bg_look(k,...) ((void)predict_observed(k,1))
#define pso_pend_kick_next(k,v,f) predict_observed(k,2)
#define pso_pend_kick(k,v,f,b) predict_observed(k,3)
#define state_restore_caches() event(55)
#define prog_resolve() event(56)
#include "cursor.h"
#include "prediction.h"

#define RECORD(v) fwrite(&(v),sizeof(v),1,stdout)
void fixture_state(unsigned op, void *payload) {
    int result = state_op(op,payload);
    RECORD(result); RECORD(events); RECORD(g_dss_dirty); RECORD(g_ed_dirty);
    if (op == OP_BIND_IMG) RECORD(S.img);
    if (op == OP_PUSH_CONST) RECORD(S.push);
    if (op == OP_PRIM_RESTART) RECORD(S.restart);
    if (op == OP_TF_BIND) RECORD(S.tf);
    if (result) {
        fwrite(S.st_vmask,1,offsetof(typeof(S),push)-offsetof(typeof(S),st_vmask),stdout);
        RECORD(S.rast_discard); RECORD(S.tf_on); RECORD(S.tex_base); RECORD(S.samp_base);
    }
    RECORD(g_args_seq); RECORD(g_args_gen); RECORD(g_args_ngen); RECORD(g_push_gen);
}
void fixture_store(uint32_t seed, const uint8_t *flags) {
    if (!g_enc) g_enc = (id)[Encoder new];
    g_nsd = 10; g_sd_pend = 255; g_sd_dup_mask = 1;
    g_stat_draw=seed&1; g_rp.ds_cc_cl=seed>>1; g_rp.ds_whole=!!(seed&16);
    g_rp.col_cc_cl=seed>>5; g_rp.ds_cval_d=seed/256.; g_rp.ds_cval_s=seed;
    g_rp.ds_dw=seed&31; g_rp.ds_dh=seed&127; g_rp.ds_sw=seed&63; g_rp.ds_sh=seed&255;
    for (int i=0;i<10;i++) {
        uint8_t v=flags[i];
        g_sd[i]=(sd_att){.ser=i,.bytes=seed+i,.idx=i<8?i:-1,.depth=i<8?0:i-7,
            .state=v>>7,.load=v&1,.wrote=(v>>1)&1,.img=(v>>2)&1,.rast=(v>>3)&1,.wwhy=(v>>4)&1,
            .fam_san=(v>>5)&1,.fam_tex=(v&64)?NULL:(__bridge void *)g_enc};
        if (i<8) g_rp.col_cc_val[i]=MTLClearColorMake(seed,i,1,0);
    }
    sd_finish();
    RECORD(events); RECORD(depth); RECORD(color); RECORD(g_sd_pend); RECORD(g_sd_dup_mask); RECORD(g_nsd);
    RECORD(g_sd_n_all); RECORD(g_sd_n_dead); RECORD(g_sd_dead_bytes); RECORD(g_udc_saved_bytes); RECORD(g_bw_store);
    for (int i=0;i<10;i++) { RECORD(g_sd[i].state); RECORD(g_sd[i].why); }
}
void fixture_scan(uint32_t seed, uint32_t kind, uint32_t n, const uint64_t *data) {
    @autoreleasepool {
        mode = seed; words = data;
        S.tex_base = seed%7; g_samples_fb_left = seed%3; g_fb_bar = (seed>>9)&1;
        g_pass.serial++; g_reg_gen=seed; g_sbw_over=(seed%33)==0;
        R.rt.n=(int)(seed%11)-1;
        tex_t t[9]={0};
        for (int i=0;i<9;i++) {
            t[i].serial=128+i; t[i].mem=(void *)(uintptr_t)(8192+i*512);
            t[i].L.size=seed%13 ? 256 : UINT64_MAX;
            if (i<8) R.rt.color[i]=seed&(256u<<i)?&t[i]:NULL;
            else R.rt.depth=seed&256?&t[i]:NULL;
        }
        for (int i=0;i<256;i++) {
            g_treg[i].ok=i!=255; g_treg[i].t.serial=i+1;
            g_treg[i].t.mem=(void *)(uintptr_t)(i*512); g_treg[i].t.L.size=128;
        }
        int st=(int)(seed%5);
        NvProg *p=[NvProg new]; NvShader *s=[NvShader new]; p->sh[st]=s;
        s->stage=st; s->rf.dyn=seed%41==0; s->rf.pool=seed%43==0; s->rf.bindless=seed%11==0;
        nvn_rbind binding={.kind=kind,.reg=seed%18,.off=(seed%7)*8,.n=n,.soff=seed%3,.sreg=5,.raw_id=seed&1};
        s->rf.b=&binding; s->dsr_n=1; s->dsr_ubo_bad=seed%23==0; s->dsr_ubo_mask=seed&15;
        uint8_t index=0; s->dsr_idx=&index;
        S.ssbo[st][binding.reg%16]=(p_bind_buf){st,0,seed%49*512,seed%5?256:0};
        memcpy(S.push[0],words,sizeof S.push[0]);
        for (int turn=0;turn<4;turn++) {
            if (turn==2) { g_args_ugen[st]++; g_ubo_sgen[st][seed%8]=g_args_ugen[st]; }
            if (turn==3) { t[0].serial++; g_reg_gen++; }
            int hit=draw_samples_rt(p);
            RECORD(hit); RECORD(events); RECORD(g_tso_rt_ver); RECORD(s->dsr_c_pass); RECORD(s->dsr_c_ugen);
            puts(g_dsr_why?g_dsr_why:"");
            assert(os_unfair_lock_trylock(&g_rmu)); os_unfair_lock_unlock(&g_rmu);
        }
    }
}
void fixture_prediction(uint32_t seed, const uint8_t *ops) {
    @autoreleasepool {
        mode=seed;
        g_shcache=nil; g_shmap=[NSMutableDictionary dictionary]; g_depth_dev_gen=seed&255;
        g_pp_looked=g_pp_easy=0; g_pso_bc=2; g_pso_icb=1;
        program=[NvProg new]; program->sh[0]=[NvShader new]; program->sh[1]=[NvShader new];
        prog_t programs[8]={0};
        tex_t textures[8]={0};
        for (int i=0;i<8;i++) {
            programs[i].serial=seed%77+i; programs[i].depth=i%2; programs[i].nstage=i%6;
            textures[i].serial=seed%97+i; textures[i].d.format=(seed+i)%17==0;
        }
        R.has_rt=1;
        R.rt=(p_set_rt){.n=2,.color={&textures[0],&textures[seed%8]}};
        g_pass.cfmt[0]=80; g_pass.dfmt=seed&1?252:0; g_pass.sfmt=seed&2?253:0; g_pass.samples=1;
        S.prog=&programs[0]; S.rast_discard=0;
        uint64_t stream[32*34]={0};
        uint8_t *p=(uint8_t *)stream;
        for (int j=0;j<32;j++) {
            unsigned x=ops[j]; int idx=x%8;
            uint32_t op=(uint32_t[]){OP_BIND_PROGRAM,OP_SET_RT,OP_DRAW,OP_DRAW_IDX,OP_SCISSOR,OP_RAST_DISCARD,OP_DRAW}[x%7];
            uint32_t size=op==OP_SET_RT ? sizeof(p_set_rt) : 16;
            op_hdr h={op,8+size}; memcpy(p,&h,8); p+=8;
            if (op==OP_BIND_PROGRAM) { p_bind_program bp={&programs[idx],3}; memcpy(p,&bp,sizeof(bp)); }
            if (op==OP_SET_RT) {
                p_set_rt rt={.n=(int)(x%4),.color={&textures[idx],&textures[x%3],&textures[7]},.depth=x&4?&textures[7-idx]:NULL};
                memcpy(p,&rt,sizeof(rt));
            }
            if (op==OP_SCISSOR) p[0]=x;
            if (op==OP_RAST_DISCARD) p[0]=x&1;
            p+=size;
        }
        g_exec_next=(const uint8_t *)stream;
        pso_predict_rest();
        RECORD(g_pp_kicked); RECORD(g_pp_admit); RECORD(g_bp_lib_n); RECORD(events); RECORD(R.sc);
        assert(g_pso_bc==2 && g_pso_icb==1 && S.prog==&programs[0] && S.rast_discard==0);
        g_exec_next=NULL; S.prog=NULL; R.rt=(p_set_rt){0}; program=nil;
    }
}
OBJC
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
for part in metal_driver_pr23 metal_driver; do
    awk '
        /^static void sd_need\(|^_Static_assert\(sizeof\(sd_att\)/ {emit=1}
        /^\/\/ Continue scanning in real replay order/ {emit=0}
        /^static inline void state_vbuf_range\(/ {emit=1}
        /^static inline void state_bind_tex1\(/ {emit=0}
        /^static int state_op\(|^#define FEO_DYN_OFF/ {emit=1}
        /^extern void rt_sub\(/ {emit=0}
        /^extern int dsr_range_hits_rt\(/ {emit=1}
        /^\/\/ The whole render pass.s need for depth/ {exit}
        emit {print}
    ' "$work/$part.m" > "$work/replay.h"
    awk '
        /^static dispatch_queue_t bgl_queue|^_Static_assert\(sizeof\(sb_pair\)/ {emit=1}
        /^static uint8_t bias_clamp_mode_for/ && emit {exit}
        emit {print}
    ' "$work/$part.m" > "$work/lookup.h"
    sed -n '/^static const uint8_t \*g_exec_next;/,/^static void vis_need_scan(/p' "$before" | sed '$d' > "$work/cursor.h"
    awk '
        /^static os_unfair_lock g_pf_lock|^static uint64_t g_pf_n,/ {emit=1}
        /^\/\/ The pipeline of k needs no compile/ {emit=0}
        /^static void pso_predict_rest_\(void\);/ {emit=1}
        /^\/\/ SetRenderTargets naming the targets/ {exit}
        emit {print}
    ' "$work/$part.m" > "$work/prediction.h"
    "${CC:-clang}" -fobjc-arc -fblocks -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -mcpu="$cpu" $san -I"$nvn" -I"$nvn/include" -c "$work/bridge.m" -o "$work/bridge.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg "$part" --cfg feo_host_msl \
        -Clink-arg="$work/bridge.o" -lobjc -lframework=Foundation native/checks/metal_m6_replay.rs -o "$work/$part"
    "$work/$part" > "$work/$part.out"
done
cmp "$work/metal_driver_pr23.out" "$work/metal_driver.out"
echo "Metal replay matched 512 state rounds, 4096 attachment sets, 16384 alias scans, 512 shader/pipeline lookaheads and 512 background lookups"
