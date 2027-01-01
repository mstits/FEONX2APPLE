// SPDX-License-Identifier: MIT
// Compare host callback order, byte layouts and ownership transitions.
#include <assert.h>
#include <stdarg.h>
#include <sys/mman.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#define nvn_tex_layout ref_layout
#define nvn_tex_data_size ref_data_size
#define nvn_tex_level_offset ref_level_offset
#define nvn_tex_level_gobs ref_level_gobs
#define nvn_tex_level_tiles ref_level_tiles
#define nvn_tex_sparse_tiles ref_sparse_tiles
#define nvn_tex_storage_class ref_storage_class
#define nvn_tbuf_rows ref_tbuf_rows
#define g_nvn_fmt_lut ref_fmt_lut
#include "nvn_obj.h"
#include "nvn_tex.c"
#include "nvn_mtl.h"

static int g_log, port;
static unsigned trial;
static size_t cursor, limit;
static uint64_t serial;
static uint8_t trace[8192], package[262144];
static _Alignas(16384) uint8_t pages[sizeof package + 16384];
static pool_t pool;
static tex_t texture;
static NVNcopyRegion region;
static uint8_t out[256];

static void record(const void *data, size_t n) {
    assert(cursor + n <= sizeof trace);
    if (!port) memcpy(trace + cursor, data, n);
    else if (cursor + n > limit || memcmp(trace + cursor, data, n)) {
        fprintf(stderr, "NVN resource trial %u: mismatch at byte %zu\n", trial, cursor);
        abort();
    }
    cursor += n;
}
#define EVENT(...) do { const uint64_t e_[] = {__VA_ARGS__}; record(e_,sizeof e_); } while(0)
void dm_log(const char *fmt, ...) {
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    int len = vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    assert(len > 0 && (size_t)len < sizeof line);
    record(line, len + 1);
}
int feo_nvn_logging(void) { return g_log; }
void feo_nvn_backtrace(void) { EVENT(1); }
void dm_backtrace(uint64_t fp) { (void)fp; feo_nvn_backtrace(); }
int dm_sdk_ounce(void) { return (trial >> 2) & 1; }
uint64_t nvn_new_serial(void) { return ++serial; }
void dm_device_share(const void *mem, uint64_t n, int share) { EVENT(2,(uintptr_t)mem,n,share); }
void mtl_pool_add_flags(const void *mem, uint64_t n, uint32_t f) {
    assert(mem == pool.mem);
    EVENT(3,n,f);
}
void mtl_pool_del(const void *mem) { assert(mem == pool.mem); EVENT(4); }
void nvn_dirty_add_range(const void *mem, size_t n) { assert(mem == pool.mem); EVENT(5,n); }
void nvn_dirty_remove_range(const void *mem) { assert(mem == pool.mem); EVENT(6); }
void mtl_sp_phys_gone(const void *mem, uint64_t n) { assert(mem == pool.mem); EVENT(7,n); }
void mtl_alias_drop_pool(const void *p) { assert(p == &pool && !pool.magic); EVENT(8); }
void mtl_vbuf_drop_pool(const void *p) { assert(p == &pool); EVENT(9); }
void mtl_bbuf_drop_pool(const void *p) { assert(p == &pool); EVENT(10); }
void mtl_vtex_drop_pool(const void *p) { assert(p == &pool); EVENT(11); }
void mtl_finish(void) { EVENT(12); }
void mtl_tex_init(const tex_t *t) { assert(t == &texture); EVENT(13,t->serial); }
int mtl_tex_init_gl(tex_t *t, uint32_t gl) { EVENT(14,t->serial,gl); return gl & 1; }
int mtl_tex_release(tex_t *t) { EVENT(15,t->serial,t->magic); return trial & 1; }
void mtl_tex_cpu_written(const tex_t *t) { EVENT(16,t->serial); }
void mtl_tex_storage_cpu_written(const tex_t *t) { EVENT(17,t->serial); }
void mtl_read_texels(const tex_t *t, unsigned level, unsigned layer, const NVNcopyRegion *r,
                     uint8_t *dst, size_t row, size_t img) {
    assert(r == &region && dst == out);
    EVENT(18,t->serial,level,layer,row,img);
}
static uint8_t *vpool_reserve(pool_t *p) {
    assert(p == &pool);
    EVENT(19,p->size);
    if (trial & 16) return NULL;
    p->vp = (void *)pages;
    return pages;
}
static void vpool_release(pool_t *p) { assert(p == &pool); EVENT(20); p->vp = NULL; }
static void vpool_taken(const pool_t *p) { assert(p == &pool); EVENT(21); }
static void vshadow_drop_phys(const uint8_t *p, uint64_t n) { assert(p == pool.mem); EVENT(22,n); }
static void fl_add(const uint8_t *p, uint64_t n) { EVENT(23,p - pool.mem,n); }
static void fl_drop(const uint8_t *p, uint64_t n) { assert(p == pool.mem); EVENT(24,n); }
static void ft_drop_pool(const void *p) { assert(p == &pool); EVENT(25,pool.magic); }
static void ft_flush(const uint8_t *p, uint64_t n) { EVENT(26,p - pool.mem,n); }
static void ft_add(const tex_t *t) { EVENT(27,t->serial); }
static void ft_del(uint64_t s) { EVENT(28,s); }
void *feo_nvn_vpool_reserve(void *p) { return vpool_reserve(p); }
void feo_nvn_vpool_release(void *p) { vpool_release(p); }
void feo_nvn_vpool_taken(const void *p) { vpool_taken(p); }
void feo_nvn_vshadow_drop_phys(const uint8_t *p, uint64_t n) { vshadow_drop_phys(p,n); }
void feo_nvn_fl_add(const uint8_t *p, uint64_t n) { fl_add(p,n); }
void feo_nvn_fl_drop(const uint8_t *p, uint64_t n) { fl_drop(p,n); }
void feo_nvn_ft_drop_pool(const void *p) { ft_drop_pool(p); }
void feo_nvn_ft_flush(const uint8_t *p, uint64_t n) { ft_flush(p,n); }
void feo_nvn_ft_add(const void *t) { ft_add(t); }
void feo_nvn_ft_del(uint64_t s) { ft_del(s); }
extern void feo_nvn_reset_resources(void);
#define NVN(name,ret,...) extern ret h_##name(__VA_ARGS__); static ret ref_##name(__VA_ARGS__)
#include "reference.inc"
#define RUN(name,...) (port ? h_nvn##name(__VA_ARGS__) : ref_nvn##name(__VA_ARGS__))

