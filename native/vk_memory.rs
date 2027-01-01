// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan device allocations, mapped memory, buffers and texel views.
//!
//! A memory handle can back images alone. Only a map or a buffer binding
//! needs shared Metal storage. The device bridge manages strong fields,
//! while the atomic raw pointer publishes a borrowed buffer to replay.
//! Vulkan callers supply valid handles, arrays and externally synchronized
//! destruction. The live registry is checked before reading a released handle.

use std::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};

type Handle = *mut c_void;
type Input = *const c_void;
const SUCCESS: i32 = 0;
const OUT_OF_DEVICE_MEMORY: i32 = -2;
const MEMORY_MAP_FAILED: i32 = -5;
const MEMORY_TYPES: u32 = 3;
const BUFFER_ALIGNMENT: u64 = 256; // Constant-buffer offsets on macOS.
const WHOLE_SIZE: u64 = u64::MAX;

unsafe extern "C" {
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(p: Handle);
    fn dm_log(fmt: *const c_char, ...);
    fn pthread_mutex_lock(mutex: Handle) -> i32;
    fn pthread_mutex_unlock(mutex: Handle) -> i32;
    fn feo_vk_dedicated_req(next: Handle);
    fn feo_vk_fmt_of(format: u32) -> Input;
    fn feo_vk_memory_track(m: *mut Memory);
    fn feo_vk_bview_track(view: *mut View);
    fn feo_vk_memory_untrack(handle: Handle) -> i32;
    fn feo_vk_memory_drop(m: *mut Memory);
    fn feo_vk_bview_drop(view: *mut View);
    fn feo_vk_memory_mutex() -> Handle;
    fn feo_vk_memory_account(delta: u64);
    fn feo_vk_new_shared_buffer(m: *mut Memory, length: usize) -> Handle;
    fn feo_vk_memory_contents(m: *mut Memory, base: *mut Handle) -> i32;
    fn feo_vk_new_texel_buffer(
        view: *mut View,
        buffer: Handle,
        width: usize,
        offset: usize,
        bytes: usize,
    ) -> Handle;
}

#[repr(C)]
pub(crate) struct Memory {
    pub(crate) size: u64,
    pub(crate) kind: u32,
    pub(crate) buffer: Handle,
    published: AtomicPtr<c_void>,
}

#[repr(C)]
struct Buffer {
    size: u64,
    usage: u32,
    memory: *mut Memory,
    offset: u64,
}

#[repr(C)]
pub(crate) struct View {
    buffer: *mut Buffer,
    pub(crate) format: *const Format,
    offset: u64,
    range: u64,
    pub(crate) texture: Handle,
}

#[repr(C)]
pub(crate) struct Format {
    vk: u32,
    pub(crate) pixel: usize,
    vertex: usize,
    bytes: u8,
    width: u8,
    height: u8,
    kind: u8,
    conversion: u8,
}

#[repr(C)]
struct Header {
    kind: u32,
    next: Input,
}

#[repr(C)]
struct AllocateInfo {
    header: Header,
    size: u64,
    kind: u32,
}

#[repr(C)]
struct BufferInfo {
    header: Header,
    flags: u32,
    size: u64,
    usage: u32,
    sharing: u32,
    count: u32,
    families: *const u32,
}

#[repr(C)]
struct ViewInfo {
    header: Header,
    flags: u32,
    buffer: *mut Buffer,
    format: u32,
    offset: u64,
    range: u64,
}

#[repr(C)]
struct BindInfo {
    header: Header,
    buffer: *mut Buffer,
    memory: *mut Memory,
    offset: u64,
}

#[repr(C)]
struct RequirementsInfo {
    header: Header,
    buffer: *const Buffer,
}

#[repr(C)]
struct Requirements {
    size: u64,
    alignment: u64,
    types: u32,
}

#[repr(C)]
struct Requirements2 {
    kind: u32,
    next: Handle,
    requirements: Requirements,
}

const _: () = {
    assert!(size_of::<Memory>() == 32 && offset_of!(Memory, published) == 24);
    assert!(size_of::<Buffer>() == 32 && size_of::<View>() == 40);
    assert!(offset_of!(View, texture) == 32 && offset_of!(Memory, buffer) == 16);
    assert!(size_of::<Format>() == 32 && offset_of!(Format, conversion) == 28);
    assert!(size_of::<AllocateInfo>() == 32 && size_of::<BufferInfo>() == 56);
    assert!(size_of::<ViewInfo>() == 56 && offset_of!(ViewInfo, offset) == 40);
    assert!(size_of::<BindInfo>() == 40 && size_of::<RequirementsInfo>() == 24);
    assert!(size_of::<Requirements>() == 24 && size_of::<Requirements2>() == 40);
};

