//! Synthetic command records and chunks exercise both implementations of
//! nvn_capture.h without starting a host or capturing any real graphics data.
use std::{
    env,
    ffi::{CStr, CString, c_char, c_void},
    fs,
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::Path,
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    thread,
};

#[repr(C)]
struct Ops {
    addr: unsafe extern "C" fn(*mut c_void, *mut u64, u64, i32) -> i32,
    obj: unsafe extern "C" fn(*mut c_void, i32, *mut u64, *mut u8, u32) -> i32,
}
#[repr(C)]
#[derive(Default)]
struct Queue {
    first: AtomicU64,
    flags: AtomicU32,
}
#[repr(C)]
#[derive(Default)]
struct Writer {
    stream: *mut c_void,
    raw: u64,
    stored: u64,
    error: i32,
}
#[repr(C)]
#[derive(Default)]
struct Reader {
    bytes: *mut u8,
    len: usize,
    pos: usize,
}
#[repr(C)]
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
struct Chunk {
    tag: u32,
    codec: u32,
    raw: usize,
    stored: usize,
    submit: u32,
    pad: u32,
}
#[repr(C)]
#[derive(Default)]
struct Buffer {
    data: *mut u8,
    len: usize,
    cap: usize,
}

macro_rules! api {
    ($module:ident,$prefix:literal) => {
        mod $module {
            use super::*;
            unsafe extern "C" {
                #[link_name=concat!($prefix,"layout")]
                pub fn layout() -> *const c_char;
                #[link_name=concat!($prefix,"layout_matches")]
                pub fn matches(s: *const c_char, len: usize) -> i32;
                #[link_name=concat!($prefix,"record_unsupported")]
                pub fn unsupported(op: u32) -> *const c_char;
                #[link_name=concat!($prefix,"queue_note")]
                pub fn note(q: *const Queue, serial: u64, waits: i32);
                #[link_name=concat!($prefix,"queue_unsupported")]
                pub fn queue(q: *const Queue) -> *const c_char;
                #[link_name=concat!($prefix,"tex_fields")]
                pub fn tex(payload: *mut u8, ops: &Ops, ctx: *mut c_void) -> i32;
                #[link_name=concat!($prefix,"rec_fields")]
                pub fn record(
                    op: u32,
                    payload: *mut u8,
                    size: u32,
                    ops: &Ops,
                    ctx: *mut c_void,
                ) -> i32;
                #[link_name=concat!($prefix,"open")]
                pub fn open(w: &mut Writer, path: *const c_char) -> i32;
                #[link_name=concat!($prefix,"put")]
                pub fn put(
                    w: &mut Writer,
                    tag: u32,
                    submit: u32,
                    bytes: *const u8,
                    n: usize,
                    compress: i32,
                );
                #[link_name=concat!($prefix,"close")]
                pub fn close(w: &mut Writer) -> i32;
                #[link_name=concat!($prefix,"load")]
                pub fn load(r: &mut Reader, path: *const c_char) -> i32;
                #[link_name=concat!($prefix,"next")]
                pub fn next(r: &mut Reader, c: &mut Chunk, out: &mut *mut u8) -> i32;
                #[link_name=concat!($prefix,"unload")]
                pub fn unload(r: &mut Reader);
                #[link_name=concat!($prefix,"buf_put")]
                pub fn append(b: &mut Buffer, p: *const u8, n: usize);
            }
        }
    };
}
api!(oracle, "ref_");
api!(native, "cap_");
unsafe extern "C" {
    fn free(p: *mut u8);
}

#[derive(Default)]
struct Log {
    base: usize,
    fail_at: usize,
    calls: Vec<(usize, i32, u64, u64)>,
}
// SAFETY: the test provides a stack-local log and aligned, writable payloads.
// Mutate each visited field to verify both relocation and callback order.
unsafe extern "C" fn addr(ctx: *mut c_void, p: *mut u64, n: u64, write: i32) -> i32 {
    unsafe {
        let log = &mut *ctx.cast::<Log>();
        log.calls.push((p.addr() - log.base, write, n, *p));
        *p = (*p).wrapping_add(n ^ 0xa700_0000_0000_0000);
        i32::from(log.calls.len() != log.fail_at)
    }
}
unsafe extern "C" fn obj(ctx: *mut c_void, kind: i32, p: *mut u64, base: *mut u8, len: u32) -> i32 {
    unsafe {
        let log = &mut *ctx.cast::<Log>();
        assert_eq!(base.addr(), if len == 0 { 0 } else { log.base });
        log.calls
            .push((p.addr() - log.base, -kind, u64::from(len), *p));
        *p ^= (kind as u64) << 56;
        i32::from(log.calls.len() != log.fail_at)
    }
}
const OPS: Ops = Ops { addr, obj };

