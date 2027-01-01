//! The same synthetic guest clients run against the pinned C dispatcher and
//! the Rust host. Only differences in randomized host addresses are removed.
#[cfg(not(svc_reference))]
#[path = "../game_profile.rs"]
mod game_profile;
#[cfg(not(svc_reference))]
#[path = "../guest_file.rs"]
mod guest_file;
#[cfg(not(svc_reference))]
#[path = "../profile.rs"]
mod profile;
#[cfg(not(svc_reference))]
#[path = "../regions.rs"]
mod regions;
#[allow(dead_code)]
#[path = "../service.rs"]
mod service;
#[cfg(not(svc_reference))]
#[path = "../svc.rs"]
mod svc;

mod svc_callbacks;
// The fixture uses the loader's ABI without its file or relocation routines.
#[allow(dead_code, unused_macros, unused_imports)]
mod svc_modules;

#[cfg(not(svc_reference))]
mod memstat {
    // CPU/VM sampler diagnostics are covered by the separate memstat suite.
    pub(crate) fn guest_file_vm() -> [u64; 4] {
        [0; 4]
    }
}

use service::{TransferMapping, hle_map_transfer_memory, hle_unmap_transfer_memory};
use std::{ffi::c_void, fmt::Write, ptr, sync::atomic::Ordering::Relaxed, thread};
use svc_callbacks::{CALLS, PREP, READ_ONLY, TRACES};

const PAGE: usize = 4096;
const MIB: usize = 1 << 20;
const BAD: usize = 0xd401;
const LIMIT: usize = 0x10801;
const MASK36: usize = (1 << 36) - 1;
const ARM32_STACK: usize = 0x1000_0000;
const ARM32_ALIAS: usize = 0x2000_0000;
const ARM32_HEAP: usize = 0x3000_0000;
const _: () = assert!(size_of::<usize>() == 8);

