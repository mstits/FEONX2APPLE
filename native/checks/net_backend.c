// Differential transport fixture. All descriptors, interfaces, packets,
// kqueue events, readiness waits and monotonic times are process-local data.
#include "hle.h"
#include "hle_net.h"
#include "net_socket.h"
#include <arpa/inet.h>
#include <assert.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <limits.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <sys/event.h>
#include <sys/socket.h>
#include <time.h>

__thread _Atomic int dm_host_work;
enum { MAX_FDS = 4096 };
enum { SELF = 0xc0000202, SECOND = 0xc0000210, PEER = 0xc0000203, FAR = 0xc6336401 };
static int trial, mode, error_code, depth, active, next_fd, starts;
static int fail_open, fail_dup, fail_option, fail_connect, fail_send, fail_receive, so_error;
static int refuse_first, drop_count, eof, polls, interrupt, reuse, timeout, urgent, packet, received;
static uint64_t ticks;
static uintptr_t watched;
static int consume_error, lose_peer, offline;
static struct {
    int live, kind, root, mate, bytes;
} fds[MAX_FDS];

#define CALL(expr)                                                                                         \
    do {                                                                                                   \
        long result = (expr);                                                                              \
        printf("L%d %ld %d\n", __LINE__, result, error_code);                                              \
    } while (0)
