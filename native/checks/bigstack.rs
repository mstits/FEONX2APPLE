//! Exercise the same AArch64 entry points with the pinned C object and with
//! the Rust archive. Each worker marks its own original stack as guest memory.
use std::{
    cell::Cell,
    ffi::{c_char, c_void},
    sync::Barrier,
};

unsafe extern "C" {
    fn dm_bigstack_enter();
    fn dm_bigstack_enter_n();
    fn dm_bigstack_top(sp: usize) -> usize;
    fn dm_bigstack_caller(address: *const c_void) -> *const c_void;
    fn dm_bigstack_teardown();
    fn dm_log(format: *const c_char, ...);

    static mach_task_self_: u32;
    fn mach_vm_region(
        task: u32,
        address: *mut usize,
        size: *mut usize,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        object: *mut u32,
    ) -> i32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
}

const SIZE: usize = 512 << 10;
const GUARD: usize = 16 << 10;
thread_local! {
    static GUEST: Cell<usize> = const { Cell::new(0) };
}

fn sp() -> usize {
    let value: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) value, options(nostack, nomem)) };
    value
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(address: usize) -> i32 {
    let anchor = GUEST.get();
    i32::from(anchor != 0 && anchor.abs_diff(address) < 64 << 10)
}

// Inspect the guard and writable stack pages without causing a fault.
fn protection(at: usize) -> Option<i32> {
    let (mut address, mut size, mut object) = (at, 0, 0);
    let mut info = [0; 16];
    let mut count = info.len() as u32;
    // VM_REGION_BASIC_INFO_64 begins with the current access permissions.
    unsafe {
        let result = mach_vm_region(
            mach_task_self_,
            &mut address,
            &mut size,
            9,
            info.as_mut_ptr(),
            &mut count,
            &mut object,
        );
        if result == 1 {
            return None; // KERN_INVALID_ADDRESS, no region at or above this address.
        }
        assert_eq!(result, 0);
        if object != 0 {
            assert_eq!(mach_port_deallocate(mach_task_self_, object), 0);
        }
    }
    (address <= at && at - address < size).then_some(info[0])
}

#[unsafe(naked)]
unsafe extern "C" fn nested(value: f64) -> f64 {
    core::arch::naked_asm!(
        "mov x17, #0x1234", // A call without stack arguments must ignore x17.
        "adrp x16, {target}@PAGE",
        "add x16, x16, {target}@PAGEOFF",
        "b {enter}",
        target = sym negate, enter = sym dm_bigstack_enter,
    )
}
extern "C" fn negate(value: f64) -> f64 {
    assert_eq!(unsafe { dm_bigstack_top(sp()) }, 0);
    -value
}

// The large return value uses x8. Pass every integer and floating-point
// argument register, plus 16, 32, 48 or 64 bytes on the caller's stack.
macro_rules! probe {
    ($name:ident, $bytes:literal, $($word:ident),+) => {
        mod $name {
            use super::*;
            #[repr(C)]
            struct Response {
                words: [u64; 8 + $bytes / 8],
                floats: [f64; 8],
                stack: usize,
            }
            #[unsafe(naked)]
            unsafe extern "C" fn invoke($($word:u64,)+
                a:f64,b:f64,c:f64,d:f64,e:f64,f:f64,g:f64,h:f64) -> Response {
                core::arch::naked_asm!(
                    "mov x17, #{bytes}",
                    "adrp x16, {target}@PAGE",
                    "add x16, x16, {target}@PAGEOFF",
                    "b {enter}",
                    bytes = const $bytes, target = sym target, enter = sym dm_bigstack_enter_n,
                )
            }
            extern "C" fn target($($word:u64,)+
                a:f64,b:f64,c:f64,d:f64,e:f64,f:f64,g:f64,h:f64) -> Response {
                Response {
                    words: [$($word),+],
                    floats: [a,b,c,d,e,f,g,unsafe { nested(h) }],
                    stack: sp(),
                }
            }
            pub(super) fn trial(seed: u64, top: usize) {
                let words = std::array::from_fn(|i| seed.rotate_left(i as u32).wrapping_add(i as u64));
                let [$($word),+] = words;
                let values = std::array::from_fn(|i| ((seed >> i) as i32 as f64) / 256.);
                let [a,b,c,d,e,f,g,h] = values;
                let out = unsafe { invoke($($word,)+a,b,c,d,e,f,g,h) };
                assert_eq!(out.words, words);
                assert_eq!(out.floats, [a,b,c,d,e,f,g,-h]);
                assert_eq!(out.stack % 16, 0);
                if top == 0 {
                    assert!(sp().abs_diff(out.stack) < 64 << 10);
                } else {
                    assert!((top-SIZE..top).contains(&out.stack));
                }
            }
        }
    }
}
probe!(ten, 16, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9);
probe!(twelve, 32, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11);
probe!(
    fourteen, 48, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11, p12, p13
);
probe!(
    sixteen, 64, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11, p12, p13, p14, p15
);

