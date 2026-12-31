// Offline Network.framework, DNS-SD and virtual clock. The SDK declarations
// check the signatures of the mock functions as well as the C reference.
#include "mocks.h"
#import <Foundation/Foundation.h>
#import <Network/Network.h>
#include <arpa/inet.h>
#include <dns_sd.h>
#include <ifaddrs.h>
#include <net/if.h>
#include "dm_lan_peers.h"
#ifdef REFERENCE
#include <lan_discovery.m>
#endif

static int round_id, mode, active_queries, confirms, ads, sends, cancelled, saved;
static int64_t millis;
static uint32_t index_wifi, subnet;
static dispatch_queue_t serial;
static dispatch_block_t timer;
static nw_path_monitor_update_handler_t path_changed;
static nw_browser_browse_results_changed_handler_t results;
static nw_browser_state_changed_handler_t browser_status;
static nw_listener_state_changed_handler_t listener_status;
static nw_listener_new_connection_handler_t accepted;
static bool denied, replay;

@interface Channel : NSObject
@property struct sockaddr_in address;
@property (copy) nw_connection_state_changed_handler_t change;
@property (copy) nw_connection_send_completion_t sent;
@property (copy) nw_connection_receive_completion_t read;
@property uint32_t max;
@property BOOL closed;
@end
@implementation Channel
@end
static Channel *probe, *client;
static nw_txt_record_t record;
static char namebuf[64], title[24], peer_id[24];
static int get_index(id obj) { return [obj intValue]; }
static uint32_t addr(unsigned n) { return htonl(subnet + n); }
static struct sockaddr_in address(unsigned n) {
    return (struct sockaddr_in){.sin_len = 16, .sin_family = AF_INET, .sin_addr.s_addr = addr(n)};
}
uint32_t arc4random(void) { return 0xabcdef01; }
int clock_gettime(clockid_t clock, struct timespec *t) {
    assert(clock == CLOCK_MONOTONIC);
    *t = (struct timespec){millis / 1000, (millis % 1000) * 1000000};
    return 0;
}
dispatch_time_t dispatch_time(dispatch_time_t when, int64_t delta) {
    assert(!when && delta >= 0);
    return millis + delta / 1000000;
}
dispatch_source_t dispatch_source_create(dispatch_source_type_t type, uintptr_t handle, uintptr_t mask,
                                         dispatch_queue_t q) {
    assert(type == DISPATCH_SOURCE_TYPE_TIMER && !handle && !mask && q == serial && !timer);
    return (id)[NSObject new];
}
void dispatch_source_set_event_handler(dispatch_source_t s, dispatch_block_t b) {
    assert(s);
    timer = b;
}
void dispatch_resume(dispatch_object_t source) { assert(source && timer); }
void dispatch_source_set_timer(dispatch_source_t s, dispatch_time_t time, uint64_t interval, uint64_t leeway) {
    assert(s && interval == UINT64_MAX && leeway == 100000000);
    printf(" deadline=%llu", time);
}
void dispatch_source_cancel(dispatch_source_t s) {
    assert(s && timer);
    timer = nil;
}
CFBundleRef CFBundleGetMainBundle(void) { return (CFBundleRef)CFSTR("bundle"); }
CFStringRef CFBundleGetIdentifier(CFBundleRef bundle) { return (CFStringRef)bundle; }
Boolean CFPreferencesAppSynchronize(CFStringRef domain) {
    assert(domain);
    return true;
}
CFPropertyListRef CFPreferencesCopyAppValue(CFStringRef key, CFStringRef domain) {
    assert(CFEqual(key, CFSTR("launcher.DM_LAN_PEERS")) && domain);
    saved++;
    return CFRetain(CFSTR("192.0.2.17"));
}

