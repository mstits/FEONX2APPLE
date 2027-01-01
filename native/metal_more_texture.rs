// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Texture reuse and placement-sparse resources. The submit thread creates
//! these objects. NvSparse owns the mapping tables and a weak texture slot.
//! GPU-created textures retain their sparse state through an association.

use crate::{
    formats::{rb_packed_shift, rgb3_comp_bytes},
    layout::{TexDesc, TexLayout, nvn_tex_sparse_tiles},
};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering::Relaxed},
};

type Id = *mut c_void;
type Ref = *const c_void;
const NIL: Id = ptr::null_mut();
const VIEW: usize = 16;
const WRITE: usize = 2;
const RENDER: usize = 4;
const ATOMIC: usize = 32;
const PAGE16: usize = 101;
const PAGE64: usize = 102;

#[repr(C)]
struct Texture {
    magic: u32,
    d: TexDesc,
    mode: [MaybeUninit<u8>; 4],
    layout: TexLayout,
    mem: *const u8,
    pool: Ref,
    extra: [MaybeUninit<u64>; 2],
    serial: u64,
}
#[repr(C)]
struct Size {
    w: usize,
    h: usize,
    d: usize,
}
#[repr(C)]
struct Allocation {
    size: usize,
    align: usize,
}
#[repr(C)]
struct Grid {
    x: *mut u32,
    y: *mut u32,
    z: *mut u32,
    tile: *mut u32,
    offset: *mut u64,
    mx: *mut u32,
    my: *mut u32,
    column: *mut u32,
    tw: u32,
    th: u32,
    td: u32,
    mw: u32,
    mh: u32,
    tiled: u32,
    levels: u32,
    layers: u32,
    stride: u64,
    tail_offset: u64,
    tail: u32,
    per_layer: u32,
    columns: u32,
}
#[repr(C)]
struct Slot {
    backing: usize,
    stamp: u64,
    refs: u32,
    format: i32,
    drawn: u8,
}
#[repr(C)]
struct Placement {
    mutex: Id,
    release: unsafe extern "C" fn(u32),
    release_group: unsafe extern "C" fn(u32),
    entry: unsafe extern "C" fn(u32) -> *mut Slot,
    key: Ref,
    gpu_count: *const AtomicU64,
}
const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Grid>() == 128 && offset_of!(Grid, tail) == 112);
    assert!(size_of::<Slot>() == 32 && offset_of!(Slot, drawn) == 24);
    assert!(size_of::<Placement>() == 48);
};

unsafe extern "C" {
    static feo_placement: Placement;
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_retain(o: Id) -> Id;
    fn objc_release(o: Id);
    fn objc_storeStrong(slot: *mut Id, value: Id);
    fn objc_storeWeak(slot: *mut Id, value: Id) -> Id;
    fn objc_setAssociatedObject(o: Id, key: Ref, value: Id, policy: usize);
    fn objc_getAssociatedObject(o: Id, key: Ref) -> Id;
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Id);
    fn getenv(key: *const c_char) -> *mut c_char;
    fn atoi(value: *const c_char) -> i32;
    fn dm_log(fmt: *const c_char, ...);
    fn dm_sdk_ounce() -> i32;
    fn feo_pkg_device() -> Id;
    fn feo_pkg_writable(pf: usize, target: i32) -> i32;
    fn feo_pkg_resident(texture: Id);
    fn feo_pkg_once(key: u32) -> i32;
    fn tex_desc(t: &Texture, packaged: i32) -> Id;
    fn tex_meta_set(mt: Id, t: &Texture, kind: u32, gpu: i32);
    fn nvn_sparse_pool(pool: Ref) -> i32;
    fn nvn_deswz_gpu_direct_supported(d: &TexDesc) -> i32;
    fn feo_m2_upload(
        t: &Texture,
        mt: Id,
        prev: Id,
        stamp: *mut u64,
        span: Ref,
        since: u64,
        taken: *mut u32,
        levels: u32,
        direct: i32,
        lookup: *mut i32,
    );
    fn pf_atomic(pf: usize) -> i32;
    fn feo_tile_grid(g: &mut Grid, d: &TexDesc, bytes: &mut u64) -> i32;
    fn feo_sp_pidx_new(n: usize) -> Id;
    fn feo_sp_pidx_drop(index: Id);
    fn obj_is_tex(o: Id) -> bool;
    fn sparse_sync(s: Id, t: &Texture, whole: i32);
    fn sparse_look(s: Id, t: &Texture);
    fn feo_placement_owner(serial: u64, package: *mut i32) -> Id;
}

