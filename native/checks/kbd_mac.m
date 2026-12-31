// The upstream test owns the synthetic devices, slots and prompt. Expose its
// mocks under the SDK entry points so the Rust callbacks see the same data.
#include <stdarg.h>
#include <stdio.h>
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
}

#define main upstream_checks
#include "tests/t_kbd_hid_mac.m"
#undef main

static int fail_create;
IOHIDAccessType IOHIDCheckAccess(IOHIDRequestType t) {
    assert(t == kIOHIDRequestTypeListenEvent);
    return test_check_access(t);
}
bool IOHIDRequestAccess(IOHIDRequestType t) {
    assert(t == kIOHIDRequestTypeListenEvent);
    return test_request_access(t);
}
IOHIDManagerRef IOHIDManagerCreate(CFAllocatorRef alloc, IOOptionBits opts) {
    assert(opts == kIOHIDManagerOptionIndependentDevices);
    return fail_create ? NULL : test_mgr_create(alloc, opts);
}
void IOHIDManagerSetDeviceMatching(IOHIDManagerRef manager, CFDictionaryRef matching) {
    NSDictionary *match = (__bridge NSDictionary *)matching;
    assert(match.count == 2);
    assert([match[@kIOHIDDeviceUsagePageKey] intValue] == kHIDPage_GenericDesktop);
    assert([match[@kIOHIDDeviceUsageKey] intValue] == kHIDUsage_GD_Keyboard);
    test_mgr_set_match(manager, matching);
}
void IOHIDManagerRegisterDeviceMatchingCallback(IOHIDManagerRef m, IOHIDDeviceCallback cb, void *ctx) {
    test_mgr_reg_match(m, cb, ctx);
}
void IOHIDManagerRegisterDeviceRemovalCallback(IOHIDManagerRef m, IOHIDDeviceCallback cb, void *ctx) {
    test_mgr_reg_remove(m, cb, ctx);
}
static void check_loop(CFRunLoopRef run, CFStringRef mode) {
    assert(run == CFRunLoopGetMain() && mode == kCFRunLoopCommonModes);
}
void IOHIDManagerScheduleWithRunLoop(IOHIDManagerRef m, CFRunLoopRef run, CFStringRef mode) {
    check_loop(run, mode);
    test_mgr_schedule(m, run, mode);
}
CFTypeRef IOHIDDeviceGetProperty(IOHIDDeviceRef d, CFStringRef key) {
    return test_dev_prop(d, key);
}
CFArrayRef IOHIDDeviceCopyMatchingElements(IOHIDDeviceRef d, CFDictionaryRef dict, IOOptionBits o) {
    assert(!dict && !o);
    return test_dev_copy_elems(d, dict, o);
}
IOReturn IOHIDDeviceOpen(IOHIDDeviceRef d, IOOptionBits o) {
    assert(!o);
    return test_dev_open(d, o);
}
IOReturn IOHIDDeviceClose(IOHIDDeviceRef d, IOOptionBits o) {
    assert(!o);
    return test_dev_close(d, o);
}
void IOHIDDeviceRegisterInputValueCallback(IOHIDDeviceRef d, IOHIDValueCallback cb, void *ctx) {
    assert(!!cb == !!ctx);
    test_dev_reg_val(d, cb, ctx);
}
void IOHIDDeviceScheduleWithRunLoop(IOHIDDeviceRef d, CFRunLoopRef run, CFStringRef mode) {
    check_loop(run, mode);
    test_dev_sched(d, run, mode);
}
void IOHIDDeviceUnscheduleFromRunLoop(IOHIDDeviceRef d, CFRunLoopRef run, CFStringRef mode) {
    check_loop(run, mode);
    test_dev_unsched(d, run, mode);
}
IOHIDElementRef IOHIDValueGetElement(IOHIDValueRef v) { return test_val_el(v); }
CFIndex IOHIDValueGetIntegerValue(IOHIDValueRef v) { return test_val_int(v); }
IOHIDElementType IOHIDElementGetType(IOHIDElementRef e) { return test_el_type(e); }
uint32_t IOHIDElementGetUsagePage(IOHIDElementRef e) { return test_el_page(e); }
uint32_t IOHIDElementGetUsage(IOHIDElementRef e) { return test_el_usage(e); }