static void visit(void) {
    serial = trial * 7;
    cursor = 0;
    uint32_t flags[] = {0x22,0x101,0x200,0,0x40,0x200,0x101,0x80};
    unsigned sel = trial % 8;
    memset(&pool,0xab,sizeof pool);
    memset(pages,trial,sizeof pages);
    pool_builder_t b = {.flags=flags[sel], .size=sel == 4 ? MTL_BIG_POOL_MIN : 8192 + trial * 5,
                        .mem=sel == 2 || sel == 3 ? NULL : pages + (sel == 1 ? 4096 : 0)};
    NVNmemoryPool *p = (void *)&pool;
    g_log = (trial & 32) && sel != 1;
    EVENT(RUN(MemoryPoolInitialize,p,(void *)&b));
    if (sel == 1) {
        assert(!((uintptr_t)pool.mem & (getpagesize() - 1)));
        assert(!memcmp(pool.mem,b.mem,b.size));
    }
    pool_t snapshot = pool;
    if (sel == 1) snapshot.mem = NULL;
    record(&snapshot,sizeof snapshot);
    RUN(MemoryPoolFlushMappedRange,p,trial,400+trial);
    RUN(MemoryPoolFinalize,p);
    if (sel == 1) assert(pool.mem == b.mem);
    record(&pool,sizeof pool);

    pool = (pool_t){.mem=pages, .flags=trial % 7 ? 0 : 0x200, .size=sizeof package};
    dev_t_ dev = {.flags=trial & 8 ? 0x10000 : 0};
    int formats[] = {0x25,0x3d,0x42,0x68,0x70,0x18,0x12,0x02};
    int usage[] = {0,0x10,0x40,0x20,0x4};
    tex_builder_t builder = {.dev=trial % 9 ? (void *)&dev : NULL, .pool=trial % 17 ? &pool : NULL,
        .d={.width=trial % 5 ? trial % 37 + 1 : 4, .height=trial % 5 ? trial % 41 + 1 : 4,
            .depth=1,.levels=trial % 3 + 1,.target=1,.format=formats[sel],.flags=usage[trial % 5]},
        .off=trial,.has_layout=trial & 1,.set_swz=trial & 1,.stencil=trial >> 1 & 1,.swz=trial*13};
    memset(builder.layout,trial,sizeof builder.layout);
    nvn_texlayout layout;
    ref_layout(&builder.d,&layout);
    if (trial % 5 == 3 && trial % 2) pool.size = trial + ref_level_offset(&builder.d,builder.d.levels);
    else if (trial % 5 == 4) pool.size = trial + ref_data_size(&layout);
    if (trial % 3 && ref_data_size(&layout) <= sizeof package && ref_data_size(&layout) + trial <= pool.size)
        builder.pkg_data = package;
    NVNtexture *t = (void *)&texture;
    memset(t,0xab,sizeof texture);
    EVENT(RUN(TextureInitialize,t,(void *)&builder));
    record(&texture,sizeof texture);
    if (builder.pkg_data && texture.mem) {
        size_t n = ref_data_size(&texture.L);
        assert(!memcmp(texture.mem,package,n) && texture.mem[n] == (uint8_t)trial);
    }
    view_t v = {.set_levels=trial & 1,.set_layers=trial >> 1 & 1,.base_level=trial,.min_layer=trial*17};
    NVNtextureView *view = trial % 7 ? (void *)&v : NULL;
    region = (NVNcopyRegion){0,0,0,trial % 15 + 1,trial % 17 + 1,1};
    RUN(TextureReadTexels,t,view,&region,out);
    RUN(TextureReadTexelsStrided,t,view,&region,out,trial & 1 ? 0 : trial & 2 ? -64 : 128,trial % 3 ? 256 : 0);
    RUN(TextureInvalidateTexels,t,view,&region);
    RUN(TextureFlushTexels,t,view,&region);
    builder.gl_name = trial + 1;
    EVENT(RUN(TextureInitialize,t,(void *)&builder));
    record(&texture,sizeof texture);
    RUN(TextureFinalize,t);
    record(&texture,sizeof texture);
}
int main(void) {
    for (unsigned i=0; i<sizeof package; ++i) package[i] = (uint8_t)(i*19u+17u);
    for (trial=0; trial<512; ++trial) {
        port=0; visit(); limit=cursor;
        port=1; visit(); assert(cursor == limit);
    }
    // Invalid offsets are never sent to the C reference, which would
    // write out of bounds. Check that Rust refuses them without touching
    // backing storage or notifying the backend.
    for (trial=0; trial<256; ++trial) {
        memset(pages,0xa5,sizeof pages);
        pool = (pool_t){.mem=pages,.size=64 + trial};
        tex_builder_t b = {.d={.width=64,.height=64,.depth=1,.levels=1,.target=1,.format=0x25},
            .pool=&pool, .pkg_data=package, .off=trial % 3 == 0 ? -1 : trial % 3 == 1 ? (int64_t)pool.size + 1 : 0};
        size_t before = cursor;
        assert(!h_nvnTextureInitialize((void *)&texture,(void *)&b));
        assert(!texture.magic && !texture.serial && cursor == before);
        for (size_t i=0; i<pool.size; ++i) assert(pages[i] == 0xa5);
    }
    assert(!g_nreback);
    free(g_reback);
    feo_nvn_reset_resources();
    puts("NVN resource lifecycles matched 512 synthetic pool and texture trials");
}