static struct ifaddrs links[40];
static struct sockaddr_in addresses[40], masks[40];
int getifaddrs(struct ifaddrs **out) {
    if (mode == 3)
        return -1;
    int count = mode == 2 ? 33 : (mode == 1 ? 12 : 4);
    for (int i = 0; i < count; i++) {
        bool wifi = i == count - 1 && mode != 4;
        addresses[i] = address(wifi ? 1 : 10 + i);
        masks[i] = address(0);
        masks[i].sin_addr.s_addr = htonl(i == 0 ? 0xffff0000 : 0xffffff00);
        links[i] = (struct ifaddrs){.ifa_next = i + 1 < count ? &links[i + 1] : NULL,
                                    .ifa_name = wifi ? "wifi" : (i == 1 ? "other" : "ether"),
                                    .ifa_flags = i == 2 ? IFF_LOOPBACK | IFF_UP : IFF_UP,
                                    .ifa_addr = (void *)&addresses[i],
                                    .ifa_netmask = (void *)&masks[i]};
    }
    *out = links;
    return 0;
}
void freeifaddrs(struct ifaddrs *list) { assert(list == links); }
unsigned if_nametoindex(const char *name) {
    return !strcmp(name, "wifi") ? index_wifi : !strcmp(name, "ether") ? 2 : 3;
}
nw_path_monitor_t nw_path_monitor_create(void) { return (id)[NSObject new]; }
void nw_path_monitor_set_queue(nw_path_monitor_t m, dispatch_queue_t q) {
    assert(m && q);
    serial = q;
}
void nw_path_monitor_set_update_handler(nw_path_monitor_t m, nw_path_monitor_update_handler_t b) {
    assert(m);
    path_changed = b;
}
void nw_path_monitor_start(nw_path_monitor_t m) { assert(m && path_changed); }
void nw_path_monitor_cancel(nw_path_monitor_t m) {
    assert(m);
    path_changed = nil;
}
void nw_path_enumerate_interfaces(nw_path_t p, nw_path_enumerate_interfaces_block_t b) {
    assert(p);
    if (!b((id) @1) || !b((id) @2) || !b((id) @(index_wifi)))
        return;
    b((id) @3);
}
nw_interface_type_t nw_interface_get_type(nw_interface_t it) {
    return get_index(it) == 1                  ? nw_interface_type_cellular
           : (get_index(it) == 2 || mode == 4) ? nw_interface_type_wired
                                               : nw_interface_type_wifi;
}
uint32_t nw_interface_get_index(nw_interface_t it) { return get_index(it); }
nw_parameters_t nw_parameters_create_secure_tcp(nw_parameters_configure_protocol_block_t tls,
                                                nw_parameters_configure_protocol_block_t tcp) {
    assert(tls == NW_PARAMETERS_DISABLE_PROTOCOL && tcp == NW_PARAMETERS_DEFAULT_CONFIGURATION);
    return (id) @"tcp";
}
nw_parameters_t nw_parameters_create_secure_udp(nw_parameters_configure_protocol_block_t dtls,
                                                nw_parameters_configure_protocol_block_t udp) {
    assert(dtls == NW_PARAMETERS_DISABLE_PROTOCOL && udp == NW_PARAMETERS_DEFAULT_CONFIGURATION);
    return (id) @"udp";
}
void nw_parameters_require_interface(nw_parameters_t p, nw_interface_t it) { assert(p && it); }
void nw_parameters_set_include_peer_to_peer(nw_parameters_t p, bool include) { assert(p && !include); }
nw_protocol_stack_t nw_parameters_copy_default_protocol_stack(nw_parameters_t p) { return (id)p; }
nw_protocol_options_t nw_protocol_stack_copy_internet_protocol(nw_protocol_stack_t p) { return (id)p; }
void nw_ip_options_set_version(nw_protocol_options_t ip, nw_ip_version_t version) {
    assert(ip && version == nw_ip_version_4);
}
nw_path_unsatisfied_reason_t nw_path_get_unsatisfied_reason(nw_path_t p) {
    assert(p);
    return denied ? nw_path_unsatisfied_reason_local_network_denied : 0;
}
nw_error_domain_t nw_error_get_error_domain(nw_error_t error) {
    assert(error);
    return nw_error_domain_dns;
}
int nw_error_get_error_code(nw_error_t error) { return get_index(error); }

