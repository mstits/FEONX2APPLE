#!/bin/sh
# Run the pinned synthetic DNSService on the same serial dispatch queue as
# production. Both binaries use fixture DNS and a fixture services database.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
src=$host/hle_net_resolve.c
set --
san=
case ${FEO_SANITIZER:-} in
    "") ;;
    address) san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Bind the Rust imports directly to the mock symbols. Leave DNSService out
# of both binaries and observe queue creation in the offline and LAN tests.
sed -e 's/DNSServiceGetAddrInfo/fake_start/g' \
    -e 's/DNSServiceSetDispatchQueue/fake_queue/g' \
    -e 's/DNSServiceRefDeallocate/fake_deallocate/g' \
    -e 's/dispatch_queue_create/observe_create/g' \
    -e 's/calloc/fixture_calloc/g' \
    -e 's/getservbyname/local_service/g' native/resolve.rs > "$work/resolve.rs"
rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 "$work/resolve.rs" -o "$work/resolve.a"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fno-sanitize-link-runtime "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi

# Use the pinned ABI declarations without compiling its implementation on
# the Rust side. Increase only the fixture history, retaining the 64-job cap.
sed '/^\/\/ ---------- the query/,$d' "$src" > "$work/types.h"
cat > "$work/setup.h" <<'C'
#include <netdb.h>
#include <arpa/inet.h>
struct servent *local_service(const char *service, const char *protocol) {
    static struct servent entry;
    if (!strcmp(service, "http") && !strcmp(protocol, "tcp")) entry.s_port = htons(80);
    else if (!strcmp(service, "data")) entry.s_port = htons(!strcmp(protocol, "udp") ? 903 : 901);
    else return NULL;
    return &entry;
}
static int fail_alloc;
void *fixture_calloc(size_t n, size_t size) {
    return fail_alloc ? NULL : calloc(n, size);
}
#define calloc fixture_calloc
#define getservbyname local_service
#ifdef PORT
#include "types.h"
static dispatch_queue_t g_res_queue;
dispatch_queue_t observe_create(const char *name, dispatch_queue_attr_t attr) {
    assert(!g_res_queue && !attr && !strcmp(name, "org.nxnative.resolver"));
    return g_res_queue = dispatch_queue_create(name, attr);
}
#else
#include "hle_net_resolve.c"
#endif
#undef calloc
C
sed -e 's@#include "../hle_net_resolve.c"@#include "setup.h"@' \
    -e '/^static .* fake_/s/^static //' \
    -e 's/g_started\[64\]/g_started[1024]/' -e 's/g_start_count < 64/g_start_count < 1024/' \
    -e 's/^int main(void)/static int upstream(void)/' \
    "$host/tests/t_net_resolve.c" > "$work/check.c"
cat >> "$work/check.c" <<'C'

static void dump(int code, int error, void *root, int old) {
    printf("%d %d", code, error);
    assert((code == 0) == (root != NULL));
    size_t count = 0;
    for (nx_addrinfo *it = root; it; it = it->next) {
        nx_addr *addr = old ? ((nx_addrinfo_sdk4 *)it)->addr : it->addr;
        char *canon = old ? ((nx_addrinfo_sdk4 *)it)->canonname : it->canonname;
        assert(++count <= 128 && !it->pad && it->addrlen == 16 && addr);
        assert(addr->len == 16 && addr->family == 2 && !memcmp(addr->zero, (char[8]){0}, 8));
        assert(!it->next || it->next == it + 1);
        printf(" %d,%d,%d,%d,%u,%u,%s",it->flags,it->family,it->type,it->protocol,
            ntohs(addr->port),ntohl(addr->address),canon ? canon : "-");
    }
    puts("");
    if (root) dm_net_freeaddrinfo((char *)root + 1);
    dm_net_freeaddrinfo(root);
    dm_net_freeaddrinfo(root);
}

static void local_trials(void) {
    char longname[1026], literal[32], port[16];
    memset(longname, 'x', 1025); longname[1025] = 0;
    const char *services[] = {NULL,"","0","65535","65536","-1"," 80","+80","http","data","bogus",port};
    const char *names[] = {NULL, longname, "test.invalid", "1.2.3", "127.0.0.1", literal};
    for (int i = 0; i < 1024; ++i) {
        g_test_mode = i % 13 ? DM_NET_LAN : DM_NET_OFF;
        snprintf(literal,sizeof literal,"192.0.%d.%d",i >> 8,i & 255);
        snprintf(port,sizeof port,"%u",(i * 373u) & 65535);
        g_sdk4_import = (i >> 1) & 1; g_modern_import = (i >> 2) & 1;
        int layout = i % 3;
        const char *host = i % 2 ? literal : names[(i / 2) % 6];
        nx_addrinfo hints = {.flags=(i / 3) & 15, .type=(i / 5) % 3, .family=(i & 8) ? 2 : 0};
        switch (i % 17) {
            case 0: hints.flags |= 0x400; break;
            case 1: hints.flags |= 0x100; break;
            case 2: hints.type = -1; break;
            case 3: hints.family = 10; break;
            case 4: hints.protocol = 9; break;
            case 5: hints.protocol = 6; break;
            case 6: hints.protocol = 17; break;
        }
        void *root = &hints;
        t_errno = 811;
        int code = dm_net_getaddrinfo(host,services[(i / 7) % 12],&hints,&root,layout);
        dump(code,t_errno,root,layout == 1 || (layout == 2 && g_sdk4_import));
        nx_hostent *entry = dm_net_gethostbyname(host, 0);
        printf("%d %s %u %s\n", t_errno, entry ? entry->name : "-", entry ? entry_address(entry,0) : 0,
               dm_net_gai_strerror((i % 18) - 2));
    }
}

