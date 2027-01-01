// CPU-only replay fixtures for nvn_mtl.m. Compiled twice so all original
// global state, including registration notes and probe queues, is isolated.
#import <Metal/Metal.h>
#include <mach/mach_time.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "../tex/nvn_deswizzle.h"

void observe(unsigned, uint64_t, uint64_t, uint64_t, uint64_t);
void observe_bytes(unsigned, const void *, size_t);
int nvn_sparse_pool(const pool_t *);
uint64_t nvn_sparse_copy(const pool_t *, void *, uint64_t, uint64_t);
static uint64_t allocated, budget, sequence;
@interface MockMetal : NSObject
@property NSMutableData *storage;
@property uint64_t tag;
@end
@implementation MockMetal
- (NSUInteger)length { return self.storage.length; }
- (void *)contents { return self.storage.mutableBytes; }
- (uint64_t)recommendedMaxWorkingSetSize { return budget * 20; }
- (NSUInteger)currentAllocatedSize { return allocated; }
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)options {
    MockMetal *buf = [MockMetal new];
    buf.storage = [NSMutableData dataWithLength:n];
    buf.tag = ++sequence;
    observe(0, buf.tag, n, options, 0);
    return (id)buf;
}
- (void)replaceRegion:(MTLRegion)region mipmapLevel:(NSUInteger)level slice:(NSUInteger)slice
            withBytes:(const void *)data bytesPerRow:(NSUInteger)pitch bytesPerImage:(NSUInteger)size {
    observe(1, region.size.width, region.size.height, level, slice);
    observe(2, pitch, size, 0, 0);
    observe_bytes(3, data, size);
}
@end
static id<MTLDevice> g_dev;
static id<MTLBuffer> g_seen_buf;
static id g_cb;
static _Atomic uint64_t g_reg_gen, g_cur_frame, g_done, g_fence, g_pm_on_until;
static _Atomic int g_mp_cur;
static uint64_t g_pm_tu_probe_frame, g_pm_tu_probe_fence;
static int g_pm_skipped_since_tu, g_pso_pred, pressure, ghosts;
static uint32_t g_tu_now, g_tu_last;
enum { POOL_SEEN_TYPES = 10, POOL_SEEN_WORDS = 32768, GHOST_IDLE = 16, TU_IDLE = 30,
       TU_IDLE_WARN_DS = 5, TU_IDLE_CRIT_DS = 2, TU_ALIAS_IDLE_CRIT = 2, ALIAS_IDLE = 60 };
static uint32_t g_seen_done[POOL_SEEN_WORDS], g_seen_typed[POOL_SEEN_TYPES][POOL_SEEN_WORDS];
#define MDIE(...) abort()
static uint64_t tag(id obj) { return ((MockMetal *)obj).tag; }
static void res_add(id obj) { observe(4, tag(obj), 0, 0, 0); }
static void defer_obj_release(id obj) { observe(5, tag(obj), 0, 0, 0); }
static size_t img_pool_table_bytes(void) { return 0; }
static int tex_already_made(const tex_t *t) { return t->serial % 11 == 0; }
static uint32_t gpu_samples(uint32_t n) { return n > 4 ? 4 : n; }
static int own_ghost_any(void) { return ghosts; }
static int own_ghost_over_cap(void) { return ghosts; }
static void own_ghost_touch_batch(const uint64_t *v, size_t n) { observe_bytes(6, v, 8 * n); }
static int sw_on(int x) { return x; }
static int sw_mode(const char *name, int def) { return def; }
static int mp_act_level(void) { return 1; }
static int res_alloc_bytes_total(void) { return 0; }
static int res_budget_pressure(uint64_t used, uint64_t limit) { return pressure; }
typedef unsigned own_dead_stats;
static own_dead_stats tu_pass_ex(unsigned idle, unsigned max, unsigned alias) {
    observe(7, idle, max, alias, g_tu_now);
    g_tu_last = g_tu_now;
    return idle;
}
static void tu_pass(void) { tu_pass_ex(TU_IDLE, 256, ALIAS_IDLE); }
#define os_unfair_lock_lock(...) ((void)0)
#define os_unfair_lock_unlock(...) ((void)0)
#define own_alias_buf_any() 0
#define own_alias_trim_buf_locked(...) ((void)0)
static uint64_t g_sub_serial, g_seen_sub;
static uint32_t g_seen_todo[POOL_SEEN_WORDS];
static void pool_ds_note(int i) { observe(36, i, 0, 0, 0); }
static void pool_first_read(int i, uint64_t f) { observe(37, i, f, 0, 0); }
static int tex_storage_live(const tex_t *t) { return t->serial % 17 != 0; }
static int tex_from_storage(const tex_t *t) { return t->serial % 7 != 0; }
static void pool_mark_warm(uint64_t n) { observe(38, n, 0, 0, 0); }
#include "section.inc"

