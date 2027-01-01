// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL object names, reference ownership and buffer entry validation. Tables
//! live in the active share group (buffers) or the current context (VAOs).
//! The bridge lends their addresses while the GL context lock is held.
use super::{
    Binding, Buffer, DATA, INVALID_ENUM, INVALID_OPERATION, INVALID_VALUE, MAP, OUT_OF_MEMORY,
    READ_BACK, STORAGE, SUB_DATA, Slots, feo_gl_buffer_access, feo_gl_buffer_parameter,
    feo_gl_buffer_range, feo_gl_buffer_slot, feo_gl_buffer_unmap, feo_gl_buffer_usage,
};
use std::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
};

unsafe extern "C" {
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn realloc(block: *mut c_void, size: usize) -> *mut c_void;
    fn free(block: *mut c_void);
}

// Keep Darwin allocation throughout. Context teardown frees the tables and
// some object classes directly. No Rust reference survives table growth.
#[repr(C)]
struct Table<T> {
    entries: *mut *mut *mut T,
    len: *mut u32,
    capacity: *mut u32,
}

impl<T> Table<T> {
    unsafe fn get(&self, name: u32) -> *mut T {
        unsafe {
            if name == 0 || name >= *self.len {
                return ptr::null_mut();
            }
            (*self.entries).add(name as usize).read()
        }
    }

    unsafe fn remove(&self, name: u32) -> *mut T {
        unsafe {
            if name == 0 || name >= *self.len {
                return ptr::null_mut();
            }
            (*self.entries).add(name as usize).replace(ptr::null_mut())
        }
    }

    // The table grows geometrically. Reject unrepresentable names before
    // allocating or touching the original table, including UINT_MAX + 1.
    unsafe fn grow(&self, name: u32) -> Result<(), u32> {
        unsafe {
            let old = *self.capacity;
            if name < old {
                return Ok(());
            }
            let new = name
                .checked_add(1)
                .and_then(u32::checked_next_power_of_two)
                .ok_or(OUT_OF_MEMORY)?
                .max(256);
            let bytes = new as usize * size_of::<*mut T>();
            let entries = realloc((*self.entries).cast(), bytes).cast::<*mut T>();
            if entries.is_null() {
                return Err(OUT_OF_MEMORY);
            }
            entries
                .add(old as usize)
                .write_bytes(0, (new - old) as usize);
            *self.entries = entries;
            *self.capacity = new;
        }
        Ok(())
    }

    unsafe fn ensure(&self, name: u32, size: usize) -> Result<*mut T, u32> {
        unsafe {
            self.grow(name)?;
            let slot = (*self.entries).add(name as usize);
            let mut object = slot.read();
            if object.is_null() {
                object = calloc(1, size).cast();
                if object.is_null() {
                    return Err(OUT_OF_MEMORY);
                }
                slot.write(object);
            }
            *self.len = (*self.len).max(name + 1);
            Ok(object)
        }
    }

    // Allocation chooses the smallest free nonzero name. In a batch the
    // earlier slots are now all occupied, so continue the scan in place.
    unsafe fn next(&self, cursor: &mut u32, size: usize) -> Result<*mut T, u32> {
        unsafe {
            while *cursor < *self.len && !(*self.entries).add(*cursor as usize).read().is_null() {
                *cursor += 1;
            }
            self.ensure(*cursor, size)
        }
    }

    unsafe fn generate(&self, count: i32, out: *mut u32, init: impl Fn(*mut T)) -> u32 {
        if count > 0 && out.is_null() {
            return INVALID_VALUE;
        }
        let mut name = 1;
        for i in 0..count {
            let obj = match unsafe { self.next(&mut name, size_of::<T>()) } {
                Ok(p) => p,
                Err(e) => return e,
            };
            init(obj);
            unsafe {
                out.add(i as usize).write_unaligned(name);
            }
            name += 1;
        }
        0
    }
}