nw_endpoint_t nw_endpoint_create_address(const struct sockaddr *sa) {
    Channel *c = [Channel new];
    c.address = *(const struct sockaddr_in *)sa;
    assert(sa->sa_family == AF_INET);
    return (id)c;
}
nw_endpoint_type_t nw_endpoint_get_type(nw_endpoint_t e) {
    return [(id)e isKindOfClass:Channel.class] ? nw_endpoint_type_address : nw_endpoint_type_bonjour_service;
}
const struct sockaddr *nw_endpoint_get_address(nw_endpoint_t ep) {
    static struct sockaddr_in sa;
    sa = ((Channel *)ep).address;
    return (void *)&sa;
}
const char *nw_endpoint_get_bonjour_service_name(nw_endpoint_t ep) {
    assert(ep);
    return namebuf;
}
const char *nw_endpoint_get_bonjour_service_type(nw_endpoint_t ep) {
    assert(ep);
    return "_HTTP._tcp.";
}
const char *nw_endpoint_get_bonjour_service_domain(nw_endpoint_t ep) {
    assert(ep);
    return "LOCAL";
}
nw_connection_t nw_connection_create(nw_endpoint_t ep, nw_parameters_t p) {
    Channel *c = (Channel *)ep;
    if ([(id)p isEqual:@"udp"]) {
        assert(c.address.sin_port == htons(9));
        probe = c;
        printf(" probe=%u", ntohl(c.address.sin_addr.s_addr));
    } else {
        assert(c.address.sin_port == htons(4321));
        client = c;
    }
    return (id)c;
}
nw_endpoint_t nw_connection_copy_endpoint(nw_connection_t c) { return (id)c; }
nw_path_t nw_connection_copy_current_path(nw_connection_t c) { return (id)c; }
void nw_connection_set_queue(nw_connection_t c, dispatch_queue_t q) { assert(c && q == serial); }
void nw_connection_set_state_changed_handler(nw_connection_t c, nw_connection_state_changed_handler_t b) {
    ((Channel *)c).change = b;
}
void nw_connection_start(nw_connection_t c) { assert(((Channel *)c).change); }
void nw_connection_cancel(nw_connection_t c) {
    Channel *ch = (Channel *)c;
    assert(!ch.closed);
    ch.closed = YES;
    ch.change = nil;
    ch.sent = nil;
    ch.read = nil;
    cancelled++;
}
void nw_connection_send(nw_connection_t c, dispatch_data_t bytes, nw_content_context_t ctx, bool complete,
                        nw_connection_send_completion_t done) {
    assert(c && bytes && complete);
    printf(" send[%d]=", ctx == NW_CONNECTION_FINAL_MESSAGE_CONTEXT);
    dispatch_data_apply(bytes, ^bool(dispatch_data_t data, size_t offset, const void *buf, size_t size) {
        assert(data && !offset);
        fwrite(buf, 1, size, stdout);
        return true;
    });
    ((Channel *)c).sent = done;
    sends++;
}
void nw_connection_receive(nw_connection_t c, uint32_t min, uint32_t max, nw_connection_receive_completion_t read) {
    assert(c && min == 1 && max && max <= 4097);
    ((Channel *)c).read = read;
    ((Channel *)c).max = max;
}

