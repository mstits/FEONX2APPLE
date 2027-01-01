// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#include <assert.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include "registration.h"

typedef struct { const char *name; void *fn; } hle_ent;
static void first(void) {}
static void second(void) { abort(); }
DM_REGISTER("swhle", hle_ent, probes[], {
    {"vkRepeat", first}, {"vkRepeat", second},
    {"vkExactKHR", second}, {"vkExact", first},
    {"vk\x80", first}, {"vk", second},
    {"notVulkan", first},
});
#include "names.inc"

static char expected[256], actual[256];
static unsigned reference_logs, rust_logs;
static void record(char *dst, const char *fmt, va_list args) {
    int written = vsnprintf(dst, 256, fmt, args);
    assert(written > 0 && written < 256);
}
static void reference_log(const char *fmt, ...) {
    ++reference_logs;
    va_list args; va_start(args, fmt); record(expected, fmt, args); va_end(args);
}
void dm_log(const char *fmt, ...) {
    ++rust_logs;
    va_list args; va_start(args, fmt); record(actual, fmt, args); va_end(args);
}
#define VLOG(...) reference_log("[dm] [vk] " __VA_ARGS__)
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), PFN_##name), #name)
#include "lookup.inc"

static void test(const char *name) {
    expected[0] = actual[0] = 0;
    assert(ref_vkGetDeviceProcAddr(NULL, name) == h_vkGetDeviceProcAddr(NULL, name));
    assert(ref_vkGetInstanceProcAddr(NULL, name) == h_vkGetInstanceProcAddr(NULL, name));
    assert(!strcmp(expected, actual) && rust_logs == reference_logs);
}

static void *race(void *unused) {
    (void)unused;
    for (unsigned i = 0; i < 256; ++i) assert(h_vkGetDeviceProcAddr(NULL, "vkRepeat") == first);
    return NULL;
}

int main(void) {
    pthread_t readers[6];
    for (unsigned i = 0; i < 6; ++i) assert(!pthread_create(&readers[i], NULL, race, NULL));
    for (unsigned i = 0; i < 6; ++i) assert(!pthread_join(readers[i], NULL));
    assert(ref_vkGetDeviceProcAddr(NULL, "vkRepeat") == first);
    assert(rust_logs == 1 && reference_logs == 1 && !strcmp(expected, actual));

    const char *cases[] = {NULL, "", "v", "vk", "notVulkan", "vkKHR", "vkRepeat", "vkExactKHR", "vkExact", "vk\x80", "vkExactKHRKHR", "vkRepeatX"};
    for (unsigned i = 0; i < sizeof cases / sizeof *cases; ++i) test(cases[i]);
    for (unsigned round = 0; round < 384; ++round) {
        char name[64];
        snprintf(name, sizeof name, "vkFixture%u", round); test(name);
        snprintf(name, sizeof name, "vkFixture%uKHR", round); test(name);
        snprintf(name, sizeof name, "vkFixture%uEXT", round); test(name);
    }
    assert(reference_logs == 512 && rust_logs == 512);
    puts("Vulkan proc lookup matched in 384 rounds, including promotions, concurrent readers and 512 logged names");
}
