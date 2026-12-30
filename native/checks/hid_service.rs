//! Compare direct service calls against hle_hid_sv.c, including the nested
//! applet resource session. The kernel callbacks here use private test memory.
#[path = "../hid_service.rs"]
mod hid_service;
#[allow(dead_code)]
#[path = "../service.rs"]
mod service;

use service::{Answer, ReadOnlyShmem, Request, TransferMapping};
use std::{
    cell::{Cell, RefCell, UnsafeCell},
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

unsafe extern "C" {
    fn hid_reference() -> Answer;
    fn hid_native() -> Option<Answer>;
}

const SIZE: usize = 0x4000;
const SENTINEL: u8 = 0xa5;

#[derive(Debug, PartialEq, Eq, Default)]
struct Effects {
    mapped: Option<(u32, u64, u32)>,
    prepared: bool,
    unmapped: bool,
    shared: bool,
}

thread_local! {
    static EFFECTS: RefCell<Effects> = RefCell::default();
    static RESOURCE: Cell<Option<Answer>> = const { Cell::new(None) };
    static AVAILABLE: Cell<bool> = const { Cell::new(true) };
    // The sensor ring is between two canaries.
    static RING: UnsafeCell<[u8; SIZE + 2]> = const { UnsafeCell::new([SENTINEL; SIZE + 2]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sf_session(
    name: *const c_char,
    answer: Answer,
    ctx: *mut c_void,
    close: Option<unsafe extern "C" fn(*mut c_void)>,
) -> u32 {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"hid:ar");
    assert!(ctx.is_null() && close.is_none());
    RESOURCE.set(Some(answer));
    0xd0001
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hle_new_readonly_shmem(memory: *const ReadOnlyShmem) -> u32 {
    let m = unsafe { &*memory };
    assert_eq!(m.size, 0x40000);
    let data = unsafe { slice::from_raw_parts(m.bytes, m.size) };
    assert!(data.iter().all(|&b| b == 0));
    EFFECTS.with_borrow_mut(|e| e.shared = true);
    if AVAILABLE.get() { 0x2001 } else { 0 }
}

fn ring() -> *mut u8 {
    RING.with(|r| r.get().cast::<u8>().wrapping_add(1))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hle_map_transfer_memory(
    m: *mut TransferMapping,
    handle: u32,
    size: u64,
    perm: u32,
) -> i32 {
    EFFECTS.with_borrow_mut(|e| e.mapped = Some((handle, size, perm)));
    if handle != 0x2004 || size != SIZE as u64 || perm != 1 {
        return 0;
    }
    unsafe {
        (*m).address = ring() as usize;
        (*m).size = SIZE;
    }
    std::thread::yield_now();
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hle_unmap_transfer_memory(m: *mut TransferMapping) {
    EFFECTS.with_borrow_mut(|e| e.unmapped = true);
    unsafe { m.write(TransferMapping::EMPTY) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_write_prepare(address: *mut c_void, len: usize) {
    assert_eq!(address, ring().cast());
    assert_eq!(len, SIZE);
    assert_eq!(unsafe { *ring() }, SENTINEL);
    EFFECTS.with_borrow_mut(|e| e.prepared = true);
}

#[derive(Debug, PartialEq, Eq)]
struct Reply {
    result: u32,
    copy: u32,
    moved: u32,
    effects: Effects,
}

fn call(answer: Answer, cmd: u32, index: usize, variant: usize) -> Reply {
    let mut r: Request = unsafe { std::mem::zeroed() };
    let mut input = [index as u8; 24];
    let bytes = &mut input[index % 8..];
    let id = (index as u64 >> 3) % 2 * 0x80;
    let id_offset = if matches!(cmd, 0xc28 | 0xc29) { 8 } else { 0 };
    bytes[id_offset..id_offset + 8].copy_from_slice(&id.to_ne_bytes());
    r.cmd = cmd;
    r.in_len = 16;
    r.copy[0] = 0x2004;
    if cmd == 0xc26 {
        r.ncopy = 1;
        bytes[8..16].copy_from_slice(&SIZE.to_ne_bytes());
    }
    match variant {
        1 => r.na = 1,
        2 => r.nb = 1,
        3 => r.nx = 1,
        4 => r.nmove = 1,
        5 => r.ncopy ^= 1,
        6 => r.ncopy = 4,
        7 => r.in_len = index % 16,
        8 => bytes[id_offset + 7] = 1,
        9 => bytes[15] = 1,
        10 => r.copy[0] = 0x2002,
        11 => bytes[..8].fill(0xff),
        12 => bytes[8..16].fill(0),
        _ => {}
    }
    r.input = bytes.as_ptr();
    r.out_copy = 123;
    r.out_move = 456;
    AVAILABLE.set(variant != 13);
    RING.with(|ring| unsafe { (*ring.get()).fill(SENTINEL) });
    let result = unsafe { answer(&mut r) };
    let effects = EFFECTS.take();
    RING.with(|ring| {
        let buf = unsafe { &*ring.get() };
        assert_eq!((buf[0], buf[SIZE + 1]), (SENTINEL, SENTINEL));
        let expected = if effects.prepared { 0 } else { SENTINEL };
        assert!(buf[1..=SIZE].iter().all(|&b| b == expected));
    });
    assert_eq!(r.out_len, 0);
    assert_eq!(r.out, [0; 0xc0]);
    Reply {
        result,
        copy: r.out_copy,
        moved: r.out_move,
        effects,
    }
}

fn resource(server: Answer) -> Answer {
    RESOURCE.set(None);
    let reply = call(server, 0, 0, 0);
    assert_eq!((reply.result, reply.moved), (0, 0xd0001));
    RESOURCE.take().unwrap()
}

fn main() {
    let reference = unsafe { hid_reference() };
    let native = unsafe { hid_native().expect("hid service registration") };
    let original_ar = resource(reference);
    let native_ar = resource(native);
    for answer in [native, native_ar] {
        assert_eq!(unsafe { answer(ptr::null_mut()) }, 0x1ce0a);
    }
    let mut empty: Request = unsafe { std::mem::zeroed() };
    empty.in_len = 8;
    assert_eq!(unsafe { native(&mut empty) }, 0x1ce0a);
    for i in 0..256 {
        let variant = i / 16;
        for cmd in [0, 0xc26, 0xc27, 0xc28, 0xc29] {
            assert_eq!(
                call(reference, cmd, i, variant),
                call(native, cmd, i, variant),
                "HID {cmd:#x}, case {i}"
            );
        }
        assert_eq!(
            call(original_ar, 0, i, variant),
            call(native_ar, 0, i, variant)
        );
    }
    for (a, b) in [(reference, native), (original_ar, native_ar)] {
        assert_eq!(call(a, 99, 0, 0), call(b, 99, 0, 0));
    }
    // Different threads supply distinct rings. The mock yields in the middle
    // of each mapping, so an unsynchronized read can observe another ring.
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for i in 0..128 {
                    assert!(call(native, 0xc26, i, 0).effects.prepared);
                    assert!(call(native, 0xc27, i, 0).effects.unmapped);
                }
            });
        }
    });
    println!("HID service: 256 synthetic request sets and 512 concurrent map/unmap cycles passed");
}
