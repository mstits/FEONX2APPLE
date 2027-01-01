// Fake Metal objects back both the pinned and the installed Vulkan entry
// points. Record allocation and texture parameters at the actual ARC calls.
#import <Metal/Metal.h>
#include <assert.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>

typedef struct {
    NSUInteger buffers, descriptors, textures, maps, allocations;
    NSUInteger lengths[8], width, pixel, offset, row;
    uint64_t bytes;
    char messages[2048];
} Trace;
static Trace trace;
static unsigned fail_buffer, fail_texture;

@interface TestDescriptor : NSObject
+ (instancetype)textureBufferDescriptorWithPixelFormat:(MTLPixelFormat)pixel width:(NSUInteger)width
                                      resourceOptions:(MTLResourceOptions)options usage:(MTLTextureUsage)usage;
@end
@implementation TestDescriptor
+ (instancetype)textureBufferDescriptorWithPixelFormat:(MTLPixelFormat)pixel width:(NSUInteger)width
                                      resourceOptions:(MTLResourceOptions)options usage:(MTLTextureUsage)usage {
    assert(options == MTLResourceStorageModeShared && usage == MTLTextureUsageShaderRead);
    ++trace.descriptors;
    trace.width = width;
    trace.pixel = pixel;
    return [self new];
}
@end

@protocol TestStorage <NSObject>
- (void *)contents NS_RETURNS_INNER_POINTER;
- (id<MTLTexture>)newTextureWithDescriptor:(TestDescriptor *)td offset:(NSUInteger)offset bytesPerRow:(NSUInteger)row;
@end
@interface TestTexture : NSObject
@property(nonatomic, strong) id<TestStorage> owner;
@end
@implementation TestTexture
@end

@interface TestBuffer : NSObject <TestStorage> {
@public
    uint8_t *storage;
}
@end
@implementation TestBuffer
- (void *)contents { ++trace.maps; return storage; }
- (id<MTLTexture>)newTextureWithDescriptor:(TestDescriptor *)td offset:(NSUInteger)offset bytesPerRow:(NSUInteger)row {
    assert(td);
    trace.offset = offset;
    trace.row = row;
    if (++trace.textures == fail_texture) return nil;
    TestTexture *tex = [TestTexture new];
    tex.owner = self;
    return (id)tex;
}
- (void)dealloc { free(storage); }
@end

@interface TestDevice : NSObject
- (id<TestStorage>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)options;
@end
@implementation TestDevice
- (id<TestStorage>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)options {
    assert(options == MTLResourceStorageModeShared && n && n <= 8192);
    assert(trace.buffers < sizeof trace.lengths / sizeof trace.lengths[0]);
    trace.lengths[trace.buffers++] = n;
    if (trace.buffers == fail_buffer) return nil;
    TestBuffer *b = [TestBuffer new];
    b->storage = calloc(1, n);
    assert(b->storage);
    return b;
}
@end

#define MTLBuffer TestStorage
#define MTLTextureDescriptor TestDescriptor
#define die(...) abort()
#include "formats.inc"
#include "types.inc"
#include "registry.inc"
static TestDevice *g_dev;
static pthread_mutex_t g_mem_mu = PTHREAD_MUTEX_INITIALIZER;
static _Atomic uint64_t g_mem_bytes;
static int g_log;

