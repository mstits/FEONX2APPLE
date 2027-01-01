// SPDX-License-Identifier: MIT
//! Deterministic touch sampler and ordered haptic sink for the HID comparisons.
//! Emit complete records, including untouched tails, on both sides.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering::Relaxed},
};

const DM_PLAYERS: usize = 8;
const DM_JOY_2: u32 = 4;
const MOUSE_BYTES: usize = 32 * 17;
const TOUCH_BYTES: usize = 16 + 40 * 16;
static TOUCH_SERIAL: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
unsafe extern "C" fn touch_fill_n(out: *mut u8, max: i32, at: u64, points: i32) -> i32 {
    assert_eq!(max, 16);
    assert!(matches!(points, 0 | 1));
    let sample = TOUCH_SERIAL.fetch_add(1, Relaxed) + 1;
    let count = if points != 0 {
        ((sample * 13 + 5) % 17) as i32
    } else {
        0
    };
    // Both hosts supply storage for one TouchScreenState<16>.
    let record = unsafe { std::slice::from_raw_parts_mut(out, TOUCH_BYTES) };
    record.fill(sample as u8);
    record[..8].copy_from_slice(&sample.to_ne_bytes());
    record[8..12].copy_from_slice(&count.to_ne_bytes());
    record[16..24].copy_from_slice(&at.to_ne_bytes());
    count
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gesture_fill(out: *mut u8, n: i32, at: u64) -> i32 {
    if n <= 0 {
        return 0;
    }
    unsafe { out.cast::<u64>().write_unaligned(at) };
    1
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Vibration(f32, f32, f32, f32);

#[repr(C)]
#[derive(Clone, Copy)]
struct Update {
    player: i32,
    motor: i32,
    value: Vibration,
}

const _: () = {
    assert!(size_of::<Vibration>() == 16);
    assert!(size_of::<Update>() == 24);
};

// SAFETY: Four f32 fields completely occupy the 16-byte C record.
unsafe impl Wire for Vibration {}
// SAFETY: The two i32 fields and Vibration fill all 24 bytes of the C record.
unsafe impl Wire for Update {}

struct Sink {
    routes: Option<u32>,
    accepted: [[Vibration; 2]; DM_PLAYERS],
}

static SINK: Mutex<Sink> = Mutex::new(Sink {
    routes: None,
    accepted: [[Vibration(0.0, 0.0, 0.0, 0.0); 2]; DM_PLAYERS],
});

#[unsafe(no_mangle)]
extern "C" fn dm_haptics_available() -> u32 {
    SINK.lock().unwrap().routes.unwrap_or(0)
}

#[unsafe(no_mangle)]
extern "C" fn dm_haptics_enabled() -> i32 {
    i32::from(SINK.lock().unwrap().routes.is_some())
}

#[unsafe(no_mangle)]
extern "C" fn dm_haptics_actual(player: i32, motor: i32) -> Vibration {
    let (player, motor) = (player as usize, motor as usize);
    assert!(player < DM_PLAYERS && motor < 2);
    SINK.lock().unwrap().accepted[player][motor]
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_haptics_send(updates: *const Update, count: i32) {
    assert!((count as usize) <= DM_PLAYERS * 2);
    if count == 0 {
        emit(&count);
        return;
    }
    // The sender provides one packed batch, at most one value per motor.
    let updates = unsafe { std::slice::from_raw_parts(updates, count as usize) };
    let mut sink = SINK.lock().unwrap();
    let mut last = -1;
    for update in updates {
        let (player, motor) = (update.player, update.motor);
        assert!((player as usize) < DM_PLAYERS && (motor as usize) < 2);
        assert!(2 * player + motor > last);
        assert_ne!(sink.routes.unwrap_or(0) & (1 << player), 0);
        last = 2 * player + motor;
        sink.accepted[player as usize][motor as usize] = update.value;
    }
    emit(&count);
    emit_slice(updates);
}

#[repr(C, align(8))]
struct Buffer<const N: usize>([u8; N]);

impl<const N: usize> Buffer<N> {
    fn out(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }

    fn emit(&self, len: usize) {
        emit_slice(&self.0[..len]);
    }
}

fn result(value: impl Into<i64>) {
    emit(&value.into());
}

fn check_touch_history(sdk: &Sdk) {
    let readers = [
        (sdk.h_hid_Touch1_1, sdk.h_hid_TouchN_1),
        (sdk.h_hid_Touch1_2, sdk.h_hid_TouchN_2),
        (sdk.h_hid_Touch1_3, sdk.h_hid_TouchN_3),
        (sdk.h_hid_Touch1_4, sdk.h_hid_TouchN_4),
        (sdk.h_hid_Touch1_5, sdk.h_hid_TouchN_5),
        (sdk.h_hid_Touch1_6, sdk.h_hid_TouchN_6),
        (sdk.h_hid_Touch1_7, sdk.h_hid_TouchN_7),
        (sdk.h_hid_Touch1_8, sdk.h_hid_TouchN_8),
        (sdk.h_hid_Touch1_9, sdk.h_hid_TouchN_9),
        (sdk.h_hid_Touch1_10, sdk.h_hid_TouchN_10),
        (sdk.h_hid_Touch1_11, sdk.h_hid_TouchN_11),
        (sdk.h_hid_Touch1_12, sdk.h_hid_TouchN_12),
        (sdk.h_hid_Touch1_13, sdk.h_hid_TouchN_13),
        (sdk.h_hid_Touch1_14, sdk.h_hid_TouchN_14),
        (sdk.h_hid_Touch1_15, sdk.h_hid_TouchN_15),
        (sdk.h_hid_Touch1_16, sdk.h_hid_TouchN_16),
    ];
    let steps = [0, 1, 3_999_999, 4_000_000, 4_000_001, 7_135_803];
    let mut out = Buffer([0; TOUCH_BYTES * 16 + 8]);
    unsafe {
        (sdk.h_hid_InitGesture)();
        (sdk.h_hid_InitGesture2)(1, 2);
        for i in 0..288 {
            if i % 48 == 0 {
                dm_hid_touch_teardown();
                if i != 0 {
                    (sdk.h_hid_InitTouch2)(i, -i);
                }
                advance((i % 7) as u64 * 19_000_000);
                if i != 0 {
                    // A second initialization must not move the start time.
                    (sdk.h_hid_InitTouch)();
                }
            }
            set_mode((i / 13) & 1);
            advance(steps[i as usize % steps.len()]);
            let size = (i * 7) as usize % readers.len();
            let (one, many) = readers[size];
            let stride = 16 + 40 * (size + 1);
            out.0.fill(0xa5);
            let count = many(out.out(), i % 23 - 2);
            assert!((0..=16).contains(&count));
            result(count);
            out.emit(stride * 16 + 8);
            // Poll again at the same time, after the history read.
            out.0.fill(0x5a);
            one(out.out());
            out.emit(stride + 8);
            result((sdk.h_hid_Gestures)(out.out(), i % 5 - 2));
            out.emit(16);
            emit(&TOUCH_SERIAL.load(Relaxed));
        }
        dm_hid_touch_teardown();
        set_mode(1);
    }
}

fn check_mouse_sensor(sdk: &Sdk) {
    let (mut id, left, right) = (0, 0, 0x100);
    let mut pointers = [0_u64; 3];
    let mut merged = u64::MAX;
    let mut states = Buffer([0; MOUSE_BYTES]);
    unsafe {
        (sdk.h_hid_NmouseSources)(7);
        result((sdk.h_hid_NmouseMerged)(&mut merged));
        assert_eq!(merged, 0);
        result((sdk.h_hid_NmouseEnable)(merged, 1));
        result((sdk.h_hid_NmousePos)(merged, -3, 4));
        result((sdk.h_hid_NmouseState)(states.out(), merged));
        result((sdk.h_hid_NmouseStd)(&mut merged));
        result((sdk.h_hid_NmouseNpad)(&mut id, merged));
        (sdk.h_hid_NmouseCfgL)(ptr::null());
        (sdk.h_hid_NmouseCfgR)(ptr::null());
        (sdk.h_hid_NmouseCfgM)(ptr::null());
        (sdk.h_hid_NmouseArea)(-1, 1, 2, 3);
        (sdk.h_hid_NmouseRestrict)(-1.0, 2.0, 3.0, 4.0);
        assert_eq!((sdk.h_hid_MouseSpeed)(), 1.0);
        assert_eq!(dm_joy_mouse_wanted(), 0);
        (sdk.h_hid_NmouseInit)(ptr::null_mut(), 0, 19, 23);
        let (mut w, mut h) = (-1, -1);
        (sdk.h_hid_NmouseGetRange)(&mut w, &mut h);
        assert_eq!((w, h), (0, 0));
        assert_ne!(dm_joy_mouse_wanted(), 0);
        (sdk.h_hid_JcmsInit)(ptr::null_mut(), 0);
        (sdk.h_hid_NmouseFini)();
        assert_ne!(dm_joy_mouse_wanted(), 0);
        (sdk.h_hid_JcmsFini)();
        assert_eq!(dm_joy_mouse_wanted(), 0);
        (sdk.h_hid_NmouseInitT)(ptr::null_mut(), 0, 641, 479, 2);
        (sdk.h_hid_JcmsInit)(ptr::null_mut(), 0);
        (sdk.h_hid_JcmsStart)(&left);
        (sdk.h_hid_JcmsStart)(&right);
        for (player, side) in [(-1, 0), (8, 0), (0, 2), (0, -1)] {
            dm_joy_mouse(player, side, 1, 2, 3);
        }
        states.0.fill(0xa5);
        (sdk.h_hid_JcmsState)(states.out(), ptr::null());
        (sdk.h_hid_JcmsState)(states.out().byte_add(32), &left);
        states.emit(64);
        result((sdk.h_hid_JcmsStates)(states.out(), 10, ptr::null()));
        result((sdk.h_hid_JcmsStates)(ptr::null_mut(), 10, &left));
        result((sdk.h_hid_NmouseHandles)(
            pointers.as_mut_ptr().cast(),
            2,
            0,
        ));
        result((sdk.h_hid_NmouseHandles)(ptr::null_mut(), 2, 0));
        result((sdk.h_hid_NmouseEnable)(0x4e4d_0000, 1));
        result((sdk.h_hid_NmousePos)(0x4e4d_0001, 9, 5));
        dm_pad_players(0xff);
        (sdk.h_hid_SetStyles)(0x701f);
        for i in 0..384 {
            let player = (i / 2) % 8;
            let side = i & 1;
            advance(8_571_429);
            if i % 37 == 1 {
                let width = if i % 3 != 0 { i - 15 } else { 0 };
                let height = if i % 5 != 0 { 2 * i + 1 } else { -10 };
                (sdk.h_hid_NmouseSetRange)(width, height);
            }
            (sdk.h_hid_NmouseGetRange)(&mut w, &mut h);
            result(w);
            result(h);
            dm_joy_attach(player, 3 | DM_JOY_2);
            dm_joy_set(player, side, ((i / 16) as u64 % 16) << 6, 0, 0);
            let dx = if i % 67 != 0 {
                (i * 13) % 61 - 30
            } else {
                i32::MIN
            };
            let dy = if i % 73 != 0 {
                (i * 5) % 43 - 21
            } else {
                i32::MAX
            };
            dm_joy_mouse(player, side, dx, dy, (i / 11) as u32);
            id = player as u32 | 0xdead_0000;
            let mut kind = side as u32 | 0x1234_0000;
            let mut sensor = (sdk.h_hid_JcmsHandle)(&id, &kind);
            assert_eq!(sensor, (player | (side << 8)) as u32);
            states.0.fill(0x33);
            let n = (sdk.h_hid_JcmsStates)(states.out(), i % 25 - 2, &sensor);
            assert!((0..=16).contains(&n));
            result(n);
            emit(&states.0);
            if i % 7 == 0 {
                sensor |= 0x200;
            }
            if i % 17 == 0 {
                sensor |= 0xff;
            }
            (sdk.h_hid_JcmsState)(states.out(), &sensor);
            states.emit(40);
            pointers.fill(u64::from_ne_bytes([0xc6; 8]));
            let k = (sdk.h_hid_NmouseHandles)(pointers.as_mut_ptr().cast(), i % 6 - 1, id);
            result(k);
            emit(&pointers);
            let mut handle = if k != 0 {
                pointers[0]
            } else {
                0x4e4d_0000 | ((player as u64) << 8) | side as u64
            };
            if i % 31 == 0 {
                handle |= 1 << 48;
            }
            if i % 41 == 0 {
                handle |= 0x80;
            }
            result((sdk.h_hid_NmouseEnable)(handle, side as u32));
            if i % 5 == 0 {
                result((sdk.h_hid_NmousePos)(handle, 2 * i - 35, 10 - i));
            }
            result((sdk.h_hid_NmouseState)(states.out(), handle));
            result((sdk.h_hid_NmouseState)(ptr::null_mut(), handle));
            states.emit(56);
            let mut requested = -1;
            result((sdk.h_hid_NmouseStates)(
                &mut requested,
                states.out(),
                4,
                handle,
            ));
            result(requested);
            result((sdk.h_hid_NmouseTypes)(&mut kind, handle));
            result(kind);
        }
        check_split(sdk, &mut states, &mut pointers);
        (sdk.h_hid_JcmsStop)(&right);
        (sdk.h_hid_JcmsStop)(&left);
        (sdk.h_hid_JcmsFini)();
        assert_ne!(dm_joy_mouse_wanted(), 0);
        (sdk.h_hid_NmouseFini)();
        assert_eq!(dm_joy_mouse_wanted(), 0);
    }
}

// After a split, the new npad still reads the physical pair's sensor.
// A cached FullKey vibration handle only reaches the original seat.
fn check_split(sdk: &Sdk, states: &mut Buffer<MOUSE_BYTES>, pointers: &mut [u64; 3]) {
    let id = 0;
    unsafe {
        dm_pad_players(1);
        SINK.lock().unwrap().routes = Some(1);
        for i in 0..224 {
            let mut other = 0;
            let side = i as u32 & 1;
            let split = (sdk.h_hid_JoySingleOut)(&mut other, &id, 1 - side as i32);
            assert!(split != 0 && (1..8).contains(&other));
            dm_joy_mouse(0, side as i32, i - 112, 311 - i, i as u32 & 3);
            let sensor = (sdk.h_hid_JcmsHandle)(&other, &side);
            (sdk.h_hid_JcmsState)(states.out(), &sensor);
            states.emit(32);
            let count = (sdk.h_hid_NmouseHandles)(pointers.as_mut_ptr().cast(), 2, other);
            assert_eq!(count, 2);
            emit_slice(&pointers[..2]);
            for &pointer in &pointers[..2] {
                result((sdk.h_hid_NmouseState)(states.out(), pointer));
                states.emit(48);
            }
            let mut single = 0;
            let cached = (side << 16) | (other << 8) | 3;
            assert_eq!((sdk.h_hid_VibHandles)(&mut single, 1, &other, 0x701f), 1);
            result(single);
            result((sdk.h_hid_VibMounted)(&single));
            result((sdk.h_hid_VibMounted)(&cached));
            let value = Vibration(i as f32 * 0.001, 160.0, 0.125, 320.0);
            (sdk.h_hid_SendVib)(&single, &value);
            (sdk.h_hid_JoyDual)(&id);
            result((sdk.h_hid_VibMounted)(&single));
        }
    }
}

fn check_vibration(sdk: &Sdk) {
    let styles = [
        1, 2, 4, 8, 16, 0x1000, 0x2000, 0x4000, 0x701f, 0, 32, 5, 0xffff,
    ];
    let ids = [0, 1, 2, 3, 4, 5, 6, 7, 0x20, 0x10, u32::MAX];
    let mut info = [0; 2];
    let mut handles = [0; 12];
    let mut values = [Vibration(0.0, 0.0, 0.0, 0.0); 12];
    let mut actual = values[0];
    unsafe {
        (sdk.h_hid_VibForceBegin)();
        (sdk.h_hid_VibInfo)(info.as_mut_ptr(), ptr::null());
        result((sdk.h_hid_VibMounted)(ptr::null()));
        result((sdk.h_hid_VibMountedOunce)(ptr::null()));
        (sdk.h_hid_VibActual)(&mut actual, ptr::null());
        emit(&info);
        emit(&actual);
        result((sdk.h_hid_VibHandles)(ptr::null_mut(), 1, &0, 1));
        result((sdk.h_hid_VibHandles)(
            handles.as_mut_ptr(),
            2,
            ptr::null(),
            1,
        ));
        (sdk.h_hid_InitVib)(ptr::null());
        result((sdk.h_hid_SendVibs)(ptr::null(), values.as_ptr(), 1));
        result((sdk.h_hid_SendVibs)(handles.as_ptr(), ptr::null(), 1));
        result((sdk.h_hid_SendVibs)(handles.as_ptr(), values.as_ptr(), -1));

        for i in 0..288_i32 {
            set_mode(i32::from(i % 7 != 0));
            let id = ids[i as usize % ids.len()];
            let style = styles[i as usize % styles.len()];
            (sdk.h_hid_SetIds)(ids.as_ptr(), if i % 19 == 0 { 1 } else { 9 });
            (sdk.h_hid_SetStyles)(if i % 3 != 0 {
                0x701f
            } else {
                styles[(i / 3) as usize % styles.len()]
            });
            dm_pad_players(if i % 5 != 0 { 0xff } else { 0x13 });
            dm_joy_attach(0, ((i / 3) as u32 % 4) | DM_JOY_2);
            if id < 8 {
                let flags = if i % 3 != 0 { DM_JOY_2 } else { 0 };
                dm_joy_attach(id as i32, (i as u32 % 4) | flags);
            }
            let routes = if i % 4 != 0 {
                0xff
            } else {
                (i * 19) as u32 & 0xff
            };
            SINK.lock().unwrap().routes = (i % 6 != 0).then_some(routes);
            result((sdk.h_hid_VibPermit)());
            handles.fill(u32::from_ne_bytes([0xc7; 4]));
            let n = (sdk.h_hid_VibHandles)(handles.as_mut_ptr(), i % 6 - 1, &id, style);
            assert!((0..=2).contains(&n));
            result(n);
            emit_slice(&handles[..3]);

            // Mix returned handles with explicit channels and duplicates in one batch.
            handles[2..8].copy_from_slice(&[3, 0x10003, 5, 0x10005, 6, 0x10007]);
            handles[8] = ((i % 3) as u32) << 16 | (id & 255) << 8 | (i % 10) as u32;
            handles[9] = if i % 2 != 0 { 0x2004 } else { 0x12004 };
            handles[10] = handles[4];
            handles[11] = handles[2];
            for (j, (handle, value)) in handles.iter().zip(&mut values).enumerate() {
                let j = j as i32;
                *value = Vibration(
                    (i + j) as f32 * 0.01,
                    (160 + j) as f32,
                    (i - j) as f32 * 0.02,
                    (320 - i) as f32,
                );
                (sdk.h_hid_VibInfo)(info.as_mut_ptr(), handle);
                emit(&info);
                result((sdk.h_hid_VibMounted)(handle));
                result((sdk.h_hid_VibMountedOunce)(handle));
            }
            (sdk.h_hid_InitVib)(&handles[i as usize % handles.len()]);
            (sdk.h_hid_SendVib)(&handles[2], values.as_ptr());
            let batch = if i % 3 != 0 { 12 } else { i % 13 };
            result((sdk.h_hid_SendVibs)(
                handles.as_ptr(),
                values.as_ptr(),
                batch,
            ));
            for handle in &handles {
                (sdk.h_hid_VibActual)(&mut actual, handle);
                emit(&actual);
            }
        }
        (sdk.h_hid_VibForceEnd)();
    }
}

fn check_disconnected(sdk: &Sdk) {
    let mut out = Buffer([0x5a; 4096]);
    let mut id = 0;
    unsafe {
        (sdk.h_hid_InitMouse)();
        (sdk.h_hid_InitMouseHandle)(&id);
        (sdk.h_hid_DbgPadInit)();
        (sdk.h_hid_InitKbd)();
        (sdk.h_kpr_Map)(out.out());
        emit(&out.0);
        (sdk.h_hid_HomeProtect)(ptr::null(), true);
        result((sdk.h_hid_HomeProtectOn)(ptr::null()));
        for i in 0..256 {
            id = if i % 13 < 8 {
                (i % 8) as u32
            } else if i % 2 != 0 {
                0x20
            } else if i % 3 != 0 {
                0x10
            } else {
                0xff
            };
            (sdk.h_hid_SetPrivateScene)(i * 101 - 1301);
            result((sdk.h_hid_GetPrivateScene)());
            (sdk.h_hid_HomeProtect)(&id, i % 5 != 0);
            result((sdk.h_hid_HomeProtectOn)(&id));
            let other = (id + 1) % 8;
            result((sdk.h_hid_HomeProtectOn)(&other));

            // Separate the records with canaries. At most 19 history entries
            // of 32 bytes (debug pad) or 48 bytes (keyboard) can be written.
            let n = i % 22 - 2;
            out.0.fill(i as u8);
            result((sdk.h_hid_MouseStates)(out.out(), n));
            result((sdk.h_hid_MouseStatesHandle)(out.out(), n, &id));
            (sdk.h_hid_MouseState)(out.out().byte_add(48));
            (sdk.h_hid_MouseStateHandle)(out.out().byte_add(96), &id);
            (sdk.h_hid_DbgPadState)(out.out().byte_add(144));
            (sdk.h_hid_KbdState)(out.out().byte_add(184));
            result((sdk.h_hid_DbgPadStates)(out.0.as_mut_ptr().add(240), n));
            result((sdk.h_hid_KbdStates)(out.0.as_mut_ptr().add(880), n));
            emit(&dm_input_samples());
            out.emit(1800);
        }

        let mut handle = u64::MAX;
        let index = 2;
        (sdk.h_hid_PalmaBoost)(1);
        result((sdk.h_hid_PalmaAnyOn)());
        result((sdk.h_hid_PalmaAnyOff)());
        result((sdk.h_hid_PalmaHandle)(ptr::null_mut(), ptr::null()));
        result((sdk.h_hid_PalmaHandle)(&mut handle, &id));
        assert_eq!(handle, 0);
        let h = ptr::from_ref(&handle).cast();
        result((sdk.h_hid_PalmaInit)(h));
        result((sdk.h_hid_PalmaBind)(h, out.out(), 1));
        result((sdk.h_hid_PalmaOpInfo)(out.out(), h));
        result((sdk.h_hid_PalmaPlay)(h, &index));
        let data = out.0.as_ptr().cast();
        result((sdk.h_hid_PalmaFr)(h, data));
        result((sdk.h_hid_PalmaStepRead)(h));
        result((sdk.h_hid_PalmaStepOn)(h, 1));
        result((sdk.h_hid_PalmaStepReset)(h));
        result((sdk.h_hid_PalmaAppRead)(h, 1, 8));
        result((sdk.h_hid_PalmaAppWrite)(h, 1, 8, data));
        result((sdk.h_hid_PalmaCode)(h));
        result((sdk.h_hid_PalmaCodeOff)(h));
        result((sdk.h_hid_PalmaActWrite)(h, &index, data));
        result((sdk.h_hid_PalmaLed)(h, &index, data, 256));
        result((sdk.h_hid_PalmaWave)(h, data, &index, data, 256, 128));
        result((sdk.h_hid_PalmaDbGet)(h));
        result((sdk.h_hid_PalmaDbSet)(h, 2));
        result((sdk.h_hid_PalmaSuspend)(h, data));
        result((sdk.h_hid_PalmaLogRead)(h, &index));
        result((sdk.h_hid_PalmaLogReset)(h, &index));
        emit(&out.0);
    }
}

pub(super) fn check_extra(sdk: &Sdk) {
    check_touch_history(sdk);
    check_mouse_sensor(sdk);
    check_vibration(sdk);
    check_disconnected(sdk);
}