nw_listener_t nw_listener_create(nw_parameters_t p) {
    assert(p);
    return (id)[NSObject new];
}
void nw_listener_set_advertise_descriptor(nw_listener_t l, nw_advertise_descriptor_t ad) { assert(l && ad); }
void nw_listener_set_queue(nw_listener_t l, dispatch_queue_t q) { assert(l && q == serial); }
void nw_listener_set_new_connection_handler(nw_listener_t l, nw_listener_new_connection_handler_t b) {
    assert(l);
    accepted = b;
}
void nw_listener_set_state_changed_handler(nw_listener_t l, nw_listener_state_changed_handler_t b) {
    assert(l);
    listener_status = b;
}
void nw_listener_start(nw_listener_t l) {
    assert(l && listener_status);
    ads++;
}
void nw_listener_cancel(nw_listener_t l) {
    assert(l);
    accepted = nil;
    listener_status = nil;
}
static void check_service(const char *type, const char *domain) {
    assert(!strcmp(type, DM_LAN_SERVICE) && !strcmp(domain, "local."));
}
nw_advertise_descriptor_t nw_advertise_descriptor_create_bonjour_service(const char *name, const char *type,
                                                                         const char *domain) {
    check_service(type, domain);
    printf(" name=%s", name);
    return (id) @"ad";
}
void nw_advertise_descriptor_set_txt_record_object(nw_advertise_descriptor_t ad, nw_txt_record_t txt) {
    assert(ad && txt);
    const char *fields[] = {"txtvers", "nxproto", "nxver", "nxid", "nxtitle", "path", "nxlcid"};
    for (int i = 0; i < 7; i++) {
        nw_txt_record_access_key(txt, fields[i],
                                 ^bool(const char *k, nw_txt_record_find_key_t kind, const uint8_t *data, size_t size) {
                                     assert(kind == nw_txt_record_find_key_non_empty_value);
                                     printf(" %s=%.*s", k, (int)size, data);
                                     return true;
                                 });
    }
}
nw_browse_descriptor_t nw_browse_descriptor_create_bonjour_service(const char *type, const char *domain) {
    check_service(type, domain);
    return (id) @"browse";
}
void nw_browse_descriptor_set_include_txt_record(nw_browse_descriptor_t d, bool include) { assert(d && include); }
static nw_browser_t live;
nw_browser_t nw_browser_create(nw_browse_descriptor_t d, nw_parameters_t p) {
    assert(d && p);
    nw_browser_t b = (id)[NSObject new];
    if (!live)
        live = b;
    return b;
}
void nw_browser_set_queue(nw_browser_t b, dispatch_queue_t q) { assert(b && q == serial); }
void nw_browser_set_browse_results_changed_handler(nw_browser_t b, nw_browser_browse_results_changed_handler_t h) {
    if (b == live)
        results = h;
}
void nw_browser_set_state_changed_handler(nw_browser_t b, nw_browser_state_changed_handler_t h) {
    if (b == live)
        browser_status = h;
}
void nw_browser_start(nw_browser_t b) {
    if (b != live)
        replay = true;
}
void nw_browser_cancel(nw_browser_t b) {
    if (b == live) {
        live = nil;
        results = nil;
        browser_status = nil;
    } else
        replay = false;
}
nw_endpoint_t nw_browse_result_copy_endpoint(nw_browse_result_t r) {
    assert(r);
    return (id)r;
}
void nw_browse_result_enumerate_interfaces(nw_browse_result_t r, nw_browse_result_enumerate_interface_t b) {
    assert(r);
    if (b((id) @2))
        b((id) @(index_wifi));
}
nw_txt_record_t nw_browse_result_copy_txt_record_object(nw_browse_result_t r) {
    assert(r);
    return record;
}

