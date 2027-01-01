// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve capture textures, report renderer-owned objects and retire
//! transient renderer state after the submission threads have stopped.
use crate::metal_helpers::{Map, nvn_hm_clear};
use std::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{AtomicI32, AtomicU64, Ordering::SeqCst},
    },
};

type Id = *mut c_void;
type Slot = *mut Id;
type Mutex = *mut u32;
type Int = *mut i32;
type Word = *mut u64;
const NIL: Id = null_mut();

#[repr(C)]
struct Census {
    owners: Mutex,
    registry: Mutex,
    residence: Mutex,
    deferred_mu: Id,
    count: Int,
    entries: *const *const Registry,
    deferred: Slot,
    resident: Slot,
    temporary: Slot,
}
#[repr(C)]
struct OwnerStats {
    live: u32,
    capacity: u32,
    ghost: u32,
    waiting: u32,
    puts: u64,
}
#[repr(C)]
struct Metadata {
    address: usize,
    bytes: u64,
    flags: u32,
    format: u32,
    kind: u8,
    sparse: u8,
}

// As in the renderer, inspect only the fields the active descriptor owns.
// The cold, possibly uninitialized details are not copied into Rust values.
#[repr(C)]
struct Registry {
    ok: i32,
    package: i32,
    view: Id,
    stamp: [MaybeUninit<u8>; 84],
    flags: i32,
    description: [MaybeUninit<u8>; 72],
    mem: Id,
    pool: *const Pool,
    view_state: [MaybeUninit<u8>; 72],
    layers: [Id; 5],
    layer_state: [MaybeUninit<u8>; 80],
    alt: Id,
    alt_state: [MaybeUninit<u8>; 24],
    image: Id,
    rows: [MaybeUninit<u8>; 80],
    retired: i32,
    gone: i32,
    tail: [MaybeUninit<u8>; 88],
}
#[repr(C)]
struct Pool {
    magic: u32,
    flags: u32,
}

const _: () = {
    assert!(size_of::<OwnerStats>() == 24 && size_of::<Metadata>() == 32);
    assert!(
        size_of::<Registry>() == 600
            && offset_of!(Registry, flags) == 100
            && offset_of!(Registry, mem) == 176
    );
    assert!(
        offset_of!(Registry, pool) == 184
            && offset_of!(Registry, layers) == 264
            && offset_of!(Registry, alt) == 384
    );
    assert!(
        offset_of!(Registry, image) == 416
            && offset_of!(Registry, retired) == 504
            && offset_of!(Registry, gone) == 508
    );
};

#[link(name = "objc")]
unsafe extern "C" {
    #[link_name = "feo_more_census"]
    static CENSUS: Census;
    #[link_name = "feo_more_reset"]
    static RESET: Reset;
    #[link_name = "OBJC_CLASS_$_NvPkg"]
    static PACKAGE: u8;
    static g_tex_meta_key: u8;
    static _NSConcreteStackBlock: [Id; 32];
    fn objc_getAssociatedObject(o: Id, k: *const c_void) -> Id;
    fn objc_retain(o: Id) -> Id;
    fn objc_release(o: Id);
    fn objc_storeStrong(s: Slot, o: Id);
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn os_unfair_lock_lock(m: Mutex);
    fn os_unfair_lock_unlock(m: Mutex);
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn own_each_locked(block: *const Visit);
    fn own_alias_each_locked(block: *const Visit);
    fn own_resolve_ref(serial: u64) -> Id;
    fn own_stats_locked() -> OwnerStats;
    fn addr_meets(lo: u64, hi: u64) -> i32;
    fn feo_m8_census_descriptor(ctx: Id, retired: i32);
    fn res_bytes(obj: Id) -> u64;
    fn free(p: Id);
}
unsafe extern "C-unwind" {
    fn feo_m8_census_named(ctx: Id, t: Id, kind: u32, key: Id, flags: u64);
    fn feo_m8_census_resident(ctx: Id, t: Id, bytes: u64, texture: i32);
}
macro_rules! send {
    ($obj:expr,$sel:literal $(,$ty:ty=>$arg:expr)*;$ret:ty)=>{{
        static SEL:OnceLock<usize>=OnceLock::new();
        let selector=*SEL.get_or_init(||sel_registerName($sel.as_ptr()) as usize) as Id;
        let f:unsafe extern "C-unwind" fn(Id,Id $(,$ty)*)->$ret=std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f($obj,selector $(,$arg)*)
    }};
}
macro_rules! ivar {
    ($obj:expr,$name:literal,$ty:ty) => {{
        unsafe extern "C" {
            #[link_name=concat!("OBJC_IVAR_$_",$name)]
            static OFFSET: u32;
        }
        *$obj.byte_add(OFFSET as usize).cast::<$ty>()
    }};
}

