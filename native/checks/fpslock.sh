#!/bin/sh
# Exercise the Rust frame limiter ABI against the pinned C code on
# synthetic module images only. No display or game process is involved.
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

cat >"$work/check.c" <<'C'
#define DM_GAME_PROFILE_IMPL
#define DM_LOG_IMPL
#define dm_fps_lock_engine reference_engine
#define dm_fps_lock_tick reference_tick
#define dm_fpslock_teardown reference_teardown
#define dm_ctl_cvar_f32 reference_ctl_f32
#define dm_ctl_cvar_i32 reference_ctl_i32
#define dm_ctl_memdump reference_ctl_memdump
#define dm_ctl_peek reference_ctl_peek
#include "hle_fpslock.c"
#undef dm_fps_lock_engine
#undef dm_fps_lock_tick
#undef dm_fpslock_teardown
#include <assert.h>
#include <math.h>
#include <stddef.h>
#include <stdarg.h>
#include <sys/mman.h>

int dm_fps_lock_engine(void);
void dm_fps_lock_tick(void);
void dm_fpslock_teardown(void);

#define FIELD(T,F,O,S) _Static_assert(offsetof(T,F) == O && sizeof(((T*)0)->F) == S, #T "." #F)
_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8, "module layout");
_Static_assert(sizeof(dm_game_t) == 2456 && _Alignof(dm_game_t) == 8, "profile layout");
FIELD(module_t, name, 0, 16);
FIELD(module_t, base, 24, 8);
FIELD(module_t, size, 32, 8);
FIELD(module_t, guest_size, 40, 8);
FIELD(module_t, text_end, 64, 8);
FIELD(module_t, ro_off, 72, 8);
FIELD(module_t, data_off, 80, 8);
FIELD(module_t, ue_cvar, 144, 320);
FIELD(module_t, ue_cvar[0].off, 176, 8);
FIELD(module_t, n_ue_cvar, 464, 4);
FIELD(module_t, fps_target_ptr, 472, 8);
FIELD(module_t, lanoire_render_skip, 480, 8);
FIELD(module_t, fps_interval_u8, 488, 8);
FIELD(module_t, fps_mode_u8, 496, 8);
FIELD(module_t, fps_mode_i32, 504, 8);
FIELD(module_t, fromsoft_flipper_table, 512, 8);
FIELD(module_t, fromsoft_flipper_count, 520, 4);
FIELD(module_t, nlg_limit_ms, 528, 8);
FIELD(module_t, criterion_mode_off, 536, 8);
FIELD(module_t, criterion_step_ptr, 544, 8);
FIELD(module_t, criterion_ticks_off, 552, 4);
FIELD(module_t, fps_startup_interval, 560, 8);
FIELD(module_t, fps_low_rate_flag, 576, 8);
FIELD(module_t, fps_target_field, 584, 4);
FIELD(module_t, fps_target_copies, 588, 1);
FIELD(module_t, fps_target_f32, 592, 4);
FIELD(module_t, liquid_render_period, 600, 8);
FIELD(module_t, cry_maxfps, 608, 8);
FIELD(module_t, cry_render_period, 616, 8);
FIELD(module_t, monolith_interval, 624, 8);
FIELD(module_t, native_fps_blocked, 2172, 4);
FIELD(module_t, ue_fixed_ptr, 2176, 8);
FIELD(module_t, ue_fixed_field, 2184, 4);
FIELD(module_t, ue_fixed_flag, 2188, 4);
FIELD(module_t, unity_target_fps, 2192, 8);
FIELD(module_t, unity_nvn_count, 2200, 4);
FIELD(module_t, unity_nvn_period, 2204, 4);
FIELD(module_t, unity_nvn_single_vblank, 2208, 4);
FIELD(module_t, unity_qs_ptr, 2216, 8);
FIELD(module_t, unity_qs_idx, 2224, 4);
FIELD(module_t, unity_qs_arr, 2228, 4);
FIELD(module_t, unity_qs_size, 2232, 4);
FIELD(module_t, unity_qs_vsync, 2236, 4);
FIELD(module_t, file_image_len, 2288, 8);
FIELD(module_t, back_off, 2304, 8);
FIELD(module_t, build_id, 2320, 33);
FIELD(dm_game_t, fps_target, 2376, 4);
FIELD(dm_game_t, fps_max, 2380, 4);
FIELD(dm_game_t, ue_fps_cvar, 2392, 8);

static dm_game_t profile;
const dm_game_t *dm_game_cur(void) { return &profile; }
static int high;
int nvn_fps_high_now(void) { return high; }
static module_t modules[3];
module_t *g_mod = modules;
int g_nmod;

// Keep the same addresses in both passes. Trace every prepare call before
// its store, including its byte width and the previous contents.
enum { MEM = 0x4000, FRAMES = 20 };
static uint8_t *image;
static struct sample {
    int engine;
    unsigned used;
    uint8_t bytes[MEM];
    char log[8192];
} trace[2][FRAMES], *current;

void dm_log(const char *fmt, ...) {
    size_t left = sizeof current->log - current->used;
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(current->log + current->used, left, fmt, ap);
    va_end(ap);
    assert(n >= 0 && (size_t)n + 2 <= left);
    current->used += n;
    current->log[current->used++] = '\n';
}

