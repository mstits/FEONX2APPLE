// Synthetic local wireless service. The C reference supplies the record layouts,
// frame generator and guest signatures. All transport descriptors below are fake.
#include "hle.h"
#include "net_socket.h"
#include <arpa/inet.h>
#include <assert.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdatomic.h>
#include <sys/socket.h>
#include <sys/time.h>
#include "mock.h"
#define dm_ldn_teardown ref_dm_ldn_teardown
#include "hle_ldn.c"
#undef dm_ldn_teardown
#include "restore.h"

enum { SERVICES = 29, ROUNDS = 256, TCP = 101, UDP, CLIENT, READER, WRITER };
extern const hle_force_ent feo_ldn_services[SERVICES];
extern void dm_ldn_teardown(void);
#define SERVICE(i, name) enum { idx_##name = i };
#include "services.h"
#undef SERVICE
static const hle_force_ent *reference[SERVICES] = {
#define SERVICE(i, name) [i] = &hle_force_##name,
#include "services.h"
#undef SERVICE
};

static int round_id, rust, mode, fail, random_calls;
static int requests, datagrams, accepts, pending, sending, no_ip;
static _Atomic int signals, live, idle;
static int bound;
static uint64_t clock_ms;
static dm_ldn_peers_fn peers;
static unsigned char trace[65536], expected[65536], wire[32768];
static size_t used, wire_len;
static int event;
static unsigned seen[SERVICES];
static ldn_netinfo target;
static ldn_node station;
static uint8_t stream[2 * LDN_BUF];
static size_t stream_len, split;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static pthread_cond_t parked = PTHREAD_COND_INITIALIZER;
static int action, wake;
enum { LISTENER = 1, STREAM, EOF_PACKET, TIMEOUT, STATION };
#define LOCAL (0xc0000201u + (round_id % 24))
#define PEER 0xc0000220u

static void bytes(const void *data, size_t n) {
    assert(used + n <= sizeof trace);
    memcpy(trace + used, data, n);
    used += n;
}
static void record(uint64_t v) { bytes(&v, sizeof v); }
static void packet(const void *data, size_t n) {
    assert(wire_len + n <= sizeof wire);
    memcpy(wire + wire_len, data, n);
    wire_len += n;
}
static void *entry(unsigned i) {
    ++seen[i];
    return (rust ? &feo_ldn_services[i] : reference[i])->fn;
}
#define H(name) ((__typeof__(h_ldn_##name) *)entry(idx_h_ldn_##name))
#define TEST(name, ...) record(H(name)(__VA_ARGS__))

