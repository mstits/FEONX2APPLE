//! Standalone to ensure all environment mutations finish before worker threads.
#[path = "../msl_mount.rs"]
mod msl_mount;
#[path = "../romfs.rs"]
mod romfs;
use std::{
    env,
    ffi::{CStr, c_char, c_void},
    fs,
    path::PathBuf,
    ptr::null_mut,
    thread,
};

#[repr(C)]
#[derive(Default)]
struct Map {
    data: *const u8,
    size: usize,
    base: *mut c_void,
    span: usize,
}
type Footer = [u8; 64];
type Read = unsafe extern "C" fn(*const c_char, *mut *mut c_void, *mut usize) -> i32;
type MapFn = unsafe extern "C" fn(*const c_char, *mut Map) -> i32;
unsafe extern "C" {
    fn dm_msl_trailer_info(f: *mut Footer) -> i32;
    fn dm_msl_trailer_has(name: *const c_char) -> i32;
    fn dm_msl_trailer_read(name: *const c_char, out: *mut *mut c_void, size: *mut usize) -> i32;
    fn dm_msl_trailer_map(name: *const c_char, map: *mut Map) -> i32;
    fn dm_msl_trailer_teardown();
    fn ref_info(f: *mut Footer) -> i32;
    fn ref_has(name: *const c_char) -> i32;
    fn ref_read(name: *const c_char, out: *mut *mut c_void, size: *mut usize) -> i32;
    fn ref_map(name: *const c_char, map: *mut Map) -> i32;
    fn ref_teardown();
    fn free(p: *mut c_void);
    fn munmap(p: *mut c_void, size: usize) -> i32;
    fn getpagesize() -> i32;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
}