unsafe extern "C" {
    fn svc_dispatch(num: i32, regs: *mut u64, site: u64) -> u64;
    fn svc_guest_range(base: *mut *mut u8, len: *mut usize);
    fn svc_alias_range(base: *mut *mut u8, len: *mut usize);
    fn dm_guest_regions(base: *mut u64, len: *mut u64, stack: *mut u64, capacity: *mut u64);
    fn dm_guest_heap_range(base: *mut u64, len: *mut usize);
    fn dm_guest_heap_read(address: u64, out: *mut c_void, len: usize) -> i32;
    fn dm_guest_heap_write(address: u64, src: *const c_void, len: usize) -> i32;
    safe fn dm_guest_heap_readable(address: u64, len: usize) -> i32;
    safe fn dm_guest_as_contains(address: usize) -> i32;
    safe fn dm_guest_as_resolve_36(address: u64, size: u64) -> u64;
    safe fn dm_stack_region_matches(start: u64, end: u64) -> i32;
    safe fn dm_stack_alloc(size: usize, align: usize, offset: usize, guard: usize) -> u64;
    safe fn dm_guest_file_active() -> i32;
    fn dm_device_share(address: *const c_void, len: u64, share: i32);
    fn dm_guest_memory_release(unmap: i32);
    fn mmap(
        address: *mut c_void,
        n: usize,
        protection: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(address: *mut c_void, n: usize) -> i32;
    fn mprotect(address: *mut c_void, n: usize, protection: i32) -> i32;
}

fn enabled(key: &str) -> bool {
    std::env::var_os(key).is_some()
}

fn dispatch(number: i32, regs: &mut [u64; 31], site: u64) {
    // SAFETY: every call lends the dispatcher one complete gate frame.
    let result = unsafe { svc_dispatch(number, regs.as_mut_ptr(), site) };
    assert_eq!(result, if number == 0x18 { regs[0] } else { 0 });
}

fn call(number: i32, a: usize, b: usize, c: usize, d: usize) -> usize {
    let mut regs = [0; 31];
    regs[..4].copy_from_slice(&[a as u64, b as u64, c as u64, d as u64]);
    dispatch(number, &mut regs, 0x1234);
    regs[0] as usize
}

fn info(id: u64) -> usize {
    let mut regs = [0; 31];
    regs[1] = id;
    dispatch(0x29, &mut regs, 0);
    assert_eq!(regs[0], 0);
    regs[1] as usize
}

#[repr(C)]
struct Info {
    base: usize,
    size: usize,
    state: u32,
    attr: u32,
    perm: u32,
    ipc: u32,
    device: u32,
    reserved: u32,
}
const _: () = assert!(size_of::<Info>() == 40);

fn query(address: usize) -> Info {
    // Deliberately misalign the 40-byte destination and guard both ends.
    #[repr(align(8))]
    struct Guard([u8; 42]);
    let mut guard = Guard([0xab; 42]);
    let output = guard.0[1..41].as_mut_ptr().cast::<Info>();
    let mut regs = [0; 31];
    regs[..3].copy_from_slice(&[output.expose_provenance() as u64, 99, address as u64]);
    dispatch(6, &mut regs, 0);
    assert_eq!(regs[..2], [0, 0]);
    // SAFETY: the initialized middle 40 bytes hold only integer fields.
    let v = unsafe { output.read_unaligned() };
    assert_eq!([guard.0[0], guard.0[41]], [0xab; 2]);
    assert_eq!([v.ipc, v.device, v.reserved], [0; 3]);
    assert!(v.size != 0 && address >= v.base && address - v.base < v.size);
    v
}

fn dump(trace: &mut String, address: usize, base: usize) {
    let v = query(address);
    // A pre-base patch area is reported as an unsigned negative offset.
    write!(
        trace,
        " {:x}/{:x}/{:x}/{:x}/{:x}",
        v.base.wrapping_sub(base),
        v.size,
        v.state,
        v.attr,
        v.perm
    )
    .unwrap();
}

fn pages(on: bool, address: usize, n: usize) -> usize {
    call(if on { 0x2c } else { 0x2d }, address, n, 0, 0)
}

fn resize(n: usize) -> usize {
    call(1, 0, n, 0, 0)
}

fn move_stack(on: bool, dst: usize, src: usize, n: usize) -> usize {
    call(if on { 4 } else { 5 }, dst, src, n, 0)
}

struct Layout {
    guest: usize,
    reserve: usize,
    stack: usize,
    heap: usize,
    alias: usize,
}

fn ranges(trace: &mut String) -> Layout {
    let (mut p, mut n) = (ptr::null_mut(), 1);
    // SAFETY: both range APIs write the pointer and size into local slots.
    unsafe { svc_guest_range(&mut p, &mut n) };
    assert!(p.is_null() && n == 0);
    let outputs = thread::scope(|scope| {
        let workers: [_; 6] = std::array::from_fn(|_| scope.spawn(|| info(2)));
        workers.map(|worker| worker.join().unwrap())
    });

    let guest = info(12);
    let reserve = info(13);
    let stack = info(14);
    let heap = info(4);
    let alias = info(2);
    assert_eq!(outputs, [alias; 6]);
    unsafe { svc_alias_range(&mut p, &mut n) };
    assert_eq!((p.addr(), n), (alias, info(3)));
    unsafe { svc_guest_range(&mut p, &mut n) };
    assert_eq!((p.addr(), n), (guest, reserve));
    let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
    unsafe { dm_guest_regions(&mut a, &mut b, &mut c, &mut d) };
    assert_eq!(
        [a, b, c, d],
        [guest, reserve, stack, info(15)].map(|v| v as u64)
    );
    assert_ne!(dm_stack_region_matches(c, c + d), 0);
    assert_eq!(dm_stack_region_matches(c + 1, c + d), 0);
    assert_ne!(dm_guest_as_contains(guest), 0);
    assert_ne!(dm_guest_as_contains(guest + reserve - 1), 0);
    assert_eq!(dm_guest_as_contains(guest - 1), 0);
    assert_eq!(dm_guest_as_contains(guest + reserve), 0);
    assert_eq!(dm_guest_heap_readable(heap as u64, 1), 0);
    assert_eq!(dm_guest_heap_readable(u64::MAX, usize::MAX), 0);
    assert_ne!(info(20), 0);
    assert_eq!(info(20) & (PAGE - 1), 0);
    if unsafe { svc_callbacks::g_is_arm32 } == 0 {
        assert_eq!(alias & (2 * MIB - 1), 0);
    }
    if enabled("TEST_LOW") {
        assert!(guest + reserve <= (1 << 39));
    }
    writeln!(
        trace,
        "layout {reserve:x} {:x} {:x} {:x} files={}",
        heap - guest,
        stack - guest,
        alias - guest,
        dm_guest_file_active()
    )
    .unwrap();
    for id in 0..42 {
        let mut regs = [0; 31];
        regs[1] = id;
        dispatch(0x29, &mut regs, 0);
        let value = match id {
            2 | 4 | 12 | 14 => regs[1] - guest as u64,
            20 => 0,
            _ => regs[1],
        };
        writeln!(trace, "{id} {:x} {value:x}", regs[0]).unwrap();
    }
    assert_eq!(info(65001), 0xffff_8001);
    assert_eq!(info(0xf000_0002), 0);
    assert_eq!(query(0x10200).perm, 5);
    assert_eq!(query(usize::MAX).state, 0x10);
    assert_eq!(query((&raw const p).addr()).state, 11);
    Layout {
        guest,
        reserve,
        stack,
        heap,
        alias,
    }
}

fn transfers(address: usize, n: usize, perm: u32) {
    let mut regs = [0; 31];
    regs[..4].copy_from_slice(&[0, address as u64, n as u64, perm.into()]);
    dispatch(0x15, &mut regs, 0);
    assert_eq!(regs[..2], [0, 0x43]);
    let mut one = TransferMapping::EMPTY;
    let mut two = TransferMapping::EMPTY;
    // SAFETY: neither node moves until unmapping. Keep the original raw
    // pointers for repeated calls, since the dispatcher stores both links.
    let first = &raw mut one;
    let second = &raw mut two;
    unsafe {
        assert_eq!(
            hle_map_transfer_memory(first, 0x43, (n + PAGE) as u64, perm),
            0
        );
        assert_ne!(hle_map_transfer_memory(first, 0x43, n as u64, perm), 0);
        assert_ne!(hle_map_transfer_memory(second, 0x43, n as u64, perm), 0);
        assert_eq!((*second).next, first);
        assert_ne!(hle_map_transfer_memory(first, 0x43, n as u64, perm), 0);
        assert_eq!(pages(false, address, n), BAD);
        hle_unmap_transfer_memory(first);
        assert!((*second).next.is_null());
        assert_eq!(pages(false, address, n), BAD);
        hle_unmap_transfer_memory(second);
    }
    assert_eq!((one.size, two.size), (0, 0));
    assert_eq!(pages(false, address, n), 0);
}

fn exercise(layout: &Layout, trace: &mut String, i: usize) {
    let Layout {
        guest,
        stack,
        heap,
        alias,
        ..
    } = *layout;
    let n = (i * 19 % 31 + 1) * PAGE;
    let off = i * 47 % 384 * PAGE;
    let heap_len = 4 * MIB + i % 47 * 0x4000;
    assert_eq!(resize(heap_len), 0);
    let (mut base, mut open) = (0, 0);
    unsafe { dm_guest_heap_range(&mut base, &mut open) };
    assert_eq!((base, open), (heap as u64, heap_len));
    assert_ne!(dm_guest_heap_readable((heap + heap_len - 1) as u64, 1), 0);

    let value = i as u32 ^ 0xaabb_ccdd;
    let mut out = 0u32;
    // SAFETY: all reads and writes use four-byte local buffers. The final
    // two requests cross the guest boundary and must fail without copying.
    unsafe {
        let input = (&raw const value).cast();
        let output = (&raw mut out).cast();
        assert_eq!(dm_guest_heap_write((heap + off) as u64, input, 4), 0);
        assert_eq!(dm_guest_heap_read((heap + off) as u64, output, 4), 0);
        assert_eq!(value, out);
        assert_eq!(
            dm_guest_heap_read((heap + heap_len - 1) as u64, output, 2),
            1
        );
        assert_eq!(dm_guest_heap_write((heap + heap_len) as u64, input, 4), 1);
    }
    write!(trace, "trial {i} {open} {out}").unwrap();
    let a = alias + off;
    assert_eq!(pages(true, a, n), 0);
    for j in (0..n).step_by(PAGE) {
        // SAFETY: each aligned word is in this client's freshly opened span.
        let word = (a + j) as *mut u32;
        unsafe {
            assert_eq!(word.read(), 0);
            word.write(value ^ j as u32);
        }
    }
    assert_eq!(pages(true, a, n), 0);
    dump(trace, a + n - 1, guest);
    assert_eq!(
        dm_guest_as_resolve_36((a & MASK36) as u64, n as u64),
        a as u64
    );
    let hole = a + i % (n / PAGE) * PAGE;
    // SAFETY: this page stays open until the final device share is removed.
    unsafe {
        dm_device_share(hole as _, PAGE as u64, 1);
        dm_device_share(hole as _, PAGE as u64, 1);
        assert_eq!(pages(false, a, n), BAD);
        dm_device_share(hole as _, PAGE as u64, 0);
        assert_eq!(pages(false, hole, PAGE), BAD);
        dm_device_share(hole as _, PAGE as u64, 0);
    }
    assert_eq!(pages(false, hole, PAGE), 0);
    dump(trace, hole, guest);
    assert_eq!(pages(true, hole, PAGE), 0);
    for j in (0..n).step_by(PAGE) {
        let expected = if a + j == hole { 0 } else { value ^ j as u32 };
        assert_eq!(unsafe { ((a + j) as *const u32).read() }, expected);
    }

    let guard = i % 5 * PAGE;
    let align = PAGE << (i % 6);
    let offset = i % 3 * PAGE;
    let dst = dm_stack_alloc(n - 1, align, offset, guard) as usize;
    assert_ne!(dst, 0);
    assert_eq!((dst - offset) % align, 0);
    assert_eq!(move_stack(true, dst, a, n), 0);
    assert_eq!(move_stack(true, dst, a, n), BAD);
    assert_eq!(pages(false, a, n), BAD);
    assert_eq!(move_stack(false, dst, a + PAGE, n), BAD);
    assert_eq!(call(2, a, n, 0, 0), BAD);
    assert_eq!(call(3, a, n, 0, 0), BAD);
    dump(trace, a, guest);
    dump(trace, dst, guest);
    assert_eq!(
        dm_guest_as_resolve_36((dst & MASK36) as u64, n as u64),
        dst as u64
    );
    // SAFETY: only the stack is accessible during the borrow. Returning
    // the mapping transfers the contents back to the alias span.
    unsafe { (dst as *mut u32).write(i as u32 + 1) };
    assert_eq!(move_stack(false, dst, a, n), 0);
    assert_eq!(unsafe { (a as *const u32).read() }, i as u32 + 1);
    transfers(a, n, [0, 1, 3][i % 3]);

    let shared = (if i % 2 == 1 { stack } else { guest }) + i % 32 * 0x8000;
    assert_eq!(call(0x13, 0x42, shared, READ_ONLY.len(), 1), 0);
    // SAFETY: the read-only mapping covers the complete descriptor.
    let bytes = unsafe { std::slice::from_raw_parts(shared as *const u8, READ_ONLY.len()) };
    assert_eq!(bytes, READ_ONLY.as_slice());
    dump(trace, shared, guest);
    assert_eq!(call(0x14, 0x42, shared, READ_ONLY.len(), 0), 0);
    assert_eq!(call(0x18, i, i * 5, 0, 0), (i * 5) ^ 0x187);
    assert_eq!(call(0x1e, 0x42, 0, 0, 0), 0xabcdef);
    assert_eq!(info(7), info(22));
    writeln!(
        trace,
        " {:x} {:x} {:x} {}",
        info(7),
        dm_stack_alloc(2 * MIB + i * PAGE, align, offset, guard) - stack as u64,
        call(4, dst + 1, a, n, 0),
        PREP.load(Relaxed)
    )
    .unwrap();
}

fn failures(layout: &Layout, trace: &mut String) {
    let Layout {
        guest,
        stack,
        heap,
        alias,
        ..
    } = *layout;
    assert_eq!(resize(17 * MIB), 0xd001);
    assert_eq!(resize(15 * MIB), LIMIT);
    assert_eq!(resize(14 * MIB), 0);
    assert_eq!(pages(true, alias, PAGE), LIMIT);
    assert_eq!(resize(2 * MIB), 0);
    let word = (heap + MIB) as *mut u32;
    // SAFETY: the page belongs to the open heap until the share is dropped
    // and the smaller resize succeeds. Read it only after reopening it.
    unsafe {
        word.write(0xff);
        dm_device_share(word.cast(), PAGE as u64, 1);
        assert_eq!(resize(MIB), BAD);
        dm_device_share(word.cast(), PAGE as u64, 0);
    }
    assert_eq!(resize(MIB), 0);
    assert_eq!(resize(2 * MIB), 0);
    assert_eq!(unsafe { word.read() }, 0);
    assert_eq!(dm_stack_alloc(usize::MAX, PAGE, 0, 0), 0);
    assert_eq!(dm_stack_alloc(PAGE, PAGE, 1, 0), 0);
    assert_eq!(dm_stack_alloc(32 * MIB, PAGE, 0, 0), 0);
    assert_eq!(dm_stack_alloc(1, PAGE, 0, usize::MAX), 0);
    for i in 0..256 {
        let n = i * 0x1f3d % 0x20000;
        writeln!(
            trace,
            "errors {i} {} {} {} {:x} {:x} {:x} {:x} {:x}",
            pages(true, alias + i, n),
            move_stack(true, stack + i, heap, n),
            move_stack(false, stack, heap + i, n),
            call(0x15, 0, heap, n, i),
            call(0x13, 0x42, guest, n, i),
            call(0x74, guest, 0, heap, n),
            call(2, usize::MAX - i, 2 * i + 1, 0, 0),
            call(0x29, 0, 0x10000 + i, 0, 0)
        )
        .unwrap();
    }
}

// Keep holes across calls and cross bitmap words in both directions. A
// neighboring 4 KiB guest page may remain live in the same host page.
fn fragmented(layout: &Layout, trace: &mut String) {
    const NP: usize = 769;
    let Layout { guest, alias, .. } = *layout;
    let mut words = [0u32; NP];
    let mut seed = 0x3471_583du32;
    let original = info(7);
    let mut count = 0usize;
    for i in 0..384 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let n = (seed >> 24) as usize % 129 + 1;
        let first = (seed >> 5) as usize % (NP - n + 1);
        let on = seed & (1 << 17) != 0;
        assert_eq!(pages(on, alias + first * PAGE, n * PAGE), 0);
        for (offset, saved) in words[first..first + n].iter_mut().enumerate() {
            if on {
                let j = first + offset;
                let word = (alias + j * PAGE) as *mut u32;
                // SAFETY: the span was successfully opened above. Read the
                // old value before replacing it with a nonzero sentinel.
                assert_eq!(unsafe { word.read() }, *saved);
                count += usize::from(*saved == 0);
                *saved = (i + j + 1) as u32;
                unsafe { word.write(*saved) };
            } else if *saved != 0 {
                *saved = 0;
                count -= 1;
            }
        }
        assert_eq!(info(7), original + count * PAGE);
        write!(trace, "fragment {i} {count}").unwrap();
        dump(trace, alias + first * PAGE, guest);
        dump(trace, alias + (first + n) * PAGE - 1, guest);
        dump(trace, alias + seed as usize % NP * PAGE, guest);
        trace.push('\n');
    }
    assert_eq!(pages(false, alias, NP * PAGE), 0);
    assert_eq!(info(7), original);
}