__thread _Atomic int dm_host_work;
static __thread int native_wait;
int dm_guest_as_contains(uintptr_t a) {
    assert(a);
    if (!(round_id & 1) || !pthread_main_np())
        return 0;
    uintptr_t top = (uintptr_t)pthread_get_stackaddr_np(pthread_self());
    return a < top && top - a <= pthread_get_stacksize_np(pthread_self());
}
void dm_thread_native_wait(int entering) {
    native_wait += entering ? 1 : -1;
    assert(native_wait == 0 || native_wait == 1);
}
void hle_bind_system_event(void *e, int clear) {
    assert(e == &event && clear == (mode == DM_NET_LAN));
    ++bound;
}
void hle_signal_system_event(void *e) {
    assert(e == &event);
    ++signals;
}
dm_net_mode_t dm_net_mode(void) { return (dm_net_mode_t)mode; }
void dm_net_set_ldn_peers(dm_ldn_peers_fn fn) { peers = fn; }
int dm_net_ipconfig(uint32_t *ip, uint32_t *mask) {
    assert(ip && mask);
    *ip = htonl(LOCAL);
    *mask = round_id & 2 ? 0 : htonl(0xffff0000);
    return no_ip ? -1 : 0;
}
unsigned dm_net_lan_peer_interface(uint32_t ip) { return ip == htonl(PEER) ? 17 : 0; }
size_t dm_net_lan_peer_addresses(uint32_t *out, size_t n) {
    assert(n == DM_NET_LAN_PEER_CAP);
    out[0] = 0;
    out[1] = htonl(LOCAL);
    out[2] = htonl(PEER + 1);
    out[3] = htonl(PEER);
    return 4;
}
int fixture_gettimeofday(struct timeval *tv, void *zone) {
    assert(!zone);
    tv->tv_sec = clock_ms / 1000;
    tv->tv_usec = (clock_ms % 1000) * 1000;
    return 0;
}
void fixture_arc4random_buf(void *out, size_t n) {
    assert(n == 16);
    memset(out, round_id + ++random_calls, n);
}
int fixture_socket(int family, int type, int proto) {
    assert(mode == DM_NET_LAN && family == AF_INET && proto == 0);
    assert(type == SOCK_STREAM || type == SOCK_DGRAM);
    if (fail == 1)
        return -1;
    ++live;
    return type == SOCK_STREAM ? TCP : UDP;
}
int fixture_close(int fd) {
    assert(fd >= TCP && fd <= WRITER);
    assert(--live >= 0);
    return 0;
}
int fixture_fcntl(int fd, int op, ...) {
    assert(fd >= TCP && fd <= WRITER);
    if (op == F_GETFL)
        return fail == 2 ? -1 : 0;
    va_list args;
    va_start(args, op);
    int val = va_arg(args, int);
    va_end(args);
    assert((op == F_SETFL && val == O_NONBLOCK) || (op == F_SETFD && val == FD_CLOEXEC));
    return 0;
}
int fixture_setsockopt(int fd, int level, int option, const void *data, socklen_t n) {
    assert(fd >= TCP && fd <= CLIENT && n == 4);
    int v;
    memcpy(&v, data, 4);
    if (level == SOL_SOCKET) {
        assert(option == SO_REUSEADDR || option == SO_NOSIGPIPE || option == SO_BROADCAST);
        assert(v == 1);
        if (option == SO_BROADCAST && (round_id & 4))
            return -1;
    } else {
        assert(level == IPPROTO_IP);
        assert((option == IP_TTL && v == 1) || (option == IP_BOUND_IF && v == 17));
    }
    return fail == 3 ? -1 : 0;
}
int fixture_getsockopt(int fd, int level, int option, void *data, socklen_t *n) {
    assert(fd == TCP && level == SOL_SOCKET && option == SO_ERROR && *n == 4);
    *(int *)data = fail == 9 ? EIO : 0;
    return 0;
}
int fixture_bind(int fd, const struct sockaddr *addr, socklen_t n) {
    const struct sockaddr_in *a = (const void *)addr;
    assert(n == 16 && a->sin_len == 16 && a->sin_family == AF_INET && !a->sin_addr.s_addr);
    assert((fd == UDP && !a->sin_port) || ntohs(a->sin_port) == LDN_PORT);
    return fail == 4 ? -1 : 0;
}
int fixture_listen(int fd, int count) {
    assert(fd == TCP && count == 7);
    return fail == 5 ? -1 : 0;
}
static void address(struct sockaddr *addr, socklen_t *n, uint32_t ip) {
    assert(*n == 16);
    *(struct sockaddr_in *)(void *)addr = (struct sockaddr_in){
        .sin_len = 16, .sin_family = AF_INET, .sin_port = htons(LDN_PORT), .sin_addr.s_addr = htonl(ip)};
}
int fixture_getsockname(int fd, struct sockaddr *addr, socklen_t *n) {
    assert(fd == TCP);
    address(addr, n, LOCAL);
    return fail == 6 ? -1 : 0;
}
int fixture_connect(int fd, const struct sockaddr *addr, socklen_t n) {
    const struct sockaddr_in *a = (const void *)addr;
    assert(fd == TCP && n == 16 && a->sin_addr.s_addr == htonl(PEER) && ntohs(a->sin_port) == LDN_PORT);
    if (fail == 8) {
        errno = ECONNREFUSED;
        return -1;
    }
    pending = 1;
    if (fail == 9 || round_id & 1) {
        errno = EINPROGRESS;
        return -1;
    }
    return 0;
}
int fixture_accept(int fd, struct sockaddr *addr, socklen_t *n) {
    assert(fd == TCP);
    if (!accepts)
        return -1;
    address(addr, n, accepts-- == 2 ? PEER + 1 : PEER);
    ++live;
    return CLIENT;
}
int fixture_shutdown(int fd, int how) {
    assert(fd == CLIENT && how == SHUT_RDWR);
    return 0;
}
int fixture_pipe(int fds[2]) {
    if (fail == 7)
        return -1;
    fds[0] = READER;
    fds[1] = WRITER;
    live += 2;
    return 0;
}
ssize_t fixture_write(int fd, const void *buf, size_t n) {
    assert(fd == WRITER && n == 1 && *(const uint8_t *)buf == 1);
    pthread_mutex_lock(&mu);
    wake = 1;
    pthread_cond_signal(&cv);
    pthread_mutex_unlock(&mu);
    return 1;
}
ssize_t fixture_read(int fd, void *buf, size_t n) {
    assert(fd == READER && n == 64);
    pthread_mutex_lock(&mu);
    int result = wake;
    wake = 0;
    pthread_mutex_unlock(&mu);
    return result;
}

