//! Fake a compiler module and exercise the same host APIs against each archive.
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    ptr::{null, null_mut},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    thread,
};

type Ptr = *mut c_void;
type Compile = unsafe extern "C" fn(Ptr) -> u8;
#[repr(C)]
struct Entry {
    name: *const c_char,
    handler: Compile,
    reason: *const c_char,
    alias: *const c_char,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: *const c_char,
        section: *const c_char,
        len: *mut usize,
    ) -> *const Entry;
    fn dm_glslc_gpu_code(major: &mut i32, minor: &mut i32) -> i32;
    fn dm_glslc_serve_maybe();
}

fn entry() -> Compile {
    let mut len = 0;
    // SAFETY: each test binary links exactly one swforce service.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut len,
        );
        assert_eq!(len, 32);
        assert!(!p.is_null() && p.is_aligned());
        assert_eq!(CStr::from_ptr((*p).name), c"glslcCompile");
        assert!((*p).alias.is_null());
        println!("{:?}", CStr::from_ptr((*p).reason));
        (*p).handler
    }
}

thread_local! {
    static GUEST_SP: Cell<usize> = const {Cell::new(0)};
}
fn sp() -> usize {
    let v: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) v, options(nostack, nomem)) };
    v
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    let anchor = GUEST_SP.get();
    i32::from(anchor != 0 && anchor.abs_diff(addr) < 65536)
}

static VERSIONS: AtomicUsize = AtomicUsize::new(0);
static COMPILES: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct Version([u32; 16]);
extern "C" fn version() -> Version {
    let mut v = [0xa5a5_a5a5; 16];
    v[..4].copy_from_slice(&[5, 12, 41, 17]);
    Version(v)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: *const c_char) -> Ptr {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"glslcGetVersion" => {
            VERSIONS.fetch_add(1, Relaxed);
            if std::env::var_os("NO_VERSION").is_some() {
                null_mut()
            } else {
                version as Ptr
            }
        }
        b"glslcCompile" => {
            COMPILES.fetch_add(1, Relaxed);
            if std::env::var_os("DM_GLSLC_SERVE").is_some() {
                serve_compile as Ptr
            } else {
                compile as Ptr
            }
        }
        b"glslcInitialize" => init as Ptr,
        b"glslcFinalize" => finish as Ptr,
        b"glslcSetAllocator" => allocator as Ptr,
        other => panic!("unexpected symbol {other:?}"),
    }
}

#[repr(C)]
struct Job {
    results: *const [*const u8; 2],
    desired: u8,
    calls: u8,
}
unsafe extern "C" fn compile(obj: Ptr) -> u8 {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    let job = unsafe { &mut *obj.cast::<Job>() };
    job.calls += 1;
    job.desired
}

const MAGIC: u32 = 0x19866891;
fn trial(call: Compile, seed: u32, bad: u32, dir: Option<&Path>) {
    let len = 72 + (seed as usize * 137 % 1024);
    let mut words = [0_u32; 280];
    words[0] = if bad == 6 { 0 } else { MAGIC };
    words[1] = seed;
    words[17] = match bad {
        7 => 71,
        8 => (64 << 20) + 1,
        _ => len as u32,
    };
    let mut status = [0u8; 16];
    status[12] = u8::from(bad != 4);
    status[13] = u8::from(bad == 5);
    let results = [
        if bad == 2 { null() } else { status.as_ptr() },
        if bad == 3 {
            null()
        } else {
            words.as_ptr().cast()
        },
    ];
    let mut job = Job {
        results: if bad == 1 { null() } else { &results },
        desired: if bad == 9 { 0 } else { 1 + (seed % 255) as u8 },
        calls: 0,
    };
    if seed & 1 != 0 {
        GUEST_SP.set(sp());
    }
    // SAFETY: all pointees stay live for the synchronous callback.
    let ret = unsafe { call((&raw mut job).cast()) };
    GUEST_SP.set(0);
    assert_eq!((ret, job.calls), (job.desired, 1));
    if bad == 0
        && let Some(dir) = dir
    {
        let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), len) };
        let hash = bytes.iter().fold(0xcbf29ce484222325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        });
        assert_eq!(
            fs::read(dir.join(format!("{hash:016x}.glslc"))).unwrap(),
            bytes
        );
    }
}

fn capture() {
    let call = entry();
    // No serve variable means no symbol or I/O side effects.
    unsafe { dm_glslc_serve_maybe() };
    assert_eq!(COMPILES.load(Relaxed), 0);
    let expected = if std::env::var_os("NO_VERSION").is_some() {
        (0, 0, 0)
    } else {
        (1, 41, 17)
    };
    for _ in 0..256 {
        let (mut major, mut minor) = (-1, -1);
        let found = unsafe { dm_glslc_gpu_code(&mut major, &mut minor) };
        assert_eq!((found, major, minor), expected);
    }
    assert_eq!(VERSIONS.load(Relaxed), 1);
    let dir = std::env::var_os("DM_GLSLC_CAPTURE")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from);
    let mut expected = 0;
    for seed in 0..256 {
        let bad = if seed < 128 { 0 } else { seed % 10 };
        trial(call, seed, bad, dir.as_deref());
        expected += usize::from(bad == 0);
    }
    if let Some(dir) = dir {
        assert_eq!(dir.read_dir().unwrap().count(), expected);
        let start = std::sync::Barrier::new(8);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    for seed in 300..332 {
                        trial(call, seed, 0, Some(&dir));
                    }
                });
            }
        });
        assert_eq!(dir.read_dir().unwrap().count(), expected + 32);
    } else {
        assert!(fs::read_dir(".").unwrap().next().is_none());
    }
    assert_eq!(COMPILES.load(Relaxed), 1);
}

