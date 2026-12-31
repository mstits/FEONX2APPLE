// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Per-controller sensor fusion and guest-clock playback for HID.
//! Each transport owns a host-time ring. Readers snapshot enough history
//! for the request, then interpolate without holding the producer's lock.
use super::*;
use crate::input::{Lag, Motion, MotionMap, Rest, dot, norm, orthonormalize, transpose};
use std::{
    array::from_fn,
    cell::RefCell,
    f64::consts::TAU,
    ffi::{CStr, CString},
    sync::{LazyLock, RwLock, atomic::Ordering::Relaxed},
};

unsafe extern "C" {
    fn guest_clock_pinned() -> i32;
    fn guest_ns_at_host_time(ns: u64) -> u64;
    fn atof(s: *const c_char) -> f64;
    fn atoi(s: *const c_char) -> i32;
    fn sscanf(s: *const c_char, fmt: *const c_char, ...) -> i32;
}

type Vector = [f32; 3];
type Basis = [Vector; 3];
const MATRIX: Basis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
const IDENTITY: MotionMap = MotionMap {
    src: [0, 1, 2],
    sign: [1.; 3],
    acc_sign: 1.,
    det: 1.,
};
const FLAT: Motion = Motion {
    r: MATRIX,
    angle: [0.; 3],
    acc: [0., 0., -1.],
    gyro: [0.; 3],
    primed: 0,
};
const PERIOD: u64 = 5_000_000;
const STALE: u64 = 300_000_000;
const MAX_DELAY: u64 = 40_000_000;
const RING: usize = 128;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Reading {
    acc: Vector,
    gyro: Vector,
    angle: Vector,
    dir: Basis,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SixState {
    delta_ns: i64,
    sampling: i64,
    reading: Reading,
    attributes: u32,
    pad: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ImuSample {
    sampling: i64,
    delta_ns: i64,
    acc: Vector,
    gyro: Vector,
}
const _: () = {
    assert!(size_of::<Reading>() == 72);
    assert!(size_of::<SixState>() == 0x60);
    assert!(size_of::<ImuSample>() == 0x28);
};

fn env(name: &str) -> Option<CString> {
    CString::new(std::env::var_os(name)?.as_encoded_bytes()).ok()
}
fn env_int(name: &str, default: i32) -> i32 {
    env(name).map_or(default, |s| unsafe { atoi(s.as_ptr()) })
}
fn env_float(name: &str, default: f64) -> f64 {
    env(name).map_or(default, |s| unsafe { atof(s.as_ptr()) })
}
fn parse_axes(s: &[u8]) -> Option<MotionMap> {
    let mut m = IDENTITY;
    if s.is_empty() {
        return Some(m);
    }
    let mut parts = s.split(|c| *c == b',');
    for i in 0..3 {
        let mut part = parts.next()?;
        while let Some(rest) = part.strip_prefix(b" ") {
            part = rest;
        }
        while let Some(rest) = part.strip_suffix(b" ") {
            part = rest;
        }
        let axis = match *part {
            [a] | [b'+', a] => a,
            [b'-', a] => {
                m.sign[i] = -1.;
                a
            }
            _ => return None,
        };
        let axis = match axis.to_ascii_lowercase() {
            b'x' => 0,
            b'y' => 1,
            b'z' => 2,
            _ => return None,
        };
        if m.src[..i].contains(&axis) {
            return None;
        }
        m.src[i] = axis;
    }
    if parts.next().is_some() {
        return None;
    }
    // Axial vectors also pick up the handedness of this permutation.
    let [x, y, z] = m.src;
    let odd = (x > y) ^ (x > z) ^ (y > z);
    m.det = m.sign.iter().product::<f32>() * if odd { -1. } else { 1. };
    Some(m)
}
fn axes(name: &str) -> MotionMap {
    let Some(s) = env(name) else { return IDENTITY };
    parse_axes(s.as_bytes()).unwrap_or_else(|| {
        unsafe {
            if name == "DM_IMU_AXES" {
                dm_log(
                    c"[dm] [RED] DM_IMU_AXES=%s is not like \"x,-z,y\": x,y,z".as_ptr(),
                    s.as_ptr(),
                );
            } else {
                dm_log(
                    c"[dm] [hid] DM_MOTION_AXES='%s' is not like \"x,-z,y\": using x,y,z".as_ptr(),
                    s.as_ptr(),
                );
            }
        }
        IDENTITY
    })
}
struct Settings {
    off: bool,
    map: MotionMap,
    gain: f32,
    log: bool,
    phone: i32,
}
static SETTINGS: LazyLock<Settings> = LazyLock::new(|| {
    let mut map = axes("DM_MOTION_AXES");
    if env_float("DM_MOTION_ACC_SIGN", 1.) < 0. {
        map.acc_sign = -1.;
    }
    Settings {
        off: env_int("DM_MOTION", 1) == 0,
        map,
        gain: env_float("DM_MOTION_GAIN", 0.5) as f32,
        log: env_int("DM_MOTION_LOG", 0) != 0,
        phone: match env("DM_PHONE_MOTION") {
            Some(s) if s.as_bytes() != b"auto" => i32::from(unsafe { atoi(s.as_ptr()) } != 0),
            _ => -1,
        },
    }
});
#[derive(Clone, Copy)]
struct ImuSettings {
    map: MotionMap,
    acc_sign: f64,
    gyro_sign: f64,
    noise_g: f64,
    noise_dps: f64,
    delay: [Option<u64>; 2],
}
fn delay_env(name: &CStr, default: Option<u64>) -> Option<u64> {
    let Some(s) = env(name.to_str().unwrap()).filter(|e| !e.as_bytes().is_empty()) else {
        return default;
    };
    if s.as_bytes() == b"auto" {
        return None;
    }
    let mut ms = 0_f64;
    let mut tail = 0_i8;
    if unsafe { sscanf(s.as_ptr(), c"%lf%c".as_ptr(), &mut ms, &mut tail) } == 1
        && ms >= 0.
        && ms * 1e6 <= MAX_DELAY as f64
    {
        return Some((ms * 1e6) as u64);
    }
    let desc = if default.is_some() { c"none" } else { c"auto" };
    unsafe {
        dm_log(
            c"[dm] [RED] %s=%s is neither auto nor 0 to 40 ms: %s".as_ptr(),
            name.as_ptr(),
            s.as_ptr(),
            desc.as_ptr(),
        )
    };
    default
}
fn imu_settings() -> ImuSettings {
    let (mut dps, mut mg) = (0.1, 0.05);
    if let Some(s) = env("DM_IMU_NOISE").filter(|e| !e.as_bytes().is_empty()) {
        let (mut a, mut b, mut tail) = (0_f64, 0_f64, 0_i8);
        if unsafe { sscanf(s.as_ptr(), c"%lf,%lf%c".as_ptr(), &mut a, &mut b, &mut tail) } == 2
            && (0.0..100.).contains(&a)
            && (0.0..100.).contains(&b)
        {
            (dps, mg) = (a, b);
        } else if !s.as_bytes().contains(&b',')
            && unsafe { sscanf(s.as_ptr(), c"%lf%c".as_ptr(), &mut a, &mut tail) } == 1
            && (0.0..1000.).contains(&a)
        {
            dps *= a;
            mg *= a;
        } else {
            unsafe {
                dm_log(c"[dm] [RED] DM_IMU_NOISE=%s is neither <deg/s>,<mG> nor a scale (0 to 1000): the default noise (%g deg/s, %g mG)".as_ptr(),s.as_ptr(),dps,mg)
            };
        }
    }
    let sign = |name| if env_float(name, 1.) < 0. { -1. } else { 1. };
    let cfg = ImuSettings {
        map: axes("DM_IMU_AXES"),
        acc_sign: sign("DM_IMU_ACC_SIGN"),
        gyro_sign: sign("DM_IMU_GYRO_SIGN"),
        noise_g: mg / 1000.,
        noise_dps: dps,
        delay: [
            delay_env(c"DM_SIX_DELAY", Some(0)),
            delay_env(c"DM_IMU_DELAY", None),
        ],
    };
    LOG_EVERY.store(-1, SeqCst);
    cfg
}
static IMU_SETTINGS: LazyLock<RwLock<ImuSettings>> = LazyLock::new(|| RwLock::new(imu_settings()));
#[unsafe(no_mangle)]
pub(super) extern "C" fn imu_env_reread() {
    *IMU_SETTINGS.write().unwrap_or_else(|e| e.into_inner()) = imu_settings();
}
static LOG_EVERY: AtomicI32 = AtomicI32::new(-1);
fn log_due(counter: &AtomicU64, setup: bool) -> bool {
    let mut n = LOG_EVERY.load(SeqCst);
    if n < 0 {
        n = env_int("DM_IMU_LOG", 0).max(0);
        LOG_EVERY.store(n, SeqCst);
    }
    if n == 0 {
        return false;
    }
    let i = counter.fetch_add(1, SeqCst);
    (setup && i < 8) || i.is_multiple_of(n as u64)
}

#[derive(Clone, Copy)]
struct Sample {
    time: u64,
    value: Reading,
}
const EMPTY: Sample = Sample {
    time: 0,
    value: Reading {
        acc: [0.; 3],
        gyro: [0.; 3],
        angle: [0.; 3],
        dir: [[0.; 3]; 3],
    },
};
struct Stream {
    state: Motion,
    last: u64,
    received: u64,
    logged: u64,
    ring: [Sample; RING],
    head: usize,
    count: usize,
    rest: Rest,
    lag: Lag,
}
impl Stream {
    const fn new() -> Self {
        Self {
            state: FLAT,
            last: 0,
            received: 0,
            logged: 0,
            ring: [EMPTY; RING],
            head: 0,
            count: 0,
            // Both C-layout structs contain only integers and floats.
            rest: unsafe { std::mem::zeroed() },
            lag: unsafe { std::mem::zeroed() },
        }
    }
    fn fresh(&self, now: u64) -> bool {
        self.last != 0 && now.wrapping_sub(self.received) <= STALE
    }
    fn reset(&mut self) {
        self.last = 0;
        self.count = 0;
        self.head = 0;
        self.state = FLAT;
        self.lag = Lag::default();
        self.rest = Rest::default();
    }
    fn at(&self, i: usize) -> &Sample {
        &self.ring[(self.head + i) % RING]
    }
    fn push(&mut self, time: u64, now: u64, value: Reading) {
        if self.last != 0 && now > self.last {
            self.lag.add(now - self.last);
        }
        self.last = time;
        self.received = now;
        self.ring[(self.head + self.count) % RING] = Sample { time, value };
        if self.count < RING {
            self.count += 1;
        } else {
            self.head = (self.head + 1) % RING;
        }
    }
    fn store(&mut self, time: u64, now: u64) {
        let s = self.state;
        self.push(
            time,
            now,
            Reading {
                acc: s.acc,
                gyro: s.gyro,
                angle: s.angle,
                dir: transpose(s.r),
            },
        );
    }
}
type Sensor = Mutex<Stream>;
static GC: [Sensor; DM_PLAYERS] = [const { Mutex::new(Stream::new()) }; DM_PLAYERS];
static HID: [Sensor; DM_PLAYERS] = [const { Mutex::new(Stream::new()) }; DM_PLAYERS];
static DIRECT: [Sensor; DM_PLAYERS] = [const { Mutex::new(Stream::new()) }; DM_PLAYERS];
static JOY: [[Sensor; 2]; DM_PLAYERS] =
    [const { [const { Mutex::new(Stream::new()) }; 2] }; DM_PLAYERS];
static PHONE: Sensor = Mutex::new(Stream::new());
static STICK: Sensor = Mutex::new(Stream::new());
static STICK_ON: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq)]
enum Source {
    GameController(usize),
    Hid(usize),
    Direct(usize),
    Joy(usize, usize),
    Phone,
    Stick,
}
impl Source {
    fn lock(self) -> std::sync::MutexGuard<'static, Stream> {
        let sensor = match self {
            Self::GameController(p) => &GC[p],
            Self::Hid(p) => &HID[p],
            Self::Direct(p) => &DIRECT[p],
            Self::Joy(p, s) => &JOY[p][s],
            Self::Phone => &PHONE,
            Self::Stick => &STICK,
        };
        sensor.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn timestamp(self, upto: u64) -> u64 {
        let direct = matches!(self, Self::Direct(_));
        let pinned = direct && unsafe { guest_clock_pinned() != 0 };
        let m = self.lock();
        if !m.fresh(unsafe { now_ns() }) {
            return 0;
        }
        if direct
            && (m.count == 0 || (!pinned && unsafe { guest_ns_at_host_time(m.at(0).time) } > upto))
        {
            return 0;
        }
        m.last
    }
}

