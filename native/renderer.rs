// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Presentation history shared by queue, drawable and timing callbacks. Keep
// the existing leaf mutex so writers from different callback threads publish
// an entire timing record and its generation in one operation.
use core::ffi::{CStr, c_char, c_void};

const CAP: usize = 1024;
const UNTIMED: f64 = -2.0;
#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    ticket: u64,
    stamp: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Link {
    ticket: u64,
    target: f64,
    lead: f64,
    gap: f64,
    ticks: i32,
}
#[repr(C)]
struct Data {
    last_timed: u64,
    presented: [Time; CAP],
    links: [Link; CAP],
    queued: [Time; CAP],
}
#[repr(C)]
struct History {
    // Opaque Darwin pthread_mutex_t. Never construct a Rust reference to it.
    mutex: [u64; 8],
    data: Data,
}
const _: () = {
    assert!(size_of::<Time>() == 16 && size_of::<Link>() == 40);
    assert!(size_of::<History>() == 73800);
};
unsafe extern "C" {
    fn pthread_mutex_lock(m: *mut c_void) -> i32;
    fn pthread_mutex_unlock(m: *mut c_void) -> i32;
}

// The host keeps an initialized, pinned History alive through every call.
// Borrow the payload only under the lock and return values by copy. The
// closures below cannot panic or call into other renderer code.
unsafe fn locked<T: Default>(h: *mut History, work: impl FnOnce(&mut Data) -> T) -> T {
    if h.is_null() {
        return T::default();
    }
    let m = h.cast::<c_void>();
    unsafe {
        if pthread_mutex_lock(m) != 0 {
            return T::default();
        }
        let result = work(&mut (*h).data);
        pthread_mutex_unlock(m);
        result
    }
}
fn slot(n: u64) -> usize {
    n as usize % CAP
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_present_history_put(h: *mut History, n: u64, t: f64) {
    if n == 0 {
        return;
    }
    unsafe {
        locked(h, |d| {
            let entry = &mut d.presented[slot(n)];
            if n >= entry.ticket {
                *entry = Time {
                    ticket: n,
                    stamp: t,
                };
                if t > 0.0 {
                    d.last_timed = d.last_timed.max(n)
                }
            }
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_present_history_get(h: *mut History, n: u64) -> f64 {
    if n == 0 {
        return 0.0;
    }
    unsafe {
        locked(h, |d| {
            let e = d.presented[slot(n)];
            if e.ticket != n {
                0.0
            } else if e.stamp < 0.0 {
                -1.0
            } else {
                e.stamp
            }
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_present_history_pacing(
    h: *mut History,
    n: u64,
    since: u64,
    current: *mut f64,
    previous: *mut f64,
) {
    if current.is_null() || previous.is_null() {
        return;
    }
    let (now, prev) = unsafe {
        locked(h, |d| {
            let last = n.wrapping_sub(1);
            let a = d.presented[slot(n)];
            let b = d.presented[slot(last)];
            let mut t = if a.ticket == n && n >= since {
                a.stamp
            } else {
                0.0
            };
            // An untimed drawable only implies a miss on a display that has
            // already sent a timestamp. Explicit drops remain visible everywhere.
            if t == UNTIMED {
                t = if d.last_timed != 0 && d.last_timed >= since {
                    -1.0
                } else {
                    0.0
                }
            }
            let prev = if n > since && b.ticket == last && b.stamp > 0.0 {
                b.stamp
            } else {
                0.0
            };
            (t, prev)
        })
    };
    unsafe {
        current.write_unaligned(now);
        previous.write_unaligned(prev)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_link_history_put(h: *mut History, value: Link) {
    if value.ticket == 0 {
        return;
    }
    unsafe {
        locked(h, |d| {
            let e = &mut d.links[slot(value.ticket)];
            if value.ticket >= e.ticket {
                *e = value
            }
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_link_history_get(h: *mut History, n: u64, out: *mut Link) -> i32 {
    if n == 0 || out.is_null() {
        return 0;
    }
    let Some(value) = (unsafe {
        locked(h, |d| {
            let e = d.links[slot(n)];
            (e.ticket == n).then_some(e)
        })
    }) else {
        return 0;
    };
    unsafe { out.write_unaligned(value) }
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_queue_history_put(h: *mut History, n: u64, ms: f64) {
    if n == 0 {
        return;
    }
    unsafe {
        locked(h, |d| {
            let e = &mut d.queued[slot(n)];
            if n >= e.ticket {
                *e = Time {
                    ticket: n,
                    stamp: ms,
                }
            }
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_queue_history_get(h: *mut History, n: u64, out: *mut f64) -> i32 {
    if n == 0 || out.is_null() {
        return 0;
    }
    let Some(ms) = (unsafe {
        locked(h, |d| {
            let e = d.queued[slot(n)];
            (e.ticket == n).then_some(e.stamp)
        })
    }) else {
        return 0;
    };
    unsafe { out.write_unaligned(ms) }
    1
}

// Only linear samplers spanning mip levels should pick up the user's floor.
// A single-level view must preserve lookup-table and atlas sampling.
#[unsafe(no_mangle)]
extern "C" fn nvn_aniso_floor(
    min: i32,
    mag: i32,
    cmp: i32,
    reduction: i32,
    lod_min: f32,
    lod_max: f32,
    aniso: f32,
    floor: i32,
) -> f32 {
    let lo = if lod_min < 0.0 { 0.0 } else { lod_min };
    if floor <= 1
        || mag == 0
        || !matches!(min, 3 | 5)
        || cmp != 0
        || reduction != 0
        || lod_max <= lo
    {
        aniso
    } else {
        aniso.max(floor as f32)
    }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_aniso_tex(levels: u32) -> i32 {
    i32::from(levels != 1)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_aniso_env(value: *const c_char) -> i32 {
    if value.is_null() {
        return 0;
    }
    // Match base-10 strtol, including leading ASCII whitespace and plus.
    let mut s = unsafe { CStr::from_ptr(value) }.to_bytes();
    while matches!(s.first(), Some(b' ' | 9..=13)) {
        s = &s[1..]
    }
    s = s.strip_prefix(b"+").unwrap_or(s);
    let mut n = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return 0;
        }
        n = n * 10 + i32::from(b - b'0');
        if n > 16 {
            return 0;
        }
    }
    if n >= 2 { n } else { 0 }
}

#[repr(C)]
struct Alias {
    from: usize,
    real: usize,
    len: usize,
    relative: usize,
}

// Alias the real pages of the pool and allow a zero-filled tail past the
// final row. Mach remapping and Metal's deallocator stay in Objective-C.
fn alias(from: usize, length: usize, off: usize, need: usize, page: usize) -> Option<Alias> {
    if !page.is_power_of_two() || from == 0 || from & (page - 1) != 0 || off >= length || need == 0
    {
        return None;
    }
    let relative = off & (page - 1);
    let low = off - relative;
    let len = relative.checked_add(need)?.checked_next_multiple_of(page)?;
    let real = (length - low).checked_next_multiple_of(page)?.min(len);
    let from = from.checked_add(low)?;
    from.checked_add(real)?;
    Some(Alias {
        from,
        real,
        len,
        relative,
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rows_plan(
    from: usize,
    length: usize,
    off: usize,
    need: usize,
    page: usize,
    out: *mut Alias,
) -> i32 {
    if out.is_null() {
        return 0;
    }
    let Some(plan) = alias(from, length, off, need, page) else {
        return 0;
    };
    unsafe { out.write_unaligned(plan) }
    1
}
