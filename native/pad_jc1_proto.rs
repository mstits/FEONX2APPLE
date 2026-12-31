// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Switch 1 full-mode HID reports, shared by Joy-Cons and compatible pads.

pub(crate) const NEUTRAL: [u8; 4] = [0, 1, 0x40, 0x40];
pub(crate) const HANDSHAKE_SUBS: usize = 7;
pub(crate) fn output_report(counter: u8, sub: u8, args: &[u8]) -> [u8; 49] {
    let mut r = [0; 49];
    r[0] = 1;
    r[1] = counter & 15;
    r[2..6].copy_from_slice(&NEUTRAL);
    r[6..10].copy_from_slice(&NEUTRAL);
    r[10] = sub;
    let n = args.len().min(38);
    r[11..11 + n].copy_from_slice(&args[..n]);
    r
}

pub(crate) fn handshake_report(step: usize, counter: u8) -> Option<[u8; 49]> {
    // Device info, full input mode, IMU and vibration enable, then the
    // IMU, factory stick, and user stick SPI blocks (LE address and length).
    const COMMANDS: [(u8, &[u8]); HANDSHAKE_SUBS] = [
        (2, &[]),
        (3, &[0x30]),
        (0x40, &[1]),
        (0x48, &[1]),
        (0x10, &[0x20, 0x60, 0, 0, 24]),
        (0x10, &[0x3d, 0x60, 0, 0, 18]),
        (0x10, &[0x10, 0x80, 0, 0, 22]),
    ];
    let &(sub, args) = COMMANDS.get(step)?;
    Some(output_report(counter, sub, args))
}

pub(crate) fn reply_sub(r: &[u8]) -> i32 {
    if r.len() >= 15 && r[0] == 0x21 && r[13] & 0x80 != 0 {
        r[14].into()
    } else {
        -1
    }
}