// The bridge's teardown callbacks use free() on these zero-initialized
// records. ARC objects start at nil and are assigned only in the bridge.
unsafe fn new_handle<T>() -> *mut T {
    let raw = unsafe { calloc(1, size_of::<T>()) };
    if raw.is_null() {
        unsafe {
            dm_log(
                c"[dm] FATAL [vk] out of memory %zu".as_ptr(),
                size_of::<T>(),
            )
        };
        std::process::abort();
    }
    raw.cast()
}

struct MemoryLock(Handle);

impl MemoryLock {
    fn acquire() -> Self {
        unsafe {
            let mutex = feo_vk_memory_mutex();
            pthread_mutex_lock(mutex);
            Self(mutex)
        }
    }

    // Recheck under the lock. Another thread can have materialized this
    // allocation between the initial acquire load and taking the lock.
    unsafe fn buffer(&self, memory: *mut Memory) -> Handle {
        unsafe {
            if !(*memory).buffer.is_null() {
                return (*memory).buffer;
            }
            let size = (*memory).size;
            let length = if size == 0 { 16 } else { size as usize };
            let buffer = feo_vk_new_shared_buffer(memory, length);
            if buffer.is_null() {
                dm_log(
                    c"[dm] [vk] [RED] cannot create an MTLBuffer of %llu bytes".as_ptr(),
                    size,
                );
            } else {
                (*memory).published.store(buffer, Ordering::Release);
                feo_vk_memory_account(size);
            }
            buffer
        }
    }
}

impl Drop for MemoryLock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_mem_buf(handle: Handle) -> Handle {
    let memory = handle.cast::<Memory>();
    let raw = unsafe { (*memory).published.load(Ordering::Acquire) };
    if !raw.is_null() {
        return raw;
    }
    unsafe { MemoryLock::acquire().buffer(memory) }
}

#[unsafe(export_name = "h_vkAllocateMemory")]
unsafe extern "C" fn allocate_memory(
    _: Handle,
    info: *const AllocateInfo,
    _: Input,
    out: *mut *mut Memory,
) -> i32 {
    unsafe {
        if (*info).kind >= MEMORY_TYPES {
            return OUT_OF_DEVICE_MEMORY;
        }
        let memory = new_handle::<Memory>();
        (*memory).size = (*info).size;
        (*memory).kind = (*info).kind;
        (*memory).published = AtomicPtr::new(null_mut());
        feo_vk_memory_track(memory);
        *out = memory;
        SUCCESS
    }
}

#[unsafe(export_name = "h_vkFreeMemory")]
unsafe extern "C" fn free_memory(_: Handle, memory: *mut Memory, _: Input) {
    unsafe {
        if memory.is_null() || feo_vk_memory_untrack(memory.cast()) == 0 {
            return;
        }
        if !(*memory).buffer.is_null() {
            feo_vk_memory_account((*memory).size.wrapping_neg());
        }
        feo_vk_memory_drop(memory);
    }
}

#[unsafe(export_name = "h_vkMapMemory")]
unsafe extern "C" fn map_memory(
    _: Handle,
    memory: *mut Memory,
    offset: u64,
    _: u64,
    _: u32,
    out: *mut Handle,
) -> i32 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    unsafe {
        if (*memory).kind == 0 && !WARNED.swap(true, Ordering::Relaxed) {
            dm_log(c"[dm] [vk] [RED] mapped invisible memory (type 0)".as_ptr());
        }
        let mut base = null_mut();
        if feo_vk_memory_contents(memory, &mut base) == 0 {
            return MEMORY_MAP_FAILED;
        }
        *out = base.wrapping_byte_add(offset as usize);
        SUCCESS
    }
}

// Shared storage is coherent and remains mapped until the handle is freed.
#[unsafe(export_name = "h_vkUnmapMemory")]
extern "C" fn unmap_memory(_: Handle, _: *mut Memory) {}

#[unsafe(export_name = "h_vkFlushMappedMemoryRanges")]
extern "C" fn flush_ranges(_: Handle, _: u32, _: Input) -> i32 {
    SUCCESS
}

#[unsafe(export_name = "h_vkInvalidateMappedMemoryRanges")]
extern "C" fn invalidate_ranges(_: Handle, _: u32, _: Input) -> i32 {
    SUCCESS
}

#[unsafe(export_name = "h_vkCreateBuffer")]
unsafe extern "C" fn create_buffer(
    _: Handle,
    info: *const BufferInfo,
    _: Input,
    out: *mut *mut Buffer,
) -> i32 {
    unsafe {
        let buffer = new_handle::<Buffer>();
        (*buffer).size = (*info).size;
        (*buffer).usage = (*info).usage;
        *out = buffer;
    }
    SUCCESS
}