static void dump(const void *data, size_t len) {
    const unsigned char *p = data;
    for (size_t i = 0; i < len; ++i)
        printf("%02x", p[i]);
    putchar('\n');
}
static int failure(int err) {
    errno = err;
    return -1;
}
static int descriptor(int kind) {
    int fd = ++next_fd;
    assert(fd < MAX_FDS);
    fds[fd].live = 1;
    fds[fd].root = fd;
    fds[fd].kind = kind;
    ++active;
    return fd;
}
static int root(int fd) {
    assert(fd > 0 && fd <= next_fd && fds[fd].live);
    return fds[fd].root;
}
static struct sockaddr_in endpoint(unsigned ip) {
    return (struct sockaddr_in){.sin_len = 16,
                                .sin_family = AF_INET,
                                .sin_addr.s_addr = htonl(ip),
                                .sin_port = htons(2300 + trial)};
}
void dm_sk_set_errno(int e) { error_code = e; }
void dm_guest_write_prepare(void *p, size_t len) {
    assert(p || !len);
    printf("prepare %zu\n", len);
}
void dm_thread_native_wait(int entering) {
    assert(entering == !depth);
    depth = entering;
}
char *fixture_getenv(const char *key) {
    assert(!strcmp(key, "DM_NETWORK"));
    return mode == 1 ? "lan" : mode == 2 ? "online" : mode == 3 ? "invalid" : NULL;
}
int fixture_clock_gettime(clockid_t id, struct timespec *t) {
    assert(id == CLOCK_MONOTONIC);
    t->tv_sec = ticks / 1000;
    t->tv_nsec = ticks % 1000 * 1000000;
    return 0;
}
int fixture_getifaddrs(struct ifaddrs **out) {
    static struct ifaddrs list[4];
    static struct sockaddr_in addrs[4], masks[4];
    char *names[] = {"utun0", "en1", "en2", "en3"};
    const unsigned ips[] = {FAR, SECOND, SELF, FAR + 1};
    if (trial == 239)
        return failure(ENOMEM);
    for (int i = 0; i < 4; ++i) {
        addrs[i] = endpoint(ips[i]);
        masks[i] = endpoint(i == 1 ? 0xffff0000 : 0xffffff00);
        list[i] = (struct ifaddrs){.ifa_name = names[i],
                                   .ifa_addr = (void *)&addrs[i],
                                   .ifa_netmask = (void *)&masks[i],
                                   .ifa_next = i < 3 ? list + i + 1 : NULL,
                                   .ifa_flags = IFF_UP | IFF_RUNNING | IFF_BROADCAST};
    }
    list[3].ifa_flags |= IFF_POINTOPOINT;
    *out = list;
    return 0;
}
void fixture_freeifaddrs(struct ifaddrs *list) { assert(list); }
unsigned fixture_if_nametoindex(const char *name) {
    return !strcmp(name, "lo0") ? 1 : !strcmp(name, "en2") ? 4 : 3;
}
int fixture_socket(int domain, int kind, int protocol) {
    assert(domain == AF_INET);
    assert((kind == SOCK_STREAM || kind == SOCK_DGRAM) && (!protocol || protocol == 6 || protocol == 17));
    return fail_open ? failure(fail_open) : descriptor(kind);
}
int fixture_socketpair(int domain, int kind, int protocol, int *pair) {
    assert(domain == AF_UNIX && kind == SOCK_STREAM && !protocol);
    pair[0] = descriptor(3);
    pair[1] = descriptor(3);
    fds[pair[0]].mate = pair[1];
    fds[pair[1]].mate = pair[0];
    return 0;
}
int fixture_fcntl(int fd, int cmd, ...) {
    va_list ap;
    va_start(ap, cmd);
    int arg = va_arg(ap, int);
    va_end(ap);
    int id = root(fd);
    if (cmd == F_DUPFD_CLOEXEC) {
        assert(!arg);
        if (fail_dup)
            return failure(fail_dup);
        int copy = descriptor(fds[id].kind);
        fds[copy].root = id;
        return copy;
    }
    assert((cmd == F_SETFL && arg == O_NONBLOCK) || (cmd == F_SETFD && arg == FD_CLOEXEC));
    return 0;
}
int fixture_close(int fd) {
    root(fd);
    fds[fd].live = 0;
    --active;
    return 0;
}
int fixture_shutdown(int fd, int how) {
    printf("shutdown %d %d\n", root(fd), how);
    return 0;
}
static void trace_target(int fd, const struct sockaddr *sa, socklen_t n) {
    const struct sockaddr_in *a = (const void *)sa;
    assert(a && n == 16 && a->sin_len == 16 && a->sin_family == AF_INET);
    printf("endpoint %d %u %u\n", root(fd), ntohl(a->sin_addr.s_addr), ntohs(a->sin_port));
}
int fixture_bind(int fd, const struct sockaddr *addr, socklen_t len) {
    trace_target(fd, addr, len);
    return trial == 231 ? failure(EADDRINUSE) : 0;
}
int fixture_connect(int fd, const struct sockaddr *addr, socklen_t len) {
    trace_target(fd, addr, len);
    return fail_connect ? failure(fail_connect) : 0;
}
int fixture_disconnectx(int fd, sae_associd_t assoc, sae_connid_t conn) {
    assert(root(fd) && !assoc && !conn);
    return 0;
}
int fixture_listen(int fd, int backlog) {
    printf("listen %d %d\n", root(fd), backlog);
    return 0;
}
static int name_result(int fd, struct sockaddr *sa, socklen_t *len, unsigned ip) {
    assert(root(fd));
    if (sa) {
        assert(*len == 16);
        *(struct sockaddr_in *)(void *)sa = endpoint(ip);
    } else {
        assert(!len);
    }
    return 0;
}
int fixture_getsockname(int fd, struct sockaddr *a, socklen_t *len) {
    return name_result(fd, a, len, trial == 230 ? SECOND : SELF);
}
int fixture_getpeername(int fd, struct sockaddr *a, socklen_t *len) {
    return name_result(fd, a, len, PEER);
}
int fixture_accept(int fd, struct sockaddr *a, socklen_t *len) {
    if (refuse_first > 0 && --refuse_first == 1)
        return failure(EAGAIN);
    if (++received > 3)
        return failure(ECONNABORTED);
    name_result(fd, a, len, received == 1 && (trial & 1) ? FAR : PEER);
    return descriptor(SOCK_STREAM);
}
int fixture_setsockopt(int fd, int level, int option, const void *p, socklen_t len) {
    printf("set %d %d %d ", root(fd), level, option);
    dump(p, len);
    return fail_option ? failure(fail_option) : 0;
}
int fixture_getsockopt(int fd, int level, int option, void *p, socklen_t *len) {
    printf("get %d %d %d %u\n", root(fd), level, option, *len);
    memset(p, trial, *len);
    if (level == IPPROTO_TCP && option == TCP_CONNECTION_INFO) {
        assert(*len == sizeof(struct tcp_connection_info));
        ((struct tcp_connection_info *)p)->tcpi_state = trial % 6;
    }
    if (level == SOL_SOCKET && option == SO_ERROR)
        memcpy(p, &so_error, 4);
    if (level == SOL_SOCKET && option == SO_TYPE)
        memcpy(p, &fds[root(fd)].kind, 4);
    return fail_option ? failure(fail_option) : 0;
}
ssize_t fixture_send(int fd, const void *buf, size_t len, int flags) {
    int id = root(fd);
    printf("send %d %d %zu\n", id, flags, len);
    if (fds[id].kind == 3) {
        assert(len == 1 && !*(const char *)buf && flags == MSG_DONTWAIT);
        ++fds[fds[id].mate].bytes;
    }
    if (fail_send) {
        int e = fail_send;
        fail_send = 0;
        return failure(e);
    }
    return len;
}
ssize_t fixture_sendto(int fd, const void *p, size_t len, int flags, const struct sockaddr *a,
                       socklen_t n) {
    trace_target(fd, a, n);
    return fixture_send(fd, p, len, flags);
}
ssize_t fixture_sendmsg(int fd, const struct msghdr *m, int flags) {
    assert(m->msg_iovlen == 1 && m->msg_controllen == CMSG_SPACE(sizeof(struct in_pktinfo)));
    const struct cmsghdr *header = CMSG_FIRSTHDR(m);
    assert(header->cmsg_type == IP_PKTINFO && header->cmsg_level == IPPROTO_IP);
    assert(header->cmsg_len == CMSG_LEN(sizeof(struct in_pktinfo)));
    dump(CMSG_DATA(header), sizeof(struct in_pktinfo));
    return fixture_sendto(fd, m->msg_iov->iov_base, m->msg_iov->iov_len, flags, m->msg_name,
                          m->msg_namelen);
}
ssize_t fixture_recv(int fd, void *buf, size_t len, int flags) {
    int id = root(fd);
    printf("recv %d %d %zu\n", id, flags, len);
    if (fds[id].kind == 3) {
        if (!fds[id].bytes)
            return failure(EAGAIN);
        --fds[id].bytes;
        return 1;
    }
    if (drop_count > 0) {
        --drop_count;
        return 1;
    }
    if (fail_receive || (packet == 1 && trial % 8 == 0)) {
        int e = fail_receive ? fail_receive : EAGAIN;
        fail_receive = 0;
        ++packet;
        return failure(e);
    }
    if (len > 5)
        len = 5;
    if (len)
        memset(buf, trial + packet, len);
    ++packet;
    return len;
}
ssize_t fixture_recvfrom(int fd, void *buf, size_t len, int flags, struct sockaddr *a, socklen_t *n) {
    name_result(fd, a, n, PEER);
    return fixture_recv(fd, buf, len, flags);
}
ssize_t fixture_recvmsg(int fd, struct msghdr *m, int flags) {
    assert(flags == (MSG_PEEK | MSG_DONTWAIT));
    assert(m->msg_iovlen == 1 && m->msg_iov->iov_len == 1);
    if (eof) {
        m->msg_namelen = m->msg_controllen = 0;
        return 0;
    }
    name_result(fd, m->msg_name, &m->msg_namelen, PEER);
    struct cmsghdr *h = CMSG_FIRSTHDR(m);
    assert(h && m->msg_controllen == CMSG_SPACE(sizeof(struct in_pktinfo)));
    h->cmsg_len = CMSG_LEN(sizeof(struct in_pktinfo));
    h->cmsg_level = IPPROTO_IP;
    h->cmsg_type = IP_PKTINFO;
    struct in_pktinfo info = {.ipi_ifindex = 4, .ipi_addr.s_addr = htonl(SELF)};
    if (drop_count > 0) {
        switch (drop_count % 4) {
        case 0:
            info.ipi_ifindex = 5;
            break;
        case 1:
            h->cmsg_type = 0;
            break;
        case 2:
            m->msg_flags = MSG_CTRUNC;
            break;
        case 3:
            m->msg_namelen = 0;
            break;
        }
    }
    memcpy(CMSG_DATA(h), &info, sizeof info);
    return 1;
}
int fixture_kqueue(void) { return descriptor(4); }
int fixture_kevent(int fd, const struct kevent *change, int count, struct kevent *events, int n,
                   const struct timespec *delay) {
    assert(root(fd));
    if (count) {
        assert(count == 1 && !n && !delay && change->filter == EVFILT_EXCEPT);
        assert(change->fflags == NOTE_OOB && change->flags == (EV_ADD | EV_CLEAR));
        watched = (uintptr_t)change->udata;
        urgent = 1;
        return 0;
    }
    assert(n == 16 && delay && !delay->tv_sec && !delay->tv_nsec);
    if (!urgent)
        return 0;
    urgent = 0;
    EV_SET(events, 0, EVFILT_EXCEPT, trial & 8 ? EV_EOF : 0, NOTE_OOB, 0, (void *)watched);
    return 1;
}
int fixture_poll(struct pollfd *p, nfds_t n, int ms) {
    assert(depth && ms >= 0 && ms <= 100 && ++polls < 100);
    printf("wait %u %d\n", n, ms);
    ticks += ms;
    if (interrupt) {
        interrupt = 0;
        return failure(EINTR);
    }
    // These callbacks run while the caller is waiting outside the table lock.
    if (consume_error) {
        int value = 0;
        unsigned len = sizeof value;
        CALL(dm_net_sockopt(consume_error, SOL_SOCKET, SO_ERROR, &value, &len, 0));
        printf("concurrent error %d\n", value);
        consume_error = so_error = 0;
    }
    if (lose_peer) {
        lose_peer = 0;
        offline = 1;
    }
    if (reuse) {
        int guest = reuse;
        reuse = 0;
        assert(!dm_net_close(guest));
        assert(dm_net_socket(2, 1, 0) == guest);
    }
    int ready = 0;
    for (unsigned i = 0; i < n; ++i) {
        if (p[i].fd < 0)
            continue;
        int id = root(p[i].fd);
        printf("watch %d %d\n", id, p[i].events);
        assert(!(p[i].events & (POLLPRI | POLLRDBAND)));
        p[i].revents = timeout ? 0 : p[i].events;
        if (fds[id].kind == 3 && !fds[id].bytes)
            p[i].revents &= ~POLLIN;
        ready += p[i].revents != 0;
    }
    return ready;
}

