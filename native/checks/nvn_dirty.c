// Differential fixture. Only the aligned arena used for open/close is read.
// The VA index and overflow tests also register synthetic numeric addresses.
#include "nvn_dirty.h"
#include <assert.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <sched.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

_Static_assert(VM_REGION_BASIC_INFO_COUNT_64 == 9 && VM_REGION_BASIC_INFO_64 == 9, "Darwin ABI");
_Static_assert(offsetof(vm_region_basic_info_data_64_t, shared) == 12 &&
               offsetof(vm_region_basic_info_data_64_t, reserved) == 16, "Darwin offsets");

static int (*fault)(void *, int, void *);
static void (*prepare)(void *, size_t);

void dm_fault_hook_register(int (*f)(void *, int, void *)) { assert(!fault); fault = f; }
void dm_guest_write_prep_register(void (*f)(void *, size_t)) { assert(!prepare); prepare = f; }
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vfprintf(stderr, fmt, args);
    va_end(args);
    abort();
}

enum { BUCKET = 1 << 21 };
static size_t pg;
static unsigned char *arena;
static _Atomic uint64_t ticks;
static int kernel_mode;
static int race;
static uint64_t trace;

uint64_t test_mach_absolute_time(void) { return atomic_fetch_add(&ticks, 31); }
kern_return_t test_mach_timebase_info(mach_timebase_info_t info) {
    *info = (mach_timebase_info_data_t){125, 3};
    return KERN_SUCCESS;
}
int test_mprotect(void *p, size_t n, int prot) {
    assert((uintptr_t)p % pg == 0 && n && n % pg == 0);
    assert(prot == PROT_READ || prot == (PROT_READ | PROT_WRITE));
    if (!race) {
        uintptr_t rel = (uintptr_t)p - (uintptr_t)arena;
        trace = trace * 131 + rel + n * 7 + prot;
    }
    return 0;
}
kern_return_t test_vm_region_64(vm_map_t task, vm_address_t *addr, vm_size_t *size,
                              vm_region_flavor_t flavor, vm_region_info_t info,
                              mach_msg_type_number_t *count, mach_port_t *object) {
    assert(task == mach_task_self() && flavor == VM_REGION_BASIC_INFO_64);
    assert(*count == VM_REGION_BASIC_INFO_COUNT_64 && !*object && *addr % pg == 0);
    if (kernel_mode == 0) return KERN_INVALID_ADDRESS;
    if (kernel_mode == 1) *addr += pg;
    *size = pg;
    vm_region_basic_info_data_64_t bi = {
        .protection = kernel_mode & 7,
        .shared = !!(kernel_mode & 8),
        .reserved = !!(kernel_mode & 16)
    };
    memcpy(info, &bi, sizeof bi);
    return KERN_SUCCESS;
}

static void stats(void) {
    int live, peak, cap, active, used;
    uint64_t adds, opened, changed, faults, preps, calls, pages, ns;
    nvn_dirty_stat(&live, &peak, &cap);
    nvn_dirty_slot_stats(&active, &used, &adds);
    nvn_dirty_open_stats(&opened, &changed);
    nvn_dirty_stats(&faults, &preps);
    nvn_dirty_mp_stats(&calls, &pages, &ns);
    assert(live == active && live <= peak && live <= used && cap == 262144);
    assert(adds == nvn_dirty_adds() && ns == calls * 31 * 125 / 3);
    printf("stats %d %d %d %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu\n",
           live, peak, used, adds, opened, changed, faults, preps, calls, pages, ns,
           nvn_dirty_log_now(), nvn_dirty_sparse_log_now(), nvn_dirty_now(),
           nvn_dirty_sparse_writes(), nvn_dirty_sparse_phys_writes(),
           nvn_dirty_shadow_writes(), nvn_dirty_own_writes(), trace);
}

static uint32_t seed = 123456;
static uint32_t sample(uint32_t n) {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    return seed % n;
}

static void pull(uint64_t *cur, uint64_t *sparse, uint64_t *add) {
    uintptr_t pages[128], ranges[64][2], base = (uintptr_t)arena;
    size_t limit = sample(129);
    int k = nvn_dirty_log_take(cur, pages, limit);
    printf(" log %llu %d", *cur, k);
    for (int j = 0; j < k; ++j) printf(" %lx", pages[j] - base);
    k = nvn_dirty_sparse_log_take(sparse, pages, limit);
    printf(" sparse %llu %d", *sparse, k);
    for (int j = 0; j < k; ++j) printf(" %lx", pages[j] - base);
    k = nvn_dirty_add_take(add, ranges, sample(65));
    printf(" add %llu %d", *add, k);
    for (int j = 0; j < k; ++j) printf(" %lx/%lx", ranges[j][0] - base, ranges[j][1] - base);
    puts("");
}

