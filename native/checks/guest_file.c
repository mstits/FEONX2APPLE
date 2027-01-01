// Darwin ABI checks, variadic logging and access to the pinned SVC statics.
// Both executables use the same Rust driver and synthetic pressure callbacks.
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

_Static_assert(sizeof(struct statfs) == 2168 && offsetof(struct statfs, f_bavail) == 24 &&
               offsetof(struct statfs, f_flags) == 64 && offsetof(struct statfs, f_fstypename) == 72, "statfs");
_Static_assert(sizeof(struct rusage_info_v4) == 296 && offsetof(struct rusage_info_v4, ri_pageins) == 48 &&
               offsetof(struct rusage_info_v4, ri_diskio_bytesread) == 144 &&
               offsetof(struct rusage_info_v4, ri_logical_writes) == 232 &&
               offsetof(struct rusage_info_v4, ri_lifetime_max_phys_footprint) == 240, "rusage");
_Static_assert(F_PUNCHHOLE == 99 && sizeof(fpunchhole_t) == 24 && MINCORE_MODIFIED == 4 &&
               MNT_LOCAL == 0x1000 && RUSAGE_INFO_V4 == 4 && kCFNumberSInt64Type == 4 &&
               O_NOFOLLOW == 0x100 && _CS_DARWIN_USER_TEMP_DIR == 65537, "Darwin ABI");

void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
    fflush(stdout);
    if (!strncmp(fmt, "[dm] FATAL ", 11)) exit(91);
}

#ifdef REFERENCE
extern void dm_session_events_end_crash_exit(int code);
extern int gf_sleep(unsigned sec);
extern void gf_sweep(void);
extern void gf_spans(size_t *out);
extern void *gf_mmap(void *, size_t, int, int, int, off_t);
extern int gf_mincore(void *, size_t, char *);
extern int gf_fstatfs(int, struct statfs *);
extern Boolean gf_capacity(CFURLRef, CFStringRef, void *, CFErrorRef *);
extern int gf_rusage(int, int, rusage_info_t *);
extern int gf_sysctl(const char *, void *, size_t *, void *, size_t);
extern int gf_task(mach_port_t, int, task_info_t, mach_msg_type_number_t *);
const uint32_t gf_task_count = TASK_VM_INFO_COUNT;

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
    size_t spans[6], pg = getpagesize();
    gf_spans(spans);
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
double gf_dirty(void) { return guest_file_dirty(getpagesize()); }
size_t gf_opened(void) { return guest_file_opened_bytes(getpagesize()); }
size_t gf_chunk(size_t total, size_t pref) {
    int n = 0;
    g_gf_chunk_pref = pref;
    size_t chunk = guest_file_chunk_for(total, &n);
    assert(n > 0 && n <= GF_MAX);
    return chunk;
}
#endif
