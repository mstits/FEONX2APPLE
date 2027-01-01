// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN texture aliases, sparse buffer textures and resolution-family heaps.
//! All Metal new/copy results enter Rust at +1. Owned guards return that
//! reference to ARC only at NS_RETURNS_RETAINED boundaries. The owner table
//! protects aliases with g_smu. Metal encoding always happens outside it.
use crate::{
    formats::{nvn_fmt_to_mtl, rgb3_comp_bytes},
    layout::{TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_layout, nvn_tex_level_offset},
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send},
};
use core::{
    ffi::{c_char, c_void},
    mem::{ManuallyDrop, MaybeUninit, offset_of},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};
use std::sync::{Mutex, OnceLock};

const NIL: Id = null_mut();
const READ: usize = 1;
const WRITE: usize = 2;
const RENDER: usize = 4;
const VIEW: usize = 16;
const ATOMIC: usize = 32;
const CPU_NO_ACCESS: u32 = 1;
const CPU_UNCACHED: u32 = 2;
const VIRTUAL: u32 = 0x200;

// Command streams can contain unaligned tex_t copies. Copy the descriptor
// before handing it to a layout routine or borrowing one of its members.
#[repr(C, packed)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    swizzle: [MaybeUninit<u8>; 3],
    layout: TexLayout,
    mem: u64,
    pool: *const Pool,
    offset: i64,
    package: [MaybeUninit<u8>; 8],
    serial: u64,
}
#[repr(C, packed)]
struct Pool {
    magic: u32,
    flags: u32,
    mem: usize,
    size: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Key {
    pool: u64,
    offset: i64,
    d: TexDesc,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    start: usize,
    count: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Swizzle([u8; 4]);
#[repr(C)]
#[derive(Clone, Copy)]
struct Size(usize, usize, usize);
#[repr(C)]
struct SizeAlign {
    size: usize,
    align: usize,
}
const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, layout) == 48);
    assert!(offset_of!(Texture, pool) == 96 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Key>() == 56 && size_of::<Swizzle>() == 4);
};

unsafe extern "C" {
    fn objc_retain(obj: Id) -> Id;
    fn objc_getAssociatedObject(obj: Id, key: *const c_void) -> Id;
    fn objc_setAssociatedObject(obj: Id, key: *const c_void, value: Id, policy: usize);
    fn dm_log(fmt: *const c_char, ...);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    static mut g_smu: u32;
    fn own_hook_frame() -> u64;
    fn own_drop_object(obj: Id);
    fn own_upgrade(old: Id, new: Id, serial: u64, view: Id) -> i32;
    fn own_view_put(serial: u64, k: *const Key, view: Id) -> i32;
    fn own_alias_peek(k: *const core::ffi::c_void) -> Id;
    fn own_epoch();
    fn own_rename_locked(old: Id, new: Id, serial: u64) -> i32;
    fn tex_need_pfv(a: usize, b: usize) -> i32;
    fn feo_resolve_device() -> Id;
    fn feo_resolve_pf_atomic(pf: usize) -> i32;
    fn feo_resolve_add(obj: Id);
    fn feo_resolve_defer(obj: Id);
    fn feo_resolve_desc(t: *const Texture) -> Id;
    fn feo_resolve_red(key: usize) -> i32;
    fn feo_resolve_each(
        t: *const Texture,
        ctx: Id,
        visit: unsafe extern "C" fn(Id, *const Key, Id),
    );
    fn nvn_sparse_pool(pool: *const c_void) -> i32;
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_shadow_gen() -> u64;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_own_writes() -> u64;
    fn nvn_dirty_sparse_writes() -> u64;
    fn nvn_dirty_sparse_phys_writes() -> u64;
    fn nvn_sparse_log_seq(pool: *const c_void) -> u64;
    fn nvn_sparse_mapped(pool: *const c_void, a: u64, n: u64) -> i32;
    fn nvn_sparse_since(pool: *const c_void, a: u64, n: u64, generation: u64, stamp: u64) -> i32;
    fn nvn_sparse_shadow_since(pool: *const c_void, a: u64, n: u64, stamp: u64) -> i32;
    fn nvn_sparse_copy_tbuf(
        pool: *const c_void,
        a: u64,
        n: u64,
        dst: *mut u8,
        end: *mut u64,
    ) -> i32;
    fn nvn_sparse_protect(pool: *const c_void, a: u64, n: u64) -> i32;
    fn nvn_vpool_unmapped(a: u64) -> i32;
    fn nvn_vpool_note(a: u64, out: *mut c_char, n: usize);
    fn mtl_addr(a: u64, len: u64, buffer: *mut Id, offset: *mut u64) -> i32;
    fn mtl_pool_span(a: u64, lo: *mut u64, hi: *mut u64) -> i32;
}

fn transfer(value: Owned) -> Id {
    ManuallyDrop::new(value).0
}
unsafe fn retained(value: Id) -> Owned {
    unsafe { Owned(objc_retain(value)) }
}
unsafe fn class_new(name: &core::ffi::CStr) -> Owned {
    unsafe { Owned(send!(objc_getClass(name.as_ptr()),c"new";Id)) }
}
struct OwnerLock;
impl OwnerLock {
    fn acquire() -> Self {
        unsafe { os_unfair_lock_lock(&raw mut g_smu) };
        Self
    }
}
impl Drop for OwnerLock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(&raw mut g_smu) }
    }
}
// own_alias_at_locked invokes this block synchronously, never escaping ctx.
unsafe fn each_alias<F: FnMut(&Key, Id)>(t: &Texture, mut f: F) {
    unsafe extern "C" fn visit<F: FnMut(&Key, Id)>(ctx: Id, k: *const Key, o: Id) {
        unsafe { (&mut *ctx.cast::<F>())(&*k, o) }
    }
    unsafe { feo_resolve_each(t, (&raw mut f).cast(), visit::<F>) }
}
macro_rules! limited {
    ($count:expr) => {{
        static N: AtomicU32 = AtomicU32::new(0);
        N.load(Relaxed) < $count && N.fetch_add(1, Relaxed) < $count
    }};
}

fn pixel(format: i32) -> usize {
    let mut pf = 0;
    if rgb3_comp_bytes(format) == 0 && unsafe { nvn_fmt_to_mtl(format, &mut pf, null_mut()) } != 0 {
        pf as usize
    } else {
        0
    }
}
fn bytes(format: i32) -> usize {
    g_nvn_fmt_lut
        .get(format as usize)
        .map_or(0, |f| f.bpb as usize)
}
fn twins(format: u32) -> &'static [u8; 5] {
    // Map each NVN format once. Compatible pairs have distinct Metal
    // formats and need no pixel-format-view usage. Preserve NVN order.
    static TABLE: OnceLock<[[u8; 5]; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let formats: [usize; 256] = core::array::from_fn(|i| pixel(i as i32));
        let mut table = [[0; 5]; 256];
        for (row, &a) in table.iter_mut().zip(&formats) {
            if a == 0 {
                continue;
            }
            let mut n = 0;
            for (b, &pf) in formats.iter().enumerate().skip(1) {
                if pf != 0 && pf != a && unsafe { tex_need_pfv(a, pf) } == 0 {
                    row[n] = b as u8;
                    n += 1;
                    if n == 4 {
                        break;
                    }
                }
            }
        }
        table
    });
    table.get(format as usize).unwrap_or(&table[0])
}
#[unsafe(no_mangle)]
extern "C" fn srgb_twins(format: u32) -> *const u8 {
    twins(format).as_ptr()
}

unsafe fn view(base: Id, source: Id, pf: usize, levels: usize, slices: usize) -> Owned {
    unsafe {
        let kind = send!(source,c"textureType";usize);
        let swizzle = send!(source,c"swizzle";Swizzle);
        Owned(
            send!(base,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
            usize=>pf,usize=>kind,Range=>Range{start:0,count:levels},Range=>Range{start:0,count:slices},Swizzle=>swizzle;Id),
        )
    }
}