static void session(unsigned trial) {
    // Cross a 2 MiB VA bucket, including unaligned pool edges, gaps and
    // a disjoint immediate neighbor. Retire and reuse an earlier slot.
    unsigned char *a = arena + BUCKET - 5 * pg;
    unsigned char *b = a + pg * 3 + sample(pg - 1);
    const void *kept = NULL;
    uint64_t cur = 0, sparse = 0, add = 0;
    uint64_t stamp = nvn_dirty_now();
    if (trial & 1) nvn_dirty_own_thread();
    nvn_dirty_add_range(a, 4 * pg);
    nvn_dirty_add_range(b, 2 * pg + sample(2 * pg));
    nvn_dirty_add_range(a + 8 * pg, 3 * pg);
    nvn_dirty_add_range(a + 11 * pg, 2 * pg);
    const void *first = nvn_dirty_span(a, 1);
    assert(first && nvn_dirty_span(a + 3 * pg, 1) == first);
    assert(nvn_dirty_tracked(a + 8 * pg, 5 * pg) && !nvn_dirty_span(a + 8 * pg, 5 * pg));
    assert(nvn_dirty_since(a, 1, stamp));
    nvn_dirty_protect_sparse(a, 13 * pg);
    nvn_dirty_protect_shadow(b, 4 * pg);
    nvn_dirty_open(a, 13 * pg);
    b[0] ^= 1;
    prepare(a, pg);
    nvn_dirty_close();
    for (int j = 0; j < 40; ++j) {
        unsigned char *p = a + sample(pg * 14);
        size_t len = sample(pg * 5);
        int result = -1;
        kernel_mode = sample(32);
        switch (sample(13)) {
            case 0: nvn_dirty_protect(p, len); break;
            case 1: nvn_dirty_protect_shadow(p, len); break;
            case 2: nvn_dirty_protect_sparse(p, len); break;
            case 3: prepare(p, len); break;
            case 4: result = fault(p, 1, NULL); break;
            case 5: result = fault(p, 0, NULL); break;
            case 6: nvn_dirty_gpu_written((uintptr_t)p, len); break;
            case 7: nvn_dirty_note_sparse_write(); break;
            case 8: nvn_dirty_touch(); break;
            case 9: nvn_dirty_open(p, len);
                    if (len) p[sample(len)] ^= 3;
                    if (sample(2)) prepare(p, len / 2);
                    nvn_dirty_close();
                    break;
            case 10: stamp = nvn_dirty_now(); break;
            case 11: nvn_dirty_remove_range(a);
                     nvn_dirty_add_range(a, pg * (1 + sample(7))); break;
            case 12: pull(&cur, &sparse, &add); break;
        }
        uintptr_t x = (uintptr_t)p, hit = 0;
        uintptr_t excluded[2][2] = {{x, x + 1}, {x + pg * 2, x + pg * 3}};
        int cached = nvn_dirty_since_cached(&kept, p, len, stamp);
        size_t n = nvn_dirty_since_except(kept, p, len, stamp, excluded, sample(3), &hit);
        printf("%u/%d %d %d %d %d %d %d %llu %zu %lx\n", trial, j, result, cached,
               nvn_dirty_since(p, len, stamp), nvn_dirty_since_span(first, p, len, stamp),
               nvn_dirty_tracked(p, len), kept == nvn_dirty_span(p, len), nvn_dirty_span_gen(kept),
               n, hit ? hit - (uintptr_t)a : 0);
    }
    pull(&cur, &sparse, &add);
    stats();
    nvn_dirty_remove_range(b);
    nvn_dirty_remove_range(b);
    nvn_dirty_teardown();
    assert(!nvn_dirty_tracked(a, 1) && !nvn_dirty_log_now() && !nvn_dirty_sparse_log_now());
    stats();
}

