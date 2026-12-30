// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The guest supplies GLSLC. Forward its normal compile calls, optionally
//! collecting successful outputs, and expose the build tool's pipe protocol.
use crate::force::{Entry, service};
use std::{
    env,
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{self, DirBuilder, File},
    io::{self, Write},
    mem::{MaybeUninit, transmute},
    os::{
        fd::{FromRawFd, IntoRawFd},
        unix::{ffi::OsStrExt, fs::DirBuilderExt},
    },
    process::abort,
    ptr::null_mut,
    slice,
    sync::OnceLock,
};

type Ptr = *mut c_void;
type Compile = unsafe extern "C" fn(Ptr) -> u8;
type Allocate = unsafe extern "C" fn(usize, usize, Ptr) -> Ptr;
type Release = unsafe extern "C" fn(Ptr, Ptr);
type Resize = unsafe extern "C" fn(Ptr, usize, Ptr) -> Ptr;
type SetAllocator = unsafe extern "C" fn(Allocate, Release, Resize, Ptr);
type Finalize = unsafe extern "C" fn(Ptr);

unsafe extern "C" {
    fn guest_sym(name: *const c_char) -> Ptr;
    fn dm_log(format: *const c_char, ...);
    fn mkstemp(template: *mut c_char) -> i32;
    fn close(fd: i32) -> i32;
    fn dup(fd: i32) -> i32;
    fn dup2(fd: i32, to: i32) -> i32;
    fn read(fd: i32, buf: *mut u8, len: usize) -> isize;
    fn malloc(size: usize) -> *mut u8;
    fn posix_memalign(p: *mut Ptr, alignment: usize, size: usize) -> i32;
    fn realloc(p: *mut u8, n: usize) -> *mut u8;
    fn free(p: Ptr);
    static __stderrp: Ptr;
    fn fflush(file: Ptr) -> i32;
    fn _exit(status: i32) -> !;
}

#[cold]
fn fatal(reason: &CStr) -> ! {
    unsafe { dm_log(c"[dm] FATAL %s".as_ptr(), reason.as_ptr()) };
    abort()
}

// Both the 0x34-byte guest result and the pinned host's 0x40-byte buffer
// use x8 for an indirect return. Only the common prefix is initialized.
#[repr(C)]
struct Version {
    api: [u32; 2],
    gpu: [i32; 2],
    tail: [MaybeUninit<u32>; 12],
}
type GetVersion = unsafe extern "C" fn() -> Version;

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_glslc_gpu_code(major: *mut i32, minor: *mut i32) -> i32 {
    static GPU: OnceLock<[i32; 2]> = OnceLock::new();
    let &[a, b] = GPU.get_or_init(|| unsafe {
        let ptr = guest_sym(c"glslcGetVersion".as_ptr());
        if ptr.is_null() {
            return [0, 0];
        }
        let v = transmute::<Ptr, GetVersion>(ptr)();
        dm_log(
            c"[dm] glslc: GLSLC API %u.%u, GPU code version %d.%d".as_ptr(),
            v.api[0],
            v.api[1],
            v.gpu[0],
            v.gpu[1],
        );
        v.gpu
    });
    unsafe {
        major.write(a);
        minor.write(b);
    }
    i32::from(a > 0)
}

// The caller owns the initialized object and keeps it and its last results
// alive and unchanged until the bytes have been consumed (before recompile).
unsafe fn output<'a>(object: Ptr, log_header: bool) -> &'a [u8] {
    unsafe {
        let results = object.cast::<*const *const u8>().read_unaligned();
        if results.is_null() {
            return &[];
        }
        let status = results.read_unaligned();
        let data = results.add(1).read_unaligned();
        if status.is_null() || data.is_null() || *status.add(12) == 0 || *status.add(13) != 0 {
            return &[];
        }
        let magic = data.cast::<u32>().read_unaligned();
        let len = data.add(0x44).cast::<u32>().read_unaligned();
        if magic != 0x1986_6891 || !(0x48..=64 << 20).contains(&len) {
            if log_header {
                dm_log(
                    c"[dm] [RED] glslc: unknown output header (magic %#x length %#x), not saved"
                        .as_ptr(),
                    magic,
                    len,
                );
            }
            return &[];
        }
        slice::from_raw_parts(data, len as usize)
    }
}

