// SPDX-License-Identifier: MIT
// The same synthetic addresses, callbacks and clocks drive the pin and
// Rust. No physical page is actually remapped by this fixture.
use super::*;
use core::{cell::RefCell, ffi::CStr, mem};

unsafe extern "C" {
    fn ref_reserve(pool: *mut Pool) -> *mut u8;
    fn ref_taken(pool: *mut Pool);
    fn ref_release(pool: *mut Pool);
    fn ref_map(v: *mut Reservation, request: *const Request) -> i32;
    fn ref_collect();
    fn ref_reset();
    fn ref_begin(fence: u64, sub: u64);
    fn ref_end();
    fn ref_gen() -> u64;
    fn ref_active() -> i32;
    fn ref_stats(shadow: *mut u64, snap: *mut u64);
    fn ref_arm(address: u64, size: u64) -> i32;
    fn ref_batch(los: *const u64, his: *const u64, flags: *const u8, count: i32) -> i32;
    fn ref_trim(done: u64, current: u64, idle: u64) -> u64;
    fn nvn_shadow_sub_begin(fence: u64, sub: u64);
    fn nvn_shadow_sub_end();
    fn nvn_shadow_gen() -> u64;
    fn nvn_shadow_active() -> i32;
    fn nvn_shadow_stats(shadow: *mut u64, snap: *mut u64);
    fn nvn_shadow_arm(address: u64, size: u64) -> i32;
    fn nvn_shadow_arm_gml(los: *const u64, his: *const u64, flags: *const u8, count: i32) -> i32;
    fn nvn_shadow_trim(done: u64, current: u64, idle: u64) -> u64;
    fn ref_note(addr: u64, out: *mut c_char, n: usize);
    fn ref_unmapped(addr: u64) -> i32;
    fn os_unfair_lock_assert_owner(lock: *mut u32);
    fn os_unfair_lock_assert_not_owner(lock: *mut u32);
}
#[derive(Default, Debug, PartialEq)]
struct Trace {
    words: Vec<u64>,
    messages: Vec<Vec<u8>>,
}
#[derive(Default)]
struct Driver {
    base: usize,
    fail: bool,
    shadow: bool,
    fence: u64,
    complete: u64,
    trace: Trace,
}
thread_local! {
    static DRIVER: RefCell<Driver> = RefCell::default();
}
fn push(words: &[u64]) {
    DRIVER.with_borrow_mut(|d| d.trace.words.extend_from_slice(words));
}
fn locked() {
    unsafe { os_unfair_lock_assert_owner(feo_nvn_map_state.lock) }
}
fn unlocked() {
    unsafe { os_unfair_lock_assert_not_owner(feo_nvn_map_state.lock) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_log(text: *const c_char) {
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
    DRIVER.with_borrow_mut(|d| d.trace.messages.push(bytes.to_vec()));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_mmap(
    addr: Ptr,
    len: usize,
    prot: i32,
    flags: i32,
    fd: i32,
    off: i64,
) -> Ptr {
    assert_eq!((prot, fd, off), (0, -1, 0));
    push(&[1, addr.addr() as u64, len as u64, flags as u64]);
    if flags & MAP_FIXED != 0 {
        locked();
        return if DRIVER.with_borrow(|d| d.fail) {
            usize::MAX as Ptr
        } else {
            addr
        };
    }
    unlocked();
    assert!(addr.is_null());
    DRIVER.with_borrow_mut(|d| {
        if mem::take(&mut d.fail) {
            usize::MAX as Ptr
        } else {
            d.base as Ptr
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn fixture_munmap(addr: Ptr, len: usize) -> i32 {
    push(&[2, addr.addr() as u64, len as u64]);
    0
}
#[unsafe(no_mangle)]
extern "C" fn fixture_mprotect(addr: Ptr, len: usize, prot: i32) -> i32 {
    locked();
    push(&[3, addr.addr() as u64, len as u64, prot as u64]);
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_remap(
    task: u32,
    to: *mut usize,
    len: usize,
    mask: usize,
    flags: i32,
    source: u32,
    from: usize,
    copy: i32,
    _cur: *mut i32,
    _max: *mut i32,
    inherit: u32,
) -> i32 {
    locked();
    assert_eq!(
        (task, mask, flags, copy, inherit),
        (source, 0, 0x4000, 0, 2)
    );
    push(&[4, unsafe { *to } as u64, from as u64, len as u64]);
    i32::from(DRIVER.with_borrow(|d| d.fail))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_map_shadow(
    _v: *mut Reservation,
    r: *const Request,
    source: *const u8,
) -> i32 {
    locked();
    let request = unsafe { r.read_unaligned() };
    push(&[
        5,
        request.virtual_offset as u64,
        request.size,
        source.addr() as u64,
    ]);
    i32::from(DRIVER.with_borrow(|d| d.shadow))
}
#[unsafe(no_mangle)]
extern "C" fn fixture_shadow_free(_: Ptr) {
    locked();
    push(&[6]);
}
#[unsafe(no_mangle)]
extern "C" fn fixture_shadow_cut(_: Ptr, lo: u64, hi: u64) {
    locked();
    push(&[7, lo, hi]);
}
#[unsafe(no_mangle)]
extern "C" fn mtl_sparse_alias_delta(delta: i32) {
    locked();
    push(&[8, delta as u64]);
}
#[unsafe(no_mangle)]
extern "C" fn mtl_vbuf_drop_range(addr: Arg, len: u64) {
    locked();
    push(&[9, addr.addr() as u64, len]);
}
#[unsafe(no_mangle)]
extern "C" fn mtl_pool_del(addr: Arg) {
    locked();
    push(&[10, addr.addr() as u64]);
}
#[unsafe(no_mangle)]
extern "C" fn mtl_pool_unaddress(addr: Arg, len: u64) {
    locked();
    push(&[11, addr.addr() as u64, len]);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_replace(
    remove: *const Arg,
    nd: i32,
    add: *const Arg,
    lengths: *const u64,
    na: i32,
) {
    locked();
    push(&[12, nd as u64, na as u64]);
    unsafe {
        for &a in entries(remove, nd as usize) {
            push(&[a.addr() as u64]);
        }
        for i in 0..na as usize {
            push(&[(*add.add(i)).addr() as u64, *lengths.add(i)]);
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_last_fence() -> u64 {
    locked();
    DRIVER.with_borrow(|d| d.fence)
}
#[unsafe(no_mangle)]
extern "C" fn mtl_completed_fence() -> u64 {
    locked();
    DRIVER.with_borrow(|d| d.complete)
}
#[unsafe(no_mangle)]
extern "C" fn mtl_finish() {
    unlocked();
    push(&[13]);
}

unsafe fn reset() {
    unsafe {
        let s = &feo_nvn_vm_state;
        let b = &feo_nvn_map_state;
        assert_eq!(*s.count, 0);
        free((*s.pools).cast());
        *s.pools = ptr::null_mut();
        *s.capacity = 0;
        free((*s.backing).cast());
        *s.backing = ptr::null_mut();
        *s.backing_count = 0;
        *s.backing_capacity = 0;
        *b.pending.cast_mut() = 0;
        for p in [
            s.sequence,
            s.overlap,
            s.unaddressed,
            s.shadow_bytes,
            s.snap_generation,
            s.snap_bytes,
            s.current_fence,
            s.current_sub,
            b.kept,
            b.lost,
            b.released,
        ] {
            (*p).store(0, SeqCst);
        }
        g_nvn_vp_gen.store(0, SeqCst);
        (*s.min_lo).store(u64::MAX, SeqCst);
        (*s.max_hi).store(0, SeqCst);
    }
}
unsafe fn snapshot(v: *mut Reservation) {
    unsafe {
        let s = &feo_nvn_vm_state;
        let b = &feo_nvn_map_state;
        let x = &(*v).extra;
        push(&[
            (*v).base.addr() as u64,
            (*v).size,
            (*v).length,
            (*v).top,
            (*v).page_top,
            (*v).taken as u64,
            (*v).runs as u64,
            (*v).registered as u64,
            x.count as u64,
            x.capacity as u64,
            x.changes.load(Relaxed),
            *s.count as u64,
            *s.capacity as u64,
            *s.oversized as u64,
            (*s.sequence).load(Relaxed),
            (*s.published).load(Relaxed) as u64,
            (*s.min_lo).load(Relaxed),
            (*s.max_hi).load(Relaxed),
            (*s.unaddressed).load(Relaxed),
            (*s.overlap).load(Relaxed),
            *s.backing_count as u64,
            *b.pending as u64,
            (*b.kept).load(Relaxed),
            (*b.released).load(Relaxed),
        ]);
        for &pool in pools() {
            push(&[(*pool).base.addr() as u64]);
        }
        for m in entries(x.mappings, x.count) {
            push(&[m.lo, m.hi, m.physical]);
        }
        for r in entries((*v).run.cast::<Span>(), (*v).runs as usize) {
            push(&[r.lo, r.hi]);
        }
        for r in entries(*s.backing, *s.backing_count as usize) {
            push(&[r.lo, r.hi]);
        }
        let gen_count = g_nvn_vp_gen.load(Relaxed);
        if gen_count > 0 {
            let note = &*s.notes.add(gen_count as usize % NOTE_COUNT);
            push(&[note.generation, note.lo, note.hi]);
        }
        if !x.log.is_null() && x.changes.load(Relaxed) > 0 {
            let item = &*x
                .log
                .add((x.changes.load(Relaxed) as usize - 1) % LOG_COUNT);
            push(&[item.offset, item.size]);
        }
        for i in 0..*b.pending as usize {
            let item = &*s.retired.add(i);
            push(&[item.offset, item.length, item.generation, item.fence]);
        }
    }
}

unsafe fn scenario(port: bool, trial: usize, objects: &mut [Pool; 4], arena: *mut u8) -> Trace {
    unsafe {
        reset();
        DRIVER.with_borrow_mut(|d| *d = Driver::default());
        let host = getpagesize() as u64;
        let mut seed = trial as u64 + 41;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed >> 32
        };
        let physical = &raw mut objects[3];
        *physical = mem::zeroed();
        (*physical).memory = arena.add(48 << 20);
        (*physical).size = 12 << 20;
        for (i, object) in objects[..3].iter_mut().enumerate() {
            *object = mem::zeroed();
            object.flags = 0x200;
            object.size = if i == 1 {
                (1 << 20) + next() % (1 << 20)
            } else {
                (8 << 20) + next() % (1 << 20)
            };
            DRIVER.with_borrow_mut(|d| {
                let slot = (i * 2 + trial) % 3;
                d.base = arena.addr() + ((slot * 14) << 20) + (next() as usize % 8) * host as usize;
                d.fail = i == 0 && trial.is_multiple_of(4);
            });
            object.memory = if port {
                feo_nvn_vpool_reserve(object)
            } else {
                ref_reserve(object)
            };
            let v = object.reservation;
            assert!(!v.is_null() && object.memory == (*v).base);
            if port {
                feo_nvn_vpool_taken(object)
            } else {
                ref_taken(object)
            }
            (*v).extra.log = zeroed(LOG_COUNT);
            snapshot(v);
        }
        let v = objects[0].reservation;
        for step in 0..64u64 {
            let mut off = next() % 400 * host;
            let mut pa = next() % 64 * host;
            let mut length = (next() % 8 + 1) * host;
            let mut ph = physical.cast_const();
            match step % 16 {
                0 => {
                    off = SEGMENT - host;
                    length = host * 3;
                }
                1 => {
                    off = SEGMENT;
                    length = host;
                    ph = ptr::null();
                }
                2 => {
                    off = SEGMENT;
                    length = host;
                }
                3 => {
                    off = 0;
                    length = host * 6;
                }
                4 => {
                    off = host;
                    length = host * 2;
                    ph = ptr::null();
                }
                5 => {
                    off = 0;
                    length = host * 6;
                    ph = ptr::null();
                }
                6 => {
                    off = host;
                    length = PAGE;
                }
                7 => pa += PAGE,
                8 => off += 1,
                9 => length = (*v).size + 1,
                10 => pa = (*physical).size,
                11 => {
                    off = 2 * host;
                    length = 0;
                }
                12 => ph = ptr::null(),
                13 => {
                    off = 0;
                    pa = 0;
                    length = 2 * SEGMENT;
                }
                15 if step == 63 => {
                    // Its fence remains outstanding across pool release.
                    ph = ptr::null();
                    off = host;
                    length = host;
                }
                _ => {}
            }
            DRIVER.with_borrow_mut(|d| {
                d.fail = next().is_multiple_of(17);
                d.shadow = next() & 1 != 0;
                d.fence = step;
                d.complete = step.saturating_sub(next() % 4);
            });
            let request = Request {
                physical: ph,
                physical_offset: pa as i64,
                virtual_offset: off as i64,
                size: length,
                class: 7,
                _padding: mem::MaybeUninit::new(0),
            };
            let lock = Locked::acquire();
            let ok = if port {
                feo_nvn_map_apply(v, &request)
            } else {
                ref_map(v, &request)
            };
            push(&[14, step, ok as u64]);
            if step % 3 == 2 {
                if port {
                    feo_nvn_map_collect()
                } else {
                    ref_collect()
                }
            }
            snapshot(v);
            drop(lock);
            let address = (*v).base.addr() as u64 + off + next() % PAGE;
            let mut text = [0; 256];
            let n = if step % 7 == 0 {
                step as usize
            } else {
                text.len()
            };
            if port {
                nvn_vpool_note(address, text.as_mut_ptr(), n)
            } else {
                ref_note(address, text.as_mut_ptr(), n)
            }
            fixture_log(text.as_ptr());
            let unmapped = if port {
                nvn_vpool_unmapped(address)
            } else {
                ref_unmapped(address)
            };
            push(&[15, unmapped as u64]);
        }
        for i in 0..leaves((*v).size) {
            let leaf = *(*v).table.add(i);
            push(&[u64::from(leaf.is_null())]);
            if !leaf.is_null() {
                for entry in entries(leaf, LEAF) {
                    push(&[
                        entry.physical.addr() as u64,
                        entry.generation,
                        entry.live as u64,
                        entry.shadow as u64,
                        entry.stamp,
                    ]);
                }
            }
        }
        compare_shadows(port, trial, arena);
        if trial >= 256 {
            let s = &feo_nvn_vm_state;
            (*s.shadow_generation).store(42, Relaxed);
            (*s.shadow_notes).generation = 42;
            if port {
                feo_nvn_vm_reset();
            } else {
                // The pinned global teardown omits the backing map that
                // individual pool release frees. Retain it for the test
                // only, so the reference run leaves no allocations behind.
                let mappings = (*v).extra.mappings;
                ref_reset();
                free(mappings.cast());
            }
            unlocked();
            assert!((*s.pools).is_null() && (*s.backing).is_null());
            push(&[
                17,
                *s.count as u64,
                *s.capacity as u64,
                *s.oversized as u64,
                *s.backing_count as u64,
                *s.backing_capacity as u64,
                *feo_nvn_map_state.pending as u64,
                (*s.sequence).load(Relaxed),
                (*s.published).load(Relaxed) as u64,
                (*s.min_lo).load(Relaxed),
                (*s.max_hi).load(Relaxed),
                (*s.shadow_generation).load(Relaxed),
                (*s.shadow_notes).generation,
                (*s.overlap).load(Relaxed),
            ]);
            return DRIVER.with_borrow_mut(|d| mem::take(&mut d.trace));
        }
        for i in [1, 0, 2] {
            let object = &mut objects[i];
            if port {
                feo_nvn_vpool_release(object);
                if i == 0 {
                    let pending = *feo_nvn_map_state.pending as usize;
                    assert!(pending > 0);
                    assert!(
                        entries(feo_nvn_vm_state.retired, pending)
                            .iter()
                            .all(|e| e.reservation.is_null())
                    );
                }
            } else {
                ref_release(object)
            }
            assert!(object.reservation.is_null());
            push(&[
                16,
                pools().len() as u64,
                (*feo_nvn_vm_state.unaddressed).load(Relaxed),
            ]);
        }
        unlocked();
        DRIVER.with_borrow_mut(|d| mem::take(&mut d.trace))
    }
}

#[test]
fn sparse_vm_matches_the_pinned_page_mapper() {
    unsafe {
        // Addresses remain valid for pointer arithmetic on both sides but
        // all actual system mapping calls have been redirected above.
        let arena = zeroed::<u8>(68 << 20);
        let aligned = arena.wrapping_add(arena.addr().wrapping_neg() & (SEGMENT as usize - 1));
        let mut pools: [Pool; 4] = mem::zeroed();
        // Compare individual release and global teardown separately.
        for trial in 0..512 {
            let c = scenario(false, trial, &mut pools, aligned);
            let rust = scenario(true, trial, &mut pools, aligned);
            assert_eq!(c.messages.len(), rust.messages.len(), "trial {trial}");
            for (index, (a, b)) in c.messages.iter().zip(&rust.messages).enumerate() {
                assert!(a == b, "trial {trial}, log or snapshot {index}");
            }
            let mismatch = c.words.iter().zip(&rust.words).position(|(a, b)| a != b);
            if let Some(i) = mismatch {
                panic!(
                    "trial {trial}, word {i}: {} vs {}",
                    c.words[i], rust.words[i]
                );
            }
            assert_eq!(c.words.len(), rust.words.len(), "trial {trial}");
        }
        reset();
        free(arena.cast());
    }
}

// Exercise both partial ends of misaligned host pages. The virtual copy,
// physical backing and optional CPU alias have distinct patterns, so each
// saved byte tells us which path the snapshot took.
unsafe fn compare_shadows(port: bool, trial: usize, arena: *mut u8) {
    let begin = if port {
        nvn_shadow_sub_begin
    } else {
        ref_begin
    };
    let end = if port { nvn_shadow_sub_end } else { ref_end };
    let generation = if port { nvn_shadow_gen } else { ref_gen };
    let active = if port { nvn_shadow_active } else { ref_active };
    let stats = if port { nvn_shadow_stats } else { ref_stats };
    let arm = if port { nvn_shadow_arm } else { ref_arm };
    let batch = if port { nvn_shadow_arm_gml } else { ref_batch };
    let trim = if port { nvn_shadow_trim } else { ref_trim };
    unsafe {
        let page = getpagesize() as usize;
        let s = &feo_nvn_vm_state;
        let mut lo = [0u64; 6];
        let mut hi = [0u64; 6];
        let mut flags = [0u8; 6];
        let mut total = 0;
        assert_eq!(active(), 0);
        assert_eq!(arm(0, u64::MAX), 0);
        for (index, &v) in pools().iter().enumerate() {
            (*v).extra.shadows = zeroed(2);
            (*v).extra.shadow_count = 2;
            (*v).extra.shadow_capacity = 2;
            for part in 0..2 {
                let slot = index * 2 + part;
                let e = &mut *(*v).extra.shadows.add(part);
                let offset = (part * 6 + 1) * page;
                let bytes = page * ((trial + slot) % 3 + 1);
                let skew = ((trial + slot) % 4) * PAGE as usize;
                let src = arena.add((48 << 20) + slot * page * 5);
                let alias = arena.add((52 << 20) + slot * page * 5);
                src.write_bytes((slot + 17) as u8, page * 4);
                alias.write_bytes((slot + 45) as u8, page * 4);
                (*v).base.add(offset).write_bytes((slot + 98) as u8, bytes);
                e.offset = offset as u64;
                e.size = bytes as u64;
                e.pages = (skew + bytes).div_ceil(page) as u32;
                e.source = src.add(skew);
                if (trial + slot).is_multiple_of(2) {
                    e.alias_base = alias;
                }
                let base = (*v).base.addr() as u64 + e.offset;
                lo[slot] = base + ((trial * 223 + slot * 127) % bytes) as u64;
                hi[slot] = base + e.size + 17;
                flags[slot] = ((trial >> slot) & 1) as u8;
                total += e.size;
            }
        }
        (*s.shadow_bytes).store(total, Relaxed);
        let mut physical = 0;
        let mut saved = 0;
        let fence = trial as u64 + 2;
        let sub = fence * 3;
        push(&[18, active() as u64, generation(), arm(lo[0], 0) as u64]);
        begin(fence, sub);
        let address = lo[trial % 6];
        let length = if trial.is_multiple_of(16) {
            u64::MAX
        } else {
            1 + trial as u64 * 9
        };
        push(&[arm(address, length) as u64, arm(address, 1) as u64]);
        if trial.is_multiple_of(7) {
            end();
        }
        if trial.is_multiple_of(5) {
            // A single GML range can span the gap between reservations.
            hi[1] = lo[2];
        }
        push(&[batch(lo.as_ptr(), hi.as_ptr(), flags.as_ptr(), 6) as u64]);
        end();
        stats(&mut physical, &mut saved);
        push(&[
            physical,
            saved,
            generation(),
            (*s.current_fence).load(Relaxed),
            (*s.current_sub).load(Relaxed),
        ]);
        for &v in pools() {
            for e in entries((*v).extra.shadows, (*v).extra.shadow_count) {
                push(&[e.fence, e.sub, e.armed as u64]);
                if e.snap.is_null() {
                    continue;
                }
                for &p in entries(e.snap, e.pages as usize) {
                    push(&[u64::from(p.is_null())]);
                    if !p.is_null() {
                        DRIVER
                            .with_borrow_mut(|d| d.trace.messages.push(entries(p, page).to_vec()));
                    }
                }
            }
        }
        push(&[
            trim(fence - 1, sub + 2, 1),
            trim(fence, sub + 1, 2),
            trim(fence, sub + 2, 2),
            generation(),
            trim(u64::MAX, sub, 0),
            generation(),
            (*s.overlap).load(Relaxed),
        ]);
        stats(ptr::null_mut(), &mut saved);
        assert_eq!(saved, 0);
        unlocked();
    }
}
