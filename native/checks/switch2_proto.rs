// SPDX-License-Identifier: MIT
//! Synthetic protocol differential against the pinned header. No devices.
#[path = "../input.rs"]
mod input;
#[path = "../switch2_proto.rs"]
pub mod protocol;
use protocol::*;
use std::{
    array,
    ffi::{CString, c_char},
    ptr,
};

unsafe extern "C" {
    fn reference_constants(values: *const u32, ids: *const u8, leds: *const u8);
    fn reference_command(out: *mut u8, cap: usize, d: *const u8, n: usize, vc: i32) -> usize;
    fn reference_payloads(d: *const u8, out: *mut u8);
    fn reference_info(
        d: *const u8,
        n: usize,
        vid: *mut u16,
        pid: *mut u16,
        serial: *mut u8,
        colors: *mut u8,
        cmd: u8,
    ) -> i32;
    fn reference_advert(d: *const u8, n: usize, host: *const u8) -> i32;
    fn reference_cal(d: *const u8, n: usize, un: usize, c: *mut Cal, zones: *mut f32) -> i32;
    fn reference_report(d: *const u8, n: usize, r: *mut Report, mouse: *mut i32) -> i32;
    fn reference_side(
        d: *const u8,
        n: usize,
        right: i32,
        clock: u32,
        scale: f32,
        out: *mut u8,
    ) -> i32;
    fn reference_pad(
        p: *const PadState,
        right: i32,
        flags: *mut i32,
        buttons: *mut u64,
        axes: *mut i32,
        map: *mut i8,
    );
    fn reference_gesture(buttons: u32, right: i32, paired: i32, now: u64) -> i32;
    fn reference_map(text: *const c_char, map: *mut i8) -> i32;
    fn reference_gyro_cal(data: *const u8, n: usize, out: *mut f32, pid: u16) -> i32;
    fn reference_motion(
        raw: *const i16,
        map: *const i8,
        need: i32,
        bias: *mut f32,
        out: *mut f32,
    ) -> i32;
    fn reference_clock(ms: u32, arrival: u64, info: *mut u32) -> u64;
    fn reference_add(player: i32, t: u64, values: *const f32, codes: *mut u16);
    fn reference_packet(
        p: *const PadState,
        which: i32,
        player: i32,
        now: u64,
        seq: u8,
        out: *mut u8,
    ) -> u32;

    fn s2_pad_input(p: *const PadState, buttons: *mut u64, axes: *mut i32) -> i32;
    fn s2_pad_home(p: *const PadState) -> i32;
    fn s2_pad_capture(p: *const PadState) -> i32;
    fn s2_pad_ab(p: *const PadState, a: *mut i32, b: *mut i32);
}

fn constants() {
    let constants = [
        S2_COMPANY_ID as u32,
        S2_VENDOR_ID as u32,
        S2_PID_JOYCON_R as u32,
        S2_PID_JOYCON_L as u32,
        S2_PID_PRO as u32,
        S2_CMD_MEMORY as u32,
        S2_CMD_INIT_07 as u32,
        S2_CMD_LEDS as u32,
        S2_CMD_FEATURE as u32,
        S2_CMD_PAIR as u32,
        S2_CMD_INIT_16 as u32,
        S2_SUB_MEMORY_READ as u32,
        S2_SUB_INIT as u32,
        S2_SUB_LEDS_SET as u32,
        S2_SUB_FEATURE_SET as u32,
        S2_SUB_FEATURE_ENABLE as u32,
        S2_SUB_PAIR_HOST as u32,
        S2_SUB_PAIR_KEY1 as u32,
        S2_SUB_PAIR_KEY2 as u32,
        S2_SUB_PAIR_DONE as u32,
        S2_FEATURES as u32,
        S2_FEATURE_MOUSE as u32,
        S2_ADDR_INFO,
        S2_ADDR_GYRO_CAL,
        S2_ADDR_STICK1,
        S2_ADDR_STICK2,
        S2_ADDR_USER_STICK1,
        S2_ADDR_USER_STICK2,
        S2_ADDR_SHIPMENT,
        S2_SHIPMENT_CHECK as u32,
        S2_STICK_BLOCK as u32,
        S2_REPLY_DATA as u32,
        S2_VC_PREFIX as u32,
    ];
    let ids = [
        S2_UUID_INPUT,
        S2_UUID_CMD_WR,
        S2_UUID_CMD_RSP,
        S2_UUID_VIB_JOYCON_R,
        S2_UUID_VIB_JOYCON_L,
        S2_UUID_VIB_PRO,
        S2_UUID_VC_JOYCON_R,
        S2_UUID_VC_JOYCON_L,
        S2_UUID_SIDE_JOYCON_R,
        S2_UUID_SIDE_JOYCON_L,
    ]
    .concat();
    assert_eq!((constants.len(), ids.len()), (33, 360));
    unsafe { reference_constants(constants.as_ptr(), ids.as_ptr(), LED_PATTERN.as_ptr()) }
}