// Other GL object classes still use the shared name_new/name_at signatures.
// Their callers expect successful allocation; null/zero lets the bridge
// deliver its existing fatal allocation diagnostic.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_new(
    entries: *mut *mut *mut c_void,
    len: *mut u32,
    capacity: *mut u32,
    size: usize,
) -> u32 {
    let table = Table {
        entries,
        len,
        capacity,
    };
    let mut name = 1;
    if unsafe { table.next(&mut name, size) }.is_err() {
        0
    } else {
        name
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_at(
    entries: *mut *mut *mut c_void,
    len: *mut u32,
    capacity: *mut u32,
    name: u32,
    size: usize,
) -> *mut c_void {
    let table = Table {
        entries,
        len,
        capacity,
    };
    unsafe { table.ensure(name, size) }.unwrap_or(ptr::null_mut())
}

#[repr(C)]
struct Attribute {
    enabled: u8,
    size: u8,
    normalized: u8,
    binding: u8,
    ty: u32,
    relative: u32,
}

#[repr(C)]
struct VertexBinding {
    buffer: Binding,
    stride: i32,
    divisor: u8,
    client: u8,
    offset: u64,
}

#[repr(C)]
struct VertexArray {
    attrs: [Attribute; 16],
    bindings: [VertexBinding; 16],
    element: Binding,
    bound: u8,
}

type Destroy = unsafe extern "C" fn(*mut Buffer);
type Detach = unsafe extern "C" fn(*mut c_void, *mut Buffer);
type Error = unsafe extern "C" fn(u32, *const c_char, u32, isize);
type Transfer = unsafe extern "C" fn(
    *mut Buffer,
    u32,
    isize,
    isize,
    u32,
    *const c_void,
    *const c_char,
    u32,
) -> i32;

#[repr(C)]
struct Registry {
    state: *mut Slots,
    buffers: Table<Buffer>,
    arrays: Table<VertexArray>,
    default_array: *mut VertexArray,
    texture_objects: *const u8,
    unit_stride: usize,
    buffer_field: usize,
    detach: Detach,
    destroy: Destroy,
    error: Error,
    transfer: Transfer,
}

const _: () = {
    assert!(size_of::<VertexArray>() == 728 && offset_of!(VertexArray, element) == 704);
    assert!(size_of::<VertexBinding>() == 32 && offset_of!(VertexArray, bindings) == 192);
    assert!(size_of::<Registry>() == 120 && offset_of!(Registry, default_array) == 56);
};

// A name table, texture or binding holds one reference. Retain before
// releasing, so rebinding the very same object cannot free it.
unsafe fn release(buffer: *mut Buffer, destroy: Destroy) {
    if !buffer.is_null() {
        unsafe {
            (*buffer).refs -= 1;
            if (*buffer).refs == 0 {
                destroy(buffer);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_replace(
    slot: *mut Binding,
    name: u32,
    buffer: *mut Buffer,
    destroy: Destroy,
) {
    unsafe {
        if !buffer.is_null() {
            (*buffer).refs += 1;
        }
        release((*slot).object, destroy);
        (*slot).name = name;
        (*slot).object = buffer;
    }
}

unsafe fn unbind(slot: &mut Binding, object: *mut Buffer, destroy: Destroy) -> bool {
    if slot.object != object {
        return false;
    }
    unsafe {
        feo_gl_names_replace(slot, 0, ptr::null_mut(), destroy);
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_release_array(array: *mut VertexArray, destroy: Destroy) {
    let a = unsafe { &mut *array };
    unsafe {
        feo_gl_names_replace(&mut a.element, 0, ptr::null_mut(), destroy);
        for binding in &mut a.bindings {
            feo_gl_names_replace(&mut binding.buffer, 0, ptr::null_mut(), destroy);
        }
    }
}

impl Registry {
    unsafe fn array(&self, name: u32) -> *mut VertexArray {
        let v = unsafe { self.arrays.get(name) };
        if v.is_null() { self.default_array } else { v }
    }
    unsafe fn current(&self) -> *mut VertexArray {
        unsafe { self.array((*self.state).vao) }
    }
    unsafe fn slot(&self, target: u32) -> *mut Binding {
        let element = if target == 0x8893 {
            unsafe { &raw mut (*self.current()).element }
        } else {
            ptr::null_mut()
        };
        unsafe { feo_gl_buffer_slot(self.state, target, element) }
    }
    unsafe fn bind(&self, slot: *mut Binding, name: u32) {
        unsafe {
            let obj = self.buffers.get(name);
            if !obj.is_null() {
                (*obj).created = 1;
            }
            feo_gl_names_replace(slot, name, obj, self.destroy);
        }
    }

    unsafe fn delete_array(&self, name: u32) {
        unsafe {
            let array = self.arrays.remove(name);
            if !array.is_null() {
                feo_gl_names_release_array(array, self.destroy);
                free(array.cast());
                if (*self.state).vao == name {
                    (*self.state).vao = 0;
                }
            }
        }
    }

    unsafe fn delete_buffer(&self, name: u32) {
        unsafe {
            let obj = self.buffers.remove(name);
            if obj.is_null() {
                return;
            }
            // ARC owns the texture object. Read only its non-owning buffer
            // field using the bridge's layout, and detach via the renderer.
            for unit in 0..96 {
                let tex = self
                    .texture_objects
                    .add(unit * self.unit_stride)
                    .cast::<*mut u8>()
                    .read();
                if !tex.is_null() && tex.add(self.buffer_field).cast::<*mut Buffer>().read() == obj
                {
                    (self.detach)(tex.cast(), ptr::null_mut());
                }
            }
            // Deletion only unbinds this context and its current VAO. Other
            // arrays and shared contexts keep the object after name reuse.
            let vao = &mut *self.current();
            let s = &mut *self.state;
            for slot in [
                &mut s.array,
                &mut s.uniform,
                &mut vao.element,
                &mut s.texture,
                &mut s.pack,
                &mut s.unpack,
            ] {
                unbind(slot, obj, self.destroy);
            }
            for r in &mut s.ranges {
                if unbind(&mut r.binding, obj, self.destroy) {
                    r.offset = 0;
                    r.size = 0;
                }
            }
            for binding in &mut vao.bindings {
                unbind(&mut binding.buffer, obj, self.destroy);
            }
            release(obj, self.destroy);
        }
    }
}

const GENERATED: u32 = 0;
const CREATED: u32 = 1;
const ARRAY: u32 = 2;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_generate(
    reg: *const Registry,
    kind: u32,
    count: i32,
    out: *mut u32,
) -> u32 {
    let r = unsafe { &*reg };
    match kind {
        CREATED if count < 0 => INVALID_VALUE,
        ARRAY => unsafe { r.arrays.generate(count, out, |_| {}) },
        GENERATED | CREATED => unsafe {
            r.buffers.generate(count, out, |b| {
                (*b).refs = 1;
                (*b).created = kind as u8;
            })
        },
        _ => INVALID_ENUM,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_delete(
    reg: *const Registry,
    kind: u32,
    count: i32,
    names: *const u32,
) {
    if names.is_null() {
        return;
    }
    let r = unsafe { &*reg };
    for i in 0..count {
        unsafe {
            let id = names.add(i as usize).read_unaligned();
            if kind == ARRAY {
                r.delete_array(id);
            } else {
                r.delete_buffer(id);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_is(reg: *const Registry, kind: u32, name: u32) -> u32 {
    let r = unsafe { &*reg };
    unsafe {
        if kind == ARRAY {
            u32::from(r.arrays.get(name).as_ref().is_some_and(|a| a.bound != 0))
        } else {
            u32::from(r.buffers.get(name).as_ref().is_some_and(|b| b.created != 0))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_array(reg: *const Registry, name: u32) {
    let r = unsafe { &*reg };
    unsafe {
        (*r.state).vao = name;
        if let Some(v) = r.arrays.get(name).as_mut() {
            v.bound = 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_enable(reg: *const Registry, name: u32, index: u32, enabled: u8) {
    if index >= 16 {
        return;
    }
    let r = unsafe { &*reg };
    unsafe {
        (*r.array(name)).attrs[index as usize].enabled = enabled;
    }
}

const BAD_TARGET: u32 = 1;
const BAD_UNIFORM: u32 = 2;
const BAD_PARAMETER: u32 = 3;
const NO_DATA_TARGET: u32 = 4;
const NO_STORAGE_TARGET: u32 = 5;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_bind(reg: *const Registry, target: u32, name: u32) -> u32 {
    let r = unsafe { &*reg };
    let slot = unsafe { r.slot(target) };
    if slot.is_null() {
        return BAD_TARGET;
    }
    unsafe {
        r.bind(slot, name);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_range(
    reg: *const Registry,
    target: u32,
    index: u32,
    name: u32,
    offset: isize,
    size: isize,
) -> u32 {
    if target != 0x8a11 {
        return BAD_UNIFORM;
    }
    let r = unsafe { &*reg };
    unsafe {
        let slot = feo_gl_buffer_range(r.state, index, name, offset, size);
        if slot.is_null() {
            return INVALID_VALUE;
        }
        r.bind(&raw mut (*r.state).uniform, name);
        r.bind(slot, name);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_bound(reg: *const Registry, target: u32) -> *mut Buffer {
    let slot = unsafe { (*reg).slot(target) };
    if slot.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*slot).object }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_query(
    buffer: *const Buffer,
    param: u32,
    out: *mut c_void,
    pointer: i32,
) -> u32 {
    let Some(b) = (unsafe { buffer.as_ref() }) else {
        return INVALID_OPERATION;
    };
    if pointer != 0 && param != 0x88bd {
        return INVALID_ENUM;
    }
    if out.is_null() {
        return INVALID_VALUE;
    }
    unsafe {
        if pointer != 0 {
            let p = if b.mapped != 0 {
                b.map_ptr
            } else {
                ptr::null_mut()
            };
            out.cast::<*mut u8>().write_unaligned(p);
        } else if feo_gl_buffer_parameter(buffer, param, out.cast()) == 0 {
            out.cast::<i32>().write_unaligned(0);
            return BAD_PARAMETER;
        }
    }
    0
}

const NAMED: u32 = 16;
const MAP_ALL: u32 = 6;

// Resolve all named and bound entry points here. In particular, whole-buffer
// map validates its access enum before doing any object lookup. Named calls
// reject a name that has only been reserved with GenBuffers.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_io(
    reg: *const Registry,
    operation: u32,
    tag: u32,
    offset: isize,
    mut len: isize,
    mut flags: u32,
    data: *const c_void,
    caller: *const c_char,
) -> *mut c_void {
    let r = unsafe { &*reg };
    let fail = move |code| unsafe {
        (r.error)(code, caller, tag, len);
        ptr::null_mut()
    };
    let mut op = operation & !NAMED;
    if op == MAP_ALL {
        flags = feo_gl_buffer_access(flags);
        if flags == 0 {
            return fail(INVALID_ENUM);
        }
    }
    let b = if operation & NAMED != 0 {
        let b = unsafe { r.buffers.get(tag) };
        if b.is_null() || unsafe { (*b).created } == 0 {
            return fail(INVALID_OPERATION);
        }
        if op == DATA && feo_gl_buffer_usage(flags) == 0 {
            return fail(INVALID_ENUM);
        }
        b
    } else {
        let b = unsafe { feo_gl_names_bound(reg, tag) };
        if b.is_null() {
            match op {
                DATA => return fail(NO_DATA_TARGET),
                STORAGE => return fail(NO_STORAGE_TARGET),
                _ => {}
            }
        }
        b
    };
    if op == MAP_ALL {
        op = MAP;
        len = if b.is_null() {
            0
        } else {
            unsafe { (*b).size as isize }
        };
    }
    if !matches!(op, DATA | STORAGE | SUB_DATA | MAP | READ_BACK) {
        return fail(INVALID_ENUM);
    }
    let ok = unsafe { (r.transfer)(b, op, offset, len, flags, data, caller, tag) };
    if ok != 0 && op == MAP && !b.is_null() {
        unsafe { (*b).map_ptr.cast() }
    } else {
        ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_names_unmap(
    reg: *const Registry,
    tag: u32,
    named: i32,
    flush: i32,
) -> u32 {
    let r = unsafe { &*reg };
    let b = if named != 0 {
        let b = unsafe { r.buffers.get(tag) };
        if b.is_null() || unsafe { (*b).created } == 0 {
            return INVALID_OPERATION;
        }
        b
    } else {
        unsafe { feo_gl_names_bound(reg, tag) }
    };
    if flush == 0 {
        unsafe {
            feo_gl_buffer_unmap(b);
        }
    }
    0
}
