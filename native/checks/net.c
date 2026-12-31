// Process-local comparison with deterministic time and a recording transport.
// No host socket API is used, including when exercising LAN/online dispatch.
#include <assert.h>
#include "reference.h"

enum { SERVICES = 85, ROUNDS = 256 };
extern const hle_force_ent feo_net_services[SERVICES];
#define SERVICE(i, name) enum { idx_##name = i };
#include "services.h"
#undef SERVICE
static const hle_force_ent *reference[SERVICES] = {
#define SERVICE(i, name) [i] = &hle_force_##name,
#include "services.h"
#undef SERVICE
};
static int rust, round_id, mode, parking, reuse_fd, guest_error;
static unsigned seen[SERVICES];
static uint64_t now;
static long trace[8192], expected[8192];
static size_t used;
static void record(long value) {
    assert(used < 8192);
    trace[used++] = value;
}
static void bytes(const void *p, size_t n) {
    const unsigned char *b = p;
    for (size_t i = 0; i < n; ++i)
        record(b[i]);
}
static void *entry(unsigned i) {
    ++seen[i];
    return (rust ? &feo_net_services[i] : reference[i])->fn;
}
#define H(name) ((__typeof__(name) *)entry(idx_##name))
#define D(name) (rust ? name : ref_##name)
#define TEST(expr)                                                                                         \
    do {                                                                                                   \
        long test_result = (long)(expr);                                                                   \
        record(test_result);                                                                               \
        record(D(dm_sk_errno)());                                                                          \
    } while (0)

__thread _Atomic int dm_host_work;
int dm_guest_as_contains(uintptr_t a) {
    assert(a);
    return round_id & 1;
}
uint64_t guest_ns(void) { return now; }
int dm_detclock_enabled(void) { return round_id & 1; }
void dm_guest_sleep_ns(int64_t ns) {
    record(ns);
    now += ns;
}
int dm_teardown_is_parking(void) { return parking; }
void dm_teardown_check_current_thread(void) { record(700); }
void dm_guest_cond_wait_ns(pthread_cond_t *cv, pthread_mutex_t *m, int64_t ns) {
    assert(cv && m && ns > 0);
    assert(!pthread_mutex_unlock(m));
    dm_guest_sleep_ns(ns);
    if (reuse_fd) {
        int old = reuse_fd;
        reuse_fd = 0;
        assert(!D(dm_sk_close)(old));
        assert(D(dm_sk_socket)(2, 2, 0) == old);
    }
    assert(!pthread_mutex_lock(m));
}
static int *location(void) { return round_id & 2 ? &guest_error : NULL; }
static int orig_close(int fd) { return fd + 2000; }
static int orig_fcntl(int fd, int cmd, intptr_t arg) {
    record(arg);
    return fd + cmd;
}
static long orig_read(int fd, void *buf, unsigned long n) { return fd + n; }
static long orig_write(int fd, const void *buf, unsigned long n) { return fd - (long)n; }
void *guest_sym(const char *name) {
    if (!strcmp(name, "__errno_location"))
        return location;
    if (!strcmp(name, "close"))
        return orig_close;
    if (!strcmp(name, "fcntl"))
        return orig_fcntl;
    if (!strcmp(name, "read"))
        return orig_read;
    if (!strcmp(name, "write"))
        return orig_write;
    return NULL;
}
uint32_t dm_ssl_finalize(void) {
    record(701);
    return 13;
}
void dm_ssl_apple_teardown(void) { record(702); }
void dm_net_backend_teardown(void) { record(703); }
dm_net_mode_t dm_net_mode(void) { return (dm_net_mode_t)mode; }
int dm_net_enabled(void) { return !!mode; }
int dm_net_ipconfig(uint32_t *a, uint32_t *m) {
    record(704);
    if (!mode || (round_id & 8))
        return -1;
    if (a)
        *a = round_id + 1;
    if (m)
        *m = ~255u;
    return 0;
}
int dm_net_socket(int family, int type, int protocol) {
    record(family);
    record(type);
    record(protocol);
    return 128;
}
int dm_net_close(int fd) { return fd + 2; }
int dm_net_bind(int fd, const void *a, unsigned n) { return fd + n; }
int dm_net_connect(int fd, const void *a, unsigned n) { return fd - (int)n; }
int dm_net_listen(int fd, int backlog) { return fd + backlog; }
int dm_net_accept(int fd, void *a, unsigned *n) { return fd + 9; }
int dm_net_name(int fd, void *a, unsigned *n, int peer) { return fd + peer; }
int dm_net_shutdown(int fd, int how) { return fd - how; }
int dm_net_fcntl(int fd, int cmd, int v) {
    record(cmd);
    record(v);
    return fd;
}
int dm_net_sockopt(int fd, int level, int option, void *value, unsigned *len, int set) {
    record(level);
    record(option);
    record(set);
    if (!set && option == 0x1008 && *len >= 4) {
        int ty = 1 + (round_id & 1);
        memcpy(value, &ty, 4);
    }
    return 0;
}
long dm_net_recv(int fd, void *buf, unsigned long n, int f, void *a, unsigned *al) {
    record(fd);
    record(n);
    record(f);
    record(al ? *al : -1);
    if (round_id & 16)
        return -1;
    if (al)
        *al = 11;
    if (n > 0 && (round_id & 4))
        --n;
    if (n)
        memset(buf, round_id, n);
    return (long)n;
}
long dm_net_send(int fd, const void *buf, unsigned long n, int f, const void *a, unsigned al) {
    record(fd);
    record(n);
    record(f);
    record(al);
    bytes(buf, n);
    return n;
}
int dm_net_eventfd(uint64_t v, int f) {
    record(v);
    record(f);
    return 129;
}
int dm_net_eventfd_read(int fd, uint64_t *v) {
    *v = round_id * 1023;
    return round_id & 32 ? -1 : 0;
}
int dm_net_eventfd_write(int fd, uint64_t v) {
    record(v);
    return round_id & 32 ? -1 : 0;
}
int dm_net_is_event(int fd) { return fd == 129; }
int dm_net_is_open(int fd) { return fd == 128 || fd == 129; }
int dm_net_poll(void *fds, uint64_t n, int ms) {
    sk_pollfd *p = fds;
    record(n);
    record(ms);
    int count = 0;
    for (int i = 0; i < n; i++) {
        assert(p[i].revents == 0);
        if (dm_net_owns(p[i].fd)) {
            p[i].revents = round_id & 0x7f;
            count += !!p[i].revents;
        }
    }
    return round_id & 128 ? -1 : count;
}
int dm_net_getaddrinfo(const char *h, const char *s, const void *a, void **r, int layout) {
    record(layout);
    if (r)
        *r = NULL;
    return 17;
}
void dm_net_freeaddrinfo(void *p) { record(705); }
void *dm_net_gethostbyname(const char *n, uint32_t id) {
    record(id);
    return (void *)n;
}
uint32_t dm_net_request_cancel_handle(void) { return 706; }
int dm_net_cancel(uint32_t id) { return id + 707; }

