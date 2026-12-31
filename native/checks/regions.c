// Synthetic SDK frames and alias maps shared by the pinned and Rust observers.
#define DM_GAME_PROFILE_IMPL
#define DM_LOG_IMPL
#include "dm.h"
#include <assert.h>
#include <stdarg.h>
static unsigned finish_snapshot(unsigned sec);
#define sleep finish_snapshot
#include "hle_svc.c"
#undef sleep

_Static_assert(offsetof(module_t, name) == 0 && offsetof(module_t, base) == 24, "module ABI");
_Static_assert(OBS_REGION_ASK == 22 && OBS_REGION_GOT == 23 && OBS_REGION_FREE == 24 &&
               OBS_STDALLOC_INIT == 25 && OBS_UE_REGION == 26 && OBS_SNOWDROP_POOLS == 27 &&
               OBS_SNOWDROP_PAGES == 28 && OBS_MONOLITH_REGION == 29 && OBS_RE_ENGINE_REGION == 30, "gate IDs");

void rust_clear(void);
void rust_snapshot(const char *path);
typedef void (*observer)(uint64_t *, int);
static observer obs[2][OBS_MAX];
static dm_game_t game;
static module_t sdk = {.name = "sdk", .base = (void *)0x100000};
static module_t main_mod = {.name = "main", .base = (void *)0x200000};
static unsigned finish_snapshot(unsigned sec) {
    assert(sec == 2);
    atomic_store(&g_gf_stop, 1);
    return 0;
}
int fixture_ready(void) { return atomic_load(&g_mem_ready); }
const uint64_t *fixture_bits(int exposed, size_t *len) {
    const uint64_t *p = exposed ? g_alias_exposed : (const uint64_t *)g_alias_bits;
    unsigned page = exposed ? getpagesize() : 4096;
    *len = p ? (g_alias_cap / page + 63) / 64 : 0;
    return p;
}

void gate_obs_set(int id, observer fn) {
    assert(id >= OBS_REGION_ASK && id < OBS_MAX && fn);
    // The C constructor registers first. Rust's explicit init follows.
    unsigned native = !!obs[0][id];
    assert(!obs[native][id]);
    obs[native][id] = fn;
}
module_t *module_of(const void *p) {
    uintptr_t addr = (uintptr_t)p;
    if ((addr >> 20) == 1) return &sdk;
    if ((addr >> 20) == 2) return &main_mod;
    return NULL;
}
const dm_game_t *dm_game_cur(void) { return &game; }
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
    if (!strncmp(fmt, "[dm] FATAL ", 11)) exit(91);
}

static void run_trial(int native, int seed);
void trials(int native, int fault) {
    for (int id = 22; id < OBS_MAX; ++id)
        assert(obs[0][id] && obs[1][id] && obs[0][id] != obs[1][id]);
    uint64_t regs[100] = {0};
    switch (fault) {
        case 1: obs[native][OBS_SNOWDROP_POOLS](regs, 18 | (19 << 5)); break;
        case 2: obs[native][OBS_SNOWDROP_POOLS](regs, 20 | (29 << 5)); break;
        case 3: obs[native][OBS_RE_ENGINE_REGION](regs, 18); break;
        case 4: obs[native][OBS_RE_ENGINE_REGION](regs, 63); break;
        case 0:
            for (int i = 0; i < 256; i++) run_trial(native, i);
            return;
    }
    abort();
}
int dm_sdk_ounce(void) { abort(); } // Synthetic tables are already initialized.
#define MIB (1ull << 20)
#define GIB (1ull << 30)
#define BASE (1ull << 40)

static _Atomic uint64_t mapped[DM_SWITCH2_ALIAS / 4096 / 64];
static uint64_t exposed[DM_SWITCH2_ALIAS / 4096 / 64];

static void snapshot(int native) {
    const char *path = "regions.tsv";
    atomic_store(&g_gf_stop, 0);
    if (native) rust_snapshot(path);
    else regions_thread((void *)path);
    FILE *f = fopen(path, "r");
    assert(f && access("regions.tsv.partial", F_OK) != 0);
    int c;
    while ((c = fgetc(f)) != EOF) putchar(c);
    assert(!ferror(f) && !fclose(f) && !unlink(path));
}

