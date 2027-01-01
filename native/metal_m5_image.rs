// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal storage images. The registration lock protects descriptors and their
//! cached views. A texture crossing an unlock carries its own +1 reference.
//! Never end a render pass while holding the registration or owner lock.
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null, null_mut},
    slice,
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64,
        Ordering::{AcqRel, Acquire, Relaxed, SeqCst},
    },
};
use std::{collections::HashSet, sync::OnceLock};

type Id = *mut c_void;
type Opaque = *const c_void;
type Pixel = usize;
const WRITE: usize = 2;
const VIEW: usize = 16;
const ATOMIC: usize = 32;
const BUFFER: u8 = 9;
const TARGET_BUFFER: i32 = 10;
const IMAGE: i32 = 4;
const FLOAT: u8 = 0;
const UINT: u8 = 1;
const R32U: usize = 53;
const R32I: usize = 54;
const RG32U: usize = 103;

#[repr(C)]
#[derive(Clone, Copy)]
struct Bind {
    kind: u8,
    rw: u8,
    tt: u8,
    class: u8,
    reg: u16,
    aid: u16,
    off: u16,
    _unused: MaybeUninit<[u8; 6]>,
    atom: u8,
    _extra: MaybeUninit<[u8; 8]>,
    read: u8,
    _tail: MaybeUninit<[u8; 2]>,
}

#[repr(C)]
struct Pool {
    magic: u32,
    flags: u32,
    mem: *mut u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    target: i32,
    format: i32,
    flags: i32,
    samples: i32,
    shape: MaybeUninit<[u32; 6]>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: MaybeUninit<u32>,
    desc: Desc,
    mode: MaybeUninit<u32>,
    layout: MaybeUninit<[u64; 5]>,
    mem: *mut u8,
    pool: *const Pool,
    offset: i64,
    tile: MaybeUninit<[u8; 8]>,
    serial: u64,
}

#[repr(C)]
struct Row {
    ok: i32,
    package: i32,
    view: Id,
    family: Id,
    span: Opaque,
    rid: u64,
    dimensions: u64,
    epoch: u64,
    _status: MaybeUninit<[u8; 26]>,
    sw: u8,
    image: Texture,
    overrides: u8,
    target: u8,
    level: u8,
    levels: u8,
    format: u16,
    _more: MaybeUninit<[u8; 10]>,
    has_view: i32,
    _cached: MaybeUninit<[u8; 268]>,
    retired: i32,
    gone: i32,
    submission: u64,
    type_code: u8,
    sparse: u8,
    evicted: u8,
    _tail: MaybeUninit<[u8; 77]>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Alias {
    pool: *const Pool,
    offset: i64,
    desc: Desc,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Family {
    owner: Id,
    pool: Opaque,
    offset: i64,
    format: i32,
}

#[repr(C)]
struct Bucket {
    ids: *const i32,
    count: u32,
    cap: u32,
}

#[repr(C)]
struct View {
    pf: u32,
    level: u32,
    levels: u32,
    slice: u32,
    slices: u32,
    tt: u8,
    channels: [u8; 4],
    pad: [u8; 3],
}

#[repr(C)]
struct Query {
    registry: Opaque,
    rows: *const Row,
    bind: *const Bind,
    reg: u64,
    serial: u64,
    required: u64,
    key: [i32; 7],
}

#[repr(C)]
struct Entry {
    key: [i32; 5],
    reg: u64,
    serial: u64,
    writes: u64,
    sparse: u64,
    pairs: u64,
    aliases: List,
}

#[repr(C)]
struct List {
    ptr: *mut i32,
    n: i32,
    cap: i32,
}

impl List {
    unsafe fn elements(&self) -> &[i32] {
        if self.n <= 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(self.ptr, self.n as usize) }
        }
    }
}

#[repr(C)]
struct Scratch {
    ptr: *mut *mut i32,
    cap: *mut i32,
}
impl Scratch {
    unsafe fn get(&self) -> List {
        unsafe {
            List {
                ptr: *self.ptr,
                cap: *self.cap,
                n: 0,
            }
        }
    }

    unsafe fn save(&self, list: &List) {
        unsafe {
            *self.ptr = list.ptr;
            *self.cap = list.cap;
        }
    }
}

#[repr(C)]
struct Plan {
    writes: u64,
    sparse: u64,
    pairs: u64,
    lazy: i32,
    latched: i32,
    entries: *mut Entry,
    next: *mut i32,
    inspect: unsafe extern "C" fn(i32, &Bind, i32) -> i32,
    prepare: List,
    upgrade: List,
}

// Kept separate from the preparation path so binding a cached view
// touches only this small table and the descriptor's first cache line.
#[repr(C)]
struct Views {
    fast: unsafe extern "C" fn(i32, *mut Id, *mut u8, *mut u32) -> u64,
    fit: unsafe extern "C" fn(i32, Id, i32, usize, i32, *mut u64) -> Id,
    dev64: unsafe extern "C" fn() -> i32,
    class_view: unsafe extern "C" fn(usize, Pixel, i32) -> i32,
    dummy_ids: *const [u64; 4],
    warning: *const AtomicI32,
}
#[inline]
fn views() -> &'static Views {
    unsafe { &feo_m5_image_views }
}

// The bridge contains addresses only. The renderer owns each mutable field,
// including the scratch arrays it releases in nvn_teardown.inc.
#[repr(C)]
struct Api {
    lock: *mut u32,
    occupied: *const *const u64,
    policy: Opaque,
    bound_base: *const i32,
    check: *const i32,
    pairs: *const AtomicU64,
    barrier: *const u64,
    compressed: *const AtomicU32,
    family_lock: *mut u32,
    families: *const *const Family,
    family_count: *const u32,
    shape_index: Opaque,
    owner_key: Opaque,
    latched: *const AtomicU64,
    made: *const AtomicI32,
    entries: *mut Entry,
    next: *mut i32,
    prepare: Scratch,
    upgrade: Scratch,
    decomp: Scratch,
    buffer_format: unsafe extern "C" fn(Pixel, i32) -> Pixel,
    buffer_view: unsafe extern "C" fn(Id, Pixel) -> Id,
    layers: unsafe extern "C" fn(Id, usize) -> usize,
    get_view: unsafe extern "C" fn(Id, *const View, u64, *mut Id) -> Id,
    put_view: unsafe extern "C" fn(Id, *const Pool, *const View, Id, Id) -> i32,
    defer: unsafe extern "C" fn(Id),
    alias_shared: unsafe extern "C" fn(*const Texture) -> i32,
    family_ok: unsafe extern "C" fn(i32, Id, u64) -> i32,
    lead: unsafe extern "C" fn(i32, Id) -> u32,
    check_resource: unsafe extern "C" fn(Id, *const c_char, i32),
    sampled: unsafe extern "C" fn(*const Row) -> i32,
    tracked: unsafe extern "C" fn(Id) -> i32,
    epoch: unsafe extern "C" fn() -> u64,
    fresh: unsafe extern "C" fn(*const Row) -> i32,
    note: unsafe extern "C" fn(Id),
    wrote: unsafe extern "C" fn(Id),
    invalidate: unsafe extern "C" fn(Id),
    sparse_wrote: unsafe extern "C" fn(*const Texture),
    resolve: unsafe extern "C" fn(*const Texture, *mut i32, i32, *mut Id) -> Id,
    replay: unsafe extern "C" fn(*const Texture) -> Id,
    atomic_alias: unsafe extern "C" fn(Id) -> i32,
    family: unsafe extern "C" fn(Id, *mut u64) -> Id,
    is_compressed: unsafe extern "C" fn(Id) -> i32,
    dimensions: unsafe extern "C" fn(Id) -> u64,
    usage: unsafe extern "C" fn(*const Texture, Pixel) -> usize,
    decompress: unsafe extern "C" fn(*const Texture, Id, usize) -> Id,
    alias_on: unsafe extern "C" fn() -> i32,
    alias_wrote: unsafe extern "C" fn(*const Texture, Id, u32),
    read: unsafe extern "C" fn(*const Texture, Id),
    write: unsafe extern "C" fn(*const Texture, Id),
    pend: unsafe extern "C" fn(*const Texture, Id, i32, i32, i32, u64),
    valid: unsafe extern "C" fn(Id) -> i32,
    prepare_write: unsafe extern "C" fn(Id, i32),
    end: unsafe extern "C" fn(*const c_char, i32),
    upgrade_texture: unsafe extern "C" fn(*const Texture, Id, usize, Pixel) -> Id,
    dirty: unsafe extern "C" fn(),
    paired: unsafe extern "C" fn(*const Texture, *mut Texture) -> i32,
    materialized: unsafe extern "C" fn(*const Texture) -> Id,
    bridge: unsafe extern "C" fn(i32, i32) -> i32,
    texture_type: unsafe extern "C" fn(i32, i32) -> usize,
    aliases: unsafe extern "C" fn(Id, unsafe extern "C" fn(Id, &Alias, Id)),
    lazy: unsafe extern "C" fn() -> i32,
    bound: unsafe extern "C" fn(i32, i32) -> u64,
    id: unsafe extern "C" fn(u64) -> i32,
    bump: unsafe extern "C" fn(i32, i32),
    handle: unsafe extern "C" fn(i32, i32, i32) -> u32,
    push: unsafe extern "C" fn(i32, i32) -> u32,
    uniform_id: unsafe extern "C" fn(u32) -> i32,
    feedback: unsafe extern "C" fn(u64),
}

