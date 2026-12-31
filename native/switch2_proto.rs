// SPDX-License-Identifier: MIT
//! Switch 2 BLE protocol, ported from nxnative's dm/host/switch2_proto.h.
//! The controller research credited there includes Peter Sharma, ndeadly,
//! trevlars, Nadeflore and novakpetya. This module does no Bluetooth I/O.
//! Pad state, front-end callbacks and deadzone preferences use the host ABI.

use std::{
    array, ptr,
    sync::atomic::{AtomicI8, Ordering},
};

pub const S2_COMPANY_ID: u16 = 0x0553;
pub const S2_VENDOR_ID: u16 = 0x057e;
pub const S2_PID_JOYCON_R: u16 = 0x2066;
pub const S2_PID_JOYCON_L: u16 = 0x2067;
pub const S2_PID_PRO: u16 = 0x2069;

pub const S2_UUID_INPUT: &str = "AB7DE9BE-89FE-49AD-828F-118F09DF7FD2";
pub const S2_UUID_CMD_WR: &str = "649D4AC9-8EB7-4E6C-AF44-1EA54FE5F005";
pub const S2_UUID_CMD_RSP: &str = "C765A961-D9D8-4D36-A20A-5315B111836A";
pub const S2_UUID_VIB_JOYCON_R: &str = "FA19B0FB-CD1F-46A7-84A1-BBB09E00C149";
pub const S2_UUID_VIB_JOYCON_L: &str = "289326CB-A471-485D-A8F4-240C14F18241";
pub const S2_UUID_VIB_PRO: &str = "CC483F51-9258-427D-A939-630C31F72B05";
pub const S2_UUID_VC_JOYCON_R: &str = "65A724B3-F1E7-4A61-8078-A342376B27FF";
pub const S2_UUID_VC_JOYCON_L: &str = "CE49A830-DCED-48AE-931E-C8CF88AADBEA";
pub const S2_UUID_SIDE_JOYCON_R: &str = "D5A9E01E-2FFC-4CCA-B20C-8B67142BF442";
pub const S2_UUID_SIDE_JOYCON_L: &str = "CC1BBBB5-7354-4D32-A716-A81CB241A32A";

pub const S2_CMD_MEMORY: u8 = 0x02;
pub const S2_CMD_INIT_07: u8 = 0x07;
pub const S2_CMD_LEDS: u8 = 0x09;
pub const S2_CMD_FEATURE: u8 = 0x0c;
pub const S2_CMD_PAIR: u8 = 0x15;
pub const S2_CMD_INIT_16: u8 = 0x16;
pub const S2_SUB_MEMORY_READ: u8 = 4;
pub const S2_SUB_INIT: u8 = 1;
pub const S2_SUB_LEDS_SET: u8 = 7;
pub const S2_SUB_FEATURE_SET: u8 = 2;
pub const S2_SUB_FEATURE_ENABLE: u8 = 4;
pub const S2_SUB_PAIR_HOST: u8 = 1;
pub const S2_SUB_PAIR_KEY1: u8 = 4;
pub const S2_SUB_PAIR_KEY2: u8 = 2;
pub const S2_SUB_PAIR_DONE: u8 = 3;
pub const S2_FEATURES: u8 = 0xa7;
pub const S2_FEATURE_MOUSE: u8 = 0x10;
pub const S2_ADDR_INFO: u32 = 0x13000;
pub const S2_ADDR_GYRO_CAL: u32 = 0x13040;
pub const S2_ADDR_STICK1: u32 = 0x13080;
pub const S2_ADDR_STICK2: u32 = 0x130c0;
pub const S2_ADDR_USER_STICK1: u32 = 0x1fc042;
pub const S2_ADDR_USER_STICK2: u32 = 0x1fc062;
pub const S2_ADDR_SHIPMENT: u32 = 0x1fd000;
pub const S2_SHIPMENT_CHECK: u8 = 64;
const STICK_PARAMS: usize = 0x28;
pub const S2_STICK_BLOCK: u8 = STICK_PARAMS as u8 + 9;
pub const S2_REPLY_DATA: usize = 16;
pub const S2_VC_PREFIX: usize = 17;
pub const LED_PATTERN: [u8; 8] = [1, 3, 7, 15, 9, 5, 13, 6];

pub fn s2_u16(d: &[u8]) -> u16 {
    u16::from_le_bytes([d[0], d[1]])
}

pub fn s2_command(out: &mut [u8], cmd: u8, sub: u8, payload: &[u8]) -> usize {
    let Ok(len) = u8::try_from(payload.len()) else {
        return 0;
    };
    let Some(frame) = out.get_mut(..8 + payload.len()) else {
        return 0;
    };
    frame[..8].copy_from_slice(&[cmd, 0x91, 1, sub, 0, len, 0, 0]);
    frame[8..].copy_from_slice(payload);
    frame.len()
}

