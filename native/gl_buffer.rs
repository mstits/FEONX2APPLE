// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shared GL buffers. The renderer serializes the current context and retains
//! the old Metal allocation until any replacement has been populated.
use std::{ffi::c_void, mem::offset_of, ptr};

#[path = "gl_names.rs"]
mod gl_names;

const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const OUT_OF_MEMORY: u32 = 0x505;
// The bridge logs these separately at the original diagnostic sites.
const NO_STORAGE: u32 = 1;
const OUTSIDE: u32 = 2;
const TIMEOUT: u32 = 3;

const DATA: u32 = 0;
const STORAGE: u32 = 1;
const SUB_DATA: u32 = 2;
const MAP: u32 = 3;
const READ_BACK: u32 = 4;
const WAIT: u32 = 5;

const READ_BIT: u32 = 1;
const WRITE_BIT: u32 = 2;
const INVALIDATE_BUFFER: u32 = 8;
const UNSYNCHRONIZED: u32 = 0x20;
const PERSISTENT: u32 = 0x40;
const DYNAMIC_STORAGE: u32 = 0x100;

#[repr(C)]
struct Buffer {
    metal: *mut c_void,
    size: usize,
    last_use: u64,
    last_write: u64,
    immutable: i32,
    usage: u32,
    dynamic: u8,
    created: u8,
    mapped: u8,
    map_ptr: *mut u8,
    refs: u32,
}

#[repr(C)]
struct Binding {
    name: u32,
    object: *mut Buffer,
}

#[repr(C)]
struct Uniform {
    binding: Binding,
    offset: isize,
    size: isize,
}

// Only the prefix of gl_state used by the binding calls.
#[repr(C)]
struct Slots {
    array: Binding,
    uniform: Binding,
    texture: Binding,
    pack: Binding,
    unpack: Binding,
    renderbuffer: Binding,
    framebuffer: u32,
    read_framebuffer: u32,
    program: u32,
    vao: u32,
    unit: i32,
    ranges: [Uniform; 72],
}

#[repr(C)]
struct Host {
    contents: *mut u8,
    capacity: usize,
    done: u64,
    current: u64,
    wait_serial: u64,
    pending: *mut c_void,
    allocate: unsafe extern "C" fn(*mut c_void, usize) -> *mut u8,
    wait: unsafe extern "C" fn(u64, i32) -> i32,
}

const _: () = {
    assert!(size_of::<Buffer>() == 64 && offset_of!(Buffer, map_ptr) == 48);
    assert!(offset_of!(Buffer, dynamic) == 40 && offset_of!(Buffer, last_write) == 24);
    assert!(size_of::<Binding>() == 16 && size_of::<Uniform>() == 32);
    assert!(offset_of!(Slots, ranges) == 120 && size_of::<Slots>() == 2424);
    assert!(size_of::<Host>() == 64);
};

