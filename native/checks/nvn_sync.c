// SPDX-License-Identifier: MIT
// Synthetic sync backends with deterministic time, real pinned control and
// command allocators, synthetic guest pools. Both runs use identical addresses.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdatomic.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_queue.h"

_Static_assert(sizeof(cmd_t) == 152 && offsetof(cmd_t, cmd_size) == 88, "command");
_Static_assert(offsetof(cmd_t, ctl_q) == 112 && offsetof(cmd_t, rec_id) == 144, "control");
_Static_assert(sizeof(sync_t) == 16 && offsetof(ev_t, val) == 8 && offsetof(pool_t, mem) == 8, "sync");
_Static_assert(OP_WAIT_SYNC == 57 && OP_WAIT_EVENT == 56 && OP_FENCE_SYNC == 42, "sync ops");
_Static_assert(OP_REPORT_COUNTER == 5 && OP_RESET_COUNTER == 37 && OP_SIGNAL_EVENT == 4, "events");
_Static_assert(OP_COPY_B2B == 6 && OP_UPDATE_UB == 7, "memory ops");

static unsigned trial;
static int compare;
static uint8_t trace[512 << 10];
static size_t cursor, limit;
static void record(const void *p, size_t n, const char *name) {
    assert(n <= sizeof trace - cursor);
    if (!compare) memcpy(trace + cursor, p, n);
    else if (cursor + n > limit || memcmp(trace + cursor, p, n)) {
        size_t i = 0;
        while (i < n && trace[cursor + i] == ((const uint8_t *)p)[i]) ++i;
        fprintf(stderr, "NVN sync trial %u: %s differs at %zu (trace %zu)\n", trial, name, i, cursor);
        abort();
    }
    cursor += n;
}
#define SAVE(x) do { __auto_type answer = (x); record(&answer, sizeof answer, #x); } while (0)
#define BYTES(x) record(&(x), sizeof(x), #x)
static uint32_t seed;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static uint64_t ticks;
static int waiting, ready, completes, acquired, blocked;
static void *published;
static uint64_t gl_point;
static int valid, origin, exportable;
static void *queue_data;
static uint32_t word;
static struct {
    uint64_t before;
    _Alignas(8) NVNsync sync;
    uint64_t guard;
    _Alignas(8) NVNcommandBuffer cmd;
    uint64_t after;
    pool_t pool;
    ev_t event;
    uint8_t commands[65536], controls[32768], uniform[8192];
    _Alignas(8) op_hdr extra[2];
    uint64_t entries[3];
} guest;
static _Alignas(8) uint8_t segment[256 << 10];
static NVNsync *s = &guest.sync;
static NVNcommandBuffer *c = &guest.cmd;

uint64_t now_ns(void) { return ticks += 200000001; }
void dm_log(const char *fmt, ...) {
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    assert(n > 0 && (size_t)n < sizeof line);
    record(line, (size_t)n + 1, "dm_log");
}
void dm_thread_native_wait(int enter) {
    assert(enter != waiting);
    waiting = enter;
    SAVE(enter);
}
uint64_t dm_nvn_frame_count(void) { return trial; }
static void vpool_taken(const pool_t *p) { SAVE(p); }
void nvn_sync_release(sync_t *o) {
    SAVE(o); SAVE(o->magic); o->fenced = 0;
}
void nvn_sync_record(sync_t *o) {
    SAVE(o); o->fenced = NVN_SYNC_RECORDED;
}
void nvn_queue_fence(queue_t *q, sync_t *o) {
    SAVE(q); SAVE(o); o->fenced = 3; o->fence = 0x7fe239a674ULL;
}
void nvn_queue_wait_sync(queue_t *q, const sync_t *o) { SAVE(q); SAVE(o); }
static int wait_backend(int kind, uint64_t serial, uint64_t timeout) {
    assert(waiting == !!timeout);
    SAVE(kind); SAVE(serial); SAVE(timeout);
    return timeout ? completes : ready;
}
int mtl_wait(uint64_t serial, uint64_t timeout) { return wait_backend(1, serial, timeout); }
int mtl_wait_acq(uint64_t serial, uint64_t timeout) { return wait_backend(2, serial, timeout); }
int nvn_sync_wait(const sync_t *o, uint64_t timeout) { SAVE(o); return wait_backend(3, o->fence, timeout); }
int dm_gl_wait_serial(uint64_t serial, uint64_t timeout) { return wait_backend(5, serial, timeout); }
uint64_t nvn_sync_ref_acq(const sync_t *o) { SAVE(o); return acquired ? (uintptr_t)&guest : 0; }
struct acq_wait;
static int acq_wait_run(struct acq_wait *aw, uint64_t timeout, int *waited) {
    SAVE(aw); SAVE(timeout); *waited = blocked; return completes;
}
static void acq_wait_unref(struct acq_wait *aw) { SAVE(aw); }
int dm_gl_sync_serial(const void *gl, uint64_t *serial, int *from_nvn) {
    SAVE(gl); *serial = gl_point; *from_nvn = origin; return valid;
}
static int nvn_sync_gpu_point(const sync_t *o, uint64_t *serial, int *from_nvn) {
    SAVE(o); *serial = gl_point; *from_nvn = origin; return exportable;
}
void *dm_gl_sync_publish(uint64_t serial, int from_nvn) {
    SAVE(serial); SAVE(from_nvn); return published;
}