fn concurrent(layout: &Layout) {
    thread::scope(|scope| {
        for i in 0..4 {
            scope.spawn(move || {
                let src = layout.heap + i * 0x4000;
                let dst = layout.stack + i * 0x4000;
                for n in 0..64 {
                    assert_eq!(move_stack(true, dst, src, 0x4000), 0);
                    // SAFETY: workers own disjoint host pages. Each access
                    // follows a successful transfer to the matching region.
                    unsafe { (dst as *mut u32).write(n) };
                    assert_eq!(move_stack(false, dst, src, 0x4000), 0);
                    assert_eq!(unsafe { (src as *const u32).read() }, n);
                }
            });
        }
    });
}

fn anonymous(len: usize, protection: i32) -> *mut c_void {
    // Darwin MAP_ANON | MAP_PRIVATE, without a preferred address.
    let base = unsafe { mmap(ptr::null_mut(), len, protection, 0x1002, -1, 0) };
    assert_ne!(base.addr(), usize::MAX);
    base
}

// The loader can map BSS before the first SVC. The pinned dispatcher returns
// early on this release path, so this extra lifecycle test runs on Rust only.
#[cfg(not(svc_reference))]
fn release_before_init() {
    unsafe extern "C" {
        fn getpagesize() -> i32;
    }
    let page = unsafe { getpagesize() } as usize;
    for i in 0..256 {
        let len = page * (1 + i);
        let base = anonymous(len, 3);
        // SAFETY: the loader owns this aligned writable span even after
        // the backing descriptors close. No other thread uses the span.
        let backed = unsafe {
            let backed = guest_file::dm_guest_file_map_bss(c"fixture".as_ptr(), base, len);
            assert_eq!(dm_guest_file_active(), backed);
            dm_guest_memory_release(0);
            assert_eq!(dm_guest_file_active(), backed);
            dm_guest_memory_release(1);
            assert_eq!(dm_guest_file_active(), 0);
            base.cast::<u32>().write_volatile(i as u32);
            assert_eq!(munmap(base, len), 0);
            backed
        };
        if backed == 0 {
            break; // Insufficient free space selects anonymous memory.
        }
    }
}

