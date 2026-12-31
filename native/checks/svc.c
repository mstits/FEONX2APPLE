// Synthetic SVC clients. Link once against the pinned service, then against
// Rust. Normalize randomized host addresses before diffing the entire stream.
#define DM_ARM32_IMPL
#include "dm.h"
#include <assert.h>
#include <inttypes.h>
#include <stdatomic.h>
#include <stddef.h>
#include <sys/mman.h>

uint64_t svc_dispatch(int, uint64_t *, uint64_t);
void svc_guest_range(uint8_t **, size_t *);
void svc_alias_range(uint8_t **, size_t *);
void dm_guest_memory_release(int);
int dm_guest_heap_readable(uint64_t, size_t);
_Static_assert(sizeof(module_t) == 2616 && offsetof(module_t, key_page_size) == 96 &&
                   offsetof(module_t, patch_off) == 2272 && offsetof(module_t, file_image_len) == 2288 &&
                   offsetof(module_t, back_off) == 2304 && offsetof(module_t, loaded) == 2460,
               "module ABI");

enum { P = 4096, BAD = 0xd401, LIMIT = 0x10801, MIB = 1 << 20 };
static module_t image;
module_t *g_mod = &image;
int g_nmod;
struct dm_flags g_flag;
int g_is_arm32;
uint8_t *g_guest32_base;
uint32_t arm32_alloc_aux(size_t n, size_t align) {
    assert(g_is_arm32 && n == P && align == P);
    return ARM32_AUX_START;
}
static _Atomic unsigned prep, calls;
static unsigned events, waits, polls, traces, views;
static int fail_view;
static const uint8_t readonly_data[32768] = {0x88, [32767] = 0x23};
static const hle_readonly_shmem shared = {readonly_data, sizeof readonly_data};
static hle_transfer_memory transfer;
static _Alignas(16384) uint8_t module_bytes[256 * 1024];
static uintptr_t guest, heap, stack, alias;
static size_t reserve;

void hlecount_svc(int n) {
    (void)n;
    ++calls;
}
int svc_thread(int n, uint64_t *r) {
    if (n != 0x18)
        return 0;
    ++events;
    r[0] = r[1] ^ 0x187;
    return 1;
}
const hle_readonly_shmem *hle_get_readonly_shmem(uint32_t h) { return h == 0x42 ? &shared : NULL; }
uint32_t hle_new_transfer_memory(hle_transfer_memory t) {
    transfer = t;
    return 0x43;
}
int hle_get_transfer_memory(uint32_t h, hle_transfer_memory *out) {
    if (h != 0x43 || !transfer.size)
        return 0;
    *out = transfer;
    return 1;
}
void dm_guest_write_prepare(void *p, size_t n) {
    assert(p && n);
    ++prep;
}
void dm_backtrace(uint64_t fp) {
    assert(fp == (getenv("TEST_BREAK") ? 0 : 0x88));
    ++traces;
}
void dm_clock_poll(uint64_t site, const uint64_t *r) {
    assert(site == 0x1234 && r[0] == 0x42);
    ++polls;
}
void guest_clock_read_wait(void) { ++waits; }
uint64_t guest_ticks(void) { return 0xabcdef; }
uint64_t dm_entropy64(void) { return 0x2345; }
int thr_limit_used(void) { return 13; }
int dm_sdk_ounce(void) { return getenv("TEST_OUNCE") != NULL; }
int dm_ue_heap_owns(uint64_t a, uint64_t n) {
    (void)a;
    (void)n;
    return 0;
}
void gate_obs_set(int n, void (*callback)(uint64_t *, int)) {
    (void)n;
    (void)callback;
}
module_t *module_of(const void *p) {
    uintptr_t a = (uintptr_t)p, b = (uintptr_t)image.base;
    return g_nmod && a >= b + image.patch_off && a < b + image.size ? &image : NULL;
}
const uint32_t dm_exl_process_handle = 0xffff8001;
uint64_t dm_exl_rtld_base(void) { return 0x10000; }
uint64_t dm_exl_rtld_size(void) { return 3 * P; }
int dm_exl_rtld_query(uint64_t a, uint64_t *b, uint64_t *n, uint64_t *s, uint64_t *p) {
    if (a < 0x10000 || a >= 0x13000)
        return 0;
    *b = 0x10000;
    *n = 3 * P;
    *s = 3;
    *p = 5;
    return 1;
}
int dm_exl_view_source_ok(uint64_t src, uint64_t size) { return src == (uintptr_t)image.base && size == P; }
void dm_exl_code_prepare(uint64_t src) { assert(src == (uintptr_t)image.base); }
int dm_exl_view_add(uint64_t d, uint64_t s, uint64_t n) {
    assert(d == guest && dm_exl_view_source_ok(s, n));
    if (fail_view)
        return -1;
    ++views;
    return 0;
}
int dm_exl_view_remove(uint64_t d, uint64_t s, uint64_t n) {
    assert(views == 1 && d == guest && dm_exl_view_source_ok(s, n));
    --views;
    return 0;
}
int dm_host_has_shell_quit(void) { return 0; }
void dm_host_shutdown(const char *reason) {
    assert(!strcmp(reason, "svcExitProcess"));
    _exit(71);
}
void dm_teardown_park_self(void) { _exit(72); }
void dm_session_events_end_crash_exit(int code) {
    assert(code == 42);
    write(1, "crash\n", 6);
}