fn publish(path: &CStr, bytes: &[u8]) -> io::Result<()> {
    // Concurrent compiles can produce identical outputs. Each gets its own
    // private temporary file alongside the destination until close succeeds.
    let mut tmp = path.to_bytes().to_vec();
    tmp.extend_from_slice(b".partial.XXXXXX\0");
    let fd = unsafe { mkstemp(tmp.as_mut_ptr().cast()) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    tmp.pop();
    let tmp = OsStr::from_bytes(&tmp);
    let mut file = unsafe { File::from_raw_fd(fd) };
    let result = (|| {
        file.write_all(bytes)?;
        if unsafe { close(file.into_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        fs::rename(tmp, OsStr::from_bytes(path.to_bytes()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn capture(dir: &CStr, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    let mut name = dir.to_bytes().to_vec();
    name.extend_from_slice(format!("/{hash:016x}.glslc").as_bytes());
    if name.len() >= 1024 {
        unsafe { dm_log(c"[dm] [RED] glslc: capture path is too long".as_ptr()) };
        return;
    }
    if fs::metadata(OsStr::from_bytes(&name)).is_ok() {
        return;
    }
    let _ = DirBuilder::new()
        .mode(0o755)
        .create(OsStr::from_bytes(dir.to_bytes()));
    let path = CString::new(name).unwrap();
    unsafe {
        if publish(&path, bytes).is_err() {
            dm_log(c"[dm] [RED] glslc: cannot write %s".as_ptr(), path.as_ptr());
        } else {
            dm_log(
                c"[dm] glslc: saved a run-time compile output %s (%u bytes)".as_ptr(),
                path.as_ptr(),
                bytes.len() as u32,
            );
        }
    }
}

unsafe extern "C" fn compile(object: Ptr) -> u8 {
    static COMPILER: OnceLock<(Compile, Option<CString>)> = OnceLock::new();
    let (compile, dir) = COMPILER.get_or_init(|| unsafe {
        let ptr = guest_sym(c"glslcCompile".as_ptr());
        if ptr.is_null() {
            fatal(c"glslcCompile missing");
        }
        let dir = env::var_os("DM_GLSLC_CAPTURE")
            .filter(|p| !p.is_empty())
            .and_then(|p| CString::new(p.as_bytes()).ok());
        if let Some(path) = &dir {
            dm_log(
                c"[dm] glslc: run-time compile outputs are saved to %s".as_ptr(),
                path.as_ptr(),
            );
        }
        (transmute::<Ptr, Compile>(ptr), dir)
    });
    let ok = unsafe { compile(object) };
    if ok != 0
        && let Some(dir) = dir
    {
        capture(dir, unsafe { output(object, true) });
    }
    ok
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_glslc_services: [Entry; 1] = [service!(
    c"glslcCompile",
    c"run-time GLSL compile (the game's own GLSLC compiles as usual; with DM_GLSLC_CAPTURE the outputs are saved to disk for offline translation)",
    compile(Ptr) -> u8
)];

unsafe extern "C" fn allocate(size: usize, align: usize, _: Ptr) -> Ptr {
    let size = if size == 0 { align.max(1) } else { size };
    if align <= 16 {
        return unsafe { malloc(size).cast() };
    }
    let mut p = null_mut();
    let align = if align.is_power_of_two() {
        align
    } else {
        size_of::<Ptr>()
    };
    if unsafe { posix_memalign(&mut p, align, size) } == 0 {
        p
    } else {
        null_mut()
    }
}

unsafe extern "C" fn release(ptr: Ptr, _: Ptr) {
    unsafe { free(ptr) }
}

unsafe extern "C" fn resize(ptr: Ptr, size: usize, _: Ptr) -> Ptr {
    unsafe { realloc(ptr.cast(), size.max(1)).cast() }
}

fn receive(mut dst: &mut [u8]) -> bool {
    while !dst.is_empty() {
        let n = unsafe { read(0, dst.as_mut_ptr(), dst.len()) };
        if n <= 0 {
            return false;
        }
        dst = &mut dst[n as usize..];
    }
    true
}

#[unsafe(no_mangle)]
extern "C" fn dm_glslc_serve_maybe() {
    if env::var_os("DM_GLSLC_SERVE").is_none() {
        return;
    }
    let symbol = |name: &CStr| {
        let ptr = unsafe { guest_sym(name.as_ptr()) };
        if ptr.is_null() {
            fatal(c"DM_GLSLC_SERVE: GLSLC symbols missing from loaded modules");
        }
        ptr
    };
    let (alloc, init, compile, finish) = unsafe {
        (
            transmute::<Ptr, SetAllocator>(symbol(c"glslcSetAllocator")),
            transmute::<Ptr, Compile>(symbol(c"glslcInitialize")),
            transmute::<Ptr, Compile>(symbol(c"glslcCompile")),
            transmute::<Ptr, Finalize>(symbol(c"glslcFinalize")),
        )
    };
    // Reserve the original stdout for binary replies before entering GLSLC.
    let fd = unsafe { dup(1) };
    if fd < 0 {
        fatal(c"DM_GLSLC_SERVE: dup(1) failed");
    }
    let mut replies = unsafe { File::from_raw_fd(fd) };
    if unsafe { dup2(2, 1) } < 0 {
        fatal(c"DM_GLSLC_SERVE: redirecting guest output failed");
    }
    let mut storage = [0u64; 64];
    let object = storage.as_mut_ptr().cast::<u8>();
    unsafe {
        alloc(allocate, release, resize, null_mut());
        if init(object.cast()) == 0 {
            fatal(c"DM_GLSLC_SERVE: glslcInitialize failed");
        }
        dm_log(c"[dm] DM_GLSLC_SERVE: ready for GLSL compile requests on stdin".as_ptr());
    }

    let (mut count, mut failed) = (0u64, 0u64);
    let mut source = Vec::new();
    let mut header = [0u8; 8];
    while receive(&mut header) {
        let stage = u32::from_le_bytes(header[..4].try_into().unwrap());
        let len = u32::from_le_bytes(header[4..].try_into().unwrap());
        if stage > 5 || len > 16 << 20 {
            unsafe {
                dm_log(
                    c"[dm] FATAL DM_GLSLC_SERVE: invalid request (stage %u len %u)".as_ptr(),
                    stage,
                    len,
                );
            }
            abort();
        }
        let n = len as usize;
        if source.len() < n + 1 {
            if source.try_reserve_exact(n + 1 - source.len()).is_err() {
                fatal(c"DM_GLSLC_SERVE: source buffer");
            }
            source.resize(n + 1, 0);
        }
        if !receive(&mut source[..n]) {
            fatal(c"DM_GLSLC_SERVE: request cut short");
        }
        source[n] = 0;
        let src = source.as_ptr();
        // One element each in the source and shader-stage arrays. The guest
        // consumes them synchronously and owns the returned byte buffer.
        let bytes = unsafe {
            object.add(0xa8).cast::<*const *const u8>().write(&src);
            object.add(0xb0).cast::<*const u32>().write(&stage);
            *object.add(0xb8) = 1;
            if compile(object.cast()) != 0 {
                output(object.cast(), false)
            } else {
                &[]
            }
        };
        if bytes.is_empty() {
            if failed < 8 {
                unsafe {
                    dm_log(c"[dm] [RED] DM_GLSLC_SERVE: request %llu (stage %u, %u bytes) failed to compile".as_ptr(), count, stage, len)
                };
            }
            failed += 1;
        }
        if replies
            .write_all(&(bytes.len() as u32).to_le_bytes())
            .and_then(|()| replies.write_all(bytes))
            .is_err()
        {
            fatal(c"DM_GLSLC_SERVE: answer write failed");
        }
        count += 1;
    }
    unsafe { finish(object.cast()) };
    drop(source);
    unsafe {
        dm_log(
            c"[dm] DM_GLSLC_SERVE: %llu requests, %llu failed".as_ptr(),
            count,
            failed,
        );
        fflush(__stderrp);
        _exit(i32::from(failed != 0));
    }
}