#ifdef REFERENCE
#include "mock.h"
#include "hle_net_backend.c"
#endif

static void start(void) { ++starts; }
static unsigned peer_interface(uint32_t ip) {
    ip = ntohl(ip);
    return !offline && ip >= PEER && ip <= PEER + 5 ? 4 : 0;
}
static size_t peers(uint32_t *out, size_t cap) {
    size_t n = cap < 2 ? cap : 2;
    for (size_t i = 0; i < n; ++i)
        out[i] = htonl(PEER + i);
    return n;
}
static size_t room(uint32_t *out, size_t cap) {
    assert(cap == DM_NET_LAN_PEER_CAP);
    out[0] = 0;
    out[1] = htonl(PEER);
    out[2] = htonl(PEER + 2);
    out[3] = htonl(FAR);
    return 4;
}
static int wifi(uint32_t *ip, uint32_t *mask) {
    if (trial & 2)
        return -1;
    if (ip)
        *ip = htonl(SELF);
    if (mask)
        *mask = htonl(0xffffff00);
    return 0;
}
static const dm_lan_hooks_t hooks = {start, peer_interface, peers, wifi};

static void configuration(void) {
    dm_net_set_lan_hooks(trial & 1 ? &hooks : NULL);
    dm_net_set_ldn_peers(room);
    CALL(dm_net_mode());
    CALL(dm_net_enabled());
    assert(starts == (mode == DM_NET_LAN && (trial & 1)));
    uint32_t ip, mask;
    for (int j = 0; j < 3; ++j) {
        ticks += j * 500;
        CALL(dm_net_ipconfig(&ip, &mask));
        printf("ip %u %u\n", ip, mask);
    }
    uint32_t list[4] = {0};
    CALL(dm_net_lan_peer_addresses(list, trial % 5));
    dump(list, sizeof list);
    const unsigned addresses[] = {0,          SELF,       PEER,       FAR,       0x7f000001,
                                  0xc0000200, 0xc00002ff, 0xe0000001, 0xffffffff};
    for (unsigned j = 0; j < sizeof addresses / sizeof addresses[0]; ++j)
        CALL(dm_net_lan_peer_interface(htonl(addresses[j])));
}
static void options(int fd) {
    int choices[][3] = {
        {0xffff, 1, 4},      {0xffff, 2, 4},      {0xffff, 4, 4},      {0xffff, 8, 4},
        {0xffff, 16, 4},     {0xffff, 32, 4},     {0xffff, 128, 8},    {0xffff, 256, 4},
        {0xffff, 512, 4},    {0xffff, 0x800, 4},  {0xffff, 0x1001, 4}, {0xffff, 0x1007, 4},
        {0xffff, 0x1008, 4}, {0xffff, 0x4000, 4}, {0xffff, 0x8000, 4}, {0, 3, 4},
        {0, 4, 4},           {0, 9, 4},           {0, 10, 1},          {0, 11, 1},
        {0, 12, 8},          {0, 13, 8},          {6, 1, 4},           {6, 2, 4},
        {6, 3, 4},           {0, 99, 4},          {42, 1, 4},
    };
    for (unsigned j = 0; j < 4; ++j) {
        int *v = choices[(trial + j) % (sizeof choices / sizeof choices[0])];
        uint64_t data = trial + j;
        unsigned n = v[2];
        so_error = trial % 107;
        CALL(dm_net_sockopt(fd, v[0], v[1], &data, &n, 1));
        data = UINT64_MAX;
        n = 8;
        CALL(dm_net_sockopt(fd, v[0], v[1], &data, &n, 0));
        printf("option %u %llu\n", n, data);
    }
    so_error = 0;
    for (int opt = 0x1005; opt <= 0x1006; ++opt) {
        int64_t time[2] = {trial & 2 ? 0 : 1 + trial, 1 + trial * 2023};
        unsigned n = trial & 1 ? 4 : 16;
        if (trial % 11 == 0)
            time[1] = -1;
        if (trial % 17 == 0)
            n = 3;
        CALL(dm_net_sockopt(fd, SOL_SOCKET, opt, time, &n, 1));
        n = trial & 4 ? 16 : 4;
        CALL(dm_net_sockopt(fd, SOL_SOCKET, opt, time, &n, 0));
        printf("time %u %lld %lld\n", n, time[0], time[1]);
    }
}
static void transfers(int udp, int tcp) {
    struct sockaddr_in local = endpoint(SELF), remote = endpoint(PEER), far = endpoint(FAR);
    struct sockaddr_in broad = endpoint(trial & 16 ? 0xffffffff : 0xc00002ff);
    remote.sin_len = trial;
    if (trial & 2)
        CALL(dm_net_bind(udp, &local, 16));
    CALL(dm_net_bind(udp, &far, 16));
    CALL(dm_net_bind(udp, NULL, 16));
    CALL(dm_net_connect(udp, &remote, 15));
    local.sin_family = 1;
    CALL(dm_net_connect(udp, &local, 16));
    unsigned n = 4;
    int on = 1;
    fail_option = trial % 9 ? 0 : EACCES;
    CALL(dm_net_sockopt(udp, SOL_SOCKET, SO_BROADCAST, &on, &n, 1));
    fail_option = 0;
    unsigned char buf[32] = {0};
    CALL(dm_net_send(udp, NULL, 1, 0, NULL, 0));
    CALL(dm_net_send(udp, buf, ULONG_MAX, 0, NULL, 0));
    CALL(dm_net_recv(udp, buf, ULONG_MAX, 0, NULL, NULL));
    CALL(dm_net_recv(udp, buf, sizeof buf, 0, &local, NULL));
    CALL(dm_net_send(udp, buf, 65508, 0, NULL, 0));
    CALL(dm_net_send(udp, buf, 5, 0, &far, 16));
    CALL(dm_net_send(udp, buf, 5, 0, &remote, 16));
    CALL(dm_net_send(udp, buf, 5, 0, &broad, 16));
    CALL(dm_net_connect(udp, &broad, 16));
    fail_send = trial & 8 ? EPERM : 0;
    CALL(dm_net_send(udp, buf, 5, MSG_DONTROUTE, NULL, 0));
    fail_send = 0;
    CALL(dm_net_connect(udp, &remote, 16));
    CALL(dm_net_connect(udp, &remote, 16));
    CALL(dm_net_send(udp, buf, 5, 0, &remote, 16));
    CALL(dm_net_send(udp, buf, 5, 0x20000, NULL, 0));
    struct sockaddr_in out;
    memset(&out, 0xaa, sizeof out);
    n = trial % 19;
    CALL(dm_net_name(udp, &out, &n, 1));
    dump(&out, sizeof out);
    n = 16;
    CALL(dm_net_name(udp, &out, &n, 0));
    dump(&out, sizeof out);
    drop_count = mode == DM_NET_LAN ? trial % 20 : 0;
    eof = trial % 19 == 1;
    n = trial % 19;
    CALL(dm_net_recv(udp, buf, sizeof buf, trial & 2, &out, &n));
    dump(&out, sizeof out);
    printf("length %u\n", n);
    drop_count = eof = 0;
    fail_connect = trial % 4 == 1 ? EINPROGRESS : trial % 4 == 2 ? ECONNREFUSED : 0;
    so_error = trial & 8 ? ETIMEDOUT : 0;
    interrupt = trial % 3 == 1;
    if (mode == DM_NET_LAN && fail_connect == EINPROGRESS && dm_net_fcntl(tcp, 3, 0) == 2) {
        if (trial & 16) {
            consume_error = tcp;
            so_error = ECONNREFUSED;
        } else if (trial & 32) {
            lose_peer = 1;
        }
    }
    CALL(dm_net_connect(tcp, &remote, 16));
    fail_connect = so_error = offline = 0;
    assert(!lose_peer && !consume_error);
    CALL(dm_net_connect(tcp, &remote, 16));
    fail_send = EAGAIN;
    CALL(dm_net_send(tcp, buf, trial % 29, trial & 4, NULL, 0));
    fail_send = 0;
    CALL(dm_net_send(tcp, buf, 1, trial, NULL, 0));
    fail_receive = trial & 1 ? EAGAIN : 0;
    packet = 0;
    n = 16;
    CALL(dm_net_recv(tcp, buf, 17, MSG_WAITALL, &out, &n));
    printf("length %u\n", n);
    dump(buf, sizeof buf);
    CALL(dm_net_recv(tcp, buf, sizeof buf, trial, NULL, NULL));
    fail_receive = 0;
    CALL(dm_net_shutdown(tcp, trial % 5 - 1));
}
static void readiness(int tcp, int udp) {
    int event = dm_net_eventfd(1 + trial % 7, trial & 7);
    assert(event >= DM_NET_FD_BASE);
    uint64_t value = UINT64_MAX;
    CALL(dm_net_is_event(event));
    CALL(dm_net_is_open(event));
    CALL(dm_net_listen(event, 1));
    CALL(dm_net_eventfd_read(event, &value));
    printf("value %llu\n", value);
    CALL(dm_net_eventfd_write(event, trial));
    CALL(dm_net_eventfd_write(event, UINT64_MAX));
    CALL(dm_net_eventfd_read(udp, &value));
    struct pollfd items[] = {
        {63, 1, 7}, {event, 5, 0}, {udp, 0x183, 0}, {tcp, 0x182, 0}, {DM_NET_FD_END - 1, 0, 9}};
    interrupt = trial & 1;
    CALL(dm_net_poll(items, 5, 350));
    dump(items, sizeof items);
    fail_dup = EMFILE;
    CALL(dm_net_poll(items, 4, 350));
    dump(items, sizeof items);
    fail_dup = 0;
    timeout = 1;
    CALL(dm_net_poll(NULL, 0, trial + 2));
    timeout = 0;
    CALL(dm_net_poll(NULL, 1, 1));
    CALL(dm_net_poll(items, 1025, 0));
    reuse = tcp;
    CALL(dm_net_poll(items, 4, 1));
    dump(items, sizeof items);
    CALL(dm_net_close(event));
    event = dm_net_eventfd(0, 0);
    reuse = event;
    CALL(dm_net_eventfd_read(event, &value));
    CALL(dm_net_close(event));
    event = dm_net_eventfd(UINT64_MAX - 1, trial & 2);
    if (!(trial & 2))
        reuse = event;
    CALL(dm_net_eventfd_write(event, 1));
    CALL(dm_net_close(event));
}
static void session(void) {
    printf("session %d %d\n", mode, trial);
    error_code = 600;
    next_fd = starts = polls = interrupt = received = packet = 0;
    memset(fds, 0, sizeof fds);
    ticks = 5000 + trial;
    configuration();
    int udp = dm_net_socket(2, 2 | (trial & 4 ? 0x20000000 : 0), 17);
    int tcp = dm_net_socket(2, 1, 6);
    assert(udp == 128 && tcp == 129);
    CALL(dm_net_socket(1, 2, 0));
    CALL(dm_net_socket(2, 3, 0));
    CALL(dm_net_socket(2, 1, 17));
    CALL(dm_net_socket(2, -1, 0));
    CALL(dm_net_fcntl(tcp, 4, trial & 8 ? 0x802 : 2));
    CALL(dm_net_fcntl(tcp, trial % 6, trial));
    CALL(dm_net_fcntl(tcp, 3, 0));
    options(udp);
    transfers(udp, tcp);
    int server = dm_net_socket(2, 1, 0);
    CALL(dm_net_listen(server, trial));
    struct sockaddr_in peer;
    memset(&peer, 0x55, sizeof peer);
    unsigned len = trial % 17;
    refuse_first = trial & 2;
    CALL(dm_net_accept(server, &peer, &len));
    dump(&peer, sizeof peer);
    uint64_t generation = 0;
    int tls = dm_net_dup_native(tcp, &generation);
    assert(tls >= 0);
    fixture_close(tls);
    CALL(dm_net_close_generation(tcp, generation + 1));
    readiness(tcp, udp);
    CALL(dm_net_close_generation(tcp, generation));
    tls = dm_net_dup_native(tcp, &generation);
    assert(tls >= 0);
    fixture_close(tls);
    CALL(dm_net_close_generation(tcp, generation));
    CALL(dm_net_close(tcp));
    fail_dup = EMFILE;
    CALL(dm_net_is_open(udp));
    CALL(dm_net_fcntl(udp, 3, 0));
    fail_dup = 0;
    fail_option = ENOBUFS;
    CALL(dm_net_eventfd(0, 2));
    CALL(dm_net_socket(2, 2, 0));
    fail_option = 0;
    dm_net_backend_teardown();
    assert(!depth && !active && !reuse);
}
int main(void) {
    for (trial = 0; trial < 256; ++trial)
        for (mode = 1; mode <= 2; ++mode)
            session();
    for (mode = 0; mode <= 3; mode += 3) {
        assert(!dm_net_enabled());
        CALL(dm_net_ipconfig(NULL, NULL));
        dm_net_backend_teardown();
    }
    next_fd = 0;
    for (fail_open = 1; fail_open <= 120; ++fail_open)
        CALL(dm_net_socket(2, 1, 0));
    fail_open = 0;
    mode = DM_NET_ONLINE;
    for (int i = DM_NET_FD_BASE; i < DM_NET_FD_END; ++i)
        assert(dm_net_socket(2, SOCK_STREAM, 0) == i);
    CALL(dm_net_socket(2, SOCK_DGRAM, 0));
    CALL(dm_net_eventfd(0, 0));
    dm_net_backend_teardown();
    assert(!depth && !active);
    return 0;
}
