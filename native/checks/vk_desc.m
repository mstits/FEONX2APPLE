// Synthetic descriptor resources. The fixture supplies ordinary ARC objects
// in place of Metal objects. No driver entry point runs in this comparison.
#import <Metal/Metal.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
typedef void fmt_t;
typedef NSObject VkSamplerMetal;
#include "types.inc"
#include "registry.inc"

static id<MTLBuffer> mem_buf(VkDeviceMemory m) { return m->buf; }
static id<MTLTexture> bview_tex(VkBufferView v) { return v->tex; }
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }

static char logs[2][16384];
static size_t lengths[2];
static void record(unsigned side, const char *fmt, va_list args) {
    size_t remaining = sizeof logs[side] - lengths[side];
    int n = vsnprintf(logs[side] + lengths[side], remaining, fmt, args);
    assert(n >= 0 && (size_t)n < remaining);
    lengths[side] += n;
}
static void reference_log(const char *fmt, ...) {
    va_list args; va_start(args, fmt); record(0, fmt, args); va_end(args);
}
void dm_log(const char *fmt, ...) {
    va_list args; va_start(args, fmt); record(1, fmt, args); va_end(args);
}
#define LOG(...) reference_log("[dm] " __VA_ARGS__)
#define RED1(...) do { static int logged; if (!logged) { logged = 1; LOG("[vk] [RED] " __VA_ARGS__); } } while (0)
static _Atomic uint64_t ref_generation;
static void ref_dtor(void *p);
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define dsl_put ref_dsl_put
#define dtor_dsl ref_dtor
#define g_sets_mu ref_sets_mu
#define g_sets ref_sets
#define g_set_gen ref_generation
#define h_vkResetDescriptorPool ref_vkResetDescriptorPool
#include "original.inc"
static void ref_dtor(void *p) { ref_dsl_put(p); }
#undef h_vkResetDescriptorPool
#undef g_set_gen
#undef g_sets
#undef g_sets_mu
#undef dtor_dsl
#undef dsl_put
#undef VK

static void dtor_dsl(void *p);
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__)
#include "bridge.inc"
#undef VK_RUST
static void dtor_dsl(void *p) { dsl_put(p); }
#include "release.inc"

typedef struct {
#define ENTRY(name, ...) PFN_##name name;
#include "entries.inc"
#undef ENTRY
} Api;
static const Api api[2] = {
    {
#define ENTRY(name, ...) .name = ref_##name,
#include "entries.inc"
#undef ENTRY
    }, {
#define ENTRY(name, ...) .name = h_##name,
#include "entries.inc"
#undef ENTRY
    }
};
#define BOTH for (int side = 0; side < 2; ++side)
#define CALL(name, ...) api[side].name(NULL, __VA_ARGS__)

static uint32_t seed = 0x2735d87a;
static uint32_t random_word(void) {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    return seed;
}

static void compare_layout(VkDescriptorSetLayout a, VkDescriptorSetLayout b) {
    assert(a && b && a != b);
    assert(a->refs == b->refs && a->n == b->n && a->total == b->total);
    assert(a->ndyn == b->ndyn && a->flags == b->flags && a->key == b->key);
    assert(!memcmp(a->b, b->b, sizeof a->b) && !memcmp(a->idx, b->idx, sizeof a->idx));
    assert(!!a->imm == !!b->imm);
    if (a->imm) for (uint32_t i = 0; i < a->total; ++i) assert(a->imm[i] == b->imm[i]);
}

static void compare_set(VkDescriptorSet a, VkDescriptorSet b) {
    compare_layout(a->L, b->L);
    assert(a->gen == b->gen);
    for (uint32_t i = 0; i < a->L->total; ++i) {
        const desc_t *x = &a->d[i], *y = &b->d[i];
        assert(x->buf == y->buf && x->off == y->off && x->tex == y->tex && x->smp == y->smp);
    }
}