struct Random(u32);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0.rotate_left(13)
    }
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        array::from_fn(|_| self.next() as u8)
    }
}

fn wire(i: usize, mut d: [u8; 288]) {
    let len = i % 261;
    for (vc, command) in [
        s2_command as fn(&mut [u8], u8, u8, &[u8]) -> usize,
        s2_command_vc,
    ]
    .into_iter()
    .enumerate()
    {
        let cap = match (i / 261) % 4 {
            0 => len + 7 + vc * 17,
            1 => len + 8 + vc * 17,
            2 => i % 28,
            _ => 280,
        };
        let mut actual = [0x5a; 288];
        let mut expected = actual;
        let written = command(&mut actual[..cap], d[0], d[1], &d[..len]);
        let n =
            unsafe { reference_command(expected.as_mut_ptr(), cap, d.as_ptr(), len, vc as i32) };
        assert_eq!((written, actual), (n, expected));
    }
    let host = d[5..11].try_into().unwrap();
    let mut payloads = [0; 39];
    unsafe { reference_payloads(d.as_ptr(), payloads.as_mut_ptr()) }
    assert_eq!(
        &payloads[..8],
        &s2_memory_payload(d[0], u32::from_le_bytes(d[1..5].try_into().unwrap()))
    );
    assert_eq!(&payloads[8..22], &s2_pair_host_payload(&host));
    assert_eq!(
        &payloads[22..],
        &s2_pair_key_payload(d[11..27].try_into().unwrap())
    );

    let n = i % 72;
    match (i / 72) % 7 {
        0 => d.fill(0xff),
        1 => d.fill(0),
        2 => {
            d.fill(0xff);
            d[..4].fill(0)
        }
        3 => {
            d[0] = 9;
            d[1] = 1
        }
        4 => {
            d[0] = 9;
            d[1] = 2
        }
        _ => {}
    }
    let mut serial = [0; 15];
    let mut colors = [0; 9];
    let (mut vid, mut pid) = (0, 0);
    let flags = unsafe {
        reference_info(
            d.as_ptr(),
            n,
            &mut vid,
            &mut pid,
            serial.as_mut_ptr(),
            colors.as_mut_ptr(),
            9,
        )
    };
    let data = &d[..n];
    assert_eq!(
        s2_info_parse(data),
        (flags & 1 != 0).then_some((vid, pid, serial))
    );
    assert_eq!(s2_info_colors(data), (flags & 2 != 0).then_some(colors));
    assert_eq!(s2_shipment_active(data), flags & 4 != 0);
    assert_eq!(s2_shipment_cleared(data), flags & 8 != 0);
    assert_eq!(s2_reply_is(data, 9), flags & 16 != 0);

    let pid = [S2_PID_PRO, S2_PID_JOYCON_L, S2_PID_JOYCON_R, 0xffff][i % 4];
    if !i.is_multiple_of(9) {
        d[3..5].copy_from_slice(&S2_VENDOR_ID.to_le_bytes())
    }
    d[5..7].copy_from_slice(&pid.to_le_bytes());
    match i % 3 {
        0 => d[10..16].fill(0),
        1 => d[10..16].copy_from_slice(&host),
        _ => {}
    }
    for h in [None, Some(&host)] {
        let expected =
            unsafe { reference_advert(d.as_ptr(), n, h.map_or(ptr::null(), |v| v.as_ptr())) };
        let actual =
            s2_advert_parse(&d[..n]).map_or(-1, |a| (i32::from(a.pid) << 8) | s2_advert_use(&a, h));
        assert_eq!(actual, expected);
    }
}

