// Offline service ABI comparison. All descriptors and guest keys are tokens.
#import <Foundation/Foundation.h>
#import <Security/SecureTransport.h>
#include <assert.h>
#include <poll.h>
#include <stdatomic.h>
#include <sys/socket.h>
#include "hle.h"
#include "net_socket.h"
#include "ssl_backend.h"

void dm_ssl_apple_teardown(void);
__thread _Atomic int dm_host_work;
static unsigned trial, prepared, closed, dup_closed, waits, polls;
static dm_net_mode_t mode;
static void *retire;
static int guest;
static uint64_t generation;

dm_net_mode_t dm_net_mode(void) { return mode; }
void dm_guest_write_prepare(void *out, size_t len) {
    assert(out && len);
    prepared += (unsigned)len;
}
void dm_thread_native_wait(int entering) {
    assert(entering == !waits);
    waits = entering;
}
int dm_net_dup_native(int fd, uint64_t *out) {
    if (fd != guest) return -1;
    *out = generation;
    if (retire) {
        assert(!dm_ssl_connection_destroy(retire));
        retire = NULL;
    }
    return fd + 10000;
}
int dm_net_close_generation(int fd, uint64_t gen) {
    assert(fd == guest && gen == generation);
    closed++;
    return 0;
}

int fixture_getsockopt(int fd, int level, int option, void *value, socklen_t *size) {
    assert(fd == guest + 10000 && level == SOL_SOCKET && option == SO_TYPE && *size == sizeof(int));
    *(int *)value = trial % 13 == 1 ? SOCK_DGRAM : SOCK_STREAM;
    return trial % 13 == 2 ? -1 : 0;
}
int fixture_getpeername(int fd, struct sockaddr *address, socklen_t *size) {
    assert(fd == guest + 10000 && address && *size == sizeof(struct sockaddr_storage));
    return trial % 13 == 3 ? -1 : 0;
}
int fixture_close(int fd) {
    assert(fd == guest + 10000);
    dup_closed++;
    return 0;
}
int fixture_poll(struct pollfd *p, nfds_t n, int ms) {
    assert(waits == 1 && n == 1 && !ms && p->fd == guest + 10000);
    assert(!(p->events & ~(POLLIN | POLLOUT)));
    static const short events[] = {0,POLLIN,POLLOUT,POLLIN|POLLOUT,POLLERR,POLLHUP,POLLNVAL};
    p->revents = events[(trial + polls++) % 7];
    if (trial % 11 == 5 && polls == 1) {
        errno = EINTR;
        return -1;
    }
    if (trial % 11 == 6) {
        errno = EBADF;
        return -1;
    }
    return p->revents != 0;
}
ssize_t fixture_recv(int fd, void *buf, size_t len, int flags) {
    (void)fd; (void)buf; (void)len; (void)flags;
    abort();
}
ssize_t fixture_send(int fd, const void *buf, size_t len, int flags) {
    (void)fd; (void)buf; (void)len; (void)flags;
    abort();
}
SSLContextRef fixture_SSLCreateContext(CFAllocatorRef alloc, SSLProtocolSide side, SSLConnectionType kind) {
    assert(!alloc && side == kSSLClientSide && kind == kSSLStreamType);
    return NULL;  // No live TLS or Security work in this service fixture.
}

#ifdef REFERENCE
#define getsockopt fixture_getsockopt
#define getpeername fixture_getpeername
#define close fixture_close
#define poll fixture_poll
#define recv fixture_recv
#define send fixture_send
#define SSLCreateContext fixture_SSLCreateContext
#include "hle_ssl_apple.m"
#endif