fn folder(row: &mut Vec<u8>, pool: &mut Vec<u8>, name: &[u8], start: usize, n: usize, kind: u8) {
    row.extend(start.to_le_bytes());
    row.extend(n.to_le_bytes());
    row.extend((pool.len() as u32).to_le_bytes());
    row.extend((name.len() as u16).to_le_bytes());
    row.extend([kind, 0]);
    pool.extend(name);
}
fn image(i: usize, big: &[u8]) -> Vec<u8> {
    // Root has an empty file, a large cross-page payload, two program
    // directories and a shared fallback. Each program has its own inputs.
    let mut index = vec![];
    let mut pool = vec![];
    let mut shader = vec![0; 32];
    folder(&mut index, &mut pool, b"", 1, 5, 0);
    folder(&mut index, &mut pool, b"empty", 32, 0, 1);
    folder(&mut index, &mut pool, b"lib", 32, big.len(), 1);
    shader.extend(big);
    folder(&mut index, &mut pool, b"p0", 6, 1, 0);
    folder(&mut index, &mut pool, b"p1", 7, 1, 0);
    for value in [b"shared".as_slice(), b"prog0", b"prog1"] {
        folder(
            &mut index,
            &mut pool,
            b"table",
            shader.len(),
            value.len(),
            1,
        );
        shader.extend(value);
    }
    index.extend(pool);
    let off = shader.len();
    shader[..8].copy_from_slice(b"DMROMFS1");
    shader[8..16].copy_from_slice(&off.to_le_bytes());
    shader[16..24].copy_from_slice(&index.len().to_le_bytes());
    shader[24..32].copy_from_slice(&8u64.to_le_bytes());
    shader.extend(index);
    let mut out = b"DMROMFS1".to_vec();
    for v in [32u64, 24, 1, 1, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    out.resize(16384, 0);
    out.extend(&shader);
    out.resize(out.len().next_multiple_of(8), 0);
    out.extend(b"DMMSLTR1");
    out.extend(1u32.to_le_bytes());
    out.extend([1 + (i % 3) as u8, (i % 2) as u8, 6, 0]);
    out.extend(56u64.to_le_bytes());
    out.extend(16384u64.to_le_bytes());
    out.extend(shader.len().to_le_bytes());
    out.extend(b"b-test");
    out.extend([0; 18]);
    out
}

fn read(call: Read, key: &CStr) -> Option<Vec<u8>> {
    let mut bytes = std::ptr::dangling_mut();
    let mut len = usize::MAX;
    // SAFETY: both implementations return len+1 initialized bytes, owned by
    // the caller, or a null pointer and zero length on a failed lookup.
    unsafe {
        if call(key.as_ptr(), &mut bytes, &mut len) == 0 {
            assert!(bytes.is_null() && len == 0);
            return None;
        }
        assert!(!bytes.is_null());
        assert_eq!(*bytes.cast::<u8>().add(len), 0);
        let out = std::slice::from_raw_parts(bytes.cast(), len).to_vec();
        free(bytes);
        Some(out)
    }
}
fn map(call: MapFn, key: &CStr, expected: Option<&[u8]>) {
    let mut out = Map {
        size: usize::MAX,
        span: usize::MAX,
        ..Map::default()
    };
    // SAFETY: the immutable fixture outlives each region and we unmap once.
    unsafe {
        let rc = call(key.as_ptr(), &mut out);
        if let Some(bytes) = expected.filter(|x| !x.is_empty()) {
            assert_eq!(rc, 1);
            assert_eq!(out.size, bytes.len());
            assert_eq!(out.base.addr() % getpagesize() as usize, 0);
            assert_eq!(out.data.addr() + out.size, out.base.addr() + out.span);
            assert_eq!(std::slice::from_raw_parts(out.data, out.size), bytes);
            assert_eq!(munmap(out.base, out.span), 0);
        } else {
            assert_eq!(rc, 0);
            assert!(out.base.is_null() && out.data.is_null() && out.size == 0 && out.span == 0);
        }
    }
}
fn compare(name: &CStr, expected: Option<&[u8]>) {
    unsafe {
        assert_eq!(
            dm_msl_trailer_has(name.as_ptr()),
            i32::from(expected.is_some())
        );
        assert_eq!(ref_has(name.as_ptr()), dm_msl_trailer_has(name.as_ptr()));
    }
    for call in [ref_read as Read, dm_msl_trailer_read] {
        assert_eq!(read(call, name).as_deref(), expected);
    }
    for call in [ref_map as MapFn, dm_msl_trailer_map] {
        map(call, name, expected);
    }
}
fn check_info(expected: Option<&[u8]>) {
    let mut a = [0xff; 64];
    let mut b = [0xfe; 64];
    unsafe {
        assert_eq!(dm_msl_trailer_info(&mut a), i32::from(expected.is_some()));
        assert_eq!(ref_info(&mut b), i32::from(expected.is_some()));
        assert_eq!(
            dm_msl_trailer_info(null_mut()),
            i32::from(expected.is_some())
        );
    }
    assert_eq!(a, b);
    assert_eq!(a, expected.unwrap_or(&[0; 64]));
}
fn fds() -> usize {
    // F_GETFD checks only this test process's descriptor allocation.
    (0..256).filter(|&fd| unsafe { fcntl(fd, 1) } >= 0).count()
}
fn reset() {
    unsafe {
        dm_msl_trailer_teardown();
        ref_teardown();
    }
}
fn main() -> std::io::Result<()> {
    let root = PathBuf::from(env::args_os().nth(1).unwrap());
    let path = root.join("mount.img");
    let bad_path = root.join("bad.img");
    let baseline = fds();
    // SAFETY: all environment changes happen while this process is single-threaded.
    unsafe {
        env::remove_var("DM_ROMFS");
        env::remove_var("DM_PROGRAM");
    }
    check_info(None);
    for i in 0..200usize {
        let big: Vec<_> = (0..45_678 + i).map(|k| (k * 31 + i) as u8).collect();
        let bytes = image(i, &big);
        fs::write(&path, &bytes)?;
        unsafe {
            env::set_var("DM_ROMFS", &path);
            env::remove_var("DM_PROGRAM");
        }
        let end = bytes.len() - 64;
        check_info(Some(&bytes[end..]));
        assert_eq!(fds(), baseline + 2);
        compare(c"empty", Some(b""));
        compare(c"lib", Some(&big));
        compare(c"//p0///table/", Some(b"prog0"));
        compare(
            c"table",
            Some(if i % 2 == 1 { b"prog0" } else { b"shared" }),
        );
        for (tag, want) in [
            ("0", &b"prog0"[..]),
            ("1", b"prog1"),
            ("2", b"shared"),
            ("1/a", b"shared"),
        ] {
            unsafe {
                env::set_var("DM_PROGRAM", tag);
            }
            compare(c"table", Some(if i % 2 == 1 { want } else { b"shared" }));
        }
        for invalid in [
            c"",
            c"/",
            c".",
            c"p0",
            c"p1/../table",
            c"p0/./table",
            c"LIB",
            c"lib/a",
        ] {
            compare(invalid, None);
        }
        assert_eq!(fds(), baseline + 2);
        let mut bad = bytes.clone();
        let entry = 16384 + usize::from_le_bytes(bytes[16392..16400].try_into().unwrap());
        match i % 16 {
            0 => bad.truncate(56),
            1 => bad[0] ^= 1,
            2 => bad[end] ^= 1,
            3 => bad[end + 12] = 0,
            4 => bad[end + 14] = 25,
            5 => bad[end + 24] ^= 1,
            6 => bad[end + 32] ^= 8,
            7 => bad[end + 63] = 1,
            8 => bad[16384] ^= 1,
            9 => bad[16392..16400].fill(0xff),
            10 => bad[entry] = 0,
            11 => bad[entry + 24 + 16..entry + 24 + 20].fill(0xff),
            12 => bad[entry + 48 + 8..entry + 48 + 16].fill(0xff),
            13 => bad[entry + 48 + 22] = 2,
            14 => bad[entry + 48 + 23] = 2,
            _ => bad[entry + 8 * 24] = b'/',
        }
        fs::write(&bad_path, &bad)?;
        unsafe {
            env::set_var("DM_ROMFS", &bad_path);
        }
        check_info(None);
        compare(c"lib", None);
        assert_eq!(fds(), baseline);
        reset();
    }
    let big = vec![0x72; 95_071];
    fs::write(&path, image(1, &big))?;
    unsafe {
        env::set_var("DM_ROMFS", &path);
    }
    // Force overlap among fresh mounts, reads, mapping and teardown. The
    // descriptor may close immediately after mmap, before checking its bytes.
    thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for _ in 0..200 {
                    assert_eq!(read(dm_msl_trailer_read, c"lib").unwrap(), big);
                    map(dm_msl_trailer_map, c"lib", Some(&big));
                }
            });
        }
        s.spawn(|| {
            for _ in 0..200 {
                unsafe {
                    dm_msl_trailer_teardown();
                }
                thread::yield_now();
            }
        });
    });
    reset();
    assert_eq!(fds(), baseline);
    println!(
        "Metal mount: 200 valid and 200 rejected images matched C, 800 concurrent reads and mappings plus 200 teardowns passed"
    );
    Ok(())
}
