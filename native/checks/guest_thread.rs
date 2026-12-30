//! Compare the host contract on disposable pthreads. Link the real ARM64
//! entry stubs, and supply a synthetic service with no guest dependencies.
#[path = "../guest_thread.rs"]
mod native;
use native::*;
use std::{
    arch::asm,
    ffi::c_void,
    ptr,
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
};
type Ptr = *mut c_void;
type Key = usize;

#[unsafe(no_mangle)]
static mut g_key18: Key = 0;
#[unsafe(no_mangle)]
static mut g_keytlr: Key = 0;
#[unsafe(no_mangle)]
static mut g_keytls: Key = 0;
#[unsafe(no_mangle)]
static mut g_keygate: Key = 0;

unsafe extern "C" {
    fn ref_guest_thread_init();
    fn ref_guest_thread_set_handle(handle: u32);
    fn ref_guest_gate_stack(own: i32);
    fn ref_guest_gate_top_self() -> u64;
    fn pthread_key_create(out: *mut Key, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_getspecific(key: Key) -> Ptr;
    fn pthread_setspecific(key: Key, value: *const c_void) -> i32;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(p: Ptr);
    static dm_gate_stubs: [u8; 16384];
    static mach_task_self_: u32;
    fn mach_vm_region(
        task: u32,
        addr: *mut u64,
        size: *mut u64,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        port: *mut u32,
    ) -> i32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
}

static LIVE: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static FREED: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_calloc(n: usize, size: usize) -> *mut u8 {
    let p = unsafe { calloc(n, size) };
    assert!(!p.is_null());
    LIVE.fetch_add(1, Relaxed);
    BYTES.fetch_add(n * size, Relaxed);
    p
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_free(p: Ptr) {
    assert!(!p.is_null());
    LIVE.fetch_sub(1, Relaxed);
    FREED.fetch_add(1, Relaxed);
    unsafe {
        free(p);
    }
}

#[unsafe(no_mangle)]
extern "C" fn unimpl_c() -> ! {
    std::process::abort()
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_returned() -> ! {
    std::process::abort()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gate_dispatch(_return_pc: u64, regs: *mut u64) {
    // Return our frame location along with a simple register computation.
    unsafe {
        *regs = (*regs).rotate_left(13);
        *regs.add(1) = regs.addr() as u64;
    }
}

fn access(mut addr: u64) -> i32 {
    let mut info = [0i32; 16];
    let mut count = info.len() as u32;
    let mut len = 0;
    let mut port = 0;
    let requested = addr;
    unsafe {
        assert_eq!(
            mach_vm_region(
                mach_task_self_,
                &mut addr,
                &mut len,
                9,
                info.as_mut_ptr(),
                &mut count,
                &mut port
            ),
            0
        );
        if port != 0 {
            mach_port_deallocate(mach_task_self_, port);
        }
    }
    assert!(addr <= requested && requested - addr < len);
    info[0]
}

fn slot() -> usize {
    let offset =
        unsafe { pthread_getspecific(g_keygate) }.addr() - (&raw const dm_gate_stubs).addr();
    assert!(offset < 16384 && offset.is_multiple_of(16));
    offset / 16
}

fn main_gate(reference: bool, invoke: bool) {
    let mut previous = 0;
    for i in 1u64..=200 {
        let top = if reference {
            unsafe {
                ref_guest_gate_stack(0);
                ref_guest_gate_top_self()
            }
        } else {
            guest_gate_stack(0);
            guest_gate_top_self()
        };
        assert_eq!(slot(), 0);
        assert!(top.is_multiple_of(16));
        if previous != 0 {
            assert_eq!(previous, top);
        }
        previous = top;
        assert_eq!(access(top - (1 << 20) - 1), 0);
        assert_eq!(access(top - (1 << 20)), 3);
        assert_eq!(access(top - 1), 3);
        if invoke {
            let result: u64;
            let frame: u64;
            // Match entry.S's public calling convention. The stub expects
            // the caller's frame pointer and link register on its stack.
            unsafe {
                asm!(
                    "stp x29, x30, [sp, #-16]!",
                    "blr x9",
                    "ldp x29, x30, [sp], #16",
                    in("x9") pthread_getspecific(g_keygate),
                    inlateout("x0") i => result,
                    lateout("x1") frame,
                    clobber_abi("C")
                );
            }
            assert_eq!((result, frame), (i.rotate_left(13), top - 800));
        }
    }
}

fn worker(reference: bool, handle: u32) -> usize {
    let mut last = None;
    for pass in 0..2 {
        unsafe {
            let dummy = ptr::dangling::<u8>().cast();
            assert_eq!(pthread_setspecific(g_key18, dummy), 0);
            if reference {
                ref_guest_thread_init();
                ref_guest_thread_set_handle(handle + pass);
                ref_guest_gate_stack(1);
            } else {
                guest_thread_init();
                guest_thread_set_handle(handle + pass);
                guest_gate_stack(1);
            }
            let index = slot();
            if let Some(previous) = last {
                assert_eq!(index, previous);
            }
            last = Some(index);
            let top = if reference {
                ref_guest_gate_top_self()
            } else {
                guest_gate_top_self()
            };
            let sp: u64;
            asm!("mov {}, sp",out(reg) sp,options(nomem,nostack,preserves_flags));
            assert!(top <= sp && sp - top < 65536 && top.is_multiple_of(16));
            assert!(pthread_getspecific(g_key18).is_null());
            let tls = pthread_getspecific(g_keytls).cast::<u8>();
            let tlr = pthread_getspecific(g_keytlr).cast::<u8>();
            assert!(
                std::slice::from_raw_parts(tls, 8192)
                    .iter()
                    .all(|&b| b == 0)
            );
            let mut expected = [0u8; 1536];
            expected[0x110..0x114].copy_from_slice(&(handle + pass).to_ne_bytes());
            expected[0x1f8..0x200].copy_from_slice(&tlr.add(512).addr().to_ne_bytes());
            assert_eq!(std::slice::from_raw_parts(tlr, 1536), expected);
            // Both slots and the current-object field are guest writable.
            // Neither reinitialization nor pthread_exit may free their values.
            ptr::write_bytes(tls, 0x5a, 8192);
            ptr::write_bytes(tlr, 0x5a, 1536);
            assert_eq!(pthread_setspecific(g_keytlr, dummy), 0);
            assert_eq!(pthread_setspecific(g_keytls, dummy), 0);
        }
    }
    last.unwrap()
}

fn verify_cleanup(threads: usize) {
    assert_eq!(LIVE.load(Relaxed), 0);
    assert_eq!(BYTES.swap(0, Relaxed), threads * 2 * 9744);
    assert_eq!(FREED.swap(0, Relaxed), threads * 2 * 3);
}

fn main() {
    unsafe {
        for key in [
            &raw mut g_key18,
            &raw mut g_keytls,
            &raw mut g_keytlr,
            &raw mut g_keygate,
        ] {
            assert_eq!(pthread_key_create(key, None), 0);
        }
    }
    let invoke = !std::env::args().any(|x| x == "--skip-switch");
    assert_eq!(guest_gate_top_self(), 0);
    main_gate(true, invoke);
    main_gate(false, invoke);
    for i in 0..200 {
        let handle = 0x1001 + i * 2;
        let reference = thread::spawn(move || worker(true, handle)).join().unwrap();
        verify_cleanup(1);
        let ours = thread::spawn(move || worker(false, handle)).join().unwrap();
        verify_cleanup(1);
        assert_eq!((ours, reference), (1, 1));
    }
    // Hold the same number of simultaneous slots through > 1024 exits.
    for _ in 0..65 {
        let barrier = Barrier::new(16);
        thread::scope(|scope| {
            let workers: Vec<_> = (0..16)
                .map(|i| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let active = worker(false, 0x1100 + i);
                        barrier.wait();
                        active
                    })
                })
                .collect();
            let mut slots: Vec<_> = workers.into_iter().map(|t| t.join().unwrap()).collect();
            slots.sort_unstable();
            assert_eq!(slots, (1..=16).collect::<Vec<_>>());
        });
        verify_cleanup(16);
    }
    println!(
        "guest_thread: 200 paired TLS, TLR and gate cases, 1,040 concurrent-worker lifetimes and cleanup passed (stack switch: {invoke})"
    );
}
