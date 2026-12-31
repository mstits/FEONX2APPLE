// The same fixture drives the pinned C implementation and the Rust port.
// Real sparse files are private to the test directory. Simulated pressure
// controls the clock, capacity, dirty counts and diagnostic counters.
#include "dm.h"
#include <CoreFoundation/CoreFoundation.h>
#include <assert.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <sched.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <time.h>

#define M (UINT64_C(1) << 20)
#define GIB (UINT64_C(1) << 30)
_Static_assert(sizeof(struct statfs) == 2168 && offsetof(struct statfs, f_bavail) == 24 &&
               offsetof(struct statfs, f_flags) == 64 && offsetof(struct statfs, f_fstypename) == 72, "statfs");
_Static_assert(sizeof(struct rusage_info_v4) == 296 && offsetof(struct rusage_info_v4, ri_pageins) == 48 &&
               offsetof(struct rusage_info_v4, ri_diskio_bytesread) == 144 &&
               offsetof(struct rusage_info_v4, ri_logical_writes) == 232 &&
               offsetof(struct rusage_info_v4, ri_lifetime_max_phys_footprint) == 240, "rusage");
_Static_assert(F_PUNCHHOLE == 99 && sizeof(fpunchhole_t) == 24 && MINCORE_MODIFIED == 4 &&
               MNT_LOCAL == 0x1000 && RUSAGE_INFO_V4 == 4 && kCFNumberSInt64Type == 4 &&
               O_NOFOLLOW == 0x100 && _CS_DARWIN_USER_TEMP_DIR == 65537, "Darwin ABI");

static unsigned trial, second, sweep_count, capacity_calls, map_calls, fail_map, scan_calls;
static int script = -1;
static size_t pg, dirty_left, spans[6];
static uintptr_t touched[2];
static size_t observed_dirty, observed_touched;
static const dm_game_t profile = {.app_pool = 21 * GIB};
const dm_game_t *dm_game_cur(void) { return &profile; }

void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
    if (!strncmp(fmt, "[dm] FATAL ", 11)) exit(91);
}

void dm_session_events_end_crash_exit(int code) {
    assert(code == 87);
    printf("stop %u cap %u scans %u sweeps %u\n", second, capacity_calls, scan_calls, sweep_count);
    fflush(stdout);
}

void gf_spans(size_t *out) { memcpy(out, spans, sizeof spans); }
void gf_sweep(void) { sweep_count++; }

int gf_sleep(unsigned sec) {
    assert(sec == 1 && script >= 0);
    if (second == 23) return 1;
    ++second;
    dirty_left = (second < 3 ? 12 : second == 3 ? 4 : 0) * M / pg;
    if (script == 8) dirty_left = 20 * M / pg;
    if (script == 13) dirty_left = (trial * 661 + second * 137) % (18*M / pg);
    return 0;
}

void *gf_mmap(void *addr, size_t n, int prot, int flags, int fd, off_t off) {
    if (fd >= 0) {
        assert(fcntl(fd, F_GETFD) & FD_CLOEXEC);
        struct stat st;
        assert(!fstat(fd, &st) && st.st_nlink == 0 && st.st_size == (off_t)n);
        if (++map_calls == fail_map) { errno = ENOMEM; return MAP_FAILED; }
    }
    return mmap(addr, n, prot, flags, fd, off);
}

int gf_mincore(void *base, size_t len, char *vec) {
    assert(len <= 16*M && len % pg == 0);
    ++scan_calls;
    if (script < 0) {
        // Dirty bits can change during filesystem writeback, even with
        // resident pages. Count the kernel reply the implementation saw,
        // and independently check that both wired pages were visited.
        int rc = mincore(base, len, vec);
        if (!rc) {
            for (size_t i = 0; i < len/pg; ++i)
                if (vec[i] & MINCORE_MODIFIED) ++observed_dirty;
            for (int i = 0; i < 2; ++i) {
                uintptr_t offset = touched[i] - (uintptr_t)base;
                if (offset < len) {
                    assert(vec[offset/pg] & MINCORE_INCORE);
                    ++observed_touched;
                }
            }
        }
        return rc;
    }
    if (script == 7) { errno = ENOMEM; return -1; }
    size_t n = len / pg, dirty = dirty_left < n ? dirty_left : n;
    memset(vec, MINCORE_MODIFIED, dirty);
    memset(vec + dirty, MINCORE_MODIFIED_OTHER, n - dirty);
    dirty_left -= dirty;
    return 0;
}