static void reset(int native) {
    if (native) {
        rust_clear();
    } else {
        region_table_clear();
        atomic_store(&g_monolith_calls, 0);
        atomic_store(&g_monolith_reserved, 0);
        atomic_store(&g_snowdrop_large_pages, SNOWDROP_POOL_ORIG >> 16);
        atomic_store(&g_re_va_size, 0);
        atomic_store(&g_re_gpu_cap, 0);
    }
}

// Interleave two pending requests. The secondary thread gets its own
// register image and races to read one of the two RE Engine budgets.
struct request {
    observer *go;
    uint64_t answer;
};
static void *worker(void *arg) {
    struct request *req = arg;
    uint64_t saved[] = {0, 0x201234};
    uint64_t r[100] = {[2] = 32768, [99] = (uintptr_t)saved};
    req->go[OBS_RE_ENGINE_REGION](r, 10 | 32);
    req->answer = r[10];
    req->go[OBS_REGION_ASK](r, 0);
    r[3] = BASE + 65536;
    req->go[OBS_REGION_GOT](r, 3);
    return NULL;
}

static void run_trial(int native, int seed) {
    observer *go = obs[native];
    const uint64_t caps[] = {
        256*MIB, 318*MIB, 350*MIB, 4480*MIB, 4544*MIB, 4576*MIB,
        8*GIB, 12*GIB + 318*MIB, 16*GIB, 24*GIB, 34*GIB, 41*GIB + 318*MIB,
        48*GIB, 64*GIB, 120*GIB + 318*MIB, 128*GIB,
    };
    const uint64_t pools[] = {0, 0xcd500000, 9*GIB, 12*GIB, 16*GIB, 24*GIB};
    const char *keep[] = {NULL, "", "0", "1", "test", "0"};
    if (keep[seed % 6]) assert(!setenv("DM_KEEP_ALIAS_CUTS", keep[seed % 6], 1));
    else assert(!unsetenv("DM_KEEP_ALIAS_CUTS"));
    g_alias = (void *)BASE;
    g_alias_cap = caps[seed % 16];
    g_alias_exposed = seed == 7 ? NULL : exposed;
    g_alias_bits = seed == 8 ? NULL : mapped;
    atomic_store(&g_mem_ready, 1);
    game = (dm_game_t){
        .app_pool = pools[(seed / 6) % 6],
        .snowdrop_large = (2048 + seed) * MIB,
        .snowdrop_64k = (1280 - seed) * MIB,
        .snowdrop_512k = (512 + seed / 2) * MIB,
        .stdalloc_cap = seed % 3 ? 0 : (seed + 1) * 128 * MIB,
    };
    printf("trial %d\n", seed);
    for (unsigned w = 0; w < 64; w++) {
        uint64_t v = (w + 1) * UINT64_C(0x9372f3cd012abcdf) + seed;
        atomic_store(&mapped[w], seed % 5 ? v : UINT64_MAX);
        exposed[w] = seed % 7 ? v ^ (v << 5) : 0;
    }
    // Exercise unaligned offsets, word boundaries, trailing clipping and a
    // stack chain ending outside the SDK or at an unreadable frame.
    uint64_t frame[34][2] __attribute__((aligned(16))) = {{0}};
    uint64_t regs[100] = {0};
    for (int i = 0; i < 33; i++) {
        frame[i][0] = (uintptr_t)frame[i + 1];
        frame[i][1] = 0x100000 + 8 * i + seed;
    }
    int depth = seed % 34;
    frame[depth][1] = seed % 3 ? 0x200000 + 4 * seed : seed;
    regs[99] = (uintptr_t)frame;
    regs[29] = seed % 9 == 1 ? 3 : seed % 9 == 2 ? 16 : (uintptr_t)frame[1];
    go[OBS_SNOWDROP_PAGES](regs, 0);
    printf("initial pages %llu\n", regs[5]);
    go[OBS_MONOLITH_REGION](regs, (seed % 5) - 1);
    go[OBS_MONOLITH_REGION](regs, (seed % 5) - 1);
    printf("no reports %llu\n", regs[0]);
    int re = seed % 29;
    if (re == 18) re = 17;
    regs[2] = 1234 + seed;
    go[OBS_REGION_ASK](regs, 0);
    pthread_t thread;
    struct request req = {.go = go};
    assert(!pthread_create(&thread, NULL, worker, &req));
    go[OBS_RE_ENGINE_REGION](regs, re | ((seed & 1) << 5));
    assert(!pthread_join(thread, NULL));
    printf("early budget %llu %llu\n", regs[re], req.answer);
    regs[3] = BASE + 0x1010;
    go[OBS_REGION_GOT](regs, 3);

    uint64_t off[] = {
        0, seed * 123, 63 * 4096 + seed, 63 * 16384, 12 * MIB + seed,
        seed % 5 ? (seed % 91 + 40) * MIB : g_alias_cap - (seed + 1) * 4096,
        g_alias_cap, UINT64_MAX,
    };
    uint64_t size[] = {
        0, 4096 * (seed + 1), 4096, 65536, seed % 8 ? 3*MIB : 320*MIB,
        2 * MIB, 4 * MIB, 5 * MIB,
    };
    if (seed == 255) {
        // A sparse console-scale reservation, including a high exposed bit.
        off[4] = 0;
        size[4] = 62 * GIB;
        atomic_store(&mapped[61 * GIB / 4096 / 64], UINT64_MAX);
        exposed[61 * GIB / getpagesize() / 64] = UINT64_C(1) << 63;
    }
    int count = seed == 12 ? 300 : 8;
    int reg = seed % 31;
    for (int i = 0; i < count; i++) {
        regs[2] = i < 8 ? size[i] : (uint64_t)i * 777;
        regs[29] = seed % 9 == 1 ? 3 : seed % 9 == 2 ? 16 : (uintptr_t)frame[1];
        go[OBS_REGION_ASK](regs, 0);
        regs[reg] = BASE + (i < 8 ? off[i] : (uint64_t)i * 2222);
        go[OBS_REGION_GOT](regs, reg);
    }
    go[OBS_REGION_GOT](regs, 31);
    go[OBS_REGION_GOT](regs, -1);
    go[OBS_RE_ENGINE_REGION](regs, re | (((seed & 1) ^ 1) << 5));
    printf("late budget %llu\n", regs[re]);
    regs[1] = BASE + off[seed % 5];
    go[OBS_REGION_FREE](regs, 0);
    regs[1] = BASE - 1;
    go[OBS_REGION_FREE](regs, 0);
    snapshot(native);
    regs[29] = (uintptr_t)frame[1];
    regs[1] = seed % 11 == 0;
    regs[2] = (seed + 1) * GIB;
    go[OBS_STDALLOC_INIT](regs, 0);
    printf("standard %llu\n", regs[2]);
    regs[1] = 0;
    int ue = seed % 32;
    regs[ue] = 62 * GIB;
    go[OBS_UE_REGION](regs, ue);
    printf("ue %llu %llu\n", regs[ue], regs[1]);
    go[OBS_MONOLITH_REGION](regs, seed % 4 + 1);
    printf("reports %llu\n", regs[0]);
    uint64_t object[64] = {0};
    int field = seed % 60, xs = 19 + seed % 10, xb = 19 + (seed + 3) % 10;
    for (int i = 0; i < 3; i++) object[field + i] = 4 * GIB;
    if (seed % 7 == 2) object[field + seed % 3] += seed;
    regs[xs] = (uintptr_t)object;
    go[OBS_SNOWDROP_POOLS](regs, xs | (xb << 5) | (field << 10));
    go[OBS_SNOWDROP_PAGES](regs, 0);
    printf("snow %llu %llu %llu %llu %llu %llu\n", regs[0], regs[xb], regs[5],
           object[field], object[field + 1], object[field + 2]);
    reset(native);
    if (seed % 32 == 1) snapshot(native);
    if (seed == 255) {
        atomic_store(&g_gf_stop, 0);
        if (native) rust_snapshot("missing/snapshot");
        else regions_thread("missing/snapshot");
        assert(access("missing/snapshot", F_OK) == -1);
    }
    reset(native);
}