macro_rules! send {
    ($o:expr,$name:literal $(,$ty:ty=>$arg:expr)*;$out:ty)=>{{
        static SEL:AtomicPtr<c_void>=AtomicPtr::new(NIL);
        let mut sel=SEL.load(Relaxed);
        if sel.is_null(){sel=sel_registerName($name.as_ptr()); SEL.store(sel,Relaxed);}
        let method:unsafe extern "C-unwind" fn(Id,Id $(,$ty)*)->$out =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        method($o,sel $(,$arg)*)
    }};
}
macro_rules! get {
    ($o:expr,$name:literal)=>{send!($o,$name;usize)};
}
macro_rules! equal {
    ($a:expr,$b:expr,$($name:literal),+)=>{ $(get!($a,$name)==get!($b,$name))&&+ };
}
macro_rules! slot {
    ($s:expr,$field:ident,$ty:ty) => {{
        unsafe extern "C" {
            #[link_name=concat!("OBJC_IVAR_$_NvSparse.",stringify!($field))]
            static OFFSET: u32;
        }
        ($s).byte_add(OFFSET as usize).cast::<$ty>()
    }};
}
macro_rules! iv {
    ($s:expr,$field:ident,$ty:ty) => {
        (*slot!($s, $field, $ty))
    };
}
macro_rules! log {
    ($fmt:literal $(,$arg:expr)*)=>{dm_log(concat!("[dm] [nvn-mtl] ",$fmt,"\0").as_ptr().cast() $(,$arg)*)};
}
macro_rules! limited {
    ($n:literal,$fmt:literal $(,$arg:expr)*)=>{{
        static COUNT:AtomicI32=AtomicI32::new(0);
        if COUNT.fetch_add(1,Relaxed)<$n{log!($fmt $(,$arg)*);}
    }};
}
struct Owned(Id);
impl Owned {
    fn transfer(self) -> Id {
        let raw = self.0;
        core::mem::forget(self);
        raw
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

// Reuse requires the descriptor's usage bits. Copy-forward of unchanged
// subresources requires the full source and destination shapes to match.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_placement_upload(
    t: &Texture,
    stamp: *mut u64,
    reuse: Id,
    keep: usize,
    prev: Id,
    span: Ref,
    since: u64,
    taken: *mut u32,
    gpu: i32,
    profile: i32,
    lookup: *mut i32,
) -> Id {
    unsafe {
        let descriptor = Owned(tex_desc(t, 1));
        let d = descriptor.0;
        if d.is_null() {
            return NIL;
        }
        let f = t.d.format;
        let linear = t.d.flags & 0x50 != 0;
        let mut usage = get!(d, c"usage") | (keep & (RENDER | VIEW));
        let direct = !linear
            && rb_packed_shift(f) == 0
            && rgb3_comp_bytes(f) == 0
            && !stamp.is_null()
            && gpu != 0
            && (t.pool.is_null() || nvn_sparse_pool(t.pool) == 0)
            && nvn_deswz_gpu_direct_supported(&t.d) != 0;
        if direct {
            usage |= WRITE | VIEW;
        }
        send!(d,c"setUsage:",usize=>usage;());
        let target = if !reuse.is_null()
            && equal!(
                reuse,
                d,
                c"pixelFormat",
                c"width",
                c"height",
                c"mipmapLevelCount",
                c"textureType"
            )
            && get!(reuse, c"usage") & usage == usage
        {
            Owned(objc_retain(reuse))
        } else {
            Owned(send!(feo_pkg_device(),c"newTextureWithDescriptor:",Id=>d;Id))
        };
        let mt = target.0;
        if mt.is_null() {
            if feo_pkg_once(2) != 0 {
                log!(
                    "[RED] failed to create MTLTexture %ux%u format %#x target %d",
                    t.d.width,
                    t.d.height,
                    f,
                    t.d.target
                );
            }
            return NIL;
        }
        let bytes = get!(mt, c"allocatedSize");
        if bytes >= 256 << 20 {
            limited!(
                20,
                "large texture ser=%llu %ux%ux%u format %#x target %d levels %u: %llu MB%s",
                t.serial,
                t.d.width,
                t.d.height,
                t.d.depth,
                f,
                t.d.target,
                t.d.levels,
                bytes >> 20,
                if !t.pool.is_null() && nvn_sparse_pool(t.pool) != 0 {
                    c", in a sparse virtual pool"
                } else if !t.pool.is_null()
                    && t.pool.cast::<u32>().add(1).read_unaligned() & 0x200 != 0
                {
                    c", in a virtual pool"
                } else {
                    c""
                }
                .as_ptr()
            );
        }
        if profile > 0 {
            static COUNT: AtomicI32 = AtomicI32::new(0);
            let old = COUNT.fetch_add(1, Relaxed);
            let n = old.wrapping_add(1);
            if old < 30 || n % 500 == 0 {
                log!(
                    "new texture (pkg_upload_) #%d ser=%llu %ux%ux%u format %#x target %d levels %u storage %p",
                    n,
                    t.serial,
                    t.d.width,
                    t.d.height,
                    t.d.depth,
                    f,
                    t.d.target,
                    t.d.levels,
                    t.mem
                );
            }
        }
        feo_pkg_resident(mt);
        if !stamp.is_null() {
            tex_meta_set(mt, t, 2, 0);
        }
        let copy = !prev.is_null()
            && prev != mt
            && !stamp.is_null()
            && !linear
            && get!(d, c"sampleCount") <= 1
            && equal!(
                prev,
                mt,
                c"pixelFormat",
                c"textureType",
                c"sampleCount",
                c"width",
                c"height",
                c"depth",
                c"arrayLength",
                c"mipmapLevelCount"
            );
        feo_m2_upload(
            t,
            mt,
            if copy { prev } else { NIL },
            stamp,
            span,
            since,
            taken,
            get!(d, c"mipmapLevelCount") as u32,
            i32::from(direct),
            lookup,
        );
        target.transfer()
    }
}

fn tiles_enabled() -> bool {
    static ON: AtomicI32 = AtomicI32::new(-1);
    let value = ON.load(Relaxed);
    if value >= 0 {
        return value != 0;
    }
    unsafe {
        let e = getenv(c"DM_NVN_SPARSE_TILES".as_ptr());
        let enabled = e.is_null() || atoi(e) != 0;
        ON.store(i32::from(enabled), Relaxed);
        enabled
    }
}

struct Tile {
    w: u32,
    h: u32,
    d: u32,
    levels: u32,
}
impl Tile {
    unsafe fn for_texture(t: &Texture) -> Option<Self> {
        let d = &t.d;
        if !tiles_enabled()
            || t.pool.is_null()
            || unsafe { nvn_sparse_pool(t.pool) } == 0
            || t.mem.is_null()
            || !matches!(d.target, 1 | 2 | 4)
            || d.samples > 1
            || rb_packed_shift(d.format) != 0
            || rgb3_comp_bytes(d.format) != 0
        {
            return None;
        }
        let (mut w, mut h, mut depth) = (0, 0, 0);
        let n = unsafe { nvn_tex_sparse_tiles(d, &mut w, &mut h, &mut depth) };
        if !(1..=15).contains(&n)
            || d.levels > 16
            || if d.target == 2 {
                !matches!(depth, 16 | 32)
            } else {
                depth != 1
            }
        {
            return None;
        }
        Some(Self {
            w,
            h,
            d: depth,
            levels: n as u32,
        })
    }

