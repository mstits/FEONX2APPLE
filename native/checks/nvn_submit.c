// SPDX-License-Identifier: MIT
// Compare the pinned NVN submission entry and its Rust replacement. The
// scheduler spy observes ordering, count and handle identity on each call.
#include <assert.h>
#include <limits.h>
#include <stdio.h>
#include "nvn_protos.h"
#include "nvn_queue.h"

_Static_assert(offsetof(queue_t, submits) == 16, "NVN queue counter offset");
_Static_assert(sizeof(NVNcommandHandle) == sizeof(uint64_t), "NVN handle size");

typedef struct {
    uint64_t before;
    queue_t queue;
    uint64_t after;
} guarded_queue;

static struct {
    int parking, phase;
    uint64_t counter;
    queue_t *queue;
    int count;
    const uint64_t *handles;
} step;

int dm_teardown_is_parking(void) {
    assert(step.phase == 0);
    if (step.queue) assert(step.queue->submits == step.counter);
    step.phase = 1;
    return step.parking;
}
void dm_teardown_check_current_thread(void) {
    assert(step.phase == 1 && step.parking);
    if (step.queue) assert(step.queue->submits == step.counter);
    step.phase = 2;
}
void nvn_queue_submit(queue_t *q, int n, const uint64_t *handles) {
    assert(step.phase == 1 && !step.parking);
    assert(q == step.queue && n == step.count && handles == step.handles);
    assert(q->submits == step.counter + 1);
    // Any scheduler modifications must survive the return to the caller.
    q->serial ^= q->submits;
    step.phase = 3;
}

#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"

static void invoke(NVNT_nvnQueueSubmitCommands fn, guarded_queue *g, int parking,
                   int count, const uint64_t *handles) {
    step.parking = parking;
    step.phase = 0;
    step.counter = g ? g->queue.submits : 0;
    step.queue = g ? &g->queue : NULL;
    step.count = count;
    step.handles = handles;
    fn((NVNqueue *)step.queue, count, handles);
    assert(step.phase == (parking ? 2 : 3));
}

int main(void) {
    uint64_t seed = UINT64_C(0x4f982d2a76201be5);
    static const int counts[] = {0, 1, -1, 2, 4, INT_MIN, INT_MAX, 8};
    for (unsigned round = 0; round < 256; ++round) {
        uint64_t commands[8];
        for (int i = 0; i < 8; ++i) {
            seed = seed * UINT64_C(6364136223846793005) + 1;
            commands[i] = seed;
        }
        guarded_queue ref, port;
        memset(&ref, (int)(seed >> 56), sizeof ref);
        ref.queue.submits = (round & 1) ? seed : UINT64_MAX - round % 4;
        memcpy(&port, &ref, sizeof ref);
        // Alternate pending and active submissions on one queue. Counts
        // outside the usable range are forwarded verbatim to the mock.
        for (unsigned i = 0; i < 8; ++i) {
            int parking = (round >> i) & 1 ? (i & 1 ? -1 : 1) : 0;
            int n = counts[(round + i) % 8];
            const uint64_t *handles = n >= 1 && n <= 8 ? commands : NULL;
            int missing = parking && (round & 2);
            invoke(ref_nvnQueueSubmitCommands, missing ? NULL : &ref, parking, n, handles);
            invoke(h_nvnQueueSubmitCommands, missing ? NULL : &port, parking, n, handles);
            assert(!memcmp(&ref, &port, sizeof ref));
        }
    }
    puts("NVN queue submission matched 256 synthetic lifecycles and 2048 teardown checkpoints");
}
