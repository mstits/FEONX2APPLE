// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Compare observable state and callback order without a Metal device.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <unistd.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include "types.inc"

#define VK(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define VKB VK
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(PFN_##name, __typeof__(&h_##name)), #name)
#define VKB_RUST VK_RUST
#define LOG(...) fprintf_trace(__VA_ARGS__)
#define VLOG LOG
static uint32_t seed = 0x345875f1;
static uint32_t rnd(void) {
    seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
    return seed;
}
static int quiet;
static void word(uint64_t n) {
    if (!quiet) assert(fwrite(&n, sizeof n, 1, stdout) == 1);
}
static void fprintf_trace(const char *format, ...) {
    if (quiet) return;
    va_list args;
    va_start(args, format);
    vfprintf(stdout, format, args);
    va_end(args);
}
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }

static const fmt_t formats[] = {
    { .vk = VK_FORMAT_R8G8B8A8_UNORM, .pf = MTLPixelFormatRGBA8Unorm },
    { .vk = VK_FORMAT_B8G8R8A8_UNORM, .pf = MTLPixelFormatBGRA8Unorm },
    { .vk = VK_FORMAT_R8_USCALED, .pf = MTLPixelFormatInvalid }
};
static const fmt_t *fmt_of(VkFormat f) {
    for (unsigned i = 0; i < 3; i++) if (formats[i].vk == f) return &formats[i];
    return NULL;
}
#define feo_vk_fmt_of fmt_of

// Stand-ins for ARC object ownership and Metal descriptor properties.
@interface Descriptor : NSObject
@property MTLTextureUsage usage;
@property MTLStorageMode storageMode;
@end
@implementation Descriptor
+ (instancetype)texture2DDescriptorWithPixelFormat:(MTLPixelFormat)format
    width:(NSUInteger)width height:(NSUInteger)height mipmapped:(BOOL)mips {
    word(format); word(width); word(height); word(mips);
    return [Descriptor new];
}
@end
#define MTLTextureDescriptor Descriptor
static unsigned live;
@interface Texture : NSObject
@end
@implementation Texture
- (void)dealloc { --live; }
@end
@interface Device : NSObject
@end
@implementation Device
- (id<MTLTexture>)newTextureWithDescriptor:(Descriptor *)desc {
    word(desc.usage); word(desc.storageMode); ++live;
    return (id<MTLTexture>)[Texture new];
}
@end

static Device *g_dev;
static NSObject *g_ev;
static uint64_t serial, g_ev_val, next_ticket;
static pthread_mutex_t g_qmu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_n_draw, g_n_pass, g_n_join, g_n_submit, g_n_copy, g_n_disp, g_n_skip, g_n_skip_disp, g_n_pso, g_mem_bytes;
static int fps, gate, crop[4], frames;
static void dev_init(void) { word('D'); }
static uint64_t mtl_ext_tex(void *tex) { assert(tex); return ++serial; }
static void mtl_ext_tex_release(uint64_t id) { word('R'); word(id); }
void mtl_present_wait(uint64_t ticket) { word('W'); word(ticket); }
#include "lifetime.inc"
void dm_gfx_enter(void) { assert(!gate); gate = 1; word('E'); }
void dm_gfx_leave(void) { assert(gate); gate = 0; word('L'); }
static void dm_guest_frame_tick(void) { assert(!gate); ++frames; word('F'); }
void dm_vi_layer_crop(int c[4]) { assert(gate); memcpy(c, crop, sizeof crop); }
int mtl_fps_target(void) { return fps; }
uint64_t mtl_present_ext(uint64_t id, double period, void *event, uint64_t value, const int *c, int origin) {
    assert(gate && event == (__bridge void *)g_ev && period == 1.0 / fps && !origin);
    word('P'); word(id); word(value); word(!!c);
    if (c) for (int i = 0; i < 4; i++) word(c[i]);
    return ++next_ticket;
}

