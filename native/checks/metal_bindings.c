// SPDX-License-Identifier: MIT
// Replay synthetic command records without an encoder or a device.
#include <assert.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "nvn_obj.h"

static void emit(uint64_t v) {
    assert(fwrite(&v, sizeof v, 1, stdout) == 1);
}

static int g_nubd, g_ubd_has_alias;
static uint64_t g_ubd_sparse_gen, g_ubd_env_lo, g_ubd_env_hi;
_Atomic uint64_t g_nvn_vp_gen;
static uint64_t g_vbuf_ubd_ver, g_ubd_ver;
static uint16_t g_vbuf_ubd_clean;
static unsigned g_vbuf_dirty;
static unsigned mapping;
static int benchmark;

// Record every query, including short-circuit cases. Multiple virtual
// windows can address the same backing. Some have no contiguous span.
__attribute__((noinline)) int nvn_sparse_read_alias(uint64_t lo, uint64_t hi) {
    if (!benchmark) { emit(1); emit(lo); emit(hi); }
    return mapping && !(lo & 0x8000000) && lo < hi;
}

uint64_t nvn_sparse_backing_span(uint64_t addr, uint64_t size) {
    if (!benchmark) { emit(2); emit(addr); emit(size); }
    if (mapping == 2 || (mapping == 3 && (addr & 0x4000000))) return 0;
    if (mapping == 4) return UINT64_MAX - 7;
    return (addr & 0xffffff) + 0x20000;
}

#define passdump() 0
#define bound_tex_id(h) ((int)(h))
#define bound_handle(h) (h)
#define PD(...) ((void)0)
#define MLOG(...) ((void)0)
#include "bindings.h"

static uint64_t rng;
static uint32_t next(void) {
    rng ^= rng << 13;
    rng ^= rng >> 7;
    rng ^= rng << 17;
    return (uint32_t)(rng >> 8);
}

static void snapshot(void) {
    emit(g_args_seq);
    for (int st = 0; st < NVN_RESOURCE_STAGES; ++st) {
        emit(args_changed(st));
        emit(g_args_gen[st]); emit(g_args_bind_gen[st]); emit(g_args_ngen[st]);
        emit(g_args_other_gen[st]); emit(g_args_ugen[st]); emit(g_args_ubd_ugen[st]);
        emit(g_cbsize_gen[st]); emit(g_ssbo_gen[st]);
        emit(g_tex_gen[st]); emit(g_samp_gen[st]); emit(S.ubo_set[st]);
    }
    // These arrays have no padding or host pointers.
#define BLOCK(array) assert(fwrite(array, sizeof array, 1, stdout) == 1)
    BLOCK(S.vbuf);
    emit(g_vbuf_dirty); emit(g_vbuf_unaligned_mask); emit(g_vbuf_ubd_clean);
    BLOCK(S.ubo); BLOCK(S.ssbo); BLOCK(S.tex); BLOCK(S.samp);
    BLOCK(g_ubo_sgen); BLOCK(g_ssbo_sgen); BLOCK(g_tex_sgen); BLOCK(g_samp_sgen);
#undef BLOCK
}

static void slots(uint64_t base, unsigned seed) {
    static const uint64_t sizes[] = {0, 1, 31, 255, 256, 257, 512, 4096,
        UINT32_MAX, UINT64_MAX - 255, UINT64_MAX - 254, UINT64_MAX};
    for (int k = 0; k < 160; ++k) {
        int st = next() % 7, reg = next() % 16;
        uint64_t addr = base + ((uint64_t)(next() % 16) << 24) + (next() % 128) * 256;
        if (k % 19 == 0) addr = UINT64_MAX - next() % 256;
        if (k % 13 == 0) addr = 0;
        uint64_t size = sizes[next() % (sizeof sizes / sizeof *sizes)];
        if (k % 41 == 0) st = k ? 7 : -1;
        if (k % 31 == 0) reg = k ? -1 : 16;
        p_bind_buf buf = {st, reg, addr, size};
        p_bind_ubo_small small = {(uint16_t)st, (uint16_t)reg, (uint32_t)size, addr};
        unsigned op = k % 4 < 2 ? OP_BIND_UBO : k % 4 == 2 ? OP_BIND_UBO_SMALL : OP_BIND_SSBO;
        const void *record = op == OP_BIND_UBO_SMALL ? (const void *)&small : (const void *)&buf;
        replay(op, record);
        uint64_t seq = g_args_seq;
        replay(op, record);
        assert(seq == g_args_seq);
        emit(seq);
        if (k == 80 && (seed & 1)) ++g_nvn_vp_gen;
    }
}