static void boundaries(void) {
    // A deterministic diagnostic string, including every truncation length.
    void *a = (void *)(uintptr_t)0x22000000;
    nvn_dirty_add_range(a, 2 * pg);
    nvn_dirty_add_range((char *)a + 15, pg);
    const void *kept = nvn_dirty_span(a, 1);
    for (kernel_mode = 0; kernel_mode < 32; ++kernel_mode) {
        if (kernel_mode & 1) nvn_dirty_protect(a, 1);
        else prepare(a, 1);
        char buf[192];
        for (size_t len = 0; len <= sizeof buf; ++len) {
            memset(buf, 1, sizeof buf);
            nvn_dirty_describe(a, kept, buf, len);
            if (len) { assert(memchr(buf, 0, len)); puts(buf); }
            if (len < sizeof buf) assert(buf[len] == 1);
        }
        printf("fault %d\n", fault((void *)(uintptr_t)0x33000000, 1, NULL));
        nvn_dirty_describe((void *)(uintptr_t)0x33000000, kept, buf, sizeof buf);
        puts(buf);
    }
    nvn_dirty_teardown();
    trace = 0;

    // More than one directory chunk and one block. Exercise 257 large or
    // out-of-directory ranges, then leave fallback mode by retiring them.
    uintptr_t base = (uintptr_t)arena;
    for (unsigned i = 0; i < 1101; ++i) nvn_dirty_add_range(arena + i * 16, 64);
    nvn_dirty_add_range(arena + BUCKET, 64 << 20);
    for (unsigned i = 0; i < 257; ++i)
        nvn_dirty_add_range((void *)((1ul << 48) + i * pg), pg);
    assert(nvn_dirty_tracked(arena + BUCKET, 64 << 20));
    nvn_dirty_protect_sparse(arena, 2 * pg);
    assert(fault(arena, 1, NULL));
    stats();
    for (unsigned i = 0; i < 257; ++i)
        nvn_dirty_remove_range((void *)((1ul << 48) + i * pg));
    nvn_dirty_remove_range(arena + BUCKET);
    nvn_dirty_gpu_written(base, pg);
    for (unsigned i = 0; i < 1101; ++i) nvn_dirty_remove_range(arena + i * 16);
    uint64_t cur = 0, sparse = 0, add = 0;
    pull(&cur, &sparse, &add);
    stats();
    nvn_dirty_teardown();

    nvn_dirty_add_range(arena, pg);
    nvn_dirty_protect_sparse(arena, 1);
    for (unsigned i = 0; i < 4097; ++i) nvn_dirty_gpu_written(base, pg);
    uintptr_t pages[4096];
    cur = sparse = 0;
    assert(nvn_dirty_sparse_log_take(&sparse, pages, 4096) == -1 && sparse == 4097);
    assert(nvn_dirty_log_take(&cur, pages, 4096) == -1 && cur == 4097);
    cur = sparse = 1;
    assert(nvn_dirty_sparse_log_take(&sparse, pages, 4096) == 4096);
    assert(nvn_dirty_log_take(&cur, pages, 4096) == 4096);
    for (unsigned i = 0; i < 4096; ++i) assert(pages[i] == base);
    assert(nvn_dirty_since(NULL, 0, 1) == 0 && nvn_dirty_span_gen(NULL) == 0);
    assert(nvn_dirty_since((void *)(UINTPTR_MAX - 2), 32, 1) == 1);
    assert(!nvn_dirty_span(arena, 0));
#ifdef FEO_HOST
    assert(nvn_dirty_since_except(NULL, (void *)(UINTPTR_MAX - 2), 32, 1, NULL, 0, NULL) == SIZE_MAX);
#endif
    stats();
    nvn_dirty_teardown();
}

static atomic_bool stop;
static atomic_uint entered;
static void *reader(void *arg) {
    const void *kept = NULL;
    uintptr_t kind = (uintptr_t)arg;
    atomic_fetch_add(&entered, 1);
    for (unsigned i = 0; !atomic_load(&stop); ++i) {
        unsigned char *p = arena + pg * (i % 24);
        if (kind == 0) prepare(p, 3 * pg);
        if (kind == 1) fault(p, 1, NULL);
        if (kind == 2) {
            nvn_dirty_since_cached(&kept, p, 2 * pg, nvn_dirty_now());
            nvn_dirty_since_except(kept, p, 1, 0, NULL, 0, NULL);
        }
    }
    return NULL;
}
static void concurrency(void) {
    // Counts are scheduling-dependent here. Assert invariants on both sides.
    race = 1;
    kernel_mode = 3;
    pthread_t th[3];
    for (uintptr_t i = 0; i < 3; ++i)
        assert(!pthread_create(&th[i], NULL, reader, (void *)i));
    while (atomic_load(&entered) != 3) sched_yield();
    for (unsigned i = 0; i < 2000; ++i) {
        unsigned char *p = arena + pg * (i % 5);
        size_t len = pg * (1 + i % 20);
        nvn_dirty_add_range(p, len);
        nvn_dirty_protect_shadow(p, len);
        assert(nvn_dirty_tracked(p, len));
        if (!(i % 8)) { nvn_dirty_open(p, len); nvn_dirty_close(); }
        nvn_dirty_remove_range(p);
        assert(!nvn_dirty_tracked(p, len));
    }
    atomic_store(&stop, 1);
    for (int i = 0; i < 3; ++i) assert(!pthread_join(th[i], NULL));
    nvn_dirty_teardown();
}

int main(void) {
    alarm(60);
#ifdef FEO_HOST
    extern void feo_nvn_dirty_init(void);
    extern void test_lapped_writer(void);
    feo_nvn_dirty_init();
    feo_nvn_dirty_init();
    test_lapped_writer();
#endif
    assert(fault && prepare);
    pg = getpagesize();
    assert(!posix_memalign((void **)&arena, BUCKET, 2 * BUCKET));
    memset(arena, 0, 2 * BUCKET);
    for (unsigned i = 0; i < 256; ++i) session(i);
    boundaries();
    concurrency();
    free(arena);
}
