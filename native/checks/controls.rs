// SPDX-License-Identifier: MIT
//! Compare complete player and touch state against the pinned host after
//! synthetic controller, handheld, keyboard and multi-touch transitions.
use std::{
    ffi::{c_char, c_void},
    ptr,
};

type Owner = *const c_void;
#[repr(C)]
#[derive(Debug, PartialEq)]
struct Slots {
    owners: [Owner; 8],
    names: [[u8; 64]; 8],
    held: [Owner; 16],
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Touch {
    id: u32,
    x: f32,
    y: f32,
}

const _: () = assert!(size_of::<Slots>() == 704 && size_of::<Touch>() == 12);

// The original functions are renamed when compiling the upstream objects.
// The second set resolves to the staged Mac ABI and Rust archive.
macro_rules! api {
    ($name:ident,$prefix:literal) => {
        mod $name {
            use super::*;
            unsafe extern "C" {
                #[link_name=concat!($prefix,"pad_slot_of")]
                pub fn find(s: *const Slots, owner: Owner) -> i32;
                #[link_name=concat!($prefix,"pad_slot_mask")]
                pub fn mask(s: *const Slots) -> u32;
                #[link_name=concat!($prefix,"pad_slots_reset")]
                pub fn reset(s: *mut Slots);
                #[link_name=concat!($prefix,"pad_slot_hold_until_release")]
                pub fn hold(s: *mut Slots, owner: Owner);
                #[link_name=concat!($prefix,"pad_slot_ready")]
                pub fn ready(s: *mut Slots, owner: Owner, buttons: u64) -> i32;
                #[link_name=concat!($prefix,"pad_slot_take")]
                pub fn take(s: *mut Slots, owner: Owner, name: *const c_char) -> i32;
                #[link_name=concat!($prefix,"pad_slot_take_lowest")]
                pub fn lowest(s: *mut Slots, owner: Owner, name: *const c_char) -> i32;
                #[link_name=concat!($prefix,"pad_slot_free")]
                pub fn free(s: *mut Slots, owner: Owner) -> i32;
                #[link_name=concat!($prefix,"dm_touch_set")]
                pub fn set(points: *const Touch, n: i32);
                #[link_name=concat!($prefix,"dm_touch_mode_change")]
                pub fn mode();
                #[link_name=concat!($prefix,"touch_fill_n")]
                pub fn fill(out: *mut u8, n: i32, now: u64, handheld: i32) -> i32;
                #[link_name=concat!($prefix,"gesture_fill")]
                pub fn gesture(out: *mut u8, n: i32, now: u64) -> i32;
            }
        }
    };
}
api!(reference, "ref_");
api!(native, "");

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn coord(&mut self) -> f32 {
        ((self.next() % 2001) as i32 - 500) as f32 * 0.001
    }
}

fn slots(rng: &mut Rng, trial: usize) {
    let devices = [0u8; 21];
    let names = [
        ptr::null(),
        c"".as_ptr(),
        c"controller".as_ptr(),
        c"Keyboard".as_ptr(),
        c"pad 2".as_ptr(),
        c"pad 3".as_ptr(),
        c"this nickname is considerably longer than the maximum stored name of a single player"
            .as_ptr(),
        c"Gamepad • 4".as_ptr(),
        c"pad 1".as_ptr(),
    ];
    let initial = || Slots {
        owners: [ptr::null(); 8],
        names: [[0xaa; 64]; 8],
        held: [ptr::null(); 16],
    };
    let (mut a, mut b) = (initial(), initial());
    // SAFETY: slots are disjoint. Names are static C strings or null, and
    // live array elements give stable opaque handles for this trial.
    unsafe {
        native::reset(&mut a);
        reference::reset(&mut b);
        for step in 0..500 {
            let id = rng.next() as usize % devices.len();
            let owner = if id == 0 {
                ptr::null()
            } else {
                ptr::from_ref(&devices[id]).cast()
            };
            let name = names[rng.next() as usize % names.len()];
            let buttons = if rng.next() & 1 != 0 {
                1u64 << (rng.next() % 64)
            } else {
                0
            };
            match rng.next() % 9 {
                0 | 1 => assert_eq!(
                    native::take(&mut a, owner, name),
                    reference::take(&mut b, owner, name)
                ),
                2 => assert_eq!(
                    native::lowest(&mut a, owner, name),
                    reference::lowest(&mut b, owner, name)
                ),
                3 => {
                    native::hold(&mut a, owner);
                    reference::hold(&mut b, owner);
                }
                4 | 5 => assert_eq!(
                    native::ready(&mut a, owner, buttons),
                    reference::ready(&mut b, owner, buttons)
                ),
                _ => assert_eq!(native::free(&mut a, owner), reference::free(&mut b, owner)),
            }
            assert_eq!(native::find(&a, owner), reference::find(&b, owner));
            assert_eq!(native::mask(&a), reference::mask(&b));
            assert_eq!(a, b, "trial {trial}, controller step {step}");
        }
    }
}

fn taps(rng: &mut Rng, trial: usize, now: &mut u64) {
    for step in 0..200 {
        let mut points = [Touch::default(); 20];
        let n = rng.next() as usize % 21;
        for p in &mut points[..n] {
            *p = Touch {
                id: rng.next() % 21,
                x: rng.coord(),
                y: rng.coord(),
            };
        }
        // SAFETY: points contains n valid elements. Each deliberately unaligned
        // output holds the largest possible report and has two guard bytes.
        unsafe {
            native::set(points.as_ptr(), n as i32);
            reference::set(points.as_ptr(), n as i32);
            *now += 1_000_000 * u64::from(rng.next() % 600);
            if rng.next() % 19 == 0 {
                native::mode();
                reference::mode();
            }
            let mut a = [0xdd; 16 * 0x60 + 2];
            let mut b = a;
            let n = (rng.next() % 22) as i32 - 2;
            let handheld = (rng.next() % 3) as i32;
            if rng.next() % 4 != 0 {
                assert_eq!(
                    native::fill(a[1..].as_mut_ptr(), n, *now, handheld),
                    reference::fill(b[1..].as_mut_ptr(), n, *now, handheld)
                );
                assert_eq!(a, b, "trial {trial}, touch step {step}");
            }
            if rng.next() % 3 != 0 {
                assert_eq!(
                    native::gesture(a[1..].as_mut_ptr(), n, *now),
                    reference::gesture(b[1..].as_mut_ptr(), n, *now)
                );
                assert_eq!(a, b, "trial {trial}, gesture step {step}");
            }
        }
    }
}

fn main() {
    let mut rng = Rng(0xbbc6b524);
    let mut now = 0;
    for trial in 0..200 {
        slots(&mut rng, trial);
        taps(&mut rng, trial, &mut now);
    }
    println!(
        "200 independent player-slot schedules (100000 operations), 40000 multi-touch updates and gesture samples matched"
    );
}
