#!/bin/sh
# Install both implementations against the same synthetic module, then drive
# each through guest vtable calls. Only the fixture sees the pinned C source.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

cat >"$work/fixture.c" <<'C'
#define DM_GAME_PROFILE_IMPL
#define DM_LOG_IMPL
#define dm_ue_heap_owns reference_owns
#define dm_ue_malloc_install reference_install
#define dm_ue_malloc_teardown reference_teardown
#include "hle_uemalloc.c"
#undef dm_ue_heap_owns
#undef dm_ue_malloc_install
#undef dm_ue_malloc_teardown
#include <assert.h>
#include <stdarg.h>
#include <sys/mman.h>

void dm_ue_malloc_install(void);
void dm_ue_malloc_teardown(void);
int dm_ue_heap_owns(uint64_t, uint64_t);
_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8, "module ABI");
#define FIELD(name, off) _Static_assert(offsetof(module_t, name) == off, #name)
FIELD(name, 0); FIELD(base, 24); FIELD(size, 32); FIELD(guest_size, 40);
FIELD(text_end, 64); FIELD(ro_off, 72); FIELD(data_off, 80);
FIELD(ue_malloc_vt, 104); FIELD(ue_malloc_slot, 112); FIELD(ue_malloc_obj, 120);
FIELD(ue_malloc_cut, 128); FIELD(ue_malloc_cut_insn, 136); FIELD(build_id, 2320);
_Static_assert(OBS_UE_MALLOC == 21 && sizeof(pthread_key_t) == 8, "gate and TLS");
_Static_assert(offsetof(malloc_zone_t, size) == 16, "malloc zone ABI");
_Static_assert(VM_REGION_BASIC_INFO_64 == 9 && VM_REGION_BASIC_INFO_COUNT_64 == 9 &&
               offsetof(vm_region_basic_info_data_64_t, protection) == 0, "VM region ABI");

static module_t modules[4];
module_t *g_mod = modules;
int g_nmod;
static uint64_t image[1024];
static void (*observer)(uint64_t *, int);
static int present;
static uintptr_t guest;
static char logbuf[2048];
static void **table;
static int layout;
static int (*owns)(uint64_t, uint64_t);
static void (*shutdown_zone)(void);

int dm_guest_as_contains(uintptr_t a) { return a == guest; }
void gate_obs_set(int id, void (*cb)(uint64_t *, int)) {
    assert(id == OBS_UE_MALLOC && cb && !observer);
    observer = cb;
}
int gate_obs_present(int id) { assert(id == OBS_UE_MALLOC); return present; }
void dm_log(const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    size_t n = strlen(logbuf);
    int written = vsnprintf(logbuf + n, sizeof(logbuf) - n, format, ap);
    va_end(ap);
    assert(written > 0 && n + written < sizeof(logbuf));
}

const char *install(int reference, unsigned seed, unsigned fault, unsigned *changes) {
    layout = fault >= 5 ? UE3 : fault ? UE5 : (int)(seed % 6);
    const typeof(k_lay[0]) *l = &k_lay[layout];
    owns = reference ? reference_owns : dm_ue_heap_owns;
    shutdown_zone = reference ? reference_teardown : dm_ue_malloc_teardown;
    *changes = 0;
    guest = 0;
    observer = NULL;
    table = NULL;
    present = fault != 4;
    logbuf[0] = 0;
    memset(modules, 0, sizeof modules);
    memset(image, 0, sizeof image);
    g_nmod = 2 + (seed / 5) % 3;
    strcpy(g_mod[0].name, "main2");
    module_t *m = &modules[g_nmod - 1];
    strcpy(m->name, fault == 1 ? "sdk" : "main");
    snprintf(m->build_id, sizeof(m->build_id), "%08xabc", seed * 7919u);
    m->base = (uint8_t *)image;
    m->size = m->guest_size = sizeof image;
    m->text_end = m->ro_off = 512;
    m->data_off = 4096;
    unsigned vt = 1024 + 8 * (seed % 128);
    unsigned obj = 4096 + 8 * (seed % 256);
    void **original = (void **)(m->base + vt);
    for (int j = -2; j < 32; ++j) original[j] = &image[40 + j];
    m->ue_malloc_slot = fault == 3 ? 80 + seed : (unsigned)l->name;
    m->ue_malloc_vt = fault == 2 ? 0 : vt;
    if (layout == UE3) {
        m->ue_malloc_obj = obj;
        m->ue_malloc_cut = 16;
        m->ue_malloc_cut_insn = 0x14000001;
        memcpy(m->base + 16, &m->ue_malloc_cut_insn, 4);
        switch (fault) {
            case 5: m->ue_malloc_cut = 0; break;
            case 6: m->ue_malloc_cut_insn = 0; break;
            case 7: m->ue_malloc_cut = 510; break;
            case 8: m->ue_malloc_cut_insn++; break;
            case 9: m->ue_malloc_obj = 4088; break;
            case 10: m->ue_malloc_obj = sizeof(image) - 4; break;
            case 11: m->ue_malloc_vt = 504; break;
            case 12: m->ue_malloc_vt = sizeof(image) - 192; break;
        }
    }
    assert(!owns((uintptr_t)image, 1));
    if (reference) reference_install(); else dm_ue_malloc_install();
    if (fault) {
        assert(!observer && !image[obj/8] && !owns((uintptr_t)image, 1));
        return logbuf;
    }
    assert(!!observer == (layout != UE3));
    if (observer) {
        uint64_t regs[32] = {0};
        regs[seed % 29] = (uintptr_t)(m->base + obj);
        observer(regs, seed % 29);
        observer(regs, seed % 29);
    }
    table = (void **)image[obj/8];
    assert(table && !memcmp(table - 2, original - 2, 16));
    for (int j = 0; j < 32; ++j) {
        if (j < l->nslot) {
            assert(table[j]);
            if (table[j] != original[j]) *changes |= 1u << j;
        } else assert(!table[j]);
    }
    return logbuf;
}