fn calibration(i: usize, mut d: [u8; 80]) -> Cal {
    let n = if i.is_multiple_of(4) { i % 53 } else { 49 };
    let un = if i.is_multiple_of(5) { i % 12 } else { 11 };
    if i & 1 != 0 {
        d[64..].fill(0xff)
    }
    if i.is_multiple_of(7) {
        d[40..49].fill(0)
    }
    if i.is_multiple_of(11) {
        d[40..49].fill(0xff)
    }
    if !i.is_multiple_of(3) {
        let dead = (i % 510) as u32;
        d[7..10].copy_from_slice(&(dead | (dead << 12)).to_le_bytes()[..3]);
    }
    let mut reference = Cal::default();
    let mut zones = [0.; 2];
    let source = unsafe { reference_cal(d.as_ptr(), n, un, &mut reference, zones.as_mut_ptr()) };
    let (c, origin) = s2_cal_from_flash(&d[..n], &d[64..64 + un]);
    assert_eq!((c, origin), (reference, source));
    assert_eq!([s2_cal_dead_own(&c), s2_cal_dead_share(&c)], zones);
    c
}

fn reports(i: usize, mut d: [u8; 96], sm: &mut [SideMotion; 2]) -> Report {
    let right = i & 1 != 0;
    let n = if i.is_multiple_of(3) {
        (i / 3) % 96
    } else {
        63
    };
    let length_offset = 14 + right as usize;
    if !i.is_multiple_of(5) {
        d[length_offset] = 30;
        let sample = ((i / 2 * 24) & 4095) as u16;
        d[length_offset + 1..length_offset + 3].copy_from_slice(&sample.to_le_bytes());
    }
    let gyro = if i.is_multiple_of(19) {
        0.
    } else {
        S2_GYRO_RAD
    };
    let mut common = [0; 63];
    let ok = unsafe {
        reference_side(
            d.as_ptr(),
            n,
            right.into(),
            i as u32,
            gyro,
            common.as_mut_ptr(),
        )
    };
    assert_eq!(
        s2_side_to_common(&d[..n], right, i as u32, gyro, &mut sm[right as usize]),
        (ok != 0).then_some(common),
        "side {i}"
    );
    if i.is_multiple_of(11) {
        d[16..24].fill(0)
    }
    let mut reference = Report::default();
    let mut mouse = [0; 3];
    let ok = unsafe { reference_report(d.as_ptr(), n, &mut reference, mouse.as_mut_ptr()) };
    let report = s2_report_parse(&d[..n]);
    assert_eq!(report, (ok != 0).then_some(reference));
    if let Some(r) = report {
        assert_eq!(
            [
                s2_mouse_delta(r.mouse_x, r.mouse_y),
                s2_mouse_on_surface(&r).into(),
                s2_mouse_present(&r).into()
            ],
            mouse
        );
    }
    reference
}

fn pad(i: usize, rng: &mut Random, report: Report) -> PadState {
    let mut device = |bit| {
        let mut r = report;
        r.buttons = if i.is_multiple_of(13) {
            1u32 << (i % 32)
        } else {
            rng.next()
        };
        Dev {
            have: ((i >> bit) & 1usize) as i32,
            r,
            cal: [calibration(i, rng.bytes()), calibration(i + 1, rng.bytes())],
            ..Dev::default()
        }
    };
    let p = PadState {
        pro: device(0usize),
        left: device(1),
        right: device(2),
    };
    for right in [false, true] {
        let mut flags = [0, 0, 0, (i % 3) as i32, (i % 5) as i32, 0];
        let mut buttons = [99; 2];
        let mut axes = [99; 6];
        let mut map = [0; 6];
        let mut test = (flags, buttons, axes, map);
        unsafe {
            reference_pad(
                &p,
                right.into(),
                flags.as_mut_ptr(),
                buttons.as_mut_ptr(),
                axes.as_mut_ptr(),
                map.as_mut_ptr(),
            );
            test.0[0] = s2_pad_input(&p, &mut test.1[0], test.2.as_mut_ptr());
            test.0[1] = s2_pad_home(&p);
            test.0[2] = s2_pad_capture(&p);
            s2_pad_ab(&p, &mut test.0[3], &mut test.0[4]);
        }
        let d = if right { &p.right } else { &p.left };
        test.1[1] = s2_joy_buttons(d.r.buttons, right);
        test.2[4..].copy_from_slice(&s2_joy_stick(d, right));
        if let Some(dev) = s2_pad_motion_dev(&p, right) {
            test.0[5] = if ptr::eq(dev, &p.pro) {
                1
            } else if ptr::eq(dev, &p.left) {
                2
            } else {
                3
            };
            test.3 = s2_pad_map(&p, dev);
        }
        assert_eq!(test, (flags, buttons, axes, map), "pad {i}");
    }
    p
}

