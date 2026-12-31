// SPDX-License-Identifier: MIT
// Descriptor pools, with Metal calls recorded as a deterministic trace.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdatomic.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_obj.h"

_Static_assert(sizeof(dpool_t) == 24 && offsetof(dpool_t, base) == 20, "descriptor prefix");
_Static_assert(offsetof(samp_builder_t, p) == 8 && offsetof(samp_t, p) == 8, "samplers");
__thread _Atomic int dm_host_work;
static int g_log;
static pthread_mutex_t g_sub_mu = PTHREAD_MUTEX_INITIALIZER;
static int port, round_no, moves;
static size_t cursor, limit;
static uint8_t trace[262144];

static void record(const void *p, size_t n) {
    assert(cursor + n <= sizeof trace);
    if (port) {
        if (cursor + n > limit || memcmp(trace + cursor, p, n)) {
            fprintf(stderr, "Descriptor pool mismatch in round %d at byte %zu\n", round_no, cursor);
            abort();
        }
    } else {
        memcpy(trace + cursor, p, n);
    }
    cursor += n;
}
#define SAVE(...) do { const uint64_t event[] = {__VA_ARGS__}; record(event, sizeof event); } while (0)

void dm_log(const char *format, ...) {
    char line[256];
    va_list ap;
    va_start(ap, format);
    int n = vsnprintf(line, sizeof line, format, ap);
    va_end(ap);
    assert(n >= 0 && (size_t)n < sizeof line);
    record(line, n + 1);
}
int feo_nvn_logging(void) { return g_log; }
void feo_nvn_lock_submit(int enter) {
    if (enter) dm_host_mutex_lock(&g_sub_mu);
    else pthread_mutex_unlock(&g_sub_mu);
}

static int contention, ready, entered;
static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
static void wait_for_change(void) {
    const struct timespec timeout = {10, 0};
    assert(!pthread_cond_timedwait_relative_np(&changed, &gate, &timeout));
}

void feo_nvn_host_work(int delta) {
    dm_host_work += delta;
    if (contention && delta > 0) {
        pthread_mutex_lock(&gate);
        entered = 1;
        pthread_cond_signal(&changed);
        pthread_mutex_unlock(&gate);
    }
}
void mtl_set_tex_pool_n(int n) { SAVE(1, n); }
void mtl_set_samp_pool_n(int n) { SAVE(2, n); }
void mtl_unreg_tex_range(int b, int n) { SAVE(3, b, n); }
void mtl_unreg_samp_range(int b, int n) { SAVE(4, b, n); }
void mtl_reg_samp(int id, const samp_par *s) { SAVE(5, id, (uintptr_t)s); }
void mtl_reg_image(int id, const tex_t *t, const view_t *v) {
    SAVE(6, id, (uintptr_t)t, (uintptr_t)v);
}
void mtl_reg_tex(int id, const tex_t *t, const view_t *v) {
    if (contention && id == 1) {
        pthread_mutex_lock(&gate);
        ready = 1;
        pthread_cond_signal(&changed);
        while (!entered) wait_for_change();
        pthread_mutex_unlock(&gate);
    }
    SAVE(7, id, (uintptr_t)t, (uintptr_t)v);
}
void mtl_tex_pool_move(int from, int to, int n) {
    assert(pthread_mutex_trylock(&g_sub_mu) == EBUSY);
    SAVE(8, from, to, n);
    moves++;
}

#ifndef MIN
#define MIN(a,b) ((a) < (b) ? (a) : (b))
#endif
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static ret ref_##name(__VA_ARGS__)
#define nvn_dpool_base ref_base
#include "reference.inc"
#undef nvn_dpool_base
static void ref_reset(void) {
#include "reset.inc"
}
extern int nvn_dpool_base(const void *, int);
extern void feo_nvn_reset_pools(void);

static _Alignas(8) NVNtexturePool tp[68];
static _Alignas(8) NVNsamplerPool sp[8];
static NVNmemoryPool mem;
static NVNtexture tex;
static NVNtextureView view;
static NVNsampler samp;
static NVNsamplerBuilder builder;
static uint32_t seed;
static uint32_t next(void) { return seed = seed * 1664525u + 1013904223u; }