// The GL entries lend the current context. Returning a slot preserves the
// renderer's existing object retain/release order, even on a self-binding.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_slot(
    slots: *mut Slots,
    target: u32,
    element: *mut Binding,
) -> *mut Binding {
    let s = unsafe { &mut *slots };
    match target {
        0x8892 => &mut s.array,
        0x8893 => element,
        0x8a11 => &mut s.uniform,
        0x8c2a => &mut s.texture,
        0x88eb => &mut s.pack,
        0x88ec => &mut s.unpack,
        _ => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_range(
    slots: *mut Slots,
    index: u32,
    name: u32,
    offset: isize,
    size: isize,
) -> *mut Binding {
    if offset < 0 || size < 0 {
        return ptr::null_mut();
    }
    let s = unsafe { &mut *slots };
    let Some(range) = s.ranges.get_mut(index as usize) else {
        return ptr::null_mut();
    };
    range.offset = if name == 0 { 0 } else { offset };
    range.size = if name == 0 { 0 } else { size };
    &mut range.binding
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_parameter(
    buffer: *const Buffer,
    param: u32,
    out: *mut i32,
) -> i32 {
    let b = unsafe { &*buffer };
    let value = match param {
        0x8764 => b.size as i32,
        0x8765 => {
            if b.usage == 0 {
                0x88e4
            } else {
                b.usage as i32
            }
        }
        0x88bc => b.mapped.into(),
        0x821f => i32::from(b.immutable != 0),
        _ => return 0,
    };
    unsafe {
        out.write_unaligned(value);
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_buffer_usage(usage: u32) -> i32 {
    // STREAM, STATIC, DYNAMIC, each with DRAW, READ, COPY.
    i32::from(matches!(usage, 0x88e0..=0x88e2 | 0x88e4..=0x88e6 | 0x88e8..=0x88ea))
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_buffer_access(access: u32) -> u32 {
    match access {
        0x88b8 => READ_BIT,
        0x88b9 => WRITE_BIT,
        0x88ba => READ_BIT | WRITE_BIT,
        _ => 0,
    }
}

impl Host {
    // The callback retains the new allocation in a separate ARC slot. It
    // verifies both the returned address and length before exposing them.
    fn allocate(&self, capacity: usize) -> Result<*mut u8, u32> {
        // Aligning the largest signed GLsizeiptr can exceed PTRDIFF_MAX.
        if capacity > isize::MAX as usize {
            return Err(OUT_OF_MEMORY);
        }
        let data = unsafe { (self.allocate)(self.pending, capacity) };
        if data.is_null() {
            Err(OUT_OF_MEMORY)
        } else {
            Ok(data)
        }
    }
}

impl Buffer {
    fn unmap(&mut self) {
        self.mapped = 0;
        self.map_ptr = ptr::null_mut();
    }

    fn clear_serials(&mut self) {
        self.last_use = 0;
        self.last_write = 0;
    }

    fn wait_gpu(&mut self, host: &mut Host) -> Result<(), u32> {
        let serial = self.last_use.max(self.last_write);
        host.wait_serial = serial;
        if unsafe { (host.wait)(serial, i32::from(serial >= host.current)) } == 0 {
            return Err(TIMEOUT);
        }
        self.clear_serials();
        Ok(())
    }

    // Immutable storage is always new. Mutable data may reuse an idle,
    // reasonably sized allocation. A zero-size mutable store releases it.
    unsafe fn replace(
        &mut self,
        host: &Host,
        immutable: bool,
        len: isize,
        flags: u32,
        data: *const u8,
    ) -> Result<(), u32> {
        if len < 0 || (immutable && len == 0) {
            return Err(INVALID_VALUE);
        }
        if self.immutable != 0 {
            return Err(INVALID_OPERATION);
        }
        let len = len as usize;
        if len != 0 {
            let needs_allocation = immutable
                || host.contents.is_null()
                || host.capacity < len
                || self.last_use > host.done
                || host.capacity > len.saturating_mul(2).saturating_add(4096);
            let dst = if needs_allocation {
                host.allocate(len.next_multiple_of(16))?
            } else {
                host.contents
            };
            unsafe {
                if !data.is_null() {
                    ptr::copy(data, dst, len);
                } else if !immutable {
                    ptr::write_bytes(dst, 0, len);
                }
            }
        }
        self.size = len;
        self.clear_serials();
        self.unmap();
        if immutable {
            self.immutable = 1;
            self.dynamic = u8::from(flags & DYNAMIC_STORAGE != 0);
        } else {
            self.usage = flags;
        }
        Ok(())
    }

    // Data may alias a persistent mapping of this allocation. Keep the
    // original backing alive throughout the copy and use overlap-safe moves.
    unsafe fn update(
        &mut self,
        host: &mut Host,
        offset: usize,
        len: usize,
        data: *const u8,
    ) -> Result<(), u32> {
        if self.immutable != 0 && self.dynamic == 0 {
            return Err(INVALID_OPERATION);
        }
        if len == 0 {
            return Ok(());
        }
        if data.is_null() {
            return Err(INVALID_VALUE);
        }
        let mut dst = host.contents;
        if self.last_write > host.done || (self.last_use > host.done && self.immutable != 0) {
            self.wait_gpu(host)?;
        } else if self.last_use > host.done {
            dst = host.allocate(host.capacity)?;
            // Only preserve untouched bytes. A full replacement need not
            // read the old allocation at all while Metal is using it.
            let end = offset + len;
            unsafe {
                if offset != 0 {
                    ptr::copy_nonoverlapping(host.contents, dst, offset);
                }
                if end < self.size {
                    ptr::copy_nonoverlapping(host.contents.add(end), dst.add(end), self.size - end);
                }
            }
            self.last_use = 0;
        }
        unsafe {
            ptr::copy(data, dst.add(offset), len);
        }
        Ok(())
    }

    unsafe fn read_back(
        &mut self,
        host: &mut Host,
        offset: usize,
        len: usize,
        data: *mut u8,
    ) -> Result<(), u32> {
        if len == 0 {
            return Ok(());
        }
        if data.is_null() {
            return Err(INVALID_VALUE);
        }
        if self.last_write > host.done {
            self.wait_gpu(host)?;
        }
        unsafe {
            ptr::copy(host.contents.add(offset), data, len);
        }
        Ok(())
    }

    unsafe fn map(&mut self, host: &mut Host, offset: usize, access: u32) -> Result<(), u32> {
        let read = access & READ_BIT != 0;
        let write = access & WRITE_BIT != 0;
        let mut contents = host.contents;
        if (write && self.last_use > host.done) || (read && self.last_write > host.done) {
            // Invalidating the whole mutable store discards its old contents.
            // Persistent or unsynchronized mappings leave fencing to the caller.
            if self.immutable == 0 && access & INVALIDATE_BUFFER != 0 && !read {
                contents = host.allocate(host.capacity)?;
                self.clear_serials();
            } else if access & (PERSISTENT | UNSYNCHRONIZED) == 0 {
                self.wait_gpu(host)?;
            }
        }
        self.mapped = 1;
        self.map_ptr = unsafe { contents.add(offset) };
        Ok(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_unmap(buffer: *mut Buffer) {
    if let Some(b) = unsafe { buffer.as_mut() } {
        b.unmap();
    }
}

// The GL guard lends exclusive buffer metadata and a synchronous host.
// For non-null data the caller supplies len readable/writable bytes as
// appropriate. No host callback may change the buffer's backing in place.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_run(
    buffer: *mut Buffer,
    host: *mut Host,
    op: u32,
    offset: isize,
    len: isize,
    flags: u32,
    data: *mut u8,
) -> u32 {
    let Some(b) = (unsafe { buffer.as_mut() }) else {
        return NO_STORAGE;
    };
    let h = unsafe { &mut *host };
    if op == WAIT {
        return b.wait_gpu(h).err().unwrap_or(0);
    }
    if op == DATA || op == STORAGE {
        return unsafe { b.replace(h, op == STORAGE, len, flags, data) }
            .err()
            .unwrap_or(0);
    }
    if h.contents.is_null() || h.capacity < b.size {
        return NO_STORAGE;
    }
    if offset < 0
        || len < 0
        || (op == MAP && len == 0)
        || offset as usize > b.size
        || len as usize > b.size - offset as usize
    {
        return OUTSIDE;
    }
    let (offset, len) = (offset as usize, len as usize);
    match op {
        SUB_DATA => unsafe { b.update(h, offset, len, data) },
        MAP => unsafe { b.map(h, offset, flags) },
        READ_BACK => unsafe { b.read_back(h, offset, len, data) },
        _ => Err(INVALID_OPERATION),
    }
    .err()
    .unwrap_or(0)
}

// The renderer owns the set of live fences. The bridge passes only a member
// found under the GL lock, or null. Never dereference a guest-provided name.
#[repr(C)]
struct Fence {
    serial: u64,
    imported: i32,
}

const INVALID_ENUM: u32 = 0x500;
const ALREADY_SIGNALED: u32 = 0x911a;
const TIMEOUT_EXPIRED: u32 = 0x911b;
const WAIT_FAILED: u32 = 0x911d;
const FLUSH_COMMANDS: u32 = 1;

#[repr(C)]
#[derive(Default)]
struct WaitPlan {
    serial: u64,
    result: u32,
    commit: u8,
    wait: u8,
}

const _: () = {
    assert!(size_of::<Fence>() == 16 && size_of::<WaitPlan>() == 16);
};

// The callback snapshots the appropriate timeline. For waits it also puts
// a strong reference to that event in the caller's stack slot.
type Signal = unsafe extern "C" fn(*mut c_void, i32) -> u64;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_sync_export(
    owned: *const Fence,
    current: u64,
    serial: *mut u64,
    imported: *mut i32,
) -> i32 {
    let Some(fence) = (unsafe { owned.as_ref() }) else {
        return 0;
    };
    if serial.is_null() || imported.is_null() {
        return 0;
    }
    unsafe {
        serial.write_unaligned(fence.serial);
        imported.write_unaligned(fence.imported);
    }
    if fence.imported == 0 && fence.serial == current {
        2
    } else {
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_sync_value(
    owned: *const Fence,
    param: u32,
    count: i32,
    length: *mut i32,
    values: *mut i32,
    signal: Signal,
) -> u32 {
    let Some(fence) = (unsafe { owned.as_ref() }) else {
        return INVALID_VALUE;
    };
    if count < 0 {
        return INVALID_VALUE;
    }
    let value = match param {
        0x9112 => 0x9116, // OBJECT_TYPE -> SYNC_FENCE
        0x9113 => 0x9117, // SYNC_CONDITION -> GPU_COMMANDS_COMPLETE
        0x9115 => 0,      // SYNC_FLAGS
        0x9114 => {
            let done = unsafe { signal(ptr::null_mut(), fence.imported) };
            if done >= fence.serial { 0x9119 } else { 0x9118 }
        }
        _ => return INVALID_ENUM,
    };
    unsafe {
        if count != 0 {
            if values.is_null() {
                return INVALID_VALUE;
            }
            values.write_unaligned(value);
        }
        if !length.is_null() {
            length.write_unaligned(i32::from(count != 0));
        }
    }
    0
}

// A server wait needs an encoder dependency only for an unfinished imported
// fence. A client wait may first need to commit a GL fence still being recorded.
// The plan owns the serial by value: another thread can delete the fence while
// the renderer releases the GL lock for the blocking wait.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_buffer_sync_plan(
    owned: *const Fence,
    client: i32,
    flags: u32,
    timeout: u64,
    current: u64,
    event: *mut c_void,
    signal: Signal,
) -> WaitPlan {
    let mut plan = WaitPlan::default();
    let Some(fence) = (unsafe { owned.as_ref() }) else {
        plan.result = WAIT_FAILED;
        return plan;
    };
    let imported = fence.imported != 0;
    if client == 0 {
        if flags != 0 || timeout != u64::MAX {
            plan.result = WAIT_FAILED;
            return plan;
        }
        if !imported {
            return plan;
        }
    }
    plan.serial = fence.serial;
    let done = unsafe { signal(event, fence.imported) };
    if done >= plan.serial {
        plan.result = ALREADY_SIGNALED;
    } else if client == 0 {
        plan.wait = 1;
    } else {
        let pending = !imported && plan.serial >= current;
        plan.commit = u8::from(pending && (timeout != 0 || flags & FLUSH_COMMANDS != 0));
        if timeout == 0 {
            plan.result = TIMEOUT_EXPIRED;
        } else {
            plan.wait = 1;
        }
    }
    plan
}

// Metal waits take whole milliseconds. Positive sub-millisecond waits get
// one tick; the renderer polls in short intervals to observe teardown.
#[unsafe(no_mangle)]
extern "C" fn feo_gl_buffer_wait_ms(done: u64, serial: u64, timeout: u64, has_event: i32) -> u64 {
    if done >= serial {
        u64::MAX
    } else if timeout == 0 || has_event == 0 {
        0
    } else {
        (timeout / 1_000_000).max(1)
    }
}
