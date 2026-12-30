//! Host import and gate dispatch without a guest or a running game.
use std::{
    cell::RefCell,
    env,
    ffi::{CStr, CString, c_char, c_void},
    os::unix::process::ExitStatusExt,
    process::Command,
    ptr,
};

type Observe = extern "C" fn(*mut u64, i32);
unsafe extern "C" {
    fn init_dispatch_test();
    fn probe_first() -> u64;
    fn probe_other() -> u64;
    static unimpl_stubs: [u64; 4096];
    static g_key18: usize;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn pthread_getspecific(key: usize) -> *mut c_void;

    fn resolve_import(module: *mut c_void, name: *const c_char) -> u64;
    fn hle_implements(name: *const c_char) -> i32;
    fn unimpl_c(idx: u32, regs: *mut u64) -> u64;
    fn stubs_report();
    fn gate_register(ret: u64, kind: *const c_char, arg: i32, orig: u64);
    fn gate_dispatch(ret: u64, regs: *mut u64) -> u64;
    fn gate_obs_set(id: i32, callback: Option<Observe>);
    fn gate_obs_present(id: i32) -> i32;
    fn dm_gates_teardown();
}

#[derive(Debug, PartialEq)]
enum Event {
    Import(Vec<u8>, Vec<u8>, usize),
    Enter(u64, u64),
    Svc(i32, u64),
    Spin(u64, u64),
    Wait,
    Leave,
    ClockWait,
    Poll(u64, u64),
    Tick,
    Observe(i32),
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

fn record(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

fn expect(expected: &[Event]) {
    EVENTS.with_borrow_mut(|events| {
        assert_eq!(events, expected);
        events.clear();
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hlecount_wrap(
    kind: *const c_char,
    name: *const c_char,
    target: *mut c_void,
) -> *mut c_void {
    // The original implementation forwards both strings, including the
    // underscore in an alias, and returns the counter's replacement pointer.
    let bytes = |s| unsafe { CStr::from_ptr(s).to_bytes().to_vec() };
    record(Event::Import(bytes(kind), bytes(name), target as usize));
    ptr::without_provenance_mut(0x1234)
}

fn resolve(name: &CStr, stub: Option<usize>, target: usize) {
    let kind = if stub.is_some() { c"STUB" } else { c"HLE" };
    unsafe {
        assert_eq!(hle_implements(name.as_ptr()), i32::from(stub.is_none()));
        assert_eq!(resolve_import(ptr::null_mut(), name.as_ptr()), 0x1234);
    }
    let address = stub.map_or(target, |i| unsafe { &raw const unimpl_stubs[i] } as usize);
    expect(&[Event::Import(
        kind.to_bytes().into(),
        name.to_bytes().into(),
        address,
    )]);
}

fn missing_names() -> Vec<CString> {
    let mut names = [
        c"_glabc",
        c"_gl2",
        c"_gl",
        c"__glProbe",
        c"_glAbsent",
        c"",
        c"\x80",
    ]
    .map(CStr::to_owned)
    .to_vec();
    names.extend((names.len()..4096).map(|i| CString::new(format!("absent_{i:x}")).unwrap()));
    names
}

fn imports() {
    let first = probe_first as *const () as usize;
    let other = probe_other as *const () as usize;
    let known = [
        (c"repeat", first),
        (c"glProbe", first),
        (c"_glProbe", first),
        (c"glExact", first),
        (c"_glExact", other),
        (c"_glA", first),
        (c"_glZ", other),
        (c"glabc", other),
        (c"gl2", other),
        (c"gl", first),
        (c"\xff\x80", other),
    ];
    // The host stores the original name pointers. Keep their backing
    // storage alive while making all later calls, including after rehashes.
    let names = missing_names();
    for round in 0..200 {
        let (name, target) = known[round % known.len()];
        resolve(name, None, target);
        let start = round * names.len() / 200;
        let end = (round + 1) * names.len() / 200;
        for (i, name) in names.iter().enumerate().take(end).skip(start) {
            resolve(name, Some(i), 0);
        }
        let mut regs = [round as u64, (start as u64) << 32, u64::MAX - round as u64];
        for _ in 0..=257 {
            assert_eq!(unsafe { unimpl_c(start as u32, regs.as_mut_ptr()) }, 0);
        }
        unsafe { stubs_report() };
    }
    for (i, name) in names.iter().enumerate().rev() {
        resolve(&name.clone(), Some(i), 0);
    }
    unsafe { stubs_report() };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_svc_enter(regs: *mut u64, orig: u64) {
    record(Event::Enter(orig, unsafe { *regs }));
}
#[unsafe(no_mangle)]
extern "C" fn thr_svc_leave() {
    record(Event::Leave);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_dispatch(num: i32, regs: *mut u64, orig: u64) -> u64 {
    record(Event::Svc(num, orig));
    unsafe { *regs = num as u64 };
    orig ^ num as u64
}
#[unsafe(no_mangle)]
extern "C" fn guest_applet_wait() {
    record(Event::Wait);
}
#[unsafe(no_mangle)]
extern "C" fn dm_spin_wait(ret: u64, orig: u64) {
    record(Event::Spin(ret, orig));
}
#[unsafe(no_mangle)]
extern "C" fn guest_clock_read_wait() {
    record(Event::ClockWait);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_clock_poll(site: u64, regs: *const u64) {
    record(Event::Poll(site, unsafe { *regs }));
}
const TICKS: u64 = 0x1234_5678_abcd;
#[unsafe(no_mangle)]
extern "C" fn guest_ticks() -> u64 {
    record(Event::Tick);
    TICKS
}
extern "C" fn observe(regs: *mut u64, param: i32) {
    record(Event::Observe(param));
    // The gate caller always passes a writable full register frame.
    unsafe { *regs.add(29) = param as u64 };
}

struct Gate {
    ret: u64,
    orig: u64,
    kind: &'static CStr,
    arg: i32,
}

impl Gate {
    fn new(round: u64, i: u64) -> Self {
        let ret = 0x1_0000_0004 + (i / 6251) * 0x1000_0000 + i % 6251 * 16;
        let orig = ret + 4 * (round + 1);
        let k = (i + round) % 5;
        let kind = [c"svc", c"cntpct", c"cntvct", c"obs", c"spin"][k as usize];
        let arg = match k {
            1 | 2 => ((i * 7 + round) % 32) as i32,
            3 => ((i as i32 - 113) << 8) | (round % 30 + 1) as i32,
            _ => (i * 13 + round) as i32,
        };
        Self {
            ret,
            orig,
            kind,
            arg,
        }
    }
    fn check(&self, attached: bool, native: bool) {
        let Self {
            ret,
            orig,
            kind,
            arg,
        } = *self;
        // The rewriter pushes guest x29/x30 before BLR. entry.S saves that
        // pair's address at +792 and its own continuation at +240.
        #[repr(align(16))]
        struct Pair([u64; 2]);
        let mut pair = Pair([ret + 29, ret + 30]);
        let mut expected_pair = pair.0;
        let mut regs: [u64; 100] = std::array::from_fn(|i| ret + i as u64);
        regs[30] = ret;
        regs[99] = pair.0.as_mut_ptr() as u64;
        let mut expected = regs;
        // Clear x18 separately. The actual platform register is reserved by
        // Darwin. Rewritten guest code accesses its value through this key.
        let result = unsafe {
            assert_eq!(pthread_setspecific(g_key18, ptr::null()), 0);
            gate_dispatch(ret, regs.as_mut_ptr())
        };
        let mut key = 0;
        let wanted = match kind.to_bytes() {
            b"svc" | b"spin" => {
                let spin = kind == c"spin";
                let event = if spin {
                    Event::Spin(ret, orig)
                } else {
                    Event::Svc(arg, orig)
                };
                expect(&[Event::Enter(orig, ret), event, Event::Wait, Event::Leave]);
                if spin {
                    0
                } else {
                    expected[0] = arg as u64;
                    orig ^ arg as u64
                }
            }
            b"cntpct" | b"cntvct" => {
                expect(&[Event::ClockWait, Event::Poll(orig, ret), Event::Tick]);
                match arg {
                    18 => key = TICKS,
                    // The C implementation writes the saved host frame here.
                    // This loses x29, overwrites the return PC for x30 and
                    // touches padding for xzr. Check the corrected ABI in Rust.
                    29 | 30 if native => expected_pair[arg as usize - 29] = TICKS,
                    31 if native => {}
                    _ => expected[arg as usize] = TICKS,
                }
                TICKS
            }
            b"obs" => {
                if attached {
                    expect(&[Event::Observe(arg >> 8)]);
                    expected[29] = (arg >> 8) as u64;
                } else {
                    expect(&[]);
                }
                0
            }
            _ => unreachable!(),
        };
        assert_eq!(result, wanted);
        assert_eq!(regs, expected);
        assert_eq!(pair.0, expected_pair);
        if native {
            assert_eq!(regs[30], ret, "entry.S must return to the gate's ldp");
        }
        assert_eq!(unsafe { pthread_getspecific(g_key18) } as u64, key);
    }
}

fn gates(native: bool) {
    let mut count = 0;
    for round in 0..200 {
        let id = (round % 30 + 1) as i32;
        let size = if round == 199 {
            22502
        } else {
            64 + round * 127 % 521
        };
        let batch: Vec<_> = (0..size).map(|i| Gate::new(round, i)).collect();
        // All registrations precede dispatch. The largest round crosses two
        // rehash boundaries and uses four synthetic module address ranges.
        unsafe {
            for n in -1..=32 {
                assert_eq!(gate_obs_present(n), 0);
            }
            for g in &batch {
                gate_register(g.ret, g.kind.as_ptr(), g.arg, g.orig);
            }
            assert_eq!(gate_obs_present(id), 1);
            let obs = batch.iter().find(|g| g.kind == c"obs").unwrap();
            obs.check(false, native);
            gate_obs_set(id, Some(observe));
            std::thread::scope(|s| {
                for part in batch.chunks(batch.len().div_ceil(2)) {
                    s.spawn(move || {
                        for gate in part.iter().rev() {
                            gate.check(true, native);
                        }
                    });
                }
            });
            if round % 2 == 0 {
                gate_obs_set(id, None);
                obs.check(false, native);
                assert_eq!(gate_obs_present(id), 1);
            }
            dm_gates_teardown();
        }
        count += batch.len();
    }
    println!("200 gate batches passed with {count} parallel dispatches");
}

// Exercise the actual entry.S prologue and return sequence. Use the first
// gate stub directly, preserving the rewriter's push, BLR and pop. Keep a
// separate outer frame so we can inspect both guest registers after the pop.
core::arch::global_asm!(
    ".text",
    ".p2align 2",
    ".globl _probe_gate",
    "_probe_gate:",
    "stp x29, x30, [sp, #-16]!",
    "mov x29, sp",
    "stp x29, x30, [x0]",
    "stp x29, x30, [sp, #-16]!",
    "adrp x30, _dm_gate_stubs@PAGE",
    "add x30, x30, _dm_gate_stubs@PAGEOFF",
    "blr x30",
    ".globl _probe_resume",
    "_probe_resume:",
    "ldp x29, x30, [sp], #16",
    "stp x29, x30, [x0, #16]",
    "ldp x29, x30, [sp], #16",
    "ret",
);

fn clock_return() {
    unsafe extern "C" {
        static mut dm_gate_top: [*mut u128; 1024];
        static probe_resume: u8;
        fn probe_gate(words: *mut u64);
    }
    // SAFETY: This process has no live guest threads. The aligned gate
    // stack is private to this call and released only after all returns.
    let mut stack = vec![0u128; 65536];
    let ret = (&raw const probe_resume) as u64;
    unsafe {
        dm_gate_top[0] = stack.as_mut_ptr().add(stack.len());
        for counter in [c"cntpct", c"cntvct"] {
            for arg in [18, 29, 30, 31] {
                let mut words = [0u64; 4];
                let ptr = words.as_mut_ptr();
                gate_register(ret, counter.as_ptr(), arg, ret - 4);
                assert_eq!(pthread_setspecific(g_key18, ptr::null()), 0);
                probe_gate(ptr);
                expect(&[
                    Event::ClockWait,
                    Event::Poll(ret - 4, ptr as u64),
                    Event::Tick,
                ]);
                assert_eq!(words[2], if arg == 29 { TICKS } else { words[0] });
                assert_eq!(words[3], if arg == 30 { TICKS } else { words[1] });
                assert_eq!(
                    pthread_getspecific(g_key18) as u64,
                    if arg == 18 { TICKS } else { 0 }
                );
                dm_gates_teardown();
            }
        }
        dm_gate_top[0] = ptr::null_mut();
    }
}

// Each error path runs in a fresh process so SIGABRT cannot hide a later test.
fn invalid(mode: &str) {
    let regs = &mut [0u64; 100];
    unsafe {
        match mode {
            "empty" => {
                gate_dispatch(0x1234, regs.as_mut_ptr());
            }
            "unknown" | "duplicate" => {
                gate_register(0x1000, c"svc".as_ptr(), 1, 0);
                if mode == "duplicate" {
                    gate_register(0x1000, c"spin".as_ptr(), 2, 0);
                } else {
                    gate_dispatch(0x1234, regs.as_mut_ptr());
                }
            }
            "kind" => gate_register(0x1000, c"unknown".as_ptr(), 0, 0),
            "id" => gate_obs_set(-1, Some(observe)),
            "obs" => gate_register(0x1000, c"obs".as_ptr(), 0x11f, 0),
            "overflow" => {
                let names = missing_names();
                for (i, name) in names.iter().enumerate() {
                    resolve(name, Some(i), 0);
                }
                resolve_import(ptr::null_mut(), c"surplus".as_ptr());
            }
            "zero" => gate_register(0, c"svc".as_ptr(), 1, 0),
            "register" => gate_register(0x1000, c"cntpct".as_ptr(), 32, 0),
            "stub" => {
                unimpl_c(4096, regs.as_mut_ptr());
            }
            _ => unreachable!(),
        }
    }
}

fn fatal(mode: &str, message: &str) {
    let out = Command::new(env::current_exe().unwrap())
        .arg(mode)
        .output()
        .unwrap();
    assert_eq!(out.status.signal(), Some(6), "{mode}: {out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        format!("[dm] FATAL {message}")
    );
}

// This extends the reference's guarantees. A caller may release or reuse
// the original name storage, and several guest threads may reach one stub.
fn shared_stub() {
    let mut storage = *b"original\0";
    resolve(CStr::from_bytes_with_nul(&storage).unwrap(), Some(0), 0);
    storage[..8].copy_from_slice(b"replaced");
    resolve(c"original", Some(0), 0);
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                let mut regs = [1u64, 2, 3];
                barrier.wait();
                assert_eq!(unsafe { unimpl_c(0, regs.as_mut_ptr()) }, 0);
            });
        }
    });
    std::hint::black_box(storage);
}

fn main() {
    unsafe { init_dispatch_test() };
    let mode = env::args().nth(1).unwrap();
    if mode == "shared" {
        return shared_stub();
    }
    if !matches!(mode.as_str(), "reference" | "native") {
        return invalid(&mode);
    }
    fatal("empty", "unknown gate at 0x1234");
    fatal("unknown", "unknown gate at 0x1234");
    fatal("duplicate", "gate registered twice 0x1000");
    fatal("kind", "unknown gate kind unknown");
    fatal("id", "observation gate number out of range -1");
    fatal("obs", "observation gate number out of range 31");
    fatal("overflow", "stub overflow");
    if mode == "native" {
        clock_return();
        fatal("zero", "invalid gate address 0");
        fatal("register", "invalid clock register 32");
        fatal("stub", "invalid stub index 4096");
        let out = Command::new(env::current_exe().unwrap())
            .arg("shared")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stderr, b"[dm] UNIMPL original (x0=0x1 x1=0x2 x2=0x3)\n");
    }
    gates(mode == "native");
    imports();
    println!("200 import rounds passed with 4096 distinct and 4096 repeated stubs");
}