static void compare_pool(VkDescriptorPool pools[2], int expected) {
    VkDescriptorSet a = pools[0]->sets, b = pools[1]->sets;
    VkDescriptorSet prev_a = NULL, prev_b = NULL;
    for (int i = 0; i < expected; ++i) {
        assert(a && b && a->pool == pools[0] && b->pool == pools[1]);
        assert(a->prev == prev_a && b->prev == prev_b);
        compare_set(a, b);
        prev_a = a; prev_b = b;
        a = a->next; b = b->next;
    }
    assert(!a && !b);
    assert(CFSetGetCount(ref_sets) == expected && CFSetGetCount(g_sets) == expected);
    assert(g_set_gen == ref_generation);
}

typedef struct {
    VkDescriptorImageInfo image;
    VkDescriptorBufferInfo buffer;
    VkBufferView view;
    uint64_t padding;
} Record;

static void trial(unsigned round) {
    memset(lengths, 0, sizeof lengths);
    memset(logs, 0, sizeof logs);
    enum { N = 8 };
    struct VkSampler_T samplers[N] = {0};
    struct VkImageView_T images[N] = {0};
    struct VkDeviceMemory_T memory[N] = {0};
    struct VkBuffer_T buffers[N] = {0};
    struct VkBufferView_T views[N] = {0};
    VkSampler immutable[N];
    VkDescriptorImageInfo ii[N];
    VkDescriptorBufferInfo bi[N];
    VkBufferView bv[N];
    Record data[N];
    for (unsigned i = 0; i < N; ++i) {
        samplers[i].ref = [NSObject new];
        images[i].tex = (id)[NSObject new];
        memory[i].buf = (id)[NSObject new];
        views[i].tex = (id)[NSObject new];
        buffers[i].mem = i == 1 ? NULL : &memory[i];
        buffers[i].off = i == 2 ? UINT64_MAX - 5 : random_word();
        immutable[i] = i == 5 ? NULL : &samplers[N - 1 - i];
        ii[i] = (VkDescriptorImageInfo){i ? &samplers[i] : NULL, i ? &images[i] : NULL, 0};
        bi[i] = (VkDescriptorBufferInfo){i ? &buffers[i] : NULL, random_word(), random_word()};
        bv[i] = i ? &views[i] : NULL;
        data[i] = (Record){ii[i], bi[i], bv[i], 0};
    }

    // Scrambled and sparse layouts. Exercise ignored, repeated and zero-
    // count bindings, immutable arrays, thresholds and invalid push layouts.
    VkDescriptorSetLayout layouts[2][2] = {0};
    for (int k = 0; k < 2; ++k) {
        VkDescriptorSetLayoutBinding bindings[64];
        uint32_t count = round % 19 == 0 ? 64 : 3 + random_word() % 12;
        if (k == 1 && round % 13 == 0) count = 0;
        for (unsigned j = 0; j < count; ++j) {
            unsigned binding = j == 0 ? 0 : j == 1 ? 1 : random_word() % 135;
            unsigned type = j < 2 ? round % 11 : random_word() % 11;
            unsigned n = j < 2 ? 1 + random_word() % N : random_word() % (N + 1);
            bindings[count - 1 - j] = (VkDescriptorSetLayoutBinding){
                binding, type, n, random_word(), (k + j + round) % 2 ? immutable : NULL
            };
        }
        VkDescriptorSetLayoutCreateInfo ci = {.flags = random_word() & 0x7e, .bindingCount = count,
                                              .pBindings = count ? bindings : NULL};
        if (k == 0) {
            VkDescriptorSetLayoutCreateInfo invalid = ci;
            invalid.bindingCount = 65;
            BOTH assert(CALL(vkCreateDescriptorSetLayout, &invalid, NULL, &layouts[side][k]) == VK_ERROR_OUT_OF_HOST_MEMORY);
            ci.flags |= VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR;
            VkResult status[2];
            BOTH status[side] = CALL(vkCreateDescriptorSetLayout, &ci, NULL, &layouts[side][k]);
            assert(status[0] == status[1]);
            if (status[0] == VK_SUCCESS) {
                compare_layout(layouts[0][k], layouts[1][k]);
                BOTH CALL(vkDestroyDescriptorSetLayout, layouts[side][k], NULL);
            } else {
                assert(status[0] == VK_ERROR_FEATURE_NOT_PRESENT && !layouts[0][k] && !layouts[1][k]);
            }
            ci.flags &= ~VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR;
        }
        BOTH assert(!CALL(vkCreateDescriptorSetLayout, &ci, NULL, &layouts[side][k]));
        compare_layout(layouts[0][k], layouts[1][k]);
    }

    VkPushConstantRange ranges[7];
    for (int i = 0; i < 7; ++i) ranges[i] = (VkPushConstantRange){random_word(), random_word() % 280, random_word() % 128};
    VkPipelineLayout pipelines[2];
    VkPipelineLayoutCreateInfo pci = {.flags = random_word(), .setLayoutCount = round % 12,
        .pushConstantRangeCount = round % 8, .pPushConstantRanges = ranges};
    BOTH {
        VkDescriptorSetLayout sets[11];
        for (int i = 0; i < 11; ++i) sets[i] = i % 3 == 2 ? NULL : layouts[side][i % 2];
        pci.pSetLayouts = sets;
        assert(!CALL(vkCreatePipelineLayout, &pci, NULL, &pipelines[side]));
        assert(pipelines[side]->nset == umin(8, pci.setLayoutCount));
        for (unsigned i = 0; i < pipelines[side]->nset; ++i) assert(pipelines[side]->set[i] == sets[i]);
    }
    assert(pipelines[0]->pc_size == pipelines[1]->pc_size);
    assert(!memcmp(pipelines[0]->compat, pipelines[1]->compat, sizeof pipelines[0]->compat));

    VkDescriptorPool pools[2];
    VkDescriptorSet sets[2][4];
    BOTH {
        assert(!CALL(vkCreateDescriptorPool, NULL, NULL, &pools[side]));
        VkDescriptorSetAllocateInfo ai = {.descriptorPool = pools[side], .descriptorSetCount = 2,
                                          .pSetLayouts = layouts[side]};
        assert(!CALL(vkAllocateDescriptorSets, &ai, sets[side]));
        assert(!CALL(vkAllocateDescriptorSets, &ai, sets[side] + 2));
        for (int k = 0; k < 2; ++k) {
            CALL(vkDestroyDescriptorSetLayout, layouts[side][k], NULL);
            CALL(vkDestroyDescriptorSetLayout, layouts[side][k], NULL);
        }
    }
    compare_pool(pools, 4);

    VkWriteDescriptorSet writes[4];
    VkCopyDescriptorSet copies[3];
    for (unsigned i = 0; i < 4; ++i) {
        writes[i] = (VkWriteDescriptorSet){
            .dstBinding = i == 3 ? random_word() % 140 : 0, .dstArrayElement = i == 0 ? 0 : random_word() % 11,
            .descriptorCount = i == 0 ? N : random_word() % (N + 1),
            .descriptorType = i == 0 ? round % 11 : random_word() % 12,
            .pImageInfo = ii, .pBufferInfo = bi, .pTexelBufferView = bv
        };
    }
    for (unsigned i = 0; i < 3; ++i) {
        copies[i] = (VkCopyDescriptorSet){.srcBinding = i % 2, .srcArrayElement = i,
            .dstBinding = i == 2 ? 127 : 0, .dstArrayElement = i,
            .descriptorCount = i == 0 ? N : random_word() % 18};
    }
    BOTH {
        for (int i = 0; i < 4; ++i) writes[i].dstSet = sets[side][i];
        CALL(vkUpdateDescriptorSets, 4, writes, 0, NULL);
    }
    compare_pool(pools, 4);
    BOTH {
        writes[0].dstSet = sets[side][0];
        for (int i = 0; i < 3; ++i) {
            copies[i].srcSet = sets[side][i];
            copies[i].dstSet = sets[side][i+1];
        }
        CALL(vkUpdateDescriptorSets, 1, writes, 3, copies);
    }
    compare_pool(pools, 4);

    VkDescriptorUpdateTemplateEntry entries[4];
    for (unsigned i = 0; i < 4; ++i) {
        unsigned ty = (round + 3 * i) % 12;
        size_t off = ty == 4 || ty == 5 ? offsetof(Record, view) :
            ty >= 6 && ty <= 9 ? offsetof(Record, buffer) : offsetof(Record, image);
        entries[i] = (VkDescriptorUpdateTemplateEntry){i % 2, i, N, ty, off, i == 3 ? 0 : sizeof(Record)};
    }
    VkDescriptorUpdateTemplateCreateInfo tci = {.descriptorUpdateEntryCount = round % 5, .pDescriptorUpdateEntries = entries,
        .templateType = round % 2, .pipelineBindPoint = VK_PIPELINE_BIND_POINT_COMPUTE};
    VkDescriptorUpdateTemplate t[2];
    BOTH assert(!CALL(vkCreateDescriptorUpdateTemplate, &tci, NULL, &t[side]));
    assert(t[0]->n == t[1]->n && t[0]->bp == t[1]->bp);
    assert(!memcmp(t[0]->e, t[1]->e, t[0]->n * sizeof *entries));
    memset(entries, 0, sizeof entries);
    BOTH CALL(vkUpdateDescriptorSetWithTemplate, sets[side][0], t[side], data);
    compare_pool(pools, 4);

    // Push storage belongs to the command buffer rather than a pool.
    struct VkDescriptorSet_T snapshots[2] = {0};
    BOTH {
        snapshots[side].L = layouts[side][0];
        ++snapshots[side].L->refs;
        snapshots[side].d = zalloc(umax(1, snapshots[side].L->total) * sizeof(desc_t));
    }
    writes[0].dstSet = NULL;
    write_descriptors(snapshots, writes);
    feo_vk_write_descriptors(snapshots + 1, writes);
    compare_set(snapshots, snapshots + 1);
    write_template(snapshots, t[0], data);
    feo_vk_write_template(snapshots + 1, t[1], data);
    compare_set(snapshots, snapshots + 1);
    set_release_contents(snapshots);
    feo_vk_set_release_contents(snapshots + 1);

    BOTH {
        CALL(vkDestroyDescriptorUpdateTemplate, t[side], NULL);
        CALL(vkDestroyPipelineLayout, pipelines[side], NULL);
        VkDescriptorSet partial[4] = {sets[side][1], NULL, sets[side][1], sets[side][3]};
        assert(!CALL(vkFreeDescriptorSets, pools[side], 4, partial));
    }
    compare_pool(pools, 2);
    BOTH {
        if (round % 2) assert(!CALL(vkResetDescriptorPool, pools[side], 0));
        CALL(vkDestroyDescriptorPool, pools[side], NULL);
        assert(!CALL(vkFreeDescriptorSets, NULL, 4, sets[side]));
        CALL(vkDestroyDescriptorPool, NULL, NULL);
        CALL(vkDestroyPipelineLayout, NULL, NULL);
        CALL(vkDestroyDescriptorSetLayout, NULL, NULL);
    }
    assert(!CFDictionaryGetCount(g_vk_live) && !CFSetGetCount(ref_sets) && !CFSetGetCount(g_sets));
    assert(lengths[0] == lengths[1] && !memcmp(logs[0], logs[1], lengths[0]));
}

