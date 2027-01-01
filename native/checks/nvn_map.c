// SPDX-License-Identifier: MIT
// The pinned low-level page mapper runs on both sides. No OS mappings or GPU
// resources are created. The mock layer checks lock ownership and records the
// exact requests, alias invalidations, page changes, counters and diagnostics.
#include <assert.h>
#include <limits.h>
#include <mach/mach.h>
#include <os/lock.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <sys/mman.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_obj.h"
#include "layout.inc"

_Static_assert(sizeof(pool_t) == 40 && offsetof(pool_t, asked) == 36, "pool");
_Static_assert(sizeof(map_req) == 40 && offsetof(map_req, storage_class) == 32, "request");
_Static_assert(sizeof(vpte) == 32 && offsetof(vpte, live) == 16 && VPT_LEAF == 512, "page");
_Static_assert(offsetof(struct vpool, taken) == 52 && offsetof(struct vpool, pt) == 72, "reservation");
_Static_assert(NVN_MEMORY_POOL_FLAGS_PHYSICAL == 256 && NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS == 1, "flags");

enum { PAGE = 4096, LEAVES = 4, SPACE = LEAVES * VPT_LEAF * PAGE, MAX_REQ = 256 };
static _Alignas(16384) uint8_t backing[SPACE + 65536], reserved[2][SPACE];
static struct {
    uint64_t guard;
    pool_t pool, physical[3];
    struct vpool sparse[2];
    vpte *table[2][LEAVES];
    vpte pages[2][LEAVES][VPT_LEAF];
    map_req req[MAX_REQ];
    uint64_t after;
} fixture;

static os_unfair_lock g_vp_mu = OS_UNFAIR_LOCK_INIT;
static _Atomic uint64_t g_vp_waits, g_vp_kept, g_vp_released, g_vp_unmap_lost;
static int g_nvun, after_wait, shadow_mode, fail_remap;
static unsigned trial, compare, drops, waits, batches, direct, registered;
static size_t page;
static uint8_t trace[512 << 10];
static size_t cursor, limit;
static uint32_t seed;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static void record(const void *data, size_t size, const char *what) {
    assert(size <= sizeof trace - cursor);
    if (!compare) memcpy(trace + cursor, data, size);
    else if (cursor + size > limit || memcmp(trace + cursor, data, size)) {
        size_t i = 0;
        while (i < size && trace[cursor + i] == ((const uint8_t *)data)[i]) ++i;
        fprintf(stderr, "MapVirtual trial %u: %s differs at byte %zu of %zu\n", trial, what, i, size);
        abort();
    }
    cursor += size;
}
#define SAVE(x) do { __auto_type value_ = (x); record(&value_, sizeof value_, #x); } while (0)
#define LOCKED() os_unfair_lock_assert_owner(&g_vp_mu)
#define UNLOCKED() os_unfair_lock_assert_not_owner(&g_vp_mu)

void dm_log(const char *fmt, ...) {
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    assert(n > 0 && (size_t)n < sizeof line);
    record(line, (size_t)n + 1, "dm_log");
}

static void vpool_drop(pool_t *pool) {
    LOCKED();
    SAVE(pool); SAVE(pool->vp);
    pool->vp = NULL;
}
static void vunmap_run(int all) {
    LOCKED();
    assert(!all && g_nvun > 0);
    SAVE(g_nvun);
    --g_nvun;
    atomic_fetch_add(&g_vp_released, 1);
}
static void vunmap_defer(struct vpool *v, uint64_t off, uint64_t len) {
    LOCKED();
    SAVE(v); SAVE(off); SAVE(len);
    ++g_nvun;
}
void mtl_finish(void) {
    UNLOCKED();
    ++waits;
    SAVE(g_nvun); SAVE(atomic_load(&g_vp_waits));
    // Model a competing mapper completing while the lock is dropped.
    os_unfair_lock_lock(&g_vp_mu);
    if (after_wait == 1) {
        fixture.pool.vp = &fixture.sparse[1];
        fixture.pool.mem = fixture.sparse[1].base;
    } else if (after_wait == 2) {
        fixture.pool.vmode = 1;
        fixture.pool.mem = NULL;
    } else if (after_wait == 3) {
        fixture.pool.vp = NULL;
        fixture.pool.mem = NULL;
    }
    g_nvun += trial % 3;
    os_unfair_lock_unlock(&g_vp_mu);
}
void mtl_alias_drop_range(const void *pool, const void *base, uint64_t off, uint64_t size) {
    UNLOCKED();
    assert(size > 0);
    ++drops;
    SAVE(pool); SAVE(base); SAVE(off); SAVE(size);
}
void mtl_pool_addressed(const void *mem, uint64_t size) {
    UNLOCKED();
    ++registered;
    SAVE(mem); SAVE(size);
}