static void step(int next) {
    pthread_mutex_lock(&mu);
    assert(!action);
    action = next;
    pthread_cond_signal(&cv);
    pthread_mutex_unlock(&mu);
}
static void settled(void) {
    struct timespec deadline = {.tv_sec = time(NULL) + 5};
    pthread_mutex_lock(&mu);
    while (!idle || action || wake)
        assert(!pthread_cond_timedwait(&parked, &mu, &deadline));
    pthread_mutex_unlock(&mu);
}
int fixture_poll(struct pollfd *fds, nfds_t n, int wait) {
    if (n == 1) {
        assert(native_wait);
        if (fds->fd == UDP) {
            assert(wait == 50 && fds->events == POLLIN);
            clock_ms += wait;
            return datagrams > 0;
        }
        assert(fds->fd == TCP && fds->events == POLLOUT);
        fds->revents = POLLOUT;
        return 1;
    }
    assert(wait == 250 && fds[0].fd == READER && n <= 4);
    pthread_mutex_lock(&mu);
    idle = 1;
    pthread_cond_signal(&parked);
    while (!action && !wake && !pending)
        pthread_cond_wait(&cv, &mu);
    idle = 0;
    if (wake)
        fds[0].revents = POLLIN;
    int task = pending ? STATION : action;
    pending = action = 0;
    pthread_mutex_unlock(&mu);
    if (task == LISTENER) {
        assert(n == 3 && fds[1].fd == UDP && fds[2].fd == TCP);
        accepts = 2;
        requests = 1;
        fds[1].revents = fds[2].revents = POLLIN;
    } else if (task == TIMEOUT) {
        clock_ms += 5001;
    } else if (task) {
        assert(n == 4 || n == 2);
        fds[n - 1].revents = POLLIN;
        if (task == EOF_PACKET)
            stream_len = 0;
    }
    return 1;
}
ssize_t fixture_sendmsg(int fd, const struct msghdr *msg, int flags) {
    assert(fd == UDP && flags == MSG_DONTWAIT && msg->msg_iovlen == 1);
    assert(msg->msg_namelen == 16 && msg->msg_controllen == 24 && !msg->msg_flags);
    const struct sockaddr_in *a = msg->msg_name;
    const struct cmsghdr *hdr = CMSG_FIRSTHDR(msg);
    assert(hdr->cmsg_level == IPPROTO_IP && hdr->cmsg_type == IP_PKTINFO && hdr->cmsg_len == 24);
    struct in_pktinfo info;
    memcpy(&info, CMSG_DATA(hdr), sizeof info);
    if (a->sin_addr.s_addr == htonl(PEER)) {
        assert(info.ipi_ifindex == 17 && !info.ipi_spec_dst.s_addr);
    } else {
        assert(!info.ipi_ifindex && info.ipi_spec_dst.s_addr == htonl(LOCAL));
    }
    packet(a, sizeof *a);
    packet(hdr, hdr->cmsg_len);
    packet(msg->msg_iov->iov_base, msg->msg_iov->iov_len);
    return msg->msg_iov->iov_len;
}
ssize_t fixture_sendto(int fd, const void *b, size_t n, int flags, const struct sockaddr *addr,
                       socklen_t len) {
    assert(!"unexpected unbound datagram");
    return -1;
}
ssize_t fixture_recvfrom(int fd, void *data, size_t n, int flags, struct sockaddr *src, socklen_t *len) {
    assert(fd == UDP && n == LDN_BUF && flags == MSG_DONTWAIT);
    size_t size = 0;
    if (requests) {
        requests = 0;
        address(src, len, PEER);
        assert(!ldn_encode(LDN_PKT_SCAN, NULL, 0, data, n, &size));
    } else if (datagrams > 0) {
        int r = --datagrams;
        address(src, len, r == 21 ? PEER + 1 : PEER);
        ldn_netinfo copy = target;
        if (r < 18)
            copy.id.session.low += r + 1;
        if (r == 19)
            copy.common.channel = 12;
        if (r == 18)
            copy.ldn.nodes[0].ipv4 = 0;
        assert(!ldn_encode(LDN_PKT_SCANRESP, &copy, sizeof copy, data, n, &size));
        if (r == 22)
            size = 9;
        if (r == 20)
            ((uint8_t *)data)[5] = 2;
    } else
        return -1;
    return size;
}
ssize_t fixture_send(int fd, const void *buf, size_t n, int flags) {
    assert((fd == TCP || fd == CLIENT) && flags == MSG_DONTWAIT && n > 0);
    if (fd == TCP && fail == 10) {
        errno = EPIPE;
        return -1;
    }
    if (fd == TCP && !sending++ && (round_id & 2)) {
        errno = EAGAIN;
        return -1;
    }
    size_t count = n > 13 && (round_id & 1) ? 13 : n;
    packet(buf, count);
    return count;
}
ssize_t fixture_recv(int fd, void *buf, size_t n, int flags) {
    assert((fd == TCP || fd == CLIENT) && flags == MSG_DONTWAIT && n >= stream_len);
    size_t count = split ? split : stream_len;
    assert(count <= stream_len);
    memcpy(buf, stream, count);
    stream_len -= count;
    memmove(stream, stream + count, stream_len);
    if (split) {
        split = 0;
        step(STREAM);
    }
    return count;
}