type Alloc = unsafe extern "C" fn(usize, usize, Ptr) -> Ptr;
type Free = unsafe extern "C" fn(Ptr, Ptr);
type Resize = unsafe extern "C" fn(Ptr, usize, Ptr) -> Ptr;
unsafe extern "C" fn allocator(alloc: Alloc, free: Free, resize: Resize, user: Ptr) {
    assert!(user.is_null());
    for i in 0..256 {
        let align = [0, 1, 8, 16, 24, 32, 64, 128][i % 8];
        let size = i % 17;
        unsafe {
            let p = alloc(size, align, user);
            assert!(!p.is_null());
            if align.is_power_of_two() {
                assert_eq!(p.addr() % align, 0);
            }
            p.cast::<u8>().write(0xa5);
            let q = resize(p, i, user);
            assert!(!q.is_null());
            assert_eq!(q.cast::<u8>().read(), 0xa5);
            free(q, user);
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct State {
    results: [*const u8; 2],
    status: [u8; 16],
    output: [u32; 18],
}
unsafe extern "C" fn init(obj: *mut u8) -> u8 {
    assert_eq!(unsafe { std::slice::from_raw_parts(obj, 512) }, &[0; 512]);
    unsafe {
        obj.cast::<*mut State>()
            .write_unaligned(Box::into_raw(Box::<State>::default()))
    };
    1
}
unsafe extern "C" fn finish(obj: *mut u8) {
    unsafe { drop(Box::from_raw(obj.cast::<*mut State>().read_unaligned())) };
    eprintln!("finalized");
}
fn reply(stage: u32, src: &[u8]) -> [u32; 18] {
    let mut data = [0; 18];
    data[0] = MAGIC;
    data[1] = stage;
    data[2] = src.len() as u32;
    data[3] = src
        .iter()
        .fold(0u32, |h, &x| h.wrapping_mul(17) ^ u32::from(x));
    data[17] = 72;
    data
}
unsafe extern "C" fn serve_compile(obj: *mut u8) -> u8 {
    let (state, src, stage) = unsafe {
        assert_eq!(*obj.add(0xb8), 1);
        let srcs = obj
            .add(0xa8)
            .cast::<*const *const c_char>()
            .read_unaligned();
        let stages = obj.add(0xb0).cast::<*const u32>().read_unaligned();
        (
            &mut *obj.cast::<*mut State>().read_unaligned(),
            CStr::from_ptr(*srcs).to_bytes(),
            *stages,
        )
    };
    state.output = reply(stage, src);
    state.status[12] = u8::from(!src.starts_with(b"S"));
    state.status[13] = u8::from(src.starts_with(b"A"));
    if src.starts_with(b"M") {
        state.output[0] = 0;
    }
    if src.starts_with(b"L") {
        state.output[17] = 70;
    }
    state.results = [state.status.as_ptr(), state.output.as_ptr().cast()];
    println!("synthetic compiler diagnostic");
    u8::from(!src.starts_with(b"F"))
}

fn service(failures: bool) {
    let (mut input, mut expected) = (Vec::new(), Vec::new());
    for i in 0..256_u32 {
        let stage = i % 6;
        let mut src = vec![b'x'; ((i * 937) % 5000) as usize];
        if failures && i % 3 == 1 {
            src[0] = b"SAMLF"[i as usize % 5];
            expected.extend(0u32.to_le_bytes());
        } else {
            expected.extend(72u32.to_le_bytes());
            for word in reply(stage, &src) {
                expected.extend(word.to_le_bytes());
            }
        }
        input.extend(stage.to_le_bytes());
        input.extend((src.len() as u32).to_le_bytes());
        input.extend(src);
    }
    // A partial header is an ordinary end of stream.
    input.extend([1, 2, 3]);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("serve")
        .env("DM_GLSLC_SERVE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = thread::spawn(move || stdin.write_all(&input).unwrap());
    let result = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert_eq!(
        result.status.code(),
        Some(i32::from(failures)),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout.len(), expected.len());
    assert!(result.stdout == expected);
    let logs = String::from_utf8(result.stderr).unwrap();
    assert!(logs.contains("finalized"));
    assert_eq!(logs.matches("synthetic compiler diagnostic").count(), 256);
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("capture") => capture(),
        Some("serve") => unsafe { dm_glslc_serve_maybe() },
        _ => {
            for dir in [None, Some(""), Some("captures")] {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child.arg("capture");
                if let Some(value) = dir {
                    child.env("DM_GLSLC_CAPTURE", value);
                }
                if dir.is_none() {
                    child.env("NO_VERSION", "1");
                }
                assert!(child.status().unwrap().success());
            }
            service(false);
            service(true);
        }
    }
}
