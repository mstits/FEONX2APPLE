// All addresses are fabricated. Keep the fixture independent of real signals,
// guest memory, symbol lookup and external programs.
#include "dm.h"
#include <assert.h>
#include <dlfcn.h>
#include <mach/mach.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stddef.h>
#include <sys/ucontext.h>
#include <sys/wait.h>

_Static_assert(sizeof(module_t) == 2616 && offsetof(module_t, name) == 0 &&
               offsetof(module_t, base) == 24 && offsetof(module_t, size) == 32, "module");
_Static_assert(sizeof(struct sigaction) == 16 && offsetof(struct sigaction, sa_mask) == 8 &&
               offsetof(struct sigaction, sa_flags) == 12 && (SA_ONSTACK | SA_SIGINFO) == 0x41, "sigaction");
_Static_assert(sizeof(stack_t) == 24 && offsetof(stack_t, ss_flags) == 16 && SS_DISABLE == 4, "stack");
_Static_assert(offsetof(siginfo_t, si_addr) == 24 && offsetof(ucontext_t, uc_mcontext) == 48, "signal context");
_Static_assert(offsetof(_STRUCT_MCONTEXT64, __es.__esr) == 8 &&
               offsetof(_STRUCT_MCONTEXT64, __ss.__x) == 16 && offsetof(_STRUCT_MCONTEXT64, __ss.__fp) == 248 &&
               offsetof(_STRUCT_MCONTEXT64, __ss.__lr) == 256 && offsetof(_STRUCT_MCONTEXT64, __ss.__sp) == 264 &&
               offsetof(_STRUCT_MCONTEXT64, __ss.__pc) == 272, "arm64 state");
_Static_assert(CLOCK_MONOTONIC == 6 && SIGALRM == 14 && SIGBUS == 10 && SIGSEGV == 11 &&
               SIGTRAP == 5 && SIGILL == 4 && SIGABRT == 6, "Darwin constants");

void crash_thread_init(void);
void crash_watch_pregame_again(void);
void crash_set_dump_hook(void (*)(void));
void crash_set_wait_dump(void (*)(void));
void crash_set_trap_hook(int (*)(ucontext_t *));
int crash_fmt_addr(char *, size_t, const char *, uint64_t, const module_t *, const Dl_info *);
void crash_dump_stack(FILE *, uint64_t, uint64_t);
void dm_backtrace_to(FILE *, uint64_t);
void crash_off(const char *, uint64_t);
int test_sample(const char *);
uint64_t test_parse(const char *);
int test_stall(int, uint64_t, uint64_t, uint64_t, uint64_t, int, uint64_t *);

static const uint64_t page = 0x300000000, base = 0x400000000, host = 0x500000000;
static module_t modules[2];
module_t *g_mod = modules;
int g_nmod = 2;
module_t *module_of(const void *p) {
    for (int i = 0; i < g_nmod; i++)
        if ((uintptr_t)p - (uintptr_t)g_mod[i].base < g_mod[i].size) return g_mod + i;
    return NULL;
}

static int trial, launches, waits, installed, prepared, faults, traps, fatal, recursive;
static unsigned timer;
static _Atomic int stacks;
static _Thread_local void *stack_base;
static struct sigaction handlers[32];
static _STRUCT_MCONTEXT64 machine;
static ucontext_t context;
static siginfo_t info;
unsigned fixture_alarm(unsigned seconds) {
    unsigned previous = timer;
    timer = seconds;
    return previous;
}
int fixture_sigaction(int sig, const struct sigaction *sa, struct sigaction *old) {
    assert(sig > 0 && sig < 32);
    if (old) *old = handlers[sig];
    if (sa->sa_flags == (SA_ONSTACK | SA_SIGINFO)) {
        assert(!sa->sa_mask && sa->sa_sigaction);
        installed++;
    } else {
        assert(sa->sa_handler == SIG_IGN);
        installed--;
    }
    handlers[sig] = *sa;
    return 0;
}
int fixture_sigaltstack(const stack_t *s, stack_t *old) {
    assert(!old);
    if (s->ss_flags == SS_DISABLE) {
        assert(!s->ss_sp && !s->ss_size);
        stack_base = NULL;
        atomic_fetch_sub(&stacks, 1);
    } else {
        assert(!stack_base && !s->ss_flags && s->ss_sp && s->ss_size == 65536);
        stack_base = s->ss_sp;
        atomic_fetch_add(&stacks, 1);
    }
    return 0;
}
int fixture_dladdr(const void *p, Dl_info *out) {
    uintptr_t a = (uintptr_t)p;
    if (a < host || a >= host + 0x1000) return 0;
    *out = (Dl_info){"/dir/dmhost", (void *)host, a & 8 ? "second" : "first", (void *)(a & ~7ull)};
    return 1;
}
int fixture_vm_read(unsigned task, uintptr_t addr, size_t len, uintptr_t out, size_t *got) {
    (void)task;
    assert(len == 8 || len == 16 || len == 48 || len == 256);
    if (addr < page || addr > page + 0x1fff || addr % 8) return KERN_INVALID_ADDRESS;
    size_t index = (addr - page) / 8;
    *got = len;
    if ((index + trial) % 41 == 0) *got = len / 2;
    uint64_t *w = (uint64_t *)out;
    if (len == 16) {
        w[0] = (index + trial) % 19 ? addr + 16 : addr;
        w[1] = index % 4 ? base + index * 4 : host + index * 4;
    } else {
        for (size_t k = 0; k < len / 8; k++) {
            size_t n = index + k;
            switch ((n + trial) % 6) {
                case 0: w[k] = host + n * 4; break;
                case 1: w[k] = base + n * 4; break;
                case 2: w[k] = base + 1; break;
                case 3: w[k] = page + 512; break;
                default: w[k] = n;
            }
        }
    }
    return 0;
}
void dm_session_events_end_crash_sig(int sig) { assert(sig == fatal && timer == 15); }
void dm_vm_census(FILE *f) {
    fputs("census\n", f);
    if (recursive) handlers[SIGABRT].sa_sigaction(SIGABRT, &info, &context);
}
void dm_gfx_addr_note(uint64_t a, char *note, size_t size) {
    if (a % 16 == 0) snprintf(note, size, " synthetic");
}
int dm_focus_seen(void) { return 1; }
int guest_clock_frozen(void) { return 0; }

