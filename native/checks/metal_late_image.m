// SPDX-License-Identifier: MIT
// CPU objects for the renderer's shared table storage and registration callbacks.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "dmsh_abi.h"

static _Atomic uint64_t g_reg_gen, g_ser_gen, g_gws_clear_gen, g_bcp_pair_gen, g_prun_gen, g_nvn2_sw_unlatched_made;
static uint64_t g_sub_reg_gen, g_sub_serial, g_treg_trans_gen, dirty, sparse, writes, g_psnap_gen;
static uint64_t g_sp_notes_over, g_sp_noted, g_sp_notes_sw, g_prun_noted, g_sp_sh_noted, g_sp_dlog_noted;
static uint64_t g_stat_ipool_builds, g_stat_ipool_patched, g_stat_ipool_kept, g_stat_ipool_spkg_sel_skip, g_stat_ipool_spkg_fallback;
static int g_pool_walk, g_ipool_rw_walk, g_tpool_n, g_ntreg, ounce, failures, chain, lazy, latch;
static struct { int tex_base; } S;
static uint64_t address;
static void emit(uint64_t v) { assert(fwrite(&v, sizeof v, 1, stdout) == 1); }
static void emit_ids(const int *ids, int n) {
    emit(n);
    if (n > 0) assert(fwrite(ids, sizeof *ids, n, stdout) == (size_t)n);
}
static void MLOG(const char *format, ...) {}
void dm_log(const char *format, ...) { abort(); }
#define RED_ONCE(...) emit(0xf000)
#define realloc_or_die(p,n,why) realloc(p,n)
#define dev_atomic64() ounce
#define pf_atomic(pf) ((pf)==53 || (pf)==54)
#include "shared.h"

enum { SER_LOG = 32768, POOL_SNAPS = 24, ROWS = 32780 };
static treg_t g_treg[ROWS];
static pool_t pools[ROWS];
static uint32_t modes[ROWS];
static struct { uint64_t n; } g_plog[40];
static uint64_t lost_serial;
static int own_note_at(uint64_t g, uint64_t *serial) {
    *serial = g % 5 ? g : 0;
    return g != lost_serial;
}
#define nvn_hm_get(h,s) ((uintptr_t)chain)
#define nvn_sparse_shadow_gen() 0
#define nvn_dirty_sparse_log_now() 0
#define nvn_dirty_now() dirty
#define nvn_sparse_gen() sparse
#define nvn_dirty_sparse_writes() writes
#define dm_sdk_ounce() ounce
static int nvn_sparse_pool(const void *p) { return ((const pool_t *)p)->flags & NVN_MEMORY_POOL_FLAGS_VIRTUAL; }
static int tex_storage_live(const tex_t *t) { return !t->layout[0]; }
static int tex_from_storage(const tex_t *t) { return t->layout[1]; }
static int rgb3_comp_bytes(int f) { return f == 7; }
static int nvn_fmt_to_mtl(int f, uint32_t *pf, uint8_t *swz) { *pf = f; return f != 0; }
#define bound_img(s,k) (-1)
#define bound_tex_id(h) (h)
#define imshape_treg_idx(...) ((void)0)
#define tex_wf_note_rw_img() emit(0x1000)
#define os_unfair_lock_lock(...) emit(0x1001)
#define os_unfair_lock_unlock(...) emit(0x1002)
#define lazy_sw_on() lazy
#define nvn2_sw_latch_and_sweep(b) latch
#define nvn2_sw_treg_needs_upgrade(r,b) (!((r)->t.d.flags & NVN_TEXTURE_FLAGS_IMAGE) && (r)->view && !((r)->gone) && (r)->ok)
#define mtl_tex_gpu_written(t) emit(0x20000 + (t)->serial)
#define bcp_find(t,pair) (((t)->serial % 3) == 0)
#define iprep_collect_comp_fams(...) emit(0x1003)
#define iprep_run_decomp(...) emit(0x1004)
#define ubo_handle(...) 0
#define push_handle(...) 0
#define ubo_tex_id(h) 0
#define fb_snap_invalidate(s) emit(s)
#define img_seen_gpu() 0xabcdef00ull
typedef struct { nvn_refl rf; } NvShader;
static void nvn2_sw_upgrade_ids(const int *ids, int n, int *a, int *b) {
    if (n) emit_ids(ids, n);
}
static uint64_t image_prepare_one(int tid, const nvn_rbind *b, int bindless) {
    emit(0x30000 + tid);
    if (modes[tid] & 0x80000000u) { g_ser_gen++; modes[tid] &= 0x7fffffffu; }
    return tid;
}