pub fn s2_command_vc(out: &mut [u8], cmd: u8, sub: u8, payload: &[u8]) -> usize {
    let Some((idle, body)) = out.split_at_mut_checked(S2_VC_PREFIX) else {
        return 0;
    };
    let len = s2_command(body, cmd, sub, payload);
    if len == 0 {
        return 0;
    }
    idle.fill(0);
    S2_VC_PREFIX + len
}

pub fn s2_memory_payload(len: u8, addr: u32) -> [u8; 8] {
    let [a, b, c, d] = addr.to_le_bytes();
    [len, 0x7e, 0, 0, a, b, c, d]
}
pub fn s2_reply_is(data: &[u8], cmd: u8) -> bool {
    data.len() >= 8 && data[0] == cmd && matches!(data[1], 1 | 2)
}

pub const S2_ADV_IGNORE: i32 = 0;
pub const S2_ADV_WAKE: i32 = 1;
pub const S2_ADV_PAIR: i32 = 2;
pub const S2_ADV_TAKE: i32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Advert {
    pub vid: u16,
    pub pid: u16,
    pub pairing: i32,
    pub host: [u8; 6],
}

/// Manufacturer bytes following the company ID.
pub fn s2_advert_parse(data: &[u8]) -> Option<Advert> {
    let host = data.get(10..16)?.try_into().ok()?;
    let vid = s2_u16(&data[3..]);
    let pid = s2_u16(&data[5..]);
    (vid == S2_VENDOR_ID && matches!(pid, S2_PID_PRO | S2_PID_JOYCON_L | S2_PID_JOYCON_R))
        .then_some(Advert {
            vid,
            pid,
            pairing: i32::from(host == [0; 6]),
            host,
        })
}
pub fn s2_advert_use(a: &Advert, host: Option<&[u8; 6]>) -> i32 {
    match (a.pairing != 0, host) {
        (true, Some(_)) => S2_ADV_PAIR,
        (true, None) => S2_ADV_TAKE,
        (false, Some(address)) if address == &a.host => S2_ADV_WAKE,
        _ => S2_ADV_IGNORE,
    }
}

pub fn s2_pair_host_payload(host: &[u8; 6]) -> [u8; 14] {
    let mut payload = [0; 14];
    payload[1] = 2;
    payload[2..8].copy_from_slice(host);
    payload[8..].copy_from_slice(host);
    payload
}
pub fn s2_pair_key_payload(key: &[u8; 16]) -> [u8; 17] {
    let mut payload = [0; 17];
    payload[1..].copy_from_slice(key);
    payload
}
pub fn s2_shipment_active(d: &[u8]) -> bool {
    d.len() >= 32 && d.starts_with(&[0; 4]) && d[4..].iter().all(|&x| x == 0xff)
}
pub fn s2_shipment_cleared(d: &[u8]) -> bool {
    d.starts_with(&[0xff; 4])
}
pub fn s2_info_parse(d: &[u8]) -> Option<(u16, u16, [u8; 15])> {
    if d.len() < 22 {
        return None;
    }
    let mut serial = [0; 15];
    for (dst, &byte) in serial.iter_mut().zip(&d[2..16]) {
        *dst = if (0x20..=0x7e).contains(&byte) {
            byte
        } else {
            b'?'
        };
    }
    Some((s2_u16(&d[18..]), s2_u16(&d[20..]), serial))
}
pub fn s2_info_colors(d: &[u8]) -> Option<[u8; 9]> {
    let rgb = d.get(0x19..0x22)?.try_into().ok()?;
    (rgb != [0; 9] && rgb != [0xff; 9]).then_some(rgb)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    pub clock_ms: u32,
    pub buttons: u32,
    pub lx: u16,
    pub ly: u16,
    pub rx: u16,
    pub ry: u16,
    pub raw: [i16; 6],
    pub battery_mv: u16,
    pub mouse_x: i16,
    pub mouse_y: i16,
    pub mouse_q: u16,
    pub mouse_s: u16,
}

fn packed_pair(d: &[u8]) -> (u16, u16) {
    (s2_u16(d) & 0xfff, s2_u16(&d[1..]) >> 4)
}

