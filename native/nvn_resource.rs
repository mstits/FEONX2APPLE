// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Memory-pool and texture lifetimes, including physical pages adapted to
// the host's larger page size and short sparse mip backings.
use super::{
    Builder, LAYERS, LEVELS, Pool, Texture, View, dm_log, dm_sdk_ounce, feo_nvn_vpool_taken,
    g_nvn_fmt_lut, layout,
};
use crate::layout::nvn_tex_data_size;
use core::{
    ffi::{c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};
use std::sync::{LazyLock, Mutex};
type Ptr = *mut c_void;
type Arg = *const c_void;
const VIRTUAL: u32 = 0x200;
const PHYSICAL_NO_ACCESS: u32 = 0x101;
const BIG_POOL_MIN: u64 = 256 << 20;
const TEX: u32 = u32::from_le_bytes(*b"TEX\0");

#[repr(C, packed)]
struct PoolBuilder {
    _device: Ptr,
    memory: *mut u8,
    size: u64,
    flags: u32,
}
#[repr(C, packed)]
struct Region {
    _x: i32,
    _y: i32,
    _z: i32,
    width: i32,
    height: i32,
    _depth: i32,
}

unsafe extern "C" {
    fn feo_nvn_logging() -> i32;
    fn feo_nvn_backtrace();
    fn feo_nvn_vpool_reserve(pool: Ptr) -> *mut u8;
    fn feo_nvn_vpool_release(pool: Ptr);
    fn feo_nvn_vshadow_drop_phys(mem: *const u8, size: u64);
    fn feo_nvn_fl_add(mem: *const u8, size: u64);
    fn feo_nvn_fl_drop(mem: *const u8, size: u64);
    fn feo_nvn_ft_drop_pool(pool: Arg);
    fn feo_nvn_ft_flush(mem: *const u8, size: u64);
    fn feo_nvn_ft_add(tex: Arg);
    fn feo_nvn_ft_del(serial: u64);
    fn nvn_new_serial() -> u64;
    fn nvn_dirty_add_range(mem: usize, size: usize);
    fn nvn_dirty_remove_range(mem: usize);
    fn dm_device_share(mem: Arg, size: u64, share: i32);
    fn mtl_pool_add_flags(mem: Arg, size: u64, flags: u32);
    fn mtl_pool_del(mem: Arg);
    fn mtl_sp_phys_gone(mem: Arg, size: u64);
    fn mtl_alias_drop_pool(pool: Arg);
    fn mtl_vbuf_drop_pool(pool: Arg);
    fn mtl_bbuf_drop_pool(pool: Arg);
    fn mtl_vtex_drop_pool(pool: Arg);
    fn mtl_finish();
    fn mtl_tex_release(t: Ptr) -> i32;
    fn mtl_tex_init(t: Arg);
    fn mtl_tex_init_gl(t: Ptr, name: u32) -> i32;
    fn mtl_tex_cpu_written(t: Arg);
    fn mtl_tex_storage_cpu_written(t: Arg);
    fn mtl_read_texels(
        t: Arg,
        level: u32,
        layer: u32,
        region: Arg,
        dest: *mut u8,
        row: usize,
        img: usize,
    );
    fn getenv(name: *const c_char) -> *mut c_char;
    fn sscanf(text: *const c_char, fmt: *const c_char, ...) -> i32;
    fn getpagesize() -> i32;
    fn mmap(base: Ptr, len: usize, protection: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(base: Ptr, len: usize) -> i32;
}

struct Backing {
    address: usize,
    original: usize,
    bytes: usize,
}
impl Drop for Backing {
    fn drop(&mut self) {
        unsafe {
            munmap(ptr::with_exposed_provenance_mut(self.address), self.bytes);
        }
    }
}
static BACKINGS: Mutex<Vec<Backing>> = Mutex::new(Vec::new());
static REINIT: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_reset_resources() {
    REINIT.store(false, Relaxed);
    *BACKINGS.lock().unwrap() = Vec::new();
}

unsafe fn page_backing(memory: *mut u8, size: usize) -> *mut u8 {
    let page = unsafe { getpagesize() } as usize;
    if memory.addr().is_multiple_of(page) || size == 0 {
        return memory;
    }
    let Some(bytes) = size.checked_next_multiple_of(page) else {
        return memory;
    };
    // Darwin MAP_PRIVATE | MAP_ANON and PROT_READ | PROT_WRITE.
    let mapped = unsafe { mmap(ptr::null_mut(), bytes, 3, 0x1002, -1, 0) };
    if mapped.addr() == usize::MAX {
        return memory;
    }
    unsafe { ptr::copy_nonoverlapping(memory, mapped.cast(), size) };
    BACKINGS.lock().unwrap().push(Backing {
        address: mapped.expose_provenance(),
        original: memory.expose_provenance(),
        bytes,
    });
    mapped.cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolInitialize(p: *mut Pool, b: *const PoolBuilder) -> u8 {
    let (flags, size, original) = unsafe { ((*b).flags, (*b).size, (*b).memory) };
    store!((*p).magic, u32::from_le_bytes(*b"POOL"));
    store!((*p).flags, flags);
    store!((*p).mem, original);
    store!((*p).size, size);
    store!((*p).vp, ptr::null_mut());
    store!((*p).vmode, 0);
    store!((*p).asked, 0);
    store!((*p).addr_whole, 0);
    store!((*p).has_buffer, 0);
    if flags & PHYSICAL_NO_ACCESS == PHYSICAL_NO_ACCESS && !original.is_null() {
        let mapped = unsafe { page_backing(original, size as usize) };
        store!((*p).mem, mapped);
    }
    let mem = load!((*p).mem);
    if mem.is_null() && flags & VIRTUAL != 0 {
        let reserved = unsafe { feo_nvn_vpool_reserve(p.cast()) };
        if !reserved.is_null() {
            store!((*p).mem, reserved);
        }
    } else if !mem.is_null() {
        unsafe {
            mtl_pool_add_flags(mem.cast(), size, flags);
            nvn_dirty_add_range(mem.addr(), size as usize);
        }
    }
    let mem = load!((*p).mem);
    unsafe {
        if flags & VIRTUAL == 0 {
            if mem.is_null() {
                dm_log(c"[dm] [RED] MemoryPoolInitialize: non-virtual pool has no storage flags=%#x size=%#llx".as_ptr(),flags,size);
            } else {
                dm_device_share(original.cast(), size, 1);
            }
        }
        let message = c"[dm] [nvn] MemoryPool %p mem=%p size=%#llx flags=%#x";
        if !getenv(c"DM_NVN_VLOG".as_ptr()).is_null() {
            dm_log(message.as_ptr(), p, mem, size, flags);
            feo_nvn_backtrace();
        }
        if feo_nvn_logging() != 0 {
            dm_log(message.as_ptr(), p, mem, size, flags);
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolFinalize(p: *mut Pool) {
    unsafe { feo_nvn_ft_drop_pool(p.cast()) };
    store!((*p).magic, 0);
    let flags = load!((*p).flags);
    let size = load!((*p).size);
    let mem = load!((*p).mem);
    let vp = load!((*p).vp);
    unsafe {
        mtl_alias_drop_pool(p.cast());
        if flags & VIRTUAL != 0 {
            mtl_vbuf_drop_pool(p.cast());
        } else if size >= BIG_POOL_MIN {
            mtl_bbuf_drop_pool(p.cast());
        }
        mtl_vtex_drop_pool(p.cast());
        if flags & VIRTUAL != 0 {
            if !vp.is_null() {
                feo_nvn_vpool_release(p.cast());
            }
            return;
        }
        if mem.is_null() {
            return;
        }
        feo_nvn_vshadow_drop_phys(mem, size);
        nvn_dirty_remove_range(mem.addr());
        mtl_pool_del(mem.cast());
        mtl_sp_phys_gone(mem.cast(), size);
        feo_nvn_fl_drop(mem, size);
    }
    let backing = if flags & PHYSICAL_NO_ACCESS == PHYSICAL_NO_ACCESS {
        let mut all = BACKINGS.lock().unwrap();
        all.iter()
            .position(|b| b.address == mem.addr())
            .map(|i| all.swap_remove(i))
    } else {
        None
    };
    if let Some(backing) = backing {
        let original = ptr::with_exposed_provenance_mut::<u8>(backing.original);
        unsafe {
            dm_device_share(original.cast(), size, 0);
            mtl_finish();
        }
        drop(backing);
        store!((*p).mem, original);
    } else {
        unsafe { dm_device_share(mem.cast(), size, 0) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolFlushMappedRange(p: *const Pool, offset: isize, n: usize) {
    let base = load!((*p).mem);
    if base.is_null() {
        return;
    }
    let start = base.wrapping_offset(offset);
    if load!((*p).flags) & VIRTUAL == 0 {
        unsafe { feo_nvn_fl_add(start, n as u64) };
    }
    unsafe { feo_nvn_ft_flush(start, n as u64) };
}

static INFO: LazyLock<Option<(u32, u32)>> = LazyLock::new(|| unsafe {
    let e = getenv(c"DM_NVN_TEXINFO".as_ptr());
    let (mut w, mut h) = (0u32, 0u32);
    (!e.is_null() && sscanf(e, c"%ux%u".as_ptr(), &mut w, &mut h) == 2).then_some((w, h))
});
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureFinalize(t: *mut Texture) {
    let serial = load!((*t).serial);
    if unsafe { mtl_tex_release(t.cast()) } != 0 {
        unsafe { feo_nvn_ft_del(serial) };
    }
    store!((*t).magic, 0);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureInitialize(t: *mut Texture, b: *const Builder) -> u8 {
    if load!((*t).magic) == TEX && load!((*t).serial) != 0 {
        let serial = load!((*t).serial);
        if !REINIT.swap(true, Relaxed) {
            unsafe {
                dm_log(c"[dm] [nvn] TextureInitialize on a texture object that is still live (no Finalize): releasing the old host texture (first case ser=%llu)".as_ptr(),serial)
            };
        }
        unsafe { h_nvnTextureFinalize(t) };
    }
    unsafe { t.cast::<u8>().write_bytes(0, size_of::<Texture>()) };
    store!((*t).magic, TEX);
    let name = load!((*b).gl_name);
    if name != 0 {
        store!((*t).serial, unsafe { nvn_new_serial() });
        if unsafe { mtl_tex_init_gl(t.cast(), name) } != 0 {
            return 1;
        }
        unsafe { t.cast::<u8>().write_bytes(0, size_of::<Texture>()) };
        return 0;
    }
    let mut d = load!((*b).d);
    let pool = load!((*b).pool);
    let off = load!((*b).off);
    if unsafe { dm_sdk_ounce() } != 0 {
        let dev = load!((*b).dev).cast::<u32>();
        d.gob_order =
            u16::from(dev.is_null() || unsafe { dev.add(1).read_unaligned() } & 0x10000 == 0);
    }
    store!((*t).d, d);
    store!((*t).off, off);
    store!((*t).pool, pool);
    store!((*t).has_layout, load!((*b).has_layout));
    store!((*t).layout, load!((*b).layout));
    store!((*t).mode, load!((*b).mode) & 3);
    store!((*t).swz, load!((*b).swz));
    let mut storage = layout(&d);
    if !pool.is_null()
        && !load!((*pool).mem).is_null()
        && load!((*pool).flags) & VIRTUAL == 0
        && off >= 0
        && (off as u64) < load!((*pool).size)
    {
        // Some non-virtual backings omit the last tile's unused padding.
        let available = load!((*pool).size) - off as u64;
        let data = unsafe { nvn_tex_data_size(&storage) };
        if storage.size > available && data <= available {
            storage.size = data;
        }
        if storage.size > available && d.flags & 0x20 != 0 && storage.layers == 1 {
            let end = unsafe { super::nvn_tex_level_offset(&d, d.levels.max(1)) };
            if end != 0 && end <= available {
                storage.size = end;
                storage.layer_size = end;
            }
        }
    }
    // Only actual texel bytes are copied. Check the adjusted size first,
    // including pools that omit the last sparse tile's padding. Reject bad
    // offsets before publishing a serial or initializing backend state.
    let source = load!((*b).pkg_data);
    let bytes = if !source.is_null() && !pool.is_null() && !load!((*pool).mem).is_null() {
        let n = unsafe { nvn_tex_data_size(&storage) };
        let available = load!((*pool).size).checked_sub(off as u64);
        if off < 0 || available.is_none_or(|space| n > space) || n > isize::MAX as u64 {
            unsafe { t.cast::<u8>().write_bytes(0, size_of::<Texture>()) };
            return 0;
        }
        Some(n as usize)
    } else {
        None
    };
    // Preserve the four bytes of cleared padding before the memory pointer.
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const storage).cast::<u8>(),
            (&raw mut (*t).storage).cast::<u8>(),
            36,
        )
    };
    let (base, size, flags) = if pool.is_null() {
        (ptr::null_mut(), 0, 0)
    } else {
        unsafe { feo_nvn_vpool_taken(pool.cast()) };
        (
            load!((*pool).mem),
            load!((*pool).size),
            load!((*pool).flags),
        )
    };
    let mem = if base.is_null() {
        base
    } else {
        base.wrapping_offset(off)
    };
    store!((*t).mem, mem);
    let serial = unsafe { nvn_new_serial() };
    store!((*t).serial, serial);
    unsafe { mtl_tex_init(t.cast()) };
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    if *INFO == Some((d.width, d.height)) && LOGGED.fetch_add(1, Relaxed) < 200 {
        unsafe {
            dm_log(c"[dm] [nvn] TEXINFO init ser=%llu mem=%p pool=%p(mem %p size %#llx flags %#x) off=%#llx target=%d format=%#x flags=%#x samples=%d %ux%ux%u levels=%u stride=%u size=%#llx".as_ptr(),serial,mem,pool,base,size,flags,off as u64,d.target,d.format,d.flags,d.samples,d.width,d.height,d.depth,d.levels,d.stride,storage.size);
        }
    }
    if let Some(bytes) = bytes {
        unsafe {
            ptr::copy(source.cast::<u8>(), mem, bytes);
            mtl_tex_storage_cpu_written(t.cast());
            if d.flags & (0x10 | 0x40) == 0 {
                mtl_tex_cpu_written(t.cast());
            }
        }
    }
    unsafe {
        if feo_nvn_logging() != 0 {
            dm_log(
                c"[dm] [nvn] Texture %p %ux%ux%u lv%u fmt=%#x tgt=%d flags=%#x size=%#llx".as_ptr(),
                t,
                d.width,
                d.height,
                d.depth,
                d.levels,
                d.format,
                d.target,
                d.flags,
                storage.size,
            );
        }
        feo_nvn_ft_add(t.cast());
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureReadTexelsStrided(
    t: *const Texture,
    v: *const View,
    r: *const Region,
    dst: *mut u8,
    row: isize,
    img: isize,
) {
    let fmt = g_nvn_fmt_lut.get(load!((*t).d.format) as usize);
    let (bw, bh, bpb) = fmt.map_or((1, 1, 0), |f| {
        (i32::from(f.bw), i32::from(f.bh), i32::from(f.bpb))
    });
    let rows = (load!((*r).height).wrapping_add(bh - 1) as u32) / bh as u32;
    let width = (load!((*r).width).wrapping_add(bw - 1) / bw).wrapping_mul(bpb);
    let row = if row == 0 {
        width as u32 as usize
    } else {
        row as usize
    };
    let img = if img == 0 {
        row.wrapping_mul(rows as usize)
    } else {
        img as usize
    };
    let mask = if v.is_null() { 0 } else { load!((*v).flags) };
    let level = if mask & LEVELS == 0 {
        0
    } else {
        u32::from(load!((*v).base))
    };
    let layer = if mask & LAYERS == 0 {
        0
    } else {
        u32::from(load!((*v).layer))
    };
    unsafe { mtl_read_texels(t.cast(), level, layer, r.cast(), dst, row, img) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureReadTexels(
    t: *const Texture,
    v: *const View,
    r: *const Region,
    dst: *mut u8,
) {
    unsafe { h_nvnTextureReadTexelsStrided(t, v, r, dst, 0, 0) };
}
// The host tracks explicit writes and dirty pages on unified memory.
#[unsafe(no_mangle)]
extern "C" fn h_nvnTextureInvalidateTexels(_: Arg, _: Arg, _: Arg) {}
#[unsafe(no_mangle)]
extern "C" fn h_nvnTextureFlushTexels(_: Arg, _: Arg, _: Arg) {}
