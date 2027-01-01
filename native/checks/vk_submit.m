// SPDX-License-Identifier: MIT
// Substitute only the Metal object boundary, GPU encoding and device state.
// Command processing, submission and completion run the pinned or installed code.
#import <Foundation/Foundation.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>

#define VK(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define VKB VK
#define VK_RUST(name, ret, ...)       \
    extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name
#define VKB_RUST VK_RUST
#define RED1(...)                     \
    do {                              \
        fprintf(stdout, __VA_ARGS__); \
        fputc('\n', stdout);          \
    } while (0)
#define umax(a, b) ((a) > (b) ? (a) : (b))
// Keep runtime names distinct from protocols loaded by Foundation.
#define MTLBuffer TestSubmitBuffer
#define MTLCommandBuffer TestSubmitCommandBuffer
#define MTLCounterSampleBuffer TestSubmitCounter
#define MTLCounterSampleBufferDescriptor TestSubmitDescriptor
enum { MTLResourceStorageModeShared, MTLStorageModeShared };
typedef struct {
    uint64_t timestamp;
} MTLCounterResultTimestamp;
#define MTLCounterErrorValue UINT64_MAX
@protocol MTLBuffer
@property(nonatomic) NSUInteger length;
@property(nonatomic) void *contents;
@end
@protocol MTLCommandBuffer
@property(nonatomic) uint32_t serial;
@end
@protocol MTLCounterSampleBuffer
@end
@interface MTLCounterSampleBufferDescriptor : NSObject
@property(nonatomic, strong) id counterSet;
@property(nonatomic) NSUInteger storageMode;
@property(nonatomic) NSUInteger sampleCount;
@end
@implementation MTLCounterSampleBufferDescriptor
@end

@interface Buffer : NSObject <MTLBuffer>
@end
@implementation Buffer
@synthesize length, contents;
@end
@interface Commands : NSObject <MTLCommandBuffer>
@end
@implementation Commands
@synthesize serial;
@end
@interface Counter : NSObject <MTLCounterSampleBuffer>
@end
@implementation Counter
@end

struct VkDeviceMemory_T {
    __strong id<MTLBuffer> buf;
};
typedef struct push_set push_set;
#include "records.inc"

typedef struct {
    id<MTLCommandBuffer> cb;
    subq_t *sq;
} rs_t;

static uint64_t g_ev_val;
static _Atomic uint64_t g_done, g_n_copy, g_n_submit;
static pthread_mutex_t g_qmu = PTHREAD_MUTEX_INITIALIZER;
static unsigned phase, serial, maps, replayed, commits;
static bool g_ts_ok, fail_counter;
static id g_ts_set;
static uint64_t visibility[8192];
static struct VkCommandBuffer_T primaries[4];
static void number(uint64_t value) {
    assert(fwrite(&value, sizeof value, 1, stdout) == 1);
}
static void locked(void) {
    assert(phase == 2 && pthread_mutex_trylock(&g_qmu) == EBUSY);
}
@interface Device : NSObject
@end
@implementation Device
- (id<MTLCommandBuffer>)commandBuffer {
    locked();
    Commands *cb = [Commands new];
    cb.serial = ++serial;
    return cb;
}
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)len options:(NSUInteger)options {
    locked();
    assert(options == MTLResourceStorageModeShared && len <= sizeof visibility);
    memset(visibility, 0x5a, len);
    Buffer *result = [Buffer new];
    result.contents = visibility;
    result.length = len;
    return result;
}
- (id<MTLCounterSampleBuffer>)newCounterSampleBufferWithDescriptor:(MTLCounterSampleBufferDescriptor *)desc
                                                             error:(NSError **)error {
    locked();
    assert(desc.storageMode == MTLStorageModeShared && desc.counterSet == g_ts_set && error);
    number(desc.sampleCount);
    return fail_counter ? nil : [Counter new];
}
@end
static Device *g_dev, *g_q;
static void *zalloc(size_t n) {
    void *p = calloc(1, n);
    assert(p);
    return p;
}
static id<MTLBuffer> mem_buf(VkDeviceMemory m) {
    locked();
    ++maps;
    return m->buf;
}
static void dm_gfx_enter(void) {
    assert(phase == 0);
    phase = 1;
}
static void conv_sync(void) {
    assert(phase == 1);
    phase = 2;
}
static void dm_gfx_leave(void) {
    assert(phase == 2 && !pthread_mutex_trylock(&g_qmu));
    pthread_mutex_unlock(&g_qmu);
    phase = 0;
}
static void replay(rs_t *state, VkCommandBuffer c) {
    locked();
    ++replayed;
    assert(state->sq->v == g_ev_val + 1);
    number((uint64_t)(c - primaries));
    number(state->cb.serial);
    // A split submission may leave replay holding a different encoder.
    if (replayed % 3 == 0)
        state->cb = [g_q commandBuffer];
}
static uint64_t submit_segment(id<MTLCommandBuffer> cb, subq_t *sq, VkFence fence, int last) {
    locked();
    assert(last && sq->v == g_ev_val + 1);
    ++commits;
    number(cb.serial);
    number(sq->cap);
    number(sq->ts_cap);
    for (size_t i = 0; i < sq->cap; i++)
        assert(!visibility[i]);
    assert(!!sq->vis == !!sq->cap && !!sq->ts_buf == !!sq->ts_cap);
    sq->vis = nil;
    sq->ts_buf = nil;
    free(sq);
    ++g_ev_val;
    if (fence)
        atomic_store(&fence->val, g_ev_val);
    return g_ev_val;
}
#include "queue.inc"

