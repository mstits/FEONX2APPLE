// SPDX-License-Identifier: MIT
//! Drive both HID implementations through the registered stack-switch shims.
//! Every mode runs in a fresh process with synthetic devices and clocks.
mod hid_extra;
mod hid_motion;
mod hid_scripts;

use hid_extra::Vibration;
use hid_motion::SixAxisState;
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    io::{self, Write},
    ptr, slice,
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NpadState {
    sampling: i64,
    buttons: u64,
    axes: [i32; 4],
    attributes: u32,
    pad: u32,
}
const _: () = assert!(size_of::<NpadState>() == 40);

#[repr(C)]
struct Entry {
    name: *const c_char,
    handler: *const c_void,
    reason: *const c_char,
    alias: *const c_char,
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        seg: *const c_char,
        sec: *const c_char,
        len: *mut usize,
    ) -> *const Entry;
    fn pthread_self() -> *mut c_void;
    fn pthread_get_stackaddr_np(thread: *mut c_void) -> *mut c_void;
    fn pthread_get_stacksize_np(thread: *mut c_void) -> usize;

    fn dm_input_set(buttons: u64, lx: i32, ly: i32, rx: i32, ry: i32);
    fn dm_input_hold(on: i32);
    fn dm_input_peek(buttons: *mut u64, axes: *mut i32);
    fn dm_input_samples() -> u64;
    fn dm_cheats_keys() -> u64;
    fn dm_pad_set(buttons: u64, lx: i32, ly: i32, rx: i32, ry: i32);
    fn dm_pad_set_player(player: i32, buttons: u64, lx: i32, ly: i32, rx: i32, ry: i32);
    fn dm_pad_players(mask: u32);
    fn dm_players_reported() -> i32;
    fn dm_player_npad(player: i32) -> u32;
    fn dm_joy_npad(player: i32, side: i32) -> u32;
    fn dm_joy_attach(pad: i32, sides: u32);
    fn dm_joy_colors(pad: i32, side: i32, rgb: *const u8);
    fn dm_joy_set(pad: i32, side: i32, buttons: u64, sx: i32, sy: i32);
    fn dm_joy_mouse(pad: i32, side: i32, dx: i32, dy: i32, state: u32);
    fn dm_joy_mouse_wanted() -> i32;
    fn dm_motion_set(player: i32, acc: *const f32, rot: *const f32);
    fn dm_motion_set_switch(player: i32, acc: *const f32, rot: *const f32);
    fn dm_motion_set_hid(player: i32, acc: *const f32, rot: *const f32, time: u64);
    fn dm_motion_set_joy(pad: i32, side: i32, acc: *const f32, rot: *const f32, time: u64);
    fn dm_motion_clear(player: i32);
    fn dm_motion_clear_joy(pad: i32, side: i32);
    fn dm_motion_clear_hid(player: i32);
    fn dm_stick_motion_set(enabled: i32);
    fn dm_stick_motion_enabled() -> i32;
    fn imu_env_reread();
    fn hid_keys_init();
    fn dm_rec_finish();
    fn dm_hid_opmode_changed();
    fn dm_hid_touch_teardown();
    fn hle_hid_connected_npad() -> u32;
}

type Registrations = BTreeMap<&'static str, (&'static CStr, *const c_void)>;

fn registrations() -> Registrations {
    let mut bytes = 0;
    let mut entries = BTreeMap::new();
    // SAFETY: Each executable links only the HID tables in swforce. The
    // section and the NUL-terminated strings live for the whole process.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut bytes,
        );
        assert!(!p.is_null() && p.is_aligned());
        assert_eq!(size_of::<Entry>(), 32);
        assert_eq!(bytes, 197 * size_of::<Entry>());
        for e in slice::from_raw_parts(p, 197) {
            assert!(!e.name.is_null() && !e.reason.is_null());
            assert!(!e.handler.is_null() && e.alias.is_null());
            let name = CStr::from_ptr(e.name).to_str().unwrap();
            let reason = CStr::from_ptr(e.reason);
            assert!(
                entries.insert(name, (reason, e.handler)).is_none(),
                "duplicate HID handler {name}"
            );
        }
    }
    entries
}