void dm_guest_write_prepare(void *p, size_t size) {
    uintptr_t off = (uintptr_t)p - (uintptr_t)image;
    assert(size == 1 || size == 4 || size == 8);
    assert(off <= MEM - size && off % size == 0);
    uint64_t prev = 0;
    memcpy(&prev, p, size);
    dm_log("write %zu %zu %llu", (size_t)off, size, (unsigned long long)prev);
    // A callback can invalidate an adjacent value read with the first copy.
    if (off == 0x2310) {
        uint32_t unset = 0;
        memcpy(image + off + 4, &unset, sizeof unset);
    }
}

static void word(unsigned off, uint32_t val) { memcpy(image + off, &val, sizeof val); }
static void real(unsigned off, float val) { memcpy(image + off, &val, sizeof val); }
static void pointer(unsigned off, unsigned to) {
    uintptr_t p = to > 16 ? (uintptr_t)(image + to) : to;
    memcpy(image + off, &p, sizeof p);
}

static module_t *configure(unsigned trial) {
    static const int rates[] = {0, 30, 60, 120};
    static const char *overrides[] = {NULL, "60", "120", "30", "0", "59", NULL, "120", NULL};
    const char *override = overrides[trial % 9];
    if (override) assert(!setenv("DM_FPS_TARGET", override, 1));
    else assert(!unsetenv("DM_FPS_TARGET"));
    profile = (dm_game_t){ .fps_target = rates[(trial / 9) % 4],
                           .fps_max = trial % 7 ? 120 : 60,
                           .ue_fps_cvar = trial % 11 ? "t.MaxFPS" : "CustomRate" };
    memset(modules, 0, sizeof modules);
    memset(image, 0, MEM);
    g_nmod = 1 + (int)(trial % 3);
    module_t *m = &modules[g_nmod - 1];
    strcpy(m->name, trial % 37 ? "main" : "other");
    m->size = m->guest_size = MEM;
    m->base = image;
    m->ro_off = 0x400;
    m->data_off = 0x1000;
    m->native_fps_blocked = trial % 41 == 0;
    if (trial % 31 == 0) return m;
    m->fps_startup_interval = 0x1000;
    image[0x1000] = trial % 2;
    if (trial % 29 == 0) return m;

    switch (trial % 8) {
    case 0: m->liquid_render_period = 0x410; break;
    case 1: m->fps_interval_u8 = 0x1004; break;
    case 2: m->fps_mode_u8 = 0x1005; break;
    case 3: m->fps_mode_i32 = 0x1008; break;
    default:
        m->fps_target_ptr = 0x1010;
        m->fps_target_field = 4;
        m->fps_target_copies = (trial / 8) % 6;
        m->fps_target_f32 = trial % 8 != 4;
        if (trial % 8 == 7) m->lanoire_render_skip = 0x1018;
    }
    m->fromsoft_flipper_table = 0x420;
    m->fromsoft_flipper_count = trial % 34;
    m->nlg_limit_ms = 0x4a0;
    m->criterion_mode_off = 0x1040;
    m->criterion_step_ptr = 0x1048;
    m->criterion_ticks_off = 0x10;
    m->cry_maxfps = 0x1050;
    m->cry_render_period = 0x1054;
    m->monolith_interval = 0x1058;
    m->ue_fixed_ptr = 0x1060;
    m->ue_fixed_field = 8;
    m->ue_fixed_flag = (12 << 8) | 4;
    m->n_ue_cvar = 3;
    const char *names[] = {"t.MaxFPS", "nvn.SyncInterval", "rhi.SyncInterval"};
    for (int i = 0; i < 3; i++) {
        strcpy(m->ue_cvar[i].name, names[i]);
        m->ue_cvar[i].off = 0x1080 + 0x20 * i;
    }
    m->unity_target_fps = trial % 13 ? 0x1100 : m->cry_maxfps;
    m->unity_nvn_count = 0x1104;
    m->unity_nvn_period = 0x1108;
    m->unity_nvn_single_vblank = trial % 5 != 0;
    m->unity_qs_ptr = 0x1110;
    m->unity_qs_idx = 4;
    m->unity_qs_arr = 8;
    m->unity_qs_size = 8;
    m->unity_qs_vsync = 4;
    return m;
}

