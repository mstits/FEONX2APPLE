//! Compare coverage of real AArch64 callbacks with the pinned Mac host.
//! Isolated child processes exercise atexit, opt-in and the entry limit.
use std::{
    env,
    ffi::{CStr, CString, c_char, c_void},
    fs,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::Command,
    ptr, thread,
};

type Ptr = *mut c_void;
unsafe extern "C" {
    fn hlecount_wrap(kind: *const c_char, name: *const c_char, target: Ptr) -> Ptr;
    fn hlecount_seal();
    fn hlecount_svc(num: i32);
    fn hlecount_flush();
    fn count_permissions(addr: Ptr) -> i32;
}

fn wrap(kind: &CStr, name: &CStr, target: Ptr) -> Ptr {
    unsafe { hlecount_wrap(kind.as_ptr(), name.as_ptr(), target) }
}

#[repr(C)]
#[derive(PartialEq, Debug)]
struct Payload([u64; 4]);

// Exercise all argument registers, a stack argument and an indirect return.
type Mixed = extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, f64, f64) -> Payload;

extern "C" fn mixed(
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
    f: u64,
    g: u64,
    h: u64,
    i: u64,
    x: f64,
    y: f64,
) -> Payload {
    Payload([a ^ b ^ c, d ^ e ^ f, g ^ h ^ i, (x + y).to_bits()])
}

extern "C" fn value(x: u64) -> u64 {
    x.rotate_left(7).wrapping_add(0x81)
}

fn name(index: usize) -> &'static CStr {
    // The C implementation borrows names through process exit.
    let name = CString::new(format!("callback_{index}")).unwrap();
    Box::leak(name.into_boxed_c_str())
}

const ROUNDS: usize = 256;
fn callbacks() {
    let target = mixed as Ptr;
    let raw = value as Ptr;
    unsafe {
        hlecount_svc(57); // cannot initialize counting
        hlecount_flush();
        hlecount_seal(); // no registered code yet
        hlecount_svc(-1);
        hlecount_svc(256);
        hlecount_svc(i32::MAX);
    }
    let mut stubs = vec![];
    for i in 0..ROUNDS {
        let tag = [c"HLE", c"STUB", c"ALIAS", c"FORCE"][i % 4];
        let symbol = name(i);
        let stub = wrap(tag, symbol, target);
        assert_ne!(stub, target);
        assert_eq!(wrap(c"duplicate", name(i), target), stub);
        stubs.push(stub);
    }
    let other = wrap(c"alias", name(0), raw);
    assert_ne!(other, stubs[0]);
    assert_eq!(unsafe { count_permissions(other) }, 3);
    unsafe {
        hlecount_seal();
        hlecount_seal();
    }
    assert_eq!(unsafe { count_permissions(other) }, 5);
    for i in 0..ROUNDS {
        assert_eq!(wrap(c"late", name(i), target), target);
    }
    for (i, &stub) in stubs.iter().enumerate() {
        // SAFETY: the stub is sealed and wraps a function with this ABI.
        let cb: Mixed = unsafe { std::mem::transmute(stub) };
        for j in 0..i % 11 {
            let n = (i as u64).wrapping_mul(0x10101010) ^ j as u64;
            let run = |f: Mixed| {
                f(
                    n,
                    !n,
                    n + 1,
                    n + 2,
                    n + 3,
                    n + 4,
                    n + 5,
                    n + 6,
                    n + 7,
                    n as f64,
                    -0.5,
                )
            };
            assert_eq!(run(cb), run(mixed));
        }
    }
    let cb: extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(other) };
    // Overlapping guest calls must not lose increments or modify argument state.
    thread::scope(|scope| {
        for worker in 0..8u64 {
            scope.spawn(move || {
                for i in 0..ROUNDS as u64 {
                    let n = worker.wrapping_mul(i + 1);
                    assert_eq!(cb(n), value(n));
                    unsafe {
                        hlecount_svc(i as i32);
                    }
                }
            });
        }
    });
    unsafe { hlecount_flush() };
    let file = format!("stats-{}%.tsv", std::process::id());
    let text = fs::read_to_string(file).unwrap();
    assert_eq!(text.lines().count(), 1 + 2 * ROUNDS + 1);
    assert!(text.contains("HLE\tcallback_0\t0\n"));
    assert!(text.contains("alias\tcallback_0\t2048\n"));
    assert!(text.contains("SVC\t0\t8\n"));
    assert!(text.ends_with("SVC\t0xff\t8\n"));
    unsafe { hlecount_svc(255) }; // atexit must update the snapshot
}

fn child(mode: &str) {
    let raw = value as Ptr;
    match mode {
        "off" => {
            for i in 0..ROUNDS {
                assert_eq!(wrap(c"HLE", name(i), raw), raw);
                unsafe { hlecount_svc(i as i32) };
            }
            unsafe {
                hlecount_seal();
                hlecount_flush();
            }
        }
        "empty" => {
            assert!(wrap(c"HLE", c"x", ptr::null_mut()).is_null());
            unsafe {
                hlecount_svc(10);
                hlecount_seal();
                hlecount_flush();
            }
        }
        "bad-dir" => {
            wrap(c"HLE", c"x", raw);
            unsafe { hlecount_flush() };
        }
        "calls" => callbacks(),
        "full" => {
            for i in 0..8192 {
                assert_ne!(wrap(c"HLE", name(i), raw), raw);
            }
            assert_ne!(wrap(c"HLE", name(8191), raw), raw);
            wrap(c"HLE", name(8192), raw);
            unreachable!();
        }
        _ => unreachable!(),
    }
}

fn main() {
    if let Some(mode) = env::args().nth(1) {
        return child(&mode);
    }
    for mode in ["off", "empty", "bad-dir", "calls", "full"] {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.arg(mode).env_remove("DM_HLECOUNT");
        if mode != "off" {
            let path = if mode == "bad-dir" {
                "no-such-directory/stats"
            } else {
                "stats-%d%%.tsv"
            };
            cmd.env("DM_HLECOUNT", path);
        }
        let proc = cmd.stderr(std::process::Stdio::piped()).spawn().unwrap();
        let pid = proc.id();
        let output = proc.wait_with_output().unwrap();
        let file = format!("stats-{pid}%.tsv");
        let messages = String::from_utf8_lossy(&output.stderr).replace(&file, "stats-PID%.tsv");
        if mode == "full" {
            assert_eq!(output.status.signal(), Some(6), "{messages}");
            assert!(messages.contains("more than 8192 entries"));
        } else {
            assert!(output.status.success(), "{messages}");
        }
        match mode {
            "off" | "empty" => assert!(messages.is_empty()),
            "calls" => {
                assert_eq!(messages.matches("later entries are not counted").count(), 1);
                let report = fs::read_to_string(&file).unwrap();
                assert!(report.ends_with("SVC\t0xff\t9\n"));
                print!("{report}");
            }
            "bad-dir" => assert_eq!(messages.matches("cannot write").count(), 2),
            _ => (),
        }
        if mode != "calls" {
            assert!(!Path::new(&file).exists());
        }
        print!("{messages}");
    }
}