static vpte *entry(struct vpool *v, uint64_t offset) {
    unsigned id = v == &fixture.sparse[1];
    size_t leaf = offset >> 21;
    assert(leaf < LEAVES);
    if (!v->pt[leaf]) v->pt[leaf] = fixture.pages[id][leaf];
    return &v->pt[leaf][(offset >> 12) & (VPT_LEAF - 1)];
}
static void vpt_set(struct vpool *v, uint64_t off, uint64_t size, const uint8_t *phys) {
    LOCKED();
    SAVE(v); SAVE(off); SAVE(size); SAVE(phys);
    for (uint64_t i = 0; i < size; i += PAGE) {
        vpte *e = entry(v, off + i);
        e->phys = phys ? phys + i : NULL;
        if (phys) e->live = 1;
        ++e->gen;
    }
}
static int vshadow_map(struct vpool *v, const map_req *r, const uint8_t *src) {
    LOCKED();
    SAVE(v); SAVE(src); SAVE(r->phys); SAVE(r->poff); SAVE(r->voff); SAVE(r->size); SAVE(r->storage_class);
    if (r->size > page) ++batches;
    if (shadow_mode == 0 || (shadow_mode == 1 && r->size > page)) return 0;
    vpt_set(v, r->voff, r->size, src);
    ++v->nsh;
    return 1;
}
static void vshadow_cut(struct vpool *v, uint64_t lo, uint64_t hi) {
    LOCKED(); SAVE(v); SAVE(lo); SAVE(hi);
}
static void vrun_set(struct vpool *v, uint64_t lo, uint64_t hi, int mapped) {
    LOCKED(); SAVE(v); SAVE(lo); SAVE(hi); SAVE(mapped);
    v->nrun += mapped;
}
static int mock_remap(vm_address_t *to, vm_size_t size, vm_address_t from) {
    LOCKED();
    SAVE(*to); SAVE(size); SAVE(from);
    ++direct;
    return fail_remap ? KERN_INVALID_ARGUMENT : KERN_SUCCESS;
}
static int mock_protect(void *p, size_t len, int prot) {
    LOCKED(); SAVE(p); SAVE(len); SAVE(prot); return 0;
}

// Each side gets its own static log-once state. The real remap arguments
// are checked without calling the kernel.
#define vm_remap(task,to,sz,mask,flags,other,from,copy,cur,max,inherit) \
    ((void)(cur), (void)(max), mock_remap(to, sz, from))
#define mprotect mock_protect
#define vpool_map ref_vpool_map
#include "mapper.inc"
#define NVN(name,ret,...) static ret ref_##name(__VA_ARGS__)
#include "reference.inc"
#undef NVN
#undef vpool_map
#include "mapper.inc"
#undef vm_remap
#undef mprotect
#include "accessors.inc"

extern NVNboolean h_nvnMemoryPoolMapVirtual(NVNmemoryPool *, int, const NVNmappingRequest *);
static const NVNT_nvnMemoryPoolMapVirtual handlers[] = {
    ref_nvnMemoryPoolMapVirtual, h_nvnMemoryPoolMapVirtual
};

static map_req mapping(pool_t *physical, int64_t off, int64_t at, uint64_t len) {
    return (map_req){(NVNmemoryPool *)physical, off, at, len, 7, 0};
}
static void live(struct vpool *v, uint64_t off, const uint8_t *physical) {
    vpte *e = entry(v, off);
    e->live = 1;
    e->phys = physical;
}

