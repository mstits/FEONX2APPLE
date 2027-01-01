// SPDX-License-Identifier: MIT
//! Compare the pinned VM queries and the Rust port on identical live tables.
//! The only writes are lazy log creation and explicit fixture mutations.
use super::*;
use core::cell::RefCell;

macro_rules! pinned {
    ($($name:ident($($arg:ident:$ty:ty),*) $(-> $ret:ty)?;)*) => {
        mod reference {
            use super::*;
            unsafe extern "C" {
                $(
                    #[link_name = concat!("ref_", stringify!($name))]
                    pub(super) fn $name($($arg:$ty),*) $(-> $ret)?;
                )*
            }
        }
    };
}
pinned! {
    nvn_host_readable(a:u64,n:u64)->i32;
    nvn_sparse_alias(lo:u64,hi:u64)->i32;
    nvn_sparse_read_alias(lo:u64,hi:u64)->i32;
    nvn_sparse_backing_span(a:u64,n:u64)->u64;
    nvn_sparse_ranges_overlap(a:u64,na:u64,b:u64,nb:u64)->i32;
    nvn_sparse_pool(p:Arg)->i32;
    nvn_sparse_gen()->u64;
    nvn_sparse_notes(seen:*mut u64,out:*mut Span,max:i32)->i32;
    nvn_sparse_shadow_gen()->u64;
    nvn_sparse_shadow_notes(seen:*mut u64,out:*mut Span,max:i32)->i32;
    nvn_sparse_shadow_since(p:Arg,a:u64,n:u64,stamp:u64)->i32;
    nvn_sparse_copy(p:Arg,dst:*mut u8,a:u64,n:u64)->u64;
    nvn_sparse_backing_hits(p:Arg,a:u64,n:u64,hits:Hits)->i32;
    nvn_sparse_backing_address_hits(a:u64,n:u64,hits:Hits)->i32;
    nvn_buffer_write_ranges(a:u64,n:u64,note:Report);
    nvn_sparse_since(p:Arg,a:u64,n:u64,generation:u64,stamp:u64)->i32;
    nvn_sparse_dirty_info(p:Arg,a:u64,n:u64,generation:u64,stamp:u64,out:*mut u32)->i32;
    nvn_sparse_mapped(p:Arg,a:u64,n:u64)->i32;
    nvn_sparse_protect(p:Arg,a:u64,n:u64)->i32;
    nvn_sparse_pages(p:Arg,a:u64,n:u64,out:*mut *const u8)->i32;
    nvn_sparse_buffer_pages(a:u64,n:*mut u64,direct:u64)->*mut *const u8;
    nvn_vpool_mapped_span(a:u64)->u64;
    nvn_sparse_protect_tile(p:Arg,a:u64,n:u64);
    nvn_sparse_tile_phys(p:Arg,a:u64)->*const u8;
    nvn_sparse_copy_tbuf(p:Arg,a:u64,n:u64,dst:*mut u8,mapped_end:*mut u64)->i32;
    nvn_sparse_log_seq(p:Arg)->u64;
    nvn_sparse_log_read(p:Arg,seq:*mut u64,out:*mut Span,max:i32)->i32;
    nvn_sparse_tile_state(p:Arg,a:u64,n:u64,generation:u64,stamp:u64)->i32;
}

unsafe extern "C" {
    fn free(p: *mut c_void);
    fn os_unfair_lock_assert_owner(lock: *mut u32);
    fn os_unfair_lock_assert_not_owner(lock: *mut u32);
}

type Event = (u8, bool, u64, u64, u64);
thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static SEED: Cell<u64> = const { Cell::new(0) };
}

fn take() -> Vec<Event> {
    unsafe { os_unfair_lock_assert_not_owner(state().lock) };
    EVENTS.take()
}

