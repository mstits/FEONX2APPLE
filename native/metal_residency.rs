// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Recycled render-target heaps and compressed resolution families.
//! Each heap pointer carries a retained reference. A match transfers that
//! reference to the caller. Trim returns detached heaps for unlocked release.
//! Locked table storage uses the driver's allocator so teardown may free it.

use core::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

type Object = *mut c_void;
type Held = unsafe extern "C" fn(u64) -> i32;

unsafe extern "C" {
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn feo_res_resize(data: Object, size: usize, reason: *const c_char) -> Object;
    fn own_note(serial: u64);
}

#[repr(C)]
struct List<T> {
    entries: *mut T,
    count: u32,
    capacity: u32,
}

impl<T: Copy> List<T> {
    fn values(&mut self) -> &mut [T] {
        if self.count == 0 {
            return &mut [];
        }
        // The renderer creates empty lists only. Appending initializes every
        // element of the live prefix before publishing the incremented count.
        unsafe { slice::from_raw_parts_mut(self.entries, self.count as usize) }
    }

    fn insert(&mut self, value: T, initial: u32, reason: &CStr) {
        if self.count == self.capacity {
            let next = self.capacity.saturating_mul(2).max(initial);
            if next == self.capacity {
                std::process::abort();
            }
            self.entries = unsafe {
                feo_res_resize(
                    self.entries.cast(),
                    next as usize * size_of::<T>(),
                    reason.as_ptr(),
                )
                .cast()
            };
            self.capacity = next;
        }
        unsafe { self.entries.add(self.count as usize).write(value) };
        self.count += 1;
    }

    fn remove(&mut self, index: usize) -> T {
        let entries = self.values();
        let value = entries[index];
        entries[index] = entries[entries.len() - 1];
        self.count -= 1;
        value
    }
}

struct Guard(*mut u32);

