//! Read-only descriptor diagnostics from nxnative host/hle_fdstat.c.
//! Sampling is opt-in. The worker keeps paths as bytes, including any
//! non-UTF-8 basenames in the fixed-size sample of uncategorized files.
use core::{
    ffi::{CStr, c_char, c_void},
    mem::MaybeUninit,
    ptr,
};

type Ptr = *mut c_void;
type Text = *const c_char;

// Darwin arm64 struct stat. Only st_mode is read on a successful fstat.
#[repr(C, align(8))]
struct Stat {
    device: i32,
    mode: u16,
    rest: [u8; 138],
}
const _: () = assert!(size_of::<Stat>() == 144 && core::mem::offset_of!(Stat, mode) == 4);
const RLIMIT_NOFILE: i32 = 8;
const F_GETPATH: i32 = 50;
const MAXPATHLEN: usize = 1024;

unsafe extern "C" {
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn pthread_create(
        thread: *mut Ptr,
        attr: *const c_void,
        start: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_detach(thread: Ptr) -> i32;
    fn sleep(seconds: u32) -> u32;
    fn getrlimit(resource: i32, limits: *mut [u64; 2]) -> i32;
    fn getdtablesize() -> i32;
    fn fstat(fd: i32, stat: *mut Stat) -> i32;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    fn snprintf(out: *mut c_char, cap: usize, format: Text, ...) -> i32;
    fn dm_log(format: Text, ...);
}

fn snapshot() -> [u8; 1024] {
    let (mut total, mut highest) = (0, -1);
    let (mut romfs, mut saves, mut logs, mut cache) = (0, 0, 0, 0);
    let (mut devices, mut sockets, mut pipes, mut kernel, mut dirs, mut other) = (0, 0, 0, 0, 0, 0);
    let mut sample = [0u8; 400];
    let mut used = 0;
    let mut limits = [0; 2];
    // SAFETY: Darwin's rlimit contains two unsigned 64-bit limits.
    let end = unsafe {
        getrlimit(RLIMIT_NOFILE, &mut limits);
        getdtablesize().min(8192)
    };
    for fd in 0..end {
        let mut st = MaybeUninit::<Stat>::uninit();
        if unsafe { fstat(fd, st.as_mut_ptr()) } != 0 {
            continue;
        }
        total += 1;
        highest = fd;
        // Read only the initialized field, leaving any padding untouched.
        let kind = unsafe { ptr::addr_of!((*st.as_ptr()).mode).read() } & 0o170000;
        match kind {
            0o140000 => sockets += 1,
            0o010000 => pipes += 1,
            0o020000 | 0o060000 => devices += 1,
            _ => {
                let mut bytes = [0u8; MAXPATHLEN];
                let result = unsafe { fcntl(fd, F_GETPATH, bytes.as_mut_ptr().cast::<c_char>()) };
                let path = CStr::from_bytes_until_nul(&bytes)
                    .unwrap_or_default()
                    .to_bytes();
                let directory = kind == 0o040000;
                if result != 0 || path.is_empty() {
                    if directory || kind == 0o100000 {
                        other += 1;
                    } else {
                        kernel += 1;
                    }
                    continue;
                }
                dirs += i32::from(directory);
                let has = |key: &[u8]| path.windows(key.len()).any(|part| part == key);
                if has(b"romfs") || has(b"RomFS") {
                    romfs += 1;
                } else if has(b"/save") {
                    saves += 1;
                } else if has(b".log") || has(b"boot.txt") || has(b".jsonl") || has(b".tsv") {
                    logs += 1;
                } else if has(b"/Caches/")
                    || has(b"/cache/")
                    || has(b".metallib")
                    || has(b"/tmp/")
                    || has(b"/var/folders/")
                {
                    cache += 1;
                } else {
                    other += 1;
                    if used < 300 {
                        let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
                        sample[used] = b' ';
                        used += 1;
                        let n = name.len().min(sample.len() - used - 1);
                        sample[used..used + n].copy_from_slice(&name[..n]);
                        used += n;
                    }
                }
            }
        }
    }
    let mut line = [0u8; 1024];
    // snprintf preserves byte-valued filenames. All counts fit in a C int
    // and the final byte of sample is always NUL.
    unsafe {
        snprintf(
            line.as_mut_ptr().cast(), line.len(),
            c"in use %d (highest %d, soft limit %llu): resource archives %d, save data %d, logs %d, cache / temp %d, devices %d, sockets %d, pipes %d, other kernel objects %d, other files %d%s%s; of these directories %d".as_ptr(),
            total, highest, limits[0], romfs, saves, logs, cache, devices, sockets, pipes, kernel,
            other, if other == 0 { c"" } else { c":" }.as_ptr(), sample.as_ptr().cast::<c_char>(), dirs,
        );
    }
    line
}

unsafe extern "C" fn sample(arg: Ptr) -> Ptr {
    let seconds = arg.addr() as u32;
    let mut previous = [0u8; 1024];
    let mut round = 0u32;
    loop {
        unsafe { sleep(seconds) };
        round = round.wrapping_add(1);
        let line = snapshot();
        let suffix = if line == previous {
            c" (same as last time)"
        } else {
            c""
        };
        unsafe {
            dm_log(
                c"[dm] descriptors round %u (every %d s) %s%s".as_ptr(),
                round,
                seconds as i32,
                line.as_ptr().cast::<c_char>(),
                suffix.as_ptr(),
            );
        }
        previous = line;
    }
}

// Called once at entry to the Mac host, before guest initialization.
// A failed worker creation is nonfatal, as in the pinned host.
#[unsafe(no_mangle)]
extern "C" fn feo_fdstat_init() {
    unsafe {
        let value = getenv(c"DM_FD_LOG".as_ptr());
        if value.is_null() {
            return;
        }
        let every = atoi(value);
        if every > 0 {
            let mut worker = ptr::null_mut();
            if pthread_create(
                &mut worker,
                ptr::null(),
                sample,
                ptr::without_provenance_mut(every as usize),
            ) == 0
            {
                pthread_detach(worker);
            }
        }
    }
}