@interface SharedTable : NSObject
@property void *contents;
@property NSUInteger length;
@property uint64_t gpuAddress;
@end
@implementation SharedTable
- (void)dealloc { free(_contents); }
- (MTLResourceID)gpuResourceID { return (MTLResourceID){0xcafef00d}; }
@end
static id<MTLTexture> dummy_img(int tt, int pf) {
    static SharedTable *sink;
    if (!sink) sink = [SharedTable new];
    return (id<MTLTexture>)sink;
}
#define dummy_img_atomic(tt,pf,a) dummy_img(tt,pf)
static uint64_t pool_fallback_table(int s, int img, int tt, int pf, int atom, __unsafe_unretained id<MTLBuffer> *out) {
    *out = nil;
    return 0xabcd;
}
static id<MTLBuffer> pool_table_take(size_t bytes) {
    if (failures > 0) { failures--; return nil; }
    SharedTable *b = [SharedTable new];
    b.length = bytes;
    b.contents = malloc(bytes);
    memset(b.contents, 0xdd, bytes);
    b.gpuAddress = ++address;
    return (id<MTLBuffer>)b;
}
static id<MTLBuffer> pool_patch_take_k(int k, id<MTLBuffer> old, int lead) {
    emit(0x40000 + k * 2 + lead);
    id<MTLBuffer> b = pool_table_take(old.length);
    if (b) memcpy(b.contents, old.contents, old.length);
    return b;
}
static void pool_table_give(id<MTLBuffer> b, int k, uint64_t position) {
    emit(b.gpuAddress); emit(k); emit(position);
}
static void plog_add_lead_k(int k, uint32_t i, uint64_t rid, uint32_t lead) {
    emit(++g_plog[k].n); emit(i); emit(rid); emit(lead);
}
static void plog_build_k(int k, int n, int lead) {
    emit(0x50000 + k); emit(n); emit(lead); g_plog[k].n = 0;
}
static int img_pool_elem(int tid, const nvn_rbind *b, uint64_t *rid, uint32_t *lead, int *flags, int *dead) {
    assert(g_pool_walk && !!g_ipool_rw_walk == !!(b->rw || b->atom));
    emit(0x60000 + tid);
    if (tid >= g_ntreg || !g_treg[tid].ok || g_treg[tid].gone) return 0;
    uint32_t mode = modes[tid];
    *dead = !!(mode & 32);
    *flags = mode & 31;
    *rid = ((uint64_t)mode << 32) | (uint32_t)tid;
    if (lead) *lead = mode >> 8;
    return !(mode & 64);
}
#include "image.h"