static void connect_device(TestKbdDev *d, IOReturn status) {
    g_test_match_cb(g_test_match_ctx, status, NULL, (__bridge IOHIDDeviceRef)d);
}
static void disconnect_device(TestKbdDev *d) {
    g_test_remove_cb(g_test_remove_ctx, kIOReturnSuccess, NULL, (__bridge IOHIDDeviceRef)d);
    assert(d.opened == 0 && d.scheduled == 0 && !d.valueCallback && !d.valueContext);
}

static void inspect_filter(unsigned round) {
    TestKbdDev *d = [TestKbdDev new];
    d.name = @"filter";
    d.maxInputReportSize = @8;
    switch (round % 12) {
        case 0: d.virtualDevice = @2; break;
        case 1: d.virtualDevice = @(-1); break;
        case 2: d.transport = @"Virtual"; break;
        case 3: d.elements = @[]; break;
        case 4: d.elements = @[kbd_elem(nil, kIOHIDElementTypeOutput, 7, 4)]; break;
        case 5: d.elements = @[kbd_elem(nil, kIOHIDElementTypeInput_Button, 1, 4)]; break;
        case 6: d.maxInputReportSize = @(-1); break;
        case 7: d.maxInputReportSize = nil; break;
        case 8: d.virtualDevice = @0; break;
        case 9: d.virtualDevice = @NO; break;
        case 10: d.virtualDevice = @"true"; break;
        case 11: d.refuse = kIOReturnExclusiveAccess; break;
    }
    connect_device(d, kIOReturnError);
    assert(!d.openCalls);
    connect_device(d, kIOReturnSuccess);
    assert(d.openCalls == (round % 12 >= 8));
    assert(d.opened == (round % 12 >= 8 && round % 12 != 11));
    disconnect_device(d);
    disconnect_device(d);
}

static void trace(void) {
    int a = 2, b = 4;
    kbd_hid_ab(&a, &b);
    printf("%u %d %d %d %d %d %d %d", pad_slot_mask(&g_tslots), kbd_hid_waiting(),
           a, b, g_tact, g_tcp.phase, g_tcp.ok, g_tcp.joined);
    for (int p = 0; p < DM_PLAYERS; p++) {
        if (!g_tpub_count[p] && !g_tslots.owner[p]) continue;
        printf(" %d/%s/%d/%llx/%d/%d/%d/%d", p, g_tslots.last[p], g_tpub_count[p],
               (unsigned long long)g_tbtn[p], g_tax[p][0], g_tax[p][1], g_tax[p][2], g_tax[p][3]);
    }
    putchar('\n');
}

