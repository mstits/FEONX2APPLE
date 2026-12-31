// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shared report decoders from dm/host/{pad_pro,motion_pro}.h. Nintendo
//! layouts and nominal scales follow dekuNukem's protocol notes. The DS4
//! and 8BitDo layouts follow hid-playstation and SDL respectively.
use crate::input::Rest;
use std::{array::from_fn, f32::consts::PI};

pub const STICK_MAX: i32 = 32767;
pub const STALE_NS: u64 = 300_000_000;
const PERIOD_NS: u64 = 5_000_000;
const USER: u32 = 0x8010;
const FACTORY: u32 = 0x603d;

unsafe extern "C" {
    fn stick_deadzone_env(right: i32) -> i32;
    fn stick_deadzone_apply_f(x: f32, y: f32, dz: f32, ox: *mut f32, oy: *mut f32);
}

#[derive(Clone, Copy, Default)]
pub struct PadPro {
    pub seen: bool,
    pub cal: [i32; 2],
    pub rest: [i32; 4],
    pub reach: [[i32; 2]; 4],
}

pub fn pad_pro_spi_read(counter: u8, user: bool) -> [u8; 16] {
    let (addr, len) = if user { (USER, 22) } else { (FACTORY, 18) };
    let [a, b, c, d] = addr.to_le_bytes();
    [
        1,
        counter & 15,
        0,
        1,
        0x40,
        0x40,
        0,
        1,
        0x40,
        0x40,
        0x10,
        a,
        b,
        c,
        d,
        len,
    ]
}

fn pair(data: &[u8]) -> [i32; 2] {
    [
        i32::from(data[0]) | (i32::from(data[1] & 15) << 8),
        i32::from(data[1] >> 4) | (i32::from(data[2]) << 4),
    ]
}

pub fn pad_pro_buttons(r: &[u8]) -> u64 {
    let [_, _, _, right, shared, left, ..] = r else {
        return 0;
    };
    // Game buttons only. Home, Capture and rail buttons aren't extendedGamepad inputs.
    let fields = [
        (*right, [3, 2, 1, 0, 7, 9]),
        (*left, [15, 13, 14, 12, 6, 8]),
    ];
    let mut value = 0;
    for (raw, buttons) in fields {
        for (src, dst) in [0, 1, 2, 3, 6, 7].into_iter().zip(buttons) {
            value |= u64::from(raw >> src & 1) << dst;
        }
    }
    for (src, dst) in [11, 10, 5, 4].into_iter().enumerate() {
        value |= u64::from(shared >> src & 1) << dst;
    }
    value
}

impl PadPro {
    pub fn spi_reply(&mut self, r: &[u8]) -> i32 {
        if r.len() < 20 || r[0] != 0x21 || r[13] & 128 == 0 || r[14] != 0x10 {
            return 0;
        }
        let addr = u32::from_le_bytes(r[15..19].try_into().unwrap());
        let Some(d) = r[20..].get(..usize::from(r[19])) else {
            return 0;
        };
        let mut mask = 0;
        for s in 0..2 {
            let (raw, kind) = match addr {
                USER if d.len() >= 22 && d[11 * s..11 * s + 2] == [0xb2, 0xa1] => {
                    (&d[11 * s + 2..], 2)
                }
                FACTORY if d.len() >= 18 && self.cal[s] < 2 => (&d[9 * s..], 1),
                _ => continue,
            };
            // Left stores positive reach first, right stores it last.
            let [a, b, c] = [pair(raw), pair(&raw[3..]), pair(&raw[6..])];
            let (rest, neg, pos) = if s == 0 { (b, c, a) } else { (a, b, c) };
            if rest.iter().any(|&v| (v - 2048).abs() > 500)
                || neg.iter().chain(&pos).any(|v| !(400..=2048).contains(v))
            {
                continue;
            }
            for axis in 0..2 {
                self.rest[2 * s + axis] = rest[axis];
                self.reach[2 * s + axis] = [neg[axis], pos[axis]];
            }
            self.cal[s] = kind;
            self.seen = true;
            mask |= 1 << s;
        }
        mask
    }

