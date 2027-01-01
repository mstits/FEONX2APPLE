// SPDX-License-Identifier: MIT
// Linked twice so both implementations run on identical command shapes,
// with disjoint storage and normalized command positions in the trace.
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "nvn_obj.h"

#ifdef FEO_REFERENCE
#define mtl_exec_rest reference_exec_rest
#define run reference_run
#else
#define run port_run
#endif

static uint64_t digest;
static int g_vis_need, g_ixc_n, g_wide_n, programs_seen;
static void mix(uint64_t x) { digest = (digest ^ x) * 0x100000001b3ull; }
static void receive_program(const void *payload) {
    uint64_t value;
    memcpy(&value, payload, sizeof value);
    mix(value);
    programs_seen++;
}
static int ixc_wanted(const p_draw *d, const p_draw_idx *x) {
    return ((d ? d->prim : x->prim) & 7) != 0;
}
static void ixc_take(const p_draw *d, const p_draw_idx *x) {
    mix(d ? OP_DRAW : OP_DRAW_IDX);
    mix((uint32_t)(d ? d->prim : x->prim));
    g_ixc_n++;
}
static int wide_wanted(const p_draw_idx *x) { return x->prim & 1; }
static void wide_take(const p_draw_idx *x) {
    mix((uint32_t)x->prim);
    g_wide_n++;
}
#include "commands.h"

static uint64_t random_state;
static uint32_t next(void) {
    random_state ^= random_state << 13;
    random_state ^= random_state >> 7;
    random_state ^= random_state << 17;
    return (uint32_t)(random_state >> 8);
}

static _Alignas(8) uint8_t bytes[4 * 1024 * 1024];
static size_t used;
static uint64_t handles[4];
static void reset(unsigned skew) {
    used = skew;
    g_ret_n = 0;
    g_exec_next = g_exec_cur = bytes + used;
    mtl_exec_rest(NULL, 0);
}
static const uint8_t *record(uint32_t op, uint64_t value) {
    // Short draws take the real zero-extension path in draw[_idx]_rec.
    uint32_t n = op == OP_END ? 8 : op == OP_DRAW ? 32 : op == OP_DRAW_IDX ? 40 : 16;
    op_hdr h = { op, n };
    assert(used + n <= sizeof bytes);
    uint8_t *p = bytes + used;
    used += n;
    memcpy(p, &h, sizeof h);
    for (unsigned i = 8; i < n; i += 8) memcpy(p + i, &value, 8);
    return p;
}
static uint64_t position(const uint8_t *p) {
    return p ? (uint64_t)(p - bytes) + 1 : 0;
}

static void scalar(unsigned mask, int multi) {
    op_cursor c = {.p = g_exec_next, .ret_n = g_ret_n, .pass_multi = multi};
    memcpy(c.ret, g_ret, g_ret_n * sizeof(*g_ret));
    for (int i = 0; i < 2048; i++) {
        const uint8_t *p = NULL;
        const void *a = NULL;
        op_hdr h = {UINT32_MAX, 0};
        int ok = op_next(&c, mask & 1 ? &p : NULL, mask & 2 ? &h : NULL, mask & 4 ? &a : NULL);
        mix(ok); mix(position(c.p)); mix(c.rest_i); mix(c.ret_n); mix(c.bad);
        mix(position(p)); mix(position(a)); mix(h.op); mix(h.size);
        if (!ok) {
            assert(!p && !a && h.op == UINT32_MAX && h.size == 0);
            break;
        }
        if (p && a) assert(p + 8 == a);
    }
    for (int i = 0; i < 8; i++) mix(position(c.ret[i]));
}

static void scans(void) {
    const uint8_t *before = g_exec_next;
    g_vis_need = -1;
    vis_need_scan(g_exec_next);
    mix(g_vis_need);
    mix(csh_dispatch_ahead());
    programs_seen = g_ixc_n = g_wide_n = 0;
    programs(); mix(programs_seen);
    ixc_run(); mix(g_ixc_n);
    wide_run(); mix(g_wide_n);
    assert(g_exec_next == before);
}

