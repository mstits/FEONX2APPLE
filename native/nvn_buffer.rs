// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN memory pool queries and buffer objects. The guest owns the opaque
//! storage and can overwrite a buffer's offset and size between calls.
use core::{
    cell::Cell,
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};

const CPU_NO_ACCESS: u32 = 0x01;
const GPU_CACHED: u32 = 0x20;
const SHADER_CODE: u32 = 0x40;
const COMPRESSIBLE: u32 = 0x80;
const PHYSICAL: u32 = 0x100;
const VIRTUAL: u32 = 0x200;
const BIG_POOL_MIN: usize = 256 << 20;

const BUFFER_MAGIC: u32 = u32::from_le_bytes(*b"BUF\0");
const VIRTUAL_BUFFER: u8 = 1;
const BIG_BUFFER: u8 = 2;

// nvn.h promises only byte alignment. Keep padding explicit, and access
// one field at a time so other fields can still be uninitialized.
#[repr(C, packed)]
struct PoolBuilder {
    device: *mut c_void,
    mem: *mut c_void,
    size: usize,
    flags: u32,
    _pad: [u8; 4],
}

#[repr(C, packed)]
struct Pool {
    _magic: u32,
    flags: u32,
    mem: *mut u8,
    size: usize,
    _vp: *mut c_void,
    _vmode: i32,
    asked: u8,
    addr_whole: u8,
    has_buf: u8,
    _pad: u8,
}

#[repr(C, packed)]
struct BufferBuilder {
    device: *mut c_void,
    pool: *mut Pool,
    offset: isize,
    size: usize,
}

#[repr(C, packed)]
struct Buffer {
    magic: u32,
    tracking: u8,
    _pad: [u8; 3],
    pool: *mut Pool,
    _reserved: [u8; 8],
    offset: isize,
    size: usize,
}