static void session(unsigned round) {
    static const uint8_t usages[] = {
        0xe1, 0xe3, 0xe5, 0xe7, 0xe0, 0xe2, 0xe4, 0xe6, 0x28, 0x29,
        0x4f, 0x50, 0x51, 0x52, 0x0d, 0x0e, 0x04, 0x07, 0x16, 0x1a,
        0x14, 0x2c, 0x2f, 0x30, 0x31, 0x32, 0x39, 0x64, 0x67, 0xff,
    };
    const unsigned count = 2 + round % 9;
    TestKbdDev *keyboards[10];
    key_map_default(&g_tkeys);
    if (round & 1) assert(!key_map_parse(&g_tkeys, "ZL=56,ZR=61,SL=59,SR=60,RUp=42"));
    if (round & 2) assert(!key_map_parse(&g_tkeys, "A=40,B=38,LUp=124,Shake=81,Plus=10"));
    memset(g_tpub_count, 0, sizeof g_tpub_count);
    pad_slots_reset(&g_tslots);
    g_tcp = (ctrl_prompt){0};
    inspect_filter(round);
    for (unsigned i = 0; i < count; i++) {
        TestKbdDev *d = keyboards[i] = [TestKbdDev new];
        switch ((i + round) % 5) {
            case 0: d.name = @""; break;
            case 1: d.name = [@"x" stringByPaddingToLength:64 withString:@"x" startingAtIndex:0]; break;
            case 2: d.name = nil; break;
            default: d.name = [NSString stringWithFormat:@"Clavier é %u", i]; break;
        }
        if ((round + i) & 1) d.maxInputReportSize = @(1 + i);
        else d.elements = @[kbd_elem(nil, kIOHIDElementTypeCollection, 7, 1),
                            kbd_elem(nil, 1 + ((round / 2 + i) % 4), 7, 4)];
        connect_device(d, kIOReturnSuccess);
        connect_device(d, kIOReturnSuccess);
        assert(d.openCalls == 1 && d.opened == 1 && d.scheduled == 1);
        TestKbdVal *v = [TestKbdVal new];
        v.value = 1;
        d.valueCallback(d.valueContext, 0, NULL, (__bridge IOHIDValueRef)v);
        v.element = kbd_elem(d, kIOHIDElementTypeInput_Button, 1, 0x0d);
        d.valueCallback(d.valueContext, 0, NULL, (__bridge IOHIDValueRef)v);
        d.valueCallback(NULL, 0, NULL, (__bridge IOHIDValueRef)v);
    }
    assert(kbd_hid_waiting() == (int)count);
    for (unsigned i = 0; i < count; i++) {
        if (i <= round % 11) send_key(keyboards[i], 0x14, 1);
        trace();
    }
    uint32_t r = round + 1;
    for (unsigned i = 0; i < 96; i++) {
        r = 1664525u * r + 1013904223u;
        TestKbdDev *d = keyboards[(r >> 8) % count];
        uint32_t usage = usages[(r >> 16) % sizeof usages];
        switch (i) {
            case 2: send_key(d, 0xe7, 1); send_key(d, 0xe3, 1); send_key(d, 0xe7, 0); break;
            case 3: kbd_hid_release_keys(0); pad_slots_reset(&g_tslots); break;
            case 8: kbd_hid_release(); break;
            case 15: case 60: {
                int a = 0, b = 0;
                kbd_hid_ab(&a, &b);
                cp_open(&g_tcp, 1 + round % 4, 6, t_reported(), a, b);
                break;
            }
            case 22: send_key(d, 0x28, 1); break;
            case 25: case 71: send_key(d, 0x29, 1); break;
            case 33: kbd_hid_reread(); break;
            case 41: key_map_default(&g_tkeys); break;
            case 46: disconnect_device(d); connect_device(d, 0); break;
            case 50: g_tcan = 0; break;
            case 54: g_tcan = 1; break;
            case 74: send_key(d, 0xe5, 1); send_key(d, 0x50, 1); break;
            case 78: kbd_hid_release_keys(1); break;
            default:
                send_key(d, usage, r >> 31);
                if (r & 1) send_key(d, usage, r >> 31);
                if (r & 2) send_key(d, usage, 0);
        }
        trace();
    }
    for (unsigned i = count; i > 0; i--) {
        disconnect_device(keyboards[i - 1]);
        trace();
    }
    assert(pad_slot_mask(&g_tslots) == 0 && kbd_hid_waiting() == 0);
}

int main(void) {
    @autoreleasepool {
        const kbd_hid_front callbacks = {
            t_slot_of, t_join, t_leave, t_can_input, t_prompt_phase, t_prompt_poll,
            t_prompt_key, t_activity, t_publish, &g_tkeys,
        };
        fail_create = 1;
        assert(!kbd_hid_start(&callbacks) && !kbd_hid_active());
        fail_create = 0;
        assert(!upstream_checks());
        assert(kbd_hid_start(&callbacks) && g_test_mgr_scheduled == 1);
        assert(kbd_hid_usage_to_keycode(UINT32_MAX) == -1);
        for (unsigned i = 0; i < 256; i++) {
            @autoreleasepool { session(i); }
        }
    }
    return 0;
}
