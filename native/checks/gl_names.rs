//! Drive the exact GL object handlers in the reference and staged fixtures.
//! Compare observations by name and reference count, never by process address.
#[path = "../gl_buffer.rs"]
mod gl_buffer;
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
};

#[repr(C)]
struct Buffer {
    // The fixture only needs the final two non-ARC fields.
    prefix: [u64; 6],
    mapped: *mut u8,
    refs: u32,
}
#[repr(C)]
struct Slot {
    name: u32,
    object: *mut Buffer,
}
#[repr(C)]
struct Binding {
    slot: Slot,
    rest: [u64; 2],
}
#[repr(C)]
struct Array {
    attributes: [[u8; 12]; 16],
    bindings: [Binding; 16],
    element: Slot,
    bound: u8,
}
unsafe extern "C" {
    fn name_new(tab: *mut *mut *mut u8, n: *mut u32, cap: *mut u32, size: usize) -> u32;
    fn name_at(
        tab: *mut *mut *mut u8,
        n: *mut u32,
        cap: *mut u32,
        index: u32,
        size: usize,
    ) -> *mut u8;
    fn free(p: *mut c_void);
    fn h_glGenBuffers(n: i32, names: *mut u32);
    fn h_glCreateBuffers(n: i32, names: *mut u32);
    fn h_glDeleteBuffers(n: i32, names: *const u32);
    fn h_glBindBuffer(target: u32, name: u32);
    fn h_glBindBufferRange(target: u32, index: u32, name: u32, offset: isize, len: isize);
    fn h_glBindBufferBase(target: u32, index: u32, name: u32);
    fn h_glIsBuffer(name: u32) -> u32;
    fn h_glGetBufferParameteriv(target: u32, param: u32, out: *mut i32);
    fn h_glGetBufferPointerv(target: u32, param: u32, out: *mut *mut u8);
    fn h_glGenVertexArrays(n: i32, names: *mut u32);
    fn h_glBindVertexArray(name: u32);
    fn h_glIsVertexArray(name: u32) -> u32;
    fn h_glDeleteVertexArrays(n: i32, names: *const u32);
    fn h_glEnableVertexAttribArray(index: u32);
    fn h_glDisableVertexAttribArray(index: u32);
    fn h_glEnableVertexArrayAttrib(name: u32, index: u32);
    fn buf_of(name: u32) -> *mut Buffer;
    fn buf_bind_set(slot: *mut Slot, name: u32, obj: *mut Buffer);
    fn cur_vao() -> *mut Array;
    fn vao_release_buffers(array: *mut Array);
    fn current_array() -> u32;
    fn attach(unit: u32, name: u32);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gl_error_at(code: u32, caller: *const c_char) {
    let caller = unsafe { CStr::from_ptr(caller) };
    println!("error {code} {caller:?}");
}

fn table_trial(round: u32) {
    let mut table: *mut *mut u8 = ptr::null_mut();
    let (mut n, mut capacity) = (0, 0);
    let size = 1 + round as usize % 139;
    unsafe {
        let high = [1, 2, 255, 256, 257, 511, 512, 1023, 1024][round as usize % 9];
        let first = name_at(&mut table, &mut n, &mut capacity, high, size);
        assert!(!first.is_null());
        assert_eq!(first.add(size - 1).read(), 0);
        first.add(size - 1).write(0x76);
        assert_eq!(
            first,
            name_at(&mut table, &mut n, &mut capacity, high, size)
        );
        assert_eq!(first.add(size - 1).read(), 0x76);
        let initial = capacity;
        let mut ids = [0; 48];
        for (j, id) in ids.iter_mut().enumerate() {
            *id = name_new(&mut table, &mut n, &mut capacity, size);
            let p = table.add(*id as usize).read();
            assert_eq!(p.read(), 0);
            p.write(j as u8);
        }
        for &id in ids.iter().skip((round % 3) as usize).step_by(3) {
            free(table.add(id as usize).replace(ptr::null_mut()).cast());
        }
        for id in &mut ids {
            *id = name_new(&mut table, &mut n, &mut capacity, size);
        }
        let k = 256 + round * 3;
        let late = name_at(&mut table, &mut n, &mut capacity, k, size);
        assert!(!late.is_null());
        println!("table {initial} {capacity} {n} {ids:?}");
        for id in 1..n {
            free(table.add(id as usize).read().cast());
        }
        free(table.cast());
    }
}

const ARRAY: u32 = 0x8892;
const ELEMENT: u32 = 0x8893;
const UNIFORM: u32 = 0x8a11;
const TARGETS: [u32; 6] = [ARRAY, ELEMENT, UNIFORM, 0x8c2a, 0x88eb, 0x88ec];
fn lifecycle(round: u32) {
    let mut ids = vec![
        0;
        if round.is_multiple_of(127) {
            535
        } else {
            3 + (round % 17) as usize
        }
    ];
    let mut arrays = vec![
        0;
        if round.is_multiple_of(129) {
            271
        } else {
            3 + (round % 11) as usize
        }
    ];
    unsafe {
        h_glCreateBuffers(-1, ptr::null_mut());
        h_glGenBuffers(-1, ptr::null_mut());
        h_glGenVertexArrays(0, ptr::null_mut());
        h_glGenBuffers(ids.len() as i32, ids.as_mut_ptr());
        h_glGenVertexArrays(arrays.len() as i32, arrays.as_mut_ptr());
        let a = arrays[0];
        let b = *arrays.last().unwrap();
        let id = ids[round as usize % ids.len()];
        assert_eq!(h_glIsBuffer(id), 0);
        assert_eq!(h_glIsVertexArray(a), 0);
        h_glBindVertexArray(a);
        assert_eq!(h_glIsVertexArray(a), 1);
        let saved = cur_vao();
        h_glBindBuffer(ELEMENT, id);
        assert_eq!(h_glIsBuffer(id), 1);
        let old = buf_of(id);
        let slot = (round % 16) as usize;
        buf_bind_set(&raw mut (*saved).bindings[slot].slot, id, old);
        let index = round % 19;
        h_glEnableVertexAttribArray(index);
        h_glEnableVertexArrayAttrib(b, (round + 3) % 18);
        h_glBindVertexArray(b);
        let active = cur_vao();
        for target in TARGETS {
            h_glBindBuffer(target, id);
            h_glBindBuffer(target, id);
        }
        buf_bind_set(&raw mut (*active).bindings[slot].slot, id, old);
        h_glBindBufferRange(UNIFORM, round % 72, id, (round % 8) as isize, 41);
        h_glBindBufferBase(UNIFORM, 71, id);
        h_glBindBufferRange(UNIFORM, 72, id, 0, 3);
        h_glBindBufferRange(UNIFORM, 2, id, -1, 1);
        h_glBindBufferRange(UNIFORM, 3, id, 1, -2);
        h_glBindBufferRange(0, 1, id, 0, 0);
        attach(round % 96, id);
        let refs = (*old).refs;
        let mut value = -1;
        h_glGetBufferParameteriv(ARRAY, 0x8765, &mut value);
        assert_eq!(value, 0x88e4);
        let mut ptr = ptr::dangling_mut::<u8>();
        h_glGetBufferPointerv(ELEMENT, 0x88bd, &mut ptr);
        assert!(ptr.is_null());
        h_glDeleteBuffers(4, [0, id, id, u32::MAX].as_ptr());
        assert_eq!(h_glIsBuffer(id), 0);
        assert!(buf_of(id).is_null());
        assert!((*active).element.object.is_null());
        assert!((*active).bindings[slot].slot.object.is_null());
        assert_eq!((*saved).element.object, old);
        assert_eq!((*old).refs, 2);
        h_glGetBufferPointerv(ELEMENT, 0x88bd, &mut ptr);
        let mut reuse = 0;
        h_glCreateBuffers(1, &mut reuse);
        assert_eq!(reuse, id);
        assert_ne!(buf_of(reuse), old);
        assert_eq!(h_glIsBuffer(reuse), 1);
        h_glBindVertexArray(a);
        assert_eq!((*cur_vao()).element.object, old);
        h_glDisableVertexAttribArray(index);
        h_glBindVertexArray(u32::MAX);
        let fallback = cur_vao();
        h_glEnableVertexArrayAttrib(0, round % 16);
        h_glEnableVertexArrayAttrib(u32::MAX, round % 16);
        assert_eq!((*fallback).attributes[slot][0], 1);
        h_glDisableVertexAttribArray(round % 16);
        h_glBindVertexArray(a);
        println!(
            "objects {round} {a} {b} {id} {refs} {:?} {:?}",
            (*saved).attributes[slot],
            (*active).attributes[((round + 3) % 16) as usize]
        );
        h_glDeleteVertexArrays(arrays.len() as i32, arrays.as_ptr());
        assert_eq!(current_array(), 0);
        assert_eq!(cur_vao(), fallback);
        h_glDeleteVertexArrays(3, [a, 0, u32::MAX].as_ptr());
        assert_eq!(h_glIsVertexArray(b), 0);
        h_glDeleteBuffers(ids.len() as i32, ids.as_ptr());
        vao_release_buffers(fallback);
    }
}

#[unsafe(no_mangle)]
extern "C" fn gl_names_trials() {
    for round in 0..512 {
        table_trial(round);
        lifecycle(round);
    }
}