// Delayed initialization, frame caps, mixed valid/invalid values, live
// changes, high-rate fallback and enough rewrites to exhaust log budgets.
static void perturb(unsigned trial, unsigned frame) {
    static const float rates[] = {0, 30, 60, 120, NAN, INFINITY, -1, 10, 121, 6000, 50};
    static const float periods[] = {0, 1.f/60, .022f, .1f, 1.f/120, .101f, NAN, -1, .033f};
    unsigned n = trial + frame;
    float rate = rates[n % 11], secs = periods[n % 9];
    unsigned bad = frame == 0 ? 0 : frame == 1 ? 8 : 16;
    real(0x410, rate);
    for (unsigned i = 0; i < 32; i++) real(0x420 + 4*i, periods[(n+i)%9]);
    real(0x4a0, 8 + n % 96);
    image[0x1004] = n % 4;
    image[0x1005] = n % 5;
    word(0x1008, n % 10);
    pointer(0x1010, frame < 3 ? bad : 0x2000);
    image[0x1018] = n % 3;
    for (int i = 0; i < 4; i++) {
        if (trial % 8 == 4) word(0x2004 + 4*i, (n+i)%125);
        else real(0x2004 + 4*i, rates[(n+i)%11]);
    }
    word(0x1040, n % 3);
    pointer(0x1048, frame < 3 ? bad : 0x2100);
    word(0x2110, 1920000 / (10 + (n % 115)));
    word(0x2118, 19200000 / (10 + (n % 115)));
    real(0x2130, secs);
    real(0x2150, 1.f/30);
    word(0x1050, n % 123);
    real(0x1054, secs);
    word(0x1058, n % 6);
    pointer(0x1060, 0x2200);
    real(0x2208, rate);
    image[0x220c] = frame % 2 ? 4 : 0;
    for (int i = 0; i < 3; i++) {
        unsigned obj = 0x2300 + 0x10*i;
        pointer(0x1090 + 0x20*i, frame < 3 ? bad : obj);
        for (int j = 0; j < 2; j++) {
            if (i) word(obj+4*j, (n+i+j)%6);
            else real(obj+4*j, rates[(n+j)%11]);
        }
    }
    if (frame == 3) {
        // One accessible copy and the next in a guard page. A bulk read
        // fails here, but the first copy must still be serviced.
        pointer(0x10d0, MEM - 4);
        word(MEM - 4, 3);
    }
    if (frame == 5) {
        word(0x2310, 3);
        word(0x2314, 3);
    }
    word(0x1100, 30 + n % 90);
    word(0x1104, frame % 3);
    real(0x1108, secs);
    pointer(0x1110, frame < 3 ? bad : 0x2400);
    unsigned level = n % 67;
    word(0x2404, level);
    pointer(0x2408, 0x2500);
    word(0x2504 + 8*level, n % 6);
}

static void pass(unsigned trial, int rust) {
    configure(trial);
    for (unsigned frame = 0; frame < FRAMES; frame++) {
        high = frame % 4 ? 120 : 60;
        if (frame % 5 != 4) perturb(trial, frame);
        current = &trace[rust][frame];
        memset(current, 0, sizeof *current);
        if (!frame && trial % 2) {
            if (rust) dm_fps_lock_tick(); else reference_tick();
        }
        current->engine = rust ? dm_fps_lock_engine() : reference_engine();
        if (rust) dm_fps_lock_tick(); else reference_tick();
        memcpy(current->bytes, image, MEM);
        if (rust && memcmp(current, &trace[0][frame], sizeof *current)) {
            fprintf(stderr, "Trial %u frame %u\nC %d\n%sRust %d\n%s", trial, frame,
                    trace[0][frame].engine, trace[0][frame].log, current->engine, current->log);
            abort();
        }
    }
    if (rust) dm_fpslock_teardown(); else reference_teardown();
}

// A session with a low-rate flag must not affect an unrelated field at
// the same offset in the next module. The C reference retains this offset.
static void low_rate_session(void) {
    current = &trace[0][0];
    for (int rust = 0; rust <= 1; rust++) {
        current->used = 0;
        module_t *m = configure(5);
        assert(!setenv("DM_FPS_TARGET", "30", 1));
        m->fps_low_rate_flag = 0x101a;
        if (rust) dm_fps_lock_tick(); else reference_tick();
        assert(image[0x101a] == 1);
        if (rust) dm_fpslock_teardown(); else reference_teardown();
    }
    current->used = 0;
    configure(5);
    assert(!setenv("DM_FPS_TARGET", "30", 1));
    dm_fps_lock_tick();
    assert(!image[0x101a]);
    dm_fpslock_teardown();
}

void run_checks(void) {
    size_t page = (size_t)getpagesize();
    assert(MEM % page == 0);
    image = mmap(NULL, MEM + page, PROT_READ | PROT_WRITE,
                 MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(image != MAP_FAILED && !mprotect(image + MEM, page, PROT_NONE));
    for (unsigned i = 0; i < 256; i++) {
        pass(i, 0);
        pass(i, 1);
    }
    low_rate_session();
    assert(!munmap(image, MEM + page));
    puts("Frame limiter matched 256 sessions, 5120 frame images, write traces and logs. Low-rate flag resets on relaunch.");
}
C
"$cc" -mcpu="$cpu" -O2 $san -I"$host" -Wall -Werror -Wno-unused-function \
    -c "$work/check.c" -o "$work/check.o"
cat >"$work/check.rs" <<RS
#[path = "$PWD/native/profile.rs"]
mod profile;
#[path = "$PWD/native/fpslock.rs"]
mod fpslock;

unsafe extern "C" { fn run_checks(); }
fn main() {
    // SAFETY: the synchronous C fixture owns the synthetic module storage.
    unsafe { run_checks(); }
}
RS
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    "$work/check.rs" -Clink-arg="$work/check.o" -o "$work/check"
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/check"