static void handles(void) {
    for (unsigned k = 0; k < 64; ++k) {
        unsigned op = k & 1 ? OP_BIND_SAMP : OP_BIND_TEX;
        int limit = op == OP_BIND_SAMP ? 128 : NTEX;
        int n = next() % 33;
        int st = next() % NVN_RESOURCE_STAGES;
        int first = k % 3 ? (int)(next() % limit) : limit - n;
        if (k % 19 == 0) first = -1;
        if (k % 17 == 0) st = k ? -1 : 7;
        if (k % 5 == 0) {
            p_bind_tex1 single = {st, first, 0xabc0000000000000ull | next()};
            replay(OP_BIND_TEX1, &single);
            single.h ^= 1ull << 52;
            uint64_t seq = g_args_seq;
            replay(OP_BIND_TEX1, &single);
            assert(g_args_seq == seq);
        }
        uint64_t fresh[32];
        p_bind_handles b = {.stage = st, .first = first, .n = n, .defer = (int)(k % 3 == 0),
                            .src = (uintptr_t)fresh};
        for (int i = 0; i < n; ++i) {
            fresh[i] = ((uint64_t)next() << 32) | i;
            b.h[i] = next();
        }
        replay(op, &b);
        if (b.defer) assert(!memcmp(b.h, fresh, n * sizeof *fresh));
        uint64_t seq = g_args_seq;
        replay(op, &b);
        assert(g_args_seq == seq);
        if (n) {
            unsigned changed = next() % n;
            if (b.defer) fresh[changed] ^= 1;
            else b.h[changed] ^= 1;
            replay(op, &b);
        }
        emit(g_args_seq);
    }
}

static void vertices(uint64_t base, unsigned seed) {
    g_ubd_ver = seed + 1;
    for (unsigned k = 0; k < 32; ++k) {
        unsigned first = next() % 16;
        int n = 1 + next() % (16 - first);
        p_bind_vbuf b = {.first = (int)first, .n = n};
        g_vbuf_dirty = next() & 0xffff;
        g_vbuf_ubd_clean = (uint16_t)next();
        g_vbuf_unaligned_mask = next() & 0x1ffff;
        g_vbuf_ubd_ver = g_ubd_ver + (k % 3 == 0);
        for (int i = 0; i < n; ++i) {
            uint64_t addr = base + next() % 32768;
            if (next() % 5 == 0) addr = UINT64_MAX - (next() % 16);
            if (next() % 7 == 0) addr = 0;
            b.r[i] = (NVNbufferRange){addr, next() % 4 ? next() % 4096 : 0};
        }
        replay(OP_BIND_VBUF, &b);
        emit(g_vbuf_dirty); emit(g_vbuf_unaligned_mask); emit(g_vbuf_ubd_clean);
        g_vbuf_dirty = 0;
        p_bind_vbuf1 one = {first, (uint32_t)b.r[0].size, b.r[0].address};
        replay(OP_BIND_VBUF1, &one);
        assert(!g_vbuf_dirty);
        one.addr ^= 1;
        replay(OP_BIND_VBUF1, &one);
        assert(g_vbuf_dirty == (1u << first));
        emit(g_vbuf_unaligned_mask); emit(g_vbuf_ubd_clean);
        state_vbuf_range(first, (NVNbufferRange){one.addr, UINT64_MAX});
        emit(g_vbuf_unaligned_mask); emit(g_vbuf_ubd_clean);
    }
}

static void session(unsigned seed) {
    const uint64_t base = 0x7000000000ull + ((uint64_t)seed << 32);
    rng = 0x51bfad12407ac67ull + seed;
    mapping = seed % 5;
    g_nubd = (seed % 4) ? 1 : 0;
    g_ubd_has_alias = seed % 7 == 0;
    g_ubd_sparse_gen = g_nvn_vp_gen = seed + 1;
    g_ubd_env_lo = base + 256;
    g_ubd_env_hi = base + 16384;
    memset(&S, 0, sizeof S);
    args_dirty_all();
    cbsize_dirty_all();
    for (int st = 0; st < NVN_RESOURCE_STAGES; ++st) g_args_wrote[st] = g_args_seq;
    slots(base, seed);
    handles();
    vertices(base, seed);
    emit(ubd_sparse_fast_ok());
    snapshot();

    // Model a queue restore, including a nonzero slot outside the set mask.
    S.ubo[6][15] = (p_bind_buf){6, 15, base + 128, 255};
    S.ubo_set[6] &= 0x7fff;
    for (int k = 0; k < 16; ++k) {
        uint64_t lo = base + (next() % 128) * 256;
        if (k % 5 == 0) lo += 0x4000000;
        uint64_t hi = lo + next() % 1024;
        if (k == 0) hi = lo;
        if (k == 1) hi = lo - 1;
        if (k == 2) { lo = 0; hi = UINT64_MAX; }
        if (k == 3) { lo = UINT64_MAX - 1; hi = UINT64_MAX; }
        emit(ubd_dirty(lo, hi));
        emit(g_args_seq);
    }
    uint64_t los[4096], his[4096];
    int n = seed % 11 == 0 ? 4096 : 1 + next() % 128;
    for (int i = 0; i < n; ++i) {
        los[i] = base + (uint64_t)i * 512 + next() % 256;
        his[i] = los[i] + 1 + next() % 256;
    }
    ubd_dirty_ranges(NULL, NULL, 0);
    ubd_dirty_ranges(NULL, NULL, -1);
    ubd_dirty_ranges(los, his, 1);
    emit(g_args_seq);
    ubd_dirty_ranges(los, his, n);
    snapshot();
}