static void boundaries(void) {
    reset(0);
    g_exec_next = NULL;
    scalar(7, 0);
    vis_need_scan(NULL);
    assert(g_vis_need == 1);
    g_ret_n = 9;
    vis_need_scan(record(OP_RESET_COUNTER, 1));
    assert(g_vis_need == 1);

    for (int n = 8; n <= 9; n++) {
        reset(3);
        const uint8_t *p = record(OP_RESET_COUNTER, 1);
        record(OP_END, 0);
        for (int i = 0; i < n; i++) {
            p = record(OP_CALL, (uintptr_t)p);
            record(OP_END, 0);
        }
        g_exec_next = p;
        scalar(7, 0);
        scans();
        assert(g_vis_need == (n > 8));
    }

    // A control-only loop exhausts the per-result hop budget. Explicit
    // null targets, a null handle and multi-draw stops differ in bad/rest_i.
    reset(7);
    record(OP_JUMP, (uintptr_t)g_exec_next);
    op_cursor cycle = {.p = g_exec_next};
    assert(!op_next(&cycle, NULL, NULL, NULL) && cycle.bad && cycle.p == g_exec_next);
    for (int i = 0; i < 3; i++) {
        reset(1);
        record((uint32_t[]){OP_END, OP_JUMP, OP_CALL}[i], 0);
        handles[0] = 0;
        mtl_exec_rest(handles, 1);
        scalar(7, 0);
    }
    reset(5);
    record(OP_MULTI_DRAW, 0);
    record(OP_RESET_COUNTER, 1);
    record(OP_END, 0);
    scalar(7, 0); scalar(7, 1); scans();
    assert(g_vis_need == 0);

    for (int extra = 0; extra < 2; extra++) {
        reset(0);
        for (int i = 0; i < 19999 + extra; i++) record(OP_BIND_STATE, i);
        record(OP_RESET_COUNTER, (3ull << 62) | 1);
        record(OP_END, 0);
        vis_need_scan(g_exec_next);
        assert(g_vis_need == extra);

        reset(0);
        for (int i = 0; i < 4095 + extra; i++) record(OP_BIND_TEX, i);
        record(OP_DISPATCH, 0);
        record(OP_END, 0);
        assert(csh_dispatch_ahead() == !extra);

        for (int draw = 0; draw < 2; draw++) {
            reset(0);
            for (int i = 0; i < 199999 + extra; i++) record(OP_BIND_STATE, i);
            record(draw ? OP_DRAW_IDX : OP_BIND_PROGRAM, 7);
            record(OP_END, 0);
            scans();
            assert(programs_seen == (!extra && !draw));
            assert(g_ixc_n == (!extra && draw) && g_wide_n == g_ixc_n);
        }
    }
    reset(0);
    for (int i = 0; i < WIDE_MAX + 1; i++) record(OP_DRAW_IDX, 1);
    record(OP_END, 0);
    scans();
    assert(g_ixc_n == IXC_MAX && g_wide_n == WIDE_MAX);
}

static void exhaustive(void) {
    // Every opcode in front of a dispatch and a draw conversion. Include
    // unknowns, all barrier bits, and unrelated counters with queue hints.
    for (unsigned op = 0; op <= OP_COUNT_ + 1; op++) {
        if (op == OP_CALL || op == OP_JUMP) continue;
        reset(op % 8);
        record(op, 1);
        record(OP_DRAW, 3);
        record(OP_DRAW_IDX, 5);
        record(OP_DISPATCH, 0);
        record(OP_END, 0);
        scans();
    }
    for (unsigned bit = 0; bit < 32; bit++) {
        reset(0);
        record(OP_BARRIER, 1u << bit);
        record(OP_DISPATCH, 0);
        record(OP_END, 0);
        assert(csh_dispatch_ahead() == !!((1u << bit) & CSH_BAR));
    }
    for (uint64_t hint = 0; hint < 4; hint++) {
        for (unsigned report = 0; report < 2; report++) {
            reset(0);
            record(OP_REPORT_COUNTER, (hint << 62) | 2);
            record(report ? OP_REPORT_COUNTER : OP_RESET_COUNTER, (hint << 62) | 1);
            record(OP_RESET_COUNTER, 1);
            record(OP_END, 0);
            vis_need_scan(g_exec_next);
            assert(g_vis_need == (int)report);
        }
    }
}