fn text(p: *const c_char) -> Option<&'static CStr> {
    // Both APIs return process-lifetime diagnostic strings.
    if p.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(p) })
    }
}
fn commands() {
    unsafe {
        let layout = text(oracle::layout()).unwrap();
        assert_eq!(Some(layout), text(native::layout()));
        for n in 0..=layout.to_bytes().len() {
            assert_eq!(
                native::matches(layout.as_ptr(), n),
                oracle::matches(layout.as_ptr(), n)
            );
        }
    }
    for op in 0..=67 {
        assert_eq!(unsafe { text(native::unsupported(op)) }, unsafe {
            text(oracle::unsupported(op))
        });
        for i in 0..200usize {
            let mut input = [0u64; 40];
            for (k, v) in input.iter_mut().enumerate() {
                *v = (i * 73 + k * 17) as u64;
            }
            let size = match i % 4 {
                0 => i as u32,
                1 => (i % 39 * 8) as u32,
                _ => 328,
            };
            match op {
                8 => input[0] = (i % 11) as u64,
                18 => input[0] = ((i % 20) as u64) << 32,
                21 | 22 | 35 => input[1] = (i % 40) as u64 | (((i % 3) as u64) << 32),
                41 => input[0] = (i % 4) as u64,
                55 => {
                    input[0] = if i % 7 == 0 { 16 } else { 0x11000 };
                    input[3] = [0, 16, (-20i64) as u64, i64::MIN as u64, 8][i % 5];
                    input[4] = (i % 17) as u64;
                    input[5] = (i as i32 % 5 - 1) as u64;
                }
                _ => {}
            }
            let run = |reference: bool| {
                let mut bytes = input;
                let mut log = Log {
                    base: bytes.as_ptr().addr(),
                    fail_at: i % 5,
                    ..Default::default()
                };
                let ctx = std::ptr::from_mut(&mut log).cast();
                let call = if reference {
                    oracle::record
                } else {
                    native::record
                };
                let result = unsafe { call(op, bytes.as_mut_ptr().cast(), size, &OPS, ctx) };
                (result, bytes, log.calls)
            };
            assert_eq!(
                run(false),
                run(true),
                "command {op}, trial {i}, size {size}"
            );
        }
    }
    for i in 0..200usize {
        let run = |reference: bool| {
            let mut tex = [i as u64; 16];
            tex[6] = (i << 15) as u64;
            let mut log = Log {
                base: tex.as_ptr().addr(),
                fail_at: i % 3,
                ..Default::default()
            };
            let call = if reference { oracle::tex } else { native::tex };
            let result = unsafe {
                call(
                    tex.as_mut_ptr().cast(),
                    &OPS,
                    std::ptr::from_mut(&mut log).cast(),
                )
            };
            (result, tex, log.calls)
        };
        assert_eq!(run(true), run(false));
    }
}

fn queues() {
    for i in 0..200u64 {
        let a = Queue::default();
        let b = Queue::default();
        for (serial, waits) in [(i, 0), (i, 0), (i + i % 2, 0), (i + 1, (i % 3) as i32)] {
            unsafe {
                native::note(&a, serial, waits);
                oracle::note(&b, serial, waits);
                assert_eq!(text(native::queue(&a)), text(oracle::queue(&b)));
            }
            assert_eq!(a.first.load(Relaxed), b.first.load(Relaxed));
            assert_eq!(a.flags.load(Relaxed), b.flags.load(Relaxed));
        }
    }
    let q = Queue::default();
    thread::scope(|scope| {
        for k in 1..=8 {
            let q = &q;
            scope.spawn(move || {
                for _ in 0..200 {
                    unsafe {
                        native::note(q, k, i32::from(k == 1));
                    }
                }
            });
        }
    });
    assert!((1..=8).contains(&q.first.load(Relaxed)));
    assert_eq!(q.flags.load(Relaxed), 3);
}

fn payload(i: usize) -> Vec<u8> {
    let n = match i {
        0 => 0,
        1 => 255,
        2 => 256,
        _ => i * 61 + 19,
    };
    (0..n)
        .map(|k| {
            if i.is_multiple_of(2) {
                (k % 7) as u8
            } else {
                (k.wrapping_mul(k + 103) / 117) as u8
            }
        })
        .collect()
}

fn write(path: &CStr, reference: bool) {
    let mut w = Writer::default();
    let mut b = Buffer::default();
    let open = if reference {
        oracle::open
    } else {
        native::open
    };
    let put = if reference { oracle::put } else { native::put };
    let close = if reference {
        oracle::close
    } else {
        native::close
    };
    let append = if reference {
        oracle::append
    } else {
        native::append
    };
    unsafe {
        assert_eq!(open(&mut w, path.as_ptr()), 1);
        let mut raw = 0;
        for i in 0..200 {
            let data = payload(i);
            b.len = 0;
            for part in data.chunks(143) {
                append(&mut b, part.as_ptr(), part.len());
            }
            assert_eq!(b.len, data.len());
            put(
                &mut w,
                0x44415441,
                i as u32,
                b.data,
                b.len,
                i32::from(i % 3 != 0),
            );
            raw += data.len() as u64;
            assert_eq!(w.raw, raw);
            assert_eq!(w.error, 0);
        }
        free(b.data);
        assert_eq!(close(&mut w), 1);
        assert!(w.stream.is_null() && w.stored < w.raw);
        assert_eq!(close(&mut w), 0);
    }
}