const _: () = {
    assert!(size_of::<Bind>() == 28 && offset_of!(Bind, read) == 25);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, pool) == 96);
    assert!(size_of::<Row>() == 600 && offset_of!(Row, image) == 88 && offset_of!(Row, sw) == 82);
    assert!(offset_of!(Row, retired) == 504 && offset_of!(Row, evicted) == 522);
    assert!(size_of::<View>() == 28 && size_of::<Family>() == 32 && size_of::<Alias>() == 56);
    assert!(size_of::<Query>() == 80 && size_of::<Entry>() == 80 && size_of::<Plan>() == 88);
    assert!(size_of::<Api>() == 72 * 8 && size_of::<Views>() == 6 * 8);
};

unsafe extern "C" {
    static feo_m5_images: Api;
    static feo_m5_image_views: Views;
    static mut g_smu: u32;
    static g_ser_gen: AtomicU64;
    static g_gws_clear_gen: AtomicU64;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn feo_image_prepare(query: *const Query, plan: *mut Plan) -> i32;
    fn feo_image_match(
        row: *const Row,
        bind: *const Bind,
        policy: Opaque,
        ounce: i32,
        alias: i32,
    ) -> i32;
    fn nvn_sparse_pool(pool: Opaque) -> i32;
    fn nvn_sparse_gen() -> u64;
    fn nvn_fmt_to_mtl(f: i32, pixel: *mut u32, channels: *mut u8) -> i32;
    fn nvn_hm_get(map: Opaque, key: *const u8) -> Id;
    fn nvn_tex_layout(desc: *const Desc, out: *mut MaybeUninit<[u64; 5]>);
    fn dm_sdk_ounce() -> i32;
    fn dm_log(fmt: *const c_char, ...);
    fn image_shape(image: *const Texture) -> i32;
    fn imshape_treg_idx(id: i32, texture: *const Texture, add: i32);
    fn own_peek_ref(serial: u64) -> Opaque;
    fn own_alias_peek(key: *const core::ffi::c_void) -> Id;
    fn mtl_pf_bytes(pf: Pixel) -> usize;
    fn pf_srgb_linear(pf: Pixel) -> Pixel;
    fn mtl_tex_gpu_written(image: Opaque);
    fn treg_sampled_pkg_add(id: i32);
    fn realloc(p: Id, n: usize) -> Id;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_retain(id: Id) -> Id;
    fn objc_release(id: Id);
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn objc_getAssociatedObject(object: Id, key: Opaque) -> Id;
}

// Register each selector once. Use the exact arm64 signature, including
// one-byte BOOL and by-value NSRange parameters.
macro_rules! send {
    ($receiver:expr, $name:literal $(,$ty:ty=>$arg:expr)*; $ret:ty) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        let sel = *SEL.get_or_init(|| sel_registerName($name.as_ptr()) as usize) as Id;
        let send: unsafe extern "C" fn(Id,Id $(,$ty)*)->$ret = core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send($receiver,sel $(,$arg)*)
    }}
}

struct Owned(Id);
impl Owned {
    unsafe fn hold(id: Id) -> Self {
        Self(unsafe { objc_retain(id) })
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

struct Lock(*mut u32);
impl Lock {
    unsafe fn acquire(p: *mut u32) -> Self {
        unsafe { os_unfair_lock_lock(p) };
        Self(p)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) }
    }
}

#[inline]
fn api() -> &'static Api {
    unsafe { &feo_m5_images }
}

#[inline]
unsafe fn row(id: i32) -> Option<*mut Row> {
    unsafe { (id >= 0 && id < *pools().count).then(|| (*pools().rows).add(id as usize)) }
}
#[inline]
unsafe fn live(id: i32) -> Option<*mut Row> {
    unsafe { row(id).filter(|&r| (*r).ok != 0 && (*r).gone == 0) }
}

#[inline]
unsafe fn root(mut t: Id) -> Id {
    unsafe {
        loop {
            let parent = send!(t,c"parentTexture";Id);
            if parent.is_null() {
                return t;
            }
            t = parent;
        }
    }
}

#[inline]
unsafe fn writable(t: Id) -> bool {
    unsafe { send!(t,c"usage";usize) & WRITE != 0 }
}
#[inline]
unsafe fn pixel(t: Id) -> Pixel {
    unsafe { send!(t,c"pixelFormat";Pixel) }
}
#[inline]
unsafe fn texture_type(t: Id) -> usize {
    unsafe { send!(t,c"textureType";usize) }
}
#[inline]
unsafe fn atomic(pf: Pixel) -> bool {
    matches!(pf, R32U | R32I) || (pf == RG32U && unsafe { (views().dev64)() != 0 })
}

