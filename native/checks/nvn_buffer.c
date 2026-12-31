// SPDX-License-Identifier: MIT
// Keep the same storage addresses on both passes to compare all pointer
// fields, Metal callbacks, queue ranges and formatted diagnostics verbatim.
#include <assert.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include "nvn_protos.h"
#include "nvn_obj.h"
#include "nvn_mtl.h"

static int g_log;
static _Atomic uint64_t g_unaddr_gen;
static struct trace {
    size_t used;
    unsigned char bytes[16384];
} recording, expected;

static void record(const void *data, size_t size) {
    assert(recording.used + size <= sizeof(recording.bytes));
    memcpy(recording.bytes + recording.used, data, size);
    recording.used += size;
}
#define EVENT(...) do { \
    const uint64_t event[] = { __VA_ARGS__ }; \
    record(event, sizeof(event)); \
} while (0)
#define GET(expr) EVENT((uint64_t)(expr))

void dm_log(const char *fmt, ...) {
    char msg[512];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    assert(n > 0 && n < (int)sizeof(msg));
    record(msg, (size_t)n + 1);
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)

enum { TAKEN, ADDRESSED, TOUCH, ADD_V, ADD_B, DEL_V, DEL_B, FLUSH, WAIT };
static void vpool_taken(const pool_t *p) { EVENT(TAKEN, (uintptr_t)p); }
void mtl_pool_addressed(const void *mem, uint64_t n) { EVENT(ADDRESSED, (uintptr_t)mem, n); }
void mtl_vtouch_add(const void *mem, uint64_t n) { EVENT(TOUCH, (uintptr_t)mem, n); }
void mtl_vbuf_add(const void *buf, const void *pool, const void *mem, uint64_t n) {
    EVENT(ADD_V, (uintptr_t)buf, (uintptr_t)pool, (uintptr_t)mem, n);
}
void mtl_bbuf_add(const void *buf, const void *pool, const void *mem, uint64_t n) {
    EVENT(ADD_B, (uintptr_t)buf, (uintptr_t)pool, (uintptr_t)mem, n);
}
void mtl_vbuf_del(const void *buf) { EVENT(DEL_V, (uintptr_t)buf); }
void mtl_bbuf_del(const void *buf) { EVENT(DEL_B, (uintptr_t)buf); }
void nvn_queue_wait_range(uint64_t lo, uint64_t hi) { EVENT(WAIT, lo, hi); }
static void h_nvnMemoryPoolFlushMappedRange(const NVNmemoryPool *pool, ptrdiff_t off, size_t n) {
    EVENT(FLUSH, (uintptr_t)pool, (uint64_t)off, n);
}

int feo_nvn_logging(void) { return g_log; }
void feo_nvn_vpool_taken(const void *pool) { vpool_taken(pool); }
uint64_t feo_nvn_buffer_generation(void) {
    return atomic_load_explicit(&g_unaddr_gen, memory_order_relaxed);
}
void feo_nvn_buffer_flush(const void *pool, ptrdiff_t off, size_t n) {
    h_nvnMemoryPoolFlushMappedRange(pool, off, n);
}

#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"
#undef NVN
struct api {
#define ENTRY(name) NVNT_##name name;
#include "names.inc"
#undef ENTRY
};
static const struct api ref = {
#define ENTRY(name) .name = ref_##name,
#include "names.inc"
#undef ENTRY
};
static const struct api host = {
#define ENTRY(name) .name = h_##name,
#include "names.inc"
#undef ENTRY
};

static struct {
    uint64_t guard;
    NVNmemoryPoolBuilder pb;
    NVNbufferBuilder bb;
    NVNmemoryPool pool;
    NVNbuffer buf;
    uint64_t end;
} objects;
#define SNAPSHOT() record(&objects, sizeof(objects))