static void init(treg_t *regs, int n) {
    g_treg = regs; g_ntreg = n;
    if (!g_dev) {
        g_dev = (id)[MockMetal new];
        g_seen_buf = [g_dev newBufferWithLength:sizeof g_seen_typed options:0];
    }
}
static void probe(uint64_t frame, uint64_t done, uint64_t fence, unsigned now, unsigned flags) {
    g_cb = flags & 1 ? g_dev : nil;
    pressure = (flags >> 1) & 3; g_mp_cur = (flags >> 3) & 3;
    g_pso_pred = (flags >> 5) & 1; ghosts = (flags >> 6) & 1;
    g_pm_on_until = flags & 128 ? frame + 1 : 0;
    g_cur_frame = frame; g_tu_now = now; g_done = done; g_fence = fence;
    int off = pool_mark_off();
    if (flags & 256) pm_probe_commit(fence);
    if (flags & 512) pm_probe_sync();
    if (flags & 1024) tu_tick_step();
    if (flags & 2048) tu_pass_pressure(flags & 4096);
    observe(8, off, g_pm_probe_tu, g_pm_skipped_since_tu, g_pm_last_skip_frame);
    observe(9, g_pm_pend_head, g_pm_pend_n, g_pm_tu_probe_frame, g_pm_tu_probe_fence);
    observe(10, g_pm_cur_frame, g_pm_cur_fence, g_pm_cur_tu, g_pm_cur_open);
    observe(11, g_pm_cur_on, g_pm_cur_skip, g_pm_sub_on, g_tu_last);
}
static void stamp(uint32_t now, int clear, int touch, uint32_t *bits, size_t n) {
    ghosts = touch;
    for (int i = 0; i < POOL_SEEN_TYPES; i++) {
        uint32_t *w = (uint32_t *)g_seen_buf.contents + i * POOL_SEEN_WORDS;
        memcpy(w, bits + i * n, n * 4);
        memcpy(g_seen_typed[i], bits + (10+i) * n, n * 4);
    }
    memcpy(g_seen_done, bits + 20 * n, n * 4);
    if (clear < 0) {
        g_sub_serial++;
        pool_seen_scan();
        pool_seen_scan();
        observe_bytes(39, g_seen_todo, n * 4);
        observe_bytes(40, g_seen_done, n * 4);
        for (int i = 0; i < POOL_SEEN_TYPES; i++) observe_bytes(41, g_seen_typed[i], n * 4);
        observe(42, g_seen_todo_any, g_walk_req, 0, 0);
    } else seen_stamp_used(now, clear);
    for (int i = 0; i < POOL_SEEN_TYPES; i++)
        observe_bytes(12, (uint32_t *)g_seen_buf.contents + i * POOL_SEEN_WORDS, n * 4);
}
static void query(int base) {
    id<MTLBuffer> b = tex_query_table(base);
    uint32_t n = *(uint32_t *)b.contents;
    observe(13, tag(b), n, b.length, 0);
    observe_bytes(14, b.contents, 4 * (1 + (n+1) * DMSH_TEX_QUERY_WORDS));
}
static void stand(const treg_t *r, int upload) {
    stand_shape s = {0}; unsigned start = 0, n = 0; MTLTextureType tt = 0;
    int shape = stand_shape_of(&r->t, &s), layers = stand_layers(r, &start, &n, &tt);
    observe(15, shape, layers, start, n);
    observe_bytes(16, &s, sizeof s);
    if (shape && layers) {
        uint64_t sum = 7, lo, hi;
        int ok = stand_span(&r->t, start, s.l0, &lo, &hi);
        observe(17, tt, ok, lo, hi);
        int rc = stand_fill(&r->t, &s, start, n, upload ? (id)g_dev : nil, &sum);
        observe(18, rc, sum, g_stand_sparse_unmapped, tt);
    }
}
static void limit(int base, int n, uint64_t frame, uint64_t want, uint64_t have, uint64_t spent) {
    g_cur_frame = frame; budget = want; allocated = have;
    g_walk_spent = spent; g_walk_req = 345;
    uint64_t z = pool_walk_limit(base, n);
    observe(19, z, g_walk_spent, g_walk_req, g_walk_over);
}
static void patch_ids(int *input, int count, int base, int nn, int samp) {
    int *ids = NULL; size_t nid = 0, idcap = 0;
    ids_begin(5);
#include "patch.inc"
    for (int i = 0; i < count; i++) POOL_ID(input[i]);
#undef POOL_ID
    observe(20, nid, idcap, g_pids[5].cur, g_pids[5].cap);
    if (nid) observe_bytes(21, ids, nid * 4);
    free(ids);
}

