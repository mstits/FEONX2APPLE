// Drive the public adapter and IOKit callbacks with the pinned test doubles.
// Linking excludes GameController and IOKit. No device is read or written.
#import "fakes.h"
#import "hle_haptics.h"

static IOHIDDeviceCallback add, remove_device;
static int held, available = 1, compare = 1, player, nactive;
static uint32_t seed = 0x76543210;
static uint32_t next(void) { return seed = seed * 1664525 + 1013904223; }
void dm_log(const char *format, ...) { (void)format; }
IOHIDManagerRef IOHIDManagerCreate(CFAllocatorRef allocator, IOOptionBits options) {
    assert(!allocator && options == kIOHIDManagerOptionIndependentDevices);
    return (__bridge_retained IOHIDManagerRef)[NSObject new];
}
void IOHIDManagerSetDeviceMatchingMultiple(IOHIDManagerRef m, CFArrayRef list) {
    NSArray *matches = (__bridge NSArray *)list;
    assert(m && matches.count == 7);
    for (NSDictionary *d in matches)
        printf("match %d %d %d %d %d\n", [d[@"VendorID"] intValue], [d[@"ProductID"] intValue],
            [d[@"DeviceUsagePage"] intValue], [d[@"DeviceUsage"] intValue], [d[@"GCSyntheticDevice"] isEqual:@NO]);
}
void IOHIDManagerRegisterDeviceMatchingCallback(IOHIDManagerRef m, IOHIDDeviceCallback cb, void *ctx) {
    assert(m && !ctx); add = cb;
}
void IOHIDManagerRegisterDeviceRemovalCallback(IOHIDManagerRef m, IOHIDDeviceCallback cb, void *ctx) {
    assert(m && !ctx); remove_device = cb;
}
void IOHIDManagerScheduleWithRunLoop(IOHIDManagerRef m, CFRunLoopRef r, CFStringRef mode) {
    assert(m && r == CFRunLoopGetMain() && mode == kCFRunLoopCommonModes);
}
kern_return_t IORegistryEntryGetChildIterator(io_registry_entry_t entry, const io_name_t plane, io_iterator_t *it) {
    assert(entry && !strcmp(plane, kIOServicePlane)); *it = 1; return 0;
}
io_object_t IOIteratorNext(io_iterator_t it) { assert(it == 1); return held ? 2 : 0; }
CFTypeRef IORegistryEntryCreateCFProperty(io_registry_entry_t e, CFStringRef key, CFAllocatorRef a, IOOptionBits options) {
    assert(e == 2 && CFEqual(key, CFSTR("IOUserClientCreator")) && !a && !options);
    return CFRetain(CFSTR("pid 123, steam_osx"));
}
kern_return_t IOObjectRelease(io_object_t o) { assert(o); return 0; }
#undef dispatch_after
#undef dispatch_time
static void async_job(dispatch_queue_t queue, dispatch_block_t block) {
    if (queue == dispatch_get_main_queue()) test_dispatch_after(timer_now, queue, block);
    else dispatch_async(queue, block);
}
void test_after_f(uint64_t when, dispatch_queue_t queue, void *ctx, dispatch_function_t f) {
    test_dispatch_after(when, queue, ^{ f(ctx); });
}
void test_async_f(dispatch_queue_t queue, void *ctx, dispatch_function_t f) {
    async_job(queue, ^{ f(ctx); });
}

