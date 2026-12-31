// SPDX-License-Identifier: MIT
// Reference functions for synthetic records only. No CoreBluetooth linkage.
#include "switch2_proto.h"
#include <assert.h>

_Static_assert(sizeof(s2_report) == 40 && sizeof(s2_cal) == 32 &&
               sizeof(s2_dev) == 128 && sizeof(s2_pad_state) == 384, "pad ABI");

void reference_constants(const uint32_t *values, const uint8_t *uuids, const uint8_t *leds) {
    const uint32_t v[] = {
        S2_COMPANY_ID, S2_VENDOR_ID, S2_PID_JOYCON_R, S2_PID_JOYCON_L, S2_PID_PRO,
        S2_CMD_MEMORY, S2_CMD_INIT_07, S2_CMD_LEDS, S2_CMD_FEATURE, S2_CMD_PAIR, S2_CMD_INIT_16,
        S2_SUB_MEMORY_READ, S2_SUB_INIT, S2_SUB_LEDS_SET, S2_SUB_FEATURE_SET, S2_SUB_FEATURE_ENABLE,
        S2_SUB_PAIR_HOST, S2_SUB_PAIR_KEY1, S2_SUB_PAIR_KEY2, S2_SUB_PAIR_DONE, S2_FEATURES,
        S2_FEATURE_MOUSE, S2_ADDR_INFO, S2_ADDR_GYRO_CAL, S2_ADDR_STICK1, S2_ADDR_STICK2,
        S2_ADDR_USER_STICK1, S2_ADDR_USER_STICK2, S2_ADDR_SHIPMENT, S2_SHIPMENT_CHECK,
        S2_STICK_BLOCK, S2_REPLY_DATA, S2_VC_PREFIX
    };
    const char ids[] = S2_UUID_INPUT S2_UUID_CMD_WR S2_UUID_CMD_RSP S2_UUID_VIB_JOYCON_R
        S2_UUID_VIB_JOYCON_L S2_UUID_VIB_PRO S2_UUID_VC_JOYCON_R S2_UUID_VC_JOYCON_L
        S2_UUID_SIDE_JOYCON_R S2_UUID_SIDE_JOYCON_L;
    assert(!memcmp(v, values, sizeof v));
    assert(!memcmp(ids, uuids, sizeof ids - 1));
    assert(!memcmp(leds, s2_led_pattern, sizeof s2_led_pattern));
}
size_t reference_command(uint8_t *out, size_t cap, const uint8_t *d, size_t n, int vc) {
    return vc ? s2_command_vc(out, cap, d[0], d[1], d, n)
              : s2_command(out, cap, d[0], d[1], d, n);
}
void reference_payloads(const uint8_t *d, uint8_t *out) {
    s2_memory_payload(out, d[0], s2_u32(d+1));
    s2_pair_host_payload(out+8, d+5);
    s2_pair_key_payload(out+22, d+11);
}
int reference_info(const uint8_t *d, size_t n, uint16_t *vid, uint16_t *pid,
                   char *serial, uint8_t *colors, uint8_t cmd) {
    return s2_info_parse(d, n, vid, pid, serial) | s2_info_colors(d, n, colors)<<1 |
           s2_shipment_active(d, n)<<2 | s2_shipment_cleared(d, n)<<3 | s2_reply_is(d, n, cmd)<<4;
}
int reference_advert(const uint8_t *d, size_t n, const uint8_t *host) {
    s2_advert a;
    return s2_advert_parse(d, n, &a) ? (a.pid<<8) | s2_advert_use(&a, host) : -1;
}
int reference_cal(const uint8_t *d, size_t n, size_t un, s2_cal *cal, float *zones) {
    int source = s2_cal_from_flash(d, n, d+64, un, cal);
    zones[0] = s2_cal_dead_own(cal);
    zones[1] = s2_cal_dead_share(cal);
    return source;
}
int reference_report(const uint8_t *d, size_t n, s2_report *r, int32_t *mouse) {
    if (!s2_report_parse(d,n,r)) return 0;
    mouse[0] = s2_mouse_delta(r->mouse_x, r->mouse_y);
    mouse[1] = s2_mouse_on_surface(r);
    mouse[2] = s2_mouse_present(r);
    return 1;
}
int reference_side(const uint8_t *d, size_t n, int right, unsigned clock, float scale, uint8_t *out) {
    static s2_side_motion sm[2];
    return s2_side_to_common(d, n, right, clock, scale, &sm[right], out);
}
void reference_pad(const s2_pad_state *p, int right, int *flags, uint64_t *buttons, int32_t *axes, int8_t *map) {
    flags[0] = s2_pad_input(p, buttons, axes);
    flags[1] = s2_pad_home(p);
    flags[2] = s2_pad_capture(p);
    s2_pad_ab(p, flags+3, flags+4);
    const s2_dev *d = right ? &p->right : &p->left;
    buttons[1] = s2_joy_buttons(d->r.buttons, right);
    s2_joy_stick(d, right, axes+4);
    const s2_dev *m = s2_pad_motion_dev(p, right);
    flags[5] = !m ? 0 : m == &p->pro ? 1 : m == &p->left ? 2 : 3;
    if (m) memcpy(map, s2_pad_map(p, m), 6);
}
int reference_gesture(uint32_t buttons, int right, int paired, uint64_t now) {
    static s2_hold hold;
    int kind = s2_gesture(buttons, right, paired);
    return kind | (s2_hold_update(&hold, kind, now) << 4);
}
int reference_map(const char *text, int8_t *map) { return s2_map_parse(text, map); }
int reference_gyro_cal(const uint8_t *data, size_t n, float *out, uint16_t pid) {
    return s2_gyro_cal_parse(data,n,out) | s2_gyro_cal_usable(pid)<<1;
}
int reference_motion(const int16_t *raw, const int8_t *map, int need, float *bias, float *out) {
    static s2_rest rest;
    rest.need = need;
    s2_rest_update(&rest, raw);
    memcpy(bias, rest.bias, sizeof rest.bias);
    s2_motion(raw,map,rest.have ? rest.bias : NULL,S2_GYRO_RAD,out,out+3);
    return rest.have;
}
uint64_t reference_clock(uint32_t ms, uint64_t arrival, unsigned *info) {
    static s2_clock clock;
    uint64_t t = s2_clock_sample(&clock,ms,arrival,info);
    info[1] = s2_clock_interval(&clock);
    info[2] = s2_clock_reports(&clock,1000);
    info[3] = s2_clock_reports(&clock,1);
    return t;
}
static void limit(s2_haptic *sample) {
    float lo = sample->lf_amp/1023.f, hi = sample->hf_amp/1023.f;
    s2_rumble_cap(&lo,&hi);
    sample->lf_amp = s2_amp_code(lo);
    sample->hf_amp = s2_amp_code(hi);
}
static s2_rumble_log logs[2];
void reference_add(int player, uint64_t t, const float *values, uint16_t *codes) {
    s2_haptic h[2];
    for (int i=0; i<2; ++i, values+=4) {
        h[i] = s2_haptic_from(values[0],values[1],values[2],values[3]);
    }
    s2_rumble_log_add(&logs[player],t,h);
    memcpy(codes,h,sizeof h);
}
unsigned reference_packet(const s2_pad_state *p, int which, int player, uint64_t now, uint8_t seq, uint8_t *out) {
    static s2_rumble_cursor cursor;
    const s2_dev *d = which == 0 ? &p->pro : which == 1 ? &p->left : &p->right;
    unsigned motors = s2_rumble_motors(p,d), on = 0;
    s2_rumble_resync(&cursor,now,5000000);
    s2_haptic a[3],b[3];
    for (int i=0; i<3; ++i) {
        s2_rumble_slot(&logs[player],&cursor,motors);
        s2_rumble_pick(p,d,cursor.now,a+i,b+i);
        limit(a+i); limit(b+i);
        on |= s2_haptic_on(a+i) || s2_haptic_on(b+i);
    }
    assert(s2_rumble_packet3(out,a,b,seq) == 33);
    return motors | on<<2;
}