extern void feo_nvn_ctl_chunk_close(cmd_t *);
extern void feo_nvn_ctl_push(cmd_t *, uint64_t);
extern void feo_nvn_ctl_flush(cmd_t *);
#define NVN(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define NVN_NOPROTO NVN
#include "reference.inc"
#undef NVN
#undef NVN_NOPROTO
#include "accessors.inc"

#define NVN_NOPROTO(name, ret, ...) extern ret h_##name(__VA_ARGS__);
#define NVN(name, ret, ...) NVN_NOPROTO(name, ret, __VA_ARGS__) \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), #name);
#include "abi.inc"
#undef NVN
#undef NVN_NOPROTO
#define NVN_NOPROTO NVN
#define NVN(name, ret, ...) ret (*name)(__VA_ARGS__);
typedef struct {
#include "abi.inc"
} calls;
#undef NVN
#define NVN(name, ...) ref_##name,
static const calls reference = {
#include "abi.inc"
};
#undef NVN
#define NVN(name, ...) h_##name,
static const calls rust = {
#include "abi.inc"
};
#undef NVN
#undef NVN_NOPROTO
static const calls *api;

static void syncs(void) {
    NVNqueue *queue = (NVNqueue *)&queue_data;
    sync_t *o = (sync_t *)s;
    SAVE(api->nvnSyncInitialize(s, NULL));
    BYTES(*s);
    api->nvnSyncSetDebugLabel(s, "test");
    api->nvnQueueFenceSync(queue, s, 0, -1);
    SAVE(api->nvnQueueWaitSync(queue, s));
    BYTES(*s);
    int status = -1;
    void *result = &guest;
    SAVE(api->nvnSyncCreateGLSync(s, NULL));
    SAVE(api->nvnSyncCreateGLSync(s, &result));
    SAVE(result);
    SAVE(api->nvnSyncInitializeFromFencedGLSync(s, NULL, result, &status));
    SAVE(status);
    BYTES(*s);
    SAVE(api->nvnSyncInitializeFromFencedGLSync(s, NULL, result, NULL));
    const uint64_t times[] = {0, 1, 999999999, 1000000000, UINT64_MAX};
    for (unsigned kind = 0; kind < 8; ++kind) {
        o->fenced = kind;
        o->fence = ((uint64_t)next() << 32) | next();
        for (unsigned i = 0; i < 5; ++i) {
            SAVE(api->nvnSyncWait(s, times[i]));
            SAVE(atomic_load(&g_sync_ns));
            assert(!waiting);
        }
    }
    SAVE(ticks);
    api->nvnSyncFinalize(s);
    BYTES(*s);
}

static void stats(void) {
    SAVE(api->nvnCommandBufferIsRecording(c));
    SAVE(api->nvnCommandBufferGetCommandMemorySize(c));
    SAVE(api->nvnCommandBufferGetCommandMemoryFree(c));
    SAVE(api->nvnCommandBufferGetCommandMemoryUsed(c));
    SAVE(api->nvnCommandBufferGetControlMemorySize(c));
    SAVE(api->nvnCommandBufferGetControlMemoryFree(c));
    SAVE(api->nvnCommandBufferGetControlMemoryUsed(c));
    BYTES(*c);
}

static size_t next_cmd, next_ctl;
static unsigned callbacks[2];
static void callback(NVNcommandBuffer *cmd, NVNcommandBufferMemoryEvent event, size_t needed, void *data) {
    assert(cmd == c && data == &word);
    assert(event == 0 || event == 1);
    SAVE(event); SAVE(needed);
    stats();
    // A callback can decline the first request. The next request must
    // observe all state changes and can provide a new block.
    if (++callbacks[event] == 1 && (trial & 8)) return;
    if (event == NVN_COMMAND_BUFFER_MEMORY_EVENT_OUT_OF_CONTROL_MEMORY) {
        assert(next_ctl + 64 <= sizeof guest.controls);
        api->nvnCommandBufferAddControlMemory(c, guest.controls + next_ctl + (trial & 7), 32 + (trial % 17));
        next_ctl += 64;
    } else {
        if ((trial & 4) && api->nvnCommandBufferIsRecording(c)) api->nvnCommandBufferFenceSync(c, s, 0, 0);
        size_t size = (needed + 511) & ~(size_t)511;
        assert(next_cmd + size <= sizeof guest.commands);
        api->nvnCommandBufferAddCommandMemory(c, (NVNmemoryPool *)&guest.pool, next_cmd, size);
        next_cmd += size;
    }
}