// Check each implementation separately so ownership bugs cannot be hidden
// by a strong reference held by the other half of the comparison.
static void lifetime(int side, int teardown) {
    __weak id sampler, texture, buffer;
    VkDescriptorPool pool;
    @autoreleasepool {
        struct VkSampler_T s = {.ref = [NSObject new]};
        struct VkImageView_T im = {.tex = (id)[NSObject new]};
        struct VkDeviceMemory_T mem = {.buf = (id)[NSObject new]};
        struct VkBuffer_T buf = {.mem = &mem, .off = 128};
        sampler = s.ref;
        texture = im.tex;
        buffer = mem.buf;
        VkSampler immutable = &s;
        VkDescriptorSetLayoutBinding bindings[] = {
            {0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, 1, &immutable},
            {1, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, 1, NULL}
        };
        VkDescriptorSetLayoutCreateInfo ci = {.bindingCount = 2, .pBindings = bindings};
        VkDescriptorSetLayout layout;
        assert(!CALL(vkCreateDescriptorSetLayout, &ci, NULL, &layout));
        assert(!CALL(vkCreateDescriptorPool, NULL, NULL, &pool));
        VkDescriptorSetAllocateInfo ai = {.descriptorPool = pool, .descriptorSetCount = 1, .pSetLayouts = &layout};
        VkDescriptorSet set;
        assert(!CALL(vkAllocateDescriptorSets, &ai, &set));
        VkDescriptorImageInfo image = {NULL, &im, 0};
        VkDescriptorBufferInfo info = {&buf, 32, 8};
        VkWriteDescriptorSet writes[] = {
            {.dstSet = set, .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
             .descriptorCount = 1, .pImageInfo = &image},
            {.dstSet = set, .dstBinding = 1, .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
             .descriptorCount = 1, .pBufferInfo = &info}
        };
        CALL(vkUpdateDescriptorSets, 2, writes, 0, NULL);
        assert(set->d[1].off == 160);
        if (!teardown) CALL(vkDestroyDescriptorSetLayout, layout, NULL);
    }
    @autoreleasepool { assert(sampler && texture && buffer); }
    @autoreleasepool {
        if (teardown) {
            assert(side == 1);
            CFSetApplyFunction(g_sets, vk_set_free_cb, NULL);
            CFSetRemoveAllValues(g_sets);
            CFDictionaryApplyFunction(g_vk_live, vk_live_free_cb, NULL);
            CFDictionaryRemoveAllValues(g_vk_live);
            // The teardown callback owns the sets but cannot clear the
            // guest's pool handle. Its list is now entirely stale.
            CALL(vkDestroyDescriptorPool, pool, NULL);
        } else {
            CALL(vkDestroyDescriptorPool, pool, NULL);
        }
    }
    assert(!sampler && !texture && !buffer);
}