int gf_fstatfs(int fd, struct statfs *fs) {
    assert(fcntl(fd, F_GETFD) >= 0);
    uint64_t avail = 20 * GIB;
    if (script < 0) {
        if (trial % 17 == 2) { errno = EIO; return -1; }
        if (trial % 17 == 3) avail = 3 * GIB;
        if (trial % 17 == 4) avail = 32 * M;
        if (trial % 17 == 5) avail = 7 * GIB;
    } else if (second) {
        switch (script) {
        case 0: case 1:
            avail = (second <= 2 ? 117 : second == 3 ? 109 :
                     script == 0 ? 105 : second == 4 ? 101 : 95) * M;
            break;
        case 2: case 3: case 4:
            avail = (second <= 2 ? 117 : second == 3 ? 90 :
                     script == 2 ? 80 : script == 3 ? 49 : 90 - 10 * (second-3)) * M;
            break;
        case 5: if (second >= 5) avail = 99 * M; break;
        case 6: if (second % 3) { errno = EIO; return -1; } break;
        case 7: case 8: avail = 112 * M; break;
        case 9: avail = 55 * M; break;
        case 10: avail = 0; break;
        case 11: avail = 2149 * M; break;
        case 12: avail = 2200 * M; break;
        case 13:
            // A pressure trace that can stay alive on purgeable space,
            // move into and out of the warning band, or skip a scan.
            switch ((trial*7 + second*13) % 17) {
            case 0: errno = EIO; return -1;
            case 1: case 2: case 3: avail = 3 * GIB; break;
            case 4: case 5: avail = (2140 + trial%75) * M; break;
            default: avail = (72 + (trial*23 + second*29) % 84) * M; break;
            }
            break;
        }
    }
    *fs = (struct statfs){.f_bsize=4096, .f_bavail=avail/4096,
                          .f_flags=trial % 19 == 8 ? 0 : MNT_LOCAL};
    strcpy(fs->f_fstypename, trial % 19 == 7 ? "hfs" : "apfs");
    return 0;
}

Boolean gf_capacity(CFURLRef url, CFStringRef key, void *value, CFErrorRef *error) {
    assert(url && key == kCFURLVolumeAvailableCapacityForImportantUsageKey && value && !error);
    ++capacity_calls;
    int64_t bytes = 20 * GIB;
    if (script < 0) {
        if (trial % 17 == 5) bytes = 7 * GIB;
        if (trial % 17 == 6) return false;
        if (trial % 17 == 7) bytes = -42;
        if (trial % 17 == 8) {
            *(CFTypeRef *)value = CFRetain(kCFBooleanTrue);
            return true;
        }
    } else if (second) {
        bytes = (script == 2 || script == 3 || script == 9) ? 500*M :
                script == 4 ? (int64_t)(160 - 10 * (int)second) * (int64_t)M :
                script == 13 ? (120 + (trial*19 + second*3)%51)*M : 0;
    }
    *(CFTypeRef *)value = CFNumberCreate(NULL, kCFNumberSInt64Type, &bytes);
    return true;
}

int gf_sysctl(const char *key, void *buf, size_t *n, void *newp, size_t newlen) {
    assert(!strcmp(key, "hw.memsize") && *n == 8 && !newp && !newlen);
    if (script == 6) return -1;
    *(uint64_t *)buf = script == 12 ? 8*M : script == 13 ? (trial%64)*M : 64*GIB;
    return 0;
}

int gf_rusage(int pid, int flavor, rusage_info_t *out) {
    assert(pid == getpid() && flavor == RUSAGE_INFO_V4);
    if (script == 6) return -1;
    *(struct rusage_info_v4 *)out = (struct rusage_info_v4){
        .ri_pageins = 991, .ri_diskio_bytesread = 5*GIB,
        .ri_logical_writes = 6*GIB, .ri_lifetime_max_phys_footprint = 7*GIB};
    return 0;
}