fn arm32(trace: &mut String) {
    let len = (1usize << 32) + 2 * MIB;
    let raw = anonymous(len, 0);
    let base = raw.addr().next_multiple_of(2 * MIB);
    // SAFETY: publish a 2 MiB-aligned window within the reservation before
    // the first SVC worker starts. The simulated loader owns the reservation.
    unsafe {
        svc_callbacks::g_is_arm32 = 1;
        svc_callbacks::g_guest32_base = raw.with_addr(base).cast();
    }
    let layout = ranges(trace);
    assert_eq!(layout.guest, base);
    assert_eq!(layout.reserve, 1 << 32);
    assert_eq!(info(20), base + svc_callbacks::ARM32_AUX as usize);
    assert_eq!(layout.stack, base + ARM32_STACK);
    assert_eq!(layout.alias, base + ARM32_ALIAS);
    assert_eq!(layout.heap, base + ARM32_HEAP);
    for i in 0..256 {
        exercise(&layout, trace, i);
    }
    fragmented(&layout, trace);
    // SAFETY: workers have stopped. Verify the loader can still protect
    // the original window after SVC teardown, then return it to the OS.
    unsafe {
        dm_guest_memory_release(1);
        assert_eq!(dm_guest_as_contains(base), 0);
        assert_eq!(mprotect(raw.with_addr(base), 0x4000, 1), 0);
        assert_eq!(munmap(raw, len), 0);
    }
}

