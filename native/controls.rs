// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// The Mac controller loop serializes slot updates. Owner handles are opaque
// identities, never dereferenced or retained by Rust.
use core::ffi::{c_char, c_void};
type Owner = *const c_void;
const PLAYERS: usize = 8;
#[repr(C)]
pub(crate) struct Slots {
    owners: [Owner; PLAYERS],
    names: [[u8; 64]; PLAYERS],
    held: [Owner; 2 * PLAYERS],
}
impl Slots {
    fn find(&self, owner: Owner) -> i32 {
        if owner.is_null() {
            return -1;
        }
        self.owners
            .iter()
            .position(|p| *p == owner)
            .map_or(-1, |i| i as i32)
    }

    // Match the full C name, then save a bounded label. A name longer than
    // the field is truncated for storage and never matches a shorter one.
    unsafe fn take(&mut self, owner: Owner, name: *const c_char, lowest: bool) -> i32 {
        let previous = self.find(owner);
        if previous >= 0 || owner.is_null() {
            return previous;
        }
        let mut bytes = [0u8; 64];
        let mut n = 0;
        if !name.is_null() {
            for dst in &mut bytes {
                *dst = unsafe { *name.cast::<u8>().add(n) };
                if *dst == 0 {
                    break;
                }
                n += 1;
            }
        }
        let free = || (0..PLAYERS).filter(|&i| self.owners[i].is_null());
        let choice = if lowest {
            free().next()
        } else {
            let same = if n > 0 && n < 64 {
                free().find(|&i| self.names[i][..=n] == bytes[..=n])
            } else {
                None
            };
            same.or_else(|| self.owners[0].is_null().then_some(0))
                .or_else(|| free().find(|&i| self.names[i][0] == 0))
                .or_else(|| free().next())
        };
        let Some(i) = choice else { return -1 };
        self.owners[i] = owner;
        let len = n.min(63);
        self.names[i][..len].copy_from_slice(&bytes[..len]);
        self.names[i][len] = 0;
        i as i32
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_of(s: &Slots, owner: Owner) -> i32 {
    s.find(owner)
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slots_reset(s: *mut Slots) {
    if !s.is_null() {
        unsafe { s.write_bytes(0, 1) }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_hold_until_release(s: &mut Slots, owner: Owner) {
    if owner.is_null() || s.held.contains(&owner) {
        return;
    }
    if let Some(p) = s.held.iter_mut().find(|p| p.is_null()) {
        *p = owner
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_ready(s: &mut Slots, owner: Owner, buttons: u64) -> i32 {
    if !owner.is_null()
        && let Some(p) = s.held.iter_mut().find(|p| **p == owner)
    {
        if buttons == 0 {
            *p = core::ptr::null()
        }
        return 0;
    }
    i32::from(buttons != 0)
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_take(
    s: &mut Slots,
    owner: Owner,
    name: *const c_char,
) -> i32 {
    unsafe { s.take(owner, name, false) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_take_lowest(
    s: &mut Slots,
    owner: Owner,
    name: *const c_char,
) -> i32 {
    unsafe { s.take(owner, name, true) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_free(s: &mut Slots, owner: Owner) -> i32 {
    for held in &mut s.held {
        if *held == owner {
            *held = core::ptr::null()
        }
    }
    let index = s.find(owner);
    if index >= 0 {
        s.owners[index as usize] = core::ptr::null()
    }
    index
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pad_slot_mask(s: &Slots) -> u32 {
    s.owners
        .iter()
        .enumerate()
        .fold(0, |bits, (i, p)| bits | (u32::from(!p.is_null()) << i))
}

const _: () = assert!(size_of::<Slots>() == 704);
