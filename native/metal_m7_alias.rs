// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay of texture aliases, GPU copies and multisample resolves.
//!
//! Storage indices live in metal_late_alias. The submit thread owns the
//! queues and encoders below. A texture ID is only resolved under the
//! registry lock. Take descriptor snapshots there, and do all GPU work
//! after unlocking. In particular a blit can synchronously end a render
//! pass, publish new writers and reclaim entries from the writer map.

use crate::{
    formats::nvn_fmt_to_mtl,
    layout::TexDesc,
    metal_helpers::{Map, nvn_hm_get},
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send},
};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null, null_mut},
    slice,
    sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed},
};

type Opaque<const N: usize> = MaybeUninit<[u8; N]>;
type Memory = *const u8;
type Tex = *const Texture;
const VOLUME: i32 = 2;
const RESOLVE: i32 = 0x4000_0000;
const ENGINE: i32 = 2;
const LINEAR: i32 = 1;
const MIRROR: i32 = 4 | 8;
const RENDER: usize = 4;
const PF_VIEW: usize = 16;
const DEPTH: usize = 252;
const DEPTH_STENCIL: usize = 260;
const WHOLE: usize = 1 << 30;

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: Opaque<4>,
    desc: TexDesc,
    layout: Opaque<44>,
    mem: Memory,
    pool: Memory,
    storage: Opaque<16>,
    serial: u64,
}

impl Texture {
    fn same(&self, other: &Self) -> bool {
        self.serial == other.serial && self.mem == other.mem
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    levels: u8,
    format: u16,
    layer: u16,
    extra: Opaque<8>,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}
impl Region {
    fn count(self) -> i32 {
        if self.depth == 0 { 1 } else { self.depth }
    }
    fn whole([w, h]: [usize; 2]) -> Self {
        Self {
            width: w as i32,
            height: h as i32,
            depth: 1,
            ..Self::default()
        }
    }
}

#[repr(C)]
struct CopyCommand {
    src: Tex,
    dst: Tex,
    sv: MaybeUninit<View>,
    dv: MaybeUninit<View>,
    has_sv: u8,
    has_dv: u8,
    sr: Region,
    dr: Region,
    flags: i32,
}

#[repr(C)]
struct PairPending {
    written: Texture,
    other: Texture,
    levels: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Pending {
    texture: Texture,
    barrier: u64,
    rt: u8,
    cleared: u8,
    zero: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Writer {
    mem: Memory,
    pool: Memory,
    texture: Texture,
    root: Id,
    bpp: i32,
    generation: u64,
    barrier: u64,
    submission: u64,
    cleared: u8,
    zero: u8,
    dirty: u8,
    synced: u8,
}

#[repr(C)]
struct Registration {
    ok: i32,
    packaged: i32,
    view: Id,
    metadata: Opaque<72>,
    texture: Texture,
    desc: MaybeUninit<View>,
    has_view: i32,
    alternates: Opaque<268>,
    retired: i32,
    gone: i32,
    frame: Opaque<88>,
}

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    texture_type: u8,
    pixel: u8,
    reg: u16,
    aid: u16,
    offset: u16,
    count: u16,
    extra: Opaque<4>,
    atomic: u8,
    tail: Opaque<11>,
}

#[repr(C)]
struct Buffer {
    stage: i32,
    index: i32,
    address: u64,
    bytes: u64,
}

#[repr(C)]
struct Stage {
    bindings: *const Binding,
    indices: *const u8,
    buffers: *const Buffer,
    textures: *const u64,
    count: i32,
    stage: i32,
}

#[repr(C)]
struct Targets {
    n: i32,
    colors: [Tex; 8],
    views: [MaybeUninit<View>; 8],
    active: [u8; 8],
    depth: Tex,
    dview: MaybeUninit<View>,
    dactive: u8,
}
#[repr(C)]
struct Group {
    rt: Targets,
    snapshots: Opaque<1152>,
    colors: [u8; 8],
    clears: Opaque<320>,
    depth: u8,
    stencil: u8,
    values: Opaque<30>,
}

// MTLOrigin and MTLSize are three native-width integers, passed by value.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Triple(usize, usize, usize);
#[repr(C)]
#[derive(Default)]
struct Geometry {
    from: Triple,
    to: Triple,
    from_size: Triple,
    to_size: Triple,
    row: usize,
    image: usize,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, mem) == 88);
    assert!(size_of::<Region>() == 24 && size_of::<View>() == 16);
    assert!(size_of::<CopyCommand>() == 104 && offset_of!(CopyCommand, sr) == 52);
    assert!(size_of::<PairPending>() == 264 && size_of::<Pending>() == 144);
    assert!(size_of::<Writer>() == 192 && offset_of!(Writer, synced) == 187);
    assert!(size_of::<Registration>() == 600 && offset_of!(Registration, retired) == 504);
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, atomic) == 16);
    assert!(size_of::<Buffer>() == 24 && size_of::<Stage>() == 40);
    assert!(size_of::<Targets>() == 240 && size_of::<Group>() == 1752);
    assert!(offset_of!(Group, colors) == 1392 && offset_of!(Group, depth) == 1720);
    assert!(size_of::<Geometry>() == 112 && offset_of!(Geometry, row) == 96);
};

type CopyTexture =
    unsafe extern "C-unwind" fn(Id, Id, usize, usize, Triple, Triple, Id, usize, usize, Triple);
type ReadTexture =
    unsafe extern "C-unwind" fn(Id, Id, usize, usize, Triple, Triple, Id, usize, usize, usize);
type WriteTexture =
    unsafe extern "C-unwind" fn(Id, Id, usize, usize, usize, Triple, Id, usize, usize, Triple);
type Draw =
    unsafe extern "C-unwind" fn(Id, Id, u32, u32, u32, u32, &Region, &Region, i32, i32) -> i32;

#[repr(C)]
struct Readers {
    bound_tex: unsafe extern "C-unwind" fn(i32, i32) -> u64,
    bound_img: unsafe extern "C-unwind" fn(i32, i32) -> u64,
    bound_handle: unsafe extern "C-unwind" fn(u64) -> u64,
    bound_id: unsafe extern "C-unwind" fn(u64) -> i32,
    uniform_bind: unsafe extern "C-unwind" fn(i32, &Binding) -> u32,
    uniform: unsafe extern "C-unwind" fn(i32, i32, i32) -> u32,
    uniform_id: unsafe extern "C-unwind" fn(u32) -> i32,
    push: unsafe extern "C-unwind" fn(i32, i32) -> u32,
    c2: unsafe extern "C-unwind" fn(i32, u32) -> u64,
    read_uniform: unsafe extern "C-unwind" fn(i32, i32, i32, usize, *mut c_void) -> i32,
}