static void dns_trials(void) {
    g_test_mode = DM_NET_ONLINE;
    const int errors[] = {-65538,-65539,-65540,-65543,-65544,-65554,-65563,-65568,-65570,-65571,-999};
    for (int i = 0; i < 256; ++i) {
        int err = errors[i % 11];
        g_start_error = err;
        void *root = NULL;
        t_errno = 818;
        int code = dm_net_getaddrinfo("mock.invalid",NULL,NULL,&root,0);
        dump(code,t_errno,root,0);
        assert(!dm_net_gethostbyname("mock.invalid",0));
        printf("start %d\n",t_errno);
        g_start_error = 0;
        uint32_t id = dm_net_request_cancel_handle();
        lookup_arg a = {"queued.invalid",id};
        gai_arg b = {"queued.invalid",-1,NULL};
        unsigned next = started_count()+1;
        int host = i % 2;
        pthread_t t;
        assert(!pthread_create(&t,NULL,host ? lookup : gai,host ? (void *)&a : (void *)&b));
        DNSServiceRef s = wait_started(next);
        assert(s);
        if (i % 8 == 1) {
            assert(!dm_net_cancel(id));
            assert(!dm_net_cancel(id));
        } else if ((i % 8) < 4) {
            reply(s,0,err,0);
        } else {
            unsigned n = 1 + ((i * 17) % 67);
            for (unsigned j = 0; j < n; j++) reply(s,3,0,i * 1000 + j);
            reply(s,3,0,i * 1000);
            reply(s,0,0,i * 1000);
        }
        assert(!pthread_join(t,NULL) && atomic_load(&s->closed) && !g_wait_depth);
        if (host) printf("host %d %d %d %u %u %u %u\n",a.found,a.error,a.count,
            a.address[0],a.address[1],a.address[2],a.address[3]);
        else dump(b.code,0,b.res,0);
    }
}

static void capacity(void) {
    g_test_mode = DM_NET_ONLINE;
    // All 64 slots share a handle. A second Cancel may still be queued
    // after the first one lets the waiting threads return.
    unsigned first = started_count();
    uint32_t id = dm_net_request_cancel_handle();
    pthread_t threads[64];
    lookup_arg calls[64];
    for (int i = 0; i < 64; i++) {
        calls[i] = (lookup_arg){"busy.invalid", id};
        assert(!pthread_create(&threads[i],NULL,lookup,&calls[i]));
    }
    assert(wait_started(first + 64));
    wait_waiting(64);
    assert(g_wait_depth == 64);
    void *root = NULL;
    assert(dm_net_getaddrinfo("full.invalid",NULL,NULL,&root,0) == NX_EAI_AGAIN && !root);
    assert(!dm_net_gethostbyname("full.invalid",id) && t_errno == NX_EAGAIN);
    assert(!dm_net_cancel(id) && !dm_net_cancel(id));
    for (int i = 0; i < 64; i++) {
        assert(!pthread_join(threads[i],NULL));
        assert(!calls[i].found && calls[i].error == NX_ECANCELED);
    }
    assert(!g_wait_depth);
}

int main(void) {
    if (upstream()) return 1;
    unsigned n = started_count();
    local_trials();
    assert(started_count() == n);
    g_test_mode = DM_NET_ONLINE;
    fail_alloc = 1;
    void *root = NULL;
    assert(dm_net_getaddrinfo("1.2.3.4",NULL,NULL,&root,0) == NX_EAI_MEMORY && !root);
    assert(dm_net_getaddrinfo("oom.invalid",NULL,NULL,&root,0) == NX_EAI_MEMORY && !root);
    assert(!dm_net_gethostbyname("oom.invalid",0) && t_errno == NX_ENOMEM);
    fail_alloc = 0;
    assert(started_count() == n);
    capacity();
    dns_trials();
    assert(started_count() == deallocation_count());
    for (unsigned i = 0; i < started_count(); i++) free(started_at(i));
    return 0;
}
C

for side in reference rust; do
    if [ "$side" = rust ]; then
        set -- "$@" -DPORT "$work/resolve.a"
    fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        "$work/check.c" "$@" -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E '_(DNSService|getservbyname)'; then
        echo 'Unexpected live resolver import' >&2
        exit 1
    fi
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
head -1 "$work/rust.out"
echo 'IPv4 resolver matched 1,024 local and 256 mock DNS trials, plus 64 simultaneous cancellations'