static void boundaries(void) {
    const uint32_t counts[] = {0, 1, 16, 17, 31, 32, 33};
    for (unsigned i = 0; i < sizeof counts / sizeof *counts; ++i) {
        for (int dynamic = 0; dynamic < 2; ++dynamic) {
            VkDescriptorSetLayoutBinding b = {
                127, dynamic ? VK_DESCRIPTOR_TYPE_STORAGE_BUFFER_DYNAMIC : VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                counts[i], 1, NULL
            };
            VkDescriptorSetLayoutCreateInfo ci = {.flags = VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR,
                                                   .bindingCount = 1, .pBindings = &b};
            VkDescriptorSetLayout layouts[2] = {0};
            int rejected = counts[i] > 32 || (dynamic && counts[i]);
            BOTH assert(CALL(vkCreateDescriptorSetLayout, &ci, NULL, &layouts[side]) ==
                        (rejected ? VK_ERROR_FEATURE_NOT_PRESENT : VK_SUCCESS));
            if (!rejected) compare_layout(layouts[0], layouts[1]);
            BOTH CALL(vkDestroyDescriptorSetLayout, layouts[side], NULL);
        }
    }

    // The Rust port additionally rejects invalid layouts whose element
    // count cannot fit the renderer's index type.
    VkDescriptorSetLayoutBinding overflow[] = {
        {0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, UINT32_MAX, 1, NULL},
        {1, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, 1, NULL}
    };
    VkDescriptorSetLayoutCreateInfo ci = {.bindingCount = 2, .pBindings = overflow};
    VkDescriptorSetLayout layout = NULL;
    assert(h_vkCreateDescriptorSetLayout(NULL, &ci, NULL, &layout) == VK_ERROR_OUT_OF_HOST_MEMORY && !layout);
}

int main(void) {
    @autoreleasepool {
        g_set_gen = ref_generation = UINT64_MAX - 6;
        for (unsigned i = 0; i < 512; ++i) @autoreleasepool { trial(i); }
        boundaries();
        BOTH lifetime(side, 0);
        lifetime(1, 1);
        CFRelease(g_sets);
        CFRelease(ref_sets);
        CFRelease(g_vk_live);
    }
    puts("Vulkan descriptors: 512 paired synthetic trials, layout limits, ARC ownership and teardown passed");
}