// A separate waiter uses the host's real condition variable. Release it only
// after the acquisition has seen all slots held and rechecked under the lock.
static pthread_mutex_t handshake = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t wake = PTHREAD_COND_INITIALIZER;
static int wake_pending, wake_countdown;
static _Atomic int parking;
static VkSwapchainKHR chain;
int dm_teardown_is_parking(void) {
    if (wake_countdown && !--wake_countdown) {
        pthread_mutex_lock(&handshake);
        wake_pending = 1;
        pthread_cond_signal(&wake);
        pthread_mutex_unlock(&handshake);
    }
    return parking;
}
void dm_teardown_check_current_thread(void) {
    assert(parking && !pthread_mutex_trylock(&chain->mu));
    pthread_mutex_unlock(&chain->mu);
    word('T');
}

static uint64_t clock_ns, step_ns, ready_through, wait_ns;
static int link_on, silent, tick_ok, mutate_ready, mutate_wait, retarget, park_tick, park_wait;
static uint64_t now_ns(void) { abort(); }
static int mtl_present_texture_ready(uint64_t t, uint64_t c) { (void)t; (void)c; abort(); }
static int mtl_present_wait_timeout(uint64_t t, uint64_t n) { (void)t; (void)n; abort(); }
static int mtl_link_active(void) { abort(); }
static int mtl_link_silent(void) { abort(); }
static int mtl_link_wait_tick(int v, uint64_t n) { (void)v; (void)n; abort(); }
#include "swap.inc"

static uint64_t fake_clock(void) {
    uint64_t now = clock_ns; clock_ns += step_ns; word('C'); word(now); return now;
}
static void fake_sleep(uint64_t ns) {
    word('S'); word(ns); clock_ns += ns;
    if (retarget) g_next_acq = clock_ns + 500;  // Another acquire finished while asleep.
}
static int fake_active(void) { word('A'); return link_on; }
static int fake_silent(void) { word('Q'); return silent; }
static int fake_tick(int vsyncs, uint64_t ns) {
    word('V'); word(vsyncs); word(ns);
    clock_ns += tick_ok ? ns / 2 : ns;
    parking = park_tick;
    return tick_ok;
}
static void change_ticket(uint64_t t) {
    assert(!pthread_mutex_trylock(&chain->mu));
    for (uint32_t i = 0; i < chain->n; i++) {
        if (chain->ticket[i] == t) { ++chain->ticket[i]; break; }
    }
    pthread_mutex_unlock(&chain->mu);
}
static int fake_ready(uint64_t t) {
    word('I'); word(t);
    if (mutate_ready) { --mutate_ready; change_ticket(t); }
    return t <= ready_through;
}
static int fake_wait(uint64_t t, uint64_t ns) {
    word('B'); word(t); word(ns);
    clock_ns += ns < wait_ns ? ns : wait_ns;
    parking = park_wait;
    if (mutate_wait) { change_ticket(t); mutate_wait = 0; }
    return wait_ns <= ns;
}

static VkSwapchainKHR create(unsigned round) {
    VkSwapchainCreateInfoKHR ci = { .minImageCount = round % 7, .imageFormat = formats[round & 1].vk,
        .imageExtent = { 64 + rnd() % 4000, 64 + rnd() % 2100 }, .imageUsage = rnd(),
        .presentMode = round % 4 };
    VkSwapchainKHR sc = NULL;
    assert(h_vkCreateSwapchainKHR(NULL, &ci, NULL, &sc) == VK_SUCCESS);
    assert(sc && sc->n == umin(umax(ci.minImageCount, 2), 4));
    for (uint32_t i = 0; i < sc->n; i++) {
        VkImage im = sc->img[i];
        assert(im->tex && im->f == fmt_of(ci.imageFormat));
        word(im->fmt); word(im->type); word(im->w); word(im->h); word(im->d);
        word(im->mips); word(im->layers); word(im->samples); word(im->serial);
        word(im->usage); word(im->swap);
    }
    uint32_t count = UINT32_MAX;
    assert(h_vkGetSwapchainImagesKHR(NULL, sc, &count, NULL) == VK_SUCCESS && count == sc->n);
    for (uint32_t k = 0; k <= 5; ++k) {
        VkImage out[6] = {0};
        count = k;
        word(h_vkGetSwapchainImagesKHR(NULL, sc, &count, out)); word(count);
        for (int i = 0; i < 6; i++) word(out[i] ? out[i]->serial : 0);
    }
    ci.imageFormat = round & 1 ? VK_FORMAT_UNDEFINED : VK_FORMAT_R8_USCALED;
    VkSwapchainKHR sentinel = sc;
    assert(h_vkCreateSwapchainKHR(NULL, &ci, NULL, &sentinel) == VK_ERROR_FORMAT_NOT_SUPPORTED && sentinel == sc);
    return sc;
}