static void recording(void) {
    NVNmemoryPool *pool = (NVNmemoryPool *)&guest.pool;
    NVNevent *event = (NVNevent *)&guest.event;
    SAVE(api->nvnCommandBufferInitialize(c, (NVNdevice *)&word));
    stats();
    api->nvnCommandBufferSetDebugLabel(c, NULL);
    api->nvnCommandBufferSetMemoryCallback(c, callback);
    api->nvnCommandBufferSetMemoryCallbackData(c, &word);
    api->nvnCommandBufferSetCommandMemoryCallbackEnabled(c, trial & 1);
    api->nvnCommandBufferSetControlMemoryCallbackEnabled(c, (trial >> 1) & 1);
    api->nvnCommandBufferAddControlMemory(c, NULL, SIZE_MAX);
    stats();
    api->nvnCommandBufferAddControlMemory(c, guest.controls + (trial & 7), SIZE_MAX);
    stats();
    api->nvnCommandBufferAddControlMemory(c, guest.controls + (trial & 7), trial % 33);
    api->nvnCommandBufferAddCommandMemory(c, pool, 0, 16); // missing CPU storage
    stats();
    guest.pool.mem = guest.commands;
    int empty = trial & 1;
    size_t grant = empty ? 512 : trial % 8;
    g_hostseg[0] = (hostseg_t){.mem = segment, .n = hostseg_size(CB(c), empty, grant)};
    api->nvnCommandBufferAddCommandMemory(c, empty ? NULL : pool, 0, grant);
    stats();
    const size_t grants[] = {8, 15, 40, 56, 479, 480, 504, 511, 512, 513, 1024, 4096};
    api->nvnCommandBufferAddCommandMemory(c, pool, trial & 7, grants[trial % 12]);
    stats();
    api->nvnCommandBufferCallCommands(c, 0, NULL);
    api->nvnCommandBufferCopyCommands(c, -1, NULL);
    api->nvnCommandBufferWaitSync(c, s); // before recording, written as a record
    api->nvnCommandBufferBeginRecording(c);
    if (trial % 7 == 0) api->nvnCommandBufferBeginRecording(c);
    NVNcommandHandle blank = api->nvnCommandBufferEndRecording(c);
    SAVE(blank);
    api->nvnCommandBufferBeginRecording(c);
    stats();
    // The recording may overwrite an older list whose overflow storage is
    // still lent by the allocator. It must never reclaim its own storage.
    g_hostseg[0].org_lo = (uintptr_t)guest.commands;
    g_hostseg[0].org_hi = g_hostseg[0].org_lo + sizeof guest.commands;
    g_hostseg[0].rec_id = (trial & 2) ? CB(c)->rec_id : 0;
    atomic_store(&g_hostseg_held, 1);
    api->nvnCommandBufferRestoreZCullData(c, next(), 8);
    api->nvnCommandBufferSaveZCullData(c, next(), 8);
    api->nvnCommandBufferSetStencilCullCriteria(c, -1, trial);
    api->nvnCommandBufferResetCounter(c, (NVNcounterType)next());
    api->nvnCommandBufferReportCounter(c, (NVNcounterType)next(), UINT64_MAX - trial);
    NVNcommandHandle simple = api->nvnCommandBufferEndRecording(c);
    SAVE(simple);
    SAVE(g_hostseg[0].busy);
    SAVE(atomic_load(&g_hostseg_held));
    api->nvnCommandBufferBeginRecording(c);
    api->nvnCommandBufferFenceSync(c, s, 0, -1);
    SAVE(api->nvnSyncWait(s, UINT64_MAX));
    api->nvnCommandBufferWaitEvent(c, event, 1, next());
    api->nvnCommandBufferSignalEvent(c, event, trial & 1, 0, trial, next());
    api->nvnCommandBufferCopyBufferToBuffer(c, UINT64_MAX, next(), SIZE_MAX - trial, -1);
    api->nvnCommandBufferWaitSync(c, s);
    api->nvnCommandBufferWaitSync(c, (const NVNsync *)((const uint8_t *)s + 1));
    stats();
    size_t lens[] = {0, 1, 479, 480, 481, 487, 488, 489, 512, 768, 8192, next() % 8192};
    size_t len = lens[(trial / 3) % 12];
    api->nvnCommandBufferUpdateUniformBuffer(c, UINT64_MAX - 31, 128, (int)next(), len, guest.uniform);
    stats();
    NVNcommandHandle multi = api->nvnCommandBufferEndRecording(c);
    SAVE(multi);
    stats();

    api->nvnCommandBufferBeginRecording(c);
    // Copy the entire record including opcode zero and its statistics.
    // CTL_ONE reads the true length from the record header. An unsupported
    // entry kind must stop the iterator without copying subsequent entries.
    guest.extra[0] = (op_hdr){0, 16};
    guest.entries[0] = ctl_e(CTL_CHUNK, guest.extra, CTL_ONE) | CTL_LAST;
    guest.entries[1] = 0;
    guest.entries[2] = ctl_e(CTL_LINK, guest.entries, 0);
    NVNcommandHandle one = (uintptr_t)(guest.entries + ((trial & 1) ? 2 : 0));
    NVNcommandHandle unknown = (uintptr_t)&guest.entries[1];
    uint64_t invalid = (trial & 1) ? 0 : (UINT64_C(1) << 52);
    NVNcommandHandle handles[] = {blank, simple, simple, multi, invalid, 3, one, unknown};
    api->nvnCommandBufferCallCommands(c, 0, NULL);
    api->nvnCommandBufferCallCommands(c, 8, handles);
    stats();
    api->nvnCommandBufferCopyCommands(c, 8, handles);
    SAVE(api->nvnCommandBufferEndRecording(c));
    stats();
    api->nvnCommandBufferSetMemoryCallback(c, NULL);
    api->nvnCommandBufferFinalize(c);
    BYTES(*c);
    assert(g_nhostseg == 1);
    SAVE(g_hostseg[0].busy);
    SAVE(atomic_load(&g_hostseg_held));
    BYTES(g_cs);
    BYTES(guest);
}