fn compare(trace: &mut String) {
    #[cfg(not(svc_reference))]
    if enabled("DM_GUEST_FILE") {
        release_before_init();
    }
    if enabled("TEST_ARM32") {
        return arm32(trace);
    }
    let layout = ranges(trace);
    if enabled("TEST_EXIT") || enabled("TEST_BREAK") {
        let number = if enabled("TEST_EXIT") { 7 } else { 0x26 };
        call(number, 0, 0, 0, 0);
        std::process::exit(99);
    }
    let mut regs = [0; 31];
    regs[0] = 0x8000_0000;
    regs[29] = 0x88;
    dispatch(0x26, &mut regs, 0x42);
    assert_eq!(TRACES.load(Relaxed), 1);
    assert_eq!(regs[0], 0x8000_0000);
    for i in 0..256 {
        exercise(&layout, trace, i);
    }
    svc_callbacks::check_dispatch_counts();
    fragmented(&layout, trace);
    svc_modules::exercise(&layout, trace);
    failures(&layout, trace);
    concurrent(&layout);

    let mut frame = [0; 31];
    frame[1] = layout.heap as u64;
    frame[2] = PAGE as u64;
    dispatch(0x15, &mut frame, 0);
    assert_eq!(frame[0], 0);
    let mut last = TransferMapping::EMPTY;
    // SAFETY: this stack node outlives both release calls. The first call
    // keeps it mapped and the second must clear it before we leave scope.
    unsafe {
        assert_ne!(
            hle_map_transfer_memory(&raw mut last, frame[1] as u32, PAGE as u64, 0),
            0
        );
        dm_guest_memory_release(0);
        assert_eq!(last.size, PAGE);
        dm_guest_memory_release(1);
        assert_eq!((last.address, last.size), (0, 0));
        assert!(last.next.is_null());
        assert_eq!(dm_guest_as_contains(layout.guest), 0);
        dm_guest_memory_release(1);
    }
    ranges(trace);
    assert_eq!(info(7), 2 * MIB);
    unsafe { dm_guest_memory_release(1) };
    writeln!(trace, "done {} {}", CALLS.load(Relaxed), PREP.load(Relaxed)).unwrap();
}