static void state(VkSwapchainKHR sc) {
    word(sc->next);
    for (unsigned i = 0; i < sc->n; i++) { word(sc->held[i]); word(sc->ticket[i]); }
}
static void reset(void) {
    g_next_acq = 0;
    clock_ns = 1000000000 + rnd(); step_ns = 0;
    ready_through = 0; wait_ns = 1000 + rnd() % 9999;
    link_on = silent = tick_ok = mutate_ready = mutate_wait = retarget = park_tick = park_wait = parking = 0;
    chain->next = rnd() % chain->n;
    for (unsigned i = 0; i < chain->n; i++) {
        chain->held[i] = 0;
        chain->ticket[i] = 100 + rnd() % 1000 + i * 1000;
    }
}

static void acquire(unsigned round) {
    for (unsigned scenario = 0; scenario < 24; ++scenario) {
        reset();
        uint64_t budget = 2000000 + rnd() % 5000000;
        switch (scenario) {
            case 0: case 1:
                for (unsigned j = 0; j < chain->n; j++) {
                    chain->held[j] = rnd() & 1;
                    chain->ticket[j] = rnd() % 7;
                }
                ready_through = rnd() % 6;
                if (!scenario) budget = 0; else chain->held[0] = 0;
                break;
            case 2: budget = 0; break;
            case 3: budget = 0; memset(chain->held, 1, sizeof chain->held); break;
            case 4: g_next_acq = clock_ns + budget + 1; break;
            case 5: link_on = 1; break;
            case 6: link_on = silent = 1; g_next_acq = clock_ns + budget / 2; wait_ns = budget; break;
            case 7: link_on = tick_ok = 1; break;
            case 8: link_on = 1; budget = UINT64_MAX; break;
            case 9: g_next_acq = clock_ns + budget / 2; chain->ticket[1] = chain->ticket[0]; break;
            case 10: case 11:
                budget = 0; ready_through = UINT64_MAX;
                mutate_ready = scenario == 10 ? 1 : 10;
                break;
            case 12: mutate_wait = 1; break;
            case 13: budget = 3; step_ns = 1; memset(chain->held, 1, sizeof chain->held); break;
            case 14: parking = 1; break;
            case 15: park_wait = 1; wait_ns = budget + 1; break;
            case 16: link_on = park_tick = 1; break;
            case 17: clock_ns = UINT64_MAX - budget + 1; break;
            case 18: budget = UINT64_MAX; link_on = tick_ok = 1; break;
            case 19: budget = 0; ready_through = UINT64_MAX; break;
            case 20: retarget = 1; g_next_acq = clock_ns + budget / 2; break;
            case 21: for (unsigned i = 0; i < chain->n; i++) chain->ticket[i] = UINT64_MAX; break;
            case 22: link_on = silent = 1; budget = 2 * (1000000000 / fps); break;
            case 23: link_on = silent = 1; budget = 2 * (1000000000 / fps) - 1; break;
        }
        struct VkFence_T fence = { .val = UINT64_MAX };
        uint32_t idx = UINT32_MAX;
        VkResult result = h_vkAcquireNextImageKHR(NULL, chain, budget, NULL, round & 1 ? &fence : NULL, &idx);
        word(result); word(idx); word(fence.val); word(clock_ns); word(g_next_acq);
        state(chain);
        if (result != VK_SUCCESS) assert(idx == UINT32_MAX && fence.val == UINT64_MAX);
    }
}