const _: () = {
    assert!(size_of::<PoolBuilder>() == 32);
    assert!(size_of::<Pool>() == 40);
    assert!(offset_of!(Pool, asked) == 36);
    assert!(offset_of!(Pool, has_buf) == 38);
    assert!(size_of::<BufferBuilder>() == 32);
    assert!(size_of::<Buffer>() == 40);
    assert!(offset_of!(Buffer, pool) == 0x08);
    assert!(offset_of!(Buffer, offset) == 0x18);
    assert!(offset_of!(Buffer, size) == 0x20);
};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn feo_nvn_logging() -> i32;
    fn feo_nvn_vpool_taken(pool: *const c_void);
    fn feo_nvn_buffer_generation() -> u64;
    fn feo_nvn_buffer_flush(pool: *const c_void, offset: isize, size: usize);
    fn nvn_queue_wait_range(lo: u64, hi: u64);
    fn mtl_pool_addressed(mem: *const c_void, size: u64);
    fn mtl_vtouch_add(mem: *const c_void, size: u64);
    fn mtl_vbuf_add(buf: *const c_void, pool: *const c_void, mem: *const c_void, size: u64);
    fn mtl_vbuf_del(buf: *const c_void);
    fn mtl_bbuf_add(buf: *const c_void, pool: *const c_void, mem: *const c_void, size: u64);
    fn mtl_bbuf_del(buf: *const c_void);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderSetDefaults(b: *mut PoolBuilder) {
    unsafe {
        // SetDefaults preserves the existing device, including an unset one.
        (*b).mem = null_mut();
        (*b).size = 0;
        (*b).flags = CPU_NO_ACCESS | GPU_CACHED;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderSetDevice(b: *mut PoolBuilder, device: *mut c_void) {
    unsafe { (*b).device = device };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderSetStorage(
    b: *mut PoolBuilder,
    mem: *mut c_void,
    size: usize,
) {
    unsafe {
        (*b).mem = mem;
        (*b).size = size;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderSetFlags(b: *mut PoolBuilder, flags: i32) {
    unsafe { (*b).flags = flags as u32 };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderGetDevice(b: *const PoolBuilder) -> *mut c_void {
    unsafe { (*b).device }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderGetMemory(b: *const PoolBuilder) -> *mut c_void {
    unsafe { (*b).mem }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderGetSize(b: *const PoolBuilder) -> usize {
    unsafe { (*b).size }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolBuilderGetFlags(b: *const PoolBuilder) -> u32 {
    unsafe { (*b).flags }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderSetDefaults(b: *mut BufferBuilder) {
    unsafe {
        (*b).pool = null_mut();
        (*b).offset = 0;
        (*b).size = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderSetDevice(b: *mut BufferBuilder, device: *mut c_void) {
    unsafe { (*b).device = device };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderSetStorage(
    b: *mut BufferBuilder,
    pool: *mut Pool,
    offset: isize,
    size: usize,
) {
    unsafe {
        (*b).pool = pool;
        (*b).offset = offset;
        (*b).size = size;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderGetDevice(b: *const BufferBuilder) -> *mut c_void {
    unsafe { (*b).device }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderGetMemoryPool(b: *const BufferBuilder) -> *mut Pool {
    unsafe { (*b).pool }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderGetMemoryOffset(b: *const BufferBuilder) -> isize {
    unsafe { (*b).offset }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferBuilderGetSize(b: *const BufferBuilder) -> usize {
    unsafe { (*b).size }
}

// Ordinary pools publish their first address as a one-shot mark. Virtual
// pools can reuse a released address, so the thread-local cache must also
// match the generation maintained by virtual pool teardown.
unsafe fn mark_addressed(pool: *mut Pool) {
    unsafe {
        let asked = AtomicU8::from_ptr(&raw mut (*pool).asked);
        if (*pool).flags & VIRTUAL == 0 {
            let whole = AtomicU8::from_ptr(&raw mut (*pool).addr_whole);
            if whole.load(Ordering::Acquire) != 0 {
                return;
            }
            asked.store(1, Ordering::Relaxed);
            if !(*pool).mem.is_null() {
                mtl_pool_addressed((*pool).mem.cast(), (*pool).size as u64);
            }
            whole.store(1, Ordering::Release);
            return;
        }

        thread_local! {
            static LAST: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
        }
        feo_nvn_vpool_taken(pool.cast());
        asked.store(1, Ordering::Relaxed);
        let generation = feo_nvn_buffer_generation();
        let mem = (*pool).mem;
        let key = (mem.addr(), generation);
        if !mem.is_null() && LAST.get() != key {
            LAST.set(key);
            mtl_pool_addressed(mem.cast(), (*pool).size as u64);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolGetBufferAddress(pool: *mut Pool) -> u64 {
    unsafe {
        // Dedicated shader storage doesn't need to be resident for raw GPU
        // reads. A compressible or virtual pool can also contain other data.
        if (*pool).flags & (VIRTUAL | SHADER_CODE | COMPRESSIBLE) != SHADER_CODE {
            mark_addressed(pool);
        }
        (*pool).mem as u64
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolGetFlags(pool: *const Pool) -> u32 {
    unsafe { (*pool).flags }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolGetSize(pool: *const Pool) -> usize {
    unsafe { (*pool).size }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolMap(pool: *const Pool) -> *mut c_void {
    unsafe {
        if (*pool).flags & (CPU_NO_ACCESS | VIRTUAL) != 0 {
            null_mut()
        } else {
            (*pool).mem.cast()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferInitialize(buf: *mut Buffer, b: *const BufferBuilder) -> u8 {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    unsafe {
        buf.write_bytes(0, 1);
        let pool = (*b).pool;
        let flags = if pool.is_null() { 0 } else { (*pool).flags };
        if flags & PHYSICAL != 0 {
            return 0;
        }
        let offset = (*b).offset;
        let size = (*b).size;
        if pool.is_null() || (*pool).mem.is_null() {
            dm_log(
                c"[dm] [RED] BufferInitialize: pool has no storage (pool %p flags %#x offset %#llx size %#llx)".as_ptr(),
                pool, flags, offset as u64, size as u64,
            );
            return 0;
        }
        // NVN permits a wider declared range. Metal checks the actual access.
        if (offset as usize).wrapping_add(size) > (*pool).size
            && !REPORTED.swap(true, Ordering::Relaxed)
        {
            dm_log(
                c"[dm] [nvn] BufferInitialize: a buffer reaches past the end of its pool (offset %#llx size %#llx pool %#llx); only an access that leaves the pool is an error, and it is reported where it happens".as_ptr(),
                offset as u64, size as u64, (*pool).size as u64,
            );
        }
        (*buf).magic = BUFFER_MAGIC;
        (*buf).pool = pool;
        (*buf).offset = offset;
        (*buf).size = size;

        if size != 0 {
            let mem = (*pool).mem.wrapping_offset(offset);
            if flags & VIRTUAL != 0 {
                (*buf).tracking = VIRTUAL_BUFFER;
                mtl_vbuf_add(buf.cast(), pool.cast(), mem.cast(), size as u64);
            } else {
                if (*pool).size >= BIG_POOL_MIN {
                    (*buf).tracking = BIG_BUFFER;
                    mtl_bbuf_add(buf.cast(), pool.cast(), mem.cast(), size as u64);
                }
                let touched = AtomicU8::from_ptr(&raw mut (*pool).has_buf);
                if touched.load(Ordering::Acquire) == 0 {
                    mtl_vtouch_add((*pool).mem.cast(), (*pool).size as u64);
                    touched.store(1, Ordering::Release);
                }
            }
        }
        mark_addressed(pool);
        if feo_nvn_logging() != 0 {
            dm_log(
                c"[dm] [nvn] BufferInitialize %p pool=%p off=%#llx size=%#llx".as_ptr(),
                buf,
                pool,
                offset as u64,
                size as u64,
            );
        }
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferFinalize(buf: *mut Buffer) {
    unsafe {
        // Finalization can outlive the pool. Only consult the buffer itself.
        if (*buf).magic == BUFFER_MAGIC {
            match (*buf).tracking {
                VIRTUAL_BUFFER => mtl_vbuf_del(buf.cast()),
                BIG_BUFFER => mtl_bbuf_del(buf.cast()),
                _ => {}
            }
        }
        (*buf).magic = 0;
        (*buf).tracking = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferGetAddress(buf: *const Buffer) -> u64 {
    unsafe {
        let pool = (*buf).pool;
        feo_nvn_vpool_taken(pool.cast());
        (*pool).mem.wrapping_offset((*buf).offset) as u64
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferMap(buf: *const Buffer) -> *mut c_void {
    unsafe {
        let mem = h_nvnMemoryPoolMap((*buf).pool).cast::<u8>();
        if mem.is_null() {
            null_mut()
        } else {
            mem.wrapping_offset((*buf).offset).cast()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferGetSize(buf: *const Buffer) -> usize {
    unsafe { (*buf).size }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferGetMemoryPool(buf: *const Buffer) -> *mut Pool {
    unsafe { (*buf).pool }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferGetMemoryOffset(buf: *const Buffer) -> isize {
    unsafe { (*buf).offset }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferFlushMappedRange(buf: *const Buffer, offset: isize, size: usize) {
    unsafe {
        feo_nvn_buffer_flush((*buf).pool.cast(), (*buf).offset.wrapping_add(offset), size);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolInvalidateMappedRange(
    pool: *const Pool,
    offset: isize,
    size: usize,
) {
    unsafe {
        if pool.is_null() || (*pool).mem.is_null() || size == 0 || offset < 0 {
            return;
        }
        let lo = (*pool).mem.wrapping_offset(offset) as u64;
        nvn_queue_wait_range(lo, lo.saturating_add(size as u64));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferInvalidateMappedRange(
    buf: *const Buffer,
    offset: isize,
    size: usize,
) {
    unsafe {
        h_nvnMemoryPoolInvalidateMappedRange((*buf).pool, (*buf).offset.wrapping_add(offset), size);
    }
}

// The NVN debugging tools own these labels. The host stores no label bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBufferSetDebugLabel(_buf: *mut Buffer, _label: *const c_char) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolSetDebugLabel(_pool: *mut Pool, _label: *const c_char) {}