#[unsafe(export_name = "h_vkDestroyBuffer")]
unsafe extern "C" fn destroy_buffer(_: Handle, buffer: *mut Buffer, _: Input) {
    unsafe { free(buffer.cast()) }
}

#[unsafe(export_name = "h_vkGetBufferMemoryRequirements")]
unsafe extern "C" fn buffer_requirements(_: Handle, buffer: *const Buffer, out: *mut Requirements) {
    let mask = BUFFER_ALIGNMENT - 1;
    unsafe {
        (*out).size = (*buffer).size.wrapping_add(mask) & !mask;
        (*out).alignment = BUFFER_ALIGNMENT;
        (*out).types = (1 << MEMORY_TYPES) - 1;
    }
}

#[unsafe(export_name = "h_vkGetBufferMemoryRequirements2")]
unsafe extern "C" fn buffer_requirements2(
    device: Handle,
    info: *const RequirementsInfo,
    out: *mut Requirements2,
) {
    unsafe {
        buffer_requirements(device, (*info).buffer, &raw mut (*out).requirements);
        feo_vk_dedicated_req((*out).next);
    }
}

#[unsafe(export_name = "h_vkBindBufferMemory")]
unsafe extern "C" fn bind_buffer(
    _: Handle,
    buffer: *mut Buffer,
    memory: *mut Memory,
    offset: u64,
) -> i32 {
    unsafe {
        (*buffer).memory = memory;
        (*buffer).offset = offset;
        if feo_vk_mem_buf(memory.cast()).is_null() {
            return OUT_OF_DEVICE_MEMORY;
        }
    }
    SUCCESS
}

#[unsafe(export_name = "h_vkBindBufferMemory2")]
unsafe extern "C" fn bind_buffers(device: Handle, count: u32, infos: *const BindInfo) -> i32 {
    for i in 0..count as usize {
        let info = unsafe { &*infos.add(i) };
        let status = unsafe { bind_buffer(device, info.buffer, info.memory, info.offset) };
        if status != SUCCESS {
            return status;
        }
    }
    SUCCESS
}

unsafe fn texel_bytes(format: *const Format) -> Option<u64> {
    let f = unsafe { format.as_ref()? };
    (f.pixel != 0 && f.conversion == 0 && f.bytes != 0).then_some(f.bytes.into())
}

#[unsafe(export_name = "h_vkCreateBufferView")]
unsafe extern "C" fn create_view(
    _: Handle,
    info: *const ViewInfo,
    _: Input,
    out: *mut *mut View,
) -> i32 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    unsafe {
        let view = new_handle::<View>();
        let format = feo_vk_fmt_of((*info).format).cast::<Format>();
        (*view).format = format;
        (*view).buffer = (*info).buffer;
        (*view).offset = (*info).offset;
        (*view).range = (*info).range;
        if texel_bytes(format).is_none() && !WARNED.swap(true, Ordering::Relaxed) {
            dm_log(
                c"[dm] [vk] [RED] buffer view format %d not mapped".as_ptr(),
                (*info).format as i32,
            );
        }
        feo_vk_bview_track(view);
        *out = view;
    }
    SUCCESS
}

#[unsafe(export_name = "h_vkDestroyBufferView")]
unsafe extern "C" fn destroy_view(_: Handle, view: *mut View, _: Input) {
    unsafe {
        if !view.is_null() && feo_vk_memory_untrack(view.cast()) != 0 {
            feo_vk_bview_drop(view);
        }
    }
}

// Only descriptor updates resolve texel views. The same view may be used in
// multiple sets at once. Serialize its first ARC assignment and reuse it.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_bview_tex(view: *mut View) -> Handle {
    static WARNED: AtomicBool = AtomicBool::new(false);
    unsafe {
        let lock = MemoryLock::acquire();
        if !(*view).texture.is_null() {
            return (*view).texture;
        }
        let Some(bytes) = texel_bytes((*view).format) else {
            return null_mut();
        };
        let buffer = &*(*view).buffer;
        if buffer.memory.is_null() {
            return null_mut();
        }
        let range = if (*view).range == WHOLE_SIZE {
            buffer.size.wrapping_sub((*view).offset)
        } else {
            (*view).range
        };
        let width = range / bytes;
        let offset = buffer.offset.wrapping_add((*view).offset);
        let object = lock.buffer(buffer.memory);
        let texture = feo_vk_new_texel_buffer(
            view,
            object,
            width as usize,
            offset as usize,
            (width * bytes) as usize,
        );
        if texture.is_null() && !WARNED.swap(true, Ordering::Relaxed) {
            dm_log(
                c"[dm] [vk] [RED] cannot create the texel buffer (offset %llu)".as_ptr(),
                offset,
            );
        }
        texture
    }
}
