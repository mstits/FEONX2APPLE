// SPDX-License-Identifier: MIT
//! Compare player slots with the pinned host after each controller transition.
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

const _: () = assert!(size_of::<Slots>() == 704);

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

fn main() {
    let mut rng = Rng(0xbbc6b524);
    for trial in 0..200 {
        slots(&mut rng, trial);
    }
    println!("200 independent player-slot schedules (100000 operations) matched");
}