fn same_prefix(mut desc: TexDesc, key: &Key, layout: TexLayout, levels: u32) -> bool {
    if desc.levels <= levels {
        return false;
    }
    let original = desc;
    desc.levels = key.d.levels;
    // The 40-byte descriptor has no padding. Every field except the level
    // count must match, including guest strides and packaged layouts.
    let words = |d: TexDesc| unsafe { core::mem::transmute::<TexDesc, [u32; 10]>(d) };
    if words(desc) != words(key.d) {
        return false;
    }
    let mut other = TexLayout::default();
    unsafe { nvn_tex_layout(&original, &mut other) }
    other.tile_h == layout.tile_h && other.tile_d == layout.tile_d
}
unsafe fn prefix(t: &Texture, key: &Key) -> Option<Owned> {
    let d = t.d;
    if t.mem == 0
        || t.pool.is_null()
        || unsafe { (*t.pool).flags } & (CPU_NO_ACCESS | VIRTUAL) != CPU_NO_ACCESS
        || d.target != 1
        || (0x31..=0x36).contains(&d.format)
        || d.flags & 0x70 != 0
    {
        return None;
    }
    unsafe {
        let levels = d.levels.max(1);
        let mut parent = None;
        {
            let _guard = OwnerLock::acquire();
            each_alias(t, |k, o| {
                if parent.is_none()
                    && same_prefix(k.d, key, t.layout, levels)
                    && send!(o,c"mipmapLevelCount";usize) >= levels as usize
                {
                    parent = Some((*k, retained(o)));
                }
            });
        }
        let (k, base) = parent?;
        let pf = send!(base.0,c"pixelFormat";usize);
        let v = view(base.0, base.0, pf, levels as usize, 1);
        (!v.0.is_null() && own_view_put(t.serial, &k, v.0) != 0).then_some(v)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_alias_view(t: &Texture, key: &Key) -> Id {
    unsafe {
        if let Some(v) = prefix(t, key) {
            return transfer(v);
        }
        let mut k = *key;
        for &format in twins(k.d.format as u32) {
            if format == 0 {
                break;
            }
            k.d.format = i32::from(format);
            let b = own_alias_peek((&raw const k).cast());
            if b.is_null() {
                continue;
            }
            let d = Owned(feo_resolve_desc(t));
            if d.0.is_null()
                || send!(d.0,c"sampleCount";usize) > 1
                || !matches!(send!(d.0,c"textureType";usize), 2 | 3)
            {
                break;
            }
            let (bp, pf) = (
                send!(b,c"pixelFormat";usize),
                send!(d.0,c"pixelFormat";usize),
            );
            if bp == pf
                || tex_need_pfv(bp, pf) != 0
                || send!(b,c"textureType";usize) != send!(d.0,c"textureType";usize)
            {
                continue;
            }
            let v = view(
                b,
                b,
                pf,
                send!(b,c"mipmapLevelCount";usize),
                send!(b,c"arrayLength";usize),
            );
            // The parent may have been retired between lookup and publication.
            if !v.0.is_null() && own_view_put(t.serial, &k, v.0) != 0 {
                return transfer(v);
            }
        }
        NIL
    }
}

fn first_mapped(n: u32, mut is_mapped: impl FnMut(u32) -> bool) -> u32 {
    let mut r = n;
    while r > 0 && is_mapped(r - 1) {
        r -= 1
    }
    r.min(n.saturating_sub(1))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_sparse_level(t: &Texture, n: u32, previous: u32) -> u32 {
    let d = t.d;
    let mut hi = t.layout.size;
    let r = if d.target == 1 && n > 1 {
        first_mapped(n, |level| unsafe {
            let lo = nvn_tex_level_offset(&d, level);
            let end = core::mem::replace(&mut hi, lo);
            nvn_sparse_mapped(t.pool.cast(), t.mem.wrapping_add(lo), end.wrapping_sub(lo)) != 0
        })
    } else {
        0
    };
    if r != previous && limited!(6) {
        unsafe {
            dm_log(c"[dm] [nvn-mtl] sparse texture ser=%llu %ux%u: sampled from level %u of %u (finer levels not mapped)".as_ptr(),t.serial,d.width,d.height,r,n)
        }
    }
    r
}

#[repr(C)]
#[derive(Default)]
struct BufferStamp {
    seq: u64,
    generation: u64,
    stamp: u64,
    writes: u64,
    physical: u64,
    shadow: u64,
    own: u64,
    frame: u64,
    mapped_end: u64,
    untracked: u8,
}
unsafe extern "C" {
    fn feo_resolve_align(pf: usize, linear: i32) -> usize;
    fn feo_resolve_stamp(mt: Id, buf: Id, s: *const BufferStamp);
    fn feo_resolve_read_stamp(mt: Id, s: *mut BufferStamp) -> Id;
    fn feo_resolve_update_stamp(stb: Id, s: *const BufferStamp, full: i32);
    fn feo_resolve_clear_buffer(stb: Id);
}
#[unsafe(no_mangle)]
extern "C" fn tbuf_usage(pf: usize) -> usize {
    let base = READ | VIEW;
    if pf == 80 {
        base
    } else {
        base | WRITE
            | if unsafe { feo_resolve_pf_atomic(pf) } != 0 {
                ATOMIC
            } else {
                0
            }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    start: usize,
    width: usize,
    pitch: usize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum RowError {
    Misaligned,
    TooShort,
}
fn buffer_row(
    offset: usize,
    width: usize,
    bpb: usize,
    align: usize,
    length: usize,
) -> Result<Row, RowError> {
    let lead = offset % align;
    if !lead.is_multiple_of(bpb) {
        return Err(RowError::Misaligned);
    }
    let start = offset - lead;
    let width = width + lead / bpb;
    let pitch = (width * bpb).next_multiple_of(align);
    if start > length || pitch > length - start {
        return Err(RowError::TooShort);
    }
    Ok(Row {
        start,
        width,
        pitch,
    })
}
fn fit_width(offset: usize, bpb: usize, align: usize, length: usize) -> usize {
    let lead = offset % align;
    let available = length.saturating_sub(offset - lead) / align * align;
    available.saturating_sub(lead) / bpb
}
unsafe fn direct(a: u64, n: u64) -> Option<(Id, usize)> {
    let (mut buffer, mut offset) = (NIL, 0);
    (unsafe { mtl_addr(a, n, &mut buffer, &mut offset) } != 0).then_some((buffer, offset as usize))
}
unsafe fn mapped(t: &Texture, need: u64) -> Option<u64> {
    let mut end = 0;
    unsafe {
        (!t.pool.is_null()
            && nvn_sparse_pool(t.pool.cast()) != 0
            && need != 0
            && nvn_sparse_copy_tbuf(t.pool.cast(), t.mem, need, null_mut(), &mut end) != 0)
            .then_some(end)
    }
}
unsafe fn buffer_view(buf: Id, pf: usize, row: Row) -> Owned {
    unsafe {
        let options = send!(buf,c"resourceOptions";usize);
        let d = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"textureBufferDescriptorWithPixelFormat:width:resourceOptions:usage:",usize=>pf,usize=>row.width,usize=>options,usize=>tbuf_usage(pf);Id);
        Owned(
            send!(buf,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>d,usize=>row.start,usize=>row.pitch;Id),
        )
    }
}
unsafe fn make_sparse(t: &Texture, pf: usize, row: Row, copy: usize, end: u64) -> Option<Owned> {
    unsafe {
        let buf = Owned(
            send!(feo_resolve_device(),c"newBufferWithLength:options:",usize=>row.pitch,usize=>0;Id),
        );
        if buf.0.is_null() {
            return None;
        }
        let mut s = BufferStamp {
            generation: nvn_sparse_gen(),
            stamp: nvn_dirty_now(),
            physical: nvn_dirty_sparse_phys_writes(),
            shadow: nvn_sparse_shadow_gen(),
            writes: nvn_dirty_sparse_writes(),
            mapped_end: end,
            ..Default::default()
        };
        nvn_sparse_copy_tbuf(
            t.pool.cast(),
            t.mem,
            copy as u64,
            send!(buf.0,c"contents";*mut u8),
            null_mut(),
        );
        s.untracked = u8::from(nvn_sparse_protect(t.pool.cast(), t.mem, copy as u64) == 0);
        feo_resolve_add(buf.0);
        let v = buffer_view(buf.0, pf, row);
        if v.0.is_null() {
            feo_resolve_defer(buf.0);
            return None;
        }
        s.seq = nvn_sparse_log_seq(t.pool.cast());
        s.own = nvn_dirty_own_writes();
        s.frame = own_hook_frame();
        feo_resolve_stamp(v.0, buf.0, &s);
        Some(v)
    }
}
unsafe fn buffer_texture(t: &Texture) -> Option<Owned> {
    let d = t.d;
    let pf = pixel(d.format);
    let bpb = bytes(d.format);
    let mut width = d.width as usize;
    let need = (width * bpb) as u64;
    unsafe {
        if pf == 0 || bpb == 0 {
            if feo_resolve_red(36) != 0 {
                dm_log(
                    c"[dm] [nvn-mtl] [RED] buffer texture format %#x not mapped".as_ptr(),
                    d.format,
                )
            }
            return None;
        }
        if t.mem == 0 {
            if feo_resolve_red(37) != 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] buffer texture storage is not in a memory pool (%p, %llu bytes, format %#x)".as_ptr(),t.mem,need,d.format)
            }
            return None;
        }
        let mapped_full = direct(t.mem, need);
        let align = feo_resolve_align(pf, 0);
        let (buf, offset) = if let Some(found) = mapped_full {
            found
        } else if let Some(end) = mapped(t, need) {
            width = end as usize / bpb;
            if width == 0 {
                return None;
            }
            let copy = width * bpb;
            // A single aligned run can back the view directly. Holes, multiple
            // runs, or missing row padding require a tracked shared snapshot.
            if let Some(found) = direct(t.mem, copy as u64).filter(|&(buf, off)| {
                buffer_row(off, width, bpb, align, send!(buf,c"length";usize)).is_ok()
            }) {
                found
            } else {
                let row = Row {
                    start: 0,
                    width,
                    pitch: copy.next_multiple_of(align),
                };
                let v = make_sparse(t, pf, row, copy, end);
                if v.is_none() && feo_resolve_red(39) != 0 {
                    dm_log(c"[dm] [nvn-mtl] [RED] cannot create sparse buffer texture: %u elements format %#x".as_ptr(),d.width,d.format)
                }
                return v;
            }
        } else {
            let (mut lo, mut hi) = (0, 0);
            let n =
                if mtl_pool_span(t.mem, &mut lo, &mut hi) != 0 && hi > t.mem && need > hi - t.mem {
                    hi - t.mem
                } else {
                    1
                };
            let found = direct(t.mem, n).or_else(|| if n > 1 { direct(t.mem, 1) } else { None });
            if let Some((buf, offset)) = found {
                width = fit_width(offset, bpb, align, send!(buf,c"length";usize));
                if limited!(1) {
                    dm_log(c"[dm] [nvn-mtl] buffer texture %p declared with %u elements of format %#x, past the buffer that holds it: viewed with the %lu that fit (later cases are not logged)".as_ptr(),t.mem,d.width,d.format,width)
                }
                if width == 0 {
                    return None;
                }
                (buf, offset)
            } else {
                if !t.pool.is_null()
                    && nvn_sparse_pool(t.pool.cast()) != 0
                    && nvn_vpool_unmapped(t.mem) != 0
                {
                    if limited!(1) {
                        dm_log(c"[dm] [nvn-mtl] buffer texture %p (%llu bytes, format %#x) lies on unmapped pages of a sparse pool: treated as empty (reads 0, drops stores)".as_ptr(),t.mem,need,d.format)
                    }
                } else {
                    let mut note = [0; 256];
                    nvn_vpool_note(t.mem, note.as_mut_ptr(), note.len());
                    if feo_resolve_red(37) != 0 {
                        dm_log(c"[dm] [nvn-mtl] [RED] buffer texture storage is not in a memory pool (%p, %llu bytes, format %#x)%s".as_ptr(),t.mem,need,d.format,note.as_ptr())
                    }
                }
                return None;
            }
        };
        let row = match buffer_row(offset, width, bpb, align, send!(buf,c"length";usize)) {
            Ok(row) => row,
            Err(RowError::Misaligned) => {
                if feo_resolve_red(38) != 0 {
                    dm_log(c"[dm] [nvn-mtl] [RED] buffer texture offset %#llx not aligned to its %d-byte elements".as_ptr(),offset,bpb as i32)
                }
                return None;
            }
            Err(RowError::TooShort) => {
                if feo_resolve_red(166) != 0 {
                    dm_log(c"[dm] [nvn-mtl] [RED] buffer texture at pool offset %#llx, %lu elements of format %#x, ends too near its pool buffer's end for a view from the %lu-byte boundary below: the slot reads 0".as_ptr(),offset,d.width as usize,d.format,align)
                }
                return None;
            }
        };
        if offset != row.start && limited!(1) {
            dm_log(c"[dm] [nvn-mtl] buffer texture at pool offset %#llx, below Metal's %lu-byte alignment: viewed from %#llx, its coordinates moved by %lu elements (first case)".as_ptr(),offset,align,row.start,row.width-width)
        }
        let v = buffer_view(buf, pf, row);
        if v.0.is_null() && feo_resolve_red(39) != 0 {
            dm_log(
                c"[dm] [nvn-mtl] [RED] cannot create buffer texture: %u elements format %#x"
                    .as_ptr(),
                d.width,
                d.format,
            )
        }
        (!v.0.is_null()).then_some(v)
    }
}

unsafe fn atomic_texture(mt: Id) -> bool {
    unsafe {
        feo_resolve_pf_atomic(send!(mt,c"pixelFormat";usize)) != 0
            && send!(mt,c"usage";usize) & WRITE != 0
    }
}
unsafe fn linear_refresh(t: &Texture, cur: Id, root: Id) -> Option<Owned> {
    unsafe {
        let row = send!(root,c"bufferBytesPerRow";usize);
        let pf = send!(root,c"pixelFormat";usize);
        let align = feo_resolve_align(pf, 1);
        if t.mem == 0 || row == 0 {
            return None;
        }
        let height = send!(root,c"height";usize);
        let (buf, offset) = direct(t.mem, (row * height) as u64)?;
        if align != 0 && !offset.is_multiple_of(align) {
            return None;
        }
        if send!(root,c"buffer";Id) == buf && send!(root,c"bufferOffset";usize) == offset {
            return Some(retained(cur));
        }
        let width = send!(root,c"width";usize);
        let desc = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",usize=>pf,usize=>width,usize=>height,bool=>false;Id);
        send!(desc,c"setResourceOptions:",usize=>send!(buf,c"resourceOptions";usize);());
        let usage = send!(root,c"usage";usize) | if atomic_texture(root) { ATOMIC } else { 0 };
        send!(desc,c"setUsage:",usize=>usage;());
        let fresh = Owned(
            send!(buf,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>desc,usize=>offset,usize=>row;Id),
        );
        if fresh.0.is_null() {
            return None;
        }
        feo_resolve_add(fresh.0);
        if cur == root {
            own_upgrade(root, fresh.0, t.serial, fresh.0);
            feo_resolve_defer(root);
            return Some(fresh);
        }
        let v = view(
            fresh.0,
            cur,
            send!(cur,c"pixelFormat";usize),
            send!(fresh.0,c"mipmapLevelCount";usize),
            send!(fresh.0,c"arrayLength";usize),
        );
        if v.0.is_null() {
            feo_resolve_defer(fresh.0);
            return None;
        }
        own_upgrade(root, fresh.0, t.serial, v.0);
        feo_resolve_defer(root);
        Some(v)
    }
}
unsafe fn refresh(t: &Texture, cur: Id, root: Id) -> Option<Owned> {
    if t.d.target != 10 {
        return unsafe { linear_refresh(t, cur, root) };
    }
    let bpb = bytes(t.d.format);
    let need = t.d.width as u64 * bpb as u64;
    let mut s = BufferStamp::default();
    unsafe {
        let stb = Owned(feo_resolve_read_stamp(root, &mut s));
        if !stb.0.is_null() {
            let seq = nvn_sparse_log_seq(t.pool.cast());
            let physical = nvn_dirty_sparse_phys_writes();
            let shadow = nvn_sparse_shadow_gen();
            let writes = nvn_dirty_sparse_writes();
            let frame = own_hook_frame();
            let changed = s.untracked != 0
                || physical != s.physical
                || (shadow != s.shadow
                    && nvn_sparse_shadow_since(t.pool.cast(), t.mem, need, s.stamp) != 0);
            s.shadow = shadow;
            s.writes = writes;
            if seq == s.seq && !changed {
                feo_resolve_update_stamp(stb.0, &s, 0);
                return Some(retained(cur));
            }
            if need == 0 || t.mem == 0 {
                return None;
            }
            if direct(t.mem, need).is_none() {
                let end = mapped(t, need)?;
                if s.untracked == 0
                    && s.mapped_end == end
                    && nvn_sparse_since(t.pool.cast(), t.mem, need, s.generation, s.stamp) == 0
                {
                    s.seq = seq;
                    s.physical = physical;
                    s.own = nvn_dirty_own_writes();
                    s.frame = frame;
                    feo_resolve_update_stamp(stb.0, &s, 1);
                    return Some(retained(cur));
                }
            }
        } else {
            if bpb == 0 || t.mem == 0 {
                return None;
            }
            let full = direct(t.mem, need);
            let run = full.or_else(|| direct(t.mem, 1));
            let more = if full.is_none() {
                mapped(t, need)
            } else {
                None
            };
            if run.is_none() && more.is_none() {
                return None;
            }
            let align = feo_resolve_align(send!(root,c"pixelFormat";usize), 0);
            if let Some((buf, offset)) = run {
                let lead = offset % align;
                let available = (send!(root,c"width";usize) * bpb).saturating_sub(lead);
                if more.is_none_or(|end| end <= available as u64)
                    && send!(root,c"buffer";Id) == buf
                    && send!(root,c"bufferOffset";usize) == offset - lead
                {
                    return Some(retained(cur));
                }
            }
        }
        let fresh = buffer_texture(t)?;
        feo_resolve_add(fresh.0);
        own_upgrade(root, fresh.0, t.serial, fresh.0);
        if !stb.0.is_null() {
            feo_resolve_clear_buffer(stb.0)
        }
        feo_resolve_defer(root);
        Some(fresh)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_buffer(t: &Texture) -> Id {
    unsafe { buffer_texture(t) }.map_or(NIL, transfer)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_buf_tex_refresh(t: &Texture, cur: Id, root: Id) -> Id {
    if let Some(fresh) = unsafe { refresh(t, cur, root) } {
        transfer(fresh)
    } else {
        unsafe { own_drop_object(root) };
        NIL
    }
}

// 4-sample targets can share a heap with 2W x 2H single-sample storage
// only if the GPU places each sample over the matching NVN texel. Cache
// the live probe per format, geometry and pair of compression choices.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Pair {
    pf: usize,
    w: usize,
    h: usize,
    one_compressed: bool,
    four_compressed: bool,
}
unsafe extern "C" {
    fn feo_resolve_pipeline(pf: usize, bytes: *mut usize) -> Id;
    fn feo_resolve_cb() -> Id;
    fn feo_resolve_probe_note();
    fn feo_resolve_keys() -> *const Keys;
    fn feo_resolve_pair_owner(mt: Id, owner: Id, recycled: i32);
    fn feo_resolve_is_texture(obj: Id) -> i32;
    fn pair_shape(t: *const Texture) -> i32;
    fn pair_of(a: *const TexDesc, b: *const TexDesc) -> i32;
}
#[repr(C)]
struct Keys {
    image: *const c_void,
    recycled: *const c_void,
    pair: *const c_void,
    meta: *const c_void,
}
unsafe fn heap_size(d: Id) -> usize {
    unsafe {
        send!(feo_resolve_device(),c"heapTextureSizeAndAlignWithDescriptor:",Id=>d;SizeAlign).size
    }
}
unsafe fn place(heap: Id, d: Id) -> Owned {
    unsafe { Owned(send!(heap,c"newTextureWithDescriptor:offset:",Id=>d,usize=>0;Id)) }
}
fn fill_pattern(words: &mut [u32]) {
    // Keep each byte below 0x40 so no float format sees a NaN or infinity.
    for (i, w) in words.iter_mut().enumerate() {
        *w = ((i as u32).wrapping_mul(2654435761) >> 2 & 0x3f3f_3f3f) | 1;
    }
}
unsafe fn probe(k: Pair, one: Id, four: Id) -> u32 {
    unsafe {
        let mut bpp = 0;
        let pipeline = feo_resolve_pipeline(k.pf, &mut bpp);
        let d = class_new(c"MTLHeapDescriptor");
        let size = heap_size(one).max(heap_size(four));
        if pipeline.is_null() || bpp == 0 || size == 0 {
            return u32::MAX;
        }
        send!(d.0,c"setType:",usize=>1;());
        send!(d.0,c"setStorageMode:",usize=>2;());
        send!(d.0,c"setSize:",usize=>size;());
        let dev = feo_resolve_device();
        let heap = Owned(send!(dev,c"newHeapWithDescriptor:",Id=>d.0;Id));
        let t1 = place(heap.0, one);
        let t4 = place(heap.0, four);
        if t1.0.is_null() || t4.0.is_null() {
            return u32::MAX;
        }
        let row = k.w * bpp;
        let bytes = row * k.h;
        let pattern = Owned(send!(dev,c"newBufferWithLength:options:",usize=>bytes,usize=>0;Id));
        let count = Owned(send!(dev,c"newBufferWithLength:options:",usize=>4,usize=>0;Id));
        if pattern.0.is_null() || count.0.is_null() {
            return u32::MAX;
        }
        fill_pattern(core::slice::from_raw_parts_mut(
            send!(pattern.0,c"contents";*mut u32),
            bytes / 4,
        ));
        let errors = send!(count.0,c"contents";*mut u32);
        errors.write(0);
        // The placement heap is untracked. Finish the upload before
        // dispatching the comparison in its own command buffer.
        let cb = Owned(feo_resolve_cb());
        let be = send!(cb.0,c"blitCommandEncoder";Id);
        send!(be,c"copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
            Id=>pattern.0,usize=>0,usize=>row,usize=>bytes,Size=>Size(k.w,k.h,1),Id=>t1.0,usize=>0,usize=>0,Size=>Size(0,0,0);());
        send!(be,c"endEncoding";());
        send!(cb.0,c"commit";());
        send!(cb.0,c"waitUntilCompleted";());
        let cc = Owned(feo_resolve_cb());
        let ce = send!(cc.0,c"computeCommandEncoder";Id);
        for mt in [t1.0, t4.0] {
            send!(ce,c"useResource:usage:",Id=>mt,usize=>1;());
        }
        send!(ce,c"setComputePipelineState:",Id=>pipeline;());
        send!(ce,c"setTexture:atIndex:",Id=>t1.0,usize=>0;());
        send!(ce,c"setTexture:atIndex:",Id=>t4.0,usize=>1;());
        send!(ce,c"setBuffer:offset:atIndex:",Id=>count.0,usize=>0,usize=>0;());
        let grid = Size(send!(four,c"width";usize), send!(four,c"height";usize), 1);
        send!(ce,c"dispatchThreads:threadsPerThreadgroup:",Size=>grid,Size=>Size(8,8,1);());
        send!(ce,c"endEncoding";());
        send!(cc.0,c"commit";());
        send!(cc.0,c"waitUntilCompleted";());
        if send!(cb.0,c"status";usize) == 4 && send!(cc.0,c"status";usize) == 4 {
            errors.read()
        } else {
            u32::MAX
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pair_layout_ok(a: Id, b: Id, bad: &mut u32) -> i32 {
    static CACHE: Mutex<Vec<(Pair, u32)>> = Mutex::new(Vec::new());
    unsafe {
        let (one, four) = if send!(a,c"sampleCount";usize) > 1 {
            (b, a)
        } else {
            (a, b)
        };
        let compressed =
            |d| send!(d,c"allowGPUOptimizedContents";bool) && send!(d,c"usage";usize) & VIEW == 0;
        let k = Pair {
            pf: send!(one,c"pixelFormat";usize),
            w: send!(one,c"width";usize),
            h: send!(one,c"height";usize),
            one_compressed: compressed(one),
            four_compressed: compressed(four),
        };
        if let Some((_, value)) = CACHE.lock().unwrap().iter().find(|(key, _)| key == &k) {
            *bad = *value;
            return i32::from(*bad == 0);
        }
        let start = std::time::Instant::now();
        *bad = probe(k, one, four);
        feo_resolve_probe_note();
        let why = match *bad {
            0 => c"every sample at its NVN texel",
            u32::MAX => c"not checked (no scratch heap or no kernel)",
            _ => c"samples elsewhere",
        };
        dm_log(c"[dm] [nvn-mtl] storage pair layout: %lux%lu format %lu (compression %d / %d) over its 4-sample half: %s (checked in %.2f ms)".as_ptr(),
            k.w,k.h,k.pf,k.one_compressed as i32,k.four_compressed as i32,why.as_ptr(),start.elapsed().as_secs_f64()*1000.);
        let mut cache = CACHE.lock().unwrap();
        if cache.len() < 32 {
            cache.push((k, *bad))
        }
        i32::from(*bad == 0)
    }
}
unsafe fn copy_desc(mt: Id, full: bool) -> Owned {
    unsafe {
        let d = class_new(c"MTLTextureDescriptor");
        macro_rules! copy_field{
            ($read:literal,$write:literal)=>{send!(d.0,$write,usize=>send!(mt,$read;usize);())}
        }
        copy_field!(c"textureType", c"setTextureType:");
        copy_field!(c"pixelFormat", c"setPixelFormat:");
        copy_field!(c"width", c"setWidth:");
        copy_field!(c"height", c"setHeight:");
        if full {
            copy_field!(c"depth", c"setDepth:");
            copy_field!(c"arrayLength", c"setArrayLength:");
            copy_field!(c"mipmapLevelCount", c"setMipmapLevelCount:");
        }
        copy_field!(c"sampleCount", c"setSampleCount:");
        copy_field!(c"storageMode", c"setStorageMode:");
        if full {
            copy_field!(c"cpuCacheMode", c"setCpuCacheMode:");
            copy_field!(c"hazardTrackingMode", c"setHazardTrackingMode:");
            copy_field!(c"resourceOptions", c"setResourceOptions:");
        } else {
            copy_field!(c"usage", c"setUsage:");
            send!(d.0,c"setAllowGPUOptimizedContents:",bool=>send!(mt,c"allowGPUOptimizedContents";bool);());
        }
        d
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_pair(t: &Texture, d0: Id) -> Id {
    unsafe {
        if pair_shape(t) == 0 {
            return NIL;
        }
        let desc = t.d;
        let mut other = Owned(NIL);
        {
            let _lock = OwnerLock::acquire();
            each_alias(t, |k, mt| {
                if other.0.is_null() && pair_of(&desc, &k.d) != 0 && feo_resolve_is_texture(mt) != 0
                {
                    other = retained(mt)
                }
            });
        }
        let o = other.0;
        if o.is_null() {
            return NIL;
        }
        let keys = &*feo_resolve_keys();
        let mut owner = objc_getAssociatedObject(o, keys.image);
        let recycled = owner.is_null();
        if recycled {
            owner = objc_getAssociatedObject(o, keys.recycled)
        }
        let heap = if owner.is_null() {
            NIL
        } else {
            send!(o,c"heap";Id)
        };
        let d = Owned(send!(d0,c"copy";Id));
        send!(d.0,c"setAllowGPUOptimizedContents:",bool=>send!(o,c"allowGPUOptimizedContents";bool);());
        let usage = send!(d.0,c"usage";usize) | (send!(o,c"usage";usize) & VIEW);
        send!(d.0,c"setUsage:",usize=>usage;());
        let reason = if heap.is_null() || send!(o,c"heapOffset";usize) != 0 {
            Some(c"is not at the start of a heap of the host's")
        } else {
            let other_d = copy_desc(o, false);
            let size = heap_size(d.0);
            let mut bad = 0;
            if size == 0 || size != heap_size(other_d.0) || size > send!(heap,c"size";usize) {
                Some(c"takes another number of bytes in Metal")
            } else if pair_layout_ok(d.0, other_d.0, &mut bad) != 0 {
                None
            } else if bad == u32::MAX {
                Some(c"could not be checked against it on this GPU")
            } else {
                Some(c"this GPU lays out otherwise (its samples are not at NVN's texels)")
            }
        };
        if let Some(reason) = reason {
            if feo_resolve_red(174) != 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] storage pair: ser=%llu %ux%u %d-sample format %#x shares its pool bytes with a %ux%u %d-sample texture that %s; kept apart, so what is drawn through one is not seen through the other".as_ptr(),t.serial,desc.width,desc.height,desc.samples,desc.format,send!(o,c"width";usize) as u32,send!(o,c"height";usize) as u32,send!(o,c"sampleCount";usize) as i32,reason.as_ptr())
            }
            return NIL;
        }
        let mt = place(heap, d.0);
        if mt.0.is_null() {
            return NIL;
        }
        feo_resolve_pair_owner(mt.0, owner, recycled as i32);
        feo_resolve_add(mt.0);
        if limited!(6) {
            dm_log(c"[dm] [nvn-mtl] storage pair: ser=%llu %ux%u %d-sample format %#x is placed over the %lux%lu %lu-sample texture at its pool bytes (%llu MB, compression %d)".as_ptr(),
            t.serial,desc.width,desc.height,desc.samples,desc.format,send!(o,c"width";usize),send!(o,c"height";usize),send!(o,c"sampleCount";usize),send!(heap,c"size";usize)>>20,send!(d.0,c"allowGPUOptimizedContents";bool) as i32)
        }
        transfer(mt)
    }
}

// Resolution families share one heap. Compression metadata is valid for
// one geometry at a time. A partial write after switching must initialize
// all levels, while a full write can directly mark that geometry valid.
#[repr(C)]
struct ClearColor(f64, f64, f64, f64);
#[repr(C)]
struct ImageEntry {
    texture: Texture,
    pool_prev: *const ImageEntry,
    pool_next: *const ImageEntry,
    loc_prev: *const ImageEntry,
    loc_next: *const ImageEntry,
}
const _: () = assert!(offset_of!(ImageEntry, loc_next) == 152);
unsafe extern "C" {
    fn feo_resolve_family(mt: Id, wh: *mut u64) -> Id;
    fn feo_resolve_valid(owner: Id, wh: u64);
    fn feo_resolve_compressed(owner: Id) -> i32;
    fn feo_resolve_matches(owner: Id, wh: u64) -> i32;
    fn feo_resolve_stop(clear: i32);
    fn feo_resolve_close_blit();
    fn feo_resolve_render_clear(pass: Id);
    fn feo_resolve_written(mt: Id, clear: i32);
    fn feo_resolve_zeros(row: usize) -> Id;
    fn feo_resolve_zero_copy(buf: Id, mt: Id, level: usize, row: usize, size: Size, y: usize);
    fn feo_resolve_new_family(t: *const Texture, size: usize, source: Id, compressed: i32) -> Id;
    fn feo_resolve_heap(owner: Id) -> Id;
    fn feo_resolve_init(mt: Id);
    fn feo_resolve_head(t: *const Texture) -> *const ImageEntry;
    fn feo_resolve_nocomp() -> i32;
    fn feo_resolve_skip(mt: Id) -> i32;
    fn feo_resolve_is_valid(mt: Id) -> i32;
    fn feo_resolve_blit() -> Id;
    fn feo_resolve_copy(enc: Id, src: Id, dst: Id, level: usize, slice: usize, size: Size);
    fn feo_resolve_end_compression(owner: Id);
    fn feo_resolve_upgrade(src: Id, dst: Id);
    fn feo_resolve_dirty();
    fn family_shape(t: *const c_void) -> i32;
    fn nvn_flushed(mem: *const c_void, size: u64) -> i32;
    fn mem_any(mem: *const u8, size: u64) -> i32;
    fn mtl_pf_bytes(pf: usize) -> usize;
}
unsafe fn root_texture(mut mt: Id) -> Id {
    unsafe {
        loop {
            let parent = send!(mt,c"parentTexture";Id);
            if parent.is_null() {
                return mt;
            }
            mt = parent;
        }
    }
}
fn mip(size: usize, level: usize) -> usize {
    size.checked_shr(level as u32).unwrap_or_default().max(1)
}
fn clear_rows(
    width: usize,
    height: usize,
    levels: usize,
    bpp: usize,
    length: usize,
    mut emit: impl FnMut(usize, usize, Size, usize),
) {
    for l in 0..levels {
        let w = mip(width, l);
        let h = mip(height, l);
        let row = w * bpp;
        let step = (length / row).min(h).max(1);
        for y in (0..h).step_by(step) {
            emit(l, row, Size(w, step.min(h - y), 1), y)
        }
    }
}
unsafe fn clear_attachment(a: Id, base: Id, level: usize) {
    unsafe {
        send!(a,c"setTexture:",Id=>base;());
        send!(a,c"setLevel:",usize=>level;());
        send!(a,c"setLoadAction:",usize=>2;());
        send!(a,c"setStoreAction:",usize=>1;());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fam_clear_whole(texture: Id) {
    if texture.is_null() {
        return;
    }
    unsafe {
        let base = root_texture(texture);
        let mut wh = 0;
        let owner = Owned(feo_resolve_family(base, &mut wh));
        feo_resolve_stop(1);
        let levels = send!(base,c"mipmapLevelCount";usize);
        let pf = send!(base,c"pixelFormat";usize);
        if send!(base,c"usage";usize) & RENDER != 0 {
            feo_resolve_close_blit();
            let depth = matches!(pf, 250 | 252 | 260);
            let stencil = matches!(pf, 253 | 260);
            for l in 0..levels {
                let pass = class_new(c"MTL4RenderPassDescriptor");
                if !depth && !stencil {
                    let colors = send!(pass.0,c"colorAttachments";Id);
                    let a = send!(colors,c"objectAtIndexedSubscript:",usize=>0;Id);
                    clear_attachment(a, base, l);
                    send!(a,c"setClearColor:",ClearColor=>ClearColor(0.,0.,0.,0.);());
                }
                if depth {
                    let a = send!(pass.0,c"depthAttachment";Id);
                    clear_attachment(a, base, l);
                    send!(a,c"setClearDepth:",f64=>0.;());
                }
                if stencil {
                    let a = send!(pass.0,c"stencilAttachment";Id);
                    clear_attachment(a, base, l);
                    send!(a,c"setClearStencil:",u32=>0;());
                }
                feo_resolve_render_clear(pass.0);
            }
            feo_resolve_written(base, 1);
        } else {
            let bpp = mtl_pf_bytes(pf);
            if bpp != 0 {
                let width = send!(base,c"width";usize);
                let zero = Owned(feo_resolve_zeros(width * bpp));
                if !zero.0.is_null() {
                    clear_rows(
                        width,
                        send!(base,c"height";usize),
                        levels,
                        bpp,
                        send!(zero.0,c"length";usize),
                        |l, row, size, y| feo_resolve_zero_copy(zero.0, base, l, row, size, y),
                    );
                }
            }
        }
        if !owner.0.is_null() {
            feo_resolve_valid(owner.0, wh)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fam_prepare_write(mt: Id, full: i32) {
    unsafe {
        let mut wh = 0;
        let owner = Owned(feo_resolve_family(mt, &mut wh));
        if owner.0.is_null() || feo_resolve_matches(owner.0, wh) != 0 {
            return;
        }
        if full != 0 {
            feo_resolve_valid(owner.0, wh)
        } else {
            fam_clear_whole(mt)
        }
    }
}
struct HeapPlan {
    capacity: usize,
    largest: Owned,
}
impl HeapPlan {
    unsafe fn consider(&mut self, d: Id) {
        unsafe {
            let size = heap_size(d);
            if size > self.capacity {
                self.capacity = size;
                self.largest = retained(d)
            }
        }
    }
}
// Operates on the existing intrusive list under g_smu, without allocating
// a transient list of descriptor copies for each materialized texture.
unsafe fn for_images(mut head: *const ImageEntry, format: i32, mut visit: impl FnMut(&Texture)) {
    unsafe {
        while let Some(entry) = head.as_ref() {
            if entry.texture.d.format == format {
                visit(&entry.texture)
            }
            head = entry.loc_next;
        }
    }
}
unsafe fn uncompressed(d: Id, usage: usize) {
    unsafe {
        send!(d,c"setUsage:",usize=>usage;());
        send!(d,c"setAllowGPUOptimizedContents:",bool=>false;());
    }
}
unsafe fn added_usage(mt: Id, extra: usize) -> usize {
    unsafe {
        if extra & WRITE != 0 && feo_resolve_pf_atomic(send!(mt,c"pixelFormat";usize)) != 0 {
            extra | ATOMIC
        } else {
            extra
        }
    }
}
unsafe fn upgraded_desc(mt: Id, usage: usize) -> Owned {
    unsafe {
        let d = copy_desc(mt, true);
        let extra = if send!(mt,c"sampleCount";usize) <= 1 {
            added_usage(mt, usage)
        } else {
            0
        };
        uncompressed(
            d.0,
            send!(mt,c"usage";usize) | extra | if atomic_texture(mt) { ATOMIC } else { 0 },
        );
        d
    }
}
unsafe fn family_place(owner: Id, d: Id) -> Option<Owned> {
    unsafe {
        let mt = place(feo_resolve_heap(owner), d);
        if mt.0.is_null() {
            return None;
        }
        objc_setAssociatedObject(mt.0, (*feo_resolve_keys()).image, owner, 1);
        Some(mt)
    }
}
fn slices(kind: usize, layers: usize) -> usize {
    match kind {
        7 => 1,
        5 | 6 => layers * 6,
        _ => layers,
    }
}
unsafe fn migrate_contents(old: Id, new: Id) {
    unsafe {
        let enc = Owned(feo_resolve_blit());
        let kind = send!(old,c"textureType";usize);
        let n = slices(kind, send!(old,c"arrayLength";usize));
        let w = send!(old,c"width";usize);
        let h = send!(old,c"height";usize);
        let z = if kind == 7 {
            send!(old,c"depth";usize)
        } else {
            1
        };
        for l in 0..send!(old,c"mipmapLevelCount";usize) {
            let size = Size(mip(w, l), mip(h, l), mip(z, l));
            for s in 0..n {
                feo_resolve_copy(enc.0, old, new, l, s, size)
            }
        }
        feo_resolve_written(new, 0);
    }
}
struct Sibling {
    old: Owned,
    descriptor: Owned,
}
unsafe fn migrate(t: &Texture, base: Id, usage: usize) -> Option<Owned> {
    if t.pool.is_null() || base.is_null() {
        return None;
    }
    unsafe {
        let base = root_texture(base);
        let owner = Owned(feo_resolve_family(base, null_mut()));
        if owner.0.is_null() {
            return None;
        }
        let check = usage & !ATOMIC;
        let atomic = usage & ATOMIC != 0 && !atomic_texture(base);
        if feo_resolve_compressed(owner.0) == 0
            && (check == 0 || send!(base,c"usage";usize) & check == check)
            && !atomic
        {
            return Some(retained(base));
        }
        feo_resolve_stop(0);
        let mut plan = HeapPlan {
            capacity: 0,
            largest: Owned(NIL),
        };
        let mut siblings: Vec<Sibling> = Vec::new();
        let keys = &*feo_resolve_keys();
        {
            let _guard = OwnerLock::acquire();
            each_alias(t, |_, mt| {
                if feo_resolve_is_texture(mt) == 0
                    || objc_getAssociatedObject(mt, keys.image) != owner.0
                    || siblings.iter().any(|s| s.old.0 == mt)
                {
                    return;
                }
                // Retain the exact descriptor measured here for placement,
                // avoiding a second descriptor construction per sibling.
                let descriptor = upgraded_desc(mt, usage);
                plan.consider(descriptor.0);
                siblings.push(Sibling {
                    old: retained(mt),
                    descriptor,
                });
            });
            for_images(feo_resolve_head(t), t.d.format, |other| {
                let d = Owned(feo_resolve_desc(other));
                if d.0.is_null() {
                    return;
                }
                if other.d.samples <= 1 {
                    send!(d.0,c"setUsage:",usize=>send!(d.0,c"usage";usize)|added_usage(d.0,usage);());
                }
                send!(d.0,c"setAllowGPUOptimizedContents:",bool=>false;());
                plan.consider(d.0);
            });
        }
        if siblings.is_empty() || plan.capacity == 0 || plan.largest.0.is_null() {
            return None;
        }
        let replacement = Owned(feo_resolve_new_family(t, plan.capacity, base, 0));
        if replacement.0.is_null() {
            return None;
        }
        let zero = family_place(replacement.0, plan.largest.0);
        if let Some(zero) = zero.as_ref() {
            feo_resolve_init(zero.0)
        }
        let mut new = Vec::with_capacity(siblings.len());
        let mut base_index = None;
        for sibling in &siblings {
            let mt = family_place(replacement.0, sibling.descriptor.0)?;
            for key in [keys.meta, keys.pair] {
                let attached = objc_getAssociatedObject(sibling.old.0, key);
                if !attached.is_null() {
                    objc_setAssociatedObject(mt.0, key, attached, 1)
                }
            }
            feo_resolve_add(mt.0);
            if sibling.old.0 == base {
                base_index = Some(new.len())
            }
            new.push(mt);
        }
        let compressed = feo_resolve_compressed(owner.0) != 0;
        let mut copy_only = base_index;
        if !compressed && copy_only.is_none() {
            let mut largest = 0;
            for (i, sibling) in siblings.iter().enumerate() {
                let bytes = send!(sibling.old.0,c"allocatedSize";usize);
                if copy_only.is_none() || bytes > largest {
                    copy_only = Some(i);
                    largest = bytes
                }
            }
        }
        for (i, sibling) in siblings.iter().enumerate() {
            let old = sibling.old.0;
            if feo_resolve_skip(old) != 0 {
                continue;
            }
            if if compressed {
                feo_resolve_is_valid(old) != 0
            } else {
                copy_only == Some(i)
            } {
                migrate_contents(old, new[i].0);
            }
        }
        {
            let _guard = OwnerLock::acquire();
            for (s, n) in siblings.iter().zip(&new) {
                own_rename_locked(s.old.0, n.0, 0);
            }
            own_epoch();
        }
        if compressed {
            feo_resolve_end_compression(owner.0)
        }
        for (s, n) in siblings.iter().zip(&new) {
            feo_resolve_upgrade(s.old.0, n.0)
        }
        feo_resolve_dirty();
        if limited!(8) {
            dm_log(c"[dm] [nvn-mtl] resolution family migrated: pool=%p+%#llx format %#x usage +%#lx (%lu sibling(s), %.1f MB)".as_ptr(),
            t.pool,t.offset,t.d.format,usage,siblings.len(),plan.capacity as f64/1048576.)
        }
        base_index.map(|i| new.swap_remove(i))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_migrate(t: *const Texture, base: Id, usage: usize) -> Id {
    unsafe {
        t.as_ref()
            .and_then(|t| migrate(t, base, usage))
            .map_or(NIL, transfer)
    }
}
fn check_size(flags: u32, format: i32, mem: u64, size: u64, offset: i64, largest: u64) -> u64 {
    if flags & (CPU_NO_ACCESS | VIRTUAL) != 0
        || (0x31..=0x36).contains(&format)
        || mem == 0
        || offset < 0
    {
        0
    } else {
        size.saturating_sub(offset as u64).min(largest)
    }
}
unsafe fn image_texture(t: &Texture, d0: Id) -> Option<Owned> {
    unsafe {
        if family_shape(core::ptr::from_ref(t).cast()) == 0 || (*t.pool).mem == 0 {
            return None;
        }
        let mut multi = t.d.levels > 1;
        let mut plain = feo_resolve_nocomp() != 0 || multi;
        let mut d = if plain {
            let d = Owned(send!(d0,c"copy";Id));
            send!(d.0,c"setAllowGPUOptimizedContents:",bool=>false;());
            d
        } else {
            retained(d0)
        };
        let size = heap_size(d.0);
        if size == 0 {
            return None;
        }
        let mut plan = HeapPlan {
            capacity: size,
            largest: retained(d.0),
        };
        let mut max_guest = t.layout.size;
        let mut owner = Owned(NIL);
        let mut family = false;
        let required = send!(d.0,c"usage";usize);
        let mut owner_usage = required;
        let image_key = (*feo_resolve_keys()).image;
        {
            let _guard = OwnerLock::acquire();
            each_alias(t, |key, mt| {
                if key.d.format != t.d.format {
                    return;
                }
                let candidate = objc_getAssociatedObject(mt, image_key);
                if candidate.is_null() {
                    return;
                }
                let usage = send!(mt,c"usage";usize) | if atomic_texture(mt) { ATOMIC } else { 0 };
                if usage & required != required {
                    return;
                }
                let compressed = feo_resolve_compressed(candidate) != 0;
                let need = if usage != required || (!plain && !compressed) {
                    let copy = Owned(send!(d0,c"copy";Id));
                    send!(copy.0,c"setUsage:",usize=>usage;());
                    if !compressed {
                        send!(copy.0,c"setAllowGPUOptimizedContents:",bool=>false;());
                    }
                    heap_size(copy.0)
                } else {
                    size
                };
                let capacity = send!(feo_resolve_heap(candidate),c"size";usize);
                if need != 0
                    && capacity >= need
                    && (owner.0.is_null()
                        || capacity < send!(feo_resolve_heap(owner.0),c"size";usize))
                {
                    owner = retained(candidate);
                    owner_usage = usage;
                }
            });
            if !owner.0.is_null() {
                let compressed = feo_resolve_compressed(owner.0) != 0;
                if owner_usage != required || (!plain && !compressed) {
                    if d.0 == d0 {
                        d = Owned(send!(d0,c"copy";Id))
                    }
                    send!(d.0,c"setUsage:",usize=>owner_usage;());
                    if !compressed {
                        send!(d.0,c"setAllowGPUOptimizedContents:",bool=>false;());
                    }
                }
            } else {
                let head = feo_resolve_head(t);
                for_images(head, t.d.format, |other| {
                    family |= other.d.width != t.d.width || other.d.height != t.d.height;
                    max_guest = max_guest.max(other.layout.size);
                    multi |= other.d.levels > 1;
                });
                if family {
                    if multi && !plain {
                        plain = true;
                        d = Owned(send!(d0,c"copy";Id));
                        send!(d.0,c"setAllowGPUOptimizedContents:",bool=>false;());
                        plan = HeapPlan {
                            capacity: heap_size(d.0),
                            largest: retained(d.0),
                        };
                        if plan.capacity == 0 {
                            return None;
                        }
                    }
                    for_images(head, t.d.format, |other| {
                        let od = Owned(feo_resolve_desc(other));
                        if od.0.is_null() {
                            return;
                        }
                        if plain {
                            send!(od.0,c"setAllowGPUOptimizedContents:",bool=>false;());
                        }
                        plan.consider(od.0);
                    })
                }
            }
        }
        let fresh = owner.0.is_null();
        if fresh {
            if !family {
                return None;
            }
            let flags = (*t.pool).flags;
            let n = check_size(
                flags,
                t.d.format,
                t.mem,
                (*t.pool).size,
                t.offset,
                max_guest,
            );
            if n != 0
                && (flags & CPU_UNCACHED != 0 || nvn_flushed(t.mem as *const c_void, n) != 0)
                && mem_any(t.mem as *const u8, n) != 0
            {
                return None;
            }
            owner = Owned(feo_resolve_new_family(
                t,
                plan.capacity,
                d.0,
                i32::from(!plain),
            ));
            if owner.0.is_null() {
                return None;
            }
        }
        let mt = family_place(owner.0, d.0)?;
        feo_resolve_add(mt.0);
        if fresh {
            if plan.largest.0 == d.0 {
                feo_resolve_init(mt.0)
            } else {
                let zero = family_place(owner.0, plan.largest.0)?;
                feo_resolve_init(zero.0);
            }
        }
        Some(mt)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_image(t: &Texture, d0: Id) -> Id {
    unsafe { image_texture(t, d0).map_or(NIL, transfer) }
}

#[repr(C)]
struct Reupload {
    span: *const c_void,
    stamp: u64,
    vgen: u64,
    sub: u64,
    stored: u32,
    sparse: i32,
}
unsafe extern "C" {
    fn getpagesize() -> i32;
    fn snprintf(out: *mut c_char, len: usize, format: *const c_char, ...) -> i32;
    fn nvn_sparse_dirty_info(
        pool: *const c_void,
        a: u64,
        n: u64,
        generation: u64,
        stamp: u64,
        info: *mut u32,
    ) -> i32;
    fn nvn_dirty_since_except(
        span: *const c_void,
        a: usize,
        len: usize,
        stamp: u64,
        ex: *const [usize; 2],
        nex: i32,
        first: *mut usize,
    ) -> usize;
    fn own_tex_end_locked(t: *mut Texture) -> i32;
    fn feo_resolve_released(depth: i32);
    fn feo_resolve_remove(serial: u64);
    #[link_name = "tex_alias_key"]
    fn alias_words(t: *const core::ffi::c_void) -> AliasWords;
    fn own_alias_touch_serial_locked(serial: u64, k: *const Key, twins: *const u8) -> i32;
    fn feo_surface_retire(t: *const Texture);
    fn vtex_del(serial: u64);
    fn serial_del(serial: u64);
    fn movie_tex_retire(t: *const Texture);
    fn treg_retire_serial(serial: u64);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_reupload(
    t: &Texture,
    pk: &Reupload,
    taken: u32,
    bytes: u64,
    ns: u64,
    used_cpu: i32,
) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("DM_NVN_REUPLOADS").is_some()) || !limited!(400) {
        return;
    }
    let d = t.d;
    let size = t.layout.size;
    let mut pages = [0; 192];
    let mut upload = [0; 64];
    unsafe {
        if pk.sparse != 0 {
            let how = if used_cpu != 0 { c"CPU" } else { c"GPU" };
            let mut info = [0; 5];
            if nvn_sparse_dirty_info(
                t.pool.cast(),
                t.mem,
                size,
                pk.vgen,
                pk.stamp,
                info.as_mut_ptr(),
            ) != 0
            {
                snprintf(pages.as_mut_ptr(),pages.len(),c"a sparse pool's (mapped %u/%llu 4KB: remapped %u, shadow %u, phys-dirty %u, untracked %u; %s)".as_ptr(),
                    info[0],size.div_ceil(4096),info[1],info[2],info[3],info[4],how.as_ptr());
            } else {
                snprintf(
                    pages.as_mut_ptr(),
                    pages.len(),
                    c"a sparse pool's (vpool missing; %s)".as_ptr(),
                    how.as_ptr(),
                );
            }
        } else {
            let mut first = 0;
            let n = nvn_dirty_since_except(
                pk.span,
                t.mem as usize,
                size as usize,
                pk.stamp,
                null(),
                0,
                &mut first,
            );
            if n == usize::MAX {
                snprintf(pages.as_mut_ptr(), pages.len(), c"untracked".as_ptr());
            } else {
                let mut level = 0;
                let mut layer = 0;
                let stride = t.layout.layer_size;
                if n != 0 && stride != 0 {
                    let offset = (first as u64).wrapping_sub(t.mem);
                    layer = (offset / stride) as u32;
                    while level + 1 < d.levels
                        && nvn_tex_level_offset(&d, level + 1) <= offset % stride
                    {
                        level += 1
                    }
                }
                snprintf(
                    pages.as_mut_ptr(),
                    pages.len(),
                    c"%zu of %zu, the first in layer %u level %u".as_ptr(),
                    n,
                    size.div_ceil(getpagesize() as u64),
                    layer,
                    level,
                );
            }
        }
        let detail = if taken == 0 {
            c"read whole".as_ptr()
        } else {
            snprintf(
                upload.as_mut_ptr(),
                upload.len(),
                c"%.1f MB read, %u images copied from the texture it replaces".as_ptr(),
                bytes as f64 / 1048576.,
                taken,
            );
            upload.as_ptr()
        };
        dm_log(c"[dm] [nvn-mtl] re-upload ser=%llu %ux%ux%u format %#x target %d levels %u: %.1f MB, %s, %.2f ms, frame %llu submission %llu; pages written since its upload: %s; GPU writes stored into its storage since then: %u".as_ptr(),
            t.serial,d.width,d.height,d.depth,d.format,d.target,d.levels,size as f64/1048576.,detail,ns as f64/1e6,own_hook_frame(),pk.sub,pages.as_ptr(),pk.stored);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_release(t: *mut Texture) -> i32 {
    unsafe {
        let serial = (*t).serial;
        if serial == 0 {
            return 1;
        }
        let live;
        {
            let _lock = OwnerLock::acquire();
            live = own_tex_end_locked(t);
            // A game can finalize a copy while the original is still live.
            if live < 0 {
                return 0;
            }
            if live != 0 {
                let format = (*t).d.format;
                feo_resolve_released(i32::from((0x31..=0x36).contains(&format)));
                // Refresh the alias grace window. Its pool pointer is only
                // a key and may already refer to a destroyed pool.
                let k = tex_alias_key(t.cast());
                own_alias_touch_serial_locked(serial, &k, srgb_twins(k.d.format as u32));
            }
            feo_resolve_remove(serial);
            feo_surface_retire(t);
        }
        vtex_del(serial);
        serial_del(serial);
        if live != 0 {
            movie_tex_retire(t);
            treg_retire_serial(serial)
        }
        1
    }
}

unsafe extern "C" {
    fn getenv(name: *const c_char) -> *mut c_char;
    fn sscanf(s: *const c_char, format: *const c_char, ...) -> i32;
    fn malloc(size: usize) -> Id;
    fn free(p: Id);
    fn nvn_sparse_copy(pool: *const c_void, dst: *mut u8, a: u64, n: u64) -> u64;
    fn nvn_ft_written(t: *const c_void) -> i32;
    fn tex_cpu_content(t: *const Texture) -> i32;
    fn tex_unc(t: *const Texture) -> i32;
    fn tex_storage_ok(t: *const Texture, unc: i32) -> i32;
    fn tex_storage_readable(t: *const Texture) -> i32;
    fn linear_storage_ok(t: *const core::ffi::c_void) -> i32;
    fn linear_gpu_may_write(t: *const core::ffi::c_void) -> i32;
    fn cpu_unc_take(t: *const Texture);
    fn mtl_tex_cpu_written(t: *const c_void);
    fn own_view_drop_stale(serial: u64, v: Id) -> i32;
    fn own_alias_take(serial: u64, key: *const Key) -> Id;
    fn own_alias_take_retired(key: *const Key) -> Id;
    fn own_alias_publish(serial: u64, key: *const Key, mt: Id) -> Id;
    fn own_alias_publish_retired(key: *const Key, mt: Id) -> Id;
    fn own_tex_live(serial: u64) -> i32;
    fn own_alias_overlaps(key: *const Key) -> i32;
    fn feo_resolve_shared(t: *const Texture) -> Id;
    fn feo_resolve_fit(t: *const Texture) -> i32;
    fn feo_resolve_record(serial: u64);
    fn feo_resolve_object(mt: Id) -> i32;
    fn feo_resolve_look(t: *const Texture, mt: Id);
    fn feo_resolve_used(mt: Id);
    fn feo_resolve_meta(mt: Id, t: *const Texture, kind: i32);
    fn feo_resolve_bcp(t: *const Texture) -> i32;
    fn feo_resolve_linear(t: *const Texture, unmapped: *mut i32) -> Id;
    fn feo_resolve_sparse(t: *const Texture) -> Id;
    fn feo_resolve_fits(t: *const Texture, usage: usize) -> i32;
    fn feo_resolve_recycled(t: *const Texture, d: Id) -> Id;
    fn feo_resolve_bcp_fill(t: *const Texture, mt: Id) -> i32;
    fn feo_resolve_init_fill(t: *const Texture, mt: Id) -> i32;
    fn feo_resolve_zero_rt(t: *const Texture, mt: Id);
    fn feo_resolve_profile() -> i32;
    fn feo_resolve_register(mt: Id, serial: u64, unheld: i32);
}

#[derive(Default)]
struct Info {
    seen: Vec<u64>,
    lookups: u64,
}
impl Info {
    fn log(&mut self, serial: u64) -> bool {
        if self.seen.contains(&serial) {
            return false;
        }
        self.lookups += 1;
        if self.lookups > 40 && !self.lookups.is_multiple_of(600) {
            return false;
        }
        if self.seen.len() < 64 {
            self.seen.push(serial)
        } else {
            self.seen[self.lookups as usize % 64] = serial
        }
        true
    }
}
impl Texture {
    unsafe fn sparse(&self) -> bool {
        !self.pool.is_null() && unsafe { nvn_sparse_pool(self.pool.cast()) } != 0
    }
    unsafe fn non_zero(&self) -> usize {
        let n = self.layout.size as usize;
        if self.mem == 0 || n > 64 << 20 {
            return 0;
        }
        unsafe {
            let scratch = if self.sparse() { malloc(n) } else { NIL };
            let data = if scratch.is_null() {
                self.mem as *const u8
            } else {
                nvn_sparse_copy(self.pool.cast(), scratch.cast(), self.mem, n as u64);
                scratch.cast()
            };
            let mut nz = 0;
            for i in 0..n {
                nz += usize::from(data.add(i).read() != 0)
            }
            free(scratch);
            nz
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_info(t: &Texture, packaged: i32) {
    static FILTER: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    static INFO: Mutex<Info> = Mutex::new(Info {
        seen: Vec::new(),
        lookups: 0,
    });
    let first = FILTER.get().is_none();
    let filter = FILTER.get_or_init(|| unsafe {
        let e = getenv(c"DM_NVN_TEXINFO".as_ptr());
        let (mut w, mut h) = (0, 0);
        (!e.is_null() && sscanf(e, c"%ux%u".as_ptr(), &raw mut w, &raw mut h) == 2)
            .then_some((w, h))
    });
    let d = t.d;
    if *filter != Some((d.width, d.height)) {
        return;
    }
    {
        let mut state = INFO.lock().unwrap();
        if !first && d.flags & 8 == 0 {
            unsafe { feo_resolve_record(t.serial) }
        }
        if !state.log(t.serial) {
            return;
        }
    }
    unsafe {
        let flags = if t.pool.is_null() { 0 } else { (*t.pool).flags };
        dm_log(c"[dm] [nvn-mtl] TEXINFO ser=%llu swizzled=%d has_layout=%d mem=%p pool=%p(%#x) off=%#llx target=%d format=%#x flags=%#x samples=%d %ux%ux%u levels=%u stride=%u pkg_layout=%#x storage %llu bytes non-zero %llu".as_ptr(),
            t.serial,packaged,t.has_layout as i32,t.mem,t.pool,flags,t.offset,d.target,d.format,d.flags,d.samples,d.width,d.height,d.depth,d.levels,d.stride,d.pkg_layout as u32,t.layout.size,t.non_zero());
    }
}

// Only the submit thread can materialize CPU content. A matching package
// must win over creating a second independent GPU texture for those bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_first(t: &Texture) -> i32 {
    unsafe {
        let raw = core::ptr::from_ref(t).cast();
        if t.mem != 0 && nvn_ft_written(raw) != 0 {
            return 1;
        }
        if tex_cpu_content(t) == 0 {
            if !t.sparse()
                && t.mem != 0
                && tex_storage_ok(t, tex_unc(t)) != 0
                && !Owned(feo_resolve_shared(t)).0.is_null()
            {
                if tex_unc(t) != 0 {
                    cpu_unc_take(t)
                }
            } else if linear_storage_ok(core::ptr::from_ref(t).cast()) != 0
                && feo_resolve_fit(t) == -1
            {
                if linear_gpu_may_write(core::ptr::from_ref(t).cast()) != 0 {
                    cpu_unc_take(t)
                }
            } else {
                return 0;
            }
        }
        mtl_tex_cpu_written(raw);
        1
    }
}
unsafe fn note_allocation(t: &Texture, mt: Id) {
    let d = t.d;
    unsafe {
        let size = send!(mt,c"allocatedSize";usize);
        if size >= 256 << 20 && limited!(20) {
            let suffix = if t.sparse() {
                c", in a sparse virtual pool"
            } else if !t.pool.is_null() && (*t.pool).flags & VIRTUAL != 0 {
                c", in a virtual pool"
            } else {
                c""
            };
            dm_log(c"[dm] [nvn-mtl] large texture ser=%llu %ux%ux%u format %#x target %d levels %u: %llu MB%s".as_ptr(),
                t.serial,d.width,d.height,d.depth,d.format,d.target,d.levels,size>>20,suffix.as_ptr());
        }
        if feo_resolve_profile() > 0 {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let n = COUNT.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 30 || n.is_multiple_of(500) {
                dm_log(c"[dm] [nvn-mtl] new texture (tex_mtl_resolve) #%d ser=%llu %ux%ux%u format %#x target %d levels %u storage %p".as_ptr(),n,t.serial,d.width,d.height,d.depth,d.format,d.target,d.levels,t.mem)
            }
        }
        if !getenv(c"DM_NVN_TEXCPU".as_ptr()).is_null()
            && !t.pool.is_null()
            && (*t.pool).flags & CPU_NO_ACCESS == 0
        {
            dm_log(c"[dm] [nvn-mtl] non-swizzled texture on a CPU-visible pool ser=%llu %ux%ux%u format %#x target %d levels %u texture flags %#x pool flags %#x storage %p".as_ptr(),t.serial,d.width,d.height,d.depth,d.format,d.target,d.levels,d.flags,(*t.pool).flags,t.mem)
        }
    }
}
unsafe fn make_gpu(t: &Texture) -> Option<(Owned, Option<bool>)> {
    let mut unmapped = 0;
    unsafe {
        let mt = Owned(feo_resolve_linear(t, &mut unmapped));
        if unmapped != 0 {
            return None;
        }
        if !mt.0.is_null() {
            feo_resolve_meta(mt.0, t, 4);
            return Some((mt, None));
        }
        if t.sparse() {
            let sparse = Owned(feo_resolve_sparse(t));
            if !sparse.0.is_null() {
                let track = send!(sparse.0,c"usage";usize) & (RENDER | WRITE) != 0;
                return Some((sparse, track.then_some(true)));
            }
        }
        let d = Owned(feo_resolve_desc(t));
        if d.0.is_null() {
            return None;
        }
        let track = (feo_resolve_fits(t, send!(d.0,c"usage";usize)) != 0).then_some(false);
        let mut mt = Owned(feo_resolve_pair(t, d.0));
        if mt.0.is_null() {
            mt = Owned(feo_resolve_image(t, d.0))
        }
        let mut filled = false;
        if mt.0.is_null() {
            mt = Owned(feo_resolve_recycled(t, d.0));
            if mt.0.is_null() {
                mt = Owned(send!(feo_resolve_device(),c"newTextureWithDescriptor:",Id=>d.0;Id))
            }
            if mt.0.is_null() {
                if feo_resolve_red(2) != 0 {
                    dm_log(c"[dm] [nvn-mtl] [RED] failed to create MTLTexture %ux%u format %#x target %d".as_ptr(),t.d.width,t.d.height,t.d.format,t.d.target)
                }
                return None;
            }
            feo_resolve_add(mt.0);
            if feo_resolve_bcp_fill(t, mt.0) == 0 {
                filled = feo_resolve_init_fill(t, mt.0) != 0;
                if !filled {
                    feo_resolve_zero_rt(t, mt.0)
                }
            }
        }
        feo_resolve_meta(mt.0, t, i32::from(filled));
        Some((mt, track))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_plain(
    t: &Texture,
    mut have: Id,
    off: i32,
    retired: i32,
    in_storage: *mut i32,
) -> Id {
    unsafe {
        if feo_resolve_object(have) != 0
            && !send!(have,c"parentTexture";Id).is_null()
            && own_view_drop_stale(t.serial, have) != 0
        {
            static STALE: AtomicU32 = AtomicU32::new(0);
            let n = STALE.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 4 {
                dm_log(c"[dm] [nvn-mtl] stale sRGB / linear view dropped ser=%llu format %lu (%d so far)".as_ptr(),t.serial,send!(have,c"pixelFormat";usize),n)
            }
            have = NIL;
        }
        let key = tex_alias_key(core::ptr::from_ref(t).cast());
        let buffer = t.d.target == 10;
        if have.is_null() {
            have = if retired != 0 && buffer {
                own_alias_take_retired(&key)
            } else {
                own_alias_take(t.serial, &key)
            }
        }
        if !have.is_null() {
            let mut current = retained(have);
            if off == 0 && t.sparse() && feo_resolve_object(have) != 0 {
                let root = root_texture(have);
                if !send!(root,c"buffer";Id).is_null() {
                    current = Owned(sparse_buf_tex_refresh(t, have, root));
                    if current.0.is_null() {
                        return NIL;
                    }
                }
            }
            if off == 0 && t.sparse() {
                feo_resolve_look(t, current.0)
            }
            feo_resolve_used(current.0);
            return transfer(current);
        }
        if buffer {
            let Some(mt) = buffer_texture(t) else {
                return NIL;
            };
            feo_resolve_meta(mt.0, t, 5);
            feo_resolve_add(mt.0);
            let got = if retired != 0 {
                own_alias_publish_retired(&key, mt.0)
            } else {
                own_alias_publish(t.serial, &key, mt.0)
            };
            if got != mt.0 {
                feo_resolve_defer(mt.0)
            }
            return objc_retain(got);
        }
        let prefix = feo_resolve_alias_view(t, &key);
        if !prefix.is_null() {
            feo_resolve_used(prefix);
            return prefix;
        }
        // A retired descriptor cannot evict a live replacement with a
        // freshly allocated zero texture. Compressed alias pairs are valid.
        if retired != 0
            && own_tex_live(t.serial) == 0
            && own_alias_overlaps(&key) != 0
            && feo_resolve_bcp(t) == 0
        {
            return NIL;
        }
        if off != 0 && !in_storage.is_null() && tex_storage_readable(t) != 0 {
            *in_storage = 1;
            return NIL;
        }
        let Some((mt, track)) = make_gpu(t) else {
            return NIL;
        };
        note_allocation(t, mt.0);
        feo_resolve_add(mt.0);
        let got = own_alias_publish(t.serial, &key, mt.0);
        if got != mt.0 {
            static RACES: AtomicU32 = AtomicU32::new(0);
            let n = RACES.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 4 {
                dm_log(c"[dm] [nvn-mtl] texture ser=%llu made twice over one storage: the first one registered is shared (%d so far)".as_ptr(),t.serial,n)
            }
            feo_resolve_skip(mt.0);
            feo_resolve_defer(mt.0);
        } else if let Some(unheld) = track {
            feo_resolve_register(mt.0, t.serial, i32::from(unheld))
        }
        objc_retain(got)
    }
}

// The ObjC runtime fixes up public ivar offsets at class realization. Never
// borrow a whole NvPkg. In particular, write tracking can advance concurrently
// with replay. Use the public offsets for the exact fields we access.
macro_rules! slot {
    ($obj:expr,$class:ident.$field:ident,$ty:ty) => {{
        unsafe extern "C" {
            #[link_name=concat!("OBJC_IVAR_$_",stringify!($class),".",stringify!($field))]
            static OFFSET: u32;
        }
        ($obj).byte_add(OFFSET as usize).cast::<$ty>()
    }};
}
macro_rules! pkg {
    ($obj:expr,$field:ident,$ty:ty) => {
        (*slot!($obj, NvPkg.$field, $ty))
    };
    ($obj:expr,$field:ident) => {
        pkg!($obj, $field, u64)
    };
}
#[repr(C)]
struct Submission {
    serial: u64,
    used: u32,
    walking: i32,
}
#[repr(C)]
struct UploadStats {
    bytes: u64,
    cpu: u64,
    time: u64,
}
unsafe extern "C" {
    fn objc_storeStrong(slot: *mut Id, obj: Id);
    fn nvn_dirty_span(addr: usize, len: usize) -> *const c_void;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn own_alias_take_over_range(pool: *const c_void, low: i64, high: i64) -> u32;
    fn own_object_free(mt: Id) -> i32;
    fn own_note(serial: u64);
    fn tex_put(serial: u64, obj: Id);
    fn feo_m2_submission() -> Submission;
    fn feo_m2_done() -> u64;
    fn feo_m2_lost(tex: Id) -> i32;
    fn feo_m2_lost_gen() -> u64;
    fn feo_m2_sub_open() -> i32;
    fn feo_m2_replace(pk: Id, new: Id);
    fn feo_m2_retire(pk: Id, old: Id, new: Id);
    fn feo_m2_count_upload(reused: i32);
    fn feo_resolve_pkg_view(pk: Id, t: *const Texture, off: i32, owned: i32) -> Id;
    fn feo_resolve_sync(ps: Id, t: *const Texture, whole: i32);
    fn feo_resolve_make_sparse(t: *const Texture, out: *mut Id) -> Id;
    fn feo_resolve_packet() -> i32;
    fn feo_resolve_kept(serial: u64);
    fn feo_resolve_held(t: *const Texture) -> i32;
    fn feo_resolve_flush(pk: Id);
    fn feo_resolve_edges(pk: Id, t: *const Texture, inner: i32) -> i32;
    fn feo_resolve_lost_report(serial: u64);
    fn feo_resolve_audit(pk: Id, t: *const Texture, now: u64);
    fn feo_resolve_upload_stats() -> UploadStats;
    fn feo_resolve_upload(
        t: *const Texture,
        stamp: *mut u64,
        reuse: Id,
        usage: usize,
        prior: Id,
        span: *const c_void,
        since: u64,
        taken: *mut u32,
    ) -> Id;
    fn feo_resolve_untracked() -> i32;
    fn feo_resolve_report(pk: Id, t: *const Texture, reupload: i32);
    fn feo_resolve_take_snapshot(pk: Id, t: *const Texture);
    fn feo_resolve_eligible(pk: Id, t: *const Texture) -> i32;
    fn feo_resolve_follow(t: *const Texture, mt: Id);
    fn feo_resolve_share(t: *const Texture, pk: Id);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Refresh {
    Keep,
    Partial,
    Whole,
    Restore,
}
fn refresh_action(clean: bool, partial_lost: bool, dropped: bool) -> Refresh {
    match (clean, partial_lost || dropped) {
        (true, false) => Refresh::Keep,
        (true, true) => Refresh::Restore,
        (false, true) => Refresh::Whole,
        (false, false) => Refresh::Partial,
    }
}
unsafe fn refresh_action_for(t: &Texture, pk: Id, sub: &Submission) -> Refresh {
    use core::sync::atomic::{AtomicU64, Ordering::Acquire};
    unsafe {
        if sub.walking == 0 {
            pkg!(pk, used_tu, u32) = sub.used
        }
        if pkg!(pk, wt_gen, AtomicU64).load(Acquire) != pkg!(pk, wt_flushed)
            && (feo_m2_sub_open() == 0
                || pkg!(pk, sub) != sub.serial
                || feo_resolve_packet() == 0
                || pkg!(pk, wt_own_gen, AtomicU64).load(Acquire) != pkg!(pk, wt_own_flushed))
        {
            feo_resolve_flush(pk);
        }
        // A GPU write in this command buffer can still be absent from the
        // guest storage. Do not acknowledge its dirty stamp until later.
        if feo_resolve_held(t) != 0 {
            return Refresh::Keep;
        }
        let mut now = nvn_dirty_now();
        let own = nvn_dirty_own_writes();
        let span = pkg!(pk, span, *const c_void);
        let sparse = pkg!(pk, sparse, i32) != 0;
        let written = span.is_null()
            || (now != pkg!(pk, seen)
                && nvn_dirty_since_span(
                    span,
                    t.mem as usize,
                    t.layout.size as usize,
                    pkg!(pk, stamp),
                ) != 0);
        let kept = written
            && !sparse
            && feo_m2_sub_open() != 0
            && pkg!(pk, sub) == sub.serial
            && pkg!(pk, own) == own;
        let mut clean = !written || kept;
        if kept {
            if pkg!(pk, edge_n, [u32; 2]) != [0, 0] && feo_resolve_edges(pk, t, 1) != 0 {
                return Refresh::Keep;
            }
            now = pkg!(pk, seen);
            feo_resolve_kept(t.serial);
        } else if !sparse {
            pkg!(pk, sub) = sub.serial;
            pkg!(pk, own) = own;
        } else {
            let same = pkg!(pk, sub) == sub.serial && pkg!(pk, own) == nvn_dirty_own_writes();
            let writes = nvn_dirty_sparse_writes();
            let generation = nvn_sparse_gen();
            let changed = pkg!(pk, sp_untracked, u8) != 0
                || writes != pkg!(pk, wseen)
                || generation != pkg!(pk, vseen);
            if same {
                if changed {
                    feo_resolve_kept(t.serial)
                }
                clean = true;
                now = pkg!(pk, seen);
            } else {
                clean = !changed
                    || nvn_sparse_since(
                        t.pool.cast(),
                        t.mem,
                        t.layout.size,
                        pkg!(pk, vgen),
                        pkg!(pk, stamp),
                    ) == 0;
                pkg!(pk, wseen) = writes;
                pkg!(pk, vseen) = generation;
                pkg!(pk, sub) = sub.serial;
                pkg!(pk, own) = own;
            }
        }
        pkg!(pk, seen) = now;
        let partial_lost = pkg!(pk, part, i32) != 0 && pkg!(pk, lost_gen) != feo_m2_lost_gen();
        if partial_lost && clean && limited!(8) {
            dm_log(c"[dm] [nvn-mtl] re-uploading a texture holding images copied from one uploaded before a batch was dropped ser=%llu".as_ptr(),t.serial)
        }
        let dropped = feo_m2_lost(pkg!(pk, tex, Id)) != 0;
        if clean && !partial_lost && dropped {
            feo_resolve_lost_report(t.serial)
        }
        match refresh_action(clean, partial_lost, dropped) {
            Refresh::Keep => {
                if !kept && !sparse && pkg!(pk, stored, u32) == 0 {
                    feo_resolve_audit(pk, t, now)
                }
                Refresh::Keep
            }
            Refresh::Partial if !sparse && feo_resolve_edges(pk, t, 0) != 0 => Refresh::Keep,
            other => other,
        }
    }
}
unsafe fn package_stamp(t: &Texture, pk: Id, stamp: u64) {
    use core::sync::atomic::{AtomicU64, Ordering::Release};
    unsafe {
        pkg!(pk, sp_untracked, u8) = feo_resolve_untracked() as u8;
        pkg!(pk, span, *const c_void) = nvn_dirty_span(t.mem as usize, t.layout.size as usize);
        pkg!(pk, wt_stamp, AtomicU64).store(stamp, Release);
        pkg!(pk, seen) = stamp;
    }
}
unsafe fn after_upload(t: &Texture, pk: Id, reupload: bool) {
    use core::sync::atomic::{AtomicI32, Ordering::Release};
    unsafe {
        if !reupload {
            tex_put(t.serial, pk)
        }
        if pkg!(pk, sparse, i32) == 0 {
            if !reupload {
                feo_resolve_share(t, pk)
            }
            pkg!(pk, wt_ok, AtomicI32).store(feo_resolve_eligible(pk, t), Release);
            feo_resolve_follow(t, pkg!(pk, tex, Id));
        } else if reupload {
            pkg!(pk, wt_ok, AtomicI32).store(feo_resolve_eligible(pk, t), Release);
        }
        if !t.pool.is_null() && t.layout.size != 0 {
            own_alias_take_over_range(
                t.pool.cast(),
                t.offset,
                t.offset.wrapping_add(t.layout.size as i64),
            );
        }
    }
}
unsafe fn reupload(t: &Texture, pk: Id, action: Refresh, sub: &Submission) {
    if action == Refresh::Keep {
        return;
    }
    unsafe {
        let tex = pkg!(pk, tex, Id);
        let spare = pkg!(pk, spare, Id);
        let reuse = if !spare.is_null()
            && pkg!(pk, spare_fence) <= feo_m2_done()
            && send!(spare,c"usage";usize) == send!(tex,c"usage";usize)
            && own_object_free(spare) != 0
        {
            spare
        } else {
            NIL
        };
        let generation = nvn_sparse_gen();
        let writes = nvn_dirty_sparse_writes();
        let lost = feo_m2_lost_gen();
        let before = feo_resolve_upload_stats();
        let (mut taken, mut stamp) = (0, 0);
        // Preserve the texture's original upload format when resolving an
        // sRGB/linear twin. Keep the copy aligned for the Objective-C hooks.
        #[repr(align(8))]
        struct Aligned(Texture);
        let mut input = Aligned(core::ptr::read(t));
        let up = &mut input.0;
        if pkg!(pk, fmt, i32) != 0 {
            up.d.format = pkg!(pk, fmt, i32)
        }
        let prev = if action == Refresh::Partial { tex } else { NIL };
        let span = pkg!(pk, span, *const c_void);
        let next = Owned(feo_resolve_upload(
            up,
            &mut stamp,
            reuse,
            send!(tex,c"usage";usize),
            prev,
            span,
            pkg!(pk, stamp),
            &mut taken,
        ));
        let after = feo_resolve_upload_stats();
        let info = Reupload {
            span,
            stamp: pkg!(pk, stamp),
            vgen: pkg!(pk, vgen),
            sub: sub.serial,
            stored: pkg!(pk, stored, u32),
            sparse: pkg!(pk, sparse, i32),
        };
        feo_resolve_reupload(
            up,
            &info,
            taken,
            after.bytes.wrapping_sub(before.bytes),
            after.time.wrapping_sub(before.time),
            i32::from(before.cpu != after.cpu),
        );
        if next.0.is_null() {
            return;
        }
        let old = retained(pkg!(pk, tex, Id));
        feo_m2_replace(pk, next.0);
        pkg!(pk, movie_gen) = 0;
        pkg!(pk, part, i32) = i32::from(taken != 0);
        if taken == 0 {
            pkg!(pk, lost_gen) = lost
        }
        feo_m2_retire(pk, old.0, next.0);
        feo_resolve_report(pk, up, 1);
        if action == Refresh::Restore {
            own_epoch()
        } else {
            own_note(t.serial)
        }
        pkg!(pk, stamp) = stamp;
        // Publish the new upload before snapshotting CPU writes that may
        // have arrived during it, exactly as in first-use registration.
        pkg!(pk, wt_stamp, core::sync::atomic::AtomicU64)
            .store(stamp, core::sync::atomic::Ordering::Release);
        pkg!(pk, vgen) = generation;
        pkg!(pk, vseen) = generation;
        pkg!(pk, wseen) = writes;
        pkg!(pk, sp_untracked, u8) = feo_resolve_untracked() as u8;
        pkg!(pk, span, *const c_void) = nvn_dirty_span(t.mem as usize, t.layout.size as usize);
        pkg!(pk, seen) = stamp;
        feo_m2_count_upload(1);
        feo_resolve_take_snapshot(pk, up);
        after_upload(up, pk, true);
    }
}
unsafe fn new_package(t: &Texture, pk: Id, sub: &Submission) -> bool {
    unsafe {
        pkg!(pk, sparse, i32) = i32::from(t.sparse());
        let generation = nvn_sparse_gen();
        pkg!(pk, vgen) = generation;
        pkg!(pk, vseen) = generation;
        pkg!(pk, wseen) = nvn_dirty_sparse_writes();
        pkg!(pk, used_tu, u32) = sub.used;
        pkg!(pk, mem, usize) = t.mem as usize;
        pkg!(pk, pool, *const Pool) = t.pool;
        pkg!(pk, size) = t.layout.size;
        pkg!(pk, fmt, i32) = t.d.format;
        pkg!(pk, lost_gen) = feo_m2_lost_gen();
        pkg!(pk, sub) = sub.serial;
        pkg!(pk, own) = nvn_dirty_own_writes();
        let tex = Owned(feo_resolve_upload(
            t,
            slot!(pk, NvPkg.stamp, u64),
            NIL,
            0,
            NIL,
            null(),
            0,
            null_mut(),
        ));
        if tex.0.is_null() {
            return false;
        }
        objc_storeStrong(slot!(pk, NvPkg.tex, Id), tex.0);
        package_stamp(t, pk, pkg!(pk, stamp));
        feo_m2_count_upload(0);
        feo_resolve_take_snapshot(pk, t);
        feo_resolve_report(pk, t, 0);
        after_upload(t, pk, false);
        true
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_resolve_packaged(t: &Texture, have: Id, off: i32, owned: i32) -> Id {
    unsafe {
        let mut package = if have.is_null() && !t.sparse() {
            let shared = Owned(feo_resolve_shared(t));
            if !shared.0.is_null() {
                tex_put(t.serial, shared.0)
            }
            shared
        } else if !have.is_null()
            && send!(have,c"isKindOfClass:",Id=>objc_getClass(c"NvPkg".as_ptr());bool)
        {
            retained(have)
        } else {
            Owned(NIL)
        };
        if off != 0 {
            if !package.0.is_null() {
                return feo_resolve_pkg_view(package.0, t, 1, owned);
            }
            if feo_resolve_red(168) != 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] texture ser=%llu taken from its storage resolved first off the submit thread: no host texture until the submit thread uploads it".as_ptr(),t.serial)
            }
            return NIL;
        }
        if !package.0.is_null() {
            let placement = pkg!(package.0, ps, Id);
            if !placement.is_null() {
                feo_resolve_sync(placement, t, 0);
                return objc_retain(pkg!(package.0, tex, Id));
            }
            let sub = feo_m2_submission();
            let action = refresh_action_for(t, package.0, &sub);
            reupload(t, package.0, action, &sub);
        } else {
            let mut made = NIL;
            let placement = Owned(feo_resolve_make_sparse(t, &mut made));
            let made = Owned(made);
            package = class_new(c"NvPkg");
            let pk = package.0;
            if !placement.0.is_null() {
                pkg!(pk, pool, *const Pool) = t.pool;
                pkg!(pk, fmt, i32) = t.d.format;
                objc_storeStrong(slot!(pk, NvPkg.ps, Id), placement.0);
                objc_storeStrong(slot!(pk, NvPkg.tex, Id), made.0);
                pkg!(pk, sparse, i32) = 1;
                feo_resolve_sync(placement.0, t, 1);
                tex_put(t.serial, pk);
                return objc_retain(pkg!(pk, tex, Id));
            }
            if !new_package(t, pk, &feo_m2_submission()) {
                return NIL;
            }
        }
        feo_resolve_pkg_view(package.0, t, 0, owned)
    }
}

// Keep the storage alias ABI identical across independent encoder modules.
#[repr(C)]
struct AliasWords([u64; 7]);

unsafe fn tex_alias_key(t: *const core::ffi::c_void) -> Key {
    // SAFETY: The 56-byte key holds the pool, offset and 40-byte texture
    // descriptor. All fields are integers and there is no padding.
    unsafe { core::mem::transmute::<AliasWords, Key>(alias_words(t)) }
}