fn record(kind: u8, a: u64, n: u64, tag: u64) {
    // Single-threaded fixture. Only the initial guest hit test and ordinary
    // (non-sparse) write notifications can run outside the VM lock.
    let held = unsafe { state().lock.read_volatile() != 0 };
    if kind != b'h' && kind != b'n' {
        unsafe { os_unfair_lock_assert_owner(state().lock) };
    }
    EVENTS.with_borrow_mut(|events| events.push((kind, held, a, n, tag)));
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_sparse_arm(_: *const Pool, e: *mut Shadow, lo: u64, hi: u64) {
    record(b'a', lo, hi, unsafe { (*e).off });
}
#[unsafe(no_mangle)]
extern "C" fn vshadow_written(v: *const Pool, lo: u64, hi: u64) {
    record(b'w', lo, hi, v as u64);
}
#[unsafe(export_name = "nvn_dirty_protect_sparse")]
extern "C" fn protect_range(a: u64, n: u64) {
    record(b'p', a, n, 0);
}
#[unsafe(export_name = "nvn_dirty_tracked")]
extern "C" fn tracked(a: u64, n: u64) -> i32 {
    record(b't', a, n, 0);
    i32::from(((a >> 12) ^ SEED.get()) & 3 != 0)
}
fn written(a: u64, n: u64, stamp: u64) -> i32 {
    i32::from(((a >> 12) ^ (n >> 12) ^ SEED.get()) & 63 > stamp)
}
#[unsafe(export_name = "nvn_dirty_since")]
extern "C" fn since(a: u64, n: u64, stamp: u64) -> i32 {
    record(b'd', a, n, stamp);
    written(a, n, stamp)
}
#[unsafe(export_name = "nvn_dirty_since_cached")]
extern "C" fn cached(span: *mut Arg, a: u64, n: u64, stamp: u64) -> i32 {
    record(b'c', a, n, stamp);
    record(b's', unsafe { *span } as u64, 0, 0);
    unsafe { *span = a as Arg };
    written(a, n, stamp)
}
extern "C" fn hits(a: u64, n: u64) -> i32 {
    record(b'h', a, n, 0);
    i32::from((a ^ (n >> 12) ^ SEED.get()) & 7 == 0)
}
extern "C" fn note(a: u64, n: u64) {
    record(b'n', a, n, 0);
}

macro_rules! check {
    ($name:ident($($arg:expr),*)) => {{
        let expected = (reference::$name($($arg),*), take());
        let actual = (super::$name($($arg),*), take());
        assert_eq!(actual,expected,"{} trial {}",stringify!($name),SEED.get());
    }};
    ($init:expr, $out:ident => $name:ident($($arg:expr),*)) => {{
        let mut $out = $init;
        let expected = (reference::$name($($arg),*), take(), $out);
        let mut $out = $init;
        let actual = (super::$name($($arg),*), take(), $out);
        assert_eq!(actual.0,expected.0,"{} trial {}",stringify!($name),SEED.get());
        assert_eq!(actual.1,expected.1,"{} callbacks trial {}",stringify!($name),SEED.get());
        assert!(actual.2 == expected.2,"{} output trial {}",stringify!($name),SEED.get());
    }};
}

fn zeroed<T: ValidZero>() -> T {
    unsafe { core::mem::zeroed() }
}

/// # Safety
/// Every field of the record must permit an all-zero bit pattern.
unsafe trait ValidZero {}
unsafe impl ValidZero for Pool {}
unsafe impl ValidZero for Shadow {}
unsafe impl ValidZero for Page {}

const LEAF: u64 = 1 << LEAF_SHIFT;
const SPACE: u64 = 3 * LEAF;
const TRIALS: u64 = 320;

fn check_pages(a: u64, n: u64, direct: u64) {
    let (mut left, mut right) = (n, n);
    unsafe {
        let c = reference::nvn_sparse_buffer_pages(a, &mut left, direct);
        let r = nvn_sparse_buffer_pages(a, &mut right, direct);
        assert_eq!(left, right);
        assert_eq!(c.is_null(), r.is_null());
        if !c.is_null() {
            let count = ((a & MASK) + left).div_ceil(PAGE) as usize;
            assert_eq!(view(c, count), view(r, count));
            free(c.cast());
            free(r.cast());
        }
    }
}

fn queries(guest: Arg, a: u64, n: u64, generation: u64, stamp: u64) {
    let len = n as usize;
    let bytes = || vec![0x7b_u8; len + 2];
    unsafe {
        check!(nvn_sparse_pool(guest));
        check!(nvn_host_readable(a, n));
        check!(nvn_sparse_alias(a, a + n));
        check!(nvn_sparse_read_alias(a, a + n));
        check!(nvn_sparse_backing_span(a, n));
        check!(nvn_sparse_shadow_since(guest, a, n, stamp));
        check!(nvn_sparse_backing_hits(guest, a, n, hits));
        check!(nvn_sparse_backing_address_hits(a, n, hits));
        check!(nvn_buffer_write_ranges(a, n, note));
        check!(nvn_sparse_since(guest, a, n, generation, stamp));
        check!([u32::MAX;7], out => nvn_sparse_dirty_info(guest,a,n,generation,stamp,out.as_mut_ptr().add(1)));
        check!(nvn_sparse_mapped(guest, a, n));
        check!(nvn_sparse_protect(guest, a, n));
        check!(nvn_sparse_protect_tile(guest, a, n));
        check!(nvn_vpool_mapped_span(a));
        check!(nvn_sparse_tile_phys(guest, a));
        check!(nvn_sparse_tile_state(guest, a, n, generation, stamp));
        check!(vec![ptr::dangling::<u8>(); (len>>12)+2], out => nvn_sparse_pages(guest,a,n,out.as_mut_ptr().add(1)));
        check!(bytes(), out => nvn_sparse_copy(guest,out.as_mut_ptr().add(1),a,n));
        check!((bytes(),u64::MAX), out => nvn_sparse_copy_tbuf(guest,a,n,out.0.as_mut_ptr().add(1),&mut out.1));
        check!(u64::MAX, out => nvn_sparse_copy_tbuf(guest,a,n,ptr::null_mut(),&mut out));
        check!(nvn_sparse_copy_tbuf(
            guest,
            a,
            n,
            ptr::null_mut(),
            ptr::null_mut()
        ));
    }
    check_pages(a, n, 0);
    check_pages(a, n, n / 2);
    check_pages(a, n, n);
}

fn ring_notes(ring: *const Note, now: u64, seed: u64) {
    for back in 0..16 {
        let g = now - back;
        let lo = (seed + g) * PAGE;
        let generation = if back == 3 && seed & 7 == 2 { 0 } else { g };
        let entry = Note {
            generation,
            span: Span { lo, hi: lo + seed },
        };
        unsafe { ring.cast_mut().add(g as usize % NOTES).write(entry) };
    }
}

fn journals(p: Arg, v: &Pool, seed: u64) {
    let s = state();
    let now = NOTES as u64 + 1 + seed % 13;
    let end = LOG as u64 + 1 + seed % 11;
    let mut entries: Vec<_> = (0..LOG as u64)
        .map(|i| Entry {
            off: i + seed,
            len: seed ^ i,
        })
        .collect();
    unsafe {
        (*s.mapping).store(now, SeqCst);
        (*s.shadow).store(now + 1, SeqCst);
        ring_notes(s.mapping_notes, now, seed);
        ring_notes(s.shadow_notes, now + 1, seed + 1);
        check!(nvn_sparse_gen());
        check!(nvn_sparse_shadow_gen());
        check!(nvn_sparse_log_seq(ptr::null()));
        check!((42_u64,[[u64::MAX;2];16]), out => nvn_sparse_log_read(ptr::null(),&mut out.0,out.1.as_mut_ptr().cast(),16));
        check!((0_u64,[[u64::MAX;2];16]), out => nvn_sparse_log_read(p,&mut out.0,out.1.as_mut_ptr().cast(),16));
        for init in [reference::nvn_sparse_log_seq, super::nvn_sparse_log_seq] {
            assert_eq!(init(p), 0);
            let log = v.log.load(Acquire);
            assert!(!log.is_null());
            assert!(view(log, LOG).iter().all(|e| e.off == 0 && e.len == 0));
            assert_eq!(init(p), 0);
            assert_eq!(log, v.log.swap(ptr::null_mut(), SeqCst));
            free(log.cast());
        }
        v.log.store(entries.as_mut_ptr(), Release);
        v.nlog.store(end, Release);
        check!(nvn_sparse_log_seq(p));
        for (distance, max) in [
            (0, 0),
            (1, 1),
            (4, 3),
            (8, 16),
            (16, 16),
            (1, -1),
            (u64::MAX, 16),
        ] {
            let notes = || (now.wrapping_sub(distance), [[u64::MAX; 2]; 16]);
            check!(notes(),out => nvn_sparse_notes(&mut out.0,out.1.as_mut_ptr().cast(),max));
            check!((notes().0+1,notes().1),out => nvn_sparse_shadow_notes(&mut out.0,out.1.as_mut_ptr().cast(),max));
            check!((end.wrapping_sub(distance),notes().1),out => nvn_sparse_log_read(p,&mut out.0,out.1.as_mut_ptr().cast(),max));
        }
        check!(0_u64,out=>nvn_sparse_notes(&mut out,ptr::null_mut(),i32::MAX));
        check!(0_u64,out=>nvn_sparse_shadow_notes(&mut out,ptr::null_mut(),i32::MAX));
        check!(0_u64,out=>nvn_sparse_log_read(p,&mut out,ptr::null_mut(),i32::MAX));
        v.nlog.store(seed % 11, Release);
        check!((u64::MAX, [[0_u64; 2]; 16]), out => nvn_sparse_log_read(p, &mut out.0, out.1.as_mut_ptr().cast(), 16));
        v.log.store(ptr::null_mut(), Release);
        v.nlog.store(0, Release);
    }
}

fn aliases(v: &Pool, physical: u64, seed: u64) {
    let base = v.addr();
    let shift = seed & MASK;
    let gap = base + LEAF;
    let collider = base + 128 * PAGE;
    let len = 1 + seed % PAGE;
    assert_eq!(Cached::slot(base, len), Cached::slot(collider, len));
    unsafe {
        for (a, n, b, m) in [
            (base, len, collider, len),
            (base + shift, len, physical + shift, len),
            (base + shift, len, physical + PAGE, len),
            (gap, LEAF, base + 17 * PAGE, len),
            (base + 17 * PAGE, len, gap, LEAF),
            (base + 32 * PAGE, 36 * PAGE, physical, len),
            (base - 1, 2, physical, len),
            (base + v.len - 1, 2, base + 16 * PAGE, len),
            (base + shift, 23, base + shift + 22, len),
            (physical, len, physical + 2 * len, len),
            (u64::MAX - 1, 4, base, len),
            (base, 0, base, len),
        ] {
            check!(nvn_sparse_ranges_overlap(a, n, b, m));
            check!(nvn_sparse_ranges_overlap(a, n, b, m));
        }
        for (a, n) in [
            (physical + shift, len),
            (physical + PAGE * 3, 2 * PAGE),
            (0, 1),
            (base - 1, 2),
            (u64::MAX - 1, 3),
            (base + shift, 0),
        ] {
            check!(nvn_sparse_backing_span(a, n));
            check!(nvn_sparse_read_alias(a, a.wrapping_add(n)));
            check!(nvn_host_readable(a, n));
            check!(nvn_sparse_alias(a, a.wrapping_add(n)));
            check!(nvn_sparse_backing_address_hits(a, n, hits));
        }
    }
}

fn trial(base: *mut u8, physical: *mut u8, seed: u64) {
    SEED.set(seed);
    let mut random = seed + 1;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    let runs = [
        Span {
            lo: 0,
            hi: 8 * PAGE,
        },
        Span {
            lo: 8 * PAGE,
            hi: 21 * PAGE,
        },
        Span {
            lo: 72 * PAGE,
            hi: 80 * PAGE,
        },
        Span {
            lo: 2 * LEAF,
            hi: 2 * LEAF + 16 * PAGE,
        },
    ];
    let shadows = [(16, 5), (72, 8), (1041, 3)].map(|(start, count)| Shadow {
        off: start * PAGE,
        len: count * PAGE,
        ..zeroed()
    });
    let mut mappings: Vec<Mapping> = Vec::new();
    let pages: Vec<Page> = (0..1024_u64)
        .map(|i| {
            let index = if i < 512 { i } else { i + 512 };
            let off = index * PAGE;
            let shadow = shadows.iter().any(|s| off >= s.off && off < s.off + s.len);
            let page = match index {
                0..=15 => Some(index),
                32..=67 => Some(index * 2),
                128 => Some(if seed & 1 != 0 { 0 } else { 91 }),
                511 => Some(100),
                1024 => Some(101),
                _ if shadow || next() % 5 != 0 => Some(next() % 512),
                _ => None,
            };
            let mut entry = Page {
                generation: next() & 63,
                stamp: next() & 63,
                ..zeroed()
            };
            if let Some(p) = page {
                let ptr = physical.wrapping_add((p * PAGE) as usize);
                entry.physical = ptr;
                entry.shadow = u32::from(shadow);
                if let Some(m) = mappings.last_mut()
                    && m.hi == off
                    && m.physical + (m.hi - m.lo) == ptr as u64
                {
                    m.hi += PAGE;
                } else {
                    mappings.push(Mapping {
                        lo: off,
                        hi: off + PAGE,
                        physical: ptr as u64,
                    });
                }
            }
            entry
        })
        .collect();
    let table = [pages.as_ptr(), ptr::null(), pages[512..].as_ptr()];
    let len = if seed & 1 == 0 {
        SPACE
    } else {
        SPACE - 16 * PAGE
    };
    let v = Pool {
        base,
        len,
        size: SPACE,
        page_top: SPACE - (seed % 8) * PAGE,
        runs: runs.as_ptr(),
        nrun: runs.len() as i32,
        table: table.as_ptr(),
        maps: mappings.as_ptr(),
        nmaps: mappings.len(),
        shadows: shadows.as_ptr().cast_mut(),
        nsh: shadows.len(),
        ..zeroed()
    };
    let second = Pool {
        base: base.wrapping_add((SPACE + LEAF) as usize),
        len: 16 * PAGE,
        size: 16 * PAGE,
        page_top: 16 * PAGE,
        table: table.as_ptr(),
        maps: mappings.as_ptr(),
        nmaps: 1,
        ..zeroed()
    };
    let guest = [0, 0, 0, ptr::from_ref(&v) as u64, 0];
    let p = guest.as_ptr().cast();
    let all = [ptr::from_ref(&v), ptr::from_ref(&second)];
    let pa = physical as u64;
    let backing = [
        Span {
            lo: pa,
            hi: pa + PAGE,
        },
        Span {
            lo: pa + 4 * PAGE,
            hi: pa + 9 * PAGE,
        },
    ];
    let s = state();
    unsafe {
        s.pools.cast_mut().write(all.as_ptr());
        s.count.cast_mut().write(2);
        s.oversized.cast_mut().write(i32::from(len < SPACE));
        s.backing.cast_mut().write(backing.as_ptr());
        s.backing_count
            .cast_mut()
            .write(if seed & 7 == 1 { -1 } else { 2 });
        (*s.mapping).store(if seed & 7 == 0 { 0 } else { seed }, SeqCst);
        (*s.published).store(2, Release);
        (*s.min_lo).store(v.addr(), Relaxed);
        (*s.max_hi).store(second.addr() + second.size, Relaxed);
        (*s.sequence).store(seed, Release);
        (*s.overlap).fetch_add(1, SeqCst);
    }
    aliases(&v, pa, seed);
    let a = v.addr();
    let generation = if seed & 2 == 0 { u64::MAX } else { next() & 63 };
    let stamp = if seed & 4 == 0 { u64::MAX } else { next() & 63 };
    for (off, n) in [
        (0, 16 * PAGE),
        (PAGE, 0),
        (PAGE + 99, 0),
        (14 * PAGE + (next() & MASK), 12 * PAGE + next() % PAGE),
        (30 * PAGE + (next() & MASK), 40 * PAGE),
        (70 * PAGE, 13 * PAGE + next() % PAGE),
        (LEAF - PAGE, 3 * PAGE),
        (LEAF + 32 * PAGE, 4 * PAGE),
        (2 * LEAF - PAGE, 21 * PAGE),
        (SPACE - 8 * PAGE + next() % PAGE, 11 * PAGE),
        (next() % SPACE, next() % (16 * PAGE)),
        (SPACE + LEAF, 2 * PAGE),
        (SPACE + 2 * LEAF, 32),
    ] {
        queries(p, a + off, n, generation, stamp);
    }
    // Across a complete missing leaf, the two bordering physical pages
    // remain contiguous and must produce a single combined callback.
    unsafe {
        let start = a + LEAF - PAGE;
        let n = LEAF + 2 * PAGE;
        check!(nvn_sparse_protect_tile(p, start, n));
        check!(nvn_sparse_tile_state(p, start, n, u64::MAX, u64::MAX));
        check!(nvn_buffer_write_ranges(start, n, note));
        check_pages(start, n, 0);
        check!(nvn_sparse_shadow_since(p, a + 1, u64::MAX, stamp));
        check!(nvn_sparse_tile_state(p, a + 1, u64::MAX, generation, stamp));
        (*s.overlap).fetch_add(1, SeqCst);
    }
    aliases(&v, pa, seed);
    queries(ptr::null(), a, 1 + next() % PAGE, generation, stamp);
    journals(p, &v, seed);
    unsafe {
        s.count.cast_mut().write(0);
        s.backing_count.cast_mut().write(0);
        (*s.published).store(0, Release);
        (*s.overlap).fetch_add(1, SeqCst);
    }
    queries(ptr::null(), a, next() % PAGE, generation, stamp);
}

fn aligned(data: &mut [u8]) -> *mut u8 {
    let p = data.as_mut_ptr();
    p.wrapping_add(p.align_offset(65536))
}

pub(super) fn run() {
    let mut reservation = vec![0xb9; (SPACE + 2 * LEAF) as usize];
    let mut physical: Vec<u8> = (0..LEAF + 65536).map(|i| (i ^ (i >> 12)) as u8).collect();
    let base = aligned(&mut reservation);
    let phys = aligned(&mut physical);
    for seed in 0..TRIALS {
        trial(base, phys, seed);
    }
    println!(
        "NVN sparse VM: {TRIALS} differential rounds, 28 exports, aliases, callbacks, page copies and journals passed"
    );
}
