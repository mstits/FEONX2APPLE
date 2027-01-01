// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Frame scratch and private geometry scratch. The submitter owns each pool.
//! A block moves between in-flight and active lists with its one +1 Metal
//! reference. Neither list lookup nor moving a block sends an Objective-C
//! message. Only the allocation and residency callbacks touch the device.
use core::{cmp::Reverse, ffi::c_void, ptr};

const KEEP: usize = 32 << 20;
const KEEP_BLOCKS: usize = 4;
const IDLE: u64 = 600;
const PRIVATE_STEP: usize = 16 << 20;

#[repr(C)]
struct Block {
    buffer: *mut c_void,
    cpu: *mut u8,
    gpu: u64,
    used: usize,
    len: usize,
    fence: u64,
}

// The backing reference is transferred from create to retire exactly once.
// During teardown residency has already been reset independently.
#[repr(C)]
struct Device {
    create: unsafe extern "C" fn(usize, usize, i32) -> Block,
    retire: unsafe extern "C" fn(*mut c_void, usize, i32, i32),
}

#[derive(Default)]
struct Pool {
    idle: Vec<Block>,
    active: Vec<Block>,
    current: Option<usize>,
    // The next submission can start at the tail of the previous shared
    // block. It cannot overwrite the earlier bytes even if the GPU is done.
    next: *mut c_void,
}

impl Pool {
    fn take(&mut self, n: usize, done: u64, private: bool, dev: &Device) -> usize {
        let candidate = self
            .idle
            .iter()
            .enumerate()
            .filter(|(_, b)| b.fence != 0 && b.fence <= done && b.len >= n)
            .min_by_key(|(_, b)| (b.len, Reverse(b.fence)))
            .map(|(i, _)| i);
        let block = if let Some(i) = candidate {
            let mut block = self.idle.remove(i);
            if block.buffer == self.next {
                self.next = ptr::null_mut();
            }
            block.used = 0;
            block.fence = 0;
            block
        } else {
            let len = if private {
                let len = n.wrapping_add(PRIVATE_STEP - 1) & !(PRIVATE_STEP - 1);
                let len = len.max(64 << 20);
                // Growing geometry runs should not strand smaller completed
                // blocks until the normal idle threshold.
                self.trim(done, true, dev, |b| b.len < len);
                len
            } else {
                n.max(4 << 20)
            };
            unsafe { (dev.create)(len, n, i32::from(private)) }
        };
        let i = self.active.len();
        self.active.push(block);
        self.current = Some(i);
        i
    }

    fn trim(
        &mut self,
        done: u64,
        private: bool,
        dev: &Device,
        mut eligible: impl FnMut(&Block) -> bool,
    ) -> (u32, u64) {
        let mut count = 0;
        let mut freed = 0;
        for i in (0..self.idle.len()).rev() {
            let b = &self.idle[i];
            if b.fence == 0 || b.fence > done || !eligible(b) {
                continue;
            }
            let b = self.idle.remove(i);
            if b.buffer == self.next {
                self.next = ptr::null_mut();
            }
            count += 1;
            freed += b.len as u64;
            unsafe { (dev.retire)(b.buffer, b.len, i32::from(private), 1) }
        }
        (count, freed)
    }

    fn begin(&mut self, done: u64, fence: u64, trim: bool, dev: &Device) -> *mut Block {
        self.current = None;
        let mut usual = self
            .idle
            .iter()
            .chain(&self.active)
            .filter(|b| b.len <= KEEP)
            .count();
        self.trim(done, false, dev, |b| {
            if fence < b.fence.wrapping_add(IDLE) {
                return false;
            }
            if b.len > KEEP {
                return true;
            }
            if trim && usual > KEEP_BLOCKS {
                usual -= 1;
                return true;
            }
            false
        });
        let next = core::mem::take(&mut self.next);
        if !next.is_null()
            && let Some(i) = self.idle.iter().position(|b| b.buffer == next)
        {
            self.current = Some(self.active.len());
            self.active.push(self.idle.remove(i));
            return self.active.last_mut().unwrap();
        }
        ptr::null_mut()
    }

    fn commit(&mut self, fence: u64, share: bool) {
        self.next = self
            .current
            .take()
            .and_then(|i| self.active.get(i))
            .filter(|b| share && b.len <= KEEP && b.len - b.used >= 256)
            .map_or(ptr::null_mut(), |b| b.buffer);
        for b in &mut self.active {
            b.fence = fence;
        }
        self.idle.append(&mut self.active);
    }

    fn geometry_take(&mut self, n: usize, done: u64, dev: &Device) -> u64 {
        let n = align(n);
        let fits = |b: &Block| n <= b.len - b.used;
        let index = self
            .current
            .filter(|&i| fits(&self.active[i]))
            .or_else(|| {
                self.active
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| fits(b))
                    .min_by_key(|(_, b)| b.len - b.used)
                    .map(|(i, _)| i)
            })
            .unwrap_or_else(|| self.take(n, done, true, dev));
        self.current = Some(index);
        let b = &mut self.active[index];
        let gpu = b.gpu.wrapping_add(b.used as u64);
        b.used += n;
        gpu
    }

    fn reset_geometry(&mut self) {
        // A new geometry encoder starts behind a full queue barrier.
        self.current = None;
        let mut largest = 0;
        for (i, b) in self.active.iter_mut().enumerate() {
            b.used = 0;
            if b.len > largest {
                largest = b.len;
                self.current = Some(i);
            }
        }
    }
}

fn align(n: usize) -> usize {
    n.wrapping_add(255) & !255
}