#define CALL(name, ...) (port ? h_nvn##name(__VA_ARGS__) : ref_nvn##name(__VA_ARGS__))
static void snapshot(const void *pool) {
    for (int kind = 0; kind < 2; ++kind)
        SAVE(port ? nvn_dpool_base(pool, kind) : ref_base(pool, kind));
    if (pool) record(pool, sizeof(NVNtexturePool));
}
static void texture(int i, int n) {
    NVNtexturePool *p = &tp[i];
    memset(p, next(), sizeof *p);
    ptrdiff_t off = (int32_t)next();
    SAVE(CALL(TexturePoolInitialize, p, &mem, off, n));
    CALL(TexturePoolSetDebugLabel, p, "tex");
    SAVE((uintptr_t)CALL(TexturePoolGetMemoryPool, p));
    SAVE(CALL(TexturePoolGetMemoryOffset, p));
    SAVE(CALL(TexturePoolGetSize, p));
    snapshot(p);
}
static void sampler(int i, int n) {
    NVNsamplerPool *p = &sp[i];
    memset(p, next(), sizeof *p);
    ptrdiff_t off = (int32_t)next();
    SAVE(CALL(SamplerPoolInitialize, p, &mem, off, n));
    CALL(SamplerPoolSetDebugLabel, p, "samp");
    SAVE((uintptr_t)CALL(SamplerPoolGetMemoryPool, p));
    SAVE(CALL(SamplerPoolGetMemoryOffset, p));
    SAVE(CALL(SamplerPoolGetSize, p));
    snapshot(p);
}
static void exercise(void) {
    seed = 0x1a98c3u + (uint32_t)round_no;
    cursor = 0;
    g_log = round_no & 1;
    memset(tp, 0, sizeof tp);
    memset(sp, 0, sizeof sp);
    snapshot(NULL);
    CALL(TexturePoolRegisterTexture, NULL, -1, &tex, NULL);
    CALL(SamplerPoolRegisterSampler, NULL, -1, &samp);

    // Force a range move by growing behind an adjacent live range.
    texture(0, DPOOL_IDS);
    texture(1, 256 + next() % 4096);
    CALL(TexturePoolRegisterTexture, &tp[0], 4095, &tex, NULL);
    CALL(TexturePoolRegisterImage, &tp[0], 4096 + next() % 4096, &tex, &view);
    snapshot(&tp[0]);
    CALL(TexturePoolRegisterImage, &tp[0], DPOOL_IDS - 1, &tex, &view);
    CALL(TexturePoolFinalize, &tp[1]);
    CALL(TexturePoolFinalize, &tp[0]);

    // Use every part slot and exercise refusal, retirement and reuse.
    if (round_no % 16 == 0) {
        for (int i = 0; i < 68; ++i) texture(i, DPOOL_IDS);
        for (int i = 0; i < 68; ++i) {
            CALL(TexturePoolRegisterTexture, &tp[i], next() % 16384, &tex, NULL);
            CALL(TexturePoolFinalize, &tp[i]);
        }
    }
    static const int sizes[] = {INT_MIN,-1,0,1,255,256,257,4095,4096,4097,
        65536,524288,DPOOL_IDS-4097,DPOOL_IDS-1,DPOOL_IDS,DPOOL_IDS+1,INT_MAX};
    for (int i = 0; i < 240; ++i) {
        int ix = (int)(next() >> 29);
        int n = sizes[next() % (sizeof sizes / sizeof *sizes)];
        int id = next() % 524288;
        switch ((next() >> 8) % 8) {
            case 0:
                CALL(TexturePoolFinalize, &tp[ix]);
                snapshot(&tp[ix]);
                texture(ix, n);
                break;
            case 1:
                CALL(SamplerPoolFinalize, &sp[ix]);
                snapshot(&sp[ix]);
                sampler(ix, n);
                break;
            case 2: CALL(SamplerPoolRegisterSampler, &sp[ix], id, &samp); break;
            case 3: CALL(SamplerPoolRegisterSamplerBuilder, &sp[ix], n, &builder); break;
            case 4: CALL(TexturePoolRegisterTexture, &tp[ix], n, &tex, NULL); break;
            case 5: CALL(TexturePoolRegisterImage, &tp[ix], id, &tex, &view); break;
            case 6: CALL(TexturePoolFinalize, &tp[ix]); break;
            case 7: CALL(SamplerPoolFinalize, &sp[ix]); break;
        }
        snapshot(&tp[ix]);
        snapshot(&sp[ix]);
    }
    // Teardown may run while pools are still live.
    if (port) feo_nvn_reset_pools(); else ref_reset();
    for (int i = 0; i < 8; ++i) snapshot(&tp[i]);
    if (port) assert(limit == cursor); else limit = cursor;
}

static void *hold_registration(void *unused) {
    (void)unused;
    h_nvnTexturePoolRegisterTexture(&tp[0], 1, &tex, NULL);
    return NULL;
}

static void contention_test(void) {
    port = 0;
    cursor = 0;
    contention = 1;
    assert(h_nvnTexturePoolInitialize(&tp[0], &mem, 0, DPOOL_IDS));
    pthread_t writer;
    assert(!pthread_create(&writer, NULL, hold_registration, NULL));
    pthread_mutex_lock(&gate);
    while (!ready) wait_for_change();
    pthread_mutex_unlock(&gate);
    dm_host_work = 3;
    h_nvnTexturePoolRegisterTexture(&tp[0], 2, &tex, NULL);
    assert(!pthread_join(writer, NULL));
    assert(entered && dm_host_work == 3);
    h_nvnTexturePoolFinalize(&tp[0]);
    feo_nvn_reset_pools();
}

int main(void) {
    for (round_no = 0; round_no < 512; ++round_no) {
        port = 0; exercise();
        port = 1; exercise();
    }
    assert(moves >= 1024);
    contention_test();
    puts("NVN descriptor pools matched in 512 allocation and registration rounds, plus a contended lock");
    return 0;
}