#define RESULT(call) printf(" %u", (unsigned)(call))
static void limits(void) {
    unsigned char ctx[65], objects[64][9];
    mode = DM_NET_ONLINE;
    for (unsigned i = 0; i < 64; ++i) {
        assert(!dm_ssl_context_create(ctx+i, 1));
        for (unsigned j = 0; j < 8; ++j) assert(!dm_ssl_connection_create(&objects[i][j], ctx+i));
        assert(dm_ssl_connection_create(&objects[i][8], ctx+i) == DM_SSL_FAIL);
        assert(dm_ssl_context_destroy(ctx+i) == DM_SSL_FAIL);
    }
    assert(dm_ssl_context_create(&ctx[64], 1) == DM_SSL_FAIL);
    dm_ssl_apple_teardown();
}
static void session(void) {
    unsigned char key[3], buf[512];
    void *ctx = &key[0], *c = &key[1];
    uint64_t id = 99;
    unsigned value = 99, size = 99, count = 99;
    int n = -10;
    prepared = closed = dup_closed = polls = 0;
    guest = 128 + trial;
    generation = (UINT64_C(1) << 42) + 3 * trial;
    mode = trial % 2 ? DM_NET_LAN : DM_NET_OFF;
    RESULT(dm_ssl_context_id(ctx, &id)); RESULT(id);
    RESULT(dm_ssl_context_create(NULL, 1));
    unsigned version = (trial << 16) | (trial & 127);
    if (dm_ssl_context_create(ctx, version)) {
        RESULT(1);
        assert(!dm_ssl_context_create(ctx, 1));
    } else RESULT(0);
    RESULT(dm_ssl_context_create(ctx, 1));
    RESULT(dm_ssl_context_id(ctx, &id)); RESULT(id);
    RESULT(dm_ssl_connection_create(c,ctx));
    mode = DM_NET_ONLINE;
    RESULT(dm_ssl_connection_create(c,&key[2]));
    assert(!dm_ssl_connection_create(c,ctx));
    RESULT(dm_ssl_connection_create(c,ctx));
    RESULT(dm_ssl_context_destroy(ctx));
    RESULT(dm_ssl_connection_id(c,&id,false)); RESULT(id);
    RESULT(dm_ssl_connection_id(c,&id,true)); RESULT(id);
    RESULT(dm_ssl_get_socket(c,&n)); RESULT(n);
    for (int i = -1; i <= 4; ++i) {
        unsigned v = (trial + (unsigned)i) % 9;
        RESULT(dm_ssl_get_value(c,i,&value)); RESULT(value);
        RESULT(dm_ssl_set_value(c,i,v));
        RESULT(dm_ssl_get_value(c,i,&value)); RESULT(value);
        RESULT(dm_ssl_set_option(c,i,v));
        value = 0xaabbccdd;
        RESULT(dm_ssl_get_option(c,&value,i)); RESULT(value);
    }
    memset(buf, 0xcc, sizeof buf);
    char name[256];
    unsigned len = (unsigned)snprintf(name,sizeof name,"service-%u.invalid",trial);
    if (trial % 4 == 0) ++len;
    if (trial % 4 == 1) name[3] = 0;
    if (trial % 4 == 2) name[6] = '\n';
    RESULT(dm_ssl_set_hostname(c,name,len));
    RESULT(dm_ssl_get_hostname(c,(char *)buf,&size,trial % 32)); RESULT(size);
    for (unsigned i = 0; i < 32; ++i) RESULT(buf[i]);
    RESULT(dm_ssl_set_socket(c,-1));
    RESULT(dm_ssl_handshake(c));
    RESULT(dm_ssl_set_socket(c,guest));
    RESULT(dm_ssl_get_socket(c,&n)); RESULT(n);
    RESULT(dm_ssl_set_option(c,0,trial));
    const uint8_t protocols[] = {2,'h','2',3,'a','p','p'};
    RESULT(dm_ssl_set_alpn(c,protocols,trial % (1+sizeof protocols)));
    RESULT(dm_ssl_get_alpn(c,&value,buf,&size,sizeof buf)); RESULT(value); RESULT(size);
    RESULT(dm_ssl_set_cert_buffer(c,buf,sizeof buf));
    RESULT(dm_ssl_needed_cert_size(c,&size)); RESULT(size);
    RESULT(dm_ssl_handshake_certs(c,&size,&count,buf,sizeof buf,trial&1)); RESULT(size); RESULT(count);
    RESULT(dm_ssl_cipher_info(c,buf));
    RESULT(dm_ssl_read(c,buf,&n,trial,trial&1)); RESULT(n);
    RESULT(dm_ssl_write(c,buf,&n,trial)); RESULT(n);
    RESULT(dm_ssl_pending(c,&n)); RESULT(n);
    for (unsigned mask = 0; mask < 9; ++mask) {
        RESULT(dm_ssl_poll(c,&value,&mask,0)); RESULT(value);
        RESULT(dm_ssl_last_error(c,&value,false)); RESULT(value);
    }
    // Synthetic chain layout only. Its bytes are never submitted to Security.
    uint32_t chain[64] = {0x74726543,0x4e4d6843,1+trial%8,0};
    for (unsigned i = 0; i < chain[2]; ++i) {
        chain[4+2*i] = i+1;
        chain[5+2*i] = 100+8*i;
    }
    struct {uint32_t size,pad; const unsigned char *data;} detail = {0};
    RESULT(dm_ssl_cert_detail(&detail,chain,trial%10));
    if (detail.data) {
        RESULT(detail.size); RESULT(detail.pad); RESULT(detail.data-(unsigned char *)chain);
    }
    if (trial % 3 == 0) {RESULT(dm_ssl_connection_destroy(c)); RESULT(dm_ssl_context_destroy(ctx));}
    else if (trial % 3 == 1) RESULT(dm_ssl_finalize());
    else dm_ssl_apple_teardown();
    RESULT(dm_ssl_connection_id(c,&id,false)); RESULT(id);
    RESULT(dm_ssl_context_id(ctx,&id)); RESULT(id);
    RESULT(dm_ssl_connection_destroy(c));
    if (trial % 4 == 0) {
        assert(!dm_ssl_context_create(ctx,1) && !dm_ssl_connection_create(c,ctx));
        retire = c;  // Destroy while set_socket holds the session lock.
        RESULT(dm_ssl_set_socket(c,guest));
        assert(!retire && !dm_ssl_context_destroy(ctx));
    }
    assert(!waits && !dm_host_work);
    printf(" %u %u %u %u\n",prepared,closed,dup_closed,polls);
}

int main(void) {
    @autoreleasepool {
        limits();
        for (trial = 0; trial < 256; ++trial) session();
        dm_ssl_apple_teardown();
    }
    return 0;
}