static char path[1600];
int fixture_spawn(pid_t *pid, const char *file, const posix_spawn_file_actions_t *actions,
                  const posix_spawnattr_t *attr, char *const argv[], char *const env[]) {
    assert(actions && !attr && env && !strcmp(file, "/usr/bin/sample"));
    assert(!strcmp(argv[0], file) && atoi(argv[1]) == getpid() && !strcmp(argv[2], "1"));
    assert(!strcmp(argv[3], "-f") && !strcmp(argv[4], path) && !argv[5]);
    launches++;
    if (trial % 5 == 0) return ENOENT;
    *pid = 112233;
    return 0;
}
pid_t fixture_waitpid(pid_t pid, int *status, int options) {
    assert(pid == 112233 && !options);
    if (!waits++) { errno = EINTR; return -1; }
    if (trial % 5 == 1) { errno = ECHILD; return -1; }
    *status = trial % 5 == 2 ? 9 : trial % 5 == 3 ? 256 : 0;
    return pid;
}

static void prep(void *p, size_t n) {
    assert(p == info.si_addr && n == (size_t)trial + 1);
    prepared++;
}
static int fault(void *p, int writing, void *uc) {
    assert(p == info.si_addr && uc == &context && writing == ((trial >> 1) & 1));
    return ++faults == trial % 4 + 1;
}
static int trap(ucontext_t *uc) { assert(uc == &context); traps++; return 1; }
static void resource(uint32_t tick, const char *why) { fprintf(stderr, "res %u %s\n", tick, why); }
static void dump(void) { fputs("dump\n", stderr); }
static void wait_dump(void) { fputs("wait\n", stderr); }

static void *init_stack(void *arg) {
    crash_thread_init();
    crash_thread_init();
    assert(stack_base);
    return arg;
}
static void diagnostic_trial(void) {
    static const char *tags[] = {NULL, "", "lr", "pc", "addr", "long name"};
    static const char *symbols[] = {NULL, "", "<redacted>", "entrypoint"};
    static const char *images[] = {NULL, "", "/some/name", "main", "folder/"};
    char b[128] = {0};
    Dl_info di = { images[trial % 5], (void *)host, symbols[trial % 4], (void *)(host + 4) };
    for (int i = 0; i < 6; i++) {
        size_t cap = (trial * 17 + i * 7) % sizeof(b);
        uint64_t addr = trial % 3 == 1 ? host + trial : (uint64_t)trial << 49;
        int n = crash_fmt_addr(cap ? b : NULL, cap, tags[i], addr, trial % 7 ? NULL : modules, trial % 11 ? &di : NULL);
        fprintf(stderr, "fmt %d <%s>\n", n, cap ? b : "");
    }
    uint64_t sp = page + trial * 8;
    switch (trial % 17) {
        case 0: sp = 0; break;
        case 1: sp = 16; break;
        case 2: sp = UINT64_MAX - 7; break;
        case 3: sp++; break;
    }
    crash_off("off", base + trial);
    dm_backtrace_to(stderr, sp);
    crash_dump_stack(stderr, host, sp);
}
static void watchdog_trial(void) {
    static const char *thresholds[] = {NULL, "0", "ignored", "-4", " +7s", "3601", "999999999999999999999", "1"};
    fprintf(stderr, "parsed %llu", test_parse(thresholds[trial % 8]));
    uint64_t now = trial;
    for (int j = 0; j < 96; ++j) {
        now += (trial + j) % 8;
        uint64_t elapsed = 999;
        int event = test_stall(j == 0, j / 6, (j % 7 == 0) ? now + 1 : now / 2,
                               now, trial % 24, (trial + j) % 19 != 0, &elapsed);
        fprintf(stderr, " %d/%llu", event, elapsed);
    }
    memset(path, 'a', sizeof(path));
    snprintf(path + trial * 6, sizeof(path) - trial * 6, " 'literal $(x)\n%d", trial);
    waits = launches = 0;
    int status = test_sample(path);
    assert(launches == 1 && status == (trial % 5 == 4 ? 0 : -1));
    fprintf(stderr, " spawn %d %d\n", status, waits);
}