static int arrange(void) {
    unsigned variant = trial / 32;
    seed = trial ^ 0x7ebbc512;
    memset(&fixture, 0, sizeof fixture);
    fixture.guard = UINT64_MAX;
    fixture.after = next();
    g_nvun = variant % 4;
    atomic_store(&g_vp_waits, variant == 15 ? UINT64_MAX : variant);
    atomic_store(&g_vp_kept, next());
    atomic_store(&g_vp_released, next());
    atomic_store(&g_vp_unmap_lost, next());
    drops = waits = batches = direct = registered = 0;
    after_wait = fail_remap = 0;
    shadow_mode = variant % 3;
    pool_t *o = &fixture.pool, *a = &fixture.physical[0], *b = &fixture.physical[1];
    struct vpool *v = &fixture.sparse[0];
    for (int i = 0; i < 2; ++i) {
        fixture.sparse[i] = (struct vpool){.pool = o, .base = reserved[i], .len = SPACE,
            .size = SPACE, .pt = fixture.table[i], .nsh = variant & 1};
        fixture.physical[i] = (pool_t){.mem = backing + (1 + i) * page, .flags = 0x100, .size = SPACE};
    }
    *o = (pool_t){.flags = 0x200u | (variant & 1), .asked = (variant >> 1) & 1,
        .mem = v->base, .size = SPACE, .vp = v, .vmode = 2};
    map_req *r = fixture.req;
    r[0] = mapping(a, 0, 0, page);
    if (variant & 16) {
        a->mem += PAGE;
        b->mem += PAGE;
        fixture.after ^= 0x22990104;
    }
    int n = 1;
    switch (trial % 32) {
    case 0: o->vmode = 0; return (variant & 1) ? 0 : -3;
    case 1: case 2:
        // The first full grant may give the reservation back only while
        // no user has taken a pointer to its initially reserved addresses.
        o->vmode = 0;
        v->taken = trial % 32 == 2;
        o->size = v->size = 4 * page;
        r[0].size = o->size;
        break;
    case 3: o->vmode = 0; break;
    case 4: case 5: case 6: case 7: case 8: case 9: case 10: case 11:
        o->vmode = 1; o->vp = NULL; o->mem = NULL;
        r[0] = mapping(a, page, 0, page);
        r[1] = mapping(NULL, 0, 0, page);
        r[2] = mapping(a, 2 * page, page, page);
        n = 3;
        switch (trial % 32) {
        case 5: r[2].phys = (NVNmemoryPool *)b; break;
        case 6: r[2].phys = (NVNmemoryPool *)&fixture.physical[2]; break;
        case 7: r[0].voff = SPACE; break;
        case 8: r[0].poff = SPACE; break;
        case 9: r[0].voff = -1; break;
        case 10: r[0].poff = 0; r[0].voff = PAGE; n = 1; break;
        case 11: r[0].phys = r[2].phys = NULL; break;
        }
        break;
    case 12: case 13: case 14: case 15:
        live(v, 0, b->mem);
        after_wait = trial % 32 - 12;
        live(&fixture.sparse[1], 0, b->mem);
        break;
    case 16: live(v, 0, a->mem); break;
    case 17: live(v, 0, NULL); break;
    case 18: fail_remap = 1; live(v, 0, b->mem); break;
    case 19: case 20: case 21: case 22: case 23:
        // A run split by storage class or by source pool, including an
        // unsuccessful combined copy that falls back to individual grants.
        n = 8 + (int)(next() % 40);
        for (int i = 0; i < n; ++i) {
            r[i] = mapping(a, PAGE + i * page, i * page, page);
            if (i == 3) r[i].storage_class++;
            if (i == 5) r[i].phys = (NVNmemoryPool *)b;
        }
        live(v, page, b->mem);
        switch (trial % 32) {
        case 20: a->flags = 0; break;
        case 21: v->len = 7 * page; break;
        case 22: a->size = 9 * page; break;
        case 23: r[7].size = 0; r[n - 1].poff = -PAGE; break;
        }
        break;
    case 24: case 25: case 26:
        // Exhaust the stack and grow the overflow list twice. Preserve
        // earlier successful invalidations even if the last request fails.
        n = 142 + (int)(next() % 70);
        for (int i = 0; i < n; ++i) r[i] = mapping(NULL, 0, 2 * i * page, page);
        if (trial % 32 == 25) r[n - 1].voff = -PAGE;
        if (trial % 32 == 26) {
            r[n - 1].voff = r[n - 2].voff - (int64_t)page;
            r[n - 1].size = 4 * page;
        }
        break;
    case 27:
        r[0] = mapping(a, 0, (2 << 20) - page, 4 * page);
        live(v, (2 << 20) + PAGE, b->mem);
        break;
    case 28:
        n = 5;
        r[1] = mapping(NULL, 0, page, 2 * page);
        r[2] = mapping(NULL, 0, 0, page);
        r[3] = mapping(NULL, 0, page, 3 * page);
        r[4] = mapping(NULL, 0, 0, 0);
        break;
    case 29: r[0].poff = 1; break;
    case 30: r[0].phys = (NVNmemoryPool *)&fixture.physical[2]; break;
    case 31:
        n = 48 + (int)(next() % 120);
        for (int i = 0; i < n; ++i) {
            size_t va = (next() % 480) * page, pa = (next() % 480) * page;
            unsigned kind = next() >> 28;
            pool_t *source = kind < 5 ? NULL : kind < 10 ? a : b;
            r[i] = mapping(source, pa + ((kind & 1) ? PAGE : 0), va, page);
            if (kind >= 8) live(v, va, a->mem + pa);
        }
        break;
    }
    return n;
}