static void complete(subq_t *q, const uint64_t *visibility, const MTLCounterResultTimestamp *tsr, size_t tsn,
                     uint32_t ts_from, uint64_t at) {
#include "complete.inc"
}

static uint32_t seed = 0x85ab176du;
static uint32_t random_word(void) {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    return seed;
}

static void completion(unsigned trial) {
    _Atomic uint64_t results[16];
    struct VkQueryPool_T pool = {.n = 16, .val = results};
    uint64_t samples[32];
    MTLCounterResultTimestamp ts[32];
    uint32_t first = random_word() % 7;
    for (unsigned i = 0; i < 32; ++i) {
        samples[i] = i % 5 ? random_word() : UINT64_MAX;
        ts[i].timestamp = i % 7 == 0 ? MTLCounterErrorValue : i % 5 == 0 ? 0 : random_word();
        if (i < 16)
            atomic_init(&results[i], random_word());
    }
    query_write writes[64];
    for (unsigned i = 0; i < 64; ++i) {
        uint32_t index = random_word() % 16;
        uint32_t slot = random_word() % 32;
        writes[i] = (query_write){&pool, index, slot, random_word() % 4};
    }
    subq_t q = {.writes = writes, .nwrites = trial % 65};
    complete(&q, samples, trial % 5 ? ts : NULL, trial % 33, first, UINT64_C(0x100000000) + trial);
    for (unsigned i = 0; i < 16; ++i)
        number(atomic_load(&results[i]));
}