static uint64_t call(int svc, uint64_t a, uint64_t b, uint64_t c, uint64_t d) {
    uint64_t r[31] = {a, b, c, d};
    uint64_t rc = svc_dispatch(svc, r, 0x1234);
    assert(rc == (svc == 0x18 ? r[0] : 0));
    return r[0];
}
static uint64_t info(unsigned id) {
    uint64_t r[31] = {0, id};
    assert(!svc_dispatch(0x29, r, 0));
    assert(!r[0]);
    return r[1];
}
typedef struct {
    uint64_t base, size;
    uint32_t state, attr, perm, ipc, device, reserved;
} Info;
static Info query(uintptr_t addr) {
    uint8_t buf[42];
    memset(buf, 0xab, sizeof buf);
    uint64_t r[31] = {(uintptr_t)(buf + 1), 99, addr};
    assert(!svc_dispatch(6, r, 0) && !r[0] && !r[1]);
    Info v;
    memcpy(&v, buf + 1, sizeof v);
    assert(buf[0] == 0xab && buf[41] == 0xab && !v.ipc && !v.device && !v.reserved);
    assert(v.size && addr >= v.base && addr - v.base < v.size);
    return v;
}
static void dump(uintptr_t addr, uintptr_t base) {
    Info v = query(addr);
    printf(" %llx/%llx/%x/%x/%x", v.base - base, v.size, v.state, v.attr, v.perm);
}
static unsigned pages(int on, uintptr_t a, size_t n) { return call(on ? 0x2c : 0x2d, a, n, 0, 0); }
static unsigned resize(size_t n) { return call(1, 0, n, 0, 0); }
static unsigned move_stack(int on, uintptr_t d, uintptr_t s, size_t n) {
    return call(on ? 4 : 5, d, s, n, 0);
}
static void *initialize(void *p) {
    *(uintptr_t *)p = info(2);
    return NULL;
}
static void ranges(void) {
    uint8_t *p = NULL;
    size_t n = 1;
    svc_guest_range(&p, &n);
    assert(!p && !n);
    pthread_t threads[6];
    uintptr_t outputs[6];
    for (int i = 0; i < 6; ++i)
        assert(!pthread_create(&threads[i], NULL, initialize, &outputs[i]));
    for (int i = 0; i < 6; ++i)
        assert(!pthread_join(threads[i], NULL));
    guest = info(12);
    reserve = info(13);
    stack = info(14);
    heap = info(4);
    alias = info(2);
    for (int i = 0; i < 6; ++i)
        assert(outputs[i] == alias);
    svc_alias_range(&p, &n);
    assert((uintptr_t)p == alias && n == info(3));
    svc_guest_range(&p, &n);
    assert((uintptr_t)p == guest && n == reserve);
    uint64_t a, b, c, d;
    dm_guest_regions(&a, &b, &c, &d);
    assert(a == guest && b == reserve && c == stack && d == info(15));
    assert(dm_stack_region_matches(stack, stack + d) && !dm_stack_region_matches(stack + 1, stack + d));
    assert(dm_guest_as_contains(guest) && dm_guest_as_contains(guest + reserve - 1));
    assert(!dm_guest_as_contains(guest - 1) && !dm_guest_as_contains(guest + reserve));
    assert(!dm_guest_heap_readable(heap, 1) && !dm_guest_heap_readable(UINT64_MAX, SIZE_MAX));
    assert(info(20) && !(info(20) & (P - 1)));
    if (!g_is_arm32)
        assert(!(alias & ((2 * MIB) - 1)));
    if (getenv("TEST_LOW"))
        assert(guest + reserve <= (1ULL << 39));
    printf("layout %zx %zx %zx %zx files=%d\n", reserve, heap - guest, stack - guest, alias - guest,
           dm_guest_file_active());
    for (int i = 0; i < 42; ++i) {
        uint64_t r[31] = {0, i};
        assert(!svc_dispatch(0x29, r, 0));
        if (i == 2 || i == 4 || i == 12 || i == 14)
            r[1] -= guest;
        if (i == 20)
            r[1] = 0;
        printf("%d %llx %llx\n", i, r[0], r[1]);
    }
    assert(info(65001) == dm_exl_process_handle && info(0xf0000002) == 0);
    assert(query(0x10200).perm == 5);
    assert(query(UINT64_MAX).state == 0x10);
    assert(query((uintptr_t)&p).state == 11);
}
static void exercise(unsigned i) {
    size_t n = ((i * 19) % 31 + 1) * P, off = (i * 47 % 384) * P;
    size_t heap_len = (4 * MIB) + (i % 47) * 0x4000;
    assert(!resize(heap_len));
    uint64_t base = 0;
    size_t open = 0;
    dm_guest_heap_range(&base, &open);
    assert(base == heap && open == heap_len && dm_guest_heap_readable(heap + heap_len - 1, 1));
    unsigned v = i ^ 0xaabbccdd, out = 0;
    assert(!dm_guest_heap_write(heap + off, &v, sizeof v));
    assert(!dm_guest_heap_read(heap + off, &out, sizeof out) && v == out);
    assert(dm_guest_heap_read(heap + heap_len - 1, &out, 2) == 1);
    assert(dm_guest_heap_write(heap + heap_len, &v, sizeof v) == 1);
    printf("trial %u %zu %u", i, open, out);
    uintptr_t a = alias + off;
    assert(!pages(1, a, n));
    for (size_t j = 0; j < n; j += P) {
        assert(!*(unsigned *)(a + j));
        *(unsigned *)(a + j) = v ^ (unsigned)j;
    }
    assert(!pages(1, a, n));
    dump(a + n - 1, guest);
    assert(dm_guest_as_resolve_36(a & ((1ULL << 36) - 1), n) == a);
    uintptr_t hole = a + (i % (n / P)) * P;
    dm_device_share((void *)hole, P, 1);
    dm_device_share((void *)hole, P, 1);
    assert(pages(0, a, n) == BAD);
    dm_device_share((void *)hole, P, 0);
    assert(pages(0, hole, P) == BAD);
    dm_device_share((void *)hole, P, 0);
    assert(!pages(0, hole, P));
    dump(hole, guest);
    assert(!pages(1, hole, P) && !*(unsigned *)hole);
    for (size_t j = 0; j < n; j += P)
        if (a + j != hole)
            assert(*(unsigned *)(a + j) == (v ^ (unsigned)j));
    size_t guard = (i % 5) * P, align = P << (i % 6), offset = (i % 3) * P;
    uintptr_t dst = dm_stack_alloc(n - 1, align, offset, guard);
    assert(dst && !((dst - offset) % align));
    assert(!move_stack(1, dst, a, n));
    assert(move_stack(1, dst, a, n) == BAD && pages(0, a, n) == BAD);
    assert(move_stack(0, dst, a + P, n) == BAD);
    assert(call(2, a, n, 0, 0) == BAD && call(3, a, n, 0, 0) == BAD);
    dump(a, guest);
    dump(dst, guest);
    assert(dm_guest_as_resolve_36(dst & ((1ULL << 36) - 1), n) == dst);
    *(unsigned *)dst = i + 1;
    assert(!move_stack(0, dst, a, n) && *(unsigned *)a == i + 1);
    uint64_t regs[31] = {0, a, n, (i % 3 == 2 ? 3 : i % 3)};
    assert(!svc_dispatch(0x15, regs, 0) && !regs[0] && regs[1] == 0x43);
    hle_transfer_mapping one = {0}, two = {0};
    assert(!hle_map_transfer_memory(&one, 0x43, n + P, regs[3]));
    assert(hle_map_transfer_memory(&one, 0x43, n, regs[3]));
    assert(hle_map_transfer_memory(&two, 0x43, n, regs[3]) && two.next == &one);
    assert(hle_map_transfer_memory(&one, 0x43, n, regs[3]) && pages(0, a, n) == BAD);
    hle_unmap_transfer_memory(&one);
    assert(!two.next && pages(0, a, n) == BAD);
    hle_unmap_transfer_memory(&two);
    assert(!one.size && !two.size && !pages(0, a, n));
    unsigned sh = (i % 32) * 0x8000;
    uintptr_t where = i % 2 ? stack + sh : guest + sh;
    assert(!call(0x13, 0x42, where, sizeof readonly_data, 1));
    assert(!memcmp((void *)where, readonly_data, sizeof readonly_data));
    dump(where, guest);
    assert(!call(0x14, 0x42, where, sizeof readonly_data, 0));
    assert(call(0x18, i, i * 5, 0, 0) == ((i * 5) ^ 0x187));
    assert(call(0x1e, 0x42, 0, 0, 0) == 0xabcdef);
    assert(info(7) == info(22));
    printf(" %llx %llx %llx %u\n", info(7), dm_stack_alloc(2 * MIB + i * P, align, offset, guard) - stack,
           call(4, dst + 1, a, n, 0), prep);
}
static void modules(void) {
    memset(&image, 0, sizeof image);
    image.base = module_bytes + 0x4000;
    image.size = sizeof module_bytes - 0x4000;
    image.text_end = 0x5000;
    image.ro_off = 0x6000;
    image.data_off = 0x7000;
    image.patch_off = -0x4000;
    image.patch_len = 0x4000;
    image.file_image_len = 0x18000;
    image.key_page_off = 0x14000;
    image.key_page_size = 0x4000;
    image.back_off = 0x38000;
    image.back_len = 0x4000;
    image.loaded = 1;
    g_nmod = 1;
    uintptr_t b = (uintptr_t)image.base;
    for (size_t i = 0; i < sizeof module_bytes; i += P)
        dump((uintptr_t)module_bytes + i, b);
    printf(" used=%llx\n", info(7));
    assert(!move_stack(1, stack, b + 0x8000, P));
    assert(!svc_nro_deactivate(&image));
    assert(!move_stack(0, stack, b + 0x8000, P));
    assert(move_stack(1, stack, b + image.key_page_off, P) == BAD);
    assert(move_stack(1, stack, b + 0x7000, P) == BAD);
    assert(svc_nro_deactivate(&image) && !image.loaded);
    assert(query(b).state == 0);
    image.loaded = 1;
    fail_view = 1;
    assert(call(0x74, guest, dm_exl_process_handle, b, P) == 0xce01);
    fail_view = 0;
    assert(!call(0x74, guest, dm_exl_process_handle, b, P) && views == 1);
    assert(query(guest).state == 15 && query(b).perm == 5);
    assert(!call(0x75, guest, dm_exl_process_handle, b, P) && !views);
    g_nmod = 0;
}
static void failures(void) {
    assert(resize(17 * MIB) == 0xd001 && resize(15 * MIB) == LIMIT);
    assert(!resize(14 * MIB) && pages(1, alias, P) == LIMIT);
    assert(!resize(2 * MIB));
    *(unsigned *)(heap + MIB) = 0xff;
    dm_device_share((void *)(heap + MIB), P, 1);
    assert(resize(MIB) == BAD);
    dm_device_share((void *)(heap + MIB), P, 0);
    assert(!resize(MIB) && !resize(2 * MIB) && !*(unsigned *)(heap + MIB));
    assert(!dm_stack_alloc(SIZE_MAX, P, 0, 0) && !dm_stack_alloc(P, P, 1, 0));
    assert(!dm_stack_alloc(32 * MIB, P, 0, 0) && !dm_stack_alloc(1, P, 0, SIZE_MAX));
    for (int i = 0; i < 256; ++i) {
        size_t n = (i * 0x1f3d) % 0x20000;
        printf("errors %d %u %u %u %llx %llx %llx %llx %llx\n", i, pages(1, alias + i, n),
               move_stack(1, stack + i, heap, n), move_stack(0, stack, heap + i, n),
               call(0x15, 0, heap, n, i), call(0x13, 0x42, guest, n, i), call(0x74, guest, 0, heap, n),
               call(2, UINT64_MAX - i, 2 * i + 1, 0, 0), call(0x29, 0, 0x10000 + i, 0, 0));
    }
}
// Keep holes open across calls and repeatedly cross bitmap words in
// both directions. Prefix, suffix and middle guest pages can independently
// remain live when another page of the same host page is released.
static void fragmented(void) {
    enum { NP = 769 };
    uint32_t words[NP] = {0};
    uint32_t seed = 0x3471583d;
    uint64_t original = info(7);
    unsigned count = 0;
    for (unsigned i = 0; i < 384; ++i) {
        seed = seed * 1664525 + 1013904223;
        unsigned n = (seed >> 24) % 129 + 1, first = (seed >> 5) % (NP - n + 1), on = (seed >> 17) & 1;
        assert(!pages(on, alias + first * P, n * P));
        for (unsigned j = first; j < first + n; ++j) {
            unsigned *word = (unsigned *)(alias + j * P);
            if (on) {
                assert(*word == words[j]);
                if (!words[j])
                    ++count;
                words[j] = *word = i + j + 1;
            } else if (words[j]) {
                words[j] = 0;
                --count;
            }
        }
        assert(info(7) == original + count * P);
        printf("fragment %u %u", i, count);
        dump(alias + first * P, guest);
        dump(alias + (first + n) * P - 1, guest);
        dump(alias + (seed % NP) * P, guest);
        putchar('\n');
    }
    assert(!pages(0, alias, NP * P) && info(7) == original);
}
static void *worker(void *p) {
    uintptr_t i = (uintptr_t)p;
    for (int n = 0; n < 64; ++n) {
        uintptr_t s = heap + i * 0x4000, d = stack + i * 0x4000;
        assert(!move_stack(1, d, s, 0x4000));
        *(int *)d = n;
        assert(!move_stack(0, d, s, 0x4000));
        assert(*(int *)s == n);
    }
    return NULL;
}
static void concurrent(void) {
    pthread_t th[4];
    for (uintptr_t i = 0; i < 4; ++i)
        assert(!pthread_create(&th[i], NULL, worker, (void *)i));
    for (int i = 0; i < 4; ++i)
        assert(!pthread_join(th[i], NULL));
}
#ifndef REFERENCE
// The loader can map module BSS before the first SVC. The pinned dispatcher
// returns early on this release path and cannot serve as the oracle here.
static void release_before_init(void) {
    const size_t pg = getpagesize();
    for (unsigned i = 0; i < 256; ++i) {
        size_t len = pg * (1 + i);
        void *base = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
        assert(base != MAP_FAILED);
        int backed = dm_guest_file_map_bss("fixture", base, len);
        assert(dm_guest_file_active() == backed);
        dm_guest_memory_release(0);
        assert(dm_guest_file_active() == backed);
        dm_guest_memory_release(1);
        assert(!dm_guest_file_active());
        // The loader owns the range even after the backing descriptors close.
        *(volatile unsigned *)base = i;
        assert(!munmap(base, len));
        if (!backed)
            break; // Insufficient free space selects anonymous memory.
    }
}
#endif
int svc_compare(void) {
#ifndef REFERENCE
    if (getenv("DM_GUEST_FILE"))
        release_before_init();
#endif
    if (getenv("TEST_ARM32")) {
        // The ARM32 loader owns the underlying address-space reservation.
        g_is_arm32 = 1;
        size_t len = (1ULL << 32) + 2 * MIB;
        void *raw = mmap(NULL, len, PROT_NONE, MAP_ANON | MAP_PRIVATE, -1, 0);
        assert(raw != MAP_FAILED);
        uintptr_t a = ((uintptr_t)raw + 2 * MIB - 1) & ~(uintptr_t)(2 * MIB - 1);
        g_guest32_base = (uint8_t *)a;
        ranges();
        assert(guest == a && reserve == (1ULL << 32) && info(20) == a + ARM32_AUX_START);
        assert(stack == a + ARM32_STACK_START && heap == a + ARM32_HEAP_START &&
               alias == a + ARM32_ALIAS_START);
        for (unsigned i = 0; i < 256; ++i)
            exercise(i);
        fragmented();
        dm_guest_memory_release(1);
        assert(!dm_guest_as_contains(a));
        assert(!mprotect((void *)a, 0x4000, PROT_READ));
        assert(!munmap(raw, len));
        return 0;
    }
    ranges();
    if (getenv("TEST_EXIT")) {
        call(7, 0, 0, 0, 0);
        return 99;
    }
    if (getenv("TEST_BREAK")) {
        call(0x26, 0, 0, 0, 0);
        return 99;
    }
    uint64_t r[31] = {0x80000000, [29] = 0x88};
    assert(!svc_dispatch(0x26, r, 0x42) && traces == 1 && r[0] == 0x80000000);
    for (unsigned i = 0; i < 256; ++i)
        exercise(i);
    assert(waits == 256 && polls == 256 && events == 256);
    fragmented();
    modules();
    failures();
    concurrent();
    uint64_t x[31] = {0, heap, P, 0};
    assert(!svc_dispatch(0x15, x, 0) && !x[0]);
    hle_transfer_mapping last = {0};
    assert(hle_map_transfer_memory(&last, x[1], P, 0));
    dm_guest_memory_release(0);
    assert(last.size == P);
    dm_guest_memory_release(1);
    assert(!last.size && !last.address && !last.next && !dm_guest_as_contains(guest));
    dm_guest_memory_release(1);
    ranges();
    assert(info(7) == 2 * MIB);
    dm_guest_memory_release(1);
    printf("done %u %u\n", calls, prep);
    return 0;
}
#ifdef REFERENCE
int main(void) { return svc_compare(); }
#endif