typedef struct {
    DNSServiceResolveReply service;
    DNSServiceGetAddrInfoReply address;
    void *context;
} Query;
static Query *resolver, *lookup;
static int query_error;
DNSServiceErrorType DNSServiceResolve(DNSServiceRef *out, DNSServiceFlags flags, uint32_t index, const char *name,
                                      const char *type, const char *domain, DNSServiceResolveReply cb, void *context) {
    assert(flags == kDNSServiceFlagsForceMulticast && index == index_wifi);
    check_service(type, domain);
    printf(" resolve=%s", name);
    if (query_error)
        return query_error;
    resolver = calloc(1, sizeof(Query));
    resolver->service = cb;
    resolver->context = context;
    *out = (void *)resolver;
    active_queries++;
    assert(active_queries <= 4);
    return 0;
}
DNSServiceErrorType DNSServiceGetAddrInfo(DNSServiceRef *out, DNSServiceFlags flags, uint32_t index,
                                          DNSServiceProtocol protocol, const char *host, DNSServiceGetAddrInfoReply cb,
                                          void *context) {
    assert(flags == kDNSServiceFlagsForceMulticast && index == index_wifi && protocol == kDNSServiceProtocol_IPv4);
    assert(!strcmp(host, "mock.LoCal."));
    lookup = calloc(1, sizeof(Query));
    lookup->address = cb;
    lookup->context = context;
    *out = (void *)lookup;
    active_queries++;
    return 0;
}
DNSServiceErrorType DNSServiceSetDispatchQueue(DNSServiceRef ref, dispatch_queue_t q) {
    assert(ref && q == serial);
    return 0;
}
void DNSServiceRefDeallocate(DNSServiceRef ref) {
    if (ref == (void *)resolver)
        resolver = NULL;
    if (ref == (void *)lookup)
        lookup = NULL;
    free(ref);
    active_queries--;
}
DNSServiceErrorType DNSServiceReconfirmRecord(DNSServiceFlags flags, uint32_t index, const char *name, uint16_t type,
                                              uint16_t cls, uint16_t length, const void *data) {
    assert(!flags && index == index_wifi && type == 12 && cls == 1 && !strcmp(name, "_http._tcp.local."));
    printf(" reconfirm=");
    fwrite(data, 1, length, stdout);
    confirms++;
    return 0;
}
static void show(void) {
    uint32_t a = 0, m = 0, list[17] = {0};
    const dm_lan_hooks_t *h = dm_lan_hooks();
    int ok = h->wifi_ipconfig(&a, &m);
    assert(ok == dm_lan_wifi_ipconfig(NULL, NULL));
    printf(" config=%d:%u/%u routes=", ok, ntohl(a), ntohl(m));
    for (int i = 0; i < 256; i++)
        printf("%u,", h->peer_interface(addr(i)));
    assert(!dm_lan_peer_interface(htonl(0x7f000001)) && !dm_lan_peer_interface(htonl(0xe0000001)));
    assert(!dm_lan_peer_addresses(NULL, 1));
    size_t n = h->peer_addresses(NULL, 0);
    assert(n <= 16 && n == dm_lan_peer_addresses(list, 16) && !list[16]);
    printf(" peers=%zu", n);
    for (size_t i = 0; i < n; i++)
        printf("/%u", ntohl(list[i]));
    if (n)
        assert(h->peer_addresses(list, 1) == 1);
}
static void feed(Channel *c, const char *data, size_t count, bool last) {
    assert(!c.closed && c.read && count <= c.max);
    nw_connection_receive_completion_t b = c.read;
    c.read = nil;
    dispatch_data_t d = dispatch_data_create(data, count, serial, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
    b(d, nil, last, nil);
}
static void receive_parts(Channel *c, const char *text) {
    size_t len = strlen(text), split = 1 + (round_id * 11) % (len - 1);
    feed(c, text, split, false);
    if (!c.closed && c.read)
        feed(c, text + split, len - split, true);
}
static void incoming(void) {
    Channel *c = [Channel new];
    c.address = address(round_id % 13 ? 145 : 1);
    accepted((id)c);
    c.change(nw_connection_state_ready, nil);
    if (c.closed)
        return;
    const char *messages[] = {
        "GET /nxnative/lan HTTP/1.1\r\nHost: mock\r\n\r\n",
        "POST /nxnative/lan HTTP/1.1\r\n\r\n",
        "GET /bad HTTP/1.0\r\n\r\n",
        "GET\r\n\r\n",
        "GET /nxnative/lan HTTP/1.0\r\n\r\n",
        "unfinished",
    };
    receive_parts(c, messages[round_id % 6]);
    if (c.sent)
        c.sent(nil);
    assert(c.closed);
}
static void announce(int seq, int kind) {
    record = nw_txt_record_create_dictionary();
    snprintf(peer_id, sizeof peer_id, "%016x", 0xb00000 + seq);
    snprintf(title, sizeof title, "%s", seq % 2 ? "AAAA00000000BBBB" : "0000000000002000");
    if (kind == 3)
        strcpy(peer_id, "abcdef01abcdef01");
    snprintf(namebuf, sizeof namebuf, "nxnative-%s%s", peer_id, kind == 4 ? " (x)" : seq % 3 ? "" : " (2)");
    const char *keys[] = {"nxproto", "nxver", "nxid", "nxtitle", "nxlcid", "path"};
    const char *values[] = {DM_LAN_PROTO,
                            kind == 1 ? "2" : "1",
                            peer_id,
                            title,
                            kind == 2 ? "FEDCBA9876543210,NO" : "000000000000000A,FEDCBA9876543210",
                            kind == 5 ? "/bad" : DM_LAN_HTTP_PATH};
    for (int k = 0; k < 6; k++)
        assert(nw_txt_record_set_key(record, keys[k], (void *)values[k], strlen(values[k])));
    nw_browse_result_t empty = nil;
    results(empty, (id) @"result", true);
}
static void answer_service(bool valid) {
    assert(resolver && !lookup);
    nw_txt_record_access_bytes(record, ^bool(const uint8_t *bytes, size_t size) {
        resolver->service((void *)resolver, 0, index_wifi, 0, "synthetic", valid ? "mock.LoCal." : "invalid.",
                          htons(4321), size, bytes, resolver->context);
        return true;
    });
    assert(!resolver);
}
static void answer_address(int n) {
    struct sockaddr_in sa = address(n);
    assert(lookup);
    lookup->address((void *)lookup, kDNSServiceFlagsAdd, index_wifi, 0, "mock.LoCal.", (void *)&sa, 5, lookup->context);
    assert(!lookup);
}
static void validate(int kind) {
    answer_service(kind != 1);
    if (!lookup)
        return;
    answer_address(kind == 2 ? 1 : 188);
    if (kind == 2)
        return;
    assert(client && !client.closed);
    client.change(kind == 3 ? nw_connection_state_failed : nw_connection_state_ready, nil);
    if (client.closed)
        return;
    assert(client.sent);
    client.sent(kind == 4 ? (id) @1 : nil);
    if (client.closed)
        return;
    char body[400], reply[1024];
    int n =
        snprintf(body, sizeof body, "{\"proto\":\"nxnative-lan\",\"instance\":\"%s\",\"title\":\"%s\",\"version\":%s}",
                 peer_id, kind == 5 ? "other" : title,
                 kind == 6   ? "true"
                 : kind == 7 ? "1.0"
                             : "1");
    if (kind == 8)
        snprintf(reply, sizeof reply, "HTTP/1.0 200 OK\r\n\r\n%s", body);
    else if (kind == 9)
        snprintf(reply, sizeof reply, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n%s", body);
    else if (kind == 10)
        snprintf(reply, sizeof reply, "HTTP/1.1 404 Missing\r\n\r\n%s", body);
    else if (kind == 11)
        snprintf(reply, sizeof reply, "HTTP/1.1 200 OK\r\nContent-Length: %d\r\nContent-Length: %d\r\n\r\n%s", n, n,
                 body);
    else if (kind == 12) {
        char large[4097] = {0};
        feed(client, large, sizeof large, false);
        return;
    } else
        snprintf(reply, sizeof reply, "HTTP/1.1 200 OK\r\ncontent-Length: +%d \r\n\r\n%s", kind == 13 ? n + 1 : n,
                 body);
    receive_parts(client, reply);
    assert(client.closed);
}
static void advance(int dt) {
    assert(timer);
    millis += dt;
    dispatch_block_t run = timer;
    run();
}
static void session_trial(void) {
    unsigned n = round_id;
    millis = 100000 + n * 100000;
    subnet = 0xc0000200;
    index_wifi = 4 + n % 27;
    mode = n % 5;
    printf("\ntrial=%u", n);
    assert(!path_changed && !timer && !live && !active_queries);
    setenv("DM_NETWORK", n % 2 ? "off" : "online", 1);
    dm_lan_discovery_start();
    dm_lan_request_access();
    dm_lan_apply_saved_peers();
    assert(!path_changed);
    setenv("DM_NETWORK", "lan", 1);
    unsetenv("DM_LAN_PEERS");
    setenv("DM_SAVED_CHOICES", n % 2 ? "1" : "0", 1);
    dm_lan_apply_saved_peers();
    dm_lan_request_access();
    assert(path_changed && !accepted);
    path_changed((id) @"path");
    show();
    char peers[300];
    snprintf(peers, sizeof peers, "invalid,192.0.2.%d;192.0.2.1\t192.0.2.77 192.0.2.77;192.0.2.255,127.0.0.1,8.0.0.1",
             n % 256);
    if (n % 7 == 0) {
        peers[0] = 0;
        for (int i = 0; i < 21; i++) {
            char field[20];
            snprintf(field, sizeof field, "192.0.2.%d,", 40 + i);
            strlcat(peers, field, sizeof peers);
        }
    }
    setenv("DM_LAN_PEERS", peers, 1);
    dm_lan_apply_saved_peers();
    dm_lan_hooks()->start();
    dm_lan_discovery_start();
    mode = 0;
    path_changed((id) @"wifi");
    assert(accepted && live && probe && !probe.closed);
    show();
    if (n % 4 == 0) {
        denied = true;
        probe.change(nw_connection_state_waiting, nil);
        browser_status(nw_browser_state_failed, (id) @(kDNSServiceErr_PolicyDenied));
        assert(!live);
        if (n % 8 == 0) {
            probe.change(nw_connection_state_failed, nil);
            assert(probe.closed);
            advance(5000);
            assert(!probe.closed);
        }
        denied = false;
    }
    probe.change(nw_connection_state_ready, nil);
    assert(probe.sent && live);
    probe.sent(nil);
    if (n % 9 == 0) {
        listener_status(nw_listener_state_failed, (id) @(kDNSServiceErr_Unknown));
        assert(!live);
        advance(5000);
        assert(live);
    }
    incoming();
    int identifier = n * 2 + 1;
    for (int k = 1; k <= 5; k++) {
        announce(identifier, k);
        assert(!resolver);
    }
    announce(n, 0);
    assert(active_queries == 1);
    validate(n % 14);
    show();
    if (n % 14 == 0 || n % 14 == 7 || n % 14 == 8) {
        advance(15000);
        assert(resolver);
        advance(3000);
        show();
        query_error = kDNSServiceErr_Unknown;
        advance(5000);
        query_error = 0;
        show();
    }
    nw_browse_result_t empty = nil;
    results((id) @"gone", empty, true);
    assert(!active_queries && !timer);
    if (n % 17 == 0) {
        for (int j = 0; j < 33; j++)
            announce(1000 + j, 0);
        assert(active_queries == 4 && !replay);
        advance(3000);
        assert(replay);
        advance(3000);
        assert(!replay);
    }
    if (n % 11 == 0) {
        for (int i = 0; i < 9; i++) {
            Channel *c = [Channel new];
            accepted((id)c);
            assert(c.closed == (i == 8));
        }
        advance(3000);
    }
    if (n % 13 == 0) {
        browser_status(nw_browser_state_failed, (id) @(kDNSServiceErr_NoAuth));
        assert(!live && !probe.closed);
    }
    nw_path_monitor_update_handler_t stale = path_changed;
    nw_listener_new_connection_handler_t late = accepted;
    dispatch_block_t expired = timer;
    mode = 3;
    path_changed((id) @"none");
    show();
    assert(!live && !active_queries && !timer);
    dm_lan_discovery_stop();
    dm_lan_discovery_stop();
    stale((id) @"late");
    if (late) {
        Channel *c = [Channel new];
        late((id)c);
        assert(c.closed);
    }
    if (expired)
        expired();
    assert(!path_changed && !timer && !active_queries);
    show();
    printf(" ads=%d sends=%d cancels=%d confirms=%d saved=%d", ads, sends, cancelled, confirms, saved);
}
int main(void) {
    @autoreleasepool {
        setenv("DM_CONTROL_NACP", "fixture", 1);
        static uint64_t control[0x4000 / 8];
        control[0x30b0 / 8 + 1] = UINT64_MAX;
        control[0x30b0 / 8 + 2] = control[0x30b0 / 8 + 4] = 0xfedcba9876543210ULL;
        FILE *f = fopen("fixture", "wb");
        assert(f && fwrite(control, 1, sizeof control, f) == sizeof control);
        fclose(f);
        for (round_id = 0; round_id < 256; round_id++)
            @autoreleasepool {
                session_trial();
            }
        assert(ads >= 256 && sends >= 256 && confirms && saved == 128);
    }
    return 0;
}
