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

#[repr(C)]
pub(crate) struct Touch {
    id: u32,
    x: f32,
    y: f32,
}
#[repr(C)]
pub(crate) struct Finger {
    state: i32,
    reported: i32,
    again: i32,
    x: f32,
    y: f32,
    next_x: f32,
    next_y: f32,
}
#[repr(C)]
pub(crate) struct GestureFinger {
    down: i32,
    pending: i32,
    x: f32,
    y: f32,
}
const _: () = {
    assert!(size_of::<Slots>() == 704);
    assert!(size_of::<Touch>() == 12);
    assert!(size_of::<Finger>() == 28);
    assert!(size_of::<GestureFinger>() == 16);
};
const DOWN: i32 = 1;
const LIFTED: i32 = 2;

// Both entry points run under the host's touch mutex. Gesture tracking has
// a separate pending edge so reads from one API cannot consume the other's.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_touch_apply(
    fingers: &mut [Finger; 16],
    gestures: &mut [GestureFinger; 16],
    input: *const Touch,
    n: i32,
) {
    let mut seen = 0u16;
    if !input.is_null() {
        for i in 0..n {
            let point = unsafe { input.add(i as usize).read_unaligned() };
            let id = point.id as usize;
            if id >= 16 {
                continue;
            }
            seen |= 1 << id;
            let gesture = &mut gestures[id];
            if gesture.down == 0 {
                gesture.pending = 1
            }
            gesture.down = 1;
            (gesture.x, gesture.y) = (point.x, point.y);
            let f = &mut fingers[id];
            if f.state == LIFTED && f.reported != 0 {
                f.again = 1;
                (f.next_x, f.next_y) = (point.x, point.y);
            } else {
                if f.state == 0 {
                    f.reported = 0
                }
                f.state = DOWN;
                (f.x, f.y) = (point.x, point.y);
            }
        }
    }
    for (i, f) in fingers.iter_mut().enumerate() {
        if seen & (1 << i) == 0 {
            gestures[i].down = 0;
            if f.state == DOWN {
                f.state = LIFTED
            }
            f.again = 0;
        }
    }
}

fn pixel(v: f32, size: u32) -> u32 {
    ((v * size as f32) as u32).min(size - 1)
}

// The host zeroes the destination state including padding and supplies up
// to 16 writable 40-byte records. Encode unaligned guest memory explicitly.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_touch_sample(
    fingers: &mut [Finger; 16],
    dst: *mut u8,
    max: i32,
    delta: u64,
) -> i32 {
    if dst.is_null() || max <= 0 {
        return 0;
    }
    let mut used = 0;
    for (id, f) in fingers.iter_mut().enumerate() {
        if f.state == 0 {
            continue;
        }
        let attribute = if f.reported == 0 {
            f.reported = 1;
            1
        } else if f.state == LIFTED {
            2
        } else {
            0
        };
        let fields = [
            delta as u32,
            (delta >> 32) as u32,
            attribute,
            id as u32,
            pixel(f.x, 1280),
            pixel(f.y, 720),
            30,
            30,
            0,
            0,
        ];
        unsafe { dst.cast::<[u32; 10]>().add(used).write_unaligned(fields) }
        if attribute == 2 {
            if f.again != 0 {
                f.state = DOWN;
                f.reported = 0;
                f.again = 0;
                (f.x, f.y) = (f.next_x, f.next_y);
            } else {
                f.state = 0
            }
        }
        used += 1;
        if used == max as usize {
            break;
        }
    }
    used as i32
}

// Clear unseen taps when switching between docked and handheld input. A
// previously reported finger keeps its End edge across a mode change.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_touch_mode_change(
    fingers: &mut [Finger; 16],
    gestures: &mut [GestureFinger; 16],
) -> i32 {
    let mut down = 0;
    for (finger, gesture) in fingers.iter_mut().zip(gestures) {
        if finger.state == LIFTED && finger.reported == 0 {
            finger.state = 0
        }
        if gesture.down != 0 {
            down = 1
        } else {
            gesture.pending = 0
        }
    }
    down
}