static void edges(void) {
    memset(&S, 0, sizeof S);
    mapping = 0;
    g_nubd = 1;
    g_ubd_has_alias = 0;
    g_ubd_sparse_gen = g_nvn_vp_gen = 2;
    g_ubd_env_lo = 0x2000; g_ubd_env_hi = 0x2001;
    g_vbuf_ubd_ver = g_ubd_ver = 1;
    g_vbuf_unaligned_mask = g_vbuf_dirty = 0;
    p_bind_vbuf v = {.first = 0, .n = 16,
        .r = {{0x1fff, 1}, {0x1fff, 2}, {0x2000, 1}, {0x2001, 1}, {UINT64_MAX, 2}}};
    replay(OP_BIND_VBUF, &v);
    assert(g_vbuf_dirty == 0xffff && g_vbuf_ubd_clean == 0xffe9 && g_vbuf_unaligned_mask == 0x1b);
    g_vbuf_dirty = 0;
    replay(OP_BIND_VBUF, &v);
    assert(g_vbuf_dirty == 0xffff);
    p_bind_buf b = {0, 0, 0, 0};
    uint64_t seq = g_args_seq;
    replay(OP_BIND_UBO, &b);
    assert(g_args_seq == seq && S.ubo_set[0] == 1);
    b.addr = 0x2000;
    replay(OP_BIND_UBO, &b);
    assert(g_args_ubd_ugen[0] == g_args_seq);
    assert(ubd_dirty(0x2000, 0x2001));
    assert(!ubd_dirty(0x2001, 0x2002));
    b.size = 1;
    replay(OP_BIND_UBO, &b);
    assert(ubd_dirty(0x20ff, 0x2100));
    assert(!ubd_dirty(0x2100, 0x2101));
    mapping = 1;
    assert(ubd_dirty(0x1002000, 0x1002001));
    assert(!ubd_dirty(0x1002100, 0x1002101));
    mapping = 3;
    assert(ubd_dirty(0x4003000, 0x4003001));
    mapping = 0;
    b.index = 15;
    replay(OP_BIND_UBO, &b);
    g_args_seq = UINT64_MAX;
    assert(ubd_dirty(0x2000, 0x2001));
    assert(g_ubo_sgen[0][0] == 0 && g_ubo_sgen[0][15] == 1);
    S.ubo_set[0] = 0;
    assert(!ubd_dirty(0x2000, 0x2001));
    uint64_t lo = 0x20ff, hi = 0x2100;
    ubd_dirty_ranges(&lo, &hi, 1);
    assert(g_ubo_sgen[0][0] == 2 && g_ubo_sgen[0][15] == 2);
    snapshot();
}

static void bench(const char *name) {
    const uint64_t base = 0x7000000000ull;
    benchmark = 1;
    rng = 0x51bfad12407ac67ull;
    for (int st = 0; st < NVN_RESOURCE_STAGES; ++st) {
        for (int r = 0; r < 16; ++r) {
            p_bind_buf b = {st, r, base + next() % (256 * 4096), 1 + next() % 4096};
            replay(OP_BIND_UBO, &b);
        }
    }
    uint64_t los[256], his[256];
    for (int i = 0; i < 256; ++i) {
        los[i] = base + i * 4096;
        his[i] = los[i] + 409;
    }
    const unsigned writes = 100000, batches = 20000;
    unsigned hits = 0;
    uint64_t start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    for (unsigned k = 0; k < writes; ++k) hits += ubd_dirty(los[k % 256], his[k % 256]);
    uint64_t split = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    for (unsigned k = 0; k < batches; ++k) ubd_dirty_ranges(los, his, 1 + k % 256);
    uint64_t finish = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    printf("Metal bindings %s %.2f ns/write %.2f ns/batch hits=%u seq=%llu\n",
           name, (double)(split - start) / writes, (double)(finish - split) / batches,
           hits, g_args_seq);
}

int main(int argc, char **argv) {
    if (argc > 1) {
        bench(argv[1]);
        return 0;
    }
    edges();
    for (unsigned seed = 0; seed < 256; ++seed) session(seed);
    return 0;
}