    fn compatible(&self, ms: &Size) -> bool {
        if ms.d != 1 {
            return false;
        }
        let (w, h) = (self.w as usize, self.h as usize);
        if self.d == 1 {
            ms.w == w && ms.h == h
        } else {
            ms.w >= w && ms.h >= h && ms.w.is_multiple_of(w) && ms.h.is_multiple_of(h)
        }
    }

    // NvSparse is a zero-initialized Objective-C object. Resolve each array
    // through its runtime ivar offset, leaving ARC's weak slot untouched.
    unsafe fn grid(&self, s: Id, t: &Texture, desc: Id, ms: &Size, gpu: i32) -> Option<Grid> {
        unsafe {
            let volume = self.d != 1;
            let mut g = Grid {
                x: slot!(s, tiles_x, u32),
                y: slot!(s, tiles_y, u32),
                z: slot!(s, tiles_z, u32),
                tile: slot!(s, loff_t, u32),
                offset: slot!(s, loff, u64),
                mx: slot!(s, mtiles_x, u32),
                my: slot!(s, mtiles_y, u32),
                column: slot!(s, mloff, u32),
                tw: self.w,
                th: self.h,
                td: self.d,
                mw: if volume { ms.w as u32 } else { 0 },
                mh: if volume { ms.h as u32 } else { 0 },
                tiled: self.levels,
                levels: get!(desc, c"mipmapLevelCount") as u32,
                layers: if volume {
                    1
                } else {
                    get!(desc, c"arrayLength").max(1) as u32
                },
                stride: t.layout.layer_size,
                tail_offset: 0,
                tail: 0,
                per_layer: 0,
                columns: 0,
            };
            let mut bytes = 0;
            let bad = feo_tile_grid(&mut g, &t.d, &mut bytes);
            if bad >= 0 {
                limited!(
                    4,
                    "sparse texture ser=%llu: level %u is not whole tiles (%#llx bytes), made whole",
                    t.serial,
                    bad as u32,
                    bytes
                );
                return None;
            }
            iv!(s, gpu, i32) = gpu;
            iv!(s, is3d, u8) = u8::from(volume);
            iv!(s, tw, u32) = g.tw;
            iv!(s, th, u32) = g.th;
            iv!(s, td, u32) = g.td;
            iv!(s, ntiled, u32) = g.tiled;
            iv!(s, levels, u32) = g.levels;
            iv!(s, layers, u32) = g.layers;
            iv!(s, layer_size, u64) = g.stride;
            if volume {
                iv!(s, mtw, u32) = g.mw;
                iv!(s, mth, u32) = g.mh;
                iv!(s, rx, u32) = g.mw / g.tw;
                iv!(s, ry, u32) = g.mh / g.th;
                iv!(s, col_units, u32) = g.td / 16;
            }
            iv!(s, tail_at, u32) = g.tail;
            iv!(s, per_layer, u32) = g.per_layer;
            iv!(s, ncols, u32) = g.columns;
            iv!(s, tail_off, u64) = g.tail_offset;
            Some(g)
        }
    }
}

impl Grid {
    unsafe fn tables(&self, s: Id, gpu: i32) {
        unsafe {
            let count = self.layers as usize * self.per_layer as usize;
            let volume = self.td != 1;
            let placed = if volume {
                let groups = self.columns as usize * (self.td as usize / 16);
                iv!(s, mapped3d, Id) = calloc(self.per_layer as usize, 1).cast();
                iv!(s, col_slot, Id) = calloc(groups, size_of::<u32>()).cast();
                iv!(s, col_rc, Id) = calloc(self.columns as usize, size_of::<u16>()).cast();
                !iv!(s, mapped3d, Id).is_null()
                    && !iv!(s, col_slot, Id).is_null()
                    && !iv!(s, col_rc, Id).is_null()
            } else {
                iv!(s, slot, Id) = calloc(count, size_of::<u32>()).cast();
                !iv!(s, slot, Id).is_null()
            };
            iv!(s, nmap, Id) = calloc(self.tiled as usize + 1, size_of::<u64>()).cast();
            if !placed || iv!(s, nmap, Id).is_null() {
                log!(
                    "FATAL %ssparse texture tile table",
                    if volume { c"3D " } else { c"" }.as_ptr()
                );
                std::process::abort();
            }
            if gpu == 0 {
                iv!(s, pidx, Id) = feo_sp_pidx_new(count);
            }
        }
    }
}

// Request every possible future view up front. Upgrading a placement
// texture after creation would require making its full backing resident.
unsafe fn configure(desc: Id, d: &TexDesc, page: usize) {
    unsafe {
        let compressed = matches!(d.format,0x41..=0x50|0x79..=0x94);
        send!(desc,c"setPlacementSparsePageSize:",usize=>page;());
        send!(desc,c"setAllowGPUOptimizedContents:",bool=>false;());
        let mut usage = get!(desc, c"usage") | VIEW;
        if !compressed {
            usage |= RENDER;
        }
        if dm_sdk_ounce() != 0
            && !compressed
            && !matches!(d.format, 0x31..=0x36)
            && d.flags & 2 == 0
        {
            let pf = get!(desc, c"pixelFormat");
            if feo_pkg_writable(pf, d.target) != 0 {
                usage |= WRITE;
                if pf_atomic(pf) != 0 {
                    usage |= ATOMIC;
                }
            }
        }
        send!(desc,c"setUsage:",usize=>usage;());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sparse_make(t: &Texture, gpu: i32, made: *mut Id) -> Id {
    unsafe {
        let Some(tile) = Tile::for_texture(t) else {
            return NIL;
        };
        let d = &t.d;
        let volume = d.target == 2;
        let descriptor = Owned(tex_desc(t, i32::from(gpu == 0)));
        let desc = descriptor.0;
        if desc.is_null() {
            return NIL;
        }
        let dev = feo_pkg_device();
        let page = if volume { PAGE16 } else { PAGE64 };
        let ms = send!(dev,c"sparseTileSizeWithTextureType:pixelFormat:sampleCount:sparsePageSize:",
            usize=>get!(desc,c"textureType"),usize=>get!(desc,c"pixelFormat"),usize=>1,usize=>page;Size);
        if !tile.compatible(&ms) {
            if volume {
                limited!(
                    4,
                    "sparse 3D texture ser=%llu format %#x: Metal's 16 KB tile %lux%lux%lu is incompatible with NVN's %ux%ux%u, made whole",
                    t.serial,
                    d.format,
                    ms.w,
                    ms.h,
                    ms.d,
                    tile.w,
                    tile.h,
                    tile.d
                );
            } else {
                limited!(
                    4,
                    "sparse texture ser=%llu format %#x: Metal's tile %lux%lu is not NVN's %ux%u, made whole",
                    t.serial,
                    d.format,
                    ms.w,
                    ms.h,
                    tile.w,
                    tile.h
                );
            }
            return NIL;
        }
        let alloc = send!(dev,c"heapTextureSizeAndAlignWithDescriptor:",Id=>desc;Allocation);
        if (gpu == 0 || volume) && alloc.size < 64 << 20 {
            return NIL;
        }
        let sparse = Owned(send!(objc_getClass(c"NvSparse".as_ptr()),c"new";Id));
        let s = sparse.0;
        if s.is_null() {
            return NIL;
        }
        let Some(grid) = tile.grid(s, t, desc, &ms, gpu) else {
            return NIL;
        };
        configure(desc, d, page);
        let texture = Owned(send!(dev,c"newTextureWithDescriptor:",Id=>desc;Id));
        let mt = texture.0;
        if mt.is_null() {
            if feo_pkg_once(145) != 0 {
                log!(
                    "[RED] cannot make a placement sparse texture %ux%ux%u format %#x",
                    d.width,
                    d.height,
                    d.depth,
                    d.format
                );
            }
            return NIL;
        }
        if grid.tiled < grid.levels {
            let first = get!(mt, c"firstMipmapInTail");
            let bytes = get!(mt, c"tailSizeInBytes");
            let valid = if volume {
                (16384..=16 * 16384).contains(&bytes) && bytes.is_multiple_of(16384)
            } else {
                bytes == 65536
            };
            if first != grid.tiled as usize || !valid {
                limited!(
                    4,
                    "sparse texture ser=%llu: Metal's tail starts at level %lu (%lu bytes), NVN's at %u, made whole",
                    t.serial,
                    first,
                    bytes,
                    grid.tiled
                );
                return NIL;
            }
        }
        objc_storeWeak(slot!(s, tex, Id), mt);
        objc_storeStrong(made, mt);
        tex_meta_set(mt, t, 3, gpu);
        feo_pkg_resident(mt);
        grid.tables(s, gpu);
        limited!(
            20,
            "sparse texture ser=%llu %ux%ux%u format %#x levels %u: placement sparse%s%s, %u tiles%s (%llu MB made whole)",
            t.serial,
            d.width,
            d.height,
            if volume { d.depth } else { grid.layers },
            d.format,
            grid.levels,
            if volume { c" 3D (16 KB)" } else { c"" }.as_ptr(),
            if gpu != 0 { c" (GPU-written)" } else { c"" }.as_ptr(),
            grid.per_layer,
            if volume { c"" } else { c" a layer" }.as_ptr(),
            alloc.size >> 20
        );
        sparse.transfer()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_placement_drop(s: Id) {
    unsafe {
        let api = &feo_placement;
        pthread_mutex_lock(api.mutex);
        let (base, n, release) = if iv!(s, is3d, u8) != 0 {
            (
                iv!(s, col_slot, *const u32),
                iv!(s, ncols, u32) as usize * iv!(s, col_units, u32) as usize,
                api.release_group,
            )
        } else {
            (
                iv!(s, slot, *const u32),
                iv!(s, layers, u32).wrapping_mul(iv!(s, per_layer, u32)) as usize,
                api.release,
            )
        };
        if !base.is_null() {
            for i in 0..n {
                let entry = *base.add(i);
                if entry != 0 {
                    release(entry - 1);
                }
            }
        }
        pthread_mutex_unlock(api.mutex);
        free(iv!(s, slot, Id));
        free(iv!(s, mapped3d, Id));
        free(iv!(s, col_slot, Id));
        free(iv!(s, col_rc, Id));
        free(iv!(s, nmap, Id));
        feo_sp_pidx_drop(iv!(s, pidx, Id));
    }
}

unsafe fn associated(mut root: Id) -> Owned {
    unsafe {
        let api = &feo_placement;
        if root.is_null() || (*api.gpu_count).load(Relaxed) == 0 {
            return Owned(NIL);
        }
        while obj_is_tex(root) {
            let parent = send!(root,c"parentTexture";Id);
            if parent.is_null() {
                break;
            }
            root = parent;
        }
        Owned(objc_retain(objc_getAssociatedObject(root, api.key)))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sparse_gpu_look(t: &Texture, have: Id) {
    unsafe {
        let s = associated(have);
        if !s.0.is_null() {
            sparse_look(s.0, t);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sparse_gpu_wrote(t: *const Texture) {
    if t.is_null() {
        return;
    };
    unsafe {
        // Copies and clears may refer to texture records embedded in
        // unaligned command packets. Never borrow a field from the packet.
        let pool = (&raw const (*t).pool).read_unaligned();
        if pool.is_null() || nvn_sparse_pool(pool) == 0 {
            return;
        }
        let serial = (&raw const (*t).serial).read_unaligned();
        let mut package = 0;
        let owner = Owned(feo_placement_owner(serial, &mut package));
        let state = if package != 0 {
            owner
        } else {
            associated(owner.0)
        };
        let s = state.0;
        if s.is_null() || iv!(s, undrawn, u8) == 0 || iv!(s, is3d, u8) != 0 {
            return;
        }
        iv!(s, undrawn, u8) = 0;
        let api = &feo_placement;
        pthread_mutex_lock(api.mutex);
        let n = iv!(s, layers, u32) as usize * iv!(s, per_layer, u32) as usize;
        let slots = iv!(s, slot, *const u32);
        for i in 0..n {
            let v = *slots.add(i);
            if v != 0 {
                let tile = (api.entry)(v - 1);
                if (*tile).backing != 0 {
                    (*tile).drawn = 1;
                }
            }
        }
        pthread_mutex_unlock(api.mutex);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sparse_gpu_make(t: &Texture) -> Id {
    unsafe {
        let mut made = NIL;
        let state = Owned(sparse_make(t, 1, &mut made));
        if state.0.is_null() {
            return NIL;
        }
        let api = &feo_placement;
        // The texture owns the state. Its weak reverse edge prevents a cycle.
        objc_setAssociatedObject(made, api.key, state.0, 1);
        (*api.gpu_count).fetch_add(1, Relaxed);
        sparse_sync(state.0, t, 1);
        made
    }
}