    pub fn decode(&mut self, r: &[u8]) -> Option<(u64, [i32; 4])> {
        if r.len() < 12 || r[0] != 0x30 {
            return None;
        }
        let [lx, ly] = pair(&r[6..]);
        let [rx, ry] = pair(&r[9..]);
        let raw = [lx, ly, rx, ry];
        if !self.seen {
            self.seen = true;
            self.rest = raw.map(|v| if (v - 2048).abs() <= 500 { v } else { 2048 });
            self.reach = [[1200; 2]; 4];
        }
        let mut out = [0; 4];
        for (s, xy) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let pct = unsafe { stick_deadzone_env(s as i32) };
            let mut norm = [0.; 2];
            for i in 0..2 {
                let axis = 2 * s + i;
                let v = raw[axis] - self.rest[axis];
                let reach = &mut self.reach[axis][usize::from(v > 0)];
                if self.cal[s] == 0 {
                    *reach = (*reach).max(v.abs())
                }
                if pct >= 0 {
                    if *reach != 0 {
                        norm[i] = v as f32 / *reach as f32
                    }
                } else {
                    let dead = *reach * 7 / 100;
                    if v.abs() > dead {
                        xy[i] = v.signum()
                            * (((v.abs() - dead) * STICK_MAX / (*reach - dead)).min(STICK_MAX));
                    }
                }
            }
            if pct >= 0 {
                let (mut x, mut y) = (0., 0.);
                unsafe {
                    stick_deadzone_apply_f(norm[0], norm[1], pct as f32 / 100., &mut x, &mut y)
                };
                *xy = [x, y].map(|v| (v * STICK_MAX as f32).round_ties_even() as i32);
            }
        }
        Some((pad_pro_buttons(r), out))
    }
}

pub fn pro_live(heard: u64, now: u64) -> bool {
    heard != 0 && now >= heard && now - heard < 1_000_000_000
}

#[derive(Clone, Copy, Default)]
pub struct ProMotion {
    received: Option<u64>,
    counter: u8,
    rest: Rest,
}

#[derive(Clone, Copy, Default)]
pub struct Sample {
    pub acc: [f32; 3],
    pub rot: [f32; 3],
    pub ns: u64,
}

impl ProMotion {
    pub fn decode(&mut self, r: &[u8], now: u64) -> impl Iterator<Item = Sample> + use<> {
        let mut samples = [Sample::default(); 3];
        let n = self.decode_into(r, now, &mut samples);
        samples.into_iter().take(n)
    }
    fn decode_into(&mut self, r: &[u8], now: u64, out: &mut [Sample; 3]) -> usize {
        const RAD: f32 = 2000. / 32767. * PI / 180.;
        let (start, n, rad) = match r.first() {
            Some(0x30) if r.len() >= 49 && now >= 2 * PERIOD_NS => (13, 3, 0.070 * PI / 180.),
            Some(0x11) if r.len() >= 78 => (15, 1, RAD),
            Some(0x01) if r.len() >= 34 => (15, 1, RAD),
            _ => return 0,
        };
        if let Some(last) = self.received {
            if now < last || now - last > STALE_NS {
                *self = Self::default()
            } else if n == 3 && self.counter == r[1] {
                return 0;
            } else if now - last > 100_000_000 {
                self.rest.break_window()
            }
        }
        self.received = Some(now);
        self.counter = r[1];
        let block = &r[start..start + 12 * n];
        if block.iter().all(|b| *b == 0) {
            self.rest.break_window();
            return 0;
        }
        for (i, bytes) in block.as_chunks::<12>().0.iter().enumerate() {
            let [a, b, c, d, e, f] =
                from_fn(|j| i32::from(i16::from_le_bytes([bytes[2 * j], bytes[2 * j + 1]])));
            let (acc, rot, g) = if r[0] == 0x11 {
                ([-d, f, -e], [a, -c, b], 1. / 8192.)
            } else {
                ([b, -a, -c], [-e, d, f], 1. / 4096.)
            };
            let acc = acc.map(|v| v as f32 * g);
            let rot = rot.map(|v| v as f32 * rad);
            let ns = now - (n - 1 - i) as u64 * PERIOD_NS;
            let t = ns as f64 / 1e9;
            self.rest.update(acc, rot, t);
            let bias = self.rest.offset(t);
            out[i] = Sample {
                acc,
                rot: from_fn(|k| rot[k] - bias[k]),
                ns,
            };
        }
        n
    }
}