struct Retained(Id);
impl Drop for Retained {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}
enum Guard {
    Unfair(Mutex),
    Deferred(Id),
}
impl Guard {
    unsafe fn take(m: Mutex) -> Self {
        unsafe { os_unfair_lock_lock(m) };
        Self::Unfair(m)
    }
    unsafe fn deferred() -> Self {
        unsafe {
            pthread_mutex_lock(CENSUS.deferred_mu);
            Self::Deferred(CENSUS.deferred_mu)
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            match *self {
                Self::Unfair(m) => os_unfair_lock_unlock(m),
                Self::Deferred(m) => {
                    pthread_mutex_unlock(m);
                }
            }
        }
    }
}

unsafe fn package(o: Id) -> bool {
    unsafe { send!(o,c"isKindOfClass:",Id=>(&raw const PACKAGE).cast_mut().cast();bool) }
}
unsafe fn texture(o: Id) -> bool {
    static PROTOCOL: OnceLock<usize> = OnceLock::new();
    unsafe {
        let proto =
            *PROTOCOL.get_or_init(|| objc_getProtocol(c"MTLTexture".as_ptr()) as usize) as Id;
        send!(o,c"conformsToProtocol:",Id=>proto;bool)
    }
}
unsafe fn unpack(o: Id) -> Retained {
    unsafe {
        Retained(objc_retain(if package(o) {
            ivar!(o, "NvPkg.tex", Id)
        } else {
            o
        }))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_capture_live() -> u32 {
    unsafe { own_stats_locked().live }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_capture_meets(a: u64) -> i32 {
    unsafe { addr_meets(a, a.wrapping_add(1)) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_capture_tex(serial: u64) -> Id {
    unsafe {
        let owner = Retained(objc_retain(own_resolve_ref(serial)));
        let t = unpack(owner.0);
        // The capture layer consumes the +1 reference from this call.
        if texture(t.0) {
            std::mem::ManuallyDrop::new(t).0
        } else {
            NIL
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_census_meta_get(t: Id, out: *mut Metadata) -> i32 {
    unsafe {
        let m = objc_getAssociatedObject(t, (&raw const g_tex_meta_key).cast());
        if m.is_null() {
            return 0;
        }
        out.write(Metadata {
            address: ivar!(m, "NvTexMeta.mem", usize),
            bytes: ivar!(m, "NvTexMeta.guest_bytes", u64),
            flags: ivar!(m, "NvTexMeta.pool_flags", u32),
            format: ivar!(m, "NvTexMeta.nvn_format", u32),
            kind: ivar!(m, "NvTexMeta.kind", u8),
            sparse: ivar!(m, "NvTexMeta.sparse_pool", u8),
        });
        1
    }
}
unsafe fn name(ctx: Id, o: Id, kind: u32, key: Id, flags: u64) {
    unsafe {
        let t = unpack(o);
        if texture(t.0) {
            let parent = send!(t.0,c"parentTexture";Id);
            feo_m8_census_named(
                ctx,
                if parent.is_null() { t.0 } else { parent },
                kind,
                key,
                flags,
            );
        }
    }
}
// The owner iterators synchronously borrow stack blocks under g_smu.
#[repr(C)]
struct Visit {
    isa: Id,
    flags: u32,
    reserved: u32,
    invoke: *const (),
    desc: *const [usize; 2],
    ctx: Id,
}
impl Visit {
    fn new(ctx: Id, invoke: *const ()) -> Self {
        static DESC: [usize; 2] = [0, size_of::<Visit>()];
        Self {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 0,
            reserved: 0,
            invoke,
            desc: &DESC,
            ctx,
        }
    }
    unsafe fn report(&self, o: Id) {
        unsafe {
            name(self.ctx, o, 0, NIL, 0);
            if package(o) {
                name(self.ctx, ivar!(o, "NvPkg.spare", Id), 1, NIL, 0);
            }
        }
    }
    unsafe extern "C" fn serial(b: *const Self, _: u64, o: Id, _: i32) {
        unsafe { (*b).report(o) }
    }
    unsafe extern "C" fn alias(b: *const Self, _: Id, o: Id) {
        unsafe { (*b).report(o) }
    }
}

unsafe fn descriptor(ctx: Id, r: *const Registry) {
    unsafe {
        if (*r).ok == 0 {
            return;
        }
        let retired = (*r).retired;
        feo_m8_census_descriptor(ctx, retired);
        let kind = if retired != 0 { 3 } else { 2 };
        let views = [(*r).view, (*r).alt, (*r).image];
        for (k, view) in views.into_iter().chain((*r).layers).enumerate() {
            if view.is_null() {
                continue;
            }
            let mut flags = (*r).flags as u64;
            let key = if k == 0 { (*r).mem } else { NIL };
            if !key.is_null() && (*r).gone == 0 {
                let pool = (*r).pool;
                if !pool.is_null() && (*pool).magic == u32::from_le_bytes(*b"POOL") {
                    flags |= u64::from((*pool).flags) << 32;
                }
            }
            name(ctx, view, kind, key, flags);
        }
    }
}
unsafe fn each(array: Id, mut visit: impl FnMut(Id)) {
    unsafe {
        for i in 0..send!(array,c"count";usize) {
            visit(send!(array,c"objectAtIndex:",usize=>i;Id));
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_census_walk(ctx: Id) {
    unsafe {
        {
            let _owners = Guard::take(CENSUS.owners);
            own_each_locked(&Visit::new(ctx, Visit::serial as *const ()));
            own_alias_each_locked(&Visit::new(ctx, Visit::alias as *const ()));
        }
        {
            let _views = Guard::take(CENSUS.registry);
            for i in 0..*CENSUS.count {
                descriptor(ctx, (*CENSUS.entries).add(i as usize));
            }
        }
        {
            let _deferred = Guard::deferred();
            each(*CENSUS.deferred, |entry| {
                name(ctx, ivar!(entry, "NvDeferredRelease.object", Id), 4, NIL, 0)
            });
        }
        // Snapshot weak sets while locked; resolution can acquire other locks.
        let snapshots = {
            let _sets = Guard::take(CENSUS.residence);
            [CENSUS.resident, CENSUS.temporary]
                .map(|slot| Retained(objc_retain(send!(*slot,c"allObjects";Id))))
        };
        for array in snapshots {
            each(array.0, |o| {
                feo_m8_census_resident(ctx, o, res_bytes(o), i32::from(texture(o)))
            });
        }
    }
}

// Teardown runs after workers quiesce. ARC slots must be cleared with
// objc_storeStrong, explicit bridge retains each require one release.
#[repr(C)]
struct Profile {
    heaps: [Id; 8],
    used: i32,
    busy: AtomicI32,
}
#[repr(C)]
struct Mirror<const N: usize> {
    texture: [MaybeUninit<u8>; 128],
    retained: Id,
    tail: [MaybeUninit<u8>; N],
}
#[repr(C)]
struct Pending {
    key: [MaybeUninit<u8>; 424],
    pipeline: Id,
    descriptor: Id,
    work: [i32; 5],
    archived: i32,
    offset: u64,
    pair: [MaybeUninit<u8>; 8],
    generation: u32,
    order: u64,
}
#[repr(C)]
struct Ranges {
    generation: u64,
    version: u64,
    serial: [u64; 9],
    address: [u64; 9],
    size: [u64; 9],
    bounds: [u64; 22],
    n: i32,
    bad: i32,
    has_mem: i32,
    active: u16,
    sparse: u16,
}
#[repr(C)]
struct Reset {
    resident: *const AtomicU64,
    walk: Int,
    attachments: *mut [u8; 512],
    count: Int,
    all: Int,
    pass: [Word; 11],
    descriptor: Slot,
    previous: [Word; 11],
    seen_pass: Word,
    seen: *mut [u32; 256],
    nseen: Int,
    slots: *mut [Profile; 4],
    slot: Int,
    last: Int,
    labels: Slot,
    capacity: Int,
    n: Int,
    dropped: Int,
    state: Int,
    current: Int,
    encoder: Slot,
    first: *mut i64,
    last_frame: *mut i64,
    every: *mut i64,
    frame: Word,
    skip: Word,
    minimum: *mut f64,
    quiet: Word,
    reported: Word,
    staging: Slot,
    dirty: *mut [Mirror<32>; 256],
    ndirty: Int,
    flushing: Int,
    lo: Word,
    hi: Word,
    mirrors: *mut [Mirror<16>; 8],
    nmirror: Int,
    function_mu: Mutex,
    functions: Slot,
    base_mu: Mutex,
    trimmed: *mut Map,
    pending: *mut [Pending; 384],
    ids: Slot,
    id_cap: Int,
    ranges: *mut Ranges,
    no_native: Int,
    cap: *const AtomicI32,
    pre_tool: Int,
    output: Slot,
    failed: *const AtomicI32,
}
const _: () = {
    assert!(size_of::<Profile>() == 72 && offset_of!(Profile, busy) == 68);
    assert!(size_of::<Mirror<32>>() == 168 && size_of::<Mirror<16>>() == 152);
    assert!(offset_of!(Mirror<32>, retained) == 128 && offset_of!(Mirror<16>, retained) == 128);
    assert!(size_of::<Pending>() == 496 && offset_of!(Pending, pipeline) == 424);
    assert!(offset_of!(Pending, work) == 440 && offset_of!(Pending, archived) == 460);
    assert!(
        offset_of!(Pending, offset) == 464
            && offset_of!(Pending, generation) == 480
            && offset_of!(Pending, order) == 488
    );
    assert!(offset_of!(Ranges, n) == 408 && offset_of!(Ranges, active) == 420);
};
unsafe fn mirrors<const N: usize, const T: usize>(slots: *mut [Mirror<T>; N], count: Int) {
    unsafe {
        for i in 0..*count as usize {
            let object = (*slots)[i].retained;
            if !object.is_null() {
                objc_release(object);
            }
        }
        slots.write_bytes(0, 1);
        *count = 0;
    }
}
unsafe fn drop_buffer(data: Slot, capacity: Int) {
    unsafe {
        free(*data);
        *data = NIL;
        *capacity = 0;
    }
}
impl Reset {
    unsafe fn attachments(&self) {
        unsafe {
            (*self.resident).store(0, SeqCst);
            *self.walk = 0;
            self.attachments.write_bytes(0, 1);
            *self.count = 0;
            *self.all = 1;
            for counter in self.pass {
                *counter = 0;
            }
            objc_storeStrong(self.descriptor, NIL);
            for counter in self.previous {
                *counter = 0;
            }
            *self.seen_pass = 0;
            self.seen.write_bytes(0, 1);
            *self.nseen = 0;
        }
    }
    unsafe fn profile(&self) {
        unsafe {
            for slot in &mut *self.slots {
                for heap in &mut slot.heaps {
                    objc_storeStrong(heap, NIL);
                }
                slot.used = 0;
                slot.busy.store(0, SeqCst);
            }
            *self.slot = -1;
            *self.last = -1;
            drop_buffer(self.labels, self.capacity);
            *self.n = 0;
            *self.dropped = 0;
            *self.state = 0;
            *self.current = -1;
            *self.encoder = NIL;
            *self.first = -2;
            *self.last_frame = 0;
            *self.every = 0;
            *self.frame = 0;
            *self.skip = 0;
            *self.minimum = -1.;
            *self.quiet = 0;
            *self.reported = 0;
        }
    }
    unsafe fn caches(&self) {
        unsafe {
            objc_storeStrong(self.staging, NIL);
            mirrors(self.dirty, self.ndirty);
            *self.flushing = 0;
            *self.lo = u64::MAX;
            *self.hi = 0;
            mirrors(self.mirrors, self.nmirror);
            {
                let _lock = Guard::take(self.function_mu);
                objc_storeStrong(self.functions, NIL);
            }
            {
                let _lock = Guard::take(self.base_mu);
                nvn_hm_clear(self.trimmed, None);
            }
            // Archived state, keys and shader pairs belong to the cache.
            for item in &mut *self.pending {
                objc_storeStrong(&mut item.pipeline, NIL);
                objc_storeStrong(&mut item.descriptor, NIL);
                item.work = [0; 5];
                item.offset = 0;
                item.generation = 0;
                item.order = 0;
            }
            drop_buffer(self.ids, self.id_cap);
            let ranges = &mut *self.ranges;
            ranges.generation = u64::MAX;
            ranges.serial = [0; 9];
            ranges.address = [0; 9];
            ranges.size = [0; 9];
            ranges.n = -1;
            ranges.active = 0;
            ranges.sparse = 0;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_present_reset() {
    unsafe {
        RESET.attachments();
        RESET.profile();
        RESET.caches();
        *RESET.no_native = 0;
        (*RESET.cap).store(0, SeqCst);
        *RESET.pre_tool = 0;
        objc_storeStrong(RESET.output, NIL);
        (*RESET.failed).store(0, SeqCst);
    }
}

// Encoding and capture must use the VI mode latched with this frame, even
// if the next submitted frame has a different origin or HDR route.
#[repr(C)]
struct Display {
    grab: Slot,
    fx: Id,
}
#[repr(C)]
struct WindowSize {
    width: f64,
    height: f64,
}
type Crop = *const i32;
unsafe extern "C" {
    #[link_name = "feo_more_display"]
    static DISPLAY: Display;
    fn feo_next_picture_flags(vi: Int, origin: Int);
    fn feo_present_crop(w: usize, h: usize, crop: Crop, out: *mut usize) -> i32;
    fn feo_hdr_route(src: usize, dst: usize, vi: i32) -> i32;
    fn feo_m8_shot(src: Id, path: *const c_char, screen: i32, crop: Crop, origin: i32);
    fn grab_capture(src: Id, crop: Crop);
    fn grab_present(src: Id, crop: Crop, size: WindowSize);
}
unsafe extern "C-unwind" {
    fn feo_hdr_layer(src: usize, vi: i32);
    fn present_pipeline(dst: usize, route: i32) -> Id;
    fn feo_m8_present(
        cb: Id,
        src: Id,
        dst: Id,
        crop: Crop,
        uv: Id,
        fx: Id,
        m4: i32,
        vi: i32,
        origin: i32,
    ) -> i32;
}
unsafe fn picture() -> (i32, i32) {
    let (mut vi, mut origin) = (0, 0);
    unsafe {
        feo_next_picture_flags(&mut vi, &mut origin);
    }
    (vi, origin)
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_crop_rect(src: Id, crop: Crop, out: *mut usize) -> i32 {
    unsafe {
        feo_present_crop(
            send!(src,c"width";usize),
            send!(src,c"height";usize),
            crop,
            out,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_capture_encode(cb: Id, src: Id, dst: Id, crop: Crop) -> i32 {
    unsafe {
        let (vi, origin) = picture();
        feo_m8_present(cb, src, dst, crop, NIL, NIL, 0, vi, origin)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_encode(
    cb: Id,
    src: Id,
    dst: Id,
    crop: Crop,
    uv: Id,
) -> i32 {
    unsafe {
        let (vi, origin) = picture();
        feo_m8_present(cb, src, dst, crop, uv, DISPLAY.fx, 1, vi, origin)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_grab(src: Id, crop: Crop, layer: Id) {
    unsafe {
        if !(*DISPLAY.grab).is_null() {
            grab_present(src, crop, send!(layer,c"drawableSize";WindowSize));
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_display_shot(src: Id, path: *const c_char, crop: Crop) {
    unsafe { feo_m8_shot(src, path, 1, crop, picture().1) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_display_capture(src: Id, crop: Crop) {
    unsafe { grab_capture(src, crop) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_layer(format: usize) {
    unsafe { feo_hdr_layer(format, picture().0) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_pso(src: usize, dst: usize) {
    unsafe {
        present_pipeline(dst, feo_hdr_route(src, dst, picture().0));
    }
}
