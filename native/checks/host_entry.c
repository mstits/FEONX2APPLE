// Synthetic host callbacks. No executable modules, graphics or game files.
#include "dm.h"
#include "dm_lan_peers.h"
#include "front.h"
#include "session_events.h"
#include "sysprof.h"
#include <assert.h>
#include <stdarg.h>
#include <sys/resource.h>
#include <sys/sysctl.h>

_Static_assert(sizeof(struct kinfo_proc) == 648 &&
               offsetof(struct kinfo_proc, kp_proc.p_starttime) == 0 &&
               sizeof(struct timeval) == 16 && RLIMIT_NOFILE == 8 &&
               CTL_KERN == 1 && KERN_PROC == 14 && KERN_PROC_PID == 1, "Darwin ABI");
_Static_assert(sizeof(g_flag) == 24 && ARM32_STACK_START == 0x10000000, "dm.h ABI");

static unsigned trial, count, next = 1024;
static dm_game_t game;
static unsigned char memory[65536] __attribute__((aligned(16)));
int g_is_arm32;
uint8_t *g_guest32_base = memory;

void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
    // Observe fatal diagnostics without generating crash reports.
    if (!strncmp(fmt, "[dm] FATAL ", 11)) exit(91);
}

void feo_nvn_dirty_init(void) {}
void feo_regions_init(void) {}
void feo_fdstat_init(void) {
    trial = atoi(getenv("ROUND"));
    g_is_arm32 = trial & 1;
    printf("fdstat %u\n", trial);
    game = (dm_game_t){
        .id = "fixture-profile", .args = trial & 2 ? "  test   a\tb  xx   " : "",
        .modules = {"main", "sub", "sub1", "sub11", "sdk"}, .nmod = 5,
        .build_modules = {{NULL, "skip"}, {"alpha", "sub11 main sdk sub1"},
                          {"beta", "sub1 sub11 sub main sdk"},
                          {"0123456789abcdef0123456789abcdef", "sdk main"},
                          {"none", "sub12"}}, .nbuild_modules = 5
    };
    static const char *keys[] = {"DM_THR", "DM_SVC", "DM_FS", "DM_DBG", "DM_IMPORTS",
                                 "DM_BOOTPROF", "DM_FIXED_TIME"};
    for (int i = 0; i < 7; ++i) if (trial & (1u << (i + 1))) setenv(keys[i], i & 1 ? "0" : "", 1);
    if (trial >= 256 && trial < 512) setenv("DM_PRELOAD", "", 1);
    struct rlimit limit;
    assert(!getrlimit(RLIMIT_NOFILE, &limit));
    limit.rlim_cur = 256;
    if (trial & 4) limit.rlim_max = 1024;
    assert(!setrlimit(RLIMIT_NOFILE, &limit));
}

