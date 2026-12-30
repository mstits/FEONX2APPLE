//! Exercise both worker creation paths against the pinned SDK helper.
//! The SDK callbacks below never execute guest code.
#[path = "../sdk_worker.rs"]
mod sdk_worker;

use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    process::Command,
    ptr,
    sync::{
        Barrier,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
};

type Ptr = *mut c_void;
type Entry = unsafe extern "C" fn(Ptr);
type Spawn = unsafe extern "C" fn(Option<Entry>, Ptr, i32, usize) -> Ptr;
type Join = unsafe extern "C" fn(Ptr);
unsafe extern "C" {
    fn reference_spawn(entry: Option<Entry>, arg: Ptr, priority: i32, size: usize) -> Ptr;
    fn reference_join(handle: Ptr);
    fn expect_abort();
    fn alarm(seconds: u32) -> u32;
}
#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;

// One synthetic SDK thread runs synchronously through StartThread. Keep
// the borrowed stack live until DestroyThread has copied its last byte back.
#[derive(Default)]
struct Sdk {
    events: String,
    storage: Vec<u8>,
    allocation: Ptr,
    stack: Ptr,
    size: usize,
    priority: i32,
    handle: Ptr,
    arg: Ptr,
    entry: Option<Entry>,
}
thread_local! {
    static SDK: RefCell<Sdk> = RefCell::default();
}
fn sdk<T>(f: impl FnOnce(&mut Sdk) -> T) -> T {
    SDK.with_borrow_mut(f)
}
fn failing(name: &str) -> bool {
    std::env::args().nth(2).as_deref() == Some(name)
}