#ifdef REFERENCE
static int gf_task(mach_port_t task, int flavor, task_info_t out, mach_msg_type_number_t *count) {
    assert(task == mach_task_self() && flavor == TASK_VM_INFO && *count == TASK_VM_INFO_COUNT);
    *(task_vm_info_data_t *)out = (task_vm_info_data_t){
        .phys_footprint=GIB, .internal=2*GIB, .compressed=3*GIB, .external=4*GIB};
    return KERN_SUCCESS;
}
static uint8_t *g_as, *g_heap, *g_stack, *g_alias;
static size_t g_reserve, g_stack_cap;
static _Atomic size_t g_heap_seen;
static _Atomic uint64_t g_alias_hw;
static _Atomic int g_gf_stop;
static void guest_file_sweep(void) { gf_sweep(); }
#define bg_sleep gf_sleep
#define mmap gf_mmap
#define mincore gf_mincore
#define fstatfs gf_fstatfs
#define CFURLCopyResourcePropertyForKey gf_capacity
#define proc_pid_rusage gf_rusage
#define sysctlbyname gf_sysctl
#define task_info gf_task
#include "reference.inc"
#undef mmap
void gf_init(uintptr_t base, size_t len) {
    g_as = (void *)base;
    g_reserve = len;
    g_heap = g_as + pg;
    g_heap_seen = spans[1] - pg;
    g_stack = (void *)spans[2];
    g_stack_cap = spans[3];
    g_alias = (void *)spans[4];
    g_alias_hw = spans[5];
    guest_file_init();
}
void gf_teardown(void) {
    for (int i=0; i<g_gf_n; ++i) close(g_gf_tab[i]);
    g_gf_n = 0;
    g_gf_punched = 0;
    guest_file_teardown();
}
void gf_run(void) { guest_file_thread(NULL); }
void gf_punch(uintptr_t lo, uintptr_t hi) { guest_file_punch(lo, hi); }
uint64_t gf_punched(void) { return g_gf_punched; }
int gf_flags(void) { return !!g_gf_n + 2*g_gf_punch; }
double gf_dirty(void) { return guest_file_dirty(pg); }
size_t gf_opened(void) { return guest_file_opened_bytes(pg); }
size_t gf_chunk(size_t total, size_t pref) {
    int n = 0;
    g_gf_chunk_pref = pref;
    size_t chunk = guest_file_chunk_for(total, &n);
    assert(n > 0 && n <= GF_MAX);
    return chunk;
}
#else
void gf_init(uintptr_t base, size_t len);
void gf_teardown(void);
void gf_run(void);
void gf_punch(uintptr_t lo, uintptr_t hi);
uint64_t gf_punched(void);
int gf_flags(void);
double gf_dirty(void);
size_t gf_opened(void);
size_t gf_chunk(size_t total, size_t pref);
#endif

static unsigned fds(void) {
    unsigned count = 0;
    for (int fd=0; fd<256; ++fd) count += fcntl(fd, F_GETFD) >= 0;
    return count;
}

static void setup(uint8_t *base, size_t len) {
    spans[0] = (uintptr_t)base;
    spans[1] = 18*M + trial * 113;
    spans[2] = (uintptr_t)base + 20*M + trial;
    spans[3] = 3*M + trial * 7;
    spans[4] = (uintptr_t)base + 40*M;
    spans[5] = trial % 3 ? 26*M : trial * 37;
    gf_init((uintptr_t)base, len);
}