static void present(VkSwapchainKHR second, unsigned round) {
    VkSwapchainKHR chains[2] = { chain, second };
    uint32_t indices[2] = { rnd() % chain->n, rnd() % second->n };
    VkResult results[2] = { VK_NOT_READY, VK_NOT_READY };
    VkPresentInfoKHR pi = { .swapchainCount = 2, .pSwapchains = chains,
        .pImageIndices = indices, .pResults = round & 1 ? results : NULL };
    g_ev_val = rnd(); g_n_draw += rnd(); g_n_submit += rnd(); g_mem_bytes = rnd();
    VkImage im = chain->img[indices[0]];
    crop[0] = crop[1] = 0; crop[2] = im->w; crop[3] = im->h;
    switch (round % 8) {
        case 0: crop[2] = 0; break;
        case 1: crop[0] = 1; break;
        case 2: crop[1] = 1; break;
        case 3: crop[3] = -1; break;
        case 4: crop[0] = crop[1] = 5; crop[2] = crop[3] = 30; break;
        case 5: crop[0] = -crop[2] - 1; break;
        case 6: indices[1] = UINT32_MAX; break;
        case 7: pi.swapchainCount = round & 8 ? 0 : 1; break;
    }
    word(h_vkQueuePresentKHR(NULL, &pi)); word(results[0]); word(results[1]);
    state(chain); state(second); word(g_frames); word(frames);
}

static void *release(void *arg) {
    pthread_mutex_lock(&handshake);
    while (!wake_pending) pthread_cond_wait(&wake, &handshake);
    wake_pending = 0;
    pthread_mutex_unlock(&handshake);
    if (arg) {
        pthread_mutex_lock(&chain->mu);
        parking = 1;
        pthread_mutex_unlock(&chain->mu);
        pthread_mutex_lock(&g_vk_live_mu);
        CFDictionaryApplyFunction(g_vk_live, vk_wake_swap_cb, NULL);
        pthread_mutex_unlock(&g_vk_live_mu);
    } else {
        uint32_t k = 0;
        VkPresentInfoKHR pi = { .swapchainCount = 1, .pSwapchains = &chain, .pImageIndices = &k };
        assert(h_vkQueuePresentKHR(NULL, &pi) == VK_SUCCESS);
    }
    return NULL;
}

static void blocked(int teardown, uint64_t budget) {
    reset();
    ready_through = UINT64_MAX;
    memset(chain->held, 1, sizeof chain->held);
    quiet = 1; wake_countdown = 2;
    pthread_t thread;
    assert(!pthread_create(&thread, NULL, release, teardown ? chain : NULL));
    uint32_t idx = UINT32_MAX;
    VkResult result = h_vkAcquireNextImageKHR(NULL, chain, budget, NULL, NULL, &idx);
    assert(!pthread_join(thread, NULL));
    quiet = 0;
    assert(teardown ? (result == VK_TIMEOUT && idx == UINT32_MAX) : (result == VK_SUCCESS && idx == 0));
    word(result); word(idx); state(chain);
}

int main(void) { @autoreleasepool {
    alarm(30);
    g_dev = [Device new]; g_ev = [NSObject new];
    g_vk_now_ns = fake_clock; g_vk_sleep_ns = fake_sleep;
    g_vk_link_active = fake_active; g_vk_link_silent = fake_silent; g_vk_link_wait_tick = fake_tick;
    g_vk_ticket_ready = fake_ready; g_vk_ticket_wait = fake_wait;
    for (unsigned round = 0; round < 320; ++round) {
        static const int rates[] = {30, 40, 60, 120};
        fps = rates[round % 4];
        chain = create(round);
        VkSwapchainKHR other = create(round + 3);
        acquire(round);
        present(other, round);
        blocked(0, round & 1 ? UINT64_MAX : 1000000000ull);
        blocked(1, round & 1 ? 1000000000ull : UINT64_MAX);
        h_vkDestroySwapchainKHR(NULL, chain, NULL);
        h_vkDestroySwapchainKHR(NULL, chain, NULL);
        h_vkDestroySwapchainKHR(NULL, NULL, NULL);
        h_vkDestroySwapchainKHR(NULL, other, NULL);
        assert(!live && CFDictionaryGetCount(g_vk_live) == 0);
    }
    CFRelease(g_vk_live);
    return 0;
} }