fn worker(id: u32, barrier: &Barrier) -> usize {
    GUEST.set(sp());
    barrier.wait();
    let top = unsafe { dm_bigstack_top(sp()) };
    assert_ne!(top, 0);
    assert_eq!(top % 16, 0);
    assert_eq!(protection(top - SIZE - GUARD), Some(0));
    assert_eq!(protection(top - SIZE - 1), Some(0));
    assert_eq!(protection(top - SIZE), Some(3));
    assert_eq!(protection(top - 1), Some(3));
    barrier.wait(); // All eight mappings must be live simultaneously.
    for row in 0..64 {
        let n = 64 * id + row;
        let seed = u64::from(n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        GUEST.set(if n & 1 == 0 { 0 } else { sp() });
        let active = unsafe { dm_bigstack_top(sp()) };
        assert_eq!(active, if n & 1 == 0 { 0 } else { top });
        let probe = [ten::trial, twelve::trial, fourteen::trial, sixteen::trial];
        probe[(row as usize / 2) % probe.len()](seed, active);
        // In Darwin's variadic ABI arguments after the format live on the
        // caller's stack. The log formatter must not read stale scratch data.
        unsafe {
            dm_log(
                c"%03u %016llx %+.5f %*.*s %d %lld %%".as_ptr(),
                n,
                seed,
                (n as f64 - 123.0) / 16.,
                9i32,
                (n % 8) as i32,
                c"synthetic".as_ptr(),
                -(n as i32),
                seed as i64,
            );
            if row % 17 == 0 {
                dm_bigstack_teardown();
            }
        }
    }
    top
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--retirement") {
        return retirement::check();
    }
    assert_eq!(unsafe { dm_bigstack_top(0) }, 0);
    let site = std::ptr::from_ref(&SIZE).cast();
    assert_eq!(unsafe { dm_bigstack_caller(site) }, site);
    let gate = Barrier::new(8);
    let mut tops = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|id| {
                let barrier = &gate;
                scope.spawn(move || worker(id, barrier))
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    tops.sort_unstable();
    assert!(tops.windows(2).all(|p| p[1] - p[0] >= SIZE + GUARD));
    unsafe { dm_bigstack_teardown() };
}

// Only run this against the replacement. The upstream destructor can
// unmap another thread's live stack during concurrent teardown.
mod retirement {
    use super::*;
    use std::{
        ptr::{null_mut, without_provenance_mut},
        sync::{
            OnceLock,
            atomic::{
                AtomicUsize,
                Ordering::{Acquire, Release},
            },
        },
        time::{Duration, Instant},
    };
    type Ptr = *mut c_void;
    static KEY: OnceLock<usize> = OnceLock::new();
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" {
        fn pthread_key_create(out: *mut usize, destructor: extern "C" fn(Ptr)) -> i32;
        fn pthread_key_delete(key: usize) -> i32;
        fn pthread_setspecific(key: usize, value: Ptr) -> i32;
        fn pthread_create(
            thread: *mut Ptr,
            attrs: Ptr,
            start: extern "C" fn(Ptr) -> Ptr,
            argument: Ptr,
        ) -> i32;
        fn pthread_join(thread: Ptr, result: *mut Ptr) -> i32;
        fn pthread_exit(value: Ptr) -> !;
    }

    extern "C" fn hold(value: Ptr) {
        if value.addr() == 1 {
            // Rearm for a second destructor pass so the host stack key has
            // already been cleared regardless of key iteration order.
            assert_eq!(
                unsafe { pthread_setspecific(*KEY.get().unwrap(), without_provenance_mut(2)) },
                0
            );
            return;
        }
        LIVE.store(sp(), Release);
        while LIVE.load(Acquire) != 0 {
            std::hint::spin_loop();
        }
    }

    #[unsafe(naked)]
    unsafe extern "C" fn leave() -> ! {
        core::arch::naked_asm!(
            "adrp x16, {target}@PAGE",
            "add x16, x16, {target}@PAGEOFF",
            "b {enter}",
            target = sym exit, enter = sym dm_bigstack_enter,
        )
    }
    extern "C" fn exit() -> ! {
        assert_eq!(dm_guest_as_contains(sp()), 0);
        unsafe { pthread_exit(null_mut()) }
    }
    extern "C" fn worker(_: Ptr) -> Ptr {
        GUEST.set(sp());
        unsafe {
            assert_eq!(
                pthread_setspecific(*KEY.get().unwrap(), without_provenance_mut(1)),
                0
            );
            leave()
        }
    }
    pub(super) fn check() {
        let mut key = 0;
        let mut thread = null_mut();
        unsafe {
            assert_eq!(pthread_key_create(&mut key, hold), 0);
            KEY.set(key).unwrap();
            assert_eq!(
                pthread_create(&mut thread, null_mut(), worker, null_mut()),
                0
            );
            let start = Instant::now();
            let addr = loop {
                let addr = LIVE.load(Acquire);
                if addr != 0 {
                    break addr;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "TLS destructor did not run"
                );
                std::thread::yield_now();
            };
            dm_bigstack_teardown();
            assert_eq!(protection(addr), Some(3));
            LIVE.store(0, Release);
            assert_eq!(pthread_join(thread, null_mut()), 0);
            assert_eq!(pthread_key_delete(key), 0);
            let start = Instant::now();
            loop {
                dm_bigstack_teardown();
                if protection(addr).is_none() {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "retired stack was not reclaimed"
                );
                std::thread::yield_now();
            }
        }
        println!("Guarded stack retained through pthread exit and freed after join");
    }
}