int dm_check_tables(void) { puts("tables"); return trial % 3; }
int dm_game_init(const char *dir) {
    printf("profile %s\n", dir ? dir : "null");
    return trial != 600;
}
const dm_game_t *dm_game_cur(void) { return &game; }
const char *dm_game_app_title_id(void) { return "app-fixture"; }
int mtl_pso_prebuild_tool(void) { puts("prebuild"); return getenv("PSO") ? atoi(getenv("PSO")) : 0; }
static const dm_lan_hooks_t hooks;
const dm_lan_hooks_t *dm_lan_hooks(void) { return &hooks; }
void dm_net_set_lan_hooks(const dm_lan_hooks_t *p) { assert(p == &hooks); puts("lan"); }
#define STUB(name) void name(void) { puts(#name); }
STUB(dm_sysprof_start)
STUB(crash_install)
STUB(dm_term_install)
STUB(svc_thread_dump)
STUB(dm_exl_fake_rtld)
STUB(dm_cheats_init)
STUB(probe_install)
STUB(hid_keys_init)
STUB(stubs_report)
STUB(dm_ue_malloc_install)
STUB(crash_thread_init)
STUB(dm_fps_state_apply)
STUB(dm_mods_report)
STUB(dm_session_events_start)
STUB(guest_thread_init)
STUB(run_module_inits)
STUB(dm_oodle_job_maybe)
STUB(dm_glslc_serve_maybe)
#define BASE UINT64_C(9000000000000000000)
uint64_t now_ns(void) {
    static unsigned tick;
    return BASE + tick++ * (trial + 1) * UINT64_C(100000);
}
void dm_diag_samplers_start(void) {
    assert(g_t0_ns <= BASE && BASE - g_t0_ns < UINT64_C(60000000000));
    printf("flags %d%d%d%d%d%d\n", g_flag.thr, g_flag.svc, g_flag.fs,
           g_flag.dbg, g_flag.imports, g_flag.bootprof);
}
void dm_session_events_init(const char *dir, const char *id, int reg) {
    assert(!dir && reg == 1);
    struct rlimit limit;
    assert(!getrlimit(RLIMIT_NOFILE, &limit));
    printf("session %s %s %llu\n", id, getenv("TZ") ?: "-", limit.rlim_cur);
}
const char *dm_sh_chain(void) { return "fixture-chain"; }
void crash_set_dump_hook(void (*hook)(void)) { assert(hook == svc_thread_dump); hook(); }
int dm_exl_mod_modules(const char **names, int n, int room) {
    assert(room == 8);
    for (unsigned i = 0; i < trial % 9; ++i) names[n++] = "extra";
    return n;
}
void load_modules(const char *dir, const char **names, int n) {
    printf("load %s %d", dir, n);
    for (int i = 0; i < n; ++i) printf(" [%s]", names[i]);
    puts("");
}
int dm_sdk_major(void) { puts("sdk"); return 3; }
void front_run(void (*guest)(void)) { puts("front"); guest(); puts("done"); }
void guest_gate_stack(int own) { assert(!own); puts("stack"); }
void dm_oodle_serve_maybe(int late) { printf("oodle %d\n", late); }
uint32_t svc_thread_main_init(void) { return 0xabcdef00u + trial; }

static void boot(void) { puts("call"); }
static void init(uint64_t handle, uint64_t arg) {
    assert(handle == 0xabcdef00u + trial && !arg);
    puts("initialize");
}
static void set_count(int n) {
    assert(n >= 1 && n <= 63);
    count = n;
    printf("argc %d\n", n);
}
static void set_args(char **args) {
    for (unsigned i = 0; i < count; ++i) printf(" [%s]", args[i]);
    puts("");
    assert(!args[count]);
}
void *guest_sym(const char *name) {
    printf("resolve %s\n", name);
    if (trial == 601 && !strcmp(name, "nninitStartup")) return NULL;
    const int argc = strstr(name, "SetHostArgc") != NULL;
    const int argv = strstr(name, "SetHostArgv") != NULL;
    if (g_is_arm32) {
        if ((argc && (trial & 8)) || (argv && (trial & 16))) return NULL;
        if (argc) return memory + 4;
        if (argv) return memory + 8;
        return memory + (!strcmp(name, "nnosInitialize") ? 12 : 16);
    }
    if (argc) return (void *)set_count;
    if (argv) return (void *)set_args;
    return !strcmp(name, "nnosInitialize") ? (void *)init : (void *)boot;
}
void arm32_thread_init(uint32_t top) { assert(top == 0x10400000); puts("arm stack"); }
uint32_t arm32_alloc_aux(size_t size, size_t align) {
    unsigned offset = (next + align - 1) & ~(align - 1);
    next = offset + size;
    assert(next <= sizeof(memory));
    printf("aux %u %zu %zu\n", offset, size, align);
    return offset;
}
uint32_t arm32_call(uint32_t pc, uint32_t r0, uint32_t r1, uint32_t r2, uint32_t r3) {
    assert(!r1 && !r2 && !r3);
    printf("call32 %u %u\n", pc, r0);
    if (pc == 4) set_count(r0);
    if (pc == 8) {
        uint32_t *args = arm32_ptr(r0);
        unsigned i = 0;
        while (args[i]) {
            assert(i < 63 && args[i] < next);
            printf(" [%s]", (char *)arm32_ptr(args[i++]));
        }
        puts("");
        if (count) assert(count == i);
    }
    if (pc == 12) init(r0, 0);
    return 0;
}