fn motion(i: usize, rng: &mut Random, rest: &mut Rest, hold: &mut Hold) {
    let paired = (i / 8).is_multiple_of(2);
    let right = i / 16 % 2 == 1;
    let buttons = if i % 8 > 5 {
        rng.next()
    } else if paired {
        0x300030
    } else {
        0x400040
    };
    let now = i as u64 * 1_000_000_000;
    let expected = unsafe { reference_gesture(buttons, right.into(), paired.into(), now) };
    let gesture = s2_gesture(buttons, right, paired);
    assert_eq!(
        gesture | (i32::from(s2_hold_update(hold, gesture, now)) << 4),
        expected
    );
    let text = match i % 6 {
        0 => "1,2,3,4,5,6 ".to_string(),
        1 => "+1, 2,-3,4,\t5,6".to_string(),
        2 => "1,2,3,4,5,6,".to_string(),
        _ => format!("{},-2,-3,4,5,6", i as i32 % 19 - 9),
    };
    let mut map = [0i8; 6];
    let ok = unsafe {
        reference_map(
            CString::new(text.as_str()).unwrap().as_ptr(),
            map.as_mut_ptr(),
        )
    };
    assert_eq!(s2_map_parse(&text), (ok != 0).then_some(map));
    if ok == 0 {
        map = MAP_PAIR
    }
    if i.is_multiple_of(7) {
        map = map.map(|_| (rng.next() % 17) as i8 - 8)
    }
    let mut d: [u8; 16] = rng.bytes();
    if !i.is_multiple_of(3) {
        for b in d.chunks_exact_mut(4) {
            b.copy_from_slice(&((rng.next() % 201) as f32 * 0.0008 - 0.08).to_le_bytes())
        }
    }
    let pid = if i.is_multiple_of(2) {
        S2_PID_JOYCON_R
    } else {
        S2_PID_JOYCON_L
    };
    let n = if i.is_multiple_of(7) { i % 17 } else { 16 };
    let mut gyro = [0.; 3];
    let flags = unsafe { reference_gyro_cal(d.as_ptr(), n, gyro.as_mut_ptr(), pid) };
    assert_eq!(s2_gyro_cal_parse(&d[..n]), (flags & 1 != 0).then_some(gyro));
    assert_eq!(s2_gyro_cal_usable(pid), flags & 2 != 0);
    let raw = array::from_fn(|_| {
        if i % 72 >= 67 {
            rng.next() as i16
        } else {
            (rng.next() % 55) as i16 - 26
        }
    });
    let mut bias = [0.; 3];
    let mut result = [0.; 6];
    rest.need = [0, 1, 10, 33, 66][i / 72 % 5];
    let have = unsafe {
        reference_motion(
            raw.as_ptr(),
            map.as_ptr(),
            rest.need,
            bias.as_mut_ptr(),
            result.as_mut_ptr(),
        )
    };
    s2_rest_update(rest, &raw);
    assert_eq!((rest.have, rest.bias), (have, bias));
    let (a, g) = s2_motion(
        &raw,
        &map,
        (rest.have != 0).then_some(&rest.bias),
        S2_GYRO_RAD,
    );
    assert_eq!((&a[..], &g[..]), result.split_at(3));
}