static void nifm(void) {
    TEST(H(h_socket_Initialize)(NULL));
    TEST(H(h_socket_InitializeInternal)(round_id));
    TEST(H(h_nifm_Initialize)());
    TEST(H(h_sk_SetAlloc)(NULL));
    for (mode = 0; mode <= 2; mode++) {
        D(dm_nifm_set_local_mode)(round_id & 1);
        H(h_nifm_Submit)();
        TEST(H(h_nifm_Available)());
        H(h_nifm_Submit)();
        if (round_id & 4)
            TEST(H(h_nifm_OnHold)());
        TEST(H(h_nifm_Available)());
        TEST(H(h_nifm_HandleErr)());
        H(h_nifm_Cancel)();
        TEST(H(h_nifm_Available)());
        D(dm_nifm_submit_wait)();
        TEST(H(h_nifm_OnHold)());
        TEST(H(h_nifm_Available)());
        uint32_t config[5] = {1, 2, 3, 4, 5};
        TEST(D(dm_nifm_config)(config, config + 1, config + 2, config + 3, config + 4));
        bytes(config, sizeof config);
        TEST(H(h_nifm_GetIp)(round_id & 8 ? NULL : config));
        TEST(H(h_nifm_GetProxy)(config));
        TEST(H(h_ssl_Finalize)());
        TEST(H(h_ssl_Initialize)());
        TEST(H(h_ssl_InitCpp)());
        TEST(H(h_ssl_InitializeLimit)(round_id));
        TEST(H(h_ssl_InitLimitCpp)(round_id));
        TEST(H(h_ssl_FinCpp)());
        TEST(H(h_ssl_Finalize)());
        TEST(H(h_ssl_Finalize)());
        TEST(H(h_ssl_Finalize)());
        TEST(H(h_ssl_CtxRegPki)(NULL, NULL, 0));
        TEST(H(h_ssl_BiBufSize)(config, NULL, 0));
        record(*config);
        TEST(H(h_ssl_BiCerts)(NULL, NULL, 0, NULL, 0));
        const char *name = "synthetic.invalid";
        void *ptr = config;
        TEST(H(h_sk_GetAddrInfo)(name, NULL, NULL, &ptr));
        record(ptr != NULL);
        H(h_sk_FreeAddrInfo)(ptr);
        TEST(H(h_sk_GetHostEnt21)(name) == name);
        TEST(H(h_sk_GetHostEnt)(name, NULL, 0) == name);
        TEST(H(h_sk_GetHostByName)(name) == name);
        TEST(H(h_sk_GetHostCancel)(name, round_id) == name);
        TEST(H(h_nsk_GetHost)(name, NULL, 0) == name);
        TEST(H(h_nsk_GetHostCancel)(name, round_id) == name);
        TEST(H(h_sk_RequestCancel)());
        TEST(H(h_nsk_RequestCancel)());
        TEST(H(h_sk_Cancel)(round_id));
        TEST(H(h_nsk_Cancel)(round_id));
        TEST(H(h_sk_ResGet)(NULL, 0));
        TEST(H(h_sk_ResSet)(NULL));
        TEST(H(h_nsk_ResGet)(NULL, 0));
        TEST(H(h_nsk_ResSet)(NULL));
        TEST(H(h_nsk_GetErrno)());
        TEST(H(h_sk_GetLastError)());
        D(dm_net_teardown)();
    }
}
static void options(int fd) {
    static const int opts[] = {4,      8,      0x20,   0x80,   0x200,  0x800,  0x1001, 0x1002, 0x1005,
                               0x1006, 0x1007, 0x1008, 0x1016, 0x4000, 0x8000, 0xffff, 2};
    static const unsigned sizes[] = {0, 1, 2, 4, 8, 15, 16, 18};
    for (int i = 0; i < 24; i++) {
        int level = i < 17 ? 0xffff : i < 22 ? 0 : 6;
        int opt = i < 17 ? opts[i] : ((int[]){3, 4, 10, 11, 12, 1, 2})[i - 17];
        unsigned n = sizes[(round_id + i) % 8];
        int64_t value[3] = {round_id % 7 ? round_id : -1, round_id * 5000, 0};
        TEST(H(h_sk_SetSockOpt)(fd, level, opt, value, n));
        memset(value, 0xab, sizeof value);
        TEST(H(h_sk_GetSockOpt)(fd, level, opt, value, &n));
        record(n);
        bytes(value, sizeof value);
    }
}
static void descriptors(void) {
    mode = 0;
    uint8_t addr[16] = {0, 2, 17, (uint8_t)round_id, 127, 0, 0, 1}, out[32] = {0}, data[64];
    memset(data, round_id, sizeof data);
    unsigned n = round_id % 20;
    int a = H(h_sk_Socket)(2, 0x20000002, 17);
    int b = H(h_nsk_Socket)(2, 0x30000002, 0);
    TEST(H(h_sk_Bind)(a, addr, 16));
    TEST(H(h_nsk_Bind)(b, addr, 16));
    TEST(H(h_nsk_Connect)(b, addr, 16));
    TEST(H(h_nsk_GetPeerName)(b, out, &n));
    record(n);
    bytes(out, 16);
    TEST(H(h_nsk_GetSockName)(b, out, &n));
    bytes(out, 16);
    TEST(H(h_nsk_Send)(b, data, round_id % 64, 0));
    TEST(H(h_sk_RecvFrom)(a, out, 16, 2, addr, &n));
    bytes(out, 16);
    TEST(H(h_nsk_RecvFrom)(a, out, 16, 0, addr, &n));
    bytes(addr, 16);
    TEST(H(h_nsk_SendTo)(b, data, 7, 0, NULL, 0));
    TEST(H(h_sk_Recv)(a, out, 5, 0));
    TEST(H(h_nsk_Recv)(a, out, 5, 0x40));
    TEST(H(h_nsk_Fcntl)(b, 1, 0));
    TEST(H(h_sk_Fcntl)(b, 3, 0));
    options(a);
    TEST(H(h_sk_Close)(a));
    TEST(H(h_nsk_Close)(b));
    int l = H(h_sk_Socket)(2, 0x20000001, 6);
    int c = H(h_sk_Socket)(2, 0x20000001, 0);
    addr[3] = round_id;
    addr[2] = 42;
    TEST(H(h_sk_Bind)(l, addr, 16));
    TEST(H(h_sk_Listen)(l, round_id % 22));
    int cap = 1 + round_id % 32;
    TEST(H(h_nsk_SetSockOpt)(l, 0xffff, 0x1002, &cap, 4));
    TEST(H(h_sk_Connect)(c, addr, 16));
    TEST(H(h_sk_Connect)(c, addr, 16));
    TEST(H(h_sk_Send)(c, data, 32, 0));
    int d = H(h_sk_Accept)(l, out, &n);
    record(d);
    bytes(out, 16);
    TEST(H(h_sk_Accept)(l, NULL, NULL));
    TEST(H(h_sk_GetPeerName)(d, out, &n));
    bytes(out, 16);
    TEST(H(h_sk_GetPeerName21)(d, out, &n));
    TEST(H(h_sk_GetSockName)(d, out, &n));
    bytes(out, 16);
    TEST(H(h_nsk_GetSockOpt)(d, 0xffff, 0x1002, out, &n));
    bytes(out, 16);
    TEST(H(h_sk_Send)(c, data, 7, 0));
    TEST(H(h_sk_Recv)(d, out, round_id % 17, 2));
    TEST(H(h_sk_Read)(d, out, round_id % 17));
    TEST(H(h_sk_Write)(c, data, 17));
    TEST(H(h_sk_Recv)(d, out, 32, 0x40));
    bytes(out, 32);
    TEST(H(h_sk_Shutdown21)(c, round_id % 4));
    TEST(H(h_nsk_Write)(d, data, 16));
    TEST(H(h_nsk_Read)(c, out, 16));
    options(d);
    TEST(H(h_sk_Close)(c));
    sk_pollfd polls[] = {{d, 0x7f, -1}, {d, 0, -1}, {c, 1, -1}, {-1, 3, -1}};
    TEST(H(h_sk_Poll)(polls, 4, 0));
    bytes(polls, sizeof polls);
    TEST(H(h_sk_Close)(d));
    TEST(H(h_sk_Close)(l));
    TEST(H(h_sk_Socket)(round_id % 5, round_id, round_id % 7));
    TEST(D(dm_sk_poll)(NULL, 1025, 0));
    TEST(D(dm_sk_recvfrom)(-1, NULL, 1, 0, NULL, NULL));
    TEST(D(dm_sk_sendto)(-1, NULL, 0, 1, NULL, 0));
    D(dm_net_teardown)();
}
static void event_tests(void) {
    int fd = H(h_sk_EventFd)(round_id + 1, 2 | (round_id & 1)), tag = fd | 0x03030000;
    unsigned long value = 1;
    TEST(H(h_sk_EventFdWrite)(fd, round_id));
    TEST(H(h_sk_EventFdRead)(fd, &value));
    record(value);
    TEST(H(h_libc_Fcntl)(tag, 3, 0));
    TEST(H(h_libc_Write)(tag, &value, 8));
    TEST(H(h_libc_Read)(tag, &value, 8));
    record(value);
    TEST(H(h_libc_Read)(tag, &value, 7));
    TEST(H(h_libc_Write)(tag, &value, 7));
    TEST(H(h_libc_Read)(1, &value, 8));
    TEST(H(h_libc_Write)(1, &value, 8));
    TEST(H(h_libc_Fcntl)(1, 4, 0x123456abcdefL));
    TEST(H(h_libc_Close)(1));
    sk_pollfd p[70] = {{tag, 0x7f, 7}, {fd, 4, 1}};
    TEST(H(h_libc_Poll)(p, round_id & 4 ? 70 : 2, -1));
    bytes(p, 16);
    uint64_t sets[3][16] = {0};
    for (int i = 0; i < 3; i++)
        sets[i][fd >> 6] = ~0ULL;
    int64_t tv[2] = {0, round_id * 3321};
    TEST(H(h_sk_Select)(fd + 1, sets[0], sets[1], sets[2], tv));
    bytes(sets, sizeof sets);
    TEST(H(h_libc_Close)(tag));
    if (!mode) {
        fd = H(h_sk_EventFd)(0, 0);
        parking = 1;
        TEST(H(h_sk_EventFdRead)(fd, &value));
        sk_pollfd wait = {fd, 1, 0};
        TEST(H(h_nsk_Poll)(&wait, 1, 10));
        parking = 0;
        reuse_fd = fd;
        TEST(H(h_nsk_Poll)(&wait, 1, 10));
        record(wait.revents);
        tv[1] = 1234;
        TEST(D(dm_sk_setopt)(fd, 0xffff, 0x1006, tv, 16));
        TEST(D(dm_sk_read)(fd, &value, 8));
        reuse_fd = fd;
        TEST(D(dm_sk_read)(fd, &value, 8));
        TEST(D(dm_sk_close)(fd));
    }
    D(dm_net_wake_teardown)();
    D(dm_net_teardown)();
}
static void messages(void) {
    unsigned char a[20], b[32], addr[16] = {0};
    memset(a, 0x96, sizeof a);
    memset(b, 0x53, sizeof b);
    sk_iovec vec[3] = {{a, round_id % 20}, {NULL, 0}, {b, round_id % 32}};
    sk_msghdr m = {.name = round_id & 8 ? NULL : addr,
                   .namelen = 14,
                   .iov = vec,
                   .iovlen = 3,
                   .control = round_id & 2 ? NULL : b,
                   .controllen = 5,
                   .flags = -1};
    int fd = 128;
    TEST(H(h_nsk_SendMsg)(fd, &m, round_id));
    TEST(H(h_nsk_RecvMsg)(fd, &m, round_id));
    bytes(a, sizeof a);
    bytes(b, sizeof b);
    record(m.namelen);
    record(m.controllen);
    record(m.flags);
    m.iovlen = round_id & 1 ? -1 : 1025;
    TEST(H(h_nsk_RecvMsg)(fd, &m, 0));
    m.iovlen = 3;
    vec[1].len = 1;
    TEST(H(h_nsk_SendMsg)(fd, &m, 0));
    if (round_id & 1) {
        vec[1].base = a;
        vec[1].len = UINT64_MAX;
        TEST(H(h_nsk_SendMsg)(fd, &m, 0));
    }
    TEST(H(h_nsk_RecvMsg)(fd, NULL, 0));
}
static void trial(int use_rust) {
    rust = use_rust;
    used = now = guest_error = mode = 0;
    H(h_nsk_SetErrno)(round_id);
    nifm();
    descriptors();
    for (mode = 0; mode <= 2; mode++) {
        event_tests();
        messages();
        if (mode) {
            int fd = H(h_sk_Socket)(2, round_id, 0);
            unsigned n = 16;
            unsigned char data[16] = {0};
            TEST(H(h_sk_Bind)(fd, data, n));
            TEST(H(h_sk_Connect)(fd, data, n));
            TEST(H(h_sk_Listen)(fd, round_id));
            TEST(H(h_sk_Accept)(fd, data, &n));
            TEST(H(h_sk_GetSockName)(fd, data, &n));
            TEST(H(h_sk_Shutdown21)(fd, round_id));
            TEST(H(h_libc_Read)(fd, data, n));
            TEST(H(h_libc_Write)(fd, data, n));
            TEST(H(h_sk_Close)(fd));
        }
    }
    D(dm_net_teardown)();
}
// Both callers increment one counter. The contended path must preserve
// nested host work and deliver every increment exactly once.
static void *increment(void *arg) {
    const int fd = *(int *)arg;
    const uint64_t one = 1;
    int initial = dm_host_work;
    dm_host_work++;
    for (int i = 0; i < 4096; i++)
        assert(D(dm_sk_write)(fd, &one, sizeof one) == sizeof one);
    dm_host_work--;
    assert(dm_host_work == initial);
    return NULL;
}
static void contention(int use_rust) {
    rust = use_rust;
    mode = 0;
    int fd = H(h_sk_EventFd)(0, 2);
    assert(fd == 64);
    pthread_t worker;
    assert(!pthread_create(&worker, NULL, increment, &fd));
    increment(&fd);
    assert(!pthread_join(worker, NULL));
    uint64_t count = 0;
    assert(D(dm_sk_read)(fd, &count, sizeof count) == sizeof count && count == 8192);
    assert(!D(dm_sk_close)(fd));
}
void compare_services(void) {
    contention(0);
    contention(1);
    for (int i = 0; i < SERVICES; i++) {
        assert(!strcmp(reference[i]->name, feo_net_services[i].name));
        assert(!strcmp(reference[i]->why, feo_net_services[i].why));
        assert(feo_net_services[i].fn && !feo_net_services[i].to);
    }
    for (round_id = 0; round_id < ROUNDS; round_id++) {
        trial(0);
        size_t count = used;
        memcpy(expected, trace, used * sizeof(long));
        trial(1);
        for (size_t i = 0; i < count || i < used; i++) {
            if (i >= count || i >= used || trace[i] != expected[i]) {
                fprintf(stderr,
                        "Network dispatch mismatch, round %d item %zu (%ld vs %ld, counts %zu/%zu)\n",
                        round_id, i, trace[i], expected[i], used, count);
                abort();
            }
        }
    }
    for (int i = 0; i < SERVICES; i++)
        assert(seen[i]);
    printf("Network services matched %d registrations over %d synthetic rounds (mock transport)\n",
           SERVICES, ROUNDS);
}
