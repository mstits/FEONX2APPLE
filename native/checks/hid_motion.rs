// SPDX-License-Identifier: MIT
//! Exercise the registered motion handlers with synthetic reports. Both hosts
//! also compare long rotations against the pinned motion_fusion.h functions.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const SENSOR: u32 = 3;
const DM_BTN_SHAKE: u64 = 1 << 63;
const PERIOD: u64 = 5_000_000;
const CAL_SIZE: usize = 0x744;
const EPSILON: f32 = 1e-5;

type Vector = [f32; 3];
const ZERO: Vector = [0.; 3];
const FLAT: Vector = [0., 0., -1.];

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Direct {
    acc: Vector,
    gyro: Vector,
    angle: Vector,
    dir: [Vector; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct SixAxisState {
    delta_ns: i64,
    sampling: i64,
    sample: Direct,
    attributes: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NpadImuSample {
    sampling: i64,
    delta_ns: i64,
    acc: Vector,
    gyro: Vector,
}

#[repr(C)]
struct MotionMap {
    src: [i32; 3],
    sign: Vector,
    acc_sign: f32,
    det: f32,
}

#[repr(C)]
#[derive(Default)]
struct MotionState {
    rotation: [Vector; 3],
    angle: Vector,
    acc: Vector,
    gyro: Vector,
    primed: i32,
}

const _: () = {
    assert!(size_of::<Direct>() == 72);
    assert!(size_of::<SixAxisState>() == 96);
    assert!(size_of::<NpadImuSample>() == 40);
    assert!(size_of::<MotionMap>() == 32);
    assert!(size_of::<MotionState>() == 76);
};

// SAFETY: The C layouts above contain only integers and floats, with explicit
// trailing padding for the six-axis record. The sizes equal the sums of fields.
unsafe impl Wire for SixAxisState {}
unsafe impl Wire for NpadImuSample {}

unsafe extern "C" {
    fn dm_pad_motion(player: i32, sample: *const Direct);
    fn reference_motion_reset(state: *mut MotionState);
    fn reference_motion_update(
        state: *mut MotionState,
        map: *const MotionMap,
        acc: *const f32,
        rot: *const f32,
        dt: f32,
        gain: f32,
    );
}

static PINNED: AtomicBool = AtomicBool::new(false);
static LAG_NS: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
extern "C" fn guest_clock_pinned() -> i32 {
    i32::from(PINNED.load(Relaxed))
}

#[unsafe(no_mangle)]
extern "C" fn guest_ns_at_host_time(t: u64) -> u64 {
    if PINNED.load(Relaxed) {
        now_ns()
    } else {
        t.saturating_sub(LAG_NS.load(Relaxed))
    }
}

fn current(sdk: &Sdk, handle: u32) -> SixAxisState {
    let mut state = SixAxisState::default();
    unsafe { (sdk.h_hid_SixState)(&mut state, &handle) };
    state
}

fn motion_read(sdk: &Sdk, handle: u32, n: i32) {
    assert!((1..=24).contains(&n));
    let mut states = [SixAxisState::default(); 24];
    let mut imu = [NpadImuSample::default(); 24];
    let mut replay = [NpadImuSample::default(); 24];
    // SAFETY: Both buffers hold at least n records and every bit pattern is
    // valid for these fields. Poison the unused space before each read.
    let (k, m, rest) = unsafe {
        states.as_mut_ptr().write_bytes(0xa5, states.len());
        imu.as_mut_ptr().write_bytes(0x6b, imu.len());
        (
            (sdk.h_hid_SixStates)(states.as_mut_ptr(), n, &handle),
            (sdk.h_hid_ImuSamples)(imu.as_mut_ptr().cast(), n, handle),
            (sdk.h_hid_SixRest)(&handle) as i32,
        )
    };
    assert!(k == 0 || k == n);
    assert!((0..=n.min(16)).contains(&m));
    // Disconnected sensors clear all n records, even if k is zero. The IMU
    // only writes the samples it returns.
    assert!(bytes(&states[n as usize..]).iter().all(|&b| b == 0xa5));
    assert!(bytes(&imu[m as usize..]).iter().all(|&b| b == 0x6b));
    for (i, state) in states[..k as usize].iter().enumerate() {
        assert_eq!(state.attributes, 1);
        assert_eq!(state.delta_ns, PERIOD as i64);
        assert_eq!(state.sampling, states[0].sampling - i as i64);
    }
    let used = m as usize;
    for (i, sample) in imu[..used].iter().enumerate() {
        assert_eq!(sample.delta_ns, PERIOD as i64);
        assert_eq!(sample.sampling, imu[0].sampling + i as i64);
        assert!(sample.sampling > 0);
    }
    // Require bitwise replay, including the sign of zero.
    assert_eq!(bytes(&[current(sdk, handle)]), bytes(&states[..1]));
    assert_eq!(
        unsafe { (sdk.h_hid_ImuSamples)(replay.as_mut_ptr().cast(), n, handle) },
        m
    );
    assert_eq!(bytes(&replay[..used]), bytes(&imu[..used]));
    emit(&[k, m, rest]);
    emit(&states);
    emit(&imu);
}

fn calibration(sdk: &Sdk) {
    let alias = 0x20003;
    let right = 0x10003;
    let mut check = [0u8; CAL_SIZE];
    let mut ic = [0f32; 50];
    unsafe {
        assert_eq!((sdk.h_hid_SixIcInfo)(ic.as_mut_ptr().cast(), &SENSOR), 0);
        assert_eq!((ic[0], ic[25]), (2000., 8.));
        emit(&ic);
        assert_eq!(
            (sdk.h_hid_SixCalLoad)(check.as_mut_ptr().cast(), &SENSOR),
            0
        );
        emit(&check);
        for i in 0..208u32 {
            let cal: [u8; CAL_SIZE] = std::array::from_fn(|j| (i * 13 + j as u32) as u8);
            assert_eq!((sdk.h_hid_SixCalStore)(&alias, cal.as_ptr().cast()), 0);
            assert_eq!(
                (sdk.h_hid_SixCalLoad)(check.as_mut_ptr().cast(), &SENSOR),
                0
            );
            assert_eq!(check, cal);
            assert_eq!((sdk.h_hid_SixCalLoad)(check.as_mut_ptr().cast(), &right), 0);
            assert_eq!(check, [0; CAL_SIZE]);
            assert_eq!((sdk.h_hid_SixPassOn)(&SENSOR, i), 0);
            assert_eq!((sdk.h_hid_SixPassQ)(&alias), i & 1);
            assert_eq!((sdk.h_hid_SixPassQ)(&right), 0);
            let (bad, code) = if i & 1 != 0 {
                (0x80803, 0x58aca)
            } else {
                (0x30003, 0xd6ca)
            };
            assert_eq!((sdk.h_hid_SixIcInfo)(ic.as_mut_ptr().cast(), &bad), code);
            assert_eq!(
                (sdk.h_hid_SixCalLoad)(check.as_mut_ptr().cast(), &bad),
                code
            );
            assert_eq!((sdk.h_hid_SixCalStore)(&bad, cal.as_ptr().cast()), code);
            assert_eq!((sdk.h_hid_SixPassOn)(&bad, 1), code);
            assert_eq!((sdk.h_hid_SixPassQ)(&bad), 0);
        }
        dm_hid_touch_teardown();
        assert_eq!((sdk.h_hid_SixPassQ)(&alias), 0);
    }
}

fn fusion_trials(sdk: &Sdk) {
    let identity = MotionMap {
        src: [0, 1, 2],
        sign: [1.; 3],
        acc_sign: 1.,
        det: 1.,
    };
    let mut oracle = MotionState::default();
    unsafe {
        reference_motion_reset(&mut oracle);
        dm_motion_clear(0);
        dm_motion_clear_hid(0);
    }
    set_now((now_ns() / PERIOD + 100) * PERIOD);
    for i in 0..480 {
        let mut acc = [
            0.003 * (i % 29 - 14) as f32,
            0.01 * (i % 11 - 5) as f32,
            -1.,
        ];
        let mut rot = [0.2 * (i % 13 - 6) as f32, -0.02 * (i % 43) as f32, 0.5];
        if i == 170 {
            rot[2] = f32::NAN;
        }
        if i == 260 {
            acc[1] = f32::INFINITY;
        }
        advance(PERIOD);
        let dt = if i == 0 { 0. } else { 0.005 };
        unsafe {
            dm_motion_set_hid(0, acc.as_ptr(), rot.as_ptr(), now_ns());
            reference_motion_update(&mut oracle, &identity, acc.as_ptr(), rot.as_ptr(), dt, 0.5);
        }
        let state = current(sdk, SENSOR);
        assert_eq!(state.sampling, (now_ns() / PERIOD) as i64);
        assert_ne!(state.attributes, 0);
        let sample = state.sample;
        assert_eq!(sample.acc, oracle.acc);
        assert_eq!(sample.gyro, oracle.gyro);
        for j in 0..3 {
            assert!((sample.angle[j] - oracle.angle[j]).abs() < EPSILON);
            for k in 0..3 {
                assert!((sample.dir[j][k] - oracle.rotation[k][j]).abs() < EPSILON);
            }
        }
    }
    unsafe { dm_motion_clear_hid(0) };
}

fn bias_and_takeover(sdk: &Sdk) {
    let mut cal = [0u8; CAL_SIZE];
    let bias: Vector = [0.01, -0.004, 0.002];
    set_now((now_ns() / 1_000_000_000 + 1) * 1_000_000_000 - 10_000_000);
    for i in 0..321 {
        advance(10_000_000);
        let result = unsafe {
            dm_motion_set(0, FLAT.as_ptr(), bias.as_ptr());
            (sdk.h_hid_SixCalLoad)(cal.as_mut_ptr().cast(), &SENSOR)
        };
        assert_eq!(result, if i < 201 { 0xd8ca } else { 0 });
    }
    assert!(current(sdk, SENSOR).sample.gyro[0].abs() < EPSILON);
    unsafe { dm_motion_clear(0) };

    // Sustained HID motion wins over stuck GameController reports. Real
    // GameController movement must then reclaim the sensor immediately.
    for i in 0..30 {
        advance(10_000_000);
        let rest = unsafe {
            dm_motion_set(0, FLAT.as_ptr(), ZERO.as_ptr());
            dm_motion_set_hid(0, FLAT.as_ptr(), [0.8, 0., 0.].as_ptr(), now_ns());
            (sdk.h_hid_SixRest)(&SENSOR)
        };
        assert_eq!(rest, u32::from(i < 21));
    }
    advance(10_000_000);
    unsafe { dm_motion_set(0, FLAT.as_ptr(), [0., 0.4, 0.].as_ptr()) };
    let gyro = current(sdk, SENSOR).sample.gyro;
    assert!(gyro[1] > 0.05);
    assert_eq!(gyro[0], 0.);
    unsafe {
        dm_motion_clear(0);
        dm_motion_clear_hid(0);
    }
}

fn init_sensors(sdk: &Sdk) {
    let mut console = 0;
    let mut buffer = SixAxisState::default();
    let (mut a, mut b) = (5., 2.);
    unsafe {
        (sdk.h_hid_InitNpad)();
        (sdk.h_hid_SetStyles)(31);
        (sdk.h_hid_SixStart)(&SENSOR);
        (sdk.h_hid_GyroSet)(&SENSOR, &2);
        assert_eq!((sdk.h_hid_GyroGet)(&SENSOR), 1);
        assert_eq!((sdk.h_hid_SixFw)(&SENSOR), 0);
        (sdk.h_hid_SixFusionOn)(&SENSOR, 1);
        assert_eq!((sdk.h_hid_SixFusionQ)(&SENSOR), 0);
        (sdk.h_hid_FusionSet)(&SENSOR, a, b);
        (sdk.h_hid_FusionGet)(&mut a, &mut b, &SENSOR);
        assert_eq!((a, b), (0., 0.));
        (sdk.h_hid_FusionReset)(&SENSOR);
        (sdk.h_hid_SixNewlyReset)(&SENSOR);
        assert_eq!((sdk.h_hid_SixNewly)(&SENSOR), 0);

        (sdk.h_hid_ConsoleSensorInit)();
        (sdk.h_hid_ConsoleSensorHandle)(&mut console);
        assert_eq!(console, 0x13);
        (sdk.h_hid_ConsoleSensorStart)(&console);
        (sdk.h_hid_ConsoleSensorStop)(&console);
        assert_eq!((sdk.h_hid_SevenInit)(ptr::null_mut(), 0), 0);
        assert_eq!((sdk.h_hid_SevenStart)(), 0);
        (sdk.h_hid_SevenReset)();
        assert_ne!((sdk.h_hid_SevenRest)(), 0);
        assert_eq!((sdk.h_hid_SevenStates)(ptr::null_mut(), 3), 0);
        assert_eq!((sdk.h_hid_SevenStop)(), 0);
        assert_eq!((sdk.h_hid_SevenFini)(), 0);

        assert_eq!((sdk.h_hid_ImuIs)(), 0);
        assert_eq!(
            (sdk.h_hid_ImuSamples)((&raw mut buffer).cast(), 1, SENSOR),
            0
        );
        assert_eq!((sdk.h_hid_ImuEnable)(ptr::null_mut(), 0), 0);
        assert_ne!((sdk.h_hid_ImuIs)(), 0);
        assert_eq!(
            (sdk.h_hid_ImuEnable)((&raw mut buffer).cast(), size_of::<SixAxisState>() as u64),
            0x2908ca
        );
        assert_eq!((sdk.h_hid_ImuSamples)(ptr::null_mut(), 16, SENSOR), 0);
        assert_eq!((sdk.h_hid_SixStates)(ptr::null_mut(), 16, &SENSOR), 0);
        assert_eq!((sdk.h_hid_SixStates)(&mut buffer, -1, &SENSOR), 0);
        assert_ne!((sdk.h_hid_SixRest)(ptr::null()), 0);

        for i in 0..256 {
            let mut handles = [99; 2];
            let mask = ((i & 7) << 12) | (i >> 2);
            let count = (sdk.h_hid_SixHandles)(handles.as_mut_ptr(), i % 5 - 1, &0, mask as u32);
            emit(&count);
            emit(&handles);
        }
    }
}

fn irregular_reads(sdk: &Sdk) {
    set_now(0);
    motion_read(sdk, SENSOR, 20);
    for i in 0..220 {
        advance((i % 23 + 1) as u64 * 1_500_000);
        let handle = if i % 17 == 0 { 0x01000003 } else { SENSOR };
        motion_read(sdk, handle, 1 + i % 24);
    }
    set_now(now_ns() - 50_000_000);
    motion_read(sdk, SENSOR, 8);
    set_now(100_000_000);
    motion_read(sdk, SENSOR, 20);
    unsafe {
        dm_motion_set(-1, FLAT.as_ptr(), ZERO.as_ptr());
        dm_motion_set_switch(1, FLAT.as_ptr(), ZERO.as_ptr());
        dm_motion_set_hid(0, FLAT.as_ptr(), ZERO.as_ptr(), now_ns() + 1);
        dm_motion_set_hid(0, FLAT.as_ptr(), ZERO.as_ptr(), 0);
        dm_motion_set_joy(8, 0, FLAT.as_ptr(), ZERO.as_ptr(), now_ns());
        dm_motion_set(0, ZERO.as_ptr(), ZERO.as_ptr());
    }
    motion_read(sdk, SENSOR, 3);
    unsafe { dm_input_set(DM_BTN_SHAKE, 0, 0, 0, 0) };
    advance(62_000_000);
    motion_read(sdk, SENSOR, 16);
    unsafe { dm_input_set(0, 0, 0, 0, 0) };
    advance(400_000_000);
}

fn ring_trials(sdk: &Sdk) {
    let mut direct = Direct {
        dir: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        ..Direct::default()
    };
    let delays = ["auto", "4.5", "0", "40", "99", "-1"];
    let noise = ["1", "0", "0.2,2.4", "0.5", "-1", "bad"];
    let axes = ["z,x,y", "-y,x,z", "x,y,-z", "x,x,y", "+X, -Z, y", ""];
    // Cross several ring wraps with pinned and lagged clocks, delay slew,
    // irregular transport times, stale reports and dither.
    for i in 0..412 {
        if i % 19 == 0 {
            let j = (i / 19) as usize % delays.len();
            // SAFETY: motion runs alone in its own single-threaded process.
            unsafe {
                std::env::set_var("DM_IMU_DELAY", delays[j]);
                std::env::set_var("DM_SIX_DELAY", delays[5 - j]);
                std::env::set_var("DM_IMU_NOISE", noise[j]);
                std::env::set_var("DM_IMU_AXES", axes[j]);
                std::env::set_var("DM_IMU_ACC_SIGN", if j & 1 != 0 { "1" } else { "-1" });
                std::env::set_var("DM_IMU_GYRO_SIGN", if j & 2 != 0 { "1" } else { "-1" });
                imu_env_reread();
            }
        }
        PINNED.store(i % 31 == 0, Relaxed);
        LAG_NS.store((i % 6) as u64 * 200_000, Relaxed);
        advance((i % 17 + 1) as u64 * 1_200_000);
        direct.acc[1] = (i % 13 - 6) as f32 * 0.0625;
        direct.gyro[0] = (i % 7 - 3) as f32 * 0.125;
        direct.angle[2] = i as f32 * 0.25;
        if i == 203 {
            advance(65_000_000);
        }
        unsafe { dm_pad_motion(0, &direct) };
        motion_read(sdk, SENSOR, i % 24 + 1);
    }
    unsafe { dm_pad_motion(0, ptr::null()) };
    PINNED.store(false, Relaxed);
    LAG_NS.store(0, Relaxed);
    unsafe {
        std::env::set_var("DM_SIX_DELAY", "0");
        imu_env_reread();
    }
    advance(1_500_000_000);
    unsafe { dm_motion_set_switch(0, [0., 1., 0.].as_ptr(), ZERO.as_ptr()) };
    motion_read(sdk, SENSOR, 4);
}

fn stick_and_joy(sdk: &Sdk) {
    advance(400_000_000);
    set_now(now_ns() / PERIOD * PERIOD);
    unsafe {
        dm_stick_motion_set(1);
        assert_ne!(dm_stick_motion_enabled(), 0);
        dm_input_set(0, 0, 0, 32767, 0);
    }
    current(sdk, SENSOR);
    for i in 1..=200 {
        advance(PERIOD);
        let sample = current(sdk, SENSOR).sample;
        let angle = i as f32 * 0.005 * std::f32::consts::PI;
        assert!((sample.angle[1] - i as f32 * 0.0025).abs() < EPSILON);
        assert!((sample.acc[0] - angle.sin()).abs() < EPSILON);
    }
    unsafe {
        dm_stick_motion_set(0);
        dm_joy_attach(0, 3);
    }
    for i in 0..204 {
        advance(10_000_000);
        unsafe {
            dm_motion_set_joy(0, 0, [1., 0., 0.].as_ptr(), ZERO.as_ptr(), now_ns());
            dm_motion_set_joy(0, 1, [0., 1., 0.].as_ptr(), ZERO.as_ptr(), now_ns());
        }
        motion_read(sdk, if i & 1 != 0 { 5 } else { 0x10005 }, i % 9 + 1);
    }
    unsafe {
        dm_motion_clear_joy(0, 0);
        dm_joy_attach(0, 2);
    }
    motion_read(sdk, 5, 4);
    motion_read(sdk, 0x10005, 4);
    unsafe {
        dm_joy_attach(0, 0);
        dm_motion_clear_joy(0, 1);
    }
}

pub(super) fn check_motion(sdk: &Sdk) {
    init_sensors(sdk);
    irregular_reads(sdk);
    fusion_trials(sdk);
    bias_and_takeover(sdk);
    calibration(sdk);
    ring_trials(sdk);
    stick_and_joy(sdk);
    unsafe {
        (sdk.h_hid_SixStop)(&SENSOR);
        (sdk.h_hid_FusionFin)();
        assert_eq!((sdk.h_hid_ImuDisable)(), 0);
        assert_eq!((sdk.h_hid_ImuIs)(), 0);
        assert_eq!((sdk.h_hid_ImuDisable)(), 0);
    }
}