enum { BYTES = 2048, LIMIT = 1024 * 1024 };
static uint32_t storage[(LIMIT + 64) / 4];
static uint64_t arena[4][1024];
static struct VkFence_T fence;
static void *emit(unsigned i, unsigned op, size_t size) {
    VkCommandBuffer cb = &primaries[i];
    size_t n = (sizeof(chdr) + size + 7) & ~(size_t)7;
    assert(cb->n + n <= sizeof arena[i]);
    chdr *h = (chdr *)(cb->buf + cb->n);
    h->op = op;
    h->size = (uint32_t)n;
    cb->n += n;
    return h + 1;
}
static void secondary(unsigned parent, unsigned child) {
    c_exec *c = emit(parent, C_EXEC, sizeof(c_exec) + 2 * sizeof(VkCommandBuffer));
    c->n = 2;
    c->cb[0] = NULL;
    c->cb[1] = &primaries[child];
}
static void update(unsigned i, VkBuffer dst, uint64_t offset, uint32_t size) {
    c_update *c = emit(i, C_UPDATE, sizeof(c_update) + size);
    c->dst = dst;
    c->off = offset;
    c->size = size;
    for (uint32_t j = 0; j < size; ++j)
        c->data[j] = (uint8_t)random_word();
}
static void fill(unsigned i, VkBuffer dst, uint64_t off, uint64_t size, uint32_t data) {
    *(c_fill *)emit(i, C_FILL, sizeof(c_fill)) = (c_fill){dst, off, size, data};
}
static void copy(unsigned i, VkBuffer src, VkBuffer dst, uint32_t count) {
    c_copyb *c = emit(i, C_COPYB, sizeof(c_copyb) + count * sizeof(VkBufferCopy));
    c->src = src;
    c->dst = dst;
    c->n = count;
    for (unsigned j = 0; j < count; ++j) {
        uint64_t off = random_word() % 700;
        c->r[j] = (VkBufferCopy){off, off + j % 17, random_word() % 129};
    }
}

static void submit(unsigned trial, unsigned n, bool busy, size_t bytes) {
    // Exercise both sides of Submit2's old 16-batch / 32-command thresholds.
    VkSubmitInfo batches[24] = {0};
    VkSubmitInfo2 extended[24] = {0};
    VkCommandBuffer commands[24][4] = {0};
    VkCommandBufferSubmitInfo infos[24][4] = {0};
    for (unsigned i = 0; i < n; ++i) {
        unsigned count = i ? (i + trial) % 5 : 1;
        for (unsigned j = 0; j < count; ++j) {
            unsigned id = i ? (j + trial + i) % 4 : 0;
            commands[i][j] = &primaries[id];
            infos[i][j] =
                (VkCommandBufferSubmitInfo){.commandBuffer = &primaries[id], .deviceMask = random_word()};
        }
        batches[i] = (VkSubmitInfo){.commandBufferCount = count, .pCommandBuffers = count ? commands[i] : NULL};
        extended[i] =
            (VkSubmitInfo2){.commandBufferInfoCount = count, .pCommandBufferInfos = count ? infos[i] : NULL};
    }
    for (unsigned api = 0; api < 2; ++api) {
        @autoreleasepool {
            g_ev_val = UINT64_C(0x100000000) + trial;
            g_done = g_ev_val - busy;
            g_n_copy = trial;
            g_n_submit = trial * 2;
            maps = replayed = serial = commits = 0;
            fence.val = UINT64_MAX;
            VkFence f = trial % 5 ? &fence : NULL;
            VkResult result = api ? h_vkQueueSubmit2(NULL, n, n ? extended : NULL, f)
                                  : h_vkQueueSubmit(NULL, n, n ? batches : NULL, f);
            assert(result == VK_SUCCESS && !phase && g_n_submit == trial * 2 + 1);
            number(g_ev_val);
            number(g_n_copy);
            number(fence.val);
            number(maps);
            number(commits);
            number(replayed);
            assert(fwrite(storage, 1, bytes, stdout) == bytes);
        }
    }
}