pub(crate) fn led_pattern(player: i32) -> u8 {
    [1, 3, 7, 15, 9, 5, 13, 6]
        .get(player as usize)
        .copied()
        .unwrap_or(0xf0)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Sample {
    pub(crate) acc: [f32; 3],
    pub(crate) rot: [f32; 3],
    pub(crate) ns: u64,
}

#[derive(Clone, Copy, Default)]
struct Rest {
    count: i32,
    sum: [i32; 3],
    low: [i16; 6],
    high: [i16; 6],
    bias: Option<[f32; 3]>,
}

impl Rest {
    // Average 200 quiet samples, discarding motion and slow turns.
    fn update(&mut self, mut v: [i16; 6], origin: [f32; 3]) {
        for i in 0..3 {
            v[i + 3] = v[i + 3].wrapping_sub(origin[i] as i16);
        }
        if self.count == 0 {
            self.sum = [0; 3];
            self.low = v;
            self.high = v;
        }
        for (i, &x) in v.iter().enumerate() {
            self.low[i] = self.low[i].min(x);
            self.high[i] = self.high[i].max(x);
            if self.high[i].abs_diff(self.low[i]) > if i < 3 { 300 } else { 100 } {
                self.count = 0;
                return;
            }
        }
        for i in 0..3 {
            self.sum[i] += i32::from(v[i + 3]);
        }
        self.count += 1;
        if self.count == 200 {
            self.count = 0;
            let mean = self.sum.map(|x| x as f32 / 200.);
            if mean.iter().all(|x| x.abs() <= 60.) {
                self.bias = Some(match self.bias {
                    None => mean,
                    Some(old) => std::array::from_fn(|i| 0.5 * old[i] + 0.5 * mean[i]),
                });
            }
        }
    }
}

const STALE: u64 = 300_000_000;
const PERIOD: u64 = 5_000_000;
#[derive(Clone, Copy, Default)]
struct Stream {
    counter: Option<u8>,
    received: u64,
    clock: u64,
    emitted: u64,
    data_ns: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Unit {
    pub(crate) calibrated: bool,
    accel_scale: [f32; 3],
    pub(crate) gyro_scale: [f32; 3],
    pub(crate) origin: [f32; 3],
    rest: Rest,
    stream: Stream,
}
impl Default for Unit {
    fn default() -> Self {
        Self {
            calibrated: false,
            accel_scale: [1. / 4096.; 3],
            gyro_scale: [0.061; 3],
            origin: [0.; 3],
            rest: Rest::default(),
            stream: Stream::default(),
        }
    }
}

pub(crate) fn counts<const N: usize>(bytes: &[u8]) -> [i16; N] {
    std::array::from_fn(|i| i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]))
}
impl Unit {
    pub(crate) fn calibrate(&mut self, r: &[u8]) -> bool {
        if r.len() < 44
            || reply_sub(r) != 0x10
            || r[13] != 0x90
            || r[15..19] != [0x20, 0x60, 0, 0]
            || r[19] < 24
        {
            return false;
        }
        let data = counts::<12>(&r[20..]).map(f32::from);
        for i in 0..3 {
            let accel = data[3 + i] - data[i];
            let gyro = data[9 + i] - data[6 + i];
            if accel.abs() > 1. {
                self.accel_scale[i] = 4. / accel;
            }
            if gyro.abs() > 1. {
                // Two coefficient conventions occur in the field. Choose
                // the one nearer the chip's nominal sensitivity.
                let a = 816. / gyro;
                let b = 936. / gyro;
                self.gyro_scale[i] = if (a - 0.061).abs() <= (b - 0.061).abs() {
                    a
                } else {
                    b
                };
            }
            if self.origin[i] != data[6 + i] {
                self.rest = Rest::default();
            }
            self.origin[i] = data[6 + i];
        }
        self.calibrated = true;
        true
    }
    pub(crate) fn bias(&self) -> [f32; 3] {
        self.rest.bias.unwrap_or_default()
    }
    pub(crate) fn live(&self, now: u64) -> bool {
        let last = self.stream.data_ns;
        last != 0 && now.wrapping_sub(last) < STALE
    }
    pub(crate) fn quiet(&self, asked: u64, wait: u64, now: u64) -> bool {
        now.saturating_sub(asked.max(self.stream.data_ns)) >= wait
    }
    pub(crate) fn input(&mut self, r: &[u8], left: bool, now: u64, out: &mut [Sample; 3]) -> usize {
        if r.len() < 49 || r[0] != 0x30 || now < 2 * PERIOD {
            return 0;
        }
        let s = &mut self.stream;
        if s.counter.is_some() && now.wrapping_sub(s.received) > STALE {
            *s = Stream::default();
        }
        if s.counter == Some(r[1]) {
            return 0;
        }
        s.counter = Some(r[1]);
        s.received = now;
        if r[13..49].iter().all(|&x| x == 0) {
            return 0;
        }
        s.data_ns = now;
        let raw: [[_; 6]; 3] = std::array::from_fn(|i| counts(&r[13 + i * 12..]));
        for v in raw {
            self.rest.update(v, self.origin);
        }
        let bias = self.rest.bias.unwrap_or_default();

        // Slew the device clock toward the arrival time. During bursts,
        // omit samples older than the last one handed to motion fusion.
        let drift = now.wrapping_sub(s.clock) as i64;
        s.clock = if s.clock == 0 || drift.unsigned_abs() > 100_000_000 {
            now
        } else {
            s.clock.wrapping_add_signed(drift / 4)
        };
        let newest = s.clock.min(now);
        s.clock = s.clock.wrapping_add(3 * PERIOD);
        let mut n = 0;
        let rad = std::f32::consts::PI / 180.;
        for (k, v) in raw.iter().enumerate() {
            let ns = newest.wrapping_sub((2 - k as u64) * PERIOD);
            if s.emitted != 0 && ns <= s.emitted {
                continue;
            }
            let [ax, ay, az] = std::array::from_fn(|i| f32::from(v[i]) * self.accel_scale[i]);
            let [gx, gy, gz] = std::array::from_fn(|i| {
                (f32::from(v[i + 3]) - (self.origin[i] + bias[i])) * self.gyro_scale[i]
            });
            // Switch frame, with gravity pointing down.
            out[n] = Sample {
                acc: [
                    if left { ay } else { -ay },
                    -ax,
                    if left { -az } else { az },
                ],
                rot: [if left { -gy } else { gy }, gx, if left { gz } else { -gz }]
                    .map(|x| x * rad),
                ns,
            };
            n += 1;
            s.emitted = ns;
        }
        n
    }
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct Vibration {
    pub(crate) amplitude_low: f32,
    pub(crate) frequency_low: f32,
    pub(crate) amplitude_high: f32,
    pub(crate) frequency_high: f32,
}

#[repr(C)]
pub(crate) struct Snapshot {
    pub(crate) player: i32,
    pub(crate) epoch: u64,
    pub(crate) motor: [Vibration; 2],
}
const _: () = assert!(size_of::<Snapshot>() == 48);

fn freq(hz: f32, base: i32) -> u8 {
    let hz = if hz > 0. { hz } else { 160. };
    let code = (32. * (hz / 10.).log2()).round_ties_even() as i32;
    (code.clamp(base + 1, base + 127) - base) as u8
}
fn amplitude(code: u8) -> f32 {
    let e = f32::from(code);
    if code < 16 {
        (e / 4.).exp2() / 120.
    } else if code < 32 {
        (e / 16.).exp2() / 17.
    } else {
        (e / 32.).exp2() / 8.7
    }
}
fn amp_code(a: f32) -> u8 {
    if a.is_nan() || a < amplitude(1) * std::f32::consts::FRAC_1_SQRT_2 {
        return 0;
    }
    let (mut low, mut high) = (1u8, 100u8);
    while low < high {
        let mid = (low + high).div_ceil(2);
        if amplitude(mid) <= a {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low + u8::from(low < 100 && a * a > amplitude(low) * amplitude(low + 1))
}
impl Vibration {
    pub(crate) fn on(self) -> bool {
        let min = amplitude(1) * std::f32::consts::FRAC_1_SQRT_2;
        self.amplitude_low >= min || self.amplitude_high >= min
    }
    pub(crate) fn encode(self) -> [u8; 4] {
        let hf = u16::from(freq(self.frequency_high, 0x60)) * 4;
        let lf = freq(self.frequency_low, 0x40);
        let high = amp_code(self.amplitude_high);
        let low = amp_code(self.amplitude_low);
        [
            hf as u8,
            high * 2 + (hf >> 8) as u8,
            lf | (low << 7),
            0x40 + (low >> 1),
        ]
    }
    pub(crate) fn pick(m: [Self; 2], side: usize, paired: bool) -> Self {
        if paired {
            return m[side];
        }
        let [mut a, b] = m;
        if b.amplitude_low > a.amplitude_low {
            a.amplitude_low = b.amplitude_low;
            a.frequency_low = b.frequency_low;
        }
        if b.amplitude_high > a.amplitude_high {
            a.amplitude_high = b.amplitude_high;
            a.frequency_high = b.frequency_high;
        }
        a
    }
}

pub(crate) fn rumble_report(counter: u8, left: [u8; 4], right: [u8; 4]) -> [u8; 10] {
    let mut r = [0; 10];
    r[0] = 0x10;
    r[1] = counter & 15;
    r[2..6].copy_from_slice(&left);
    r[6..].copy_from_slice(&right);
    r
}

// Preserve short impulses between the 15 ms output ticks.
#[derive(Default, Clone, Copy)]
pub(crate) struct RumbleHold {
    current: [Vibration; 2],
    peak: [Vibration; 2],
}
impl RumbleHold {
    pub(crate) fn set(&mut self, m: [Vibration; 2]) {
        self.current = m;
        for (p, v) in self.peak.iter_mut().zip(m) {
            if v.amplitude_low + v.amplitude_high >= p.amplitude_low + p.amplitude_high {
                *p = v;
            }
        }
    }
    pub(crate) fn take(&mut self) -> [Vibration; 2] {
        std::mem::replace(&mut self.peak, self.current)
    }
}