pub fn s2_report_parse(d: &[u8]) -> Option<Report> {
    // The same characteristic can carry longer audio packets.
    if !(60..=80).contains(&d.len()) {
        return None;
    }
    let (lx, ly) = packed_pair(&d[10..]);
    let (rx, ry) = packed_pair(&d[13..]);
    Some(Report {
        clock_ms: u32::from_le_bytes(d[..4].try_into().unwrap()),
        buttons: u32::from_le_bytes(d[4..8].try_into().unwrap()),
        lx,
        ly,
        rx,
        ry,
        raw: array::from_fn(|i| s2_u16(&d[0x30 + 2 * i..]) as i16),
        battery_mv: s2_u16(&d[0x1f..]),
        mouse_x: s2_u16(&d[0x10..]) as i16,
        mouse_y: s2_u16(&d[0x12..]) as i16,
        mouse_q: s2_u16(&d[0x14..]),
        mouse_s: s2_u16(&d[0x16..]),
    })
}
pub fn s2_mouse_delta(now: i16, before: i16) -> i32 {
    now.wrapping_sub(before).into()
}
pub fn s2_mouse_on_surface(r: &Report) -> bool {
    r.mouse_s < 1000
}
pub fn s2_mouse_present(r: &Report) -> bool {
    r.mouse_x != 0 || r.mouse_y != 0 || r.mouse_q != 0 || r.mouse_s != 0
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cal {
    pub cx: f32,
    pub cy: f32,
    pub maxx: f32,
    pub maxy: f32,
    pub minx: f32,
    pub miny: f32,
    pub valid: i32,
    pub dead: f32,
}

impl Default for Cal {
    fn default() -> Self {
        Self {
            cx: 2048.,
            cy: 2048.,
            maxx: 1200.,
            maxy: 1200.,
            minx: 1200.,
            miny: 1200.,
            valid: 0,
            dead: 0.,
        }
    }
}

fn read_cal(data: &[u8], dead: f32) -> Option<Cal> {
    if data.len() < 9 || data.starts_with(&[0xff; 3]) {
        return None;
    }
    let (cx, cy) = packed_pair(data);
    let (maxx, maxy) = packed_pair(&data[3..]);
    let (minx, miny) = packed_pair(&data[6..]);
    [maxx, maxy, minx, miny]
        .iter()
        .all(|&v| v > 100)
        .then_some(Cal {
            cx: cx.into(),
            cy: cy.into(),
            maxx: maxx.into(),
            maxy: maxy.into(),
            minx: minx.into(),
            miny: miny.into(),
            valid: 1,
            dead,
        })
}

/// Prefer user calibration but keep the factory dead zone for either source.
/// Returns the calibration and its origin (2 user, 1 factory, 0 nominal).
pub fn s2_cal_from_flash(block: &[u8], user: &[u8]) -> (Cal, i32) {
    let mut dead = 0.;
    if block.len() >= STICK_PARAMS && block[0] != 0xff {
        let (x, y) = packed_pair(&block[7..]);
        if x == y && (1..0xfff).contains(&x) {
            dead = f32::from(x)
        }
    }
    if let Some(cal) = read_cal(user, dead) {
        (cal, 2)
    } else if let Some(cal) = block.get(STICK_PARAMS..).and_then(|d| read_cal(d, dead)) {
        (cal, 1)
    } else {
        (
            Cal {
                dead,
                ..Cal::default()
            },
            0,
        )
    }
}

pub fn s2_cal_dead_own(c: &Cal) -> f32 {
    let travel = (c.maxx + c.minx + c.maxy + c.miny) / 4.;
    let share = c.dead / travel;
    if travel > 0. && (0.03..=0.25).contains(&share) {
        share
    } else {
        0.
    }
}
pub fn s2_cal_dead_share(c: &Cal) -> f32 {
    let own = s2_cal_dead_own(c);
    if own > 0. { own } else { 0.1 }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Dev {
    pub have: i32,
    pub pid: u16,
    pub r: Report,
    pub cal: [Cal; 2],
    pub colored: i32,
    pub rgb: [u8; 9],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PadState {
    pub pro: Dev,
    pub left: Dev,
    pub right: Dev,
}

const _: () = {
    assert!(size_of::<Report>() == 40);
    assert!(size_of::<Cal>() == 32);
    assert!(size_of::<Dev>() == 128);
    assert!(size_of::<PadState>() == 384);
};

// Raw report bits. The two sides use separate rail and rear buttons.
const Y: u32 = 1;
const X: u32 = 2;
const B: u32 = 4;
const A: u32 = 8;
const SR_R: u32 = 0x10;
const SL_R: u32 = 0x20;
const R: u32 = 0x40;
const ZR: u32 = 0x80;
const MINUS: u32 = 0x100;
const PLUS: u32 = 0x200;
const RSTICK: u32 = 0x400;
const LSTICK: u32 = 0x800;
const HOME: u32 = 0x1000;
const CAPTURE: u32 = 0x2000;
const CHAT: u32 = 0x4000;
const DOWN: u32 = 0x10000;
const UP: u32 = 0x20000;
const RIGHT: u32 = 0x40000;
const LEFT: u32 = 0x80000;
const SR_L: u32 = 0x100000;
const SL_L: u32 = 0x200000;
const L: u32 = 0x400000;
const ZL: u32 = 0x800000;
const GR: u32 = 0x1000000;
const GL: u32 = 0x2000000;

// Each pair maps a raw report mask to a bit index in dm_input.h.
const LEFT_BUTTONS: [(u32, u32); 9] = [
    (LEFT, 12),
    (UP, 13),
    (RIGHT, 14),
    (DOWN, 15),
    (L, 6),
    (ZL, 8),
    (MINUS, 11),
    (LSTICK, 4),
    (GL, 61),
];
const RIGHT_BUTTONS: [(u32, u32); 9] = [
    (A, 0),
    (B, 1),
    (X, 2),
    (Y, 3),
    (R, 7),
    (ZR, 9),
    (PLUS, 10),
    (RSTICK, 5),
    (GR, 62),
];
fn buttons<const N: usize>(b: u32, table: [(u32, u32); N]) -> u64 {
    table
        .into_iter()
        .fold(0, |m, (mask, bit)| m | (u64::from(b & mask != 0) << bit))
}
pub fn s2_joy_buttons(b: u32, right: bool) -> u64 {
    if right {
        buttons(b, RIGHT_BUTTONS) | buttons(b, [(SL_R, 26), (SR_R, 27)])
    } else {
        buttons(b, LEFT_BUTTONS) | buttons(b, [(SL_L, 24), (SR_L, 25)])
    }
}

// Share overrides with the other controller readers. The host resets both
// sides when a new set of preferences is loaded. -2 is unread, -1 default.
static OVERRIDES: [AtomicI8; 2] = [const { AtomicI8::new(-2) }; 2];

fn percent(text: &str) -> Option<i8> {
    if !text.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    text.parse::<i8>().ok().filter(|pct| *pct <= 50)
}

#[unsafe(no_mangle)]
extern "C" fn stick_deadzone_env_reset() {
    for value in &OVERRIDES {
        value.store(-2, Ordering::Relaxed)
    }
}

#[unsafe(no_mangle)]
extern "C" fn stick_deadzone_env(right: i32) -> i32 {
    let side = usize::from(right != 0);
    let cache = &OVERRIDES[side];
    let mut value = cache.load(Ordering::Relaxed);
    if value == -2 {
        let key = ["DM_STICK_DEADZONE_L", "DM_STICK_DEADZONE_R"][side];
        value = std::env::var(key)
            .ok()
            .as_deref()
            .and_then(percent)
            .unwrap_or(-1);
        cache.store(value, Ordering::Relaxed);
    }
    value.into()
}

fn stick_deadzone(right: bool, default: f32) -> f32 {
    let pct = stick_deadzone_env(right.into());
    if pct >= 0 { pct as f32 / 100. } else { default }
}

unsafe extern "C" {
    // Provided by native/input.rs for every controller backend.
    fn stick_deadzone_apply_f(x: f32, y: f32, dz: f32, ox: *mut f32, oy: *mut f32);
}
fn stick(d: &Dev, right: bool, slot: usize) -> [i32; 2] {
    let c = d.cal[slot];
    let c = if c.valid != 0 {
        c
    } else {
        Cal {
            dead: c.dead,
            ..Cal::default()
        }
    };
    let dead = stick_deadzone(right, s2_cal_dead_share(&c));
    let (x, y) = if right {
        (d.r.rx, d.r.ry)
    } else {
        (d.r.lx, d.r.ly)
    };
    let axis = |raw: u16, center: f32, min: f32, max: f32| {
        let delta = f32::from(raw) - center;
        let travel = if delta >= 0. { max } else { min };
        if travel > 0. { delta / travel } else { 0. }
    };
    let (mut ox, mut oy) = (0., 0.);
    // SAFETY: independent writable outputs remain alive for the call.
    unsafe {
        stick_deadzone_apply_f(
            axis(x, c.cx, c.minx, c.maxx),
            axis(y, c.cy, c.miny, c.maxy),
            dead,
            &mut ox,
            &mut oy,
        )
    };
    [ox, oy].map(|v| (v * 32767.).round_ties_even() as i32)
}
pub fn s2_joy_stick(d: &Dev, right: bool) -> [i32; 2] {
    stick(d, right, 0)
}
fn active_buttons(d: &Dev) -> u32 {
    if d.have != 0 { d.r.buttons } else { 0 }
}
fn raw_buttons(p: &PadState) -> u32 {
    active_buttons(&p.pro) | active_buttons(&p.left) | active_buttons(&p.right)
}

// The front end owns all pointers for the duration of each synchronous callback.
#[unsafe(no_mangle)]
unsafe extern "C" fn s2_pad_home(p: &PadState) -> i32 {
    i32::from(raw_buttons(p) & HOME != 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn s2_pad_capture(p: &PadState) -> i32 {
    i32::from(raw_buttons(p) & CAPTURE != 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn s2_pad_ab(p: &PadState, a: *mut i32, b: *mut i32) {
    let raw = active_buttons(&p.pro) | active_buttons(&p.right);
    unsafe {
        *a |= i32::from(raw & A != 0);
        *b |= i32::from(raw & B != 0);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn s2_pad_input(p: &PadState, out: *mut u64, axes_out: *mut [i32; 4]) -> i32 {
    // controllers_mac passes uninitialized outputs. Initialize before borrowing.
    let axes = unsafe {
        axes_out.write([0; 4]);
        &mut *axes_out
    };
    let mut rails = 0;
    let raw = match (p.pro.have != 0, p.left.have != 0, p.right.have != 0) {
        (true, _, _) => {
            axes[..2].copy_from_slice(&stick(&p.pro, false, 0));
            axes[2..].copy_from_slice(&stick(&p.pro, true, 1));
            p.pro.r.buttons
        }
        (false, true, true) => {
            axes[..2].copy_from_slice(&s2_joy_stick(&p.left, false));
            axes[2..].copy_from_slice(&s2_joy_stick(&p.right, true));
            p.left.r.buttons | p.right.r.buttons
        }
        (false, false, false) => return 0,
        (false, _, right) => {
            // A lone Joy-Con is held sideways. Its only stick becomes the left one.
            let d = if right { &p.right } else { &p.left };
            axes[..2].copy_from_slice(&s2_joy_stick(d, right));
            rails = buttons(d.r.buttons, [(SL_L | SL_R, 6), (SR_L | SR_R, 7)]);
            d.r.buttons
        }
    };
    unsafe { out.write(rails | buttons(raw, LEFT_BUTTONS) | buttons(raw, RIGHT_BUTTONS)) };
    1
}

pub const S2_GESTURE_NS: u64 = 3_000_000_000;
pub const S2_GESTURE_SPLIT: i32 = 1;
pub const S2_GESTURE_JOIN: i32 = 2;
#[derive(Clone, Copy, Default)]
pub struct Hold {
    pub kind: i32,
    pub done: i32,
    pub since: u64,
}
pub fn s2_gesture(b: u32, right: bool, paired: bool) -> i32 {
    let (rails, shoulder) = if right {
        (SL_R | SR_R, R)
    } else {
        (SL_L | SR_L, L)
    };
    if paired && b & rails == rails {
        S2_GESTURE_SPLIT
    } else if !paired && b & shoulder != 0 && b & rails == 0 {
        S2_GESTURE_JOIN
    } else {
        0
    }
}
pub fn s2_hold_update(h: &mut Hold, kind: i32, now: u64) -> bool {
    if h.kind != kind {
        *h = Hold {
            kind,
            done: 0,
            since: now,
        }
    }
    kind != 0 && now.wrapping_sub(h.since) >= S2_GESTURE_NS
}

pub const S2_GYRO_RAD: f32 = 0.0607 * std::f32::consts::PI / 180.;
pub const MAP_PAIR: [i8; 6] = [-1, -2, -3, 4, 5, 6];
pub fn s2_pad_motion_dev(p: &PadState, want_right: bool) -> Option<&Dev> {
    if p.pro.have != 0 {
        Some(&p.pro)
    } else if p.left.have != 0 && (!want_right || p.right.have == 0) {
        Some(&p.left)
    } else if p.right.have != 0 {
        Some(&p.right)
    } else {
        None
    }
}
pub fn s2_pad_map(p: &PadState, dev: &Dev) -> [i8; 6] {
    if p.pro.have != 0 || (p.left.have != 0 && p.right.have != 0) {
        MAP_PAIR
    } else if ptr::eq(dev, &p.left) {
        [-2, 1, -3, 5, -4, 6]
    } else {
        [2, -1, -3, -5, 4, 6]
    }
}
pub fn s2_map_parse(text: &str) -> Option<[i8; 6]> {
    let mut tokens = text.split(',');
    let mut map = [0i8; 6];
    for value in &mut map {
        *value = tokens
            .next()?
            .trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
            .parse()
            .ok()?;
        if !(1..=6).contains(&value.unsigned_abs()) {
            return None;
        }
    }
    tokens.next().is_none().then_some(map)
}
pub fn s2_motion(
    raw: &[i16; 6],
    map: &[i8; 6],
    bias: Option<&[f32; 3]>,
    gyro_scale: f32,
) -> ([f32; 3], [f32; 3]) {
    let channel = |i: usize| {
        let n = map[i].unsigned_abs() as usize;
        if !(1..=6).contains(&n) {
            return 0. * f32::from(raw[0]);
        }
        let offset = if n > 3 {
            bias.map_or(0., |v| v[n - 4])
        } else {
            0.
        };
        f32::from(map[i].signum()) * (f32::from(raw[n - 1]) - offset)
    };
    (
        array::from_fn(|i| channel(i) / 4096.),
        array::from_fn(|i| channel(i + 3) * gyro_scale),
    )
}
pub fn s2_gyro_cal_parse(data: &[u8]) -> Option<[f32; 3]> {
    let bytes = data.first_chunk::<16>()?;
    let v: [f32; 4] =
        array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()));
    if !v.into_iter().all(f32::is_finite) {
        return None;
    }
    let dps: [f32; 3] = array::from_fn(|i| v[i + 1] * 57.295_78);
    dps.iter()
        .all(|x| x.abs() <= 5.)
        .then(|| dps.map(|x| x / 0.070))
}
pub fn s2_gyro_cal_usable(pid: u16) -> bool {
    pid == S2_PID_JOYCON_R
}

#[derive(Clone, Copy, Default)]
pub struct Rest {
    pub n: i32,
    pub have: i32,
    pub need: i32,
    pub want: i32,
    pub sum: [i32; 3],
    pub gmin: [i16; 3],
    pub gmax: [i16; 3],
    pub amin: [i16; 3],
    pub amax: [i16; 3],
    pub bias: [f32; 3],
}

/// A quiet second supplies the zero-rate offset. A slow turn can also
/// be steady, so discard means above the allowed offset.
pub fn s2_rest_update(r: &mut Rest, raw: &[i16; 6]) {
    if r.n == 0 {
        r.want = if r.need > 0 { r.need } else { 33 };
        r.sum = [0; 3];
        r.gmin.copy_from_slice(&raw[3..]);
        r.gmax = r.gmin;
        r.amin.copy_from_slice(&raw[..3]);
        r.amax = r.amin;
    }
    for i in 0..3 {
        let (a, g) = (raw[i], raw[3 + i]);
        r.sum[i] += i32::from(g);
        r.gmin[i] = r.gmin[i].min(g);
        r.gmax[i] = r.gmax[i].max(g);
        r.amin[i] = r.amin[i].min(a);
        r.amax[i] = r.amax[i].max(a);
        if r.gmax[i].abs_diff(r.gmin[i]) > 100 || r.amax[i].abs_diff(r.amin[i]) > 300 {
            r.n = 0;
            return;
        }
    }
    r.n += 1;
    if r.n < r.want {
        return;
    }
    r.n = 0;
    let mean = r.sum.map(|v| v as f32 / r.want as f32);
    if mean.iter().any(|x| x.abs() > 60.) {
        return;
    }
    r.bias = if r.have != 0 {
        array::from_fn(|i| r.bias[i] * 0.5 + mean[i] * 0.5)
    } else {
        mean
    };
    r.have = 1;
}

#[derive(Clone, Copy, Default)]
pub struct Clock {
    pub have: i32,
    pub ms: u32,
    pub ns: u64,
    pub dev: u64,
    pub anchor: i64,
    pub low: i64,
    pub low_n: u32,
    pub iv: u32,
    pub win: [u32; 16],
    pub win_n: u32,
    pub win_i: u32,
}
pub fn s2_clock_interval(c: &Clock) -> u32 {
    if c.iv == 0 { 30 } else { c.iv }
}
pub fn s2_clock_reports(c: &Clock, ms: u32) -> u32 {
    (ms / s2_clock_interval(c)).max(1)
}
fn learn_interval(c: &mut Clock, step: u32) {
    if step < 5 {
        return;
    }
    c.win[c.win_i as usize] = step;
    c.win_i = (c.win_i + 1) % 16;
    c.win_n = (c.win_n + 1).min(16);
    let mut sorted = c.win;
    sorted[..c.win_n as usize].sort_unstable();
    c.iv = sorted[c.win_n as usize / 4];
}

/// Anchor the device clock to low-latency arrivals, allowing 1 ms/s drift.
/// Two consecutive early arrivals are needed to bring the anchor forward.
/// The interval estimate survives a gap or a restart of the device clock.
pub fn s2_clock_sample(c: &mut Clock, ms: u32, arrival: u64) -> (u64, u32) {
    let step = ms.wrapping_sub(c.ms);
    let mut lost = 0;
    let mut time = arrival;
    if c.have == 0 || step > 1000 {
        c.dev = 0;
        c.anchor = arrival as i64;
        c.low_n = 0;
    } else {
        let dt = u64::from(step) * 1_000_000;
        c.dev += dt;
        let off = arrival.wrapping_sub(c.dev) as i64;
        if off < c.anchor {
            if c.low_n != 0 {
                c.anchor = c.low.max(off);
                c.low_n = 0
            } else {
                c.low_n = 1
            }
            c.low = off;
        } else {
            c.low_n = 0;
            c.anchor = off.min(c.anchor + (dt / 1000) as i64);
        }
        c.anchor = c.anchor.max(off - 60_000_000);
        time = ((c.anchor + c.dev as i64) as u64)
            .max(c.ns + dt / 2)
            .min(arrival);
        if time <= c.ns {
            time = c.ns + 1000
        }
        learn_interval(c, step);
        let iv = s2_clock_interval(c);
        if step > iv + iv / 2 {
            lost = (step + iv / 2) / iv - 1
        }
    }
    c.have = 1;
    c.ms = ms;
    c.ns = time;
    (time, lost)
}

#[derive(Clone, Copy, Default)]
pub struct SideMotion {
    pub q: [f32; 4],
    pub st: i32,
    pub have: i32,
}

/// The compact packet stores three consecutive quaternion components
/// starting at the selector (xyzw). Recover the positive omitted component.
fn side_quat(m: &[u8; 30]) -> [f32; 4] {
    let start = usize::from(m[4] & 3);
    let mut q = [0.; 4];
    let mut remainder = 1.;
    for (i, bit) in [41, 72, 103].into_iter().enumerate() {
        let word = u32::from_le_bytes(m[bit / 8..bit / 8 + 4].try_into().unwrap());
        let code = (word >> (bit % 8)) & 0x1ff_ffff;
        let v = (code as f32 / 16_777_216. - 1.) / std::f32::consts::SQRT_2;
        q[(1 + start + i) % 4] = v;
        remainder = (-v).mul_add(v, remainder);
    }
    q[start] = remainder.max(0.).sqrt();
    q
}

fn side_raw(m: &[u8; 30], sm: &mut SideMotion, gyro_rad: f32) -> [i16; 6] {
    let mut raw = [0; 6];
    for (dst, offset) in raw.iter_mut().zip([18, 22, 26]) {
        *dst = s2_u16(&m[offset..]) as i16
    }
    let st = i32::from(s2_u16(m) & 0xfff);
    let mut q = side_quat(m);
    if sm.have != 0 {
        // Use the short arc and the vector part of conj(previous) * current.
        // Match Apple's fused arithmetic at the final integer rounding boundary.
        let [w, x, y, z] = sm.q;
        let dot = z.mul_add(q[3], y.mul_add(q[2], w.mul_add(q[0], x * q[1])));
        if dot < 0. {
            q = q.map(|v| -v)
        }
        let dt = ((st - sm.st) & 0xfff) as f32 * 0.00125;
        if dt > 0. && dt < 0.25 && gyro_rad > 0. {
            let angular = [
                z.mul_add(q[2], (-y).mul_add(q[3], w.mul_add(q[1], -x * q[0]))),
                (-z).mul_add(q[1], (-y).mul_add(q[0], w.mul_add(q[2], x * q[3]))),
                (-z).mul_add(q[0], y.mul_add(q[1], w.mul_add(q[3], -x * q[2]))),
            ];
            let scale = 2. / dt / gyro_rad;
            for (dst, v) in raw[3..].iter_mut().zip(angular) {
                let count = scale * v;
                if count.is_finite() {
                    *dst = count.clamp(-32767., 32767.).round_ties_even() as i16;
                }
            }
        }
    }
    *sm = SideMotion { q, st, have: 1 };
    raw
}

/// A side packet with missing or unsupported motion still carries valid controls.
pub fn s2_side_to_common(
    d: &[u8],
    right: bool,
    clock_ms: u32,
    gyro_rad: f32,
    sm: &mut SideMotion,
) -> Option<[u8; 63]> {
    let stick = d.get(5..8)?;
    let (face, extra, offset, lo) = if right {
        (
            [B, A, Y, X, R, ZR, PLUS, RSTICK],
            [HOME, 0, GR, 0, CHAT, 0, SR_R, SL_R],
            13,
            15,
        )
    } else {
        (
            [DOWN, RIGHT, LEFT, UP, L, ZL, MINUS, LSTICK],
            [CAPTURE, 0, GL, 0, 0, 0, SR_L, SL_L],
            10,
            14,
        )
    };
    let mut raw = 0xe0000000u32;
    for i in 0..8 {
        if d[2] >> i & 1 != 0 {
            raw |= face[i]
        }
        if d[3] >> i & 1 != 0 {
            raw |= extra[i]
        }
    }
    let mut out = [0; 63];
    out[..4].copy_from_slice(&clock_ms.to_le_bytes());
    out[4..8].copy_from_slice(&raw.to_le_bytes());
    out[offset..offset + 3].copy_from_slice(stick);
    if d.get(lo) == Some(&30)
        && let Some(m) = d[lo + 1..].first_chunk::<30>()
    {
        for (dst, v) in out[0x30..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(side_raw(m, sm, gyro_rad))
        {
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }
    Some(out)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Haptic {
    pub lf_hz: u16,
    pub lf_amp: u16,
    pub hf_hz: u16,
    pub hf_amp: u16,
}

fn freq_code(hz: f32) -> u16 {
    let hz = if hz.is_nan() {
        9.935
    } else {
        hz.clamp(9.935, 16034.)
    };
    let code = hz.log2().mul_add(96., -318.010_53) as u16;
    if code >= 1023 {
        return 1023;
    }
    // Truncate to a code, then compare the actual frequency error in Hz.
    let error = |c: u16| (110. * ((f32::from(c) - 333.) / 96.).exp2() - hz).abs();
    code + u16::from(error(code + 1) < error(code))
}
fn amp_code(a: f32) -> u16 {
    let a = a.clamp(0., 1.);
    let code = (a * 1023.) as u16;
    let error = |c: u16| (f32::from(c) / 1023. - a).abs();
    code + u16::from(code < 1023 && error(code + 1) < error(code))
}
pub fn s2_haptic_from(amp_low: f32, freq_low: f32, amp_high: f32, freq_high: f32) -> Haptic {
    Haptic {
        lf_hz: freq_code(freq_low),
        lf_amp: amp_code(amp_low),
        hf_hz: freq_code(freq_high),
        hf_amp: amp_code(amp_high),
    }
}
pub fn s2_rumble_limit(v: &mut Haptic) {
    let lo = f32::from(v.lf_amp) / 1023.;
    let hi = f32::from(v.hf_amp) / 1023.;
    let scale = 0.98 / (lo + hi).max(1.);
    v.lf_amp = amp_code(lo * scale);
    v.hf_amp = amp_code(hi * scale);
}
pub fn s2_haptic_on(v: &Haptic) -> bool {
    v.lf_amp != 0 || v.hf_amp != 0
}
pub fn s2_rumble_packet3(first: &[Haptic; 3], second: &[Haptic; 3], seq: u8) -> [u8; 33] {
    let mut out = [0; 33];
    for (block, samples) in out[1..]
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip([first, second])
    {
        block[0] = 0x70 | (seq & 0xf);
        for (dst, h) in block[1..].as_chunks_mut::<5>().0.iter_mut().zip(samples) {
            let fields = [h.lf_hz, h.lf_amp, h.hf_hz, h.hf_amp];
            let word = fields
                .iter()
                .rev()
                .fold(0u64, |v, &field| (v << 10) | u64::from(field & 1023));
            dst.copy_from_slice(&word.to_le_bytes()[..5]);
        }
    }
    out
}

/// For a paired Joy-Con each motor plays only on its own side.
/// A lone Joy-Con plays the stronger motor in each frequency band.
pub fn s2_rumble_motors(p: &PadState, dev: &Dev) -> u32 {
    if ptr::eq(dev, &p.pro) {
        3
    } else if ptr::eq(dev, &p.right) {
        if p.left.have != 0 { 2 } else { 3 }
    } else if p.right.have != 0 {
        1
    } else {
        3
    }
}
pub fn s2_rumble_pick(p: &PadState, dev: &Dev, [mut a, b]: [Haptic; 2]) -> (Haptic, Haptic) {
    if ptr::eq(dev, &p.pro) {
        return (a, b);
    }
    match s2_rumble_motors(p, dev) {
        1 => (a, a),
        2 => (b, b),
        _ => {
            if b.lf_amp > a.lf_amp {
                a.lf_amp = b.lf_amp;
                a.lf_hz = b.lf_hz
            }
            if b.hf_amp > a.hf_amp {
                a.hf_amp = b.hf_amp;
                a.hf_hz = b.hf_hz
            }
            (a, a)
        }
    }
}

const SLOT_NS: u64 = 5_000_000;
const LOG_SIZE: usize = 64;
#[derive(Clone, Copy)]
pub struct RumbleLog {
    t: [u64; LOG_SIZE],
    m: [[Haptic; 2]; LOG_SIZE],
    n: u64,
}
impl Default for RumbleLog {
    fn default() -> Self {
        Self {
            t: [0; LOG_SIZE],
            m: [[Haptic::default(); 2]; LOG_SIZE],
            n: 0,
        }
    }
}
#[derive(Clone, Copy, Default)]
pub struct RumbleCursor {
    pub next: u64,
    pub end: u64,
    pub now: [Haptic; 2],
}
pub fn s2_rumble_log_add(log: &mut RumbleLog, time: u64, samples: [Haptic; 2]) {
    let index = log.n as usize % LOG_SIZE;
    log.t[index] = time;
    log.m[index] = samples;
    log.n += 1;
}
pub fn s2_rumble_resync(cursor: &mut RumbleCursor, now: u64, lag: u64) {
    let target = now.saturating_sub(lag).saturating_sub(3 * SLOT_NS);
    if cursor.end.abs_diff(target) > 3 * SLOT_NS {
        cursor.end = target
    }
}
/// Take one change per 5 ms slot. Skip overwritten samples and collapse
/// a backlog when even the next sample is more than five slots late.
pub fn s2_rumble_slot(log: &RumbleLog, cursor: &mut RumbleCursor, motors: u32) {
    cursor.end += SLOT_NS;
    cursor.next = cursor
        .next
        .clamp(log.n.saturating_sub(LOG_SIZE as u64), log.n);
    while cursor.next < log.n {
        let index = cursor.next as usize % LOG_SIZE;
        if log.t[index] >= cursor.end {
            return;
        }
        cursor.next += 1;
        if cursor.next < log.n && log.t[(index + 1) % LOG_SIZE] + 5 * SLOT_NS < cursor.end {
            continue;
        }
        let value = log.m[index];
        if (0..2).any(|i| motors & (1 << i) != 0 && value[i] != cursor.now[i]) {
            cursor.now = value;
            return;
        }
    }
}