fn verify(path: &CStr, reference: bool) {
    let load = if reference {
        oracle::load
    } else {
        native::load
    };
    let next = if reference {
        oracle::next
    } else {
        native::next
    };
    let unload = if reference {
        oracle::unload
    } else {
        native::unload
    };
    unsafe {
        let mut r = Reader::default();
        assert_eq!(load(&mut r, path.as_ptr()), 1);
        let mut chunk = Chunk::default();
        let mut bytes = null_mut();
        let mut codecs = 0;
        for i in 0..200 {
            let data = payload(i);
            assert_eq!(next(&mut r, &mut chunk, &mut bytes), 1);
            assert_eq!(chunk.submit, i as u32);
            assert_eq!(chunk.raw, data.len());
            assert_eq!(std::slice::from_raw_parts(bytes, chunk.raw), data);
            codecs |= 1u32 << chunk.codec;
            free(bytes);
        }
        assert_eq!(codecs, 3);
        assert_eq!(next(&mut r, &mut chunk, &mut bytes), 0);
        assert!(bytes.is_null() && r.len == r.pos);
        assert_eq!(next(&mut r, &mut chunk, &mut bytes), -1);
        unload(&mut r);
        assert!(r.bytes.is_null() && r.len == 0 && r.pos == 0);
    }
}

fn chunks(root: &Path) -> std::io::Result<()> {
    let a = root.join("a.cap");
    let b = root.join("b.cap");
    let name = |p: &Path| CString::new(p.as_os_str().as_bytes()).unwrap();
    write(&name(&a), false);
    write(&name(&b), true);
    let bytes = fs::read(&a)?;
    assert_eq!(bytes, fs::read(&b)?);
    verify(&name(&a), true);
    verify(&name(&b), false);

    // LZFSE returns the destination capacity on truncation. Verify that
    // complete streams with a dishonest output length cannot pass as valid.
    let mut cursor = 16;
    let mut compressed = 0;
    while cursor + 32 <= bytes.len() {
        let header = &bytes[cursor..cursor + 32];
        let codec = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let raw = usize::from_le_bytes(header[8..16].try_into().unwrap());
        let stored = usize::from_le_bytes(header[16..24].try_into().unwrap());
        let end = cursor + 32 + stored;
        if codec == 1 {
            let mut record = bytes[cursor..end].to_vec();
            for declared in [raw - 1, raw + 1, 1] {
                record[8..16].copy_from_slice(&declared.to_le_bytes());
                let mut r = Reader {
                    bytes: record.as_mut_ptr(),
                    len: record.len(),
                    pos: 0,
                };
                let mut out = null_mut();
                assert_eq!(
                    unsafe { native::next(&mut r, &mut Chunk::default(), &mut out) },
                    -1
                );
                assert!(out.is_null());
                compressed += 1;
            }
        }
        cursor = end;
    }
    assert!(compressed > 0);
    println!("NVN capture: rejected {compressed} corrupt LZFSE size declarations");

    // Synthetic malformed envelopes must never induce an out-of-range read.
    for i in 0..200 {
        let mut data = bytes[..128].to_vec();
        match i % 5 {
            0 => data.truncate(16 + i % 32),
            1 => data[24..32].fill(0xff),
            2 => data[32..40].fill(0xff),
            3 => data[20] = 2 + (i % 200) as u8,
            _ => data[24] = 1,
        }
        let mut r = Reader {
            bytes: data.as_mut_ptr(),
            len: data.len(),
            pos: 16,
        };
        let mut out = std::ptr::dangling_mut();
        assert_eq!(
            unsafe { native::next(&mut r, &mut Chunk::default(), &mut out) },
            -1
        );
        assert!(out.is_null());
    }
    // Reject symlink targets without truncating or rewriting the real file.
    let alias = root.join("link.cap");
    symlink(&a, &alias)?;
    unsafe {
        assert_eq!(
            native::open(&mut Writer::default(), name(&alias).as_ptr()),
            0
        );
        assert_eq!(
            native::load(&mut Reader::default(), name(&alias).as_ptr()),
            0
        );
        assert_eq!(native::load(&mut Reader::default(), null()), 0);
    }
    assert_eq!(bytes, fs::read(&a)?);
    Ok(())
}

fn main() -> std::io::Result<()> {
    commands();
    queues();
    chunks(Path::new(&env::args_os().nth(1).unwrap()))?;
    println!(
        "NVN capture: 13,600 command trials, 200 texture and queue series, 200 interoperable chunks and 200 corrupt records passed"
    );
    Ok(())
}
