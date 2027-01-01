// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <CommonCrypto/CommonDigest.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <unistd.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include "vk_spirv.h"

#define die(...) abort()
#define LOG(...) ((void)0)
#define VLOG LOG
#define OLOG LOG
#define RED1 LOG
#define VKB(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define VKB_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(PFN_##name, __typeof__(&h_##name)), #name)
void dm_log(const char *format, ...) { (void)format; }
static void dev_init(void) {}
static id<MTLDevice> g_dev;
#include "types.inc"
#include "module.inc"
#include "registry.inc"
#include "handlers.inc"

static _Atomic unsigned translations, compiles, live;
static unsigned round_id;
static char name_key[17];
@interface Library : NSObject
@end
@implementation Library
- (instancetype)init { self = [super init]; if (self) ++live; return self; }
- (void)dealloc { --live; }
- (id<MTLLibrary>)newLibraryWithSource:(NSString *)src options:(MTLCompileOptions *)opts error:(NSError **)err {
    (void)err; assert(opts.preserveInvariance); ++compiles;
    return [src isEqual:@"bad"] ? nil : (id)[Library new];
}
- (id<MTLFunction>)newFunctionWithName:(NSString *)name {
    printf("%s\n", name.UTF8String);
    return (id)self;
}
@end

int vk_spirv_translate(const void *code, size_t len, const char *key, vk_spirv_result *out) {
    assert(code && len && key);
    *out = (vk_spirv_result){0}; ++translations;
    if (round_id % 17 == 1) return 0;
    out->count = 1 + round_id % 3;
    out->entries = calloc(out->count, sizeof *out->entries);
    for (int i = 0; i < out->count; i++) {
        vk_spirv_entry *e = out->entries + i;
        if (out->count > 1) memcpy(e->entry_key, name_key, 17);
        snprintf(e->metal_key, 52, "%s_%d", key, i);
        e->stage = i;
        e->wg[0] = round_id;
        e->nres = (round_id + i) % 12;
        e->res = calloc(e->nres, sizeof *e->res);
        for (int j = 0; j < e->nres; j++) e->res[j].binding = 100 + j;
        e->msl = strdup(i && round_id % 7 == 1 ? "bad" : "single");
        if (round_id % 5) e->msl_dual = strdup(round_id % 11 ? "dual" : "bad");
    }
    return 1;
}
void vk_spirv_free(vk_spirv_result *out) {
    for (int i = 0; i < out->count; i++) {
        free(out->entries[i].msl); free(out->entries[i].msl_dual); free(out->entries[i].res);
    }
    free(out->entries);
}

static VkShaderModule module(const void *code, size_t size) {
    VkShaderModule m;
    VkShaderModuleCreateInfo ci = {.pCode = code, .codeSize = size};
    assert(h_vkCreateShaderModule(NULL, &ci, NULL, &m) == VK_SUCCESS);
    return m;
}
static void destroy(VkShaderModule m) { h_vkDestroyShaderModule(NULL, m, NULL); }
static void check(VkShaderModule m) {
    const VkShaderStageFlagBits stages[] = {1, 16, 32, 2, 4, 8};
    for (int i = 0; i < 8; i++) {
        VkPipelineShaderStageCreateInfo stage = {.stage = stages[i % 6], .pName = i < 6 ? "main" : i == 6 ? "other" : NULL};
        const shinfo *s = shader_entry(m, &stage);
        if (!s) continue;
        printf("%d %s %d %u\n", i, shader_metal_key(m, s), s->nres, s->wg[0]);
        for (int j = 0; j < s->nres; j++) printf("%u\n", s->res[j].binding);
        (void)shader_function(m, s);
        if (m->rt) {
            id<MTLLibrary> dual = nil;
            (void)rt_dual_function(m->rt, s, &dual);
            (void)rt_dual_function(m->rt, s, NULL);
        }
    }
}
int main(void) {
    @autoreleasepool {
        g_dev = (id)[Library new];
        VkShaderModule seed = module("main", 4);
        memcpy(name_key, seed->key, 17); destroy(seed);
        for (round_id = 1; round_id <= 256; ++round_id) @autoreleasepool {
            uint32_t data[] = {0xabcd, round_id, ~round_id};
            g_lib = round_id % 4 ? (id)g_dev : nil;
            VkShaderModule m = module(data, sizeof data);
            check(m);
            VkShaderModule hit = module(data, sizeof data);
            assert(hit->si == m->si && hit->rt == m->rt);
            destroy(hit);
            shinfo rows[6] = {0};
            for (int i = 0; i < 6; i++) {
                memcpy(rows[i].key, m->key, 17);
                if (round_id % 2) memcpy(rows[i].entry, name_key, 17);
                snprintf(rows[i].metal, 52, "stage%d", i);
            }
            rows[1].frag = rows[2].comp = rows[3].tess_points = rows[4].tess_domain = rows[5].geom_in = 1;
            destroy(m);
            g_sh = rows; g_nsh = 6;
            m = module(data, sizeof data); check(m); destroy(m);
            g_sh = NULL; g_nsh = 0;
            if (!(round_id % 13)) vk_rt_teardown();
            printf("%u %u\n", translations, compiles);
        }
        // Two threads may miss the same key and race to publish a module.
        // All readers must then share the metadata and the lazy dual library.
        if (!getenv("DM_VK_CAPTURE")) {
            round_id = 2;
            for (uint32_t tag = 0; tag < 256; tag++) {
                VkShaderModule pair[2], *out = pair;
                void *libraries[2], **libs = libraries;
                dispatch_apply(2, DISPATCH_APPLY_AUTO, ^(size_t i) {
                    @autoreleasepool {
                        VkShaderModule m = module(&tag, sizeof tag);
                        id<MTLLibrary> dual = nil;
                        assert(m->rt && rt_dual_function(m->rt, m->si, &dual));
                        libs[i] = (__bridge void *)dual;
                        out[i] = m;
                    }
                });
                assert(pair[0]->si == pair[1]->si && pair[0]->rt == pair[1]->rt && libraries[0] == libraries[1]);
                const shinfo *info = pair[0]->si;
                destroy(pair[0]); destroy(pair[1]);
                assert(info->nres == 2 && info->res[1].binding == 101);
            }
        }
        vk_rt_teardown(); g_lib = nil; g_dev = nil;
        assert(CFDictionaryGetCount(g_vk_live) == 0);
        CFRelease(g_vk_live);
    }
    assert(live == 0);
}