unsafe fn pool<'a>(slot: *mut *mut Pool) -> &'a mut Pool {
    unsafe {
        if (*slot).is_null() {
            *slot = Box::into_raw(Box::<Pool>::default());
        }
        &mut **slot
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arena_begin(
    slot: *mut *mut Pool,
    done: u64,
    fence: u64,
    trim: i32,
    dev: *const Device,
) -> *mut Block {
    unsafe { pool(slot).begin(done, fence, trim != 0, &*dev) }
}

// This pointer is borrowed until the next growth, begin, commit or teardown.
// In particular, callers save their slot's CPU and GPU addresses immediately.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arena_grow(
    slot: *mut *mut Pool,
    n: usize,
    done: u64,
    dev: *const Device,
) -> *mut Block {
    let p = unsafe { pool(slot) };
    let index = p.take(n, done, false, unsafe { &*dev });
    &mut p.active[index]
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arena_commit(
    shared: *mut Pool,
    private: *mut Pool,
    fence: u64,
    done: u64,
    head: u64,
    share: i32,
    dev: *const Device,
) {
    if let Some(p) = unsafe { private.as_mut() } {
        p.commit(fence, false);
        p.trim(done, true, unsafe { &*dev }, |b| {
            head >= b.fence.wrapping_add(IDLE)
        });
    }
    if let Some(p) = unsafe { shared.as_mut() } {
        p.commit(fence, share != 0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_geometry_reset(private: *mut Pool) {
    if let Some(p) = unsafe { private.as_mut() } {
        p.reset_geometry();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_geometry_fits(private: *const Pool, n: usize) -> i32 {
    i32::from(unsafe { private.as_ref() }.is_some_and(|p| {
        let n = align(n);
        p.active.iter().any(|b| n <= b.len - b.used)
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_geometry_take(
    slot: *mut *mut Pool,
    n: usize,
    done: u64,
    dev: *const Device,
) -> u64 {
    unsafe { pool(slot).geometry_take(n, done, &*dev) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_geometry_trim(
    private: *mut Pool,
    idle: u64,
    count: *mut u32,
    done: u64,
    head: u64,
    dev: *const Device,
) -> u64 {
    let (n, bytes) = unsafe { private.as_mut() }.map_or((0, 0), |p| {
        p.trim(done, true, unsafe { &*dev }, |b| {
            head >= b.fence.wrapping_add(idle)
        })
    });
    if let Some(out) = unsafe { count.as_mut() } {
        *out = n;
    }
    bytes
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arena_free(slot: *mut *mut Pool, private: i32, dev: *const Device) {
    let raw = unsafe { slot.replace(ptr::null_mut()) };
    if !raw.is_null() {
        let p = unsafe { Box::from_raw(raw) };
        for b in p.active.into_iter().chain(p.idle) {
            unsafe { ((*dev).retire)(b.buffer, b.len, private, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    static CREATED: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn create(len: usize, min: usize, priv_: i32) -> Block {
        assert!(len >= min);
        if priv_ != 0 {
            assert!(len >= 64 << 20 && len.is_multiple_of(PRIVATE_STEP));
        }
        let id = CREATED.fetch_add(1, Relaxed) + 1;
        Block {
            buffer: ptr::without_provenance_mut(id),
            cpu: ptr::null_mut(),
            gpu: (id as u64) << 32,
            len,
            used: 0,
            fence: 0,
        }
    }
    unsafe extern "C" fn retire(buffer: *mut c_void, _len: usize, _priv: i32, _trim: i32) {
        assert!(!buffer.is_null());
        RELEASED.fetch_add(1, Relaxed);
    }

    #[test]
    fn completion_sharing_and_geometry_barriers() {
        let dev = Device { create, retire };
        let (mut shared, mut private) = (ptr::null_mut(), ptr::null_mut());
        let mut previous = None;
        let mut serial = 1u64;
        unsafe {
            for round in 0..1024usize {
                let done = serial.saturating_sub((round % 13) as u64 + 1);
                let cur = feo_arena_begin(&mut shared, done, serial, 1, &dev);
                if let Some((gpu, used)) = previous {
                    assert_eq!(((*cur).gpu, (*cur).used), (gpu, used));
                } else {
                    assert!(cur.is_null());
                }
                let n = align(127 + round * 917);
                let block = if cur.is_null() || (*cur).len - (*cur).used < n {
                    feo_arena_grow(&mut shared, n, done, &dev)
                } else {
                    cur
                };
                (*block).used += n;
                let share = round % 7 != 0;
                previous = (share && (*block).len - (*block).used >= 256)
                    .then_some(((*block).gpu, (*block).used));
                let request = 1 + round * 317;
                let gpu = feo_geometry_take(&mut private, request, done, &dev);
                assert_eq!(feo_geometry_fits(private, request), 1);
                assert_eq!(
                    feo_geometry_take(&mut private, request, done, &dev),
                    gpu + align(request) as u64
                );
                feo_geometry_reset(private);
                assert_eq!(feo_geometry_take(&mut private, request, done, &dev), gpu);
                feo_arena_commit(
                    shared,
                    private,
                    serial,
                    done,
                    serial,
                    i32::from(share),
                    &dev,
                );
                if round % 17 == 0 {
                    feo_geometry_trim(private, 0, ptr::null_mut(), done, serial, &dev);
                    assert!((*private).idle.iter().all(|b| b.fence > done));
                }
                serial += 1;
            }
            feo_arena_free(&mut shared, 0, &dev);
            feo_arena_free(&mut private, 1, &dev);
            assert!(shared.is_null() && private.is_null());
        }
        assert_eq!(CREATED.load(Relaxed), RELEASED.load(Relaxed));
    }
}