fn lookup(entries: &mut Registrations, name: &str, reason: &str) -> *const c_void {
    let (actual, handler) = entries
        .remove(name)
        .unwrap_or_else(|| panic!("missing HID handler {name}"));
    assert_eq!(
        actual.to_bytes(),
        reason.as_bytes(),
        "HID reason mismatch at {name}"
    );
    handler
}

// Only admit the exact C types in the pin. New parameter types should fail
// compilation until their layout has been checked.
macro_rules! abi {
    (return void) => { () };
    (return $t:ident) => { abi!($t) };
    (const $t:ident * $name:ident) => { *const abi!($t) };
    ($t:ident * $name:ident) => { *mut abi!($t) };
    ($t:ident $name:ident) => { abi!($t) };
    (void) => { c_void };
    (int) => { i32 };
    (int32_t) => { i32 };
    (int8_t) => { i8 };
    (unsigned) => { u32 };
    (uint8_t) => { u8 };
    (uint16_t) => { u16 };
    (uint32_t) => { u32 };
    (uint64_t) => { u64 };
    (size_t) => { usize };
    (float) => { f32 };
    (bool) => { bool };
    (Result) => { u32 };
    (NpadState) => { NpadState };
    (SixAxisState) => { SixAxisState };
    (dm_vibration) => { Vibration };
}
macro_rules! sdk {
    ($($id:ident $($name:literal)+, $($why:literal)+, $ret:ident ($([$($arg:tt)+]),*))*) => {
        #[allow(non_snake_case)]
        struct Sdk {
            $($id: unsafe extern "C" fn($(abi!($($arg)+)),*) -> abi!(return $ret),)*
        }
        impl Sdk {
            fn load() -> Self {
                let mut entries = registrations();
                let sdk = Self {
                    $($id: {
                        let p = lookup(&mut entries, concat!($($name),+), concat!($($why),+));
                        type Handler = unsafe extern "C" fn($(abi!($($arg)+)),*) -> abi!(return $ret);
                        // SAFETY: The same HLE_FORCE declaration supplies the symbol
                        // and signature. Each shim preserves its argument registers.
                        unsafe { std::mem::transmute::<*const c_void, Handler>(p) }
                    },)*
                };
                assert!(entries.is_empty());
                sdk
            }
        }
    };
}
include!(env!("FEO_HID_ENTRIES"));

/// # Safety
/// All bytes of a value must be initialized, with no implicit padding.
unsafe trait Wire: Copy {}
// SAFETY: Integer and float types have no padding. NpadState fields fill
// its entire 40-byte layout and an array has the exact stride of its item.
unsafe impl Wire for u8 {}
unsafe impl Wire for i32 {}
unsafe impl Wire for u32 {}
unsafe impl Wire for f32 {}
unsafe impl Wire for i64 {}
unsafe impl Wire for u64 {}
unsafe impl Wire for NpadState {}
unsafe impl<T: Wire, const N: usize> Wire for [T; N] {}

fn bytes<T: Wire>(v: &[T]) -> &[u8] {
    // SAFETY: Wire guarantees each byte is initialized. The view is read-only.
    unsafe { slice::from_raw_parts(v.as_ptr().cast(), size_of_val(v)) }
}

fn emit_slice<T: Wire>(v: &[T]) {
    io::stdout().write_all(bytes(v)).unwrap();
}

fn emit<T: Wire>(v: &T) {
    emit_slice(slice::from_ref(v));
}