static _Atomic int locked;
static void *deadline(void *unused) {
    (void)unused;
    sleep(20);
    _exit(98);
}
static void *lock_stderr(void *unused) {
    (void)unused;
    flockfile(stderr);
    atomic_store(&locked, 1);
    for (;;) pause();
}
static void simulate_crash(int held) {
    crash_set_dump_hook(dump);
    machine.__ss.__pc = base + 12;
    machine.__ss.__lr = host + 8;
    machine.__ss.__sp = page + 0x180;
    machine.__ss.__fp = page + 0x220;
    for (int i = 0; i < 29; ++i) machine.__ss.__x[i] = i % 4 ? (uint64_t)i : page + i * 8;
    setenv("DM_CRASH_PEEK", "sp+0x10,x8*,x29,x-1,x0-0x100*,sp-010,ignored,x2,sp+8*", 1);
    if (held) {
        pthread_t thread;
        assert(!pthread_create(&thread, NULL, lock_stderr, NULL));
        while (!atomic_load(&locked)) usleep(100);
    }
    handlers[fatal].sa_sigaction(fatal, &info, &context);
    assert(0);
}

int main(int argc, char **argv) {
    for (int i = 0; i < 32; i++) handlers[i].sa_handler = SIG_IGN;
    for (int i = 0; i < 2; i++) {
        modules[i].base = (void *)(base + i * 256);
        modules[i].size = 0x1000;
        strcpy(modules[i].name, i ? "overlap" : "mod");
    }
    context.uc_mcontext = &machine;
    info.si_addr = (void *)(base + 0x200);
    if (argc > 1) {
        pthread_t guard;
        assert(!pthread_create(&guard, NULL, deadline, NULL));
        fatal = atoi(argv[1]);
        recursive = argc > 2 && !strcmp(argv[2], "recursive");
        crash_install();
        simulate_crash(argc > 2 && !recursive);
    }
    for (trial = 0; trial < 256; trial++) {
        setenv("DM_STALL_LOG", trial & 1 ? "0" : "10", 1);
        if (trial % 3 == 0) setenv("DM_WATCH", "100", 1);
        else unsetenv("DM_WATCH");
        crash_install();
        assert(installed == 6 && timer == (trial % 3 == 0 ? 100 : 0));
        crash_install();
        installed -= 6; // The second install refreshes all six handlers.
        pthread_t th;
        assert(!pthread_create(&th, NULL, init_stack, NULL));
        assert(!pthread_join(th, NULL));
        assert(atomic_load(&stacks) == 1);
        machine.__es.__esr = (trial >> 1) << 6;
        prepared = faults = traps = 0;
        for (int i = 0; i < 4; i++) {
            dm_guest_write_prep_register(prep);
            dm_fault_hook_register(fault);
        }
        crash_set_trap_hook(trap);
        handlers[SIGTRAP].sa_sigaction(SIGTRAP, &info, &context);
        int sig = trial & 1 ? SIGSEGV : SIGBUS;
        handlers[sig].sa_sigaction(sig, &info, &context);
        dm_guest_write_prepare(info.si_addr, trial + 1);
        assert(traps == 1 && prepared == 4 && faults == trial % 4 + 1);
        dm_res_report_register(resource);
        assert(dm_res_report_cb() == resource);
        dm_res_report_cb()(trial, "test");
        crash_set_dump_hook(dump);
        crash_set_wait_dump(wait_dump);
        crash_watch_frame();
        crash_watch_pregame_done();
        crash_watch_frame();
        char stage[400];
        memset(stage, 'a' + trial % 26, sizeof(stage));
        stage[trial % 2 ? 399 : trial] = 0;
        crash_watch_progress(trial, stage);
        crash_dump_now("phase");
        crash_watch_progress(UINT32_MAX - trial, trial % 2 ? NULL : "");
        crash_dump_now("empty");
        assert(crash_watch_progress_count() == 3);
        crash_watch_pregame_again();
        crash_watch_frame();
        assert(crash_watch_progress_count() == 4);
        dm_crash_teardown();
        assert(!timer && !installed && !dm_res_report_cb() && !crash_watch_progress_count());
        for (int i = 0; i < 32; i++) assert(handlers[i].sa_handler == SIG_IGN);
        dm_guest_write_prepare(info.si_addr, trial + 1);
        assert(prepared == 4);
        crash_dump_now("reset");
        diagnostic_trial();
        watchdog_trial();
    }
    puts("completed 256 rounds");
    return 0;
}