impl Guard {
    unsafe fn acquire(lock: *mut u32) -> Self {
        unsafe { os_unfair_lock_lock(lock) };
        Self(lock)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}

#[repr(C)]
struct Locked<T> {
    data: UnsafeCell<T>,
    lock: UnsafeCell<u32>,
}

impl<T> Locked<T> {
    fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        // The same unfair lock is used by the remaining renderer readers
        // (memory statistics and shutdown). No reference outlives this call.
        let _guard = unsafe { Guard::acquire(self.lock.get()) };
        f(unsafe { &mut *self.data.get() })
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Heap {
    object: Object,
    size: u64,
    since: u64,
    // Storage and CPU cache mode are fixed at heap creation. Cache them
    // once on retirement instead of messaging every best-fit candidate.
    storage: u64,
    cache: u64,
}

#[repr(C)]
struct Heaps {
    list: List<Heap>,
    bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Family {
    owner: Object,
    pool: *const c_void,
    offset: i64,
    format: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Serial {
    id: u64,
    dimensions: u64,
}

type SerialSet = Locked<List<Serial>>;
type Families = Locked<List<Family>>;
type Cache = Locked<Heaps>;

const _: () = {
    assert!(size_of::<Heap>() == 40);
    assert!(size_of::<Serial>() == 16 && size_of::<Family>() == 32);
    assert!(size_of::<SerialSet>() == 24 && size_of::<Families>() == 24);
    assert!(size_of::<Cache>() == 32);
    assert!(core::mem::offset_of!(Cache, lock) == 24);
};

#[unsafe(no_mangle)]
extern "C" fn res_budget_pressure(bytes: u64, working_set: u64) -> i32 {
    if bytes == 0 || working_set == 0 {
        return 0;
    }
    let percent = working_set / 100;
    i32::from(bytes >= percent * 75)
        + i32::from(bytes >= percent * 85)
        + i32::from(bytes >= percent * 92)
}

fn small(working_set: u64) -> bool {
    working_set != 0 && working_set < 6 << 30
}

#[unsafe(no_mangle)]
extern "C" fn rh_new_heap_size(size: u64, on: i32, working_set: u64) -> u64 {
    if on == 0 || small(working_set) {
        size
    } else {
        size.wrapping_add((size / 8).min(4 << 20))
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_heap_wait(cache: &Cache, entry: Heap) {
    cache.with(|s| {
        s.list.insert(entry, 64, c"the recycled texture heaps");
        s.bytes = s.bytes.wrapping_add(entry.size);
    });
}

#[unsafe(no_mangle)]
extern "C" fn feo_heap_acquire(cache: &Cache, size: u64, storage: u64, mode: u64) -> Object {
    let top = size.wrapping_add(size / 2);
    cache.with(|s| {
        let mut best = None;
        let mut limit = top;
        for (i, e) in s.list.values().iter().enumerate() {
            if e.size < size || e.size > limit || e.storage != storage || e.cache != mode {
                continue;
            }
            best = Some(i);
            if e.size == size {
                break;
            }
            limit = e.size - 1;
        }
        let Some(i) = best else {
            return ptr::null_mut();
        };
        let e = s.list.remove(i);
        s.bytes = s.bytes.saturating_sub(e.size);
        e.object
    })
}

#[repr(C)]
struct Batch {
    bytes: u64,
    count: u32,
    more: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_heap_trim(
    cache: &Cache,
    all: i32,
    now: u64,
    working_set: u64,
    drop: *mut Object,
) -> Batch {
    let cap = if small(working_set) {
        64 << 20
    } else {
        256 << 20
    };
    cache.with(|s| {
        let mut batch = Batch {
            bytes: 0,
            count: 0,
            more: 0,
        };
        while s.list.count != 0 && batch.count < 64 {
            let entries = s.list.values();
            let mut oldest = 0;
            for i in 1..entries.len() {
                if entries[i].since < entries[oldest].since {
                    oldest = i;
                }
            }
            if all == 0 && now.wrapping_sub(entries[oldest].since) < 3_000_000_000 && s.bytes <= cap
            {
                break;
            }
            let e = s.list.remove(oldest);
            unsafe {
                drop.add(batch.count as usize).write(e.object);
            }
            batch.bytes = batch.bytes.wrapping_add(e.size);
            s.bytes = s.bytes.wrapping_sub(e.size);
            batch.count += 1;
        }
        batch.more = i32::from(all != 0 && s.list.count != 0);
        batch
    })
}

#[unsafe(no_mangle)]
extern "C" fn feo_family_insert(
    cache: &Families,
    owner: Object,
    pool: *const c_void,
    offset: i64,
    format: u32,
) {
    cache.with(|list| {
        list.insert(
            Family {
                owner,
                pool,
                offset,
                format,
            },
            16,
            c"compressed image family list",
        )
    });
}

#[unsafe(no_mangle)]
extern "C" fn feo_family_remove(cache: &Families, owner: Object) {
    cache.with(|list| {
        if let Some(i) = list.values().iter().position(|v| v.owner == owner) {
            list.remove(i);
        }
    });
}

// Tracking callers hold the registry lock. Prune vanished serials only on
// insertion, so updating a known size never performs registry probes.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_family_track(set: &SerialSet, id: u64, dimensions: u64, held: Held) {
    set.with(|list| {
        let values = list.values();
        if let Some(old) = values.iter_mut().find(|v| v.id == id) {
            old.dimensions = dimensions;
            return;
        }
        let mut keep = 0;
        for i in 0..values.len() {
            if unsafe { held(values[i].id) } != 0 {
                values[keep] = values[i];
                keep += 1;
            }
        }
        list.count = keep as u32;
        list.insert(
            Serial { id, dimensions },
            8,
            c"resolution family pool serials",
        );
    });
}

// Notify owners after both locks are released. Use stack space for the
// usual small family and preserve the original fallible growth boundary.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_family_changed(
    set: &SerialSet,
    registry: *mut u32,
    held: Held,
    previous: u64,
    current: u64,
) {
    let mut local = [0u64; 32];
    let mut extra = Vec::<u64>::new();
    let mut count = 0;
    set.with(|list| {
        if list.count == 0 {
            return;
        }
        let _registry = unsafe { Guard::acquire(registry) };
        let values = list.values();
        let mut keep = 0;
        for i in 0..values.len() {
            let e = values[i];
            if unsafe { held(e.id) } == 0 {
                continue;
            }
            values[keep] = e;
            keep += 1;
            if e.dimensions != previous && e.dimensions != current {
                continue;
            }
            if count < local.len() {
                local[count] = e.id;
            } else {
                if count.is_power_of_two() && extra.try_reserve_exact(count).is_err() {
                    break;
                }
                extra.push(e.id);
            }
            count += 1;
        }
        list.count = keep as u32;
    });
    for &id in local[..count.min(local.len())].iter().chain(&extra) {
        unsafe { own_note(id) };
    }
}