static void roundtrip(void) {
    char size[32], stale[128];
    snprintf(size, sizeof size, "%uM", 64 + trial % 5);
    const char *chunks[] = {size, "0x4000000", "65536k", "64m", "", "1G"};
    setenv("DM_GUEST_FILE", trial % 13 ? "  2" : "0", 1);
    if (trial % 26 == 0) unsetenv("DM_GUEST_FILE");
    setenv("DM_GUEST_FILE_DIR", trial % 17 == 9 ? "absent" : trial % 2 ? "sparse/" : "sparse", 1);
    setenv("DM_GUEST_FILE_MIN_FREE", trial % 11 ? "100M" : "0", 1);
    setenv("DM_GUEST_FILE_CHUNK", chunks[trial % 6], 1);
    setenv("DM_GUEST_FILE_PUNCH", trial % 7 ? "1" : "0", 1);
    map_calls = capacity_calls = scan_calls = 0;
    fail_map = trial % 17 == 10 ? 1 : trial % 17 == 11 ? 2 : 0;
    const size_t len = 69*M + (trial+1)*pg;
    size_t total = (trial+1)*GIB + (trial % 2 ? pg : 0);
    printf("trial %u chunk %zu\n", trial, gf_chunk(total, (64+trial%7)*M));
    uint8_t *base = mmap(NULL, len, PROT_NONE, MAP_PRIVATE|MAP_ANON, -1, 0);
    uint8_t *img = mmap(NULL, len+12*pg, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANON, -1, 0);
    assert(base != MAP_FAILED && img != MAP_FAILED);
    img[0] = 23;
    img[len+pg] = 71;
    uint8_t *bss = img+pg;
    assert(!dm_guest_file_map_bss("bad", bss+1, pg));
    assert(!dm_guest_file_map_bss("bad", bss, pg+1));
    assert(!dm_guest_file_map_bss(NULL, NULL, pg));
    assert(!dm_guest_file_map_bss(NULL, bss, 0));
    assert(!dm_guest_file_active() && gf_flags() == 2);
    snprintf(stale, sizeof stale, "sparse/guest-%d-0.mem", getpid());
    assert(!symlink("missing-target", stale));
    unsigned before = fds();
    if (trial % 2) setup(base, len);
    const char *name = trial % 4 == 0 ? NULL : trial % 4 == 1 ? "" : "module";
    int mapped = dm_guest_file_map_bss(name, bss, len);
    printf("bss %d active %d flags %d\n", mapped, dm_guest_file_active(), gf_flags());
    if (trial % 2 == 0) {
        setenv("DM_GUEST_FILE", trial % 13 ? "0" : "1", 1);
        setup(base, len);
    }
    assert(!bss[0] && !bss[len-1]);
    assert(!mlock(bss, pg) && !mlock(bss+len-pg, pg));
    bss[0] = 55;
    bss[len-1] = 99;
    assert(img[0] == 23 && img[len+pg] == 71);
    touched[0] = (uintptr_t)bss;
    touched[1] = (uintptr_t)bss + len - pg;
    observed_dirty = observed_touched = 0;
    double dirty = gf_dirty();
    assert(dirty == observed_dirty * pg && observed_touched == (mapped ? 2 : 0));
    assert(!munlock(bss, pg) && !munlock(bss+len-pg, pg));
    if (trial % 12 == 1) {
        for (int j=0; j<9; ++j)
            printf("extra %d\n", dm_guest_file_map_bss("extra", img+len+(2+j)*pg, pg));
    }
    printf("active %d flags %d opened %zu touched %zu scans %u\n", dm_guest_file_active(), gf_flags(), gf_opened(), observed_touched, scan_calls);
    if (gf_flags() == 3) {
        uint8_t *p = base + 64*M - pg;
        assert(!mprotect(p, 2*pg, PROT_READ|PROT_WRITE));
        p[0] = 71; p[pg] = 92;
        gf_punch((uintptr_t)p, (uintptr_t)p + 2*pg);
        assert(gf_punched() == 2*pg && !p[0] && !p[pg]);
    }
    printf("maps %u punched %llu capacity %u\n", map_calls, gf_punched(), capacity_calls);
    gf_teardown();
    assert(!dm_guest_file_active() && gf_flags() == 2 && !gf_punched());
    assert(!munmap(img, len+12*pg) && !munmap(base, len));
    assert(!unlink(stale) || errno == ENOENT);
    if (trial) assert(fds() == before);
}

int main(int argc, char **argv) {
    pg = getpagesize();
    if (argc == 1) {
        for (trial=0; trial<256; ++trial) roundtrip();
    } else {
        script = atoi(argv[1]);
        setenv("DM_GUEST_FILE", "1", 1);
        setenv("DM_GUEST_FILE_DIR", "sparse", 1);
        setenv("DM_GUEST_FILE_MIN_FREE", script == 10 ? "0" : "100M", 1);
        const size_t len = 64*M;
        uint8_t *base = mmap(NULL, len, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANON, -1, 0);
        assert(base != MAP_FAILED);
        if (script == 9) assert(dm_guest_file_map_bss("watch", base, len));
        else setup(base, len);
        assert(dm_guest_file_active());
        unsigned rounds = script == 13 ? 256 : 1;
        for (trial=0; trial<rounds; ++trial) {
            second = sweep_count = scan_calls = capacity_calls = 0;
            gf_run();
            printf("done %u cap %u scans %u sweeps %u\n", second, capacity_calls, scan_calls, sweep_count);
        }
        gf_teardown();
        assert(!munmap(base, len));
    }
    return 0;
}