static void decline(NVNcommandBuffer *cmd, NVNcommandBufferMemoryEvent event, size_t needed, void *data) {
    assert(cmd == c && data == NULL && event == 1);
    SAVE(needed);
    ++callbacks[1];
}

// No block supplied, either with no callback or after two declined requests.
// The harness owns the only list and can free its borrowed block at the end.
static void borrowed_control(void) {
    callbacks[1] = 0;
    SAVE(api->nvnCommandBufferInitialize(c, NULL));
    if (trial & 1) api->nvnCommandBufferSetMemoryCallback(c, decline);
    api->nvnCommandBufferBeginRecording(c);
    api->nvnCommandBufferWaitSync(c, s);
    api->nvnCommandBufferWaitSync(c, s);
    api->nvnCommandBufferAddControlMemory(c, guest.controls, 7);
    NVNcommandHandle list = api->nvnCommandBufferEndRecording(c);
    assert(CB(c)->ctl_mem == (uint8_t *)(uintptr_t)list);
    assert(callbacks[1] == (trial & 1 ? 2u : 0u));
    SAVE(api->nvnCommandBufferGetControlMemorySize(c));
    SAVE(api->nvnCommandBufferGetControlMemoryUsed(c));
    record(CB(c)->ctl_mem, CB(c)->ctl_used, "borrowed control");
    api->nvnCommandBufferFinalize(c);
    free((void *)(uintptr_t)list);
}

static void exercise(const calls *side) {
    api = side;
    compare = side == &rust;
    cursor = 0;
    seed = trial ^ 0x25cb7301;
    memset(&guest, (int)(next() >> 24), sizeof guest);
    memset(&g_cs, 0, sizeof g_cs);
    g_cs.on = trial & 1;
    guest.pool = (pool_t){0};
    guest.event.val = &word;
    for (size_t i = 0; i < sizeof guest.uniform; ++i) guest.uniform[i] = next() >> 24;
    next_ctl = 256;
    next_cmd = 8192;
    callbacks[0] = callbacks[1] = 0;
    atomic_store(&g_hostseg_held, 0);
    atomic_store(&g_sync_ns, 0);
    ticks = (trial & 1) ? UINT64_MAX - 250000 : 0;
    ready = trial & 1;
    completes = trial & 2;
    acquired = !(trial & 4);
    blocked = trial & 8;
    published = trial & 16 ? &word : NULL;
    exportable = trial & 32;
    valid = trial & 64;
    origin = (trial >> 7) & 1;
    gl_point = UINT64_MAX - next();
    syncs();
    recording();
    borrowed_control();
}

int main(void) {
    // Prime the shared allocator's first-grant log, using a reusable block.
    hostseg_t storage = {.mem = segment, .n = HOSTSEG_SZ};
    g_hostseg = &storage;
    g_nhostseg = g_caphostseg = 1;
    assert(hostseg_take(NULL, HOSTSEG_SZ, NULL, 0) == segment);
    cs_dump();
    for (trial = 0; trial < 256; ++trial) {
        exercise(&reference);
        limit = cursor;
        exercise(&rust);
        assert(cursor == limit);
    }
    puts("NVN sync and command lists matched 39 handlers across 256 synthetic rounds");
}
