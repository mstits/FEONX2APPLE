//! Synthetic fstat modes and F_GETPATH replies for both implementations.
use core::ffi::c_char;
use std::sync::atomic::{AtomicU32, Ordering};

static ROUND: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn fixture_sleep(seconds: u32) -> u32 {
    assert_eq!(seconds, 7);
    if ROUND.fetch_add(1, Ordering::Relaxed) == 512 {
        std::process::exit(0);
    }
    0
}

fn seed() -> u32 {
    // Two samples at a time to check the repeated-line suffix.
    (ROUND.load(Ordering::Relaxed) - 1) / 2
}

#[unsafe(no_mangle)]
extern "C" fn fixture_getdtablesize() -> i32 {
    match seed() {
        0 => 0,
        1 => -1,
        255 => 9500,
        n => 8 + (n * 89 % 223) as i32,
    }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_limit() -> u64 {
    if seed() == 255 {
        u64::MAX
    } else {
        256 + u64::from(seed())
    }
}

fn choice(fd: i32) -> u32 {
    assert!((0..8192).contains(&fd));
    let x = seed().wrapping_mul(48271) ^ (fd as u32).wrapping_mul(0x9e37_79b9);
    (x ^ (x >> 16)) % 35
}

#[unsafe(no_mangle)]
extern "C" fn fixture_mode(fd: i32) -> i32 {
    match choice(fd) {
        0..=3 => -1,
        4 => 0o140777,
        5 => 0o010600,
        6 => 0o020640,
        7 => 0o060660,
        8 => 0,
        9 | 10 | 19 | 25 => 0o040700,
        _ => 0o100444,
    }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_path(fd: i32) -> *const c_char {
    match choice(fd) {
        0..=7 => unreachable!("queried path of a closed descriptor, socket, pipe or device"),
        8 | 9 | 11 => return core::ptr::null(),
        10 | 12 => c"",
        13 => c"/apps/RomFS.img",
        14 => c"/cache/romfs/a.log",
        15 => c"/tmp/save001/json",
        16 => c"/save/my.log",
        17 => c"report.jsonl",
        18 => c"/tmp/p.log",
        19 => c"/app/boot.txt",
        20 => c"X.tsv.gz",
        21 => c"/a/Caches/b",
        22 => c"/cache/d",
        23 => c"shader.metallib",
        24 => c"/tmp/q",
        25 => c"/private/var/folders/a",
        26 => c"/var/lib/other.txt",
        27 => c"/app/ROMFS.img",
        28 => c"/misc/name\xff",
        29 => c"/a/b/",
        30 => c"local",
        31 => c"/a/no_percent_%d",
        32 => c"/a/here/1234567890123456789012345678901234567890123456789012345678901234567890",
        33 => c"/a/caches/a",
        _ => c"/a/more/resource.bin",
    }
    .as_ptr()
}

unsafe extern "C" {
    #[cfg(feo_fdstat)]
    fn feo_fdstat_init();
    fn run_fixture(expected: i32);
}
fn main() {
    #[cfg(feo_fdstat)]
    unsafe {
        feo_fdstat_init()
    };
    let expected = std::env::args().nth(1).unwrap().parse().unwrap();
    unsafe { run_fixture(expected) };
}