impl Bind {
    fn writes(&self) -> bool {
        self.rw != 0 || self.atom != 0
    }
    unsafe fn atomic_format(&self) -> Pixel {
        match self.atom {
            1 if self.class == 2 => R32I,
            1 => R32U,
            2 if unsafe { (views().dev64)() != 0 } => RG32U,
            _ => 0,
        }
    }
    unsafe fn atomic_ok(&self, t: Id) -> bool {
        unsafe {
            let base = root(t);
            let pf = pixel(t);
            let fmt = if self.atom == 2 {
                pf == RG32U && (views().dev64)() != 0
            } else {
                matches!(pf, R32U | R32I)
            };
            fmt && atomic(pixel(base))
                && writable(base)
                && texture_type(t) == self.tt as usize
                && send!(t,c"sampleCount";usize) == 1
        }
    }
    unsafe fn buffer_alias(&self, t: Id, tt: u8, pf: Pixel) -> Pixel {
        if self.atom == 0 || tt != BUFFER {
            return 0;
        }
        unsafe {
            let want = self.atomic_format();
            if want != 0
                && mtl_pf_bytes(pf) == mtl_pf_bytes(want)
                && (pf != want || !self.atomic_ok(t))
            {
                want
            } else {
                0
            }
        }
    }
    unsafe fn class_view(&self, tt: usize, pf: Pixel) -> bool {
        unsafe { (views().class_view)(tt, pf, self.class.into()) != 0 }
    }
    unsafe fn matches(&self, r: *const Row) -> i32 {
        unsafe { feo_image_match(r, self, api().policy, dm_sdk_ounce(), -1) }
    }
    unsafe fn alias_matches(&self, r: *const Row) -> bool {
        unsafe { feo_image_match(r, self, api().policy, 0, i32::from(*api().bound_base != 0)) != 0 }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_atomic(t: Id, b: &Bind) -> i32 {
    unsafe { b.atomic_ok(t).into() }
}

#[cold]
unsafe fn missing_write(id: i32, t: Id, b: &Bind) {
    unsafe {
        if (*views().warning).fetch_add(1, Relaxed) != 0 {
            return;
        }
        let info = row(id).filter(|&r| (*r).ok != 0).map(|r| &(*r).image);
        dm_log(c"[dm] [nvn-mtl] [RED] texture bound to an image slot lacks the shader-write usage (texture ID %d, serial %llu, target %d, format %#x, flags %#x, Metal usage %#lx, parent usage %#lx, slot %u, writes %u)".as_ptr(),
            id,info.map_or(0,|x|x.serial),info.map_or(-1,|x|x.desc.target),info.map_or(0,|x|x.desc.format as u32),info.map_or(0,|x|x.desc.flags as u32),
            send!(t,c"usage";usize),send!(send!(t,c"parentTexture";Id),c"usage";usize),u32::from(b.reg),u32::from(b.rw));
    }
}

#[derive(Default)]
struct MetalView {
    texture: Id,
    rid: u64,
    tt: u8,
    pf: u32,
}
impl MetalView {
    unsafe fn find(id: i32) -> Self {
        let mut v = Self::default();
        if id >= 0 {
            v.rid = unsafe { (views().fast)(id, &mut v.texture, &mut v.tt, &mut v.pf) }
        }
        v
    }
    unsafe fn write_usage(&self, id: i32) -> u8 {
        unsafe {
            if let Some(r) = row(id).filter(|&r| (*r).view == self.texture) {
                return (*r).sw;
            }
            if writable(self.texture) {
                1
            } else if writable(send!(self.texture,c"parentTexture";Id)) {
                2
            } else {
                0
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_binding(
    id: i32,
    b: &Bind,
    rid: *mut u64,
    real: *mut i32,
    out_tt: *mut u8,
) -> Id {
    // Under g_rmu the registration or dummy cache holds the returned +0 view.
    unsafe {
        let mut v = MetalView::find(id);
        if !v.texture.is_null() {
            let usage = v.write_usage(id);
            let swizzle = usage & 2 != 0;
            let alias = b.buffer_alias(v.texture, v.tt, v.pf as usize) != 0;
            if b.writes() && usage & 1 == 0 && !swizzle && !alias {
                missing_write(id, v.texture, b);
                v.texture = null_mut();
            } else if swizzle
                || alias
                || v.tt != b.tt
                || b.class_view(v.tt.into(), v.pf as usize)
                || (v.tt != BUFFER && pf_srgb_linear(v.pf as usize) != 0)
            {
                let mut new_id = 0;
                let fit = (views().fit)(
                    id,
                    v.texture,
                    b.class.into(),
                    b.tt.into(),
                    b.atom.into(),
                    &mut new_id,
                );
                if !fit.is_null() {
                    v.texture = fit;
                    v.rid = new_id;
                    v.tt = b.tt
                } else if swizzle {
                    v.texture = null_mut()
                }
            }
        }
        *real = (!v.texture.is_null()).into();
        if v.texture.is_null() {
            v.texture = (pools().dummy)(b.tt.into(), b.class.into());
            v.rid = (*views().dummy_ids.add((b.tt % 10) as usize))[(b.class & 3) as usize];
            v.tt = b.tt;
        }
        *rid = v.rid;
        if !out_tt.is_null() {
            *out_tt = v.tt
        }
        v.texture
    }
}

// The texture and its view share bits. sRGB images always get their linear
// twin, without a second transfer-function conversion on a load or store.
fn integer_view(bytes: usize, class: u8) -> Pixel {
    let unsigned = match bytes {
        1 => 13,
        2 => 23,
        4 => R32U,
        8 => RG32U,
        16 => 123,
        _ => return 0,
    };
    unsigned + usize::from(class != UINT)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    start: usize,
    count: usize,
}

#[repr(C)]
struct ResourceId(u64);

const TRANSIENT: i32 = 1;
const PACKAGE: i32 = 2;
const RETIRED: i32 = 4;
const SPARSE: i32 = 8;
const FALLBACK: i32 = 16;

impl MetalView {
    unsafe fn fit_pool(&mut self, b: &Bind, row: *const Row, flags: &mut i32) -> bool {
        unsafe {
            let t = self.texture;
            let pf = self.pf as usize;
            let cls = b.class_view(self.tt.into(), pf);
            let linear = if self.tt != BUFFER {
                pf_srgb_linear(pf)
            } else {
                0
            };
            let alias = if b.tt == BUFFER {
                b.buffer_alias(t, self.tt, pf)
            } else {
                0
            };
            let retype = self.tt != b.tt;
            let change = retype || cls || linear != 0 || alias != 0;
            let write = writable(t);
            if write && !change {
                return true;
            }

            let (mut base, mut level, mut slice) = (t, 0usize, 0usize);
            loop {
                let parent = send!(base,c"parentTexture";Id);
                if parent.is_null() {
                    break;
                }
                level = level.wrapping_add(send!(base,c"parentRelativeLevel";usize));
                slice = slice.wrapping_add(send!(base,c"parentRelativeSlice";usize));
                base = parent;
            }
            let swizzle = !write && base != t && writable(base);
            if b.rw != 0 && !write && !swizzle && alias == 0 {
                return false;
            }
            if !change && !swizzle {
                return true;
            }

            let target = if alias != 0 {
                alias
            } else if !cls {
                if linear != 0 { linear } else { pf }
            } else if b.class == FLOAT {
                (api().buffer_format)(pf, b.class.into())
            } else {
                integer_view(mtl_pf_bytes(pf), b.class)
            };
            let layers = if retype {
                (api().layers)(t, b.tt.into())
            } else if self.tt == 7 {
                1
            } else {
                send!(t,c"arrayLength";usize).wrapping_mul(if matches!(self.tt, 5 | 6) {
                    6
                } else {
                    1
                })
            };
            if target == 0
                || layers == 0
                || (matches!(b.tt, 5 | 6) && send!(t,c"width";usize) != send!(t,c"height";usize))
                || (cls && send!(base,c"usage";usize) & VIEW == 0)
            {
                return false;
            }
            let levels = send!(t,c"mipmapLevelCount";usize);
            let key = View {
                pf: target as u32,
                level: level as u32,
                levels: levels as u32,
                slice: slice as u32,
                slices: layers as u32,
                tt: b.tt,
                channels: [2, 3, 4, 5],
                pad: [0; 3],
            };
            let mut package = null_mut();
            let mut v = (api().get_view)(base, &key, (*row).image.serial, &mut package);
            if v.is_null() {
                // Cache insertion or deferred release retains the new view.
                // The buffer helper returns +0, Metal's new* method returns +1.
                let created = if b.tt == BUFFER
                    && texture_type(base) == BUFFER as usize
                    && !send!(base,c"buffer";Id).is_null()
                    && atomic(target)
                {
                    Owned::hold((api().buffer_view)(base, target))
                } else {
                    Owned(
                        send!(base,c"newTextureViewWithPixelFormat:textureType:levels:slices:",
                        Pixel=>target,usize=>b.tt.into(),Range=>Range{start:level,count:levels},Range=>Range{start:slice,count:layers};Id),
                    )
                };
                v = created.0;
                if v.is_null() {
                    return false;
                }
                if (api().put_view)(base, (*row).image.pool, &key, v, package) == 0 {
                    (api().defer)(v);
                    *flags |= TRANSIENT;
                }
            }
            self.texture = v;
            self.rid = send!(v,c"gpuResourceID";ResourceId).0;
            true
        }
    }
}

unsafe fn sparse_pool(t: *const Texture) -> bool {
    unsafe { !(*t).pool.is_null() && nvn_sparse_pool((*t).pool.cast()) != 0 }
}

unsafe fn mark_package(id: i32, r: *const Row, flags: &mut i32) {
    unsafe {
        let image = &raw const (*r).image;
        if (*r).package != 0 {
            if (api().sampled)(r) != 0 {
                treg_sampled_pkg_add(id);
            } else if sparse_pool(image) {
                let selected = (*r).sparse != 0
                    && !(*r).view.is_null()
                    && (*image).serial != 0
                    && (*image).desc.target != TARGET_BUFFER
                    && (api().tracked)(own_peek_ref((*image).serial).cast_mut()) != 0;
                *flags |= if selected { SPARSE } else { FALLBACK };
            } else {
                *flags |= PACKAGE
            }
        }
        if (*r).retired != 0 && !(*r).view.is_null() {
            *flags |= if (*r).submission == *pools().submission {
                TRANSIENT
            } else {
                RETIRED
            };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_element(
    id: i32,
    b: &Bind,
    rid: *mut u64,
    lead: *mut u32,
    flags: &mut i32,
    dead: *mut i32,
) -> i32 {
    // feo_image_gpu calls this with g_rmu held and distinct output words.
    unsafe {
        let Some(r) = row(id) else { return 0 };
        let m = b.matches(r);
        if m <= 0 {
            if m < 0 && !dead.is_null() {
                *dead = 1
            }
            return 0;
        }
        let image = &raw const (*r).image;
        if (*r).view.is_null()
            && (*r).evicted != 0
            && own_peek_ref((*image).serial).is_null()
            && (((*r).retired != 0 && (*image).desc.target != TARGET_BUFFER)
                || (api().alias_shared)(image) == 0)
        {
            return 0;
        }
        let mut v = MetalView::find(id);
        if v.texture.is_null() || v.rid == 0 {
            if (*r).view.is_null() {
                *flags |= if sparse_pool(image) {
                    FALLBACK
                } else {
                    PACKAGE
                }
            }
            return 0;
        }
        if (*r).evicted != 0 {
            (*r).evicted = 0
        }
        if (api().family_ok)(id, v.texture, (*image).serial) == 0 || !v.fit_pool(b, r, flags) {
            return 0;
        }
        if b.atom != 0 && !b.atomic_ok(v.texture) {
            return 0;
        }
        if !lead.is_null() && texture_type(v.texture) == BUFFER.into() {
            *lead = (api().lead)(id, v.texture)
        }
        if *api().check != 0 {
            (api().check_resource)(v.texture, c"img_pool_gpu".as_ptr(), id)
        }
        mark_package(id, r, flags);
        *rid = v.rid;
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_bound(stage: i32) {
    if !(0..6).contains(&stage) {
        return;
    }
    unsafe {
        for k in 0..32 {
            let id = (api().id)((api().bound)(stage, k));
            if let Some(r) = live(id)
                && (*r).image.desc.flags & IMAGE == 0
            {
                imshape_treg_idx(id, &raw const (*r).image, 0);
                (*r).image.desc.flags |= IMAGE;
                (api().bump)(id, 0);
            }
        }
    }
}

#[derive(Default)]
struct Upgrade {
    needed: bool,
    reinterpret: bool,
}
impl Bind {
    unsafe fn upgrade(&self, base: Id) -> Upgrade {
        if base.is_null() {
            return Upgrade::default();
        }
        unsafe {
            let reinterpret =
                self.atom == 1 && self.class != FLOAT && (api().atomic_alias)(base) != 0;
            Upgrade {
                needed: reinterpret || !writable(base),
                reinterpret,
            }
        }
    }
    unsafe fn eligible(&self, id: i32, pool: bool) -> Option<*mut Row> {
        unsafe {
            live(id)
                .filter(|&r| !pool || ((*r).image.desc.flags & IMAGE != 0 && self.matches(r) > 0))
        }
    }
}

unsafe fn note_texture(t: Id, pool: bool) -> Owned {
    unsafe {
        if pool {
            (api().note)(t)
        } else {
            (api().wrote)(t)
        }
        Owned::hold(root(t))
    }
}

unsafe fn copy_image(r: *const Row) -> Texture {
    let mut t = unsafe { (*r).image };
    t.desc.flags |= IMAGE;
    t
}

unsafe fn write_level(r: *const Row) -> u32 {
    unsafe {
        if (*r).has_view != 0 && (*r).overrides & 1 != 0 {
            (*r).level.into()
        } else {
            0
        }
    }
}

unsafe fn finish_upgrade(b: &Bind, id: i32, pool: bool) {
    unsafe {
        (api().end)(c"image_prepare_one".as_ptr(), line!() as i32);
        // The registration may have changed while the render pass ended.
        let _guard = Lock::acquire(api().lock);
        let Some(r) = b.eligible(id, pool) else {
            return;
        };
        let image = copy_image(r);
        let base = Owned::hold(root((api().replay)(&image)));
        let u = b.upgrade(base.0);
        if !u.needed {
            return;
        }
        let pf = pixel(base.0);
        let mut usage = (api().usage)(&image, pf);
        let target = if u.reinterpret {
            usage |= ATOMIC;
            if b.class == UINT { R32U } else { R32I }
        } else {
            pf
        };
        (api().upgrade_texture)(&image, base.0, usage, target);
        (api().dirty)();
    }
}

// Resolve before the encoder opens. Most cached views don't need a 128-byte
// texture copy, so copy only if the work can outlive the descriptor lock.
unsafe fn prepare_one(id: i32, b: &Bind, pool: bool) -> u64 {
    if id < 0 {
        return 0;
    }
    unsafe {
        let a = api();
        let guard = Lock::acquire(a.lock);
        let Some(r) = b.eligible(id, pool) else {
            return 0;
        };
        let t = &raw const (*r).image;
        if (*t).desc.target == TARGET_BUFFER {
            mtl_tex_gpu_written(t.cast());
            if !(*r).view.is_null() && (*r).epoch == (a.epoch)() {
                (a.note)((*r).view)
            }
            return 0;
        }
        let serial = (*t).serial;
        let alias = !pool || b.alias_matches(r);
        let mut cached = !(*r).view.is_null() && (*r).epoch == (a.epoch)() && (a.fresh)(r) != 0;
        let owner = if cached { (*r).family } else { null_mut() };
        let dimensions = if cached { (*r).dimensions } else { 0 };
        let pair = alias && (*a.pairs).load(Relaxed) != 0;
        let uncompressed = !pool && (a.alias_on)() != 0;
        let mut image = MaybeUninit::uninit();
        let mut level = 0;
        let mut base;
        if cached {
            mtl_tex_gpu_written(t.cast());
            if (*r).sparse != 0 {
                (a.sparse_wrote)(t)
            }
            base = note_texture((*r).view, pool);
            if pair || uncompressed {
                image.write(copy_image(r));
                level = write_level(r);
            }
        } else {
            let copy = image.write(copy_image(r));
            mtl_tex_gpu_written(ptr::from_ref(copy).cast());
            level = write_level(r);
            let resolved = (a.resolve)(copy, null_mut(), (*r).retired, null_mut());
            (a.sparse_wrote)(copy);
            base = note_texture(resolved, pool);
        }
        (a.invalidate)(base.0);
        let mut u = b.upgrade(base.0);
        let expand = u.needed && !u.reinterpret;
        let consider = !base.0.is_null() && (expand || (pool && (!cached || !owner.is_null())));
        if cached && !pair && !uncompressed && consider {
            image.write(copy_image(r));
        }
        drop(guard);
        // image is initialized for all paths which access it below.
        if consider {
            let fam = if cached && !u.needed {
                owner
            } else {
                (a.family)(base.0, null_mut())
            };
            if !fam.is_null() && ((pool && (a.is_compressed)(fam) != 0) || expand) {
                let add = if expand {
                    (a.usage)(image.as_ptr(), pixel(base.0))
                } else {
                    0
                };
                (a.decompress)(image.as_ptr(), base.0, add);
                let _guard = Lock::acquire(a.lock);
                if live(id).is_some() {
                    base = note_texture((a.replay)(image.as_ptr()), pool);
                    u = b.upgrade(base.0);
                } else {
                    base = Owned(null_mut());
                    u = Upgrade::default();
                }
                cached = false;
            }
        }
        if pair {
            (a.alias_wrote)(image.as_ptr(), base.0, level)
        }
        if !pool && !base.0.is_null() {
            if uncompressed {
                if b.read != 0 || b.atom != 0 {
                    (a.read)(image.as_ptr(), base.0)
                } else {
                    (a.write)(image.as_ptr(), base.0)
                }
                (a.pend)(image.as_ptr(), base.0, 0, 0, 0, *a.barrier);
            }
            let valid = if cached {
                owner.is_null() || (a.dimensions)(owner) == dimensions
            } else {
                (a.valid)(base.0) != 0
            };
            if !valid {
                (a.prepare_write)(base.0, 0)
            }
        }
        if u.needed {
            finish_upgrade(b, id, pool)
        }
        serial
    }
}

fn plain(format: i32) -> bool {
    !matches!(format,0x31..=0x36|0x41..=0x50|0x79..=0x94)
}

unsafe fn mapped(format: i32) -> Option<Pixel> {
    let mut pf = 0;
    (unsafe { nvn_fmt_to_mtl(format, &mut pf, null_mut()) } != 0).then_some(pf as usize)
}

unsafe fn family_candidate(f: &Family, b: &Bind) -> Option<i32> {
    unsafe {
        let a = api();
        if !plain(f.format) || (b.rw != 0 && feo_m5_image_writable(mapped(f.format)?, 1) == 0) {
            return None;
        }
        let key = [f.pool as usize, f.offset as usize];
        let bucket = nvn_hm_get(a.shape_index, key.as_ptr().cast())
            .cast::<Bucket>()
            .as_ref()?;
        for index in 0..bucket.count {
            let id = *bucket.ids.add(index as usize);
            if id < *a.bound_base {
                continue;
            }
            let Some(r) = live(id) else { continue };
            let t = &raw const (*r).image;
            if (*t).desc.format != f.format
                || (*t).desc.flags & IMAGE != 0
                || image_shape(t) == 0
                || b.matches(r) <= 0
            {
                continue;
            }
            let texture = if (*r).view.is_null() {
                (a.materialized)(t)
            } else {
                (*r).view
            };
            if texture.is_null() {
                continue;
            }
            let owner = (a.family)(texture, null_mut());
            if owner == f.owner && !owner.is_null() && (a.is_compressed)(owner) != 0 {
                return Some(id);
            }
        }
        None
    }
}

impl List {
    unsafe fn append(&mut self, id: i32) {
        if self.n == self.cap {
            self.cap = self
                .cap
                .checked_mul(2)
                .unwrap_or_else(|| std::process::abort())
                .max(32);
            self.ptr =
                unsafe { realloc(self.ptr.cast(), self.cap as usize * size_of::<i32>()) }.cast();
            if self.ptr.is_null() {
                unsafe {
                    dm_log(
                        c"[dm] [nvn-mtl] FATAL no memory for image pool family decompress".as_ptr(),
                    )
                };
                std::process::abort()
            }
        }
        unsafe { self.ptr.add(self.n as usize).write(id) }
        self.n += 1;
    }
}

// Snapshot only currently compressed families under the leaf lock. The
// shape index remains protected by g_rmu while resolving the snapshot.
unsafe fn collect_families(b: &Bind, out: &mut List) {
    unsafe {
        let a = api();
        if dm_sdk_ounce() == 0
            || b.atom != 0
            || (*a.compressed).load(Relaxed) == 0
            || (b.tt != 2 && (a.bridge)(2, b.tt.into()) == 0)
        {
            return;
        }
        let mut stack = [MaybeUninit::<Family>::uninit(); 32];
        let mut heap = Vec::<Family>::new();
        let guard = Lock::acquire(a.family_lock);
        let count = *a.family_count as usize;
        if count == 0 {
            return;
        }
        let copy = if count <= stack.len() {
            stack.as_mut_ptr().cast::<Family>()
        } else {
            if heap.try_reserve_exact(count).is_err() {
                return;
            }
            heap.as_mut_ptr()
        };
        ptr::copy_nonoverlapping(*a.families, copy, count);
        drop(guard);
        for family in slice::from_raw_parts(copy, count) {
            if let Some(id) = family_candidate(family, b) {
                out.append(id)
            }
        }
    }
}

unsafe fn made_view(r: *const Row, t: *const Texture) -> Id {
    unsafe {
        let texture = (api().materialized)(t);
        if texture.is_null() && !(*r).view.is_null() && (*r).epoch == (api().epoch)() {
            (*r).view
        } else {
            texture
        }
    }
}

unsafe fn additional_usage(t: Id) -> usize {
    WRITE
        | if unsafe { atomic(pixel(t)) } {
            ATOMIC
        } else {
            0
        }
}

unsafe fn load(id: i32, base: bool) -> Option<(Texture, Owned)> {
    unsafe {
        let _guard = Lock::acquire(api().lock);
        let r = live(id)?;
        let image = (*r).image;
        let t = made_view(r, &image);
        if t.is_null() {
            return None;
        }
        Some((image, Owned::hold(if base { root(t) } else { t })))
    }
}

unsafe fn decompress_ids(ids: &[i32]) {
    unsafe {
        for &id in ids {
            if let Some((image, t)) = load(id, false) {
                let add = if dm_sdk_ounce() != 0 {
                    additional_usage(t.0)
                } else {
                    0
                };
                (api().decompress)(&image, t.0, add);
            }
        }
    }
}

// Never materialize a lazy CPU-backed registration during the sweep. The
// latched class requests shader-write usage on its first real upload.
unsafe fn needs_upgrade(r: *const Row, b: &Bind) -> bool {
    unsafe {
        let image = &raw const (*r).image;
        if (*image).desc.flags & IMAGE != 0
            || (*image).desc.target == TARGET_BUFFER
            || b.matches(r) <= 0
        {
            return false;
        }
        let base = root(made_view(r, image));
        if base.is_null() || writable(base) {
            return false;
        }
        if b.atom != 0 {
            return true;
        }
        let Some(mut pf) = mapped((*image).desc.format) else {
            return false;
        };
        if (*r).has_view != 0 && (*r).overrides & 4 != 0 {
            let Some(view) = mapped((*r).format.into()) else {
                return false;
            };
            if view != 0 {
                pf = view
            }
        }
        !b.class_view(texture_type(base), pf) || send!(base,c"usage";usize) & VIEW != 0
    }
}

#[derive(Default)]
struct Counts {
    standalone: i32,
    family: i32,
}
impl Counts {
    unsafe fn upgrade(&mut self, image: &mut Texture, base: Id, alias: bool) {
        unsafe {
            let a = api();
            let add = additional_usage(base);
            if !(a.family)(base, null_mut()).is_null() {
                (a.decompress)(image, base, add);
                self.family += 1;
            } else {
                if alias {
                    image.pool = null()
                }
                (a.upgrade_texture)(image, base, add, pixel(base));
                (a.dirty)();
                self.standalone += 1;
            }
        }
    }

    unsafe fn upgrade_ids(&mut self, ids: &[i32]) {
        if ids.is_empty() {
            return;
        }
        unsafe {
            (api().end)(c"nvn2_sw_upgrade_ids".as_ptr(), line!() as i32);
            for &id in ids {
                if let Some((mut image, t)) = load(id, true)
                    && !writable(t.0)
                {
                    self.upgrade(&mut image, t.0, false);
                }
            }
        }
    }
}

unsafe fn as_texture(obj: Id) -> Id {
    static TEXTURE: OnceLock<usize> = OnceLock::new();
    unsafe {
        let protocol =
            *TEXTURE.get_or_init(|| objc_getProtocol(c"MTLTexture".as_ptr()) as usize) as Id;
        if send!(obj,c"conformsToProtocol:",Id=>protocol;bool) {
            root(obj)
        } else {
            null_mut()
        }
    }
}

struct Sweep<'a> {
    bind: &'a Bind,
    owners: HashSet<Id>,
    bases: HashSet<Id>,
    items: Vec<(Alias, Texture, Owned, Owned)>,
}
unsafe extern "C" fn collect_alias(context: Id, key: &Alias, shared: Id) {
    // The host invokes the block synchronously, once per entry under g_smu.
    unsafe {
        let sweep = &mut *context.cast::<Sweep<'_>>();
        let a = api();
        let b = sweep.bind;
        let d = &key.desc;
        if d.target == TARGET_BUFFER || d.samples > 1 || d.flags & 2 != 0 || !plain(d.format) {
            return;
        }
        let have = (a.texture_type)(d.target, 2) as i32;
        if have != b.tt as i32 && (a.bridge)(have, b.tt.into()) == 0 {
            return;
        }
        let base = as_texture(shared);
        if base.is_null()
            || send!(base,c"isSparse";bool)
            || send!(base,c"sampleCount";usize) > 1
            || writable(base)
        {
            return;
        }
        let pf = pixel(base);
        if feo_m5_image_writable(pf, d.target) == 0 {
            return;
        }
        if b.atom != 0 {
            if pf != b.atomic_format() {
                return;
            }
        } else if b.class_view(texture_type(base), pf) && send!(base,c"usage";usize) & VIEW == 0 {
            return;
        }
        let owner = objc_getAssociatedObject(base, a.owner_key);
        if !owner.is_null() {
            if !sweep.owners.insert(owner) {
                return;
            }
        } else if sweep.bases.contains(&base) {
            return;
        }
        sweep.bases.insert(base);
        let mut t: Texture = core::mem::zeroed();
        t.pool = key.pool;
        t.offset = key.offset;
        t.desc = key.desc;
        if !t.pool.is_null() && !(*t.pool).mem.is_null() {
            t.mem = (*t.pool).mem.wrapping_offset(t.offset as isize)
        }
        nvn_tex_layout(&t.desc, &mut t.layout);
        sweep
            .items
            .push((*key, t, Owned::hold(base), Owned::hold(owner)));
    }
}

unsafe fn sweep_aliases(b: &Bind, counts: &mut Counts) {
    // Keep both deduplication sets independent. Family members share their
    // owner, standalone views share a base. Visit in original alias order.
    unsafe {
        let mut s = Sweep {
            bind: b,
            owners: HashSet::new(),
            bases: HashSet::new(),
            items: Vec::new(),
        };
        {
            let _guard = Lock::acquire(&raw mut g_smu);
            (api().aliases)(ptr::from_mut(&mut s).cast(), collect_alias);
        }
        if !s.items.is_empty() {
            (api().end)(c"nvn2_sw_sweep_alias".as_ptr(), line!() as i32)
        }
        for (key, t, base, _) in &mut s.items {
            if !writable(base.0)
                && as_texture(own_alias_peek(core::ptr::from_ref(key).cast())) == base.0
            {
                counts.upgrade(t, base.0, true)
            }
        }
    }
}

fn class_mask(b: &Bind) -> u64 {
    if b.tt >= BUFFER || b.class >= 3 || !b.writes() {
        return 0;
    }
    1u64 << ((b.tt * 3 + b.class) * 2 + u8::from(b.atom != 0))
}

// g_treg_occ mirrors row.ok, one bit per descriptor. Skip empty runs without
// reading 600 bytes per ID. Low-bit iteration keeps ascending scan order.
fn visit_occupied(words: &[u64], n: usize, mut visit: impl FnMut(i32)) {
    for (index, &word) in words.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let id = (index << 6) + bits.trailing_zeros() as usize;
            if id >= n {
                return;
            }
            visit(id as i32);
            bits &= bits - 1;
        }
    }
}

unsafe fn latch(b: &Bind) -> bool {
    unsafe {
        let a = api();
        let mask = class_mask(b);
        if mask == 0 || (*a.latched).load(Acquire) & mask != 0 {
            return false;
        }
        let mut ids = Vec::new();
        {
            let _guard = Lock::acquire(a.lock);
            if (*a.latched).fetch_or(mask, AcqRel) & mask != 0 {
                return false;
            }
            if (*a.made).load(Acquire) != 0 && *pools().count > 0 {
                let n = *pools().count as usize;
                let words = slice::from_raw_parts(*a.occupied, n.div_ceil(64));
                visit_occupied(words, n, |id| {
                    if let Some(r) = live(id)
                        && needs_upgrade(r, b)
                    {
                        ids.push(id)
                    }
                });
            }
        }
        let mut counts = Counts::default();
        counts.upgrade_ids(&ids);
        if (*a.made).load(Acquire) != 0 {
            sweep_aliases(b, &mut counts)
        }
        dm_log(c"[dm] [nvn-mtl] DM_NVN_LAZY_SW: latched class (dtt=%d dpf=%d atom=%d); swept %d materialized tex (%d standalone, %d family)".as_ptr(),
            i32::from(b.tt),i32::from(b.class),i32::from(b.atom!=0),ids.len() as i32,counts.standalone,counts.family);
        true
    }
}

unsafe extern "C" fn inspect(id: i32, b: &Bind, mode: i32) -> i32 {
    const GUEST: i32 = 1;
    const SPARSE: i32 = 2;
    const LAZY: i32 = 4;
    const ALIAS: i32 = 8;
    const PREPARE: i32 = 1;
    const UPGRADE: i32 = 2;
    const PAIRED: i32 = 3;
    unsafe {
        let Some(r) = live(id) else { return 0 };
        let t = &raw const (*r).image;
        if (*t).desc.flags & IMAGE == 0 {
            return if mode & LAZY != 0 && needs_upgrade(r, b) {
                UPGRADE
            } else {
                0
            };
        }
        if mode == LAZY || b.matches(r) <= 0 {
            return 0;
        }
        if mode == GUEST {
            if !(*t).pool.is_null() && (*(*t).pool).flags & 0x201 == 0 {
                let copy = *t;
                mtl_tex_gpu_written(ptr::from_ref(&copy).cast());
            }
            return 0;
        }
        let buffer = (*t).desc.target == TARGET_BUFFER;
        if mode == SPARSE {
            return if !buffer && sparse_pool(t) {
                PREPARE
            } else {
                0
            };
        }
        if buffer {
            mtl_tex_gpu_written(t.cast());
            return 0;
        }
        if mode & ALIAS != 0
            && b.alias_matches(r)
            && (api().paired)(t, MaybeUninit::uninit().as_mut_ptr()) != 0
        {
            PAIRED
        } else {
            PREPARE
        }
    }
}

unsafe fn prepare_pool(b: &Bind, stage: i32) {
    unsafe {
        let a = api();
        let enabled = dm_sdk_ounce() != 0 && (a.lazy)() != 0 && b.tt != BUFFER;
        let latched = enabled && latch(b);
        let lazy = enabled && (*a.made).load(Acquire) != 0;
        let guard = Lock::acquire(a.lock);
        feo_m5_image_bound(stage);
        let q = (pools().query)(b, *a.bound_base);
        let mut p = Plan {
            writes: g_gws_clear_gen.load(Acquire),
            sparse: nvn_sparse_gen(),
            pairs: (*a.pairs).load(Acquire),
            lazy: lazy.into(),
            latched: latched.into(),
            entries: a.entries,
            next: a.next,
            inspect,
            prepare: a.prepare.get(),
            upgrade: a.upgrade.get(),
        };
        let slot = feo_image_prepare(&q, &mut p);
        a.prepare.save(&p.prepare);
        a.upgrade.save(&p.upgrade);
        let mut decomp = a.decomp.get();
        collect_families(b, &mut decomp);
        a.decomp.save(&decomp);
        drop(guard);
        let before = if slot >= 0 { g_ser_gen.load(SeqCst) } else { 0 };
        Counts::default().upgrade_ids(p.upgrade.elements());
        for &id in p.prepare.elements() {
            prepare_one(id, b, true);
        }
        decompress_ids(decomp.elements());
        if slot >= 0 {
            let entry = &mut *a.entries.add(slot as usize);
            entry.reg = q.reg;
            entry.serial = if before == q.serial {
                g_ser_gen.load(SeqCst)
            } else {
                q.serial
            };
            entry.writes = p.writes;
            entry.sparse = p.sparse;
            entry.pairs = p.pairs;
        }
    }
}

const DIRECT: u8 = 4;
const UNIFORM: u8 = 30;
const POOL: u8 = 43;
const PUSH: u8 = 45;

impl Bind {
    fn written_image(&self) -> bool {
        self.writes()
            && ((self.kind == DIRECT && self.reg < 32)
                || matches!(self.kind, UNIFORM | POOL | PUSH))
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Stage {
    bindings: *const Bind,
    count: i32,
}
impl Stage {
    unsafe fn list(&self) -> &[Bind] {
        if self.count <= 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(self.bindings, self.count as usize) }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_shader(stage: Stage, st: i32) {
    unsafe {
        let a = api();
        for b in stage.list().iter().filter(|b| b.written_image()) {
            let id = match b.kind {
                POOL => {
                    prepare_pool(b, st);
                    continue;
                }
                UNIFORM => (a.uniform_id)((a.handle)(st, b.reg.into(), b.off.into())),
                PUSH => (a.uniform_id)((a.push)(st, b.off.into())),
                _ => (a.id)((a.bound)(st, b.reg.into())),
            };
            let serial = prepare_one(id, b, false);
            if st == 5 && serial != 0 {
                (a.feedback)(serial)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_program(stages: &[Stage; 6], active: u32, cache: &mut i8) {
    unsafe {
        visit_stages(stages, active, cache, |stage, st| {
            feo_m5_image_shader(stage, st)
        })
    }
}
unsafe fn visit_stages(
    stages: &[Stage; 6],
    active: u32,
    cache: &mut i8,
    mut visit: impl FnMut(Stage, i32),
) {
    unsafe {
        if *cache == 0 {
            *cache = 1 + i8::from(
                stages
                    .iter()
                    .any(|s| s.list().iter().any(Bind::written_image)),
            );
        }
        if *cache == 1 {
            return;
        }
        for (st, &stage) in stages.iter().enumerate() {
            if active & (1 << st) != 0 {
                visit(stage, st as i32)
            }
        }
    }
}

// The previous image-table port owns history matching, candidate indexing
// and the patch loop. This layer owns the Metal buffer transaction. A failed
// fork must leave the old resident table and its log position intact.
#[repr(C)]
struct Table {
    key: [i32; 6],
    stamps: [u64; 8],
    overflow: u64,
    buffer: Id,
    gpu: u64,
    lists: [List; 5],
}
struct Allocation {
    buffer: Owned,
    position: u64,
    metadata: i32,
}

#[repr(C)]
struct Operations {
    covered: unsafe extern "C" fn(*const Table, u64, u64) -> i32,
    retained: unsafe extern "C" fn(i32) -> i32,
    contents: unsafe extern "C" fn(*const Table) -> Id,
    allocate: unsafe extern "C" fn(Id, usize, i32, *const Table) -> Id,
    sink: unsafe extern "C" fn(&Bind, *mut u64) -> u64,
    walk: unsafe extern "C" fn(i32, i32),
    element: unsafe extern "C" fn(i32, &Bind, *mut u64, *mut u32, &mut i32, *mut i32) -> i32,
    log: unsafe extern "C" fn(i32, u32, u64, u32),
    begin: unsafe extern "C" fn(i32),
    add: unsafe extern "C" fn(i32, *mut List, i32),
    mark: unsafe extern "C" fn(i32, i32),
    keep: unsafe extern "C" fn(i32, *mut List, *const List),
}
#[repr(C)]
struct Walk {
    ops: *const Operations,
    owner: Id,
    sub: u64,
    trans_gen: u64,
    dirty: u64,
    vgen: u64,
    sparse_writes: u64,
    capacity: i32,
    n: i32,
    metadata: i32,
    log_base: i32,
}
#[repr(C)]
struct ResultSlot {
    slot: i32,
    action: i32,
    sparse: i32,
    candidates: i32,
    real: i32,
}
#[repr(C)]
struct Pools {
    rows: *const *mut Row,
    count: *const i32,
    submission: *const u64,
    dummy: unsafe extern "C" fn(i32, i32) -> Id,
    query: unsafe extern "C" fn(*const Bind, i32) -> Query,
    element: unsafe extern "C" fn(i32, &Bind, *mut u64, *mut u32, &mut i32, *mut i32) -> i32,
    tables: *mut Table,
    next: *mut i32,
    overflow: *const u64,
    mappings: *const u64,
    writes: *const u64,
    runs: *const AtomicU64,
    runs_noted: *const u64,
    shadows: *const u64,
    dirty_log: *const u64,
    trans: *const u64,
    capacity: *const AtomicI32,
    walking: *mut i32,
    writable: *mut i32,
    skipped: *mut u64,
    fallback: *mut u64,
    kept: *mut u64,
    builds: *mut u64,
    patches: *mut u64,
    generation: *mut u64,
    position: unsafe extern "C" fn(i32) -> u64,
    warning: *const AtomicI32,
    take: unsafe extern "C" fn(usize) -> Id,
    patch: unsafe extern "C" fn(i32, Id, i32) -> Id,
    give: unsafe extern "C" fn(Id, i32, u64),
    replace: unsafe extern "C" fn(i32, i32, i32, i32, i32, *mut Id) -> u64,
    seen: unsafe extern "C" fn() -> u64,
    atomic_sink: unsafe extern "C" fn(i32, i32, i32) -> Id,
    note: unsafe extern "C" fn(),
    build: unsafe extern "C" fn(i32, i32, i32),
    log: unsafe extern "C" fn(i32, u32, u64, u32),
    begin: unsafe extern "C" fn(i32),
    add: unsafe extern "C" fn(i32, *mut List, i32),
    mark: unsafe extern "C" fn(i32, i32),
    keep: unsafe extern "C" fn(i32, *mut List, *const List),
}

const _: () = {
    assert!(size_of::<Pools>() == 40 * 8);
    assert!(size_of::<Table>() == 192 && offset_of!(Table, buffer) == 96);
    assert!(size_of::<Walk>() == 72 && size_of::<Operations>() == 96);
};
const LOG_BASE: i32 = 24;

unsafe extern "C" {
    static feo_m5_image_pools: Pools;
    fn feo_image_gpu(
        q: *const Query,
        walk: *const Walk,
        tables: *mut Table,
        next: *mut i32,
    ) -> ResultSlot;
    fn feo_pool_len(need: i32, cap: i32) -> i32;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_sparse_writes() -> u64;
    fn nvn_sparse_shadow_gen() -> u64;
    fn nvn_dirty_sparse_log_now() -> u64;
    fn objc_storeStrong(slot: *mut Id, value: Id);
}

#[inline]
fn pools() -> &'static Pools {
    unsafe { &feo_m5_image_pools }
}

unsafe extern "C" fn covered(table: *const Table, vg: u64, sw: u64) -> i32 {
    unsafe {
        let p = pools();
        (!table.is_null()
            && (*table).overflow == *p.overflow
            && vg == *p.mappings
            && sw == *p.writes
            && (*p.runs).load(Acquire) == *p.runs_noted
            && nvn_sparse_shadow_gen() == *p.shadows
            && nvn_dirty_sparse_log_now() == *p.dirty_log)
            .into()
    }
}

unsafe extern "C" fn retained(id: i32) -> i32 {
    unsafe {
        live(id)
            .is_some_and(|r| {
                (*r).retired != 0 && !(*r).view.is_null() && (*r).submission == *pools().submission
            })
            .into()
    }
}

unsafe extern "C" fn contents(t: *const Table) -> Id {
    unsafe { send!((*t).buffer,c"contents";Id) }
}

unsafe extern "C" fn allocate(context: Id, bytes: usize, slot: i32, old: *const Table) -> Id {
    unsafe {
        let p = pools();
        let owner = &mut *context.cast::<Allocation>();
        owner.buffer = if old.is_null() {
            Owned::hold((p.take)(bytes))
        } else {
            let k = LOG_BASE + slot;
            let result = Owned::hold((p.patch)(k, (*old).buffer, owner.metadata));
            owner.position = (p.position)(k);
            result
        };
        send!(owner.buffer.0,c"contents";Id)
    }
}

unsafe extern "C" fn sink(b: &Bind, seen: *mut u64) -> u64 {
    unsafe {
        if b.rw != 0 && b.tt != BUFFER {
            *seen = (pools().seen)()
        }
        let t = if b.atom != 0 {
            (pools().atomic_sink)(b.tt.into(), b.class.into(), (b.atom == 2).into())
        } else {
            (pools().dummy)(b.tt.into(), b.class.into())
        };
        send!(t,c"gpuResourceID";ResourceId).0
    }
}

unsafe extern "C" fn walking(active: i32, writable: i32) {
    unsafe {
        *pools().walking = active;
        *pools().writable = writable;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_bytes() -> usize {
    let mut used = 0usize;
    unsafe {
        for k in 0..16 {
            let buffer = (*pools().tables.add(k)).buffer;
            if !buffer.is_null() {
                used = used.wrapping_add(send!(buffer,c"length";usize))
            }
        }
    }
    used
}

#[inline]
unsafe fn bump(counter: *mut u64) {
    unsafe { *counter = (*counter).wrapping_add(1) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_gpu(b: &Bind, base: i32, out: *mut Id) -> u64 {
    const HIT: i32 = 0;
    const KEPT: i32 = 1;
    const PATCH: i32 = 2;
    const BUILD: i32 = 3;
    const RESIDENT: i32 = 4;
    const FAILED: i32 = 5;
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let p = pools();
        if b.writes() {
            (p.note)()
        }
        let q = (pools().query)(b, base);
        let meta = i32::from(b.tt == BUFFER);
        let cap = (*p.capacity).load(SeqCst);
        let n = feo_pool_len(
            (*pools().count).wrapping_sub(base),
            if cap > base {
                cap.wrapping_sub(base)
            } else {
                0
            },
        );
        let mut owner = Allocation {
            buffer: Owned(null_mut()),
            position: 0,
            metadata: meta,
        };
        let ops = Operations {
            covered,
            retained,
            contents,
            allocate,
            sink,
            walk: walking,
            element: p.element,
            log: p.log,
            begin: p.begin,
            add: p.add,
            mark: p.mark,
            keep: p.keep,
        };
        let w = Walk {
            ops: &ops,
            owner: ptr::from_mut(&mut owner).cast(),
            sub: *pools().submission,
            trans_gen: *p.trans,
            dirty: nvn_dirty_now(),
            vgen: nvn_sparse_gen(),
            sparse_writes: nvn_dirty_sparse_writes(),
            capacity: cap,
            n,
            metadata: meta,
            log_base: LOG_BASE,
        };
        let result = feo_image_gpu(&q, &w, p.tables, p.next);
        let table = p.tables.add(result.slot as usize);
        if result.sparse > 0 {
            bump(p.skipped)
        }
        if result.sparse < 0 {
            bump(p.fallback)
        }
        if result.action >= RESIDENT {
            if (*p.warning).fetch_add(1, Relaxed) == 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] no memory for an image pool table of %d IDs at base %d: keeping a resident table or the write sink".as_ptr(),n,base);
            }
            if result.action == FAILED {
                return (p.replace)(0, 1, b.tt.into(), b.class.into(), b.atom.into(), out);
            }
        } else if result.action != HIT || result.sparse > 0 {
            (*table).overflow = *p.overflow;
        }
        if result.action == KEPT {
            bump(p.kept)
        }
        if matches!(result.action, PATCH | BUILD) {
            let k = LOG_BASE + result.slot;
            (p.give)(
                (*table).buffer,
                if result.action == BUILD { -1 } else { k },
                owner.position,
            );
            if result.action == BUILD {
                (p.build)(k, n, meta);
                bump(p.builds);
                if LOGGED.fetch_add(1, Relaxed) < 8 {
                    let mode = if b.atom != 0 {
                        c"atomic"
                    } else if b.rw != 0 {
                        c"rw"
                    } else {
                        c"ro"
                    };
                    dm_log(c"[dm] [nvn-mtl] image pool (Metal type %d, class %d, %s): %d IDs, %d candidates, %d viewed for the shader".as_ptr(),
                        i32::from(b.tt),i32::from(b.class),mode.as_ptr(),n,result.candidates,result.real);
                }
            } else {
                bump(p.patches)
            }
            // Only publish after a completed build or patch. Keep ARC's
            // strong slot assignment semantics even on same-buffer patches.
            objc_storeStrong(&raw mut (*table).buffer, owner.buffer.0);
            (*table).gpu = send!(owner.buffer.0,c"gpuAddress";u64);
            bump(p.generation);
        }
        *out = (*table).buffer;
        (*table).gpu
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_writable(pf: Pixel, target: i32) -> i32 {
    // BGRA8 cannot be written through a Metal texture buffer. The packed
    // 16-bit render-target formats lack storage writes on ordinary images.
    if target == TARGET_BUFFER {
        return (pf != 80).into();
    }
    (unsafe { mtl_pf_bytes(pf) } != 0 && !matches!(pf, 40..=43)).into()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_feedback(id: i32, b: &Bind, t: Id) -> i32 {
    // Reinterpretations keep the original image binding. A feedback
    // substitution must describe the exact same one-level 2D view.
    unsafe {
        let Some(r) = row(id) else { return 0 };
        (b.tt == 2
            && texture_type(t) == 2
            && send!(t,c"mipmapLevelCount";usize) == 1
            && (b.class == FLOAT || !b.class_view(2, pixel((*r).view))))
        .into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_depth(texture: Id, target: Id, snapshot: Id) -> i32 {
    unsafe {
        let base = root(texture);
        if base == target {
            return 1;
        }
        if base == snapshot {
            return 0;
        }
        let heap = send!(base,c"heap";Id);
        (!heap.is_null() && heap == send!(target,c"heap";Id) && send!(heap,c"type";usize) == 1)
            .into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_image_dummy(
    device: Id,
    cache: *mut Id,
    tt: i32,
    class: i32,
    wide: i32,
    register: unsafe extern "C" fn(Id, i32),
) -> Id {
    const PRIVATE: usize = 2;
    const PRIVATE_RESOURCE: usize = PRIVATE << 4;
    const USAGE: usize = 1 | WRITE | ATOMIC;
    unsafe {
        let (slot, pf) = if wide != 0 && (views().dev64)() != 0 {
            (2, RG32U)
        } else if class == 2 {
            (1, R32I)
        } else {
            (0, R32U)
        };
        let entry = cache.add(slot);
        if !(*entry).is_null() {
            return *entry;
        }
        let descriptor = objc_getClass(c"MTLTextureDescriptor".as_ptr());
        let texture = if tt == BUFFER as i32 {
            let d = send!(descriptor,c"textureBufferDescriptorWithPixelFormat:width:resourceOptions:usage:",
                Pixel=>pf,usize=>16,usize=>PRIVATE_RESOURCE,usize=>USAGE;Id);
            let buffer = Owned(
                send!(device,c"newBufferWithLength:options:",usize=>256,usize=>PRIVATE_RESOURCE;Id),
            );
            register(buffer.0, line!() as i32);
            Owned(
                send!(buffer.0,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>d,usize=>0,usize=>256;Id),
            )
        } else {
            let d = Owned(send!(descriptor,c"new";Id));
            send!(d.0,c"setTextureType:",usize=>tt as usize;());
            send!(d.0,c"setPixelFormat:",Pixel=>pf;());
            send!(d.0,c"setWidth:",usize=>1;());
            send!(d.0,c"setHeight:",usize=>1;());
            send!(d.0,c"setDepth:",usize=>1;());
            send!(d.0,c"setStorageMode:",usize=>PRIVATE;());
            send!(d.0,c"setUsage:",usize=>USAGE;());
            Owned(send!(device,c"newTextureWithDescriptor:",Id=>d.0;Id))
        };
        objc_storeStrong(entry, texture.0);
        register(texture.0, line!() as i32);
        texture.0
    }
}