static void build(int k, int n, int lead) { plog_build_k(k, n, lead); }
static void spare(int slot, size_t length, uint64_t fence, uint64_t pos, size_t cap) {
    g_pool_spare_cap = cap;
    g_fence = fence;
    id<MTLBuffer> b = [g_dev newBufferWithLength:length options:0];
    pool_table_give(b, slot, pos);
}
static void replay(int k, int n, int lead, uint64_t done, int fail, unsigned header) {
    g_done = done; g_pool_table_fail = fail;
    id<MTLBuffer> b = [g_dev newBufferWithLength:65536 options:0];
    memset(b.contents, header, b.length); *(uint32_t *)b.contents = n;
    id<MTLBuffer> out = pool_patch_take_k(k, b, lead);
    observe(22, tag(out), g_pool_reused, g_pool_made, g_pool_spare_bytes);
    observe(23, g_stat_pool_replayed, g_stat_pool_replay_n, g_npool_spare, g_pool_table_fail);
    observe_bytes(24, g_stat_pool_copied, sizeof g_stat_pool_copied);
    if (out) observe_bytes(25, out.contents, out.length);
    for (int i = 0; i < g_npool_spare; i++) {
        const pool_spare *s = &g_pool_spare[i];
        observe(26, tag(s->buf), s->fence, s->lpos, s->build);
    }
}
const struct {
    __typeof__(&init) init;
    __typeof__(&probe) probe;
    __typeof__(&stamp) stamp;
    __typeof__(&reg_bump) bump;
    __typeof__(&query) query;
    __typeof__(&stand) stand;
    __typeof__(&limit) limit;
    __typeof__(&pool_table_len) length;
    __typeof__(&patch_ids) patch_ids;
    __typeof__(&ids_begin) begin;
    __typeof__(&ids_mark) mark;
    __typeof__(&ids_add) add;
    __typeof__(&ids_keep) keep;
    __typeof__(&build) build;
    __typeof__(&plog_add_lead_k) log;
    __typeof__(&spare) spare;
    __typeof__(&replay) replay;
    void *logs, *marks;
} SIDE = {init, probe, stamp, reg_bump, query, stand, limit, pool_table_len, patch_ids,
          ids_begin, ids_mark, ids_add, ids_keep, build, plog_add_lead_k, spare, replay, g_plog, g_pids};