static void reset_stream(int kind, const void *data, size_t n) {
    assert(!ldn_encode(kind, data, n, stream, sizeof stream, &stream_len));
    split = 1 + round_id % (stream_len - 1);
}
static void snapshot(void) {
    ldn_netinfo info;
    ldn_netcfg cfg;
    ldn_secprm param;
    ldn_node_update updates[10];
    uint32_t roster[9];
    memset(&info, 0xab, sizeof info);
    memset(&cfg, 0xab, sizeof cfg);
    memset(&param, 0xab, sizeof param);
    memset(updates, 0xab, sizeof updates);
    memset(roster, 0xab, sizeof roster);
    TEST(State);
    TEST(DiscReason);
    TEST(NetInfo, &info);
    bytes(&info, sizeof info);
    TEST(NetInfoUpd, &info, updates, round_id % 12 - 1);
    bytes(updates, sizeof updates);
    TEST(NetInfoUpd, &info, updates, 10);
    bytes(updates, sizeof updates);
    TEST(SecPrm, &param);
    bytes(&param, sizeof param);
    TEST(NetCfg, &cfg);
    bytes(&cfg, sizeof cfg);
    record(peers(roster, round_id % 10));
    bytes(roster, sizeof roster);
    record(signals);
}
static void errors(ldn_netcfg *cfg, ldn_seccfg *sec, ldn_usercfg *user) {
    for (fail = 1; fail <= 7; ++fail) {
        TEST(Create, cfg, sec, user);
        assert(!live);
    }
    fail = 0;
}
static void scenario(void) {
    used = wire_len = 0;
    clock_ms = (uint64_t)time(NULL) * 1000;
    assert(!live && !idle && !action);
    signals = bound = random_calls = fail = no_ip = requests = datagrams = accepts = pending = sending =
        wake = 0;
    peers = NULL;
    ldn_netcfg cfg = {.intent = {.lcid = round_id & 8 ? UINT64_MAX : 0x2000, .scene_id = round_id},
                      .channel = round_id % 12,
                      .node_count_max = round_id % 12 - 2,
                      .lc_version = round_id + 45000};
    ldn_seccfg sec = {.security_mode = round_id % 4};
    ldn_secprm param = {.session = {0xaabbccdd + round_id, 0x3377}};
    ldn_usercfg user = {0};
    for (size_t i = 0; i < sizeof user.user_name; ++i)
        user.user_name[i] = (char)(i + round_id);
    memset(param.data, round_id, 16);
    memset(&station, 0, sizeof station);
    station.ipv4 = PEER + 99;
    station.is_connected = 1;
    station.lc_version = round_id - 321;
    memset(station.user_name, round_id, 33);
    if (round_id & 2)
        memset(station.mac.raw, 0x12, 6);
    target = (ldn_netinfo){.id = {.intent = cfg.intent, .session = param.session},
                           .common = {.network_type = 2, .ssid = {.length = round_id % 35}, .channel = 7},
                           .ldn = {.node_count_max = 13, .node_count = 9, .adv_size = 400}};
    memset(target.common.ssid.raw, 0x53, 33);
    memcpy(target.ldn.security_param, param.data, 16);
    for (int i = 0; i < 8; i++) {
        target.ldn.nodes[i] = station;
        target.ldn.nodes[i].node_id = i;
        target.ldn.nodes[i].ipv4 = i == 0 ? PEER : i == 1 ? LOCAL : PEER + i / 2;
        target.ldn.nodes[i].is_connected = i < 3 || ((round_id >> i) & 1);
    }
    for (int i = 0; i < 384; i++)
        target.ldn.adv[i] = round_id % 3 ? (i + round_id) % 139 : 0;
    ldn_filter filter = {
        .flag = round_id % 64, .id = target.id, .network_type = 2, .ssid = target.common.ssid};
    filter.bssid.raw[0] = 1;
    if (round_id & 64)
        filter.id.intent.scene_id++;
    if (round_id & 128)
        filter.id.session.low++;
    ldn_netinfo result[4];
    memset(result, 0xcd, sizeof result);
    int count = -1;
    uint32_t ip = 1, mask = 1;

    mode = (round_id & 1) ? DM_NET_ONLINE : DM_NET_OFF;
    H(Attach)(&event);
    TEST(Init);
    TEST(Ip, &ip, &mask);
    record(ip);
    record(mask);
    TEST(Scan, NULL, &count, 0, NULL, 0);
    record(count);
    TEST(Create, NULL, NULL, NULL);
    TEST(Connect, NULL, NULL, NULL, 1, 0);
    TEST(Adv, NULL, 1);
    TEST(OpenSta);
    TEST(OpenAp);
    TEST(State);
    assert(!peers);
    mode = DM_NET_LAN;
    H(Attach)(&event);
    TEST(State);
    TEST(SetProtocol, round_id % 7);
    TEST(Init);
    TEST(Init);
    assert(peers);
    TEST(Ip, &ip, &mask);
    record(ip);
    record(mask);
    TEST(SetProtocol, round_id % 7);
    TEST(WirelessControllerRestriction, round_id % 4 - 1);
    TEST(Policy, round_id % 6 - 1);
    TEST(ClearFilter);
    for (int i = 0; i < 10; i++)
        TEST(Filter, i | ((uint64_t)round_id << 40));
    TEST(Filter, ((uint64_t)round_id << 40) | 0xff00000000000000ULL);
    TEST(ClearFilter);
    TEST(Create, NULL, &sec, &user);
    TEST(Scan, result, NULL, 1, NULL, 0);
    TEST(NetInfo, NULL);
    TEST(NetCfg, NULL);
    TEST(SecPrm, NULL);
    TEST(Adv, NULL, 1);
    TEST(Adv, &user, 385);
    TEST(CloseAp);
    TEST(Disc);
    TEST(Destroy);
    no_ip = 1;
    TEST(Ip, &ip, &mask);
    record(ip);
    record(mask);
    TEST(Scan, result, &count, 4, NULL, 0);
    no_ip = 0;
    datagrams = 24;
    TEST(Scan, result, &count, 1 + round_id % 4, &filter, 0);
    record(count);
    bytes(result, sizeof result);
    datagrams = 24;
    TEST(ScanP, result, &count, 4, &filter, 0);
    record(count);
    bytes(result, sizeof result);

    TEST(OpenAp);
    TEST(OpenSta);
    TEST(SetProtocol, 3);
    TEST(Adv, target.ldn.adv, (round_id * 127) % 385);
    TEST(Policy, round_id % 4);
    if (round_id & 8)
        TEST(Filter, 0x121212121212ULL);
    errors(&cfg, &sec, &user);
    if (round_id & 1)
        TEST(Create, &cfg, &sec, &user);
    else
        TEST(CreateP, &cfg, &sec, &param, &user, 0, NULL);
    settled();
    snapshot();
    step(LISTENER);
    settled();
    reset_stream(LDN_PKT_CONNECT, &station, sizeof station);
    step(round_id % 17 ? STREAM : TIMEOUT);
    settled();
    snapshot();
    TEST(Adv, target.ldn.adv, 384);
    settled();
    TEST(Policy, (round_id >> 2) % 4);
    settled();
    TEST(Reject, round_id & 4 ? PEER : PEER + 1);
    settled();
    snapshot();
    if (round_id % 3)
        TEST(Destroy);
    TEST(CloseAp);
    assert(!live);
    wake = 0;
    TEST(OpenSta);
    TEST(ConnectP, NULL, &sec, &param, &user, 0, 0);
    for (fail = 8; fail <= 10; ++fail) {
        sending = 0;
        TEST(Connect, &target, &sec, &user, round_id, 0);
        assert(!live);
        pending = 0;
    }
    fail = 0;
    sending = 0;
    reset_stream(LDN_PKT_SYNC, &target, sizeof target);
    if (round_id % 17 == 0) {
        stream[0] ^= 1;
        TEST(Connect, &target, &sec, &user, round_id, 0);
        assert(!live);
        wake = 0;
        reset_stream(LDN_PKT_SYNC, &target, sizeof target);
    }
    if (round_id & 2) {
        datagrams = 24;
        TEST(ConnectP, &cfg, &sec, &param, &user, round_id + 32, 0);
    } else
        TEST(Connect, &target, &sec, &user, round_id + 32, 0);
    assert(H(State)() == LDN_STA_CONNECTED);
    settled();
    snapshot();
    target.ldn.nodes[1].is_connected = 0;
    target.ldn.nodes[3].is_connected = 1;
    reset_stream(LDN_PKT_SYNC, &target, sizeof target);
    step(STREAM);
    settled();
    snapshot();
    if (round_id & 1) {
        step(EOF_PACKET);
        for (int i = 0; i < 10000 && H(State)() == LDN_STA_CONNECTED; i++)
            usleep(50);
        assert(H(State)() == LDN_STA);
    }
    if (round_id % 5)
        TEST(Disc);
    if (round_id % 3)
        TEST(CloseSta);
    if (round_id & 4)
        H(Fini)();
    else if (rust)
        dm_ldn_teardown();
    else
        ref_dm_ldn_teardown();
    assert(!live && !native_wait && !idle);
    snapshot();
    record(bound);
    record(signals);
    record(random_calls);
    record(wire_len);
    bytes(wire, wire_len);
}
void compare_services(void) {
    for (int i = 0; i < SERVICES; i++) {
        const hle_force_ent *c = reference[i], *r = &feo_ldn_services[i];
        assert(!strcmp(r->name, c->name) && !strcmp(r->why, c->why) && !r->to && r->fn);
    }
    for (round_id = 0; round_id < ROUNDS; round_id++) {
        if (round_id == ROUNDS / 2)
            assert(!setenv("DM_CONTROL_NACP", getenv("SYNTHETIC_CONTROL"), 1));
        rust = 0;
        scenario();
        size_t length = used;
        memcpy(expected, trace, length);
        rust = 1;
        scenario();
        if (length != used || memcmp(expected, trace, length)) {
            size_t i = 0;
            while (i < length && i < used && expected[i] == trace[i])
                ++i;
            fprintf(stderr, "round %d at %zu: reference %u/%zu, Rust %u/%zu\n", round_id, i, expected[i],
                    length, trace[i], used);
            abort();
        }
    }
    for (int i = 0; i < SERVICES; i++)
        assert(seen[i] >= ROUNDS);
    printf("LDN matched all %d registrations across %d mock sessions, including LAN scans, nodes, streams, "
           "events and teardown\n",
           SERVICES, ROUNDS);
}