#[cfg(not(svc_reference))]
fn fixture_profile() -> profile::Game {
    // Match tests/memory_profile/game_profile.h.
    let mut g = std::mem::MaybeUninit::uninit();
    unsafe {
        game_profile::dm_game_default_fill(g.as_mut_ptr());
        let mut g = g.assume_init();
        g.program_id = 0;
        g.mem_reserve = 0x1440_0000;
        g.mem_alias = 0x0200_0000;
        g.mem_alias_align = 0x0020_0000;
        g.mem_stack = 0x0140_0000;
        g.mem_used = 0x0020_0000;
        g.app_pool = 0x0100_0000;
        g.mem_39bit = i32::from(enabled("TEST_LOW"));
        g
    }
}

fn main() {
    let header =
        std::fs::read_to_string(std::env::args_os().nth(1).expect("header layout")).unwrap();
    svc_modules::initialize(&header);
    for (name, expected) in [
        ("ARM32_AUX_START", svc_callbacks::ARM32_AUX as usize),
        ("ARM32_STACK_START", ARM32_STACK),
        ("ARM32_ALIAS_START", ARM32_ALIAS),
        ("ARM32_HEAP_START", ARM32_HEAP),
    ] {
        let definition = format!("#define {name} ");
        let value = header
            .lines()
            .find_map(|line| line.strip_prefix(&definition))
            .unwrap();
        assert_eq!(
            usize::from_str_radix(value.trim_end_matches('u').trim_start_matches("0x"), 16)
                .unwrap(),
            expected,
            "{name}"
        );
    }
    #[cfg(not(svc_reference))]
    let profile = fixture_profile();
    // SAFETY: the override borrows this local through the final teardown.
    #[cfg(not(svc_reference))]
    unsafe {
        game_profile::dm_game_set_override(&profile)
    };
    // Buffer the trace until normal completion. The exit and break callbacks
    // use _exit and publish only their explicit terminal diagnostics.
    let mut trace = String::new();
    compare(&mut trace);
    #[cfg(not(svc_reference))]
    unsafe {
        game_profile::dm_game_teardown()
    };
    print!("{trace}");
}