static void reset(void) {
    for (unsigned i = 0; i < 4; ++i) {
        primaries[i].buf = (uint8_t *)arena[i];
        primaries[i].n = 0;
    }
}
static void run(unsigned trial) {
    g_ts_ok = trial % 7 != 0;
    fail_counter = trial % 11 == 0;
    Buffer *buffer = [Buffer new];
    buffer.length = BYTES;
    buffer.contents = storage;
    for (unsigned i = 0; i < BYTES / 4; ++i)
        storage[i] = random_word();
    struct VkDeviceMemory_T memory = {.buf = buffer};
    struct VkBuffer_T src = {.mem = &memory, .size = 1024, .off = 4 * (random_word() % 100)};
    struct VkBuffer_T dst = {.mem = &memory, .size = 1024 + (trial % 4), .off = 4 * (random_word() % 100)};
    reset();
    submit(trial, 0, trial % 2, 0);
    emit(0, C_BARRIER, 0);
    secondary(0, 1);
    secondary(1, 2);
    submit(trial, 1, true, 0);

    // Whole-size fill, overlapping copies and inline updates in secondaries.
    fill(2, &dst, 4 * (trial % 5), VK_WHOLE_SIZE, trial % 2 ? 0xabacad01u : 0x83838383u);
    copy(1, &src, &dst, trial % 17);
    update(1, &dst, trial % 40, random_word() % 449);
    copy(0, &dst, &dst, 8);
    fill(0, &src, 0, 0, 0);
    update(0, &src, 1024, 0);
    submit(trial, 1, false, BYTES);
    submit(trial, 1, true, BYTES);
    submit(trial, 17 + trial % 8, false, BYTES);
    secondary(2, 3);
    submit(trial, 1, false, BYTES);

    // A final unsupported or out-of-bounds command must leave the whole
    // batch untouched, including the valid update at its start.
    reset();
    update(0, &src, trial % 16, 128);
    switch (trial % 12) {
    case 0:
        copy(0, NULL, &dst, 1);
        break;
    case 1:
        dst.mem = NULL;
        fill(0, &dst, 0, 16, 0);
        break;
    case 2:
        fill(0, &dst, 1, 4, random_word());
        break;
    case 3:
        fill(0, &dst, 0, 7, random_word());
        break;
    case 4:
        fill(0, &dst, 1028, VK_WHOLE_SIZE, 0);
        break;
    case 5:
        dst.off = UINT64_MAX - 3;
        fill(0, &dst, 8, 4, 0);
        break;
    case 6:
        update(0, &dst, BYTES, 40);
        break;
    case 7:
        update(0, &dst, UINT64_MAX - 3, 4);
        break;
    case 8:
        buffer.contents = NULL;
        break;
    case 9:
        memory.buf = nil;
        break;
    case 10:
        copy(0, &src, &dst, 1);
        dst.off = BYTES;
        break;
    case 11:
        emit(0, C_DRAW, 0);
        break;
    }
    submit(trial, 1, false, BYTES);
    memory.buf = nil;

    // Every opcode, queries crossing secondary boundaries, partial
    // timestamps, empty groups, and a simulated counter allocation failure.
    reset();
    emit(0, C_QBEGIN, 0);
    secondary(0, 1);
    secondary(1, 2);
    emit(2, C_QTS, 0);
    emit(2, C_QEND, 0);
    emit(1, C_QBEGIN, 0);
    emit(0, C_QEND, 0);
    for (unsigned i = 0; i < 4; ++i) {
        emit(i, C_QBEGIN, 0);
        for (unsigned j = 0; j < 37; ++j) {
            unsigned op = (trial + j + i) % 37 + 1;
            if (op == C_EXEC)
                secondary(i, (i + 1) % 4);
            else
                emit(i, op, 0);
        }
        emit(i, C_QEND, 0);
    }
    submit(trial, 1 + trial % 24, false, 0);
    completion(trial);

    fence.val = UINT64_MAX;
    number(h_vkQueueBindSparse(NULL, trial % 3, NULL, trial % 5 ? &fence : NULL));
    number(fence.val);
}
int main(void) {
    @autoreleasepool {
        g_dev = g_q = [Device new];
        g_ts_set = [NSObject new];
        for (unsigned trial = 0; trial < 256; ++trial) {
            @autoreleasepool {
                run(trial);
            }
        }
        Buffer *buffer = [Buffer new];
        buffer.length = sizeof storage;
        buffer.contents = storage;
        struct VkDeviceMemory_T memory = {.buf = buffer};
        struct VkBuffer_T b = {.mem = &memory, .size = sizeof storage};
        for (unsigned extra = 0; extra <= 8; extra += 4) {
            reset();
            fill(0, &b, 0, LIMIT - 4, random_word());
            update(0, &b, LIMIT - 4, extra);
            submit(extra + 1, 1, false, sizeof storage);
        }
        memory.buf = nil;
    }
    return 0;
}