void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    if (!strcmp(format, "[dm] [vk] AllocateMemory %p %llu bytes type %u")) {
        VkDeviceMemory m = va_arg(args, void *);
        unsigned long long bytes = va_arg(args, unsigned long long);
        unsigned kind = va_arg(args, unsigned);
        assert(m && CFDictionaryContainsKey(g_vk_live, m) && m->size == bytes && m->type == kind);
        ++trace.allocations;
    } else {
        size_t at = strlen(trace.messages), space = sizeof trace.messages - at;
        int n = vsnprintf(trace.messages + at, space, format, args);
        assert(n > 0 && (size_t)n < space);
    }
    va_end(args);
}

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define OLOG(...) do { if (g_log) LOG("[vk] " __VA_ARGS__); } while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; LOG("[vk] [RED] " __VA_ARGS__); } } while (0)
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VKB VK
#define h_vkGetBufferMemoryRequirements ref_vkGetBufferMemoryRequirements
#define h_vkBindBufferMemory ref_vkBindBufferMemory
#define mem_buf ref_mem_buf
#define bview_tex ref_bview_tex
#include "reference.inc"
#undef bview_tex
#undef mem_buf
#undef h_vkBindBufferMemory
#undef h_vkGetBufferMemoryRequirements
#undef VK

#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__)
#define VKB_RUST VK_RUST
#include "installed.inc"

typedef struct {
#define VK(name, ...) PFN_##name name;
#include "entries.inc"
#undef VK
    id<TestStorage> (*buffer)(VkDeviceMemory);
    id<MTLTexture> (*texture)(VkBufferView);
} Api;
static const Api apis[] = {
    {
#define VK(name, ...) .name = ref_##name,
#include "entries.inc"
#undef VK
        .buffer = ref_mem_buf, .texture = ref_bview_tex,
    }, {
#define VK(name, ...) .name = h_##name,
#include "entries.inc"
#undef VK
        .buffer = mem_buf, .texture = bview_tex,
    }
};
#undef VKB

static VkDeviceMemory allocate(const Api *api, uint64_t size, uint32_t kind) {
    VkMemoryAllocateInfo ai = {.allocationSize = size, .memoryTypeIndex = kind};
    VkDeviceMemory m = NULL;
    assert(api->vkAllocateMemory(NULL, &ai, NULL, &m) == VK_SUCCESS);
    assert(m && m->type == kind && m->size == size && !m->buf && !m->raw);
    return m;
}

static VkBuffer create(const Api *api, uint64_t size, uint32_t usage) {
    VkBufferCreateInfo ci = {.size = size, .usage = usage};
    VkBuffer buffer = NULL;
    assert(api->vkCreateBuffer(NULL, &ci, NULL, &buffer) == VK_SUCCESS);
    assert(buffer && !buffer->mem && !buffer->off && buffer->size == size && buffer->usage == usage);
    return buffer;
}

static void requirements(const Api *api, VkBuffer b) {
    VkMemoryRequirements single;
    memset(&single, 0xa5, sizeof single);
    api->vkGetBufferMemoryRequirements(NULL, b, &single);
    assert(single.size == ((b->size + 255) & ~255ull));
    assert(single.alignment == 256 && single.memoryTypeBits == 7);
    VkMemoryDedicatedRequirements last = {VK_STRUCTURE_TYPE_MEMORY_DEDICATED_REQUIREMENTS, NULL, 1, 1};
    VkBaseOutStructure unknown = {VK_STRUCTURE_TYPE_APPLICATION_INFO, (void *)&last};
    VkMemoryDedicatedRequirements first = {VK_STRUCTURE_TYPE_MEMORY_DEDICATED_REQUIREMENTS, &unknown, 1, 1};
    VkBufferMemoryRequirementsInfo2 info = {.buffer = b};
    VkMemoryRequirements2 result = {VK_STRUCTURE_TYPE_MEMORY_REQUIREMENTS_2, &first};
    api->vkGetBufferMemoryRequirements2(NULL, &info, &result);
    assert(result.sType == VK_STRUCTURE_TYPE_MEMORY_REQUIREMENTS_2 && result.pNext == &first);
    assert(first.pNext == &unknown && unknown.pNext == (void *)&last && !last.pNext);
    assert(unknown.sType == VK_STRUCTURE_TYPE_APPLICATION_INFO);
    assert(!first.prefersDedicatedAllocation && !first.requiresDedicatedAllocation);
    assert(!last.prefersDedicatedAllocation && !last.requiresDedicatedAllocation);
    assert(result.memoryRequirements.size == single.size && result.memoryRequirements.alignment == single.alignment);
    assert(result.memoryRequirements.memoryTypeBits == single.memoryTypeBits);
}

