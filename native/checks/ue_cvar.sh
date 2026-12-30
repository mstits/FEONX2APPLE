#!/bin/sh
# A standalone process per trial gives both implementations fresh cached state.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Retain the upstream test's three process-isolated probes. Give the pinned
# implementation separate names so both see exactly the same synthetic image.
{
    cat <<'C'
#define DM_GAME_PROFILE_IMPL
#define DM_LOG_IMPL
#define dm_ue_cvar reference_cvar
#define dm_ue_cvar_tick reference_tick
#include "hle_uecvar.c"
#undef dm_ue_cvar
#undef dm_ue_cvar_tick
uint64_t dm_ue_cvar(const char *);
void dm_ue_cvar_tick(void);
#include <stdarg.h>
_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8, "module layout");
_Static_assert(offsetof(module_t, name) == 0 && offsetof(module_t, base) == 24 &&
               offsetof(module_t, ue_cvar) == 144 && offsetof(module_t, n_ue_cvar) == 464 &&
               sizeof(((module_t *)0)->ue_cvar[0]) == 40, "variable registration");
_Static_assert(sizeof(dm_game_t) == 2456 && offsetof(dm_game_t, ue_texture_pool) == 2388, "profile layout");
C
    sed -e '/^#include "..\/hle_uecvar.c"/d' \
        -e 's/test_modules\[1\]/test_modules[4]/' \
        -e 's/^int main(void)/void upstream_checks(void)/' \
        -e 's/^void dm_guest_write_prepare/static void count_write/' "$host/tests/t_uecvar.c"
    cat <<'C'
static dm_game_t profile;
const dm_game_t *dm_game_cur(void) { return &profile; }
static char logbuf[8192];
void dm_log(const char *fmt, ...) {
    size_t used = strlen(logbuf);
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(logbuf + used, sizeof(logbuf) - used, fmt, ap);
    va_end(ap);
    assert(n >= 0 && used + n + 2 <= sizeof(logbuf));
    logbuf[used + n] = '\n';
    logbuf[used + n + 1] = 0;
}

static uint64_t image[4096];
static int32_t storage[2], *cells;
static unsigned stage;
static uint64_t obj;
static module_t *app;

void dm_guest_write_prepare(void *p, size_t len) {
    count_write(p, len);
    if (g_nmod > 1) {
        assert(p == cells || p == cells + 1);
        dm_log("prepare %d %d", p == cells + 1, *(int32_t *)p);
        if (stage == 14 && p == cells) cells[1] = INT32_MAX;
    }
}

void configure(unsigned i, int pool) {
    profile.ue_texture_pool = pool;
    strcpy(g_mod[0].name, "main2");
    cvar("r.Streaming.PoolSize", 64);
    app = &test_modules[1 + i % 3];
    g_nmod = (int)(app - test_modules) + 1;
    g_mod = app;
    strcpy(app->name, i % 29 ? "main" : "sdk");
    app->size = sizeof(image);
    obj = 0x100 + 8 * i;
    cvar("t.MaxFPS", obj + 32);
    for (unsigned j = 0; j < i % 7; j++) cvar("other", j + 4);
    if (i % 17) cvar("r.Streaming.PoolSize", i % 31 ? obj : 0);
    g_mod = test_modules;
}

const char *step(int reference, unsigned phase, int32_t pair[2]) {
    stage = phase;
    cells = storage;
    // Put the two aligned words on adjacent pages and make one unreadable.
    // On the next step the callback changes the render copy during a write.
    size_t page = (size_t)getpagesize();
    uint8_t *guard = NULL;
    if (phase == 12 || phase == 13) {
        guard = mmap(NULL, 2 * page, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0);
        assert(guard != MAP_FAILED);
        assert(!mprotect(guard + (phase == 12 ? 0 : page), page, PROT_READ | PROT_WRITE));
        cells = (int32_t *)(guard + page - 4);
    }
    if (phase != 13) cells[0] = pair[0];
    if (phase != 12) cells[1] = pair[1];
    app->base = phase ? (uint8_t *)image : NULL;
    image[obj / 8 + 2] = phase == 1 ? 0 : phase == 2 ? 8 : phase == 3 ? 0x1000 : (uintptr_t)cells;
    writes = 0;
    logbuf[0] = 0;
    if (reference) reference_tick(); else dm_ue_cvar_tick();
    if (phase != 13) pair[0] = cells[0];
    if (phase != 12) pair[1] = cells[1];
    if (guard) assert(!munmap(guard, 2 * page));
    dm_log("writes %d", writes);
    return logbuf;
}
C
} >"$work/check.c"
"$cc" -mcpu="$cpu" -O2 $san -I"$host" -Wall -Werror -Wno-unused-function \
    -c "$work/check.c" -o "$work/check.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/ue_cvar.rs -Clink-arg="$work/check.o" -o "$work/check"
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/check"