// Generate finite graphs of calls, jumps, caller continuations and handles.
// Some records are deliberately unaligned, as allowed by the cursor's memcpy.
static void submission(unsigned seed) {
    static const uint32_t ops[] = {
        OP_DRAW_IDX, OP_DRAW, OP_BIND_PROGRAM, OP_BIND_STATE, OP_BARRIER,
        OP_MULTI_DRAW, OP_REPORT_COUNTER, OP_RESET_COUNTER, OP_BIND_TEX,
        OP_SET_TEX_POOL, OP_DRAW_IDX, OP_BIND_PROGRAM, OP_BEGIN, OP_DISPATCH,
        OP_AS_BUILD, OP_COPY_B2B, OP_CLEAR_BUF, OP_UPDATE_UB, OP_REPORT_VALUE
    };
    reset(seed % 8);
    const uint8_t *lists[10];
    for (unsigned j = 0; j < 10; j++) {
        lists[j] = bytes + used;
        unsigned length = 2 + next() % 24;
        for (unsigned i = 0; i < length; i++) {
            if (j && i == 1 && (next() & 1)) {
                record(OP_CALL, (uintptr_t)lists[next() % j]);
                continue;
            }
            uint32_t op = ops[next() % (sizeof ops / sizeof *ops)];
            uint64_t value = next();
            if (op == OP_BARRIER) value &= next() & 1 ? CSH_BAR : 255;
            if (op == OP_REPORT_COUNTER || op == OP_RESET_COUNTER)
                value = (value << 62) | (next() % 3);
            record(op, value);
        }
        if (j && next() % 4 == 0) record(OP_JUMP, (uintptr_t)lists[next() % j]);
        else record(OP_END, 0);
    }
    g_exec_next = lists[9];
    g_ret_n = next() % 9;
    for (int i = 0; i < g_ret_n; i++) g_ret[i] = lists[next() % 8];
    for (int i = 0; i < 4; i++) handles[i] = (uintptr_t)lists[next() % 9];
    mtl_exec_rest(handles, next() % 5);
    scalar(seed % 8, 0);
    scalar(7, 1);
    scans();
}

static void workload(void) {
    reset(0);
    const uint8_t *sub = record(OP_DRAW_IDX, 7);
    record(OP_BARRIER, CSH_BAR);
    record(OP_END, 0);
    g_exec_next = bytes + used;
    unsigned n = 384 + next() % 256;
    for (unsigned i = 0; i < n; i++) {
        uint32_t code = next() % 64;
        if (!code) record(OP_CALL, (uintptr_t)sub);
        else record(code < 3 ? OP_BIND_PROGRAM : code < 5 ? OP_DRAW :
                    code < 7 ? OP_DRAW_IDX : OP_BIND_STATE, next());
    }
    record(OP_DISPATCH, 0);
    record(OP_RESET_COUNTER, 1);
    record(OP_END, 0);
}

uint64_t run(unsigned seed, int timed, uint64_t *ns) {
    random_state = seed * 0x9e3779b97f4a7c15ull;
    digest = seed;
    if (!timed) {
        if (seed == 1) { boundaries(); exhaustive(); }
        submission(seed);
    } else {
        workload();
        uint64_t start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
        for (int i = 0; i < 64; i++) {
            if (timed == 1) scans();
            else {
                op_cursor cur = {.p = g_exec_next};
                op_hdr h;
                while (op_next(&cur, NULL, &h, NULL)) mix(h.op);
            }
        }
        *ns = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start;
    }
    reset(0);
    return digest;
}

#ifndef FEO_REFERENCE
uint64_t reference_run(unsigned, int, uint64_t *);
static int compare(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

int main(int argc, char **argv) {
    if (argc == 1) {
        for (unsigned round = 1; round <= 512; round++) {
            uint64_t ref = reference_run(round, 0, NULL);
            uint64_t rust = port_run(round, 0, NULL);
            if (ref != rust) {
                fprintf(stderr, "Metal command mismatch in submission %u (%llx vs %llx)\n",
                        round, ref, rust);
                return 1;
            }
        }
        puts("Metal cursor and lookahead scans matched 512 synthetic submissions and guard cases");
        return 0;
    }
    assert(argc == 2 && !strcmp(argv[1], "bench"));
    enum { PAIRS = 200 };
    for (int mode = 1; mode <= 2; mode++) {
        uint64_t ref[PAIRS], rust[PAIRS];
        unsigned faster = 0;
        for (unsigned i = 0; i < PAIRS; i++) {
            uint64_t a, b;
            if (i & 1) {
                a = reference_run(i + 1, mode, &ref[i]);
                b = port_run(i + 1, mode, &rust[i]);
            } else {
                b = port_run(i + 1, mode, &rust[i]);
                a = reference_run(i + 1, mode, &ref[i]);
            }
            assert(a == b && ref[i] && rust[i]);
            faster += rust[i] < ref[i];
        }
        qsort(ref, PAIRS, sizeof *ref, compare);
        qsort(rust, PAIRS, sizeof *rust, compare);
        printf("Metal %s, %d pairs of 64 scans. Median CPU time %.2f us pinned, %.2f us Rust. Rust faster in %u pairs.\n",
               mode == 1 ? "bulk lookahead" : "cursor walk", PAIRS,
               (ref[99] + ref[100]) / 2000., (rust[99] + rust[100]) / 2000., faster);
    }
    return 0;
}
#endif