// A stale GameController feed can keep reporting identical values. Prefer
// passive HID after 200 ms of disagreement, until GC movement resumes.
#[derive(Default)]
struct Arbitration {
    gc_time: u64,
    hid_time: u64,
    since: u64,
    gc_acc: Vector,
    gc_gyro: Vector,
    gc_origin: Vector,
    hid_acc: Vector,
    hid_origin: Vector,
}
static ARBITERS: LazyLock<[Mutex<Arbitration>; DM_PLAYERS]> = LazyLock::new(Default::default);
static HID_FIRST: [AtomicBool; DM_PLAYERS] = [const { AtomicBool::new(false) }; DM_PLAYERS];
fn distance(a: Vector, b: Vector) -> f32 {
    norm(from_fn(|i| a[i] - b[i]))
}
fn reset_arbiter(p: usize) {
    let mut a = ARBITERS[p].lock().unwrap_or_else(|e| e.into_inner());
    *a = Arbitration::default();
    HID_FIRST[p].store(false, Relaxed);
}
fn arbitrate(p: usize, hid: bool, acc: Vector, gyro: Vector, now: u64) {
    let mut a = ARBITERS[p].lock().unwrap_or_else(|e| e.into_inner());
    let prefer = &HID_FIRST[p];
    let stale = |time| time == 0 || now.wrapping_sub(time) > STALE;
    if !hid {
        let restart = stale(a.gc_time);
        a.gc_time = now;
        a.gc_acc = acc;
        a.gc_gyro = gyro;
        let first = prefer.load(Relaxed);
        let (speed, tilt) = if first { (0.02, 0.10) } else { (0.005, 0.05) };
        if restart || norm(gyro) >= speed || distance(acc, a.gc_origin) >= tilt {
            a.gc_origin = acc;
            a.hid_origin = a.hid_acc;
            a.since = 0;
            prefer.store(false, Relaxed);
            if !restart && first {
                unsafe {
                    dm_log(c"[dm] [hid] motion player %d: GameController motion active again; returning to GameController".as_ptr(),(p+1) as i32)
                };
            }
        }
    } else {
        let restart = stale(a.hid_time);
        a.hid_time = now;
        a.hid_acc = acc;
        if restart {
            a.hid_origin = acc;
            a.since = 0;
            prefer.store(false, Relaxed);
        } else if !stale(a.gc_time) && !prefer.load(Relaxed) {
            let moving = norm(gyro) >= 0.04 || distance(acc, a.hid_origin) >= 0.15;
            let still = norm(a.gc_gyro) < 0.005 && distance(a.gc_acc, a.gc_origin) < 0.05;
            if !(moving && still) {
                a.since = 0;
            } else if a.since == 0 {
                a.since = now;
            } else if now.saturating_sub(a.since) >= 200_000_000 {
                a.since = 0;
                prefer.store(true, Relaxed);
                unsafe {
                    dm_log(c"[dm] [hid] motion player %d: GameController motion stays static while controller HID moves; using controller HID".as_ptr(),(p+1) as i32)
                };
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(super) extern "C" fn dm_stick_motion_enabled() -> i32 {
    STICK_ON.load(SeqCst) as i32
}
#[unsafe(no_mangle)]
pub(super) extern "C" fn dm_stick_motion_set(enabled: i32) {
    let mut m = Source::Stick.lock();
    m.reset();
    STICK_ON.store(enabled != 0, SeqCst);
}
fn stick_sample() -> bool {
    let mut m = Source::Stick.lock();
    if !STICK_ON.load(SeqCst) {
        return false;
    }
    let now = unsafe { now_ns() };
    if m.last == 0 || now > m.last {
        let [x, y] = stick_motion_axes();
        let rate = |v: i32| {
            let travel = (v as f32 / DM_STICK_MAX as f32).abs().min(1.);
            let speed = ((travel - 0.15) / 0.85).max(0.);
            (std::f32::consts::PI * speed * speed).copysign(v as f32)
        };
        let dt = if m.last == 0 {
            0.
        } else {
            ((now - m.last) as f32 / 1e9).min(0.05)
        };
        let acc = m.state.acc;
        m.state
            .update(IDENTITY, acc, [-rate(y), rate(x), 0.], dt, 0.);
        m.state.acc = m.state.r[2].map(|x| -x);
        m.store(now, now);
    }
    true
}
fn correct(rest: &mut Rest, acc: Vector, rot: Vector, t: f64) -> Vector {
    rest.update(acc, rot, t);
    if rest.have == 0 {
        return rot;
    }
    let blend = ((t - rest.t_set) / 0.75).clamp(0., 1.);
    from_fn(|i| {
        let delta = rest.bias[i] - rest.from[i];
        rot[i] - (f64::from(delta).mul_add(blend, f64::from(rest.from[i])) as f32)
    })
}
unsafe fn receive(source: Source, p: usize, acc: *const f32, rot: *const f32, t: u64) {
    if p >= DM_PLAYERS || acc.is_null() || rot.is_null() {
        return;
    }
    // The input callbacks supply two independent triples, possibly unaligned.
    let (acc, mut rot) = unsafe {
        (
            acc.cast::<Vector>().read_unaligned(),
            rot.cast::<Vector>().read_unaligned(),
        )
    };
    let (kind, name) = match source {
        Source::GameController(_) => (0, c"gc"),
        Source::Phone => (1, c"phone"),
        Source::Hid(_) => (2, c"hid"),
        Source::Joy(_, 0) => (3, c"joyL"),
        Source::Joy(_, _) => (4, c"joyR"),
        _ => return,
    };
    static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    if log_due(&COUNTS[kind], false) {
        let now = unsafe { now_ns() };
        let time = if t == 0 { now } else { t };
        let [ax, ay, az] = acc.map(f64::from);
        let [x, y, z] = rot.map(f64::from);
        unsafe {
            dm_log(c"[dm] imu raw %s p%d t=%.4f (%.1f ms before arrival) acc %+.4f %+.4f %+.4f G rot %+.4f %+.4f %+.4f rad/s".as_ptr(),name.as_ptr(),(p+1) as i32,time as f64/1e9,now.wrapping_sub(time) as i64 as f64/1e6,ax,ay,az,x,y,z)
        };
    }
    if SETTINGS.off {
        return;
    }
    let now = unsafe { now_ns() };
    let t = if t == 0 { now } else { t };
    if t == 0 || t > now || now - t > STALE {
        return;
    }
    let mut m = source.lock();
    if !m.fresh(now) {
        // A first all-zero report is a missing reading. Once primed it
        // can be real free fall.
        if acc == [0.; 3] && rot == [0.; 3] {
            return;
        }
        m.reset();
    } else if t.wrapping_sub(m.last) > 100_000_000 {
        m.rest.n = 0;
        m.rest.pending = 0;
    }
    if t <= m.last {
        return;
    }
    let dt = if m.last == 0 {
        0.
    } else {
        ((t - m.last) as f64 / 1e9) as f32
    };
    let map = if kind == 0 {
        rot = correct(&mut m.rest, acc, rot, t as f64 / 1e9);
        SETTINGS.map
    } else {
        IDENTITY
    };
    m.state.update(map, acc, rot, dt, SETTINGS.gain);
    let state = m.state;
    if SETTINGS.log && p == 0 && t.wrapping_sub(m.logged) > 1_000_000_000 {
        m.logged = t;
        let label = match kind {
            0 => c"controller",
            1 => c"phone",
            _ => c"controller HID",
        };
        let [a, b, c] = state.acc.map(f64::from);
        let [x, y, z] = state.gyro.map(f64::from);
        unsafe {
            dm_log(c"[dm] [hid] motion player 1 (%s): acc %+.2f %+.2f %+.2f G, gyro %+.3f %+.3f %+.3f rev/s (flat and still should read acc 0 0 -1)".as_ptr(),label.as_ptr(),a,b,c,x,y,z)
        };
    }
    m.store(t, now);
    drop(m);
    if kind == 0 || kind == 2 {
        arbitrate(p, kind == 2, state.acc, state.gyro, now);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_motion_set(p: i32, a: *const f32, r: *const f32) {
    unsafe { receive(Source::GameController(p as usize), p as usize, a, r, 0) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_motion_set_switch(p: i32, a: *const f32, r: *const f32) {
    if p == 0 {
        unsafe { receive(Source::Phone, 0, a, r, 0) };
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_motion_set_hid(p: i32, a: *const f32, r: *const f32, t: u64) {
    if t != 0 {
        unsafe { receive(Source::Hid(p as usize), p as usize, a, r, t) };
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_motion_set_joy(p: i32, side: i32, a: *const f32, r: *const f32, t: u64) {
    let (p, side) = (p as usize, side as usize);
    if t != 0 && p < DM_PLAYERS && side < 2 {
        JOY_REPORTED[p].fetch_or(1 << side, SeqCst);
        unsafe { receive(Source::Joy(p, side), p, a, r, t) };
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_joy(p: i32, side: i32) {
    if (p as usize) < DM_PLAYERS && (side as usize) < 2 {
        Source::Joy(p as usize, side as usize).lock().last = 0;
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear(p: i32) {
    let p = p as usize;
    if p < DM_PLAYERS {
        Source::GameController(p).lock().reset();
        reset_arbiter(p);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_hid(p: i32) {
    let p = p as usize;
    if p < DM_PLAYERS {
        Source::Hid(p).lock().reset();
        reset_arbiter(p);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pad_motion(p: i32, s: *const Reading) {
    if p as usize >= DM_PLAYERS {
        return;
    }
    let source = Source::Direct(p as usize);
    if s.is_null() {
        source.lock().reset();
        return;
    }
    if SETTINGS.off {
        return;
    }
    let now = unsafe { now_ns() };
    let mut m = source.lock();
    if !m.fresh(now) {
        m.reset();
    }
    m.push(now, now, unsafe { s.read_unaligned() });
}

fn candidates(p: usize) -> u32 {
    if p == 0 {
        1 | merged_players()
    } else if p < DM_PLAYERS {
        1 << p
    } else {
        0
    }
}
fn pick_source(p: usize, upto: u64) -> Option<Source> {
    if p >= DM_PLAYERS {
        return None;
    }
    if p == 0 && STICK_ON.load(SeqCst) && stick_sample() {
        return Some(Source::Stick);
    }
    if SETTINGS.off {
        return None;
    }
    if p == 0 && SETTINGS.phone > 0 {
        return (Source::Phone.timestamp(upto) != 0).then_some(Source::Phone);
    }
    let mask = candidates(p);
    let (mut best, mut newest) = (None, 0);
    for (i, hid) in HID_FIRST.iter().enumerate() {
        if mask >> i & 1 == 0 {
            continue;
        }
        let mut source = Source::GameController(i);
        let mut other = Source::Hid(i);
        if hid.load(Relaxed) {
            std::mem::swap(&mut source, &mut other);
        }
        let mut t = source.timestamp(upto);
        if t == 0 {
            source = other;
            t = source.timestamp(upto);
            let direct = Source::Direct(i);
            let d = direct.timestamp(upto);
            if d != 0 && d >= t {
                t = d;
                source = direct;
            }
        }
        if t > newest {
            newest = t;
            best = Some(source);
        }
    }
    if best.is_none() && p == 0 && SETTINGS.phone < 0 && Source::Phone.timestamp(upto) != 0 {
        return Some(Source::Phone);
    }
    best
}
fn npad(h: u32) -> u32 {
    (h >> 8) & 255
}
fn connected(h: u32) -> bool {
    let idx = h & 255;
    h >> 24 == 0
        && (3..=7).contains(&idx)
        && h >> 16 <= 2
        && style_of(npad(h)) >> (idx - 3) & 1 != 0
}
fn style_index(style: u32) -> u32 {
    let masks = [
        STYLE_FULLKEY | 32,
        STYLE_HANDHELD,
        STYLE_JOYDUAL | STYLE_JOYDUAL2,
        STYLE_JOYLEFT | STYLE_JOYLEFT2,
        STYLE_JOYRIGHT | STYLE_JOYRIGHT2,
    ];
    masks
        .iter()
        .position(|m| style & m != 0)
        .map_or(0, |i| i as u32 + 3)
}
struct Route {
    h: u32,
    pad: NpadRef,
    player: usize,
}
impl Route {
    fn new(h: u32) -> Self {
        let id = npad(h);
        let pad = npad_resolve(id);
        let player = if pad.kind >= KIND_DUAL {
            pad.pad
        } else {
            player_of(id)
        } as usize;
        Self { h, pad, player }
    }
    fn shake(&self, time: u64) -> Option<u64> {
        if self.pad.kind >= KIND_DUAL {
            return None;
        }
        let mask = candidates(self.player);
        for i in 0..DM_PLAYERS {
            if mask >> i & 1 == 0 {
                continue;
            }
            let t = SHAKE_T0[i].load(SeqCst);
            if time >= t && time < SHAKE_END[i].load(SeqCst) {
                return Some(time - t);
            }
        }
        None
    }
    fn stream(&self, upto: u64) -> Option<Source> {
        let p = self.player;
        if p >= DM_PLAYERS {
            return None;
        }
        let dev = ((self.h >> 16) & 1) as usize;
        let paired = |q: usize| JOY_PAIRED[q].load(SeqCst) != 0;
        let quiet = |q: usize, side: usize| {
            JOY_REPORTED[q].load(SeqCst) & JOY_SIDES[q].load(SeqCst) & (1 << side) != 0
        };
        if self.pad.kind >= KIND_DUAL {
            let side = match self.pad.kind {
                KIND_LEFT => 0,
                KIND_RIGHT => 1,
                _ => dev,
            };
            if side != dev && JOY_SIDES[p].load(SeqCst) != 3 && paired(p) {
                return None;
            }
            if !SETTINGS.off {
                let source = Source::Joy(p, side);
                if source.timestamp(upto) != 0 {
                    return Some(source);
                }
                if quiet(p, side) {
                    return None;
                }
            }
        } else if kind_style(self.pad, npad(self.h)) == STYLE_JOYDUAL {
            if SETTINGS.off {
                return None;
            }
            let mask = candidates(p);
            for (q, sides) in JOY_SIDES.iter().enumerate() {
                if mask >> q & 1 == 0 || !joy_active(q as i32) {
                    continue;
                }
                let sides = sides.load(SeqCst);
                let side = if sides == 3 {
                    dev
                } else {
                    usize::from(sides == 2)
                };
                if side != dev && paired(q) {
                    return None;
                }
                let source = Source::Joy(q, side);
                if source.timestamp(upto) != 0 {
                    return Some(source);
                }
                // A quiet attached half must not jump into the coordinate
                // frame of the pad's merged (possibly sideways) sensor.
                if quiet(q, side) {
                    return None;
                }
            }
        }
        pick_source(p, upto)
    }
}

// Keep independent high-water marks for the two SDK readers. Guest time
// can briefly go backwards when a second reader gets preempted. A rewind
// of more than a second indicates an actual clock reset.
struct Mark {
    key: AtomicU32,
    tick: AtomicI64,
    delay: AtomicU64,
    when: AtomicU64,
}
impl Mark {
    const fn new() -> Self {
        Self {
            key: AtomicU32::new(0),
            tick: AtomicI64::new(0),
            delay: AtomicU64::new(0),
            when: AtomicU64::new(0),
        }
    }
    fn find(h: u32, imu: bool) -> Option<&'static Self> {
        static MARKS: [[Mark; 64]; 2] = [const { [const { Mark::new() }; 64] }; 2];
        let key = h | 1 << 31;
        let table = &MARKS[imu as usize];
        let start = h.wrapping_mul(2654435761) as usize % table.len();
        table[start..].iter().chain(&table[..start]).find(|m| {
            let k = m.key.load(SeqCst);
            k == key
                || (k == 0
                    && m.key
                        .compare_exchange(0, key, SeqCst, SeqCst)
                        .err()
                        .is_none_or(|k| k == key))
        })
    }
    fn tick(&self, now: i64) -> i64 {
        let mut prev = self.tick.load(SeqCst);
        loop {
            if prev >= now && prev - now <= 200 {
                return prev;
            }
            match self.tick.compare_exchange_weak(prev, now, SeqCst, SeqCst) {
                Ok(_) => return now,
                Err(n) => prev = n,
            }
        }
    }
    fn delay(&self, target: u64, now: u64) -> u64 {
        let previous = self.delay.load(SeqCst);
        let when = self.when.load(SeqCst);
        let elapsed = now.wrapping_sub(when);
        // Slew by at most 5% of elapsed time, so a change of source
        // latency cannot replay or skip ticks.
        let delay = if when != 0 && elapsed <= 1_000_000_000 {
            let step = elapsed / 20;
            target.clamp(previous.saturating_sub(step), previous + step)
        } else {
            target
        };
        self.delay.store(delay, SeqCst);
        self.when.store(now.max(1), SeqCst);
        delay
    }
}
struct Reader {
    route: Route,
    mark: Option<&'static Mark>,
    imu: bool,
    tick: i64,
}
impl Reader {
    fn new(h: u32, imu: bool) -> Self {
        let now = (unsafe { guest_ns() } / PERIOD) as i64;
        let mark = Mark::find(h, imu);
        Self {
            route: Route::new(h),
            mark,
            imu,
            tick: mark.map_or(now, |m| m.tick(now)),
        }
    }
    fn snapshot<'a>(
        &self,
        first: i64,
        buffer: &'a mut [Sample; RING],
        cfg: Option<ImuSettings>,
    ) -> History<'a> {
        let now = unsafe { guest_ns() } / PERIOD * PERIOD;
        let Some(source) = self.route.stream(now) else {
            return History::default();
        };
        let cfg = cfg.unwrap_or_else(|| *IMU_SETTINGS.read().unwrap_or_else(|e| e.into_inner()));
        let from = (first.max(0) as u64 * PERIOD).saturating_sub(MAX_DELAY);
        let pinned = unsafe { guest_clock_pinned() != 0 };
        let m = source.lock();
        if !m.fresh(unsafe { now_ns() }) || m.count == 0 {
            return History::default();
        }
        let lag = m.lag.delay;
        let mut start = m.count - 1;
        // Retain one older sample to bracket the beginning of the window.
        while !pinned && start > 0 && unsafe { guest_ns_at_host_time(m.at(start).time) } > from {
            start -= 1;
        }
        let samples = &mut buffer[..m.count - start];
        for (i, s) in samples.iter_mut().enumerate() {
            *s = *m.at(start + i);
        }
        drop(m);
        for s in &mut *samples {
            s.time = unsafe { guest_ns_at_host_time(s.time) };
        }
        let (target, when) = if unsafe { guest_clock_pinned() } != 0 {
            (0, 0)
        } else {
            (cfg.delay[self.imu as usize].unwrap_or(lag), unsafe {
                guest_ns()
            })
        };
        let delay = self.mark.map_or(target, |m| m.delay(target, when));
        for s in &mut *samples {
            s.time = s.time.wrapping_add(delay);
        }
        History {
            samples,
            delay,
            direct: matches!(source, Source::Direct(_)),
        }
    }
}
thread_local! {
    static HISTORY:RefCell<[Sample;RING]>=const{RefCell::new([EMPTY;RING])};
}
#[derive(Default)]
struct History<'a> {
    samples: &'a [Sample],
    delay: u64,
    direct: bool,
}
impl History<'_> {
    fn label(&self) -> *const c_char {
        if self.samples.is_empty() {
            c"synthetic".as_ptr()
        } else {
            c"live".as_ptr()
        }
    }
    fn interpolate(&self, t: u64) -> (Reading, bool) {
        let samples = self.samples;
        if t <= samples[0].time {
            return (samples[0].value, true);
        }
        let last = &samples[samples.len() - 1];
        if t >= last.time {
            return (last.value, true);
        }
        let i = samples.partition_point(|s| s.time <= t);
        let (a, b) = (&samples[i - 1], &samples[i]);
        let delta = b.time - a.time;
        let f = ((t - a.time) as f64 / delta as f64) as f32;
        let (a, b) = (&a.value, &b.value);
        let blend =
            |x: Vector, y: Vector| -> Vector { from_fn(|i| (y[i] - x[i]).mul_add(f, x[i])) };
        let same = a.acc.map(f32::to_bits) == b.acc.map(f32::to_bits)
            && a.gyro.map(f32::to_bits) == b.gyro.map(f32::to_bits);
        let mut dir = if f < 0.5 { a.dir } else { b.dir };
        // At large time gaps or a nearly antipodal pair, interpolation
        // can lose an axis. In that case keep the nearer rotation.
        if delta <= 50_000_000 {
            let matrix = from_fn(|i| blend(a.dir[i], b.dir[i]));
            if !transpose(matrix).iter().any(|&v| dot(v, v) < 0.25) {
                dir = orthonormalize(matrix);
            }
        }
        (
            Reading {
                acc: blend(a.acc, b.acc),
                gyro: blend(a.gyro, b.gyro),
                angle: blend(a.angle, b.angle),
                dir,
            },
            same,
        )
    }
    fn state(&self, route: &Route, tick: i64) -> (SixState, bool) {
        let t = (tick as u64).wrapping_mul(PERIOD);
        let shake = route
            .shake(t)
            .map(|elapsed| TAU * SHAKE_HZ * elapsed as f64 / 1e9);
        let (reading, held) = if !(self.samples.is_empty() || self.direct && shake.is_some()) {
            let (mut reading, held) = self.interpolate(t);
            if let Some(phase) = shake {
                reading.acc[0] += (3. * phase.sin()) as f32;
            }
            (reading, held)
        } else {
            let mut reading = Reading {
                acc: [0., 0., -1.],
                ..Reading::default()
            };
            let mut yaw = 0.;
            if let Some(phase) = shake {
                reading.acc[0] = (3. * phase.sin()) as f32;
                reading.gyro[2] = (1.5 * phase.sin()) as f32;
                yaw = 1.5 / (TAU * SHAKE_HZ) * (1. - phase.cos());
                reading.angle[2] = yaw as f32;
            }
            let (sn, c) = (TAU * yaw).sin_cos();
            reading.dir = [
                [c as f32, sn as f32, 0.],
                [-sn as f32, c as f32, 0.],
                [0., 0., 1.],
            ];
            (reading, false)
        };
        (
            SixState {
                delta_ns: PERIOD as i64,
                sampling: tick,
                reading,
                attributes: 1,
                pad: 0,
            },
            held,
        )
    }
}

unsafe extern "C" fn six_states(out: *mut SixState, n: i32, h: *const u32) -> i32 {
    if out.is_null() || n <= 0 {
        return 0;
    }
    let h = unsafe { h.read_unaligned() };
    if !connected(h) {
        unsafe {
            out.cast::<u8>()
                .write_bytes(0, n as usize * size_of::<SixState>())
        };
        static DISCONNECTED: AtomicU64 = AtomicU64::new(0);
        if log_due(&DISCONNECTED, false) {
            unsafe {
                dm_log(
                    c"[dm] six out h=%#x n=%d disconnected (style %#x)".as_ptr(),
                    h,
                    n,
                    style_of(npad(h)),
                )
            };
        }
        return 0;
    }
    let reader = Reader::new(h, false);
    let first = reader.tick - i64::from(n) + 1;
    HISTORY.with_borrow_mut(|buffer|{
        let history=reader.snapshot(first,buffer,None);
        let mut held=0;
        for i in 0..n{
            let (s,repeat)=history.state(&reader.route,reader.tick-i64::from(i));
            unsafe{out.add(i as usize).write_unaligned(s)};
            held+=i32::from(repeat);
        }
        static COUNT:AtomicU64=AtomicU64::new(0);
        if log_due(&COUNT,false){
            let sample=unsafe{out.read_unaligned()}.reading;
            let [a,b,c]=sample.acc.map(f64::from);
            let [x,y,z]=sample.gyro.map(f64::from);
            let [u,v,w]=sample.angle.map(f64::from);
            let [[xx,xy,xz],[yx,yy,yz],[zx,zy,zz]]=sample.dir.map(|v|v.map(f64::from));
            unsafe{dm_log(c"[dm] six out h=%#x n=%d s=%lld..%lld acc %+.3f %+.3f %+.3f G gyro %+.3f %+.3f %+.3f rev/s ang %+.3f %+.3f %+.3f rev dir (%+.3f,%+.3f,%+.3f) (%+.3f,%+.3f,%+.3f) (%+.3f,%+.3f,%+.3f) %s (%d held, delay %.1f ms)".as_ptr(),
                h,n,first,reader.tick,a,b,c,x,y,z,u,v,w,xx,xy,xz,yx,yy,yz,zx,zy,zz,history.label(),held,history.delay as f64/1e6)};
        }
    });
    n
}
unsafe extern "C" fn six_state(out: *mut SixState, h: *const u32) {
    unsafe { six_states(out, 1, h) };
}
unsafe extern "C" fn six_rest(h: *const u32) -> u32 {
    if h.is_null() {
        return 1;
    }
    let h = unsafe { h.read_unaligned() };
    if !connected(h) {
        return 1;
    }
    let route = Route::new(h);
    let now = unsafe { guest_ns() };
    if route.shake(now).is_some() {
        return 0;
    }
    let Some(source) = route.stream(now) else {
        return 1;
    };
    let m = source.lock();
    if !m.fresh(unsafe { now_ns() }) || m.count == 0 {
        return 1;
    }
    let gyro = m.at(m.count - 1).value.gyro;
    u32::from(dot(gyro, gyro) < 0.0001)
}
unsafe extern "C" fn six_handles(out: *mut u32, n: i32, id: *const u32, style: u32) -> i32 {
    let id = unsafe { id.read_unaligned() } & 255;
    let active = style_of(id);
    let mut index = style_index(style & active);
    if index == 0 {
        index = style_index(style);
    }
    let mut k = 0;
    let mut handles = [0_u32; 2];
    if index != 0 && !out.is_null() && n > 0 {
        let dual = index < 6 && style & (STYLE_HANDHELD | STYLE_JOYDUAL | STYLE_JOYDUAL2) != 0;
        k = n.min(if dual { 2 } else { 1 });
        for (i, h) in handles[..k as usize].iter_mut().enumerate() {
            *h = index | id << 8 | (i as u32 + u32::from(index == 7)) << 16;
            unsafe { out.add(i).write_unaligned(*h) };
        }
    }
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if log_due(&COUNT, true) {
        let fmt = match k {
            2 => c"[dm] six handles id=%#x style=%#x (active=%#x) n=%d -> k=%d [%#x, %#x]",
            1 => c"[dm] six handles id=%#x style=%#x (active=%#x) n=%d -> k=%d [%#x]",
            _ => c"[dm] six handles id=%#x style=%#x (active=%#x) n=%d -> k=%d",
        };
        unsafe {
            dm_log(
                fmt.as_ptr(),
                id,
                style,
                active,
                n,
                k,
                handles[0],
                handles[1],
            )
        };
    }
    k
}
// Noise is deterministic for (tick, device, channel), including across
// overlapping requests. Live samples only need dither on held ticks.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9e3779b97f4a7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}
fn gaussian(tick: i64, device: u32, channel: usize) -> f64 {
    let h = mix(((tick as u64) * 6 + channel as u64) ^ mix(device.into()));
    const INV: f64 = 1. / 9007199254740992.;
    let u1 = ((h >> 11) + 1) as f64 * INV;
    let u2 = (mix(h) >> 11) as f64 * INV;
    (-2. * u1.ln()).sqrt() * (TAU * u2).cos()
}
impl ImuSettings {
    fn convert(&self, s: SixState, device: u32, scale: f64) -> ImuSample {
        let tick = s.sampling;
        let noise = |magnitude: f64, channel: usize| {
            if magnitude > 0. {
                magnitude * gaussian(tick, device, channel)
            } else {
                0.
            }
        };
        let acc: Vector = from_fn(|i| {
            let a = f64::from(s.reading.acc[i]) + noise(scale * self.noise_g, i);
            (self.acc_sign * a * 9.80665) as f32
        });
        let gyro: Vector = from_fn(|i| {
            let g = f64::from(s.reading.gyro[i]) + noise(scale * self.noise_dps / 360., i + 3);
            (self.gyro_sign * g * TAU) as f32
        });
        let apply =
            |v: Vector, k: f32| from_fn(|i| self.map.sign[i] * v[self.map.src[i] as usize] * k);
        ImuSample {
            sampling: tick + 1,
            delta_ns: PERIOD as i64,
            acc: apply(acc, 1.),
            gyro: apply(gyro, self.map.det),
        }
    }
}
// The IMU accepts a null buffer. Samples go directly to the caller's
// output, so the address does not have to survive this call.
static IMU_ON: AtomicBool = AtomicBool::new(false);
extern "C" fn imu_enable(_: *mut c_void, _: u64) -> u32 {
    if IMU_ON.swap(true, SeqCst) {
        0x2908ca
    } else {
        0
    }
}
extern "C" fn imu_disable() -> u32 {
    IMU_ON.store(false, SeqCst);
    0
}
extern "C" fn imu_is() -> i32 {
    i32::from(IMU_ON.load(SeqCst))
}
unsafe extern "C" fn imu_samples(out: *mut c_void, n: i32, h: u32) -> i32 {
    let cfg = *IMU_SETTINGS.read().unwrap_or_else(|e| e.into_inner());
    if out.is_null() || n <= 0 || sensor_slot(None, h).is_err() || !connected(h) || imu_is() == 0 {
        return 0;
    }
    let out = out.cast::<ImuSample>();
    let reader = Reader::new(h, true);
    let n = i64::from(n.min(16)).min(reader.tick + 1);
    let first = reader.tick - n + 1;
    HISTORY.with_borrow_mut(|buffer|{
        let history=reader.snapshot(first,buffer,Some(cfg));
        let mut held=0;
        for i in 0..n{
            let (s,repeat)=history.state(&reader.route,first+i);
            let scale=if history.samples.is_empty(){1.}else if repeat{0.1}else{0.};
            let sample=cfg.convert(s,(h>>8)&0xffff,scale);
            unsafe{out.add(i as usize).write_unaligned(sample)};
            held+=i32::from(repeat);
        }
        static COUNT:AtomicU64=AtomicU64::new(0);
        if log_due(&COUNT,false){
            let sample=unsafe{out.add(n as usize-1).read_unaligned()};
            let [a,b,c]=sample.acc.map(f64::from);
            let [x,y,z]=sample.gyro.map(f64::from);
            unsafe{dm_log(c"[dm] imu out h=%#x k=%lld s=%lld..%lld acc %+.4f %+.4f %+.4f m/s2 gyro %+.4f %+.4f %+.4f rad/s %s (%d held, delay %.1f ms)".as_ptr(),
                h,n,first+1,reader.tick+1,a,b,c,x,y,z,history.label(),held,history.delay as f64/1e6)};
        }
    });
    n as i32
}

const CAL_SIZE: usize = 0x744;
type Calibration = [u8; CAL_SIZE];
const SENSORS: usize = 10 * 2;
static CAL: Mutex<[Option<Calibration>; SENSORS]> = Mutex::new([None; SENSORS]);
static PASS: [AtomicBool; SENSORS] = [const { AtomicBool::new(false) }; SENSORS];
pub(super) fn reset_motion() {
    for flag in &PASS {
        flag.store(false, Relaxed);
    }
    dm_stick_motion_set(0);
}
fn sensor_slot(name: Option<&CStr>, h: u32) -> Result<usize, u32> {
    let slot = npad_id_slot(npad(h));
    let dev = (h >> 16) & 255;
    let code = if slot < 0 {
        0x58aca_u32
    } else if dev > 2 {
        0xd6ca
    } else {
        // The SDK can address a full-key sensor as device 0 or 2.
        return Ok(slot as usize * 2 + usize::from(dev == 1));
    };
    if let Some(name) = name {
        unsafe {
            dm_log(
                c"[dm] [RED] hid %s: six-axis handle %#x refused (%#x)".as_ptr(),
                name.as_ptr(),
                h,
                code,
            )
        };
    }
    Err(code)
}
unsafe extern "C" fn pass_on(h: *const u32, on: u32) -> u32 {
    match sensor_slot(Some(c"EnableSixAxisSensorPassthrough"), unsafe {
        h.read_unaligned()
    }) {
        Ok(i) => {
            PASS[i].store(on & 1 != 0, Relaxed);
            0
        }
        Err(code) => code,
    }
}
unsafe extern "C" fn pass_enabled(h: *const u32) -> u32 {
    sensor_slot(Some(c"IsSixAxisSensorPassthroughEnabled"), unsafe {
        h.read_unaligned()
    })
    .is_ok_and(|i| PASS[i].load(Relaxed)) as u32
}
unsafe extern "C" fn load_cal(out: *mut c_void, h: *const u32) -> u32 {
    let h = unsafe { h.read_unaligned() };
    let i = match sensor_slot(Some(c"LoadSixAxisSensorCalibrationParameter"), h) {
        Ok(i) => i,
        Err(code) => return code,
    };
    let known = match Route::new(h).stream(unsafe { guest_ns() }) {
        Some(source @ Source::GameController(_)) => source.lock().rest.have != 0,
        _ => true,
    };
    let cal = CAL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bytes) = &cal[i] {
        unsafe {
            out.cast::<u8>()
                .copy_from_nonoverlapping(bytes.as_ptr(), CAL_SIZE)
        };
        0
    } else {
        unsafe { out.cast::<u8>().write_bytes(0, CAL_SIZE) };
        if known { 0 } else { 0xd8ca }
    }
}
unsafe extern "C" fn store_cal(h: *const u32, input: *const c_void) -> u32 {
    let i = match sensor_slot(Some(c"StoreSixAxisSensorCalibrationParameter"), unsafe {
        h.read_unaligned()
    }) {
        Ok(i) => i,
        Err(code) => return code,
    };
    CAL.lock().unwrap_or_else(|e| e.into_inner())[i] =
        Some(unsafe { input.cast::<Calibration>().read_unaligned() });
    0
}
#[repr(C)]
struct IcHalf {
    range: f32,
    offset_min: Vector,
    offset_max: Vector,
    scale_min: Basis,
    scale_max: Basis,
}
impl IcHalf {
    const fn new(range: f32, bound: f32) -> Self {
        Self {
            range,
            offset_min: [-bound; 3],
            offset_max: [bound; 3],
            scale_min: [
                [0.95, -0.003, -0.003],
                [-0.003, 0.95, -0.003],
                [-0.003, -0.003, 0.95],
            ],
            scale_max: [
                [1.05, 0.003, 0.003],
                [0.003, 1.05, 0.003],
                [0.003, 0.003, 1.05],
            ],
        }
    }
}
unsafe extern "C" fn ic_info(out: *mut c_void, h: *const u32) -> u32 {
    if let Err(code) = sensor_slot(Some(c"GetSixAxisSensorIcInformation"), unsafe {
        h.read_unaligned()
    }) {
        return code;
    }
    const _: () = assert!(size_of::<[IcHalf; 2]>() == 0xc8);
    const INFO: [IcHalf; 2] = [IcHalf::new(2000., 10.), IcHalf::new(8., 0.0612)];
    unsafe { out.cast::<[IcHalf; 2]>().write_unaligned(INFO) };
    0
}

unsafe extern "C" fn start(h: *const u32) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if log_due(&COUNT, true) {
        let h = if h.is_null() {
            0
        } else {
            unsafe { h.read_unaligned() }
        };
        unsafe {
            dm_log(
                c"[dm] six start h=%#x (connected=%d)".as_ptr(),
                h,
                connected(h) as i32,
            )
        };
    }
}
unsafe extern "C" fn stop(h: *const u32) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if log_due(&COUNT, true) {
        let h = if h.is_null() {
            0
        } else {
            unsafe { h.read_unaligned() }
        };
        unsafe { dm_log(c"[dm] six stop h=%#x".as_ptr(), h) };
    }
}
unsafe extern "C" fn gyro_set(h: *const u32, m: *const i32) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if log_due(&COUNT, true) {
        let h = if h.is_null() {
            0
        } else {
            unsafe { h.read_unaligned() }
        };
        let m = if m.is_null() {
            -1
        } else {
            unsafe { m.read_unaligned() }
        };
        unsafe { dm_log(c"[dm] six zerodrift h=%#x mode=%d".as_ptr(), h, m) };
    }
}
unsafe extern "C" fn fusion_get(a: *mut f32, b: *mut f32, _: *const u32) {
    unsafe {
        a.write_unaligned(0.);
        b.write_unaligned(0.);
    }
}
extern "C" fn fusion_set(_: *const u32, _: f32, _: f32) {}
extern "C" fn fusion_enable(_: *const u32, _: u32) {}
extern "C" fn gyro_get(_: *const u32) -> i32 {
    1
}
// These SDK calls acknowledge sensors the host does not expose, as in
// nxnative. They must leave the actual Npad sensors and IMU state alone.
extern "C" fn empty() {}
extern "C" fn acknowledge(_: *const u32) {}
extern "C" fn absent(_: *const u32) -> u32 {
    0
}
unsafe extern "C" fn console_handle(out: *mut u32) {
    if !out.is_null() {
        unsafe { out.write_unaligned(0x13) };
    }
}
extern "C" fn seven_init(_: *mut c_void, _: usize) -> u32 {
    0
}
extern "C" fn seven_ok() -> u32 {
    0
}
extern "C" fn seven_states(_: *mut c_void, _: i32) -> i32 {
    0
}
extern "C" fn seven_rest() -> u32 {
    1
}
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_hid_motion_services: [Entry; 37] = [
    service!(c"_ZN2nn3hid23GetSixAxisSensorHandlesEPNS0_19SixAxisSensorHandleEiRKjNS_4util10BitFlagSetILi32ENS0_12NpadStyleTagEEE", c"six-axis sensor handles: two for handheld / dual Joy-Cons, one otherwise", six_handles(*mut u32, i32, *const u32, u32) -> i32),
    service!(c"_ZN2nn3hid18StartSixAxisSensorERKNS0_19SixAxisSensorHandleE", c"six-axis sensor; always sampling on the host", start(*const u32)),
    service!(c"_ZN2nn3hid13EnableNpadImuEPvm", c"npad IMU on with the game's buffer; no hid service writes it", imu_enable(*mut c_void, u64) -> u32),
    service!(c"_ZN2nn3hid14DisableNpadImuEv", c"npad IMU off", imu_disable() -> u32),
    service!(c"_ZN2nn3hid16IsNpadImuEnabledEv", c"npad IMU state as the host keeps it", imu_is() -> i32),
    service!(c"_ZN2nn3hid17GetNpadImuSamplesEPNS0_13NpadImuSampleEiNS0_13NpadImuHandleE", c"npad IMU samples: the device's six-axis state at the newest 5 ms ticks, oldest first", imu_samples(*mut c_void, i32, u32) -> i32),
    service!(c"_ZN2nn3hid29GetSixAxisSensorIcInformationEPNS0_26SixAxisSensorIcInformationERKNS0_19SixAxisSensorHandleE", c"six-axis sensor IC: 2000 deg/s, 8 G (bounds as yuzu's)", ic_info(*mut c_void, *const u32) -> u32),
    service!(c"_ZN2nn3hid34IsSixAxisSensorDeviceNewlyAssignedERKNS0_19SixAxisSensorHandleE", c"six-axis device newly assigned: no", absent(*const u32) -> u32),
    service!(c"_ZN2nn3hid39ResetIsSixAxisSensorDeviceNewlyAssignedERKNS0_19SixAxisSensorHandleE", c"six-axis device newly assigned: nothing to clear", acknowledge(*const u32)),
    service!(c"_ZN2nn3hid37LoadSixAxisSensorCalibrationParameterEPNS0_33SixAxisSensorCalibrationParameterERKNS0_19SixAxisSensorHandleE", c"six-axis calibration: what the game stored this run, else zero bias for a sensor whose offset is taken off (else none)", load_cal(*mut c_void, *const u32) -> u32),
    service!(c"_ZN2nn3hid38StoreSixAxisSensorCalibrationParameterERKNS0_19SixAxisSensorHandleERKNS0_33SixAxisSensorCalibrationParameterE", c"six-axis calibration: kept for the run", store_cal(*const u32, *const c_void) -> u32),
    service!(c"_ZN2nn3hid22GetSixAxisSensorStatesEPNS0_18SixAxisSensorStateEiRKNS0_19SixAxisSensorHandleE", c"six-axis sensor states: every requested entry, newest first", six_states(*mut SixState, i32, *const u32) -> i32),
    service!(c"_ZN2nn3hid17StopSixAxisSensorERKNS0_19SixAxisSensorHandleE", c"six-axis sensor; always sampling on the host", stop(*const u32)),
    service!(c"_ZN2nn3hid21GetSixAxisSensorStateEPNS0_18SixAxisSensorStateERKNS0_19SixAxisSensorHandleE", c"six-axis sensor current state", six_state(*mut SixState, *const u32)),
    service!(c"_ZN2nn3hid21IsSixAxisSensorAtRestERKNS0_19SixAxisSensorHandleE", c"physical motion or the simulated shake determines rest", six_rest(*const u32) -> u32),
    service!(c"_ZN2nn3hid30InitializeConsoleSixAxisSensorEv", c"initialize the console's built-in motion sensor; not provided by the host", empty()),
    service!(c"_ZN2nn3hid22GetSixAxisSensorHandleEPNS0_26ConsoleSixAxisSensorHandleE", c"return the console's built-in motion sensor handle (0x13)", console_handle(*mut u32)),
    service!(c"_ZN2nn3hid18StartSixAxisSensorERKNS0_26ConsoleSixAxisSensorHandleE", c"start the console's built-in motion sensor; not provided by the host", acknowledge(*const u32)),
    service!(c"_ZN2nn3hid17StopSixAxisSensorERKNS0_26ConsoleSixAxisSensorHandleE", c"stop the console's built-in motion sensor; not provided by the host", acknowledge(*const u32)),
    service!(c"_ZN2nn3hid28InitializeSevenSixAxisSensorEPvm", c"console six-axis sensor initialization; not provided by the host", seven_init(*mut c_void, usize) -> u32),
    service!(c"_ZN2nn3hid26FinalizeSevenSixAxisSensorEv", c"console six-axis sensor", seven_ok() -> u32),
    service!(c"_ZN2nn3hid23StartSevenSixAxisSensorEv", c"console six-axis sensor; not provided by the host", seven_ok() -> u32),
    service!(c"_ZN2nn3hid22StopSevenSixAxisSensorEv", c"console six-axis sensor", seven_ok() -> u32),
    service!(c"_ZN2nn3hid32ResetSevenSixAxisSensorTimestampEv", c"console six-axis sensor timestamp", empty()),
    service!(c"_ZN2nn3hid27GetSevenSixAxisSensorStatesEPNS0_23SevenSixAxisSensorStateEi", c"console six-axis sensor states: 0 entries", seven_states(*mut c_void, i32) -> i32),
    service!(c"_ZN2nn3hid26IsSevenSixAxisSensorAtRestEv", c"console six-axis sensor at rest: yes (Super Mario Odyssey)", seven_rest() -> u32),
    service!(c"_ZN2nn3hid20FinalizeSensorFusionEv", c"end of sensor fusion (SDK 22): the host keeps no IMU state to disable", empty()),
    service!(c"_ZN2nn3hid25EnableSixAxisSensorFusionERKNS0_19SixAxisSensorHandleEb", c"six-axis sensor fusion; ignored by the host", fusion_enable(*const u32, u32)),
    service!(c"_ZN2nn3hid28IsSixAxisSensorFusionEnabledERKNS0_19SixAxisSensorHandleE", c"six-axis sensor fusion: off", absent(*const u32) -> u32),
    service!(c"_ZN2nn3hid30EnableSixAxisSensorPassthroughERKNS0_19SixAxisSensorHandleEb", c"six-axis unaltered passthrough: kept; the host has no user calibration to leave out", pass_on(*const u32, u32) -> u32),
    service!(c"_ZN2nn3hid33IsSixAxisSensorPassthroughEnabledERKNS0_19SixAxisSensorHandleE", c"six-axis unaltered passthrough: as the game last set it", pass_enabled(*const u32) -> u32),
    service!(c"_ZN2nn3hid25GetGyroscopeZeroDriftModeERKNS0_19SixAxisSensorHandleE", c"gyroscope zero-drift mode: standard", gyro_get(*const u32) -> i32),
    service!(c"_ZN2nn3hid25SetGyroscopeZeroDriftModeERKNS0_19SixAxisSensorHandleERKNS0_22GyroscopeZeroDriftModeE", c"gyroscope zero-drift mode; ignored by the host", gyro_set(*const u32, *const i32)),
    service!(c"_ZN2nn3hid32GetSixAxisSensorFusionParametersEPfS1_RKNS0_19SixAxisSensorHandleE", c"six-axis sensor fusion parameters: 0", fusion_get(*mut f32, *mut f32, *const u32)),
    service!(c"_ZN2nn3hid32SetSixAxisSensorFusionParametersERKNS0_19SixAxisSensorHandleEff", c"six-axis sensor fusion parameters; ignored by the host", fusion_set(*const u32, f32, f32)),
    service!(c"_ZN2nn3hid34ResetSixAxisSensorFusionParametersERKNS0_19SixAxisSensorHandleE", c"six-axis sensor fusion parameters; ignored by the host", acknowledge(*const u32)),
    service!(c"_ZN2nn3hid41IsFirmwareUpdateAvailableForSixAxisSensorERKNS0_19SixAxisSensorHandleE", c"six-axis sensor firmware update: none", absent(*const u32) -> u32),
];