static NOW: AtomicU64 = AtomicU64::new(1_000_000_000);
static MODE: AtomicI32 = AtomicI32::new(1);
fn set_now(ns: u64) {
    NOW.store(ns, Ordering::Relaxed);
}
fn advance(ns: u64) {
    NOW.fetch_add(ns, Ordering::Relaxed);
}
fn set_mode(mode: i32) {
    MODE.store(mode, Ordering::Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    NOW.load(Ordering::Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn guest_ns() -> u64 {
    now_ns()
}
#[unsafe(no_mangle)]
extern "C" fn dm_opmode() -> i32 {
    MODE.load(Ordering::Relaxed)
}

thread_local! {
    static GUARDED: Cell<bool> = const { Cell::new(false) };
    static CLEARS: Cell<[u32; 8]> = const { Cell::new([0; 8]) };
    static APPLETS: Cell<u32> = const { Cell::new(0) };
    static FOCUSED: Cell<bool> = const { Cell::new(false) };
    static PROMPT: Cell<i32> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(p: usize) -> i32 {
    if cfg!(feo_asan) || !GUARDED.get() {
        return 0;
    }
    // SAFETY: Darwin returns the upper end of this live thread's stack.
    unsafe {
        let thread = pthread_self();
        let top = pthread_get_stackaddr_np(thread) as usize;
        (top - pthread_get_stacksize_np(thread)..top).contains(&p) as i32
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_haptics_clear(player: i32) {
    let mut counts = CLEARS.get();
    counts[player as usize] += 1;
    CLEARS.set(counts);
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_enter(name: *const c_char) {
    assert!(!name.is_null() && !FOCUSED.replace(true));
    APPLETS.set(APPLETS.get() + 1);
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    assert!(FOCUSED.replace(false));
}
#[unsafe(no_mangle)]
extern "C" fn front_ctrl_support(min: i32, _max: i32) -> i32 {
    assert!(FOCUSED.get() && min > 0);
    let prompt = PROMPT.get();
    if prompt == 1 {
        unsafe { dm_pad_players((1u32 << min.min(8)) - 1) };
    }
    prompt
}

// The bound event pointers designate the live cells in check_pad.
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_bind_system_event(p: *mut i32, automatic: i32) {
    unsafe { *p = automatic };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_system_event(p: *mut i32) {
    unsafe { *p += 2 };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_bound_system_event(p: *mut i32) -> i32 {
    unsafe { *p += 4 };
    1
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(args.len(), 2);
    let sdk = Sdk::load();
    match args[1].as_str() {
        "pad" => check_pad(&sdk),
        "motion" => hid_motion::check_motion(&sdk),
        "extra" => hid_extra::check_extra(&sdk),
        mode => hid_scripts::check_scripts(&sdk, mode),
    }
}

// Retain the original trace format, including sign extension of negative modes.
fn number(n: impl Into<i64>) {
    emit(&n.into());
}

fn pad_reads(sdk: &Sdk, id: u32, n: i32) {
    let styles = [
        (sdk.h_hid_StateFullKey, sdk.h_hid_StatesFullKey),
        (sdk.h_hid_StateHandheld, sdk.h_hid_StatesHandheld),
        (sdk.h_hid_StateJoyDual, sdk.h_hid_StatesJoyDual),
        (sdk.h_hid_StateJoyLeft, sdk.h_hid_StatesJoyLeft),
        (sdk.h_hid_StateJoyRight, sdk.h_hid_StatesJoyRight),
    ];
    let count = n.max(0) as usize;
    assert!(count <= 16);
    // SAFETY: Each history buffer has one canary after the requested states.
    // Icon and controller colours occupy three and two words respectively.
    unsafe {
        number((sdk.h_hid_GetStyle)(&id));
        number((sdk.h_hid_Led)(&id));
        number((sdk.h_hid_GetJoyAssign)(&id));
        for (one, many) in styles {
            let mut states = [NpadState::default(); 17];
            states.as_mut_ptr().write_bytes(0xa5, states.len());
            assert_eq!(many(states.as_mut_ptr(), n, &id), n.max(0));
            assert!(bytes(&states[count..]).iter().all(|&b| b == 0xa5));
            for k in 1..count {
                assert_eq!(states[k].sampling, states[0].sampling - k as i64);
            }
            emit_slice(&states[..=count]);
            one(&mut states[0], &id);
            emit(&states[0]);
        }
        let mut colors = [0xa5a5_a5a5u32; 6];
        let p = colors.as_mut_ptr();
        number((sdk.h_hid_IconColor)(p.cast(), &id));
        emit(&colors);
        number((sdk.h_hid_IconColors)(p.cast(), p.add(3).cast(), &id));
        emit(&colors);
        number((sdk.h_hid_Color)(p, &id));
        number((sdk.h_hid_Color2)(p.add(2), p.add(4), &id));
        emit(&colors);
    }
}

fn peek() {
    let mut buttons = 0;
    let mut axes = [0; 4];
    unsafe { dm_input_peek(&mut buttons, axes.as_mut_ptr()) };
    emit(&buttons);
    emit(&axes);
}

// Draw rounds from the same sequence on both sides, including negative axes,
// signed 16-bit extrema, rail buttons, split pairs and nested applet holds.
fn check_pad(sdk: &Sdk) {
    const IDS: [u32; 11] = [0, 1, 2, 3, 4, 5, 6, 7, 32, 16, 0xff];
    const STYLES: [u32; 15] = [
        1,
        2,
        4,
        6,
        8,
        16,
        0x18,
        0x1e,
        31,
        0x1000,
        0x6000,
        0x7006,
        0x701e,
        0,
        u32::MAX,
    ];
    const BOUNDS: [i32; 7] = [0, 16384, -16384, 16385, -16385, -32768, 32767];
    let events = [const { Cell::new(0i32) }; IDS.len()];
    let mut seed = 0x4b89_5bedu32;
    let mut word = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed
    };
    // SAFETY: Event storage remains live across all calls. Driver callbacks
    // access these cells synchronously. Other input and output pointers
    // designate the specified record or an intentional nullable argument.
    unsafe {
        (sdk.h_hid_InitNpad)();
        for (i, id) in IDS.iter().enumerate() {
            (sdk.h_hid_BindStyleEv)(id, events[i].as_ptr().cast(), (i % 2) as i32);
            let mut out = 0x4321u32;
            assert!(!(sdk.h_hidbus_GetBusHandle)(
                (&raw mut out).cast(),
                id,
                i as u32
            ));
            assert_eq!(out, 0x4321);
        }
        for i in 0..384i32 {
            let index = i as usize;
            GUARDED.set(i % 2 != 0);
            set_mode((i / 5) % 2);
            dm_hid_opmode_changed();
            (sdk.h_hid_SetStyles)(STYLES[index % STYLES.len()]);
            (sdk.h_hid_SetIds)(IDS.as_ptr(), (index % IDS.len() + 1) as u64);
            dm_pad_players(word() & 255);
            (sdk.h_hid_HoldType)(i % 2);
            (sdk.h_hid_SetComm)(i - 2);
            (sdk.h_hid_SetHh)(7 - i);
            number((sdk.h_hid_GetStyles)());
            number((sdk.h_hid_GetHold)());
            number((sdk.h_hid_GetComm)());
            number((sdk.h_hid_GetHh)());
            dm_input_set(
                u64::from(word() & 0xffff),
                BOUNDS[index % 7],
                BOUNDS[(index + 1) % 7],
                -32768,
                32767,
            );
            dm_pad_set(u64::from(word() & 0xffff), 32767, -32768, 0, 0);
            for p in 0..8 {
                let rgb: [u8; 9] = std::array::from_fn(|_| (word() >> 24) as u8);
                let left = if i % 3 != 0 {
                    rgb.as_ptr()
                } else {
                    ptr::null()
                };
                let right = if i % 4 == 0 {
                    rgb.as_ptr()
                } else {
                    ptr::null()
                };
                dm_joy_colors(p, 0, left);
                dm_joy_colors(p, 1, right);
                dm_joy_attach(p, ((i + p * 7) % 16) as u32);
                let buttons = u64::from(word() & 0x0f00_ffff);
                let x = i32::from((word() >> 16) as i16);
                let y = i32::from((word() >> 16) as i16);
                dm_pad_set_player(p, buttons, x, y, -y, -x);
                dm_joy_set(p, 0, buttons & 0x0300_ffff, x, y);
                dm_joy_set(p, 1, buttons & 0x0c00_ffff, -x, -y);
                if (i + p) % 3 == 0 {
                    dm_pad_set_player(p, 0, 0, 0, 0, 0);
                }
            }
            let a = word() >> 29;
            let b = word() >> 29;
            let mut other = u32::MAX;
            (sdk.h_hid_Swap)(&a, &b);
            (sdk.h_hid_JoySingle)(&a);
            (sdk.h_hid_JoySingleT)(&b, i % 2);
            number((sdk.h_hid_JoySingleOut)(&mut other, &a, (i / 2) % 2));
            number(other);
            if i % 3 == 0 {
                number((sdk.h_hid_Merge)(&other, &a));
            }
            if i % 5 == 0 {
                (sdk.h_hid_JoyDual)(&b);
            }
            (sdk.h_hid_Disconnect)(&a);
            if i % 4 == 0 {
                dm_input_hold(1);
            }
            if i % 9 == 0 {
                dm_input_hold(1);
                dm_input_hold(0);
            }
            peek();
            emit(&dm_cheats_keys());
            emit(&dm_input_samples());
            pad_reads(sdk, a, i % 19 - 2);
            dm_input_hold(0);
            peek();
            PROMPT.set(i % 3 - 1);
            let arg = [
                1 + (i % 9) as i8,
                1 + ((i / 3) % 8) as i8,
                0,
                0,
                0,
                (i % 2) as i8,
            ];
            let mut info = [0; 2];
            number((sdk.h_hid_ShowCtrl)(
                info.as_mut_ptr(),
                if i % 23 == 0 {
                    ptr::null()
                } else {
                    arg.as_ptr()
                },
            ));
            emit(&info);
            number((sdk.h_hid_ShowCtrl0)(arg.as_ptr()));
            number(dm_players_reported());
            number(hle_hid_connected_npad());
            for p in -1..=8 {
                number(dm_player_npad(p));
                number(dm_joy_npad(p, 0));
                number(dm_joy_npad(p, 1));
            }
            for (k, id) in IDS.into_iter().enumerate() {
                pad_reads(sdk, id, (i + k as i32) % 5 - 1);
            }
            emit(&events.each_ref().map(Cell::get));
            emit(&CLEARS.get());
            if i % 31 == 0 {
                dm_hid_touch_teardown();
            }
        }
        // A pair rejoins immediately during LR assignment, after 3 s otherwise.
        set_mode(1);
        dm_hid_opmode_changed();
        dm_pad_players(1);
        (sdk.h_hid_SetIds)(IDS.as_ptr(), 10);
        (sdk.h_hid_SetStyles)(0x701e);
        assert_eq!((sdk.h_hid_ShowCtrl0)(ptr::null()), 0);
        for i in 0..256 {
            dm_joy_attach(0, 0);
            dm_joy_attach(0, 3 | (i as u32 & 4));
            let mut other = 0;
            assert_ne!(
                (sdk.h_hid_JoySingleOut)(&mut other, &IDS[0], (i / 2) & 1),
                0
            );
            if i % 2 != 0 {
                (sdk.h_hid_LrStart)();
            } else {
                (sdk.h_hid_LrStop)();
            }
            const L: u64 = 1 << 6;
            const R: u64 = 1 << 7;
            dm_joy_set(0, 0, L, 0, 0);
            dm_joy_set(0, 1, R, 0, 0);
            advance(2_999_999_999);
            dm_joy_set(0, 1, R, 0, 0);
            number(dm_players_reported());
            advance(i as u64 + 1);
            dm_joy_set(0, 0, L, 0, 0);
            number(dm_players_reported());
            pad_reads(sdk, other, i % 3);
            emit(&events.each_ref().map(Cell::get));
        }
        (sdk.h_hid_Swap)(ptr::null(), ptr::null());
        (sdk.h_hid_SetIds)(ptr::null(), 3);
        number((sdk.h_hid_Merge)(ptr::null(), ptr::null()));
        number((sdk.h_hid_Strap)());
        number((sdk.h_hid_StrapArg)(ptr::null()));
        number((sdk.h_hid_FwUpd)(ptr::null()));
        number(APPLETS.get());
        assert!(!FOCUSED.get());
    }
}