fn vibration(
    i: usize,
    rng: &mut Random,
    p: &PadState,
    logs: &mut [RumbleLog; 2],
    cursor: &mut RumbleCursor,
) {
    let player = (i / 111) % 2;
    let now = (i as u64 + 1) * 15_000_000;
    let count = if i % 91 == 1 { 72 } else { i % 7 };
    for k in 0..count {
        let t = now - 15_000_000 + 14_000_000 * k as u64 / count as u64;
        let values: [f32; 8] = array::from_fn(|j| match rng.next() % 41 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            _ if j % 2 == 0 => (rng.next() % 1700) as f32 / 1000. - 0.2,
            _ => (rng.next() % 200_000) as f32 / 10. - 10.,
        });
        let mut codes = [0; 8];
        unsafe { reference_add(player as i32, t, values.as_ptr(), codes.as_mut_ptr()) }
        let samples = array::from_fn(|m| {
            let j = 4 * m;
            let h = s2_haptic_from(values[j], values[j + 1], values[j + 2], values[j + 3]);
            assert_eq!([h.lf_hz, h.lf_amp, h.hf_hz, h.hf_amp], codes[j..j + 4]);
            h
        });
        s2_rumble_log_add(&mut logs[player], t, samples);
    }
    let seq = i as u8;
    let now = if i.is_multiple_of(59) {
        now + 80_000_000
    } else {
        now
    };
    let mut packet = [0; 33];
    let expected = unsafe {
        reference_packet(
            p,
            (i % 3) as i32,
            player as i32,
            now,
            seq,
            packet.as_mut_ptr(),
        )
    };
    let d = [&p.pro, &p.left, &p.right][i % 3];
    let motors = s2_rumble_motors(p, d);
    s2_rumble_resync(cursor, now, 5_000_000);
    let mut a = [Haptic::default(); 3];
    let mut b = a;
    let mut on = false;
    for j in 0..3 {
        s2_rumble_slot(&logs[player], cursor, motors);
        (a[j], b[j]) = s2_rumble_pick(p, d, cursor.now);
        s2_rumble_limit(&mut a[j]);
        s2_rumble_limit(&mut b[j]);
        on |= s2_haptic_on(&a[j]) || s2_haptic_on(&b[j]);
    }
    assert_eq!(motors | (u32::from(on) << 2), expected);
    assert_eq!(s2_rumble_packet3(&a, &b, seq), packet);
}
fn main() {
    constants();
    let mut rng = Random(0x1723829);
    let mut sm = [SideMotion::default(); 2];
    let mut clock = Clock::default();
    let mut rest = Rest::default();
    let mut hold = Hold::default();
    let mut logs = [RumbleLog::default(); 2];
    let mut cursor = RumbleCursor::default();
    let mut ms = u32::MAX - 120;
    let mut arrival = 1_000_000_000u64;
    for i in 0..4096 {
        wire(i, rng.bytes());
        let report = reports(i, rng.bytes(), &mut sm);
        let p = pad(i, &mut rng, report);
        motion(i, &mut rng, &mut rest, &mut hold);
        vibration(i, &mut rng, &p, &mut logs, &mut cursor);
        let step = match rng.next() % 64 {
            0 => 1001,
            1 => u32::MAX,
            2 => 0,
            3 => 4,
            4 => 5,
            5..=8 => 90,
            _ => {
                if i % 112 < 56 {
                    15
                } else {
                    30
                }
            }
        };
        ms = ms.wrapping_add(step);
        arrival += u64::from(rng.next() % 46000) * 1000;
        let mut info = [0; 4];
        let t = unsafe { reference_clock(ms, arrival, info.as_mut_ptr()) };
        let (time, lost) = s2_clock_sample(&mut clock, ms, arrival);
        assert_eq!(
            (
                time,
                [
                    lost,
                    s2_clock_interval(&clock),
                    s2_clock_reports(&clock, 1000),
                    s2_clock_reports(&clock, 1)
                ]
            ),
            (t, info)
        );
    }
    println!("4096 synthetic Switch 2 controller rounds passed");
}