static void store(int id, uint32_t bits) {
    modes[id] = bits;
    treg_t *r = &g_treg[id];
    *r = (treg_t){ .ok=!(bits & 128), .gone=(bits>>8 & 7)==7, .retired=bits & 1,
        .transient_sub=g_sub_serial, .view=bits & 256 ? r : NULL, .next=id };
    pool_t *p = &pools[id];
    p->flags = ((bits>>9) & 1) | (bits & 0x200000 ? 0x200 : 0);
    r->t.pool = bits & 0x400 ? p : NULL;
    r->t.d.flags = (bits >> 11) & 6;
    r->t.d.target = bits & 0x8000 ? NVN_TEXTURE_TARGET_BUFFER : (bits >> 16) % 10;
    r->t.d.samples = (bits >> 17) & 3;
    r->t.d.format = bits & 0x4000 ? 53 : (bits >> 19) % 130;
    r->t.has_layout = bits & 1;
    r->t.layout[0] = (bits >> 5) & 1;
    r->t.layout[1] = (bits >> 20) & 1;
    r->t.serial = id + 1;
    r->has_v = (bits >> 22) & 1;
    r->v.set_target = (bits >> 23) & 1;
    r->v.target = (bits >> 24) % 11;
    r->v.set_format = (bits >> 28) & 1;
    r->v.format = bits >> 25;
}
void image_step(const uint32_t *p, const uint32_t *rows) {
    @autoreleasepool {
        unsigned change = p[0];
        S.tex_base = p[1];
        g_ntreg = p[2];
        g_tpool_n = p[3];
        ounce = p[4] & 1;
        lazy = p[4] >> 1 & 1;
        latch = change >> 20 & 1;
        g_nvn2_sw_unlatched_made = 1;
        nvn_rbind b = {.kind=NVN_RB_IMGP, .dtt=p[5], .dpf=p[6], .rw=p[7], .atom=p[8]};
        NvShader sh = {.rf={.b=&b, .nb=1}};
        if (change & 1) {
            g_reg_gen += REG_LOG;
            g_bcp_pair_gen++;
            g_sub_serial++;
            g_treg_trans_gen++;
            for (int i=0; i<g_ntreg; i++) store(i, rows[i]);
        }
        if (change & 2) {
            store(p[9], p[10]);
            reg_bump(p[9],0);
            reg_bump(p[9],0);
        }
        if (change & 4) reg_bump(-1, REG_POOL);
        if (change & 8) reg_bump(-1,1);
        if (change & 16) g_sub_serial++;
        if (change & 32) dirty++;
        if (change & 64) sparse++;
        if (change & 128) writes++;
        if (change & 256) g_gws_clear_gen++;
        if (change & 512) g_bcp_pair_gen++;
        if (change & 1024) g_treg_trans_gen++;
        if (change & 2048) g_sp_notes_over++;
        if (change & 4096) { g_sp_noted = sparse; g_sp_notes_sw = writes; }
        if (change & 8192) g_reg_gen++;
        if (change & 16384) g_ser_gen++;
        if (change & 32768) lost_serial = ++g_ser_gen;
        if (change & 65536) g_ser_gen += SER_LOG;
        failures = (change >> 17) & 3;
        g_sub_reg_gen = change & (1<<19) ? g_reg_gen - 2 : 0;
        chain = p[11];
        if (change & 1) {
            for (int i = 0; i < g_ntreg; i++) {
                emit(img_pool_matches(&g_treg[i], &b));
                emit(bcp_img_pool_match(&g_treg[i], &b));
            }
        }
        image_prepare_shader(&sh, 5);
        __unsafe_unretained id<MTLBuffer> out = nil;
        emit(img_pool_gpu(&b, S.tex_base, &out));
        assert(!g_pool_walk && !g_ipool_rw_walk);
        emit(img_pool_table_bytes());
        emit(g_stat_ipool_builds); emit(g_stat_ipool_patched); emit(g_stat_ipool_kept);
        emit(g_stat_ipool_spkg_sel_skip); emit(g_stat_ipool_spkg_fallback); emit(g_psnap_gen);
        emit(out.length);
        if (out) assert(fwrite(out.contents, 1, out.length, stdout) == out.length);
        if (g_ntreg > 1000) return;
        emit_ids(g_ipool_ids, g_ipool_nids);
        emit_ids(g_ipool_img_ids, g_ipool_img_nids);
        emit_ids(g_ipool_img_gws_ids, g_ipool_img_ngws);
        emit_ids(g_ipool_img_sp_ids, g_ipool_img_nsp);
        emit_ids(g_ipool_img_dead_ids, g_ipool_img_ndead);
        for (int i=0;i<IMG_POOLS;i++) {
            const img_pool *t = &g_ipool[i];
            if (t->buf && t->buf == out) {
                const pool_ids *lists[] = {&t->dead,&t->trans,&t->pkg,&t->spkg,&t->spkg_fb};
                for (int j=0;j<5;j++) emit_ids(lists[j]->v, lists[j]->n);
                emit(t->rg); emit(t->sg); emit(t->sub); emit(t->trans_gen); emit(t->sync_sub);
                emit(t->dirty); emit(t->vgen); emit(t->sw); emit(t->sp_over);
            }
            const img_prep_ent *e = &g_iprep[i];
            if (e->valid && e->base == S.tex_base && e->dtt == b.dtt && e->dpf == b.dpf && e->atom == b.atom) {
                emit(e->rg); emit(e->sg); emit(e->gws_cg); emit(e->spg); emit(e->bcp_gen);
                emit_ids(e->bcp_ids,e->nbcp);
            }
        }
    }
}