unsafe extern "C" fn alloc(n: usize) -> Ptr {
    if failing("alloc") {
        return ptr::null_mut();
    }
    sdk(|s| {
        s.events.push('A');
        s.size = n - 4095;
        s.storage.resize(n + 1, 0xa5);
        s.allocation = s.storage.as_mut_ptr().wrapping_add(1).cast();
        s.allocation
    })
}
unsafe extern "C" fn create(
    tt: Ptr,
    entry: Entry,
    arg: Ptr,
    stack: Ptr,
    n: usize,
    prio: i32,
) -> i32 {
    if failing("create") {
        return 0xbad;
    }
    sdk(|s| {
        s.events.push('C');
        assert_eq!(n, s.size);
        assert_eq!(tt.addr() % 16, 0);
        assert_eq!(stack.addr(), (s.allocation.addr() + 4095) & !4095);
        // The SDK uses the first 0x1c0 bytes for ThreadType.
        let bytes = unsafe { std::slice::from_raw_parts_mut(tt.cast::<u8>(), 0x1c0) };
        assert!(bytes.iter().all(|&v| v == 0));
        bytes.fill(0x75);
        s.handle = tt;
        s.entry = Some(entry);
        s.arg = arg;
        s.priority = prio;
        s.stack = stack;
        0
    })
}
unsafe extern "C" fn start(tt: Ptr) {
    let (entry, arg) = sdk(|s| {
        assert_eq!(tt, s.handle);
        s.events.push('S');
        (s.entry.take().unwrap(), s.arg)
    });
    unsafe { entry(arg) };
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_mark_host() {
    sdk(|s| s.events.push('M'));
}
unsafe extern "C" fn run(arg: Ptr) {
    sdk(|s| {
        assert_eq!(arg, ptr::from_mut(&mut s.priority).cast());
        s.events.push('R');
        unsafe { s.stack.cast::<u8>().add(s.size - 1).write(0x21) };
    });
}
unsafe extern "C" fn wait(tt: Ptr) {
    sdk(|s| {
        assert_eq!(tt, s.handle);
        s.events.push('W');
    });
}
unsafe extern "C" fn destroy(tt: Ptr) {
    sdk(|s| {
        assert_eq!(tt, s.handle);
        s.events.push('D');
        unsafe {
            assert_eq!(tt.cast::<u8>().add(0x1bf).read(), 0x75);
            let last = s.stack.cast::<u8>().add(s.size - 1);
            assert_eq!(last.read(), 0x21);
            last.write(0x87);
        }
    });
}
unsafe extern "C" fn release(p: Ptr) {
    sdk(|s| {
        assert_eq!(p, s.allocation);
        assert_eq!(unsafe { s.stack.cast::<u8>().add(s.size - 1).read() }, 0x87);
        s.events.push('F');
    });
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: *const c_char) -> Ptr {
    let name = unsafe { CStr::from_ptr(name) };
    if failing("missing") {
        return ptr::null_mut();
    }
    match name.to_bytes() {
        b"malloc" => alloc as Ptr,
        b"free" => release as Ptr,
        b"_ZN2nn2os12CreateThreadEPNS0_10ThreadTypeEPFvPvES3_S3_mi" => create as Ptr,
        b"_ZN2nn2os11StartThreadEPNS0_10ThreadTypeE" => start as Ptr,
        b"_ZN2nn2os10WaitThreadEPNS0_10ThreadTypeE" => wait as Ptr,
        b"_ZN2nn2os13DestroyThreadEPNS0_10ThreadTypeE" => destroy as Ptr,
        _ => panic!("unexpected SDK symbol {name:?}"),
    }
}

fn trial(spawn: Spawn, join: Join, n: usize, priority: i32) -> (String, usize, i32) {
    let arg = sdk(|s| {
        s.events.clear();
        ptr::from_mut(&mut s.priority).cast()
    });
    let handle = unsafe { spawn(Some(run), arg, priority, n) };
    assert_eq!(handle, sdk(|s| s.handle));
    unsafe { join(handle) };
    sdk(|s| (s.events.clone(), s.size, s.priority))
}

// Use real pthreads with fake guest stack offsets. Hold all workers in a
// batch until every stack is live so a duplicate lease cannot go unnoticed.
const STEP: u32 = 65536;
const BASE: u32 = 0x0a00_0000;
static NEXT: AtomicU32 = AtomicU32::new(BASE);
static EXITS: AtomicU32 = AtomicU32::new(0);
thread_local! {
    static PRIORITY: Cell<Option<i32>> = const { Cell::new(None) };
    static TOP: Cell<u32> = const { Cell::new(0) };
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_register_host(priority: i32) {
    assert_eq!(PRIORITY.replace(Some(priority)), None);
}
#[unsafe(no_mangle)]
extern "C" fn arm32_alloc_aux(size: usize, align: usize) -> u32 {
    assert_eq!((size, align), (STEP as usize, 16));
    NEXT.fetch_add(STEP, SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn arm32_thread_init(top: u32) {
    assert!(PRIORITY.get().is_some());
    assert_eq!(TOP.replace(top), 0);
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_exit_host() {
    assert!(TOP.get() > BASE);
    EXITS.fetch_add(1, SeqCst);
}
struct Work<'a> {
    barrier: &'a Barrier,
    priority: i32,
    top: AtomicU32,
}
unsafe extern "C" fn helper(arg: Ptr) {
    let work = unsafe { &*arg.cast::<Work>() };
    assert_eq!(PRIORITY.get(), Some(work.priority));
    assert_eq!(work.top.swap(TOP.get(), SeqCst), 0);
    work.barrier.wait();
}
fn batch(spawn: Spawn, join: Join, count: i32) -> Vec<u32> {
    let barrier = Barrier::new(count as usize);
    let jobs: Vec<_> = (0..count)
        .map(|i| Work {
            barrier: &barrier,
            priority: i + 9,
            top: AtomicU32::new(0),
        })
        .collect();
    EXITS.store(0, SeqCst);
    let handles: Vec<_> = jobs
        .iter()
        .map(|j| unsafe {
            spawn(
                Some(helper),
                ptr::from_ref(j).cast_mut().cast(),
                j.priority,
                0x10000,
            )
        })
        .collect();
    for h in handles {
        unsafe { join(h) };
    }
    assert_eq!(EXITS.load(SeqCst), count as u32);
    let mut tops: Vec<_> = jobs.iter().map(|j| j.top.load(SeqCst)).collect();
    tops.sort_unstable();
    tops
}

fn main() {
    use sdk_worker::{dm_guest_thread_join as join, dm_guest_thread_spawn as spawn};
    let apis: [(Spawn, Join); 2] = [(reference_spawn, reference_join), (spawn, join)];
    unsafe { alarm(60) };
    if let Some(which) = std::env::args().nth(1) {
        unsafe { expect_abort() };
        let (spawn, join) = apis[which.parse::<usize>().unwrap()];
        if failing("null") {
            unsafe { spawn(None, ptr::null_mut(), 9, 65536) };
        } else {
            let size = if failing("overflow") {
                usize::MAX
            } else {
                65536
            };
            trial(spawn, join, size, 9);
        }
        panic!("expected fatal error");
    }
    let error = |i: usize, failure: &str| {
        let out = Command::new(std::env::current_exe().unwrap())
            .arg(i.to_string())
            .arg(failure)
            .output()
            .unwrap();
        let message = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(86), "{failure}: {message}");
        assert!(message.contains("FATAL host guest thread:"));
        message
    };
    for failure in ["missing", "alloc", "create"] {
        assert_eq!(error(0, failure), error(1, failure));
    }
    // Rust rejects invalid inputs before invoking the SDK.
    assert!(error(1, "null").contains("missing entry"));
    assert!(error(1, "overflow").contains("stack allocation failed"));
    for i in 0..256 {
        let size = (i / 4 + 1) * 4096 + i % 4 - 1;
        let prio = (i % 64) as i32;
        let [a, b] = apis.map(|(s, j)| trial(s, j, size, prio));
        assert_eq!(
            a,
            ("ACSMRWDF".to_owned(), size.next_multiple_of(4096), prio)
        );
        assert_eq!(a, b);
    }
    unsafe { g_is_arm32 = 1 };
    for (s, j) in apis {
        NEXT.store(BASE, SeqCst);
        for _ in 0..256 {
            assert_eq!(batch(s, j, 1), vec![BASE + STEP]);
        }
        let expected: Vec<_> = (1..=8).map(|i| BASE + STEP * i).collect();
        for _ in 0..16 {
            assert_eq!(batch(s, j, 8), expected);
        }
        assert_eq!(NEXT.load(SeqCst), BASE + 8 * STEP);
    }
    sdk_worker::feo_sdk_worker_reset();
    // A new game can allocate other data before its first helper starts.
    NEXT.store(BASE + 100 * STEP, SeqCst);
    assert_eq!(batch(spawn, join, 1), vec![BASE + 101 * STEP]);
    println!(
        "SDK workers: 256 stack layouts, 384 ARM32 workers per implementation, restart and fatal paths passed"
    );
}