// Immutable table of renderer addresses. Each pointer points at its original
// slot, so a teardown or an allocation replacing a table is visible here too.
#[repr(C)]
struct Api {
    device: *const Id,
    cb: *const Id,
    encoder: *const Id,
    errors: *const AtomicI32,
    staging: *mut Id,
    plane: *mut Id,
    msaa: *mut Id,
    msaa_count: *mut i32,
    alias_count: *mut u64,
    tail_count: *mut u64,
    copies: *mut u64,
    fills: *mut u64,
    uploads: *mut u64,
    pairs: *mut PairPending,
    pair_count: *mut i32,
    pending: *mut Pending,
    count: *mut i32,
    synced: *const AtomicU64,
    zeros: *const AtomicU64,
    reasons: *const AtomicU64,
    splits: *mut u64,
    draws: *const u64,
    start_draws: *const u64,
    start_barrier: *const u64,
    barrier: *const u64,
    submission: *const u64,
    writers: *const Map,
    hot: *const *const u64,
    words: *const u32,
    dirty: *const *mut Memory,
    dirty_count: *mut u32,
    lock: *mut u32,
    registry: *const *const Registration,
    registered: *const i32,
    base: *const i32,
    targets: *const Targets,
    has_targets: *const i32,
    groups: *mut Group,
    group_count: *const i32,
    enabled: unsafe extern "C-unwind" fn() -> i32,
    active: unsafe extern "C-unwind" fn() -> i32,
    find: unsafe extern "C-unwind" fn(Tex, *mut Texture) -> i32,
    made: unsafe extern "C-unwind" fn(Tex) -> Id,
    packaged: unsafe extern "C-unwind" fn(Tex) -> Id,
    bc_bytes: unsafe extern "C-unwind" fn(usize) -> i32,
    is_depth: unsafe extern "C-unwind" fn(usize) -> i32,
    replay: unsafe extern "C-unwind" fn(Tex) -> Id,
    submit_thread: unsafe extern "C-unwind" fn() -> i32,
    note: unsafe extern "C-unwind" fn(Id),
    up_begin: unsafe extern "C-unwind" fn(),
    up_alloc: unsafe extern "C-unwind" fn(usize, &mut usize) -> Id,
    up_read: unsafe extern "C-unwind" fn(Id, usize, usize, Triple, Triple, Id, usize, usize, usize),
    up_write:
        unsafe extern "C-unwind" fn(Id, usize, usize, usize, Triple, Id, usize, usize, Triple),
    up_barrier: unsafe extern "C-unwind" fn(Id),
    up_flush: unsafe extern "C-unwind" fn(),
    defer: unsafe extern "C-unwind" fn(Id),
    unref: unsafe extern "C-unwind" fn(Id),
    resident: unsafe extern "C-unwind" fn(Id),
    blit: unsafe extern "C-unwind" fn() -> Id,
    read: ReadTexture,
    write: WriteTexture,
    store: unsafe extern "C-unwind" fn(Tex, Id, u32, u32, u32, &Region),
    sparse: unsafe extern "C-unwind" fn(Tex),
    wrote: unsafe extern "C-unwind" fn(Id),
    block: unsafe extern "C-unwind" fn(usize) -> i32,
    trace: unsafe extern "C" fn(*const c_char, ...),
    drain: unsafe extern "C-unwind" fn(),
    end: unsafe extern "C-unwind" fn(),
    zero: unsafe extern "C-unwind" fn(usize) -> Id,
    valid: unsafe extern "C-unwind" fn(Id) -> i32,
    validate: unsafe extern "C-unwind" fn(Id),
    scan: unsafe extern "C-unwind" fn(),
    seen: unsafe extern "C-unwind" fn(i32) -> i32,
    class: unsafe extern "C-unwind" fn(usize) -> i32,
    readers: Readers,
    defer_clears: unsafe extern "C-unwind" fn(),
    hazard: unsafe extern "C-unwind" fn(Tex, u32),
    all: unsafe extern "C-unwind" fn(Tex) -> Id,
    level_ok: unsafe extern "C-unwind" fn(Id, usize, *const c_char) -> i32,
    compact: unsafe extern "C-unwind" fn(),
    land: unsafe extern "C-unwind" fn(Tex),
    clear: unsafe extern "C-unwind" fn(Id),
    prepare: unsafe extern "C-unwind" fn(Id, i32),
    owner: unsafe extern "C-unwind" fn(Id, *mut u64) -> Id,
    upgrade: unsafe extern "C-unwind" fn(Tex, Id, usize, usize) -> Id,
    int_or_depth: unsafe extern "C-unwind" fn(usize) -> i32,
    draw: Draw,
    close_blit: unsafe extern "C-unwind" fn(),
    begin_render: unsafe extern "C-unwind" fn(Id) -> Id,
    end_render: unsafe extern "C-unwind" fn(Id),
    copy: CopyTexture,
    read_plane: unsafe extern "C-unwind" fn(
        Id,
        Id,
        usize,
        usize,
        Triple,
        Triple,
        Id,
        usize,
        usize,
        usize,
        usize,
    ),
    write_plane: unsafe extern "C-unwind" fn(
        Id,
        Id,
        usize,
        usize,
        usize,
        Triple,
        Id,
        usize,
        usize,
        Triple,
        usize,
    ),
    invalidate: unsafe extern "C-unwind" fn(u64),
}
const _: () = {
    assert!(size_of::<Api>() == 103 * size_of::<Id>());
    assert!(offset_of!(Api, readers) == 74 * size_of::<Id>());
};
unsafe extern "C" {
    #[link_name = "feo_m7_alias_api"]
    static API: Api;
    fn dm_log(fmt: *const c_char, ...);
    fn objc_retain(t: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, t: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn feo_bcp_kind(t: Tex) -> i32;
    fn ua_bit_test(mem: Memory) -> i32;
    fn ua_kind_desc(desc: &TexDesc) -> i32;
    fn ua_compat_desc(a: &TexDesc, ba: i32, b: &TexDesc, bb: i32) -> i32;
    fn feo_ua_candidates(
        w: &Writer,
        ids: *mut i32,
        active: i32,
        mask: u8,
        barrier: u64,
        submission: u64,
    ) -> i32;
    fn mtl_pf_bytes(pf: usize) -> usize;
    fn tex_need_pfv(base: usize, view: usize) -> i32;
    fn tex_storage_overlap(a: *const c_void, b: *const c_void) -> i32;
    fn rt_sub(rt: *const c_void, index: i32, serial: *mut u64, level: *mut i32, slice: *mut i32);
    fn rt_view_layers(t: Tex, v: *const View, active: i32, level: i32, start: i32) -> u32;
}

#[repr(C)]
struct AliasKey([u64; 7]);
#[repr(C)]
#[derive(Default)]
struct Mip {
    width: usize,
    height: usize,
    bytes: usize,
    x: usize,
    y: usize,
    compressed: i32,
}
const _: () = {
    assert!(size_of::<AliasKey>() == 56 && size_of::<Mip>() == 48);
};
unsafe extern "C" {
    fn tex_alias_key(t: *const c_void) -> AliasKey;
    fn own_alias_peek(key: *const c_void) -> Id;
    fn feo_bcp_geom(from: Mip, to: Mip, nx: usize, ny: usize, g: &mut Geometry) -> i32;
    fn feo_ua_source(t: &Texture, clear_only: i32, out: *mut Writer) -> i32;
    fn feo_ua_record(
        t: &Texture,
        root: Id,
        bpp: i32,
        barrier: u64,
        submission: u64,
        clear: i32,
        zero: i32,
    ) -> u64;
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
    fn objc_setAssociatedObject(object: Id, key: *const c_void, value: Id, policy: usize);
}

impl Mip {
    unsafe fn new(obj: Id, level: u32, [x, y]: [usize; 2]) -> Self {
        unsafe {
            let pf = format(obj);
            if level as usize >= levels(obj) || level >= 64 || (API.is_depth)(pf) != 0 {
                return Self::default();
            }
            let compressed = (API.block)(pf);
            let bytes = if compressed != 0 {
                (API.bc_bytes)(pf) as usize
            } else {
                mtl_pf_bytes(pf)
            };
            let [width, height] = size(obj, level);
            Self {
                width,
                height,
                bytes,
                x,
                y,
                compressed,
            }
        }
    }
}

// Getter selectors are immutable after interning. Keep one pointer at each
// hot call site rather than looking up the same string for every mip, slice
// and registered texture. Concurrent initial lookups return the same SEL.
macro_rules! property {
    ($object:expr, $name:literal; $result:ty) => {{
        use core::sync::atomic::{
            AtomicPtr,
            Ordering::{Acquire, Release},
        };
        static SELECTOR: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
        let mut key = SELECTOR.load(Acquire);
        if key.is_null() {
            key = sel_registerName($name.as_ptr());
            SELECTOR.store(key, Release);
        }
        let get: unsafe extern "C" fn(Id, Id) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        get($object, key)
    }};
}

// Use the serial’s texture first, then a shared alias or a package. This
// lookup must never manufacture a new texture on the plain side.
unsafe fn existing(t: &Texture) -> Owned {
    unsafe {
        let mut obj = (API.made)(t);
        if obj.is_null() && !t.pool.is_null() {
            let key = tex_alias_key(ptr::from_ref(t).cast());
            obj = own_alias_peek(ptr::from_ref(&key).cast());
            if obj.is_null() {
                obj = (API.packaged)(t)
            }
        }
        root(obj)
    }
}

// Retain only an opaque identity token for a BC peer. Following or retaining
// the peer itself would create a cycle between paired Metal textures.
static PEER: u8 = 0;
static STAMP: u8 = 0;
const RETAIN_NONATOMIC: usize = 1;
unsafe fn paired(a: Id, b: Id) -> bool {
    unsafe {
        let value = objc_getAssociatedObject(a, (&raw const PEER).cast());
        !value.is_null() && property!(value,c"pointerValue";Id) == b
    }
}
unsafe fn mark(a: Id, b: Id) {
    unsafe {
        let value = objc_getClass(c"NSValue".as_ptr());
        for (owner, target) in [(a, b), (b, a)] {
            let token = send!(value,c"valueWithPointer:",Id=>target;Id);
            objc_setAssociatedObject(owner, (&raw const PEER).cast(), token, RETAIN_NONATOMIC);
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    mem: Memory,
    generation: u64,
}

impl Stamp {
    // The bytes belong to the destination texture, not the writer map.
    // A write to an unstamped texture deliberately avoids allocation.
    unsafe fn get(obj: Id) -> Option<Self> {
        unsafe {
            let data = objc_getAssociatedObject(obj, (&raw const STAMP).cast());
            if data.is_null() {
                None
            } else {
                Some(property!(data,c"bytes";*const Self).read_unaligned())
            }
        }
    }
    unsafe fn put(self, obj: Id, create: bool, replace: bool) {
        unsafe {
            let key = (&raw const STAMP).cast();
            let current = if replace {
                null_mut()
            } else {
                objc_getAssociatedObject(obj, key)
            };
            if !current.is_null() {
                property!(current,c"mutableBytes";*mut Self).write_unaligned(self);
            } else if create {
                let cls = objc_getClass(c"NSMutableData".as_ptr());
                let data = send!(cls,c"dataWithBytes:length:",*const Self=>&self,usize=>size_of::<Self>();Id);
                objc_setAssociatedObject(obj, key, data, RETAIN_NONATOMIC);
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_upgrade(old: Id, new: Id) {
    if old.is_null() || new.is_null() || old == new {
        return;
    }
    unsafe {
        if let Some(stamp) = Stamp::get(old) {
            stamp.put(new, true, true)
        }
        if (API.submit_thread)() == 0 {
            return;
        }
        let map = &*API.writers;
        for i in 0..map.cap as usize {
            let slot = (*map.vals.add(i)).cast::<Writer>();
            if !slot.is_null() && (*slot).root == old {
                (*slot).root = new
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_read(t: Tex, mt: Id, reason: i32) {
    unsafe {
        let Some(t) = t.as_ref() else { return };
        if (API.enabled)() == 0 || t.mem.is_null() {
            return;
        }
        (API.drain)();
        let mut w = MaybeUninit::uninit();
        if (*API.writers).n != 0 && feo_ua_source(t, i32::from(reason == 1), w.as_mut_ptr()) != 0 {
            let obj = if mt.is_null() { (API.replay)(t) } else { mt };
            sync_texture(t, obj, w.as_ptr(), reason);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_record(
    t: Tex,
    mt: Id,
    clear: i32,
    zero: i32,
    barrier: u64,
) {
    unsafe {
        if barrier != u64::MAX {
            (API.note)(mt)
        }
        let Some(t) = t.as_ref() else { return };
        if (API.enabled)() == 0 || t.mem.is_null() || mt.is_null() || (API.submit_thread)() == 0 {
            return;
        }
        (API.drain)();
        let bpp = ua_kind_desc(&t.desc);
        if bpp == 0 {
            return;
        }
        let obj = root(mt);
        let generation = feo_ua_record(t, obj.0, bpp, barrier, *API.submission, clear, zero);
        Stamp {
            mem: t.mem,
            generation,
        }
        .put(obj.0, false, false);
    }
}

macro_rules! red {
    ($key:literal, $fmt:literal $(,$arg:expr)* $(,)?) => {
        if (*API.errors.add($key)).fetch_add(1,Relaxed)==0 {
            dm_log($fmt.as_ptr() $(,$arg)*);
        }
    };
}

unsafe fn first(counter: *mut u64) -> bool {
    unsafe {
        let prev = *counter;
        *counter = prev.wrapping_add(1);
        prev == 0
    }
}

// Callbacks returning ObjC objects use +0. Retain them across renderer calls
// which can rotate a texture or close a pass. new* results are already +1.
fn hold(obj: Id) -> Owned {
    if obj.is_null() {
        Owned(obj)
    } else {
        unsafe { Owned(objc_retain(obj)) }
    }
}
fn root(mut obj: Id) -> Owned {
    if obj.is_null() {
        return Owned(obj);
    }
    unsafe {
        loop {
            let parent = property!(obj,c"parentTexture";Id);
            if parent.is_null() {
                return hold(obj);
            }
            obj = parent;
        }
    }
}
fn format(obj: Id) -> usize {
    unsafe { property!(obj,c"pixelFormat";usize) }
}
fn samples(obj: Id) -> usize {
    unsafe { property!(obj,c"sampleCount";usize) }
}
fn usage(obj: Id) -> usize {
    unsafe { property!(obj,c"usage";usize) }
}
fn levels(obj: Id) -> usize {
    unsafe { property!(obj,c"mipmapLevelCount";usize) }
}
fn layers(obj: Id) -> usize {
    unsafe { property!(obj,c"arrayLength";usize) }
}
fn size(obj: Id, level: u32) -> [usize; 2] {
    unsafe {
        [
            property!(obj,c"width";usize),
            property!(obj,c"height";usize),
        ]
        .map(|v| v.wrapping_shr(level).max(1))
    }
}

unsafe fn buffer(bytes: usize, depth: bool) -> Id {
    unsafe {
        let slot = if depth { API.plane } else { API.staging };
        if !(*slot).is_null() && property!(*slot,c"length";usize) >= bytes {
            return *slot;
        }
        if !(*slot).is_null() {
            (API.defer)(*slot);
        }
        let b = Owned(send!(*API.device,c"newBufferWithLength:options:",usize=>bytes,usize=>32;Id));
        objc_storeStrong(slot, b.0);
        if !b.0.is_null() {
            (API.resident)(b.0)
        } else if depth {
            red!(
                132,
                c"[dm] [nvn-mtl] [RED] depth plane copy: cannot create a %#lx-byte staging buffer",
                bytes
            );
        } else {
            red!(
                156,
                c"[dm] [nvn-mtl] [RED] compressed alias copy: no %#lx-byte staging buffer",
                bytes
            );
        }
        b.0
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Subresource {
    level: u32,
    slice: u32,
}
impl Subresource {
    fn new(view: Option<&View>) -> Self {
        let Some(v) = view else {
            return Self::default();
        };
        Self {
            level: if v.flags & 1 != 0 {
                u32::from(v.level)
            } else {
                0
            },
            slice: if v.flags & 2 != 0 {
                u32::from(v.layer)
            } else {
                0
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Blocks {
    src: [usize; 2],
    dst: [usize; 2],
    extent: [usize; 2],
    count: u32,
}
impl Blocks {
    const FULL: Self = Self {
        src: [0; 2],
        dst: [0; 2],
        extent: [WHOLE; 2],
        count: 1,
    };

    // A texel of a plain side is a whole BC block. In the reverse
    // direction round both edges outwards, even for an unaligned origin.
    fn written(r: Option<Region>, to_bc: bool, first: u32, layers: usize) -> Option<Self> {
        let available = layers.checked_sub(first as usize)?;
        if available == 0 {
            return None;
        }
        let Some(r) = r else {
            return Some(Self {
                count: available as u32,
                ..Self::FULL
            });
        };
        if r.x < 0 || r.y < 0 || r.width <= 0 || r.height <= 0 || r.depth < 0 {
            return None;
        }
        let unit = if to_bc { 1 } else { 4 };
        let pos = [r.x as usize / unit, r.y as usize / unit];
        let extent = [
            (r.x as usize + r.width as usize).div_ceil(unit) - pos[0],
            (r.y as usize + r.height as usize).div_ceil(unit) - pos[1],
        ];
        Some(Self {
            src: pos,
            dst: pos,
            extent,
            count: available.min(r.count() as usize) as u32,
        })
    }

    fn geometry(self, src: Id, sl: u32, dst: Id, dl: u32) -> Option<Geometry> {
        let mut g = Geometry::default();
        let ok = unsafe {
            feo_bcp_geom(
                Mip::new(src, sl, self.src),
                Mip::new(dst, dl, self.dst),
                self.extent[0],
                self.extent[1],
                &mut g,
            )
        };
        (ok != 0).then_some(g)
    }
}

impl Geometry {
    // The replay encoder records only the no-options variants. Acquire a
    // fresh encoder for each leg: blit() itself may reach a submission cut.
    unsafe fn transfer(&self, src: Id, sl: Subresource, dst: Id, dl: Subresource) -> bool {
        if self.image == 0 {
            return true;
        }
        unsafe {
            let stage = buffer(self.image, false);
            if stage.is_null() {
                return false;
            }
            (API.read)(
                (API.blit)(),
                src,
                sl.slice as usize,
                sl.level as usize,
                self.from,
                self.from_size,
                stage,
                0,
                self.row,
                self.image,
            );
            (API.write)(
                (API.blit)(),
                stage,
                0,
                self.row,
                self.image,
                self.to_size,
                dst,
                dl.slice as usize,
                dl.level as usize,
                self.to,
            );
        }
        true
    }

    unsafe fn upload(&self, src: Id, dst: Id, level: usize, slice: usize) {
        unsafe {
            (API.up_begin)();
            let mut offset = 0;
            let temp = hold((API.up_alloc)(self.image, &mut offset));
            (API.up_begin)();
            (API.up_read)(
                src,
                slice,
                level,
                self.from,
                self.from_size,
                temp.0,
                offset,
                self.row,
                self.image,
            );
            (API.up_write)(
                temp.0,
                offset,
                self.row,
                self.image,
                self.to_size,
                dst,
                slice,
                level,
                self.to,
            );
            (API.up_barrier)(dst);
        }
    }

    unsafe fn store(&self, t: Tex, m: Id, at: Subresource, count: u32) {
        let region = Region {
            x: self.to.0 as i32,
            y: self.to.1 as i32,
            z: 0,
            width: self.to_size.0 as i32,
            height: self.to_size.1 as i32,
            depth: count as i32,
        };
        unsafe { (API.store)(t, m, at.level, at.slice, count, &region) };
    }
}

unsafe fn pair(t: Tex) -> Option<Texture> {
    unsafe {
        let mut out = MaybeUninit::uninit();
        if (API.find)(t, out.as_mut_ptr()) != 0 {
            Some(out.assume_init())
        } else {
            None
        }
    }
}

unsafe fn all_levels(src: Id, dst: Id, upload: bool) -> bool {
    let count = layers(src).min(layers(dst));
    for l in 0..levels(src).min(levels(dst)) {
        if count == 0 && !upload {
            continue;
        }
        let Some(g) = Blocks::FULL.geometry(src, l as u32, dst, l as u32) else {
            return false;
        };
        if upload {
            if g.image == 0 {
                return false;
            }
            if count != 0 {
                unsafe { (API.note)(dst) }
            }
        }
        for s in 0..count {
            if upload {
                unsafe { g.upload(src, dst, l, s) }
            } else {
                let at = Subresource {
                    level: l as u32,
                    slice: s as u32,
                };
                if !unsafe { g.transfer(src, at, dst, at) } {
                    return false;
                }
            }
        }
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_before(t: Tex, mt: Id, out: *mut Texture) -> i32 {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    unsafe {
        if mt.is_null() || (API.find)(t, out) == 0 {
            return 0;
        }
        let o = &*out;
        let m = root(mt);
        let other = existing(o);
        if !other.0.is_null()
            && other.0 != m.0
            && !paired(m.0, other.0)
            && all_levels(other.0, m.0, false)
        {
            mark(m.0, other.0);
            if first(API.fills) {
                dm_log(c"[dm] [nvn-mtl] compressed alias: ser=%llu (%ux%u format %#x) filled from ser=%llu (%ux%u format %#x) before its first write".as_ptr(),
                    t.serial,t.desc.width,t.desc.height,t.desc.format,o.serial,o.desc.width,o.desc.height,o.desc.format);
            }
            (API.trace)(
                c"t compressed alias fill: ser=%llu from ser=%llu".as_ptr(),
                t.serial,
                o.serial,
            );
        }
        // Even an unsuccessful fill means this texture has a partner.
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_after(
    t: Tex,
    other: Tex,
    level: u32,
    first_slice: u32,
    r: *const Region,
) {
    unsafe {
        let Some(t) = t.as_ref() else { return };
        let Some(o) = other.as_ref().copied().or_else(|| pair(t)) else {
            return;
        };
        let m = existing(t);
        if m.0.is_null() {
            return;
        }
        let to_bc = feo_bcp_kind(&o) < 0;
        let dest = if to_bc {
            root((API.replay)(&o))
        } else {
            existing(&o)
        };
        if dest.0.is_null() || m.0 == dest.0 {
            return;
        }
        let Some(blocks) = Blocks::written(
            r.as_ref().copied(),
            to_bc,
            first_slice,
            layers(m.0).min(layers(dest.0)),
        ) else {
            return;
        };
        let Some(g) = blocks.geometry(m.0, level, dest.0, level) else {
            return;
        };
        if g.image == 0 {
            return;
        }
        for slice in first_slice..first_slice + blocks.count {
            let at = Subresource { level, slice };
            if !g.transfer(m.0, at, dest.0, at) {
                return;
            }
        }
        if r.is_null() && levels(m.0) == 1 && levels(dest.0) == 1 {
            mark(m.0, dest.0)
        }
        g.store(
            &o,
            dest.0,
            Subresource {
                level,
                slice: first_slice,
            },
            blocks.count,
        );
        if first(API.copies) {
            dm_log(c"[dm] [nvn-mtl] compressed alias: a GPU write of ser=%llu (%ux%u format %#x) goes into ser=%llu (%ux%u format %#x), level %u%s".as_ptr(),
                   t.serial,t.desc.width,t.desc.height,t.desc.format,o.serial,o.desc.width,o.desc.height,o.desc.format,level,
                   if r.is_null(){c", whole"} else {c""}.as_ptr());
        }
        (API.trace)(
            c"t compressed alias: ser=%llu → ser=%llu level %u blocks %lu,%lu size %lux%lu"
                .as_ptr(),
            t.serial,
            o.serial,
            level,
            blocks.src[0],
            blocks.src[1],
            blocks.extent[0].min(99999),
            blocks.extent[1].min(99999),
        );
    }
}

// Uploads precede replay of the segment. Do not set the equality stamp: a
// write earlier in the segment may require a fresh in-order fill later.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_upload(t: Tex, mt: Id, follow: i32) -> i32 {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    static FILLS: AtomicU32 = AtomicU32::new(0);
    static FOLLOWS: AtomicU32 = AtomicU32::new(0);
    unsafe {
        if mt.is_null() {
            return 0;
        }
        let Some(o) = pair(t) else { return 0 };
        let other = existing(&o);
        let m = root(mt);
        if other.0.is_null() || other.0 == m.0 || (API.submit_thread)() == 0 {
            return 0;
        }
        let (src, dst, log, fmt) = if follow != 0 {
            (m.0,other.0,&FOLLOWS,c"[dm] [nvn-mtl] compressed alias: the CPU's bytes uploaded into ser=%llu (%ux%u format %#x) go into ser=%llu (%ux%u format %#x) in the upload batch")
        } else {
            (other.0,m.0,&FILLS,c"[dm] [nvn-mtl] compressed alias: ser=%llu (%ux%u format %#x) made after ser=%llu (%ux%u format %#x): filled from it in the upload batch")
        };
        if !all_levels(src, dst, true) {
            return 0;
        }
        if (*API.cb).is_null() {
            (API.up_flush)()
        }
        first(API.uploads);
        if log.fetch_add(1, Relaxed) < 4 {
            dm_log(
                fmt.as_ptr(),
                t.serial,
                t.desc.width,
                t.desc.height,
                t.desc.format,
                o.serial,
                o.desc.width,
                o.desc.height,
                o.desc.format,
            );
        }
        1
    }
}

fn queue_pair(pairs: &mut [PairPending], n: &mut i32, t: &Texture, o: Texture, level: u32) -> bool {
    let bit = 1u32 << level;
    if let Some(p) = pairs[..*n as usize].iter_mut().find(|p| p.written.same(t)) {
        p.levels |= bit;
        return true;
    }
    let Some(next) = pairs.get_mut(*n as usize) else {
        return false;
    };
    *next = PairPending {
        written: *t,
        other: o,
        levels: bit,
    };
    *n += 1;
    true
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_wrote(t: Tex, m: Id, level: u32) {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return;
    };
    unsafe {
        if (API.active)() == 0 || level >= 32 || feo_bcp_kind(t) == 0 {
            return;
        }
        let mut o = MaybeUninit::uninit();
        if feo_m7_alias_before(t, m, o.as_mut_ptr()) == 0 {
            return;
        }
        if !queue_pair(
            slice::from_raw_parts_mut(API.pairs, 16),
            &mut *API.pair_count,
            t,
            o.assume_init(),
            level,
        ) {
            red!(202,c"[dm] [nvn-mtl] [RED] compressed alias: more than %d sides written in one pass; ser=%llu is not copied into its other side",16i32,t.serial);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_flush() {
    unsafe {
        let n = API.pair_count.replace(0);
        for i in 0..n {
            let p = API.pairs.add(i as usize).read();
            let mut mask = p.levels;
            while mask != 0 {
                feo_m7_alias_after(&p.written, &p.other, mask.trailing_zeros(), 0, null());
                mask &= mask - 1;
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_seen(hits: Tex, n: i32) {
    unsafe {
        for hit in slice::from_raw_parts(hits, n as usize) {
            if let Some(o) = pair(hit) {
                for l in 0..hit.desc.levels.max(1) {
                    feo_m7_alias_after(hit, &o, l, 0, null());
                }
            }
        }
    }
}

impl CopyCommand {
    fn plain_extent(&self) -> bool {
        self.sr.width == self.dr.width
            && self.sr.height == self.dr.height
            && self.sr.count() == self.dr.count()
    }
    fn block_copy(&self) -> Option<Blocks> {
        let (s, d) = (self.sr, self.dr);
        if self.flags & !ENGINE != 0
            || !self.plain_extent()
            || s.width <= 0
            || s.height <= 0
            || s.count() <= 0
            || [s.x, s.y, s.z, d.x, d.y, d.z].into_iter().any(|v| v < 0)
        {
            return None;
        }
        Some(Blocks {
            src: [s.x as usize, s.y as usize],
            dst: [d.x as usize, d.y as usize],
            extent: [s.width as usize, s.height as usize],
            count: s.count() as u32,
        })
    }

    // A plain alias may declare more mips than fit its own dimensions.
    // Write a missing tail mip straight to the BC side, including its CPU
    // mirror. A partial blit counts as handled to avoid a second copy.
    unsafe fn alias_copy(&self, s: Id, sl: Subresource, dl: Subresource) -> bool {
        unsafe {
            let dt = &*self.dst;
            if (*self.src).desc.target == VOLUME
                || self.flags & !ENGINE != 0
                || (API.block)(format(s)) != 0
                || samples(s) != 1
            {
                return false;
            }
            let Some(b) = self.block_copy() else {
                return false;
            };
            if (API.active)() == 0 || feo_bcp_kind(dt) <= 0 || dl.level >= dt.desc.levels.max(1) {
                return false;
            }
            let Some(o) = pair(dt) else { return false };
            let have = existing(dt);
            if !have.0.is_null() && (dl.level as usize) < levels(have.0) {
                return false;
            }
            let dest = root((API.replay)(&o));
            let bc = dest.0;
            let from = sl.slice as usize + self.sr.z as usize;
            let to = dl.slice as usize + self.dr.z as usize;
            if bc.is_null()
                || dl.level as usize >= levels(bc)
                || from + b.count as usize > layers(s)
                || to + b.count as usize > layers(bc)
            {
                return false;
            }
            let Some(g) = b.geometry(s, sl.level, bc, dl.level) else {
                return false;
            };
            for z in 0..b.count {
                if !g.transfer(
                    s,
                    Subresource {
                        slice: from as u32 + z,
                        ..sl
                    },
                    bc,
                    Subresource {
                        slice: to as u32 + z,
                        ..dl
                    },
                ) {
                    return z > 0;
                }
            }
            (API.sparse)(&o);
            (API.wrote)(bc);
            if g.image != 0 {
                g.store(
                    &o,
                    bc,
                    Subresource {
                        slice: to as u32,
                        ..dl
                    },
                    b.count,
                )
            }
            if !have.0.is_null() && first(API.tail_count) {
                dm_log(c"[dm] [nvn-mtl] texture copy into level %u of a texture aliasing a compressed one, beyond the %lu levels its size holds: %dx%d texels (serial %llu) go into blocks %d,%d of compressed serial %llu's level %u".as_ptr(),
                    dl.level,levels(have.0),self.sr.width,self.sr.height,dt.serial,self.dr.x,self.dr.y,o.serial,dl.level);
            }
            if first(API.alias_count) {
                dm_log(c"[dm] [nvn-mtl] texture copy into a texture aliasing a compressed one: %dx%d texels of Metal format %lu (serial %llu) go into blocks %d,%d of compressed serial %llu (format %lu, level %u)".as_ptr(),
                    self.sr.width,self.sr.height,format(s),dt.serial,self.dr.x,self.dr.y,o.serial,format(bc),dl.level);
            }
            (API.trace)(
                c"t compressed alias: dst=%llu lv%u → ser=%llu at blocks %d,%d size %dx%dx%d"
                    .as_ptr(),
                dt.serial,
                dl.level,
                o.serial,
                self.dr.x,
                self.dr.y,
                self.sr.width,
                self.sr.height,
                self.sr.count(),
            );
            true
        }
    }
}

// Repeated attachment writes coalesce only if they have the same origin.
// A draw invalidates the clear-only fast path, even after a zero clear.
fn queue_plain(list: &mut [Pending], n: &mut i32, new: Pending) -> bool {
    if let Some(old) = list[..*n as usize]
        .iter_mut()
        .find(|p| p.texture.same(&new.texture) && p.rt == new.rt)
    {
        old.cleared |= new.cleared;
        old.zero &= new.zero;
        old.barrier = new.barrier;
        return true;
    }
    let Some(next) = list.get_mut(*n as usize) else {
        return false;
    };
    *next = Pending {
        zero: new.cleared & new.zero,
        ..new
    };
    *n += 1;
    true
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_pend(
    t: Tex,
    mt: Id,
    rt: i32,
    clear: i32,
    zero: i32,
    barrier: u64,
) {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return;
    };
    if unsafe {
        (API.enabled)() == 0 || mt.is_null() || t.mem.is_null() || ua_kind_desc(&t.desc) == 0
    } {
        return;
    }
    let item = Pending {
        texture: *t,
        barrier,
        rt: u8::from(rt != 0),
        cleared: u8::from(clear != 0),
        zero: u8::from(zero != 0),
    };
    unsafe {
        if !queue_plain(
            slice::from_raw_parts_mut(API.pending, 64),
            &mut *API.count,
            item,
        ) {
            red!(203,c"[dm] [nvn-mtl] [RED] uncompressed alias: more than %d targets written in one pass; ser=%llu is not tracked",64i32,t.serial);
        }
    }
}

impl Pending {
    fn publication(&self, clear_only: bool, start: u64) -> Option<(i32, i32, u64)> {
        if self.rt != 0 && clear_only {
            return (self.cleared != 0).then_some((1, i32::from(self.zero != 0), self.barrier));
        }
        Some((0, 0, if self.rt != 0 { start } else { self.barrier }))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_publish(pass: i32) {
    unsafe {
        let n = API.count.replace(0);
        let clear_only = pass != 0 && *API.draws == *API.start_draws;
        for i in 0..n {
            let p = API.pending.add(i as usize).read();
            if let Some((clear, zero, bar)) = p.publication(clear_only, *API.start_barrier) {
                let object = existing(&p.texture);
                if !object.0.is_null() {
                    feo_m7_alias_record(&p.texture, object.0, clear, zero, bar)
                }
            }
        }
    }
}

// A zero buffer is shared across all layers. Chunk by complete rows to
// preserve the staging buffer's alignment and keep the last blit in range.
unsafe fn fill_zero(obj: Id, at: Subresource, r: Region, bpp: usize) -> bool {
    if bpp == 0 || r.width <= 0 || r.height <= 0 {
        return false;
    }
    unsafe {
        let row = (r.width as usize) * bpp;
        let buffer = hold((API.zero)(row));
        if buffer.0.is_null() {
            return false;
        }
        let height = r.height as usize;
        let step = (property!(buffer.0,c"length";usize) / row).clamp(1, height);
        for z in 0..r.count() {
            for y in (0..height).step_by(step) {
                let n = step.min(height - y);
                let slice = at.slice.wrapping_add(r.z as u32).wrapping_add(z as u32);
                (API.write)(
                    (API.blit)(),
                    buffer.0,
                    0,
                    row,
                    row * n,
                    Triple(r.width as usize, n, 1),
                    obj,
                    slice as usize,
                    at.level as usize,
                    Triple(r.x as usize, (r.y as usize).wrapping_add(y), 0),
                );
            }
        }
    }
    true
}

unsafe fn writer(mem: Memory) -> *mut Writer {
    unsafe { nvn_hm_get(API.writers, ptr::from_ref(&mem).cast()).cast() }
}
impl Writer {
    unsafe fn matches(&self, obj: Id) -> bool {
        obj == self.root
            || unsafe {
                Stamp::get(obj)
                    == Some(Stamp {
                        mem: self.mem,
                        generation: self.generation,
                    })
            }
    }
    unsafe fn accepts(&self, t: &Texture) -> bool {
        unsafe { ua_compat_desc(&self.texture.desc, self.bpp, &t.desc, ua_kind_desc(&t.desc)) != 0 }
    }
    unsafe fn source(&self, dst: Id) -> Option<Owned> {
        unsafe {
            let object = existing(&self.texture);
            (!object.0.is_null() && object.0 != dst && (API.valid)(object.0) != 0).then_some(object)
        }
    }
    unsafe fn can_blit(&self, dst: Id) -> bool {
        unsafe {
            if self.zero != 0 {
                mtl_pf_bytes(format(dst)) != 0
            } else {
                self.source(dst).is_some()
            }
        }
    }
    unsafe fn copy_to(&self, dst: Id) -> bool {
        let at = Subresource::default();
        unsafe {
            if self.zero != 0 {
                if !fill_zero(
                    dst,
                    at,
                    Region::whole(size(dst, 0)),
                    mtl_pf_bytes(format(dst)),
                ) {
                    return false;
                }
                (*API.zeros).fetch_add(1, Relaxed);
                true
            } else {
                let Some(src) = self.source(dst) else {
                    return false;
                };
                Blocks::FULL
                    .geometry(src.0, 0, dst, 0)
                    .is_some_and(|g| g.transfer(src.0, at, dst, at))
            }
        }
    }
}

unsafe fn sync_texture(reader: Tex, obj: Id, initial: *const Writer, reason: i32) {
    static NOTES: AtomicU32 = AtomicU32::new(0);
    unsafe {
        if (API.enabled)() == 0 || obj.is_null() || initial.is_null() || (*API.cb).is_null() {
            return;
        }
        let state = initial.read();
        let dst = root(obj);
        if state.matches(dst.0) {
            return;
        }
        if !(*API.encoder).is_null() {
            let pending = slice::from_raw_parts(API.pending, *API.count as usize)
                .iter()
                .any(|p| p.texture.mem == state.mem);
            if !state.can_blit(dst.0) && !pending {
                return;
            }
            first(API.splits);
            (API.end)();
        }
        // Ending a pass publishes the last writer before we select the
        // source. Drops can also remove this entry, even on a cache hit.
        (API.drain)();
        let Some(w) = writer(state.mem).as_ref().copied() else {
            return;
        };
        if w.root == dst.0 || (reason == 1 && w.cleared == 0) {
            return;
        }
        let t = reader.as_ref();
        if t.is_some_and(|r| !w.accepts(r)) || w.matches(dst.0) || !w.copy_to(dst.0) {
            return;
        }
        Stamp {
            mem: w.mem,
            generation: w.generation,
        }
        .put(dst.0, true, false);
        (API.validate)(dst.0);
        let [width, height] = size(dst.0, 0);
        if t.is_some() {
            (API.store)(reader, dst.0, 0, 0, 1, &Region::whole([width, height]))
        }
        (*API.synced).fetch_add(1, Relaxed);
        if (0..3).contains(&reason) {
            (*API.reasons.add(reason as usize)).fetch_add(1, Relaxed);
        }
        let serial = t.map_or(0, |v| v.serial);
        if NOTES.fetch_add(1, Relaxed) < 8 {
            let name = match reason {
                1 => c"clear-before-write",
                2 => c"bindless",
                _ => c"read",
            };
            let from = w.texture;
            dm_log(c"[dm] [nvn-mtl] uncompressed alias (%s%s): ser=%llu (%ux%u format %#x) → ser=%llu (%ux%u format %#x)".as_ptr(),
                name.as_ptr(),if w.zero!=0{c", zero-fill"}else{c""}.as_ptr(),
                from.serial,from.desc.width,from.desc.height,from.desc.format,
                serial,t.map_or(width as u32,|v|v.desc.width),t.map_or(height as u32,|v|v.desc.height),
                t.map_or(0,|v|v.desc.format));
        }
        (API.trace)(
            c"t uncompressed alias (%d%s): ser=%llu → ser=%llu %lux%lu".as_ptr(),
            reason,
            if w.zero != 0 { c",z" } else { c"" }.as_ptr(),
            w.texture.serial,
            serial,
            width,
            height,
        );
    }
}

// The hold never spans a replay call. Bindless lookups take the leaf alias
// lock inside the registry lock, the same order as texture registration.
struct Locked(*mut u32);
impl Locked {
    unsafe fn registry() -> Self {
        unsafe {
            os_unfair_lock_lock(API.lock);
            Self(API.lock)
        }
    }

    fn registration(&self, id: i32) -> Option<&Registration> {
        unsafe {
            if id < 0 || id >= *API.registered {
                return None;
            }
            let p = (*API.registry).add(id as usize);
            if (*p).ok == 0 || (*p).gone != 0 {
                return None;
            }
            Some(&*p)
        }
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) }
    }
}

impl Registration {
    unsafe fn current(&self, w: &Writer) -> bool {
        !self.view.is_null() && unsafe { w.matches(root(self.view).0) }
    }

    unsafe fn class(&self) -> u8 {
        unsafe {
            let mut f = self.texture.desc.format;
            if self.has_view != 0 {
                let view = self.desc.assume_init_ref();
                if view.flags & 4 != 0 {
                    f = i32::from(view.format)
                }
            }
            let mut pf = 0;
            nvn_fmt_to_mtl(f, &mut pf, null_mut());
            (API.class)(pf as usize) as u8 & 3
        }
    }
}

struct Hits<T: Copy> {
    entries: [MaybeUninit<(Texture, T)>; 32],
    count: usize,
}

impl<T: Copy> Hits<T> {
    fn new() -> Self {
        Self {
            entries: [MaybeUninit::uninit(); 32],
            count: 0,
        }
    }
    fn items(&self) -> &[(Texture, T)] {
        // SAFETY: only insert increases count, after writing the entry.
        unsafe { slice::from_raw_parts(self.entries.as_ptr().cast(), self.count) }
    }
    fn insert(&mut self, t: &Texture, value: T) {
        if self.count < self.entries.len() && !self.items().iter().any(|(old, _)| old.same(t)) {
            self.entries[self.count].write((*t, value));
            self.count += 1;
        }
    }
}

fn selected(mask: u8, class: u8, seen: bool, image: bool) -> bool {
    (seen && mask & (1 << class) != 0) || (image && mask & (16 << class) != 0)
}

unsafe fn active_target(mem: Memory) -> bool {
    unsafe {
        if mem.is_null() || *API.has_targets == 0 {
            return false;
        }
        let rt = &*API.targets;
        (0..rt.n.clamp(0, 8) as usize).any(|i| {
            rt.colors[i].as_ref().is_some_and(|t| t.mem == mem)
                && (rt.active[i] == 0
                    || Subresource::new(Some(rt.views[i].assume_init_ref())).level == 0)
        })
    }
}

// Snapshot the dirty addresses. Requeue only writers whose masks could
// still hit; GPU-observed reads are required once the seen map exists.
unsafe fn bindless(mask: u8, draw: bool) {
    unsafe {
        if (API.enabled)() == 0 || mask == 0 || *API.dirty_count == 0 {
            return;
        }
        (API.drain)();
        let n = *API.dirty_count as usize;
        if n == 0 {
            return;
        }
        let mut local = [null(); 32];
        let mut heap = Vec::new();
        let list = if n <= local.len() {
            &mut local[..n]
        } else {
            if heap.try_reserve_exact(n).is_err() {
                return;
            }
            heap.resize(n, null());
            heap.as_mut_slice()
        };
        ptr::copy_nonoverlapping(*API.dirty, list.as_mut_ptr(), n);
        *API.dirty_count = 0;
        let mut hits = Hits::new();
        {
            let lock = Locked::registry();
            (API.scan)();
            for &mem in list.iter() {
                let Some(w) = writer(mem).as_mut() else {
                    continue;
                };
                let mut ids = [0; 32];
                let count = feo_ua_candidates(
                    w,
                    ids.as_mut_ptr(),
                    i32::from(draw && active_target(w.mem)),
                    mask,
                    *API.barrier,
                    *API.submission,
                );
                let mut keep = count < 0;
                if count >= 0 {
                    for &id in &ids[..count as usize] {
                        if id < *API.base {
                            continue;
                        }
                        let Some(r) = lock.registration(id) else {
                            continue;
                        };
                        if r.retired != 0 || !w.accepts(&r.texture) {
                            continue;
                        }
                        let class = r.class();
                        let seen = (API.seen)(id) != 0;
                        let image = r.texture.desc.flags & 4 != 0;
                        if !selected(mask, class, seen, image) {
                            keep |= seen || image;
                            continue;
                        }
                        if !r.current(w) {
                            hits.insert(&r.texture, *w);
                        }
                    }
                    w.synced |= mask;
                }
                if keep {
                    (*API.dirty).add(*API.dirty_count as usize).write(w.mem);
                    *API.dirty_count += 1;
                } else {
                    w.dirty = 0
                }
            }
        }
        for (t, w) in hits.items() {
            let object = hold((API.replay)(t));
            sync_texture(t, object.0, w, 2);
        }
    }
}

struct Direct {
    ids: [i32; 64],
    n: usize,
    hits: Hits<()>,
}
impl Direct {
    unsafe fn flush(&mut self) {
        if self.n == 0 {
            return;
        }
        unsafe {
            let lock = Locked::registry();
            for &id in &self.ids[..self.n] {
                let Some(r) = lock.registration(id) else {
                    continue;
                };
                let t = &r.texture;
                if t.mem.is_null() || ua_bit_test(t.mem) == 0 {
                    continue;
                }
                let Some(w) = writer(t.mem).as_ref() else {
                    continue;
                };
                if w.texture.desc.format != t.desc.format && w.accepts(t) && !r.current(w) {
                    self.hits.insert(t, ());
                }
            }
        }
        self.n = 0;
    }

    #[inline]
    unsafe fn push(&mut self, id: i32) {
        unsafe {
            let word = (id as u32) >> 6;
            if id < 0
                || word >= *API.words
                || *(*API.hot).add(word as usize) & (1u64 << (id & 63)) == 0
            {
                return;
            }
            self.ids[self.n] = id;
            self.n += 1;
            if self.n == self.ids.len() {
                self.flush()
            }
        }
    }
}

// Reflected 2D handles. TEXH uses the original 4 KiB UBO reads and visits
// only the low word of each nonzero eight-byte descriptor. Keep its 64 KiB
// scratch out of the draw stack. Only replay calls this, on the submit thread.
static mut TABLE: [u64; 8192] = [0; 8192];

impl Stage {
    unsafe fn handles(&self, b: &Binding, ops: &Readers, mut emit: impl FnMut(i32)) -> u8 {
        const TEX: u8 = 3;
        const IMAGE: u8 = 4;
        const TEX_U: u8 = 13;
        const TEX_D: u8 = 17;
        const TEX_A: u8 = 19;
        const TEX_POOL: u8 = 22;
        const TEX_HEAP: u8 = 24;
        const IMG_U: u8 = 30;
        const IMG_POOL: u8 = 43;
        const IMG_Q: u8 = 45;

        if b.texture_type != 2 {
            return 0;
        }
        let (st, reg, off) = (self.stage, i32::from(b.reg), i32::from(b.offset));
        let read_only = b.write == 0 && b.atomic == 0;
        unsafe {
            match b.kind {
                TEX => emit((ops.bound_id)((ops.bound_tex)(st, reg))),
                TEX_U if b.count == 0 => emit((ops.uniform_id)((ops.uniform_bind)(st, b))),
                TEX_U => {
                    for k in 0..i32::from(b.count) {
                        emit((ops.uniform_id)((ops.uniform)(st, reg, off + 8 * k)));
                    }
                }
                TEX_D => {
                    for i in 0..usize::from(b.count).min(128) {
                        let h = *self.textures.add(i);
                        let h = if h == 0 {
                            *self.textures.add(128 + i)
                        } else {
                            h
                        };
                        emit((ops.bound_id)((ops.bound_handle)(h)));
                    }
                }
                TEX_A => {
                    for k in 0..u32::from(b.count) {
                        emit((ops.bound_id)((ops.c2)(st, off as u32 + 8 * k)));
                    }
                }
                IMAGE if read_only && reg < 32 => emit((ops.bound_id)((ops.bound_img)(st, reg))),
                IMG_U if read_only => emit((ops.uniform_id)((ops.uniform)(st, reg, off))),
                IMG_Q if read_only => emit((ops.uniform_id)((ops.push)(st, off))),
                TEX_HEAP if reg < 16 => {
                    let u = &*self.buffers.add(reg as usize);
                    if u.address == 0 {
                        return 0;
                    }
                    let n = (u.bytes.saturating_sub(off as u64).min(65536) as usize) & !7;
                    let words = (&raw mut TABLE).cast::<u64>();
                    for i in (0..n).step_by(4096) {
                        (ops.read_uniform)(
                            st,
                            reg,
                            off + i as i32,
                            (n - i).min(4096),
                            words.add(i / 8).cast(),
                        );
                    }
                    for i in 0..n / 8 {
                        let h = *words.add(i) as u32;
                        if h != 0 {
                            emit((ops.uniform_id)(h))
                        }
                    }
                }
                TEX_POOL => return 1 << (b.pixel & 3),
                IMG_POOL => return 16 << (b.pixel & 3),
                _ => {}
            }
        }
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_prepare(stages: *const Stage, n: i32, draw: i32) {
    let mut direct = Direct {
        ids: [0; 64],
        n: 0,
        hits: Hits::new(),
    };
    let mut mask = 0;
    unsafe {
        for stage in slice::from_raw_parts(stages, n as usize) {
            for i in 0..stage.count {
                let index = *stage.indices.add(i as usize);
                let binding = &*stage.bindings.add(index as usize);
                mask |= stage.handles(binding, &API.readers, |id| direct.push(id));
            }
        }
        direct.flush();
        for (t, ()) in direct.hits.items() {
            feo_m7_alias_read(t, null_mut(), 0)
        }
        if mask != 0 && *API.dirty_count != 0 {
            bindless(mask, draw != 0)
        }
    }
}

// A full copy supersedes only clears of layers covered by its destination.
// Stencil survives if the operation is a resolve, scale or format conversion.
#[derive(Clone, Copy)]
struct Overwrite {
    level: u32,
    start: u32,
    end: u32,
    stencil: bool,
}
impl Overwrite {
    fn covered(&self, level: i32, start: i32, count: u32) -> bool {
        self.level == level as u32
            && (start as u32) >= self.start
            && (start as u32).wrapping_add(count) <= self.end
    }

    unsafe fn discard(&self, group: *mut Group, serial: u64) -> bool {
        let mut dropped = false;
        unsafe {
            let rt = &(*group).rt;
            for slot in 0..=8 {
                let (tex, view, active) = if slot < 8 {
                    if (*group).colors[slot] == 0 {
                        continue;
                    }
                    (rt.colors[slot], rt.views[slot].as_ptr(), rt.active[slot])
                } else {
                    if (*group).depth == 0 && (*group).stencil == 0 {
                        continue;
                    }
                    (rt.depth, rt.dview.as_ptr(), rt.dactive)
                };
                if (*tex).serial != serial {
                    continue;
                }
                let (mut ser, mut level, mut slice) = (0, 0, 0);
                rt_sub(
                    ptr::from_ref(rt).cast(),
                    slot as i32,
                    &mut ser,
                    &mut level,
                    &mut slice,
                );
                let count = rt_view_layers(tex, view, i32::from(active), level, slice);
                if self.covered(level, slice, count) {
                    if slot < 8 {
                        (*group).colors[slot] = 0;
                        dropped = true;
                    } else {
                        if (*group).depth != 0 {
                            (*group).depth = 0;
                            dropped = true;
                        }
                        if self.stencil && (*group).stencil != 0 {
                            (*group).stencil = 0;
                            dropped = true;
                        }
                    }
                }
            }
        }
        dropped
    }
}

fn extent(t: &Texture, level: u32) -> [usize; 2] {
    [t.desc.width, t.desc.height].map(|v| v.wrapping_shr(level).max(1) as usize)
}

impl CopyCommand {
    fn resolve(&self) -> bool {
        self.flags & RESOLVE != 0
    }
    fn full(&self, src: [usize; 2], dst: [usize; 2]) -> bool {
        if self.resolve() {
            src[0] >= dst[0] && src[1] >= dst[1]
        } else {
            self.dr.x == 0
                && self.dr.y == 0
                && [self.dr.width as usize, self.dr.height as usize] == dst
        }
    }

    fn overwrite(
        &self,
        s: &Texture,
        d: &Texture,
        sl: Subresource,
        dl: Subresource,
    ) -> Option<Overwrite> {
        if d.desc.target == VOLUME
            || (0x41..=0x50).contains(&d.desc.format)
            || !self.full(extent(s, sl.level), extent(d, dl.level))
        {
            return None;
        }
        let (start, count) = if self.resolve() {
            (dl.slice, 1)
        } else {
            (
                dl.slice.wrapping_add(self.dr.z as u32),
                self.dr.count() as u32,
            )
        };
        let stencil = self.flags & (RESOLVE | 31) == 0
            && s.desc.format == d.desc.format
            && s.desc.samples == d.desc.samples
            && self.sr.width == self.dr.width
            && self.sr.height == self.dr.height;
        Some(Overwrite {
            level: dl.level,
            start,
            end: start.wrapping_add(count),
            stencil,
        })
    }

    unsafe fn land(&self, sl: Subresource, dl: Subresource) {
        unsafe {
            if *API.group_count == 0 {
                return;
            }
            if let Some(overwrite) = self.overwrite(&*self.src, &*self.dst, sl, dl)
                && tex_storage_overlap(self.src.cast(), self.dst.cast()) == 0
                && pair(self.dst).is_none()
            {
                let mut changed = false;
                for i in 0..*API.group_count {
                    changed |= overwrite.discard(API.groups.add(i as usize), (*self.dst).serial);
                }
                if changed {
                    (API.compact)()
                }
            }
            (API.land)(self.dst);
        }
    }
}

// View reinterpretation may upgrade the underlying storage. Rebuild the
// other view too when both ends of the copy refer to that same texture.
struct Endpoint<'a> {
    desc: Tex,
    view: Option<&'a View>,
    at: Subresource,
    base: Owned,
    texture: Owned,
}
impl<'a> Endpoint<'a> {
    fn new(desc: Tex, view: Option<&'a View>, base: Owned) -> Self {
        Self {
            desc,
            view,
            at: Subresource::new(view),
            texture: hold(base.0),
            base,
        }
    }
    fn raw(&self) -> Id {
        self.texture.0
    }
    fn format(&self) -> usize {
        format(self.raw())
    }
    fn size(&self) -> [usize; 2] {
        size(self.raw(), self.at.level)
    }
    fn samples(&self) -> usize {
        samples(self.raw())
    }
    fn volume(&self) -> bool {
        unsafe { (*self.desc).desc.target == VOLUME }
    }
    fn can_view(&self, pf: usize) -> bool {
        unsafe { tex_need_pfv(format(self.base.0), pf) == 0 || usage(self.base.0) & PF_VIEW != 0 }
    }
    unsafe fn reinterpret(&mut self, pf: usize) {
        unsafe {
            let texture = Owned(send!(self.base.0,c"newTextureViewWithPixelFormat:",usize=>pf;Id));
            if !texture.0.is_null() {
                (API.unref)(texture.0);
                self.texture = texture;
            }
        }
    }
    unsafe fn update_view(&mut self) {
        unsafe {
            self.texture = hold(self.base.0);
            let Some(v) = self.view else { return };
            if self.base.0.is_null() || v.flags & 4 == 0 {
                return;
            }
            let mut pf = 0;
            let mut channels = [0; 4];
            if nvn_fmt_to_mtl(i32::from(v.format), &mut pf, channels.as_mut_ptr()) == 0 || pf == 0 {
                return;
            }
            let want = pf as usize;
            let original = format(self.base.0);
            if original == want {
                return;
            }
            if tex_need_pfv(original, want) != 0 {
                if (API.block)(original) != 0 || (API.block)(want) != 0 {
                    return;
                }
                let bytes = mtl_pf_bytes(original);
                if bytes == 0 || bytes != mtl_pf_bytes(want) {
                    return;
                }
                if usage(self.base.0) & PF_VIEW == 0 {
                    self.base = hold((API.upgrade)(self.desc, self.base.0, PF_VIEW, want));
                    self.texture = hold(self.base.0);
                }
                if usage(self.base.0) & PF_VIEW == 0 {
                    return;
                }
            }
            self.reinterpret(want);
        }
    }
}

struct Transfer<'a> {
    src: Endpoint<'a>,
    dst: Endpoint<'a>,
    same: bool,
}

impl<'a> Transfer<'a> {
    unsafe fn new(mut src: Endpoint<'a>, mut dst: Endpoint<'a>) -> Self {
        unsafe {
            let same = src.base.0 == dst.base.0;
            src.update_view();
            if same {
                dst.base = hold(src.base.0)
            }
            let old = dst.base.0;
            dst.update_view();
            if same && dst.base.0 != old {
                src.base = hold(dst.base.0);
                src.update_view()
            }
            Self { src, dst, same }
        }
    }

    unsafe fn renderable(&mut self) {
        unsafe {
            let t = self.dst.base.0;
            self.dst.base = hold((API.upgrade)(self.dst.desc, t, RENDER, format(t)));
            self.dst.update_view();
            if self.same {
                self.src.base = hold(self.dst.base.0);
                self.src.update_view()
            }
        }
    }

    unsafe fn draw(&self, s: &Region, d: &Region, linear: bool, flags: i32) -> bool {
        let (a, b) = (self.src.at, self.dst.at);
        unsafe {
            (API.draw)(
                self.src.raw(),
                self.dst.raw(),
                a.level,
                a.slice,
                b.level,
                b.slice,
                s,
                d,
                i32::from(linear),
                flags,
            ) != 0
        }
    }
}

// Metal requires equal resolve extents. Keep four private targets in the
// existing FIFO and blit the common corner for a differently sized output.
unsafe fn resolve_buffer([w, h]: [usize; 2], pf: usize) -> Option<Owned> {
    unsafe {
        let count = *API.msaa_count as usize;
        for i in 0..count {
            let texture = *API.msaa.add(i);
            if size(texture, 0) == [w, h] && format(texture) == pf {
                return Some(hold(texture));
            }
        }
        let cls = objc_getClass(c"MTLTextureDescriptor".as_ptr());
        let descriptor = hold(
            send!(cls,c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
            usize=>pf,usize=>w,usize=>h,bool=>false;Id),
        );
        send!(descriptor.0,c"setStorageMode:",usize=>2;());
        send!(descriptor.0,c"setUsage:",usize=>RENDER;());
        let object = Owned(send!(*API.device,c"newTextureWithDescriptor:",Id=>descriptor.0;Id));
        if object.0.is_null() {
            red!(72,c"[dm] [nvn-mtl] [RED] Downsample staging texture allocation failed: %lux%lu format %lu",w,h,pf);
            return None;
        }
        (API.resident)(object.0);
        if count < 4 {
            objc_storeStrong(API.msaa.add(count), object.0);
            *API.msaa_count += 1;
        } else {
            (API.defer)(*API.msaa);
            for i in 0..3 {
                objc_storeStrong(API.msaa.add(i), *API.msaa.add(i + 1))
            }
            objc_storeStrong(API.msaa.add(3), object.0);
        }
        Some(object)
    }
}

unsafe fn resolve_pass(s: &Endpoint<'_>, dst: Id, dl: Subresource) {
    unsafe {
        (API.end)();
        (API.close_blit)();
        let descriptor =
            Owned(property!(objc_getClass(c"MTL4RenderPassDescriptor".as_ptr()),c"new";Id));
        let depth = matches!(s.format(), 250 | DEPTH | DEPTH_STENCIL);
        let attachment = if depth {
            property!(descriptor.0,c"depthAttachment";Id)
        } else {
            let colors = property!(descriptor.0,c"colorAttachments";Id);
            send!(colors,c"objectAtIndexedSubscript:",usize=>0;Id)
        };
        send!(attachment,c"setTexture:",Id=>s.raw();());
        send!(attachment,c"setLevel:",usize=>s.at.level as usize;());
        send!(attachment,c"setSlice:",usize=>s.at.slice as usize;());
        send!(attachment,c"setResolveTexture:",Id=>dst;());
        send!(attachment,c"setResolveLevel:",usize=>dl.level as usize;());
        send!(attachment,c"setResolveSlice:",usize=>dl.slice as usize;());
        send!(attachment,c"setLoadAction:",usize=>1;());
        send!(attachment,c"setStoreAction:",usize=>3;());
        if depth {
            send!(attachment,c"setDepthResolveFilter:",usize=>0;())
        }
        (API.end_render)((API.begin_render)(descriptor.0));
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct Blit {
    from: Triple,
    to: Triple,
    extent: Triple,
    src_slice: usize,
    dst_slice: usize,
}
impl Blit {
    fn whole([w, h]: [usize; 2], src: u32, dst: u32) -> Self {
        Self {
            extent: Triple(w, h, 1),
            src_slice: src as usize,
            dst_slice: dst as usize,
            ..Self::default()
        }
    }
    unsafe fn encode(&self, copy: CopyTexture, encoder: Id, s: Id, sl: u32, d: Id, dl: u32) {
        unsafe {
            copy(
                encoder,
                s,
                self.src_slice,
                sl as usize,
                self.from,
                self.extent,
                d,
                self.dst_slice,
                dl as usize,
                self.to,
            );
        }
    }
}

impl CopyCommand {
    fn blits(&self, sl: u32, dl: u32, s3: bool, d3: bool, mut emit: impl FnMut(Blit)) {
        let (s, d) = (self.sr, self.dr);
        let nz = s.count();
        if s3 && d3 {
            emit(Blit {
                from: Triple(s.x as usize, s.y as usize, s.z as usize),
                to: Triple(d.x as usize, d.y as usize, d.z as usize),
                extent: Triple(s.width as usize, s.height as usize, nz as usize),
                ..Blit::default()
            });
        } else {
            // An array addresses a layer by slice, a volume by origin.z.
            for z in 0..nz {
                let src_z = s.z.wrapping_add(z) as u32;
                let dst_z = d.z.wrapping_add(z) as u32;
                emit(Blit {
                    from: Triple(
                        s.x as usize,
                        s.y as usize,
                        if s3 { src_z as usize } else { 0 },
                    ),
                    to: Triple(
                        d.x as usize,
                        d.y as usize,
                        if d3 { dst_z as usize } else { 0 },
                    ),
                    extent: Triple(s.width as usize, s.height as usize, 1),
                    src_slice: if s3 {
                        0
                    } else {
                        sl.wrapping_add(src_z) as usize
                    },
                    dst_slice: if d3 {
                        0
                    } else {
                        dl.wrapping_add(dst_z) as usize
                    },
                });
            }
        }
    }
}

impl Transfer<'_> {
    unsafe fn resolve(&mut self) -> bool {
        static NOTED: AtomicU32 = AtomicU32::new(0);
        unsafe {
            let (src, dst) = (self.src.size(), self.dst.size());
            let (sl, dl) = (self.src.at, self.dst.at);
            if self.src.samples() == self.dst.samples()
                && self.src.format() == self.dst.format()
                && src == dst
            {
                Blit::whole(src, sl.slice, dl.slice).encode(
                    API.copy,
                    (API.blit)(),
                    self.src.raw(),
                    sl.level,
                    self.dst.raw(),
                    dl.level,
                );
                return true;
            }
            if self.src.samples() == 1
                && self.dst.samples() == 1
                && !self.src.volume()
                && !self.dst.volume()
            {
                let base = self.dst.base.0;
                if usage(base) & RENDER == 0
                    && (API.block)(format(base)) == 0
                    && (API.int_or_depth)(format(base)) == 0
                {
                    self.renderable();
                }
                if self.draw(
                    &Region::whole(src),
                    &Region::whole(dst),
                    (API.int_or_depth)(self.src.format()) == 0,
                    0,
                ) {
                    return true;
                }
            }
            let (s, d) = (&self.src, &self.dst);
            if s.samples() <= 1 || d.samples() != 1 || s.format() != d.format() {
                let [sw, sh] = size(s.raw(), 0);
                let [dw, dh] = size(d.raw(), 0);
                red!(72,c"[dm] [nvn-mtl] [RED] Downsample case not implemented: %lux%lu %lu samples format %lu → %lux%lu %lu samples format %lu",sw,sh,s.samples(),s.format(),dw,dh,d.samples(),d.format());
                return false;
            }
            if src == dst {
                resolve_pass(s, d.raw(), dl);
            } else {
                let Some(tmp) = resolve_buffer(src, s.format()) else {
                    return false;
                };
                resolve_pass(s, tmp.0, Subresource::default());
                if tmp.0 != d.raw() {
                    let corner = [src[0].min(dst[0]), src[1].min(dst[1])];
                    Blit::whole(corner, 0, dl.slice).encode(
                        API.copy,
                        (API.blit)(),
                        tmp.0,
                        0,
                        d.raw(),
                        dl.level,
                    );
                    if NOTED.fetch_add(1, Relaxed) == 0 {
                        dm_log(c"[dm] [nvn-mtl] multisample downsample with different sizes: %lux%lu %lu samples format %lu → %lux%lu (copied %lux%lu corner)".as_ptr(),
                            src[0],src[1],s.samples(),s.format(),dst[0],dst[1],corner[0],corner[1]);
                    }
                }
            }
            true
        }
    }

    unsafe fn depth_plane(&self, c: &CopyCommand) -> bool {
        static NOTED: AtomicU32 = AtomicU32::new(0);
        unsafe {
            let row = (c.sr.width as usize).wrapping_mul(4);
            let image = row.wrapping_mul(c.sr.height as usize);
            let plane = buffer(image, true);
            if plane.is_null() {
                return false;
            }
            let (s, d) = (&self.src, &self.dst);
            let extent = Triple(c.sr.width as usize, c.sr.height as usize, 1);
            (API.read_plane)(
                (API.blit)(),
                s.raw(),
                s.at.slice as usize,
                s.at.level as usize,
                Triple(c.sr.x as usize, c.sr.y as usize, 0),
                extent,
                plane,
                0,
                row,
                image,
                usize::from(s.format() == DEPTH_STENCIL),
            );
            (API.write_plane)(
                (API.blit)(),
                plane,
                0,
                row,
                image,
                extent,
                d.raw(),
                d.at.slice as usize,
                d.at.level as usize,
                Triple(c.dr.x as usize, c.dr.y as usize, 0),
                usize::from(d.format() == DEPTH_STENCIL),
            );
            if NOTED.fetch_add(1, Relaxed) == 0 {
                dm_log(c"[dm] [nvn-mtl] depth plane copy: %dx%d Metal format %lu → %lu through a staging buffer".as_ptr(),
                    c.sr.width,c.sr.height,s.format(),d.format());
            }
            true
        }
    }

    unsafe fn bit_copy_view(&mut self) {
        unsafe {
            if !self.src.can_view(self.dst.format()) {
                self.src.base = hold((API.upgrade)(
                    self.src.desc,
                    self.src.base.0,
                    PF_VIEW,
                    self.dst.format(),
                ));
                if self.same {
                    self.dst.base = hold(self.src.base.0);
                    self.dst.update_view();
                }
            }
            if self.src.can_view(self.dst.format()) {
                self.src.reinterpret(self.dst.format())
            }
        }
    }

    unsafe fn ordinary(&mut self, c: &CopyCommand) -> bool {
        unsafe {
            let (a, b) = (c.sr, c.dr);
            let (s3, d3) = (self.src.volume(), self.dst.volume());
            (API.trace)(
                c"t src=%llu lv%u sl%u xyz=%d,%d,%d dst=%llu lv%u sl%u xyz=%d,%d,%d size=%d,%d,%d"
                    .as_ptr(),
                (*c.src).serial,
                self.src.at.level,
                self.src.at.slice,
                a.x,
                a.y,
                a.z,
                (*c.dst).serial,
                self.dst.at.level,
                self.dst.at.slice,
                b.x,
                b.y,
                b.z,
                a.width,
                a.height,
                a.depth,
            );
            let scaling = a.width != b.width || a.height != b.height || c.flags & MIRROR != 0;
            let base = self.dst.base.0;
            if (scaling || self.src.format() != self.dst.format())
                && !s3
                && !d3
                && usage(base) & RENDER == 0
                && (API.block)(format(base)) == 0
                && samples(base) == 1
                && (API.int_or_depth)(self.src.format()) == 0
                && (API.int_or_depth)(self.dst.format()) == 0
            {
                self.renderable();
            }
            if (scaling || self.src.format() != self.dst.format())
                && !s3
                && !d3
                && a.count() == b.count()
                && c.flags & !(ENGINE | LINEAR | MIRROR) == 0
                && self.draw(&a, &b, c.flags & LINEAR != 0, c.flags)
            {
                return true;
            }
            let plain = c.plain_extent() && c.flags & !(ENGINE | LINEAR) == 0;
            if plain
                && self.src.format() != self.dst.format()
                && self.src.samples() == self.dst.samples()
            {
                let (sf, df) = (self.src.format(), self.dst.format());
                if !s3
                    && !d3
                    && a.count() == 1
                    && self.src.samples() == 1
                    && matches!((sf, df), (DEPTH, DEPTH_STENCIL) | (DEPTH_STENCIL, DEPTH))
                {
                    return self.depth_plane(c);
                }
                if (API.block)(sf) == 0
                    && (API.block)(df) == 0
                    && mtl_pf_bytes(sf) != 0
                    && mtl_pf_bytes(sf) == mtl_pf_bytes(df)
                {
                    self.bit_copy_view();
                }
            }
            if !plain || self.src.format() != self.dst.format() {
                red!(33,c"[dm] [nvn-mtl] [RED] texture→texture copy case not implemented: %dx%dx%d→%dx%dx%d flags %#x format %lu→%lu 3D %d→%d",
                    a.width,a.height,a.depth,b.width,b.height,b.depth,c.flags,self.src.format(),self.dst.format(),i32::from(s3),i32::from(d3));
                return false;
            }
            let (s, d) = (&self.src, &self.dst);
            let encoder = hold((API.blit)());
            c.blits(s.at.slice, d.at.slice, s3, d3, |op| {
                op.encode(
                    API.copy,
                    encoder.0,
                    s.raw(),
                    s.at.level,
                    d.raw(),
                    d.at.level,
                )
            });
            true
        }
    }
}

impl CopyCommand {
    fn views(&self) -> (Option<&View>, Option<&View>) {
        unsafe {
            (
                (self.has_sv != 0).then(|| self.sv.assume_init_ref()),
                (self.has_dv != 0).then(|| self.dv.assume_init_ref()),
            )
        }
    }

    unsafe fn encode(&self) -> Option<Owned> {
        unsafe {
            if self.src.is_null() || self.dst.is_null() {
                return None;
            }
            (API.defer_clears)();
            let (sv, dv) = self.views();
            let (sl, dl) = (Subresource::new(sv), Subresource::new(dv));
            (API.hazard)(self.src, 1 | 32);
            let src = hold((API.all)(self.src));
            (API.trace)(
                c"T src=%llu dst=%llu %dx%dx%d→%dx%dx%d flags=%#x".as_ptr(),
                (*self.src).serial,
                (*self.dst).serial,
                self.sr.width,
                self.sr.height,
                self.sr.depth,
                self.dr.width,
                self.dr.height,
                self.dr.depth,
                self.flags,
            );
            if src.0.is_null()
                || (API.level_ok)(src.0, sl.level as usize, c"texture copy source".as_ptr()) == 0
            {
                return None;
            }
            if sl.level == 0 {
                feo_m7_alias_read(self.src, src.0, 0)
            }
            self.land(sl, dl);
            (API.hazard)(self.dst, 16);
            if self.alias_copy(src.0, sl, dl) {
                return None;
            }
            let dst = hold((API.all)(self.dst));
            (API.sparse)(self.dst);
            (API.wrote)(dst.0);
            if dst.0.is_null()
                || (API.level_ok)(
                    dst.0,
                    dl.level as usize,
                    c"texture copy destination".as_ptr(),
                ) == 0
            {
                return None;
            }
            let mut partner = MaybeUninit::uninit();
            feo_m7_alias_before(self.dst, dst.0, partner.as_mut_ptr());
            let full = self.full(size(src.0, sl.level), size(dst.0, dl.level));
            if dl.level == 0 && !full {
                feo_m7_alias_read(self.dst, dst.0, 0)
            }
            if (API.valid)(src.0) == 0 {
                if full {
                    (API.clear)(dst.0)
                } else {
                    (API.prepare)(dst.0, 0);
                    if (*self.dst).desc.target != VOLUME {
                        fill_zero(dst.0, dl, self.dr, mtl_pf_bytes(format(dst.0)));
                    }
                }
                return Some(dst);
            }
            if !full && (API.owner)(src.0, null_mut()) != (API.owner)(dst.0, null_mut()) {
                (API.prepare)(dst.0, 0)
            }
            let mut transfer = Transfer::new(
                Endpoint::new(self.src, sv, src),
                Endpoint::new(self.dst, dv, dst),
            );
            let ok = if self.resolve() {
                transfer.resolve()
            } else {
                transfer.ordinary(self)
            };
            ok.then_some(transfer.dst.base)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_alias_copy(c: &CopyCommand) {
    unsafe {
        let Some(dst) = c.encode() else { return };
        if dst.0.is_null() {
            return;
        }
        let dl = Subresource::new(c.views().1);
        let layer = if (*c.dst).desc.target == VOLUME {
            0
        } else {
            dl.slice
        };
        let start = layer.wrapping_add(c.dr.z as u32);
        (API.validate)(dst.0);
        feo_m7_alias_after(c.dst, null(), dl.level, start, &c.dr);
        if dl.level == 0 {
            feo_m7_alias_record(c.dst, dst.0, 0, 0, *API.barrier)
        }
        (API.invalidate)((*c.dst).serial);
        (API.store)(c.dst, dst.0, dl.level, start, c.dr.count() as u32, &c.dr);
    }
}