#ifdef REFERENCE
#define LOG(...) dm_log(__VA_ARGS__)
#define dispatch_after test_dispatch_after
#define dispatch_time test_dispatch_time
#define dispatch_async async_job
#include "pad_hid_mac.h"
static void test_tick(void) { hidpad_rumble_tick(); }
static void test_drain(void) { dispatch_sync(g_hidpad_out, ^{}); }
static void test_exit(void) { hidpad_steam_exit(); hidpad_rumble_exit(); }
static int hidpad_twin_or_virtual(hid_pad *p) { return p->twin || p->virtual_hid; }
static const char *hidpad_name(hid_pad *p) { return p->name; }
static void hidpad_state(hid_pad *p, uint64_t *m, int32_t *s) {
    if (hidpad_full(p)) { *m = p->pro_m; memcpy(s, p->pro_s, sizeof p->pro_s); }
    else { *m = pad_hid_buttons(&p->st); pad_hid_sticks(&p->st, s); }
}
#else
typedef void hid_pad;
extern void hidpad_start(void), hidpad_retry(void), hidpad_twins_release(void);
extern void hidpad_twins_eval(TestGC *), hidpad_twins_take(TestGC *);
extern void hidpad_gc_connected(TestGC *), hidpad_gc_disconnected(TestGC *), hidpad_gc_event(TestGC *);
extern int hidpad_gc_unread(TestGC *);
extern int hidpad_full(hid_pad *), hidpad_rumbles(hid_pad *), hidpad_twin_or_virtual(hid_pad *);
extern const char *hidpad_name(hid_pad *);
extern void hidpad_state(hid_pad *, uint64_t *, int32_t *), hidpad_lights(hid_pad *, int);
extern void dm_hidpad_rumble(const dm_haptic_state *), hidpad_rumble_clear_all(void);
extern void test_tick(void), test_drain(void), test_exit(void);
#endif
static hid_pad *active[4];
int hidpad_available(IOHIDDeviceRef hid) { assert(hid); return available; }
int hidpad_can_compare(TestGC *c) { return c && compare; }
int hidpad_player(const hid_pad *p) { assert(p); return player; }
void hidpad_models_changed(void) {
    hidpad_twins_eval(nil); hidpad_twins_release(); hidpad_twins_take(nil);
}
void hidpad_attach(hid_pad *p) {
    assert(nactive < 4); active[nactive++] = p;
    printf("add %s %d %d\n", hidpad_name(p), hidpad_full(p), hidpad_twin_or_virtual(p));
}
void hidpad_detach(hid_pad *p) {
    int i = 0;
    while (i < nactive && active[i] != p) i++;
    assert(i < nactive); active[i] = active[--nactive];
    printf("drop %s\n", hidpad_name(p));
}
void hidpad_read(hid_pad *p) {
    uint64_t m; int32_t s[4];
    hidpad_state(p, &m, s);
    printf("read %llx %d %d %d %d %d %d\n", m, s[0], s[1], s[2], s[3], hidpad_full(p), hidpad_rumbles(p));
}
void hidpad_motion(hid_pad *p, const float a[3], const float r[3], uint64_t ns) {
    assert(p);
    printf("motion %llu %a %a %a %a %a %a\n", ns, a[0],a[1],a[2],r[0],r[1],r[2]);
}
static void advance(int ms) { advance_timers((uint64_t)ms * 1000000); test_drain(); }
static IOHIDDeviceRef ref(TestDev *d) { return (__bridge IOHIDDeviceRef)d; }
static void connect_pad(TestDev *d) {
    add(NULL, -1, NULL, ref(d)); add(NULL, 0, NULL, ref(d)); add(NULL, 0, NULL, ref(d));
    advance(0);
}
static void release_pad(TestDev *d) {
    remove_device(NULL, 0, NULL, ref(d));
    assert(!d.opened && !d.scheduled && !d.callback && !d.valueCallback);
}
static TestDev *device(int vid, int pid, int entry) {
    TestDev *d = [TestDev new];
    d.vid = vid; d.pid = pid; d.loc = next(); d.entry = entry;
    d.name = @"Test gamepad"; d.transport = @"USB";
    return d;
}
static void send_report(TestDev *d, uint8_t *r, int n) {
    assert(d.callback && d.buffer && d.scheduled);
    memcpy(d.buffer, r, n);
    d.callback(d.context, 0, ref(d), 0, r[0], d.buffer, n);
    advance(15);
}
static void value(TestDev *d, TestElem *e, long v) {
    assert(d.valueCallback && d.scheduled);
    TestValue *x = [TestValue new]; x.element = e; x.value = v;
    d.valueCallback(d.valueContext, 0, ref(d), (__bridge IOHIDValueRef)x);
}
static void dump(void) {
    test_drain();
    for (int i=0; i<nouts; i++) {
        printf("out %ld ",out_len[i]);
        for (int j=0; j<out_len[i]; j++) printf("%02x",out_bytes[i][j]);
        puts("");
    }
    for (int i=0; i<nfeats; i++) {
        printf("feature ");
        for (int j=0; j<64; j++) printf("%02x",feats[i][j]);
        puts("");
    }
    printf("opens %d gets %d\n",opens,ngets);
    for (int i=0; i<ngets; i++) printf("get %ld\n",feat_gets[i]);
    opens=nouts=nfeats=ngets=0;
}
static void buzz(void) {
    dm_haptic_state s = {player, 1, {{(next() % 100) / 100.f, 160, 0.4f, 320}, {0.6f, 180, 0, 320}}};
    dm_hidpad_rumble(&s); test_tick(); test_tick();
    memset(s.motor, 0, sizeof s.motor); dm_hidpad_rumble(&s);
    for (int j=0; j<5; j++) test_tick();
    hidpad_rumble_clear_all(); test_drain();
}
static void generic(int i) {
    static const int models[][2] = {{0x2dc8,0x301b},{0x45e,0x28e},{0xf0d,0xf0},{0xe6f,0x185},{0x20d6,0xa711}};
    TestDev *d=device(models[i%5][0],models[i%5][1],10);
    if (i%3==0) setenv("DM_HID_MAP","A=32,minus=1,B=0,LS=4,UNK=3,RS=33",1);
    else unsetenv("DM_HID_MAP");
    NSMutableArray *els=[NSMutableArray array];
    for (int j=0;j<8;j++) {
        if (j>=6 && i%5==1) break;
        TestElem *e=elem(0,1,j<6?1:2,j<6?0x30+j:0xc5-(j-6));
        if (i%2) { e.min=-1; e.max=0; e.reportSize=16; }
        else { e.min=-32768; e.max=32767; }
        [els addObject:e];
    }
    d.elements=els;
    available=i%7!=0; connect_pad(d);
    if (!available) { assert(!d.opened); available=1; hidpad_retry(); }
    TestDev *alias=device(d.vid,d.pid,10);
    connect_pad(alias);assert(!alias.opened);release_pad(alias);
    assert(nactive==1);
    for (TestElem *e in els) value(d,e,(int16_t)next());
    TestElem *button=elem(0,1,9,1+i%32);
    value(d,button,1); value(d,button,0);
    button.parent=elem(0,0,1,6); value(d,button,1);
    TestElem *hat=elem(0,1,1,0x39); hat.min=1; hat.max=8; value(d,hat,i%11);
    TestElem *back=elem(0,1,12,0x224); back.parent=elem(0,0,12,1); value(d,back,1);
    back.parent.parent=elem(0,0,1,5); value(d,back,1);
    release_pad(d);
}
static void nintendo(int i) {
    TestDev *d=device(0,0,12);
    d.elements=@[elem(0,0x3f,9,1),elem(0,0x21,1,0),elem(1,1,1,0),elem(0,0x30,1,0),elem(1,0x10,1,0)];
    connect_pad(d); assert(nactive==1);
    TestElem *x=elem(0,0x3f,1,0x30); x.max=65535;
    value(d,x,30000); value(d,x,(uint16_t)next());
    uint8_t r[49]={0x21}; r[13]=128; r[14]=2;
    if (i%8) {
        send_report(d,r,15); advance(480);
        hidpad_lights(active[0],(player+1)%8);
        for (int j=0;j<3;j++) {
            for (int k=1;k<49;k++) r[k]=next()>>16;
            r[0]=0x30; send_report(d,r,j?49:18);
        }
        buzz();
        if (i%2) { r[0]=0x3f; send_report(d,r,12); }
    } else advance(3200);
    release_pad(d); advance(4000);
}
static void steam(int i) {
    const int pids[]={PAD_STEAM_PID_RECEIVER,PAD_STEAM_PID_BLE,PAD_STEAM_PID_WIRED};
    TestDev *d=device(PAD_STEAM_VID,pids[i%3],13);
    held=i%13==0;
    connect_pad(d);
    if (held) { assert(!d.opened); held=0; return; }
    uint8_t r[64]={1,0,3,0,2};
    if (d.pid==PAD_STEAM_PID_RECEIVER && i%2) send_report(d,r,64);
    for (int j=0;j<4;j++) {
        for (int k=3;k<64;k++) r[k]=next()>>20;
        if (d.pid==PAD_STEAM_PID_BLE) {
            r[0]=3;r[1]=128;r[2]=0xf4;
            r[3]=3; send_report(d,r,20);
            r[1]=j==0?194:193;send_report(d,r,20);
        } else { r[2]=1;send_report(d,r,64); }
    }
    assert(nactive==1);
    if (d.pid==PAD_STEAM_PID_RECEIVER) {
        r[2]=3;r[4]=1;send_report(d,r,64);assert(!nactive);
        r[4]=2;send_report(d,r,64);
    }
    test_exit();release_pad(d);
}
static void dualshock(int i) {
    TestDev *d=device(0x54c,0x268,14);
    if (i%11==0) d.refuseGetReport=kIOReturnError;
    else if (i%13==0) d.transport=@"Bluetooth";
    connect_pad(d);
    if (d.opened) {
        uint8_t r[49]={1}; send_report(d,r,49);
        for (int j=0;j<5;j++) {
            for (int k=2;k<49;k++) r[k]=next()>>12;
            if (!j) r[18]=r[19]=0;
            send_report(d,r,49);send_report(d,r,49);
        }
        hidpad_lights(active[0],-1);
    }
    release_pad(d);
}
static void profiles(int i) {
    g_supports=YES;
    TestDev *d=device(0x45e,0x28e,15);
    d.virtualDevice=@YES;
    TestGC *c=[TestGC new];c.extendedGamepad=@1;c.vendorName=d.name;
    if (i%4) [g_gc addObject:c];
    connect_pad(d);
    if (i%4) {
        compare=i%4!=1;
        value(d,elem(0,1,9,2),1);
        if (i%4==2) hidpad_gc_event(c);
        advance(250);
        printf("virtual %d %d\n",hidpad_gc_unread(c),nactive);
        compare=1;
    } else {
        advance(2100);assert(nactive==1);
        [g_gc addObject:c];hidpad_gc_connected(c);assert(!nactive);
    }
    release_pad(d); hidpad_gc_disconnected(c); [g_gc removeAllObjects] ;
    TestDev *a=device(0x57e,0x2009,16), *b=device(0x57e,0x2009,17);
    b.transport=@"Bluetooth";
    c.productCategory=@"Switch Pro Controller";
    [g_gc addObject:c];
    connect_pad(a);connect_pad(b);
    uint8_t r[49]={0x30};
    send_report(a,r,49); send_report(b,r,49);
    advance(2600);
    send_report(a,r,49); send_report(b,r,49);
    // Drain queued vibration enable before the synchronous calibration reads.
    advance(375); advance(175);
    assert(nactive==2 && hidpad_gc_unread(c));
    for (int k=1;k<49;k++) r[k]=next()>>16;
    send_report(b,r,49);buzz();
    release_pad(a);release_pad(b);
    [g_gc removeAllObjects]; g_supports=NO; advance(4000);
}
int main(void) {
    @autoreleasepool {
        g_gc=[NSMutableArray array];g_supports=NO;
        hidpad_start();
        if (getenv("DM_HID_PADS")) { assert(!add && !remove_device);return 0; }
        assert(add&&remove_device);
        if (getenv("DM_STEAM_PAD")) {
            connect_pad(device(PAD_STEAM_VID,PAD_STEAM_PID_WIRED,1));
            connect_pad(device(0x54c,0x268,2));assert(!opens && !nactive);return 0;
        }
        g_supports=YES;
        TestDev *removed=device(0x2dc8,0x301b,3);
        connect_pad(removed);release_pad(removed);advance(2200);
        assert(!opens && !nactive);
        g_supports=NO;
        for (int i=0;i<256;i++) @autoreleasepool {
            printf("session %d\n",i); player=i%8;
            TestDev *bad=device(0xff,0xff,32);
            bad.synthetic=i%3==0;bad.refuse=i%2?kIOReturnNotPermitted:kIOReturnError;
            connect_pad(bad);release_pad(bad);
            generic(i);nintendo(i);steam(i);dualshock(i);profiles(i);
            assert(!nactive && !ntimers); dump();
        }
    }
    return 0;
}