void finish(void) {
    shutdown_zone();
    shutdown_zone();
    assert(!owns((uintptr_t)image, 1));
    if (table) for (int i = -2; i < 32; ++i) assert(!table[i]);
}

void check_regions(unsigned seed) {
    size_t pg = getpagesize();
    char *p = mmap(NULL, 3 * pg, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(p != MAP_FAILED);
    assert(!mprotect(p + pg, pg, PROT_READ | PROT_WRITE));
    assert(!mprotect(p + 2 * pg, pg, PROT_READ));
    uintptr_t a = (uintptr_t)(p + pg + seed % 256);
    assert(owns(a, 100) && !owns(a, 0) && !owns(0, 100));
    assert(!owns(a, pg + 1) && !owns(a + pg, 1) && !owns(a - pg, 1));
    guest = a; assert(!owns(a, 100));
    guest = a + 99; assert(!owns(a, 100));
    guest = 0;
    assert(!munmap(p, 3 * pg));
}

// Call using the exact signature for each slot width. The Rust harness
// drives both the normal and the optional try variants through these shims.
#define L k_lay[layout]
void *take(size_t n, unsigned a, bool attempt) {
    if (L.size32) return ((void *(*)(void *, uint32_t, uint32_t))table[L.malloc_])(NULL, n, a);
    int slot = attempt && L.try_malloc ? L.try_malloc : L.malloc_;
    return ((void *(*)(void *, size_t, uint32_t))table[slot])(NULL, n, a);
}
void *change(void *p, size_t n, unsigned a, bool attempt) {
    if (L.size32) return ((void *(*)(void *, void *, uint32_t, uint32_t))table[L.realloc_])(NULL, p, n, a);
    int slot = attempt && L.try_realloc ? L.try_realloc : L.realloc_;
    return ((void *(*)(void *, void *, size_t, uint32_t))table[slot])(NULL, p, n, a);
}
void give(void *p) { ((void (*)(void *, void *))table[L.free_])(NULL, p); }
size_t query(void *p) {
    if (L.size32) {
        uint32_t out[2] = {123, 456};
        bool ok = ((bool (*)(void *, void *, uint32_t *))table[L.get_size])(NULL, p, out);
        assert(ok == !!p && out[1] == 456 && (p || out[0] == 123));
        return out[0];
    }
    size_t out = 123;
    bool ok = ((bool (*)(void *, void *, size_t *))table[L.get_size])(NULL, p, &out);
    assert(ok == !!p && (p || out == 123));
    return out;
}
size_t round_size(size_t n) {
    if (L.size32) return ((uint32_t (*)(void *, uint32_t, uint32_t))table[L.quantize])(NULL, n, 16);
    return ((size_t (*)(void *, size_t, uint32_t))table[L.quantize])(NULL, n, 16);
}
void clear_cache(void) {
    for (int j = 0; j < 5 && L.nothing[j]; ++j) ((void (*)(void *))table[L.nothing[j]])(NULL);
    for (int j = 0; j < 3 && L.trim[j]; ++j) ((void (*)(void *))table[L.trim[j]])(NULL);
}
C
"$cc" -mcpu="$cpu" -O2 $san -Iengine/dm/host -Wall -Werror -Wno-unused-function \
    -c "$work/fixture.c" -o "$work/fixture.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/uemalloc.rs -Clink-arg="$work/fixture.o" -o "$work/check"
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/check"