static void exercise(unsigned side) {
    cursor = 0;
    compare = side;
    int count = arrange();
    const NVNmappingRequest *requests = count <= 0 ? NULL : (const NVNmappingRequest *)fixture.req;
    SAVE(handlers[side]((NVNmemoryPool *)&fixture.pool, count, requests));
    UNLOCKED();
    SAVE(atomic_load(&g_vp_waits));
    SAVE(atomic_load(&g_vp_kept));
    SAVE(atomic_load(&g_vp_released));
    SAVE(g_nvun); SAVE(drops); SAVE(waits); SAVE(batches); SAVE(direct); SAVE(registered);
    record(&fixture, sizeof fixture, "pool state and page table");
    if (trial % 32 == 19 && page > PAGE) assert(batches != 0);
    if (trial % 32 == 24) assert(drops == (unsigned)count);
    if (trial % 32 == 25) assert(drops == (unsigned)count - 1);
    if (trial % 32 == 27) assert(waits == 1 && drops == 1);
}

// These malformed ranges must fail before alias publication or page
// application. The C reference uses unsigned sums, so check Rust alone.
static void invalid_ranges(void) {
    compare = 0;
    for (unsigned i = 1; i <= 256; ++i) {
        cursor = drops = registered = direct = batches = waits = 0;
        g_nvun = 0;
        pool_t *o = &fixture.pool, *ph = &fixture.physical[0];
        *o = (pool_t){.size = SPACE, .vmode = 1};
        *ph = (pool_t){.size = SPACE, .mem = backing + page};
        uint64_t offset = (uint64_t)i * PAGE;
        int64_t neg = -(int64_t)offset;
        map_req bad[] = {
            mapping(ph, neg, 0, offset),
            mapping(ph, offset, offset, UINT64_MAX - offset + 1),
            mapping(ph, offset, offset + PAGE, UINT64_MAX - offset + 2),
            mapping(ph, 0, neg, offset),
        };
        for (size_t k = 0; k < sizeof bad / sizeof *bad; ++k) {
            assert(!h_nvnMemoryPoolMapVirtual((NVNmemoryPool *)o, 1, (const NVNmappingRequest *)&bad[k]));
            assert(!o->mem && !registered && !drops);
            UNLOCKED();
        }
        o->vmode = 2;
        o->vp = &fixture.sparse[0];
        o->mem = o->vp->base;
        map_req unmap = mapping(NULL, 0, offset, UINT64_MAX - offset + 1);
        assert(!h_nvnMemoryPoolMapVirtual((NVNmemoryPool *)o, 1, (const NVNmappingRequest *)&unmap));
        assert(!h_nvnMemoryPoolMapVirtual((NVNmemoryPool *)o, 1, (const NVNmappingRequest *)&bad[1]));
        assert(!registered && !drops && !direct && !batches && !waits && !g_nvun);
        UNLOCKED();

        // A rejected first whole-pool alias must leave the reservation
        // intact. Retry each failure with a valid partial sparse mapping.
        pool_t empty = {.size = SPACE};
        pool_t same = {.size = SPACE, .mem = reserved[0]};
        map_req initial[] = {
            mapping(ph, neg, 0, SPACE), mapping(ph, offset, 0, SPACE),
            mapping(&empty, 0, 0, SPACE), mapping(o, 0, 0, SPACE),
            mapping(&same, 0, 0, SPACE),
        };
        for (size_t k = 0; k < sizeof initial / sizeof *initial; ++k) {
            struct vpool *v = &fixture.sparse[0];
            memset(fixture.table[0], 0, sizeof fixture.table[0]);
            *v = (struct vpool){.pool = o, .base = reserved[0], .len = SPACE, .size = SPACE,
                                .pt = fixture.table[0]};
            *o = (pool_t){.size = SPACE, .mem = v->base, .vp = v, .flags = 0x200};
            direct = fail_remap = after_wait = 0;
            assert(!h_nvnMemoryPoolMapVirtual((void *)o, 1, (const void *)&initial[k]));
            assert(!o->vmode && o->vp == v && o->mem == reserved[0] && !v->taken);
            assert(!direct && !registered && !drops && !batches && !waits);
            UNLOCKED();
            map_req retry = mapping(ph, 0, (i % 64) * page, page);
            assert(h_nvnMemoryPoolMapVirtual((void *)o, 1, (const void *)&retry));
            assert(o->vmode == 2 && o->vp == v && o->mem == reserved[0]);
            assert(direct == 1 && vpt_get(v, retry.voff)->phys == ph->mem);
            UNLOCKED();
        }
    }
}

int main(void) {
    page = (size_t)getpagesize();
    assert(page >= PAGE && page <= 16384);
    for (trial = 0; trial < 1024; ++trial) {
        exercise(0);
        limit = cursor;
        exercise(1);
        assert(cursor == limit);
    }
    invalid_ranges();
    puts("NVN virtual mapping matched 1024 synthetic rounds and rejected 1536 malformed ranges plus 1280 failed first aliases with successful retries");
}
