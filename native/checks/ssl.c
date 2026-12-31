// Exercise both Mach-O tables on process-local buffers. The pinned guest
// declarations supply the function types and the expected metadata.
#include <assert.h>
#include "hle_ssl.c"

enum { SERVICES = 79, ROUNDS = 256, SLOTS = 6 };
extern const hle_force_ent feo_ssl_services[SERVICES];

static unsigned trial;
// Use allocated storage so each slot can take the guest output's effective
// type, whether it is a 32-bit count, a result, or a 64-bit object ID.
static uint64_t *storage;
typedef struct {
    unsigned entries, queries;
    const char *backend;
    uintptr_t args[SLOTS];
    uint64_t outputs[SLOTS];
    uint32_t result;
} Trace;
static Trace trace;

int dm_guest_as_contains(uintptr_t address) {
    ++trace.entries;
    assert(address && trace.entries == 1);
    return trial & 1; // alternate host and guarded stacks
}

dm_net_mode_t dm_net_mode(void) {
    ++trace.queries;
    return (dm_net_mode_t)(trial % 3);
}

static uint64_t scalar(unsigned slot) {
    static const uint64_t edges[] = {0, 1, INT32_MAX, UINT32_MAX, 1ULL << 32, UINT64_MAX};
    if (trial < 6) return edges[(trial + slot) % SLOTS];
    return (trial * 0x9e3779b97f4a7c15ULL) ^ ((slot + 1) * 0xabcd0123ULL);
}

static void *pointer(unsigned slot) {
    if (trial >= 6 && (trial & (1u << slot))) return NULL;
    return &storage[slot];
}

static uintptr_t io_count(int *out) {
    if (!out) return 0;
    uintptr_t addr = (uintptr_t)out;
    bool private_count = addr < (uintptr_t)storage || addr >= (uintptr_t)(storage + SLOTS);
    if (private_count) assert(*out == 0);
    if (!(trial & 8)) *out = (int)scalar(5);
    return private_count ? UINTPTR_MAX : addr;
}

static uint32_t record(const char *name, const uintptr_t *args) {
    assert(trace.entries == 1 && !trace.backend);
    trace.backend = name;
    memcpy(trace.args, args, sizeof trace.args);
    return trial & 4 ? (uint32_t)scalar(3) : 0;
}
#include "record.h"

static void reset(void) {
    memset(&trace, 0, sizeof trace);
    memset(storage, (int)(0x80 | trial), sizeof trace.outputs);
}

static void compare(unsigned index, const hle_force_ent *expected, const Trace *first) {
    const hle_force_ent *actual = &feo_ssl_services[index];
    assert(!actual->to && actual->fn && !strcmp(expected->name, actual->name));
    assert(!strcmp(expected->why, actual->why));
    if (first->entries != 1 || trace.entries != 1 || first->queries != trace.queries ||
        first->backend != trace.backend || first->result != trace.result ||
        memcmp(first->args, trace.args, sizeof trace.args) ||
        memcmp(first->outputs, storage, sizeof trace.outputs)) {
        fprintf(stderr, "SSL dispatch mismatch in %s, trial %u\n", expected->name, trial);
        abort();
    }
}

#define VALUE(expr) ((uint32_t)(expr))
#define DISCARD(expr) ((expr), 0u)
#define CHECK(i, method, result_of, ...) do {                                     \
    const hle_force_ent *original = &hle_force_##method;                            \
    __typeof__(method) *reference = original->fn;                                   \
    __typeof__(method) *rust = feo_ssl_services[i].fn;                              \
    reset();                                                                       \
    trace.result = result_of(reference(__VA_ARGS__));                               \
    memcpy(trace.outputs, storage, sizeof trace.outputs);                           \
    Trace first = trace;                                                           \
    reset();                                                                       \
    trace.result = result_of(rust(__VA_ARGS__));                                    \
    compare(i, original, &first);                                                  \
} while (0)

void compare_dispatch(void) {
    unsigned long bytes = 0;
    const uint8_t *section = getsectiondata(DM_HOST_IMAGE, "__DATA", "swforce", &bytes);
    assert(section && bytes == 2 * sizeof feo_ssl_services);
    assert((uintptr_t)feo_ssl_services >= (uintptr_t)section);
    assert((uintptr_t)(feo_ssl_services + SERVICES) <= (uintptr_t)section + bytes);
    storage = malloc(sizeof trace.outputs);
    assert(storage);
    for (trial = 0; trial < ROUNDS; ++trial) {
#include "calls.h"
    }
    free(storage);
    printf("SSL dispatch matched %d registrations over %d synthetic rounds (%d calls per side)\n",
           SERVICES, ROUNDS, SERVICES * ROUNDS);
}