static void map(const Api *api, VkDeviceMemory m, uint64_t offset, int fail) {
    void *p = &trace;
    VkResult status = api->vkMapMemory(NULL, m, offset, VK_WHOLE_SIZE, 0, &p);
    if (fail) {
        assert(status == VK_ERROR_MEMORY_MAP_FAILED && p == &trace && !m->raw && !m->buf);
        return;
    }
    assert(status == VK_SUCCESS && p == ((TestBuffer *)m->buf)->storage + offset);
    *(uint8_t *)p = 0xa7;
    VkMappedMemoryRange r = {.memory = m, .offset = offset, .size = 1};
    assert(api->vkFlushMappedMemoryRanges(NULL, 1, &r) == VK_SUCCESS);
    assert(api->vkInvalidateMappedMemoryRanges(NULL, 1, &r) == VK_SUCCESS);
    assert(((TestBuffer *)m->buf)->storage[offset] == 0xa7);
    api->vkUnmapMemory(NULL, m);
}

static void trial(const Api *api, unsigned i) {
    const VkFormat formats[] = {
        VK_FORMAT_R8_UNORM, VK_FORMAT_R16_UINT, VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R32G32_SFLOAT,
        VK_FORMAT_R32G32B32A32_SFLOAT, VK_FORMAT_BC1_RGBA_SRGB_BLOCK, VK_FORMAT_R8_USCALED,
        VK_FORMAT_R4G4_UNORM_PACK8, VK_FORMAT_UNDEFINED, VK_FORMAT_A4R4G4B4_UNORM_PACK16_EXT,
        VK_FORMAT_B5G6R5_UNORM_PACK16, VK_FORMAT_R32_SINT, VK_FORMAT_MAX_ENUM
    };
    uint64_t size = i % 17 ? 4096 + (i * 31) % 4096 : 0;
    uint64_t offset = size ? (i * 53) % size : i % 16;
    uint64_t length = size ? 256 + (i * 13) % 2048 : 16;
    uint64_t bind_at = size ? (i * 29) % 1024 : 0;
    uint64_t start = (i * 17) % length;
    VkFormat format = formats[i % (sizeof formats / sizeof *formats)];
    g_log = i % 2;
    fail_buffer = i % 7 == 0;
    fail_texture = i % 11 == 0;

    VkMemoryAllocateInfo invalid = {.allocationSize = size, .memoryTypeIndex = i % 2 ? UINT32_MAX : 3};
    VkDeviceMemory untouched = (void *)&invalid;
    assert(api->vkAllocateMemory(NULL, &invalid, NULL, &untouched) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
    assert(untouched == (void *)&invalid && !trace.buffers && !trace.allocations);
    VkDeviceMemory m = allocate(api, size, i % 3);
    assert(trace.allocations == (unsigned)g_log);
    VkBuffer b = create(api, length, i * 0x105u);
    requirements(api, b);
    VkBuffer large = create(api, i % 2 ? UINT64_MAX - i : i * 257ull, 0);
    requirements(api, large);
    api->vkDestroyBuffer(NULL, large, NULL);

    VkBufferViewCreateInfo ci = {.buffer = b, .format = format, .offset = start,
        .range = i % 3 ? VK_WHOLE_SIZE : (i * 41) % (length - start)};
    VkBufferView v = NULL;
    assert(api->vkCreateBufferView(NULL, &ci, NULL, &v) == VK_SUCCESS);
    assert(v && v->buf == b && v->off == start && v->range == ci.range);
    assert(!api->texture(v) && !trace.buffers && !trace.descriptors && !g_mem_bytes);
    const fmt_t *f = fmt_of(format);
    assert(!!f == !!v->f);
    if (f) assert(f->pf == v->f->pf && f->bytes == v->f->bytes && f->conv == v->f->conv);
    assert(CFDictionaryGetCount(g_vk_live) == 2);

    __weak id held_buffer, held_texture;
    @autoreleasepool {
        if (i % 2) {
            if (fail_buffer) map(api, m, offset, 1);
            map(api, m, offset, 0);
        } else if (fail_buffer) {
            assert(api->vkBindBufferMemory(NULL, b, m, bind_at) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
            assert(b->mem == m && b->off == bind_at && !m->buf && !m->raw && !g_mem_bytes);
        }
        assert(api->vkBindBufferMemory(NULL, b, m, bind_at) == VK_SUCCESS);
        assert(m->buf == api->buffer(m) && m->raw == (__bridge void *)m->buf);
        assert(b->mem == m && b->off == bind_at && g_mem_bytes == size);
        map(api, m, offset, 0);
        assert(trace.buffers == 1 + fail_buffer);
        for (unsigned j = 0; j < trace.buffers; ++j) assert(trace.lengths[j] == (size ? size : 16));
        if (f && f->pf != MTLPixelFormatInvalid && !f->conv) {
            if (fail_texture) assert(!api->texture(v));
            id<MTLTexture> texture = api->texture(v);
            assert(texture && texture == v->tex && api->texture(v) == texture);
            uint64_t range = ci.range == VK_WHOLE_SIZE ? length - start : ci.range;
            assert(trace.descriptors == 1 + fail_texture && trace.textures == trace.descriptors);
            assert(trace.pixel == f->pf && trace.width == range / f->bytes);
            assert(trace.offset == bind_at + start && trace.row == trace.width * f->bytes);
        } else {
            assert(!api->texture(v) && !trace.descriptors && !trace.textures);
        }
        held_buffer = m->buf;
        held_texture = v->tex;
        trace.bytes = g_mem_bytes;
    }
    @autoreleasepool {
        if (i % 2) {
            api->vkFreeMemory(NULL, m, NULL);
            assert(!g_mem_bytes && !!held_buffer == !!held_texture);
            api->vkDestroyBufferView(NULL, v, NULL);
        } else {
            api->vkDestroyBufferView(NULL, v, NULL);
            assert(held_buffer && !held_texture);
            api->vkFreeMemory(NULL, m, NULL);
        }
        // Live handles are removed before release. Duplicate frees and null
        // handles must not touch released memory or decrement counters again.
        api->vkFreeMemory(NULL, m, NULL);
        api->vkDestroyBufferView(NULL, v, NULL);
        api->vkFreeMemory(NULL, NULL, NULL);
        api->vkDestroyBufferView(NULL, NULL, NULL);
        api->vkDestroyBuffer(NULL, b, NULL);
        api->vkDestroyBuffer(NULL, NULL, NULL);
    }
    assert(!held_buffer && !held_texture && !g_mem_bytes && !CFDictionaryGetCount(g_vk_live));
}

static void batch(const Api *api, unsigned i) {
    VkBindBufferMemoryInfo bindings[6] = {0};
    unsigned n = 2 + i % 5;
    fail_buffer = 1 + (i / 5) % n;
    g_log = 0;
    assert(api->vkBindBufferMemory2(NULL, 0, NULL) == VK_SUCCESS);
    for (unsigned j = 0; j < n; ++j) {
        bindings[j].buffer = create(api, j + 1, 0);
        bindings[j].memory = allocate(api, 1024 + i + j * 31, j % 3);
        bindings[j].memoryOffset = i + 3 * j;
    }
    assert(api->vkBindBufferMemory2(NULL, n, bindings) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
    uint64_t bytes = 0;
    for (unsigned j = 0; j < n; ++j) {
        VkBuffer b = bindings[j].buffer;
        VkDeviceMemory m = bindings[j].memory;
        assert(b->mem == (j < fail_buffer ? m : NULL));
        assert(b->off == (j < fail_buffer ? bindings[j].memoryOffset : 0));
        assert(!!m->buf == (j + 1 < fail_buffer));
        if (m->buf) bytes += m->size;
    }
    assert(trace.buffers == fail_buffer && g_mem_bytes == bytes);
    assert(api->vkBindBufferMemory2(NULL, n, bindings) == VK_SUCCESS);
    assert(trace.buffers == n + 1);
    trace.bytes = g_mem_bytes;
    for (unsigned j = 0; j < n; ++j) {
        VkBuffer b = bindings[j].buffer;
        assert(b->mem == bindings[j].memory && b->off == bindings[j].memoryOffset);
        api->vkDestroyBuffer(NULL, b, NULL);
        api->vkFreeMemory(NULL, bindings[j].memory, NULL);
    }
    assert(!g_mem_bytes && !CFDictionaryGetCount(g_vk_live));
}

// A view can be the first operation to retry a failed bind. A nil Metal
// buffer must never publish storage or charge the allocation's size.
static void first_use(const Api *api, unsigned i) {
    g_log = 0;
    fail_buffer = fail_texture = 0;
    VkDeviceMemory only_images = allocate(api, UINT64_MAX - i, 0);
    api->vkFreeMemory(NULL, only_images, NULL);
    assert(!trace.buffers && !g_mem_bytes);

    VkDeviceMemory m = allocate(api, 2048 + i, 1);
    VkBuffer b = create(api, 1024, VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT);
    VkBufferViewCreateInfo ci = {.buffer = b, .format = VK_FORMAT_R32_UINT, .offset = i, .range = VK_WHOLE_SIZE};
    VkBufferView v = NULL;
    assert(!api->vkCreateBufferView(NULL, &ci, NULL, &v));
    fail_buffer = 1;
    assert(api->vkBindBufferMemory(NULL, b, m, 256) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
    fail_buffer = 2;
    assert(!api->texture(v) && !v->tex && !m->buf && !m->raw && !g_mem_bytes);
    assert(api->texture(v) && trace.buffers == 3 && trace.textures == 1);
    assert(trace.offset == 256 + i && trace.width == (1024 - i) / 4);
    assert(g_mem_bytes == m->size && api->buffer(m) == m->buf);
    api->vkDestroyBufferView(NULL, v, NULL);
    api->vkDestroyBuffer(NULL, b, NULL);
    api->vkFreeMemory(NULL, m, NULL);
    assert(!g_mem_bytes && !CFDictionaryGetCount(g_vk_live));
}

typedef struct {
    const Api *api;
    VkDeviceMemory memory;
    VkBufferView view;
    atomic_uint *gate;
    void *observed;
} Reader;

static void *read_shared(void *arg) {
    Reader *r = arg;
    @autoreleasepool {
        atomic_fetch_add(r->gate, 1);
        while (atomic_load(r->gate) != 2) sched_yield();
        for (int i = 0; i < 128; ++i) {
            id object = r->view ? (id)r->api->texture(r->view) : (id)r->api->buffer(r->memory);
            assert(object && (!i || r->observed == (__bridge void *)object));
            r->observed = (__bridge void *)object;
        }
    }
    return NULL;
}

static void race(const Api *api, VkDeviceMemory memory, VkBufferView view) {
    atomic_uint gate = 0;
    Reader readers[2];
    pthread_t threads[2];
    for (int i = 0; i < 2; ++i) {
        readers[i] = (Reader){api, memory, view, &gate, NULL};
        assert(!pthread_create(threads + i, NULL, read_shared, readers + i));
    }
    for (int i = 0; i < 2; ++i) assert(!pthread_join(threads[i], NULL));
    assert(readers[0].observed == readers[1].observed);
}

static void publication(const Api *api, unsigned i) {
    g_log = 0;
    fail_buffer = fail_texture = 0;
    VkDeviceMemory m = allocate(api, 256 + i, 1);
    race(api, m, NULL);
    assert(trace.buffers == 1 && g_mem_bytes == m->size);
    VkBuffer b = create(api, 256, 0);
    assert(!api->vkBindBufferMemory(NULL, b, m, 0));
    VkBufferViewCreateInfo ci = {.buffer = b, .format = VK_FORMAT_R8_UNORM, .range = VK_WHOLE_SIZE};
    VkBufferView v = NULL;
    assert(!api->vkCreateBufferView(NULL, &ci, NULL, &v));
    // The pinned view cache is unsynchronized. Compare a serial reference
    // with the same object requested concurrently through Rust.
    if (api == apis) assert(api->texture(v) && api->texture(v) == v->tex);
    else race(api, m, v);
    assert(trace.buffers == 1 && trace.textures == 1);
    api->vkDestroyBufferView(NULL, v, NULL);
    api->vkDestroyBuffer(NULL, b, NULL);
    api->vkFreeMemory(NULL, m, NULL);
    assert(!g_mem_bytes && !CFDictionaryGetCount(g_vk_live));
}

// The innermost pool of a map belongs to the host. A guest thread may keep
// its outer pool for the whole process. Test release while that pool is live.
static void map_lifetime(const Api *api) {
    fail_buffer = 0;
    VkDeviceMemory m = allocate(api, 256, 1);
    void *p = NULL;
    assert(api->vkMapMemory(NULL, m, 0, 256, 0, &p) == VK_SUCCESS && p);
    __weak id held = m->buf;
    api->vkFreeMemory(NULL, m, NULL);
    assert(!held && !g_mem_bytes);
}

static void teardown(const Api *api) {
    __weak id held_buffer, held_texture;
    fail_buffer = fail_texture = 0;
    @autoreleasepool {
        VkDeviceMemory m = allocate(api, 512, 1);
        VkBuffer b = create(api, 256, 0);
        VkBufferViewCreateInfo ci = {.buffer = b, .format = VK_FORMAT_R32_SFLOAT, .range = VK_WHOLE_SIZE};
        VkBufferView v = NULL;
        assert(!api->vkCreateBufferView(NULL, &ci, NULL, &v));
        assert(!api->vkBindBufferMemory(NULL, b, m, 0));
        held_texture = api->texture(v);
        held_buffer = m->buf;
        api->vkDestroyBuffer(NULL, b, NULL);
        assert(held_texture && held_buffer && CFDictionaryGetCount(g_vk_live) == 2);
    }
    CFDictionaryApplyFunction(g_vk_live, vk_live_free_cb, NULL);
    CFDictionaryRemoveAllValues(g_vk_live);
    assert(!held_buffer && !held_texture);
    g_mem_bytes = 0;
}

static void compare(void (*run)(const Api *, unsigned), unsigned count) {
    for (unsigned i = 0; i < count; ++i) @autoreleasepool {
        Trace reference;
        for (unsigned side = 0; side < 2; ++side) @autoreleasepool {
            memset(&trace, 0, sizeof trace);
            run(apis + side, i);
            if (!side) reference = trace;
            else if (memcmp(&reference, &trace, sizeof trace)) {
                fprintf(stderr, "Memory mismatch at round %u\n%s\n%s\n", i, reference.messages, trace.messages);
                abort();
            }
        }
    }
}

int main(void) {
    @autoreleasepool {
        g_dev = [TestDevice new];
        compare(trial, 512);
        compare(batch, 256);
        compare(first_use, 256);
        compare(publication, 8);
        for (int side = 0; side < 2; ++side) {
            memset(&trace, 0, sizeof trace);
            map_lifetime(apis + side);
            teardown(apis + side);
        }
        CFRelease(g_vk_live);
    }
    puts("Vulkan memory: 512 paired map/view rounds, 256 bind batches, 256 first-use retries, concurrent publication, ARC ownership and teardown passed");
}