static void exercise(const struct api *api, unsigned round) {
    static uint8_t backing[4096];
    static NVNdevice device;
    static const uint32_t kinds[] = {
        0, NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS, NVN_MEMORY_POOL_FLAGS_VIRTUAL,
        NVN_MEMORY_POOL_FLAGS_PHYSICAL, NVN_MEMORY_POOL_FLAGS_SHADER_CODE,
        NVN_MEMORY_POOL_FLAGS_SHADER_CODE | NVN_MEMORY_POOL_FLAGS_COMPRESSIBLE,
        NVN_MEMORY_POOL_FLAGS_SHADER_CODE | NVN_MEMORY_POOL_FLAGS_VIRTUAL,
        NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS | NVN_MEMORY_POOL_FLAGS_VIRTUAL
    };
    static const size_t sizes[] = {
        0, 1, 127, 4096, MTL_BIG_POOL_MIN - 1, MTL_BIG_POOL_MIN, MTL_BIG_POOL_MIN + 1, SIZE_MAX
    };
    unsigned seed = (round + 1) * 2654435761u;
    size_t capacity = sizes[(round >> 3) & 7];
    size_t size = sizes[(round >> 6) & 7];
    uint32_t flags = kinds[round & 7] | (seed & 0xfffffc00u);
    ptrdiff_t off = (ptrdiff_t)(seed % 1024) - 256;
    uint8_t *mem = round % 17 ? backing + 512 + (seed % 256) : NULL;
    NVNdevice *dev = round % 13 ? &device : NULL;
    NVNmemoryPoolBuilder *pb = &objects.pb;
    NVNbufferBuilder *bb = &objects.bb;
    NVNmemoryPool *pool = &objects.pool;
    NVNbuffer *buf = &objects.buf;
    memset(&objects, (int)(seed >> 24), sizeof(objects));
    recording.used = 0;
    g_log = (seed >> 8) & 1;
    atomic_store(&g_unaddr_gen, round * 2);

    api->nvnMemoryPoolBuilderSetDevice(pb, dev);
    api->nvnBufferBuilderSetDevice(bb, dev);
    SNAPSHOT();
    api->nvnMemoryPoolBuilderSetDefaults(pb);
    api->nvnBufferBuilderSetDefaults(bb);
    SNAPSHOT();
    GET(api->nvnMemoryPoolBuilderGetDevice(pb));
    GET(api->nvnMemoryPoolBuilderGetFlags(pb));
    GET(api->nvnBufferBuilderGetDevice(bb));
    GET(api->nvnBufferBuilderGetMemoryPool(bb));

    api->nvnMemoryPoolBuilderSetFlags(pb, (int)flags);
    api->nvnMemoryPoolBuilderSetStorage(pb, mem, capacity);
    api->nvnBufferBuilderSetStorage(bb, round % 23 ? pool : NULL, off, size);
    SNAPSHOT();
    GET(api->nvnMemoryPoolBuilderGetFlags(pb));
    GET(api->nvnMemoryPoolBuilderGetMemory(pb));
    GET(api->nvnMemoryPoolBuilderGetSize(pb));
    GET(api->nvnBufferBuilderGetMemoryPool(bb));
    GET(api->nvnBufferBuilderGetMemoryOffset(bb));
    GET(api->nvnBufferBuilderGetSize(bb));

    pool_t *p = (pool_t *)pool;
    *p = (pool_t){.magic = MAGIC('P', 'O', 'O', 'L'), .mem = mem, .flags = flags, .size = capacity};
    api->nvnMemoryPoolSetDebugLabel(pool, "test");
    GET(api->nvnMemoryPoolGetFlags(pool));
    GET(api->nvnMemoryPoolGetSize(pool));
    GET(api->nvnMemoryPoolMap(pool));
    api->nvnMemoryPoolInvalidateMappedRange(NULL, off, size);
    api->nvnMemoryPoolInvalidateMappedRange(pool, off, size);
    if (seed & 0x1000) GET(api->nvnMemoryPoolGetBufferAddress(pool));
    SNAPSHOT();

    // Reuse one pool to exercise both initial publication and the cache.
    for (unsigned attempt = 0; attempt < 2; ++attempt) {
        int ok = api->nvnBufferInitialize(buf, bb);
        GET(ok);
        SNAPSHOT();
        api->nvnBufferSetDebugLabel(buf, NULL);
        if (ok) {
            if (attempt) {
                // A guest ring allocator updates the raw offset and size.
                ((buf_t *)buf)->off = off + 99;
                ((buf_t *)buf)->size = seed;
            }
            GET(api->nvnBufferGetAddress(buf));
            GET(api->nvnBufferMap(buf));
            GET(api->nvnBufferGetMemoryPool(buf));
            GET(api->nvnBufferGetMemoryOffset(buf));
            GET(api->nvnBufferGetSize(buf));
            api->nvnBufferFlushMappedRange(buf, -20, size);
            api->nvnBufferInvalidateMappedRange(buf, -20, size);
            api->nvnBufferInvalidateMappedRange(buf, 300, SIZE_MAX);
            api->nvnBufferInvalidateMappedRange(buf, 0, 0);
            // A buffer can outlive its pool.
            if (attempt) ((buf_t *)buf)->pool = NULL;
        }
        api->nvnBufferFinalize(buf);
        SNAPSHOT();
        api->nvnBufferFinalize(buf);
        SNAPSHOT();
    }
    GET(api->nvnMemoryPoolGetBufferAddress(pool));
    GET(api->nvnMemoryPoolGetBufferAddress(pool));
    atomic_fetch_add(&g_unaddr_gen, 1);
    GET(api->nvnMemoryPoolGetBufferAddress(pool));
    SNAPSHOT();
    api->nvnMemoryPoolBuilderSetDefaults(pb);
    api->nvnBufferBuilderSetDefaults(bb);
    SNAPSHOT();
}

// The first virtual address lookup on each thread must publish even if
// another thread just published that same address at the same generation.
// Serialize the two threads so the callback order is deterministic.
static void *lookup(void *arg) {
    NVNT_nvnMemoryPoolGetBufferAddress get = *(NVNT_nvnMemoryPoolGetBufferAddress *)arg;
    GET(get(&objects.pool));
    GET(get(&objects.pool));
    return NULL;
}
static void reuse(NVNT_nvnMemoryPoolGetBufferAddress get) {
    static uint8_t backing[256];
    pool_t *p = (pool_t *)&objects.pool;
    *p = (pool_t){.flags = NVN_MEMORY_POOL_FLAGS_VIRTUAL, .mem = backing, .size = sizeof(backing)};
    atomic_store(&g_unaddr_gen, 8192);
    recording.used = 0;
    lookup(&get);
    pthread_t thread;
    assert(!pthread_create(&thread, NULL, lookup, &get));
    assert(!pthread_join(thread, NULL));
    lookup(&get);
    for (unsigned i = 0; i < 64; ++i) {
        p->mem = backing + i;
        lookup(&get);
    }
}

int main(void) {
    for (unsigned round = 0; round < 1024; ++round) {
        exercise(&ref, round);
        expected = recording;
        exercise(&host, round);
        if (expected.used != recording.used ||
            memcmp(expected.bytes, recording.bytes, expected.used)) {
            fprintf(stderr, "NVN buffer comparison failed in round %u\n", round);
            return 1;
        }
    }
    reuse(ref.nvnMemoryPoolGetBufferAddress);
    expected = recording;
    reuse(host.nvnMemoryPoolGetBufferAddress);
    assert(expected.used == recording.used && !memcmp(expected.bytes, recording.bytes, expected.used));
    puts("31 NVN buffer and memory pool functions matched in 1024 synthetic rounds and across threads");
}
